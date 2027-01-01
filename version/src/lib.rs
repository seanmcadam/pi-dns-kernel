//! Release string for this tree.
//!
//! Major stays 0 and minor is 6. When the minor or major changes, the
//! displayed patch starts at 0 and then increases by one for each later
//! pull request in that line (`0.6.<n>`). Bump it in this file when opening
//! a pull request. The kernel banner, the telnet log, `/status`, and the
//! firmware page all read [`VERSION`].

#![cfg_attr(not(test), no_std)]

macro_rules! release {
    () => {
        "0.6.13"
    };
}

/// `0.6.<n>` within the current minor. The patch starts at 0 and increases by one for each later pull request. Bump the literal in `release` when opening a PR.
pub const VERSION: &str = release!();

/// One boot line. The UART, HDMI console, and telnet preface print this.
pub const VERSION_LINE: &str = concat!("version ", release!());

/// Bytes matched against the tail of `KERNEL8.IMG` and `KERNEL8.NEW`.
/// The linker keeps this at the end of the image, so one short read can
/// tell which file is the kernel that is running.
pub const BOOT_ID_STR: &str = concat!("pi4dns-boot-id:", release!());

pub mod panel;

#[used]
#[link_section = ".bootid"]
pub static BOOT_ID: [u8; 32] = {
    let bytes = BOOT_ID_STR.as_bytes();
    let mut out = [0u8; 32];
    let mut i = 0;
    while i < bytes.len() && i < out.len() {
        out[i] = bytes[i];
        i += 1;
    }
    out
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_names_the_pull_request() {
        assert_eq!(VERSION, "0.6.13");
        assert_eq!(VERSION_LINE, "version 0.6.13");
        assert!(VERSION.starts_with("0.6."));
        let patch: u32 = VERSION
            .rsplit_once('.')
            .expect("patch")
            .1
            .parse()
            .expect("patch");
        assert_eq!(patch, 13);
        assert!(BOOT_ID_STR.ends_with(VERSION));
        assert!(BOOT_ID.starts_with(BOOT_ID_STR.as_bytes()));
        assert_eq!(BOOT_ID[BOOT_ID_STR.len()], 0);
    }
}
