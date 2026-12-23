//! First-boot admin password setup.
//!
//! Armed from [`crate::config_manager`] when `CONFIG.JSN` is missing,
//! unreadable, or has no HTTP password. The one-time token comes from
//! [`crate::rng`] and is printed once. The chosen password is never logged.

use core::sync::atomic::{AtomicBool, Ordering};

use spin::Mutex;

static ACTIVE: AtomicBool = AtomicBool::new(false);
static PRINTED: AtomicBool = AtomicBool::new(false);
static TOKEN: Mutex<[u8; config::first_boot::TOKEN_HEX]> =
    Mutex::new([0; config::first_boot::TOKEN_HEX]);

/// Draw a token, keep it, and print it once on the console log.
pub fn arm() {
    if ACTIVE.load(Ordering::Acquire) {
        return;
    }
    let mut raw = [0u8; config::first_boot::TOKEN_BYTES];
    crate::rng::fill(&mut raw);
    let token = config::first_boot::token_from_bytes(&raw);
    *TOKEN.lock() = token;
    ACTIVE.store(true, Ordering::Release);
    print_once(&token);
}

fn print_once(token: &[u8; config::first_boot::TOKEN_HEX]) {
    if PRINTED.swap(true, Ordering::AcqRel) {
        return;
    }
    if let Ok(text) = core::str::from_utf8(token) {
        log::info!("first-boot token: {text}");
    }
}

pub fn active() -> bool {
    ACTIVE.load(Ordering::Acquire)
}

/// Finish setup. `0` on success. The password is not logged.
pub fn complete(token: &[u8], password: &[u8]) -> Result<(), i64> {
    if !active() {
        return Err(-4);
    }
    let stored = *TOKEN.lock();
    if !config::first_boot::token_matches(&stored, token) {
        return Err(-1);
    }
    let Ok(password) = core::str::from_utf8(password) else {
        return Err(-4);
    };
    if config::first_boot::validate_password(password, &stored).is_err() {
        return Err(-4);
    }
    crate::config_manager::commit_setup_password(password).map_err(|_| -5)?;
    *TOKEN.lock() = [0; config::first_boot::TOKEN_HEX];
    ACTIVE.store(false, Ordering::Release);
    log::info!("first-boot password set");
    Ok(())
}
