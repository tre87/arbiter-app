//! The activity log: a pane that lists what one terminal's agent does, a line per tool
//! call the way a terminal would print it: the time, an icon and a verb in the colour of
//! the kind of work, what the call was about, and how long it took. A prompt, a turn's end
//! and a new conversation are lines of their own. The model is
//! `arbiter_native::activity`, fed by the agent's hooks.
//!
//! A log follows a terminal by `PaneData::history_id`, so it keeps following across a
//! reconnect, a shell switch and every new conversation in that terminal. The two share a
//! colour, shown as a pill in each header: with several agents and several logs it is
//! plain which log is whose, and a click on either pill goes to the other pane.
//!
//! It asks for no clock of its own: a line arrives with a hook event (`agent_watch` wakes
//! the UI), and a running call's time moves only with the tick a working agent already has.

use arbiter_native::activity::{format_duration, Board, Call, Category, Line, Mark, Status};
use iced::widget::text::{Span, Wrapping};
use iced::widget::{column, rich_text, scrollable, span};

use super::*;

/// What a log pane holds. The lines are the followed terminal's, read when drawn.
pub struct LogPane {
    /// The terminal it follows, by `PaneData::history_id`. None once that terminal has
    /// closed, until another is chosen.
    pub follows: Option<String>,
    /// Its link colour, an index into `LINK_COLORS`.
    pub color: u8,
}

/// A small menu a header button opens at the click: where a terminal's log opens, or
/// which terminal a log follows.
pub struct Popup {
    pane: pane_grid::Pane,
    kind: PopupKind,
    x: f32,
    y: f32,
}

enum PopupKind {
    /// For a terminal pane: the side its log opens on.
    Place,
    /// For a log pane: the terminal it follows.
    Follow,
}

#[derive(Debug, Clone)]
pub enum Msg {
    /// Ask where to open a log for this terminal pane (its header button).
    Choose(pane_grid::Pane),
    /// List the terminals this log pane can follow (its header button).
    FollowMenu(pane_grid::Pane),
    ClosePopup,
    /// Open a log on that side of this terminal pane of the active workspace, or show
    /// the one it has.
    OpenAt(pane_grid::Pane, pane_grid::Direction),
    /// Open a log to the right of the focused pane, or show its log (the shortcut, the
    /// context menu once one is open).
    OpenFocused,
    /// Make this log pane follow the terminal with that `history_id`.
    Follow(pane_grid::Pane, String),
    /// Go to a pane, in whichever workspace it is.
    Show(usize, pane_grid::Pane),
}

/// The colours that link a log to its terminal. Chosen away from the colours that already
/// mean something in a header: azure (working), amber (needs you), green (busy), violet
/// and magenta (shared to a browser). The pill also names the other pane, so the colour
/// is never the only cue. Ordered so the first few logs differ most: rose comes late,
/// being near coral, and sand, being near lime.
pub const LINK_COLORS: [iced::Color; 6] = [
    rgb(0x2d, 0xd4, 0xbf), // teal
    rgb(0xff, 0x8a, 0x65), // coral
    rgb(0xc4, 0xa5, 0xff), // lilac
    rgb(0xb5, 0xe5, 0x50), // lime
    rgb(0xfb, 0x71, 0x85), // rose
    rgb(0xe3, 0xc2, 0x8d), // sand
];

const fn rgb(r: u8, g: u8, b: u8) -> iced::Color {
    iced::Color { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a: 1.0 }
}

const FAILED: iced::Color = rgb(0xf8, 0x51, 0x49);
const DONE: iced::Color = rgb(0x3f, 0xb9, 0x50);
// The header's azure dot for a working agent.
const WORKING: iced::Color = rgb(0x4d, 0xa6, 0xff);

/// The bundled icons-only Nerd Font (`arbiter_native::font::SYMBOLS`), registered with
/// iced in `main`.
const ICONS: iced::Font = iced::Font::with_name("Symbols Nerd Font Mono");
const MONO: iced::Font = iced::Font::with_name(arbiter_native::highlight::MONO_FAMILY);
const TEXT_SIZE: f32 = 12.0;
const LINE_H: f32 = 18.0;
/// The verb column, in characters: the longest verb (`handback`, `schedule`) and a space.
const VERB_W: usize = 9;

// Nerd Font codepoints (Font Awesome, Devicons, Material Design ranges), each checked
// present in the bundled font.
mod glyph {
    pub const USER: char = '\u{F007}';
    pub const PROMPT: char = '\u{F054}';
    pub const FILE: char = '\u{F016}';
    pub const PENCIL: char = '\u{F040}';
    pub const SEARCH: char = '\u{F002}';
    pub const CODE: char = '\u{F121}';
    pub const FORK: char = '\u{F126}';
    pub const TERMINAL: char = '\u{F120}';
    pub const GIT: char = '\u{F1D3}';
    pub const GITHUB: char = '\u{F09B}';
    pub const RUST: char = '\u{E7A8}';
    pub const NODE: char = '\u{E718}';
    pub const PYTHON: char = '\u{E73C}';
    pub const DOCKER: char = '\u{E7B0}';
    pub const TRASH: char = '\u{F1F8}';
    pub const FOLDER: char = '\u{F07C}';
    pub const SERVER: char = '\u{F233}';
    pub const DOWNLOAD: char = '\u{F0ED}';
    pub const STOP: char = '\u{F04D}';
    pub const EYE: char = '\u{F06E}';
    pub const GLOBE: char = '\u{F0AC}';
    pub const BRUSH: char = '\u{F1FC}';
    pub const CHROME: char = '\u{F268}';
    pub const PLUG: char = '\u{F1E6}';
    pub const WRENCH: char = '\u{F0AD}';
    pub const ROBOT: char = '\u{F06A9}';
    pub const REPLY: char = '\u{F112}';
    pub const ENVELOPE: char = '\u{F0E0}';
    pub const USERS: char = '\u{F0C0}';
    pub const CLOCK: char = '\u{F017}';
    pub const SITEMAP: char = '\u{F0E8}';
    pub const MAGIC: char = '\u{F0D0}';
    pub const BOLT: char = '\u{F0E7}';
    pub const QUESTION: char = '\u{F059}';
    pub const MAP: char = '\u{F279}';
    pub const LIST: char = '\u{F0CA}';
    pub const BELL: char = '\u{F0F3}';
    pub const BRAIN: char = '\u{F09D1}';
    pub const CHECK: char = '\u{F00C}';
    pub const CROSS: char = '\u{F00D}';
    pub const HOURGLASS: char = '\u{F252}';
    pub const COMMENT: char = '\u{F0E5}';
    pub const DOT: char = '\u{F111}';
}

// The header icon of "open a log": lines of a list, each with its bullet.
pub const ICON: &str = "M3,5H5V7H3Z M7,5H21V7H7Z M3,11H5V13H3Z M7,11H21V13H7Z M3,17H5V19H3Z M7,17H17V19H7Z";

pub fn link_color(i: u8) -> iced::Color {
    LINK_COLORS[i as usize % LINK_COLORS.len()]
}

/// A category's colour, for its lines' icon and verb.
fn category_color(c: Category) -> iced::Color {
    match c {
        Category::You => rgb(0xe6, 0xed, 0xf3),
        Category::Memory => rgb(0xf7, 0x78, 0xba),
        Category::Files => rgb(0x58, 0xa6, 0xff),
        Category::Shell => rgb(0x3f, 0xb9, 0x50),
        Category::Web => rgb(0x39, 0xc5, 0xcf),
        Category::Browser => rgb(0xf0, 0x88, 0x3e),
        Category::Tools => rgb(0xd2, 0x99, 0x22),
        Category::Skills => rgb(0xa6, 0xd9, 0x5b),
        Category::Agents => rgb(0xa3, 0x71, 0xf7),
    }
}

/// The terminal pane with this `history_id`, anywhere: its workspace and pane.
pub fn terminal_by_hid<'a>(state: &'a State, hid: &str) -> Option<(usize, pane_grid::Pane, &'a PaneData)> {
    state.workspaces.iter().enumerate().find_map(|(wi, ws)| {
        ws.panes.iter().find(|(_, d)| d.term().is_some() && d.history_id == hid).map(|(p, d)| (wi, *p, d))
    })
}

/// Every log pane that follows the terminal `hid`: its workspace, pane and colour.
pub fn logs_of(state: &State, hid: &str) -> Vec<(usize, pane_grid::Pane, u8)> {
    let mut out = Vec::new();
    for (wi, ws) in state.workspaces.iter().enumerate() {
        for (p, d) in ws.panes.iter() {
            if let Some(l) = d.log().filter(|l| l.follows.as_deref() == Some(hid)) {
                out.push((wi, *p, l.color));
            }
        }
    }
    out
}

/// The colour a new log gets: the first no log uses, or the least used once all are.
fn free_color(state: &State) -> u8 {
    let mut used = [0u32; LINK_COLORS.len()];
    for ws in &state.workspaces {
        for (_, d) in ws.panes.iter() {
            if let Some(l) = d.log() {
                used[l.color as usize % LINK_COLORS.len()] += 1;
            }
        }
    }
    let least = used.iter().copied().min().unwrap_or(0);
    used.iter().position(|&n| n == least).unwrap_or(0) as u8
}

pub fn update(state: &mut State, msg: Msg) -> Task<Message> {
    match msg {
        Msg::Choose(pane) => popup(state, pane, PopupKind::Place),
        Msg::FollowMenu(pane) => popup(state, pane, PopupKind::Follow),
        Msg::ClosePopup => state.log_popup = None,
        Msg::OpenAt(pane, side) => {
            state.term_menu = None;
            state.log_popup = None;
            open(state, pane, side);
        }
        Msg::OpenFocused => {
            state.term_menu = None;
            let focus = state.active().focus;
            open(state, focus, pane_grid::Direction::Right);
        }
        Msg::Follow(pane, hid) => {
            state.log_popup = None;
            // A terminal another log follows already keeps its colour, so a colour still
            // means one terminal.
            let color = logs_of(state, &hid).first().map(|&(_, _, c)| c);
            if let Some(l) = state.active_mut().panes.get_mut(pane).and_then(|d| d.log_mut()) {
                l.follows = Some(hid);
                if let Some(c) = color {
                    l.color = c;
                }
            }
            save_session(state);
        }
        Msg::Show(wi, pane) => {
            if state.workspaces.get(wi).is_some_and(|ws| ws.panes.get(pane).is_some()) {
                if state.active != wi {
                    state.active = wi;
                    save_session(state);
                }
                state.workspaces[wi].focus = pane;
            }
        }
    }
    Task::none()
}

/// Whether a log is worth offering for this terminal: an agent runs there whose adapter
/// reports tool calls. Only Claude's does so far.
pub fn offered(s: &Session) -> bool {
    s.agent().is_some_and(|a| a.kind() == AgentKind::Claude)
}

/// A log on `side` of `pane` (a terminal of the active workspace), following it. A
/// terminal that has a log already gets that one shown instead of a second; one with no
/// agent that reports tool calls gets none.
fn open(state: &mut State, pane: pane_grid::Pane, side: pane_grid::Direction) {
    let Some((hid, offer)) =
        state.active().panes.get(pane).and_then(|d| Some((d.history_id.clone(), offered(d.term()?))))
    else {
        return;
    };
    if let Some(&(wi, log_pane, _)) = logs_of(state, &hid).first() {
        let _ = update(state, Msg::Show(wi, log_pane));
        return;
    }
    if !offer {
        return;
    }
    let color = free_color(state);
    let data = PaneData {
        body: PaneBody::Log(LogPane { follows: Some(hid), color }),
        name: "Activity log".to_string(),
        shell: ShellKind::PowerShell,
        history_id: new_history_id(),
    };
    // The terminal gives up room, and its PTY a size (see `suppress_reflow`).
    files_pane::suppress_reflow(state);
    place(&mut state.active_mut().panes, pane, side, data);
    save_session(state);
}

/// Put `value` in a new pane on `side` of `pane`, which keeps most of the room.
pub fn place<T>(panes: &mut pane_grid::State<T>, pane: pane_grid::Pane, side: pane_grid::Direction, value: T) -> Option<pane_grid::Pane> {
    use pane_grid::Direction;
    let axis = match side {
        Direction::Left | Direction::Right => pane_grid::Axis::Vertical,
        Direction::Up | Direction::Down => pane_grid::Axis::Horizontal,
    };
    let (new, split) = panes.split(axis, pane, value)?;
    // A split puts the new pane second; to the left or above, the two change places.
    let first = matches!(side, Direction::Left | Direction::Up);
    if first {
        panes.swap(pane, new);
    }
    panes.resize(split, if first { 0.38 } else { 0.62 });
    Some(new)
}

/// The menu row that opens a log for `pane` on the side its arrow points to.
pub fn place_row(pane: pane_grid::Pane) -> Element<'static, Message> {
    let msgs = DIRECTIONS.map(|side| Some(Message::ActivityLog(Msg::OpenAt(pane, side))));
    menu_direction_row(ICON, "Open Activity Log", msgs)
}

fn popup(state: &mut State, pane: pane_grid::Pane, kind: PopupKind) {
    let at = last_cursor();
    state.term_menu = None;
    state.log_popup = Some(Popup { pane, kind, x: at.x, y: at.y + 8.0 });
}

/// A header button's menu, under the click: the place row alone, or the terminals to
/// follow, as wide as the longest of them needs, whatever the pane's width.
pub fn popup_view(state: &State, p: &Popup) -> Element<'static, Message> {
    let close = Message::ActivityLog(Msg::ClosePopup);
    match p.kind {
        PopupKind::Place => {
            let items = column![place_row(p.pane)].padding([4, 0]);
            context_menu_card(items, 260.0, 40.0, p.x - 130.0, p.y, state.main_size, close)
        }
        PopupKind::Follow => {
            let follows = state.active().panes.get(p.pane).and_then(|d| d.log()).and_then(|l| l.follows.clone());
            let options = choices(state, state.active);
            let longest = options.iter().map(|c| c.label.chars().count()).max().unwrap_or(0);
            let width = (longest as f32 * 7.0 + 64.0).clamp(200.0, 440.0);
            let mut items = column![container(text("Follow a terminal").size(11).color(TXT_MUTED)).padding([4, 12])]
                .spacing(0)
                .padding([4, 0]);
            for c in &options {
                let current = follows.as_deref() == Some(c.hid.as_str());
                items = items.push(follow_row(p.pane, c, current));
            }
            if options.is_empty() {
                items = items.push(container(text("No terminal to follow").size(12).color(TXT_MUTED)).padding([6, 12]));
            }
            let est = 32.0 + 28.0 * options.len().max(1) as f32;
            // Opened from the header's right edge, the menu grows to the left of the click.
            context_menu_card(items, width, est, p.x - width + 24.0, p.y, state.main_size, close)
        }
    }
}

/// One terminal in the follow menu, checked when it is the one followed.
fn follow_row(pane: pane_grid::Pane, c: &Choice, current: bool) -> Element<'static, Message> {
    let mark: Element<'static, Message> =
        if current { cmdi(mdi_path::CHECK_BOLD, 13.0, AZURE) } else { Space::new(13, 13).into() };
    button(row![mark, text(c.label.clone()).size(12)].spacing(8).align_y(iced::Center))
        .on_press(Message::ActivityLog(Msg::Follow(pane, c.hid.clone())))
        .width(Length::Fill)
        .padding([6, 12])
        .style(|_t: &iced::Theme, s| {
            let hovered = matches!(s, button::Status::Hovered);
            button::Style {
                background: hovered.then_some(iced::Background::Color(AZURE)),
                text_color: if hovered { iced::Color::WHITE } else { TXT_SECONDARY },
                ..Default::default()
            }
        })
        .into()
}

// ── Pills ───────────────────────────────────────────────────────────────────────────

/// A link pill: a dot and a name in the link colour, which goes to the other pane.
fn pill(color: iced::Color, label: String, on_press: Message) -> Element<'static, Message> {
    let dot = container(Space::new(6, 6)).style(move |_: &iced::Theme| container::Style {
        background: Some(iced::Background::Color(color)),
        border: iced::Border { radius: 3.0.into(), ..Default::default() },
        ..Default::default()
    });
    button(row![dot, text(label).size(10).color(color)].spacing(4).align_y(iced::Center))
        .on_press(on_press)
        .padding([1, 7])
        .style(move |_: &iced::Theme, s| button::Style {
            background: Some(iced::Background::Color(iced::Color {
                a: if matches!(s, button::Status::Hovered) { 0.26 } else { 0.14 },
                ..color
            })),
            border: iced::Border { color: iced::Color { a: 0.55, ..color }, width: 1.0, radius: 9.0.into() },
            text_color: color,
            ..Default::default()
        })
        .into()
}

/// The pills a terminal's header shows: one per log that follows it, each going to its
/// log. None when no log follows it.
pub fn terminal_pills(state: &State, hid: &str) -> Option<Element<'static, Message>> {
    let logs = logs_of(state, hid);
    if logs.is_empty() {
        return None;
    }
    let mut r = row![].spacing(4).align_y(iced::Center);
    for (wi, pane, color) in logs {
        let name = state.workspaces[wi].panes.get(pane).map_or_else(String::new, |d| d.name.clone());
        r = r.push(pill(link_color(color), truncate_name(&name, 18), Message::ActivityLog(Msg::Show(wi, pane))));
    }
    Some(r.into())
}

/// The header button that opens a log for a terminal whose agent runs and that has none.
pub fn open_button(pane: pane_grid::Pane) -> Element<'static, Message> {
    iced::widget::tooltip(
        button(cmdi(ICON, 14.0, TXT_SECONDARY)).on_press(Message::ActivityLog(Msg::Choose(pane))).padding(2).style(
            |_t: &iced::Theme, s| button::Style {
                border: iced::Border {
                    color: if matches!(s, button::Status::Hovered) { AZURE } else { iced::Color::from_rgb8(0x2c, 0x2c, 0x2c) },
                    width: 1.0,
                    radius: 3.0.into(),
                },
                ..Default::default()
            },
        ),
        container(text("Open an activity log for this agent (Ctrl+Shift+G opens it to the right)").size(11).color(TXT_SECONDARY))
            .padding([4, 8])
            .style(|_: &iced::Theme| container::Style {
                background: Some(iced::Background::Color(iced::Color::from_rgb8(0x16, 0x1b, 0x22))),
                border: iced::Border { radius: 4.0.into(), width: 1.0, color: white_a(0.12) },
                ..Default::default()
            }),
        iced::widget::tooltip::Position::Bottom,
    )
    .into()
}

// ── The pane ────────────────────────────────────────────────────────────────────────

/// A terminal a log can follow, as the follow menu lists it.
struct Choice {
    hid: String,
    label: String,
}

/// Every terminal, agent or not, named "Terminal 2 (Claude)", with " · Workspace 3" when
/// it is in another workspace than the log.
fn choices(state: &State, log_ws: usize) -> Vec<Choice> {
    let mut out = Vec::new();
    for (wi, ws) in state.workspaces.iter().enumerate() {
        let mut panes = Vec::new();
        leaf_panes(ws.panes.layout(), &mut panes);
        for p in panes {
            let Some((d, s)) = ws.panes.get(p).and_then(|d| Some((d, d.term()?))) else { continue };
            let mut label = d.name.clone();
            if let Some(a) = s.agent() {
                label = format!("{label} ({})", a.display_name());
            }
            if wi != log_ws {
                label = format!("{label} \u{00b7} {}", ws.name);
            }
            out.push(Choice { hid: d.history_id.clone(), label });
        }
    }
    out
}

/// Pane widths under which the header gives up a part, so its pieces never overlap: the
/// centred name, then the name's icon too.
const HEADER_NAME_MIN: f32 = 320.0;
const HEADER_ICON_MIN: f32 = 240.0;

/// The log pane's header: its name in the middle like a terminal's; on the left the pill
/// of the terminal it follows; on the right the button that changes which. `width` is
/// the pane's.
pub fn header<'a>(
    state: &'a State,
    data: &'a PaneData,
    log: &LogPane,
    pane: pane_grid::Pane,
    focused: bool,
    width: f32,
    round: iced::border::Radius,
) -> Element<'a, Message> {
    let color = link_color(log.color);
    let name_color = if focused { iced::Color::from_rgb8(0x4d, 0xa6, 0xff) } else { iced::Color::from_rgb8(0x6b, 0x6b, 0x6b) };
    let mut title = row![].spacing(5).align_y(iced::Center);
    if width >= HEADER_ICON_MIN {
        title = title.push(cmdi(ICON, 12.0, name_color));
    }
    if width >= HEADER_NAME_MIN {
        title = title.push(text(data.name.clone()).size(11).color(name_color));
    }
    let center = container(title)
        .center_x(Length::Fill)
        .center_y(Length::Fill)
        .padding(iced::Padding { top: 2.0, ..Default::default() });

    let pill_chars = if width >= HEADER_NAME_MIN { 20 } else { 12 };
    let followed = log.follows.as_deref().and_then(|hid| terminal_by_hid(state, hid));
    let left: Element<'a, Message> = match followed {
        Some((wi, p, d)) => pill(color, truncate_name(&d.name, pill_chars), Message::ActivityLog(Msg::Show(wi, p))),
        None => text("Not following").size(10).color(TXT_MUTED).into(),
    };
    let sides = container(row![left, horizontal_space(), follow_button(pane)].align_y(iced::Center))
        .center_y(Length::Fill)
        .padding(iced::Padding { top: 2.0, right: 6.0, bottom: 0.0, left: 6.0 });
    container(iced::widget::stack![center, sides])
        .width(Length::Fill)
        .height(Length::Fixed(34.0))
        .style(move |_t: &iced::Theme| container::Style {
            background: Some(iced::Background::Color(iced::Color::from_rgb8(0x18, 0x18, 0x18))),
            border: iced::Border { radius: round, ..Default::default() },
            ..Default::default()
        })
        .into()
}

/// The header button that opens the follow menu: a link and a chevron.
fn follow_button(pane: pane_grid::Pane) -> Element<'static, Message> {
    let content = row![cmdi(mdi_path::LINK_VARIANT, 12.0, TXT_SECONDARY), cmdi(mdi_path::CHEVRON_DOWN, 12.0, TXT_MUTED)]
        .spacing(4)
        .align_y(iced::Center);
    button(content)
        .on_press(Message::ActivityLog(Msg::FollowMenu(pane)))
        .padding([2, 5])
        .style(|_t: &iced::Theme, s| button::Style {
            border: iced::Border {
                color: if matches!(s, button::Status::Hovered) { AZURE } else { iced::Color::from_rgb8(0x2c, 0x2c, 0x2c) },
                width: 1.0,
                radius: 3.0.into(),
            },
            ..Default::default()
        })
        .into()
}

/// The log pane's body under its header: the lines, newest at the bottom and kept in view
/// as they arrive, and a status line under them.
pub fn body<'a>(state: &'a State, log: &LogPane) -> Element<'a, Message> {
    let followed = log.follows.as_deref().and_then(|hid| terminal_by_hid(state, hid)).and_then(|(_, _, d)| d.term());
    let Some(session) = followed else {
        return container(text("Choose a terminal to follow with the picker above.").size(11).font(MONO).color(TXT_MUTED))
            .center(Length::Fill)
            .into();
    };
    let board = session.activity();
    let now = now_ms();
    let offset = local_offset_secs();
    let lines: Element<'a, Message> = if board.lines.is_empty() {
        text("Waiting for the agent's first tool call.").size(TEXT_SIZE).font(MONO).color(TXT_MUTED).into()
    } else {
        column(board.lines.iter().map(|l| line_view(l, now, offset))).into()
    };
    // Anchored at the end, the offset counts from the newest line: a log at rest sits
    // there and stays there as lines arrive. The anchor belongs to the scrollbar, which
    // `direction` replaces whole, so it is set on the scrollbar given to it.
    let scrollbar = thin_scrollbar().anchor(scrollable::Anchor::End);
    let scroll = scrollable(container(lines).padding([6, 10]).width(Length::Fill))
        .width(Length::Fill)
        .height(Length::Fill)
        .direction(scrollable::Direction::Vertical(scrollbar))
        .style(thin_scrollbar_style);
    column![scroll, hline(), status_line(session, &board)].width(Length::Fill).height(Length::Fill).into()
}

/// What the agent is doing now, like a shell's prompt line: its state, what runs, how much
/// it has done in this conversation.
fn status_line(session: &Session, board: &Board) -> Element<'static, Message> {
    let name = session.agent_kind().map_or("agent", |k| k.agent().display_name()).to_lowercase();
    let (dot, state) = if !session.agent_running() {
        (TXT_MUTED, "not running")
    } else {
        match session.agent_status().lifecycle {
            Lifecycle::Working => (WORKING, "working"),
            Lifecycle::Attention => (AMBER, "needs you"),
            _ => (TXT_MUTED, "idle"),
        }
    };
    let mut parts = vec![state.to_string()];
    let running = board.running();
    if running > 0 {
        parts.push(format!("{running} running"));
    }
    match board.subagents.len() {
        0 => {}
        1 => parts.push("1 sub-agent".to_string()),
        n => parts.push(format!("{n} sub-agents")),
    }
    parts.push(if board.calls == 1 { "1 call".to_string() } else { format!("{} calls", board.calls) });
    let mut spans = Vec::from(icon(glyph::DOT, dot));
    spans.push(sp(format!("{name} "), TXT_PRIMARY));
    spans.push(sp(parts.join(" \u{00b7} "), TXT_MUTED));
    container(rich_text(spans).size(11).font(MONO).wrapping(Wrapping::None))
        .padding([4, 10])
        .width(Length::Fill)
        .height(Length::Fixed(24.0))
        .clip(true)
        .into()
}

/// A span of a log line. Its link type is the app's message, which none of them sends.
type Piece = Span<'static, Message, iced::Font>;

fn sp(content: impl Into<String>, color: iced::Color) -> Piece {
    span(content.into()).color(color)
}

/// An icon and the space after it. The space is the line's own font: the icon font's is
/// narrower, and the columns after it would not line up.
fn icon(glyph: char, color: iced::Color) -> [Piece; 2] {
    [sp(glyph.to_string(), color).font(ICONS), sp(" ", color)]
}

/// One line: what happened, left; how long it took, right. Each side is one rich text,
/// so a long log stays cheap to lay out.
fn line_view(line: &Line, now: u64, offset: i64) -> Element<'static, Message> {
    let (at, left, right) = match line {
        Line::Call(c) => (c.started_ms, call_spans(c), call_time(c, now)),
        Line::Mark { mark, at_ms } => (*at_ms, mark_spans(*mark), Vec::new()),
    };
    let mut spans = vec![sp(format!("{} ", clock(at, offset)), TXT_MUTED)];
    spans.extend(left);
    let left = container(rich_text(spans).size(TEXT_SIZE).font(MONO).wrapping(Wrapping::None)).width(Length::Fill).clip(true);
    let mut r = row![left].align_y(iced::Center).height(Length::Fixed(LINE_H));
    if !right.is_empty() {
        r = r.push(rich_text(right).size(TEXT_SIZE).font(MONO).wrapping(Wrapping::None));
    }
    r.into()
}

/// A call's icon, verb and label. A sub-agent's calls hang under a guide in the agents'
/// colour, as its own thread of work.
fn call_spans(c: &Call) -> Vec<Piece> {
    let color = category_color(c.category);
    let mut out = Vec::new();
    if c.sub {
        out.push(sp("\u{2502} ", iced::Color { a: 0.6, ..category_color(Category::Agents) }));
    }
    out.extend(icon(call_icon(c), color));
    out.push(sp(format!("{:<VERB_W$}", c.verb), color));
    let label_color = match c.status {
        Status::Running => TXT_PRIMARY,
        Status::Failed => FAILED,
        Status::Ok | Status::Stopped => TXT_SECONDARY,
    };
    out.push(sp(c.label.clone(), label_color));
    out
}

/// How long a call took, or has taken so far, with a mark for one still running, failed
/// or stopped.
fn call_time(c: &Call, now: u64) -> Vec<Piece> {
    let took = format_duration(c.ended_ms.unwrap_or(now).saturating_sub(c.started_ms));
    let (mark, color) = match c.status {
        Status::Running => (Some(glyph::HOURGLASS), category_color(c.category)),
        Status::Failed => (Some(glyph::CROSS), FAILED),
        Status::Stopped => (Some(glyph::STOP), TXT_MUTED),
        Status::Ok => (None, TXT_MUTED),
    };
    let mut out = Vec::new();
    if let Some(m) = mark {
        out.extend(icon(m, color));
    }
    out.push(sp(took, color));
    out
}

fn mark_spans(mark: Mark) -> Vec<Piece> {
    let agents = category_color(Category::Agents);
    let (glyph, color, verb, label) = match mark {
        Mark::Prompt => (glyph::PROMPT, TXT_PRIMARY, "prompt", String::new()),
        Mark::Report => (glyph::REPLY, agents, "report", "a sub-agent reported back".to_string()),
        Mark::Done { waiting: 0, took_ms } => {
            (glyph::CHECK, DONE, "done", took_ms.map_or_else(String::new, |ms| format!("in {}", format_duration(ms))))
        }
        Mark::Done { waiting, .. } => (
            glyph::HOURGLASS,
            agents,
            "paused",
            format!("waiting on {waiting} sub-agent{}", if waiting == 1 { "" } else { "s" }),
        ),
        Mark::Interrupted => (glyph::STOP, AMBER, "stopped", "interrupted".to_string()),
        Mark::Conversation => (glyph::COMMENT, TXT_MUTED, "session", "new conversation".to_string()),
    };
    let mut out = Vec::from(icon(glyph, color));
    out.push(sp(format!("{verb:<VERB_W$}"), color));
    out.push(sp(label, TXT_SECONDARY));
    out
}

fn call_icon(c: &Call) -> char {
    use glyph::*;
    match (c.category, c.verb.as_str()) {
        (Category::Memory, _) => BRAIN,
        (_, "read") => FILE,
        (_, "write" | "edit") => PENCIL,
        (_, "grep" | "glob" | "ls" | "search" | "tools") => SEARCH,
        (_, "lsp") => CODE,
        (_, "worktree") => FORK,
        (_, "bash" | "pwsh") => command_icon(&c.label, c.category),
        (_, "output") => TERMINAL,
        (_, "kill" | "stop") => STOP,
        (_, "monitor") => EYE,
        (_, "fetch") => GLOBE,
        (_, "artifact") => BRUSH,
        (Category::Browser, _) => CHROME,
        (_, "mcp") => PLUG,
        (_, "agent") => ROBOT,
        (_, "handback") => REPLY,
        (_, "message") => ENVELOPE,
        (_, "agents") => USERS,
        (_, "schedule") => CLOCK,
        (_, "workflow") => SITEMAP,
        (_, "skill") => MAGIC,
        (_, "command") => BOLT,
        (_, "ask") => QUESTION,
        (_, "plan") => MAP,
        (_, "todo") => LIST,
        (_, "notify") => BELL,
        (Category::You, _) => USER,
        _ => WRENCH,
    }
}

/// A shell line's icon, by the command that named it.
fn command_icon(label: &str, category: Category) -> char {
    use glyph::*;
    match label.split_whitespace().next().unwrap_or("") {
        "git" => GIT,
        "gh" => GITHUB,
        "cargo" | "rustc" | "rustup" => RUST,
        "npm" | "npx" | "pnpm" | "pnpx" | "yarn" | "bun" | "bunx" | "node" | "deno" => NODE,
        "python" | "python3" | "pip" | "pip3" | "uv" | "uvx" | "poetry" | "pipx" => PYTHON,
        "docker" | "podman" => DOCKER,
        "rm" | "remove-item" => TRASH,
        "ls" | "find" | "fd" | "tree" | "dir" | "get-childitem" | "gci" => FOLDER,
        "ssh" | "scp" | "sftp" | "rsync" => SERVER,
        _ if category == Category::Web => DOWNLOAD,
        _ => TERMINAL,
    }
}

/// `HH:MM:SS` of a moment in milliseconds since the epoch, `offset` seconds from UTC.
fn clock(ms: u64, offset: i64) -> String {
    let s = ((ms / 1000) as i64 + offset).rem_euclid(86_400);
    format!("{:02}:{:02}:{:02}", s / 3600, (s / 60) % 60, s % 60)
}

/// The local time zone's offset from UTC now, in seconds.
#[cfg(unix)]
// `tm_gmtoff` is a `c_long`: i64 here, i32 on 32-bit targets, where the conversion counts.
#[allow(clippy::useless_conversion)]
fn local_offset_secs() -> i64 {
    // SAFETY: `time` with a null pointer only returns; `localtime_r` writes the struct it
    // is given and keeps nothing.
    unsafe {
        let now = libc::time(std::ptr::null_mut());
        let mut tm: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut tm).is_null() {
            return 0;
        }
        i64::from(tm.tm_gmtoff)
    }
}

/// The local time zone's offset from UTC now, in seconds, to the minute: the local and
/// the UTC wall clock read side by side.
#[cfg(windows)]
fn local_offset_secs() -> i64 {
    use windows::Win32::System::SystemInformation::{GetLocalTime, GetSystemTime};
    // SAFETY: both only return the clock.
    let (local, utc) = unsafe { (GetLocalTime(), GetSystemTime()) };
    let minutes = |h: u16, m: u16| h as i64 * 60 + m as i64;
    let mut d = minutes(local.wHour, local.wMinute) - minutes(utc.wHour, utc.wMinute);
    // Read either side of midnight, the two clocks are on different days.
    if d > 14 * 60 {
        d -= 24 * 60;
    } else if d < -12 * 60 {
        d += 24 * 60;
    }
    d * 60
}

#[cfg(not(any(unix, windows)))]
fn local_offset_secs() -> i64 {
    0
}
