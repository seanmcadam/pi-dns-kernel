//! Thin renderers. HTML, JSON, and the framebuffer graph all walk [`layout`].

use super::layout::{push, push_dec, stack_heights, Graph, Model, JSON_KEYS};
use super::ring::BUCKETS;
use super::snapshot::Snapshot;

/// HDMI graph height in pixels. Two console rows.
pub const GRAPH_PX: u32 = 32;
/// Status HTML section. Sized for every bucket non-zero.
pub const HTML_CAP: usize = 16384;
/// JSON object fragment for the added keys.
pub const JSON_CAP: usize = 8192;

/// Append the added `/json/status` keys. No surrounding braces.
pub fn write_json(snap: &Snapshot, out: &mut [u8]) -> usize {
    let mut n = 0;
    n = key_num(out, n, JSON_KEYS[0], snap.rx_bytes, false);
    n = key_num(out, n, JSON_KEYS[1], snap.tx_bytes, true);
    n = key_num(out, n, JSON_KEYS[2], snap.dns.answered, true);
    n = key_num(out, n, JSON_KEYS[3], snap.dns.blocked, true);
    n = key_num(out, n, JSON_KEYS[4], snap.dns.failed, true);
    n = key_num(out, n, JSON_KEYS[5], snap.dns.servfail, true);
    n = key_num(out, n, JSON_KEYS[6], snap.dns.refused, true);
    n = key_num(out, n, JSON_KEYS[7], snap.dns.formerr, true);
    n = key_num(out, n, JSON_KEYS[8], snap.dns.nxdomain, true);
    n = key_num(out, n, JSON_KEYS[9], snap.dns.other, true);
    n = key_num(out, n, JSON_KEYS[10], u64::from(snap.dns.clients), true);
    n = key_num(out, n, JSON_KEYS[11], u64::from(snap.dns.clients_cap), true);
    n = key_num(out, n, JSON_KEYS[12], snap.dns.clients_overflow, true);
    n = push(out, n, b",\"");
    n = push(out, n, JSON_KEYS[13].as_bytes());
    n = push(out, n, b"\":[");
    let mut i = 0;
    while i < snap.dns.top_n as usize && i < snap.dns.top.len() {
        if i > 0 {
            n = push(out, n, b",");
        }
        n = push(out, n, b"{\"ip\":\"");
        n = push_ip(out, n, snap.dns.top[i].ip);
        n = push(out, n, b"\",\"queries\":");
        n = push_dec(out, n, u64::from(snap.dns.top[i].queries));
        n = push(out, n, b"}");
        i += 1;
    }
    n = push(out, n, b"],\"");
    n = push(out, n, JSON_KEYS[14].as_bytes());
    n = push(out, n, b"\":{\"bucket_secs\":");
    n = push_dec(out, n, u64::from(snap.bucket_secs()));
    n = push(out, n, b",\"window_secs\":");
    n = push_dec(out, n, u64::from(snap.window_secs()));
    n = push(out, n, b",\"series\":[\"");
    n = push(out, n, snap_series(0));
    n = push(out, n, b"\",\"");
    n = push(out, n, snap_series(1));
    n = push(out, n, b"\",\"");
    n = push(out, n, snap_series(2));
    n = push(out, n, b"\"],\"buckets\":[");
    i = 0;
    while i < BUCKETS {
        if i > 0 {
            n = push(out, n, b",");
        }
        n = push(out, n, b"[");
        n = push_dec(out, n, u64::from(snap.dns.buckets[i][0]));
        n = push(out, n, b",");
        n = push_dec(out, n, u64::from(snap.dns.buckets[i][1]));
        n = push(out, n, b",");
        n = push_dec(out, n, u64::from(snap.dns.buckets[i][2]));
        n = push(out, n, b"]");
        i += 1;
    }
    n = push(out, n, b"]}");
    if n == 0 || n > out.len() || out[n - 1] != b'}' {
        return 0;
    }
    n
}

fn snap_series(index: usize) -> &'static [u8] {
    super::layout::SERIES[index].as_bytes()
}

fn key_num(out: &mut [u8], n: usize, key: &str, value: u64, comma: bool) -> usize {
    let mut n = n;
    if comma {
        n = push(out, n, b",");
    }
    n = push(out, n, b"\"");
    n = push(out, n, key.as_bytes());
    n = push(out, n, b"\":");
    push_dec(out, n, value)
}

/// One status section: the shared lines, then an inline SVG of the graph.
pub fn render_html(model: &Model, out: &mut [u8]) -> usize {
    let mut n = push(out, 0, b"<section id=\"state-panel\"><h2>State</h2><pre>");
    let mut i = 0;
    while i < model.lens.len() {
        if i > 0 {
            n = push(out, n, b"\n");
        }
        n = push_text(out, n, &model.lines[i][..model.lens[i]]);
        i += 1;
    }
    n = push(out, n, b"</pre>");
    n = push(
        out,
        n,
        b"<svg xmlns=\"http://www.w3.org/2000/svg\" id=\"state-graph\" viewBox=\"0 0 300 32\" width=\"100%\" height=\"32\" role=\"img\"><title>",
    );
    n = push(out, n, model.graph.series[0].as_bytes());
    n = push(out, n, b" ");
    n = push(out, n, model.graph.series[1].as_bytes());
    n = push(out, n, b" ");
    n = push(out, n, model.graph.series[2].as_bytes());
    n = push(out, n, b"</title>");
    n = paint_svg(out, n, &model.graph);
    n = push(out, n, b"</svg><p>");
    i = 0;
    while i < 3 {
        if i > 0 {
            n = push(out, n, b" ");
        }
        n = push(out, n, b"<span style=\"color:");
        n = push_css(out, n, model.graph.color[i]);
        n = push(out, n, b"\">");
        n = push(out, n, model.graph.series[i].as_bytes());
        n = push(out, n, b"</span>");
        i += 1;
    }
    n = push(out, n, b" ");
    n = push_dec(out, n, u64::from(model.graph.bucket_secs));
    n = push(out, n, b"s buckets ");
    n = push_dec(out, n, u64::from(model.graph.window_secs));
    n = push(out, n, b"s</p></section>");
    if n < 10 || n > out.len() || &out[n - 10..n] != b"</section>" {
        return 0;
    }
    n
}

fn paint_svg(out: &mut [u8], mut n: usize, graph: &Graph) -> usize {
    let span = 31u32;
    let mut i = 0;
    while i < BUCKETS {
        let heights = stack_heights(graph.buckets[i], graph.max, span);
        let mut base = span;
        let mut s = 0;
        while s < 3 {
            let h = heights[s];
            base = base.saturating_sub(h);
            if h > 0 {
                n = push(out, n, b"<rect x=\"");
                n = push_dec(out, n, (i as u64) * 5);
                n = push(out, n, b"\" y=\"");
                n = push_dec(out, n, u64::from(base));
                n = push(out, n, b"\" width=\"4\" height=\"");
                n = push_dec(out, n, u64::from(h));
                n = push(out, n, b"\" fill=\"");
                n = push_css(out, n, graph.color[s]);
                n = push(out, n, b"\"/>");
            }
            s += 1;
        }
        i += 1;
    }
    n = push(
        out,
        n,
        b"<rect x=\"0\" y=\"31\" width=\"300\" height=\"1\" fill=\"#808080\"/>",
    );
    n
}

/// Draw the stacked bars into the pinned framebuffer band.
///
/// `plot(x, y, color)` receives the logical color (low byte red). The
/// caller swaps channels when the scanout is BGR. Bars grow up from a
/// one-pixel axis at `y0 + height - 1`.
pub fn paint_graph<F>(graph: &Graph, width: u32, y0: u32, height: u32, mut plot: F)
where
    F: FnMut(u32, u32, u32),
{
    if width == 0 || height < 2 {
        return;
    }
    let span = height - 1;
    let axis = y0 + span;
    let mut x = 0u32;
    while x < width {
        plot(x, axis, 0x0080_8080);
        x += 1;
    }
    let slot = if width / BUCKETS as u32 == 0 {
        1
    } else {
        width / BUCKETS as u32
    };
    let bar_w = if slot > 1 { slot - 1 } else { slot };
    let mut i = 0;
    while i < BUCKETS {
        let x0 = (i as u32).saturating_mul(slot);
        if x0 >= width {
            break;
        }
        let heights = stack_heights(graph.buckets[i], graph.max, span);
        let mut base = axis;
        let mut s = 0;
        while s < 3 {
            let h = heights[s];
            base = base.saturating_sub(h);
            let mut row = 0u32;
            while row < h {
                let y = base + row;
                let mut col = 0u32;
                while col < bar_w {
                    let x = x0 + col;
                    if x < width {
                        plot(x, y, graph.color[s]);
                    }
                    col += 1;
                }
                row += 1;
            }
            s += 1;
        }
        i += 1;
    }
}

fn push_text(out: &mut [u8], mut n: usize, bytes: &[u8]) -> usize {
    let mut i = 0;
    while i < bytes.len() {
        let byte = bytes[i];
        if byte == b'<' {
            n = push(out, n, b"&lt;");
        } else if byte == b'>' {
            n = push(out, n, b"&gt;");
        } else if byte == b'&' {
            n = push(out, n, b"&amp;");
        } else if (0x20..=0x7e).contains(&byte) {
            n = push(out, n, &[byte]);
        }
        i += 1;
    }
    n
}

fn push_css(out: &mut [u8], n: usize, color: u32) -> usize {
    let r = (color & 0xff) as u8;
    let g = ((color >> 8) & 0xff) as u8;
    let b = ((color >> 16) & 0xff) as u8;
    let mut tmp = [0u8; 7];
    tmp[0] = b'#';
    tmp[1] = hex(r >> 4);
    tmp[2] = hex(r);
    tmp[3] = hex(g >> 4);
    tmp[4] = hex(g);
    tmp[5] = hex(b >> 4);
    tmp[6] = hex(b);
    push(out, n, &tmp)
}

fn hex(nibble: u8) -> u8 {
    let nibble = nibble & 0xf;
    if nibble < 10 {
        b'0' + nibble
    } else {
        b'a' + nibble - 10
    }
}

fn push_ip(out: &mut [u8], mut n: usize, ip: [u8; 4]) -> usize {
    let mut i = 0;
    while i < 4 {
        if i > 0 {
            n = push(out, n, b".");
        }
        n = push_dec(out, n, u64::from(ip[i]));
        i += 1;
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::panel::layout::layout;
    use crate::panel::snapshot::{Client, Snapshot};
    use crate::panel::BUCKETS;

    fn sample() -> Snapshot {
        let mut snap = Snapshot::empty();
        snap.uptime_secs = 8;
        snap.rx_bytes = 50;
        snap.tx_bytes = 40;
        snap.rx_packets = 5;
        snap.tx_packets = 4;
        snap.nic_irqs = 9;
        snap.blk_irqs = 1;
        snap.dns.answered = 2;
        snap.dns.blocked = 1;
        snap.dns.failed = 1;
        snap.dns.refused = 1;
        snap.dns.clients = 1;
        snap.dns.clients_cap = 64;
        snap.dns.top_n = 1;
        snap.dns.top[0] = Client {
            ip: [10, 0, 2, 2],
            queries: 4,
        };
        snap.dns.buckets[BUCKETS - 1] = [2, 1, 1];
        snap
    }

    #[test]
    fn json_keys_follow_the_layout_and_keep_old_names() {
        let snap = sample();
        let mut buf = [0u8; JSON_CAP];
        let n = write_json(&snap, &mut buf);
        let text = core::str::from_utf8(&buf[..n]).unwrap();
        let mut at = 0;
        for key in JSON_KEYS {
            let found = text[at..].find(&format!("\"{key}\"")).expect(key);
            at += found + 1;
        }
        assert!(text.contains("\"rx_bytes\":50"));
        assert!(text.contains("\"dns_answered\":2"));
        assert!(text.contains("\"dns_blocked\":1"));
        assert!(text.contains("\"dns_clients\":1"));
        assert!(text.contains("\"dns_clients_cap\":64"));
        assert!(text.contains("\"ip\":\"10.0.2.2\""));
        assert!(text.contains("\"queries\":4"));
        assert!(text.contains("\"bucket_secs\":5"));
        assert!(text.contains("\"window_secs\":300"));
        assert!(text.contains("\"series\":[\"answered\",\"blocked\",\"failed\"]"));
        assert_eq!(text.matches("[").count(), 3 + BUCKETS);
        assert!(text.contains("[2,1,1]"));
        let doc = format!("{{{text}}}");
        assert!(doc.starts_with('{') && doc.ends_with('}'));
        let mut huge = sample();
        huge.rx_bytes = u64::MAX;
        huge.tx_bytes = u64::MAX;
        huge.dns.answered = u64::MAX;
        huge.dns.blocked = u64::MAX;
        huge.dns.failed = u64::MAX;
        huge.dns.top_n = 8;
        let mut i = 0;
        while i < 8 {
            huge.dns.top[i] = Client {
                ip: [255, 255, 255, 255],
                queries: u32::MAX,
            };
            i += 1;
        }
        i = 0;
        while i < BUCKETS {
            huge.dns.buckets[i] = [u32::MAX, u32::MAX, u32::MAX];
            i += 1;
        }
        let n = write_json(&huge, &mut buf);
        assert!(n > 0 && n < JSON_CAP);
        assert_eq!(buf[n - 1], b'}');
    }

    #[test]
    fn html_uses_the_same_lines_and_fits() {
        let model = layout(&sample());
        let mut buf = [0u8; HTML_CAP];
        let n = render_html(&model, &mut buf);
        assert!(n > 0 && n < HTML_CAP);
        let text = core::str::from_utf8(&buf[..n]).unwrap();
        assert!(text.starts_with("<section id=\"state-panel\">"));
        assert!(text.ends_with("</section>"));
        assert!(text.contains("answered 2 blocked 1 failed 1"));
        assert!(text.contains("clients 1/64 overflow 0"));
        assert!(text.contains("top 10.0.2.2=4"));
        assert!(text.contains("<svg"));
        assert!(text.contains("fill=\"#00ff00\""));
        assert!(text.contains("fill=\"#ffff00\""));
        assert!(text.contains("fill=\"#ff0000\""));
        assert!(text.contains(">answered</span>"));
        assert!(text.contains(">blocked</span>"));
        assert!(text.contains(">failed</span>"));
        let mut full = Snapshot::empty();
        full.dns.clients_cap = 64;
        let mut i = 0;
        while i < BUCKETS {
            full.dns.buckets[i] = [9, 8, 7];
            i += 1;
        }
        let model = layout(&full);
        let n = render_html(&model, &mut buf);
        assert!(n > 0 && n < HTML_CAP, "full graph truncated {n}");
        assert!(buf[..n].ends_with(b"</section>"));
    }

    #[test]
    fn framebuffer_graph_plots_three_series() {
        let model = layout(&sample());
        let mut pixels = [[0u32; 32]; 60];
        paint_graph(&model.graph, 60, 0, GRAPH_PX, |x, y, color| {
            if (x as usize) < 60 && (y as usize) < 32 {
                pixels[x as usize][y as usize] = color;
            }
        });
        let mut saw = [false; 3];
        for column in &pixels {
            for color in column {
                if *color == 0x0000_FF00 {
                    saw[0] = true;
                }
                if *color == 0x0000_FFFF {
                    saw[1] = true;
                }
                if *color == 0x0000_00FF {
                    saw[2] = true;
                }
            }
        }
        assert_eq!(saw, [true, true, true]);
        assert_eq!(pixels[0][GRAPH_PX as usize - 1], 0x0080_8080);
    }
}
