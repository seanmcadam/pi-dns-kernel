//! The boot path before `ALLOCATOR.init` must not allocate.
//!
//! `kernel_main` is read up to that call. From there the walk follows
//! `start_early`, `announce`, `switch_to_nc`, `load_vclog`, `mmu::init`,
//! `boot::open`, `boot::stage`, and each board's `early_init`, plus the
//! functions those call. A hit is `alloc::`, `format!`, `vec!`, `Vec`,
//! `String`, `Box`, or `to_string` in that code. Comments, string literals,
//! and `#[cfg(test)]` items are ignored.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;

struct Source {
    rel: String,
    text: String,
}

struct Func {
    name: String,
    body: String,
}

struct Unit {
    rel: String,
    funcs: Vec<Func>,
}

const SEEDS: &[(&str, &str)] = &[
    ("kernel/src/main.rs", "kernel_main"),
    ("kernel/src/fb_con.rs", "start_early"),
    ("kernel/src/fb_con.rs", "announce"),
    ("kernel/src/fb_con.rs", "switch_to_nc"),
    ("kernel/src/fb_con.rs", "load_vclog"),
    ("kernel/src/mmu.rs", "init"),
    ("kernel/src/boot.rs", "open"),
    ("kernel/src/boot.rs", "stage"),
    ("kernel/src/board/mod.rs", "early_init"),
    ("kernel/src/board/pi4/mod.rs", "early_init"),
    ("kernel/src/board/pi5/mod.rs", "early_init"),
    ("kernel/src/board/virt/mod.rs", "early_init"),
];

const IGNORE_HINTS: &[&str] = &["crate", "self", "super", "Active", "Board"];

const NOT_CALLS: &[&str] = &[
    "if", "while", "for", "match", "return", "loop", "unsafe", "extern", "catch",
];

#[test]
fn pre_init_boot_path_does_not_allocate() {
    let sources = repo_sources();
    let (hits, visited) = crawl(&sources, SEEDS);
    assert!(
        hits.is_empty(),
        "allocation before ALLOCATOR.init:\n{}",
        hits.join("\n")
    );
    for (rel, name) in SEEDS {
        let key = format!("{rel}:{name}");
        assert!(visited.contains(&key), "did not scan {key}");
    }
    assert!(
        visited.len() > 20,
        "only scanned {} functions",
        visited.len()
    );
}

#[test]
fn flags_a_helper_on_the_early_path_only() {
    let sources = vec![
        source(
            "kernel/src/main.rs",
            r#"
            fn kernel_main() {
                fb_con::start_early();
                boot::open();
                uart_write("hi");
                ALLOCATOR.init();
                let _ = alloc::format!("later");
                let _ = Vec::<u8>::new();
            }
            fn uart_write() {}
            "#,
        ),
        source(
            "kernel/src/fb_con.rs",
            r#"
            fn start_early() {
                helper();
                line.push(b"x");
                // format!("comment")
                let _kept = "format!(\"no\") and Vec and String";
            }
            fn helper() {
                let _ = alloc::format!("early");
            }
            fn push() {
                let _ = format!("method");
            }
            fn after() {
                let _ = String::new();
            }
            #[cfg(test)]
            mod tests {
                fn helper() {
                    let _ = String::new();
                }
            }
            "#,
        ),
        source(
            "kernel/src/boot.rs",
            r#"
            fn open() {}
            fn stage() {}
            "#,
        ),
        source("kernel/src/mmu.rs", "fn init() {}\n"),
        source(
            "kernel/src/timer.rs",
            "fn init() { let _ = Box::new(1u8); }\n",
        ),
    ];
    let (hits, visited) = crawl(&sources, SEEDS);
    assert_eq!(
        hits,
        vec!["kernel/src/fb_con.rs:helper: alloc::".to_string()]
    );
    assert!(visited.contains("kernel/src/main.rs:kernel_main"));
    assert!(visited.contains("kernel/src/fb_con.rs:start_early"));
    assert!(visited.contains("kernel/src/fb_con.rs:helper"));
    assert!(visited.contains("kernel/src/boot.rs:open"));
    assert!(!visited.iter().any(|item| item.ends_with(":after")));
    assert!(!visited.iter().any(|item| item.ends_with(":push")));
    assert!(!visited.iter().any(|item| item.ends_with("timer.rs:init")));
    assert!(visited.contains("kernel/src/mmu.rs:init"));
}

#[test]
fn names_vec_string_box_and_to_string() {
    let sources = vec![source(
        "kernel/src/fb_con.rs",
        r#"
        fn start_early() { owned(); boxed(); text(); }
        fn owned() { let _x: Vec<u8> = Vec::new(); }
        fn boxed() { let _x = Box::new(1u8); }
        fn text() { let _x = "a".to_string(); }
        "#,
    )];
    let (hits, _) = crawl(&sources, &[("kernel/src/fb_con.rs", "start_early")]);
    assert_eq!(
        hits,
        vec![
            "kernel/src/fb_con.rs:boxed: Box".to_string(),
            "kernel/src/fb_con.rs:owned: Vec".to_string(),
            "kernel/src/fb_con.rs:text: to_string".to_string(),
        ]
    );
}

fn source(rel: &str, text: &str) -> Source {
    Source {
        rel: rel.to_string(),
        text: text.to_string(),
    }
}

fn crawl(sources: &[Source], seeds: &[(&str, &str)]) -> (Vec<String>, BTreeSet<String>) {
    let units: Vec<Unit> = sources.iter().map(parse_unit).collect();
    let mut seen = BTreeSet::new();
    let mut hits = Vec::new();
    let mut queue = Vec::new();
    for (rel, name) in seeds {
        for (unit_i, unit) in units.iter().enumerate() {
            if unit.rel != *rel {
                continue;
            }
            for (func_i, func) in unit.funcs.iter().enumerate() {
                if func.name == *name {
                    queue.push((unit_i, func_i));
                }
            }
        }
    }
    let mut queued = BTreeSet::new();
    while let Some((unit_i, func_i)) = queue.pop() {
        if !seen.insert((unit_i, func_i)) {
            continue;
        }
        let unit = &units[unit_i];
        let func = &unit.funcs[func_i];
        if let Some(token) = forbidden(&func.body) {
            hits.push(format!("{}:{}: {token}", unit.rel, func.name));
        }
        for path in calls(&func.body) {
            for (next_unit, next_func) in resolve(&path, &unit.rel, &units) {
                if queued.insert((next_unit, next_func)) {
                    queue.push((next_unit, next_func));
                }
            }
        }
    }
    hits.sort();
    let visited = seen
        .iter()
        .map(|(unit_i, func_i)| {
            format!(
                "{}:{}",
                units[*unit_i].rel, units[*unit_i].funcs[*func_i].name
            )
        })
        .collect();
    (hits, visited)
}

fn forbidden(body: &str) -> Option<&'static str> {
    if body.contains("alloc::") {
        return Some("alloc::");
    }
    if body.contains("format!") {
        return Some("format!");
    }
    if body.contains("vec!") {
        return Some("vec!");
    }
    for (word, token) in [
        ("Vec", "Vec"),
        ("String", "String"),
        ("Box", "Box"),
        ("to_string", "to_string"),
    ] {
        if has_word(body, word) {
            return Some(token);
        }
    }
    None
}

fn has_word(body: &str, word: &str) -> bool {
    let bytes = body.as_bytes();
    let needle = word.as_bytes();
    let mut i = 0;
    while i + needle.len() <= bytes.len() {
        if &bytes[i..i + needle.len()] == needle
            && (i == 0 || !ident_byte(bytes[i - 1]))
            && (i + needle.len() == bytes.len() || !ident_byte(bytes[i + needle.len()]))
        {
            return true;
        }
        i += 1;
    }
    false
}

fn parse_unit(source: &Source) -> Unit {
    let stripped = strip(&source.text);
    let mut bytes = stripped.into_bytes();
    blank_cfg_test(&mut bytes);
    let text = String::from_utf8(bytes).unwrap_or_default();
    let mut funcs = extract_funcs(&text);
    for func in &mut funcs {
        if func.name == "kernel_main" {
            if let Some(at) = func.body.find("ALLOCATOR.init()") {
                func.body.truncate(at);
            }
        }
    }
    Unit {
        rel: source.rel.clone(),
        funcs,
    }
}

fn extract_funcs(text: &str) -> Vec<Func> {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i + 2 < bytes.len() {
        if bytes[i..].starts_with(b"fn")
            && (i == 0 || !ident_byte(bytes[i - 1]))
            && !ident_byte(bytes[i + 2])
        {
            let mut j = i + 2;
            while j < bytes.len() && bytes[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < bytes.len() && ident_start(bytes[j]) {
                let name_at = j;
                j += 1;
                while j < bytes.len() && ident_byte(bytes[j]) {
                    j += 1;
                }
                if let Some(end) = item_end(bytes, j) {
                    let name = text[name_at..j].to_string();
                    let body = text[i..end].to_string();
                    out.push(Func { name, body });
                    i = end;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

fn calls(body: &str) -> Vec<Vec<String>> {
    let bytes = body.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if ident_start(bytes[i]) && (i == 0 || !ident_byte(bytes[i - 1])) && !after_dot(bytes, i) {
            if let Some((path, next)) = parse_call(bytes, i) {
                if path
                    .last()
                    .is_some_and(|name| !NOT_CALLS.contains(&name.as_str()))
                {
                    out.push(path);
                }
                i = next;
                continue;
            }
        }
        i += 1;
    }
    out
}

fn after_dot(bytes: &[u8], ident: usize) -> bool {
    let mut i = ident;
    while i > 0 && bytes[i - 1].is_ascii_whitespace() {
        i -= 1;
    }
    i > 0 && bytes[i - 1] == b'.'
}

fn parse_call(bytes: &[u8], start: usize) -> Option<(Vec<String>, usize)> {
    let mut i = start;
    let mut segs = Vec::new();
    loop {
        let (name, next) = read_ident(bytes, i)?;
        segs.push(name);
        i = skip_ws(bytes, next);
        if bytes[i..].starts_with(b"::") {
            i = skip_ws(bytes, i + 2);
            continue;
        }
        break;
    }
    if bytes.get(i) == Some(&b'<') {
        i = match_delim(bytes, i, b'<', b'>');
        i = skip_ws(bytes, i);
    }
    if bytes.get(i) == Some(&b'(') {
        Some((segs, i + 1))
    } else {
        None
    }
}

fn resolve(path: &[String], from: &str, units: &[Unit]) -> Vec<(usize, usize)> {
    let Some(name) = path.last() else {
        return Vec::new();
    };
    if path.len() == 1 {
        return named(units, Some(from), name);
    }
    let hints: Vec<&str> = path[..path.len() - 1]
        .iter()
        .map(String::as_str)
        .filter(|hint| !IGNORE_HINTS.contains(hint))
        .collect();
    if hints.is_empty() {
        return named(units, None, name);
    }
    let mut hits = Vec::new();
    for (unit_i, unit) in units.iter().enumerate() {
        if !file_matches(&unit.rel, &hints) {
            continue;
        }
        for (func_i, func) in unit.funcs.iter().enumerate() {
            if &func.name == name {
                hits.push((unit_i, func_i));
            }
        }
    }
    if hits.is_empty() {
        let all = named(units, None, name);
        if all.len() == 1 {
            return all;
        }
    }
    hits
}

fn named(units: &[Unit], rel: Option<&str>, name: &str) -> Vec<(usize, usize)> {
    let mut hits = Vec::new();
    for (unit_i, unit) in units.iter().enumerate() {
        if rel.is_some_and(|rel| unit.rel != rel) {
            continue;
        }
        for (func_i, func) in unit.funcs.iter().enumerate() {
            if func.name == name {
                hits.push((unit_i, func_i));
            }
        }
    }
    hits
}

fn file_matches(rel: &str, hints: &[&str]) -> bool {
    let parts: Vec<String> = rel
        .split(['/', '.'])
        .filter(|part| !matches!(*part, "rs" | "src" | "kernel"))
        .map(|part| part.replace('-', "_"))
        .collect();
    hints.iter().all(|hint| {
        let hint = hint.replace('-', "_");
        parts.iter().any(|part| part == &hint)
    })
}

fn repo_sources() -> Vec<Source> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    let mut rels: Vec<String> = [
        "kernel/src/main.rs",
        "kernel/src/fb_con.rs",
        "kernel/src/mmu.rs",
        "kernel/src/boot.rs",
        "kernel/src/boot_rec.rs",
        "kernel/src/console.rs",
        "kernel/src/timer.rs",
        "kernel/src/percpu.rs",
        "kernel/src/fw.rs",
        "kernel/src/disklog.rs",
        "kernel/src/logger.rs",
        "kernel/src/addr.rs",
        "kernel/src/hdmi_hw.rs",
        "kernel/src/hdmi_phy.rs",
        "kernel/src/hdmi_apply.rs",
        "kernel/src/hdmi_decision.rs",
        "kernel/src/board_rev.rs",
        "display-console/src/lib.rs",
        "display-console/src/font.rs",
        "fwupd/src/lib.rs",
        "fwupd/src/sdhs.rs",
        "hdmi-native/src/lib.rs",
        "hdmi-native/src/hdmi_native_apply.rs",
        "hdmi-native/src/hdmi_native_plan.rs",
        "edid/src/lib.rs",
        "hdmi-record/src/lib.rs",
        "minfmt/src/lib.rs",
        "version/src/lib.rs",
        "ntp/src/lib.rs",
        "kalloc/src/lib.rs",
    ]
    .into_iter()
    .map(str::to_string)
    .collect();
    let mut board = Vec::new();
    walk_rs(&root.join("kernel/src/board"), &root, &mut board);
    board.sort();
    rels.extend(board);
    rels.into_iter()
        .map(|rel| {
            let path = root.join(&rel);
            let text = fs::read_to_string(&path).unwrap_or_else(|_| panic!("read {rel}"));
            Source { rel, text }
        })
        .collect()
}

fn walk_rs(dir: &Path, root: &Path, out: &mut Vec<String>) {
    let entries = fs::read_dir(dir).unwrap_or_else(|_| panic!("read {}", dir.display()));
    for entry in entries {
        let entry = entry.unwrap_or_else(|_| panic!("read {}", dir.display()));
        let path = entry.path();
        if path.is_dir() {
            walk_rs(&path, root, out);
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("rs") {
            let rel = path
                .strip_prefix(root)
                .unwrap_or(&path)
                .to_string_lossy()
                .replace('\\', "/");
            out.push(rel);
        }
    }
}

fn strip(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = vec![b' '; bytes.len()];
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\n' {
            out[i] = b'\n';
            i += 1;
            continue;
        }
        if bytes[i..].starts_with(b"//") {
            while i < bytes.len() && bytes[i] != b'\n' {
                out[i] = b' ';
                i += 1;
            }
            continue;
        }
        if bytes[i..].starts_with(b"/*") {
            out[i] = b' ';
            out[i + 1] = b' ';
            i += 2;
            while i + 1 < bytes.len() && !bytes[i..].starts_with(b"*/") {
                if bytes[i] != b'\n' {
                    out[i] = b' ';
                } else {
                    out[i] = b'\n';
                }
                i += 1;
            }
            if i + 1 < bytes.len() {
                out[i] = b' ';
                out[i + 1] = b' ';
                i += 2;
            }
            continue;
        }
        if at_boundary(bytes, i) {
            if let Some((content, hashes)) = raw_string(bytes, i) {
                let end = raw_end(bytes, content, hashes);
                blank_keep_newlines(&mut out, bytes, i, end);
                i = end;
                continue;
            }
            if bytes[i] == b'"' || bytes[i..].starts_with(b"b\"") || bytes[i..].starts_with(b"c\"")
            {
                let mut j = i;
                if bytes[i] != b'"' {
                    out[j] = b' ';
                    j += 1;
                }
                out[j] = b' ';
                j += 1;
                while j < bytes.len() && bytes[j] != b'"' {
                    if bytes[j] == b'\\' && j + 1 < bytes.len() {
                        out[j] = if bytes[j] == b'\n' { b'\n' } else { b' ' };
                        j += 1;
                        out[j] = if bytes[j] == b'\n' { b'\n' } else { b' ' };
                        j += 1;
                        continue;
                    }
                    out[j] = if bytes[j] == b'\n' { b'\n' } else { b' ' };
                    j += 1;
                }
                if j < bytes.len() {
                    out[j] = b' ';
                    j += 1;
                }
                i = j;
                continue;
            }
            if is_char_literal(bytes, i) {
                let end = char_end(bytes, i);
                blank_keep_newlines(&mut out, bytes, i, end);
                i = end;
                continue;
            }
        }
        out[i] = bytes[i];
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| src.to_string())
}

fn blank_keep_newlines(out: &mut [u8], src: &[u8], start: usize, end: usize) {
    let mut i = start;
    while i < end && i < src.len() {
        out[i] = if src[i] == b'\n' { b'\n' } else { b' ' };
        i += 1;
    }
}

fn at_boundary(bytes: &[u8], i: usize) -> bool {
    i == 0 || !ident_byte(bytes[i - 1])
}

fn raw_string(bytes: &[u8], i: usize) -> Option<(usize, usize)> {
    let mut j = i;
    if matches!(bytes.get(j), Some(b'b' | b'c')) {
        j += 1;
    }
    if bytes.get(j) != Some(&b'r') {
        return None;
    }
    j += 1;
    let mut hashes = 0;
    while bytes.get(j) == Some(&b'#') {
        hashes += 1;
        j += 1;
    }
    if bytes.get(j) != Some(&b'"') {
        return None;
    }
    Some((j + 1, hashes))
}

fn raw_end(bytes: &[u8], content: usize, hashes: usize) -> usize {
    let mut i = content;
    while i < bytes.len() {
        if bytes[i] == b'"' {
            let mut j = 0;
            while j < hashes && bytes.get(i + 1 + j) == Some(&b'#') {
                j += 1;
            }
            if j == hashes {
                return i + 1 + hashes;
            }
        }
        i += 1;
    }
    bytes.len()
}

fn is_char_literal(bytes: &[u8], i: usize) -> bool {
    let quote = if bytes[i] == b'b' { i + 1 } else { i };
    if bytes.get(quote) != Some(&b'\'') {
        return false;
    }
    let next = quote + 1;
    if bytes.get(next) == Some(&b'\\') {
        return true;
    }
    bytes.get(next + 1) == Some(&b'\'')
}

fn char_end(bytes: &[u8], i: usize) -> usize {
    let mut j = if bytes[i] == b'b' { i + 1 } else { i };
    j += 1;
    if bytes.get(j) == Some(&b'\\') {
        j += 2;
    } else {
        j += 1;
    }
    if bytes.get(j) == Some(&b'\'') {
        j + 1
    } else {
        j
    }
}

fn blank_cfg_test(bytes: &mut [u8]) {
    let needle = b"#[cfg(test)]";
    let mut i = 0;
    while i + needle.len() <= bytes.len() {
        if &bytes[i..i + needle.len()] == needle {
            let mut j = i + needle.len();
            loop {
                j = skip_ws(bytes, j);
                if bytes.get(j) == Some(&b'#') {
                    j = match_delim(bytes, j + 1, b'[', b']');
                    continue;
                }
                break;
            }
            if let Some(end) = item_end(bytes, j) {
                let mut k = i;
                while k < end {
                    if bytes[k] != b'\n' {
                        bytes[k] = b' ';
                    }
                    k += 1;
                }
                i = end;
                continue;
            }
        }
        i += 1;
    }
}

fn item_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    let mut paren = 0i32;
    let mut brack = 0i32;
    let mut angle = 0i32;
    while i < bytes.len() {
        match bytes[i] {
            b'(' => paren += 1,
            b')' => paren -= 1,
            b'[' => brack += 1,
            b']' => brack -= 1,
            b'<' if paren == 0 && brack == 0 => angle += 1,
            b'>' if angle > 0 && paren == 0 && brack == 0 => angle -= 1,
            b'{' if paren == 0 && brack == 0 && angle == 0 => {
                return Some(match_delim(bytes, i, b'{', b'}'));
            }
            b';' if paren == 0 && brack == 0 && angle == 0 => {
                return Some(i + 1);
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn match_delim(bytes: &[u8], open: usize, open_b: u8, close_b: u8) -> usize {
    if bytes.get(open) != Some(&open_b) {
        return open;
    }
    let mut depth = 0i32;
    let mut i = open;
    while i < bytes.len() {
        if bytes[i] == open_b {
            depth += 1;
        } else if bytes[i] == close_b {
            depth -= 1;
            if depth == 0 {
                return i + 1;
            }
        }
        i += 1;
    }
    bytes.len()
}

fn read_ident(bytes: &[u8], start: usize) -> Option<(String, usize)> {
    if !ident_start(bytes.get(start).copied()?) {
        return None;
    }
    let mut i = start + 1;
    while i < bytes.len() && ident_byte(bytes[i]) {
        i += 1;
    }
    Some((String::from_utf8_lossy(&bytes[start..i]).into_owned(), i))
}

fn skip_ws(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() && bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

fn ident_start(byte: u8) -> bool {
    byte.is_ascii_alphabetic() || byte == b'_'
}

fn ident_byte(byte: u8) -> bool {
    ident_start(byte) || byte.is_ascii_digit()
}
