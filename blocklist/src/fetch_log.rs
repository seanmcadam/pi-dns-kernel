//! Lines the block downloader prints after one list fetch.
//!
//! The kernel logger keeps 80 bytes per record (`kernel/src/logger.rs`
//! `CAP`) and drops the rest with no marker. The LOG syscall does not use
//! that queue. It accepts at most 128 bytes, then writes `user: ` and those
//! bytes on one console line. The prefix is outside the 128-byte copy and
//! outside the logger slot, and it is inside the 80-column console row
//! (`user: ` is printed before the text). Each line therefore carries at
//! most [`TEXT_MAX`] bytes of text, then a newline, so the row the operator
//! reads still fits.

/// `kernel/src/logger.rs` `CAP`, and the column count of a 640-wide console.
pub const LOGGER_CAP: usize = 80;
/// What `sys_log` prints in front of the caller's bytes.
pub const USER_PREFIX: &str = "user: ";
/// Caller text, not counting the trailing newline.
pub const TEXT_MAX: usize = LOGGER_CAP - USER_PREFIX.len();

const _: () = assert!(USER_PREFIX.len() + TEXT_MAX == LOGGER_CAP);
// "), retry " + twenty digits + "s:". The header fallback copies into this.
const SUFFIX_MAX: usize = "), retry ".len() + 20 + "s:".len();

/// `reason` is `None` after a fetch that committed. Otherwise it is the
/// downloader's existing label (`url`, `host`, `disk`, …). `retry_secs` is
/// the hold the caller will actually wait, in seconds.
pub fn write_fetch_log(
    url: &str,
    reason: Option<&str>,
    retry_secs: u64,
    mut emit: impl FnMut(&str),
) {
    let mut buf = [0u8; TEXT_MAX + 1];
    match reason {
        Some(reason) => {
            if let Some(n) = try_fail_line(&mut buf, url, reason, retry_secs) {
                finish(&mut buf, n, &mut emit);
            } else {
                emit_fail_header(reason, retry_secs, &mut buf, &mut emit);
                emit_chunks(url, &mut buf, &mut emit);
            }
        }
        None => {
            if let Some(n) = try_ok_line(&mut buf, url) {
                finish(&mut buf, n, &mut emit);
            } else if let Some(n) = copy_at(&mut buf, 0, "block fetched:") {
                finish(&mut buf, n, &mut emit);
                emit_chunks(url, &mut buf, &mut emit);
            }
        }
    }
}

fn try_ok_line(buf: &mut [u8], url: &str) -> Option<usize> {
    let n = copy_at(buf, 0, "block fetched: ")?;
    copy_at(buf, n, url)
}

fn try_fail_line(buf: &mut [u8], url: &str, reason: &str, retry_secs: u64) -> Option<usize> {
    let mut n = copy_at(buf, 0, "block fetch failed: ")?;
    n = copy_at(buf, n, url)?;
    n = copy_at(buf, n, " (")?;
    n = copy_at(buf, n, reason)?;
    n = copy_at(buf, n, "), retry ")?;
    n = copy_dec(buf, n, retry_secs)?;
    copy_at(buf, n, "s")
}

fn emit_fail_header(reason: &str, retry_secs: u64, buf: &mut [u8], emit: &mut impl FnMut(&str)) {
    if let Some(n) = try_fail_header(buf, reason, retry_secs) {
        finish(buf, n, emit);
        return;
    }
    // The reason or the digit run did not fit beside the fixed words.
    // The pieces are still the whole header; nothing is dropped.
    emit_chunks("block fetch failed (", buf, emit);
    emit_chunks(reason, buf, emit);
    let mut suffix = [0u8; SUFFIX_MAX];
    let mut n = copy_into(&mut suffix, 0, "), retry ");
    n = copy_dec_into(&mut suffix, n, retry_secs);
    n = copy_into(&mut suffix, n, "s:");
    if let Ok(text) = core::str::from_utf8(&suffix[..n]) {
        emit_chunks(text, buf, emit);
    }
}

fn try_fail_header(buf: &mut [u8], reason: &str, retry_secs: u64) -> Option<usize> {
    let mut n = copy_at(buf, 0, "block fetch failed (")?;
    n = copy_at(buf, n, reason)?;
    n = copy_at(buf, n, "), retry ")?;
    n = copy_dec(buf, n, retry_secs)?;
    copy_at(buf, n, "s:")
}

fn emit_chunks(text: &str, buf: &mut [u8], emit: &mut impl FnMut(&str)) {
    let mut rest = text;
    while !rest.is_empty() {
        let n = fit(rest, TEXT_MAX);
        if n == 0 {
            break;
        }
        let (head, tail) = rest.split_at(n);
        if let Some(wrote) = copy_at(buf, 0, head) {
            finish(buf, wrote, emit);
        }
        rest = tail;
    }
}

fn finish(buf: &mut [u8], n: usize, emit: &mut impl FnMut(&str)) {
    if n >= buf.len() {
        return;
    }
    buf[n] = b'\n';
    if let Ok(line) = core::str::from_utf8(&buf[..=n]) {
        emit(line);
    }
}

/// Copy `text` if `n + text` still fits in [`TEXT_MAX`].
fn copy_at(buf: &mut [u8], n: usize, text: &str) -> Option<usize> {
    let bytes = text.as_bytes();
    let end = n.checked_add(bytes.len())?;
    if end > TEXT_MAX || end > buf.len() {
        return None;
    }
    buf[n..end].copy_from_slice(bytes);
    Some(end)
}

fn copy_dec(buf: &mut [u8], n: usize, value: u64) -> Option<usize> {
    let mut tmp = [0u8; 20];
    let wrote = minfmt::push_dec(&mut tmp, 0, value);
    let end = n.checked_add(wrote)?;
    if end > TEXT_MAX || end > buf.len() {
        return None;
    }
    buf[n..end].copy_from_slice(&tmp[..wrote]);
    Some(end)
}

fn copy_into(buf: &mut [u8], n: usize, text: &str) -> usize {
    if n >= buf.len() {
        return n;
    }
    let bytes = text.as_bytes();
    let take = bytes.len().min(buf.len() - n);
    buf[n..n + take].copy_from_slice(&bytes[..take]);
    n + take
}

fn copy_dec_into(buf: &mut [u8], n: usize, value: u64) -> usize {
    if n >= buf.len() {
        return n;
    }
    let mut tmp = [0u8; 20];
    let wrote = minfmt::push_dec(&mut tmp, 0, value);
    let take = wrote.min(buf.len() - n);
    buf[n..n + take].copy_from_slice(&tmp[..take]);
    n + take
}

/// One line for a download-now request. `all` is every enabled list.
/// A single list prints its URL with the query string removed. The text
/// fits in [`TEXT_MAX`], so `user: ` plus the text fits the logger cap.
pub fn write_download_now(all: bool, url: &str, mut emit: impl FnMut(&str)) {
    let mut buf = [0u8; TEXT_MAX + 1];
    let Some(n) = download_now_text(&mut buf, all, url) else {
        return;
    };
    finish(&mut buf, n, &mut emit);
}

fn download_now_text(buf: &mut [u8], all: bool, url: &str) -> Option<usize> {
    if all {
        return copy_at(buf, 0, "block download now: all");
    }
    let shown = url.split_once('?').map(|(head, _)| head).unwrap_or(url);
    let n = copy_at(buf, 0, "block download now: ")?;
    let room = TEXT_MAX.saturating_sub(n);
    let take = fit(shown, room);
    copy_at(buf, n, &shown[..take])
}

/// How many bytes of `text` fit in `max` without cutting a character.
fn fit(text: &str, max: usize) -> usize {
    if max == 0 || text.is_empty() {
        return 0;
    }
    if text.len() <= max {
        return text.len();
    }
    let mut n = max;
    while n > 0 && !text.is_char_boundary(n) {
        n -= 1;
    }
    if n > 0 {
        return n;
    }
    match text.chars().next() {
        Some(ch) => ch.len_utf8(),
        None => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::String;
    use alloc::vec::Vec;

    const SHORT: &str = "https://example.com/hosts.txt";
    const LONG: &str = "https://raw.githubusercontent.com/hagezi/dns-blocklists/refs/heads/main/adblock/ultimate.txt";

    fn collect(url: &str, reason: Option<&str>, retry_secs: u64) -> Vec<String> {
        let mut lines = Vec::new();
        write_fetch_log(url, reason, retry_secs, |line| {
            lines.push(String::from(line));
        });
        lines
    }

    fn assert_fits(lines: &[String]) {
        assert!(!lines.is_empty());
        for line in lines {
            assert!(line.ends_with('\n'), "{line:?}");
            assert_eq!(line.matches('\n').count(), 1, "{line:?}");
            let text = &line[..line.len() - 1];
            assert!(text.len() <= TEXT_MAX, "{} > {TEXT_MAX}", text.len());
            assert!(USER_PREFIX.len() + text.len() <= LOGGER_CAP);
            assert!(line.len() <= 128, "LOG syscall rejects more than 128 bytes");
        }
    }

    fn joined_url(lines: &[String]) -> String {
        let mut url = String::new();
        for line in lines.iter().skip(1) {
            url.push_str(&line[..line.len() - 1]);
        }
        url
    }

    #[test]
    fn short_url_failure_is_one_line() {
        let lines = collect(SHORT, Some("size"), 60);
        assert_eq!(lines.len(), 1);
        assert_eq!(
            lines[0],
            "block fetch failed: https://example.com/hosts.txt (size), retry 60s\n"
        );
        assert_fits(&lines);
    }

    #[test]
    fn short_url_success_is_one_line() {
        let lines = collect(SHORT, None, 60);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0], "block fetched: https://example.com/hosts.txt\n");
        assert_fits(&lines);
    }

    #[test]
    fn long_url_failure_splits_and_rejoins() {
        assert!(LONG.len() > TEXT_MAX);
        let lines = collect(LONG, Some("size"), 60);
        assert!(lines.len() > 1);
        assert_eq!(lines[0], "block fetch failed (size), retry 60s:\n");
        assert_fits(&lines);
        assert_eq!(joined_url(&lines), LONG);
        for line in lines.iter().skip(1) {
            assert!(line.len() - 1 <= TEXT_MAX);
        }
    }

    #[test]
    fn long_url_success_splits_and_rejoins() {
        let lines = collect(LONG, None, 60);
        assert!(lines.len() > 1);
        assert_eq!(lines[0], "block fetched:\n");
        assert_fits(&lines);
        assert_eq!(joined_url(&lines), LONG);
    }

    #[test]
    fn retry_seconds_come_from_the_caller() {
        let lines = collect(SHORT, Some("dns"), 7);
        assert_eq!(
            lines,
            vec!["block fetch failed: https://example.com/hosts.txt (dns), retry 7s\n"]
        );
    }

    #[test]
    fn failure_at_the_cap_stays_one_line_and_one_past_splits() {
        let reason = "io";
        let fixed = "block fetch failed: ".len()
            + " (".len()
            + reason.len()
            + "), retry ".len()
            + "60".len()
            + "s".len();
        assert!(fixed < TEXT_MAX);
        let fit_url = "u".repeat(TEXT_MAX - fixed);
        let one = collect(&fit_url, Some(reason), 60);
        assert_eq!(one.len(), 1);
        assert_fits(&one);
        assert!(one[0].contains(&fit_url));
        assert!(one[0].ends_with('\n'));

        let over = "u".repeat(TEXT_MAX - fixed + 1);
        let many = collect(&over, Some(reason), 60);
        assert!(many.len() > 1);
        assert_fits(&many);
        assert_eq!(joined_url(&many), over);
        assert_eq!(many[0], "block fetch failed (io), retry 60s:\n");
    }

    #[test]
    fn download_now_is_one_line_and_drops_the_query() {
        let mut lines = Vec::new();
        write_download_now(true, "http://example.com/a?x=1", |line| {
            lines.push(String::from(line));
        });
        assert_eq!(lines, vec!["block download now: all\n"]);
        assert_fits(&lines);

        lines.clear();
        let url = "http://10.0.2.2:18110/a.txt?x=1&y=2";
        write_download_now(false, url, |line| lines.push(String::from(line)));
        assert_eq!(lines.len(), 1);
        assert_eq!(
            lines[0],
            "block download now: http://10.0.2.2:18110/a.txt\n"
        );
        assert!(!lines[0].contains('?'));
        assert_fits(&lines);

        let long = format!("http://example.com/{}?secret=1", "p".repeat(200));
        lines.clear();
        write_download_now(false, &long, |line| lines.push(String::from(line)));
        assert_eq!(lines.len(), 1);
        assert!(!lines[0].contains('?'));
        assert!(!lines[0].contains("secret"));
        assert!(lines[0].starts_with("block download now: http://example.com/"));
        assert_fits(&lines);
    }

    #[test]
    fn a_long_reason_is_not_cut() {
        let reason = "r".repeat(80);
        let lines = collect(SHORT, Some(&reason), 60);
        assert_fits(&lines);
        let mut all = String::new();
        for line in &lines {
            all.push_str(&line[..line.len() - 1]);
        }
        assert!(all.contains(&reason));
        assert!(all.contains(SHORT));
        assert!(all.contains("retry 60s"));
    }
}
