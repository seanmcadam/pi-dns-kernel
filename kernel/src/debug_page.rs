//! Worst-case length of the text `supervisor::status` copies to `/debug`.
//!
//! Every counter is sized at the maximum its type can print. Bounded fields
//! (names, phases, pages, ASIDs, file descriptors, the hot-plug wait, the
//! shutdown line, the warm-debug slots, and the cache and top buffers) use
//! the maximum those writers actually emit. The page buffer is this length,
//! so a full page is not truncated.

/// Warm-debug slots: seven original lines, five firmware-reprobe lines,
/// and nine native-HDMI lines. Keep this equal to `hdmi_hw::DBG_SLOTS`.
pub const WARM_SLOTS: usize = 21;
/// Logger cap. Each warm line is at most this many bytes, then a newline.
pub const WARM_LINE: usize = 80;
/// Bytes `copy_warm_debug` can append.
pub const WARM_BYTES: usize = WARM_SLOTS * (WARM_LINE + 1);

const SLOTS: usize = 10;
const CPUS: usize = 4;
/// `write_cache_stats` is copied through a 192-byte buffer.
const CACHE_CAP: usize = 192;
/// `write_top` is copied through a 768-byte buffer.
const TOP_CAP: usize = 768;

const NAMES: [&str; SLOTS] = [
    "dns", "http", "spin", "log", "telnet", "vnc", "hdmi", "block", "ntp", "watchdog",
];
/// `pages()` for slots 0..=9. HDMI is `HDMI_PAGES` (41). NTP and watchdog
/// are code 128 KiB, data 4 KiB, and stack 64 KiB.
const PAGES: [u64; SLOTS] = [544, 544, 2, 37, 101, 357, 41, 544, 49, 49];

pub const fn debug_page_worst_case() -> usize {
    let mut n = shut_bytes();
    n += "hdmi_reboot_notify off\n".len();
    n += "hdmi_hpd_wait_ms ".len() + dec_digits(30_000) + 1;
    n += WARM_BYTES;
    let mut slot = 0;
    while slot < SLOTS {
        n += task_bytes(NAMES[slot], PAGES[slot]);
        slot += 1;
    }
    n += "free_pages=".len() + dec_digits(4096);
    n += "\nasids=".len() + dec_digits(31);
    n += "\nfds=".len() + dec_digits(10 * 24);
    n += "\nlimit=".len() + dec_digits(5);
    n += "\n".len();
    n += "up=".len() + dec_digits(u64::MAX) + 1;
    let mut cpu = 0;
    while cpu < CPUS {
        n += cpu_bytes();
        cpu += 1;
    }
    n += "heap used=".len() + dec_digits(u64::MAX);
    n += " size=".len() + dec_digits(u64::MAX) + 1;
    n += "net rx=".len() + dec_digits(u32::MAX as u64);
    n += "/".len() + dec_digits(u64::MAX);
    n += " tx=".len() + dec_digits(u32::MAX as u64);
    n += "/".len() + dec_digits(u64::MAX) + 1;
    n += cache_bytes();
    n += top_bytes();
    n
}

/// Buffer that holds [`debug_page_worst_case`] with nothing dropped.
pub const DEBUG_PAGE_CAP: usize = debug_page_worst_case();

const _: () = assert!(DEBUG_PAGE_CAP == 5303);

const fn shut_bytes() -> usize {
    // `get_prev_shutdown_status`, every integer at its type maximum.
    // "shut prev " + that text + newline.
    let mut n = "shut prev valid mode=".len();
    n += dec_digits(u32::MAX as u64);
    n += " p0_fin=".len() + 8 + 1 + 8;
    n += " p1_fin=".len() + 8 + 1 + 8;
    n += " pv=".len() + 8 + 1 + 8;
    n += " ntf=".len() + dec_digits(u32::MAX as u64) + 1 + 8;
    n + 1
}

const fn task_bytes(name: &str, pages: u64) -> usize {
    let mut n = name.len();
    n += " draining restarts=".len();
    n += dec_digits(u32::MAX as u64);
    n += " ec=".len() + hex64();
    n += " elr=".len() + hex64();
    n += " far=".len() + hex64();
    n += " at=".len() + dec_digits(u64::MAX);
    n += " uptime_ms=".len() + dec_digits(u64::MAX);
    n += " ticks=".len() + dec_digits(u64::MAX);
    n += " pages=".len() + dec_digits(pages);
    n + 1
}

const fn cpu_bytes() -> usize {
    let mut n = "cpu ".len() + 1;
    n += " user=".len() + dec_digits(u64::MAX);
    n += " kern=".len() + dec_digits(u64::MAX);
    n += " idle=".len() + dec_digits(u64::MAX);
    n + 1
}

const fn cache_bytes() -> usize {
    let mut n = "cache slots=".len() + dec_digits(u64::MAX);
    n += " used=".len() + dec_digits(u64::MAX);
    n += " free=".len() + dec_digits(u64::MAX);
    n += " hits=".len() + dec_digits(u64::MAX);
    n += " misses=".len() + dec_digits(u64::MAX);
    n += " evictions=".len() + dec_digits(u64::MAX);
    n += " reaped=".len() + dec_digits(u64::MAX);
    n += " bytes=".len() + dec_digits(u64::MAX);
    n += 1;
    if n > CACHE_CAP {
        CACHE_CAP
    } else {
        n
    }
}

const fn top_bytes() -> usize {
    let mut n = "queries=".len() + dec_digits(u64::MAX);
    n += " rate=".len() + dec_digits(u64::MAX);
    n += "\nhitrate=".len() + dec_digits(100);
    n += "\ntop-name".len();
    let mut i = 0;
    while i < 8 {
        n += 1 + 48 + 1 + dec_digits(u32::MAX as u64);
        i += 1;
    }
    n += "\ntop-type".len();
    i = 0;
    while i < 8 {
        // An unknown qtype prints as a decimal u16. 65535 is five digits.
        n += 1 + 5 + 1 + dec_digits(u32::MAX as u64);
        i += 1;
    }
    n += "\ntop-src".len();
    i = 0;
    while i < 8 {
        // `255.255.255.255` is 15 bytes.
        n += 1 + 15 + 1 + dec_digits(u32::MAX as u64);
        i += 1;
    }
    n += 1;
    if n > TOP_CAP {
        TOP_CAP
    } else {
        n
    }
}

const fn hex64() -> usize {
    // `0x` plus 16 digits of `u64::MAX`.
    18
}

const fn dec_digits(mut value: u64) -> usize {
    let mut n = 1;
    while value >= 10 {
        value /= 10;
        n += 1;
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_old_2048_byte_page_drops_the_tail() {
        let n = debug_page_worst_case();
        assert!(n > 2048, "worst case {n}");
        assert!(n > 4096, "syscall cap must rise with the page");
        assert_eq!(n, 5303);
        assert_eq!(n, DEBUG_PAGE_CAP);
        assert_eq!(WARM_BYTES, 1701);
    }

    #[test]
    fn section_lengths_match_the_rendered_text() {
        let shut = format!(
            "shut prev valid mode={} p0_fin={:x}/{:x} p1_fin={:x}/{:x} pv={:x}/{:x} ntf={}/{:x}\n",
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX
        );
        assert_eq!(shut.len(), shut_bytes());
        let task = format!(
            "telnet draining restarts={} ec=0x{:x} elr=0x{:x} far=0x{:x} at={} uptime_ms={} ticks={} pages=544\n",
            u32::MAX,
            u64::MAX,
            u64::MAX,
            u64::MAX,
            u64::MAX,
            u64::MAX,
            u64::MAX
        );
        assert_eq!(task.len(), task_bytes("telnet", 544));
        let cpu = format!(
            "cpu 0 user={} kern={} idle={}\n",
            u64::MAX,
            u64::MAX,
            u64::MAX
        );
        assert_eq!(cpu.len(), cpu_bytes());
        assert_eq!(dec_digits(u64::MAX), 20);
        assert_eq!(dec_digits(0), 1);
        assert_eq!(hex64(), "0xffffffffffffffff".len());
        assert_eq!(rendered_page().len(), DEBUG_PAGE_CAP);
    }

    fn rendered_page() -> String {
        let mut page = String::new();
        page.push_str(&format!(
            "shut prev valid mode={} p0_fin={:x}/{:x} p1_fin={:x}/{:x} pv={:x}/{:x} ntf={}/{:x}\n",
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX,
            u32::MAX
        ));
        page.push_str("hdmi_reboot_notify off\n");
        page.push_str("hdmi_hpd_wait_ms 30000\n");
        for _ in 0..WARM_SLOTS {
            page.push_str(&"x".repeat(WARM_LINE));
            page.push('\n');
        }
        let names = [
            "dns", "http", "spin", "log", "telnet", "vnc", "hdmi", "block", "ntp", "watchdog",
        ];
        let pages = [544u64, 544, 2, 37, 101, 357, 41, 544, 49, 49];
        for (name, pages) in names.iter().zip(pages) {
            page.push_str(&format!(
                "{name} draining restarts={} ec=0x{:x} elr=0x{:x} far=0x{:x} at={} uptime_ms={} ticks={} pages={pages}\n",
                u32::MAX,
                u64::MAX,
                u64::MAX,
                u64::MAX,
                u64::MAX,
                u64::MAX,
                u64::MAX
            ));
        }
        page.push_str(&format!(
            "free_pages=4096\nasids=31\nfds=240\nlimit=5\nup={}\n",
            u64::MAX
        ));
        for cpu in 0..CPUS {
            page.push_str(&format!(
                "cpu {cpu} user={} kern={} idle={}\n",
                u64::MAX,
                u64::MAX,
                u64::MAX
            ));
        }
        page.push_str(&format!("heap used={} size={}\n", u64::MAX, u64::MAX));
        page.push_str(&format!(
            "net rx={}/{} tx={}/{}\n",
            u32::MAX,
            u64::MAX,
            u32::MAX,
            u64::MAX
        ));
        let cache =
            format!(
            "cache slots={} used={} free={} hits={} misses={} evictions={} reaped={} bytes={}\n",
            u64::MAX, u64::MAX, u64::MAX, u64::MAX, u64::MAX, u64::MAX, u64::MAX, u64::MAX
        );
        page.push_str(&cache[..cache.len().min(CACHE_CAP)]);
        let mut top = format!(
            "queries={} rate={}\nhitrate=100\ntop-name",
            u64::MAX,
            u64::MAX
        );
        for _ in 0..8 {
            top.push(' ');
            top.push_str(&"n".repeat(48));
            top.push('=');
            top.push_str(&u32::MAX.to_string());
        }
        top.push_str("\ntop-type");
        for _ in 0..8 {
            top.push(' ');
            top.push_str("65535=");
            top.push_str(&u32::MAX.to_string());
        }
        top.push_str("\ntop-src");
        for _ in 0..8 {
            top.push(' ');
            top.push_str("255.255.255.255=");
            top.push_str(&u32::MAX.to_string());
        }
        top.push('\n');
        page.push_str(&top[..top.len().min(TOP_CAP)]);
        page
    }
}
