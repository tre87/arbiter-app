//! The activity log's model: what kind of work each tool call is, and the log of what one
//! pane's agent has been doing. Pure and synchronous: `AgentHandle` feeds it from the
//! agent's hook events, the UI shows it (`src/bin/activity_log.rs`).
//!
//! What it keeps is names, never content: a file's last two path components, a command's
//! name (and a subcommand from a fixed list), a host, a server and tool name. The
//! classification runs in the hook process (`agent::claude`), so a tool's input (a file
//! being written, a command line) never reaches the event log at all.

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The kind of work a call is; its log line takes a colour and an icon from it. The serde
/// names are the event log's.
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
    /// Made by a sub-agent rather than the main loop.
    pub sub: bool,
    pub started_ms: u64,
    pub ended_ms: Option<u64>,
    /// How long the call ran, as the agent measured it (Claude's `duration_ms`). The two
    /// timestamps above are when Arbiter heard of the start and the end, which the event
    /// log's batching can put in the same moment.
    pub took_ms: Option<u64>,
    pub status: Status,
}

impl Call {
    /// How long the call ran, or has run so far at `now`: the agent's own measure when
    /// it gave one.
    pub fn duration(&self, now: u64) -> u64 {
        self.took_ms.unwrap_or_else(|| self.ended_ms.unwrap_or(now).saturating_sub(self.started_ms))
    }
}

/// A line of the log that is not a tool call.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    /// The user sent a prompt.
    Prompt,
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
}

/// Lines kept per pane.
const KEEP: usize = 400;
/// Ends that may arrive before their starts (the hooks run async, so two processes race).
const EARLY_ENDS: usize = 32;

/// What one pane's agent has been doing, across its conversations.
#[derive(Clone, Debug, Default)]
pub struct Board {
    /// Oldest first, at most `KEEP`.
    pub lines: VecDeque<Line>,
    /// Tool calls in the current conversation.
    pub calls: u32,
    /// Sub-agents running now, by the agent's ids, oldest first.
    pub subagents: Vec<String>,
    /// The conversation the log is in now.
    session: Option<String>,
    /// When the turn now running started, at its prompt or report (0 = none).
    turn_ms: u64,
    early_ends: Vec<EarlyEnd>,
}

/// A call's end heard before its start, kept for the start that follows.
#[derive(Clone, Debug)]
struct EarlyEnd {
    id: String,
    status: Status,
    took_ms: Option<u64>,
    at: u64,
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
        self.turn_ms = 0;
        self.mark(Mark::Conversation, now);
    }

    pub fn tool_started(&mut self, id: &str, c: Classified, sub: bool, now: u64) {
        if self.call_mut(id).is_some() {
            return;
        }
        let early = self.early_ends.iter().position(|e| e.id == id).map(|i| self.early_ends.remove(i));
        let (status, ended_ms, took_ms) = match early {
            Some(e) => (e.status, Some(e.at.max(now)), e.took_ms),
            None => (Status::Running, None, None),
        };
        self.calls += 1;
        self.push(Line::Call(Call {
            id: id.to_string(),
            category: c.category,
            verb: c.verb,
            label: c.label,
            sub,
            started_ms: now,
            ended_ms,
            took_ms,
            status,
        }));
    }

    /// A call ended; `took_ms` is how long it ran by the agent's own measure, if it said.
    pub fn tool_ended(&mut self, id: &str, status: Status, took_ms: Option<u64>, now: u64) {
        match self.call_mut(id) {
            Some(c) if c.status == Status::Running => {
                c.status = status;
                c.ended_ms = Some(now);
                c.took_ms = took_ms;
            }
            Some(_) => {}
            None => {
                self.early_ends.push(EarlyEnd { id: id.to_string(), status, took_ms, at: now });
                if self.early_ends.len() > EARLY_ENDS {
                    self.early_ends.remove(0);
                }
            }
        }
    }

    pub fn prompt(&mut self, now: u64) {
        self.turn_ms = now;
        self.mark(Mark::Prompt, now);
    }

    pub fn report(&mut self, now: u64) {
        self.turn_ms = now;
        self.mark(Mark::Report, now);
    }

    pub fn turn_ended(&mut self, now: u64) {
        let took_ms = (self.turn_ms != 0).then(|| now.saturating_sub(self.turn_ms));
        self.turn_ms = 0;
        self.mark(Mark::Done { took_ms, waiting: self.subagents.len() as u32 }, now);
    }

    /// The user stopped the turn: whatever was running is stopped with it.
    pub fn interrupted(&mut self, now: u64) {
        for line in self.lines.iter_mut() {
            if let Line::Call(c) = line {
                if c.status == Status::Running {
                    c.status = Status::Stopped;
                    c.ended_ms = Some(now);
                }
            }
        }
        self.subagents.clear();
        self.turn_ms = 0;
        self.mark(Mark::Interrupted, now);
    }

    pub fn subagent_started(&mut self, id: &str) {
        if !self.subagents.iter().any(|s| s == id) {
            self.subagents.push(id.to_string());
        }
    }

    pub fn subagent_stopped(&mut self, id: &str) {
        self.subagents.retain(|s| s != id);
    }

    /// The agent's own list of the sub-agents running now, which replaces the board's.
    pub fn subagents_running(&mut self, ids: &[String]) {
        self.subagents = ids.to_vec();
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

    fn mark(&mut self, mark: Mark, now: u64) {
        self.push(Line::Mark { mark, at_ms: now });
    }

    fn push(&mut self, line: Line) {
        self.lines.push_back(line);
        while self.lines.len() > KEEP {
            // A call still running outlasts finished lines: its end is still to come.
            match self.lines.iter().position(|l| !matches!(l, Line::Call(c) if c.status == Status::Running)) {
                Some(i) => {
                    self.lines.remove(i);
                }
                None => {
                    self.lines.pop_front();
                }
            }
        }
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
}

/// What a tool call is. `input` is the tool's input as the agent hands it to a hook;
/// only names are taken from it.
pub fn classify(tool: &str, input: &Value) -> Classified {
    use Category::*;
    let s = |key: &str| input.get(key).and_then(Value::as_str).unwrap_or("");
    let named = |v: &str, max: usize| if is_name(v, max) { v.to_string() } else { String::new() };
    let c = |category: Category, verb: &str, label: String| Classified { category, verb: verb.to_string(), label };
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
            c(category, verb, short_path(path))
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
    Classified { category, verb: "mcp".to_string(), label }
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
        Classified { category: Shell, verb: "bash".into(), label: label.into() }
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
        b.tool_started("t1", bash("cargo test"), false, 10);
        b.tool_started("t1", bash("cargo test"), false, 11);
        assert_eq!((b.calls, b.running()), (1, 1));
        b.tool_ended("t1", Status::Ok, None, 20);
        assert_eq!(b.running(), 0);
        assert_eq!(calls(&b)[0].ended_ms, Some(20));
        assert_eq!(calls(&b)[0].duration(99), 10, "with no measure of its own, from when it was heard of");
    }

    // The agent's own timing beats the timestamps, which the event log's batching can
    // put in the same moment.
    #[test]
    fn a_call_takes_the_time_the_agent_measured() {
        let mut b = Board::default();
        b.tool_started("t1", bash("ls"), false, 100);
        b.tool_ended("t1", Status::Ok, Some(12), 100);
        assert_eq!(calls(&b)[0].duration(500), 12);
        assert_eq!(format_duration(calls(&b)[0].duration(500)), "12ms");
        b.tool_started("t2", bash("ls"), false, 200);
        assert_eq!(calls(&b)[1].duration(450), 250, "a running call counts up from its start");
    }

    #[test]
    fn an_end_before_its_start_is_kept_for_it() {
        let mut b = Board::default();
        b.tool_ended("t1", Status::Failed, Some(7), 5);
        b.tool_started("t1", bash("cargo"), false, 6);
        let c = calls(&b)[0];
        assert_eq!((c.status, c.ended_ms, c.took_ms), (Status::Failed, Some(6), Some(7)));
    }

    #[test]
    fn a_turn_is_marked_from_its_prompt_to_its_end() {
        let mut b = Board::default();
        b.bind("s1", 1);
        b.prompt(100);
        b.subagent_started("a1");
        b.turn_ended(1_300);
        b.report(2_000);
        b.subagent_stopped("a1");
        b.turn_ended(2_500);
        assert_eq!(
            marks(&b),
            vec![
                Mark::Conversation,
                Mark::Prompt,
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
        b.tool_started("t1", bash("ls"), false, 2);
        b.bind("s1", 3);
        assert_eq!((marks(&b).len(), b.calls), (1, 1), "the same conversation again (a compaction) is no new one");
        b.bind("s2", 4);
        assert_eq!(marks(&b), vec![Mark::Conversation, Mark::Conversation]);
        assert_eq!((calls(&b).len(), b.calls), (1, 0));
    }

    #[test]
    fn an_interrupt_stops_what_runs() {
        let mut b = Board::default();
        b.tool_started("t1", bash("sleep"), false, 100);
        b.subagent_started("a1");
        b.interrupted(200);
        assert_eq!(calls(&b)[0].status, Status::Stopped);
        assert!(b.subagents.is_empty());
        assert_eq!(marks(&b), vec![Mark::Interrupted]);
    }

    #[test]
    fn running_calls_outlast_finished_lines_when_the_log_is_full() {
        let mut b = Board::default();
        b.tool_started("long", bash("sleep"), false, 0);
        for i in 0..KEEP + 10 {
            b.tool_started(&format!("t{i}"), bash("ls"), false, 1);
            b.tool_ended(&format!("t{i}"), Status::Ok, None, 2);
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
}
