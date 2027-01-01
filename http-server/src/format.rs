//! Output formatters for the EL0 HTTP pages.
//!
//! These helpers only transform bytes the HTTP task already fetched.
//! Syscalls, CSRF, routing, and sockets stay in EL0.

#[cfg(not(feature = "std"))]
use alloc::{
    format,
    string::{String, ToString},
    vec::Vec,
};

/// JSON string contents for a status field. Quotes and backslashes are
/// escaped. Bytes outside printable ASCII, including controls and DEL, are
/// dropped so a packed blob cannot break the document.
pub fn json_escape(bytes: &[u8]) -> String {
    let mut out = String::new();
    for byte in bytes {
        match byte {
            b'"' | b'\\' => {
                out.push('\\');
                out.push(*byte as char);
            }
            0x20..=0x7e => out.push(*byte as char),
            _ => {}
        }
    }
    out
}

/// HTML text and double-quoted attributes. `&`, `<`, `>`, and `"` become
/// entities. Apostrophe stays, matching the pages that already emit it.
pub fn html_escape(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            _ => out.push(ch),
        }
    }
    out
}

/// State byte of the packed block-status blob.
pub fn block_state_name(state: u8) -> &'static str {
    match state {
        1 => "loading",
        2 => "up",
        _ => "down",
    }
}

/// Codes match `blocklist::compact`. Reported words: 1 reading cached lists,
/// 2 preparing to sort, 3 sorting, 4 removing duplicates, 5 finishing.
/// Any other code is not a stage.
pub fn block_stage_name(code: u8) -> &'static str {
    match code {
        1 => "reading cached lists",
        2 => "preparing to sort",
        3 => "sorting",
        4 => "removing duplicates",
        5 => "finishing",
        _ => "",
    }
}

/// Stage name and percent while `buf[0]` is loading. Both are empty once
/// the rebuild has finished, even if the stage bytes were not cleared.
pub fn block_progress(buf: &[u8]) -> (&'static str, u8) {
    if buf.first().copied().unwrap_or(0) != 1 {
        return ("", 0);
    }
    let name = block_stage_name(buf.get(1).copied().unwrap_or(0));
    if name.is_empty() {
        return ("", 0);
    }
    let percent = buf.get(2).copied().unwrap_or(0).min(100);
    (name, percent)
}

fn copy_le<const N: usize>(buf: &[u8], at: usize) -> [u8; N] {
    let mut bytes = [0u8; N];
    if at < buf.len() {
        let take = (buf.len() - at).min(N);
        bytes[..take].copy_from_slice(&buf[at..at + take]);
    }
    bytes
}

/// Packed block-status blob as `/json/block` or the `/status` fragment.
///
/// `fragment` omits the surrounding braces so the status document can
/// splice the fields in. `fetch_word` and `row_fetch` come from the
/// fetch-slot syscall; this function does not read the card or the slot.
/// A short blob is treated as zeros for the missing header bytes, and
/// row walking stops at the first truncated record.
pub fn block_status_json(
    buf: &[u8],
    fragment: bool,
    fetch_word: &str,
    mut row_fetch: impl FnMut(&str) -> &'static str,
) -> String {
    let state = block_state_name(buf.first().copied().unwrap_or(0));
    let (stage, percent) = block_progress(buf);
    let domains = u64::from_le_bytes(copy_le(buf, 8));
    let queries = u64::from_le_bytes(copy_le(buf, 16));
    let used = u64::from_le_bytes(copy_le(buf, 24));
    let size = u64::from_le_bytes(copy_le(buf, 32));
    let count = buf.get(40).copied().unwrap_or(0) as usize;
    let mut urls = String::from("[");
    let mut n = 48;
    let mut seen = 0;
    while seen < count && n + 36 <= buf.len() {
        let name = json_escape(&buf[n..n + 12]);
        let ul = buf[n + 12] as usize;
        let el = buf[n + 13] as usize;
        let entries = u32::from_le_bytes(copy_le(buf, n + 16));
        let mtime = i64::from_le_bytes(copy_le(buf, n + 20));
        let next = i64::from_le_bytes(copy_le(buf, n + 28));
        n += 36;
        if n + ul + el > buf.len() {
            break;
        }
        let raw_url = core::str::from_utf8(&buf[n..n + ul]).unwrap_or("");
        let fetch_label = row_fetch(raw_url);
        let url = json_escape(raw_url.as_bytes());
        n += ul;
        let err = json_escape(&buf[n..n + el]);
        n += el;
        if seen > 0 {
            urls.push(',');
        }
        urls.push_str(&format!(
            r#"{{"name":"{}","url":"{}","entries":{},"mtime":{},"next":{},"error":"{}","fetch":"{}"}}"#,
            name.trim_end_matches('\u{0}'),
            url,
            entries,
            mtime,
            next,
            err,
            fetch_label
        ));
        seen += 1;
    }
    urls.push(']');
    let body = format!(
        r#""block_state":"{}","block_stage":"{}","block_percent":{},"block_domains":{},"block_queries":{},"block_used":{},"block_size":{},"block_urls":{},"block_fetch":"{}""#,
        state, stage, percent, domains, queries, used, size, urls, fetch_word
    );
    if fragment {
        body
    } else {
        format!("{{{body}}}")
    }
}

/// One SD inventory row. Category and name are the tokens the kernel wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdRow {
    pub category: String,
    pub name: String,
    pub size: u32,
}

/// Parsed SD inventory text. `busy` is true only for `busy 1`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SdInventory {
    pub busy: bool,
    pub crash: u32,
    pub rows: Vec<SdRow>,
}

/// Parse the inventory text from syscall 88. Unknown lines become rows
/// when they have a category and a name. A missing or overflowing size
/// is stored as 0. `str::lines` accepts CRLF.
pub fn parse_sd_inventory(text: &str) -> SdInventory {
    let mut busy = false;
    let mut crash = 0u32;
    let mut rows = Vec::new();
    for line in text.lines() {
        let mut parts = line.split(' ');
        let Some(first) = parts.next() else {
            continue;
        };
        if first == "busy" {
            busy = parts.next() == Some("1");
            continue;
        }
        if first == "crash" {
            let _ = parts.next();
            crash = parts.next().and_then(|n| n.parse().ok()).unwrap_or(0);
            continue;
        }
        let Some(name) = parts.next() else {
            continue;
        };
        let size = parts.next().and_then(|n| n.parse().ok()).unwrap_or(0);
        rows.push(SdRow {
            category: String::from(first),
            name: String::from(name),
            size,
        });
    }
    SdInventory { busy, crash, rows }
}

fn sd_totals(rows: &[SdRow]) -> (u32, u32, u32) {
    let mut scratch = 0u32;
    let mut orphan = 0u32;
    let mut oldlog = 0u32;
    for row in rows {
        match row.category.as_str() {
            "scratch" => scratch = scratch.saturating_add(row.size),
            "orphan" => orphan = orphan.saturating_add(row.size),
            "oldlog" => oldlog = oldlog.saturating_add(row.size),
            _ => {}
        }
    }
    (scratch, orphan, oldlog)
}

/// Escape `"` and `\` in an SD JSON field. Other characters, including
/// UTF-8, stay as they were so a normal inventory stays byte-identical.
fn json_escape_sd(text: &str) -> String {
    let mut out = String::new();
    for ch in text.chars() {
        if ch == '"' || ch == '\\' {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// `/sd?format=json` body, including the trailing newline.
pub fn sd_inventory_json(inv: &SdInventory) -> String {
    let mut files = String::from("[");
    for (i, row) in inv.rows.iter().enumerate() {
        if i > 0 {
            files.push(',');
        }
        files.push_str(&format!(
            "{{\"category\":\"{}\",\"name\":\"{}\",\"size\":{}}}",
            json_escape_sd(&row.category),
            json_escape_sd(&row.name),
            row.size
        ));
    }
    files.push(']');
    let (scratch, orphan, oldlog) = sd_totals(&inv.rows);
    format!(
        "{{\"busy\":{},\"crash_count\":{},\"files\":{},\"totals\":{{\"scratch\":{},\"orphan\":{},\"oldlog\":{}}}}}\n",
        inv.busy, inv.crash, files, scratch, orphan, oldlog
    )
}

/// One category table, or the empty-state paragraph.
pub fn sd_table(category: &str, title: &str, rows: &[SdRow]) -> String {
    let mut total = 0u32;
    let mut body = String::new();
    for row in rows {
        if row.category != category {
            continue;
        }
        total = total.saturating_add(row.size);
        body.push_str(&format!(
            "<tr><td>{}</td><td>{}</td></tr>",
            html_escape(&row.name),
            row.size
        ));
    }
    if body.is_empty() {
        return format!("<h2>{title}</h2><p>None. Total 0 bytes.</p>");
    }
    format!(
        "<h2>{title}</h2><table><tr><th>Name</th><th>Size</th></tr>{body}\
<tr><td>Total</td><td>{total}</td></tr></table>"
    )
}

/// SD files page. `token` is the CSRF value already fetched by EL0.
pub fn sd_inventory_html(inv: &SdInventory, token: &str) -> String {
    let banner = if inv.busy {
        "<p><strong>Cleanup is paused</strong> while firmware, the block list, or a network change is writing the card.</p>"
    } else {
        ""
    };
    let mut tables = String::new();
    for (category, title) in [
        ("scratch", "Scratch files"),
        ("orphan", "Orphan block-list caches"),
        ("oldlog", "Old log archives"),
        ("protected", "Protected"),
        ("unknown", "Unknown"),
    ] {
        tables.push_str(&sd_table(category, title, &inv.rows));
    }
    format!(
        "<!DOCTYPE html><html><head><meta charset=\"utf-8\"><title>SD card files</title></head><body>\
<h1>SD card files</h1>\
{banner}\
<p>Crash logs: {crash} file(s) in <code>CRASH/</code>. \
<a href=\"/crash/list\">Crash list</a> · clear them from the <a href=\"/status\">status</a> page \
(<code>POST /crash/clear</code>).</p>\
{tables}\
<h2>Clean scratch and orphan caches</h2>\
<form method=\"POST\" action=\"/sd/clean\" onsubmit=\"return confirm('Delete scratch files and orphan caches?');\">\
<input type=\"hidden\" name=\"csrf\" value=\"{token}\">\
<label><input type=\"checkbox\" name=\"category\" value=\"scratch\" checked> Scratch</label> \
<label><input type=\"checkbox\" name=\"category\" value=\"orphan\" checked> Orphan caches</label><br>\
<label><input type=\"checkbox\" name=\"confirm\" value=\"clean\" required> Confirm clean</label> \
<button type=\"submit\">Clean selected</button>\
</form>\
<h2>Clean old log archives</h2>\
<form method=\"POST\" action=\"/sd/clean\" onsubmit=\"return confirm('Delete log archives above the configured count?');\">\
<input type=\"hidden\" name=\"csrf\" value=\"{token}\">\
<input type=\"hidden\" name=\"category\" value=\"oldlog\">\
<label><input type=\"checkbox\" name=\"confirm\" value=\"logs\" required> Confirm delete old log archives</label> \
<button type=\"submit\">Clean old log archives</button>\
</form>\
<p><a href=\"/\">Home</a></p>\
</body></html>",
        crash = inv.crash
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIST_CAP: usize = 64;

    fn idle_fetch(_: &str) -> &'static str {
        "idle"
    }

    fn header(state: u8, stage: u8, percent: u8, count: u8) -> Vec<u8> {
        let mut buf = vec![0u8; 48];
        buf[0] = state;
        buf[1] = stage;
        buf[2] = percent;
        buf[40] = count;
        buf
    }

    fn push_row(
        buf: &mut Vec<u8>,
        name: &[u8],
        url: &[u8],
        err: &[u8],
        entries: u32,
        mtime: i64,
        next: i64,
    ) {
        let mut name12 = [0u8; 12];
        let n = name.len().min(12);
        name12[..n].copy_from_slice(&name[..n]);
        buf.extend_from_slice(&name12);
        buf.push(url.len() as u8);
        buf.push(err.len() as u8);
        buf.extend_from_slice(&[0, 0]);
        buf.extend_from_slice(&entries.to_le_bytes());
        buf.extend_from_slice(&mtime.to_le_bytes());
        buf.extend_from_slice(&next.to_le_bytes());
        buf.extend_from_slice(url);
        buf.extend_from_slice(err);
    }

    #[test]
    fn json_escape_covers_quotes_controls_and_utf8() {
        assert_eq!(json_escape(b""), "");
        assert_eq!(json_escape(b"abc"), "abc");
        assert_eq!(json_escape(br#"a"b\c"#), r#"a\"b\\c"#);
        assert_eq!(json_escape(b"a\nb\tc"), "abc");
        assert_eq!(json_escape(&[0x00, 0x1f, b'x', 0x7f]), "x");
        assert_eq!(json_escape("café".as_bytes()), "caf");
        assert_eq!(json_escape("<>&'\"".as_bytes()), r#"<>&'\""#);
    }

    #[test]
    fn html_escape_covers_markup_quotes_and_utf8() {
        assert_eq!(html_escape(""), "");
        assert_eq!(html_escape("plain"), "plain");
        assert_eq!(html_escape(r#"<>&"'"#), "&lt;&gt;&amp;&quot;'");
        assert_eq!(html_escape("a\\b"), "a\\b");
        assert_eq!(html_escape("\n\t\u{7f}"), "\n\t\u{7f}");
        assert_eq!(html_escape("café"), "café");
    }

    #[test]
    fn block_state_mapping_down() {
        let buf = [0u8; 48];
        let json = block_status_json(&buf, true, "idle", idle_fetch);
        assert!(json.contains(r#""block_state":"down""#));
        assert!(json.contains(r#""block_stage":"""#));
        assert!(json.contains(r#""block_percent":0"#));
    }

    #[test]
    fn block_state_mapping_loading() {
        let mut buf = [0u8; 48];
        buf[0] = 1;
        buf[1] = 1;
        buf[2] = 40;
        let json = block_status_json(&buf, true, "idle", idle_fetch);
        assert!(json.contains(r#""block_state":"loading""#));
        assert!(json.contains(r#""block_stage":"reading cached lists""#));
        assert!(json.contains(r#""block_percent":40"#));
    }

    #[test]
    fn block_state_mapping_up() {
        let mut buf = [0u8; 48];
        buf[0] = 2;
        buf[1] = 2;
        buf[2] = 37;
        let json = block_status_json(&buf, true, "idle", idle_fetch);
        assert!(json.contains(r#""block_state":"up""#));
        assert!(json.contains(r#""block_stage":"""#));
        assert!(json.contains(r#""block_percent":0"#));
        assert!(!json.contains("preparing to sort"));
    }

    #[test]
    fn block_state_mapping_unknown() {
        let mut buf = [0u8; 48];
        buf[0] = 3;
        buf[1] = 4;
        buf[2] = 10;
        let json = block_status_json(&buf, true, "idle", idle_fetch);
        assert!(json.contains(r#""block_state":"down""#));
        assert!(json.contains(r#""block_stage":"""#));
        assert!(json.contains(r#""block_percent":0"#));
    }

    #[test]
    fn block_stage_names() {
        let mut buf = [0u8; 48];
        buf[0] = 1;
        let names = [
            "",
            "reading cached lists",
            "preparing to sort",
            "sorting",
            "removing duplicates",
            "finishing",
        ];
        let mut code = 0u8;
        while (code as usize) < names.len() {
            buf[1] = code;
            buf[2] = 15;
            let json = block_status_json(&buf, false, "idle", idle_fetch);
            if code == 0 {
                assert!(json.contains(r#""block_stage":"""#));
                assert!(json.contains(r#""block_percent":0"#));
            } else {
                let needle = format!(r#""block_stage":"{}""#, names[code as usize]);
                assert!(json.contains(&needle));
                assert!(json.contains(r#""block_percent":15"#));
            }
            code += 1;
        }
        buf[2] = 250;
        buf[1] = 3;
        let json = block_status_json(&buf, true, "idle", idle_fetch);
        assert!(json.contains(r#""block_stage":"sorting""#));
        assert!(json.contains(r#""block_percent":100"#));
        buf[1] = 9;
        let json = block_status_json(&buf, true, "idle", idle_fetch);
        assert!(json.contains(r#""block_stage":"""#));
        assert_eq!(block_stage_name(9), "");
        assert_eq!(block_state_name(1), "loading");
    }

    #[test]
    fn block_status_empty_and_truncated_blobs_do_not_panic() {
        let empty = block_status_json(&[], false, "idle", idle_fetch);
        assert_eq!(
            empty,
            r#"{"block_state":"down","block_stage":"","block_percent":0,"block_domains":0,"block_queries":0,"block_used":0,"block_size":0,"block_urls":[],"block_fetch":"idle"}"#
        );
        let short = block_status_json(&[2, 1, 40], true, "queued", idle_fetch);
        assert!(short.contains(r#""block_state":"up""#));
        assert!(short.contains(r#""block_fetch":"queued""#));
        assert!(short.contains(r#""block_urls":[]"#));
        let mut truncated = header(2, 0, 0, 1);
        truncated.extend_from_slice(&[0u8; 10]);
        let json = block_status_json(&truncated, false, "idle", idle_fetch);
        assert!(json.contains(r#""block_urls":[]"#));
    }

    #[test]
    fn block_status_one_row_fragment_and_full() {
        let mut buf = header(2, 0, 0, 1);
        buf[8..16].copy_from_slice(&7u64.to_le_bytes());
        buf[16..24].copy_from_slice(&3u64.to_le_bytes());
        buf[24..32].copy_from_slice(&11u64.to_le_bytes());
        buf[32..40].copy_from_slice(&22u64.to_le_bytes());
        push_row(
            &mut buf,
            b"LIST0001.LST",
            b"http://example.com/a.txt",
            b"timeout",
            9,
            100,
            200,
        );
        let fragment = block_status_json(&buf, true, "running", |_| "running");
        assert!(!fragment.starts_with('{'));
        assert!(fragment.contains(r#""block_domains":7"#));
        assert!(fragment.contains(r#""block_queries":3"#));
        assert!(fragment.contains(r#""name":"LIST0001.LST""#));
        assert!(fragment.contains(r#""url":"http://example.com/a.txt""#));
        assert!(fragment.contains(r#""entries":9"#));
        assert!(fragment.contains(r#""mtime":100"#));
        assert!(fragment.contains(r#""next":200"#));
        assert!(fragment.contains(r#""error":"timeout""#));
        assert!(fragment.contains(r#""fetch":"running""#));
        let full = block_status_json(&buf, false, "running", |_| "running");
        assert_eq!(full, format!("{{{fragment}}}"));
    }

    #[test]
    fn block_status_escapes_row_fields_and_stops_on_malformed_rows() {
        let mut buf = header(2, 0, 0, 2);
        push_row(
            &mut buf,
            b"A\"B\\C",
            b"http://ex.com/a\"b",
            b"bad\\err",
            1,
            -1,
            -2,
        );
        let json = block_status_json(&buf, false, "idle", idle_fetch);
        assert!(json.contains(r#""name":"A\"B\\C""#));
        assert!(json.contains(r#""url":"http://ex.com/a\"b""#));
        assert!(json.contains(r#""error":"bad\\err""#));
        assert!(json.contains(r#""mtime":-1"#));

        let mut bad_utf = header(2, 0, 0, 1);
        push_row(&mut bad_utf, b"NAME", &[0xff, 0xfe], b"e", 0, 0, 0);
        let json = block_status_json(&bad_utf, false, "idle", idle_fetch);
        assert!(json.contains(r#""url":"""#));

        let mut cut = header(2, 0, 0, 1);
        push_row(&mut cut, b"NAME", b"http://x", b"err", 0, 0, 0);
        cut[48 + 12] = 40;
        let json = block_status_json(&cut, false, "idle", idle_fetch);
        assert!(json.contains(r#""block_urls":[]"#));
    }

    #[test]
    fn block_status_emits_list_cap_rows() {
        let mut buf = header(2, 0, 0, LIST_CAP as u8);
        for i in 0..LIST_CAP {
            let url = format!("http://example.com/{i}");
            push_row(&mut buf, b"N", url.as_bytes(), b"", i as u32, 0, 0);
        }
        let json = block_status_json(&buf, false, "idle", idle_fetch);
        assert_eq!(json.matches(r#""url":"#).count(), LIST_CAP);
        assert!(json.contains(r#""url":"http://example.com/0""#));
        assert!(json.contains(r#""url":"http://example.com/63""#));
        buf[40] = (LIST_CAP as u8).saturating_add(1);
        let json = block_status_json(&buf, false, "idle", idle_fetch);
        assert_eq!(json.matches(r#""url":"#).count(), LIST_CAP);
    }

    #[test]
    fn sd_inventory_empty_crlf_unknown_and_bad_numbers() {
        let empty = parse_sd_inventory("");
        assert_eq!(
            empty,
            SdInventory {
                busy: false,
                crash: 0,
                rows: Vec::new()
            }
        );
        let parsed = parse_sd_inventory(
            "busy 1\r\ncrash count 4\r\nscratch CFG.TMP 12\r\norphan ABCD.LST 3\r\noldlog LOG2.TXT 9\r\nprotected CONFIG.JSN 8\r\nunknown FOO.BAR 1\r\nnote\r\nscratch ONLYNAME\r\nscratch BAD notanumber\r\nscratch HUGE 4294967296\r\nbusy 0\r\ncrash count nope\r\n",
        );
        assert!(!parsed.busy);
        assert_eq!(parsed.crash, 0);
        assert_eq!(parsed.rows.len(), 8);
        assert_eq!(parsed.rows[0].name, "CFG.TMP");
        assert_eq!(parsed.rows[0].size, 12);
        assert_eq!(parsed.rows[5].name, "ONLYNAME");
        assert_eq!(parsed.rows[5].size, 0);
        assert_eq!(parsed.rows[6].size, 0);
        assert_eq!(parsed.rows[7].size, 0);
        let parsed_json = sd_inventory_json(&parsed);
        assert!(parsed_json.contains(r#""orphan":3"#));
        assert!(parsed_json.contains(r#""oldlog":9"#));
        let huge = parse_sd_inventory("busy 1\ncrash count 2\nscratch A 4294967295\nscratch B 1\n");
        assert!(huge.busy);
        assert_eq!(huge.crash, 2);
        let json = sd_inventory_json(&huge);
        assert!(json.contains(r#""busy":true"#));
        assert!(json.contains(r#""crash_count":2"#));
        assert!(json.contains(r#""scratch":4294967295"#));
        assert!(json.ends_with('\n'));
        let sat = parse_sd_inventory(
            "orphan C 4294967295\noldlog D 4294967295\norphan E 1\noldlog F 1\n",
        );
        let sat_json = sd_inventory_json(&sat);
        assert!(sat_json.contains(r#""orphan":4294967295"#));
        assert!(sat_json.contains(r#""oldlog":4294967295"#));
    }

    #[test]
    fn sd_json_and_html_keep_the_page_shape() {
        let inv = parse_sd_inventory(
            "busy 1\ncrash count 3\nscratch CFG.TMP 12\nunknown A<B 4\nprotected CONFIG.JSN 8\n",
        );
        let json = sd_inventory_json(&inv);
        assert_eq!(
            json,
            "{\"busy\":true,\"crash_count\":3,\"files\":[{\"category\":\"scratch\",\"name\":\"CFG.TMP\",\"size\":12},{\"category\":\"unknown\",\"name\":\"A<B\",\"size\":4},{\"category\":\"protected\",\"name\":\"CONFIG.JSN\",\"size\":8}],\"totals\":{\"scratch\":12,\"orphan\":0,\"oldlog\":0}}\n"
        );
        let html = sd_inventory_html(&inv, "tok");
        assert!(html.contains("Cleanup is paused"));
        assert!(html.contains("Crash logs: 3 file(s)"));
        assert!(html.contains("value=\"tok\""));
        assert!(html.contains("<td>A&lt;B</td>"));
        assert!(html.contains("<td>CFG.TMP</td>"));
        assert!(html.contains("None. Total 0 bytes."));
        let idle = parse_sd_inventory("busy 0\ncrash count 0\n");
        let html = sd_inventory_html(&idle, "abc");
        assert!(!html.contains("Cleanup is paused"));
        assert!(html.contains("value=\"abc\""));
        assert_eq!(
            sd_table("scratch", "Scratch files", &idle.rows),
            "<h2>Scratch files</h2><p>None. Total 0 bytes.</p>"
        );
    }

    #[test]
    fn sd_json_escapes_quotes_in_names() {
        let inv = parse_sd_inventory("unknown foo\"bar 1\nunknown a\\b 2\n");
        let json = sd_inventory_json(&inv);
        assert!(
            json.contains(r#""name":"foo\"bar""#),
            "unescaped quote reached SD JSON: {json}"
        );
        assert!(
            json.contains(r#""name":"a\\b""#),
            "unescaped backslash reached SD JSON: {json}"
        );
        let utf = parse_sd_inventory("unknown café 1\n");
        assert!(sd_inventory_json(&utf).contains("café"));
        assert_eq!(json_escape_sd("plain"), "plain");
        assert_eq!(json_escape_sd(""), "");
    }
}
