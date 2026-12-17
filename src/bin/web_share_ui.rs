//! Web access in the UI: the share button in a terminal's header and its menu, the dots
//! that say a terminal is shared or being watched, the Settings section, and the way a
//! browser's typing reaches a pane. The server is `arbiter_native::web_share`;
//! docs/WEB-SHARE.md lists every place the rest of the app calls into this file.
//!
//! Built only with the `web-share` feature. Without it `web_share_off.rs` stands in,
//! with the same functions doing nothing.

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;

use arbiter_native::web_share::{self as web, cert, Hub, Mode};

use super::*;
// `column!` would otherwise be ambiguous with the std macro of that name.
use iced::widget::{column, row};

/// Whether this build has web access at all (the Settings tab is offered only then).
pub const AVAILABLE: bool = true;

// Shared, nobody connected / a browser is connected. The two colours mean nothing else
// anywhere in the app, and neither ever pulses: a share can stand all day.
const VIOLET: iced::Color = iced::Color { r: 0xa7 as f32 / 255.0, g: 0x8b as f32 / 255.0, b: 0xfa as f32 / 255.0, a: 1.0 };
const MAGENTA: iced::Color = iced::Color { r: 0xf0 as f32 / 255.0, g: 0x62 as f32 / 255.0, b: 0xc0 as f32 / 255.0, a: 1.0 };

// MDI: web (wireframe globe), earth (filled), eye-outline, eye, open-in-new, account.
const ICON_GLOBE: &str = "M16.36,14C16.44,13.34 16.5,12.68 16.5,12C16.5,11.32 16.44,10.66 16.36,10H19.74C19.9,10.64 20,11.31 20,12C20,12.69 19.9,13.36 19.74,14M14.59,19.56C15.19,18.45 15.65,17.25 15.97,16H18.92C17.96,17.65 16.43,18.93 14.59,19.56M14.34,14H9.66C9.56,13.34 9.5,12.68 9.5,12C9.5,11.32 9.56,10.65 9.66,10H14.34C14.43,10.65 14.5,11.32 14.5,12C14.5,12.68 14.43,13.34 14.34,14M12,19.96C11.17,18.76 10.5,17.43 10.09,16H13.91C13.5,17.43 12.83,18.76 12,19.96M8,8H5.08C6.03,6.34 7.57,5.06 9.4,4.44C8.8,5.55 8.35,6.75 8,8M5.08,16H8C8.35,17.25 8.8,18.45 9.4,19.56C7.57,18.93 6.03,17.65 5.08,16M4.26,14C4.1,13.36 4,12.69 4,12C4,11.31 4.1,10.64 4.26,10H7.64C7.56,10.66 7.5,11.32 7.5,12C7.5,12.68 7.56,13.34 7.64,14M12,4.03C12.83,5.23 13.5,6.57 13.91,8H10.09C10.5,6.57 11.17,5.23 12,4.03M18.92,8H15.97C15.65,6.75 15.19,5.55 14.59,4.44C16.43,5.07 17.96,6.34 18.92,8M12,2C6.47,2 2,6.5 2,12A10,10 0 0,0 12,22A10,10 0 0,0 22,12A10,10 0 0,0 12,2Z";
const ICON_GLOBE_FILLED: &str = "M17.9,17.39C17.64,16.59 16.89,16 16,16H15V13A1,1 0 0,0 14,12H8V10H10A1,1 0 0,0 11,9V7H13A2,2 0 0,0 15,5V4.59C17.93,5.77 20,8.64 20,12C20,14.08 19.2,15.97 17.9,17.39M11,19.93C7.05,19.44 4,16.08 4,12C4,11.38 4.08,10.78 4.21,10.21L9,15V16A2,2 0 0,0 11,18M12,2A10,10 0 0,0 2,12A10,10 0 0,0 12,22A10,10 0 0,0 22,12A10,10 0 0,0 12,2Z";
const ICON_EYE: &str = "M12,9A3,3 0 0,1 15,12A3,3 0 0,1 12,15A3,3 0 0,1 9,12A3,3 0 0,1 12,9M12,4.5C17,4.5 21.27,7.61 23,12C21.27,16.39 17,19.5 12,19.5C7,19.5 2.73,16.39 1,12C2.73,7.61 7,4.5 12,4.5M3.18,12C4.83,15.36 8.24,17.5 12,17.5C15.76,17.5 19.17,15.36 20.82,12C19.17,8.64 15.76,6.5 12,6.5C8.24,6.5 4.83,8.64 3.18,12Z";
const ICON_EYE_FILLED: &str = "M12,9A3,3 0 0,0 9,12A3,3 0 0,0 12,15A3,3 0 0,0 15,12A3,3 0 0,0 12,9M12,17A5,5 0 0,1 7,12A5,5 0 0,1 12,7A5,5 0 0,1 17,12A5,5 0 0,1 12,17M12,4.5C7,4.5 2.73,7.61 1,12C2.73,16.39 7,19.5 12,19.5C17,19.5 21.27,16.39 23,12C21.27,7.61 17,4.5 12,4.5Z";
const ICON_OPEN: &str = "M14,3V5H17.59L7.76,14.83L9.17,16.24L19,6.41V10H21V3M19,19H5V5H12V3H5C3.89,3 3,3.9 3,5V19A2,2 0 0,0 5,21H19A2,2 0 0,0 21,19V12H19V19Z";
const ICON_PERSON: &str = "M12,4A4,4 0 0,1 16,8A4,4 0 0,1 12,12A4,4 0 0,1 8,8A4,4 0 0,1 12,4M12,14C16.42,14 20,15.79 20,18V20H4V18C4,15.79 7.58,14 12,14Z";

const MENU_W: f32 = 230.0;

/// What a browser typed. A newtype so it cannot print itself: it rides through
/// `Message`, which derives `Debug`.
#[derive(Clone)]
pub struct Typed(Vec<u8>);

impl std::fmt::Debug for Typed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Typed(<redacted>)")
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PemFile {
    Cert,
    Key,
}

#[derive(Debug, Clone)]
pub enum Msg {
    MenuOpen(pane_grid::Pane),
    MenuClose,
    Start(pane_grid::Pane, bool),
    Stop(pane_grid::Pane),
    StopAll,
    CopyLink(pane_grid::Pane),
    OpenLink(pane_grid::Pane),
    /// From the server's thread, by the pane's history id.
    Input(String, Typed),
    Paste(String, SecretText),
    /// A browser came or went. Handling any message redraws, which is all it is for.
    Changed,
    SetEnabled(bool),
    PasswordInput(SecretText),
    PasswordSubmit,
    PortInput(String),
    Regenerate,
    Browse(PemFile),
    Picked(PemFile, Option<String>),
    ResetOwn,
}

struct Menu {
    pane: pane_grid::Pane,
    x: f32,
    y: f32,
    /// Why the share just asked for could not start.
    error: Option<String>,
}

struct Identity {
    tls: Arc<rustls::ServerConfig>,
    fingerprint: String,
    expires: Option<u64>,
}

#[derive(Default)]
pub struct Ui {
    menu: Option<Menu>,
    password: SecretText,
    /// What the last "Set password" came to, and whether that is an error.
    password_note: Option<(String, bool)>,
    /// The port field while it differs from the saved port (being typed, or not a port).
    port_input: Option<String>,
    /// The certificate in use, loaded when first needed, and why it could not be.
    identity: Option<Identity>,
    identity_error: Option<String>,
}

fn key_of(state: &State, pane: pane_grid::Pane) -> Option<&str> {
    state.active().panes.get(pane).map(|d| d.history_id.as_str())
}

fn pane_of(state: &State, key: &str) -> Option<(usize, pane_grid::Pane)> {
    state
        .workspaces
        .iter()
        .enumerate()
        .find_map(|(i, ws)| ws.panes.iter().find(|(_, d)| d.history_id == key).map(|(p, _)| (i, *p)))
}

fn port(state: &State) -> u16 {
    state.settings.web_share.port.unwrap_or(web::DEFAULT_PORT)
}

fn own_files(state: &State) -> Option<(&str, &str)> {
    let s = &state.settings.web_share;
    Some((s.own_cert.as_deref()?, s.own_key.as_deref()?))
}

fn load_identity(state: &mut State) {
    let loaded = match own_files(state) {
        Some((cert_file, key_file)) => cert::load_own(cert_file.as_ref(), key_file.as_ref()),
        None => match arbiter_native::shell::app_data_dir() {
            Some(dir) => cert::load_or_generate(&dir.join("web-share"), web::lan_ip()),
            None => Err("No data folder to keep the certificate in.".to_string()),
        },
    };
    set_identity(state, loaded);
}

fn set_identity(state: &mut State, loaded: Result<cert::Identity, String>) {
    state.web.identity_error = loaded.as_ref().err().cloned();
    state.web.identity = loaded.ok().map(|i| Identity { tls: i.config, fingerprint: i.fingerprint, expires: i.expires });
}

// Everything that changes what the listener was started with ends the shares: it is
// read only when the first share opens the port.
fn restart(state: &mut State) {
    Hub::global().stop_all();
    state.web.identity = None;
    state.web.identity_error = None;
    if state.settings.web_share.enabled {
        load_identity(state);
    }
}

fn is_mouse_report(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\x1b[<") || bytes.starts_with(b"\x1b[M")
}

pub fn update(state: &mut State, msg: Msg) -> Task<Message> {
    let hub = Hub::global();
    match msg {
        Msg::MenuOpen(pane) => {
            let at = last_cursor();
            state.term_menu = None;
            state.ws_tab_menu = None;
            state.web.menu = Some(Menu { pane, x: at.x - MENU_W + 12.0, y: at.y + 12.0, error: None });
        }
        Msg::MenuClose => state.web.menu = None,
        Msg::Start(pane, read_only) => {
            if !state.settings.web_share.enabled {
                return Task::none();
            }
            if state.web.identity.is_none() {
                load_identity(state);
            }
            let terminal = state.active().panes.get(pane).and_then(|d| Some((d, d.term()?)));
            let started = match (&state.web.identity, terminal) {
                (Some(identity), Some((data, session))) => {
                    hub.set_password_hash(&state.settings.web_share.password_hash);
                    let listen = web::Listen {
                        bind: IpAddr::V4(Ipv4Addr::UNSPECIFIED),
                        port: port(state),
                        tls: identity.tls.clone(),
                    };
                    let mode = if read_only { Mode::ReadOnly } else { Mode::Write };
                    hub.start_share(&data.history_id, session.term(), mode, &listen).map(|_| ())
                }
                (None, _) => Err(state.web.identity_error.clone().unwrap_or_else(|| "No certificate.".to_string())),
                (_, None) => Ok(()),
            };
            if let Some(menu) = state.web.menu.as_mut() {
                menu.error = started.err();
            }
        }
        Msg::Stop(pane) => {
            if let Some(key) = key_of(state, pane) {
                hub.stop_share(key);
            }
            state.web.menu = None;
        }
        Msg::StopAll => hub.stop_all(),
        Msg::CopyLink(pane) => {
            let url = key_of(state, pane).and_then(|k| hub.status(k)).map(|s| s.url);
            state.web.menu = None;
            if let Some(url) = url {
                return iced::clipboard::write(url);
            }
        }
        Msg::OpenLink(pane) => {
            if let Some(status) = key_of(state, pane).and_then(|k| hub.status(k)) {
                open_url(&status.url);
            }
            state.web.menu = None;
        }
        Msg::Input(key, Typed(bytes)) => {
            if let Some((i, pane)) = pane_of(state, &key) {
                let name_sessions = state.settings.name_remote_claude_sessions;
                let ws = &mut state.workspaces[i];
                // A mouse report goes straight to the program, as one made in the pane
                // does: it is not typing, and the bookkeeping of typing must not see it.
                if is_mouse_report(&bytes) {
                    if let Some(s) = ws.panes.get_mut(pane).and_then(|d| d.term_mut()) {
                        s.write(&bytes);
                    }
                } else {
                    type_into(ws, pane, &bytes, name_sessions);
                }
            }
        }
        Msg::Paste(key, text) => {
            if let Some((i, pane)) = pane_of(state, &key) {
                paste_into(&mut state.workspaces[i], pane, &text.0);
            }
        }
        Msg::Changed => {}
        Msg::SetEnabled(on) => {
            let settings = &mut state.settings.web_share;
            settings.enabled = on && !settings.password_hash.is_empty();
            if !settings.enabled {
                hub.stop_all();
                state.web.menu = None;
            }
            save_session(state);
        }
        Msg::PasswordInput(text) => {
            state.web.password = text;
            state.web.password_note = None;
        }
        Msg::PasswordSubmit => {
            let typed = std::mem::take(&mut state.web.password);
            match web::auth::hash_password(&typed.0) {
                Ok(hash) => {
                    hub.set_password_hash(&hash);
                    state.settings.web_share.password_hash = hash;
                    state.web.password_note = Some(("Password set. Every browser has to sign in again.".into(), false));
                    save_session(state);
                }
                Err(why) => {
                    state.web.password = typed;
                    state.web.password_note = Some((why, true));
                }
            }
        }
        Msg::PortInput(text) => {
            let digits: String = text.chars().filter(char::is_ascii_digit).take(5).collect();
            // Below 1024 is a port still being typed (or one that needs privileges):
            // held in the field, not saved, so each digit does not stop the shares.
            match digits.parse::<u16>() {
                Ok(p) if p >= 1024 => {
                    state.web.port_input = None;
                    if p != port(state) {
                        state.settings.web_share.port = (p != web::DEFAULT_PORT).then_some(p);
                        hub.stop_all();
                        save_session(state);
                    }
                }
                _ => state.web.port_input = Some(digits),
            }
        }
        Msg::Regenerate => {
            hub.stop_all();
            let made = match arbiter_native::shell::app_data_dir() {
                Some(dir) => cert::generate(&dir.join("web-share"), web::lan_ip()),
                None => Err("No data folder to keep the certificate in.".to_string()),
            };
            // With an own certificate in use the new one waits in the data folder.
            if own_files(state).is_none() {
                set_identity(state, made);
            }
        }
        Msg::Browse(which) => {
            let title = match which {
                PemFile::Cert => "Select the certificate (PEM)",
                PemFile::Key => "Select the private key (PEM)",
            };
            return iced::Task::perform(
                async move {
                    let picked = rfd::AsyncFileDialog::new().set_title(title).pick_file().await;
                    picked.map(|h| h.path().to_string_lossy().into_owned())
                },
                move |path| Message::Web(Msg::Picked(which, path)),
            );
        }
        Msg::Picked(which, Some(path)) => {
            match which {
                PemFile::Cert => state.settings.web_share.own_cert = Some(path),
                PemFile::Key => state.settings.web_share.own_key = Some(path),
            }
            save_session(state);
            restart(state);
        }
        Msg::Picked(_, None) => {}
        Msg::ResetOwn => {
            state.settings.web_share.own_cert = None;
            state.settings.web_share.own_key = None;
            save_session(state);
            restart(state);
        }
    }
    Task::none()
}

/// Run after every message. A share follows its pane: to the pane's new session after a
/// shell switch or a reconnect, and away with a pane that was closed. Returns at once
/// while nothing is shared.
pub fn sync(state: &mut State) {
    let hub = Hub::global();
    if hub.any() {
        for key in hub.keys() {
            let term = pane_of(state, &key)
                .and_then(|(i, pane)| state.workspaces[i].panes.get(pane))
                .and_then(|data| data.term())
                .map(|s| s.term());
            match term {
                Some(term) if !hub.is_bound_to(&key, &term) => hub.rebind(&key, term),
                Some(_) => {}
                None => hub.stop_share(&key),
            }
        }
    }
    let showing = state.settings_open && state.settings_tab == SettingsTab::WebAccess;
    if showing && state.settings.web_share.enabled && state.web.identity.is_none() && state.web.identity_error.is_none()
    {
        load_identity(state);
    }
}

pub fn subscription() -> Subscription<Message> {
    Subscription::run(worker)
}

// Browser events from the server's thread to the UI. Same shape as `explorer_fs_worker`:
// event-driven, nothing polls.
fn worker() -> impl iced::futures::Stream<Item = Message> {
    iced::stream::channel(64, |mut output| async move {
        use iced::futures::{SinkExt, StreamExt};
        let (tx, mut rx) = iced::futures::channel::mpsc::unbounded::<web::Event>();
        Hub::global().set_event_sink(move |event| {
            let _ = tx.unbounded_send(event);
        });
        while let Some(event) = rx.next().await {
            let msg = match event {
                web::Event::Input { key, bytes } => Msg::Input(key, Typed(bytes)),
                web::Event::Paste { key, text } => Msg::Paste(key, SecretText(text)),
                web::Event::Changed => Msg::Changed,
            };
            let _ = output.send(Message::Web(msg)).await;
        }
    })
}

/// On quit: close the port and every browser's connection.
pub fn shutdown() {
    Hub::global().stop_all();
}

// The icon and colour a share shows by: outline in violet while nobody is connected,
// filled in magenta while somebody is; an eye for a read-only share.
fn look(status: &web::Status) -> (&'static str, iced::Color) {
    match (status.mode, status.clients > 0) {
        (Mode::Write, false) => (ICON_GLOBE, VIOLET),
        (Mode::Write, true) => (ICON_GLOBE_FILLED, MAGENTA),
        (Mode::ReadOnly, false) => (ICON_EYE, VIOLET),
        (Mode::ReadOnly, true) => (ICON_EYE_FILLED, MAGENTA),
    }
}

/// The share button for a pane's header, while web access is on.
pub fn header_button(state: &State, key: &str, pane: pane_grid::Pane) -> Option<Element<'static, Message>> {
    if !state.settings.web_share.enabled {
        return None;
    }
    let shared = Hub::global().status(key).map(|s| look(&s));
    let (icon, color) = shared.unwrap_or((ICON_GLOBE, iced::Color::from_rgb8(0xb0, 0xb0, 0xb0)));
    let idle_border = if shared.is_some() { color } else { iced::Color::from_rgb8(0x2c, 0x2c, 0x2c) };
    Some(
        button(cmdi(icon, 15.0, color))
            .on_press(Message::Web(Msg::MenuOpen(pane)))
            .padding(2)
            .style(move |_t: &iced::Theme, s| button::Style {
                border: iced::Border {
                    color: if matches!(s, button::Status::Hovered) { AZURE } else { idle_border },
                    width: 1.0,
                    radius: 3.0.into(),
                },
                ..Default::default()
            })
            .into(),
    )
}

pub fn menu_open(state: &State) -> bool {
    state.web.menu.is_some()
}

/// Escape: closes the share menu if it is open.
pub fn dismiss(state: &mut State) -> bool {
    state.web.menu.take().is_some()
}

fn menu_note(label: String, color: iced::Color) -> Element<'static, Message> {
    container(text(label).size(11).color(color))
        .padding(iced::Padding { top: 4.0, right: 12.0, bottom: 4.0, left: 12.0 })
        .into()
}

pub fn menu_view(state: &State) -> Option<Element<'static, Message>> {
    let menu = state.web.menu.as_ref()?;
    let pane = menu.pane;
    let status = key_of(state, pane).and_then(|k| Hub::global().status(k));
    let web = |m: Msg| Some(Message::Web(m));
    let mut items = column![].spacing(0).padding([4, 0]);
    let est_h;
    match status {
        None => {
            items = items.push(menu_note("Share this terminal in a browser".into(), TXT_MUTED));
            items = items.push(menu_item(ICON_GLOBE, "Share".into(), web(Msg::Start(pane, false)), false));
            items = items.push(menu_item(ICON_EYE, "Share read-only".into(), web(Msg::Start(pane, true)), false));
            if let Some(why) = &menu.error {
                items = items.push(menu_note(why.clone(), iced::Color::from_rgb8(0xe5, 0x6b, 0x6f)));
            }
            est_h = if menu.error.is_some() { 150.0 } else { 100.0 };
        }
        Some(status) => {
            let (_, color) = look(&status);
            let title = if status.mode == Mode::ReadOnly { "Shared read-only" } else { "Shared" };
            items = items.push(menu_note(title.into(), color));
            items = items.push(menu_item(mdi_path::CONTENT_COPY, "Copy link".into(), web(Msg::CopyLink(pane)), false));
            items = items.push(menu_item(ICON_OPEN, "Open in browser".into(), web(Msg::OpenLink(pane)), false));
            let watching = match status.clients {
                0 => "Nobody connected".to_string(),
                1 => "1 browser connected".to_string(),
                n => format!("{n} browsers connected"),
            };
            items = items.push(menu_item(ICON_PERSON, watching, None, false));
            items = items.push(menu_divider());
            items = items.push(menu_item(mdi_path::CLOSE, "Stop sharing".into(), web(Msg::Stop(pane)), true));
            est_h = 160.0;
        }
    }
    Some(context_menu_card(items, MENU_W, est_h, menu.x, menu.y, state.main_size, Message::Web(Msg::MenuClose)))
}

// The loudest share among some panes: connected over merely shared.
fn loudest<'a>(keys: impl Iterator<Item = &'a str>) -> Option<iced::Color> {
    let hub = Hub::global();
    if !hub.any() {
        return None;
    }
    let mut found = None;
    for status in keys.filter_map(|k| hub.status(k)) {
        if status.clients > 0 {
            return Some(MAGENTA);
        }
        found = Some(VIOLET);
    }
    found
}

/// The dot a workspace's tab shows while any of its terminals is shared. A dot of its
/// own, left of the tab's icon: the status dot on the right keeps its place and meaning.
pub fn tab_dot(ws: &Workspace) -> Option<Element<'static, Message>> {
    let color = loudest(ws.panes.iter().map(|(_, d)| d.history_id.as_str()))?;
    Some(text("●").size(8).color(color).into())
}

/// The overview's mark for a shared pane, and the width it takes.
pub fn overview_chip(key: &str) -> Option<(Element<'static, Message>, f32)> {
    let hub = Hub::global();
    if !hub.any() {
        return None;
    }
    let (icon, color) = look(&hub.status(key)?);
    Some((cmdi(icon, 12.0, color), 18.0))
}

fn enabled_msg(on: bool) -> Message {
    Message::Web(Msg::SetEnabled(on))
}

fn port_msg(text: String) -> Message {
    Message::Web(Msg::PortInput(text))
}

fn date(unix: u64) -> String {
    time::OffsetDateTime::from_unix_timestamp(unix as i64).map(|t| t.date().to_string()).unwrap_or_default()
}

fn pem_row(label: &str, path: Option<&str>, which: PemFile) -> Element<'static, Message> {
    let shown = text_input(label, path.unwrap_or_default())
        .width(Length::Fill)
        .padding([7, 9])
        .size(13)
        .style(settings_input_style);
    row![shown, settings_btn("Browse…", Message::Web(Msg::Browse(which)), BtnKind::Secondary)]
        .spacing(8)
        .align_y(iced::Center)
        .into()
}

pub fn settings_view(state: &State) -> iced::widget::Column<'static, Message> {
    let settings = &state.settings.web_share;
    let has_password = !settings.password_hash.is_empty();
    let red = iced::Color::from_rgb8(0xe5, 0x6b, 0x6f);

    let mut col = column![
        settings_section("Web access"),
        settings_hint(
            "Share a terminal to a browser on your network. Anyone with a share's link and the password \
             below sees that terminal, and types in it unless the share is read-only. It is made for your \
             own network: do not forward the port to the internet."
        ),
    ]
    .spacing(12);
    col = col.push(if has_password {
        settings_toggle(
            "Allow terminals to be shared",
            Some("Adds a share button to each terminal's header. Off stops every share and closes the port."),
            settings.enabled,
            enabled_msg,
        )
    } else {
        settings_hint("Set a password to turn web access on.")
    });

    col = col.push(Space::with_height(Length::Fixed(8.0)));
    col = col.push(settings_section("Password"));
    col = col.push(settings_hint(if has_password {
        "A password is set. Setting a new one signs every browser out."
    } else {
        "At least 8 characters. Arbiter keeps a salted hash of it, never the password."
    }));
    let password = text_input(if has_password { "New password" } else { "Password" }, &state.web.password.0)
        .secure(true)
        .on_input(|s| Message::Web(Msg::PasswordInput(SecretText(s))))
        .on_submit(Message::Web(Msg::PasswordSubmit))
        .width(Length::Fixed(250.0))
        .padding([7, 9])
        .size(13)
        .style(settings_input_style);
    col = col.push(
        row![password, settings_btn("Set password", Message::Web(Msg::PasswordSubmit), BtnKind::Primary)]
            .spacing(8)
            .align_y(iced::Center),
    );
    if let Some((note, is_error)) = &state.web.password_note {
        col = col.push(text(note.clone()).size(11).color(if *is_error { red } else { TXT_MUTED }));
    }

    col = col.push(Space::with_height(Length::Fixed(8.0)));
    col = col.push(settings_section("Port"));
    let shown_port = state.web.port_input.clone().unwrap_or_else(|| port(state).to_string());
    col = col.push(settings_str_row(
        "Port",
        "1024 to 65535, 7443 unless changed. Changing it stops every share.",
        &shown_port,
        port_msg,
    ));

    col = col.push(Space::with_height(Length::Fixed(8.0)));
    col = col.push(settings_section("Certificate"));
    let own = own_files(state).is_some();
    col = col.push(settings_hint(if own {
        "Using your own certificate."
    } else {
        "Arbiter made this certificate itself, so a browser warns that it is not trusted. Before accepting, \
         compare the SHA-256 fingerprint the browser shows with the one here."
    }));
    if let Some(identity) = &state.web.identity {
        col = col.push(text(identity.fingerprint.clone()).size(11).font(iced::Font::MONOSPACE).color(TXT_SECONDARY));
        if let Some(expires) = identity.expires {
            col = col.push(settings_hint(&format!("Valid until {}. A new one is made after that.", date(expires))));
        }
    }
    if let Some(why) = &state.web.identity_error {
        col = col.push(text(why.clone()).size(11).color(red));
    }
    if !own {
        col = col.push(
            row![settings_btn("Generate new certificate", Message::Web(Msg::Regenerate), BtnKind::Danger)].spacing(8),
        );
        col = col.push(settings_hint("A new certificate stops every share, and each browser has to accept it again."));
    }

    col = col.push(Space::with_height(Length::Fixed(8.0)));
    col = col.push(settings_section("Your own certificate"));
    col = col.push(settings_hint(
        "A certificate and its private key, as PEM files, from an authority your browsers already trust. \
         With both set there is no browser warning.",
    ));
    col = col.push(pem_row("Certificate file", settings.own_cert.as_deref(), PemFile::Cert));
    col = col.push(pem_row("Private key file", settings.own_key.as_deref(), PemFile::Key));
    if settings.own_cert.is_some() || settings.own_key.is_some() {
        col = col.push(row![settings_btn("Use Arbiter's certificate", Message::Web(Msg::ResetOwn), BtnKind::Secondary)]);
    }

    let shared = Hub::global().keys().len();
    if shared > 0 {
        col = col.push(Space::with_height(Length::Fixed(8.0)));
        col = col.push(settings_section("Shared now"));
        col = col.push(settings_hint(&match shared {
            1 => "1 terminal is shared.".to_string(),
            n => format!("{n} terminals are shared."),
        }));
        col = col.push(row![settings_btn("Stop all shares", Message::Web(Msg::StopAll), BtnKind::Danger)]);
    }
    col
}
