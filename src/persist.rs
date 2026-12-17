//! Autosave/restore of the workspace layout — which terminals exist, their names,
//! shell, cwd, and the split tree — so a relaunch reopens where you left off (the
//! web's autosave parity). The live PTY processes can't be restored, so each saved
//! terminal is *respawned* in its saved cwd/shell (same as the web on restart).
//!
//! The bin (`iced_shell`) owns the `State`↔`SavedState` conversion (it knows the
//! `pane_grid` layout + how to spawn a `Session`); this module is just the
//! serialisable shape + the on-disk read/write.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;

use serde::{Deserialize, Serialize};

/// Set by the background threads (the event watcher, the reader, the process scan) when
/// something the saved layout records has changed: an agent started or bound a
/// conversation, a connection learnt something. The UI persists on its next frame and
/// clears it, so those threads never need the window state.
pub static SAVE_DIRTY: AtomicBool = AtomicBool::new(false);

/// Which shell a saved terminal ran (mirrors the bin's `ShellKind`).
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq)]
pub enum SavedShell {
    PowerShell,
    GitBash,
}

/// Which secret an SSH connection asked for, read from ssh's own prompt the first time it
/// appeared, so the sign-in dialog can say which one it wants.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum CredentialKind {
    /// A key's passphrase (`Enter passphrase for key '...'`).
    Passphrase,
    /// An account password (`user@host's password:`, or keyboard-interactive `Password:`).
    Password,
}

/// A machine to wake over the network (Settings, Wake on LAN): what to call it, and its
/// MAC address as typed (any spelling `wol::parse_mac` accepts; validated on entry).
#[derive(Serialize, Deserialize, Clone, PartialEq, Eq, Debug)]
pub struct WolHost {
    pub name: String,
    pub mac: String,
}

/// The split tree of one workspace: interior `Split`s (mirroring `pane_grid::Node`)
/// and `Leaf` terminals.
#[derive(Serialize, Deserialize)]
pub enum SavedNode {
    Split {
        /// True = a vertical divider (left|right); false = horizontal (top/bottom).
        vertical: bool,
        ratio: f32,
        a: Box<SavedNode>,
        b: Box<SavedNode>,
    },
    Leaf {
        name: String,
        shell: SavedShell,
        cwd: Option<String>,
        /// Claude was running here → relaunch it on restore (`claude`, or
        /// `claude --resume <id>` if a session was bound). Defaulted so older
        /// save files (without these fields) still load.
        #[serde(default)]
        claude_running: bool,
        #[serde(default)]
        claude_session: Option<String>,
        /// Stable per-pane id keying this terminal's PRIVATE command-history file
        /// (`<data-dir>/history/<id>`), so each terminal keeps its own history across
        /// app exit + relaunch. Defaulted so older saves load (they get a fresh id on
        /// restore → an empty history, which is the intended "new terminal" behaviour).
        #[serde(default)]
        history_id: Option<String>,
        /// The command that put this terminal where it is, replayed on restore. Set
        /// when the pane is detected as remote, so a relaunch re-establishes the same
        /// ssh session instead of dropping you at a local prompt. Kept as the literal
        /// line the user typed, which is what makes it work for any host, jump-host
        /// chain or wrapper without Arbiter needing to model connections.
        #[serde(default)]
        startup_cmd: Option<String>,
        /// Whether that connection asks for a credential: `None` never observed, `Some(true)`
        /// it prompted, `Some(false)` it logged in without one. Decides whether the startup
        /// sign-in dialog has a row for it.
        #[serde(default)]
        prompts_for_credential: Option<bool>,
        /// Which secret it asked for, and for what (a key's file name, or `user@host`),
        /// read from ssh's prompt. Lets the sign-in dialog say what it wants.
        #[serde(default)]
        credential_kind: Option<CredentialKind>,
        #[serde(default)]
        credential_detail: Option<String>,
        /// The far host's working directory at save time, if its shell reported one (the
        /// opt-in snippet, `shell::REMOTE_OSC7_SNIPPET`). Only meaningful with `startup_cmd`.
        #[serde(default)]
        remote_cwd: Option<String>,
        /// Claude was running on the far host, so the replayed connection resumes it there.
        #[serde(default)]
        remote_claude: bool,
        /// That Claude's session id when Arbiter named or read it (see
        /// `AgentHandle::remote_session`), so the very conversation is resumed.
        #[serde(default)]
        remote_session: Option<String>,
        /// The agent running here and its conversation, for any agent. The four Claude
        /// fields above are still written for a Claude pane, so a downgrade to 1.6
        /// relaunches it; this one wins when both are present (see `saved_agent`). An
        /// agent this build does not know (a newer build's) loads as none, rather than
        /// failing the whole layout.
        #[serde(default, deserialize_with = "lenient_agent", skip_serializing_if = "Option::is_none")]
        agent: Option<SavedAgent>,
        /// Set for an activity log pane rather than a terminal. A field and not a variant
        /// of its own: an older build reads the leaf as a terminal and gets a shell there,
        /// where an unknown variant would fail its whole layout. `map` is what the
        /// unreleased first version wrote.
        #[serde(default, alias = "map", deserialize_with = "lenient_log", skip_serializing_if = "Option::is_none")]
        activity_log: Option<SavedLog>,
    },
}

/// An activity log pane: the terminal it follows and its link colour.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct SavedLog {
    /// The followed terminal's `history_id`.
    #[serde(default)]
    pub follows: Option<String>,
    #[serde(default)]
    pub color: u8,
}

fn lenient_log<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<SavedLog>, D::Error> {
    let value: Option<serde_json::Value> = Option::deserialize(d)?;
    Ok(value.and_then(|v| serde_json::from_value(v).ok()))
}

/// Which agent a saved pane was running, and which conversation to bring back.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct SavedAgent {
    pub kind: crate::agent::AgentKind,
    #[serde(default)]
    pub session: Option<String>,
    /// It ran on the far side of the pane's connection, so the replayed connection
    /// resumes it there, not a local shell.
    #[serde(default)]
    pub remote: bool,
}

fn lenient_agent<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<SavedAgent>, D::Error> {
    let value: Option<serde_json::Value> = Option::deserialize(d)?;
    Ok(value.and_then(|v| serde_json::from_value(v).ok()))
}

impl SavedNode {
    /// The agent a saved leaf brings back: its `agent` field, else what the legacy
    /// Claude fields of a 1.6 save say. `None` for a split.
    pub fn saved_agent(&self) -> Option<SavedAgent> {
        let SavedNode::Leaf { agent, claude_running, claude_session, remote_claude, remote_session, .. } = self else {
            return None;
        };
        if agent.is_some() {
            return agent.clone();
        }
        let claude = crate::agent::AgentKind::Claude;
        if *remote_claude {
            return Some(SavedAgent { kind: claude, session: remote_session.clone(), remote: true });
        }
        claude_running.then(|| SavedAgent { kind: claude, session: claude_session.clone(), remote: false })
    }
}

/// A window's saved size + (optional) position, in logical pixels.
#[derive(Serialize, Deserialize, Clone, Copy, Debug)]
pub struct SavedWindow {
    pub width: f32,
    pub height: f32,
    pub x: Option<f32>,
    pub y: Option<f32>,
}

#[derive(Serialize, Deserialize)]
pub struct SavedWorkspace {
    pub name: String,
    pub layout: SavedNode,
    /// The workspace's file explorer, once a folder has been picked for it.
    #[serde(default)]
    pub explorer: Option<SavedExplorer>,
    /// Files open in the editor, as absolute paths. Kept on the workspace rather
    /// than inside `explorer` so closing the explorer pane does not lose them.
    #[serde(default)]
    pub editor_tabs: Vec<String>,
    #[serde(default)]
    pub editor_active: Option<usize>,
    /// The focused terminal, as its position among `layout`'s leaves (a before b).
    /// Pane ids are renumbered on every launch, so the id itself would mean nothing.
    #[serde(default)]
    pub focus: Option<usize>,
}

/// Default width of the explorer pane, in logical pixels.
pub fn default_explorer_width() -> f32 {
    260.0
}

/// A workspace's file explorer. The editor's visibility is deliberately absent:
/// a restart comes back to the terminals, with the tabs still open behind them.
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct SavedExplorer {
    pub root: String,
    #[serde(default = "default_explorer_width")]
    pub width: f32,
    #[serde(default)]
    pub shown: bool,
    /// Absolute paths of the expanded folders.
    #[serde(default)]
    pub expanded: Vec<String>,
}

/// User-tweakable preferences (the Settings dialog). Kept small + serialised whole
/// so adding a field is back-compatible (missing fields fall back to `Default`).
#[derive(Serialize, Deserialize, Clone)]
pub struct Settings {
    /// Hide the whole titlebar usage section (web `devStore.hideUsageBar`).
    #[serde(default)]
    pub hide_usage_bar: bool,
    /// Hide the per-model Sonnet usage meter (web `devStore.hideSonnetUsage`,
    /// default on — Sonnet is rarely the binding limit).
    #[serde(default = "default_true")]
    pub hide_sonnet_usage: bool,
    /// Show Fable's weekly usage meter in the titlebar, left of the 5h bar. Off by
    /// default; only plans that cap Fable separately have the window at all.
    #[serde(default)]
    pub show_fable_usage: bool,
    /// Write the usage figures to `usage.json` for agents to read (`usage_share`). Off by
    /// default.
    #[serde(default)]
    pub share_usage_with_agents: bool,
    /// Overview popout lists only terminals running Claude (web
    /// `devStore.overviewClaudeOnly`). Off by default — show all terminals.
    #[serde(default)]
    pub overview_claude_only: bool,
    /// Keep the overview popout above other windows (it's a floating panel). On by
    /// default; toggle off to let it sit behind.
    #[serde(default = "default_true")]
    pub overview_topmost: bool,
    /// Show the Claude usage bars as a footer in the overview window. On by default.
    #[serde(default = "default_true")]
    pub overview_usage_footer: bool,
    /// Hide the Git Bash / shell-switch button in the terminal header (web
    /// `devStore.hideShellButton`).
    #[serde(default)]
    pub hide_shell_button: bool,
    /// Scrollback lines kept per terminal (web `devStore.scrollback`).
    #[serde(default = "default_scrollback")]
    pub scrollback: usize,
    /// Terminal font size in points. Applies to every terminal live (the renderer
    /// rebuilds + the PTY reflows). Bounded by `FONT_SIZE_MIN`/`MAX`.
    #[serde(default = "default_font_size")]
    pub font_size: u32,
    /// Show the terminal split/close buttons (+ their separator) in the titlebar.
    /// Off by default — the split/close shortcuts cover it.
    #[serde(default)]
    pub show_terminal_buttons: bool,
    /// Screenshot-attach folder override (web `filesStore.screenshotFolder`).
    /// `None` = the system default (macOS `~/Desktop`, else `~/Pictures/Screenshots`).
    #[serde(default)]
    pub screenshot_folder: Option<String>,
    /// Last folder used by "Attach files" (web `filesStore.lastDocsFolder`); sticky,
    /// not surfaced in the UI. `None` = the documents dir default.
    #[serde(default)]
    pub docs_folder: Option<String>,
    /// How bold/intense (SGR 1) text renders — mirrors Windows Terminal's
    /// `intenseTextStyle`. Default: a bold font face.
    #[serde(default)]
    pub intense_text_style: IntenseStyle,
    /// Background colour (hex `#rrggbb`) for the terminals, sidebars and overview.
    /// Presets in the UI: `#121212` (signature), `#000000`; or any custom hex.
    #[serde(default = "default_bg_hex")]
    pub background: String,
    /// Ask for confirmation before quitting the app (window close button / Cmd+Q /
    /// Alt+F4). On by default so a stray close can't silently drop every terminal.
    #[serde(default = "default_true")]
    pub confirm_on_quit: bool,
    /// Complete a `claude` typed at a far shell's prompt with `--session-id <uuid>`, so a
    /// restored SSH terminal resumes exactly that conversation (see
    /// `Session::on_remote_enter`). Off by default: it visibly edits what was typed, which
    /// is a surprise to anyone who did not ask for it.
    #[serde(default)]
    pub name_remote_claude_sessions: bool,
    /// Write the debug log (`debug::log_path`): what Arbiter read from each agent and
    /// why it decided what it did. For troubleshooting only.
    #[serde(default)]
    pub debug_log: bool,
    /// Machines the Wake-on-LAN menu can wake (Settings, Wake on LAN), in list order.
    #[serde(default)]
    pub wol_hosts: Vec<WolHost>,
    /// Show the Wake-on-LAN button in the titlebar, right of the overview button. Off by
    /// default: the menu is also on Ctrl+Shift+M, and most people have nothing to wake.
    #[serde(default)]
    pub show_wol_button: bool,
    /// Show notification cards (lower right corner of the main monitor). Off by default:
    /// the user turns them on when wanted. Off silences the sound too, since there is
    /// nothing to announce.
    #[serde(default)]
    pub notifications: bool,
    /// Play the chime with each notification card. On by default.
    #[serde(default = "default_true")]
    pub notification_sound: bool,
    /// Announce Claude stopping to ask for input (a permission or a question). On by
    /// default.
    #[serde(default = "default_true")]
    pub notify_attention: bool,
    /// Announce Claude finishing a turn. On by default.
    #[serde(default = "default_true")]
    pub notify_finished: bool,
    /// A split opens its new terminal in the directory of the terminal being split, as
    /// Windows Terminal and iTerm2 do. On by default. Off starts it where a new
    /// workspace's first terminal starts.
    #[serde(default = "default_true")]
    pub split_keeps_cwd: bool,
    /// Offer the file explorer: a folder button in the titlebar and Ctrl+Shift+F.
    /// Off by default, like the Wake-on-LAN button, so nothing appears for anyone
    /// who only wants terminals. Off hides an open explorer without forgetting it.
    #[serde(default)]
    pub show_file_explorer: bool,
    /// Show the agent banner (`agent_banner`) at the top of a terminal that runs an
    /// agent. Off by default: it takes rows from the terminal. The titlebar's robot
    /// button switches it too.
    #[serde(default)]
    pub show_agent_banner: bool,
    /// Show the banner only while the agent works, which is the default. It then lies
    /// over the terminal's first rows, so coming and going resizes nothing. Off, it
    /// stays between turns, held still, in rows of its own above the terminal.
    #[serde(default = "default_true")]
    pub banner_hide_idle: bool,
    /// Windows: the graphics backend to ask for (Settings, Display, Graphics). Read once
    /// at startup, so a change applies after a restart.
    #[serde(default)]
    pub graphics_backend: GraphicsBackend,
    /// Agents switched on or off in Settings, Agents, by `Agent::id`. One absent here has
    /// its default (see `agent_enabled`), so a new agent needs no migration.
    #[serde(default)]
    pub agents: BTreeMap<String, bool>,
    /// Web access (Settings, Web access; `web_share`). Kept in builds without the
    /// feature too, so the file reads the same either way.
    #[serde(default)]
    pub web_share: WebShareSettings,
}

/// What Settings, Web access holds. Which terminals are shared is never saved.
#[derive(Serialize, Deserialize, Clone, Default)]
pub struct WebShareSettings {
    /// Offer the share button in terminal headers. Off by default, and cannot be turned
    /// on while `password_hash` is empty.
    #[serde(default)]
    pub enabled: bool,
    /// The web access password as an Argon2id PHC string; empty until one is set.
    #[serde(default)]
    pub password_hash: String,
    /// The port to listen on; `None` is the default (`web_share::DEFAULT_PORT`).
    #[serde(default)]
    pub port: Option<u16>,
    /// The user's own certificate and key (PEM files). Both set, they are used in place
    /// of the certificate Arbiter generates.
    #[serde(default)]
    pub own_cert: Option<String>,
    #[serde(default)]
    pub own_key: Option<String>,
}

impl Settings {
    /// Whether Arbiter integrates with `kind`: as set in Settings, else on unless the agent
    /// is experimental.
    pub fn agent_enabled(&self, kind: crate::agent::AgentKind) -> bool {
        let agent = kind.agent();
        self.agents.get(agent.id()).copied().unwrap_or(!agent.experimental())
    }
}

/// Default background colour. `#0a0a0c` — near-black with a faint cool cast.
pub fn default_bg_hex() -> String {
    "#0a0a0c".to_string()
}

impl Settings {
    /// The background colour as RGB bytes, falling back to `#121212` if the stored hex
    /// is malformed (e.g. mid-edit in the custom field).
    pub fn bg_rgb(&self) -> (u8, u8, u8) {
        parse_hex(&self.background).unwrap_or((0x12, 0x12, 0x12))
    }
}

/// Parse a `#rrggbb` (or `rrggbb`) hex colour into RGB bytes. None if malformed.
pub fn parse_hex(s: &str) -> Option<(u8, u8, u8)> {
    let h = s.trim().trim_start_matches('#');
    if h.len() != 6 || !h.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some((
        u8::from_str_radix(&h[0..2], 16).ok()?,
        u8::from_str_radix(&h[2..4], 16).ok()?,
        u8::from_str_radix(&h[4..6], 16).ok()?,
    ))
}

/// How "intense" (SGR 1 / bold) terminal text is rendered. Mirrors Windows Terminal's
/// `intenseTextStyle`: `Bold` draws the bold font face, `Bright` brightens the colour at
/// regular weight (the classic xterm behaviour), `All` does both, `None` ignores it.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum IntenseStyle {
    None,
    #[default]
    Bold,
    Bright,
    All,
}

impl IntenseStyle {
    /// All variants, in menu order (for the Settings picker).
    pub const ALL: [IntenseStyle; 4] =
        [IntenseStyle::None, IntenseStyle::Bold, IntenseStyle::Bright, IntenseStyle::All];

    /// Compact code passed to the renderer's atomic (see `term::set_intense_style`):
    /// 0 = None, 1 = Bold, 2 = Bright, 3 = All.
    pub fn as_u8(self) -> u8 {
        match self {
            IntenseStyle::None => 0,
            IntenseStyle::Bold => 1,
            IntenseStyle::Bright => 2,
            IntenseStyle::All => 3,
        }
    }
}

impl std::fmt::Display for IntenseStyle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            IntenseStyle::None => "None",
            IntenseStyle::Bold => "Bold",
            IntenseStyle::Bright => "Bright",
            IntenseStyle::All => "Bold + Bright",
        })
    }
}

/// Windows: which wgpu backend to ask for. `Auto` is `gpu::windows_backend`'s own order
/// (DX12, then Vulkan); a forced one with no hardware adapter falls back to that order.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug, Default)]
#[serde(rename_all = "lowercase")]
pub enum GraphicsBackend {
    #[default]
    Auto,
    Dx12,
    Vulkan,
}

impl GraphicsBackend {
    /// All variants, in menu order (for the Settings picker).
    pub const ALL: [GraphicsBackend; 3] =
        [GraphicsBackend::Auto, GraphicsBackend::Dx12, GraphicsBackend::Vulkan];
}

impl std::fmt::Display for GraphicsBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            GraphicsBackend::Auto => "Automatic",
            GraphicsBackend::Dx12 => "DirectX 12",
            GraphicsBackend::Vulkan => "Vulkan",
        })
    }
}

fn default_true() -> bool {
    true
}

fn default_scrollback() -> usize {
    5000
}

/// Bounds for the scrollback setting (web `SCROLLBACK_MIN`/`MAX`).
pub const SCROLLBACK_MIN: usize = 100;
pub const SCROLLBACK_MAX: usize = 100_000;

fn default_font_size() -> u32 {
    12
}

/// Bounds for the terminal font size setting (points).
pub const FONT_SIZE_MIN: u32 = 8;
pub const FONT_SIZE_MAX: u32 = 32;

impl Default for Settings {
    fn default() -> Self {
        Self {
            hide_usage_bar: false,
            hide_sonnet_usage: true,
            show_fable_usage: false,
            share_usage_with_agents: false,
            overview_claude_only: false,
            overview_topmost: true,
            overview_usage_footer: true,
            hide_shell_button: false,
            scrollback: default_scrollback(),
            font_size: default_font_size(),
            show_terminal_buttons: false,
            screenshot_folder: None,
            docs_folder: None,
            intense_text_style: IntenseStyle::Bold,
            background: default_bg_hex(),
            confirm_on_quit: true,
            name_remote_claude_sessions: false,
            debug_log: false,
            wol_hosts: Vec::new(),
            show_wol_button: false,
            notifications: false,
            notification_sound: true,
            notify_attention: true,
            notify_finished: true,
            split_keeps_cwd: true,
            show_file_explorer: false,
            show_agent_banner: false,
            banner_hide_idle: true,
            graphics_backend: GraphicsBackend::Auto,
            agents: BTreeMap::new(),
            web_share: WebShareSettings::default(),
        }
    }
}

#[derive(Serialize, Deserialize)]
pub struct SavedState {
    pub active: usize,
    pub workspaces: Vec<SavedWorkspace>,
    /// Main window geometry; defaulted so older save files still load.
    #[serde(default)]
    pub main_window: Option<SavedWindow>,
    /// Overview popout geometry; defaulted likewise.
    #[serde(default)]
    pub overview_window: Option<SavedWindow>,
    /// Whether the overview popout was open at save time → reopen it on startup.
    #[serde(default)]
    pub overview_visible: bool,
    /// Chosen claude.ai org uuid for the usage bars (so the picker isn't re-shown).
    #[serde(default)]
    pub usage_org: Option<String>,
    /// User preferences (Settings dialog); defaulted so older saves load.
    #[serde(default)]
    pub settings: Settings,
}

fn path() -> Option<PathBuf> {
    Some(crate::shell::app_data_dir()?.join("session.json"))
}

/// Load the saved layout, or `None` if absent/unreadable/corrupt (→ fresh start).
pub fn load() -> Option<SavedState> {
    let bytes = std::fs::read(path()?).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// Persist the layout (best-effort; never panics — autosave must not break the UI).
pub fn save(state: &SavedState) {
    let Some(p) = path() else { return };
    if let Some(dir) = p.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if let Ok(json) = serde_json::to_vec_pretty(state) {
        write_replacing(&p, &json);
    }
}

/// Write `bytes` to a sibling file and rename it over `path`, so a crash mid-save leaves
/// the previous file whole: a truncated one loads as nothing, and the next save would then
/// write a fresh layout over everything. Falls back to writing in place if the rename is
/// refused (something holding the old file open).
pub(crate) fn write_replacing(path: &std::path::Path, bytes: &[u8]) {
    let mut tmp = path.as_os_str().to_owned();
    tmp.push(".tmp");
    let tmp = PathBuf::from(tmp);
    if std::fs::write(&tmp, bytes).is_ok() && std::fs::rename(&tmp, path).is_ok() {
        return;
    }
    let _ = std::fs::remove_file(&tmp);
    let _ = std::fs::write(path, bytes);
}

/// Delete the saved layout on disk (Settings → "Clear saved data"). Best-effort;
/// the live workspaces aren't touched — only what's remembered between launches.
pub fn clear() {
    if let Some(p) = path() {
        let _ = std::fs::remove_file(p);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrips_through_json() {
        let state = SavedState {
            active: 1,
            main_window: Some(SavedWindow { width: 1200.0, height: 800.0, x: Some(10.0), y: Some(20.0) }),
            overview_window: None,
            overview_visible: true,
            usage_org: None,
            settings: Settings::default(),
            workspaces: vec![
                SavedWorkspace {
                    name: "Workspace 1".into(),
                    layout: SavedNode::Split {
                        vertical: true,
                        ratio: 0.4,
                        a: Box::new(SavedNode::Leaf {
                            name: "Terminal 1".into(),
                            shell: SavedShell::PowerShell,
                            cwd: Some("/tmp".into()),
                            claude_running: true,
                            claude_session: Some("sess-abc-123".into()),
                            history_id: Some("hist-abc-1".into()),
                            startup_cmd: None,
                            prompts_for_credential: None,
                            credential_kind: None,
                            credential_detail: None,
                            remote_cwd: None,
                            remote_claude: false,
                            remote_session: None,
                            agent: None,
                            activity_log: None,
                        }),
                        b: Box::new(SavedNode::Leaf {
                            name: "Terminal 2".into(),
                            shell: SavedShell::GitBash,
                            cwd: None,
                            claude_running: false,
                            claude_session: None,
                            history_id: None,
                            startup_cmd: Some("ssh mini".into()),
                            prompts_for_credential: Some(true),
                            credential_kind: Some(CredentialKind::Passphrase),
                            credential_detail: Some("id_ed25519".into()),
                            remote_cwd: Some("/home/tre/src".into()),
                            remote_claude: true,
                            remote_session: Some("abc-123".into()),
                            agent: None,
                            activity_log: None,
                        }),
                    },
                    explorer: Some(SavedExplorer {
                        root: "/tmp/project".into(),
                        width: 300.0,
                        shown: true,
                        expanded: vec!["/tmp/project/src".into()],
                    }),
                    editor_tabs: vec!["/tmp/project/src/main.rs".into()],
                    editor_active: Some(0),
                    focus: Some(1),
                },
                SavedWorkspace {
                    name: "Workspace 2".into(),
                    explorer: None,
                    editor_tabs: Vec::new(),
                    editor_active: None,
                    focus: None,
                    layout: SavedNode::Leaf {
                        name: "Terminal 1".into(),
                        shell: SavedShell::PowerShell,
                        cwd: None,
                        claude_running: false,
                        claude_session: None,
                        history_id: None,
                        startup_cmd: None,
                        prompts_for_credential: None,
                        credential_kind: None,
                        credential_detail: None,
                        remote_cwd: None,
                        remote_claude: false,
                        remote_session: None,
                        agent: None,
                        activity_log: None,
                    },
                },
            ],
        };
        let json = serde_json::to_string_pretty(&state).unwrap();
        println!("{json}");
        let back: SavedState = serde_json::from_str(&json).unwrap();
        assert_eq!(back.active, 1);
        assert_eq!(back.workspaces.len(), 2);
        assert_eq!(back.main_window.unwrap().width, 1200.0);
        let explorer = back.workspaces[0].explorer.as_ref().expect("explorer round-trips");
        assert_eq!(explorer.root, "/tmp/project");
        assert_eq!(explorer.width, 300.0);
        assert!(explorer.shown);
        assert_eq!(explorer.expanded, vec!["/tmp/project/src".to_string()]);
        assert_eq!(back.workspaces[0].editor_tabs, vec!["/tmp/project/src/main.rs".to_string()]);
        assert_eq!(back.workspaces[0].editor_active, Some(0));
        assert_eq!(back.workspaces[0].focus, Some(1));
        assert!(back.workspaces[1].explorer.is_none());
        match &back.workspaces[0].layout {
            SavedNode::Split { vertical, ratio, a, b } => {
                assert!(*vertical);
                assert!((*ratio - 0.4).abs() < 1e-6);
                match a.as_ref() {
                    SavedNode::Leaf {
                        claude_running,
                        claude_session,
                        history_id,
                        startup_cmd,
                        ..
                    } => {
                        assert!(*claude_running);
                        assert_eq!(claude_session.as_deref(), Some("sess-abc-123"));
                        assert_eq!(history_id.as_deref(), Some("hist-abc-1"));
                        assert!(startup_cmd.is_none(), "a local pane saves no startup command");
                    }
                    _ => panic!("expected a leaf"),
                }
                match b.as_ref() {
                    // The remote pane: its ssh line round-trips so a relaunch can
                    // replay it.
                    SavedNode::Leaf {
                        startup_cmd,
                        claude_running,
                        prompts_for_credential,
                        credential_kind,
                        credential_detail,
                        remote_cwd,
                        remote_claude,
                        remote_session,
                        ..
                    } => {
                        assert_eq!(startup_cmd.as_deref(), Some("ssh mini"));
                        assert!(!claude_running, "a remote pane must not ask for a local claude");
                        assert_eq!(*prompts_for_credential, Some(true));
                        assert_eq!(*credential_kind, Some(CredentialKind::Passphrase));
                        assert_eq!(credential_detail.as_deref(), Some("id_ed25519"));
                        assert_eq!(remote_cwd.as_deref(), Some("/home/tre/src"));
                        assert!(*remote_claude, "the far Claude is what the remote pane resumes");
                        assert_eq!(remote_session.as_deref(), Some("abc-123"));
                    }
                    _ => panic!("expected a leaf"),
                }
            }
            _ => panic!("expected a split"),
        }
    }

    #[test]
    fn old_file_without_new_fields_still_loads() {
        // A save from before window-geometry/claude-resume existed.
        let json = r#"{"active":0,"workspaces":[{"name":"W","next_term":2,
            "layout":{"Leaf":{"name":"T","shell":"PowerShell","cwd":null}}}]}"#;
        let s: SavedState = serde_json::from_str(json).unwrap();
        assert!(s.main_window.is_none());
        // Settings default when absent: Sonnet meter hidden, usage bar shown.
        assert!(s.settings.hide_sonnet_usage);
        assert!(!s.settings.hide_usage_bar);
        assert!(!s.settings.show_fable_usage);
        assert!(!s.settings.share_usage_with_agents);
        // The file explorer is opt-in, and a save from before it existed has none.
        assert!(!s.settings.show_file_explorer);
        // The agent banner is opt-in, and once on shows only while the agent works.
        assert!(!s.settings.show_agent_banner);
        assert!(s.settings.banner_hide_idle);
        assert!(s.workspaces[0].explorer.is_none());
        assert!(s.workspaces[0].editor_tabs.is_empty());
        match &s.workspaces[0].layout {
            SavedNode::Leaf {
                claude_running,
                claude_session,
                history_id,
                startup_cmd,
                prompts_for_credential,
                credential_kind,
                remote_cwd,
                remote_claude,
                remote_session,
                ..
            } => {
                assert!(!claude_running);
                assert!(claude_session.is_none());
                assert!(history_id.is_none()); // absent in old saves → fresh id on restore
                assert!(startup_cmd.is_none());
                assert!(prompts_for_credential.is_none(), "unknown until observed");
                assert!(credential_kind.is_none());
                assert!(remote_cwd.is_none());
                assert!(!remote_claude);
                assert!(remote_session.is_none());
            }
            _ => panic!("expected a leaf"),
        }
    }

    // Saves written while project workspaces existed carry a `project` object that no
    // longer has a field to land in. Serde ignores unknown keys, so such a workspace must
    // still restore its terminal layout rather than failing the whole load (which `load()`
    // turns into a fresh start, i.e. every terminal lost).
    #[test]
    fn save_with_retired_project_data_still_loads_its_terminals() {
        let json = r#"{"active":0,"workspaces":[{"name":"W",
            "layout":{"Leaf":{"name":"T","shell":"GitBash","cwd":"/tmp",
                "claude_running":true,"claude_session":"sid-1","history_id":"h-1"}},
            "project":{"root":"/repo","active":0,"expanded":["/repo/src"],
                "worktrees":[{"branch":"main","path":"/repo","avatar_salt":3,
                    "layout":{"Leaf":{"name":"T","shell":"PowerShell","cwd":null}}}]}}]}"#;
        let s: SavedState = serde_json::from_str(json).unwrap();
        assert_eq!(s.workspaces.len(), 1);
        assert_eq!(s.workspaces[0].name, "W");
        match &s.workspaces[0].layout {
            SavedNode::Leaf { name, cwd, claude_session, history_id, .. } => {
                assert_eq!(name, "T");
                assert_eq!(cwd.as_deref(), Some("/tmp"));
                assert_eq!(claude_session.as_deref(), Some("sid-1"));
                assert_eq!(history_id.as_deref(), Some("h-1"));
            }
            _ => panic!("expected a leaf"),
        }
    }

    fn leaf(json: &str) -> SavedNode {
        serde_json::from_str(&format!(r#"{{"Leaf":{{"name":"T","shell":"PowerShell","cwd":null,{json}}}}}"#)).unwrap()
    }

    // A 1.6 save names only Claude, in its own fields; those still bring Claude back.
    #[test]
    fn a_legacy_claude_pane_is_read_as_a_claude_agent() {
        use crate::agent::AgentKind::Claude;
        assert_eq!(
            leaf(r#""claude_running":true,"claude_session":"sid-1""#).saved_agent(),
            Some(SavedAgent { kind: Claude, session: Some("sid-1".into()), remote: false })
        );
        assert_eq!(
            leaf(r#""startup_cmd":"ssh mini","remote_claude":true,"remote_session":"abc""#).saved_agent(),
            Some(SavedAgent { kind: Claude, session: Some("abc".into()), remote: true })
        );
        assert_eq!(leaf(r#""claude_running":false"#).saved_agent(), None);
    }

    // The agent field wins over the legacy ones, which are still written for Claude.
    #[test]
    fn the_agent_field_wins_over_the_legacy_ones() {
        let node = leaf(r#""claude_running":true,"claude_session":"old","agent":{"kind":"codex","session":"019a"}"#);
        assert_eq!(
            node.saved_agent(),
            Some(SavedAgent { kind: crate::agent::AgentKind::Codex, session: Some("019a".into()), remote: false })
        );
    }

    // An agent this build does not know must cost that one pane its agent, not every
    // terminal: a failed parse makes `load()` start fresh.
    #[test]
    fn an_unknown_agent_loads_as_none_and_the_layout_survives() {
        let json = r#"{"active":0,"workspaces":[{"name":"W","layout":{"Split":{"vertical":true,"ratio":0.5,
            "a":{"Leaf":{"name":"A","shell":"PowerShell","cwd":null,"agent":{"kind":"gemini","session":"x"}}},
            "b":{"Leaf":{"name":"B","shell":"PowerShell","cwd":null,"agent":{"kind":"copilot"}}}}}}]}"#;
        let s: SavedState = serde_json::from_str(json).unwrap();
        let SavedNode::Split { a, b, .. } = &s.workspaces[0].layout else { panic!("expected a split") };
        assert_eq!(a.saved_agent(), None);
        assert_eq!(b.saved_agent().map(|g| g.kind), Some(crate::agent::AgentKind::Copilot));
    }

    // What this build writes, read by 1.6.1's own shape of a leaf (copied here as it
    // was): a downgrade still relaunches Claude, and ignores the new field.
    #[test]
    fn a_downgrade_to_1_6_still_reads_the_claude_fields() {
        #[derive(Deserialize)]
        #[allow(dead_code)]
        enum Node161 {
            Leaf {
                name: String,
                #[serde(default)]
                claude_running: bool,
                #[serde(default)]
                claude_session: Option<String>,
                #[serde(default)]
                remote_claude: bool,
                #[serde(default)]
                remote_session: Option<String>,
            },
        }
        let written = SavedNode::Leaf {
            name: "T".into(),
            shell: SavedShell::PowerShell,
            cwd: None,
            claude_running: true,
            claude_session: Some("sid-1".into()),
            history_id: None,
            startup_cmd: None,
            prompts_for_credential: None,
            credential_kind: None,
            credential_detail: None,
            remote_cwd: None,
            remote_claude: false,
            remote_session: None,
            agent: Some(SavedAgent { kind: crate::agent::AgentKind::Claude, session: Some("sid-1".into()), remote: false }),
            activity_log: None,
        };
        let json = serde_json::to_string(&written).unwrap();
        assert!(json.contains(r#""agent":{"kind":"claude""#), "{json}");
        let Node161::Leaf { claude_running, claude_session, .. } = serde_json::from_str(&json).unwrap();
        assert!(claude_running);
        assert_eq!(claude_session.as_deref(), Some("sid-1"));
        // And a pane with no agent writes no `agent` key at all.
        let plain = SavedNode::Leaf {
            name: "T".into(),
            shell: SavedShell::PowerShell,
            cwd: None,
            claude_running: false,
            claude_session: None,
            history_id: None,
            startup_cmd: None,
            prompts_for_credential: None,
            credential_kind: None,
            credential_detail: None,
            remote_cwd: None,
            remote_claude: false,
            remote_session: None,
            agent: None,
            activity_log: None,
        };
        let json = serde_json::to_string(&plain).unwrap();
        assert!(!json.contains("agent"));
        assert!(!json.contains("activity_log"), "a terminal writes no `activity_log` key");
    }

    // An activity log pane comes back as one, also from the first version's `map` key; one
    // this build cannot read costs the leaf its log (it becomes a terminal), never the
    // layout.
    #[test]
    fn a_log_pane_round_trips_and_a_bad_one_is_a_terminal() {
        let saved = SavedLog { follows: Some("h1".into()), color: 3 };
        for key in ["activity_log", "map"] {
            let json = format!(
                r#"{{"Leaf":{{"name":"Activity log","shell":"PowerShell","cwd":null,"history_id":"h2",
                   "{key}":{{"follows":"h1","color":3}}}}}}"#
            );
            let node: SavedNode = serde_json::from_str(&json).unwrap();
            let SavedNode::Leaf { activity_log, .. } = &node else { panic!("a leaf") };
            assert_eq!(activity_log.as_ref(), Some(&saved), "{key}");
            let written = serde_json::to_string(&node).unwrap();
            assert!(written.contains(r#""activity_log":"#), "{written}");
            let SavedNode::Leaf { activity_log: again, .. } = serde_json::from_str(&written).unwrap() else {
                panic!("a leaf")
            };
            assert_eq!(again, Some(saved.clone()));
        }
        let bad = r#"{"Leaf":{"name":"T","shell":"PowerShell","cwd":null,"activity_log":"what"}}"#;
        let SavedNode::Leaf { activity_log, .. } = serde_json::from_str::<SavedNode>(bad).unwrap() else {
            panic!("a leaf")
        };
        assert_eq!(activity_log, None);
    }

    // Out of the box, and for a save from before the setting: Claude on, the experimental
    // agents off. A choice made in Settings wins either way, and survives a save.
    #[test]
    fn agents_default_to_claude_alone_and_keep_a_choice() {
        use crate::agent::AgentKind;
        let old: Settings = serde_json::from_str(r#"{"confirm_on_quit":true}"#).unwrap();
        for s in [Settings::default(), old] {
            assert!(s.agent_enabled(AgentKind::Claude));
            assert!(!s.agent_enabled(AgentKind::Copilot));
            assert!(!s.agent_enabled(AgentKind::Codex));
        }
        let mut s = Settings::default();
        s.agents.insert("codex".into(), true);
        s.agents.insert("claude".into(), false);
        let back: Settings = serde_json::from_str(&serde_json::to_string(&s).unwrap()).unwrap();
        assert!(back.agent_enabled(AgentKind::Codex));
        assert!(!back.agent_enabled(AgentKind::Claude));
        assert!(!back.agent_enabled(AgentKind::Copilot));
    }

    // A save lands whole through a sibling file, which it leaves nothing of, over an old
    // file and over a temp file a crash left behind.
    #[test]
    fn a_save_replaces_the_file_whole() {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("arbiter-savetest-{}-{nanos}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("session.json");
        std::fs::write(&file, b"old layout").unwrap();
        std::fs::write(dir.join("session.json.tmp"), b"half a sav").unwrap();
        write_replacing(&file, b"new layout");
        assert_eq!(std::fs::read(&file).unwrap(), b"new layout");
        let left: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(left, ["session.json"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
