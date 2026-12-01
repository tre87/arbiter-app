// The HTTPS server of web access: the login, the page, and one WebSocket per browser.
// Runs on the hub's runtime thread. Nothing here logs a password, a token, a cookie or
// what a browser typed.

use std::net::IpAddr;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Path, Request, State};
use axum::http::header::{self, HeaderMap, HeaderValue};
use axum::http::StatusCode;
use axum::middleware::Next;
use axum::response::{Html, IntoResponse, Response};
use axum::routing::get;
use axum::{Extension, Form, Router};
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use tokio::sync::broadcast::error::RecvError;
use tokio::task::JoinSet;
use tokio_rustls::TlsAcceptor;

use super::{auth, Event, Frame, Mode, Share, Shared, MAX_CLIENTS};

// Connections held at once, HTTP and WebSocket together. A browser opens a handful.
const MAX_CONNECTIONS: usize = 64;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const HEADER_TIMEOUT: Duration = Duration::from_secs(10);
// A browser that takes no bytes for this long is dropped: its queue would only grow.
const SEND_TIMEOUT: Duration = Duration::from_secs(15);
// Runs only while a browser is connected, and tells a vanished one from an idle one.
const PING_EVERY: Duration = Duration::from_secs(30);
// One key event is a few bytes; a paste is the large one.
const MAX_MESSAGE: usize = 1 << 20;
const MAX_KEYS: usize = 4096;

// Frame tags, first byte of every binary WebSocket message. See `page/app.js`.
const OUT_OUTPUT: u8 = 0;
const OUT_SNAPSHOT: u8 = 1;
const IN_KEYS: u8 = 0;
const IN_PASTE: u8 = 1;

const INDEX: &str = include_str!("page/index.html");
const LOGIN: &str = include_str!("page/login.html");
const APP_JS: &str = include_str!("page/app.js");
const APP_CSS: &str = include_str!("page/app.css");
const XTERM_JS: &str = include_str!("../../assets/web/xterm.js");
const XTERM_CSS: &str = include_str!("../../assets/web/xterm.css");

#[derive(Clone, Copy)]
struct Peer(IpAddr);

pub(crate) async fn serve(socket: std::net::TcpListener, tls: Arc<rustls::ServerConfig>, shared: Arc<Shared>) {
    let Ok(listener) = tokio::net::TcpListener::from_std(socket) else { return };
    let acceptor = TlsAcceptor::from(tls);
    let app = router(shared);
    // Owned here, so aborting this task ends every connection with it.
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((tcp, peer)) if connections.len() < MAX_CONNECTIONS => {
                    connections.spawn(connection(tcp, peer.ip(), acceptor.clone(), app.clone()));
                }
                Ok(_) => {}
                // Out of descriptors and the like: without a pause this would spin.
                Err(_) => tokio::time::sleep(Duration::from_millis(200)).await,
            },
            Some(_) = connections.join_next() => {}
        }
    }
}

async fn connection(tcp: tokio::net::TcpStream, peer: IpAddr, acceptor: TlsAcceptor, app: Router) {
    let _ = tcp.set_nodelay(true);
    let Ok(Ok(tls)) = tokio::time::timeout(HANDSHAKE_TIMEOUT, acceptor.accept(tcp)).await else { return };
    let service = TowerToHyperService::new(app.layer(Extension(Peer(peer))));
    let mut builder = hyper::server::conn::http1::Builder::new();
    builder.timer(TokioTimer::new()).header_read_timeout(HEADER_TIMEOUT);
    let _ = builder.serve_connection(TokioIo::new(tls), service).with_upgrades().await;
}

fn router(shared: Arc<Shared>) -> Router {
    Router::new()
        .route("/t/{token}", get(page).post(login))
        .route("/ws/{token}", get(socket))
        .route("/assets/{name}", get(asset))
        .fallback(|| async { StatusCode::NOT_FOUND })
        .layer(axum::middleware::from_fn(harden))
        .with_state(shared)
}

fn header_str(headers: &HeaderMap, name: header::HeaderName) -> Option<&str> {
    headers.get(name)?.to_str().ok()
}

// Headers every response carries. The page loads nothing from anywhere but this server
// and may be framed by nobody; `style-src` allows inline styles because xterm.js sets them.
async fn harden(request: Request, next: Next) -> Response {
    let host = header_str(request.headers(), header::HOST).unwrap_or_default().to_string();
    let mut response = next.run(request).await;
    let csp = format!(
        "default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; \
         font-src 'self'; connect-src 'self' wss://{host}; form-action 'self'; frame-ancestors 'none'; base-uri 'none'"
    );
    let headers = response.headers_mut();
    if let Ok(csp) = HeaderValue::from_str(&csp) {
        headers.insert(header::CONTENT_SECURITY_POLICY, csp);
    }
    headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    headers.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    // Not `no-referrer`: under it a browser posts the login form with `Origin: null`,
    // which the origin check refuses. This still sends the link to no other site.
    headers.insert(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

fn login_page(status: StatusCode, message: &str) -> Response {
    (status, Html(LOGIN.replace("{{message}}", message))).into_response()
}

fn signed_in(shared: &Shared, headers: &HeaderMap) -> bool {
    shared.state.lock().unwrap().sessions.holds(header_str(headers, header::COOKIE))
}

// A link nobody shared says nothing, not even that a password could be tried.
async fn page(State(shared): State<Arc<Shared>>, Path(token): Path<String>, headers: HeaderMap) -> Response {
    if shared.share(&token).is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    if signed_in(&shared, &headers) {
        Html(INDEX).into_response()
    } else {
        // 401, not 200: the page's reconnect tells "sign in again" from "still shared" by it.
        login_page(StatusCode::UNAUTHORIZED, "")
    }
}

#[derive(serde::Deserialize)]
struct LoginForm {
    password: String,
}

async fn login(
    State(shared): State<Arc<Shared>>,
    Path(token): Path<String>,
    Extension(Peer(ip)): Extension<Peer>,
    headers: HeaderMap,
    Form(form): Form<LoginForm>,
) -> Response {
    if shared.share(&token).is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !auth::same_origin(header_str(&headers, header::ORIGIN), header_str(&headers, header::HOST)) {
        return StatusCode::FORBIDDEN.into_response();
    }
    let hash = {
        let mut state = shared.state.lock().unwrap();
        if let Err(wait) = state.lockout.check(ip, Instant::now()) {
            let message = format!("Too many attempts. Try again in {} seconds.", wait.as_secs().max(1));
            return login_page(StatusCode::TOO_MANY_REQUESTS, &message);
        }
        state.password_hash.clone()
    };
    // Argon2 on the runtime's one thread, on purpose: one password is checked at a time,
    // and nothing awaits between the check above and the count below.
    let correct = auth::verify_password(&hash, &form.password);
    let mut state = shared.state.lock().unwrap();
    if !correct {
        state.lockout.fail(ip, Instant::now());
        return login_page(StatusCode::UNAUTHORIZED, "Wrong password.");
    }
    state.lockout.succeed(ip);
    let cookie = auth::set_cookie(&state.sessions.open());
    drop(state);
    (StatusCode::SEE_OTHER, [(header::LOCATION, format!("/t/{token}")), (header::SET_COOKIE, cookie)]).into_response()
}

async fn asset(Path(name): Path<String>) -> Response {
    let (kind, body): (&str, &'static [u8]) = match name.as_str() {
        "xterm.js" => ("text/javascript; charset=utf-8", XTERM_JS.as_bytes()),
        "xterm.css" => ("text/css; charset=utf-8", XTERM_CSS.as_bytes()),
        "app.js" => ("text/javascript; charset=utf-8", APP_JS.as_bytes()),
        "app.css" => ("text/css; charset=utf-8", APP_CSS.as_bytes()),
        "symbols.ttf" => ("font/ttf", crate::font::SYMBOLS),
        _ => return StatusCode::NOT_FOUND.into_response(),
    };
    ([(header::CONTENT_TYPE, kind)], body).into_response()
}

async fn socket(
    State(shared): State<Arc<Shared>>,
    Path(token): Path<String>,
    headers: HeaderMap,
    upgrade: WebSocketUpgrade,
) -> Response {
    let Some(share) = shared.share(&token) else { return StatusCode::NOT_FOUND.into_response() };
    if !signed_in(&shared, &headers) {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if !auth::same_origin(header_str(&headers, header::ORIGIN), header_str(&headers, header::HOST)) {
        return StatusCode::FORBIDDEN.into_response();
    }
    upgrade.max_message_size(MAX_MESSAGE).on_upgrade(move |ws| async move {
        // Taken before the first await, so two browsers arriving together cannot both
        // take the last place.
        if share.clients.fetch_add(1, Ordering::Relaxed) >= MAX_CLIENTS {
            share.clients.fetch_sub(1, Ordering::Relaxed);
            return;
        }
        shared.emit(Event::Changed);
        client(ws, &share, &shared).await;
        share.clients.fetch_sub(1, Ordering::Relaxed);
        shared.emit(Event::Changed);
    })
}

async fn send(ws: &mut WebSocket, message: Message) -> bool {
    matches!(tokio::time::timeout(SEND_TIMEOUT, ws.send(message)).await, Ok(Ok(())))
}

// What a browser needs before any output: how the terminal looks and whether it may type.
fn hello(share: &Share) -> Option<String> {
    let term = share.term();
    let t = term.lock().ok()?;
    let theme = t.theme();
    let hex = |(r, g, b): (u8, u8, u8)| format!("#{r:02x}{g:02x}{b:02x}");
    Some(
        serde_json::json!({
            "readonly": share.mode == Mode::ReadOnly,
            "fg": hex(theme.fg),
            "bg": hex(theme.bg),
            "ansi": theme.ansi.map(hex),
            "intense": theme.intense,
        })
        .to_string(),
    )
}

// The snapshot frame and the number of the last output frame it already holds.
fn snapshot(share: &Share) -> Option<(u64, Vec<u8>)> {
    let term = share.term();
    let t = term.lock().ok()?;
    let (cols, rows) = t.size();
    let mut frame = vec![OUT_SNAPSHOT];
    frame.extend_from_slice(&(cols as u16).to_le_bytes());
    frame.extend_from_slice(&(rows as u16).to_le_bytes());
    frame.extend_from_slice(&t.snapshot_ansi());
    Some((share.seq(), frame))
}

async fn client(mut ws: WebSocket, share: &Share, shared: &Shared) {
    // Subscribed before the snapshot: whatever the snapshot misses is then in the queue,
    // and what it already holds is skipped by number.
    let mut frames = share.subscribe();
    if !share.open.load(Ordering::Relaxed) {
        return;
    }
    let Some(hello) = hello(share) else { return };
    if !send(&mut ws, Message::Text(hello.into())).await {
        return;
    }
    let mut have = 0;
    let mut stale = true;
    let mut ping = tokio::time::interval_at(tokio::time::Instant::now() + PING_EVERY, PING_EVERY);
    loop {
        if stale {
            let Some((seq, frame)) = snapshot(share) else { return };
            if !send(&mut ws, Message::Binary(frame.into())).await {
                return;
            }
            have = seq;
            stale = false;
        }
        tokio::select! {
            frame = frames.recv() => match frame {
                Ok(Frame::Output(seq, bytes)) if seq > have => {
                    let mut frame = Vec::with_capacity(bytes.len() + 1);
                    frame.push(OUT_OUTPUT);
                    frame.extend_from_slice(&bytes);
                    if !send(&mut ws, Message::Binary(frame.into())).await {
                        return;
                    }
                }
                Ok(Frame::Resync(seq)) if seq > have => stale = true,
                Ok(Frame::Output(..) | Frame::Resync(_)) => {}
                // Fell too far behind: the queue dropped frames, so start over.
                Err(RecvError::Lagged(_)) => stale = true,
                Ok(Frame::Closed) | Err(RecvError::Closed) => return,
            },
            message = ws.recv() => match message {
                Some(Ok(Message::Binary(bytes))) => typed(share, shared, &bytes),
                Some(Ok(Message::Close(_))) | Some(Err(_)) | None => return,
                Some(Ok(_)) => {}
            },
            _ = ping.tick() => {
                if !send(&mut ws, Message::Ping(Default::default())).await {
                    return;
                }
            }
        }
    }
}

// A read-only share drops everything here, whatever the page in the browser does.
fn typed(share: &Share, shared: &Shared, frame: &[u8]) {
    if share.mode != Mode::Write {
        return;
    }
    let key = || share.key.clone();
    match frame.split_first() {
        Some((&IN_KEYS, bytes)) if !bytes.is_empty() && bytes.len() <= MAX_KEYS && !auth::is_terminal_reply(bytes) => {
            shared.emit(Event::Input { key: key(), bytes: bytes.to_vec() });
        }
        Some((&IN_PASTE, bytes)) if !bytes.is_empty() => {
            if let Ok(text) = std::str::from_utf8(bytes) {
                shared.emit(Event::Paste { key: key(), text: text.to_string() });
            }
        }
        _ => {}
    }
}
