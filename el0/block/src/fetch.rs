//! HTTPS and HTTP downloads for block lists.
//!
//! One download follows up to five redirects and will not leave HTTPS for
//! HTTP. A redirect that stays on the same host is followed. A redirect that
//! changes host is refused when the address that would be connected is local
//! to the Pi; the decision is [`blocklist::redirect`]. The request is
//! HTTP/1.1 so hosts that reject HTTP/1.0 still answer, and a chunked body is
//! decoded. Certificate time checks run only when the caller passes a synced
//! Unix time. Plain HTTP is accepted so a lab server and public hosts-format
//! lists that are still published over HTTP can be used. HTTPS checks the
//! chain against the baked-in roots, plus TESTCA.DER from the card when that
//! file is present. The TLS client random and the ephemeral key are syscall
//! 84. The millisecond counter is not a seed.

use alloc::boxed::Box;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicI64, AtomicUsize, Ordering};
use embedded_io::{ErrorType, Read, Write};
use embedded_tls::blocking::{
    Aes128GcmSha256, Certificate, CertificateEntryRef, CertificateRef, CertificateVerifyRef,
    CryptoProvider, TlsCipherSuite, TlsClock, TlsConfig, TlsConnection, TlsContext, TlsError,
    TlsVerifier,
};
use embedded_tls::pki::CertVerifier;
use embedded_tls::SignatureScheme;
use p256::ecdsa::{signature::SignerMut, DerSignature, SigningKey};
use p256::SecretKey;

use crate::syscall::{
    sys, time_ms, BLOCK, RANDOM, TCP_CONNECT, TCP_RECV, TCP_SEND, UDP_BIND, UDP_RECV, UDP_SEND,
    YIELD,
};

const ISRG1: &[u8] = include_bytes!("../roots/isrgx1.der");
const ISRG2: &[u8] = include_bytes!("../roots/isrgx2.der");
const ISRG_YR: &[u8] = include_bytes!("../roots/isrgyr.der");
const DIGI: &[u8] = include_bytes!("../roots/digicertg2.der");
const GSIGN: &[u8] = include_bytes!("../roots/globalsign.der");
const STAR: &[u8] = include_bytes!("../roots/starfieldg2.der");
const UTRSA: &[u8] = include_bytes!("../roots/usertrustrsa.der");
const UTECC: &[u8] = include_bytes!("../roots/usertrustecc.der");

/// Issuer of the last certificate selects the anchor. The subjects do not
/// overlap. ISRG X1 still verifies the cross-signed Let's Encrypt chains
/// from raw.githubusercontent.com and oisd.nl. GlobalSign Root CA is the
/// issuer on the Google Trust Services chain v.firebog.net sends. Starfield
/// G2 is the issuer on the Amazon chain s3.amazonaws.com sends. USERTrust
/// RSA and ECC are the issuers on gitlab.com and github.com.
const ROOTS: &[&[u8]] = &[ISRG1, ISRG2, ISRG_YR, DIGI, GSIGN, STAR, UTRSA, UTECC];

static UNIX: AtomicI64 = AtomicI64::new(0);
static DNS_FD: AtomicI64 = AtomicI64::new(-1);

pub fn set_dns(fd: i64) {
    DNS_FD.store(fd, Ordering::Relaxed);
}

/// Bind the block-list DNS socket on port 5353 when it is not already open.
/// A failed bind leaves `DNS_FD` negative so a later resolve can try again.
pub fn ensure_dns() {
    if DNS_FD.load(Ordering::Relaxed) >= 0 {
        return;
    }
    set_dns(sys(UDP_BIND, 5353, 0, 0, 0, 0, 0));
}
static mut EXTRA: [u8; 2048] = [0; 2048];
static EXTRA_LEN: AtomicUsize = AtomicUsize::new(0);

pub struct SysClock;

impl TlsClock for SysClock {
    fn now() -> Option<u64> {
        let now = UNIX.load(Ordering::Relaxed);
        if now <= 0 {
            None
        } else {
            Some(now as u64)
        }
    }
}

/// TLS client random and the P-256 ephemeral key. Each fill is syscall 84.
struct Rng;

fn kernel_draw(buf: &mut [u8]) -> usize {
    let n = buf.len();
    if n == 0 || n > blocklist::random::RANDOM_CAP {
        return 0;
    }
    let rc = sys(RANDOM, buf.as_mut_ptr() as u64, n as u64, 0, 0, 0, 0);
    if rc == n as i64 {
        n
    } else {
        0
    }
}

impl rand_core::RngCore for Rng {
    fn next_u32(&mut self) -> u32 {
        let mut raw = [0u8; 4];
        self.fill_bytes(&mut raw);
        u32::from_le_bytes(raw)
    }

    fn next_u64(&mut self) -> u64 {
        let mut raw = [0u8; 8];
        self.fill_bytes(&mut raw);
        u64::from_le_bytes(raw)
    }

    fn fill_bytes(&mut self, dest: &mut [u8]) {
        if self.try_fill_bytes(dest).is_err() {
            panic!("rng");
        }
    }

    fn try_fill_bytes(&mut self, dest: &mut [u8]) -> Result<(), rand_core::Error> {
        if blocklist::random::fill_tls(dest, kernel_draw) {
            Ok(())
        } else {
            Err(rand_core::Error::from(core::num::NonZeroU32::MIN))
        }
    }
}

impl rand_core::CryptoRng for Rng {}

type Verifier<'a> = CertVerifier<'a, Aes128GcmSha256, SysClock, 6144>;

/// One verifier, built after the chain names its issuer. The unused anchors
/// stay as bytes instead of each holding a certificate buffer.
struct Roots {
    host: [u8; 64],
    host_len: usize,
    active: Option<Box<Verifier<'static>>>,
}

impl Roots {
    fn new() -> Self {
        Self {
            host: [0; 64],
            host_len: 0,
            active: None,
        }
    }

    fn anchor(issuer: &[u8]) -> Option<&'static [u8]> {
        for root in ROOTS {
            if blocklist::cert_name(root, true) == Some(issuer) {
                return Some(*root);
            }
        }
        if EXTRA_LEN.load(Ordering::Relaxed) > 0
            && blocklist::cert_name(extra_bytes(), true) == Some(issuer)
        {
            return Some(extra_bytes());
        }
        None
    }
}

impl TlsVerifier<Aes128GcmSha256> for Roots {
    fn set_hostname_verification(&mut self, hostname: &str) -> Result<(), TlsError> {
        let bytes = hostname.as_bytes();
        if bytes.len() > self.host.len() {
            return Err(TlsError::InvalidCertificate);
        }
        self.host[..bytes.len()].copy_from_slice(bytes);
        self.host_len = bytes.len();
        Ok(())
    }

    fn verify_certificate(
        &mut self,
        transcript: &<Aes128GcmSha256 as TlsCipherSuite>::Hash,
        cert: CertificateRef,
    ) -> Result<(), TlsError> {
        let root = {
            let Some(der) = last_der(&cert) else {
                return Err(TlsError::InvalidCertificate);
            };
            let Some(issuer) = blocklist::cert_name(der, false) else {
                return Err(TlsError::InvalidCertificate);
            };
            Self::anchor(issuer).ok_or(TlsError::InvalidCertificate)?
        };
        let host = core::str::from_utf8(&self.host[..self.host_len])
            .map_err(|_| TlsError::InvalidCertificate)?;
        let mut verifier = Box::new(CertVerifier::new(Certificate::X509(root)));
        verifier.set_hostname_verification(host)?;
        verifier.verify_certificate(transcript, cert)?;
        self.active = Some(verifier);
        Ok(())
    }

    fn verify_signature(&mut self, verify: CertificateVerifyRef) -> Result<(), TlsError> {
        self.active
            .as_mut()
            .ok_or(TlsError::InvalidCertificate)?
            .verify_signature(verify)
    }
}

fn last_der<'a>(cert: &CertificateRef<'a>) -> Option<&'a [u8]> {
    match cert.entries.last()? {
        CertificateEntryRef::X509(der) => Some(*der),
        CertificateEntryRef::RawPublicKey(_) => None,
    }
}

fn extra_bytes() -> &'static [u8] {
    let len = EXTRA_LEN.load(Ordering::Relaxed);
    unsafe { core::slice::from_raw_parts(core::ptr::addr_of!(EXTRA).cast(), len) }
}

struct Provider {
    roots: Roots,
    rng: Rng,
}

impl CryptoProvider for Provider {
    type CipherSuite = Aes128GcmSha256;
    type Signature = DerSignature;

    fn rng(&mut self) -> impl rand_core::CryptoRngCore {
        &mut self.rng
    }

    fn verifier(&mut self) -> Result<&mut impl TlsVerifier<Aes128GcmSha256>, TlsError> {
        Ok(&mut self.roots)
    }

    fn signer(
        &mut self,
    ) -> Result<(impl SignerMut<Self::Signature>, SignatureScheme), TlsError> {
        let secret = SecretKey::from_sec1_der(&[0u8; 0]).map_err(|_| TlsError::InvalidPrivateKey)?;
        Ok((
            SigningKey::from(&secret),
            SignatureScheme::EcdsaSecp256r1Sha256,
        ))
    }
}

#[derive(Debug)]
struct IoErr;

impl core::fmt::Display for IoErr {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("io")
    }
}

impl core::error::Error for IoErr {}

impl embedded_io::Error for IoErr {
    fn kind(&self) -> embedded_io::ErrorKind {
        embedded_io::ErrorKind::Other
    }
}

const IDLE_MS: u64 = 20_000;

struct Sock {
    fd: i64,
    deadline: u64,
}

impl Sock {
    fn note_progress(&mut self) {
        self.deadline = time_ms().saturating_add(IDLE_MS);
    }
}

impl ErrorType for Sock {
    type Error = IoErr;
}

impl Read for Sock {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize, IoErr> {
        let cap = buf.len().min(1024);
        loop {
            if time_ms() > self.deadline {
                return Err(IoErr);
            }
            let n = sys(
                TCP_RECV,
                self.fd as u64,
                buf.as_mut_ptr() as u64,
                cap as u64,
                1,
                0,
                0,
            );
            if n > 0 {
                self.note_progress();
                return Ok(n as usize);
            }
            if n == 0 {
                return Ok(0);
            }
            if n != -11 {
                return Err(IoErr);
            }
            let _ = sys(YIELD, 0, 0, 0, 0, 0, 0);
        }
    }
}

impl Write for Sock {
    fn write(&mut self, buf: &[u8]) -> Result<usize, IoErr> {
        let mut sent = 0;
        while sent < buf.len() {
            if time_ms() > self.deadline {
                return Err(IoErr);
            }
            let end = (sent + 1024).min(buf.len());
            let n = sys(
                TCP_SEND,
                self.fd as u64,
                buf[sent..end].as_ptr() as u64,
                (end - sent) as u64,
                0,
                0,
                0,
            );
            if n == -11 {
                let _ = sys(YIELD, 0, 0, 0, 0, 0, 0);
                continue;
            }
            if n < 0 {
                return Err(IoErr);
            }
            if n == 0 {
                let _ = sys(YIELD, 0, 0, 0, 0, 0, 0);
                continue;
            }
            self.note_progress();
            sent += n as usize;
        }
        Ok(sent)
    }

    fn flush(&mut self) -> Result<(), IoErr> {
        Ok(())
    }
}

struct Url<'a> {
    https: bool,
    host: &'a str,
    port: u16,
    path: &'a str,
}

fn parse_url(url: &str) -> Result<Url<'_>, &'static str> {
    let (https, rest) = if let Some(rest) = url.strip_prefix("https://") {
        (true, rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        (false, rest)
    } else {
        return Err("url");
    };
    let (authority, path) = match rest.split_once('/') {
        Some((host, path)) => (host, path),
        None => (rest, ""),
    };
    if authority.is_empty() || authority.len() > 63 {
        return Err("host");
    }
    let (host, port) = if let Some((host, port)) = authority.rsplit_once(':') {
        let port: u16 = port.parse().map_err(|_| "port")?;
        if port == 0 {
            return Err("port");
        }
        (host, port)
    } else {
        (authority, if https { 443 } else { 80 })
    };
    if host.is_empty() {
        return Err("host");
    }
    let path = if path.is_empty() { "/" } else { path };
    Ok(Url {
        https,
        host,
        port,
        path,
    })
}

fn ipv4(text: &str) -> Option<[u8; 4]> {
    let mut ip = [0u8; 4];
    let mut n = 0;
    for part in text.split('.') {
        if n == 4 {
            return None;
        }
        if part.is_empty() || (part.len() > 1 && part.starts_with('0')) {
            return None;
        }
        ip[n] = part.parse().ok()?;
        n += 1;
    }
    if n == 4 { Some(ip) } else { None }
}

const RESOLVE_BUDGET_MS: u64 = 8_000;
const QUERY_MS: u64 = 2_000;
const CNAME_HOPS: usize = 4;

enum Found {
    Addr([u8; 4]),
    Cname(usize),
    Miss,
}

fn resolve(host: &str, dns: &[[u8; 4]]) -> Result<[u8; 4], &'static str> {
    if let Some(ip) = ipv4(host) {
        return Ok(ip);
    }
    ensure_dns();
    if dns.is_empty() || DNS_FD.load(Ordering::Relaxed) < 0 {
        return Err("dns");
    }
    let mut name = [0u8; 253];
    let bytes = host.as_bytes();
    if bytes.is_empty() || bytes.len() > name.len() {
        return Err("name");
    }
    name[..bytes.len()].copy_from_slice(bytes);
    let mut name_len = bytes.len();
    let budget = time_ms().saturating_add(RESOLVE_BUDGET_MS);
    for hop in 0..CNAME_HOPS {
        if time_ms() >= budget {
            return Err("dns");
        }
        let mut current = [0u8; 253];
        current[..name_len].copy_from_slice(&name[..name_len]);
        let label = core::str::from_utf8(&current[..name_len]).map_err(|_| "name")?;
        match ask(label, dns, budget, hop, &mut name)? {
            Found::Addr(ip) => return Ok(ip),
            Found::Cname(n) => name_len = n,
            Found::Miss => return Err("dns"),
        }
    }
    Err("dns")
}

fn ask(
    host: &str,
    dns: &[[u8; 4]],
    budget: u64,
    hop: usize,
    name: &mut [u8; 253],
) -> Result<Found, &'static str> {
    for (index, server) in dns.iter().copied().enumerate() {
        if time_ms() >= budget {
            break;
        }
        let id = (time_ms() as u16) ^ 0x4b31 ^ (hop as u16) ^ ((index as u16) << 4);
        match ask_one(host, server, budget, id, name) {
            Found::Miss => continue,
            found => return Ok(found),
        }
    }
    Ok(Found::Miss)
}

fn ask_one(host: &str, dns: [u8; 4], budget: u64, id: u16, name: &mut [u8; 253]) -> Found {
    let mut query = [0u8; 512];
    let Some(len) = ntp::write_a_query(&mut query, id, host.as_bytes()) else {
        return Found::Miss;
    };
    let fd = DNS_FD.load(Ordering::Relaxed);
    let packed = u32::from_be_bytes(dns);
    if sys(UDP_SEND, fd as u64, query.as_ptr() as u64, len as u64, packed as u64, 53, 0) != 0 {
        return Found::Miss;
    }
    let deadline = time_ms().saturating_add(QUERY_MS).min(budget);
    let mut buf = [0u8; 512];
    let mut addr = [0u8; 8];
    while time_ms() < deadline {
        let n = sys(
            UDP_RECV,
            fd as u64,
            buf.as_mut_ptr() as u64,
            buf.len() as u64,
            addr.as_mut_ptr() as u64,
            1,
            0,
        );
        if n > 0 {
            let from_ip = [addr[0], addr[1], addr[2], addr[3]];
            let from_port = u16::from_be_bytes([addr[4], addr[5]]);
            if !ntp::dns_from_resolver(from_ip, from_port, dns) {
                let _ = sys(YIELD, 0, 0, 0, 0, 0, 0);
                continue;
            }
            let packet = &buf[..n as usize];
            if let Some(ip) = ntp::read_a(packet, id, host.as_bytes()) {
                return Found::Addr(ip);
            }
            if let Some(got) = ntp::read_cname(packet, id, host.as_bytes(), name) {
                return Found::Cname(got);
            }
        }
        let _ = sys(YIELD, 0, 0, 0, 0, 0, 0);
    }
    Found::Miss
}

fn load_extra() {
    if EXTRA_LEN.load(Ordering::Relaxed) != 0 {
        return;
    }
    let n = sys(
        BLOCK,
        12,
        core::ptr::addr_of_mut!(EXTRA) as u64,
        2048,
        0,
        0,
        0,
    );
    if n > 0 {
        EXTRA_LEN.store(n as usize, Ordering::Relaxed);
    }
}

fn connect(ip: [u8; 4], port: u16) -> Result<i64, &'static str> {
    let fd = sys(TCP_CONNECT, u32::from_be_bytes(ip) as u64, port as u64, 0, 0, 0, 0);
    if fd < 0 {
        Err("connect")
    } else {
        Ok(fd)
    }
}

enum Stop {
    /// TLS close_notify. The bytes already received may be the whole body.
    Clean,
    /// Timeout or a broken record. A partial body must not be published.
    Fail,
}

enum Body {
    Done,
    Redirect(alloc::string::String),
}

/// GitHub's raw redirect carries about 5 KiB of response headers.
const HEADER_MAX: usize = 8192;

fn http_body(
    mut read: impl FnMut(&mut [u8]) -> Result<usize, Stop>,
    mut emit: impl FnMut(&[u8]) -> Result<(), &'static str>,
) -> Result<Body, &'static str> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        let n = match read(&mut buf) {
            Ok(0) | Err(Stop::Clean) | Err(Stop::Fail) => return Err("http"),
            Ok(n) => n,
        };
        if raw.len() + n > HEADER_MAX {
            return Err("http");
        }
        raw.extend_from_slice(&buf[..n]);
        let Some(split) = raw.windows(4).position(|window| window == b"\r\n\r\n") else {
            continue;
        };
        let headers = raw[..split].to_vec();
        let first = raw[split + 4..].to_vec();
        return match blocklist::http::status_kind(&headers) {
            blocklist::http::StatusKind::Redirect => {
                let loc = blocklist::http::header_value(&headers, "location").ok_or("redirect")?;
                let text = core::str::from_utf8(loc).map_err(|_| "redirect")?;
                Ok(Body::Redirect(alloc::string::String::from(text)))
            }
            blocklist::http::StatusKind::Other => Err("http"),
            blocklist::http::StatusKind::Ok => {
                if blocklist::http::chunked(&headers)? {
                    read_chunked(&first, &mut read, &mut emit)
                } else {
                    read_plain(
                        &first,
                        blocklist::content_length(&headers),
                        &mut read,
                        &mut emit,
                    )
                }
            }
        };
    }
}

fn read_plain(
    first: &[u8],
    expect: Option<usize>,
    read: &mut impl FnMut(&mut [u8]) -> Result<usize, Stop>,
    emit: &mut impl FnMut(&[u8]) -> Result<(), &'static str>,
) -> Result<Body, &'static str> {
    let mut got = 0usize;
    let mut take = first;
    if let Some(max) = expect {
        take = &take[..take.len().min(max)];
    }
    if !take.is_empty() {
        emit(take)?;
        got = take.len();
    }
    let mut buf = [0u8; 1024];
    loop {
        if expect.is_some_and(|max| got >= max) {
            return Ok(Body::Done);
        }
        match read(&mut buf) {
            Ok(0) | Err(Stop::Clean) => {
                return if blocklist::body_complete(expect, got, blocklist::ReadEnd::Clean) {
                    Ok(Body::Done)
                } else {
                    Err("short")
                };
            }
            Ok(n) => {
                let mut take = n;
                if let Some(max) = expect {
                    take = take.min(max.saturating_sub(got));
                }
                if take > 0 {
                    emit(&buf[..take])?;
                    got += take;
                }
            }
            Err(Stop::Fail) => return Err("io"),
        }
    }
}

fn read_chunked(
    first: &[u8],
    read: &mut impl FnMut(&mut [u8]) -> Result<usize, Stop>,
    emit: &mut impl FnMut(&[u8]) -> Result<(), &'static str>,
) -> Result<Body, &'static str> {
    let mut dec = blocklist::http::Chunked::new();
    if !first.is_empty() && dec.push(first, &mut *emit)? {
        return Ok(Body::Done);
    }
    let mut buf = [0u8; 1024];
    loop {
        match read(&mut buf) {
            Ok(0) | Err(Stop::Clean) => return Err("short"),
            Err(Stop::Fail) => return Err("io"),
            Ok(n) => {
                if dec.push(&buf[..n], &mut *emit)? {
                    return Ok(Body::Done);
                }
            }
        }
    }
}

fn push_port(out: &mut Vec<u8>, port: u16) {
    let mut buf = [0u8; 5];
    let mut n = port;
    let mut i = buf.len();
    loop {
        i -= 1;
        buf[i] = b'0' + (n % 10) as u8;
        n /= 10;
        if n == 0 {
            break;
        }
    }
    out.extend_from_slice(&buf[i..]);
}

fn request_bytes(url: &Url<'_>) -> Result<Vec<u8>, &'static str> {
    let mut req = Vec::new();
    req.extend_from_slice(b"GET ");
    if url.path.starts_with('/') {
        req.extend_from_slice(url.path.as_bytes());
    } else {
        req.extend_from_slice(b"/");
        req.extend_from_slice(url.path.as_bytes());
    }
    req.extend_from_slice(b" HTTP/1.1\r\nHost: ");
    req.extend_from_slice(url.host.as_bytes());
    let usual = if url.https { 443 } else { 80 };
    if url.port != usual {
        req.push(b':');
        push_port(&mut req, url.port);
    }
    req.extend_from_slice(b"\r\nUser-Agent: pi-dns\r\nConnection: close\r\n\r\n");
    Ok(req)
}

pub fn download(
    url: &str,
    unix: i64,
    dns: &[[u8; 4]],
    scope: blocklist::redirect::Scope,
    mut emit: impl FnMut(&[u8]) -> Result<(), &'static str>,
) -> Result<(), &'static str> {
    let mut current = alloc::string::String::from(url);
    let mut https_only = current.starts_with("https://");
    let mut followed = 0usize;
    // Empty until the first redirect. The configured URL is not judged.
    let mut from_host = alloc::string::String::new();
    loop {
        // `parsed` borrows `current`. The block ends before a redirect
        // replaces `current` or `from_host`.
        let (outcome, host_now) = {
            let parsed = parse_url(&current)?;
            https_only = https_only || parsed.https;
            if parsed.https && unix <= 0 {
                return Err("clock");
            }
            let prior = if from_host.is_empty() {
                None
            } else {
                Some(from_host.as_str())
            };
            let host_now = alloc::string::String::from(parsed.host);
            let outcome = fetch_one(&parsed, unix, dns, scope, prior, &mut emit)?;
            (outcome, host_now)
        };
        match outcome {
            Body::Done => return Ok(()),
            Body::Redirect(location) => {
                if followed >= blocklist::http::REDIRECT_MAX {
                    return Err("redirect");
                }
                followed += 1;
                current = blocklist::http::resolve_redirect(&current, &location, https_only)?;
                from_host = host_now;
            }
        }
    }
}

fn fetch_one(
    parsed: &Url<'_>,
    unix: i64,
    dns: &[[u8; 4]],
    scope: blocklist::redirect::Scope,
    prior_host: Option<&str>,
    emit: &mut impl FnMut(&[u8]) -> Result<(), &'static str>,
) -> Result<Body, &'static str> {
    let ip = resolve(parsed.host, dns)?;
    if let Some(prior) = prior_host {
        // `ip` is the address `connect` uses, including a literal that never
        // went through DNS. A same-host hop is not judged.
        blocklist::redirect::permit(prior, parsed.host, ip, scope, dns)
            .map_err(blocklist::redirect::Refuse::error)?;
    }
    let fd = connect(ip, parsed.port)?;
    let deadline = time_ms().saturating_add(IDLE_MS);
    let mut sock = Sock { fd, deadline };
    let req = request_bytes(parsed)?;
    let result = if parsed.https {
        UNIX.store(unix, Ordering::Relaxed);
        load_extra();
        https_get(&mut sock, parsed.host, &req, emit)
    } else {
        sock.write_all(&req).map_err(|_| "io")?;
        http_body(|buf| sock.read(buf).map_err(|_| Stop::Fail), emit)
    };
    crate::syscall::close_tcp(fd);
    result
}

fn https_get(
    sock: &mut Sock,
    host: &str,
    req: &[u8],
    emit: impl FnMut(&[u8]) -> Result<(), &'static str>,
) -> Result<Body, &'static str> {
    if host.len() > 63 {
        return Err("host");
    }
    load_extra();
    let mut provider = Box::new(Provider {
        roots: Roots::new(),
        rng: Rng,
    });
    let mut read_buf = vec![0u8; 16640];
    let mut write_buf = vec![0u8; 4096];
    let mut tls = TlsConnection::new(sock, &mut read_buf, &mut write_buf);
    let config = TlsConfig::new().with_server_name(host);
    tls.open(TlsContext::new(&config, provider.as_mut()))
        .map_err(|_| "tls")?;
    tls.write_all(req).map_err(|_| "tls")?;
    tls.flush().map_err(|_| "tls")?;
    http_body(
        |buf| match tls.read(buf) {
            Ok(n) => Ok(n),
            Err(TlsError::ConnectionClosed) => Err(Stop::Clean),
            Err(_) => Err(Stop::Fail),
        },
        emit,
    )
}

