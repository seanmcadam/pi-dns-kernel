//! Packed block-status blob copied by syscall 80 op 4.
//!
//! The HTTP task reads this blob and writes `/status` `block_urls`. The
//! layout is a 48-byte header, then one record per enabled list:
//! 12-byte file name, url length, error length, two unused bytes, entry
//! count, mtime, next due, then the URL and the error text.

/// Header before the first row. Byte 40 is the row count.
pub const HEADER: usize = 48;
/// Fixed bytes at the start of one row, before the URL and the error.
pub const ROW_FIXED: usize = 36;
pub const NAME_LEN: usize = 12;
pub const URL_LEN: usize = 160;
pub const ERR_LEN: usize = 48;
/// Longest packed row: fixed prefix plus a max URL and a max error.
pub const ROW_MAX: usize = ROW_FIXED + URL_LEN + ERR_LEN;
/// Old syscall and HTTP buffers. Eight max-length rows fill this.
pub const LEGACY_BUF: usize = 2048;
/// Buffer that holds every list [`crate::LIST_CAP`] allows.
pub const BLOB_MAX: usize = HEADER + crate::LIST_CAP * ROW_MAX;

/// One enabled list as the status blob stores it.
pub struct Row<'a> {
    pub name: &'a [u8],
    pub url: &'a [u8],
    pub err: &'a [u8],
    pub entries: u32,
    pub mtime: i64,
    pub next: i64,
}

/// Append one row at `*n`. `false` means the row does not fit, and `*n`
/// is left where it was.
pub fn append_row(out: &mut [u8], n: &mut usize, row: &Row<'_>) -> bool {
    if row.url.is_empty() || row.url.len() > URL_LEN || row.err.len() > ERR_LEN {
        return false;
    }
    let name_len = row.name.len().min(NAME_LEN);
    let need = ROW_FIXED + row.url.len() + row.err.len();
    if *n < HEADER || out.len() < *n + need {
        return false;
    }
    let start = *n;
    out[start..start + NAME_LEN].fill(0);
    out[start..start + name_len].copy_from_slice(&row.name[..name_len]);
    out[start + 12] = row.url.len() as u8;
    out[start + 13] = row.err.len() as u8;
    out[start + 16..start + 20].copy_from_slice(&row.entries.to_le_bytes());
    out[start + 20..start + 28].copy_from_slice(&row.mtime.to_le_bytes());
    out[start + 28..start + 36].copy_from_slice(&row.next.to_le_bytes());
    let mut at = start + ROW_FIXED;
    out[at..at + row.url.len()].copy_from_slice(row.url);
    at += row.url.len();
    out[at..at + row.err.len()].copy_from_slice(row.err);
    *n = at + row.err.len();
    true
}

/// Rows the blob claims, or 0 when the header is short.
pub fn row_count(buf: &[u8]) -> usize {
    if buf.len() < HEADER {
        0
    } else {
        buf[40] as usize
    }
}

/// Walk packed rows. Stops at the first short record. Returns how many
/// complete rows were visited.
pub fn walk_rows(buf: &[u8], mut visit: impl FnMut(&Row<'_>)) -> usize {
    let want = row_count(buf);
    let mut n = HEADER;
    let mut seen = 0;
    while seen < want && n + ROW_FIXED <= buf.len() {
        let ul = buf[n + 12] as usize;
        let el = buf[n + 13] as usize;
        let entries = u32::from_le_bytes(buf[n + 16..n + 20].try_into().unwrap_or([0; 4]));
        let mtime = i64::from_le_bytes(buf[n + 20..n + 28].try_into().unwrap_or([0; 8]));
        let next = i64::from_le_bytes(buf[n + 28..n + 36].try_into().unwrap_or([0; 8]));
        let name = &buf[n..n + NAME_LEN];
        n += ROW_FIXED;
        if n + ul + el > buf.len() {
            break;
        }
        let url = &buf[n..n + ul];
        n += ul;
        let err = &buf[n..n + el];
        n += el;
        visit(&Row {
            name,
            url,
            err,
            entries,
            mtime,
            next,
        });
        seen += 1;
    }
    seen
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LIST_CAP, URL_MAX};

    fn max_url(index: usize) -> std::string::String {
        let mut url = std::format!("https://example.com/list{index:02}/");
        while url.len() < URL_LEN {
            url.push('a');
        }
        url.truncate(URL_LEN);
        url
    }

    fn pack(n: usize, url_len: usize, err_len: usize, cap: usize) -> (std::vec::Vec<u8>, usize) {
        let mut out = std::vec![0u8; cap];
        let mut at = HEADER;
        let mut count = 0u8;
        for index in 0..n {
            if count as usize >= crate::LIST_CAP {
                break;
            }
            let mut url = max_url(index);
            url.truncate(url_len.max(8));
            let err = std::vec![b'e'; err_len];
            let name = std::format!("{index:08x}");
            let row = Row {
                name: name.as_bytes(),
                url: url.as_bytes(),
                err: &err,
                entries: index as u32 + 1,
                mtime: 1_700_000_000 + index as i64,
                next: 1_700_086_400 + index as i64,
            };
            if !append_row(&mut out, &mut at, &row) {
                break;
            }
            count += 1;
        }
        out[40] = count;
        out.truncate(at);
        (out, count as usize)
    }

    #[test]
    fn status_blob_keeps_every_configured_list() {
        assert_eq!(URL_MAX, LIST_CAP);
        assert_eq!(BLOB_MAX, HEADER + LIST_CAP * ROW_MAX);
        assert!(BLOB_MAX > LEGACY_BUF);
        for n in [0usize, 1, 8, 9, 50, LIST_CAP] {
            let (blob, packed) = pack(n, URL_LEN, ERR_LEN, BLOB_MAX);
            assert_eq!(packed, n, "packed {n}");
            assert_eq!(row_count(&blob), n);
            let mut seen = 0usize;
            let walked = walk_rows(&blob, |row| {
                assert_eq!(row.url.len(), URL_LEN);
                assert_eq!(row.err.len(), ERR_LEN);
                assert_eq!(row.entries, seen as u32 + 1);
                seen += 1;
            });
            assert_eq!(walked, n);
            assert_eq!(seen, n);
            if n > 8 {
                assert!(
                    blob.len() > LEGACY_BUF,
                    "n {n} packed {} fits the old 2048-byte buffer",
                    blob.len()
                );
                let (cut, cut_n) = pack(n, URL_LEN, ERR_LEN, LEGACY_BUF);
                assert!(cut_n < n, "legacy buffer held {cut_n} of {n}");
                assert!(cut.len() <= LEGACY_BUF);
            }
        }
    }

    #[test]
    fn short_rows_still_stop_at_the_list_cap() {
        let (blob, packed) = pack(LIST_CAP + 3, 24, 0, BLOB_MAX);
        assert_eq!(packed, LIST_CAP);
        let mut seen = 0usize;
        assert_eq!(
            walk_rows(&blob, |_| {
                seen += 1;
            }),
            LIST_CAP
        );
        assert_eq!(seen, LIST_CAP);
        let mut out = [0u8; HEADER];
        let mut at = HEADER;
        let row = Row {
            name: b"00000000",
            url: b"https://x",
            err: b"",
            entries: 1,
            mtime: 0,
            next: 0,
        };
        assert!(!append_row(&mut out, &mut at, &row));
        let empty = Row {
            name: b"00000000",
            url: b"",
            err: b"",
            entries: 0,
            mtime: 0,
            next: 0,
        };
        let mut wide = [0u8; BLOB_MAX];
        let mut at = HEADER;
        assert!(!append_row(&mut wide, &mut at, &empty));
        let long_url = [b'a'; URL_LEN + 1];
        let long = Row {
            name: b"00000000",
            url: &long_url,
            err: b"",
            entries: 0,
            mtime: 0,
            next: 0,
        };
        assert!(!append_row(&mut wide, &mut at, &long));
        let long_err = [b'e'; ERR_LEN + 1];
        let bad_err = Row {
            name: b"00000000",
            url: b"https://x",
            err: &long_err,
            entries: 0,
            mtime: 0,
            next: 0,
        };
        assert!(!append_row(&mut wide, &mut at, &bad_err));
        let mut early = HEADER - 1;
        assert!(!append_row(&mut wide, &mut early, &row));
        assert_eq!(row_count(&[]), 0);
        let mut short = [0u8; HEADER + ROW_FIXED];
        short[40] = 1;
        short[HEADER + 12] = 8;
        let mut hit = false;
        assert_eq!(
            walk_rows(&short, |_| {
                hit = true;
            }),
            0
        );
        assert!(!hit);
    }
}
