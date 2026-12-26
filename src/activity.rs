//! The activity log's model: what kind of work each tool call is, and the log of what one
//! pane's agent has been doing. Pure and synchronous: `AgentHandle` feeds it from the
//! agent's hook events, the UI shows it (`src/bin/activity_log.rs`).
//!
//! What it keeps is names, never content: a file's last two path components, a command's
//! name (and a subcommand from a fixed list), a host, a server and tool name. The
//! classification runs in the hook process (`agent::claude`), so a tool's input (a file
//! being written, a command line) never reaches the event log at all. Two things beside
//! names: a file tool's whole path, so the log can open the file, and how many lines an
//! edit added and removed, counted in the hook process from the agent's own diff.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The kind of work a call is; its log line takes a colour and an icon from it. The serde
/// names are the event log's. The order is `Category::ALL`'s, which `index` relies on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Category {
    /// The person at the keyboard: a question for them, the plan, the task list.
    You,
    Memory,
    Files,
    Shell,
    Web,
    Browser,
    /// MCP servers, and tools this build does not know.
    Tools,
    Skills,
    Agents,
}

impl Category {
    pub const ALL: [Category; 9] = [
        Category::You,
        Category::Memory,
        Category::Files,
        Category::Shell,
        Category::Web,
        Category::Browser,
        Category::Tools,
        Category::Skills,
        Category::Agents,
    ];

    /// Its place in `ALL`.
    pub fn index(self) -> usize {
        self as usize
    }

    pub fn name(self) -> &'static str {
        match self {
            Category::You => "You",
            Category::Memory => "Memory",
            Category::Files => "Files",
            Category::Shell => "Shell",
            Category::Web => "Web",
            Category::Browser => "Browser",
            Category::Tools => "Tools",
            Category::Skills => "Skills",
            Category::Agents => "Agents",
        }
    }
}

/// How a call stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    Running,
    Ok,
    Failed,
    /// Interrupted by the user: not an error.
    Stopped,
}

/// One tool call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Call {
    /// The agent's id for it (`tool_use_id`).
    pub id: String,
    pub category: Category,
    /// What it does, in a word (see `Classified::verb`).
    pub verb: String,
    pub label: String,
    /// The file a file tool worked on, whole (see `Classified::path`).
    pub path: Option<String>,
    /// The sub-agent thread it belongs to (`Line::Thread::slot`); None for the main loop.
    pub thread: Option<u8>,
    pub started_ms: u64,
    pub ended_ms: Option<u64>,
    /// How long the call ran, as the agent measured it (Claude's `duration_ms`). The two
    /// timestamps above are when Arbiter heard of the start and the end, which the event
    /// log's batching can put in the same moment.
    pub took_ms: Option<u64>,
    pub status: Status,
    /// Lines added and removed, for a call that changed a file (see `changed_lines`).
    pub lines: Option<(u32, u32)>,
}

impl Call {
    /// How long the call ran, or has run so far at `now`: the agent's own measure when
    /// it gave one.
    pub fn duration(&self, now: u64) -> u64 {
        self.took_ms.unwrap_or_else(|| self.ended_ms.unwrap_or(now).saturating_sub(self.started_ms))
    }
}

/// What the agent stopped to ask the user.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ask {
    Question,
    /// A plan to approve.
    Plan,
    /// Permission for a call.
    Approval,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    Yes,
    No,
}

/// The agent waiting on the user: a question, a plan, a permission. Claude starts the
/// call first and then asks, so the call is already in the log; but the two hooks race,
/// and the call can also turn up just after.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pending {
    pub ask: Ask,
    /// What it asked about: an approval's call label, empty otherwise.
    pub label: String,
    /// The call it is about, by id, once known.
    call: Option<String>,
    /// That call as classified, to know it by while `call` is unknown.
    about: (Category, String, String),
    pub thread: Option<u8>,
    pub started_ms: u64,
    /// How long it waited for the user, once answered.
    pub waited_ms: Option<u64>,
    pub answer: Option<Answer>,
}

impl Pending {
    /// The answer in a word, or None while it waits.
    pub fn outcome(&self) -> Option<&'static str> {
        Some(match (self.ask, self.answer?) {
            (Ask::Question, Answer::Yes) => "answered",
            (Ask::Question, Answer::No) => "dismissed",
            (Ask::Plan, Answer::Yes) => "approved",
            (Ask::Plan, Answer::No) => "rejected",
            (Ask::Approval, Answer::Yes) => "allowed",
            (Ask::Approval, Answer::No) => "denied",
        })
    }

    /// How long it waited, or has waited so far at `now`.
    pub fn duration(&self, now: u64) -> u64 {
        self.waited_ms.unwrap_or_else(|| now.saturating_sub(self.started_ms))
    }

    fn answer(&mut self, answer: Answer, waited_ms: u64) {
        if self.answer.is_none() {
            self.answer = Some(answer);
            self.waited_ms = Some(waited_ms);
        }
    }
}

/// A line of the log that is not a tool call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// The user sent a prompt, which starts turn number `.0` (counted per log, so a log
    /// can fold a turn by it).
    Prompt(u32),
    /// The agent was woken by work it left running (a sub-agent's report).
    Report,
    /// A turn ended, `took_ms` after the prompt or report that started it when that is
    /// known, with `waiting` sub-agents still at work (the agent is paused, not done).
    Done { took_ms: Option<u64>, waiting: u32 },
    /// The user stopped the turn.
    Interrupted,
    /// Another conversation is live in the pane: a launch, a resume, a `/clear`.
    Conversation,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    Call(Call),
    Mark { mark: Mark, at_ms: u64 },
    Pending(Pending),
    /// A sub-agent started: its calls hang under this line. `slot` tells its threads
    /// apart (the UI gives each a colour); `name` is its type, empty when unknown.
    Thread { slot: u8, name: String, at_ms: u64 },
    /// The main loop had nothing running in the middle of a turn: the agent was thinking,
    /// or writing a reply or its next call, which no hook tells apart. `ended_ms` is None
    /// for the stretch it is in now, found only in a drawing's copy (`Board::add_thinking`).
    Thought { started_ms: u64, ended_ms: Option<u64> },
    /// What is left of an older prompt once its lines are gone: when it was sent, and what
    /// was done for it.
    Recap { at_ms: u64, tally: Tally },
}

/// Lines kept per pane, the recaps at the top not counted.
const KEEP: usize = 400;
/// Lines of recap kept: a few days of prompts.
const RECAPS: usize = 200;
/// Ends that may arrive before their starts (the hooks run async, so two processes race).
const EARLY_ENDS: usize = 32;
/// Sub-agents remembered by id, for the thread their late calls belong to.
const THREADS: usize = 64;
/// The shortest thought that gets a line. Every call has a second or two of the agent
/// writing it before it, and a line for each would double the log.
const THOUGHT_MIN_MS: u64 = 5_000;
/// How long the agent has been at it before the log says so: long enough that a quick run
/// of calls does not flicker.
const THINKING_MIN_MS: u64 = 1_000;
/// How late after an Esc a call's start can still be one from before it: a hook process,
/// and the event log's debounce.
const STRAGGLER_MS: u64 = 1_000;
/// How far back `Board::starts` goes.
pub const PACE_MINUTES: usize = 12;

/// What one pane's agent has been doing, across its conversations.
///
/// A prompt sent once the work before it is over starts the log over: that work stays
/// whole, for the UI to show folded, and whatever was kept before it shrinks to a recap
/// line per prompt. A prompt sent while the agent works belongs to the work under way.
#[derive(Clone, Debug, Default)]
pub struct Board {
    /// Oldest first: the recaps, the work finished last, the work under way.
    pub lines: VecDeque<Line>,
    /// How many of `lines`, from the front, are recaps and the conversation marks among
    /// them. The rest are at most `KEEP`.
    kept: usize,
    /// The turn the work under way (or, between prompts, just finished) began with. The
    /// turns before it are over and done.
    pub job: u32,
    /// Tool calls in the current conversation.
    pub calls: u32,
    /// When each call of the last `PACE_MINUTES` started, oldest first. Kept apart from
    /// the lines, which go sooner.
    pub starts: VecDeque<u64>,
    /// Sub-agents running now, by the agent's ids, oldest first.
    pub subagents: Vec<String>,
    /// The conversation the log is in now.
    session: Option<String>,
    /// When the turn now running started, at its prompt or report (0 = none).
    turn_ms: u64,
    /// Since when the turn's main loop has had nothing running (0 = it has, or no turn is).
    quiet_ms: u64,
    /// When the user pressed Esc or Ctrl+C in the work under way, which nothing has shown
    /// to go on since. No hook says a turn was stopped, so this is all that does.
    stopped_ms: Option<u64>,
    /// Prompts so far, which number the turns (`Mark::Prompt`). Never reset, so a
    /// number means one turn for as long as the log lives.
    turns: u32,
    /// Sub-agents seen, by the agent's id, with their thread's slot; oldest first.
    threads: Vec<(String, u8)>,
    next_slot: u8,
    early_ends: Vec<EarlyEnd>,
    sheds: Vec<Shed>,
}

/// What the lines a turn has lost to `KEEP` add up to, so its tally still counts them.
#[derive(Clone, Debug, Default)]
struct Shed {
    /// The turn, by `Mark::Prompt` number.
    turn: u32,
    /// All of them.
    group: Acc,
    /// Those since the last turn end or report among them: the start of the turn that the
    /// oldest line left belongs to.
    open: Acc,
}

/// A call's end heard before its start, kept for the start that follows.
#[derive(Clone, Debug)]
struct EarlyEnd {
    id: String,
    status: Status,
    took_ms: Option<u64>,
    lines: Option<(u32, u32)>,
    at: u64,
}

/// What a turn did, for its done line and, folded, its prompt line.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub calls: u32,
    /// Files it changed.
    pub files: u32,
    pub added: u32,
    pub removed: u32,
    /// Its calls by kind of work, indexed by `Category::index`.
    pub mix: [u16; Category::ALL.len()],
    /// From its prompt (or report) to its end, when known.
    pub took_ms: Option<u64>,
    /// The user stopped it. Only a prompt's tally says so.
    pub stopped: bool,
}

/// What a line needs from the lines around it to be drawn (see `Board::shape`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shape {
    /// For a call or a pending line: the timeline of the turn it sits in, as when the
    /// turn began and when it ended, or how far it has got.
    pub timeline: Option<(u64, u64)>,
    /// For a done line: what its turn did. For a prompt line: what everything up to the
    /// next prompt did, once all of it is over; None while it is not, which is also what
    /// says a turn cannot be folded yet.
    pub tally: Option<Tally>,
}

impl Board {
    /// A conversation is live. A different one than before is marked in the log and
    /// starts the call count over; the same one again (a compaction) changes nothing.
    pub fn bind(&mut self, session: &str, now: u64) {
        if self.session.as_deref() == Some(session) {
            return;
        }
        self.session = Some(session.to_string());
        self.calls = 0;
        self.subagents.clear();
        self.threads.clear();
        self.end_turn();
        self.mark(Mark::Conversation, now);
    }

    /// A call began. `sub` is the sub-agent that made it, by the agent's id.
    pub fn tool_started(&mut self, id: &str, c: Classified, sub: Option<&str>, now: u64) {
        if self.call_mut(id).is_some() || self.pending_of(id).is_some() {
            return;
        }
        if self.stopped_ms.is_some_and(|at| now.saturating_sub(at) > STRAGGLER_MS) {
            self.stopped_ms = None;
        }
        if sub.is_none() {
            self.end_quiet(now);
        }
        let thread = sub.map(|s| self.thread(s, "", now));
        let early = self.early_ends.iter().position(|e| e.id == id).map(|i| self.early_ends.remove(i));
        // The agent asked about this call before its start reached the log.
        if let Some(p) = self.unpaired_pending(&c) {
            p.call = Some(id.to_string());
            // A question or a plan is its pending line, not a call.
            if matches!(p.ask, Ask::Question | Ask::Plan) {
                if let Some(e) = early {
                    self.tool_ended(id, e.status, e.took_ms, e.lines, e.at.max(now));
                }
                return;
            }
        }
        let (status, ended_ms, took_ms, lines) = match &early {
            Some(e) => (e.status, Some(e.at.max(now)), e.took_ms, e.lines),
            None => (Status::Running, None, None, None),
        };
        self.calls += 1;
        self.starts.push_back(now);
        while self.starts.front().is_some_and(|&at| now.saturating_sub(at) >= PACE_MINUTES as u64 * 60_000) {
            self.starts.pop_front();
        }
        self.push(Line::Call(Call {
            id: id.to_string(),
            category: c.category,
            verb: c.verb,
            label: c.label,
            path: c.path,
            thread,
            started_ms: now,
            ended_ms,
            took_ms,
            status,
            lines,
        }));
        if let Some(e) = early {
            self.resolve_pending(id, e.status, e.took_ms, e.at.max(now));
            self.note_quiet(now);
        }
    }

    /// A call ended; `took_ms` is how long it ran by the agent's own measure, if it said,
    /// and `lines` what it changed in a file.
    pub fn tool_ended(&mut self, id: &str, status: Status, took_ms: Option<u64>, lines: Option<(u32, u32)>, now: u64) {
        self.end_call(id, status, took_ms, lines, now);
        self.note_quiet(now);
    }

    fn end_call(&mut self, id: &str, status: Status, took_ms: Option<u64>, lines: Option<(u32, u32)>, now: u64) {
        if self.pending_of(id).is_some() {
            self.resolve_pending(id, status, took_ms, now);
            if self.call_mut(id).is_none() {
                return;
            }
        }
        match self.call_mut(id) {
            Some(c) if c.status == Status::Running => {
                c.status = status;
                c.ended_ms = Some(now);
                c.took_ms = took_ms;
                c.lines = lines;
            }
            Some(_) => {}
            None => {
                self.early_ends.push(EarlyEnd { id: id.to_string(), status, took_ms, lines, at: now });
                if self.early_ends.len() > EARLY_ENDS {
                    self.early_ends.remove(0);
                }
            }
        }
    }

    /// The agent asked the user about `c`: a question, a plan, or permission for a call
    /// it has started (or is about to: the two hooks race).
    pub fn permission_asked(&mut self, c: Classified, now: u64) {
        let ask = match c.verb.as_str() {
            "ask" => Ask::Question,
            "plan" => Ask::Plan,
            _ => Ask::Approval,
        };
        let about = (c.category, c.verb.clone(), c.label.clone());
        self.end_quiet(now);
        let found = self.lines.iter().rposition(|l| {
            matches!(l, Line::Call(k) if k.status == Status::Running
                && (k.category, k.verb.as_str(), k.label.as_str()) == (about.0, about.1.as_str(), about.2.as_str()))
        });
        let (call, thread) = match found {
            Some(i) => match &self.lines[i] {
                Line::Call(k) => (Some(k.id.clone()), k.thread),
                _ => (None, None),
            },
            None => (None, None),
        };
        // A question or a plan is the pending line alone: its call says nothing more.
        if let (Some(i), Ask::Question | Ask::Plan) = (found, ask) {
            if let Some(Line::Call(k)) = self.lines.remove(i) {
                self.calls = self.calls.saturating_sub(1);
                if let Some(s) = self.starts.iter().rposition(|&at| at == k.started_ms) {
                    self.starts.remove(s);
                }
            }
        }
        let label = if ask == Ask::Approval { c.label } else { String::new() };
        self.push(Line::Pending(Pending {
            ask,
            label,
            call,
            about,
            thread,
            started_ms: now,
            waited_ms: None,
            answer: None,
        }));
    }

    /// The dialog that asked went away on screen at `at`, not by Esc (which comes first,
    /// as `user_interrupted`): the user said yes. A "no" picked with Enter is put right
    /// when the turn ends with the call never run (`turn_ended`).
    pub fn dialog_closed(&mut self, at: u64) {
        for line in self.lines.iter_mut() {
            if let Line::Pending(p) = line {
                p.answer(Answer::Yes, at.saturating_sub(p.started_ms));
            }
        }
    }

    /// The user pressed Esc or Ctrl+C. A dialog still up was answered no, and the call it
    /// asked about never ran. The work under way counts as stopped unless it goes on.
    pub fn user_interrupted(&mut self, now: u64) {
        if self.busy() {
            self.stopped_ms = Some(now);
        }
        let mut stopped = Vec::new();
        for line in self.lines.iter_mut() {
            if let Line::Pending(p) = line {
                if p.answer.is_none() {
                    p.answer(Answer::No, now.saturating_sub(p.started_ms));
                    stopped.extend(p.call.clone());
                }
            }
        }
        for id in stopped {
            if let Some(c) = self.call_mut(&id).filter(|c| c.status == Status::Running) {
                c.status = Status::Stopped;
                c.ended_ms = Some(now);
            }
        }
    }

    /// The user sent a prompt. With the work before it over, the log starts over for it.
    pub fn prompt(&mut self, now: u64) {
        if !self.busy() {
            self.start_over(now);
            self.subagents.clear();
            self.job = self.turns + 1;
        }
        self.turns += 1;
        self.begin_turn(now);
        self.mark(Mark::Prompt(self.turns), now);
    }

    pub fn report(&mut self, now: u64) {
        self.begin_turn(now);
        self.mark(Mark::Report, now);
    }

    /// The turn that ended at `at` was followed at once by one for a prompt sent while it
    /// ran, whose line is already in the log.
    pub fn taken_up(&mut self, at: u64) {
        if self.turn_ms == 0 {
            self.begin_turn(at);
        }
    }

    /// Whether work is under way: a turn, or sub-agents that will wake the agent for one.
    fn busy(&self) -> bool {
        self.stopped_ms.is_none() && (self.turn_ms != 0 || !self.subagents.is_empty())
    }

    fn begin_turn(&mut self, now: u64) {
        self.turn_ms = now;
        self.stopped_ms = None;
        self.quiet_ms = 0;
        self.note_quiet(now);
    }

    fn end_turn(&mut self) {
        self.turn_ms = 0;
        self.quiet_ms = 0;
        self.stopped_ms = None;
    }

    /// If the turn's main loop has nothing running, it is the agent's own time from `now`,
    /// or already was.
    fn note_quiet(&mut self, now: u64) {
        let running = self.lines.iter().any(|l| match l {
            Line::Call(c) => c.thread.is_none() && c.status == Status::Running,
            Line::Pending(p) => p.thread.is_none() && p.answer.is_none(),
            _ => false,
        });
        if running {
            self.quiet_ms = 0;
        } else if self.quiet_ms == 0 && self.turn_ms != 0 {
            self.quiet_ms = now;
        }
    }

    /// The main loop is doing something again, or its turn is over: the thought before it
    /// gets a line if it was long enough to wonder about.
    fn end_quiet(&mut self, now: u64) {
        let since = std::mem::take(&mut self.quiet_ms);
        if since != 0 && now.saturating_sub(since) >= THOUGHT_MIN_MS {
            self.push(Line::Thought { started_ms: since, ended_ms: Some(now) });
        }
    }

    /// For a copy about to be drawn while the agent works: the thought it is in now, as
    /// the last line. The board cannot tell a working agent from one a slash command left
    /// idle, so that is the caller's to know.
    pub fn add_thinking(&mut self, now: u64) {
        let since = self.quiet_ms;
        if since != 0 && self.stopped_ms.is_none() && now.saturating_sub(since) >= THINKING_MIN_MS {
            self.lines.push_back(Line::Thought { started_ms: since, ended_ms: None });
        }
    }

    /// A new prompt follows work that is over. That work stays whole; what was kept before
    /// it goes to its recaps. Work that came to nothing (a slash command, a prompt taken
    /// back before anything came of it) just goes, so it does not push the last out.
    fn start_over(&mut self, now: u64) {
        let Some(job) = self.prompt_line(self.job) else { return };
        let came_to_something =
            |l: &Line| !matches!(l, Line::Mark { mark: Mark::Prompt(_) | Mark::Interrupted | Mark::Conversation, .. });
        if !self.lines.iter().skip(job).any(came_to_something) {
            let rest = self.lines.split_off(job);
            self.lines.extend(rest.into_iter().filter(|l| matches!(l, Line::Mark { mark: Mark::Conversation, .. })));
            return;
        }
        if let Some(at) = self.stopped_ms {
            self.interrupted(at);
        }
        // Nothing runs any more, so a line still open lost its end.
        let over = self.lines.iter().rev().find_map(|l| match l {
            Line::Mark { mark: Mark::Done { .. } | Mark::Interrupted, at_ms } => Some(*at_ms),
            _ => None,
        });
        let over = over.unwrap_or(now);
        for line in self.lines.iter_mut() {
            match line {
                Line::Call(c) if c.status == Status::Running => {
                    c.status = Status::Stopped;
                    c.ended_ms = Some(over.max(c.started_ms));
                }
                Line::Pending(p) => p.answer(Answer::No, over.saturating_sub(p.started_ms)),
                _ => {}
            }
        }
        self.recap_before_job();
    }

    /// The lines before the job's prompt become a recap per prompt that came to something.
    /// The marks of new conversations stay among them, one where several follow each other.
    fn recap_before_job(&mut self) {
        let Some(job) = self.prompt_line(self.job).filter(|&i| i > self.kept) else { return };
        // All of it is over, so the time now plays no part.
        let shapes = self.shape(0);
        let rest = self.lines.split_off(job);
        let old = self.lines.split_off(self.kept);
        for (line, shape) in old.into_iter().zip(&shapes[self.kept..]) {
            match line {
                Line::Mark { mark: Mark::Prompt(_), at_ms } => {
                    if let Some(tally) = shape.tally.filter(|t| t.took_ms.is_some()) {
                        self.lines.push_back(Line::Recap { at_ms, tally });
                    }
                }
                Line::Mark { mark: Mark::Conversation, .. } => {
                    if matches!(self.lines.back(), Some(Line::Mark { .. })) {
                        self.lines.pop_back();
                    }
                    self.lines.push_back(line);
                }
                _ => {}
            }
        }
        while self.lines.len() > RECAPS {
            self.lines.pop_front();
        }
        self.kept = self.lines.len();
        self.lines.extend(rest);
        let job = self.job;
        self.sheds.retain(|s| s.turn >= job);
    }

    /// Where the line of the prompt that started `turn` is.
    fn prompt_line(&self, turn: u32) -> Option<usize> {
        self.lines.iter().position(|l| matches!(l, Line::Mark { mark: Mark::Prompt(t), .. } if *t == turn))
    }

    /// The agent's turn is over. Whatever its main loop still has running never got an
    /// end: a call the user said no to with Enter (which fires no hook), or one whose end
    /// was lost. A sub-agent's calls can outlive the turn and are left alone.
    pub fn turn_ended(&mut self, now: u64) {
        let mut stopped = Vec::new();
        for line in self.lines.iter_mut() {
            if let Line::Call(c) = line {
                if c.status == Status::Running && c.thread.is_none() {
                    c.status = Status::Stopped;
                    c.ended_ms = Some(now);
                    stopped.push(c.id.clone());
                }
            }
        }
        for line in self.lines.iter_mut() {
            if let Line::Pending(p) = line {
                if p.thread.is_none() && p.call.as_ref().is_some_and(|id| stopped.contains(id)) {
                    p.answer = Some(Answer::No);
                    p.waited_ms.get_or_insert(now.saturating_sub(p.started_ms));
                } else if p.thread.is_none() {
                    p.answer(Answer::No, now.saturating_sub(p.started_ms));
                }
            }
        }
        let took_ms = (self.turn_ms != 0).then(|| now.saturating_sub(self.turn_ms));
        self.end_quiet(now);
        self.end_turn();
        self.mark(Mark::Done { took_ms, waiting: self.subagents.len() as u32 }, now);
    }

    /// The user stopped the turn: whatever was running is stopped with it.
    pub fn interrupted(&mut self, now: u64) {
        self.user_interrupted(now);
        for line in self.lines.iter_mut() {
            if let Line::Call(c) = line {
                if c.status == Status::Running {
                    c.status = Status::Stopped;
                    c.ended_ms = Some(now);
                }
            }
        }
        self.subagents.clear();
        self.end_turn();
        self.mark(Mark::Interrupted, now);
    }

    /// A sub-agent started; `name` is its type, empty when unknown. Its calls hang under
    /// a thread line from here.
    pub fn subagent_started(&mut self, id: &str, name: &str, now: u64) {
        if !self.subagents.iter().any(|s| s == id) {
            self.subagents.push(id.to_string());
        }
        let slot = self.thread(id, name, now);
        // A call of its own may have opened the thread before the start was heard.
        if !name.is_empty() {
            for line in self.lines.iter_mut().rev() {
                if let Line::Thread { slot: s, name: n, .. } = line {
                    if *s == slot && n.is_empty() {
                        *n = name.to_string();
                        break;
                    }
                }
            }
        }
    }

    pub fn subagent_stopped(&mut self, id: &str) {
        self.subagents.retain(|s| s != id);
    }

    /// The agent's own list of the sub-agents running now, which replaces the board's.
    pub fn subagents_running(&mut self, ids: &[String]) {
        self.subagents = ids.to_vec();
    }

    /// Whether the agent is waiting on the user about the call `id`: it has not run yet.
    pub fn asking_about(&self, id: &str) -> bool {
        self.lines.iter().any(|l| matches!(l, Line::Pending(p) if p.answer.is_none() && p.call.as_deref() == Some(id)))
    }

    /// Calls running now.
    pub fn running(&self) -> usize {
        self.lines.iter().filter(|l| matches!(l, Line::Call(c) if c.status == Status::Running)).count()
    }

    fn call_mut(&mut self, id: &str) -> Option<&mut Call> {
        self.lines.iter_mut().rev().find_map(|l| match l {
            Line::Call(c) if c.id == id => Some(c),
            _ => None,
        })
    }

    /// The pending line about the call `id`.
    fn pending_of(&mut self, id: &str) -> Option<&mut Pending> {
        self.lines.iter_mut().rev().find_map(|l| match l {
            Line::Pending(p) if p.call.as_deref() == Some(id) => Some(p),
            _ => None,
        })
    }

    /// A pending line still waiting to learn its call, asked about one classified as `c`.
    fn unpaired_pending(&mut self, c: &Classified) -> Option<&mut Pending> {
        self.lines.iter_mut().rev().find_map(|l| match l {
            Line::Pending(p)
                if p.call.is_none() && (p.about.0, p.about.1.as_str(), p.about.2.as_str()) == (c.category, c.verb.as_str(), c.label.as_str()) =>
            {
                Some(p)
            }
            _ => None,
        })
    }

    /// The call `id` ended: if the agent had asked about it and nothing answered yet, the
    /// call running at all says yes. Its wait is the time to its end less the time it
    /// ran, which the agent's measure does not include (seen with Claude 2.1.351).
    fn resolve_pending(&mut self, id: &str, status: Status, took_ms: Option<u64>, now: u64) {
        let Some(p) = self.pending_of(id) else { return };
        let answer = match (p.ask, status) {
            (Ask::Approval, _) | (_, Status::Ok) => Answer::Yes,
            _ => Answer::No,
        };
        let waited = now.saturating_sub(p.started_ms).saturating_sub(took_ms.unwrap_or(0));
        p.answer(answer, waited);
    }

    /// The slot of the sub-agent `id`'s thread, opening the thread with a line of its own
    /// the first time the sub-agent is seen.
    fn thread(&mut self, id: &str, name: &str, now: u64) -> u8 {
        if let Some(&(_, slot)) = self.threads.iter().find(|(t, _)| t == id) {
            return slot;
        }
        let slot = self.next_slot;
        self.next_slot = self.next_slot.wrapping_add(1);
        self.threads.push((id.to_string(), slot));
        if self.threads.len() > THREADS {
            self.threads.remove(0);
        }
        self.push(Line::Thread { slot, name: name.to_string(), at_ms: now });
        slot
    }

    /// What each line needs from the lines around it, in the order of `lines`: the
    /// timeline of the turn a call sits in, and what a turn did. A turn runs from a
    /// prompt or a report to its done line (or, still open, to its latest call); calls
    /// heard after a turn's end, from a sub-agent left running, make a turn of their own.
    /// A prompt's tally covers everything to the next prompt, the reports included.
    pub fn shape(&self, now: u64) -> Vec<Shape> {
        // The prompt whose lines are being counted.
        struct Group {
            /// Where its line is, and when it was sent.
            line: usize,
            at: u64,
            acc: Acc,
            /// Whether the last of its turns is over.
            over: bool,
            stopped: bool,
        }
        impl Group {
            fn close(self, out: &mut [Shape]) {
                out[self.line].tally = Some(Tally { stopped: self.stopped, ..self.acc.tally(self.at, None) });
            }
        }
        let mut out = vec![Shape::default(); self.lines.len()];
        let mut turn = Acc::default();
        let mut group: Option<Group> = None;
        for (i, line) in self.lines.iter().enumerate() {
            match line {
                Line::Mark { mark, at_ms } => match mark {
                    Mark::Prompt(n) => {
                        turn.close(None, &mut out);
                        if let Some(g) = group.take() {
                            g.close(&mut out);
                        }
                        let shed = self.sheds.iter().find(|s| s.turn == *n).cloned().unwrap_or_default();
                        turn = shed.open;
                        turn.start.get_or_insert(*at_ms);
                        group = Some(Group { line: i, at: *at_ms, acc: shed.group, over: false, stopped: false });
                    }
                    Mark::Conversation => {
                        turn.close(None, &mut out);
                        if let Some(g) = group.take() {
                            g.close(&mut out);
                        }
                    }
                    Mark::Report => {
                        turn.close(None, &mut out);
                        turn.start = Some(*at_ms);
                    }
                    Mark::Done { took_ms, waiting } => {
                        let mut tally = turn.tally(turn.start.unwrap_or(*at_ms), Some(*at_ms));
                        tally.took_ms = *took_ms;
                        out[i].tally = Some(tally);
                        turn.close(Some(*at_ms), &mut out);
                        if let Some(g) = group.as_mut() {
                            g.acc.count(*at_ms, None);
                            g.over = *waiting == 0;
                            g.stopped = false;
                        }
                    }
                    Mark::Interrupted => {
                        turn.close(Some(*at_ms), &mut out);
                        if let Some(g) = group.as_mut() {
                            g.acc.count(*at_ms, None);
                            g.over = true;
                            g.stopped = true;
                        }
                    }
                },
                Line::Call(_) | Line::Pending(_) | Line::Thought { .. } => {
                    let Some((start, end, open)) = line.span(now) else { continue };
                    let call = if let Line::Call(c) = line { Some(c) } else { None };
                    turn.start.get_or_insert(start);
                    turn.members.push(i);
                    turn.count(end, call);
                    if let Some(g) = group.as_mut() {
                        g.acc.count(end, call);
                        g.over &= !open;
                    }
                }
                Line::Thread { .. } | Line::Recap { .. } => {}
            }
        }
        turn.close(None, &mut out);
        if let Some(g) = group.filter(|g| g.over) {
            g.close(&mut out);
        }
        out
    }

    fn mark(&mut self, mark: Mark, now: u64) {
        self.push(Line::Mark { mark, at_ms: now });
    }

    fn push(&mut self, line: Line) {
        self.lines.push_back(line);
        if self.lines.len() - self.kept > KEEP {
            self.recap_before_job();
        }
        while self.lines.len() - self.kept > KEEP {
            self.shed_oldest();
        }
    }

    /// Drops the oldest line of the work under way, counted in its turn's `Shed`. A call
    /// still running outlasts finished lines, its end being still to come, and so does a
    /// prompt, whose recap is to come.
    fn shed_oldest(&mut self) {
        let stays = |l: &Line| match l {
            Line::Call(c) => c.status == Status::Running,
            Line::Mark { mark, .. } => matches!(mark, Mark::Prompt(_)),
            _ => false,
        };
        let at = (self.kept..self.lines.len()).find(|&i| !stays(&self.lines[i])).unwrap_or(self.kept);
        let Some(line) = self.lines.remove(at) else { return };
        let prompt = self.lines.iter().take(at).rev().find_map(|l| match l {
            Line::Mark { mark: Mark::Prompt(t), .. } => Some(*t),
            _ => None,
        });
        let Some(turn) = prompt else { return };
        let i = self.sheds.iter().position(|s| s.turn == turn).unwrap_or_else(|| {
            self.sheds.push(Shed { turn, ..Shed::default() });
            self.sheds.len() - 1
        });
        let shed = &mut self.sheds[i];
        match &line {
            Line::Mark { mark, at_ms } => {
                shed.group.count(*at_ms, None);
                shed.open = Acc { start: (*mark == Mark::Report).then_some(*at_ms), ..Acc::default() };
            }
            _ => {
                let Some((_, end, _)) = line.span(0) else { return };
                let call = if let Line::Call(c) = &line { Some(c) } else { None };
                shed.group.count(end, call);
                shed.open.count(end, call);
            }
        }
    }
}

impl Line {
    /// When a line that takes time began, when it ended (or how far it has got at `now`),
    /// and whether it is still open. None for one that marks a moment.
    fn span(&self, now: u64) -> Option<(u64, u64, bool)> {
        match self {
            Line::Call(c) => Some((c.started_ms, c.started_ms + c.duration(now), c.status == Status::Running)),
            Line::Pending(p) => Some((p.started_ms, p.started_ms + p.duration(now), p.answer.is_none())),
            Line::Thought { started_ms, ended_ms } => {
                Some((*started_ms, ended_ms.unwrap_or(now).max(*started_ms), ended_ms.is_none()))
            }
            Line::Mark { .. } | Line::Thread { .. } | Line::Recap { .. } => None,
        }
    }
}

/// Lines being gathered into a turn or a prompt's group, for `Board::shape`.
#[derive(Clone, Debug, Default)]
struct Acc {
    start: Option<u64>,
    members: Vec<usize>,
    /// The latest end among them.
    end: u64,
    calls: u32,
    added: u32,
    removed: u32,
    files: Vec<String>,
    mix: [u16; Category::ALL.len()],
}

impl Acc {
    /// Counts in a line that ended at `end`, and what it did if it was a call.
    fn count(&mut self, end: u64, call: Option<&Call>) {
        self.end = self.end.max(end);
        let Some(c) = call else { return };
        self.calls += 1;
        self.mix[c.category.index()] = self.mix[c.category.index()].saturating_add(1);
        if let Some((added, removed)) = c.lines {
            self.added += added;
            self.removed += removed;
            let file = c.path.as_deref().unwrap_or(&c.label);
            if !self.files.iter().any(|f| f == file) {
                self.files.push(file.to_string());
            }
        }
    }

    /// `took_ms` is None when nothing was counted in, so there is no end to measure to.
    fn tally(&self, start: u64, end: Option<u64>) -> Tally {
        let end = end.unwrap_or(self.end).max(self.end);
        Tally {
            calls: self.calls,
            files: self.files.len() as u32,
            added: self.added,
            removed: self.removed,
            mix: self.mix,
            took_ms: (end != 0).then(|| end.saturating_sub(start)),
            stopped: false,
        }
    }

    /// Ends the turn: its lines get its timeline, from its start to `end` (its done line)
    /// or else the latest end among them.
    fn close(&mut self, end: Option<u64>, out: &mut [Shape]) {
        if let Some(start) = self.start {
            let end = end.unwrap_or(self.end).max(self.end).max(start + 1);
            for &i in &self.members {
                out[i].timeline = Some((start, end));
            }
        }
        *self = Acc::default();
    }
}

/// A duration the way a terminal prints one: `302ms`, `5.8s`, `1m05s`. Agents measure in
/// whole milliseconds, so under one is `<1ms`, not a 0 that reads as "did not run".
pub fn format_duration(ms: u64) -> String {
    match ms {
        0 => "<1ms".to_string(),
        1..=999 => format!("{ms}ms"),
        1_000..=59_999 => format!("{:.1}s", ms as f64 / 1000.0),
        _ => format!("{}m{:02}s", ms / 60_000, (ms / 1000) % 60),
    }
}

// ── Classification ──────────────────────────────────────────────────────────────────

/// A tool call as the log shows it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Classified {
    pub category: Category,
    /// What the call does, in a short word: `read`, `edit`, `bash`, `fetch`, `agent`.
    pub verb: String,
    /// What it did it to, by name only; empty when there is nothing to name.
    pub label: String,
    /// The file a file tool (read, write, edit) worked on, whole, as the agent gave it,
    /// so the log can open it. None for every other tool.
    pub path: Option<String>,
}

/// What a tool call is. `input` is the tool's input as the agent hands it to a hook;
/// only names are taken from it, and a file tool's path.
pub fn classify(tool: &str, input: &Value) -> Classified {
    use Category::*;
    let s = |key: &str| input.get(key).and_then(Value::as_str).unwrap_or("");
    let named = |v: &str, max: usize| if is_name(v, max) { v.to_string() } else { String::new() };
    let c = |category: Category, verb: &str, label: String| Classified { category, verb: verb.to_string(), label, path: None };
    if let Some(rest) = tool.strip_prefix("mcp__") {
        return classify_mcp(rest);
    }
    match tool {
        "Read" | "NotebookRead" | "Write" | "Edit" | "MultiEdit" | "NotebookEdit" => {
            let path = if s("file_path").is_empty() { s("notebook_path") } else { s("file_path") };
            let category = if is_memory_path(path) { Memory } else { Files };
            let verb = match tool {
                "Read" | "NotebookRead" => "read",
                "Write" => "write",
                _ => "edit",
            };
            Classified { path: (!path.is_empty()).then(|| path.to_string()), ..c(category, verb, short_path(path)) }
        }
        // The pattern is left out: it can be words from the work.
        "Glob" | "Grep" | "LS" => c(Files, &tool.to_ascii_lowercase(), short_path(s("path"))),
        "LSP" => c(Files, "lsp", String::new()),
        "EnterWorktree" | "ExitWorktree" => c(Files, "worktree", String::new()),
        "Bash" => {
            let (category, label) = classify_shell(s("command"), false);
            c(category, "bash", label)
        }
        "PowerShell" => {
            let (category, label) = classify_shell(s("command"), true);
            c(category, "pwsh", label)
        }
        "BashOutput" | "TaskOutput" => c(Shell, "output", String::new()),
        "KillShell" | "KillBash" => c(Shell, "kill", String::new()),
        "Monitor" => c(Shell, "monitor", String::new()),
        "WebFetch" => c(Web, "fetch", host_of(s("url"))),
        "WebSearch" => c(Web, "search", String::new()),
        "Artifact" | "ArtifactComments" | "ArtifactData" | "DesignSync" => c(Web, "artifact", String::new()),
        "Agent" | "Task" => c(Agents, "agent", named(s("subagent_type"), 40)),
        // How a sub-agent gives its answer back (seen from Claude 2.1.346).
        "SubagentHandback" => c(Agents, "handback", String::new()),
        "Workflow" => c(Agents, "workflow", String::new()),
        "SendMessage" => c(Agents, "message", String::new()),
        "ListAgents" => c(Agents, "agents", String::new()),
        "TaskStop" => c(Agents, "stop", String::new()),
        "CronCreate" | "CronDelete" | "CronList" | "ScheduleWakeup" | "RemoteTrigger" => {
            c(Agents, "schedule", String::new())
        }
        "Skill" => c(Skills, "skill", named(s("skill"), 48)),
        "SlashCommand" => {
            let name = s("command").split_whitespace().next().unwrap_or("");
            c(Skills, "command", if is_name(name.trim_start_matches('/'), 32) { name.to_string() } else { String::new() })
        }
        "ToolSearch" => c(Skills, "tools", String::new()),
        "AskUserQuestion" => c(You, "ask", String::new()),
        "ExitPlanMode" | "EnterPlanMode" => c(You, "plan", String::new()),
        "TodoWrite" | "TaskCreate" | "TaskUpdate" | "TaskList" | "TaskGet" => c(You, "todo", String::new()),
        "PushNotification" => c(You, "notify", String::new()),
        _ => c(Tools, "tool", named(tool, 40)),
    }
}

/// `server__tool`, the part of an MCP tool's name after `mcp__`.
fn classify_mcp(rest: &str) -> Classified {
    let (server, tool) = rest.split_once("__").unwrap_or((rest, ""));
    let lower = server.to_ascii_lowercase();
    let category = if ["chrome", "browser", "playwright", "puppeteer", "safari", "firefox"].iter().any(|b| lower.contains(b)) {
        Category::Browser
    } else if lower.contains("memory") {
        Category::Memory
    } else {
        Category::Tools
    };
    // The claude.ai connectors carry a prefix that says nothing.
    let server = server.strip_prefix("claude_ai_").unwrap_or(server);
    let label = match (is_name(server, 32), is_name(tool, 40)) {
        (true, true) => format!("{server} \u{00b7} {tool}"),
        (true, false) => server.to_string(),
        _ => String::new(),
    };
    Classified { category, verb: "mcp".to_string(), label, path: None }
}

/// Lines a file tool added and removed, from what the tool answered: the agent's own
/// diff (Claude's `structuredPatch`, a hunk's lines each led by `+`, `-` or a space), or
/// for a file it created, which comes with an empty diff, the lines it wrote. None for
/// any other tool, or an answer without a diff.
pub fn changed_lines(tool: &str, response: &Value) -> Option<(u32, u32)> {
    if !matches!(tool, "Write" | "Edit" | "MultiEdit") {
        return None;
    }
    let patch = response.get("structuredPatch")?.as_array()?;
    if patch.is_empty() && response.get("type").and_then(Value::as_str) == Some("create") {
        let content = response.get("content").and_then(Value::as_str).unwrap_or("");
        return Some((content.lines().count() as u32, 0));
    }
    let (mut added, mut removed) = (0u32, 0u32);
    for hunk in patch {
        for line in hunk.get("lines").and_then(Value::as_array).into_iter().flatten() {
            match line.as_str().and_then(|l| l.chars().next()) {
                Some('+') => added += 1,
                Some('-') => removed += 1,
                _ => {}
            }
        }
    }
    Some((added, removed))
}

/// `s` when it is a name (letters, digits, `-_.:/`, at most `max` long), else empty: for
/// a word the agent gives, such as a sub-agent's type, that must never be free text.
pub fn plain_name(s: &str, max: usize) -> String {
    if is_name(s, max) {
        s.to_string()
    } else {
        String::new()
    }
}

/// A file Claude Code reads as memory: an instruction file, or anything in an auto-memory
/// folder under `.claude`.
fn is_memory_path(path: &str) -> bool {
    let p = path.replace('\\', "/");
    let base = p.rsplit('/').next().unwrap_or("");
    if ["CLAUDE.md", "CLAUDE.local.md", "MEMORY.md", "AGENTS.md"].contains(&base) {
        return true;
    }
    p.contains("/.claude/") && p.contains("/memory/")
}

/// The last two components of a path: enough to tell `src/main.rs` from `bin/main.rs`.
fn short_path(path: &str) -> String {
    let p = path.replace('\\', "/");
    let parts: Vec<&str> = p.split('/').filter(|s| !s.is_empty()).collect();
    let tail = &parts[parts.len().saturating_sub(2)..];
    tail.join("/")
}

fn host_of(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit('@').next().unwrap_or(host);
    if is_name(host, 64) { host.to_string() } else { String::new() }
}

/// A word that names something (letters, digits, `-_.:`), not free text.
fn is_name(s: &str, max: usize) -> bool {
    !s.is_empty()
        && s.len() <= max
        && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':' | '/'))
}

// ── Shell lines ─────────────────────────────────────────────────────────────────────

/// Commands that reach the network whatever their arguments.
const NETWORK: &[&str] = &[
    "curl", "wget", "gh", "ssh", "scp", "sftp", "rsync", "ftp", "nc", "ncat", "telnet", "ping", "dig",
    "nslookup", "host", "whois", "http", "https", "xh", "aria2c", "npx", "bunx", "pnpx", "uvx", "pipx",
    "invoke-webrequest", "invoke-restmethod", "iwr", "irm", "az", "aws", "gcloud", "kubectl", "terraform",
    "vercel", "netlify", "fly", "heroku",
];

/// Commands that reach the network with one of these subcommands.
const NETWORK_SUBS: &[(&str, &[&str])] = &[
    ("git", &["push", "pull", "fetch", "clone", "ls-remote", "submodule"]),
    ("npm", &["install", "i", "ci", "add", "publish", "update", "upgrade", "create", "exec", "view", "outdated"]),
    ("pnpm", &["install", "i", "add", "publish", "update", "upgrade", "dlx", "create"]),
    ("yarn", &["install", "add", "publish", "upgrade", "dlx", "create"]),
    ("bun", &["install", "i", "add", "publish", "update", "x", "create"]),
    ("pip", &["install", "download"]),
    ("pip3", &["install", "download"]),
    ("uv", &["add", "sync", "lock", "pip", "tool"]),
    ("poetry", &["add", "install", "update", "lock", "publish"]),
    ("cargo", &["install", "publish", "fetch", "update", "search", "login", "add"]),
    ("go", &["get", "install", "mod"]),
    ("gem", &["install", "update", "push"]),
    ("brew", &["install", "update", "upgrade", "fetch", "tap", "reinstall"]),
    ("docker", &["pull", "push", "login", "search"]),
    ("podman", &["pull", "push", "login", "search"]),
    ("apt", &["install", "update", "upgrade"]),
    ("apt-get", &["install", "update", "upgrade"]),
    ("dnf", &["install", "update", "upgrade"]),
    ("yum", &["install", "update", "upgrade"]),
    ("dotnet", &["restore", "add"]),
    ("winget", &["install", "upgrade", "search"]),
];

/// Commands that only work on files: read, search, list, move, copy, delete, edit in place.
const FILE_ONLY: &[&str] = &[
    "cat", "head", "tail", "less", "more", "grep", "egrep", "fgrep", "rg", "ag", "find", "fd", "ls", "tree",
    "wc", "mv", "cp", "rm", "mkdir", "rmdir", "touch", "sed", "awk", "sort", "uniq", "cut", "diff", "tee",
    "chmod", "chown", "ln", "stat", "file", "du", "realpath", "readlink", "basename", "dirname", "xxd", "od",
    "nl", "tr", "jq", "dir", "type", "get-content", "set-content", "add-content", "get-childitem", "gci",
    "select-string", "copy-item", "move-item", "remove-item", "new-item", "test-path", "out-file",
    "get-item", "rename-item",
];

/// Words that decide nothing: builtins and plumbing around the real command.
const NEUTRAL: &[&str] = &[
    "cd", "pushd", "popd", "echo", "printf", "true", "false", "sleep", "test", "[", "[[", "export", "set",
    "unset", "source", ".", "wait", "read", "write-host", "write-output", "exit", "return", "local",
];

/// Prefixes that run the command after them.
const WRAPPERS: &[&str] = &["sudo", "env", "time", "nohup", "nice", "timeout", "xargs", "command", "exec", "builtin", "caffeinate"];

/// Keywords of a compound command, read past.
const KEYWORDS: &[&str] = &["if", "then", "else", "elif", "fi", "do", "done", "while", "until", "for", "in", "{", "}", "!", "case", "esac"];

/// Commands whose first plain argument is a subcommand worth showing (`git push`).
const SUBCOMMANDED: &[&str] = &[
    "git", "npm", "pnpm", "yarn", "bun", "cargo", "go", "docker", "podman", "kubectl", "gh", "pip", "pip3",
    "uv", "poetry", "brew", "dotnet", "apt", "apt-get", "make", "just", "deno", "swift", "xcodebuild",
    "gradle", "mvn", "rustup", "terraform", "az", "aws", "gcloud",
];

/// A shell line's category: Web when any command in it reaches the network, Files when
/// every command only works on files, Shell otherwise. The label names the command that
/// decided, never its arguments, and is empty when nothing did (`echo`, a comment).
/// `powershell` reads the line with PowerShell's quoting.
pub fn classify_shell(line: &str, powershell: bool) -> (Category, String) {
    let mut first_shell: Option<String> = None;
    let mut first_file: Option<String> = None;
    for words in segments(line, powershell) {
        let Some((cmd, sub)) = command_of(&words) else { continue };
        if is_network(&cmd, sub.as_deref()) {
            return (Category::Web, label_of(&cmd, sub.as_deref()));
        }
        if NEUTRAL.contains(&cmd.as_str()) {
            continue;
        }
        if FILE_ONLY.contains(&cmd.as_str()) {
            first_file.get_or_insert_with(|| cmd.clone());
        } else {
            first_shell.get_or_insert_with(|| label_of(&cmd, sub.as_deref()));
        }
    }
    match (first_shell, first_file) {
        (Some(label), _) => (Category::Shell, label),
        (None, Some(label)) => (Category::Files, label),
        (None, None) => (Category::Shell, String::new()),
    }
}

fn is_network(cmd: &str, sub: Option<&str>) -> bool {
    NETWORK.contains(&cmd)
        || NETWORK_SUBS.iter().any(|(c, subs)| *c == cmd && sub.is_some_and(|s| subs.contains(&s)))
}

fn label_of(cmd: &str, sub: Option<&str>) -> String {
    match sub {
        Some(s) if SUBCOMMANDED.contains(&cmd) => format!("{cmd} {s}"),
        _ => cmd.to_string(),
    }
}

/// The command a segment runs, by its name, and its subcommand: past assignments
/// (`FOO=1`), wrappers (`sudo`, `timeout 5`) and keywords (`then`, `do`).
fn command_of(words: &[String]) -> Option<(String, Option<String>)> {
    let mut i = 0;
    while i < words.len() {
        let w = words[i].as_str();
        let lower = w.to_ascii_lowercase();
        // `for NAME in WORDS`, `case WORD in`: nothing in the head runs.
        if matches!(lower.as_str(), "for" | "select" | "case") {
            return None;
        }
        if KEYWORDS.contains(&lower.as_str()) || is_assignment(w) {
            i += 1;
            continue;
        }
        if WRAPPERS.contains(&lower.as_str()) {
            i += 1;
            // Their own flags and values: `timeout 30`, `nice -n 5`, `env -i`.
            while i < words.len() && (words[i].starts_with('-') || is_assignment(&words[i]) || words[i].parse::<f64>().is_ok() || is_duration(&words[i])) {
                i += 1;
            }
            continue;
        }
        let cmd = command_name(w)?;
        return Some((cmd, subcommand(&words[i + 1..])));
    }
    None
}

/// The first plain lowercase word among a command's arguments, read past flags and the
/// value of a flag (`git -C /repo log` is `log`). Anything else first (a path, a file
/// name, a quoted message) means there is none: an argument is never shown.
fn subcommand(args: &[String]) -> Option<String> {
    let mut after_flag = false;
    for a in args {
        if a.starts_with('-') {
            after_flag = !a.contains('=');
            continue;
        }
        let word = a.len() <= 24
            && a.chars().next().is_some_and(|c| c.is_ascii_lowercase())
            && a.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
        if word {
            return Some(a.clone());
        }
        if !after_flag {
            return None;
        }
        after_flag = false;
    }
    None
}

/// A program's name from how it was written: `/usr/bin/curl`, `C:\x\CURL.EXE` and
/// `curl` are all `curl`.
fn command_name(word: &str) -> Option<String> {
    let base = word.rsplit(['/', '\\']).next().unwrap_or(word).to_ascii_lowercase();
    let base = [".exe", ".cmd", ".bat"].iter().find_map(|s| base.strip_suffix(s)).unwrap_or(&base).to_string();
    let named = base.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || matches!(c, '_' | '.' | '['))
        && base.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '[' | '+'));
    named.then_some(base)
}

fn is_assignment(w: &str) -> bool {
    match w.split_once('=') {
        Some((name, _)) => !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !name.starts_with(|c: char| c.is_ascii_digit()),
        None => false,
    }
}

fn is_duration(w: &str) -> bool {
    let digits = w.trim_end_matches(['s', 'm', 'h', 'd']);
    !digits.is_empty() && digits != w && digits.parse::<f64>().is_ok()
}

/// A line split into its simple commands, each as words with quotes removed. Splits on
/// `;`, `&`, `|`, newlines and the parentheses of subshells and `$( )`; a quoted
/// separator is part of its word. Backtick substitutions are read as commands too. The
/// body of a here-document is text, not commands, and is skipped whole.
fn segments(line: &str, powershell: bool) -> Vec<Vec<String>> {
    let mut out = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut word = String::new();
    let mut in_word = false;
    // Delimiters of here-documents opened on the current line, in order.
    let mut heredocs: Vec<String> = Vec::new();
    let mut chars = line.chars().peekable();
    let end_word = |word: &mut String, in_word: &mut bool, words: &mut Vec<String>| {
        if *in_word {
            words.push(std::mem::take(word));
            *in_word = false;
        }
    };
    while let Some(c) = chars.next() {
        if c == '\n' && !heredocs.is_empty() {
            end_word(&mut word, &mut in_word, &mut words);
            if !words.is_empty() {
                out.push(std::mem::take(&mut words));
            }
            for delim in std::mem::take(&mut heredocs) {
                loop {
                    let body_line: String = chars.by_ref().take_while(|&q| q != '\n').collect();
                    if body_line.trim() == delim || chars.peek().is_none() {
                        break;
                    }
                }
            }
            continue;
        }
        if c == '<' && chars.peek() == Some(&'<') {
            chars.next();
            if chars.peek() == Some(&'<') {
                // A here-string: its word is text, skipped by the redirection branch.
                chars.next();
            } else {
                end_word(&mut word, &mut in_word, &mut words);
                if chars.peek() == Some(&'-') {
                    chars.next();
                }
                while chars.peek().is_some_and(|n| *n == ' ') {
                    chars.next();
                }
                let mut delim = String::new();
                while let Some(&n) = chars.peek() {
                    if n.is_whitespace() || matches!(n, ';' | '&' | '|' | ')') {
                        break;
                    }
                    chars.next();
                    if !matches!(n, '\'' | '"' | '\\') {
                        delim.push(n);
                    }
                }
                if !delim.is_empty() {
                    heredocs.push(delim);
                }
                continue;
            }
        }
        match c {
            '\'' => {
                in_word = true;
                for q in chars.by_ref() {
                    if q == '\'' {
                        break;
                    }
                    word.push(q);
                }
            }
            '"' => {
                in_word = true;
                while let Some(q) = chars.next() {
                    match q {
                        '"' => break,
                        // Inside double quotes a backslash escapes only these; before
                        // anything else (a Windows path) it is itself.
                        '\\' if !powershell && chars.peek().is_some_and(|n| matches!(n, '"' | '\\' | '$' | '`' | '\n')) => {
                            if let Some(n) = chars.next() {
                                word.push(n);
                            }
                        }
                        _ => word.push(q),
                    }
                }
            }
            // PowerShell's escape is the backtick; a backslash is a path separator.
            '\\' if powershell => {
                in_word = true;
                word.push(c);
            }
            '`' if powershell => {
                if let Some(n) = chars.next() {
                    in_word = true;
                    word.push(n);
                }
            }
            '\\' => {
                // A line continuation joins the lines; any other escape is the character.
                match chars.next() {
                    Some('\n') | None => {}
                    Some(n) => {
                        in_word = true;
                        word.push(n);
                    }
                }
            }
            ';' | '&' | '|' | '\n' | '(' | ')' | '`' => {
                end_word(&mut word, &mut in_word, &mut words);
                if !words.is_empty() {
                    out.push(std::mem::take(&mut words));
                }
            }
            '$' if chars.peek() == Some(&'(') => {
                end_word(&mut word, &mut in_word, &mut words);
                if !words.is_empty() {
                    out.push(std::mem::take(&mut words));
                }
            }
            '#' if !in_word => {
                // A comment runs to the end of its line.
                for q in chars.by_ref() {
                    if q == '\n' {
                        break;
                    }
                }
                end_word(&mut word, &mut in_word, &mut words);
                if !words.is_empty() {
                    out.push(std::mem::take(&mut words));
                }
            }
            '<' | '>' => {
                // A redirection's target is a file, not a command or an argument.
                end_word(&mut word, &mut in_word, &mut words);
                while chars.peek().is_some_and(|n| matches!(n, '>' | '&' | '<')) {
                    chars.next();
                }
                while chars.peek().is_some_and(|n| *n == ' ') {
                    chars.next();
                }
                while chars.peek().is_some_and(|n| !n.is_whitespace() && !matches!(n, ';' | '&' | '|' | ')')) {
                    chars.next();
                }
            }
            c if c.is_whitespace() => end_word(&mut word, &mut in_word, &mut words),
            c => {
                in_word = true;
                word.push(c);
            }
        }
    }
    end_word(&mut word, &mut in_word, &mut words);
    if !words.is_empty() {
        out.push(words);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    use Category::*;

    fn shell(line: &str) -> (Category, String) {
        classify_shell(line, false)
    }

    fn pwsh(line: &str) -> (Category, String) {
        let c = classify("PowerShell", &json!({ "command": line }));
        assert_eq!(c.verb, "pwsh");
        (c.category, c.label)
    }

    /// `classify` as a (category, verb, label) triple, for short asserts.
    fn call(tool: &str, input: serde_json::Value) -> (Category, String, String) {
        let c = classify(tool, &input);
        (c.category, c.verb, c.label)
    }

    fn t(category: Category, verb: &str, label: &str) -> (Category, String, String) {
        (category, verb.to_string(), label.to_string())
    }

    #[test]
    fn file_tools_name_the_last_two_path_components() {
        assert_eq!(call("Read", json!({"file_path": "/Users/me/src/app/main.rs"})), t(Files, "read", "app/main.rs"));
        assert_eq!(call("Edit", json!({"file_path": "C:\\work\\x\\lib.rs"})), t(Files, "edit", "x/lib.rs"));
        assert_eq!(call("Write", json!({"file_path": "notes.md", "content": "secret"})), t(Files, "write", "notes.md"));
        assert_eq!(call("Grep", json!({"pattern": "password", "path": "/repo/src"})), t(Files, "grep", "repo/src"));
        assert_eq!(call("Glob", json!({"pattern": "**/*.rs"})), t(Files, "glob", ""));
    }

    #[test]
    fn instruction_files_and_auto_memory_are_memory() {
        let memory = |p: &str| classify("Read", &json!({ "file_path": p })).category;
        assert_eq!(memory("/repo/CLAUDE.md"), Memory);
        assert_eq!(memory("/Users/me/.claude/projects/-repo/memory/MEMORY.md"), Memory);
        assert_eq!(memory("/Users/me/.claude/projects/-repo/memory/user-role.md"), Memory);
        assert_eq!(memory("/repo/docs/memory/notes.md"), Files);
        assert_eq!(classify("mcp__memory__search", &json!({})).category, Memory);
    }

    #[test]
    fn mcp_tools_go_by_server() {
        assert_eq!(call("mcp__chrome-user__click", json!({})), t(Browser, "mcp", "chrome-user \u{00b7} click"));
        assert_eq!(call("mcp__claude_ai_Slack__send", json!({})), t(Tools, "mcp", "Slack \u{00b7} send"));
        assert_eq!(call("mcp__weird server__x", json!({})), t(Tools, "mcp", ""));
    }

    #[test]
    fn web_and_agents_and_skills() {
        assert_eq!(call("WebFetch", json!({"url": "https://user@docs.rs/x?y=1"})), t(Web, "fetch", "docs.rs"));
        assert_eq!(call("WebSearch", json!({"query": "private words"})), t(Web, "search", ""));
        assert_eq!(call("Agent", json!({"subagent_type": "Explore", "prompt": "find it"})), t(Agents, "agent", "Explore"));
        assert_eq!(call("Agent", json!({"subagent_type": "a prompt with spaces"})), t(Agents, "agent", ""));
        assert_eq!(call("SubagentHandback", json!({})), t(Agents, "handback", ""));
        assert_eq!(call("Skill", json!({"skill": "pr-review-toolkit:review-pr"})), t(Skills, "skill", "pr-review-toolkit:review-pr"));
        assert_eq!(call("AskUserQuestion", json!({})), t(You, "ask", ""));
        assert_eq!(call("SomethingNew", json!({})), t(Tools, "tool", "SomethingNew"));
        assert_eq!(call("Bash", json!({"command": "cargo test"})), t(Shell, "bash", "cargo test"));
    }

    #[test]
    fn shell_lines_go_by_the_commands_in_them() {
        assert_eq!(shell("cargo test --lib"), (Shell, "cargo test".into()));
        assert_eq!(shell("ls -la && cat x.txt | grep foo"), (Files, "ls".into()));
        assert_eq!(shell("cd /repo && git status"), (Shell, "git status".into()));
        assert_eq!(shell("git push origin main"), (Web, "git push".into()));
        assert_eq!(shell("curl -s https://x | jq ."), (Web, "curl".into()));
        assert_eq!(shell("echo hi > out.txt"), (Shell, String::new()));
        assert_eq!(shell("FOO=1 sudo -E timeout 30 /usr/bin/curl x"), (Web, "curl".into()));
        assert_eq!(shell("npm install"), (Web, "npm install".into()));
        assert_eq!(shell("npm run build"), (Shell, "npm run".into()));
        assert_eq!(shell("for f in *.rs; do wc -l $f; done"), (Files, "wc".into()));
        assert_eq!(shell("echo $(curl -s x)"), (Web, "curl".into()));
        assert_eq!(shell("echo \"a; curl x\""), (Shell, String::new()));
        assert_eq!(shell("\"C:\\tools\\CURL.EXE\" http://x"), (Web, "curl".into()));
        assert_eq!(pwsh("C:\\tools\\CURL.EXE http://x"), (Web, "curl".into()));
        assert_eq!(pwsh("& \"C:\\Program Files\\Git\\bin\\git.exe\" push"), (Web, "git push".into()));
        assert_eq!(pwsh("Get-Content x.txt | Select-String foo"), (Files, "get-content".into()));
        assert_eq!(pwsh("Invoke-WebRequest https://x -OutFile y"), (Web, "invoke-webrequest".into()));
        assert_eq!(shell("python3 -c 'import os'"), (Shell, "python3".into()));
        assert_eq!(shell("# just a comment"), (Shell, String::new()));
        assert_eq!(shell(""), (Shell, String::new()));
    }

    #[test]
    fn a_here_document_is_text_not_commands() {
        assert_eq!(shell("cat > notes.txt <<'EOF'\ncurl secret words\nEOF\nls"), (Files, "cat".into()));
        assert_eq!(shell("python3 - <<EOF\nimport os\nEOF"), (Shell, "python3".into()));
        assert_eq!(shell("cat <<-END\n\thello there\n\tEND\ngit push"), (Web, "git push".into()));
        assert_eq!(shell("grep x <<< \"curl stuff\""), (Files, "grep".into()));
        assert_eq!(shell("echo $((1 + 2))"), (Shell, String::new()));
    }

    #[test]
    fn a_subcommand_is_shown_only_when_it_is_a_plain_word() {
        assert_eq!(shell("git commit -m 'Fix the thing'"), (Shell, "git commit".into()));
        assert_eq!(shell("git -C /repo log"), (Shell, "git log".into()));
        assert_eq!(shell("make"), (Shell, "make".into()));
        assert_eq!(shell("python3 secret_script.py"), (Shell, "python3".into()));
    }

    fn bash(label: &str) -> Classified {
        Classified { category: Shell, verb: "bash".into(), label: label.into(), path: None }
    }

    fn edit(file: &str) -> Classified {
        classify("Edit", &json!({ "file_path": file }))
    }

    fn ask() -> Classified {
        classify("AskUserQuestion", &json!({}))
    }

    fn pendings(b: &Board) -> Vec<&Pending> {
        b.lines.iter().filter_map(|l| if let Line::Pending(p) = l { Some(p) } else { None }).collect()
    }

    fn calls(b: &Board) -> Vec<&Call> {
        b.lines.iter().filter_map(|l| if let Line::Call(c) = l { Some(c) } else { None }).collect()
    }

    fn marks(b: &Board) -> Vec<Mark> {
        b.lines.iter().filter_map(|l| if let Line::Mark { mark, .. } = l { Some(*mark) } else { None }).collect()
    }

    #[test]
    fn a_call_runs_until_its_end_and_counts_once() {
        let mut b = Board::default();
        b.bind("s1", 1);
        b.tool_started("t1", bash("cargo test"), None, 10);
        b.tool_started("t1", bash("cargo test"), None, 11);
        assert_eq!((b.calls, b.running()), (1, 1));
        b.tool_ended("t1", Status::Ok, None, None, 20);
        assert_eq!(b.running(), 0);
        assert_eq!(calls(&b)[0].ended_ms, Some(20));
        assert_eq!(calls(&b)[0].duration(99), 10, "with no measure of its own, from when it was heard of");
    }

    // The agent's own timing beats the timestamps, which the event log's batching can
    // put in the same moment.
    #[test]
    fn a_call_takes_the_time_the_agent_measured() {
        let mut b = Board::default();
        b.tool_started("t1", bash("ls"), None, 100);
        b.tool_ended("t1", Status::Ok, Some(12), None, 100);
        assert_eq!(calls(&b)[0].duration(500), 12);
        assert_eq!(format_duration(calls(&b)[0].duration(500)), "12ms");
        b.tool_started("t2", bash("ls"), None, 200);
        assert_eq!(calls(&b)[1].duration(450), 250, "a running call counts up from its start");
    }

    #[test]
    fn an_end_before_its_start_is_kept_for_it() {
        let mut b = Board::default();
        b.tool_ended("t1", Status::Failed, Some(7), None, 5);
        b.tool_started("t1", bash("cargo"), None, 6);
        let c = calls(&b)[0];
        assert_eq!((c.status, c.ended_ms, c.took_ms), (Status::Failed, Some(6), Some(7)));
    }

    #[test]
    fn a_turn_is_marked_from_its_prompt_to_its_end() {
        let mut b = Board::default();
        b.bind("s1", 1);
        b.prompt(100);
        b.subagent_started("a1", "", 0);
        b.turn_ended(1_300);
        b.report(2_000);
        b.subagent_stopped("a1");
        b.turn_ended(2_500);
        assert_eq!(
            marks(&b),
            vec![
                Mark::Conversation,
                Mark::Prompt(1),
                Mark::Done { took_ms: Some(1_200), waiting: 1 },
                Mark::Report,
                Mark::Done { took_ms: Some(500), waiting: 0 },
            ]
        );
    }

    #[test]
    fn a_new_conversation_is_marked_and_the_old_lines_stay() {
        let mut b = Board::default();
        b.bind("s1", 1);
        b.tool_started("t1", bash("ls"), None, 2);
        b.bind("s1", 3);
        assert_eq!((marks(&b).len(), b.calls), (1, 1), "the same conversation again (a compaction) is no new one");
        b.bind("s2", 4);
        assert_eq!(marks(&b), vec![Mark::Conversation, Mark::Conversation]);
        assert_eq!((calls(&b).len(), b.calls), (1, 0));
    }

    #[test]
    fn an_interrupt_stops_what_runs() {
        let mut b = Board::default();
        b.tool_started("t1", bash("sleep"), None, 100);
        b.subagent_started("a1", "", 0);
        b.interrupted(200);
        assert_eq!(calls(&b)[0].status, Status::Stopped);
        assert!(b.subagents.is_empty());
        assert_eq!(marks(&b), vec![Mark::Interrupted]);
    }

    #[test]
    fn running_calls_outlast_finished_lines_when_the_log_is_full() {
        let mut b = Board::default();
        b.tool_started("long", bash("sleep"), None, 0);
        for i in 0..KEEP + 10 {
            b.tool_started(&format!("t{i}"), bash("ls"), None, 1);
            b.tool_ended(&format!("t{i}"), Status::Ok, None, None, 2);
        }
        assert_eq!(b.lines.len(), KEEP);
        assert!(calls(&b).iter().any(|c| c.id == "long"));
    }

    #[test]
    fn durations_read_like_a_terminal() {
        assert_eq!(format_duration(0), "<1ms");
        assert_eq!(format_duration(302), "302ms");
        assert_eq!(format_duration(5_840), "5.8s");
        assert_eq!(format_duration(65_000), "1m05s");
    }

    #[test]
    fn a_file_tool_carries_its_whole_path_and_nothing_else_does() {
        assert_eq!(classify("Edit", &json!({"file_path": "/repo/src/a.rs"})).path.as_deref(), Some("/repo/src/a.rs"));
        assert_eq!(classify("Read", &json!({"file_path": ""})).path, None);
        assert_eq!(classify("Grep", &json!({"path": "/repo/src"})).path, None);
        assert_eq!(classify("Bash", &json!({"command": "cat /repo/a.rs"})).path, None);
    }

    // The payloads are Claude 2.1.351's, trimmed to what is read.
    #[test]
    fn changed_lines_come_from_the_agents_own_diff() {
        let edit = json!({"structuredPatch": [{"lines": [" one", "-three", "+THREE", "+3b", " four"]}]});
        assert_eq!(changed_lines("Edit", &edit), Some((2, 1)));
        let created = json!({"type": "create", "content": "a\nb\nc\n", "structuredPatch": []});
        assert_eq!(changed_lines("Write", &created), Some((3, 0)));
        let rewritten = json!({"type": "update", "structuredPatch": [{"lines": ["-one", "-two", "+a"]}]});
        assert_eq!(changed_lines("Write", &rewritten), Some((1, 2)));
        assert_eq!(changed_lines("Read", &edit), None);
        assert_eq!(changed_lines("Edit", &json!({})), None);
    }

    #[test]
    fn a_sub_agents_calls_hang_under_its_thread() {
        let mut b = Board::default();
        b.subagent_started("a1", "Explore", 10);
        b.tool_started("t1", bash("ls"), Some("a1"), 11);
        b.tool_started("t2", bash("ls"), Some("a2"), 12);
        b.subagent_started("a2", "Plan", 13);
        b.tool_started("t3", bash("ls"), None, 14);
        let threads: Vec<(u8, &str)> = b
            .lines
            .iter()
            .filter_map(|l| if let Line::Thread { slot, name, .. } = l { Some((*slot, name.as_str())) } else { None })
            .collect();
        assert_eq!(threads, vec![(0, "Explore"), (1, "Plan")], "a call heard before its start opens the thread, the start names it");
        let slots: Vec<Option<u8>> = calls(&b).iter().map(|c| c.thread).collect();
        assert_eq!(slots, vec![Some(0), Some(1), None]);
    }

    #[test]
    fn an_approval_waits_until_the_call_it_allowed_has_run() {
        let mut b = Board::default();
        b.tool_started("t1", bash("cargo test"), None, 1_000);
        b.permission_asked(bash("cargo test"), 1_050);
        assert_eq!(pendings(&b)[0].answer, None);
        assert!(b.asking_about("t1"));
        // Claude's measure of the call leaves out the wait.
        b.tool_ended("t1", Status::Ok, Some(300), None, 4_350);
        assert!(!b.asking_about("t1"));
        let p = pendings(&b)[0];
        assert_eq!((p.outcome(), p.waited_ms, p.label.as_str()), (Some("allowed"), Some(3_000), "cargo test"));
        assert_eq!(b.calls, 1, "an approval is no call of its own");
    }

    #[test]
    fn the_dialog_leaving_answers_and_esc_before_it_says_no() {
        let mut b = Board::default();
        b.tool_started("t1", bash("rm"), None, 1_000);
        b.permission_asked(bash("rm"), 1_000);
        b.user_interrupted(3_000);
        b.dialog_closed(3_100);
        let p = pendings(&b)[0];
        assert_eq!((p.outcome(), p.waited_ms), (Some("denied"), Some(2_000)));
        assert_eq!(calls(&b)[0].status, Status::Stopped, "a denied call never ran");

        let mut b = Board::default();
        b.tool_started("t1", bash("cargo build"), None, 1_000);
        b.permission_asked(bash("cargo build"), 1_000);
        b.dialog_closed(2_500);
        b.user_interrupted(9_000);
        let p = pendings(&b)[0];
        assert_eq!((p.outcome(), p.waited_ms), (Some("allowed"), Some(1_500)), "Esc during the run it allowed changes nothing");
    }

    #[test]
    fn a_no_picked_with_enter_shows_when_the_turn_ends_with_the_call_never_run() {
        let mut b = Board::default();
        b.prompt(500);
        b.tool_started("t1", bash("rm"), None, 1_000);
        b.permission_asked(bash("rm"), 1_000);
        b.dialog_closed(2_000);
        b.turn_ended(2_500);
        assert_eq!(pendings(&b)[0].outcome(), Some("denied"));
        assert_eq!(calls(&b)[0].status, Status::Stopped);
    }

    #[test]
    fn a_question_is_its_pending_line_not_a_call() {
        let mut b = Board::default();
        b.tool_started("q1", ask(), None, 1_000);
        b.permission_asked(ask(), 1_030);
        assert_eq!((calls(&b).len(), b.calls), (0, 0));
        b.tool_ended("q1", Status::Ok, Some(0), None, 4_030);
        let p = pendings(&b)[0];
        assert_eq!((p.ask, p.outcome(), p.waited_ms), (Ask::Question, Some("answered"), Some(3_000)));
        assert!(b.early_ends.is_empty(), "its end found its line");
    }

    // The permission hook and the async start hook race; the start can come second.
    #[test]
    fn a_permission_heard_before_its_call_pairs_with_it() {
        let mut b = Board::default();
        b.permission_asked(bash("rm"), 1_000);
        b.tool_started("t1", bash("rm"), None, 1_010);
        b.tool_ended("t1", Status::Ok, Some(10), None, 2_020);
        assert_eq!(pendings(&b)[0].outcome(), Some("allowed"));

        let mut b = Board::default();
        b.permission_asked(ask(), 1_000);
        b.tool_started("q1", ask(), None, 1_010);
        assert!(calls(&b).is_empty());
        b.user_interrupted(2_000);
        assert_eq!(pendings(&b)[0].outcome(), Some("dismissed"));
    }

    /// Each line as a word, to read a whole log at a glance.
    fn kinds(b: &Board) -> Vec<&'static str> {
        let kind = |l: &Line| match l {
            Line::Call(_) => "call",
            Line::Pending(_) => "pending",
            Line::Thread { .. } => "thread",
            Line::Thought { .. } => "thought",
            Line::Recap { .. } => "recap",
            Line::Mark { mark, .. } => match mark {
                Mark::Prompt(_) => "prompt",
                Mark::Report => "report",
                Mark::Done { .. } => "done",
                Mark::Interrupted => "stopped",
                Mark::Conversation => "session",
            },
        };
        b.lines.iter().map(kind).collect()
    }

    fn recaps(b: &Board) -> Vec<(u64, Tally)> {
        b.lines.iter().filter_map(|l| if let Line::Recap { at_ms, tally } = l { Some((*at_ms, *tally)) } else { None }).collect()
    }

    /// A whole turn: a prompt at `at`, one edit, and its end 1 s later.
    fn turn(b: &mut Board, at: u64) {
        b.prompt(at);
        b.tool_started(&format!("t{at}"), edit("/r/a.rs"), None, at + 100);
        b.tool_ended(&format!("t{at}"), Status::Ok, Some(10), Some((3, 1)), at + 200);
        b.turn_ended(at + 1_000);
    }

    #[test]
    fn a_prompt_after_finished_work_starts_the_log_over() {
        let mut b = Board::default();
        b.bind("s1", 1);
        turn(&mut b, 10_000);
        assert_eq!(b.job, 1);
        turn(&mut b, 20_000);
        assert_eq!(kinds(&b), ["session", "prompt", "call", "done", "prompt", "call", "done"], "the last one stays whole");
        assert_eq!(b.job, 2);
        turn(&mut b, 30_000);
        assert_eq!(kinds(&b), ["session", "recap", "prompt", "call", "done", "prompt", "call", "done"]);
        let (at, t) = recaps(&b)[0];
        assert_eq!((at, t.calls, t.files, t.added, t.removed, t.took_ms, t.stopped), (10_000, 1, 1, 3, 1, Some(1_000), false));
        assert!(b.shape(31_000)[2].tally.is_some(), "and the work before the last can be folded");
        for i in 4..300 {
            turn(&mut b, i * 10_000);
        }
        assert_eq!(recaps(&b).len(), RECAPS);
        assert_eq!(b.lines.len(), RECAPS + 6, "days of prompts stay a page");
    }

    #[test]
    fn the_log_is_not_cleared_while_work_goes_on() {
        let mut b = Board::default();
        turn(&mut b, 10_000);
        // A follow-up sent mid-turn, and taken up when the turn ends.
        b.prompt(20_000);
        b.prompt(20_500);
        b.turn_ended(21_000);
        b.taken_up(21_000);
        b.prompt(21_500);
        b.subagent_started("a1", "Explore", 22_000);
        b.turn_ended(23_000);
        // Paused on a sub-agent, then woken by it.
        b.prompt(24_000);
        b.turn_ended(24_500);
        b.subagent_stopped("a1");
        b.report(25_000);
        b.prompt(25_500);
        b.turn_ended(26_000);
        assert_eq!((b.job, recaps(&b).len()), (2, 0));
        b.prompt(30_000);
        assert_eq!((b.job, recaps(&b).len()), (7, 1), "over at last");
    }

    #[test]
    fn a_turn_stopped_with_esc_is_over_and_says_so() {
        let mut b = Board::default();
        b.prompt(1_000);
        b.tool_started("t1", bash("cargo"), None, 1_100);
        b.user_interrupted(3_000);
        turn(&mut b, 10_000);
        assert_eq!(kinds(&b), ["prompt", "call", "stopped", "prompt", "call", "done"]);
        assert_eq!(calls(&b)[0].status, Status::Stopped);
        turn(&mut b, 20_000);
        let (_, t) = recaps(&b)[0];
        assert_eq!((t.stopped, t.took_ms), (true, Some(2_000)));

        // An Esc that only closed a list of completions: the calls go on, so does the turn.
        let mut b = Board::default();
        b.prompt(1_000);
        b.user_interrupted(2_000);
        b.tool_started("t1", bash("cargo"), None, 9_000);
        b.prompt(9_500);
        assert_eq!(b.job, 1);
    }

    #[test]
    fn a_slash_command_does_not_push_the_last_turn_out() {
        let mut b = Board::default();
        turn(&mut b, 10_000);
        turn(&mut b, 20_000);
        // `/model`, closed with Esc, twice; then one that ran, and a prompt after it.
        for at in [30_000, 31_000] {
            b.prompt(at);
            b.user_interrupted(at + 500);
        }
        b.prompt(32_000);
        b.prompt(40_000);
        assert_eq!(kinds(&b), ["recap", "prompt", "call", "done", "prompt", "prompt"], "the last turn with work in it is still whole");
        b.turn_ended(41_000);
        turn(&mut b, 50_000);
        turn(&mut b, 60_000);
        assert_eq!(recaps(&b).iter().map(|r| r.0).collect::<Vec<_>>(), [10_000, 20_000, 40_000], "and leaves no recap");
    }

    #[test]
    fn a_long_thought_gets_a_line_and_the_one_under_way_shows() {
        let live = |b: &Board, now: u64| {
            let mut copy = b.clone();
            copy.add_thinking(now);
            match copy.lines.back() {
                Some(Line::Thought { started_ms, ended_ms: None }) => Some(*started_ms),
                _ => None,
            }
        };
        let mut b = Board::default();
        assert_eq!(live(&b, 9_000), None, "no turn, no thought");
        b.prompt(10_000);
        assert_eq!(live(&b, 10_500), None, "not at once");
        assert_eq!(live(&b, 12_000), Some(10_000));
        b.tool_started("t1", bash("ls"), None, 18_000);
        assert_eq!(live(&b, 30_000), None, "a call is running");
        b.tool_started("t2", bash("ls"), None, 18_100);
        b.tool_ended("t1", Status::Ok, None, None, 19_000);
        assert_eq!(live(&b, 30_000), None, "so is the other");
        b.tool_ended("t2", Status::Ok, None, None, 20_000);
        assert_eq!(live(&b, 22_000), Some(20_000));
        // A sub-agent's calls are not the main loop's.
        b.tool_started("s1", bash("ls"), Some("a1"), 21_000);
        assert_eq!(live(&b, 22_000), Some(20_000));
        b.tool_ended("s1", Status::Ok, None, None, 21_500);
        b.tool_started("t3", bash("ls"), None, 22_000);
        b.tool_ended("t3", Status::Ok, None, None, 23_000);
        b.turn_ended(30_000);
        assert_eq!(live(&b, 40_000), None);
        let thoughts: Vec<(u64, u64)> = b
            .lines
            .iter()
            .filter_map(|l| if let Line::Thought { started_ms, ended_ms: Some(e) } = l { Some((*started_ms, *e)) } else { None })
            .collect();
        assert_eq!(thoughts, [(10_000, 18_000), (23_000, 30_000)], "the 2 s before t3 are not worth a line");

        b.prompt(50_000);
        b.user_interrupted(53_000);
        assert_eq!(live(&b, 55_000), None, "stopped");
    }

    #[test]
    fn a_turn_longer_than_the_log_still_counts_every_call() {
        let mut b = Board::default();
        turn(&mut b, 1_000);
        b.prompt(10_000);
        let n = KEEP as u64 * 2;
        for i in 0..n {
            b.tool_started(&format!("x{i}"), edit(&format!("/r/{}.rs", i % 7)), None, 10_100 + i);
            b.tool_ended(&format!("x{i}"), Status::Ok, Some(1), Some((1, 0)), 10_100 + i);
        }
        b.turn_ended(20_000);
        assert_eq!(kinds(&b)[..2], ["recap", "prompt"], "the finished turn made room first, and the prompt stays");
        assert_eq!(b.lines.len(), KEEP + 1);
        let shapes = b.shape(20_000);
        for t in [shapes[1].tally, shapes[KEEP].tally] {
            let t = t.expect("over");
            assert_eq!((t.calls, t.files, t.added, t.took_ms), (n as u32, 7, n as u32, Some(10_000)));
        }
    }

    #[test]
    fn the_pace_outlives_the_lines() {
        let mut b = Board::default();
        for at in [10_000, 20_000, 30_000, 40_000] {
            turn(&mut b, at);
        }
        assert_eq!((calls(&b).len(), b.starts.len()), (2, 4));
        turn(&mut b, 10_000 + PACE_MINUTES as u64 * 60_000);
        assert_eq!(b.starts.len(), 4, "the first is too old to count");
    }

    #[test]
    fn shape_lays_each_turn_out_on_its_own_timeline() {
        let mut b = Board::default();
        b.prompt(1_000);
        b.tool_started("t1", edit("/r/a.rs"), None, 1_100);
        b.tool_ended("t1", Status::Ok, Some(10), Some((3, 1)), 1_200);
        b.tool_started("t2", edit("/r/a.rs"), None, 1_300);
        b.tool_ended("t2", Status::Ok, Some(10), Some((2, 0)), 1_400);
        b.tool_started("t3", bash("cargo test"), None, 1_500);
        b.tool_ended("t3", Status::Ok, Some(400), None, 1_900);
        b.turn_ended(3_000);
        b.prompt(5_000);
        b.tool_started("t4", bash("ls"), None, 5_100);
        let s = b.shape(6_000);
        assert_eq!(s[1].timeline, Some((1_000, 3_000)));
        let done = s[4].tally.expect("a done line sums its turn");
        assert_eq!((done.calls, done.files, done.added, done.removed, done.took_ms), (3, 1, 5, 1, Some(2_000)));
        assert_eq!(done.mix[Category::Files.index()], 2);
        let prompt = s[0].tally.expect("a turn that is over can fold");
        assert_eq!((prompt.calls, prompt.took_ms), (3, Some(2_000)));
        assert_eq!(s[5].tally, None, "the turn still running cannot");
        assert_eq!(s[6].timeline, Some((5_000, 6_000)), "an open turn reaches as far as its running call");
    }
}
