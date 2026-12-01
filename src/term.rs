//! Headless VT terminal: `alacritty_terminal` Term + parser + colour palette.
//! Same approach as the shipping app's `termgrid::HeadlessTerm`.

use std::collections::HashSet;
use std::ops::RangeInclusive;
use std::sync::atomic::{AtomicU8, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

use alacritty_terminal::event::EventListener;
use alacritty_terminal::grid::{Dimensions, Scroll};
use alacritty_terminal::index::{Column, Direction, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionType};
use alacritty_terminal::term::cell::Flags;
use alacritty_terminal::term::search::{RegexIter, RegexSearch};
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{Color, NamedColor, Processor, Rgb};

use crate::agent::{AgentKind, ScreenProfile};
use crate::agent_screen::{self, ScreenState};
use crate::term_signal::TermSignal;

/// App-wide "intense text" (SGR 1 / bold) rendering mode, mirroring Windows Terminal's
/// `intenseTextStyle` (see [`crate::persist::IntenseStyle`]): 0 = None, 1 = Bold,
/// 2 = Bright, 3 = All. Read per-cell in `for_each_cell`; set from Settings on load and
/// when changed. Defaults to Bold (a bold font face).
static INTENSE_STYLE: AtomicU8 = AtomicU8::new(1);

/// Set the intense-text rendering mode from Settings (`IntenseStyle::as_u8`).
pub fn set_intense_style(v: u8) {
    INTENSE_STYLE.store(v, Ordering::Relaxed);
}

/// App-wide terminal background colour, packed `0x00RRGGBB`. Drives the terminal cells
/// here AND the iced surfaces (read via [`bg`]) so they stay in lock-step. Set from
/// Settings on load + change. Default `#0a0a0c`.
static TERM_BG: AtomicU32 = AtomicU32::new(0x000a_0a0c);

/// Set the terminal/app background colour (packed `0x00RRGGBB`) from Settings.
pub fn set_bg(rgb: u32) {
    TERM_BG.store(rgb & 0x00ff_ffff, Ordering::Relaxed);
}

/// The current background colour as RGB bytes (terminal cells + iced chrome read this).
pub fn bg() -> (u8, u8, u8) {
    let v = TERM_BG.load(Ordering::Relaxed);
    ((v >> 16) as u8, (v >> 8) as u8, v as u8)
}

fn term_bg() -> Rgb {
    let (r, g, b) = bg();
    Rgb { r, g, b }
}

/// App-wide terminal font size in points (CSS-style em; the GPU renderer multiplies
/// this by the display DPR and rasterises at that resolution — see `crate::gpu`).
/// Set from Settings on load + change; the renderer reads it when it (re)builds, and
/// the host rebuilds every pane's renderer when this changes (like a DPI change), so
/// cell size + the PTY grid stay in lock-step. Default 12pt.
static FONT_PX: AtomicU32 = AtomicU32::new(12);

/// Set the terminal font size (points) from Settings.
pub fn set_font_px(n: u32) {
    FONT_PX.store(n, Ordering::Relaxed);
}

/// The current terminal font size in points.
pub fn font_px() -> u32 {
    FONT_PX.load(Ordering::Relaxed)
}

/// Active in-terminal find: the matched cell ranges (incl. scrollback), which is
/// the current one, and the precomputed cell sets for O(1) render highlighting.
struct Search {
    matches: Vec<RangeInclusive<Point>>,
    current: usize,
    cells: HashSet<(i32, usize)>,
    cur_cells: HashSet<(i32, usize)>,
}

/// Selection granularity for a fresh selection (single/double/triple click).
pub enum SelectKind {
    Simple,
    Word,
    Line,
}

/// Snapshot of the terminal's mouse-reporting + scroll modes (a TUI toggles these
/// via DECSET/DECRST). The renderer reads them to decide whether a click is sent
/// to the app or handled locally (selection / scrollback).
#[derive(Clone, Copy, Default)]
pub struct MouseModes {
    /// Any of ?1000/?1002/?1003 — the app wants click events.
    pub reporting: bool,
    /// ?1003 — report motion even with no button held.
    pub report_motion: bool,
    /// ?1002 — report motion while a button is held (drag).
    pub report_drag: bool,
    /// ?1006 — SGR (`CSI < … M/m`) encoding; else the legacy `CSI M` byte form.
    pub sgr: bool,
    /// ?1005 — UTF-8 extended coordinates (legacy encoding only).
    pub utf8: bool,
    /// ?1007 — wheel sends arrow keys on the alternate screen.
    pub alternate_scroll: bool,
    /// Alternate screen active (vim/less/htop) — gates `alternate_scroll`.
    pub alt_screen: bool,
    /// DECCKM — cursor keys send SS3 (`ESC O`) not CSI; used by alternate scroll.
    pub app_cursor: bool,
}

#[derive(Clone, Copy, Default)]
pub struct NoopListener;
impl EventListener for NoopListener {}

/// Captures the terminal's PTY replies into a shared buffer. alacritty emits a
/// program's expected responses (cursor-position report for `ESC[6n`, device
/// attributes for `ESC[c`, mode/status reports, …) as `Event::PtyWrite`; the
/// reader loop drains this after each `feed` and writes it back to the PTY. With
/// the old `NoopListener` these replies were dropped, so query-driven programs
/// (vim, many .NET / Spectre.Console UIs) would hang or misread their own input.
/// It also keeps the window titles and bells the program emits, which agents use to say
/// they are working or waiting (see `term_signal`). Neither changes the picture, so
/// neither bumps the generation.
#[derive(Clone, Default)]
pub struct Responder {
    buf: Arc<Mutex<Vec<u8>>>,
    signals: Arc<Mutex<Vec<TermSignal>>>,
}

/// Signals kept between two drains. A program that retitles on every frame (Codex's
/// spinner, 10 a second) only matters by its latest title, so an undrained buffer is
/// bounded rather than grown.
const MAX_PENDING_SIGNALS: usize = 64;

impl EventListener for Responder {
    fn send_event(&self, event: alacritty_terminal::event::Event) {
        use alacritty_terminal::event::Event;
        let signal = match event {
            Event::PtyWrite(text) => {
                self.buf.lock().unwrap().extend_from_slice(text.as_bytes());
                return;
            }
            Event::Title(t) => TermSignal::Title(t),
            Event::ResetTitle => TermSignal::Title(String::new()),
            Event::Bell => TermSignal::Bell,
            _ => return,
        };
        let mut signals = self.signals.lock().unwrap();
        if signals.len() >= MAX_PENDING_SIGNALS {
            signals.remove(0);
        }
        signals.push(signal);
    }
}

/// Scrollback lines kept per terminal (Settings → "Terminal scrollback lines").
/// A global so new terminals pick up the setting without threading it through
/// every `Session::spawn`/`VtTerm::new` call site; existing grids keep their size.
pub static SCROLLBACK: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(5000);

/// Scrollback kept while an agent owns a pane (see the reader loop in `session.rs`): its
/// wheel goes to the agent, so Arbiter's history is unreachable there and only holds
/// redraw churn. Enough to keep the shell's recent output around the agent's launch.
pub const AGENT_SCROLLBACK: usize = 1000;

#[derive(Clone, Copy)]
struct Size {
    cols: usize,
    rows: usize,
}
impl Dimensions for Size {
    fn total_lines(&self) -> usize { self.rows }
    fn screen_lines(&self) -> usize { self.rows }
    fn columns(&self) -> usize { self.cols }
}

/// How long the cursor stays drawn after a program hides it. Claude's UI hides the cursor
/// while it redraws and shows it again after; over ssh, at the pace of its working
/// animation, the hide and the show land in separate frames, and drawing exactly what the
/// grid said made the cursor flicker at that pace. A program that means to hide its
/// cursor still loses it after this; the reader schedules the frame that does.
pub const CURSOR_HIDE_GRACE: std::time::Duration = std::time::Duration::from_millis(250);

pub struct VtTerm {
    term: Term<Responder>,
    parser: Processor,
    palette: [Rgb; 256],
    default_fg: Rgb,
    search: Option<Search>,
    /// Where the cursor was when the program last had it shown, and when the program hid
    /// it, for `CURSOR_HIDE_GRACE`. `hidden_since` is `None` while it is shown.
    cursor_shown_at: (usize, usize),
    hidden_since: Option<std::time::Instant>,
    /// When the view was last scrolled BY THE USER (wheel / drag-autoscroll), to
    /// fade the scroll indicator out. Not set by output or jump-to-bottom, so the
    /// indicator never flashes while text merely streams in.
    last_scroll: Option<std::time::Instant>,
    /// PTY replies the term produced (query responses), drained by the reader loop
    /// and written back to the PTY. Shared with the `Responder` event sink.
    responses: Arc<Mutex<Vec<u8>>>,
    /// Titles and bells, drained by the reader loop (see `Responder`).
    signals: Arc<Mutex<Vec<TermSignal>>>,
    /// Bumped by every change that can alter what a frame shows: output, resize, scroll,
    /// selection, search, history depth. The renderer skips rebuilding a frame whose
    /// generation it already drew (see `gpu::TermGpu::prepare`), so a mutating method
    /// that forgets to bump it leaves a stale frame until the next change.
    generation: u64,
    /// A second viewer of this terminal (see `TermTap`), if one is attached.
    tap: Option<Arc<dyn TermTap>>,
}

/// A second viewer of a terminal: it is handed the bytes the grid was fed, in order, and
/// told when those bytes alone no longer reproduce the picture and it must take a new
/// `VtTerm::snapshot_ansi`. Both calls are made with the terminal's lock held, so they
/// must not block, and a snapshot taken under that lock is exact as of the last call.
pub trait TermTap: Send + Sync {
    fn output(&self, bytes: &[u8]);
    fn resync(&self);
}

/// History lines a snapshot carries above the screen.
pub const SNAPSHOT_HISTORY: usize = 1000;

/// The colours a snapshot's default and indexed colours stand for.
pub struct Theme {
    pub fg: (u8, u8, u8),
    pub bg: (u8, u8, u8),
    pub ansi: [(u8, u8, u8); 16],
    /// How SGR 1 is drawn: 1 a bold face, 2 a brighter colour, 3 both, 0 neither.
    pub intense: u8,
}

impl VtTerm {
    pub fn new(cols: usize, rows: usize) -> Self {
        let mut config = Config::default();
        config.scrolling_history = SCROLLBACK.load(std::sync::atomic::Ordering::Relaxed);
        let responses: Arc<Mutex<Vec<u8>>> = Arc::new(Mutex::new(Vec::new()));
        let signals: Arc<Mutex<Vec<TermSignal>>> = Arc::new(Mutex::new(Vec::new()));
        let responder = Responder { buf: responses.clone(), signals: signals.clone() };
        let term = Term::new(config, &Size { cols, rows }, responder);
        Self {
            term,
            parser: Processor::new(),
            palette: build_palette(),
            default_fg: default_fg(),
            // Background is the app-wide configurable colour (TERM_BG / Settings), read
            // live via term_bg() so changing it updates every terminal. The Iced shell's
            // surfaces read the same value so skipped (empty, default-bg) cells blend.
            search: None,
            cursor_shown_at: (0, 0),
            hidden_since: None,
            last_scroll: None,
            responses,
            signals,
            generation: 0,
            tap: None,
        }
    }

    pub fn set_tap(&mut self, tap: Option<Arc<dyn TermTap>>) {
        self.tap = tap;
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    /// Change how many lines of history the primary screen keeps. Shrinking drops the
    /// oldest lines and frees their rows; growing only raises the cap.
    pub fn set_history(&mut self, lines: usize) {
        let mut config = Config::default();
        config.scrolling_history = lines;
        self.term.set_options(config);
        self.generation += 1;
    }

    pub fn feed(&mut self, bytes: &[u8]) {
        self.generation += 1;
        let was_alt = self.term.mode().contains(TermMode::ALT_SCREEN);
        self.parser.advance(&mut self.term, bytes);
        if let Some(tap) = &self.tap {
            // A snapshot taken on the alternate screen cannot carry the primary one, so a
            // viewer that joined there has nothing to come back to.
            if was_alt && !self.term.mode().contains(TermMode::ALT_SCREEN) {
                tap.resync();
            } else {
                tap.output(bytes);
            }
        }
        if self.term.mode().contains(TermMode::SHOW_CURSOR) {
            let p = self.term.grid().cursor.point;
            self.cursor_shown_at = (p.line.0.max(0) as usize, p.column.0);
            self.hidden_since = None;
        } else if self.hidden_since.is_none() {
            self.hidden_since = Some(std::time::Instant::now());
        }
    }

    /// Drain the terminal's pending PTY replies (responses to queries the running
    /// program sent, e.g. cursor-position or device-attribute requests) so the
    /// caller can write them back to the PTY. Empty when nothing was asked.
    pub fn take_responses(&self) -> Vec<u8> {
        std::mem::take(&mut *self.responses.lock().unwrap())
    }

    /// Drain the titles and bells emitted since the last call, oldest first.
    pub fn take_signals(&self) -> Vec<TermSignal> {
        std::mem::take(&mut *self.signals.lock().unwrap())
    }

    /// Set the find query: collect all matches over the grid (incl. scrollback)
    /// via the crate's `RegexSearch`, then scroll the first match into view. An
    /// empty/invalid query clears the search. Case-insensitive unless the query has
    /// an uppercase letter (alacritty's smart-case).
    pub fn set_search(&mut self, query: &str) {
        self.generation += 1;
        if query.is_empty() {
            self.search = None;
            return;
        }
        let Ok(mut dfas) = RegexSearch::new(query) else {
            self.search = None;
            return;
        };
        let cols = self.term.columns();
        let start = Point::new(self.term.topmost_line(), Column(0));
        let end = Point::new(self.term.bottommost_line(), Column(cols.saturating_sub(1)));
        // Cap to keep a pathological query ("a") from collecting huge match lists.
        let matches: Vec<RangeInclusive<Point>> =
            RegexIter::new(start, end, Direction::Right, &self.term, &mut dfas).take(2000).collect();
        let mut cells = HashSet::new();
        for m in &matches {
            expand_match(m, cols, &mut cells);
        }
        self.search = Some(Search { matches, current: 0, cells, cur_cells: HashSet::new() });
        self.update_cur_cells();
        self.scroll_to_current();
    }

    /// Move to the next (or previous) match, wrapping, and scroll it into view.
    pub fn search_jump(&mut self, forward: bool) {
        self.generation += 1;
        let len = self.search.as_ref().map_or(0, |s| s.matches.len());
        if len == 0 {
            return;
        }
        if let Some(s) = self.search.as_mut() {
            s.current = if forward { (s.current + 1) % len } else { (s.current + len - 1) % len };
        }
        self.update_cur_cells();
        self.scroll_to_current();
    }

    pub fn clear_search(&mut self) {
        self.generation += 1;
        self.search = None;
    }

    /// `(current 1-based, total)` for the find bar; `None` when no search is active,
    /// `(0, 0)` when the query matched nothing.
    pub fn search_status(&self) -> Option<(usize, usize)> {
        self.search.as_ref().map(|s| {
            let n = s.matches.len();
            (if n == 0 { 0 } else { s.current + 1 }, n)
        })
    }

    /// Recompute the highlighted cells for the current match.
    fn update_cur_cells(&mut self) {
        let cols = self.term.columns();
        if let Some(s) = self.search.as_mut() {
            s.cur_cells.clear();
            if let Some(m) = s.matches.get(s.current) {
                expand_match(m, cols, &mut s.cur_cells);
            }
        }
    }

    /// Scroll so the current match is on screen (≈1/3 from the top), but leave the
    /// view alone if it's already visible.
    fn scroll_to_current(&mut self) {
        let Some(l) =
            self.search.as_ref().and_then(|s| s.matches.get(s.current)).map(|m| m.start().line.0)
        else {
            return;
        };
        let rows = self.term.screen_lines() as i32;
        let off = self.term.grid().display_offset() as i32;
        // Visible absolute lines are [-off, rows-1-off]; only scroll if off-screen.
        if l < -off || l > rows - 1 - off {
            let target_off = (rows / 3 - l).max(0);
            self.term.scroll_display(Scroll::Delta(target_off - off));
        }
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        self.generation += 1;
        self.term.resize(Size { cols, rows });
        if let Some(tap) = &self.tap {
            tap.resync();
        }
    }

    /// Scroll the display by `lines` into scrollback (positive = up/older),
    /// clamped to the history. The next `for_each_cell` renders the new view.
    /// Records the scroll time so the scroll indicator shows then fades.
    pub fn scroll(&mut self, lines: i32) {
        self.generation += 1;
        self.term.scroll_display(Scroll::Delta(lines));
        self.last_scroll = Some(std::time::Instant::now());
    }

    /// Jump back to the live bottom (display offset 0). Does NOT mark a user
    /// scroll, so typing/jump-to-bottom never flashes the scroll indicator.
    pub fn scroll_to_bottom(&mut self) {
        self.generation += 1;
        self.term.scroll_display(Scroll::Bottom);
    }

    /// `(display_offset, history_size, screen_lines)` for sizing/placing the
    /// scroll indicator thumb.
    pub fn scroll_state(&self) -> (usize, usize, usize) {
        let g = self.term.grid();
        (g.display_offset(), g.history_size(), self.term.screen_lines())
    }

    /// Milliseconds since the last user scroll, or `None` if there hasn't been
    /// one — drives the scroll indicator's fade-out.
    pub fn scroll_age_ms(&self) -> Option<u64> {
        self.last_scroll.map(|t| t.elapsed().as_millis() as u64)
    }

    /// Map a visible row to an absolute grid line (accounting for scrollback).
    fn abs_line(&self, row: usize) -> Line {
        Line(row as i32 - self.term.grid().display_offset() as i32)
    }

    /// Begin a selection at a visible (row, col); `right` = cursor in the cell's
    /// right half (which edge the selection snaps to). `kind` sets the
    /// granularity (single/double/triple click → char/word/line).
    pub fn start_selection(&mut self, row: usize, col: usize, right: bool, kind: SelectKind) {
        self.generation += 1;
        let point = Point::new(self.abs_line(row), Column(col));
        let side = if right { Side::Right } else { Side::Left };
        let ty = match kind {
            SelectKind::Simple => SelectionType::Simple,
            SelectKind::Word => SelectionType::Semantic,
            SelectKind::Line => SelectionType::Lines,
        };
        self.term.selection = Some(Selection::new(ty, point, side));
    }

    /// Extend the active selection to a visible (row, col).
    pub fn update_selection(&mut self, row: usize, col: usize, right: bool) {
        self.generation += 1;
        let point = Point::new(self.abs_line(row), Column(col));
        let side = if right { Side::Right } else { Side::Left };
        if let Some(sel) = self.term.selection.as_mut() {
            sel.update(point, side);
        }
    }

    pub fn clear_selection(&mut self) {
        if self.term.selection.is_some() {
            self.generation += 1;
        }
        self.term.selection = None;
    }

    pub fn has_selection(&self) -> bool {
        self.term.selection.is_some()
    }

    /// Select the entire buffer (scrollback + visible screen) — the terminal
    /// context menu's "Select All".
    pub fn select_all(&mut self) {
        self.generation += 1;
        let history = self.term.grid().history_size() as i32;
        let cols = self.term.grid().columns();
        let lines = self.term.screen_lines() as i32;
        let mut sel =
            Selection::new(SelectionType::Simple, Point::new(Line(-history), Column(0)), Side::Left);
        sel.update(Point::new(Line(lines - 1), Column(cols.saturating_sub(1))), Side::Right);
        self.term.selection = Some(sel);
    }

    /// Wipe the visible screen and the scrollback — the context menu's "Clear
    /// Buffer". Leaves the cursor where it is (the running program owns it).
    pub fn clear(&mut self) {
        use alacritty_terminal::vte::ansi::{ClearMode, Handler};
        self.generation += 1;
        self.term.clear_screen(ClearMode::All);
        self.term.grid_mut().clear_history();
        self.term.scroll_display(Scroll::Bottom);
        self.term.selection = None;
    }

    /// The selected text, if any (for copy).
    pub fn selection_text(&self) -> Option<String> {
        self.term.selection_to_string().filter(|s| !s.is_empty())
    }

    /// True if the app enabled bracketed-paste mode (paste should be wrapped in
    /// `ESC[200~` … `ESC[201~`).
    pub fn bracketed_paste(&self) -> bool {
        self.term.mode().contains(TermMode::BRACKETED_PASTE)
    }

    /// Whether the program asked for focus events (DECSET 1004), to be told of a focus
    /// change as `CSI I` (in) / `CSI O` (out).
    pub fn reports_focus(&self) -> bool {
        self.term.mode().contains(TermMode::FOCUS_IN_OUT)
    }


    /// Snapshot the active mouse-reporting + scroll modes (see [`MouseModes`]).
    pub fn mouse_modes(&self) -> MouseModes {
        let m = self.term.mode();
        MouseModes {
            reporting: m.intersects(TermMode::MOUSE_MODE),
            report_motion: m.contains(TermMode::MOUSE_MOTION),
            report_drag: m.contains(TermMode::MOUSE_DRAG),
            sgr: m.contains(TermMode::SGR_MOUSE),
            utf8: m.contains(TermMode::UTF8_MOUSE),
            alternate_scroll: m.contains(TermMode::ALTERNATE_SCROLL),
            alt_screen: m.contains(TermMode::ALT_SCREEN),
            app_cursor: m.contains(TermMode::APP_CURSOR),
        }
    }

    /// Everything the reader reads from the screen for an agent's state, from one pass
    /// over it, by that agent's profile. Scanning the *rendered grid* (vs the raw byte
    /// stream) is robust to chunk splits and level-triggered, so a menu reads as
    /// attention only while it is on screen and clears the instant the user escapes or
    /// answers. Run for every chunk of output while an agent owns the pane, under the
    /// terminal lock the renderer also needs, so the rows are read once into a buffer
    /// the reader thread keeps, rather than once per question.
    ///
    /// Working is read two ways: the footer hint in the cursor-anchored window (Claude
    /// 2.1.28x draws its interrupt hint under the input box), and a working row among
    /// the live rows. Both are levels, unlike the spinner-frame stream, so they read
    /// correctly when a status row is FROZEN and when a read stalls, neither of which
    /// says the turn ended.
    pub fn screen_state(&self, p: &ScreenProfile) -> ScreenState {
        thread_local! {
            static ROWS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
        }
        ROWS.with(|rows| {
            let mut rows = rows.borrow_mut();
            self.fill_visible_rows(&mut rows);
            let idle_box = self.chrome(p);
            ScreenState {
                menu: agent_screen::menu_in(p, &rows),
                scrolled: agent_screen::scrolled_in(p, &rows),
                waiting: agent_screen::waiting_in(p, &rows),
                working: self.below_cursor_contains(p.chrome_rows_below, p.working_footer)
                    || agent_screen::working_row_in(p, &rows),
                idle_box,
                slash_input: self.input_row_is_slash(p),
                shells: self.background_shells(p, idle_box),
                draft: self.input_draft(p),
            }
        })
    }

    /// Whether the agent's input box holds text the user typed. Claude (2.1.330) drops
    /// "esc to interrupt" from its footer while it does, so the hint leaving then is no
    /// turn end. Its placeholders ("Try …", "Press up to edit queued messages") are drawn
    /// dim (SGR 2) and are not a draft. The agent keeps the cursor on the draft's last
    /// line, so the box's prompt row is the cursor's row or a row above it inside the
    /// box; `None` when there is none.
    pub fn input_draft(&self, p: &ScreenProfile) -> Option<bool> {
        let rows = self.term.screen_lines();
        let cols = self.term.columns();
        let grid = self.term.grid();
        let cursor = grid.cursor.point.line.0.max(0) as usize;
        if cursor >= rows {
            return None;
        }
        let text = |row: usize| -> String { (0..cols).map(|c| grid[Line(row as i32)][Column(c)].c).collect() };
        // A row more than the box holds on each side, for `is_prompt_at` to see its borders.
        let lo = cursor.saturating_sub(p.prompt.box_lines + 1);
        let hi = rows.min(cursor + p.prompt.box_lines + 2);
        let window: Vec<String> = (lo..hi).map(text).collect();
        let mut prompt = None;
        for i in (0..=cursor - lo).rev() {
            if agent_screen::is_prompt_at(p, &window, i) {
                prompt = Some(i);
                break;
            }
            if agent_screen::is_box_top(p, &window[i]) {
                break;
            }
        }
        let prompt = prompt?;
        let from = agent_screen::prompt_text_column(p, &window[prompt]).unwrap_or(0);
        let typed = (lo + prompt..=cursor).any(|row| {
            let line = &grid[Line(row as i32)];
            let start = if row == lo + prompt { from } else { 0 };
            (start..cols).any(|c| {
                let cell = &line[Column(c)];
                !cell.c.is_whitespace() && cell.c != p.prompt.side && !cell.flags.contains(Flags::DIM)
            })
        });
        Some(typed)
    }

    /// The footer's count of background shells, 0 when the footer shows none. Read only
    /// with the agent's chrome on screen, where the footer is.
    fn background_shells(&self, p: &ScreenProfile, chrome: bool) -> Option<u32> {
        if p.shells.is_empty() || !chrome {
            return None;
        }
        Some(self.below_cursor_find(p.chrome_rows_below, |row| agent_screen::shell_count(p, row)).unwrap_or(0))
    }

    /// The text of every visible row, top to bottom.
    pub fn visible_rows(&self) -> Vec<String> {
        let mut rows = Vec::new();
        self.fill_visible_rows(&mut rows);
        rows
    }

    /// The text of every visible row, top to bottom, into `out`, reusing its strings.
    fn fill_visible_rows(&self, out: &mut Vec<String>) {
        let rows = self.term.screen_lines();
        let cols = self.term.columns();
        let grid = self.term.grid();
        let off = grid.display_offset() as i32;
        out.resize_with(rows, String::new);
        for (row, buf) in out.iter_mut().enumerate() {
            buf.clear();
            let line = &grid[Line(row as i32 - off)];
            for col in 0..cols {
                buf.push(line[Column(col)].c);
            }
        }
    }

    /// True if the agent's own idle chrome (its input box's hint line) is on screen. This
    /// is how a pane running an agent on a REMOTE host is recognised: the markers ride the
    /// PTY like any other output, so it works identically over SSH, where the local
    /// process scan sees only `ssh` and no hook ever fires.
    ///
    /// Only rows from the cursor DOWN are scanned, which is the load-bearing detail. The
    /// agent renders its input box at the cursor with the hint line just below, so
    /// anchoring there finds it wherever the box currently sits: a fixed window at the
    /// screen bottom would miss a freshly started agent, whose transcript is still short
    /// and whose box is near the top. Anchoring also makes the signal self-clearing. Once
    /// the agent exits, its last screen stays in the transcript ABOVE the returning shell
    /// prompt, and text above the cursor is never scanned, so a stale hint line cannot
    /// keep the pane marked as running an agent.
    ///
    /// During a turn Claude replaces the hint with the interrupt hint, so a single absent
    /// scan does not mean it exited (see `session::note_screen`).
    pub fn chrome(&self, p: &ScreenProfile) -> bool {
        self.below_cursor_contains(p.chrome_rows_below, p.chrome)
    }

    /// Which agent's chrome is on screen, for a remote pane whose agent is not known yet:
    /// the first whose markers match on a row that none of its vetoes share. Per row, so
    /// Codex's footer ("? for shortcuts" beside "100% context left") vetoes Claude while
    /// a Claude whose own status line prints "72% context left" is still Claude. Agents
    /// switched off are not looked for; Claude's veto still keeps an off Codex from passing
    /// for Claude.
    pub fn detect(&self) -> Option<AgentKind> {
        crate::agent::all()
            .iter()
            .filter(|a| crate::agent::enabled(a.kind()))
            .find(|a| {
                let p = a.screen();
                let has = |row: &str, markers: &[&str]| markers.iter().any(|m| row.contains(m));
                self.below_cursor_any(p.chrome_rows_below, |row| has(row, p.chrome) && !has(row, p.chrome_veto))
            })
            .map(|a| a.kind())
    }

    /// Whether the cursor's row or one of the `below` rows under it contains one of
    /// `markers`. Anchored to the cursor, which the agent keeps in its input box, so the
    /// same words left in the transcript above never match.
    fn below_cursor_contains(&self, below: usize, markers: &[&str]) -> bool {
        !markers.is_empty() && self.below_cursor_any(below, |row| markers.iter().any(|m| row.contains(m)))
    }

    fn below_cursor_any(&self, below: usize, matches: impl Fn(&str) -> bool) -> bool {
        self.below_cursor_find(below, |row| matches(row).then_some(())).is_some()
    }

    /// The first reading `find` takes from the cursor's row or the `below` rows under it.
    fn below_cursor_find<T>(&self, below: usize, find: impl Fn(&str) -> Option<T>) -> Option<T> {
        let rows = self.term.screen_lines();
        let cols = self.term.columns();
        let grid = self.term.grid();
        // Absolute grid line, deliberately NOT display-offset adjusted: whether a pane
        // is running an agent must not change just because the user scrolled up.
        let cursor = grid.cursor.point.line.0.max(0) as usize;
        let mut buf = String::with_capacity(cols);
        for row in cursor..rows.min(cursor + below + 1) {
            buf.clear();
            let line = &grid[Line(row as i32)];
            for col in 0..cols {
                buf.push(line[Column(col)].c);
            }
            if let Some(found) = find(&buf) {
                return Some(found);
            }
        }
        None
    }

    /// The text of the row the cursor is on, trailing blanks trimmed. Read at Enter, it
    /// is the command line exactly as the shell showed it: completed, recalled, edited.
    /// Absolute grid line, like `chrome`, so scrolling does not change it.
    pub fn cursor_row_text(&self) -> String {
        let cols = self.term.columns();
        let grid = self.term.grid();
        let cursor = grid.cursor.point.line.0.max(0) as usize;
        if cursor >= self.term.screen_lines() {
            return String::new();
        }
        let line = &grid[Line(cursor as i32)];
        let mut buf = String::with_capacity(cols);
        for col in 0..cols {
            buf.push(line[Column(col)].c);
        }
        buf.trim_end().to_string()
    }

    /// The rows from `above` the cursor's row to `below` it, trailing blanks trimmed, and
    /// where the cursor is: what the agent's box and footer readings were taken from,
    /// for the debug log.
    pub fn rows_around_cursor(&self, above: usize, below: usize) -> String {
        let rows = self.term.screen_lines();
        let grid = self.term.grid();
        let cursor = grid.cursor.point.line.0.max(0) as usize;
        let col = grid.cursor.point.column.0;
        let mut out = format!("cursor ({cursor}, {col})");
        for row in cursor.saturating_sub(above)..rows.min(cursor + below + 1) {
            let line = &grid[Line(row as i32)];
            let text: String = (0..self.term.columns()).map(|c| line[Column(c)].c).collect();
            out.push_str(&format!("\n    {row:>3}{}|{}", if row == cursor { '>' } else { ' ' }, text.trim_end()));
        }
        out
    }

    /// Whether the row the cursor is on is a slash command in the agent's input box.
    /// Read at Enter, this says the user is about to open a chooser themselves
    /// (`/model`, `/config`), which no hook reports and which must not read as the agent
    /// asking for something.
    pub fn input_row_is_slash(&self, p: &ScreenProfile) -> bool {
        agent_screen::row_is_slash_command(p, &self.cursor_row_text())
    }

    pub fn default_bg(&self) -> [f32; 3] { rgbf(term_bg()) }
    pub fn size(&self) -> (usize, usize) { (self.term.columns(), self.term.screen_lines()) }

    /// (row, col, visible) for the block cursor. A cursor the program has hidden stays
    /// visible, where it last was, for `CURSOR_HIDE_GRACE`.
    pub fn cursor(&self) -> (usize, usize, bool) {
        let p = self.term.grid().cursor.point;
        let at_bottom = self.term.grid().display_offset() == 0;
        if self.term.mode().contains(TermMode::SHOW_CURSOR) {
            return (p.line.0.max(0) as usize, p.column.0, at_bottom);
        }
        let (row, col) = self.cursor_shown_at;
        (row, col, at_bottom && self.cursor_grace_remaining().is_some())
    }

    /// How much longer a hidden cursor is still drawn, if it is (see `CURSOR_HIDE_GRACE`).
    pub fn cursor_grace_remaining(&self) -> Option<std::time::Duration> {
        CURSOR_HIDE_GRACE.checked_sub(self.hidden_since?.elapsed())
    }

    /// The http(s) URL at a visible (row, col), or `None`. Single-row detection
    /// (web parity: a link does not span wrapped rows).
    pub fn link_at(&self, row: usize, col: usize) -> Option<String> {
        let rows = self.term.screen_lines();
        let cols = self.term.columns();
        if row >= rows || col >= cols {
            return None;
        }
        let grid = self.term.grid();
        let off = grid.display_offset() as i32;
        let line = &grid[Line(row as i32 - off)];
        let mut text: Vec<char> = Vec::with_capacity(cols);
        for c in 0..cols {
            let ch = line[Column(c)].c;
            text.push(if (ch as u32) < 0x20 { ' ' } else { ch });
        }
        url_spans(&text)
            .into_iter()
            .find(|&(s, e)| col >= s && col < e)
            .map(|(s, e)| text[s..e].iter().collect())
    }

    /// Walk the visible screen, yielding (row, col, char, fg, bg, bold, wide,
    /// selected, search_hit, link) per cell. `selected` = inside the active
    /// selection; `search_hit` = 0 none / 1 a find match / 2 the current find
    /// match; `link` = inside a detected http(s) URL.
    pub fn for_each_cell(
        &self,
        mut f: impl FnMut(usize, usize, char, [f32; 3], [f32; 3], bool, bool, bool, u8, bool),
    ) {
        let rows = self.term.screen_lines();
        let cols = self.term.columns();
        let sel = self.term.selection.as_ref().and_then(|s| s.to_range(&self.term));
        let grid = self.term.grid();
        // Offset by the scrollback position so a scrolled-up view shows history
        // (negative line indices address the scrollback).
        let off = grid.display_offset() as i32;
        // Precompute http(s)-link cells per visible row (single-row, web parity).
        // Quick-reject rows lacking both ':' and '/' before the regex-ish scan.
        let mut link_cells: HashSet<(usize, usize)> = HashSet::new();
        let mut rowbuf: Vec<char> = Vec::with_capacity(cols);
        for row in 0..rows {
            let line = &grid[Line(row as i32 - off)];
            rowbuf.clear();
            let (mut colon, mut slash) = (false, false);
            for col in 0..cols {
                let ch = line[Column(col)].c;
                let ch = if (ch as u32) < 0x20 { ' ' } else { ch };
                colon |= ch == ':';
                slash |= ch == '/';
                rowbuf.push(ch);
            }
            if colon && slash {
                for (s, e) in url_spans(&rowbuf) {
                    for col in s..e.min(cols) {
                        link_cells.insert((row, col));
                    }
                }
            }
        }
        for row in 0..rows {
            let line_idx = row as i32 - off;
            let line = &grid[Line(line_idx)];
            for col in 0..cols {
                let cell = &line[Column(col)];
                // The dummy cell after a wide char carries no glyph — the wide
                // glyph (drawn 2 cells wide) covers it.
                if cell.flags.contains(Flags::WIDE_CHAR_SPACER) {
                    continue;
                }
                let mut fg = self.resolve(cell.fg, true);
                let mut bg = self.resolve(cell.bg, false);
                // Intense/bold (SGR 1): mirror Windows Terminal's intenseTextStyle.
                // style 2 (Bright) / 3 (All) brighten the colour; style 1 (Bold) / 3 (All)
                // use the bold font face. So "Bright" gives crisp regular-weight text in a
                // brighter colour (the classic xterm look), "Bold" the bold font, etc.
                let intense = cell.flags.contains(Flags::BOLD);
                let style = INTENSE_STYLE.load(Ordering::Relaxed);
                if intense && (style == 2 || style == 3) {
                    fg = self.intense_fg(cell.fg);
                }
                // Faint/dim (SGR 2): darken the foreground, like other terminals
                // (Alacritty uses 2/3). Without it, Claude's dim status line and hints
                // rendered at full brightness — far lighter than Windows Terminal etc.
                // Only DIM cells are touched, so normal text is unaffected.
                if cell.flags.contains(Flags::DIM) {
                    fg = Rgb {
                        r: (fg.r as f32 * 0.66).round() as u8,
                        g: (fg.g as f32 * 0.66).round() as u8,
                        b: (fg.b as f32 * 0.66).round() as u8,
                    };
                }
                if cell.flags.contains(Flags::INVERSE) {
                    std::mem::swap(&mut fg, &mut bg);
                }
                if cell.flags.contains(Flags::HIDDEN) {
                    fg = bg;
                }
                let bold = intense && (style == 1 || style == 3);
                let wide = cell.flags.contains(Flags::WIDE_CHAR);
                let selected =
                    sel.as_ref().is_some_and(|r| r.contains(Point::new(Line(line_idx), Column(col))));
                let search_hit = match &self.search {
                    Some(s) if s.cur_cells.contains(&(line_idx, col)) => 2,
                    Some(s) if s.cells.contains(&(line_idx, col)) => 1,
                    _ => 0,
                };
                let link = link_cells.contains(&(row, col));
                f(row, col, cell.c, rgbf(fg), rgbf(bg), bold, wide, selected, search_hit, link);
            }
        }
    }

    pub fn theme(&self) -> Theme {
        let t = |c: Rgb| (c.r, c.g, c.b);
        Theme {
            fg: t(self.default_fg),
            bg: bg(),
            ansi: std::array::from_fn(|i| t(self.palette[i])),
            intense: INTENSE_STYLE.load(Ordering::Relaxed),
        }
    }

    /// The live terminal as escape sequences: written to a freshly reset terminal of the
    /// same size, they give the same screen, cursor and input modes, with up to
    /// `SNAPSHOT_HISTORY` lines of scrollback above. Colours are written as the program
    /// set them (default, indexed or RGB), so the reader needs `theme` to match. Reads the
    /// live grid whatever the local view is scrolled to.
    ///
    /// Not carried: the primary screen while the alternate one is up (`feed` asks a tap to
    /// resync when it returns), scroll margins, saved cursor, character sets, hyperlinks
    /// and the kitty keyboard modes.
    pub fn snapshot_ansi(&self) -> Vec<u8> {
        use std::fmt::Write;
        let grid = self.term.grid();
        let mode = *self.term.mode();
        let rows = self.term.screen_lines() as i32;
        let cols = self.term.columns();
        let alt = mode.contains(TermMode::ALT_SCREEN);
        let first = if alt { 0 } else { -(grid.history_size().min(SNAPSHOT_HISTORY) as i32) };
        let mut out = String::with_capacity((rows - first) as usize * cols);
        if alt {
            out.push_str("\x1b[?1049h");
        }
        out.push_str("\x1b[H");
        let plain = Pen::default();
        let mut pen = plain;
        for l in first..rows {
            let line = &grid[Line(l)];
            // A row that wrapped is written to its last column so the reader's own
            // autowrap joins it to the next one, as it was here.
            let wrapped = cols > 0 && line[Column(cols - 1)].flags.contains(Flags::WRAPLINE);
            let end = if wrapped {
                cols
            } else {
                (0..cols).rev().find(|&c| !Pen::of(&line[Column(c)]).is_blank(line[Column(c)].c)).map_or(0, |c| c + 1)
            };
            for c in 0..end {
                let cell = &line[Column(c)];
                if cell.flags.intersects(Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER) {
                    continue;
                }
                let want = Pen::of(cell);
                if want != pen {
                    want.write(&mut out);
                    pen = want;
                }
                out.push(if (cell.c as u32) < 0x20 { ' ' } else { cell.c });
                for &z in cell.zerowidth().unwrap_or_default() {
                    out.push(z);
                }
            }
            if !wrapped && l < rows - 1 {
                // Reset first: a line feed that scrolls fills the new row with the
                // current background.
                if pen != plain {
                    out.push_str("\x1b[0m");
                    pen = plain;
                }
                out.push_str("\r\n");
            }
        }
        let cursor = &grid.cursor;
        let _ = write!(out, "\x1b[0m\x1b[{};{}H", cursor.point.line.0.max(0) + 1, cursor.point.column.0 + 1);
        let template = Pen::of(&cursor.template);
        if template != plain {
            template.write(&mut out);
        }
        for (flag, on, seq) in [
            (TermMode::SHOW_CURSOR, false, "\x1b[?25l"),
            (TermMode::LINE_WRAP, false, "\x1b[?7l"),
            (TermMode::APP_CURSOR, true, "\x1b[?1h"),
            (TermMode::APP_KEYPAD, true, "\x1b="),
            (TermMode::ORIGIN, true, "\x1b[?6h"),
            (TermMode::INSERT, true, "\x1b[4h"),
            (TermMode::LINE_FEED_NEW_LINE, true, "\x1b[20h"),
            (TermMode::BRACKETED_PASTE, true, "\x1b[?2004h"),
            (TermMode::MOUSE_REPORT_CLICK, true, "\x1b[?1000h"),
            (TermMode::MOUSE_DRAG, true, "\x1b[?1002h"),
            (TermMode::MOUSE_MOTION, true, "\x1b[?1003h"),
            (TermMode::UTF8_MOUSE, true, "\x1b[?1005h"),
            (TermMode::SGR_MOUSE, true, "\x1b[?1006h"),
        ] {
            if mode.contains(flag) == on {
                out.push_str(seq);
            }
        }
        out.into_bytes()
    }

    fn resolve(&self, color: Color, is_fg: bool) -> Rgb {
        match color {
            Color::Spec(rgb) => rgb,
            Color::Indexed(i) => self.palette[i as usize],
            Color::Named(named) => match named {
                NamedColor::Foreground => self.default_fg,
                NamedColor::Background => term_bg(),
                other => {
                    let idx = other as usize;
                    if idx < 256 {
                        self.palette[idx]
                    } else if is_fg {
                        self.default_fg
                    } else {
                        term_bg()
                    }
                }
            },
        }
    }

    /// The "intense" (bright) foreground for a colour, à la xterm/Windows Terminal:
    /// the eight standard ANSI colours (0–7) map to their bright variants (8–15), the
    /// default foreground is lightened toward white, and everything else (already-bright
    /// palette entries, 256-cube, and explicit RGB) is left as the user set it.
    fn intense_fg(&self, color: Color) -> Rgb {
        match color {
            // Default foreground → bright white (palette 15), the classic "bold = bright"
            // behaviour. The default fg is already light (#ccc), so merely lightening it
            // was barely visible; the bright-white entry is clearly brighter.
            Color::Named(NamedColor::Foreground) => self.palette[15],
            Color::Named(n) if (n as usize) < 8 => self.palette[n as usize + 8],
            Color::Indexed(i) if (i as usize) < 8 => self.palette[i as usize + 8],
            other => self.resolve(other, true),
        }
    }
}

/// What SGR has to say about a cell, for `VtTerm::snapshot_ansi`.
#[derive(Clone, Copy, PartialEq)]
struct Pen {
    fg: Color,
    bg: Color,
    underline: Option<Color>,
    flags: Flags,
}

impl Default for Pen {
    fn default() -> Self {
        Pen {
            fg: Color::Named(NamedColor::Foreground),
            bg: Color::Named(NamedColor::Background),
            underline: None,
            flags: Flags::empty(),
        }
    }
}

impl Pen {
    const STYLE: Flags = Flags::BOLD
        .union(Flags::DIM)
        .union(Flags::ITALIC)
        .union(Flags::INVERSE)
        .union(Flags::HIDDEN)
        .union(Flags::STRIKEOUT)
        .union(Flags::ALL_UNDERLINES);

    fn of(cell: &alacritty_terminal::term::cell::Cell) -> Self {
        let flags = cell.flags & Self::STYLE;
        let underline = cell.underline_color().filter(|_| flags.intersects(Flags::ALL_UNDERLINES));
        Pen { fg: cell.fg, bg: cell.bg, underline, flags }
    }

    /// Whether a cell with this pen and character shows nothing on a cleared row, so a
    /// row's trailing run of them need not be written.
    fn is_blank(&self, c: char) -> bool {
        (c == ' ' || c == '\t' || c == '\0')
            && self.bg == Color::Named(NamedColor::Background)
            && !self.flags.intersects(Flags::INVERSE | Flags::STRIKEOUT | Flags::ALL_UNDERLINES)
    }

    fn write(&self, out: &mut String) {
        use std::fmt::Write;
        out.push_str("\x1b[0");
        for (flag, code) in [
            (Flags::BOLD, ";1"),
            (Flags::DIM, ";2"),
            (Flags::ITALIC, ";3"),
            (Flags::UNDERLINE, ";4"),
            (Flags::DOUBLE_UNDERLINE, ";4:2"),
            (Flags::UNDERCURL, ";4:3"),
            (Flags::DOTTED_UNDERLINE, ";4:4"),
            (Flags::DASHED_UNDERLINE, ";4:5"),
            (Flags::INVERSE, ";7"),
            (Flags::HIDDEN, ";8"),
            (Flags::STRIKEOUT, ";9"),
        ] {
            if self.flags.contains(flag) {
                out.push_str(code);
            }
        }
        for (color, base) in [(self.fg, 30), (self.bg, 40)] {
            match color {
                Color::Named(n) if (n as usize) < 8 => {
                    let _ = write!(out, ";{}", base + n as usize);
                }
                Color::Named(n) if (n as usize) < 16 => {
                    let _ = write!(out, ";{}", base + 60 + n as usize - 8);
                }
                Color::Named(_) => {}
                Color::Indexed(i) => {
                    let _ = write!(out, ";{};5;{i}", base + 8);
                }
                Color::Spec(c) => {
                    let _ = write!(out, ";{};2;{};{};{}", base + 8, c.r, c.g, c.b);
                }
            }
        }
        match self.underline {
            Some(Color::Spec(c)) => {
                let _ = write!(out, ";58:2::{}:{}:{}", c.r, c.g, c.b);
            }
            Some(Color::Indexed(i)) => {
                let _ = write!(out, ";58:5:{i}");
            }
            _ => {}
        }
        out.push('m');
    }
}

fn rgbf(c: Rgb) -> [f32; 3] {
    [c.r as f32 / 255.0, c.g as f32 / 255.0, c.b as f32 / 255.0]
}

/// http(s):// scheme length at `t[i]` (8 for `https://`, 7 for `http://`), else
/// `None`.
fn url_scheme_len(t: &[char], i: usize) -> Option<usize> {
    let at = |p: &[char]| t.len() - i >= p.len() && t[i..i + p.len()] == *p;
    if at(&['h', 't', 't', 'p', 's', ':', '/', '/']) {
        Some(8)
    } else if at(&['h', 't', 't', 'p', ':', '/', '/']) {
        Some(7)
    } else {
        None
    }
}

/// Spans `(start, end_exclusive)` of http(s) URLs in a single row's chars,
/// matching the web `URL_RE = /(https?:\/\/[^\s'"<>` ` ` `]+)/` plus its trailing-
/// punctuation trim. Single-row only (a URL does not wrap across rows).
fn url_spans(text: &[char]) -> Vec<(usize, usize)> {
    // Trailing chars stripped from a match end (web `/[.,;:!?)\]}'"]+$/`).
    const TRAIL: &[char] = &['.', ',', ';', ':', '!', '?', ')', ']', '}', '\'', '"'];
    // A URL body stops at whitespace or any of `'"<>` plus a backtick.
    let is_url_char = |c: char| !c.is_whitespace() && !matches!(c, '\'' | '"' | '<' | '>' | '`');
    let n = text.len();
    let mut spans = Vec::new();
    let mut i = 0;
    while i < n {
        if let Some(len) = url_scheme_len(text, i) {
            let body = i + len;
            let mut j = body;
            while j < n && is_url_char(text[j]) {
                j += 1;
            }
            if j > body {
                let mut end = j;
                while end > body && TRAIL.contains(&text[end - 1]) {
                    end -= 1;
                }
                spans.push((i, end));
            }
            i = j.max(i + 1);
        } else {
            i += 1;
        }
    }
    spans
}

/// Expand an inclusive match range (line-major) into its `(abs_line, col)` cells,
/// clamped to the grid width — for O(1) per-cell highlight lookups.
fn expand_match(m: &RangeInclusive<Point>, cols: usize, out: &mut HashSet<(i32, usize)>) {
    let (s, e) = (m.start(), m.end());
    let last = cols.saturating_sub(1);
    let mut line = s.line.0;
    while line <= e.line.0 {
        let c0 = if line == s.line.0 { s.column.0 } else { 0 };
        let c1 = if line == e.line.0 { e.column.0 } else { last };
        for c in c0..=c1.min(last) {
            out.insert((line, c));
        }
        if line - s.line.0 > 100_000 {
            break; // safety against a degenerate range
        }
        line += 1;
    }
}

/// Default foreground — the platform terminal default, matching the web themes:
/// iTerm2 white on macOS, Campbell light-grey on Windows.
fn default_fg() -> Rgb {
    #[cfg(windows)]
    {
        Rgb { r: 0xcc, g: 0xcc, b: 0xcc }
    }
    #[cfg(not(windows))]
    {
        Rgb { r: 0xff, g: 0xff, b: 0xff }
    }
}

fn build_palette() -> [Rgb; 256] {
    let mut p = [Rgb { r: 0, g: 0, b: 0 }; 256];
    // ANSI 0-15 = the platform palette the web app uses (iTerm2 on macOS,
    // Campbell on Windows). Order: black, red, green, yellow, blue, magenta,
    // cyan, white, then the eight bright variants.
    #[cfg(not(windows))]
    const ANSI: [(u8, u8, u8); 16] = [
        (0x00, 0x00, 0x00), (0xc9, 0x1b, 0x00), (0x00, 0xc2, 0x00), (0xc7, 0xc4, 0x00),
        (0x02, 0x25, 0xc7), (0xca, 0x30, 0xc7), (0x00, 0xc5, 0xc7), (0xc7, 0xc7, 0xc7),
        (0x68, 0x68, 0x68), (0xff, 0x6e, 0x67), (0x5f, 0xfa, 0x68), (0xff, 0xfc, 0x67),
        (0x68, 0x71, 0xff), (0xff, 0x77, 0xff), (0x60, 0xfd, 0xff), (0xff, 0xff, 0xff),
    ];
    #[cfg(windows)]
    const ANSI: [(u8, u8, u8); 16] = [
        (0x0c, 0x0c, 0x0c), (0xc5, 0x0f, 0x1f), (0x13, 0xa1, 0x0e), (0xc1, 0x9c, 0x00),
        (0x00, 0x37, 0xda), (0x88, 0x17, 0x98), (0x3a, 0x96, 0xdd), (0xcc, 0xcc, 0xcc),
        (0x76, 0x76, 0x76), (0xe7, 0x48, 0x56), (0x16, 0xc6, 0x0c), (0xf9, 0xf1, 0xa5),
        (0x3b, 0x78, 0xff), (0xb4, 0x00, 0x9e), (0x61, 0xd6, 0xd6), (0xf2, 0xf2, 0xf2),
    ];
    for (i, &(r, g, b)) in ANSI.iter().enumerate() {
        p[i] = Rgb { r, g, b };
    }
    let steps = [0u8, 95, 135, 175, 215, 255];
    let mut idx = 16usize;
    for r in 0..6 {
        for g in 0..6 {
            for b in 0..6 {
                p[idx] = Rgb { r: steps[r], g: steps[g], b: steps[b] };
                idx += 1;
            }
        }
    }
    for i in 0..24u8 {
        let v = 8 + i * 10;
        p[232 + i as usize] = Rgb { r: v, g: v, b: v };
    }
    p
}

#[cfg(test)]
mod tests {
    use super::url_spans;
    use crate::agent::claude::PROFILE as CLAUDE;

    /// Run the URL scanner over `s` and return the matched substrings.
    fn matches(s: &str) -> Vec<String> {
        let chars: Vec<char> = s.chars().collect();
        url_spans(&chars).into_iter().map(|(a, b)| chars[a..b].iter().collect()).collect()
    }

    #[test]
    fn detects_basic_url() {
        assert_eq!(matches("see https://example.com for info"), vec!["https://example.com"]);
        assert_eq!(matches("http://a.b/c?x=1&y=2"), vec!["http://a.b/c?x=1&y=2"]);
    }

    #[test]
    fn trims_trailing_punctuation() {
        assert_eq!(matches("visit https://example.com."), vec!["https://example.com"]);
        assert_eq!(matches("(see https://example.com)"), vec!["https://example.com"]);
        assert_eq!(matches("https://ex.com/path!?"), vec!["https://ex.com/path"]);
    }

    #[test]
    fn stops_at_quotes_and_spaces() {
        assert_eq!(matches("\"https://a.com\" and https://b.com"), vec!["https://a.com", "https://b.com"]);
        assert_eq!(matches("<https://a.com>"), vec!["https://a.com"]);
    }

    #[test]
    fn ignores_non_http_and_bare_scheme() {
        assert!(matches("ftp://a.com no match").is_empty());
        assert!(matches("just text, no colon-slash").is_empty());
        assert!(matches("http://").is_empty()); // scheme with no body
    }

    // Waiting on agents holds the pane. A turn that left a shell running is a turn end
    // like any other, whatever its summary line says.
    #[test]
    fn only_a_wait_on_agents_is_seen_as_one() {
        let seen = |line: &str| {
            let mut t = super::VtTerm::new(80, 4);
            t.feed(line.as_bytes());
            t.screen_state(&CLAUDE).waiting
        };
        assert!(seen("✳ Waiting for 2 background agents to finish"));
        assert!(!seen("✻ Brewed for 14m 1s · done 11:40 PM · 1 shell still running"));
        assert!(!seen("✻ Brewed for 14m 1s · done 11:40 PM"));
    }

    // The shell count is read under the cursor, where the chrome is: the mode line keeps
    // it up for as long as the shell runs, while the summary line above scrolls away.
    #[test]
    fn the_footer_count_of_background_shells_is_read_under_the_cursor() {
        let shells = |footer: &str| {
            let mut t = super::VtTerm::new(80, 8);
            let rule = "────────────────────────────────────────";
            let lines = ["✻ Cogitated for 4s · done 12:12 AM · 2 shells still running", rule, "❯ ", rule, footer];
            t.feed(lines.join("\r\n").as_bytes());
            t.feed(b"\x1b[3;3H");
            t.screen_state(&CLAUDE).shells
        };
        assert_eq!(shells("  ⏸ manual mode on · 2 shells"), Some(2));
        assert_eq!(shells("  ⏸ manual mode on"), Some(0));
        // No chrome under the cursor (a chooser over the box): the count is unknown.
        assert_eq!(shells("  ↑/↓ to navigate · Enter to select"), None);
    }

    // Claude's input box as 2.1.330 draws it (captured in a ConPTY): the cursor on the
    // draft's last line and the placeholders dim. Typing mid-turn drops the interrupt
    // hint while the mode line stays, which read as a turn end until the draft was seen.
    #[test]
    fn only_typed_text_in_the_input_box_is_a_draft() {
        let rule = "────────────────────────────────────────";
        let screen_under = |top: &str, input: &[&str], footer: &str, cursor: &str| {
            let mut t = super::VtTerm::new(80, 10);
            let mut lines = vec!["✶ Accomplishing… (1s · ↓ 2 tokens)", top];
            lines.extend_from_slice(input);
            lines.extend_from_slice(&[rule, footer]);
            t.feed(lines.join("\r\n").as_bytes());
            t.feed(cursor.as_bytes());
            let st = t.screen_state(&CLAUDE);
            (st.working, st.idle_box, st.draft)
        };
        let screen = |input: &[&str], footer: &str, cursor: &str| screen_under(rule, input, footer, cursor);
        let mode = "  ⏵⏵ auto mode on (shift+tab to cycle)";
        let working = "  ⏵⏵ auto mode on (shift+tab to cycle) · esc to interrupt";

        assert_eq!(screen(&["❯ "], working, "\x1b[3;3H"), (true, true, Some(false)));
        // The keystroke that dropped the hint.
        assert_eq!(screen(&["❯ hello"], mode, "\x1b[3;8H"), (false, true, Some(true)));
        // Wrapped: the cursor is on the second line, the prompt glyph on the first.
        let wrapped = ["❯ hello reply only with the word OK reply only with the word", "  OK reply only"];
        assert_eq!(screen(&wrapped, mode, "\x1b[4;18H"), (false, true, Some(true)));
        // Placeholders: the idle suggestion, and a draft sent with Enter mid-turn.
        let tip = "❯ \x1b[2mTry \"fix lint errors\"\x1b[22m";
        assert_eq!(screen(&[tip], mode, "\x1b[3;3H"), (false, true, Some(false)));
        let queued = "❯ \x1b[2mPress up to edit queued messages\x1b[22m";
        assert_eq!(screen(&[queued], working, "\x1b[3;3H"), (true, true, Some(false)));
        // The cursor out on the footer, mid-repaint: no reading.
        assert_eq!(screen(&["❯ hello"], mode, "\x1b[5;3H").2, None);
        // The plain form as a real pane drew it (2.1.332): `>` and a no-break space.
        assert_eq!(screen(&[">\u{a0}a"], mode, "\x1b[3;4H"), (false, true, Some(true)));
        assert_eq!(screen(&[">\u{a0}"], working, "\x1b[3;3H"), (true, true, Some(false)));
        // A named session: Claude writes the name into the top border (a real pane, 2.1.332).
        let named = "────────────────────────────────── admin-overhaul-map-stats ─";
        assert_eq!(screen_under(named, &[">\u{a0}d"], mode, "\x1b[3;4H"), (false, true, Some(true)));
        assert_eq!(screen_under(named, &["❯ hello"], mode, "\x1b[3;8H"), (false, true, Some(true)));
        assert_eq!(screen_under(named, &[">\u{a0}"], working, "\x1b[3;3H"), (true, true, Some(false)));
    }

    // With the input box on screen, the row has to be the last thing above it. The
    // aborted wait is the screen from the bug report: the row is still there, with
    // Claude's own note that the agents stopped written under it.
    #[test]
    fn background_work_counts_only_as_the_last_row_above_the_input_box() {
        let screen = |lines: &[&str]| {
            let mut t = super::VtTerm::new(80, 12);
            t.feed(lines.join("\r\n").as_bytes());
            t.screen_state(&CLAUDE).waiting
        };
        let rule = "────────────────────────────────────────";
        let footer = "⏵⏵ auto mode on (shift+tab to cycle) · ← 1 agent";

        // Still waiting: the row is the last thing above the box.
        assert!(screen(&[
            "● Launching two agents.",
            "",
            "✳ Waiting for 2 background agents to finish",
            "",
            "",
            rule,
            "❯ ",
            rule,
            footer,
        ]));
        // Aborted: the same row, with the stop note written under it.
        assert!(!screen(&[
            "✳ Waiting for 2 background agents to finish",
            "",
            "● All background agents stopped",
            "",
            "",
            rule,
            "❯ ",
            rule,
            footer,
        ]));
        // A prompt the user sent after it, echoed below the row.
        assert!(!screen(&[
            "✳ Waiting for 2 background agents to finish",
            "",
            "> run the tests",
            "",
            rule,
            "❯ ",
            rule,
        ]));
        // Nor does the task list Claude draws under it.
        assert!(screen(&[
            "\u{2733} Waiting for 2 background agents to finish",
            "  \u{23bf}  \u{2714} Read the logs",
            "     \u{25fc} Fix the parser",
            "     \u{25fb} Run the tests",
            "",
            rule,
            "\u{276f} ",
            rule,
        ]));
        // Claude's plain fallback draws the prompt as `>`; inside the box it counts.
        assert!(screen(&["\u{2733} Waiting for 1 background agent to finish", "", rule, "> ", rule]));
        assert!(!screen(&[
            "\u{2733} Waiting for 1 background agent to finish",
            "",
            "\u{25cf} All background agents stopped",
            "",
            rule,
            "> ",
            rule,
        ]));
        // Text being typed into the box does not hide the row above it.
        assert!(screen(&[
            "✳ Waiting for 1 background agent to finish",
            "",
            rule,
            "❯ and then check the logs",
            rule,
        ]));
    }

    /// Scrolling (wheel or drag auto-scroll) while a selection drag is active must
    /// keep extending the marked region: scroll the view, then re-extend to the same
    /// screen row — the selection should grow to cover the lines scrolled into view.
    // Every change the renderer must draw moves the generation; the renderer relies on
    // this to skip frames whose inputs are unchanged.
    #[test]
    fn generation_moves_with_every_visible_change() {
        let mut t = super::VtTerm::new(20, 4);
        let mut last = t.generation();
        let mut step = |t: &mut super::VtTerm, what: &str| {
            assert!(t.generation() > last, "{what} did not bump the generation");
            last = t.generation();
        };
        t.feed(b"hello\r\n");
        step(&mut t, "feed");
        t.resize(30, 5);
        step(&mut t, "resize");
        t.scroll(1);
        step(&mut t, "scroll");
        t.scroll_to_bottom();
        step(&mut t, "scroll_to_bottom");
        t.start_selection(0, 0, false, super::SelectKind::Simple);
        step(&mut t, "start_selection");
        t.update_selection(0, 3, true);
        step(&mut t, "update_selection");
        t.clear_selection();
        step(&mut t, "clear_selection");
        t.set_search("hell");
        step(&mut t, "set_search");
        t.clear_search();
        step(&mut t, "clear_search");
        t.set_history(100);
        step(&mut t, "set_history");
        t.clear();
        step(&mut t, "clear");
    }

    // Shrinking the history drops the oldest lines and reports the smaller size; growing
    // it back gives capacity, not content.
    #[test]
    fn history_shrinks_and_regrows_on_demand() {
        let mut t = super::VtTerm::new(10, 2);
        for i in 0..60 {
            t.feed(format!("L{i:02}\r\n").as_bytes());
        }
        assert!(t.scroll_state().1 >= 50, "lines scrolled into history");
        t.set_history(20);
        assert_eq!(t.scroll_state().1, 20);
        t.set_history(5000);
        assert_eq!(t.scroll_state().1, 20, "growing the cap does not bring lines back");
        for i in 0..30 {
            t.feed(format!("M{i:02}\r\n").as_bytes());
        }
        assert_eq!(t.scroll_state().1, 50);
    }

    #[test]
    fn selection_extends_while_scrolling() {
        use super::{SelectKind, VtTerm};
        let mut t = VtTerm::new(10, 4);
        // 20 lines L00..L19 → last 4 visible, the rest in scrollback.
        let mut s = String::new();
        for i in 0..20 {
            if i > 0 {
                s.push_str("\r\n");
            }
            s.push_str(&format!("L{i:02}"));
        }
        t.feed(s.as_bytes());

        // Anchor at the bottom visible row, then scroll up 4 lines and re-extend to the
        // same screen row (what the wheel / auto-scroll handlers do via drag_cell).
        t.start_selection(3, 0, false, SelectKind::Simple);
        let before = t.selection_text().unwrap_or_default();
        t.scroll(4);
        t.update_selection(3, 9, true);
        let after = t.selection_text().unwrap_or_default();

        assert!(
            after.lines().count() > before.lines().count(),
            "scrolling while selecting should extend the selection: before={before:?} after={after:?}"
        );
    }

    /// Feed `s` to a fresh 80x24 term and ask whether Claude's chrome is on screen.
    /// The cursor ends up wherever `s` leaves it, which is what the scan anchors to.
    fn chrome(s: &str) -> bool {
        use super::VtTerm;
        let mut t = VtTerm::new(80, 24);
        t.feed(s.as_bytes());
        t.chrome(&CLAUDE)
    }

    /// Claude's rendered shape: an input box holding the cursor, then its hint line
    /// one row below. `\x1b[A` walks the cursor back up into the box, which is where
    /// Claude leaves it.
    fn claude_screen(hint: &str) -> String {
        format!("> \r\n{hint}\x1b[A\x1b[C\x1b[C")
    }

    #[test]
    fn detects_claude_chrome_in_every_mode() {
        // The hint line Claude draws in its default mode, and the label it shows
        // instead in each of the other three (verified against the shipped CLI).
        assert!(chrome(&claude_screen("? for shortcuts")));
        assert!(chrome(&claude_screen("\u{23f5}\u{23f5} auto mode on (shift+tab to cycle)")));
        assert!(chrome(&claude_screen("\u{23f5}\u{23f5} accept edits on (shift+tab to cycle)")));
        assert!(chrome(&claude_screen("\u{23f5} plan mode on (shift+tab to cycle)")));
        // Observed in v2.1.263: the default mode names itself, and the line carries
        // both the label and the shortcuts hint.
        assert!(chrome(&claude_screen(
            "\u{23f5} manual mode on \u{b7} ? for shortcuts \u{b7} + for agents"
        )));
        // The label alone, in case a future layout drops the hint.
        assert!(chrome(&claude_screen("\u{23f5} manual mode on")));
    }

    #[test]
    fn detects_claude_chrome_with_a_status_line_between() {
        // A user statusLine renders between the box and the hint, pushing the hint
        // further from the cursor. It must still be found.
        assert!(chrome("> \r\nmdl:opus | ctx:13%/1000K\r\n? for shortcuts\x1b[A\x1b[A"));
    }

    // Transcribed from a real `claude` session captured through a PTY, cursor row
    // included: the input box, its bottom border, a warning line, the user's
    // statusLine, then the mode line. That is 4 rows between the cursor and the only
    // marker, which is what sizes the scan window, so this pins the real geometry
    // rather than an idealised version of it.
    #[test]
    fn detects_chrome_in_a_captured_real_session() {
        let screen = concat!(
            "\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\r\n",
            "\u{276f} Try \"refactor <filepath>\"\r\n",
            "\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}\r\n",
            "  \u{26a0} Transcript saving is off\r\n",
            "  mdl:opus | ctx: no data | tokens: no data | fld:arbiter-app[main]\r\n",
            "  \u{23f5}\u{23f5} auto mode on (shift+tab to cycle)",
            // Claude leaves the cursor in the input box, 4 rows back up.
            "\x1b[4A\x1b[3C",
        );
        assert!(chrome(screen));
    }

    // Claude 2.1.28x: the interrupt hint in the footer, the spinner row above the box
    // carrying no hint of its own.
    #[test]
    fn working_is_read_from_the_footer_hint() {
        let working = |s: &str| {
            let mut t = super::VtTerm::new(80, 24);
            t.feed(s.as_bytes());
            t.screen_state(&CLAUDE).working
        };
        let rule = "\u{2500}\u{2500}\u{2500}\u{2500}\u{2500}";
        let screen = |footer: &str| {
            format!("\u{273b} Pondering\u{2026} (12s)\r\n{rule}\r\n\u{276f} \r\n{rule}\r\n  {footer}\x1b[2A\x1b[2C")
        };
        assert!(working(&screen("esc to interrupt")));
        assert!(working(&screen("\u{23f5}\u{23f5} auto mode on (shift+tab to cycle) \u{b7} esc to interrupt")));
        assert!(!working(&screen("? for shortcuts")));
        assert!(!working(&screen("\u{23f5}\u{23f5} auto mode on (shift+tab to cycle)")));
        // The hint left in the transcript above the prompt is history.
        assert!(!working("  esc to interrupt\r\n\r\n\u{276f} "));
    }

    // Titles and bells come out of the parse as signals, split across feeds or not, with
    // either terminator; a BEL that ends an OSC is not a bell.
    #[test]
    fn titles_and_bells_are_signals() {
        use crate::term_signal::TermSignal;
        let mut t = super::VtTerm::new(20, 4);
        t.feed(b"\x1b]0;\xe2\xa0\x8b work");
        t.feed(b"ing\x07\x07\x1b]2;done\x1b\\");
        assert_eq!(
            t.take_signals(),
            vec![TermSignal::Title("\u{280b} working".into()), TermSignal::Bell, TermSignal::Title("done".into())]
        );
        assert!(t.take_signals().is_empty(), "drained");
    }

    // A remote pane with no agent bound yet is told which agent it runs by the chrome,
    // and Codex's footer, which carries Claude's "? for shortcuts" beside its context
    // meter, must not pass for Claude's.
    #[test]
    fn detection_tells_the_agents_apart() {
        use crate::agent::AgentKind;
        let detect = |s: &str| {
            let mut t = super::VtTerm::new(80, 24);
            t.feed(s.as_bytes());
            t.detect()
        };
        assert_eq!(detect(&claude_screen("? for shortcuts")), Some(AgentKind::Claude));
        assert_eq!(detect(&claude_screen("  ? for shortcuts            100% context left")), Some(AgentKind::Codex));
        // A Claude whose own status line, a row of its own, speaks of context left.
        assert_eq!(
            detect("> \r\nmdl:opus | 72% context left\r\n? for shortcuts\x1b[A\x1b[A"),
            Some(AgentKind::Claude)
        );
        assert_eq!(detect("$ ls\r\nsrc\r\n$ "), None);
    }

    #[test]
    fn plain_shell_output_is_not_claude_chrome() {
        assert!(!chrome("$ cargo build --bin arbiter\r\n   Compiling arbiter-native v1.0.12"));
        assert!(!chrome("total 48\r\ndrwxr-xr-x  12 tre  staff   384 Sep  8 16:48 src"));
        // The bare prompt arrow is not enough: Claude's input box draws one, but so
        // do plenty of shell prompts.
        assert!(!chrome("\u{276f} "));
    }

    #[test]
    fn chrome_above_the_cursor_stops_counting() {
        // The exit case, and the reason the scan is cursor-anchored. Claude's last
        // screen stays in the transcript, but the shell prompt that follows puts the
        // cursor BELOW it, so the stale hint must not keep the pane marked as Claude.
        // Two rows of separation is the tight case: a bottom-anchored window would
        // still match here.
        assert!(!chrome("? for shortcuts\r\n\r\n$ "));
        // Also true when it is only one row up.
        assert!(!chrome("? for shortcuts\r\n$ "));
    }

    // A hidden cursor stays drawn where it was for the grace period, then goes; showing
    // it again puts it back where the program has it.
    #[test]
    fn a_hidden_cursor_lingers_for_the_grace_period() {
        let mut t = super::VtTerm::new(20, 5);
        t.feed(b"ab");
        assert_eq!(t.cursor(), (0, 2, true));
        t.feed(b"\x1b[?25l\x1b[H");
        assert_eq!(t.cursor(), (0, 2, true), "still drawn where it was, not where the program moved it");
        assert!(t.cursor_grace_remaining().is_some());
        t.hidden_since = Some(std::time::Instant::now() - super::CURSOR_HIDE_GRACE - std::time::Duration::from_millis(1));
        assert_eq!(t.cursor(), (0, 2, false));
        assert!(t.cursor_grace_remaining().is_none());
        t.feed(b"\x1b[?25h");
        assert_eq!(t.cursor(), (0, 0, true));
    }

    /// Every line a snapshot covers, cell by cell, plus the cursor and the modes it sets.
    fn picture(t: &super::VtTerm) -> Vec<String> {
        use super::{Column, Flags, Line, Pen, TermMode, SNAPSHOT_HISTORY};
        use alacritty_terminal::grid::Dimensions;
        let grid = t.term.grid();
        let cols = t.term.columns();
        let first = -(grid.history_size().min(SNAPSHOT_HISTORY) as i32);
        let mut out = Vec::new();
        for l in first..t.term.screen_lines() as i32 {
            let line = &grid[Line(l)];
            let mut row = format!("{l}:");
            for c in 0..cols {
                let cell = &line[Column(c)];
                let pen = Pen::of(cell);
                let ch = if matches!(cell.c, '\t' | '\0') { ' ' } else { cell.c };
                let layout = cell.flags
                    & (Flags::WRAPLINE | Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER | Flags::LEADING_WIDE_CHAR_SPACER);
                row += &format!(
                    "[{ch}{:?} {:?} {:?} {:?} {:?} {:?}]",
                    cell.zerowidth().unwrap_or_default(),
                    pen.fg,
                    pen.bg,
                    pen.underline,
                    pen.flags,
                    layout
                );
            }
            out.push(row);
        }
        let carried = TermMode::SHOW_CURSOR
            | TermMode::LINE_WRAP
            | TermMode::APP_CURSOR
            | TermMode::APP_KEYPAD
            | TermMode::ORIGIN
            | TermMode::INSERT
            | TermMode::LINE_FEED_NEW_LINE
            | TermMode::BRACKETED_PASTE
            | TermMode::MOUSE_MODE
            | TermMode::UTF8_MOUSE
            | TermMode::SGR_MOUSE
            | TermMode::ALT_SCREEN;
        out.push(format!("cursor {:?} pen {:?}", grid.cursor.point, Pen::of(&grid.cursor.template).flags));
        out.push(format!("modes {:?}", *t.term.mode() & carried));
        out
    }

    fn assert_snapshot_reproduces(cols: usize, rows: usize, input: &[u8]) {
        let mut a = super::VtTerm::new(cols, rows);
        a.feed(input);
        let snapshot = a.snapshot_ansi();
        let mut b = super::VtTerm::new(cols, rows);
        b.feed(&snapshot);
        let (pa, pb) = (picture(&a), picture(&b));
        assert_eq!(pa.len(), pb.len(), "line count; snapshot: {:?}", String::from_utf8_lossy(&snapshot));
        for (x, y) in pa.iter().zip(&pb) {
            assert_eq!(x, y, "snapshot: {:?}", String::from_utf8_lossy(&snapshot));
        }
    }

    #[test]
    fn a_snapshot_reproduces_styles_and_colours() {
        assert_snapshot_reproduces(
            30,
            6,
            "plain \x1b[1mbold\x1b[0m \x1b[2;3mdim italic\x1b[0m\r\n\
             \x1b[31mred \x1b[92mbright \x1b[38;5;208mindexed \x1b[38;2;1;2;3mrgb\x1b[0m\r\n\
             \x1b[44m on blue \x1b[0m \x1b[7minverse\x1b[0m \x1b[9mstrike\x1b[0m\r\n\
             \x1b[4:3;58:2::255:0:0mcurly\x1b[0m \x1b[21mdouble\x1b[0m \x1b[8mhidden\x1b[0m\r\n\
             \x1b[41m\x1b[K\x1b[0m\r\n\
             tab\there e\u{301} \x1b[35mleft on"
                .as_bytes(),
        );
    }

    #[test]
    fn a_snapshot_reproduces_wide_characters_and_wrapped_rows() {
        assert_snapshot_reproduces(
            10,
            5,
            "中文字 ab\r\n0123456789abcdefghijKLMNO\r\n12345678中x\r\n0123456789\r\nend".as_bytes(),
        );
    }

    #[test]
    fn a_snapshot_carries_scrollback() {
        let mut input = Vec::new();
        for i in 0..40 {
            input.extend_from_slice(format!("\x1b[3{}mline {i}\x1b[0m\r\n", i % 8).as_bytes());
        }
        input.extend_from_slice(b"$ ");
        assert_snapshot_reproduces(20, 6, &input);
    }

    #[test]
    fn a_snapshot_carries_the_cursor_and_the_modes() {
        assert_snapshot_reproduces(
            20,
            5,
            b"one\r\ntwo\r\nthree\x1b[2;2H\x1b[?25l\x1b[?1h\x1b=\x1b[?2004h\x1b[?1002h\x1b[?1006h\x1b[4h",
        );
        assert_snapshot_reproduces(20, 5, b"shell\r\n\x1b[?1049h\x1b[2J\x1b[H\x1b[42m full screen \x1b[0m\x1b[3;4Hx");
        assert_snapshot_reproduces(20, 5, b"\x1b[?7l\x1b[?1000h\x1b[?1003h\x1b[20h");
    }

    #[test]
    fn a_snapshot_reads_the_live_screen_when_the_view_is_scrolled() {
        let mut a = super::VtTerm::new(20, 4);
        for i in 0..20 {
            a.feed(format!("line {i}\r\n").as_bytes());
        }
        let live = a.snapshot_ansi();
        a.scroll(5);
        assert_eq!(a.snapshot_ansi(), live);
    }

    #[derive(Default)]
    struct Recorded(std::sync::Mutex<Vec<String>>);
    impl super::TermTap for Recorded {
        fn output(&self, bytes: &[u8]) {
            self.0.lock().unwrap().push(String::from_utf8_lossy(bytes).into_owned());
        }
        fn resync(&self) {
            self.0.lock().unwrap().push("<resync>".into());
        }
    }

    // A viewer is resynced exactly when the bytes it was given stop being enough: the
    // grid changed size, or the program left an alternate screen the viewer may have
    // joined on.
    #[test]
    fn a_tap_gets_the_output_and_is_resynced_on_a_resize_and_on_leaving_the_alt_screen() {
        let tap = std::sync::Arc::new(Recorded::default());
        let mut t = super::VtTerm::new(20, 5);
        t.feed(b"before");
        t.set_tap(Some(tap.clone()));
        t.feed(b"a");
        t.feed(b"\x1b[?1049h");
        t.feed(b"b");
        t.feed(b"\x1b[?1049l");
        t.resize(30, 5);
        t.set_tap(None);
        t.feed(b"after");
        assert_eq!(*tap.0.lock().unwrap(), ["a", "\x1b[?1049h", "b", "<resync>", "<resync>"]);
    }
}
