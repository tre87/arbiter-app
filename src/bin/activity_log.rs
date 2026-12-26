//! The activity log: a pane that lists what one terminal's agent does, a line per tool
//! call the way a terminal would print it: the time, an icon and a verb in the colour of
//! the kind of work, what the call was about, its place on its turn's timeline, and how
//! long it took. A prompt, a turn's end, a sub-agent starting, a question or permission
//! the agent waited on, a while spent thinking, and a new conversation are lines of their
//! own. The model is `arbiter_native::activity`, fed by the agent's hooks.
//!
//! A prompt that follows finished work clears the log for its own lines: the work just
//! finished folds to its prompt line, and older prompts are one recap line each.
//!
//! A log follows a terminal by `PaneData::history_id`, so it keeps following across a
//! reconnect, a shell switch and every new conversation in that terminal. The two share a
//! colour, shown as a pill in each header: with several agents and several logs it is
//! plain which log is whose, and a click on either pill goes to the other pane.
//!
//! It asks for no clock of its own: a line arrives with a hook event (`agent_watch` wakes
//! the UI), and a running call's time, its bar and its spinner move only with the tick a
//! working agent already has.

use arbiter_native::activity::{
    format_duration, Answer, Ask, Board, Call, Category, Line, Mark, Pending, Shape, Status, Tally, PACE_MINUTES,
};
use iced::advanced::layout as alayout;
use iced::advanced::renderer as arenderer;
use iced::advanced::widget::{self as awidget, Widget};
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
    /// The one kind of line it shows, or None for all of them.
    filter: Option<Filter>,
    /// The turns of the work under way folded to their prompt line by hand, by
    /// `Mark::Prompt` number. Numbers are the followed terminal's, so choosing another
    /// terminal empties this and `opened`.
    folded: Vec<u32>,
    /// The turns of the work before it unfolded by hand: those are folded otherwise.
    opened: Vec<u32>,
}

impl LogPane {
    pub fn new(follows: Option<String>, color: u8) -> Self {
        LogPane { follows, color, filter: None, folded: Vec::new(), opened: Vec::new() }
    }

    fn is_folded(&self, turn: u32, earlier: bool) -> bool {
        if earlier { !self.opened.contains(&turn) } else { self.folded.contains(&turn) }
    }

    /// Whether the filter lets `line` through. A prompt, a turn's end and the like always
    /// show: they are what the lines are read by.
    fn shows(&self, line: &Line) -> bool {
        match (self.filter, line) {
            (None, _) | (_, Line::Mark { .. } | Line::Recap { .. }) => true,
            (Some(f), Line::Call(c)) => f == Filter::Kind(c.category),
            (Some(f), Line::Pending(_)) => f == Filter::Pending,
            (Some(_), Line::Thought { .. }) => false,
            (Some(f), Line::Thread { .. }) => f == Filter::Kind(Category::Agents),
        }
    }
}

/// What a log can be narrowed to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    Kind(Category),
    /// Questions and permissions the agent waited on.
    Pending,
}

impl Filter {
    fn name(self) -> &'static str {
        match self {
            Filter::Kind(c) => c.name(),
            Filter::Pending => "Pending",
        }
    }

    fn color(self) -> iced::Color {
        match self {
            Filter::Kind(c) => category_color(c),
            Filter::Pending => AMBER,
        }
    }
}

/// A small menu a header button opens at the click: where a terminal's log opens, or
/// what a log shows and which terminal it follows.
pub struct Popup {
    pane: pane_grid::Pane,
    kind: PopupKind,
    x: f32,
    y: f32,
}

enum PopupKind {
    /// For a terminal pane: the side its log opens on.
    Place,
    /// For a log pane: its filter and the terminal it follows, side by side.
    Menu,
}

#[derive(Debug, Clone)]
pub enum Msg {
    /// Ask where to open a log for this terminal pane (its header button).
    Choose(pane_grid::Pane),
    /// Open this log pane's menu: what it shows, which terminal it follows.
    Menu(pane_grid::Pane),
    ClosePopup,
    /// Open a log on that side of this terminal pane of the active workspace, or show
    /// the one it has.
    OpenAt(pane_grid::Pane, pane_grid::Direction),
    /// Open a log to the right of the focused pane, or show its log (the shortcut, the
    /// context menu once one is open).
    OpenFocused,
    /// Make this log pane follow the terminal with that `history_id`.
    Follow(pane_grid::Pane, String),
    /// Show only this kind of line in this log pane, or everything.
    SetFilter(pane_grid::Pane, Option<Filter>),
    /// Fold or unfold this log pane's turn with that number; true for a turn of the work
    /// before the one under way.
    Fold(pane_grid::Pane, u32, bool),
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

/// A sub-agent thread's colour, by its slot: shades of the agents' violet, so a thread
/// still reads as agent work, apart enough to tell two side by side.
const THREAD_COLORS: [iced::Color; 4] = [
    rgb(0xa3, 0x71, 0xf7), // violet, the agents' own
    rgb(0xe8, 0x79, 0xf9), // orchid
    rgb(0x7c, 0x8c, 0xff), // periwinkle
    rgb(0xd2, 0xa8, 0xff), // lavender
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
/// The timeline column: its width, the height of a bar in it, and the room either side.
const BAR_W: f32 = 72.0;
const BAR_H: f32 = 6.0;
const BAR_PAD: f32 = 8.0;
/// The time column, right-aligned: room for `⠋ 10m05s` in the 12 px mono font.
const TIME_W: f32 = 60.0;
/// Pane widths under which the timeline column, then the sparkline, are left out.
const BARS_MIN: f32 = 380.0;
const SPARK_MIN: f32 = 260.0;
/// The spinner beside a running call, and how long each frame shows. It moves only with
/// the redraws a working agent's tick already makes.
const SPINNER: [char; 10] = ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'];
const SPIN_MS: u64 = 90;
/// The sparkline's levels.
const BLOCKS: [char; 8] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇', '█'];

// Nerd Font codepoints (Font Awesome, Devicons, Material Design ranges), each checked
// present in the bundled font.
mod glyph {
    pub const USER: char = '\u{F007}';
    pub const PROMPT: char = '\u{F054}';
    pub const CARET_RIGHT: char = '\u{F0DA}';
    pub const CARET_DOWN: char = '\u{F0D7}';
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
    pub const HAND: char = '\u{F256}';
    pub const MAP: char = '\u{F279}';
    pub const LIST: char = '\u{F0CA}';
    pub const BELL: char = '\u{F0F3}';
    pub const BRAIN: char = '\u{F09D1}';
    pub const LIGHTBULB: char = '\u{F0EB}';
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

fn thread_color(slot: u8) -> iced::Color {
    THREAD_COLORS[slot as usize % THREAD_COLORS.len()]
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
        Msg::Menu(pane) => popup(state, pane, PopupKind::Menu),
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
                if l.follows.as_deref() != Some(hid.as_str()) {
                    l.folded.clear();
                    l.opened.clear();
                }
                l.follows = Some(hid);
                if let Some(c) = color {
                    l.color = c;
                }
            }
            save_session(state);
        }
        Msg::SetFilter(pane, filter) => {
            state.log_popup = None;
            if let Some(l) = state.active_mut().panes.get_mut(pane).and_then(|d| d.log_mut()) {
                l.filter = filter;
            }
        }
        Msg::Fold(pane, turn, earlier) => {
            if let Some(l) = state.active_mut().panes.get_mut(pane).and_then(|d| d.log_mut()) {
                let by_hand = if earlier { &mut l.opened } else { &mut l.folded };
                match by_hand.iter().position(|&t| t == turn) {
                    Some(i) => {
                        by_hand.remove(i);
                    }
                    None => by_hand.push(turn),
                }
            }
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
        body: PaneBody::Log(LogPane::new(Some(hid), color)),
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

/// The filter column's width.
const SHOW_W: f32 = 170.0;

/// A header button's menu, under the click: the place row alone, or a log's filters with
/// the terminals it can follow beside them, the second column as wide as its longest
/// entry needs, whatever the pane's width.
pub fn popup_view(state: &State, p: &Popup) -> Element<'static, Message> {
    let close = Message::ActivityLog(Msg::ClosePopup);
    match p.kind {
        PopupKind::Place => {
            let items = column![place_row(p.pane)].padding([4, 0]);
            context_menu_card(items, 260.0, 40.0, p.x - 130.0, p.y, state.main_size, close)
        }
        PopupKind::Menu => {
            let log = state.active().panes.get(p.pane).and_then(|d| d.log());
            let follows = log.and_then(|l| l.follows.clone());
            let filter = log.and_then(|l| l.filter);
            let board = follows
                .as_deref()
                .and_then(|hid| terminal_by_hid(state, hid))
                .and_then(|(_, _, d)| d.term())
                .map(|s| s.activity());

            let mut show = column![menu_heading("Show")];
            let (counts, pending) = board.as_ref().map_or(([0u32; Category::ALL.len()], 0), counts);
            let total = counts.iter().sum::<u32>() + pending;
            show = show.push(filter_row(p.pane, None, "Everything", None, total, filter.is_none()));
            for c in Category::ALL {
                let n = counts[c.index()];
                if n > 0 || filter == Some(Filter::Kind(c)) {
                    let f = Filter::Kind(c);
                    show = show.push(filter_row(p.pane, Some(f), f.name(), Some(f.color()), n, filter == Some(f)));
                }
            }
            if pending > 0 || filter == Some(Filter::Pending) {
                let f = Filter::Pending;
                show = show.push(filter_row(p.pane, Some(f), f.name(), Some(f.color()), pending, filter == Some(f)));
            }
            let show_rows = 1 + Category::ALL.iter().filter(|c| counts[c.index()] > 0).count() + usize::from(pending > 0);

            let options = choices(state);
            let longest = options.iter().map(|c| c.label.chars().count()).max().unwrap_or(0);
            let follow_w = (longest as f32 * 7.0 + 64.0).clamp(200.0, 440.0);
            let mut follow = column![menu_heading("Follow")];
            for c in &options {
                let current = follows.as_deref() == Some(c.hid.as_str());
                follow = follow.push(follow_row(p.pane, c, current));
            }
            if options.is_empty() {
                follow = follow.push(container(text("No Claude in this workspace").size(12).color(TXT_MUTED)).padding([6, 12]));
            }
            let cols = row![show.width(Length::Fixed(SHOW_W)), Space::with_width(1), follow.width(Length::Fixed(follow_w))];
            // A layer over the columns, which size the stack, so the rule is as tall as
            // the taller one. In the row itself a Fill height made the menu fill the window.
            let rule = container(Space::new(1, 1)).width(Length::Fixed(1.0)).height(Length::Fill).style(|_: &iced::Theme| {
                container::Style { background: Some(iced::Background::Color(white_a(0.08))), ..Default::default() }
            });
            let divider = container(rule).padding(iced::Padding { left: SHOW_W, ..Default::default() });
            let width = SHOW_W + 1.0 + follow_w;
            let items = column![iced::widget::stack![cols, divider]].padding([4, 0]);
            let est = 32.0 + 28.0 * show_rows.max(options.len().max(1)) as f32;
            // Opened from the header's right edge, the menu grows to the left of the click.
            context_menu_card(items, width, est, p.x - width + 24.0, p.y, state.main_size, close)
        }
    }
}

/// Calls in the log by kind of work, and its pending lines: what the filter menu counts.
fn counts(board: &Board) -> ([u32; Category::ALL.len()], u32) {
    let mut by_kind = [0u32; Category::ALL.len()];
    let mut pending = 0;
    for line in &board.lines {
        match line {
            Line::Call(c) => by_kind[c.category.index()] += 1,
            Line::Pending(_) => pending += 1,
            _ => {}
        }
    }
    (by_kind, pending)
}

fn menu_heading(label: &'static str) -> Element<'static, Message> {
    container(text(label).size(11).color(TXT_MUTED)).padding([4, 12]).into()
}

/// A menu entry with a check when it is the current choice.
fn menu_entry(content: Element<'static, Message>, current: bool, msg: Message) -> Element<'static, Message> {
    let mark: Element<'static, Message> =
        if current { cmdi(mdi_path::CHECK_BOLD, 13.0, AZURE) } else { Space::new(13, 13).into() };
    button(row![mark, content].spacing(8).align_y(iced::Center))
        .on_press(msg)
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

/// One filter in the menu: a swatch in its colour, its name and how many lines it has.
fn filter_row(
    pane: pane_grid::Pane,
    filter: Option<Filter>,
    label: &'static str,
    color: Option<iced::Color>,
    count: u32,
    current: bool,
) -> Element<'static, Message> {
    let swatch: Element<'static, Message> = match color {
        Some(c) => container(Space::new(8, 8))
            .style(move |_: &iced::Theme| container::Style {
                background: Some(iced::Background::Color(c)),
                border: iced::Border { radius: 2.0.into(), ..Default::default() },
                ..Default::default()
            })
            .into(),
        None => Space::new(8, 8).into(),
    };
    let content = row![swatch, text(label).size(12), horizontal_space(), text(count.to_string()).size(11).font(MONO)]
        .spacing(8)
        .align_y(iced::Center);
    menu_entry(content.into(), current, Message::ActivityLog(Msg::SetFilter(pane, filter)))
}

/// One terminal in the menu, checked when it is the one followed.
fn follow_row(pane: pane_grid::Pane, c: &Choice, current: bool) -> Element<'static, Message> {
    menu_entry(text(c.label.clone()).size(12).into(), current, Message::ActivityLog(Msg::Follow(pane, c.hid.clone())))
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

/// A header button's tooltip, in the app's tooltip style.
fn tip<'a>(content: impl Into<Element<'a, Message>>, label: &'static str) -> Element<'a, Message> {
    iced::widget::tooltip(
        content,
        container(text(label).size(11).color(TXT_SECONDARY)).padding([4, 8]).style(|_: &iced::Theme| container::Style {
            background: Some(iced::Background::Color(iced::Color::from_rgb8(0x16, 0x1b, 0x22))),
            border: iced::Border { radius: 4.0.into(), width: 1.0, color: white_a(0.12) },
            ..Default::default()
        }),
        iced::widget::tooltip::Position::Bottom,
    )
    .into()
}

fn header_button_style(_t: &iced::Theme, s: button::Status) -> button::Style {
    button::Style {
        border: iced::Border {
            color: if matches!(s, button::Status::Hovered) { AZURE } else { iced::Color::from_rgb8(0x2c, 0x2c, 0x2c) },
            width: 1.0,
            radius: 3.0.into(),
        },
        ..Default::default()
    }
}

/// The header button that opens a log for a terminal whose agent runs and that has none.
pub fn open_button(pane: pane_grid::Pane) -> Element<'static, Message> {
    tip(
        button(cmdi(ICON, 14.0, TXT_SECONDARY)).on_press(Message::ActivityLog(Msg::Choose(pane))).padding(2).style(header_button_style),
        "Open an activity log for this agent (Ctrl+Shift+G opens it to the right)",
    )
}

// ── The pane ────────────────────────────────────────────────────────────────────────

/// A terminal a log can follow, as the menu lists it.
struct Choice {
    hid: String,
    label: String,
}

/// The terminals of the workspace on screen, the log's own, whose agent has a log to
/// follow (`offered`), in layout order.
fn choices(state: &State) -> Vec<Choice> {
    let ws = state.active();
    let mut panes = Vec::new();
    leaf_panes(ws.panes.layout(), &mut panes);
    panes
        .into_iter()
        .filter_map(|p| ws.panes.get(p))
        .filter(|d| d.term().is_some_and(offered))
        .map(|d| Choice { hid: d.history_id.clone(), label: d.name.clone() })
        .collect()
}

/// Pane widths under which the header gives up a part, so its pieces never overlap: the
/// centred name, then the name's icon too.
const HEADER_NAME_MIN: f32 = 320.0;
const HEADER_ICON_MIN: f32 = 240.0;

/// The log pane's header: its name in the middle like a terminal's; on the left the pill
/// of the terminal it follows; on the right the button of its menu. `width` is the
/// pane's.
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
    let sides = container(row![left, horizontal_space(), menu_button(pane, log.filter)].align_y(iced::Center))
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

/// The header button of the log's menu: sliders and a chevron, or the filter's name in
/// its colour while one is set.
fn menu_button(pane: pane_grid::Pane, filter: Option<Filter>) -> Element<'static, Message> {
    let lead: Element<'static, Message> = match filter {
        Some(f) => text(f.name()).size(10).color(f.color()).into(),
        None => cmdi(mdi_path::TUNE, 12.0, TXT_SECONDARY),
    };
    let content = row![lead, cmdi(mdi_path::CHEVRON_DOWN, 12.0, TXT_MUTED)].spacing(4).align_y(iced::Center);
    tip(
        button(content).on_press(Message::ActivityLog(Msg::Menu(pane))).padding([2, 5]).style(header_button_style),
        "What the log shows, and the terminal it follows",
    )
}

/// What every line of one drawing shares.
struct Ctx {
    pane: pane_grid::Pane,
    now: u64,
    /// The local time zone's offset from UTC, in seconds.
    offset: i64,
    /// Whether the pane is wide enough for the timeline column.
    bars: bool,
}

/// The log pane's body under its header: the lines, newest at the bottom and kept in view
/// as they arrive, and a status line under them. `width` is the pane's.
pub fn body<'a>(state: &'a State, log: &LogPane, pane: pane_grid::Pane, width: f32) -> Element<'a, Message> {
    let followed = log.follows.as_deref().and_then(|hid| terminal_by_hid(state, hid)).and_then(|(_, _, d)| d.term());
    let Some(session) = followed else {
        return container(text("Choose a terminal to follow with the menu above.").size(11).font(MONO).color(TXT_MUTED))
            .center(Length::Fill)
            .into();
    };
    let mut board = session.activity();
    let ctx = Ctx { pane, now: now_ms(), offset: local_offset_secs(), bars: width >= BARS_MIN };
    // Only while the agent works, which is also when a tick runs to move its time.
    if session.agent_running() && matches!(session.agent_status().lifecycle, Lifecycle::Working) {
        board.add_thinking(ctx.now);
    }
    let lines: Element<'a, Message> = if board.lines.is_empty() {
        text("Waiting for the agent's first tool call.").size(TEXT_SIZE).font(MONO).color(TXT_MUTED).into()
    } else {
        column(line_views(&board, log, &ctx)).into()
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
    column![scroll, hline(), status_line(session, &board, ctx.now, width >= SPARK_MIN)]
        .width(Length::Fill)
        .height(Length::Fill)
        .into()
}

/// The lines to draw: a folded turn as its prompt line alone, the filter applied.
fn line_views(board: &Board, log: &LogPane, ctx: &Ctx) -> Vec<Element<'static, Message>> {
    let shapes = board.shape(ctx.now);
    let mut out = Vec::new();
    let mut i = 0;
    while i < board.lines.len() {
        let line = &board.lines[i];
        if let Line::Mark { mark: Mark::Prompt(turn), at_ms } = line {
            let earlier = *turn < board.job;
            let folded = shapes[i].tally.is_some() && log.is_folded(*turn, earlier);
            let fold = Message::ActivityLog(Msg::Fold(ctx.pane, *turn, earlier));
            out.push(prompt_view(*at_ms, shapes[i].tally, folded, fold, ctx));
            i += 1;
            if folded {
                while i < board.lines.len()
                    && !matches!(board.lines[i], Line::Mark { mark: Mark::Prompt(_) | Mark::Conversation, .. })
                {
                    i += 1;
                }
            }
            continue;
        }
        if log.shows(line) {
            // A call waiting on the user's answer has not started, and no tick moves its
            // time while the agent waits: an hourglass says so, where a count would stop.
            let asked = matches!(line, Line::Call(c) if c.status == Status::Running && board.asking_about(&c.id));
            out.push(line_view(line, shapes[i], asked, ctx));
        }
        i += 1;
    }
    out
}

/// What the agent is doing now, like a shell's prompt line: its state and how much it
/// has done in this conversation, with its pace over the last minutes on the right.
fn status_line(session: &Session, board: &Board, now: u64, spark: bool) -> Element<'static, Message> {
    let (dot, state) = if !session.agent_running() {
        (TXT_MUTED, "not running")
    } else {
        match session.agent_status().lifecycle {
            Lifecycle::Working => (WORKING, "working"),
            Lifecycle::Attention => (AMBER, "pending"),
            _ => (TXT_MUTED, "idle"),
        }
    };
    let calls = if board.calls == 1 { "1 call".to_string() } else { format!("{} calls", board.calls) };
    let mut spans = Vec::from(icon(glyph::DOT, dot));
    spans.push(sp(state, TXT_PRIMARY));
    spans.push(sp(format!(" \u{00b7} {calls}"), TXT_MUTED));
    let left = container(rich_text(spans).size(11).font(MONO).wrapping(Wrapping::None)).width(Length::Fill).clip(true);
    let mut r = row![left].align_y(iced::Center);
    if spark {
        r = r.push(tip(rich_text(sparkline(board, now)).size(11).font(MONO).wrapping(Wrapping::None), "Calls per minute, last 12 minutes"));
    }
    container(r).padding([4, 10]).width(Length::Fill).height(Length::Fixed(24.0)).clip(true).into()
}

/// Calls per minute over the last `PACE_MINUTES`, oldest first, as block characters: a
/// minute with none is the lowest block, dimmed.
fn sparkline(board: &Board, now: u64) -> Vec<Piece> {
    let mut bins = [0u32; PACE_MINUTES];
    for at in &board.starts {
        let age = (now.saturating_sub(*at) / 60_000) as usize;
        if age < PACE_MINUTES {
            bins[PACE_MINUTES - 1 - age] += 1;
        }
    }
    let max = bins.iter().copied().max().unwrap_or(0).max(1) as f32;
    bins.iter()
        .map(|&n| {
            if n == 0 {
                sp(BLOCKS[0].to_string(), white_a(0.18))
            } else {
                let level = ((n as f32 / max) * (BLOCKS.len() - 1) as f32).ceil().clamp(1.0, (BLOCKS.len() - 1) as f32);
                sp(BLOCKS[level as usize].to_string(), WORKING)
            }
        })
        .collect()
}

/// A span of a log line. Its link type is the app's message: a file name opens the file,
/// a prompt line folds its turn.
type Piece = Span<'static, Message, iced::Font>;

fn sp(content: impl Into<String>, color: iced::Color) -> Piece {
    span(content.into()).color(color)
}

/// An icon and the space after it. The space is the line's own font: the icon font's is
/// narrower, and the columns after it would not line up.
fn icon(glyph: char, color: iced::Color) -> [Piece; 2] {
    [sp(glyph.to_string(), color).font(ICONS), sp(" ", color)]
}

fn clock_span(at: u64, ctx: &Ctx) -> Piece {
    sp(format!("{} ", clock(at, ctx.offset)), TXT_MUTED)
}

/// One line laid out in its columns: what happened, left; its place on its turn's
/// timeline; how long it took, right. Each side is one rich text, so a long log stays
/// cheap to lay out. A line with neither of the last two gives the left all the room.
fn row_view(left: Vec<Piece>, bar: Option<Strip>, right: Option<Vec<Piece>>, ctx: &Ctx) -> Element<'static, Message> {
    let left = container(rich_text(left).size(TEXT_SIZE).font(MONO).wrapping(Wrapping::None)).width(Length::Fill).clip(true);
    let mut r = row![left].align_y(iced::Center).height(Length::Fixed(LINE_H));
    let has_bar = ctx.bars && bar.is_some();
    if ctx.bars && (bar.is_some() || right.is_some()) {
        let cell: Element<'static, Message> = match bar {
            Some(b) => b.into(),
            None => Space::new(BAR_W, LINE_H).into(),
        };
        r = r.push(container(cell).padding([0.0, BAR_PAD]));
    }
    match right {
        Some(spans) => {
            r = r.push(
                rich_text(spans)
                    .size(TEXT_SIZE)
                    .font(MONO)
                    .wrapping(Wrapping::None)
                    .width(Length::Fixed(TIME_W))
                    .align_x(iced::alignment::Horizontal::Right),
            )
        }
        None if has_bar => r = r.push(Space::new(TIME_W, LINE_H)),
        None => {}
    }
    r.into()
}

fn line_view(line: &Line, shape: Shape, asked: bool, ctx: &Ctx) -> Element<'static, Message> {
    match line {
        Line::Call(c) => {
            let mut left = vec![clock_span(c.started_ms, ctx)];
            left.extend(call_spans(c));
            // A call that waited for approval ran at the end of its line, not the start:
            // its end less Claude's own duration, which leaves the wait out.
            let took = c.duration(ctx.now);
            let ran = c.ended_ms.map_or(c.started_ms, |end| end.saturating_sub(took).max(c.started_ms));
            let bar = shape.timeline.map(|t| Strip::span(t, ran, took, category_color(c.category)));
            let right = if asked { icon(glyph::HOURGLASS, TXT_MUTED)[..1].to_vec() } else { call_time(c, ctx.now) };
            row_view(left, bar, Some(right), ctx)
        }
        Line::Pending(p) => {
            let mut left = vec![clock_span(p.started_ms, ctx)];
            left.extend(pending_spans(p));
            let bar = shape.timeline.map(|t| Strip::span(t, p.started_ms, p.duration(ctx.now), AMBER));
            let right = match p.waited_ms {
                Some(ms) => vec![sp(format_duration(ms), TXT_MUTED)],
                None => vec![sp("waiting", AMBER)],
            };
            row_view(left, bar, Some(right), ctx)
        }
        Line::Thread { slot, name, .. } => {
            let color = thread_color(*slot);
            let mut left = vec![sp(" ".repeat(9), TXT_MUTED), sp("\u{251c} ", color)];
            left.extend(icon(glyph::ROBOT, color));
            if name.is_empty() {
                left.push(sp("sub-agent", color));
            } else {
                left.push(sp(name.clone(), color));
                left.push(sp(" \u{00b7} sub-agent", TXT_MUTED));
            }
            row_view(left, None, None, ctx)
        }
        Line::Thought { started_ms, ended_ms } => {
            let took = ended_ms.unwrap_or(ctx.now).saturating_sub(*started_ms);
            let (color, verb, right) = match ended_ms {
                None => (TXT_SECONDARY, "thinking", running_time(took, TXT_SECONDARY, ctx.now)),
                Some(_) => (TXT_MUTED, "thought", vec![sp(format_duration(took), TXT_MUTED)]),
            };
            let mut left = vec![clock_span(*started_ms, ctx)];
            left.extend(icon(glyph::LIGHTBULB, color));
            left.push(sp(verb, color));
            let bar = shape.timeline.map(|t| Strip::span(t, *started_ms, took, white_a(0.22)));
            row_view(left, bar, Some(right), ctx)
        }
        Line::Recap { at_ms, tally } => {
            let mut left = vec![clock_span(*at_ms, ctx)];
            left.extend(icon(glyph::PROMPT, TXT_MUTED));
            left.push(sp(format!("{:<VERB_W$}", "prompt"), TXT_SECONDARY));
            left.extend(tally_spans(tally, ""));
            row_view(left, Strip::mix(tally), None, ctx)
        }
        Line::Mark { mark, at_ms } => {
            let mut left = vec![clock_span(*at_ms, ctx)];
            left.extend(mark_spans(*mark, shape.tally));
            let bar = match mark {
                Mark::Done { waiting: 0, .. } => shape.tally.and_then(|t| Strip::mix(&t)),
                _ => None,
            };
            row_view(left, bar, None, ctx)
        }
    }
}

/// A prompt line. A turn that is over shows a caret that folds it (with the message
/// `fold`), and folded, what the whole of it did in place of its lines.
fn prompt_view(at: u64, tally: Option<Tally>, folded: bool, fold: Message, ctx: &Ctx) -> Element<'static, Message> {
    let mut left = vec![clock_span(at, ctx)];
    let Some(t) = tally else {
        left.extend(icon(glyph::PROMPT, TXT_PRIMARY));
        left.push(sp(format!("{:<VERB_W$}", "prompt"), TXT_PRIMARY));
        return row_view(left, None, None, ctx);
    };
    let caret = if folded { glyph::CARET_RIGHT } else { glyph::CARET_DOWN };
    left.extend(icon(caret, TXT_PRIMARY).map(|s| s.link(fold.clone())));
    left.push(sp(format!("{:<VERB_W$}", "prompt"), TXT_PRIMARY).link(fold.clone()));
    if !folded {
        return row_view(left, None, None, ctx);
    }
    left.extend(tally_spans(&t, "").into_iter().map(|s| s.link(fold.clone())));
    row_view(left, Strip::mix(&t), None, ctx)
}

/// What a turn did: `in 1m12s · 9 calls · 2 files +85 −3`, after `lead`, and whether the
/// user stopped it.
fn tally_spans(t: &Tally, lead: &str) -> Vec<Piece> {
    let mut parts = Vec::new();
    if let Some(ms) = t.took_ms {
        parts.push(format!("{lead}{}", format_duration(ms)));
    }
    parts.push(if t.calls == 1 { "1 call".to_string() } else { format!("{} calls", t.calls) });
    if t.files > 0 {
        parts.push(if t.files == 1 { "1 file".to_string() } else { format!("{} files", t.files) });
    }
    let mut out = vec![sp(parts.join(" \u{00b7} "), TXT_SECONDARY)];
    if t.files > 0 {
        out.push(sp(format!(" +{}", t.added), DONE));
        out.push(sp(format!(" \u{2212}{}", t.removed), FAILED));
    }
    if t.stopped {
        out.push(sp(" \u{00b7} ", TXT_MUTED));
        out.push(sp("stopped", AMBER));
    }
    out
}

/// The guide a sub-agent's line hangs under, in its thread's colour.
fn guide(thread: Option<u8>) -> Option<Piece> {
    thread.map(|slot| sp("\u{2502} ", iced::Color { a: 0.7, ..thread_color(slot) }))
}

/// A call's icon, verb and label. A file's name opens it in the editor.
fn call_spans(c: &Call) -> Vec<Piece> {
    let color = category_color(c.category);
    let mut out = Vec::new();
    out.extend(guide(c.thread));
    out.extend(icon(call_icon(c), color));
    out.push(sp(format!("{:<VERB_W$}", c.verb), color));
    let label_color = match c.status {
        Status::Running => TXT_PRIMARY,
        Status::Failed => FAILED,
        Status::Ok | Status::Stopped => TXT_SECONDARY,
    };
    let label = sp(c.label.clone(), label_color);
    out.push(match &c.path {
        Some(path) => label.link(Message::Files(files_pane::Msg::EditorOpen(std::path::PathBuf::from(path)))),
        None => label,
    });
    out
}

/// What the agent waited on, and how it was answered.
fn pending_spans(p: &Pending) -> Vec<Piece> {
    let mut out = Vec::new();
    out.extend(guide(p.thread));
    let (glyph, what) = match p.ask {
        Ask::Question => (glyph::QUESTION, "question".to_string()),
        Ask::Plan => (glyph::MAP, "plan".to_string()),
        Ask::Approval if p.label.is_empty() => (glyph::HAND, "approval".to_string()),
        Ask::Approval => (glyph::HAND, format!("approval \u{00b7} {}", p.label)),
    };
    out.extend(icon(glyph, AMBER));
    out.push(sp(format!("{:<VERB_W$}", "pending"), AMBER));
    out.push(sp(what, if p.answer.is_none() { TXT_PRIMARY } else { TXT_SECONDARY }));
    if let Some(word) = p.outcome() {
        out.push(sp(" \u{00b7} ", TXT_MUTED));
        out.push(sp(word, if p.answer == Some(Answer::Yes) { DONE } else { FAILED }));
    }
    out
}

/// How long something still going has taken so far, with a spinner beside it.
fn running_time(took: u64, color: iced::Color, now: u64) -> Vec<Piece> {
    let frame = SPINNER[((now / SPIN_MS) % SPINNER.len() as u64) as usize];
    vec![sp(format!("{frame} "), color), sp(format_duration(took), color)]
}

/// How long a call took, or has taken so far: a spinner beside one still running, a mark
/// beside one that failed or was stopped.
fn call_time(c: &Call, now: u64) -> Vec<Piece> {
    let took = format_duration(c.duration(now));
    match c.status {
        Status::Running => running_time(c.duration(now), category_color(c.category), now),
        Status::Failed => {
            let mut out = Vec::from(icon(glyph::CROSS, FAILED));
            out.push(sp(took, FAILED));
            out
        }
        Status::Stopped => {
            let mut out = Vec::from(icon(glyph::STOP, TXT_MUTED));
            out.push(sp(took, TXT_MUTED));
            out
        }
        Status::Ok => vec![sp(took, TXT_MUTED)],
    }
}

fn mark_spans(mark: Mark, tally: Option<Tally>) -> Vec<Piece> {
    let agents = category_color(Category::Agents);
    let (glyph, color, verb) = match mark {
        Mark::Prompt(_) => (glyph::PROMPT, TXT_PRIMARY, "prompt"),
        Mark::Report => (glyph::REPLY, agents, "report"),
        Mark::Done { waiting: 0, .. } => (glyph::CHECK, DONE, "done"),
        Mark::Done { .. } => (glyph::HOURGLASS, agents, "paused"),
        Mark::Interrupted => (glyph::STOP, AMBER, "stopped"),
        Mark::Conversation => (glyph::COMMENT, TXT_MUTED, "session"),
    };
    let mut out = Vec::from(icon(glyph, color));
    out.push(sp(format!("{verb:<VERB_W$}"), color));
    match mark {
        Mark::Done { waiting: 0, took_ms } => match tally {
            Some(t) => out.extend(tally_spans(&Tally { took_ms, ..t }, "in ")),
            None => out.push(sp(took_ms.map_or_else(String::new, |ms| format!("in {}", format_duration(ms))), TXT_SECONDARY)),
        },
        Mark::Done { waiting, .. } => out.push(sp(
            format!("waiting on {waiting} sub-agent{}", if waiting == 1 { "" } else { "s" }),
            TXT_SECONDARY,
        )),
        Mark::Report => out.push(sp("a sub-agent reported back", TXT_SECONDARY)),
        Mark::Interrupted => out.push(sp("interrupted", TXT_SECONDARY)),
        Mark::Conversation => out.push(sp("new conversation", TXT_SECONDARY)),
        Mark::Prompt(_) => {}
    }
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

// ── The timeline column ─────────────────────────────────────────────────────────────

/// A thin strip of coloured segments, centred on its line: a call's place on its turn's
/// timeline over a faint track, or a turn's calls by kind of work. Drawn as quads, with
/// no text to lay out.
struct Strip {
    /// Each segment's start and end as fractions of the width, and its colour.
    segments: Vec<(f32, f32, iced::Color)>,
    track: bool,
}

impl Strip {
    /// From `start` for `dur` on the timeline `(t0, t1)`.
    fn span((t0, t1): (u64, u64), start: u64, dur: u64, color: iced::Color) -> Self {
        let len = t1.saturating_sub(t0).max(1) as f32;
        let from = start.saturating_sub(t0) as f32 / len;
        let to = (start + dur).saturating_sub(t0) as f32 / len;
        Strip { segments: vec![(from, to, color)], track: true }
    }

    /// A turn's calls by kind of work, each kind as wide as its share. None for a turn
    /// that made none.
    fn mix(t: &Tally) -> Option<Self> {
        let total: u32 = t.mix.iter().map(|&n| u32::from(n)).sum();
        if total == 0 {
            return None;
        }
        let mut at = 0u32;
        let mut segments = Vec::new();
        for c in Category::ALL {
            let n = u32::from(t.mix[c.index()]);
            if n > 0 {
                segments.push((at as f32 / total as f32, (at + n) as f32 / total as f32, category_color(c)));
                at += n;
            }
        }
        Some(Strip { segments, track: false })
    }
}

impl<M, Theme, R: arenderer::Renderer> Widget<M, Theme, R> for Strip {
    fn size(&self) -> iced::Size<Length> {
        iced::Size::new(Length::Fixed(BAR_W), Length::Fixed(LINE_H))
    }

    fn layout(&self, _tree: &mut awidget::Tree, _renderer: &R, _limits: &alayout::Limits) -> alayout::Node {
        alayout::Node::new(iced::Size::new(BAR_W, LINE_H))
    }

    fn draw(
        &self,
        _tree: &awidget::Tree,
        renderer: &mut R,
        _theme: &Theme,
        _style: &arenderer::Style,
        layout: alayout::Layout<'_>,
        _cursor: iced::mouse::Cursor,
        _viewport: &iced::Rectangle,
    ) {
        let b = layout.bounds();
        let y = (b.y + (b.height - BAR_H) / 2.0).round();
        let quad = |x: f32, width: f32, radius: f32| arenderer::Quad {
            bounds: iced::Rectangle { x, y, width, height: BAR_H },
            border: iced::Border { radius: radius.into(), ..Default::default() },
            ..Default::default()
        };
        if self.track {
            renderer.fill_quad(quad(b.x, b.width, BAR_H / 2.0), white_a(0.06));
        }
        // A timeline bar is a pill; the pieces of a mix touch, so only slightly rounded.
        let radius = if self.track { BAR_H / 2.0 } else { 1.0 };
        for &(from, to, color) in &self.segments {
            // Never thinner than 2 px, so a call too short to see still shows where it ran.
            let x1 = b.x + to.clamp(0.0, 1.0) * b.width;
            let x0 = (b.x + from.clamp(0.0, 1.0) * b.width).min(x1 - 2.0).max(b.x);
            renderer.fill_quad(quad(x0, (x1 - x0).max(2.0), radius), color);
        }
    }
}

impl<'a, M: 'a, Theme: 'a, R: arenderer::Renderer + 'a> From<Strip> for Element<'a, M, Theme, R> {
    fn from(s: Strip) -> Self {
        Element::new(s)
    }
}

// ── Time ────────────────────────────────────────────────────────────────────────────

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
