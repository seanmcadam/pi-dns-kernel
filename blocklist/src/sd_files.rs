//! Classify FAT root names for SD-card inventory and cleanup.
//!
//! Only exact known names and patterns are reclaimable. Directories,
//! protected kernel files, and anything unrecognized stay on the card.
//! Host tests live here because `cargo test --lib` does not compile the
//! kernel binary.

/// What a root entry is allowed to be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// Never deleted. Live config, firmware, caches still named by
    /// `BLOCK.JSN`, current log archives, and every directory.
    Protected,
    /// Replace leftovers: `CFG.TMP`, `LOGC.TMP`, `BLK.TMP`, `BLKDB.TMP`,
    /// `BLOCK.TMP`, and a `.OLD` spare whose live `.JSN` is present.
    Scratch,
    /// Eight hex digits plus `.LST` or `.NFO` whose stem matches no URL
    /// in `BLOCK.JSN`.
    OrphanCache,
    /// `LOGk.TXT` with `k` above the configured archive count.
    OldLogArchive,
    /// Not a kernel name. Shown, never deleted.
    Unknown,
}

/// Bit 0 scratch, bit 1 orphan cache, bit 2 old log archive.
pub const MASK_SCRATCH: u32 = 1;
pub const MASK_ORPHAN: u32 = 2;
pub const MASK_OLDLOG: u32 = 4;
pub const MASK_ALL: u32 = MASK_SCRATCH | MASK_ORPHAN | MASK_OLDLOG;

impl Class {
    /// Inventory label. HTTP groups the table by this word.
    pub const fn label(self) -> &'static str {
        match self {
            Class::Protected => "protected",
            Class::Scratch => "scratch",
            Class::OrphanCache => "orphan",
            Class::OldLogArchive => "oldlog",
            Class::Unknown => "unknown",
        }
    }

    /// Category bit for [`MASK_ALL`]. Protected and unknown are 0.
    pub const fn bit(self) -> u32 {
        match self {
            Class::Scratch => MASK_SCRATCH,
            Class::OrphanCache => MASK_ORPHAN,
            Class::OldLogArchive => MASK_OLDLOG,
            Class::Protected | Class::Unknown => 0,
        }
    }

    /// True only for the three reclaimable classes.
    pub const fn reclaimable(self) -> bool {
        self.bit() != 0
    }
}

/// Live card facts the classifier needs. Cache stems are the eight hex
/// digits of every URL in `BLOCK.JSN`, enabled or disabled.
pub struct Refs<'a> {
    pub stems: &'a [[u8; 8]],
    pub log_archives: u32,
    pub config_jsn: bool,
    pub log_jsn: bool,
    pub block_jsn: bool,
}

/// Classify one root name. `is_dir` covers `CRASH` and every other folder.
pub fn classify(name: &str, is_dir: bool, refs: &Refs<'_>) -> Class {
    if is_dir {
        return Class::Protected;
    }
    if eq_ci(name, "CFG.TMP")
        || eq_ci(name, "LOGC.TMP")
        || eq_ci(name, "BLK.TMP")
        || eq_ci(name, "BLKDB.TMP")
        || eq_ci(name, "BLOCK.TMP")
    {
        return Class::Scratch;
    }
    if eq_ci(name, "CFG.OLD") {
        return if refs.config_jsn {
            Class::Scratch
        } else {
            Class::Protected
        };
    }
    if eq_ci(name, "LOGC.OLD") {
        return if refs.log_jsn {
            Class::Scratch
        } else {
            Class::Protected
        };
    }
    if eq_ci(name, "BLK.OLD") {
        return if refs.block_jsn {
            Class::Scratch
        } else {
            Class::Protected
        };
    }
    if protected_name(name) {
        return Class::Protected;
    }
    if let Some(stem) = cache_stem(name) {
        if refs.stems.contains(&stem) {
            return Class::Protected;
        }
        return Class::OrphanCache;
    }
    if let Some(index) = log_archive_index(name) {
        if index > refs.log_archives {
            return Class::OldLogArchive;
        }
        return Class::Protected;
    }
    Class::Unknown
}

/// Stem of `XXXXXXXX.LST` / `XXXXXXXX.NFO` from [`crate::list_file`].
pub fn stem_of_url(url: &str) -> [u8; 8] {
    let name = crate::list_file(url);
    let mut stem = [0u8; 8];
    stem.copy_from_slice(&name[..8]);
    stem
}

fn protected_name(name: &str) -> bool {
    if PROTECTED.iter().any(|item| eq_ci(name, item)) {
        return true;
    }
    if eq_ci(name, "KERNEL_2712.IMG") || eq_ci(name, "BOOTCODE.BIN") {
        return true;
    }
    firmware_ext(name)
}

/// Boot firmware extensions. Overlay directories are already directories.
fn firmware_ext(name: &str) -> bool {
    ends_ci(name, ".ELF")
        || ends_ci(name, ".DAT")
        || ends_ci(name, ".DTB")
        || ends_ci(name, ".DTBO")
}

fn cache_stem(name: &str) -> Option<[u8; 8]> {
    let bytes = name.as_bytes();
    if bytes.len() != 12 || bytes[8] != b'.' {
        return None;
    }
    let ext = [
        bytes[9].to_ascii_uppercase(),
        bytes[10].to_ascii_uppercase(),
        bytes[11].to_ascii_uppercase(),
    ];
    if ext != *b"LST" && ext != *b"NFO" {
        return None;
    }
    let mut stem = [0u8; 8];
    let mut i = 0;
    while i < 8 {
        let digit = bytes[i].to_ascii_uppercase();
        if !digit.is_ascii_hexdigit() {
            return None;
        }
        stem[i] = digit;
        i += 1;
    }
    Some(stem)
}

/// `LOG1.TXT` .. `LOG16.TXT`. `LOG.TXT` is not an archive.
fn log_archive_index(name: &str) -> Option<u32> {
    let bytes = name.as_bytes();
    if bytes.len() < 8 || bytes.len() > 9 {
        return None;
    }
    if !eq_ci(&name[..3], "LOG") || !eq_ci(&name[bytes.len() - 4..], ".TXT") {
        return None;
    }
    let digits = &bytes[3..bytes.len() - 4];
    if digits.is_empty() || digits.len() > 2 {
        return None;
    }
    if digits[0] == b'0' {
        return None;
    }
    let mut value = 0u32;
    for digit in digits {
        if !digit.is_ascii_digit() {
            return None;
        }
        value = value * 10 + u32::from(digit - b'0');
    }
    if (1..=16).contains(&value) {
        Some(value)
    } else {
        None
    }
}

fn eq_ci(name: &str, upper: &str) -> bool {
    let left = name.as_bytes();
    let right = upper.as_bytes();
    left.len() == right.len()
        && left
            .iter()
            .zip(right.iter())
            .all(|(byte, want)| byte.to_ascii_uppercase() == *want)
}

fn ends_ci(name: &str, upper_suffix: &str) -> bool {
    let left = name.as_bytes();
    let right = upper_suffix.as_bytes();
    left.len() >= right.len() && eq_ci(&name[left.len() - right.len()..], upper_suffix)
}

/// Exact names that cleanup never deletes. Scratch `.TMP` names and the
/// three `.OLD` spares are classified above. Firmware temps stay here:
/// boot scrub and restore own them.
const PROTECTED: &[&str] = &[
    "NET.PND",
    "KERNEL8.IMG",
    "KERNEL8.NEW",
    "KERNEL8.BAK",
    "KN8.TMP",
    "KN8.OLD",
    "KN8B.TMP",
    "KN8B.OLD",
    "K2712.IMG",
    "K2712.NEW",
    "K2712.BAK",
    "K2712.TMP",
    "K2712.OLD",
    "FWTEST.BIN",
    "FWTEST.TMP",
    "FW.OLD",
    "TRYBOOT.TXT",
    "TRYB.TMP",
    "TRYB.OLD",
    "CONFIG.TXT",
    "CONFIG.JSN",
    "CONFIG.BAK",
    "BLOCK.JSN",
    "LOG.JSN",
    "LOG.TXT",
    "BLOCK.DB",
    "BLOCK.IDX",
    "TESTCA.DER",
    "KSTAT.TXT",
    "BSTAT.TXT",
    "FWRES.TXT",
    "HDMISHUT.TXT",
    "VCLOG.TXT",
    "VCLOGPRE.TXT",
    "HDMIREC.BIN",
];

#[cfg(test)]
mod tests {
    use super::*;

    fn make_refs<'a>(stems: &'a [[u8; 8]], archives: u32, live: (bool, bool, bool)) -> Refs<'a> {
        Refs {
            stems,
            log_archives: archives,
            config_jsn: live.0,
            log_jsn: live.1,
            block_jsn: live.2,
        }
    }

    fn live() -> (bool, bool, bool) {
        (true, true, true)
    }

    #[test]
    fn directories_are_protected() {
        let refs = make_refs(&[], 3, live());
        assert_eq!(classify("CRASH", true, &refs), Class::Protected);
        assert_eq!(classify("overlays", true, &refs), Class::Protected);
        assert_eq!(classify("CFG.TMP", true, &refs), Class::Protected);
    }

    #[test]
    fn every_protected_name_stays_protected() {
        let refs = make_refs(&[], 3, live());
        for name in PROTECTED {
            assert_eq!(classify(name, false, &refs), Class::Protected, "{name}");
            let lower = name.to_ascii_lowercase();
            assert_eq!(classify(&lower, false, &refs), Class::Protected, "{lower}");
        }
        for name in [
            "start4.elf",
            "FIXUP4.DAT",
            "bcm2711-rpi-4-b.dtb",
            "bootcode.bin",
            "kernel_2712.img",
            "overlay_map.dtb",
            "vc4-kms-v3d.dtbo",
        ] {
            assert_eq!(classify(name, false, &refs), Class::Protected, "{name}");
        }
    }

    #[test]
    fn firmware_temps_stay_protected() {
        let refs = make_refs(&[], 3, live());
        for name in [
            "KN8.TMP",
            "KN8.OLD",
            "KN8B.TMP",
            "KN8B.OLD",
            "K2712.TMP",
            "K2712.OLD",
            "FWTEST.TMP",
            "FW.OLD",
            "TRYB.TMP",
            "TRYB.OLD",
        ] {
            assert_eq!(classify(name, false, &refs), Class::Protected, "{name}");
        }
    }

    #[test]
    fn scratch_tmp_is_always_scratch() {
        let refs = make_refs(&[], 3, (false, false, false));
        for name in ["CFG.TMP", "logc.tmp", "BLK.TMP", "blkdb.tmp", "BLOCK.TMP"] {
            assert_eq!(classify(name, false, &refs), Class::Scratch, "{name}");
        }
    }

    #[test]
    fn old_spare_needs_the_live_jsn() {
        let with = make_refs(&[], 3, live());
        let without = make_refs(&[], 3, (false, false, false));
        assert_eq!(classify("CFG.OLD", false, &with), Class::Scratch);
        assert_eq!(classify("cfg.old", false, &without), Class::Protected);
        assert_eq!(classify("LOGC.OLD", false, &with), Class::Scratch);
        assert_eq!(classify("LOGC.OLD", false, &without), Class::Protected);
        assert_eq!(classify("BLK.OLD", false, &with), Class::Scratch);
        assert_eq!(classify("BLK.OLD", false, &without), Class::Protected);
        let only_config = make_refs(&[], 3, (true, false, false));
        assert_eq!(classify("CFG.OLD", false, &only_config), Class::Scratch);
        assert_eq!(classify("LOGC.OLD", false, &only_config), Class::Protected);
        assert_eq!(classify("BLK.OLD", false, &only_config), Class::Protected);
    }

    #[test]
    fn referenced_caches_are_protected_including_disabled_lists() {
        let enabled = stem_of_url("https://example.test/enabled.txt");
        let disabled = stem_of_url("https://example.test/disabled.txt");
        let stems = [enabled, disabled];
        let refs = make_refs(&stems, 3, live());
        let enabled_lst = crate::list_file("https://example.test/enabled.txt");
        let disabled_nfo = crate::meta_file("https://example.test/disabled.txt");
        let enabled_name = core::str::from_utf8(&enabled_lst).unwrap();
        let disabled_name = core::str::from_utf8(&disabled_nfo).unwrap();
        assert_eq!(classify(enabled_name, false, &refs), Class::Protected);
        assert_eq!(
            classify(&disabled_name.to_ascii_lowercase(), false, &refs),
            Class::Protected
        );
        assert_eq!(classify("DEADBEEF.LST", false, &refs), Class::OrphanCache);
        assert_eq!(classify("deadbeef.nfo", false, &refs), Class::OrphanCache);
        assert_eq!(classify("NOTHEXZZ.LST", false, &refs), Class::Unknown);
        assert_eq!(classify("SHORT.LST", false, &refs), Class::Unknown);
    }

    #[test]
    fn log_archive_threshold_follows_the_configured_count() {
        let refs = make_refs(&[], 3, live());
        assert_eq!(classify("LOG.TXT", false, &refs), Class::Protected);
        assert_eq!(classify("LOG1.TXT", false, &refs), Class::Protected);
        assert_eq!(classify("log3.txt", false, &refs), Class::Protected);
        assert_eq!(classify("LOG4.TXT", false, &refs), Class::OldLogArchive);
        assert_eq!(classify("LOG16.TXT", false, &refs), Class::OldLogArchive);
        let none = make_refs(&[], 0, live());
        assert_eq!(classify("LOG1.TXT", false, &none), Class::OldLogArchive);
        let all = make_refs(&[], 16, live());
        assert_eq!(classify("LOG16.TXT", false, &all), Class::Protected);
        assert_eq!(classify("LOG0.TXT", false, &refs), Class::Unknown);
        assert_eq!(classify("LOG17.TXT", false, &refs), Class::Unknown);
    }

    #[test]
    fn unknown_and_foreign_names_are_not_reclaimable() {
        let refs = make_refs(&[], 3, live());
        for name in ["FOO.DIA", "bar.org", "NOTES.TXT", "README", "CACHE.LST"] {
            let class = classify(name, false, &refs);
            assert_eq!(class, Class::Unknown, "{name}");
            assert!(!class.reclaimable(), "{name}");
        }
        assert!(!Class::Protected.reclaimable());
        assert!(Class::Scratch.reclaimable());
        assert_eq!(Class::Scratch.bit() & MASK_SCRATCH, MASK_SCRATCH);
        assert_eq!(Class::OrphanCache.label(), "orphan");
        assert_eq!(Class::OldLogArchive.label(), "oldlog");
    }
}
