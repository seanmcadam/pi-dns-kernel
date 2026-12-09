#![no_std]
#![no_main]

extern crate alloc;

#[cfg(feature = "board-pi4")]
mod act;
mod addr;
mod block_db;
mod block_mem;
mod block_tab;
mod board;
mod board_id;
mod board_rev;
mod boot;
mod boot_rec;
mod clock;
mod config_manager;
mod console;
mod cpu_stat;
mod crash;
mod crash_rec;
mod debug_page;
mod dhcp_rx;
mod disklog;
mod dns;
mod exception;
mod fault_log;
#[cfg(feature = "board-pi4")]
mod fb_con;
mod fs;
mod fw;
mod gic;
#[cfg(feature = "board-pi4")]
mod hdmi_apply;
#[cfg(feature = "board-pi4")]
mod hdmi_hw;
mod http;
mod interrupts;
mod log_text;
mod logger;
mod memory;
mod mmu;
mod net;
mod panel;
mod panic;
mod percpu;
mod power;
mod rng;
mod smp;
mod spin;
mod supervisor;
mod task;
mod timer;
mod user_fd;

use memory::ALLOCATOR;

core::arch::global_asm!(include_str!("boot.s"));

// 1 only on the Pi 4 image. Assembly does not load this word. The linker
// script's BOOT_PI4_FLAG is patched into a movz, so a stale cache line
// cannot hide it and the load address does not matter.
#[used]
#[no_mangle]
#[cfg(feature = "board-pi4")]
pub static BOOT_PI4: u64 = 1;

#[used]
#[no_mangle]
#[cfg(not(feature = "board-pi4"))]
pub static BOOT_PI4: u64 = 0;

fn uart_write(s: &str) {
    console::write_str(s);
}

fn current_el() -> u64 {
    let el: u64;
    unsafe {
        core::arch::asm!(
            "mrs {el}, CurrentEL",
            el = out(reg) el,
            options(nomem, nostack)
        );
    }
    el >> 2
}

fn report_el(entry_el: u64) {
    uart_write("Entered at EL");
    uart_dec(entry_el);
    uart_write("\r\nRunning at EL");
    uart_dec(current_el());
    uart_write("\r\n");
}

fn uart_dec(mut n: u64) {
    let mut buf = [0u8; 20];
    let mut i = buf.len();
    if n == 0 {
        uart_write("0");
        return;
    }
    while n > 0 {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
    }
    uart_write(core::str::from_utf8(&buf[i..]).unwrap_or("?"));
}

#[no_mangle]
pub extern "C" fn kernel_main(entry_el: u64) -> ! {
    // The watchdog is armed before HDMI, the mailbox, and the card. A stage
    // that never returns expires it. The framebuffer is programmed before
    // the UART and before the strict map.
    boot::open();
    #[cfg(feature = "board-pi4")]
    {
        let _ = fb_con::start_early();
    }
    board::early_init();
    #[cfg(feature = "board-pi4")]
    fb_con::announce();

    uart_write("\r\n=== Pi4 DNS Server Kernel ===\r\n");
    disklog::line(version::VERSION_LINE);
    uart_write("board ");
    uart_write(board::NAME);
    uart_write("\r\n");
    report_el(entry_el);

    uart_write("[0] Enabling MMU and caches...\r\n");
    mmu::init();
    #[cfg(feature = "board-pi4")]
    fb_con::switch_to_nc();
    uart_write("[OK] MMU and caches enabled\r\n");
    boot::stage(boot_rec::STAGE_MMU);
    // Before the firmware-log read. A crashed tryboot used to leave the
    // one-shot flag set, and on Pi 4 rev 1.0/1.1 that flag lives in EEPROM.
    board::disarm_tryboot();
    #[cfg(feature = "board-pi4")]
    fb_con::load_vclog();
    // The firmware-log mailbox just used the same property channel. If the
    // early clear timed out, try once more before any file is opened.
    if !board::tryboot_disarmed() {
        board::disarm_tryboot();
    }

    percpu::init_bsp();

    uart_write("[1] Starting memory allocator...\r\n");
    unsafe {
        ALLOCATOR.init();
    }
    uart_write("[OK] Memory allocator initialized\r\n");

    uart_write("[2] Initializing logger...\r\n");
    logger::init();
    boot::report();
    #[cfg(feature = "board-pi4")]
    fb_con::report();
    uart_write("[OK] Logger initialized\r\n");

    uart_write("[3] Initializing timer...\r\n");
    timer::init();
    boot::stage(boot_rec::STAGE_TIMER);
    uart_write("[OK] Timer initialized\r\n");
    // Before secondaries. A missing RNG register is one caught external
    // abort on this core, not a fault on a core that did not ask for it.
    rng::init();

    uart_write("[4] Initializing interrupts...\r\n");
    interrupts::init();
    uart_write("[OK] Interrupts initialized\r\n");

    uart_write("[4a] Starting secondary cores...\r\n");
    smp::boot(entry_el);
    uart_write("cores online ");
    uart_dec(smp::online() as u64);
    uart_write("\r\n");
    boot::stage(boot_rec::STAGE_SMP);

    uart_write("[4b] Running EL0 tests...\r\n");
    task::run_boot_tests();
    uart_write("[OK] EL0 tests finished\r\n");

    uart_write("[5] Loading config...\r\n");
    boot::stage(boot_rec::STAGE_FS);
    let mounted = match fs::init() {
        Ok(()) => {
            uart_write("[OK] Filesystem mounted\r\n");
            true
        }
        Err(_) => {
            uart_write("[OK] No filesystem, using defaults\r\n");
            false
        }
    };
    boot::after_fs(mounted);
    crash::recover();
    #[cfg(feature = "board-pi4")]
    fb_con::load_last_shut();
    #[cfg(feature = "board-pi4")]
    hdmi_hw::load_shutdown_record();
    #[cfg(feature = "board-pi4")]
    fb_con::store_vclog();
    boot::stage(boot_rec::STAGE_DISPLAY);
    fw::scrub();
    fw::boot_report();
    let config = config_manager::load_config();
    // Publish a valid BLOCK.DB before the block task rebuilds the other
    // half. The DNS task is not running yet, so this read is not a query.
    block_db::load();
    #[cfg(feature = "board-pi4")]
    fb_con::finish_warm_hdmi();
    board_id::report();
    uart_write("[OK] Config loaded\r\n");

    uart_write(dhcp_rx::self_check_line());
    uart_write("\r\n");
    boot::stage(boot_rec::STAGE_NET);
    uart_write("[6] Initializing network...\r\n");
    // A missing NIC skips DNS, HTTP, and telnet. The log task still starts.
    // QEMU virt has a NIC. raspi4b has no GENET, and the Pi 5 image does
    // not drive RP1 Ethernet.
    let net_up = match net::init(&config.network) {
        Ok(()) => {
            uart_write("[OK] Network initialized\r\n");
            true
        }
        Err(_) => {
            uart_write("[WARN] No NIC, DNS HTTP and telnet not started\r\n");
            false
        }
    };

    if net_up {
        uart_write("[7] Initializing DNS server...\r\n");
        dns::init(&config.dns);
        uart_write("[OK] DNS server initialized\r\n");

        uart_write("[8] Initializing HTTP server...\r\n");
        http::init(&config.http);
        uart_write("[OK] HTTP server initialized\r\n");
    } else {
        uart_write("[7] Skipping DNS, HTTP, and telnet without a NIC\r\n");
    }

    uart_write("[9] Creating sockets...\r\n");
    match supervisor::launch(task::LOG_SLOT) {
        Ok(()) => uart_write("[OK] Log task running\r\n"),
        Err(()) => uart_write("[ERROR] Log task failed\r\n"),
    }

    // Log shutdown record now that log task is live
    #[cfg(feature = "board-pi4")]
    hdmi_hw::log_shutdown_record();

    // Log HDMI warm reboot config (3 destinations: UART, LOG.TXT, FAN ring)
    // announce: reaches UART immediately, synchronous write, cannot be dropped.
    // logger::post(1,1,..): queued to log task with persist flag, reaches LOG.TXT and FAN ring.
    // Post bare text (no prefix, no newline); log-el0 adds timestamp/level prefix.
    // Drain loop below guarantees delivery before continuing, so lines cannot be lost.
    #[cfg(feature = "board-pi4")]
    {
        let mode = config_manager::hdmi_warm_reboot_mode();
        let mode_name = match mode {
            0 => "current",
            1 => "linux",
            2 => "untouched",
            _ => "unknown",
        };
        use alloc::format;
        let mode_line = format!("hdmi warm_reboot_mode {} ({})", mode, mode_name);
        logger::announce(&mode_line);
        logger::post(1, 1, mode_line.as_bytes());

        let notify = config_manager::hdmi_reboot_notify();
        let notify_line = format!("hdmi_reboot_notify {}", if notify { "on" } else { "off" });
        logger::announce(&notify_line);
        logger::post(1, 1, notify_line.as_bytes());

        if config_manager::hdmi_skip_phy_powerdown() {
            let skip_line = "hdmi skip_phy_powerdown (mode=0 -> untouched)";
            logger::announce(skip_line);
            logger::post(1, 1, skip_line.as_bytes());
        }
    }

    // Poll log task until queue drains. log-el0 yields after each line (main.rs:79),
    // so poll_log() processes one line per call. Without this, consecutive early log
    // lines stay queued and may be lost. Bounded at 256 iterations (QLEN*2).
    for _ in 0..256 {
        if logger::queue_empty() {
            break;
        }
        task::poll_log();
    }

    match supervisor::launch(task::BLOCK_SLOT) {
        Ok(()) => uart_write("[OK] Block task running\r\n"),
        Err(()) => uart_write("[WARN] Block task failed\r\n"),
    }
    log::info!("{}", version::VERSION_LINE);
    log::info!("boot {}", fw::booted_name());
    log::info!("block region {}", block_mem::size());
    log::info!("hash region {}", block_mem::hash_size());
    if net_up {
        match supervisor::launch(task::DNS_SLOT) {
            Ok(()) => uart_write("[OK] DNS user program running\r\n"),
            Err(()) => uart_write("[ERROR] DNS user program failed\r\n"),
        }
        match supervisor::launch(task::HTTP_SLOT) {
            Ok(()) => uart_write("[OK] HTTP socket created\r\n"),
            Err(()) => uart_write("[ERROR] HTTP socket failed\r\n"),
        }
        match supervisor::launch(task::TELNET_SLOT) {
            Ok(()) => uart_write("[OK] Telnet log listening on port 23\r\n"),
            Err(()) => uart_write("[ERROR] Telnet log failed\r\n"),
        }
        match supervisor::launch(task::NTP_SLOT) {
            Ok(()) => uart_write("[OK] NTP user program running\r\n"),
            Err(()) => uart_write("[WARN] NTP user program failed\r\n"),
        }
        if config.display.vnc {
            match supervisor::launch(task::VNC_SLOT) {
                Ok(()) => uart_write("[OK] VNC task running\r\n"),
                Err(()) => uart_write("[WARN] VNC task failed\r\n"),
            }
        }

        uart_write("\r\n=== Kernel Initialized Successfully ===\r\n");
        uart_write("DNS server listening on port 53\r\n");
        uart_write("HTTP server listening on port 80\r\n");
        uart_write("DNS Server ready\r\n");
        uart_write("Ready for queries...\r\n\r\n");
        boot::serving();
    } else {
        uart_write("\r\n=== Kernel Initialized Without a NIC ===\r\n");
    }
    if config.display.hdmi && crate::board::hdmi_present() {
        match supervisor::launch(task::HDMI_SLOT) {
            Ok(()) => uart_write("[OK] HDMI task running\r\n"),
            Err(()) => uart_write("[WARN] HDMI task failed\r\n"),
        }
    }

    #[cfg(feature = "board-pi4")]
    net::refresh_banner();

    // The early copies were queued without the persist flag, same as any
    // other line saved before the log task. Post them again so `LOG.TXT`
    // keeps the summary, then drain so `/logs` has it before the loop.
    #[cfg(feature = "board-pi4")]
    {
        fb_con::publish_edid_boot();
        for _ in 0..64 {
            if logger::queue_empty() {
                break;
            }
            task::poll_log();
        }
    }

    // Pinned HDMI rows on the Pi 4. The same counters stay on /status.
    // This timer does not write the UART or the scrolling console.
    #[cfg(feature = "board-pi4")]
    let mut next_banner = timer::millis() + 2000;
    #[cfg(feature = "board-pi4")]
    act::enter_loop();
    loop {
        net::poll();
        #[cfg(feature = "board-pi4")]
        fb_con::poll_warm_hdmi();
        task::poll_dns();
        task::poll_http();
        task::poll_block();
        task::poll_log();
        task::poll_telnet();
        task::poll_ntp();
        task::poll_spin();
        task::poll_display();
        let _ = task::schedule_one();
        net::poll();
        power::poll();
        crash::poll();
        crash::flush_user();
        boot::poll();
        config_manager::poll_net_pending();
        fw::poll();
        block_db::poll();
        supervisor::tick();

        #[cfg(feature = "board-pi4")]
        {
            let now = timer::millis();
            act::note_progress(now);
            // The owner sets this while it is inside smoltcp. Two seconds
            // without a return means the poll did not come back. Freeze the
            // panel and stop.
            if net::service::drive_age(now) > 2_000 {
                crash::note(crash_rec::KIND_HANG, b"owner stuck in NIC poll");
                act::halt_with(
                    "owner stuck in NIC poll\nDHCP or RX callback did not return\nno reboot",
                );
            }
            if now >= next_banner {
                next_banner = now + 2000;
                net::refresh_banner();
            }
        }
    }
}
