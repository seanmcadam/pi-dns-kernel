//! Bytes the LOG syscall prints after `user: `.
//!
//! The handler always appends `\r\n`. A caller that already ended its text
//! with `\n` or `\r\n` would otherwise leave a blank line. One trailing
//! ending is dropped. A newline that is not at the end stays.

/// Drop one trailing `\n` or `\r\n`. Any other suffix, including a bare
/// `\r`, is left as the caller wrote it.
pub fn trim_log_ending(text: &[u8]) -> &[u8] {
    if let Some(body) = text.strip_suffix(b"\r\n") {
        body
    } else if let Some(body) = text.strip_suffix(b"\n") {
        body
    } else {
        text
    }
}

/// Column and the pending-wrap flag for one HDMI console row.
///
/// `wrapped` is set when the last glyph filled the row. The row has
/// already advanced. A newline before the next glyph is that same line
/// ending and must not advance again.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowCursor {
    pub col: usize,
    pub wrapped: bool,
}

/// What [`feed_row`] wants the console to do with one byte.
#[allow(dead_code)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowStep {
    /// `\r`, or a newline that followed a row which just filled.
    Skip,
    /// Draw the current row and move to the next one.
    Newline,
    /// Store this byte at `index`. `wrap` means it filled the row, so
    /// draw that row and move on before the next byte.
    Glyph { index: usize, wrap: bool },
}

/// Advance `cursor` by one console byte. `cols` is the row width. `cap`
/// is the line buffer. A zero `cols` never wraps.
///
/// On `Glyph { wrap: true }` the caller draws the row and clears the
/// column, the same as a `Newline`. `col` here stays at the filled width
/// so that draw still has its length. The next byte must be fed with
/// `col == 0`.
#[allow(dead_code)]
pub fn feed_row(cursor: &mut RowCursor, byte: u8, cols: usize, cap: usize) -> RowStep {
    if byte == b'\r' {
        return RowStep::Skip;
    }
    if byte == b'\n' {
        let advance = !cursor.wrapped;
        cursor.wrapped = false;
        if advance {
            RowStep::Newline
        } else {
            RowStep::Skip
        }
    } else {
        cursor.wrapped = false;
        let index = cursor.col;
        if cursor.col < cap {
            cursor.col += 1;
        }
        let wrap = cols > 0 && cursor.col >= cols;
        if wrap {
            cursor.wrapped = true;
        }
        RowStep::Glyph { index, wrap }
    }
}

#[cfg(test)]
mod tests {
    use super::{feed_row, trim_log_ending, RowCursor, RowStep};

    #[test]
    fn no_newline_is_unchanged() {
        assert_eq!(trim_log_ending(b"hello from el0"), b"hello from el0");
    }

    #[test]
    fn trailing_lf_is_dropped() {
        assert_eq!(trim_log_ending(b"block start\n"), b"block start");
    }

    #[test]
    fn trailing_crlf_is_one_ending() {
        assert_eq!(trim_log_ending(b"block start\r\n"), b"block start");
    }

    #[test]
    fn empty_string_stays_empty() {
        assert_eq!(trim_log_ending(b""), b"");
    }

    #[test]
    fn only_lf_becomes_empty() {
        assert_eq!(trim_log_ending(b"\n"), b"");
    }

    #[test]
    fn only_crlf_becomes_empty() {
        assert_eq!(trim_log_ending(b"\r\n"), b"");
    }

    #[test]
    fn a_newline_in_the_middle_stays() {
        assert_eq!(trim_log_ending(b"a\nb"), b"a\nb");
        assert_eq!(trim_log_ending(b"a\nb\n"), b"a\nb");
        assert_eq!(trim_log_ending(b"a\r\nb\r\n"), b"a\r\nb");
    }

    #[test]
    fn a_second_trailing_newline_is_kept() {
        assert_eq!(trim_log_ending(b"hello\n\n"), b"hello\n");
    }

    #[test]
    fn a_bare_cr_is_not_a_line_ending() {
        assert_eq!(trim_log_ending(b"hello\r"), b"hello\r");
    }

    fn rows_of(text: &[u8], cols: usize) -> Vec<Vec<u8>> {
        let mut cursor = RowCursor {
            col: 0,
            wrapped: false,
        };
        let mut done = Vec::new();
        let mut line = Vec::new();
        for &byte in text {
            match feed_row(&mut cursor, byte, cols, 240) {
                RowStep::Skip => {}
                RowStep::Newline => {
                    done.push(core::mem::take(&mut line));
                    // flush_line clears the column after drawing.
                    cursor.col = 0;
                }
                RowStep::Glyph { index, wrap } => {
                    if index == line.len() && index < 240 {
                        line.push(byte);
                    }
                    if wrap {
                        done.push(core::mem::take(&mut line));
                        cursor.col = 0;
                    }
                }
            }
        }
        if !line.is_empty() {
            done.push(line);
        }
        done
    }

    #[test]
    fn a_short_line_is_one_row() {
        let rows = rows_of(b"user: block start\r\n", 80);
        assert_eq!(rows, vec![b"user: block start".to_vec()]);
    }

    #[test]
    fn a_full_row_plus_newline_is_not_a_blank_row() {
        let mut text = b"user: ".to_vec();
        text.extend(core::iter::repeat(b'u').take(74));
        assert_eq!(text.len(), 80);
        text.extend_from_slice(b"\r\n");
        let rows = rows_of(&text, 80);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].len(), 80);
    }

    #[test]
    fn a_full_row_and_a_further_newline_leaves_one_blank() {
        let mut text = vec![b'a'; 80];
        text.extend_from_slice(b"\n\n");
        let rows = rows_of(&text, 80);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].len(), 80);
        assert!(rows[1].is_empty());
    }

    #[test]
    fn one_past_the_row_wraps_then_the_newline_ends_the_tail() {
        let mut text = vec![b'a'; 81];
        text.extend_from_slice(b"\n");
        let rows = rows_of(&text, 80);
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].len(), 80);
        assert_eq!(rows[1], b"a");
    }
}
