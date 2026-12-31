//! First-boot admin password setup.
//!
//! Development builds leave Cargo feature `first-boot-setup` off. A missing
//! or unreadable `CONFIG.JSN` then keeps the historical `admin`/`admin`
//! login, so a boot is never blocked on a password prompt.
//!
//! With the feature on, a missing file, an unreadable file, or a config
//! whose HTTP password is empty enters setup. The kernel prints a one-time
//! token, `/setup` accepts a new password, and normal admin routes stay
//! closed until that password is stored.

use alloc::string::{String, ToString};

use crate::{
    check, constant_time_eq, format_document, main_fields, parse, Error, Value, AUTH_SECRET_MAX,
    SECRET_MAX,
};

/// Random bytes drawn for one setup token.
pub const TOKEN_BYTES: usize = 16;
/// Lowercase hex digits printed for that token.
pub const TOKEN_HEX: usize = TOKEN_BYTES * 2;
/// Shortest admin password the setup form accepts.
pub const PASSWORD_MIN: usize = 8;

/// `true` when this build stops for first-boot password setup.
pub const fn enabled() -> bool {
    cfg!(feature = "first-boot-setup")
}

/// `true` when `password` is a stored admin credential.
fn password_configured(password: &str) -> bool {
    !password.is_empty()
}

/// Whether this boot must enter first-boot setup.
///
/// `file_ok` is `true` when `CONFIG.JSN` was read and parsed. A development
/// build always returns `false`.
pub fn needs_setup(file_ok: bool, password: &str) -> bool {
    enabled() && (!file_ok || !password_configured(password))
}

/// Encode `raw` as [`TOKEN_HEX`] lowercase hex digits.
pub fn token_from_bytes(raw: &[u8; TOKEN_BYTES]) -> [u8; TOKEN_HEX] {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = [0u8; TOKEN_HEX];
    let mut i = 0;
    while i < TOKEN_BYTES {
        out[i * 2] = HEX[(raw[i] >> 4) as usize];
        out[i * 2 + 1] = HEX[(raw[i] & 0x0f) as usize];
        i += 1;
    }
    out
}

/// Constant-time compare of the stored setup token and a guess.
pub fn token_matches(secret: &[u8], guess: &[u8]) -> bool {
    constant_time_eq(secret, guess)
}

/// Why a candidate admin password was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordError {
    Empty,
    TooShort,
    TooLong,
    NotPrintable,
    IsAdmin,
    ReusesToken,
}

impl PasswordError {
    pub fn text(self) -> &'static str {
        match self {
            Self::Empty => "password: empty",
            Self::TooShort => "password: too short",
            Self::TooLong => "password: too long",
            Self::NotPrintable => "password: out of bounds",
            Self::IsAdmin => "password: admin is not allowed",
            Self::ReusesToken => "password: must not reuse the setup token",
        }
    }
}

/// Check a new admin password against the setup rules.
///
/// The password must be printable ASCII, at least [`PASSWORD_MIN`] bytes,
/// at most [`SECRET_MAX`] bytes, not `"admin"`, and not the one-time token.
pub fn validate_password(password: &str, token: &[u8]) -> Result<(), PasswordError> {
    if password.is_empty() {
        return Err(PasswordError::Empty);
    }
    if password == "admin" {
        return Err(PasswordError::IsAdmin);
    }
    if password.len() < PASSWORD_MIN {
        return Err(PasswordError::TooShort);
    }
    if password.len() > SECRET_MAX {
        return Err(PasswordError::TooLong);
    }
    if !password.bytes().all(|byte| (0x20..=0x7e).contains(&byte)) {
        return Err(PasswordError::NotPrintable);
    }
    if token_matches(token, password.as_bytes()) {
        return Err(PasswordError::ReusesToken);
    }
    Ok(())
}

/// How HTTP should treat `path` while setup may be active.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    /// Serve the dedicated setup page.
    Setup,
    /// Leave the request on the normal authenticated admin path.
    Admin,
    /// Browser request for an admin page: send the client to `/setup`.
    RedirectSetup,
    /// API or non-HTML request while setup is active.
    RefuseSetup,
    /// `/setup` after setup has finished.
    SetupGone,
}

/// Classify `path` for the current setup state.
///
/// `wants_html` is the same browser check `/status` already uses. A
/// development build never reports setup as active, so this returns
/// [`Route::Admin`] except that `/setup` is [`Route::SetupGone`].
pub fn route(setup_active: bool, path: &str, wants_html: bool) -> Route {
    if path == "/setup" {
        return if setup_active {
            Route::Setup
        } else {
            Route::SetupGone
        };
    }
    if !setup_active {
        return Route::Admin;
    }
    if wants_html {
        Route::RedirectSetup
    } else {
        Route::RefuseSetup
    }
}

/// Why a setup submission was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitError {
    Inactive,
    BadToken,
    Password(PasswordError),
}

impl SubmitError {
    pub fn text(self) -> &'static str {
        match self {
            Self::Inactive => "setup is not active",
            Self::BadToken => "setup token rejected",
            Self::Password(err) => err.text(),
        }
    }
}

/// In-memory first-boot state. The kernel holds one of these.
#[derive(Clone)]
pub struct Session {
    active: bool,
    token: [u8; TOKEN_HEX],
}

impl Session {
    /// Setup is off. Token bytes are zero.
    pub const fn idle() -> Self {
        Self {
            active: false,
            token: [0; TOKEN_HEX],
        }
    }

    /// Start setup with a token encoded from `raw`.
    pub fn begin(raw: &[u8; TOKEN_BYTES]) -> Self {
        Self {
            active: true,
            token: token_from_bytes(raw),
        }
    }

    pub fn is_active(&self) -> bool {
        self.active
    }

    pub fn token(&self) -> &[u8; TOKEN_HEX] {
        &self.token
    }

    /// Accept `token` and `password`, then leave setup.
    ///
    /// On success the token bytes are cleared. The caller stores
    /// `password` and must not log it.
    pub fn submit(&mut self, token: &[u8], password: &str) -> Result<(), SubmitError> {
        if !self.active {
            return Err(SubmitError::Inactive);
        }
        if !token_matches(&self.token, token) {
            return Err(SubmitError::BadToken);
        }
        validate_password(password, &self.token).map_err(SubmitError::Password)?;
        self.token = [0; TOKEN_HEX];
        self.active = false;
        Ok(())
    }
}

/// Write `password` into `CONFIG.JSN` text and pretty-print the document.
///
/// Other fields stay as they were. The result uses the same pretty-print
/// rules as a normal config save.
pub fn store_password(text: &str, password: &str) -> Result<String, Error> {
    if password.len() > AUTH_SECRET_MAX {
        return Err(Error::new("http.password", "out of bounds"));
    }
    let mut value = parse(text)?;
    set_http_password(&mut value, password)?;
    check(&value, main_fields())?;
    format_document(&value)
}

fn set_http_password(value: &mut Value, password: &str) -> Result<(), Error> {
    let Value::Object(root) = value else {
        return Err(Error::new("$", "expected object"));
    };
    let Some((_, http)) = root.iter_mut().find(|(key, _)| key == "http") else {
        return Err(Error::new("http", "missing field"));
    };
    let Value::Object(fields) = http else {
        return Err(Error::new("http", "expected object"));
    };
    if let Some((_, slot)) = fields.iter_mut().find(|(key, _)| key == "password") {
        *slot = Value::String(password.to_string());
    } else {
        fields.push((
            String::from("password"),
            Value::String(password.to_string()),
        ));
    }
    Ok(())
}

/// Default `CONFIG.JSN` text used when setup writes the first file.
///
/// `password` replaces the development default. The document is compact
/// JSON; [`store_password`] pretty-prints it.
pub fn default_document(password: &str) -> Result<String, Error> {
    store_password(crate::DEFAULT_MAIN_JSON, password)
}

/// Form body keys posted to `POST /setup`.
pub fn posted_setup(body: &str) -> Result<(String, String), Error> {
    let token_raw = crate::form_value(body, "token").unwrap_or("");
    let pass_raw = crate::form_value(body, "password").unwrap_or("");
    let token = crate::decode_form_value(token_raw)?;
    let password = crate::decode_form_value(pass_raw)?;
    Ok((token, password))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> String {
        String::from(crate::DEFAULT_MAIN_JSON)
    }

    #[test]
    fn development_build_does_not_require_setup() {
        if enabled() {
            assert!(needs_setup(false, ""));
            assert!(needs_setup(false, "admin"));
            assert!(needs_setup(true, ""));
            assert!(!needs_setup(true, "correct-horse"));
        } else {
            assert!(!needs_setup(false, ""));
            assert!(!needs_setup(false, "admin"));
            assert!(!needs_setup(true, ""));
            assert!(!needs_setup(true, "admin"));
            assert!(!enabled());
        }
    }

    #[test]
    fn token_hex_is_lowercase_and_stable() {
        let raw = [
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd,
            0xee, 0xff,
        ];
        let token = token_from_bytes(&raw);
        assert_eq!(&token, b"00112233445566778899aabbccddeeff");
        assert!(token_matches(&token, b"00112233445566778899aabbccddeeff"));
        assert!(!token_matches(&token, b"00112233445566778899aabbccddee00"));
        assert!(!token_matches(&token, b"short"));
    }

    #[test]
    fn password_rules_reject_weak_admin_and_token_reuse() {
        let token = b"00112233445566778899aabbccddeeff";
        assert_eq!(validate_password("", token), Err(PasswordError::Empty));
        assert_eq!(
            validate_password("short", token),
            Err(PasswordError::TooShort)
        );
        assert_eq!(
            validate_password("admin", token),
            Err(PasswordError::IsAdmin)
        );
        assert_eq!(
            validate_password("00112233445566778899aabbccddeeff", token),
            Err(PasswordError::ReusesToken)
        );
        let long = "a".repeat(SECRET_MAX + 1);
        assert_eq!(validate_password(&long, token), Err(PasswordError::TooLong));
        assert_eq!(
            validate_password("bad\npass", token),
            Err(PasswordError::NotPrintable)
        );
        assert!(validate_password("correct1", token).is_ok());
    }

    #[test]
    fn setup_routes_refuse_admin_pages_until_password_is_set() {
        assert_eq!(route(true, "/setup", true), Route::Setup);
        assert_eq!(route(true, "/setup", false), Route::Setup);
        assert_eq!(route(true, "/status", false), Route::RefuseSetup);
        assert_eq!(route(true, "/config", true), Route::RedirectSetup);
        assert_eq!(route(true, "/block", false), Route::RefuseSetup);
        assert_eq!(route(true, "/logs", false), Route::RefuseSetup);
        assert_eq!(route(true, "/debug", false), Route::RefuseSetup);
        assert_eq!(route(true, "/firmware", true), Route::RedirectSetup);
        assert_eq!(route(false, "/status", false), Route::Admin);
        assert_eq!(route(false, "/setup", true), Route::SetupGone);
    }

    #[test]
    fn session_rejects_bad_token_and_weak_password_then_accepts() {
        let raw = [0xabu8; TOKEN_BYTES];
        let mut session = Session::begin(&raw);
        assert!(session.is_active());
        let token = session.token().to_vec();
        assert_eq!(
            session.submit(b"ffffffffffffffffffffffffffffffff", "correct1"),
            Err(SubmitError::BadToken)
        );
        assert!(session.is_active());
        assert_eq!(
            session.submit(&token, "admin"),
            Err(SubmitError::Password(PasswordError::IsAdmin))
        );
        assert_eq!(
            session.submit(&token, "short"),
            Err(SubmitError::Password(PasswordError::TooShort))
        );
        let token_text = core::str::from_utf8(&token).unwrap();
        assert_eq!(
            session.submit(&token, token_text),
            Err(SubmitError::Password(PasswordError::ReusesToken))
        );
        session.submit(&token, "correct1").unwrap();
        assert!(!session.is_active());
        assert_eq!(session.token(), &[0; TOKEN_HEX]);
        assert_eq!(
            session.submit(&token, "another1"),
            Err(SubmitError::Inactive)
        );
    }

    #[test]
    fn store_password_pretty_prints_and_keeps_other_fields() {
        let stored = store_password(&sample(), "correct1").unwrap();
        assert!(stored.contains('\n'));
        assert!(stored.contains("  \"http\":"));
        assert!(stored.contains("\"password\": \"correct1\""));
        assert!(stored.contains("\"username\": \"admin\""));
        assert!(stored.contains("\"cache_size\": 1024"));
        assert!(!stored.contains("\"password\": \"admin\""));
        let again = store_password(&stored, "correct1").unwrap();
        assert_eq!(again, stored);
    }

    #[test]
    fn default_document_is_pretty_and_uses_the_new_password() {
        let stored = default_document("firstboot").unwrap();
        assert!(stored.starts_with("{\n"));
        assert!(stored.contains("\"password\": \"firstboot\""));
        crate::accept_main(&stored).unwrap();
    }

    #[test]
    fn posted_setup_reads_token_and_password() {
        let (token, password) = posted_setup("token=abc&password=correct1").unwrap();
        assert_eq!(token, "abc");
        assert_eq!(password, "correct1");
        let (token, password) = posted_setup("password=p%40ssword&token=aa").unwrap();
        assert_eq!(token, "aa");
        assert_eq!(password, "p@ssword");
    }

    #[test]
    fn idle_session_is_inactive() {
        let session = Session::idle();
        assert!(!session.is_active());
        let mut session = session;
        assert_eq!(
            session.submit(b"00", "correct1"),
            Err(SubmitError::Inactive)
        );
    }

    #[test]
    fn error_text_covers_every_variant() {
        assert_eq!(PasswordError::Empty.text(), "password: empty");
        assert_eq!(PasswordError::TooShort.text(), "password: too short");
        assert_eq!(PasswordError::TooLong.text(), "password: too long");
        assert_eq!(
            PasswordError::NotPrintable.text(),
            "password: out of bounds"
        );
        assert_eq!(
            PasswordError::IsAdmin.text(),
            "password: admin is not allowed"
        );
        assert_eq!(
            PasswordError::ReusesToken.text(),
            "password: must not reuse the setup token"
        );
        assert_eq!(SubmitError::Inactive.text(), "setup is not active");
        assert_eq!(SubmitError::BadToken.text(), "setup token rejected");
        assert_eq!(
            SubmitError::Password(PasswordError::Empty).text(),
            "password: empty"
        );
        assert_eq!(
            SubmitError::Password(PasswordError::TooLong).text(),
            "password: too long"
        );
        assert_eq!(
            SubmitError::Password(PasswordError::NotPrintable).text(),
            "password: out of bounds"
        );
    }

    #[test]
    fn password_boundaries_and_printable_range() {
        let token = b"00112233445566778899aabbccddeeff";
        let min = "a".repeat(PASSWORD_MIN);
        let max = "b".repeat(SECRET_MAX);
        assert!(validate_password(&min, token).is_ok());
        assert!(validate_password(&max, token).is_ok());
        assert_eq!(
            validate_password(&"c".repeat(PASSWORD_MIN - 1), token),
            Err(PasswordError::TooShort)
        );
        assert_eq!(validate_password(" spaceok", token), Ok(()));
        assert_eq!(validate_password("tilde~~1", token), Ok(()));
        assert_eq!(
            validate_password("del\u{7f}pass", token),
            Err(PasswordError::NotPrintable)
        );
        assert_eq!(
            validate_password("tab\tpass", token),
            Err(PasswordError::NotPrintable)
        );
        assert!(!token_matches(token, b""));
        assert!(!token_matches(b"", token));
    }

    #[test]
    fn store_password_rejects_bad_documents_and_inserts_a_missing_field() {
        let too_long = "p".repeat(AUTH_SECRET_MAX + 1);
        let err = store_password(&sample(), &too_long).unwrap_err();
        assert_eq!(err.path, "http.password");
        assert_eq!(err.message, "out of bounds");
        let max = "q".repeat(SECRET_MAX);
        assert!(store_password(&sample(), &max).is_ok());
        let over_schema = "q".repeat(SECRET_MAX + 1);
        let err = store_password(&sample(), &over_schema).unwrap_err();
        assert_eq!(err.path, "http.password");
        assert_eq!(err.message, "out of bounds");

        let err = store_password("{", "correct1").unwrap_err();
        assert_eq!(err.message, "malformed json");
        let err = store_password("[]", "correct1").unwrap_err();
        assert_eq!(err.path, "$");
        assert_eq!(err.message, "expected object");
        let err = store_password("{\"version\":1}", "correct1").unwrap_err();
        assert_eq!(err.path, "http");
        assert_eq!(err.message, "missing field");
        let err = store_password(
            r#"{"version":1,"network":{"mode":"dhcp","ip":"10.0.2.15","netmask":"255.255.255.0","gateway":"10.0.2.2","timeout_ms":3000},"dns":{"cache_size":1024,"cache_reap_interval_secs":5,"upstreams":["8.8.8.8"],"blocklist":[],"records":[]},"http":"nope","display":{"vnc":0,"vnc_port":5900,"vnc_password":"","hdmi":0}}"#,
            "correct1",
        )
        .unwrap_err();
        assert_eq!(err.path, "http");
        assert_eq!(err.message, "expected object");

        let without = sample().replace(",\"password\":\"admin\"", "");
        let stored = store_password(&without, "inserted1").unwrap();
        assert!(stored.contains("\"password\": \"inserted1\""));
        crate::accept_main(&stored).unwrap();

        let err = store_password(&sample(), "").unwrap_err();
        assert_eq!(err.path, "http.password");
        assert_eq!(err.message, "out of bounds");
    }

    #[test]
    fn posted_setup_missing_keys_and_malformed_forms() {
        let (token, password) = posted_setup("").unwrap();
        assert_eq!(token, "");
        assert_eq!(password, "");
        let (token, password) = posted_setup("token=abc").unwrap();
        assert_eq!(token, "abc");
        assert_eq!(password, "");
        let (token, password) = posted_setup("password=hello+world").unwrap();
        assert_eq!(token, "");
        assert_eq!(password, "hello world");
        let err = posted_setup("token=%ZZ&password=ok").unwrap_err();
        assert_eq!(err.message, "malformed form");
        let err = posted_setup("token=%2&password=ok").unwrap_err();
        assert_eq!(err.message, "malformed form");
        let long = std::format!("password={}", "a".repeat(crate::UPLOAD_MAX + 1));
        let err = posted_setup(&long).unwrap_err();
        assert!(err.message.contains("upload exceeds"));
    }

    #[test]
    fn default_document_rejects_an_overlong_password() {
        let err = default_document(&"z".repeat(AUTH_SECRET_MAX + 1)).unwrap_err();
        assert_eq!(err.path, "http.password");
        assert!(default_document(&"y".repeat(SECRET_MAX)).is_ok());
    }

    #[test]
    fn routes_cover_setup_gone_and_inactive_html() {
        assert_eq!(route(false, "/setup", false), Route::SetupGone);
        assert_eq!(route(false, "/config", true), Route::Admin);
        assert_eq!(route(true, "/", true), Route::RedirectSetup);
        assert_eq!(route(true, "/", false), Route::RefuseSetup);
    }

    #[test]
    fn submit_reports_empty_long_and_unprintable_passwords() {
        let raw = [0x11u8; TOKEN_BYTES];
        let mut session = Session::begin(&raw);
        let token = session.token().to_vec();
        assert_eq!(
            session.submit(&token, ""),
            Err(SubmitError::Password(PasswordError::Empty))
        );
        let long = "a".repeat(SECRET_MAX + 1);
        assert_eq!(
            session.submit(&token, &long),
            Err(SubmitError::Password(PasswordError::TooLong))
        );
        assert_eq!(
            session.submit(&token, "bad\npass"),
            Err(SubmitError::Password(PasswordError::NotPrintable))
        );
        assert!(session.is_active());
        session.submit(&token, "correct1").unwrap();
        assert!(!session.is_active());
    }

    #[test]
    fn needs_setup_reads_the_stored_password_when_enabled() {
        assert!(password_configured("correct-horse"));
        assert!(!password_configured(""));
        if enabled() {
            assert!(needs_setup(true, ""));
            assert!(!needs_setup(true, "correct-horse"));
        } else {
            assert!(!needs_setup(true, ""));
            assert!(!enabled());
        }
    }
}
