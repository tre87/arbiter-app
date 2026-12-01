// Who may open a shared terminal: the password, the per-share link, the browser session
// that follows a login, and the limits on guessing.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::IpAddr;
use std::time::{Duration, Instant};

use argon2::password_hash::{PasswordHash, PasswordHasher, PasswordVerifier, SaltString};
use argon2::Argon2;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;

pub const MIN_PASSWORD: usize = 8;

// `__Host-`: the browser only accepts it over HTTPS, for this host alone, path `/`.
pub const COOKIE: &str = "__Host-arbiter-web";

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut b = [0u8; N];
    getrandom::getrandom(&mut b).expect("the operating system's random source");
    b
}

// 256 bits, URL-safe. Used for share links and session cookies.
pub fn random_token() -> String {
    URL_SAFE_NO_PAD.encode(random_bytes::<32>())
}

// An Argon2id PHC string, the form kept in the settings.
pub fn hash_password(password: &str) -> Result<String, String> {
    if password.chars().count() < MIN_PASSWORD {
        return Err(format!("The password needs at least {MIN_PASSWORD} characters."));
    }
    let salt = SaltString::encode_b64(&random_bytes::<16>()).map_err(|e| e.to_string())?;
    Argon2::default().hash_password(password.as_bytes(), &salt).map(|h| h.to_string()).map_err(|e| e.to_string())
}

pub fn verify_password(hash: &str, password: &str) -> bool {
    PasswordHash::new(hash).is_ok_and(|h| Argon2::default().verify_password(password.as_bytes(), &h).is_ok())
}

// Failed logins an address gets before it has to wait.
const FREE_FAILURES: u32 = 4;
const FIRST_LOCK: Duration = Duration::from_secs(30);
const MAX_LOCK: Duration = Duration::from_secs(15 * 60);
// Failures from all addresses together inside `GLOBAL_WINDOW` before every login waits:
// the per-address count alone does not slow a guesser with many addresses.
const GLOBAL_FAILURES: usize = 20;
const GLOBAL_WINDOW: Duration = Duration::from_secs(60);
// Addresses remembered; past it the map is cleared, which only forgives.
const MAX_TRACKED: usize = 4096;

#[derive(Default)]
pub struct Lockout {
    per_ip: HashMap<IpAddr, (u32, Option<Instant>)>,
    recent: VecDeque<Instant>,
}

impl Lockout {
    // Err: how long this address still has to wait before a password is even looked at.
    pub fn check(&mut self, ip: IpAddr, now: Instant) -> Result<(), Duration> {
        while self.recent.front().is_some_and(|t| now.duration_since(*t) > GLOBAL_WINDOW) {
            self.recent.pop_front();
        }
        if self.recent.len() >= GLOBAL_FAILURES {
            let oldest = self.recent[self.recent.len() - GLOBAL_FAILURES];
            return Err(GLOBAL_WINDOW.saturating_sub(now.duration_since(oldest)).max(Duration::from_secs(1)));
        }
        match self.per_ip.get(&ip) {
            Some((_, Some(until))) if *until > now => Err(*until - now),
            _ => Ok(()),
        }
    }

    pub fn fail(&mut self, ip: IpAddr, now: Instant) {
        self.recent.push_back(now);
        if self.per_ip.len() >= MAX_TRACKED && !self.per_ip.contains_key(&ip) {
            self.per_ip.clear();
        }
        let entry = self.per_ip.entry(ip).or_insert((0, None));
        entry.0 += 1;
        if entry.0 > FREE_FAILURES {
            let doublings = (entry.0 - FREE_FAILURES - 1).min(16);
            entry.1 = Some(now + (FIRST_LOCK * 2u32.pow(doublings)).min(MAX_LOCK));
        }
    }

    pub fn succeed(&mut self, ip: IpAddr) {
        self.per_ip.remove(&ip);
    }
}

// Browser sessions: the random ids handed out as cookies. Memory only, so quitting
// Arbiter signs every browser out.
#[derive(Default)]
pub struct Sessions(HashSet<String>);

impl Sessions {
    pub fn open(&mut self) -> String {
        let id = random_token();
        self.0.insert(id.clone());
        id
    }

    pub fn holds(&self, cookie_header: Option<&str>) -> bool {
        cookie_value(cookie_header).is_some_and(|v| self.0.contains(v))
    }

    pub fn clear(&mut self) {
        self.0.clear();
    }
}

fn cookie_value(header: Option<&str>) -> Option<&str> {
    header?.split(';').find_map(|part| part.trim().strip_prefix(COOKIE)?.strip_prefix('='))
}

pub fn set_cookie(id: &str) -> String {
    format!("{COOKIE}={id}; Path=/; Secure; HttpOnly; SameSite=Strict")
}

// A browser sends `Origin` with every WebSocket handshake and every form post, and a page
// cannot forge it. Requiring it to name this very host keeps another site, open in the
// same browser, from using the session.
pub fn same_origin(origin: Option<&str>, host: Option<&str>) -> bool {
    match (origin, host) {
        (Some(origin), Some(host)) => origin.strip_prefix("https://").is_some_and(|o| o.eq_ignore_ascii_case(host)),
        _ => false,
    }
}

// Whether a frame from a browser is a terminal's answer to a query, not typing. The pane's
// own terminal has already answered the program; a second answer would be typed into it.
// The page swallows these itself (see `page/app.js`); this is the second guard. A cursor
// position report (`CSI r ; c R`) is not listed: a modified F3 has the same shape.
pub fn is_terminal_reply(bytes: &[u8]) -> bool {
    let Some(rest) = bytes.strip_prefix(b"\x1b") else { return false };
    match rest {
        // Focus in and out: the pane has a focus of its own.
        b"[I" | b"[O" => true,
        // Device attributes, mode reports, XTVERSION and other private reports.
        [b'[', b'?' | b'>' | b'=', .., last] => matches!(last, b'c' | b'y' | b'n' | b'u' | b'S' | b't'),
        // Colour and other OSC reports, device control strings: only with their
        // terminator, since Alt+] and Alt+P are the first two bytes alone.
        [b']' | b'P', .., b'\x1b', b'\\'] | [b']' | b'P', _, .., b'\x07'] => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_password_verifies_against_its_own_hash_only() {
        let hash = hash_password("correct horse").unwrap();
        assert!(hash.starts_with("$argon2id$"));
        assert!(verify_password(&hash, "correct horse"));
        assert!(!verify_password(&hash, "correct horsf"));
        assert!(!verify_password("", "correct horse"));
        assert!(!verify_password("not a hash", "correct horse"));
        assert!(hash_password("short").is_err());
        assert_ne!(hash, hash_password("correct horse").unwrap(), "salted");
    }

    #[test]
    fn tokens_are_long_and_never_repeat() {
        let (a, b) = (random_token(), random_token());
        assert_eq!(a.len(), 43);
        assert_ne!(a, b);
        assert!(a.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-' || c == b'_'));
    }

    #[test]
    fn repeated_failures_lock_an_address_out_for_longer_each_time() {
        let ip: IpAddr = "10.0.0.5".parse().unwrap();
        let other: IpAddr = "10.0.0.6".parse().unwrap();
        let t0 = Instant::now();
        let mut l = Lockout::default();
        for _ in 0..FREE_FAILURES {
            assert!(l.check(ip, t0).is_ok());
            l.fail(ip, t0);
        }
        assert!(l.check(ip, t0).is_ok(), "the free tries do not lock");
        l.fail(ip, t0);
        assert_eq!(l.check(ip, t0), Err(FIRST_LOCK));
        assert!(l.check(other, t0).is_ok(), "another address is not held up");
        let t1 = t0 + FIRST_LOCK;
        assert!(l.check(ip, t1).is_ok());
        l.fail(ip, t1);
        assert_eq!(l.check(ip, t1), Err(FIRST_LOCK * 2));
        l.succeed(ip);
        assert!(l.check(ip, t1).is_ok());
    }

    #[test]
    fn many_addresses_failing_together_hold_every_login() {
        let t0 = Instant::now();
        let mut l = Lockout::default();
        for i in 0..GLOBAL_FAILURES {
            l.fail(IpAddr::from([10, 0, 1, i as u8]), t0);
        }
        let fresh: IpAddr = "10.9.9.9".parse().unwrap();
        assert!(l.check(fresh, t0).is_err());
        assert!(l.check(fresh, t0 + GLOBAL_WINDOW + Duration::from_secs(1)).is_ok());
    }

    #[test]
    fn a_session_is_known_by_its_cookie_alone() {
        let mut s = Sessions::default();
        let id = s.open();
        assert!(s.holds(Some(&format!("{COOKIE}={id}"))));
        assert!(s.holds(Some(&format!("theme=dark; {COOKIE}={id}; other=1"))));
        assert!(!s.holds(Some(&format!("{COOKIE}={id}x"))));
        assert!(!s.holds(Some(&format!("x{COOKIE}={id}"))));
        assert!(!s.holds(None));
        s.clear();
        assert!(!s.holds(Some(&format!("{COOKIE}={id}"))));
    }

    #[test]
    fn only_a_page_from_this_host_passes_the_origin_check() {
        assert!(same_origin(Some("https://10.0.0.2:7443"), Some("10.0.0.2:7443")));
        assert!(same_origin(Some("https://Mac.local:7443"), Some("mac.local:7443")));
        assert!(!same_origin(Some("https://evil.example"), Some("10.0.0.2:7443")));
        assert!(!same_origin(Some("http://10.0.0.2:7443"), Some("10.0.0.2:7443")));
        assert!(!same_origin(Some("https://10.0.0.2:7443.evil.example"), Some("10.0.0.2:7443")));
        assert!(!same_origin(None, Some("10.0.0.2:7443")));
        assert!(!same_origin(Some("null"), Some("10.0.0.2:7443")));
    }

    #[test]
    fn a_terminals_answers_are_told_from_typing() {
        for reply in [&b"\x1b[?1;2c"[..], b"\x1b[>0;276;0c", b"\x1b[I", b"\x1b[O", b"\x1b]11;rgb:0000/0000/0000\x1b\\", b"\x1bP1$r0m\x1b\\", b"\x1b[?2004;1$y"] {
            assert!(is_terminal_reply(reply), "{:?}", String::from_utf8_lossy(reply));
        }
        for typed in [&b"a"[..], b"\r", b"\x1b", b"\x1b[A", b"\x1bOA", b"\x1b[Z", b"\x1b[1;2R", b"\x1b[<0;10;5M", b"\x1b[200~", b"\x03", b"\x1b[3~", b"\x1b]", b"\x1bP"] {
            assert!(!is_terminal_reply(typed), "{:?}", String::from_utf8_lossy(typed));
        }
    }
}
