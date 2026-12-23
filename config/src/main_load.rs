//! Boot handling for `CONFIG.JSN`.
//!
//! A missing file is distinct from a file that is already on the volume
//! and cannot be used. The second case leaves those bytes on disk.

/// Presence of `CONFIG.JSN` when the kernel loads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Disk {
    /// The file is not on the volume.
    Missing,
    /// The file is on the volume and parsed.
    Valid,
    /// The file is on the volume and could not be read or parsed.
    Unreadable,
}

/// What boot does after inspecting `CONFIG.JSN`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    /// Use the parsed file.
    UseFile,
    /// `CONFIG.JSN` is missing. Write the development defaults.
    WriteDefault,
    /// `CONFIG.JSN` is missing. Enter first-boot setup and do not write.
    SetupMissing,
    /// The file is unreadable. Keep it and run with defaults in memory.
    KeepUnreadable,
    /// The file is unreadable. Keep it and enter first-boot setup.
    SetupUnreadable,
}

/// Decide the boot action from the file state and the setup feature.
pub fn decide(disk: Disk, first_boot_setup: bool) -> Action {
    match disk {
        Disk::Valid => Action::UseFile,
        Disk::Missing if first_boot_setup => Action::SetupMissing,
        Disk::Missing => Action::WriteDefault,
        Disk::Unreadable if first_boot_setup => Action::SetupUnreadable,
        Disk::Unreadable => Action::KeepUnreadable,
    }
}

/// `true` only when boot may create `CONFIG.JSN` from the defaults.
pub fn writes_defaults(action: Action) -> bool {
    matches!(action, Action::WriteDefault)
}

/// Classify `CONFIG.JSN` text. `None` means the file is missing.
///
/// A present document is valid only when [`crate::accept_main`] accepts it.
pub fn disk_from_text(text: Option<&str>) -> Disk {
    match text {
        None => Disk::Missing,
        Some(text) if crate::accept_main(text).is_ok() => Disk::Valid,
        Some(_) => Disk::Unreadable,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::string::String;

    fn sample() -> String {
        String::from(
            r#"{"version":1,"network":{"mode":"dhcp","ip":"10.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000},"dns":{"cache_size":1024,"cache_reap_interval_secs":5,"upstreams":["8.8.8.8"],"blocklist":[],"records":[]},"http":{"port":80,"username":"admin","password":"admin"},"display":{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0}}"#,
        )
    }

    /// Apply one boot to an in-memory `CONFIG.JSN`. Defaults are written
    /// only for [`Action::WriteDefault`]. Every other action leaves the
    /// bytes that were already there.
    fn boot(disk: &mut Option<String>, first_boot_setup: bool) -> Action {
        let action = decide(disk_from_text(disk.as_deref()), first_boot_setup);
        if writes_defaults(action) {
            *disk = Some(String::from("DEFAULT"));
        }
        action
    }

    fn assert_kept(original: &str, first_boot_setup: bool, expect: Action) {
        let mut disk = Some(String::from(original));
        let action = boot(&mut disk, first_boot_setup);
        assert_eq!(action, expect);
        assert!(!writes_defaults(action));
        assert_eq!(disk.as_deref(), Some(original));
    }

    #[test]
    fn valid_config_is_used_and_left_in_place() {
        let text = sample();
        assert_eq!(disk_from_text(Some(&text)), Disk::Valid);
        assert_kept(&text, false, Action::UseFile);
        assert_kept(&text, true, Action::UseFile);
        assert_eq!(decide(Disk::Valid, false), Action::UseFile);
        assert_eq!(decide(Disk::Valid, true), Action::UseFile);
    }

    #[test]
    fn missing_config_writes_defaults_only_when_setup_is_off() {
        assert_eq!(disk_from_text(None), Disk::Missing);
        let mut disk = None;
        assert_eq!(boot(&mut disk, false), Action::WriteDefault);
        assert_eq!(disk.as_deref(), Some("DEFAULT"));

        let mut disk = None;
        assert_eq!(boot(&mut disk, true), Action::SetupMissing);
        assert!(disk.is_none());
        assert!(!writes_defaults(Action::SetupMissing));
    }

    #[test]
    fn unknown_key_leaves_the_existing_file() {
        let bad = sample().replace("\"hdmi\":0}", "\"hdmi\":0,\"extra\":1}");
        assert!(crate::accept_main(&bad)
            .unwrap_err()
            .message
            .contains("unknown"));
        assert_eq!(disk_from_text(Some(&bad)), Disk::Unreadable);
        assert_kept(&bad, false, Action::KeepUnreadable);
        assert_kept(&bad, true, Action::SetupUnreadable);
    }

    #[test]
    fn invalid_json_leaves_the_existing_file() {
        let bad = "{";
        assert!(crate::accept_main(bad).is_err());
        assert_eq!(disk_from_text(Some(bad)), Disk::Unreadable);
        assert_kept(bad, false, Action::KeepUnreadable);
        assert_kept(bad, true, Action::SetupUnreadable);
    }

    #[test]
    fn out_of_range_value_leaves_the_existing_file() {
        let bad = sample().replace("\"cache_size\":1024", "\"cache_size\":0");
        assert!(crate::accept_main(&bad)
            .unwrap_err()
            .message
            .contains("out of bounds"));
        assert_eq!(disk_from_text(Some(&bad)), Disk::Unreadable);
        assert_kept(&bad, false, Action::KeepUnreadable);
        assert_kept(&bad, true, Action::SetupUnreadable);
    }

    #[test]
    fn unreadable_actions_never_write_defaults() {
        assert!(!writes_defaults(Action::KeepUnreadable));
        assert!(!writes_defaults(Action::SetupUnreadable));
        assert!(!writes_defaults(Action::UseFile));
        assert!(writes_defaults(Action::WriteDefault));
        assert_eq!(decide(Disk::Unreadable, false), Action::KeepUnreadable);
        assert_eq!(decide(Disk::Unreadable, true), Action::SetupUnreadable);
    }
}
