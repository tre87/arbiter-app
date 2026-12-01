// Loopback tests: a real TLS and WebSocket client against the server on 127.0.0.1, with
// the hub's own runtime thread on the other side.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

use super::*;
use crate::term::VtTerm;

const PASSWORD: &str = "open sesame";
const WAIT: Duration = Duration::from_secs(5);

type Tls = tokio_rustls::client::TlsStream<tokio::net::TcpStream>;
type Ws = tokio_tungstenite::WebSocketStream<Tls>;

struct Rig {
    hub: Hub,
    term: SharedTerm,
    events: Arc<Mutex<Vec<String>>>,
    client: tokio_rustls::TlsConnector,
    listen: Listen,
    dir: std::path::PathBuf,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.hub.stop_all();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn rig(name: &str) -> Rig {
    let dir = std::env::temp_dir().join(format!("arbiter-web-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let identity = cert::generate(&dir, None).unwrap();
    let mut roots = rustls::RootCertStore::empty();
    let pem = std::fs::read(dir.join("cert.pem")).unwrap();
    for der in rustls_pemfile::certs(&mut &pem[..]) {
        roots.add(der.unwrap()).unwrap();
    }
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_root_certificates(roots)
        .with_no_client_auth();
    let hub = Hub::default();
    hub.set_password_hash(&auth::hash_password(PASSWORD).unwrap());
    let events = Arc::new(Mutex::new(Vec::new()));
    let log = events.clone();
    hub.set_event_sink(move |event| {
        log.lock().unwrap().push(match event {
            Event::Input { key, bytes } => format!("input {key} {:?}", String::from_utf8_lossy(&bytes)),
            Event::Paste { key, text } => format!("paste {key} {text:?}"),
            Event::Changed => "changed".to_string(),
        })
    });
    Rig {
        hub,
        term: Arc::new(Mutex::new(VtTerm::new(40, 10))),
        events,
        client: tokio_rustls::TlsConnector::from(Arc::new(config)),
        listen: Listen { bind: IpAddr::V4(Ipv4Addr::LOCALHOST), port: 0, tls: identity.config },
        dir,
    }
}

impl Rig {
    // Shares the rig's terminal and returns the link's token.
    fn share(&self, mode: Mode) -> String {
        let url = self.hub.start_share("pane", self.term.clone(), mode, &self.listen).unwrap();
        url.rsplit('/').next().unwrap().to_string()
    }

    fn port(&self) -> u16 {
        self.hub.port().expect("listening")
    }

    fn host(&self) -> String {
        format!("localhost:{}", self.port())
    }

    fn feed(&self, bytes: &[u8]) {
        self.term.lock().unwrap().feed(bytes);
    }

    async fn tls(&self) -> std::io::Result<Tls> {
        let tcp = tokio::net::TcpStream::connect(("127.0.0.1", self.port())).await?;
        self.client.connect("localhost".try_into().unwrap(), tcp).await
    }

    // One request on a connection of its own. Returns the status and the whole response.
    async fn http(&self, method: &str, path: &str, headers: &[(&str, &str)], body: &str) -> (u16, String) {
        let mut stream = self.tls().await.unwrap();
        let mut request = format!("{method} {path} HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n", self.host());
        for (name, value) in headers {
            request += &format!("{name}: {value}\r\n");
        }
        if !body.is_empty() {
            request += &format!("Content-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n", body.len());
        }
        request += "\r\n";
        request += body;
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = Vec::new();
        let _ = tokio::time::timeout(WAIT, stream.read_to_end(&mut response)).await.unwrap();
        let response = String::from_utf8_lossy(&response).into_owned();
        let status = response.split(' ').nth(1).and_then(|s| s.parse().ok()).unwrap_or(0);
        (status, response)
    }

    async fn post_password(&self, token: &str, password: &str) -> (u16, String) {
        let origin = format!("https://{}", self.host());
        self.http("POST", &format!("/t/{token}"), &[("Origin", &origin)], &format!("password={password}")).await
    }

    // Signs in and returns the `name=value` of the session cookie.
    async fn sign_in(&self, token: &str) -> String {
        let (status, response) = self.post_password(token, &PASSWORD.replace(' ', "+")).await;
        assert_eq!(status, 303, "{response}");
        let line = response.lines().find(|l| l.to_ascii_lowercase().starts_with("set-cookie:")).expect("a cookie");
        assert!(line.contains("Secure") && line.contains("HttpOnly") && line.contains("SameSite=Strict"), "{line}");
        line.split_once(':').unwrap().1.split(';').next().unwrap().trim().to_string()
    }

    // The handshake's outcome: the socket, or the HTTP status it was refused with.
    async fn ws(&self, token: &str, cookie: Option<&str>, origin: Option<&str>) -> Result<Ws, u16> {
        let mut request = format!("wss://{}/ws/{token}", self.host()).into_client_request().unwrap();
        if let Some(cookie) = cookie {
            request.headers_mut().insert("Cookie", cookie.parse().unwrap());
        }
        if let Some(origin) = origin {
            request.headers_mut().insert("Origin", origin.parse().unwrap());
        }
        match tokio_tungstenite::client_async(request, self.tls().await.unwrap()).await {
            Ok((ws, _)) => Ok(ws),
            Err(tokio_tungstenite::tungstenite::Error::Http(response)) => Err(response.status().as_u16()),
            Err(e) => panic!("handshake: {e}"),
        }
    }

    async fn open(&self, token: &str) -> Ws {
        let cookie = self.sign_in(token).await;
        self.ws(token, Some(&cookie), Some(&format!("https://{}", self.host()))).await.expect("a socket")
    }

    fn events(&self) -> Vec<String> {
        self.events.lock().unwrap().clone()
    }

    async fn until(&self, what: &str, done: impl Fn() -> bool) {
        let deadline = tokio::time::Instant::now() + WAIT;
        while !done() {
            assert!(tokio::time::Instant::now() < deadline, "timed out waiting for {what}; events: {:?}", self.events());
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
}

// The next data frame, or None when the server closed the socket.
async fn next(ws: &mut Ws) -> Option<Message> {
    loop {
        match tokio::time::timeout(WAIT, StreamExt::next(ws)).await.expect("a frame in time") {
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return None,
            Some(Ok(message)) => return Some(message),
        }
    }
}

async fn send(ws: &mut Ws, tag: u8, bytes: &[u8]) {
    let mut frame = vec![tag];
    frame.extend_from_slice(bytes);
    SinkExt::send(ws, Message::Binary(frame.into())).await.unwrap();
}

// A browser's terminal, as far as the frames go: a snapshot starts it over at the
// snapshot's size, output is fed on.
struct Mirror(VtTerm, usize);

impl Mirror {
    fn new() -> Self {
        Mirror(VtTerm::new(1, 1), 0)
    }

    fn apply(&mut self, frame: &[u8]) {
        match frame[0] {
            0 => self.0.feed(&frame[1..]),
            1 => {
                let cols = u16::from_le_bytes([frame[1], frame[2]]) as usize;
                let rows = u16::from_le_bytes([frame[3], frame[4]]) as usize;
                self.1 += 1;
                self.0 = VtTerm::new(cols, rows);
                self.0.feed(&frame[5..]);
            }
            other => panic!("unknown frame tag {other}"),
        }
    }

    // Reads frames until the mirror shows what `term` shows.
    async fn follow(&mut self, ws: &mut Ws, term: &SharedTerm) {
        let deadline = tokio::time::Instant::now() + WAIT;
        loop {
            let (want, size) = {
                let t = term.lock().unwrap();
                (t.visible_rows(), t.size())
            };
            if self.0.size() == size && self.0.visible_rows() == want {
                return;
            }
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            match tokio::time::timeout(left, StreamExt::next(ws)).await {
                Ok(Some(Ok(Message::Binary(frame)))) => self.apply(&frame),
                Ok(Some(Ok(_))) => {}
                other => panic!(
                    "the mirror never matched ({}); it shows {:?}, the terminal {want:?}",
                    if other.is_err() { "timed out" } else { "socket closed" },
                    self.0.visible_rows()
                ),
            }
        }
    }
}

async fn hello(ws: &mut Ws) -> serde_json::Value {
    match next(ws).await {
        Some(Message::Text(text)) => serde_json::from_str(text.as_str()).unwrap(),
        other => panic!("expected the hello, got {other:?}"),
    }
}

#[tokio::test]
async fn a_link_nobody_shared_says_nothing() {
    let rig = rig("unknown");
    let token = rig.share(Mode::Write);
    let wrong = auth::random_token();
    assert_eq!(rig.http("GET", &format!("/t/{wrong}"), &[], "").await.0, 404);
    assert_eq!(rig.post_password(&wrong, "open+sesame").await.0, 404);
    assert_eq!(rig.ws(&wrong, None, None).await.err(), Some(404));
    assert_eq!(rig.http("GET", "/", &[], "").await.0, 404);
    assert_eq!(rig.http("GET", "/assets/nope.js", &[], "").await.0, 404);
    let (status, page) = rig.http("GET", &format!("/t/{token}"), &[], "").await;
    assert_eq!(status, 401);
    assert!(page.contains("type=\"password\""));
    for header in [
        "content-security-policy: default-src 'none'",
        "x-frame-options: DENY",
        "cache-control: no-store",
        // `no-referrer` would make a browser post the login form with `Origin: null`.
        "referrer-policy: same-origin",
    ] {
        assert!(page.to_ascii_lowercase().contains(&header.to_ascii_lowercase()), "missing {header}");
    }
}

#[tokio::test]
async fn the_page_opens_only_after_the_password() {
    let rig = rig("login");
    let token = rig.share(Mode::Write);
    let path = format!("/t/{token}");
    let (status, page) = rig.post_password(&token, "not+it").await;
    assert_eq!(status, 401);
    assert!(page.contains("Wrong password."));
    assert_eq!(rig.http("POST", &path, &[], "password=open+sesame").await.0, 403, "no Origin");
    let evil = [("Origin", "https://evil.example")];
    assert_eq!(rig.http("POST", &path, &evil, "password=open+sesame").await.0, 403);
    let cookie = rig.sign_in(&token).await;
    let (status, page) = rig.http("GET", &path, &[("Cookie", &cookie)], "").await;
    assert_eq!(status, 200);
    assert!(page.contains("/assets/app.js"));
    assert_eq!(rig.http("GET", &path, &[("Cookie", &format!("{cookie}x"))], "").await.0, 401);
    for asset in ["xterm.js", "xterm.css", "app.js", "app.css", "symbols.ttf"] {
        assert_eq!(rig.http("GET", &format!("/assets/{asset}"), &[], "").await.0, 200, "{asset}");
    }

    rig.hub.set_password_hash(&auth::hash_password("another one").unwrap());
    assert_eq!(rig.http("GET", &path, &[("Cookie", &cookie)], "").await.0, 401, "a new password signs everyone out");
}

#[tokio::test]
async fn guessing_is_locked_out() {
    let rig = rig("lockout");
    let token = rig.share(Mode::Write);
    for _ in 0..5 {
        assert_eq!(rig.post_password(&token, "guess").await.0, 401);
    }
    let (status, page) = rig.post_password(&token, "open+sesame").await;
    assert_eq!(status, 429, "the right password does not get through a lockout either");
    assert!(page.contains("Too many attempts."));
}

#[tokio::test]
async fn the_socket_needs_the_session_and_this_origin() {
    let rig = rig("socket-auth");
    let token = rig.share(Mode::Write);
    let origin = format!("https://{}", rig.host());
    assert_eq!(rig.ws(&token, None, Some(&origin)).await.err(), Some(401));
    let cookie = rig.sign_in(&token).await;
    assert_eq!(rig.ws(&token, Some(&cookie), None).await.err(), Some(403));
    assert_eq!(rig.ws(&token, Some(&cookie), Some("https://evil.example")).await.err(), Some(403));
    assert!(rig.ws(&token, Some(&cookie), Some(&origin)).await.is_ok());
}

#[tokio::test]
async fn a_browser_gets_the_screen_then_the_output_and_its_keys_reach_the_pane() {
    let rig = rig("flow");
    rig.feed(b"\x1b[32mhello\x1b[0m\r\n$ ");
    let token = rig.share(Mode::Write);
    let mut ws = rig.open(&token).await;
    let hello = hello(&mut ws).await;
    assert_eq!(hello["readonly"], false);
    assert_eq!(hello["ansi"].as_array().unwrap().len(), 16);

    let mut mirror = Mirror::new();
    mirror.follow(&mut ws, &rig.term).await;
    assert_eq!(mirror.0.size(), (40, 10));
    rig.feed(b"ls\r\nfile.txt\r\n$ ");
    mirror.follow(&mut ws, &rig.term).await;

    rig.until("the browser to be counted", || rig.hub.status("pane").is_some_and(|s| s.clients == 1)).await;
    send(&mut ws, 0, b"a").await;
    send(&mut ws, 0, b"\x1b[?1;2c").await;
    send(&mut ws, 0, b"\r").await;
    send(&mut ws, 1, "pasted text".as_bytes()).await;
    send(&mut ws, 9, b"x").await;
    rig.until("the paste", || rig.events().iter().any(|e| e.starts_with("paste"))).await;
    assert_eq!(rig.events(), ["changed", "input pane \"a\"", "input pane \"\\r\"", "paste pane \"pasted text\""]);

    drop(ws);
    rig.until("the browser to be gone", || rig.hub.status("pane").is_some_and(|s| s.clients == 0)).await;
    assert_eq!(rig.events().last().unwrap(), "changed");
}

#[tokio::test]
async fn a_read_only_share_takes_no_input() {
    let rig = rig("readonly");
    let token = rig.share(Mode::ReadOnly);
    let mut ws = rig.open(&token).await;
    assert_eq!(hello(&mut ws).await["readonly"], true);
    send(&mut ws, 0, b"rm -rf /\r").await;
    send(&mut ws, 1, b"pasted").await;
    // Output still arrives after the frames above were read and dropped.
    rig.feed(b"still watching");
    Mirror::new().follow(&mut ws, &rig.term).await;
    assert_eq!(rig.events(), ["changed"]);
}

#[tokio::test]
async fn a_resize_and_a_new_session_start_the_browser_over() {
    let rig = rig("resync");
    rig.feed(b"first");
    let token = rig.share(Mode::Write);
    let mut ws = rig.open(&token).await;
    hello(&mut ws).await;
    let mut mirror = Mirror::new();
    mirror.follow(&mut ws, &rig.term).await;

    rig.term.lock().unwrap().resize(60, 12);
    rig.feed(b" and more");
    mirror.follow(&mut ws, &rig.term).await;
    assert_eq!(mirror.0.size(), (60, 12));

    let replacement: SharedTerm = Arc::new(Mutex::new(VtTerm::new(30, 8)));
    replacement.lock().unwrap().feed(b"a new shell\r\n$ ");
    rig.hub.rebind("pane", replacement.clone());
    assert!(rig.hub.is_bound_to("pane", &replacement));
    mirror.follow(&mut ws, &replacement).await;
    replacement.lock().unwrap().feed(b"typed there");
    mirror.follow(&mut ws, &replacement).await;
    // The terminal left behind no longer reaches the browser.
    rig.feed(b"\r\nold terminal");
    replacement.lock().unwrap().feed(b"!");
    mirror.follow(&mut ws, &replacement).await;
}

#[tokio::test]
async fn a_browser_that_falls_behind_is_given_the_screen_again() {
    let rig = rig("lag");
    let token = rig.share(Mode::Write);
    let mut ws = rig.open(&token).await;
    hello(&mut ws).await;
    let mut mirror = Mirror::new();
    mirror.follow(&mut ws, &rig.term).await;
    // More frames than the queue holds and more bytes than the socket's buffers take,
    // while the browser reads nothing.
    for i in 0..(BACKLOG_FRAMES * 2) {
        rig.feed(format!("line {i} {}\r\n", "x".repeat(4000)).as_bytes());
    }
    rig.feed(b"the end");
    mirror.follow(&mut ws, &rig.term).await;
    assert!(mirror.1 >= 2, "caught up by a new snapshot, not by replaying everything");
}

#[tokio::test]
async fn stopping_the_last_share_closes_the_socket_and_the_port() {
    let rig = rig("stop");
    let token = rig.share(Mode::Write);
    let port = rig.port();
    let mut ws = rig.open(&token).await;
    hello(&mut ws).await;
    let mut idle = rig.tls().await.unwrap();

    rig.hub.stop_share("pane");
    assert!(!rig.hub.any());
    assert!(rig.hub.port().is_none());
    while let Some(message) = next(&mut ws).await {
        assert!(matches!(message, Message::Binary(_)), "only what was already queued: {message:?}");
    }
    // A connection that was open and idle is gone too, not left to serve a login.
    let mut byte = [0u8; 1];
    let read = tokio::time::timeout(WAIT, idle.read(&mut byte)).await.expect("the idle connection to end");
    assert!(matches!(read, Ok(0) | Err(_)));
    let deadline = tokio::time::Instant::now() + WAIT;
    while tokio::net::TcpStream::connect(("127.0.0.1", port)).await.is_ok() {
        assert!(tokio::time::Instant::now() < deadline, "port {port} still accepts");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // And the terminal no longer feeds anything.
    rig.feed(b"after");
    assert!(rig.hub.status("pane").is_none());
}

#[tokio::test]
async fn a_fifth_browser_is_turned_away() {
    let rig = rig("full");
    let token = rig.share(Mode::ReadOnly);
    let cookie = rig.sign_in(&token).await;
    let origin = format!("https://{}", rig.host());
    let mut held = Vec::new();
    for _ in 0..MAX_CLIENTS {
        let mut ws = rig.ws(&token, Some(&cookie), Some(&origin)).await.unwrap();
        hello(&mut ws).await;
        held.push(ws);
    }
    let mut extra = rig.ws(&token, Some(&cookie), Some(&origin)).await.unwrap();
    assert!(next(&mut extra).await.is_none(), "closed without a hello");
    assert_eq!(rig.hub.status("pane").unwrap().clients, MAX_CLIENTS);
}

// A real shell, shared on this machine alone, to open in a browser by hand: prints the
// link and the password, then serves for ARBITER_LIVE_WEB_SECS (120 if unset). A second
// link, read-only, shares a terminal that mirrors nothing but a clock line.
// `cargo test --lib web_share::tests::live -- --ignored --nocapture`
#[test]
#[ignore]
fn live_a_shell_in_a_browser() {
    let secs = std::env::var("ARBITER_LIVE_WEB_SECS").ok().and_then(|s| s.parse().ok()).unwrap_or(120);
    let port = std::env::var("ARBITER_LIVE_WEB_PORT").ok().and_then(|s| s.parse().ok()).unwrap_or(DEFAULT_PORT);
    let dir = std::env::temp_dir().join(format!("arbiter-web-live-{}", std::process::id()));
    let identity = cert::generate(&dir, lan_ip()).unwrap();
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
    let mut cmd = portable_pty::CommandBuilder::new(if cfg!(windows) { "powershell.exe".into() } else { shell });
    cmd.cwd(std::env::temp_dir());
    let session = Arc::new(Mutex::new(crate::session::Session::spawn(100, 30, cmd).unwrap()));
    let term = session.lock().unwrap().term();

    let hub = Hub::default();
    hub.set_password_hash(&auth::hash_password(PASSWORD).unwrap());
    let typing = session.clone();
    hub.set_event_sink(move |event| match event {
        Event::Input { bytes, .. } => typing.lock().unwrap().write(&bytes),
        Event::Paste { text, .. } => typing.lock().unwrap().write(text.as_bytes()),
        Event::Changed => println!("a browser came or went"),
    });
    let listen = Listen { bind: IpAddr::V4(Ipv4Addr::LOCALHOST), port, tls: identity.config };
    let link = hub.start_share("shell", term.clone(), Mode::Write, &listen).unwrap();
    let watched: SharedTerm = Arc::new(Mutex::new(VtTerm::new(40, 6)));
    let read_only = hub.start_share("clock", watched.clone(), Mode::ReadOnly, &listen).unwrap();
    println!("password:    {PASSWORD}");
    println!("fingerprint: {}", identity.fingerprint);
    println!("shell:       {link}");
    println!("read-only:   {read_only}");
    for second in 0..secs {
        watched.lock().unwrap().feed(format!("\r\x1b[2K\x1b[36mtick {second}\x1b[0m").as_bytes());
        std::thread::sleep(Duration::from_secs(1));
    }
    hub.stop_all();
    let _ = std::fs::remove_dir_all(&dir);
}
