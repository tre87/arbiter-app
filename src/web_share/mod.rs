// Web access: a pane's terminal, shared to a browser over HTTPS and a WebSocket.
// docs/WEB-SHARE.md has the protocol, the security rules and how to take it out.
//
// The `Hub` owns everything: the shares, the browser sessions, and one thread running a
// current-thread tokio runtime that is parked in the OS while nothing happens. The
// listening socket exists only while at least one terminal is shared.

pub mod auth;
pub mod cert;
mod server;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, UdpSocket};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use axum::body::Bytes;
use tokio::sync::broadcast;

use crate::session::SharedTerm;
use crate::term::TermTap;

pub const DEFAULT_PORT: u16 = 7443;
// Browsers on one share at a time.
pub const MAX_CLIENTS: usize = 4;
// Output frames a browser may fall behind by before it is given a new snapshot instead.
// A frame is one read of the PTY, 8 KiB at most.
const BACKLOG_FRAMES: usize = 1024;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    Write,
    ReadOnly,
}

// What a browser did, for the UI thread. `key` is the pane's history id.
pub enum Event {
    // One key event's bytes, as a keyboard would have sent them.
    Input { key: String, bytes: Vec<u8> },
    Paste { key: String, text: String },
    // A browser came or went: the indicators need a redraw.
    Changed,
}

type Sink = Box<dyn Fn(Event) + Send + Sync>;

pub struct Status {
    pub mode: Mode,
    pub clients: usize,
    pub url: String,
}

// What the listener is started with. Read only when the first share starts it; a change
// takes `stop_all` and a new share to apply.
pub struct Listen {
    pub bind: IpAddr,
    pub port: u16,
    pub tls: Arc<rustls::ServerConfig>,
}

#[derive(Clone)]
pub(crate) enum Frame {
    Output(u64, Bytes),
    Resync(u64),
    Closed,
}

// The terminal's side of a share. `seq` numbers every frame; it moves only under the
// terminal's lock, so a snapshot taken under that lock knows exactly which frames it
// already holds.
pub(crate) struct Tap {
    tx: broadcast::Sender<Frame>,
    seq: AtomicU64,
}

impl TermTap for Tap {
    fn output(&self, bytes: &[u8]) {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = self.tx.send(Frame::Output(seq, Bytes::copy_from_slice(bytes)));
    }

    fn resync(&self) {
        let seq = self.seq.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = self.tx.send(Frame::Resync(seq));
    }
}

pub(crate) struct Share {
    pub(crate) key: String,
    pub(crate) mode: Mode,
    // Replaced when the pane gets a new session (`Hub::rebind`).
    term: Mutex<SharedTerm>,
    tap: Arc<Tap>,
    pub(crate) clients: AtomicUsize,
    pub(crate) open: AtomicBool,
}

impl Share {
    pub(crate) fn subscribe(&self) -> broadcast::Receiver<Frame> {
        self.tap.tx.subscribe()
    }

    pub(crate) fn term(&self) -> SharedTerm {
        self.term.lock().unwrap().clone()
    }

    // The frame number a snapshot taken now covers. Call with the terminal locked.
    pub(crate) fn seq(&self) -> u64 {
        self.tap.seq.load(Ordering::Relaxed)
    }

    fn close(&self) {
        self.open.store(false, Ordering::Relaxed);
        if let Ok(mut t) = self.term().lock() {
            t.set_tap(None);
        }
        let _ = self.tap.tx.send(Frame::Closed);
    }
}

struct Listener {
    task: tokio::task::JoinHandle<()>,
    port: u16,
}

#[derive(Default)]
pub(crate) struct State {
    by_token: HashMap<String, Arc<Share>>,
    token_of: HashMap<String, String>,
    pub(crate) sessions: auth::Sessions,
    pub(crate) lockout: auth::Lockout,
    pub(crate) password_hash: String,
    listener: Option<Listener>,
}

#[derive(Default)]
pub(crate) struct Shared {
    pub(crate) state: Mutex<State>,
    sink: Mutex<Option<Sink>>,
}

impl Shared {
    pub(crate) fn share(&self, token: &str) -> Option<Arc<Share>> {
        self.state.lock().unwrap().by_token.get(token).cloned()
    }

    pub(crate) fn emit(&self, event: Event) {
        if let Some(sink) = self.sink.lock().unwrap().as_ref() {
            sink(event);
        }
    }
}

#[derive(Default)]
pub struct Hub {
    shared: Arc<Shared>,
    runtime: OnceLock<tokio::runtime::Handle>,
}

// The address other machines reach this one by: the one the default route leaves from.
// Connecting a UDP socket sends nothing; 192.0.2.1 is a documentation address.
pub fn lan_ip() -> Option<IpAddr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    socket.connect((Ipv4Addr::new(192, 0, 2, 1), 9)).ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_unspecified() && !ip.is_loopback()).then_some(ip)
}

impl Hub {
    pub fn global() -> &'static Hub {
        static HUB: OnceLock<Hub> = OnceLock::new();
        HUB.get_or_init(Hub::default)
    }

    // Where browser events go. Called from the server's thread.
    pub fn set_event_sink(&self, sink: impl Fn(Event) + Send + Sync + 'static) {
        *self.shared.sink.lock().unwrap() = Some(Box::new(sink));
    }

    // The password hash logins are checked against, an Argon2 PHC string. Every browser
    // session ends: a changed password must not leave the old one's logins standing.
    pub fn set_password_hash(&self, hash: &str) {
        let mut state = self.shared.state.lock().unwrap();
        if state.password_hash != hash {
            state.password_hash = hash.to_string();
            state.sessions.clear();
        }
    }

    fn runtime(&self) -> &tokio::runtime::Handle {
        self.runtime.get_or_init(|| {
            let (tx, rx) = std::sync::mpsc::channel();
            std::thread::Builder::new()
                .name("web-share".into())
                .spawn(move || {
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .expect("a tokio runtime for web access");
                    let _ = tx.send(runtime.handle().clone());
                    runtime.block_on(std::future::pending::<()>());
                })
                .expect("the web access thread");
            rx.recv().expect("the web access runtime")
        })
    }

    // Shares `term` under `key` and returns its link. The first share opens the port;
    // an Err is the reason it could not (in use, not permitted) and nothing is shared.
    pub fn start_share(&self, key: &str, term: SharedTerm, mode: Mode, listen: &Listen) -> Result<String, String> {
        self.stop_share(key);
        let mut state = self.shared.state.lock().unwrap();
        if state.listener.is_none() {
            let socket = std::net::TcpListener::bind((listen.bind, listen.port))
                .map_err(|e| format!("Port {} could not be opened: {e}", listen.port))?;
            socket.set_nonblocking(true).map_err(|e| e.to_string())?;
            let port = socket.local_addr().map_err(|e| e.to_string())?.port();
            let task = self.runtime().spawn(server::serve(socket, listen.tls.clone(), self.shared.clone()));
            state.listener = Some(Listener { task, port });
        }
        let (tx, _) = broadcast::channel(BACKLOG_FRAMES);
        let tap = Arc::new(Tap { tx, seq: AtomicU64::new(0) });
        let token = auth::random_token();
        let share = Arc::new(Share {
            key: key.to_string(),
            mode,
            term: Mutex::new(term.clone()),
            tap: tap.clone(),
            clients: AtomicUsize::new(0),
            open: AtomicBool::new(true),
        });
        state.by_token.insert(token.clone(), share);
        state.token_of.insert(key.to_string(), token.clone());
        let url = url(state.listener.as_ref().map_or(listen.port, |l| l.port), &token);
        drop(state);
        if let Ok(mut t) = term.lock() {
            t.set_tap(Some(tap));
        }
        Ok(url)
    }

    // Moves a share to the terminal of the pane's new session.
    pub fn rebind(&self, key: &str, term: SharedTerm) {
        let Some(share) = self.find(key) else { return };
        let old = std::mem::replace(&mut *share.term.lock().unwrap(), term.clone());
        if Arc::ptr_eq(&old, &term) {
            return;
        }
        if let Ok(mut t) = old.lock() {
            t.set_tap(None);
        }
        if let Ok(mut t) = term.lock() {
            t.set_tap(Some(share.tap.clone()));
            share.tap.resync();
        }
    }

    pub fn is_bound_to(&self, key: &str, term: &SharedTerm) -> bool {
        self.find(key).is_some_and(|s| Arc::ptr_eq(&s.term(), term))
    }

    fn find(&self, key: &str) -> Option<Arc<Share>> {
        let state = self.shared.state.lock().unwrap();
        state.by_token.get(state.token_of.get(key)?).cloned()
    }

    pub fn stop_share(&self, key: &str) {
        let share = {
            let mut state = self.shared.state.lock().unwrap();
            let Some(token) = state.token_of.remove(key) else { return };
            let share = state.by_token.remove(&token);
            if state.by_token.is_empty() {
                // The task owns every connection, so this closes the port and all of them.
                if let Some(listener) = state.listener.take() {
                    listener.task.abort();
                }
            }
            share
        };
        if let Some(share) = share {
            share.close();
        }
    }

    pub fn stop_all(&self) {
        for key in self.keys() {
            self.stop_share(&key);
        }
    }

    pub fn keys(&self) -> Vec<String> {
        self.shared.state.lock().unwrap().token_of.keys().cloned().collect()
    }

    pub fn any(&self) -> bool {
        !self.shared.state.lock().unwrap().token_of.is_empty()
    }

    pub fn status(&self, key: &str) -> Option<Status> {
        let state = self.shared.state.lock().unwrap();
        let token = state.token_of.get(key)?;
        let share = state.by_token.get(token)?;
        Some(Status {
            mode: share.mode,
            clients: share.clients.load(Ordering::Relaxed),
            url: url(state.listener.as_ref()?.port, token),
        })
    }

    // The port being listened on, while anything is shared.
    pub fn port(&self) -> Option<u16> {
        self.shared.state.lock().unwrap().listener.as_ref().map(|l| l.port)
    }
}

fn url(port: u16, token: &str) -> String {
    let host = match lan_ip() {
        Some(IpAddr::V6(ip)) => format!("[{ip}]"),
        Some(ip) => ip.to_string(),
        None => "localhost".to_string(),
    };
    format!("https://{host}:{port}/t/{token}")
}
