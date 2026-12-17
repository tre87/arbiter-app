//! Core terminal session — the seed of the Tauri-free backend the native app
//! drives directly (no IPC, no events bus). A PTY + headless VT term + a reader
//! thread that feeds the grid and parses OSC-7 (cwd) / OSC-133 (shell busy/idle)
//! / BEL into shared state. Ported from `src-tauri/src/pty.rs`, minus the
//! webview/xterm streaming, flow control and Claude monitoring (those follow as
//! features land). cwd/shell-idle are tracked here and read by the UI; later
//! they drive the per-pane status + the overview, and `core` grows claude/git/shim.

use std::collections::BinaryHeap;
use std::io::{Read, Write};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use notify_debouncer_mini::notify::{RecommendedWatcher, RecursiveMode};
use notify_debouncer_mini::{new_debouncer, DebounceEventResult, Debouncer};
use portable_pty::{native_pty_system, CommandBuilder, MasterPty, PtySize};

use crate::agent::{AgentKind, TypedLaunch};
use crate::agent_state::{AgentHandle, KindSource};
use crate::conn::ConnHandle;
use crate::persist::{CredentialKind, SAVE_DIRTY};
use crate::term::VtTerm;

/// Bumped on each OSC-133 idle→busy edge; the agent monitor waits on it.
type CmdEpoch = Arc<(Mutex<u64>, Condvar)>;
/// Native FS watcher for the current repo (refreshes git on external edits).
type GitWatcher = Debouncer<RecommendedWatcher>;

static NEXT_ID: AtomicU64 = AtomicU64::new(1);

/// `LC_TERMINAL=Arbiter` on every pane, the way iTerm2 announces itself. The `LC_` prefix
/// is the point: sshd accepts `LANG` and `LC_*` by default (macOS, Debian family), so with
/// `SendEnv LC_TERMINAL` in the client's ssh config the far host's shell learns it is drawn
/// by Arbiter, which the user's Claude status line reads to emit Nerd Font icons. Nothing
/// else in the environment crosses ssh without server-side configuration.
pub const TERMINAL_ENV: &str = "LC_TERMINAL";
pub const TERMINAL_NAME: &str = "Arbiter";

/// Last-resort delay before a queued startup command is sent even though the pane never
/// reported itself ready. Only reachable when shell integration is broken (no OSC-133 at
/// all), where the alternative is the command silently never running.
const STARTUP_CMD_FALLBACK: Duration = Duration::from_secs(5);

/// Holds a pane's startup command until the pane can safely be typed into, then sends it.
///
/// Two things have to be true, and they arrive as unrelated events on different threads:
///
///   * the shell has reached a prompt, so something is actually reading the PTY;
///   * the PTY has its real size, because panes are created at 80x24 and are resized on
///     their first rendered frame.
///
/// The second one is the subtle one. A resize lands as SIGWINCH on whatever is running,
/// and Git's MSYS build of ssh does not survive one during its echo-off passphrase read:
/// the read is abandoned, it reports "incorrect passphrase", and ssh falls back to
/// password auth. So a command injected before the startup resize can have its program
/// destroyed by a resize Arbiter itself caused a moment later. (Native Windows OpenSSH
/// shrugs it off, which is why this only appeared when Arbiter was launched from Git
/// Bash, whose PATH puts Git's ssh first.)
///
/// Both notifications simply record their fact and then try to release, so whichever
/// arrives last performs the send. No polling and no settle window: `take` makes it
/// once-only, and ordering does not matter.
pub struct StartupGate {
    cmd: Mutex<Option<String>>,
    prompt_seen: AtomicBool,
    resized: AtomicBool,
    tx: std::sync::mpsc::Sender<Vec<u8>>,
    /// This shell's hold on its rank in the start queue, given up at its first prompt.
    /// Unset for a pane that was started at once, and for one that waits for its
    /// agent instead (`AgentHandle::start_slot`).
    slot: OnceLock<crate::start_queue::StartSlot>,
    /// The pane was given a size worked out before it was ever drawn
    /// (`Session::presize`), which its first drawing checks.
    presized: AtomicBool,
}

impl StartupGate {
    fn new(tx: std::sync::mpsc::Sender<Vec<u8>>) -> Self {
        Self {
            cmd: Mutex::new(None),
            prompt_seen: AtomicBool::new(false),
            resized: AtomicBool::new(false),
            tx,
            slot: OnceLock::new(),
            presized: AtomicBool::new(false),
        }
    }

    /// Whether the size the pane has was worked out and not yet drawn at. True once.
    pub fn take_presized(&self) -> bool {
        self.presized.swap(false, Ordering::Relaxed)
    }

    /// Hold `cmd` until the pane is ready. Replaces anything already queued.
    fn queue(&self, cmd: &str) {
        *self.cmd.lock().unwrap() = Some(cmd.to_string());
        self.release_if_ready();
    }

    /// The shell reached a prompt (an OSC-133 idle edge).
    pub fn note_prompt(&self) {
        if let Some(slot) = self.slot.get() {
            slot.release();
        }
        self.prompt_seen.store(true, Ordering::Relaxed);
        self.release_if_ready();
    }

    /// The PTY was resized, so it now has a real size rather than the initial 80x24.
    pub fn note_resized(&self) {
        self.resized.store(true, Ordering::Relaxed);
        self.release_if_ready();
    }

    fn release_if_ready(&self) {
        if !(self.prompt_seen.load(Ordering::Relaxed) && self.resized.load(Ordering::Relaxed)) {
            return;
        }
        self.send();
    }

    /// Send the queued command, if there still is one.
    fn send(&self) {
        if let Some(cmd) = self.cmd.lock().unwrap().take() {
            let _ = self.tx.send(format!("{cmd}\r").into_bytes());
        }
    }
}

/// A credential a restored pane will type at ssh's prompt, held in memory only.
///
/// Deliberately not a `String`: it carries a redacting `Debug` so it cannot be printed
/// into a log or a panic message by accident, and it overwrites its bytes on drop. That
/// last part is best-effort rather than a guarantee, since the plain `String` the dialog
/// collected still exists in the UI's own state until that is cleared.
pub struct Secret(Vec<u8>);

impl Secret {
    pub fn new(s: &str) -> Self {
        Self(s.as_bytes().to_vec())
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The secret plus the Return that submits it.
    pub(crate) fn line(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.0.len() + 1);
        out.extend_from_slice(&self.0);
        out.push(b'\r');
        out
    }

    /// A second copy, for arming another pane from the same vault entry. Deliberately
    /// not `Clone`: every copy of a secret should be a visible decision.
    pub fn duplicate(&self) -> Secret {
        Secret(self.0.clone())
    }
}

/// An armed credential and when it was armed, so an earlier arm's expiry cannot
/// disarm a later one.
type Armed = Arc<Mutex<Option<(Secret, Instant)>>>;

/// How long an armed credential is held. ssh either prompts within seconds or never
/// (the key is in an agent), and after this nothing on the pane can be assumed to be
/// this connection's login any more.
const ARM_WINDOW: Duration = Duration::from_secs(90);

/// ssh's exit status for every connection-level failure (refused, reset, timed out,
/// host key changed), as distinct from whatever the remote shell exited with.
const SSH_CONNECTION_FAILED: i32 = 255;

/// A connection that lasted at least this long was established; one that died sooner
/// was refused, and re-running it at once would only fail again.
const RETRY_MIN_CONNECTION: Duration = Duration::from_secs(4);

impl std::fmt::Debug for Secret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Secret(<redacted>, {} bytes)", self.0.len())
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        self.0.fill(0);
    }
}

/// Whether `text` contains one of ssh's credential prompts.
///
/// The markers are the literal prompt forms both installed OpenSSH builds emit, captured
/// by running them: the MSYS build names the key (`Enter passphrase for key '...'`), the
/// native Windows build does not (`Enter passphrase: `), password auth is
/// `<user>@<host>'s password:`, and keyboard-interactive is `(<user>@<host>) Password:`.
///
/// The password forms deliberately require their punctuation. Matching a bare "password"
/// would fire on `cat /etc/passwd` or any output mentioning the word, and the consequence
/// of a false match is typing a secret somewhere it does not belong.
pub(crate) fn is_credential_prompt(text: &str) -> bool {
    const PROMPTS: &[&str] = &["Enter passphrase", "'s password:", ") Password:"];
    PROMPTS.iter().any(|p| text.contains(p))
}

/// What an ssh credential prompt in `text` asks for, and for what: a key's file name for
/// a passphrase, `user@host` for a password (empty when the prompt does not say). The
/// forms are those `is_credential_prompt` recognises.
pub(crate) fn describe_credential_prompt(text: &str) -> Option<(CredentialKind, String)> {
    if let Some(i) = text.find("Enter passphrase") {
        // `Enter passphrase for key '/c/Users/TRE/.ssh/id_ed25519':` (MSYS ssh) or with
        // double quotes (native Windows ssh naming the key); a bare `Enter passphrase:`
        // names nothing.
        let key = text[i..].strip_prefix("Enter passphrase for key ").and_then(|r| {
            let quote = r.chars().next().filter(|c| matches!(c, '\'' | '"'))?;
            let inner = &r[1..];
            let path = &inner[..inner.find(quote)?];
            path.rsplit(['/', '\\']).next().map(str::to_string)
        });
        return Some((CredentialKind::Passphrase, key.unwrap_or_default()));
    }
    if let Some(i) = text.find("'s password:") {
        let who = text[..i].rsplit(char::is_whitespace).next().unwrap_or("");
        return Some((CredentialKind::Password, who.to_string()));
    }
    if let Some(i) = text.find(") Password:") {
        let who = text[..i].rsplit('(').next().unwrap_or("");
        return Some((CredentialKind::Password, who.to_string()));
    }
    None
}

/// Whether `text` carries ssh's final refusal. After a credential Arbiter typed, this
/// means it was wrong (or the key was not accepted), and only the user can fix that.
pub(crate) fn permission_denied(text: &str) -> bool {
    text.contains("Permission denied")
}

/// Decode the body of an OSC-133 report: the idle state its letter implies (`A`/`D` =
/// at a prompt, `B`/`C` = running a command) and the exit code a `D;<code>` carries.
fn osc133(rest: &str) -> (Option<bool>, Option<i32>) {
    let mut parts = rest.splitn(2, ';');
    let idle = match parts.next().and_then(|s| s.chars().next()) {
        Some('A') | Some('D') => Some(true),
        Some('B') | Some('C') => Some(false),
        _ => None,
    };
    let code = parts.next().and_then(|c| c.trim().parse::<i32>().ok());
    (idle, code)
}

/// One OSC-7 report: the `file://` authority (empty for Arbiter's own emitters) and the
/// percent-decoded path, before any platform fixup.
struct Osc7 {
    host: String,
    path: String,
}

fn parse_osc7(payload: &str) -> Option<Osc7> {
    let uri = payload.strip_prefix("7;")?.strip_prefix("file://")?;
    let slash = uri.find('/')?;
    Some(Osc7 { host: uri[..slash].to_string(), path: url_decode(&uri[slash..]) })
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Osc7Origin {
    Local,
    Remote,
}

/// Which machine an OSC-7 describes. Arbiter's own emitters leave the authority empty,
/// so an empty host is local by construction; a named host is remote unless it is this
/// machine (a third-party local emitter filling in `$HOST`). Only when the local name is
/// unknown does the ssh flag decide. Timing alone would get it wrong: when ssh exits,
/// the local prompt's OSC-7 arrives while that flag is still on.
fn osc7_origin(host: &str, local_host: Option<&str>, ssh_active: bool) -> Osc7Origin {
    if host.is_empty() || host.eq_ignore_ascii_case("localhost") {
        return Osc7Origin::Local;
    }
    match local_host {
        Some(local) if same_host(host, local) => Osc7Origin::Local,
        Some(_) => Osc7Origin::Remote,
        None if ssh_active => Osc7Origin::Remote,
        None => Osc7Origin::Local,
    }
}

/// First DNS label, case-insensitive: `Mini.local` and `mini` are the same box.
fn same_host(a: &str, b: &str) -> bool {
    let label = |h: &str| h.split('.').next().unwrap_or(h).to_ascii_lowercase();
    label(a) == label(b)
}

/// This machine's hostname, looked up once. `None` if the OS cannot say.
fn local_host_name() -> Option<&'static str> {
    static HOST: OnceLock<Option<String>> = OnceLock::new();
    HOST.get_or_init(sysinfo::System::host_name).as_deref()
}

/// The local form of a path the LOCAL shell reported. Windows shells report
/// `/C:/Users/x`, which becomes `C:\Users\x`. A remote POSIX path must never come
/// through here: stripping its leading slash is exactly what mangled it before.
fn local_path(decoded: &str) -> String {
    #[cfg(target_os = "windows")]
    {
        let trimmed = decoded.strip_prefix('/').unwrap_or(decoded);
        if trimmed.len() >= 2 && trimmed.as_bytes()[1] == b':' {
            return trimmed.replace('/', "\\");
        }
        trimmed.to_string()
    }
    #[cfg(not(target_os = "windows"))]
    {
        decoded.to_string()
    }
}

/// What a restored or reconnected remote pane still has to do once its far shell is at
/// a prompt: go back to the saved directory, then optionally bring its agent back there.
///
/// Typed only once the far shell is known to be reading input: on its OSC-7 report (the
/// opt-in snippet) or, failing that, when its prompt is recognised on screen. Nothing is
/// typed before either, because until then ssh itself may be the one reading, at a
/// credential prompt.
struct Followup {
    dir: String,
    /// The agent to bring back, if one was running there.
    resume: Option<AgentKind>,
    /// The conversation to resume, when Arbiter knows the far agent's id.
    session: Option<String>,
    /// The connection command itself carries the `cd` (see `remote::remote_launch_line`),
    /// so the far shell starts in `dir` and only the agent is left to type.
    cd_in_command: bool,
}

/// What to type at the far prompt for a follow-up, and the directory it changes into,
/// if it does. `reported` is the directory the far shell itself announced, if it did:
/// already being there, by report, by the command line, or because the directory is
/// home, saves the `cd`. The agent comes back as its `resume_remote` says.
fn followup_line(f: Followup, reported: Option<&str>) -> Option<(Vec<u8>, Option<String>)> {
    let there = f.cd_in_command
        || reported == Some(f.dir.as_str())
        || (f.dir == "~" && reported.is_none());
    let agent = f.resume.map(|k| format!("({})", k.agent().resume_remote(f.session.as_deref())));
    let line = match (there, agent) {
        (true, None) => return None,
        (true, Some(agent)) => format!("{agent}\r"),
        (false, None) => format!("{}\r", cd_cmd(&f.dir)),
        (false, Some(agent)) => format!("{} && {agent}\r", cd_cmd(&f.dir)),
    };
    Some((line.into_bytes(), (!there).then_some(f.dir)))
}

/// `cd` into `dir` for the remote shell. Single quotes make every character literal (a
/// quote itself is spliced in as `'\''`); a leading `~` stays outside them so the far
/// shell expands it.
fn cd_cmd(dir: &str) -> String {
    let (tilde, rest) = match dir {
        "~" => ("~", ""),
        d => d.strip_prefix("~/").map_or(("", d), |r| ("~/", r)),
    };
    if rest.is_empty() {
        return format!("cd {tilde}");
    }
    format!("cd {tilde}'{}'", rest.replace('\'', "'\\''"))
}

/// Which agent a command typed at the far prompt launches, and what it means for the
/// conversation, by the first agent that is on and recognises it.
fn classify_launch(cmd: &str) -> Option<(AgentKind, TypedLaunch)> {
    crate::agent::all()
        .iter()
        .filter(|a| crate::agent::enabled(a.kind()))
        .find_map(|a| match a.classify_launch(cmd) {
            TypedLaunch::NotThis => None,
            launch => Some((a.kind(), launch)),
        })
}

/// A fresh conversation id for a far agent, in the UUID form `--session-id` accepts.
/// Randomness comes from the standard library's per-process hash seeds mixed with the
/// clock, plenty for uniqueness: this is an identifier, not a secret.
fn new_session_id() -> String {
    use std::hash::{BuildHasher, Hasher};
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos() as u64);
    let mut bytes = [0u8; 16];
    for (i, chunk) in bytes.chunks_mut(8).enumerate() {
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u64(nanos);
        h.write_usize(i);
        chunk.copy_from_slice(&h.finish().to_le_bytes());
    }
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    let mut out = String::with_capacity(36);
    for (i, b) in bytes.iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Characters a shell prompt ends with: sh/bash, zsh, root, PowerShell and fish, and the
/// arrows the popular prompt themes use.
const PROMPT_ENDINGS: &[char] = &['$', '%', '#', '>', '\u{276f}', '\u{bb}', '\u{203a}'];

/// Whether a screen row reads as a shell prompt waiting for input: its last visible
/// character is one a prompt ends with. Used only for a REMOTE shell without
/// integration, once ssh is known to be running and its credential prompt is behind it,
/// so a wrong guess costs a line typed a moment early, which the far tty buffers until
/// its shell reads it.
fn looks_like_prompt(row: &str) -> bool {
    row.trim_end().chars().next_back().is_some_and(|c| PROMPT_ENDINGS.contains(&c))
}

/// The prompt ending and the command on a screen row: what follows the last prompt
/// ending that has a space after it. `None` when the row shows no prompt at all. The
/// ending tells a shell (`$`, `%`, `#`) from Claude's own input box (`>`, `❯`).
fn command_on_row(row: &str) -> Option<(char, &str)> {
    let mut best = None;
    let mut chars = row.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        if PROMPT_ENDINGS.contains(&c) && matches!(chars.peek(), Some((_, ' '))) {
            best = Some((c, row[i + c.len_utf8() + 1..].trim()));
        }
    }
    best
}

/// The `cd` a REMOTE command line performs, read from the screen row as the shell showed
/// it when Enter was pressed (so completed and recalled text counts), against the
/// directory the shell was in. `None`: not a `cd`. `Some(None)`: a `cd` whose target
/// the text cannot tell (a variable, a glob, `cd -`). `Some(Some(dir))`: the new
/// directory, `~`-relative or absolute.
fn remote_cd(row: &str, base: &str) -> Option<Option<String>> {
    let (_, cmd) = command_on_row(row)?;
    let rest = cmd.strip_prefix("cd")?;
    if !(rest.is_empty() || rest.starts_with(' ')) {
        return None;
    }
    // Only the cd itself: `cd x && make` changes into x all the same.
    let arg = rest.split([';', '&', '|']).next().unwrap_or("").trim();
    if arg.is_empty() {
        return Some(Some("~".to_string()));
    }
    let unquoted = arg
        .strip_prefix('\'')
        .and_then(|a| a.strip_suffix('\''))
        .or_else(|| arg.strip_prefix('"').and_then(|a| a.strip_suffix('"')));
    let arg = unquoted.unwrap_or(arg);
    let opaque = arg.is_empty()
        || arg == "-"
        || arg.chars().any(|c| matches!(c, '$' | '`' | '*' | '?' | '[' | '{' | '\\' | '"' | '\'' | '(' | ')' | '<' | '>'))
        || (arg.starts_with('~') && arg != "~" && !arg.starts_with("~/"));
    if opaque {
        return Some(None);
    }
    let joined = if arg.starts_with('/') || arg.starts_with('~') {
        arg.to_string()
    } else {
        format!("{base}/{arg}")
    };
    Some(normalize_remote_path(&joined))
}

/// Resolve `.` and `..` in a `~`-relative or absolute POSIX path. `None` if `..` would
/// climb above `~`, whose parent cannot be known from here.
fn normalize_remote_path(path: &str) -> Option<String> {
    let (root, rest) = match path.strip_prefix('~') {
        Some(r) => ("~", r),
        None => ("", path),
    };
    let mut out: Vec<&str> = Vec::new();
    for seg in rest.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if out.pop().is_none() && root == "~" {
                    return None;
                }
            }
            s => out.push(s),
        }
    }
    if out.is_empty() {
        return Some(if root.is_empty() { "/".to_string() } else { root.to_string() });
    }
    let mut s = String::from(root);
    for seg in out {
        s.push('/');
        s.push_str(seg);
    }
    Some(s)
}

/// The far shell reported a failed `cd`, in bash's or zsh's words, so the directory
/// inferred from that `cd` is wrong.
fn cd_failed(text: &str) -> bool {
    text.contains("cd: ")
        && ["o such file or directory", "ot a directory", "ermission denied"]
            .iter()
            .any(|m| text.contains(m))
}

/// ssh never reached the host, in its own words. An exit after one of these is a
/// refusal, not a drop, however long the attempt took to time out.
fn connect_failed(text: &str) -> bool {
    [
        "ssh: connect to host",
        "ssh: Could not resolve hostname",
        "kex_exchange_identification:",
        "Connection closed by ",
    ]
    .iter()
    .any(|m| text.contains(m))
}

/// The far shell is at a prompt, so the login is complete. Settles what the connection
/// taught (see `ConnHandle::note_login_evidence`), releases a credential still held
/// for it, records where the shell is (its home, unless it said otherwise), and types
/// the pane's follow-up, if one is pending.
fn remote_ready(
    conn: &ConnHandle,
    agent: &AgentHandle,
    credential: &Armed,
    followup: &Mutex<Option<Followup>>,
    writer_tx: &std::sync::mpsc::Sender<Vec<u8>>,
    reported: Option<&str>,
) {
    let pending = followup.lock().unwrap().take();
    if conn.note_login_evidence() {
        *credential.lock().unwrap() = None;
        if reported.is_none() && !conn.remote_cwd_reported() {
            // Where the far shell is: where its command line put it, else home.
            let now = pending.as_ref().filter(|f| f.cd_in_command).map_or("~", |f| f.dir.as_str());
            conn.set_remote_cwd(Some(now.to_string()));
        }
    }
    // The agent already has the keyboard (its own screen is up), so nothing may be
    // typed: it would land in the conversation. Whatever was pending is simply dropped.
    if agent.on_screen() {
        return;
    }
    if let Some((line, dir)) = pending.and_then(|f| followup_line(f, reported)) {
        let _ = writer_tx.send(line);
        if dir.is_some() {
            conn.set_remote_cwd(dir);
        }
    }
}

/// Busy-edge scan: an SSH/mosh client is (or is no longer) running in this pane. The
/// connection's half, then the far agent's: turning remote off drops the on-screen
/// latch, so a pane that leaves a remote session can't keep reporting the far host's
/// agent, and an agent still there when it ended is remembered for the next connection.
pub(crate) fn connection_edge(conn: &ConnHandle, agent: &AgentHandle, on: bool) {
    conn.set_remote(on);
    agent.connection_edge(on);
}

/// The user ended the remote session themselves: forget the connection, and the far
/// agent's conversation with it.
pub(crate) fn forget_connection(conn: &ConnHandle, agent: &AgentHandle) {
    conn.forget();
    agent.forget_remote();
}

/// Reader: what scanning a remote pane's screen for agent chrome found. Present latches
/// the pane on; the agent's own UI on screen also means the login is long done.
pub(crate) fn note_screen(conn: &ConnHandle, agent: &AgentHandle, detected: Option<AgentKind>) {
    match detected {
        Some(kind) => {
            agent.latch_screen(kind);
            conn.note_login_evidence();
        }
        None => agent.unlatch_screen(),
    }
}

/// UI redraw hook: a PTY reader calls this after feeding new output so the UI can
/// redraw *on output* instead of polling the grid every frame. The iced shell wires
/// it to a redraw message at startup; it's a no-op until then (early output is covered
/// by the startup fast tick). Keeps this lib iced-agnostic.
static UI_WAKER: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Register the UI redraw hook (called once by the shell).
pub fn set_ui_waker(f: Box<dyn Fn() + Send + Sync>) {
    let _ = UI_WAKER.set(f);
}

/// Wake the UI to redraw, if a waker is registered.
pub fn wake_ui() {
    if let Some(f) = UI_WAKER.get() {
        f();
    }
}

/// One thread for every timed wake in the process: a redraw hold lapsing, a frozen frame
/// thawing, a hidden cursor's grace ending, the second half of a resize nudge. Jobs sit in
/// a deadline heap; the thread waits on a condvar until the earliest deadline, or until a
/// job with an earlier one arrives, and parks with no timeout at all while the heap is
/// empty. Event-driven exactly like the per-hold threads it replaced (each was spawned by
/// a chunk of output and slept once), without a thread creation per output burst: that
/// churn measured at 8 or more spawns a second under Claude output (2026-09-20).
struct Scheduler {
    jobs: Mutex<BinaryHeap<Job>>,
    cvar: Condvar,
}

struct Job {
    at: Instant,
    // Arrival order, so two jobs with one deadline run in the order they were scheduled.
    seq: u64,
    run: Box<dyn FnOnce() + Send>,
}

// BinaryHeap is a max-heap: the earliest deadline compares greatest.
impl Ord for Job {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        other.at.cmp(&self.at).then(other.seq.cmp(&self.seq))
    }
}
impl PartialOrd for Job {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl PartialEq for Job {
    fn eq(&self, other: &Self) -> bool {
        self.at == other.at && self.seq == other.seq
    }
}
impl Eq for Job {}

static SCHEDULER: OnceLock<Arc<Scheduler>> = OnceLock::new();
static JOB_SEQ: AtomicU64 = AtomicU64::new(0);

/// Run `job` at `at` (or as soon after as the scheduler thread gets to it).
pub(crate) fn schedule(at: Instant, job: impl FnOnce() + Send + 'static) {
    let s = SCHEDULER.get_or_init(|| {
        let s = Arc::new(Scheduler { jobs: Mutex::new(BinaryHeap::new()), cvar: Condvar::new() });
        let worker = s.clone();
        std::thread::Builder::new()
            .name("arbiter-deadlines".into())
            .spawn(move || worker.run())
            .expect("spawn deadline scheduler");
        s
    });
    let mut jobs = s.jobs.lock().unwrap_or_else(PoisonError::into_inner);
    jobs.push(Job { at, seq: JOB_SEQ.fetch_add(1, Ordering::Relaxed), run: Box::new(job) });
    s.cvar.notify_one();
}

impl Scheduler {
    fn run(&self) {
        let mut jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let Some(next) = jobs.peek().map(|j| j.at) else {
                jobs = self.cvar.wait(jobs).unwrap_or_else(PoisonError::into_inner);
                continue;
            };
            let now = Instant::now();
            if next > now {
                jobs = self.cvar.wait_timeout(jobs, next - now).unwrap_or_else(PoisonError::into_inner).0;
                continue;
            }
            let job = jobs.pop().expect("peeked");
            drop(jobs);
            (job.run)();
            jobs = self.jobs.lock().unwrap_or_else(PoisonError::into_inner);
        }
    }
}

/// Session ids whose `Session` has been dropped and whose per-pane GPU renderer is
/// therefore garbage; the renderer store drains this on its next frame.
static RETIRED: Mutex<Vec<u64>> = Mutex::new(Vec::new());

pub fn take_retired() -> Vec<u64> {
    std::mem::take(&mut *RETIRED.lock().unwrap_or_else(PoisonError::into_inner))
}

/// How long a redraw waits for more output after a chunk. A screen update from a program
/// like Claude's UI leaves the far host as one write, but over ssh it arrives here in
/// several chunks, and a frame drawn between them is half an update: the input line
/// erased and not yet redrawn, which reads as the cursor flickering while Claude works.
/// Chunks of one update land within a millisecond or two of each other, separate updates
/// tens of milliseconds apart, so a short quiet period tells them apart. Locally an
/// update arrives whole, so there this only costs the settle time, well under one frame.
const OUTPUT_SETTLE: Duration = Duration::from_millis(10);

/// The most a redraw is held in a row, so continuous output (a long build log) still gets
/// frames at a steady rate instead of waiting for a pause that never comes. Bounds the
/// held wake and, through `WakeHold::frame_due`, how long the renderer keeps a frame.
const OUTPUT_HOLD_MAX: Duration = Duration::from_millis(40);

/// A redraw held while output is still arriving (see `OUTPUT_SETTLE`). One waiter thread
/// runs while a hold is armed and wakes the UI when the hold lapses. Armed per chunk, so
/// nothing runs while the pane is quiet. The renderer asks `frame_due` before it rebuilds
/// a frame from the grid: a frame that is drawn anyway mid-burst (the working animation
/// runs a repaint clock) keeps showing the previous one instead of half an update, though
/// never past `OUTPUT_HOLD_MAX`. A `freeze` overrides that cap for a while: a nudge that
/// makes the program repaint its whole screen must not show its intermediate screens.
#[derive(Default, Clone)]
pub struct WakeHold {
    slot: Arc<Mutex<Option<Hold>>>,
    frozen_until: Arc<Mutex<Option<Instant>>>,
}

struct Hold {
    started: Instant,
    until: Instant,
}

impl WakeHold {
    /// Push the redraw back by `OUTPUT_SETTLE`, never past `OUTPUT_HOLD_MAX` from the
    /// first chunk of the burst; starts the waiter if none is running.
    fn extend(&self) {
        let now = Instant::now();
        let mut slot = self.slot.lock().unwrap();
        if let Some(h) = slot.as_mut() {
            h.until = (now + OUTPUT_SETTLE).min(h.started + OUTPUT_HOLD_MAX);
            return;
        }
        *slot = Some(Hold { started: now, until: now + OUTPUT_SETTLE });
        drop(slot);
        Self::arm(self.slot.clone(), now + OUTPUT_SETTLE);
    }

    /// Wake the UI when the hold lapses. A chunk that arrived meanwhile pushed `until`
    /// out, so the job re-arms itself for the new deadline instead of waking early.
    fn arm(slot: Arc<Mutex<Option<Hold>>>, at: Instant) {
        schedule(at, move || {
            let until = match *slot.lock().unwrap() {
                Some(ref h) => h.until,
                None => return,
            };
            if Instant::now() < until {
                Self::arm(slot, until);
                return;
            }
            *slot.lock().unwrap() = None;
            wake_ui();
        });
    }

    /// Whether the grid is between bursts, so a frame built from it is a whole update.
    pub fn settled(&self) -> bool {
        match *self.slot.lock().unwrap() {
            None => true,
            Some(ref h) => Instant::now() >= h.until,
        }
    }

    /// Keep the current frame for `dur`, whatever the output does, then redraw once it has
    /// settled. The UI is woken at the end so the final frame appears even if nothing else
    /// arrives by then. A longer freeze already in place is left alone.
    pub fn freeze(&self, dur: Duration) {
        let until = Instant::now() + dur;
        {
            let mut frozen = self.frozen_until.lock().unwrap();
            if frozen.is_some_and(|u| u >= until) {
                return;
            }
            *frozen = Some(until);
        }
        schedule(until, wake_ui);
    }

    /// Whether a frame built `age` ago is to be rebuilt from the grid now: between bursts
    /// always, mid-burst only once it is as old as a redraw is ever held. Continuous output
    /// (a build log, Claude redrawing its whole screen for each wheel notch it is handed)
    /// re-arms the hold with every chunk, before the UI has drawn the wake it just sent, so
    /// on `settled` alone one frame would stay up for as long as the output lasts. Never
    /// while frozen; and just after a thaw the age counts from the thaw, so the first frame
    /// still waits for the output to settle instead of being forced mid-repaint.
    pub fn frame_due(&self, age: Duration) -> bool {
        let now = Instant::now();
        let age = match *self.frozen_until.lock().unwrap() {
            Some(until) if now < until => return false,
            Some(until) => age.min(now.saturating_duration_since(until)),
            None => age,
        };
        age >= OUTPUT_HOLD_MAX || self.settled()
    }
}

pub type SharedTerm = Arc<Mutex<VtTerm>>;
pub type SharedMaster = Arc<Mutex<Box<dyn MasterPty + Send>>>;

/// portable-pty returns its own error type; map any Display error to io::Error.
fn io_err<E: std::fmt::Display>(e: E) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::Other, e.to_string())
}

pub struct Session {
    /// Unique, stable id — used to key this session's per-pane GPU renderer.
    id: u64,
    // All PTY input is funnelled through a dedicated writer thread via this
    // channel: the UI thread's keystrokes AND the reader thread's query replies
    // (cursor-position / device-attribute responses). Sending never blocks, so a
    // slow/blocking PTY write can't wedge the reader (which must keep draining
    // output) or freeze the UI.
    writer_tx: std::sync::mpsc::Sender<Vec<u8>>,
    master: SharedMaster,
    term: SharedTerm,
    /// Whether the grid is mid-burst or whole, shared with the renderer (see `WakeHold`).
    wake_hold: WakeHold,
    cwd: Arc<Mutex<Option<String>>>,
    shell_idle: Arc<Mutex<Option<bool>>>,
    git: Arc<Mutex<Option<crate::git::GitInfo>>>,
    agent: Arc<AgentHandle>,
    conn: Arc<ConnHandle>,
    /// The shell exited (the PTY reader hit EOF). Nothing can be written to this
    /// session any more; the pane shows it as disconnected and offers Reconnect,
    /// which respawns rather than trying to revive it.
    exited: Arc<AtomicBool>,
    /// Holds a queued startup command until this pane can safely be typed into.
    startup: Arc<StartupGate>,
    /// A credential to type once at this pane's next ssh prompt, if the user supplied
    /// one for its restored connection. Memory only, taken on first use.
    credential: Armed,
    /// What to type once the far shell is at a prompt (see `Followup`).
    followup: Arc<Mutex<Option<Followup>>>,
    /// The input line being typed. Fed only from real keystrokes (see `note_typed`),
    /// so PTY query replies and program output can never pollute it. The submitted
    /// commands it yields live on the `ConnHandle`, which the busy-edge monitor also
    /// holds and so can latch one the instant it sees an ssh client.
    typed_line: Arc<Mutex<TypedLine>>,
    _watcher: Arc<Mutex<Option<GitWatcher>>>,
    /// The shell's exit code, set by the exit watcher before `exited` (see `spawn`).
    exit_code: Arc<Mutex<Option<u32>>>,
    /// The busy-edge epoch the agent monitor waits on; Drop notifies it so the monitor
    /// thread can see `closed` and end instead of waiting on for a pane that is gone.
    cmd_epoch: CmdEpoch,
    closed: Arc<AtomicBool>,
}

// Dropping a session releases its PTY (which ends the shell and the reader thread), ends
// its agent monitor thread, and retires its id so the GPU renderer store frees the pane's
// renderer on the next frame. Without the last two, a closed pane kept a blocked thread
// and 6 MB of atlas copies for the life of the app.
impl Drop for Session {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Relaxed);
        let (lock, cvar) = &*self.cmd_epoch;
        let _guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
        cvar.notify_all();
        RETIRED.lock().unwrap_or_else(PoisonError::into_inner).push(self.id);
    }
}

/// The half of a session's start that runs the shell: everything that needs the child
/// process. Apart from the rest so a restored pane can exist, and be laid out, before
/// its turn in the start queue comes.
struct Launch {
    slave: Box<dyn portable_pty::SlavePty + Send>,
    cmd: CommandBuilder,
    agent: Arc<AgentHandle>,
    conn: Arc<ConnHandle>,
    shell_idle: Arc<Mutex<Option<bool>>>,
    cmd_epoch: CmdEpoch,
    closed: Arc<AtomicBool>,
    exited: Arc<AtomicBool>,
    exit_code: Arc<Mutex<Option<u32>>>,
    /// Dropped with this, which is what lets the writer thread begin: input written
    /// before the shell exists (a restored agent's command) goes in after it does, as
    /// it did when the shell was started first.
    _started: Option<std::sync::mpsc::Sender<()>>,
}

impl Launch {
    fn run(self, slot: Option<crate::start_queue::StartSlot>) -> std::io::Result<()> {
        let Launch { slave, cmd, agent, conn, shell_idle, cmd_epoch, closed, exited, exit_code, _started } = self;
        let child = slave.spawn_command(cmd).map_err(io_err)?;
        drop(slave); // child keeps its own handle
        // Event-driven agent monitor: on each busy edge, scan the shell's descendants
        // for an agent process (it execs shortly after the edge), or for an ssh/mosh
        // client, which means the foreground program is on another machine.
        if let Some(pid) = child.process_id() {
            let _ = agent.shell_pid.set(pid);
            let agent = agent.clone();
            let conn = conn.clone();
            std::thread::spawn(move || agent_monitor(pid, cmd_epoch, shell_idle, agent, conn, closed));
        }
        // The shell's exit is watched on its own thread: ConPTY gives the reader no EOF
        // when the child ends, so without this a pane whose shell exited sat on a frozen
        // screen with nothing knowing. The code is recorded before `exited` is raised, so
        // whoever sees the flag can read it. Closing the PTY (Session drop) ends the child
        // and so this thread; nothing is left behind.
        let mut child = child;
        std::thread::spawn(move || {
            let status = child.wait().ok();
            *exit_code.lock().unwrap_or_else(PoisonError::into_inner) = status.map(|s| s.exit_code());
            exited.store(true, Ordering::Release);
            agent.running.store(false, Ordering::Relaxed);
            connection_edge(&conn, &agent, false);
            if let Some(slot) = slot {
                slot.release();
            }
            wake_ui();
        });
        Ok(())
    }
}

impl Session {
    pub fn spawn(cols: u16, rows: u16, cmd: CommandBuilder) -> std::io::Result<Self> {
        Self::build(cols, rows, cmd, None)
    }

    /// A session whose shell starts when its turn in the start queue comes
    /// (`start_queue::Queue::start`). Until then it is a blank pane that takes input,
    /// resizes and can be dropped like any other. A shell that then fails to start
    /// leaves the pane as one whose shell exited.
    pub fn spawn_queued(
        cols: u16,
        rows: u16,
        cmd: CommandBuilder,
        rank: crate::start_queue::Rank,
    ) -> std::io::Result<Self> {
        Self::build(cols, rows, cmd, Some(rank))
    }

    fn build(
        cols: u16,
        rows: u16,
        mut cmd: CommandBuilder,
        queued: Option<crate::start_queue::Rank>,
    ) -> std::io::Result<Self> {
        // Unique pane id, tagged onto the shell env so an agent's hook subcommand keys
        // its events to THIS pane: robust when many agents launch at once or several
        // share a cwd.
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        cmd.env(crate::agent_shim::PANE_ID_ENV, id.to_string());
        cmd.env(TERMINAL_ENV, TERMINAL_NAME);
        if let Some(p) = crate::usage_share::path() {
            cmd.env(crate::usage_share::ENV, p);
        }
        if crate::gpu::BACKEND_ENV_IS_OURS.load(Ordering::Relaxed) {
            cmd.env_remove("WGPU_BACKEND");
        }
        // An Arbiter started from inside an agent (`cargo run` from Claude's Bash tool)
        // inherits that agent's mark, which would launch every agent in its own panes
        // untouched.
        cmd.env_remove(crate::agent_shim::LAUNCHED_ENV);
        // Read before `cmd` is consumed by the spawn. The pane's private history file
        // (set on the command by the shell layer) is a second source for its startup
        // command when keystroke tracking gives up on an up-arrow recall.
        let histfile = cmd.get_env("ARBITER_HISTFILE").map(std::path::PathBuf::from);
        // The folder the shell starts in is its cwd until it reports one, so a save
        // before the first prompt, or from a shell that never reports (no integration),
        // keeps the folder rather than writing none.
        let start_dir = cmd.get_cwd().map(|d| d.to_string_lossy().into_owned());
        let pty = native_pty_system();
        let pair = pty
            .openpty(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 })
            .map_err(io_err)?;
        let raw_writer = pair.master.take_writer().map_err(io_err)?;
        let reader = pair.master.try_clone_reader().map_err(io_err)?;
        let (started_tx, started_rx) = std::sync::mpsc::channel::<()>();
        // Dedicated writer thread: serializes all PTY input (keystrokes + query
        // replies) off the reader/UI threads. A blocking write here can't deadlock
        // the reader, which must keep draining output for the slave to make progress.
        let (writer_tx, writer_rx) = std::sync::mpsc::channel::<Vec<u8>>();
        std::thread::spawn(move || {
            // Returns when the `Launch` is gone, whether the shell started or not.
            let _ = started_rx.recv();
            let mut w = raw_writer;
            while let Ok(bytes) = writer_rx.recv() {
                if w.write_all(&bytes).is_err() {
                    break;
                }
                let _ = w.flush();
            }
        });

        let term: SharedTerm = Arc::new(Mutex::new(VtTerm::new(cols as usize, rows as usize)));
        let cwd = Arc::new(Mutex::new(start_dir));
        let shell_idle = Arc::new(Mutex::new(None));
        let running = Arc::new(AtomicBool::new(false));
        let git = Arc::new(Mutex::new(None));
        let watcher: Arc<Mutex<Option<GitWatcher>>> = Arc::new(Mutex::new(None));
        let cmd_epoch: CmdEpoch = Arc::new((Mutex::new(0), Condvar::new()));
        let exited = Arc::new(AtomicBool::new(false));
        let startup = Arc::new(StartupGate::new(writer_tx.clone()));
        let credential: Armed = Arc::new(Mutex::new(None));
        // The exit code of the last command the LOCAL shell ran (`OSC 133;D;<code>`),
        // read only by the reader, which is what decides whether a drop earns a retry.
        let last_exit: Arc<Mutex<Option<i32>>> = Arc::new(Mutex::new(None));
        let followup: Arc<Mutex<Option<Followup>>> = Arc::new(Mutex::new(None));

        // Shared agent status, updated by the event-log watcher (registered here so it
        // routes by pane id) + the reader (screen/spinner/signals → activity/attention).
        // Created before the reader so it gets a clone.
        let agent = AgentHandle::new(id, cwd.clone(), running.clone());
        crate::agent_state::register(&agent);
        let conn = Arc::new(ConnHandle::new(histfile));

        let wake_hold = WakeHold::default();
        {
            let term = term.clone();
            let cwd = cwd.clone();
            let shell_idle = shell_idle.clone();
            let agent = agent.clone();
            let conn = conn.clone();
            let git = git.clone();
            let watcher = watcher.clone();
            let cmd_epoch = cmd_epoch.clone();
            let writer_tx = writer_tx.clone();
            let exited = exited.clone();
            let startup = startup.clone();
            let credential = credential.clone();
            let followup = followup.clone();
            let wake_hold = wake_hold.clone();
            std::thread::spawn(move || {
                reader_loop(
                    reader, writer_tx, term, cwd, shell_idle, agent, conn, git, watcher, cmd_epoch,
                    exited, startup, credential, last_exit, followup, wake_hold,
                )
            });
        }

        let closed = Arc::new(AtomicBool::new(false));
        let exit_code: Arc<Mutex<Option<u32>>> = Arc::new(Mutex::new(None));
        let launch = Launch {
            slave: pair.slave,
            cmd,
            agent: agent.clone(),
            conn: conn.clone(),
            shell_idle: shell_idle.clone(),
            cmd_epoch: cmd_epoch.clone(),
            closed: closed.clone(),
            exited: exited.clone(),
            exit_code: exit_code.clone(),
            _started: Some(started_tx),
        };
        match queued {
            None => launch.run(None)?,
            Some(rank) => {
                let startup = startup.clone();
                crate::start_queue::global().push(rank, move |slot| {
                    // Closed while it waited: dropping the launch closes the PTY's
                    // other end, which is what ends the reader.
                    if launch.closed.load(Ordering::Relaxed) {
                        slot.release();
                        return;
                    }
                    let exited = launch.exited.clone();
                    // Who gives the slot up: the agent's hook, or the first prompt.
                    let _ = match rank {
                        crate::start_queue::Rank::Agent => launch.agent.start_slot.set(slot.clone()),
                        _ => startup.slot.set(slot.clone()),
                    };
                    if launch.run(Some(slot.clone())).is_err() {
                        exited.store(true, Ordering::Release);
                        slot.release();
                        wake_ui();
                    }
                });
            }
        }

        Ok(Self {
            id,
            writer_tx,
            master: Arc::new(Mutex::new(pair.master)),
            wake_hold,
            term,
            cwd,
            shell_idle,
            git,
            agent,
            conn,
            exited,
            startup,
            credential,
            followup,
            typed_line: Arc::new(Mutex::new(TypedLine::default())),
            _watcher: watcher,
            exit_code,
            cmd_epoch,
            closed,
        })
    }

    /// True once this pane's shell has exited. The screen keeps its last contents but
    /// nothing can be written to it any more, so the pane offers Reconnect (which
    /// respawns the session) rather than pretending to still be live.
    pub fn exited(&self) -> bool {
        self.exited.load(Ordering::Acquire)
    }

    /// How the shell ended: its exit code, None while it runs or when the code could not
    /// be read. 0 is a shell that was told to exit (`exit`, Ctrl+D), anything else a shell
    /// that died, which is worth leaving on screen.
    pub fn exit_status(&self) -> Option<u32> {
        *self.exit_code.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Record keystrokes on their way to the PTY, so the pane can remember the command
    /// that is currently running in it. Enter promotes the line, backspace edits it,
    /// and anything else non-printable clears it.
    ///
    /// Deliberately crude: this tracks a plain typed line and gives up on arrow keys,
    /// history recall, tab completion or a multi-line entry. Giving up means the pane
    /// remembers nothing and restores to a plain shell, which is the safe direction. It
    /// must never end up holding a line the user did not actually run.
    pub fn note_typed(&self, bytes: &[u8]) {
        let mut line = self.typed_line.lock().unwrap();
        if let Some(cmd) = line.fold(bytes) {
            self.conn.note_command(cmd);
        }
    }

    /// Seed the startup command on restore, so a replayed ssh line is still known to
    /// this session (nobody typed it) and survives the next save.
    pub fn set_startup_cmd(&self, cmd: &str) -> bool {
        self.conn.set_startup_cmd(cmd)
    }

    /// Remember `cmd` as this pane's startup command AND schedule it to run once the
    /// shell reaches its first prompt. Returns whether it was accepted (see
    /// `ConnHandle::set_startup_cmd` for the whitelist).
    ///
    /// The command is queued rather than written immediately, because writing into a
    /// PTY that nothing is reading yet leaves a stray newline behind on ConPTY, which
    /// ssh then swallows as an empty key passphrase.
    pub fn queue_startup_cmd(&self, cmd: &str) -> bool {
        if !self.set_startup_cmd(cmd) {
            return false;
        }
        // What is remembered is the line as saved. What is typed may carry the saved
        // remote directory, and the agent, in the connection itself, which then has
        // nothing to type after connecting; where that is not possible the follow-up
        // types them.
        let mut line = cmd.to_string();
        if let Some(f) = self.followup.lock().unwrap().as_mut() {
            let chained = crate::remote::remote_launch_line(
                cmd,
                Some(&f.dir),
                f.resume.map(|k| (k, f.session.as_deref())),
            );
            if let Some(chained) = chained {
                line = chained;
                f.cd_in_command = true;
                f.resume = None;
            }
        }
        self.startup.queue(&line);

        // Last resort for a pane that never reports itself ready, which in practice means
        // shell integration is broken (no OSC-133 at all). One sleep, not a poll: the
        // release is event-driven, and by this point either it has already happened and
        // this is a no-op, or nothing was ever going to trigger it.
        let gate = self.startup.clone();
        std::thread::spawn(move || {
            std::thread::sleep(STARTUP_CMD_FALLBACK);
            gate.send();
        });
        true
    }

    /// This pane's startup gate, for the renderer to notify on resize (it owns the cell
    /// metrics, so it is where the real size is applied).
    pub fn startup_gate(&self) -> Arc<StartupGate> {
        self.startup.clone()
    }

    /// Arm this pane to answer ONE ssh credential prompt with `secret`.
    ///
    /// Only meaningful alongside a queued startup command: the pane is armed just before
    /// its connection is replayed, and disarms the moment it answers a prompt or the
    /// command ends, so the window in which anything could be typed is the connection
    /// itself and nothing more. An empty secret arms nothing, which is how "I will type
    /// this one myself" is expressed.
    pub fn arm_credential(&self, secret: Secret) {
        if secret.is_empty() {
            return;
        }
        let armed_at = Instant::now();
        *self.credential.lock().unwrap() = Some((secret, armed_at));
        // Expiry. One sleep, not a poll: by the time it fires the credential has almost
        // always been consumed or dropped already, and this is a no-op. A later arm is
        // left alone, which is what the timestamp is for.
        let credential = self.credential.clone();
        std::thread::spawn(move || {
            std::thread::sleep(ARM_WINDOW);
            let mut slot = credential.lock().unwrap();
            if slot.as_ref().is_some_and(|(_, at)| *at == armed_at) {
                *slot = None;
            }
        });
    }

    /// Type `secret` into this pane's connection right now, for a re-asked credential
    /// whose prompt is already on screen. Refused unless the local shell is running a
    /// remote client: had ssh given up in the meantime, the bytes would land on the
    /// local prompt, echoed and written to history.
    pub fn send_credential_now(&self, secret: Secret) -> bool {
        if secret.is_empty() || self.shell_idle() != Some(false) || !self.is_remote() {
            return false;
        }
        let _ = self.writer_tx.send(secret.line());
        self.conn.note_credential_typed();
        true
    }

    /// Queue what to type once the far shell is at its prompt after the next connection:
    /// `cd` into `dir`, then `resume`'s agent. Set right before `queue_startup_cmd`.
    /// Nothing happens unless the far shell reports its directory.
    pub fn set_followup(&self, dir: &str, resume: Option<AgentKind>, session: Option<&str>) {
        // Arbiter is the one launching it, so which agent the far screen will show is
        // known: its chrome is then read by that agent's profile, not guessed.
        if let Some(kind) = resume {
            self.agent.bind(kind, KindSource::Typed);
        }
        *self.followup.lock().unwrap() = Some(Followup {
            dir: dir.to_string(),
            resume,
            session: session.map(str::to_string),
            cd_in_command: false,
        });
    }

    /// Enter was pressed with `row` on screen in this pane. Returns what to type BEFORE
    /// the Enter, if anything: with `name_sessions` (a setting, off by default), a bare
    /// launch of an agent that takes a session id (`claude`, `copilot`) at the far
    /// shell's prompt gets ` --session-id <uuid>`, so the conversation is known from its
    /// first moment and a restore can resume exactly it (locally the agent's hook tells
    /// Arbiter; nothing on the far host can, so Arbiter names it). Only at a prompt
    /// ending a shell uses (`$`, `%`, `#`), which an agent's own box never shows.
    ///
    /// The row also keeps the pane's remote facts current: an agent typed there is that
    /// agent running (with the id it was launched into, when the line names one), any
    /// other command at a shell prompt means it is not, and a `cd` moves the inferred
    /// directory (see `remote_cd`) unless the far shell reports it itself. Ignored when
    /// an agent has the keyboard.
    pub fn on_remote_enter(&self, row: &str, name_sessions: bool) -> Option<Vec<u8>> {
        // A dismissed connection's pane being used as a local terminal: the user has moved
        // on, so the connection is forgotten and the amber button goes with it. An ssh
        // typed here latches afresh as usual.
        if self.conn.dismissed() && !self.is_remote() {
            if let Some((_, cmd)) = command_on_row(row).filter(|(_, cmd)| !cmd.is_empty()) {
                forget_connection(&self.conn, &self.agent);
                // Forgetting drops the typed-line record too, and this very line may be
                // the new connection (typed before this ran), so it is recorded again.
                self.conn.note_command(cmd.to_string());
            }
            return None;
        }
        if !self.is_remote() || self.agent_running() {
            return None;
        }
        let (ending, cmd) = command_on_row(row)?;
        let shell_prompt = matches!(ending, '$' | '%' | '#');
        match classify_launch(cmd) {
            Some((kind, TypedLaunch::Bare)) => {
                self.agent.set_remote_typed(Some(kind));
                let flag = kind.agent().name_flag().filter(|_| name_sessions && shell_prompt);
                let Some(flag) = flag else {
                    self.agent.set_remote_session(None);
                    return None;
                };
                let id = new_session_id();
                self.agent.set_remote_session(Some(id.clone()));
                Some(format!(" {flag} {id}").into_bytes())
            }
            Some((kind, TypedLaunch::Named(id))) => {
                self.agent.set_remote_typed(Some(kind));
                self.agent.set_remote_session(Some(id));
                None
            }
            Some((kind, _)) => {
                self.agent.set_remote_typed(Some(kind));
                self.agent.set_remote_session(None);
                None
            }
            None => {
                if shell_prompt {
                    self.agent.set_remote_typed(None);
                    self.agent.set_remote_session(None);
                }
                if !self.conn.remote_cwd_reported() {
                    let base = self.remote_cwd().unwrap_or_else(|| "~".to_string());
                    if let Some(target) = remote_cd(row, &base) {
                        self.conn.set_remote_cwd(target);
                    }
                }
                None
            }
        }
    }

    /// The far agent's session id, if Arbiter knows it.
    pub fn remote_session(&self) -> Option<String> {
        self.agent.remote_session()
    }

    /// The user declined to bring this pane's connection back for now: it stays at its
    /// local prompt with the amber button, and is saved as a local pane.
    pub fn dismiss_connection(&self) {
        self.conn.dismiss_connection();
    }

    /// The connection is being brought back after all.
    pub fn undismiss(&self) {
        self.conn.undismiss();
    }

    pub fn dismissed(&self) -> bool {
        self.conn.dismissed()
    }

    /// Seed from a saved layout.
    pub fn seed_remote_session(&self, id: Option<&str>) {
        self.agent.seed_remote_session(id);
    }

    /// Whether the header should offer Reconnect: the shell has exited, or this was a
    /// remote pane whose connection is not up AND whose shell is not busy making one.
    /// The busy half keeps the button from flashing while a restored pane connects.
    pub fn show_reconnect(&self) -> bool {
        self.exited() || (self.conn.was_remote() && !self.is_remote() && self.shell_idle() != Some(false))
    }

    /// What is known about whether this pane's connection asks for a credential:
    /// `None` never observed, `Some(true)` it prompted, `Some(false)` it logged in
    /// without prompting.
    pub fn prompts_for_credential(&self) -> Option<bool> {
        self.conn.prompts_for_credential()
    }

    /// Seed from a saved layout.
    pub fn set_prompts_for_credential(&self, prompts: Option<bool>) {
        self.conn.set_prompts_for_credential(prompts);
    }

    /// Which secret this pane's connection asks for, and for what, if it has been seen.
    pub fn credential_prompt(&self) -> Option<(CredentialKind, String)> {
        self.conn.credential_prompt()
    }

    /// Seed from a saved layout.
    pub fn seed_credential_prompt(&self, kind: Option<CredentialKind>, detail: Option<&str>) {
        self.conn.seed_credential_prompt(kind, detail);
    }

    /// The far host's working directory, if its shell has ever reported one.
    pub fn remote_cwd(&self) -> Option<String> {
        self.conn.remote_cwd()
    }

    /// Seed from a saved layout.
    pub fn seed_remote_cwd(&self, path: Option<&str>) {
        self.conn.seed_remote_cwd(path);
    }

    /// Whether the far shell has reported its directory on the current connection.
    pub fn remote_cwd_reported(&self) -> bool {
        self.conn.remote_cwd_reported()
    }

    /// Which agent is, or when the connection ended was, running on the far side.
    pub fn remote_agent(&self) -> Option<AgentKind> {
        self.agent.remote_agent()
    }

    /// Take the "resume the agent on the next connection" flag.
    pub fn take_remote_pending(&self) -> Option<AgentKind> {
        self.agent.take_remote_pending()
    }

    /// Seed from a saved layout.
    pub fn seed_remote_agent(&self, kind: Option<AgentKind>) {
        self.agent.seed_remote_agent(kind);
    }

    /// UI: this pane's connection dropped and should be re-run once (taken).
    pub fn take_retry_wanted(&self) -> bool {
        self.conn.take_retry_wanted()
    }

    /// UI: the credential typed into this pane was rejected; ask again (taken).
    pub fn take_reask_wanted(&self) -> bool {
        self.conn.take_reask_wanted()
    }

    /// The command to replay to rebuild this pane, if there is one.
    ///
    /// Only a recognised remote-client invocation is ever accepted, and only at the
    /// moment an ssh client is detected (see `ConnHandle::latch_startup_cmd`). A local
    /// pane is fully described by its shell and cwd, which the saved layout already
    /// carries, and replaying its last command could re-run something with side effects
    /// on every launch.
    pub fn startup_cmd(&self) -> Option<String> {
        self.conn.startup_cmd()
    }

    /// Whether this pane should be offering to reconnect: its shell has exited, or it
    /// was a remote pane whose session has ended (ssh is gone but the command that
    /// built it is still known). The `was_remote` half is what keeps a freshly restored
    /// pane from flashing the affordance before its ssh has started.
    pub fn needs_reconnect(&self) -> bool {
        self.exited() || (self.conn.was_remote() && !self.is_remote())
    }

    /// Current agent status for this pane (derived lifecycle, kind). Cheap; read it from
    /// the view.
    pub fn agent_status(&self) -> crate::agent_state::AgentStatus {
        self.agent.snapshot()
    }

    /// The agent running here, locally or remotely, if Arbiter knows which.
    pub fn agent(&self) -> Option<&'static dyn crate::agent::Agent> {
        self.agent_running().then(|| self.agent.kind()).flatten().map(|k| k.agent())
    }

    /// How many turns are known to have ended here (see `AgentHandle::finish_seq`).
    pub fn finish_seq(&self) -> u64 {
        self.agent.finish_seq()
    }

    /// What the agent here has been doing, for the activity log (a copy).
    pub fn activity(&self) -> crate::activity::Board {
        self.agent.activity()
    }

    /// The agent bound here, running or not: its kind outlives the process, so a log can
    /// still name the agent it shows.
    pub fn agent_kind(&self) -> Option<crate::agent::AgentKind> {
        self.agent.kind()
    }

    /// The user submitted a slash command here, so the chooser it opens is theirs.
    pub fn note_slash_command(&self) {
        self.agent.note_slash_command();
    }

    /// Milliseconds since the agent last drew a spinner glyph here, None if never.
    /// Static stars in a repaint count too: this says whether its status row is drawn.
    pub fn spinner_age_ms(&self) -> Option<u64> {
        self.agent.star_age_ms()
    }

    /// Keep this pane's frame as it is for `dur`, then redraw once the output has settled
    /// (see `WakeHold::freeze`).
    pub fn hold_frames(&self, dur: Duration) {
        self.wake_hold.freeze(dur);
    }

    /// Whether the agent's transcript here is scrolled away from its live bottom (see
    /// `ScreenProfile::scrolled`).
    pub fn agent_scrolled(&self) -> bool {
        self.agent.scrolled()
    }

    /// Nudge the program with a resize it cannot ignore: the PTY one column narrower,
    /// then back to the grid's size a moment later. The grid itself is untouched, so the
    /// repaint for the narrower screen still fits it. Claude's fullscreen UI re-renders
    /// everything on a resize, which is what un-freezes its status row
    /// (anthropics/claude-code#94443) where a focus event does not: on Windows the console
    /// hands focus to node as a record it ignores. One column, not one row, so the layout
    /// keeps its rows; the caller holds the frame across both repaints (`hold_frames`).
    pub fn nudge_resize(&self) {
        let master = self.master.clone();
        let term = self.term.clone();
        let size = |cols: usize, rows: usize| PtySize {
            rows: rows as u16,
            cols: cols as u16,
            pixel_width: 0,
            pixel_height: 0,
        };
        let (cols, rows) = term.lock().map(|t| t.size()).unwrap_or((80, 24));
        if let Ok(m) = master.lock() {
            let _ = m.resize(size(cols.saturating_sub(1).max(1), rows));
        }
        schedule(Instant::now() + Duration::from_millis(120), move || {
            // Back to whatever the grid is by now, in case a real resize landed meanwhile.
            let (cols, rows) = term.lock().map(|t| t.size()).unwrap_or((cols, rows));
            if let Ok(m) = master.lock() {
                let _ = m.resize(size(cols, rows));
            }
        });
    }

    /// True if an agent is running in this pane right now, whether that is a local
    /// process or one on the far side of an ssh session (recognised from its on-screen
    /// chrome). Every agent-gated affordance reads this, so the remote case lights the
    /// status dot, lists in the overview and picks the right Shift+Enter encoding
    /// without any of them knowing the difference.
    pub fn agent_running(&self) -> bool {
        self.agent.running.load(Ordering::Relaxed) || self.agent.on_screen()
    }

    /// True if this pane is driving a shell on another machine (an ssh/mosh client is
    /// its foreground program).
    pub fn is_remote(&self) -> bool {
        self.conn.is_remote()
    }

    /// Whether a LOCAL agent process is running here. This is the flag the saved layout
    /// must use: restore relaunches the agent by typing into a freshly spawned LOCAL
    /// shell, and a remote pane's agent lives on another machine, so persisting the
    /// broader `agent_running()` would have a restored ssh pane start a local agent.
    pub fn agent_running_local(&self) -> bool {
        self.agent.running.load(Ordering::Relaxed)
    }

    /// Which agent runs here locally, if one does.
    pub fn local_agent(&self) -> Option<AgentKind> {
        self.agent_running_local().then(|| self.agent.kind()).flatten()
    }

    /// Ignore spinner detection for `dur_ms`: called for a repaint that doesn't start
    /// work (window/PTY resize, or a newline/mode edit key on Windows ConPTY) so the
    /// rapid redraws don't read as "working".
    pub fn suppress_activity(&self, dur_ms: u64) {
        self.agent.suppress_activity(dur_ms);
    }

    /// Resume spinner detection immediately: called on Enter/submit, where real working
    /// is imminent and must not be delayed by a suppression window.
    pub fn clear_suppression(&self) {
        self.agent.clear_suppression();
    }

    /// The user sent Esc or Ctrl+C here (see `AgentHandle::note_interrupt`).
    pub fn last_interrupt_ms(&self) -> u64 {
        self.agent.last_interrupt_ms()
    }

    pub fn subagent_ids(&self) -> Vec<String> {
        self.agent.subagent_ids()
    }

    pub fn note_interrupt(&self) {
        self.agent.note_interrupt();
    }

    /// The agent and conversation to resume on restore IF an agent is running here AND
    /// a real conversation has happened (else `None`, so restore launches a clean agent
    /// rather than resuming a non-existent empty session).
    pub fn resumable_session(&self) -> Option<(AgentKind, String)> {
        self.agent_running_local().then(|| self.agent.resumable_session()).flatten()
    }

    /// Basename of the current working directory, if known.
    pub fn folder(&self) -> Option<String> {
        self.cwd().map(|p| {
            p.trim_end_matches(['/', '\\'])
                .rsplit(['/', '\\'])
                .next()
                .unwrap_or(&p)
                .to_string()
        })
    }

    /// Cached git info for the cwd (branch + status counts), refreshed on cd.
    pub fn git(&self) -> Option<crate::git::GitInfo> {
        self.git.lock().unwrap().clone()
    }

    /// Stable unique id for keying per-session GPU state.
    pub fn id(&self) -> u64 { self.id }

    /// Shared grid handle for the renderer.
    pub fn term(&self) -> SharedTerm { self.term.clone() }
    /// For the renderer: whether the grid is whole or mid-burst (see `WakeHold`).
    pub fn wake_hold(&self) -> WakeHold { self.wake_hold.clone() }
    /// Shared master handle (for resizing the PTY from the render path).
    pub fn master(&self) -> SharedMaster { self.master.clone() }
    /// Latest cwd from OSC-7, if the shell reported one.
    pub fn cwd(&self) -> Option<String> { self.cwd.lock().unwrap().clone() }
    /// Latest OSC-133 idle state (Some(true)=at prompt, Some(false)=running).
    pub fn shell_idle(&self) -> Option<bool> { *self.shell_idle.lock().unwrap() }

    /// Whether a command is running in this pane, for the green "running" dot.
    ///
    /// Always false for a remote pane. The shell integration that reports this is the
    /// LOCAL shell's, and from its point of view the single command `ssh` runs from
    /// connect to disconnect, so the dot would be stuck on for the whole session while
    /// saying nothing about what the far host is doing. A remote pane's useful state
    /// comes from Claude's lifecycle instead, which is read from the screen.
    pub fn shell_busy(&self) -> bool {
        self.shell_idle() == Some(false) && !self.is_remote()
    }

    pub fn write(&mut self, bytes: &[u8]) {
        let _ = self.writer_tx.send(bytes.to_vec());
    }

    pub fn resize(&self, cols: u16, rows: u16) {
        if let Ok(m) = self.master.lock() {
            let _ = m.resize(PtySize { rows, cols, pixel_width: 0, pixel_height: 0 });
        }
        self.startup.note_resized();
        self.term.lock().unwrap().resize(cols as usize, rows as usize);
    }

    /// `resize` to a size worked out for a pane that has not been drawn yet. It counts
    /// as the real size, so a queued startup command no longer waits for a drawing.
    pub fn presize(&self, cols: u16, rows: u16) {
        self.startup.presized.store(true, Ordering::Relaxed);
        self.resize(cols, rows);
    }
}

const MAX_UTF8_REMAINDER: usize = 8;

/// The input line being typed into a pane, tracked well enough to recognise a plain
/// command and to know when it can no longer be trusted.
///
/// Printable ASCII accumulates, backspace deletes, Enter submits. Any control byte
/// POISONS the line: it submits nothing until the next Enter starts a fresh one. That
/// is what makes this safe rather than clever. An arrow key, history recall, tab
/// completion or Ctrl+C means the line on screen is no longer the line seen here, so
/// the pane must remember nothing rather than something the user never ran. Poisoning
/// (not merely clearing) matters because the tail of an escape sequence is itself
/// printable: without it, an up-arrow leaves `[A` behind and submits *that*.
#[derive(Default)]
struct TypedLine {
    line: String,
    poisoned: bool,
}

impl TypedLine {
    /// Fold typed bytes in, returning the last command submitted with Enter, if any.
    /// Pure state machine, so it is tested without a PTY.
    fn fold(&mut self, bytes: &[u8]) -> Option<String> {
        let mut submitted = None;
        for &b in bytes {
            match b {
                b'\r' | b'\n' => {
                    let cmd = std::mem::take(&mut self.line).trim().to_string();
                    let trusted = !std::mem::take(&mut self.poisoned);
                    if trusted && !cmd.is_empty() {
                        submitted = Some(cmd);
                    }
                }
                0x08 | 0x7f => {
                    self.line.pop();
                }
                0x20..=0x7e if !self.poisoned => self.line.push(b as char),
                0x20..=0x7e => {}
                _ => {
                    self.line.clear();
                    self.poisoned = true;
                }
            }
        }
        submitted
    }
}

fn reader_loop(
    mut reader: Box<dyn Read + Send>,
    writer_tx: std::sync::mpsc::Sender<Vec<u8>>,
    term: SharedTerm,
    cwd: Arc<Mutex<Option<String>>>,
    shell_idle: Arc<Mutex<Option<bool>>>,
    agent: Arc<AgentHandle>,
    conn: Arc<ConnHandle>,
    git: Arc<Mutex<Option<crate::git::GitInfo>>>,
    watcher: Arc<Mutex<Option<GitWatcher>>>,
    cmd_epoch: CmdEpoch,
    exited: Arc<AtomicBool>,
    startup: Arc<StartupGate>,
    credential: Armed,
    last_exit: Arc<Mutex<Option<i32>>>,
    followup: Arc<Mutex<Option<Followup>>>,
    wake_hold: WakeHold,
) {
    let running = agent.running.clone();
    let mut buf = [0u8; 8192];
    let mut remainder: Vec<u8> = Vec::new();
    let mut osc = String::new();
    let mut in_osc = false;
    let mut prev_cwd: Option<String> = None;
    let mut prev_idle: Option<bool> = None;
    let mut first_prompt = true;
    let mut prev_agent_owns = false;
    let hide_wake_pending = Arc::new(AtomicBool::new(false));
    let mut recorder = crate::debug::PaneRecorder::new(agent.pane_id);
    // The last working reading, for logging the screen when it goes.
    let mut was_working = false;

    loop {
        let n = match reader.read(&mut buf) {
            // EOF (or a dead PTY): the shell is gone. Publish that and wake the UI, so
            // a pane whose shell exited can render as such and offer to reconnect
            // instead of sitting on a frozen screen forever. Writes to this PTY are
            // silently dropped from here on, so recovery has to respawn the session.
            Ok(0) | Err(_) => {
                exited.store(true, Ordering::Relaxed);
                running.store(false, Ordering::Relaxed);
                connection_edge(&conn, &agent, false);
                wake_ui();
                break;
            }
            Ok(n) => n,
        };
        // Stitch any partial UTF-8 from last read onto this chunk.
        let mut chunk = Vec::with_capacity(remainder.len() + n);
        chunk.extend_from_slice(&remainder);
        chunk.extend_from_slice(&buf[..n]);
        remainder.clear();
        let valid_up_to = match std::str::from_utf8(&chunk) {
            Ok(_) => chunk.len(),
            Err(e) => e.valid_up_to(),
        };
        if valid_up_to < chunk.len() {
            remainder = chunk[valid_up_to..].to_vec();
            if remainder.len() > MAX_UTF8_REMAINDER {
                remainder.clear();
            }
        }
        let valid = &chunk[..valid_up_to];
        if valid.is_empty() {
            continue;
        }
        recorder.chunk(valid);

        // Feed the full byte stream to the grid (alacritty parses VT incl. OSC),
        // then write back any replies it produced: responses to queries the running
        // program sent (cursor position, device attributes, status). Apps like vim or
        // .NET/Spectre console UIs wait on these; dropping them made their input
        // handling misbehave. Titles and bells come out of the same parse.
        let (responses, cursor_grace, signals) = {
            let mut t = term.lock().unwrap();
            t.feed(valid);
            (t.take_responses(), t.cursor_grace_remaining(), t.take_signals())
        };
        if !responses.is_empty() {
            // Hand off to the writer thread: never write from here, or a blocking PTY
            // write would stop us draining output and could deadlock the slave.
            let _ = writer_tx.send(responses);
        }
        // The grid changed: wake the UI to redraw (event-driven; the UI no longer polls
        // the grid every frame), once this burst of output has landed (see `WakeHold`);
        // the UI coalesces wakes further, so a burst is one redraw.
        wake_hold.extend();
        // A cursor the program hid is still drawn for a grace period (see
        // `term::CURSOR_HIDE_GRACE`). If it stays hidden, only a frame after the grace
        // takes it off screen, and nothing else may be due by then: one wake, once.
        if let Some(remaining) = cursor_grace {
            if !hide_wake_pending.swap(true, Ordering::Relaxed) {
                let pending = hide_wake_pending.clone();
                schedule(Instant::now() + remaining + Duration::from_millis(5), move || {
                    pending.store(false, Ordering::Relaxed);
                    wake_ui();
                });
            }
        }
        // While an agent owns the pane its wheel goes to the agent (mouse reporting), so
        // Arbiter's scrollback cannot be read there, yet the agent's redraws fill it: a
        // 5000-line history of redraw churn per Claude pane, some 25 MB each. Cap it for
        // the duration and give the configured depth back when the agent leaves.
        let agent_owns = running.load(Ordering::Relaxed) || agent.on_screen();
        if agent_owns != prev_agent_owns {
            prev_agent_owns = agent_owns;
            let configured = crate::term::SCROLLBACK.load(Ordering::Relaxed);
            let lines = if agent_owns { configured.min(crate::term::AGENT_SCROLLBACK) } else { configured };
            term.lock().unwrap().set_history(lines);
        }

        // A REMOTE pane (an ssh/mosh client in the foreground) can't be detected the
        // local way: the process scan sees only `ssh` and the far host fires no hook. So
        // probe the rendered screen for the agent's own chrome instead: the bound
        // agent's, or while none is bound, every agent's. Deliberately gated on `remote`,
        // so a local pane's detection path is byte-for-byte the one that already works
        // and can't regress here.
        if conn.is_remote() {
            let detected = {
                let t = term.lock().unwrap();
                match agent.kind() {
                    Some(k) => t.chrome(k.agent().screen()).then_some(k),
                    None => t.detect(),
                }
            };
            note_screen(&conn, &agent, detected);
        } else if crate::debug::debug_enabled() {
            // Diagnostic (ARBITER_CLAUDE_DEBUG): run the probe on LOCAL panes too, where
            // the process scan is ground truth, and log both. It changes nothing, but it
            // is how the chrome markers get verified against a real agent, and how a
            // future UI change that breaks them gets caught: a pane with a local agent
            // and chrome=false at its prompt means the markers or the cursor geometry in
            // the agent's `ScreenProfile` have drifted.
            if let Some(k) = agent.kind() {
                let chrome = term.lock().unwrap().chrome(k.agent().screen());
                crate::debug::debug_log(&format!(
                    "chrome probe: {k:?} chrome={chrome} local_agent={}",
                    running.load(Ordering::Relaxed)
                ));
            }
        }
        // The login is known to be over (see `ConnHandle::note_login_evidence`), so a
        // credential still held for it cannot be meant for anything on this pane.
        if conn.login_seen() {
            *credential.lock().unwrap() = None;
        }
        let agent_owns = running.load(Ordering::Relaxed) || agent.on_screen();
        if let Some(kind) = agent.kind().filter(|_| agent_owns) {
            // Read the live turn from the *rendered screen*, by this agent's profile
            // (level-triggered, so attention clears the instant a menu leaves: the user
            // escapes/answers). A menu/approval prompt → attention (no hook covers
            // AskUserQuestion/plan); a working row → working. Working is also the
            // spinner glyphs in the *new* bytes (chunk-based like the web: instant, and
            // a stale star left on screen can't pin it to "working").
            let profile = kind.agent().screen();
            let state = term.lock().unwrap().screen_state(profile);
            let crate::agent_screen::ScreenState {
                menu,
                scrolled,
                waiting,
                working,
                idle_box,
                slash_input,
                shells,
                draft,
            } = state;
            // Scrolled away, everything on screen is history: an approval box the user
            // is reading back over is not a prompt waiting on them.
            let menu = menu && !scrolled;
            // Order matters: the two holds below read `waiting_background` and
            // `working_row`, so both must be current before the scroll edge is taken,
            // and the row's edge reads the draft.
            agent.set_waiting_background(waiting);
            agent.set_background_shells(shells);
            agent.set_draft(draft);
            // While scrolled, Claude draws no status row, so its absence says nothing and
            // must not count as a turn end. Leave the last reading standing; the redraw
            // that puts the view back at the bottom refreshes it.
            if !scrolled {
                // What the reading that took the hint away saw, since nothing else can
                // tell a turn's end from the hint giving way to something else.
                if was_working && !working && crate::debug::debug_enabled() {
                    let rows = term.lock().unwrap().rows_around_cursor(3, profile.chrome_rows_below);
                    crate::debug::debug_log(&format!("pane {}: hint gone, draft={draft:?}, {rows}", agent.pane_id));
                }
                was_working = working;
                agent.set_working_row(working, idle_box);
            }
            agent.set_menu(menu, slash_input);
            agent.set_scrolled(scrolled);
            if !menu {
                if let Some(glyphs) = crate::agent_screen::activity_key(profile, valid) {
                    agent.note_activity(glyphs);
                }
            }
            for s in &signals {
                agent.note_signal(s);
            }
            if recorder.wants_screen() {
                let lifecycle = agent.snapshot().lifecycle;
                recorder.screen(kind, || term.lock().unwrap().visible_rows(), state, lifecycle, &signals);
            }
        }

        // Separately scan for OSC-7 (cwd) + OSC-133 (busy/idle), which the grid
        // doesn't surface, and OSC 9 / 777, which alacritty drops.
        let text = unsafe { std::str::from_utf8_unchecked(valid) };

        // ssh's credential prompt. An ARMED pane (a connection whose credential the user
        // supplied) answers it once, then disarms; a prompt after that answer, or a
        // denial, means the answer was wrong and the UI is asked to re-ask.
        //
        // The `shell_idle == Some(false)` guard is the load-bearing safety rule, not a
        // nicety: it means a command is running, so the shell is not reading a command
        // line. Were a prompt pattern ever to match while the shell sat at its prompt,
        // the secret would be echoed on screen AND written into this pane's private
        // command-history file. `shell_idle` is read from BEFORE this chunk's own OSC
        // scan below, which is the state the output was produced under.
        if *shell_idle.lock().unwrap() == Some(false) {
            // Once the login is known complete, a further prompt or denial belongs to
            // something else on the far host (a nested ssh, a `cd` into a forbidden
            // directory) and says nothing about this connection's credential.
            if is_credential_prompt(text) && conn.startup_cmd().is_some() {
                conn.note_credential_prompt(describe_credential_prompt(text));
                match credential.lock().unwrap().take() {
                    Some((secret, _)) => {
                        let _ = writer_tx.send(secret.line());
                        conn.note_credential_typed();
                    }
                    None if !conn.login_seen() => {
                        conn.note_credential_rejected();
                    }
                    None => {}
                }
            } else if !conn.login_seen() && permission_denied(text) {
                conn.note_credential_rejected();
            }
            if connect_failed(text) {
                conn.note_connect_failure();
            }
            if conn.is_remote() && !conn.remote_cwd_reported() && cd_failed(text) {
                conn.revert_remote_cwd();
            }
            // The conversation Arbiter would resume no longer exists on the far host, so
            // stop naming it: the fallbacks (continue-last, then a fresh agent) take over.
            let gone = agent.kind().is_some_and(|k| k.agent().gone_markers().iter().any(|m| text.contains(m)));
            if conn.is_remote() && gone {
                agent.set_remote_session(None);
            }
        }
        for ch in text.chars() {
            if in_osc {
                if ch == '\x07' || (osc.ends_with('\x1b') && ch == '\\') {
                    let payload = if osc.ends_with('\x1b') { &osc[..osc.len() - 1] } else { &osc };
                    if let Some(rest) = payload.strip_prefix("133;") {
                        let (idle, code) = osc133(rest);
                        if code.is_some() {
                            *last_exit.lock().unwrap() = code;
                        }
                        if let Some(idle) = idle {
                            *shell_idle.lock().unwrap() = Some(idle);
                            if prev_idle != Some(idle) {
                                prev_idle = Some(idle);
                                if idle {
                                    // The shell has reached a prompt, so release any queued
                                    // startup command now. It is deliberately NOT written at
                                    // spawn time: on ConPTY a CR written into a PTY that
                                    // nothing is reading yet can arrive as CRLF, and the stray
                                    // LF is then consumed by whatever runs next. ssh read it as
                                    // an empty key passphrase and fell straight through to
                                    // password auth before the user could type anything.
                                    // `take` makes this once-only, so later prompts are unaffected.
                                    // The PTY is being read. If the pane has also been
                                    // resized, this releases any queued startup command.
                                    startup.note_prompt();
                                    // The shell drew this prompt, so a launcher has started it.
                                    if std::mem::take(&mut first_prompt) {
                                        if let Some(&pid) = agent.shell_pid.get() {
                                            crate::priority::raise_launched_shell(pid);
                                        }
                                    }
                                    // The command that needed a credential has ended, so
                                    // stop holding one. Bounds the armed window to the
                                    // connection itself.
                                    *credential.lock().unwrap() = None;
                                    // Prompt returned → the foreground command (incl. an
                                    // agent, or an ssh session) ended.
                                    let was = running.swap(false, Ordering::Relaxed);
                                    if was {
                                        // The agent stopped → persist so a restore doesn't
                                        // relaunch it, and forget its event log so a late
                                        // hook can't re-mark this pane as running it.
                                        SAVE_DIRTY.store(true, Ordering::Relaxed);
                                        agent.end_session();
                                    }
                                    // The LOCAL prompt is back, so any ssh session is over and
                                    // the remote agent with it (this also drops the on-screen
                                    // latch). The chrome probe would clear it on the next chunk
                                    // anyway; doing it on the edge means the dot goes out the
                                    // moment the session ends rather than on the next output.
                                    if conn.is_remote() {
                                        let code = *last_exit.lock().unwrap();
                                        // ssh's own failure code after a session that was
                                        // up is a drop: not a refusal, not an `exit`. Worth
                                        // one automatic re-run, which the UI performs.
                                        if code == Some(SSH_CONNECTION_FAILED) {
                                            conn.request_retry(RETRY_MIN_CONNECTION);
                                        }
                                        // Ended before the far shell ever showed a prompt,
                                        // with the command's own status rather than ssh's:
                                        // the `cd` the connection carried failed, so that
                                        // directory is gone. Forget it, or every reconnect
                                        // would fail the same way.
                                        let chained = followup
                                            .lock()
                                            .unwrap()
                                            .as_ref()
                                            .is_some_and(|f| f.cd_in_command);
                                        if chained
                                            && !conn.login_seen()
                                            && code.is_some_and(|c| c != 0 && c != SSH_CONNECTION_FAILED)
                                        {
                                            conn.set_remote_cwd(None);
                                        }
                                        // A session that was up and ended with the far
                                        // shell's own status was ended by the user (`exit`),
                                        // not lost. The pane is a local shell again.
                                        let left = conn.login_seen()
                                            && code.is_some_and(|c| c != SSH_CONNECTION_FAILED);
                                        connection_edge(&conn, &agent, false);
                                        if left {
                                            forget_connection(&conn, &agent);
                                        }
                                        SAVE_DIRTY.store(true, Ordering::Relaxed);
                                    }
                                    // Whatever was to be typed at the far prompt has no far
                                    // prompt to go to any more.
                                    *followup.lock().unwrap() = None;
                                    // A command just finished: it may have changed
                                    // files, so refresh the git status.
                                    recompute_git(cwd.clone(), git.clone());
                                } else {
                                    // A command started → wake the monitor to scan.
                                    let (lock, cvar) = &*cmd_epoch;
                                    *lock.lock().unwrap() += 1;
                                    cvar.notify_all();
                                }
                            }
                        }
                    } else if let Some(signal) = crate::term_signal::parse_osc(payload) {
                        if agent_owns {
                            agent.note_signal(&signal);
                        }
                    }
                    if let Some(report) = parse_osc7(payload) {
                        match osc7_origin(&report.host, local_host_name(), conn.is_remote()) {
                            Osc7Origin::Remote => {
                                conn.note_remote_cwd(report.path.clone());
                                remote_ready(&conn, &agent, &credential, &followup, &writer_tx, Some(&report.path));
                            }
                            Osc7Origin::Local => {
                                let path = local_path(&report.path);
                                let changed = prev_cwd.as_ref() != Some(&path);
                                *cwd.lock().unwrap() = Some(path.clone());
                                if changed {
                                    prev_cwd = Some(path.clone());
                                    // Saved at once: a crash keeps every `cd`, not
                                    // only those some other change happened to save.
                                    SAVE_DIRTY.store(true, Ordering::Relaxed);
                                    recompute_git(cwd.clone(), git.clone());
                                    // Re-point the FS watcher at the new repo so external
                                    // edits (made outside the terminal) refresh git too.
                                    repoint_watcher(&watcher, &cwd, &git, path);
                                }
                            }
                        }
                    }
                    osc.clear();
                    in_osc = false;
                } else {
                    osc.push(ch);
                    if osc.len() > 1024 {
                        osc.clear();
                        in_osc = false;
                    }
                }
            } else if ch == '\x1b' {
                osc.clear();
                osc.push(ch);
            } else if osc == "\x1b" && ch == ']' {
                osc.clear();
                in_osc = true;
            } else {
                osc.clear();
            }
        }

        // A far shell without integration announces nothing, so its first prompt is
        // recognised on screen instead (see `looks_like_prompt`). Only while the login
        // is unconfirmed, never while a credential is still to be typed, and for a
        // connection known to prompt not before that prompt has been seen: a pre-login
        // banner line must not pass for the prompt.
        if conn.is_remote()
            && !conn.login_seen()
            && credential.lock().unwrap().is_none()
            && (conn.prompts_for_credential() != Some(true) || conn.prompted_this_connection())
        {
            let row = term.lock().unwrap().cursor_row_text();
            if looks_like_prompt(&row) {
                remote_ready(&conn, &agent, &credential, &followup, &writer_tx, None);
            }
        }
    }
}

/// Recompute git info for the current cwd off-thread. Only applies the result
/// if the cwd hasn't changed since (so a `cd`'s stale pre-`cd` scan can't
/// clobber the new dir's info — the idle edge fires before the OSC-7 cwd update).
fn recompute_git(cwd: Arc<Mutex<Option<String>>>, git: Arc<Mutex<Option<crate::git::GitInfo>>>) {
    let path = match cwd.lock().unwrap().clone() {
        Some(p) => p,
        None => {
            *git.lock().unwrap() = None;
            return;
        }
    };
    std::thread::spawn(move || {
        let info = crate::git::repo_info(&path);
        if cwd.lock().unwrap().as_deref() == Some(path.as_str()) {
            let mut guard = git.lock().unwrap();
            if *guard != info {
                *guard = info;
                drop(guard);
                // Redraw. Without this a watcher-driven refresh (a git
                // command in a SIBLING pane on the same repo) would update the cached
                // info but never repaint until the next unrelated redraw.
                wake_ui();
            }
        }
    });
}

/// Whether a debounced FS change (path relative to the repo root) should refresh
/// the git status. Watched recursively, so we filter here:
///   - skip gitignored high-churn dirs (`target/`, `node_modules/`, …) git ignores;
///   - inside `.git/`, take only metadata the status reflects (HEAD, index, refs,
///     packed-refs, MERGE_HEAD, …) — skip the object store + logs/reflog that churn
///     on commits/fetches/gc, and transient `*.lock` files. The `.lock` skip is
///     scoped to `.git/` so a working-tree `Cargo.lock` / `yarn.lock` still counts.
/// Our status reads use `--no-optional-locks`, so observing `.git/` can't self-loop.
pub fn git_relevant_change(rel: &std::path::Path) -> bool {
    use std::path::Component;
    let names: Vec<&str> = rel
        .components()
        .filter_map(|c| match c {
            Component::Normal(s) => s.to_str(),
            _ => None,
        })
        .collect();
    if names
        .iter()
        .any(|n| matches!(*n, "target" | "node_modules" | "dist" | ".next" | ".venv" | "__pycache__"))
    {
        return false;
    }
    if names.first() == Some(&".git") {
        return !matches!(names.get(1).copied(), Some("objects") | Some("logs"))
            && !names.last().map_or(false, |f| f.ends_with(".lock"));
    }
    true
}

/// Point the session's FS watcher at the repo containing `cwd_path`, replacing
/// any previous watcher. On any debounced filesystem change under the repo root
/// we recompute git — so edits made *outside* the terminal (a text editor, a
/// branch switch in another tool) refresh the status without polling. This is
/// what VS Code does (FSEvents / ReadDirectoryChangesW / inotify via `notify`).
/// Runs off the reader thread: resolving the repo root spawns `git`, which we
/// don't want to block terminal output on.
fn repoint_watcher(
    watcher: &Arc<Mutex<Option<GitWatcher>>>,
    cwd: &Arc<Mutex<Option<String>>>,
    git: &Arc<Mutex<Option<crate::git::GitInfo>>>,
    cwd_path: String,
) {
    let watcher = watcher.clone();
    let cwd = cwd.clone();
    let git = git.clone();
    std::thread::spawn(move || {
        let new = crate::git::repo_root(&cwd_path).and_then(|root| {
            let cwd = cwd.clone();
            let git = git.clone();
            let root_path = std::path::PathBuf::from(&root);
            let mut deb = new_debouncer(Duration::from_millis(400), move |res: DebounceEventResult| {
                let Ok(events) = res else { return };
                // Refresh only on changes the status reflects (see git_relevant_change):
                // meaningful `.git/` metadata + working-tree files, NOT object/log churn or
                // gitignored build dirs. This lets a git command (staging/commit/branch) in
                // one pane refresh SIBLING panes on the same repo — terminal git commands
                // also still refresh their own pane via the OSC-133 prompt edge.
                let relevant = events.iter().any(|e| {
                    let rel = e.path.strip_prefix(&root_path).unwrap_or(e.path.as_path());
                    git_relevant_change(rel)
                });
                if relevant {
                    recompute_git(cwd.clone(), git.clone());
                }
            })
            .ok()?;
            deb.watcher()
                .watch(std::path::Path::new(&root), RecursiveMode::Recursive)
                .ok()?;
            Some(deb)
        });
        // Replacing the slot drops the previous watcher, stopping the old watch.
        *watcher.lock().unwrap() = new;
    });
}

/// Per-session agent monitor: blocks until a busy edge (a command started), then scans
/// the shell's descendants for any registered agent, with a short retry since the agent
/// execs a moment after the edge. Bails early if the shell returns to idle (a quick
/// command that wasn't an agent). The reader clears `running` on the idle edge. Ends
/// when the session is dropped: Drop raises `closed` and notifies the epoch condvar
/// (see `Session`'s Drop).
fn agent_monitor(
    shell_pid: u32,
    cmd_epoch: CmdEpoch,
    shell_idle: Arc<Mutex<Option<bool>>>,
    agent: Arc<AgentHandle>,
    conn: Arc<ConnHandle>,
    closed: Arc<AtomicBool>,
) {
    // How long to keep looking for an agent after a command starts. Enough to catch a
    // slow cold launch (Windows especially: $PROFILE + shim + node + MCP servers,
    // antivirus scanning node.exe), well beyond the old 2s that missed them, yet
    // bounded so a long-running NON-agent command (a build, a dev server) only gets a
    // short burst (~7 backed-off checks) and then nothing.
    const SCAN_WINDOW: Duration = Duration::from_secs(10);

    crate::priority::raise_pane(shell_pid);
    let (lock, cvar) = &*cmd_epoch;
    let mut last = *lock.lock().unwrap();
    loop {
        // Block until a command actually starts (a busy edge bumps the epoch). The 60s
        // timeout is ONLY a lost-wakeup safety net: on a pure timeout the epoch is
        // unchanged, so we loop back WITHOUT scanning; nothing runs while idle.
        let prev = last;
        {
            let guard = lock.lock().unwrap_or_else(PoisonError::into_inner);
            let (guard, _to) = cvar
                .wait_timeout_while(guard, Duration::from_secs(60), |e| {
                    *e == prev && !closed.load(Ordering::Relaxed)
                })
                .unwrap_or_else(PoisonError::into_inner);
            last = *guard;
        }
        if closed.load(Ordering::Relaxed) {
            return;
        }
        if last == prev {
            continue; // woke on the timeout with no new command → don't scan
        }
        // A command started. Look for an agent with BACKOFF until we find one, the shell
        // returns to idle (command ended → wasn't an agent), or the window elapses. The
        // loop stops the instant an agent appears, so a running agent is never scanned,
        // and it never runs while idle (that's the blocking wait above).
        crate::debug::debug_log(&format!("agent_monitor: busy edge on shell_pid={shell_pid}, scanning"));
        let started = Instant::now();
        let mut delay = Duration::from_millis(250);
        loop {
            if let Some((kind, pid)) = crate::procscan::agent_under(shell_pid) {
                crate::priority::raise(pid);
                agent.bind(kind, KindSource::Scan);
                agent.running.store(true, Ordering::Relaxed);
                // Persist that an agent is running here (even before a conversation
                // binds) so a restore relaunches it.
                SAVE_DIRTY.store(true, Ordering::Relaxed);
                crate::debug::debug_log(&format!("agent_monitor: {kind:?} found on shell_pid={shell_pid}"));
                break;
            }
            // Not an agent locally. An ssh/mosh client means the foreground program is on
            // another machine, so hand the pane to the screen probe (see `reader_loop`)
            // and stop scanning: nothing local will ever appear for it. Uses the same
            // 250ms-gated snapshot the agent scan just took, so it is effectively free.
            if let Some(pid) = crate::procscan::ssh_under(shell_pid) {
                crate::priority::raise(pid);
                connection_edge(&conn, &agent, true);
                crate::debug::debug_log(&format!("agent_monitor: ssh on shell_pid={shell_pid}"));
                // A connection still up when the arm window closes, having never
                // prompted, logged in without a credential. Learned here because a far
                // host without the snippet and without an agent offers no other evidence.
                // One sleep, not a poll; checks it is still the same connection.
                let since = conn.remote_since_ms();
                let conn = conn.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(ARM_WINDOW);
                    if conn.remote_since_ms() == since {
                        conn.note_login_evidence();
                    }
                });
                break;
            }
            if *shell_idle.lock().unwrap() == Some(true) {
                break; // command finished → it wasn't an agent
            }
            if started.elapsed() >= SCAN_WINDOW {
                break; // give up for this command: don't scan a long non-agent one forever
            }
            std::thread::sleep(delay);
            delay = (delay * 2).min(Duration::from_secs(2)); // 250ms → 500ms → 1s → 2s cap
        }
    }
}

fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            if let (Some(h), Some(l)) = (hex(b[i + 1]), hex(b[i + 2])) {
                out.push(h * 16 + l);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(c: u8) -> Option<u8> {
    match c {
        b'0'..=b'9' => Some(c - b'0'),
        b'a'..=b'f' => Some(c - b'a' + 10),
        b'A'..=b'F' => Some(c - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::{git_relevant_change, TypedLine};
    use std::path::Path;

    // A pane knows the folder its shell started in before the shell reports one, so a
    // save in between, or from a shell that never reports, keeps the folder; a folder the
    // shell reports asks for a save at once, so a crash cannot lose the `cd`.
    #[cfg(windows)]
    #[test]
    fn a_pane_knows_its_folder_from_the_start_and_saves_a_change() {
        use std::sync::atomic::Ordering;
        use std::time::{Duration, Instant};
        let start = std::env::temp_dir().to_string_lossy().trim_end_matches('\\').to_string();
        let mut cmd = portable_pty::CommandBuilder::new("powershell.exe");
        cmd.args([
            "-NoProfile",
            "-Command",
            "Start-Sleep -Milliseconds 500; [Console]::Write([char]27 + ']7;file:///C:/Windows' + [char]7); Start-Sleep 2",
        ]);
        cmd.cwd(&start);
        let session = super::Session::spawn(80, 24, cmd).unwrap();
        assert_eq!(session.cwd().as_deref(), Some(start.as_str()), "known before the shell says");
        super::SAVE_DIRTY.store(false, Ordering::Relaxed);
        let deadline = Instant::now() + Duration::from_secs(20);
        while session.cwd().as_deref() != Some(r"C:\Windows") {
            assert!(Instant::now() < deadline, "the reported folder never arrived: {:?}", session.cwd());
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(super::SAVE_DIRTY.load(Ordering::Relaxed), "a new folder asks for a save");
    }

    // A queued pane has no shell until the queue is started, and what was typed into it
    // before then (a restored agent's command) is the first thing its shell reads.
    #[cfg(unix)]
    #[test]
    fn a_queued_pane_starts_with_the_queue_and_keeps_what_was_typed_before() {
        use std::time::{Duration, Instant};
        let mut cmd = portable_pty::CommandBuilder::new("/bin/sh");
        cmd.args(["-c", "read line; [ \"$line\" = resume ] && exit 7; exit 1"]);
        let mut session = super::Session::spawn_queued(80, 24, cmd, crate::start_queue::Rank::Rest).unwrap();
        session.write(b"resume\n");
        std::thread::sleep(Duration::from_millis(300));
        assert!(session.agent.shell_pid.get().is_none(), "started before the queue was");
        assert!(!session.exited());
        crate::start_queue::global().start();
        let deadline = Instant::now() + Duration::from_secs(20);
        while !session.exited() {
            assert!(Instant::now() < deadline, "the queued shell never ran");
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(session.exit_status(), Some(7), "the shell did not read the line typed before it started");
    }

    // Live harness, needing a signed-in Claude on PATH, the debug `arbiter` built beside
    // the test binary, and `ARBITER_LIVE_CWD` naming a folder Claude already trusts (it
    // asks before working anywhere else). A real interactive Claude in a headless pane
    // is told to start three sub-agents of different lengths in the background and
    // report as each finishes: its turn ends at once and it is woken for each report,
    // which is four turns for one job, with reports arriving during those turns.
    // The pane must read as working from the prompt to the last reply without a break,
    // and count one finish. It spends a few short turns and two small sub-agents.
    // `cargo build --bin arbiter && ARBITER_LIVE_CWD=~/some/trusted/folder cargo test --lib session::tests::live_background -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_background_subagents_hold_the_pane_working() {
        use crate::agent_state::Lifecycle;
        use std::time::{Duration, Instant};
        let cwd = std::env::var("ARBITER_LIVE_CWD").expect("ARBITER_LIVE_CWD: a folder Claude trusts");
        let data = std::env::temp_dir().join(format!("arbiter-live-bg-{}", std::process::id()));
        std::fs::create_dir_all(&data).unwrap();
        std::env::set_var("ARBITER_DATA_DIR", &data);
        let test_exe = std::env::current_exe().unwrap();
        let arbiter = test_exe.parent().unwrap().parent().unwrap().join(if cfg!(windows) { "arbiter.exe" } else { "arbiter" });
        assert!(arbiter.is_file(), "build the binary first: {}", arbiter.display());
        let s = crate::agent_shim::setup(&data, &std::env::var("PATH").unwrap_or_default(), &arbiter).expect("setup");
        let _watch = crate::agent_watch::start_watcher();
        let mut cmd = portable_pty::CommandBuilder::new(s.bin_dir.join(if cfg!(windows) { "claude.cmd" } else { "claude" }));
        cmd.cwd(cwd);
        for (k, v) in &s.env {
            cmd.env(k, v);
        }
        cmd.env_remove(crate::agent_shim::LAUNCHED_ENV);
        let t0 = Instant::now();
        let at = |t0: Instant| t0.elapsed().as_millis();
        let mut session = super::Session::spawn(140, 45, cmd).unwrap();
        let prompt = "Test of a terminal UI; change no files. In ONE message start three general-purpose \
                      sub-agents with run_in_background true. The task of each is exactly: \"Reply with the \
                      integers 1 to N, one per line, and nothing else.\" with N being 250 for the first, \
                      300 for the second and 900 for the third. Then end your turn with the single word \
                      WAITING. Each time you are notified that one finished, reply only with the single \
                      word NOTED, unless all three have finished, in which case reply only DONE.";
        let (mut sent, mut last) = (false, String::new());
        // The longest the pane read as idle between the prompt and the finish.
        let (mut working_since_prompt, mut idle_from, mut longest_idle) = (false, None::<Instant>, Duration::ZERO);
        let mut most_helpers = 0;
        let mut finished_at = None::<Instant>;
        while t0.elapsed() < Duration::from_secs(150) {
            if !sent && session.agent_running() && t0.elapsed() > Duration::from_secs(6) {
                sent = true;
                session.write(prompt.as_bytes());
                std::thread::sleep(Duration::from_millis(400));
                session.clear_suppression();
                session.write(b"\r");
                println!("[{:>6} ms] prompt sent", at(t0));
            }
            let st = session.agent_status();
            let now = format!("{:?} subagents={} finishes={}", st.lifecycle, st.subagents, session.finish_seq());
            if now != last {
                println!("[{:>6} ms] {now}", at(t0));
                last = now;
            }
            most_helpers = most_helpers.max(st.subagents);
            if sent && finished_at.is_none() {
                match st.lifecycle {
                    Lifecycle::Working => {
                        working_since_prompt = true;
                        if let Some(from) = idle_from.take() {
                            longest_idle = longest_idle.max(from.elapsed());
                        }
                    }
                    _ if working_since_prompt && session.finish_seq() == 0 => {
                        idle_from.get_or_insert_with(Instant::now);
                    }
                    _ => {}
                }
                if session.finish_seq() > 0 {
                    finished_at = Some(Instant::now());
                }
            }
            // Ten seconds past the finish: long enough to see that nothing comes back.
            if finished_at.is_some_and(|f| f.elapsed() > Duration::from_secs(10)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let rows = session.term().lock().unwrap().visible_rows();
        println!("--- screen at the end:\n{}", rows.join("\n"));
        println!("longest idle reading before the finish: {longest_idle:?}");
        assert!(sent, "Claude never came up");
        assert_eq!(most_helpers, 3, "every sub-agent was counted");
        assert!(finished_at.is_some(), "the job never counted as finished");
        assert!(rows.iter().any(|r| r.contains("DONE")), "Claude did not get to the end");
        assert!(longest_idle < Duration::from_millis(300), "the pane read as idle mid-job for {longest_idle:?}");
        let st = session.agent_status();
        assert_eq!((st.lifecycle, st.subagents, session.finish_seq()), (Lifecycle::Ready, 0, 1), "one job, one finish, then idle");
        let _ = std::fs::remove_dir_all(&data);
    }

    // Live harness, set up as `live_background`: a follow-up typed into the box while a
    // turn runs. Left there, it hides Claude's "esc to interrupt" hint, which read as the
    // turn's end. Sent with Enter, Claude queues it and takes it up when the turn ends,
    // with a Stop between the two. Either way the user sees one job, and one finish after
    // the last reply is right.
    // `cargo build --bin arbiter && ARBITER_LIVE_CWD=~/some/trusted/folder cargo test --lib session::tests::live_follow_up -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn live_follow_up_typed_during_a_turn_counts_no_finish() {
        live_follow_up(false);
    }

    #[test]
    #[ignore]
    fn live_follow_up_queued_during_a_turn_counts_one_finish() {
        live_follow_up(true);
    }

    fn live_follow_up(send: bool) {
        use std::time::{Duration, Instant};
        let cwd = std::env::var("ARBITER_LIVE_CWD").expect("ARBITER_LIVE_CWD: a folder Claude trusts");
        let data = std::env::temp_dir().join(format!("arbiter-live-follow-up-{}-{send}", std::process::id()));
        std::fs::create_dir_all(&data).unwrap();
        std::env::set_var("ARBITER_DATA_DIR", &data);
        let test_exe = std::env::current_exe().unwrap();
        let arbiter = test_exe.parent().unwrap().parent().unwrap().join(if cfg!(windows) { "arbiter.exe" } else { "arbiter" });
        assert!(arbiter.is_file(), "build the binary first: {}", arbiter.display());
        let s = crate::agent_shim::setup(&data, &std::env::var("PATH").unwrap_or_default(), &arbiter).expect("setup");
        let _watch = crate::agent_watch::start_watcher();
        let mut cmd = portable_pty::CommandBuilder::new(s.bin_dir.join(if cfg!(windows) { "claude.cmd" } else { "claude" }));
        cmd.cwd(cwd);
        for (k, v) in &s.env {
            cmd.env(k, v);
        }
        cmd.env_remove(crate::agent_shim::LAUNCHED_ENV);
        let profile = crate::agent::AgentKind::Claude.agent().screen();
        let t0 = Instant::now();
        let at = |t0: Instant| t0.elapsed().as_millis();
        let mut session = super::Session::spawn(140, 45, cmd).unwrap();
        // A reply long enough to still be streaming when the typing starts. Not a shell
        // command: Claude's harness moves a long one to the background and ends the turn.
        let prompt = "Test of a terminal UI; use no tools. Reply with the integers 1 to 1000, one per line, \
                      then the word DONE on a line of its own, and nothing else.";
        let (follow_up, last_word) = if send {
            ("then reply only with the word AGAIN\r", "AGAIN")
        } else {
            ("and then tell me about the other thing", "DONE")
        };
        let (mut sent_at, mut typed, mut last) = (None::<Instant>, 0, String::new());
        let mut typed_mid_turn = false;
        let mut finish_before_reply = None::<String>;
        let mut done_at = None::<Instant>;
        while t0.elapsed() < Duration::from_secs(120) {
            if sent_at.is_none() && session.agent_running() && t0.elapsed() > Duration::from_secs(6) {
                session.write(prompt.as_bytes());
                std::thread::sleep(Duration::from_millis(400));
                session.clear_suppression();
                session.write(b"\r");
                sent_at = Some(Instant::now());
                println!("[{:>6} ms] prompt sent", at(t0));
            }
            let (rows, st) = {
                let term = session.term();
                let term = term.lock().unwrap();
                (term.visible_rows(), term.screen_state(profile))
            };
            let replied = rows.iter().any(|r| r.trim_start().trim_start_matches('●').trim() == last_word);
            // A keystroke every 80 ms, from 2 s into the turn.
            if let Some(sent) = sent_at {
                let due = sent.elapsed().saturating_sub(Duration::from_secs(2)).as_millis() / 80;
                if typed < follow_up.len() && due as usize > typed {
                    session.write(&follow_up.as_bytes()[typed..typed + 1]);
                    typed += 1;
                    if typed == follow_up.len() {
                        typed_mid_turn = !replied;
                        println!("[{:>6} ms] follow-up typed, mid-turn: {typed_mid_turn}", at(t0));
                    }
                }
            }
            let now = format!(
                "{:?} finishes={} working_row={} idle_box={} draft={:?} replied={replied}",
                session.agent_status().lifecycle,
                session.finish_seq(),
                st.working,
                st.idle_box,
                st.draft
            );
            if now != last {
                println!("[{:>6} ms] {now}", at(t0));
                last = now;
            }
            if session.finish_seq() > 0 && !replied && finish_before_reply.is_none() {
                let tail = rows.iter().rev().take(10).rev().cloned().collect::<Vec<_>>().join("\n");
                println!("--- FINISH COUNTED BEFORE THE REPLY, screen:\n{tail}");
                finish_before_reply = Some(tail);
            }
            if replied && done_at.is_none() {
                done_at = Some(Instant::now());
            }
            if done_at.is_some_and(|d| d.elapsed() > Duration::from_secs(8)) {
                break;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        let rows = session.term().lock().unwrap().visible_rows();
        println!("--- screen at the end:\n{}", rows.join("\n"));
        assert!(sent_at.is_some(), "Claude never came up");
        assert!(typed_mid_turn, "the follow-up was not typed while the turn ran");
        assert!(done_at.is_some(), "Claude did not reply");
        assert!(finish_before_reply.is_none(), "a finish was counted mid-turn");
        assert_eq!(session.finish_seq(), 1, "the reply is one finish");
        let _ = std::fs::remove_dir_all(&data);
    }

    /// Type `s` a byte at a time (as real keystrokes arrive) and return the last
    /// command submitted.
    fn typed(s: &str) -> Option<String> {
        let mut t = TypedLine::default();
        let mut last = None;
        for b in s.bytes() {
            if let Some(cmd) = t.fold(&[b]) {
                last = Some(cmd);
            }
        }
        last
    }

    /// A gate plus the receiving end of its PTY channel.
    fn gate() -> (super::StartupGate, std::sync::mpsc::Receiver<Vec<u8>>) {
        let (tx, rx) = std::sync::mpsc::channel();
        (super::StartupGate::new(tx), rx)
    }

    fn sent(rx: &std::sync::mpsc::Receiver<Vec<u8>>) -> Option<String> {
        rx.try_recv().ok().map(|b| String::from_utf8_lossy(&b).into_owned())
    }

    // Both facts are required, and they arrive from unrelated threads in either order,
    // so whichever is last has to be the one that releases.
    #[test]
    fn startup_command_waits_for_the_prompt_and_the_real_size() {
        // Resize last.
        let (g, rx) = gate();
        g.queue("ssh mini");
        assert_eq!(sent(&rx), None, "nothing is ready yet");
        g.note_prompt();
        assert_eq!(sent(&rx), None, "being read, but still 80x24");
        g.note_resized();
        assert_eq!(sent(&rx).as_deref(), Some("ssh mini\r"));

        // Prompt last.
        let (g, rx) = gate();
        g.queue("ssh mini");
        g.note_resized();
        assert_eq!(sent(&rx), None, "sized, but nothing is reading yet");
        g.note_prompt();
        assert_eq!(sent(&rx).as_deref(), Some("ssh mini\r"));
    }

    // A pane already prompted and sized before a command is queued (a Reconnect into a
    // warm pane) must still send, and exactly once however many more events arrive.
    #[test]
    fn startup_command_is_sent_once_whenever_it_is_queued() {
        let (g, rx) = gate();
        g.note_prompt();
        g.note_resized();
        g.queue("ssh mini");
        assert_eq!(sent(&rx).as_deref(), Some("ssh mini\r"));
        g.note_prompt();
        g.note_resized();
        g.send();
        assert_eq!(sent(&rx), None, "must not repeat");
    }

    // The five prompt forms, transcribed from running both installed OpenSSH builds.
    #[test]
    fn recognises_every_ssh_credential_prompt() {
        use super::is_credential_prompt;
        assert!(is_credential_prompt("Enter passphrase for key '/c/Users/TRE/.ssh/id_ed25519': "));
        assert!(is_credential_prompt("Enter passphrase for \"C:\\Users\\TRE\\.ssh\\id_ed25519\": "));
        assert!(is_credential_prompt("Enter passphrase: "));
        assert!(is_credential_prompt("tre@10.0.0.16's password: "));
        assert!(is_credential_prompt("(tre@10.0.0.16) Password: "));
        // Prompts arrive mid-chunk, after other output.
        assert!(is_credential_prompt("Last login: Tue\r\ntre@10.0.0.16's password: "));
    }

    // A false match means typing a secret somewhere it does not belong, so the near
    // misses matter more than the hits.
    #[test]
    fn ordinary_output_is_not_a_credential_prompt() {
        use super::is_credential_prompt;
        assert!(!is_credential_prompt("PS C:\\Users\\TRE> "));
        assert!(!is_credential_prompt("tre ~ $ "));
        // The bare word, which is why the markers carry their punctuation.
        assert!(!is_credential_prompt("cat /etc/passwd"));
        assert!(!is_credential_prompt("export DB_PASSWORD=hunter2"));
        assert!(!is_credential_prompt("Password rotation is due"));
        assert!(!is_credential_prompt("error: bad password"));
        // Talking about a passphrase is not being asked for one.
        assert!(!is_credential_prompt("ssh-add: no passphrase supplied"));
        assert!(!is_credential_prompt(""));
    }

    #[test]
    fn a_secret_never_prints_itself() {
        let s = super::Secret::new("hunter2");
        let shown = format!("{s:?}");
        assert!(!shown.contains("hunter2"), "Debug must not leak the secret: {shown}");
        assert!(shown.contains("redacted"));
        // What gets typed is the secret plus Return.
        assert_eq!(s.line(), b"hunter2\r".to_vec());
        assert!(super::Secret::new("").is_empty(), "an empty secret arms nothing");
    }

    #[test]
    fn remembers_the_submitted_command() {
        assert_eq!(typed("ssh mini\r").as_deref(), Some("ssh mini"));
        // Surrounding whitespace is trimmed, and the last submission wins.
        assert_eq!(typed("  ssh mini  \r").as_deref(), Some("ssh mini"));
        assert_eq!(typed("ls\rssh mini\r").as_deref(), Some("ssh mini"));
        // Backspace edits before submitting.
        assert_eq!(typed("ssh minx\u{7f}i\r").as_deref(), Some("ssh mini"));
    }

    #[test]
    fn nothing_is_remembered_without_a_submission() {
        assert_eq!(typed("ssh mini"), None); // still being typed
        assert_eq!(typed(""), None);
        assert_eq!(typed("   \r"), None); // a bare Enter submits nothing
    }

    // The safety property. Tracking a plain typed line cannot survive history recall,
    // completion or cursor movement, so those must abandon the line rather than leave a
    // half-formed one that could be replayed on restore as if the user had run it.
    #[test]
    fn control_sequences_abandon_the_line() {
        // Up-arrow (history recall): the real command never passed through here.
        assert_eq!(typed("ssh mini\u{1b}[A\r"), None);
        // Tab completion.
        assert_eq!(typed("ssh mi\t\r"), None);
        // Ctrl+C on a half-typed line.
        assert_eq!(typed("ssh mini\u{3}\r"), None);
        // A line abandoned mid-way still lets the NEXT clean line be remembered.
        assert_eq!(typed("ssh mi\u{1b}[A\rssh mini\r").as_deref(), Some("ssh mini"));
    }

    fn rel(p: &str) -> bool {
        git_relevant_change(Path::new(p))
    }

    #[test]
    fn git_metadata_that_moves_the_status_is_relevant() {
        assert!(rel(".git/index")); // staging (git add)
        assert!(rel(".git/HEAD")); // branch switch
        assert!(rel(".git/refs/heads/main")); // commit / branch tip
        assert!(rel(".git/packed-refs"));
        assert!(rel(".git/MERGE_HEAD"));
    }

    #[test]
    fn git_churn_and_locks_are_ignored() {
        // Object store + reflog churn on commits/fetches/gc: status unaffected.
        assert!(!rel(".git/objects/ab/cdef0123"));
        assert!(!rel(".git/logs/HEAD"));
        // Transient lock files that flap on every git op (would self-fire otherwise).
        assert!(!rel(".git/index.lock"));
        assert!(!rel(".git/refs/heads/main.lock"));
    }

    #[test]
    fn working_tree_changes_are_relevant() {
        assert!(rel("src/main.rs"));
        // A working-tree *.lock is a real tracked file — must NOT be caught by the
        // `.git/`-scoped lock filter.
        assert!(rel("Cargo.lock"));
        assert!(rel("frontend/yarn.lock"));
    }

    #[test]
    fn gitignored_build_dirs_are_ignored() {
        assert!(!rel("target/debug/build/x"));
        assert!(!rel("node_modules/vite/dist/x.js"));
        assert!(!rel("frontend/.next/cache/x"));
    }

    #[test]
    fn a_duplicated_secret_types_the_same_line() {
        let s = super::Secret::new("hunter2");
        let d = s.duplicate();
        drop(s);
        assert_eq!(d.line(), b"hunter2\r".to_vec());
    }

    // `D;<code>` carries the exit status of the command that just ended; the older
    // bare letters still mean what they meant.
    #[test]
    fn osc133_reports_carry_the_exit_code() {
        use super::osc133;
        assert_eq!(osc133("D;255"), (Some(true), Some(255)));
        assert_eq!(osc133("D;0"), (Some(true), Some(0)));
        assert_eq!(osc133("D"), (Some(true), None));
        assert_eq!(osc133("A"), (Some(true), None));
        assert_eq!(osc133("C"), (Some(false), None));
        assert_eq!(osc133("B"), (Some(false), None));
        assert_eq!(osc133("D;"), (Some(true), None));
        assert_eq!(osc133("D;abc"), (Some(true), None));
        assert_eq!(osc133("Z;1"), (None, Some(1)));
        assert_eq!(osc133(""), (None, None));
    }

    // The dialog can say which secret a connection wants, and for what, from the prompt.
    #[test]
    fn describes_what_a_credential_prompt_asks_for() {
        use super::describe_credential_prompt as d;
        use crate::persist::CredentialKind::*;
        assert_eq!(
            d("Enter passphrase for key '/c/Users/TRE/.ssh/id_ed25519': "),
            Some((Passphrase, "id_ed25519".into()))
        );
        assert_eq!(
            d("Enter passphrase for key \"C:\\Users\\TRE\\.ssh\\work_key\": "),
            Some((Passphrase, "work_key".into()))
        );
        assert_eq!(d("Enter passphrase: "), Some((Passphrase, String::new())));
        assert_eq!(d("Last login: Tue\r\ntre@10.0.0.16's password: "), Some((Password, "tre@10.0.0.16".into())));
        assert_eq!(d("(tre@10.0.0.16) Password: "), Some((Password, "tre@10.0.0.16".into())));
        assert_eq!(d("tre ~ $ "), None);
    }

    #[test]
    fn a_denial_is_recognised_but_talk_of_permissions_is_not() {
        use super::permission_denied;
        assert!(permission_denied("tre@10.0.0.16: Permission denied (publickey,password)."));
        assert!(!permission_denied("chmod: changing permissions of 'x': Operation not permitted"));
        assert!(!permission_denied(""));
    }

    // Arbiter's own emitters leave the host empty, so that alone says local; a named
    // host is remote unless it is this machine. The flag is only a last resort because
    // at ssh exit the local prompt reports while the flag is still on.
    #[test]
    fn osc7_reports_are_told_apart_by_their_host() {
        use super::{osc7_origin, Osc7Origin::*};
        assert_eq!(osc7_origin("", Some("mac"), true), Local);
        assert_eq!(osc7_origin("", Some("mac"), false), Local);
        assert_eq!(osc7_origin("localhost", Some("mac"), true), Local);
        assert_eq!(osc7_origin("mini", Some("mac"), false), Remote);
        assert_eq!(osc7_origin("mini", Some("mac"), true), Remote);
        assert_eq!(osc7_origin("Mac.local", Some("mac"), true), Local);
        assert_eq!(osc7_origin("mac", Some("Mac.fritz.box"), true), Local);
        assert_eq!(osc7_origin("mini", None, true), Remote);
        assert_eq!(osc7_origin("mini", None, false), Local);
    }

    #[test]
    fn osc7_parsing_keeps_the_host_and_decodes_the_path() {
        use super::parse_osc7;
        let r = parse_osc7("7;file://mini/home/tre/my%20dir").unwrap();
        assert_eq!(r.host, "mini");
        assert_eq!(r.path, "/home/tre/my dir");
        let r = parse_osc7("7;file:///Users/tor").unwrap();
        assert_eq!(r.host, "");
        assert_eq!(r.path, "/Users/tor");
        let r = parse_osc7("7;file:///C:/Users/TRE").unwrap();
        assert_eq!(r.host, "");
        assert_eq!(r.path, "/C:/Users/TRE");
        assert!(parse_osc7("7;http://x/y").is_none());
        assert!(parse_osc7("133;A").is_none());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn a_local_windows_path_gets_its_drive_form() {
        assert_eq!(super::local_path("/C:/Users/TRE"), "C:\\Users\\TRE");
    }

    // Quotes make the path literal; a leading `~` stays outside them so the far shell
    // expands it, which is what a `~`-relative inferred path needs.
    #[test]
    fn cd_cmd_quotes_for_the_remote_shell() {
        use super::cd_cmd;
        assert_eq!(cd_cmd("/home/tre/src"), "cd '/home/tre/src'");
        assert_eq!(cd_cmd("/home/tre/my dir"), "cd '/home/tre/my dir'");
        assert_eq!(cd_cmd("/it's"), "cd '/it'\\''s'");
        assert_eq!(cd_cmd("/h\u{e9}"), "cd '/h\u{e9}'");
        assert_eq!(cd_cmd("~"), "cd ~");
        assert_eq!(cd_cmd("~/Source/dev-webapp"), "cd ~/'Source/dev-webapp'");
    }

    fn followup(dir: &str, claude: bool) -> super::Followup {
        let resume = claude.then_some(crate::agent::AgentKind::Claude);
        super::Followup { dir: dir.into(), resume, session: None, cd_in_command: false }
    }

    #[test]
    fn followup_resumes_the_known_conversation() {
        let mut f = followup("~/src", true);
        f.session = Some("abc-123".into());
        f.cd_in_command = true;
        assert_eq!(
            line(super::followup_line(f, None)),
            ("(claude --resume abc-123 || claude -c || claude)\r".into(), None)
        );
    }

    #[test]
    fn fresh_session_ids_are_uuids_claude_accepts() {
        let id = super::new_session_id();
        assert_eq!(id.len(), 36);
        assert!(crate::agent::plausible_session_id(&id));
        let parts: Vec<&str> = id.split('-').collect();
        assert_eq!(parts.iter().map(|p| p.len()).collect::<Vec<_>>(), [8, 4, 4, 4, 12]);
        assert!(parts[2].starts_with('4'), "version 4: {id}");
        assert!(matches!(parts[3].as_bytes()[0], b'8' | b'9' | b'a' | b'b'), "variant: {id}");
        assert_ne!(id, super::new_session_id());
    }

    fn line(out: Option<(Vec<u8>, Option<String>)>) -> (String, Option<String>) {
        let (bytes, dir) = out.expect("something to type");
        (String::from_utf8(bytes).unwrap(), dir)
    }

    // The typed fallback (mosh, plink, an ssh line that cannot be rewritten): one line
    // does it all, the cd guards Claude, and Claude continues or starts afresh.
    #[test]
    fn followup_changes_directory_and_relaunches_claude_in_one_line() {
        assert_eq!(
            line(super::followup_line(followup("/home/tre/src", true), None)),
            ("cd '/home/tre/src' && (claude -c || claude)\r".into(), Some("/home/tre/src".into()))
        );
        assert_eq!(
            line(super::followup_line(followup("~/Source/dev-webapp", false), None)),
            ("cd ~/'Source/dev-webapp'\r".into(), Some("~/Source/dev-webapp".into()))
        );
    }

    // Already there, by the far shell's report, by the connection's own `cd`, or because
    // the directory is home: only Claude is left to type, or nothing at all.
    #[test]
    fn followup_skips_the_cd_when_already_there() {
        assert_eq!(
            line(super::followup_line(followup("/home/tre", true), Some("/home/tre"))),
            ("(claude -c || claude)\r".into(), None)
        );
        assert!(super::followup_line(followup("/home/tre", false), Some("/home/tre")).is_none());
        let mut chained = followup("~/Source/x", true);
        chained.cd_in_command = true;
        assert_eq!(
            line(super::followup_line(chained, None)),
            ("(claude -c || claude)\r".into(), None)
        );
        assert!(super::followup_line(followup("~", false), None).is_none());
        assert_eq!(
            line(super::followup_line(followup("~", true), None)),
            ("(claude -c || claude)\r".into(), None)
        );
    }

    #[test]
    fn recognises_a_prompt_row() {
        use super::looks_like_prompt;
        assert!(looks_like_prompt("tre ~ $ "));
        assert!(looks_like_prompt("tre@ubuntu:~$"));
        assert!(looks_like_prompt("root@box:~# "));
        assert!(looks_like_prompt("tre@mini ~ %"));
        assert!(looks_like_prompt("PS C:\\Users\\tre> "));
        assert!(looks_like_prompt("~/src on main \u{276f} "));
        assert!(!looks_like_prompt("Enter passphrase for key '/c/Users/TRE/.ssh/id_ed25519': "));
        assert!(!looks_like_prompt("tre@10.0.0.16's password: "));
        assert!(!looks_like_prompt("Are you sure you want to continue connecting (yes/no/[fingerprint])? "));
        assert!(!looks_like_prompt("Last login: Sat Sep 12 17:40:39 2026 from 10.0.0.8"));
        assert!(!looks_like_prompt(""));
    }

    // The command is whatever follows the last prompt ending on the row, whatever the
    // prompt looks like.
    #[test]
    fn finds_the_command_after_the_prompt() {
        use super::command_on_row;
        assert_eq!(command_on_row("tre ~ $ cd Source"), Some(('$', "cd Source")));
        assert_eq!(command_on_row("tre ~/Source/dev-webapp [main] $ ls -la"), Some(('$', "ls -la")));
        assert_eq!(command_on_row("tre@ubuntu:~$ cd x"), Some(('$', "cd x")));
        assert_eq!(command_on_row("PS C:\\Users\\tre> cd x"), Some(('>', "cd x")));
        assert_eq!(command_on_row("> hello claude"), Some(('>', "hello claude")), "Claude's own box");
        assert_eq!(command_on_row("cd Source"), None, "no prompt on the row");
        assert_eq!(command_on_row("tre ~ $ echo $ x"), Some(('$', "x")), "the last ending wins");
    }

    // Typed cds move the inferred directory; anything the text cannot resolve makes it
    // unknown rather than wrong.
    #[test]
    fn follows_typed_cd_commands() {
        use super::remote_cd;
        let cd = |row: &str, base: &str| remote_cd(row, base);
        assert_eq!(cd("tre ~ $ cd Source", "~"), Some(Some("~/Source".into())));
        assert_eq!(cd("tre ~/Source $ cd dev-webapp", "~/Source"), Some(Some("~/Source/dev-webapp".into())));
        assert_eq!(cd("tre ~/Source/dev-webapp $ cd ..", "~/Source/dev-webapp"), Some(Some("~/Source".into())));
        assert_eq!(cd("tre ~/Source $ cd", "~/Source"), Some(Some("~".into())));
        assert_eq!(cd("tre ~/Source $ cd ~", "~/Source"), Some(Some("~".into())));
        assert_eq!(cd("tre ~ $ cd ~/src/x", "~"), Some(Some("~/src/x".into())));
        assert_eq!(cd("tre ~ $ cd /var/log", "~"), Some(Some("/var/log".into())));
        assert_eq!(cd("tre ~ $ cd 'My Docs'", "~"), Some(Some("~/My Docs".into())));
        assert_eq!(cd("tre ~ $ cd \"a b\"", "~"), Some(Some("~/a b".into())));
        assert_eq!(cd("tre ~ $ cd ./x/./y", "~"), Some(Some("~/x/y".into())));
        assert_eq!(cd("tre ~ $ cd src && claude", "~"), Some(Some("~/src".into())));
        assert_eq!(cd("tre ~ $ cd src; ls", "~"), Some(Some("~/src".into())));
        // Unknowable targets.
        assert_eq!(cd("tre ~ $ cd -", "~/src"), Some(None));
        assert_eq!(cd("tre ~ $ cd $HOME/x", "~"), Some(None));
        assert_eq!(cd("tre ~ $ cd ~tre/x", "~"), Some(None));
        assert_eq!(cd("tre ~ $ cd ..", "~"), Some(None), "above home is unknowable");
        assert_eq!(cd("tre ~ $ cd a\\ b", "~"), Some(None));
        // Not a cd at all.
        assert_eq!(cd("tre ~ $ cdx", "~"), None);
        assert_eq!(cd("tre ~ $ ls", "~"), None);
        assert_eq!(cd("tre ~ $ echo cd foo", "~"), None);
        assert_eq!(cd("> cd foo", "~"), Some(Some("~/foo".into())), "gated by the caller, not here");
        // Absolute bases climb normally.
        assert_eq!(cd("root@box:/var/log# cd ../..", "/var/log"), Some(Some("/".into())));
        assert_eq!(cd("root@box:/# cd ..", "/"), Some(Some("/".into())));
    }

    #[test]
    fn recognises_failed_cds_and_unreachable_hosts() {
        use super::{cd_failed, connect_failed};
        assert!(cd_failed("cd: no such file or directory: Do"));
        assert!(cd_failed("bash: cd: Do: No such file or directory"));
        assert!(cd_failed("bash: cd: /root: Permission denied"));
        assert!(cd_failed("cd: not a directory: file.txt"));
        assert!(!cd_failed("ls: cannot access 'x': No such file or directory"));
        assert!(!cd_failed("tre ~/Downloads $ "));

        assert!(connect_failed("ssh: connect to host 10.0.0.16 port 22: Connection refused"));
        assert!(connect_failed("ssh: connect to host 10.0.0.16 port 22: Connection timed out"));
        assert!(connect_failed("ssh: Could not resolve hostname mini: Name or service not known"));
        assert!(connect_failed("kex_exchange_identification: read: Connection reset by peer"));
        assert!(connect_failed("Connection closed by 10.0.0.16 port 22"));
        // A session that WAS up and then went: these must still earn a retry.
        assert!(!connect_failed("Connection to 10.0.0.16 closed by remote host."));
        assert!(!connect_failed("client_loop: send disconnect: Connection reset by peer"));
        assert!(!connect_failed("Connection to 10.0.0.16 closed."));
    }

    // The deadline scheduler runs jobs in deadline order, not arrival order, and a hold
    // clears itself once it lapses (the job the scheduler runs for it).
    #[test]
    fn deadlines_run_in_order_and_a_lapsed_hold_clears() {
        use std::sync::{Arc, Mutex};
        use std::time::{Duration, Instant};
        let order = Arc::new(Mutex::new(Vec::new()));
        let now = Instant::now();
        for (delay, tag) in [(60u64, 'c'), (20, 'a'), (40, 'b')] {
            let order = order.clone();
            super::schedule(now + Duration::from_millis(delay), move || order.lock().unwrap().push(tag));
        }
        let hold = super::WakeHold::default();
        hold.extend();
        assert!(hold.slot.lock().unwrap().is_some());
        std::thread::sleep(Duration::from_millis(150));
        assert_eq!(*order.lock().unwrap(), vec!['a', 'b', 'c']);
        assert!(hold.slot.lock().unwrap().is_none(), "the lapsed hold is cleared by its job");
        assert!(hold.settled());
    }

    // A chunk arms a held redraw, and a burst of chunks cannot push its deadline past
    // the cap.
    #[test]
    fn a_held_redraw_is_capped_across_a_burst() {
        let hold = super::WakeHold::default();
        hold.extend();
        let started = hold.slot.lock().unwrap().as_ref().unwrap().started;
        for _ in 0..50 {
            hold.extend();
        }
        let until = hold.slot.lock().unwrap().as_ref().unwrap().until;
        assert!(until <= started + super::OUTPUT_HOLD_MAX);
        assert!(until >= started + super::OUTPUT_SETTLE);
    }

    // A frozen hold keeps the frame however old it is. After the thaw the age counts from
    // the thaw, so a frame mid-burst is still not due, however old it really is.
    #[test]
    fn a_frozen_hold_keeps_the_frame_until_it_thaws() {
        use std::time::Duration;
        let hold = super::WakeHold::default();
        hold.freeze(Duration::from_millis(40));
        assert!(!hold.frame_due(Duration::from_secs(1)));
        std::thread::sleep(Duration::from_millis(60));
        assert!(hold.frame_due(Duration::from_secs(1)));

        hold.freeze(Duration::from_millis(1));
        std::thread::sleep(Duration::from_millis(5));
        hold.extend();
        assert!(!hold.frame_due(Duration::from_secs(1)));
    }

    // Mid-burst the previous frame is kept, but only until it is as old as the cap:
    // continuous output re-arms the hold on every chunk, so it never settles on its own.
    #[test]
    fn a_frame_mid_burst_is_rebuilt_once_it_is_as_old_as_the_cap() {
        use std::time::Duration;
        let quiet = super::WakeHold::default();
        assert!(quiet.frame_due(Duration::ZERO));

        let hold = super::WakeHold::default();
        hold.extend();
        assert!(!hold.settled());
        assert!(!hold.frame_due(super::OUTPUT_HOLD_MAX - Duration::from_millis(1)));
        assert!(hold.frame_due(super::OUTPUT_HOLD_MAX));
    }

    /// A pane's connection and agent halves, as `Session::spawn` wires them.
    fn pair() -> (crate::conn::ConnHandle, std::sync::Arc<crate::agent_state::AgentHandle>) {
        use std::sync::atomic::AtomicBool;
        use std::sync::{Arc, Mutex};
        let agent = crate::agent_state::AgentHandle::new(1, Arc::new(Mutex::new(None)), Arc::new(AtomicBool::new(false)));
        (crate::conn::ConnHandle::new(None), agent)
    }

    const CLAUDE: Option<crate::agent::AgentKind> = Some(crate::agent::AgentKind::Claude);

    // Each typed launch is recognised by its own agent, and anything else by none.
    #[test]
    fn a_typed_launch_is_classified_by_the_agent_it_names() {
        use crate::agent::{AgentKind, TypedLaunch};
        assert_eq!(super::classify_launch("claude --resume abc-1"), Some((AgentKind::Claude, TypedLaunch::Named("abc-1".into()))));
        assert_eq!(super::classify_launch("copilot"), Some((AgentKind::Copilot, TypedLaunch::Bare)));
        assert_eq!(super::classify_launch("codex resume --last"), Some((AgentKind::Codex, TypedLaunch::Other)));
        assert_eq!(super::classify_launch("ls -la"), None);
        assert_eq!(super::classify_launch(""), None);
    }

    // Chrome on screen latches the pane as running an agent; chrome gone clears it. This
    // is what makes a remote pane light up and, when the agent exits on the far host, go
    // dark again on the very next chunk (the returning remote prompt).
    #[test]
    fn chrome_latches_claude_on_and_off() {
        let (conn, agent) = pair();
        assert!(!agent.on_screen());
        super::note_screen(&conn, &agent, CLAUDE);
        assert!(agent.on_screen());
        assert_eq!(agent.kind(), CLAUDE);
        super::note_screen(&conn, &agent, None);
        assert!(!agent.on_screen());
        assert_eq!(agent.kind(), None, "a far agent that exited leaves no kind behind");
    }

    // The mid-turn case. While Claude works it swaps its hint line for the interrupt
    // hint, so the chrome scan comes back empty even though Claude is very much there.
    // Clearing on that would drop the pane's Claude state (and its dot) mid-answer.
    #[test]
    fn chrome_gone_during_a_live_turn_does_not_clear() {
        let (conn, agent) = pair();
        super::note_screen(&conn, &agent, CLAUDE);
        // A prompt is submitted, then two differing spinner frames an animation gap
        // apart = a turn is under way.
        agent.clear_suppression();
        agent.note_activity(0b1000);
        std::thread::sleep(std::time::Duration::from_millis(40));
        agent.note_activity(0b0100);
        assert_eq!(agent.snapshot().lifecycle, crate::agent_state::Lifecycle::Working);

        super::note_screen(&conn, &agent, None);
        assert!(agent.on_screen(), "a working turn must keep the pane marked as Claude");
    }

    // Leaving the ssh session drops both, so the far host's Claude can't linger on a
    // pane that is back at a local prompt.
    #[test]
    fn clearing_remote_also_drops_the_chrome_latch() {
        let (conn, agent) = pair();
        super::connection_edge(&conn, &agent, true);
        super::note_screen(&conn, &agent, CLAUDE);
        assert!(conn.is_remote() && agent.on_screen());
        super::connection_edge(&conn, &agent, false);
        assert!(!conn.is_remote());
        assert!(!agent.on_screen());
    }

    // Leaving a session with `exit` makes the pane local again: no Reconnect, nothing to
    // replay on the next launch, and the next `ssh` typed defines a new connection.
    #[test]
    fn leaving_a_session_forgets_the_connection() {
        let (conn, agent) = pair();
        conn.note_command("ssh mini".into());
        super::connection_edge(&conn, &agent, true);
        conn.note_credential_prompt(None);
        conn.note_remote_cwd("/home/tre/src".into());
        super::note_screen(&conn, &agent, CLAUDE);
        super::connection_edge(&conn, &agent, false);
        super::forget_connection(&conn, &agent);
        assert!(conn.startup_cmd().is_none());
        assert!(!conn.was_remote());
        assert_eq!(conn.prompts_for_credential(), None);
        assert!(conn.remote_cwd().is_none());
        assert_eq!(agent.remote_agent(), None);
        // The next connection latches afresh.
        conn.note_command("ssh other".into());
        super::connection_edge(&conn, &agent, true);
        assert_eq!(conn.startup_cmd().as_deref(), Some("ssh other"));
        assert!(conn.was_remote());
    }

    // Claude still on screen when the connection ends is what the next connection
    // resumes; a Claude that had already exited is not.
    #[test]
    fn a_far_claude_alive_at_the_drop_is_resumed_next_time() {
        let (conn, agent) = pair();
        super::connection_edge(&conn, &agent, true);
        super::note_screen(&conn, &agent, CLAUDE);
        assert_eq!(agent.remote_agent(), CLAUDE);
        super::connection_edge(&conn, &agent, false);
        assert_eq!(agent.remote_agent(), CLAUDE, "pending for the next connection");
        assert_eq!(agent.take_remote_pending(), CLAUDE);
        assert_eq!(agent.take_remote_pending(), None, "taken once");

        let (conn, agent) = pair();
        super::connection_edge(&conn, &agent, true);
        super::note_screen(&conn, &agent, CLAUDE);
        super::note_screen(&conn, &agent, None); // Claude exited at the remote prompt
        super::connection_edge(&conn, &agent, false);
        assert_eq!(agent.remote_agent(), None);

        // A stale pending flag does not survive a new connection being detected.
        let (conn, agent) = pair();
        agent.seed_remote_agent(CLAUDE);
        super::connection_edge(&conn, &agent, true);
        assert_eq!(agent.take_remote_pending(), None);
    }

    // The keyboard is a second witness: `claude` typed at the far prompt counts as
    // running until another command is typed at a shell prompt, or its chrome leaves.
    #[test]
    fn claude_typed_at_the_far_prompt_counts_as_running() {
        let (conn, agent) = pair();
        super::connection_edge(&conn, &agent, true);
        agent.set_remote_typed(CLAUDE);
        assert_eq!(agent.remote_agent(), CLAUDE);
        super::connection_edge(&conn, &agent, false);
        assert_eq!(agent.take_remote_pending(), CLAUDE, "resumed on the next connection");

        let (conn, agent) = pair();
        super::connection_edge(&conn, &agent, true);
        agent.set_remote_typed(CLAUDE);
        agent.set_remote_typed(None); // `ls` at the shell prompt: Claude has exited
        super::connection_edge(&conn, &agent, false);
        assert_eq!(agent.remote_agent(), None);

        let (conn, agent) = pair();
        super::connection_edge(&conn, &agent, true);
        agent.set_remote_typed(CLAUDE);
        super::note_screen(&conn, &agent, CLAUDE);
        super::note_screen(&conn, &agent, None); // chrome gone with no turn in flight
        assert_eq!(agent.remote_agent(), None, "the screen outranks what was typed");
    }

    // The far agent comes back as its own adapter says, whichever it was.
    #[test]
    fn followup_brings_back_the_agent_that_was_running() {
        let mut f = followup("~/src", false);
        f.resume = Some(crate::agent::AgentKind::Codex);
        f.cd_in_command = true;
        assert_eq!(line(super::followup_line(f, None)), ("(codex resume --last || codex)\r".into(), None));
    }
}
