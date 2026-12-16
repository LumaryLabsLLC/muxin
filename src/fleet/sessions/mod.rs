//! Agent sessions: terminals on fleet machines running an AI agent (Claude Code,
//! Codex, OpenCode, Pi, ...) or a plain shell.
//!
//! Sessions live in Muxin's own agent on each machine (`muxen-agent`,
//! the `agent/` crate), which Muxin installs when it connects. The agent
//! keeps them running when the window closes or the network drops, and anyone
//! can attach: the app's terminal, the CLI, or the user's own terminal. The
//! agent is the source of truth; the engine keeps the last discovery per
//! machine and refreshes it after changes and on a timer.

pub mod actions;
pub(crate) mod agent;
pub mod git;
pub mod handoff;
pub mod here;
pub mod list;
pub mod question;
pub mod rules;

use std::sync::Arc;
use std::time::Duration;

use chrono::{DateTime, TimeZone, Utc};
use serde::Serialize;
use serde_json::{Value, json};

use super::Engine;
use crate::config::MachineSpec;
use crate::ops::remote::{ps_quote, sh_quote, shell_for};
use crate::probe::{self, Shell};

/// Output this recent counts as "working" (agents animate while they think).
const BUSY_WINDOW_SECS: i64 = 6;
/// How often machines with live sessions are re-read.
pub const REFRESH_EVERY: Duration = Duration::from_secs(8);
/// Installed agent CLIs are looked up again after this long (it starts an
/// interactive shell on the machine, so not on every refresh).
const AGENTS_EVERY: chrono::Duration = chrono::Duration::minutes(10);

/// An agent CLI Muxin knows how to start.
pub struct AgentKind {
    pub id: &'static str,
    pub name: &'static str,
    /// The command to run; empty for a plain shell.
    pub command: &'static str,
    /// Accepts an initial prompt on its command line.
    pub prompt_arg: bool,
    /// The flag before that prompt (`-i` for `agy`, `copilot`, `qwen`); none when it's positional.
    pub prompt_flag: Option<&'static str>,
}

pub const AGENTS: &[AgentKind] = &[
    AgentKind { id: "claude", name: "Claude Code", command: "claude", prompt_arg: true, prompt_flag: None },
    AgentKind { id: "codex", name: "Codex", command: "codex", prompt_arg: true, prompt_flag: None },
    AgentKind { id: "opencode", name: "OpenCode", command: "opencode", prompt_arg: false, prompt_flag: None },
    AgentKind { id: "gemini", name: "Gemini CLI", command: "gemini", prompt_arg: false, prompt_flag: None },
    AgentKind { id: "agy", name: "Antigravity", command: "agy", prompt_arg: true, prompt_flag: Some("-i") },
    AgentKind { id: "amp", name: "Amp", command: "amp", prompt_arg: false, prompt_flag: None },
    AgentKind { id: "pi", name: "Pi", command: "pi", prompt_arg: true, prompt_flag: None },
    AgentKind { id: "copilot", name: "Copilot CLI", command: "copilot", prompt_arg: true, prompt_flag: Some("-i") },
    // Its command is `agent` now; `cursor-agent` stays, and says which agent it is.
    AgentKind { id: "cursor", name: "Cursor Agent", command: "cursor-agent", prompt_arg: true, prompt_flag: None },
    AgentKind { id: "qwen", name: "Qwen Code", command: "qwen", prompt_arg: true, prompt_flag: Some("-i") },
    AgentKind { id: "droid", name: "Droid", command: "droid", prompt_arg: true, prompt_flag: None },
    // Kimi Code: its prompt flag doesn't open its screen, so the prompt is typed in.
    AgentKind { id: "kimi", name: "Kimi Code", command: "kimi", prompt_arg: false, prompt_flag: None },
    // Freehand (Microsoft): `-p` is headless, so its first prompt is typed in once it's up.
    AgentKind { id: "freehand", name: "Freehand", command: "freehand", prompt_arg: false, prompt_flag: None },
    AgentKind { id: "shell", name: "Shell", command: "", prompt_arg: false, prompt_flag: None },
];

pub fn agent(id: &str) -> Option<&'static AgentKind> {
    AGENTS.iter().find(|a| a.id.eq_ignore_ascii_case(id))
}

/// An agent's command line with its first prompt, when its CLI takes one as
/// an argument; else the plain command and the prompt to type in once it's up.
pub fn launch_line(kind: &AgentKind, prompt: Option<&str>, windows: bool) -> (String, Option<String>) {
    let prompt = prompt.map(str::trim).filter(|p| !p.is_empty());
    match (kind.command, prompt) {
        ("", p) => (String::new(), p.map(str::to_string)),
        (c, Some(p)) if kind.prompt_arg => {
            let quoted = if windows { ps_quote(p) } else { sh_quote(p) };
            (kind.prompt_flag.map_or_else(|| format!("{c} {quoted}"), |f| format!("{c} {f} {quoted}")), None)
        }
        (c, p) => (c.to_string(), p.map(str::to_string)),
    }
}

/// One session, as listed in the snapshot.
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionInfo {
    /// `<machine-id>/<name>`.
    pub id: String,
    pub machine_id: String,
    /// The session's name on the machine, e.g. "claude-3f9a".
    pub name: String,
    /// Agent id ("claude", "codex", "shell", ...); empty when unknown.
    pub agent: String,
    pub agent_name: String,
    pub title: String,
    pub cwd: String,
    /// "running" or "exited".
    pub status: String,
    pub exit_code: Option<i32>,
    /// What its agent is doing: "working", "needs_you" (a question or an
    /// approval waits), "done" (it finished its turn; the app shows it until
    /// the session is opened) or "idle". See `state_source` for how it's known.
    pub state: String,
    /// How `state` is known: "hook" or "escape" (the agent said so, see
    /// agent/src/states.rs), "screen" (a question Muxin knows is on its
    /// screen), "output" (a guess from its output: printing is working,
    /// quiet after working is done).
    pub state_source: String,
    /// The agent's own id for its conversation (Claude Code's or Codex's
    /// session id), from its hooks. For resuming it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conversation_id: Option<String>,
    /// It's working (`state` is "working"). Kept for older clients.
    pub busy: bool,
    /// Unread notice ("waiting", "bell" or "exited") until the session is
    /// opened. "waiting": it went to needs_you or done.
    pub attention: Option<String>,
    /// Terminals attached right now.
    pub clients: u32,
    pub created_at: Option<DateTime<Utc>>,
    pub last_output_at: Option<DateTime<Utc>>,
    /// Paste into your own terminal to attach. Empty when it can't be (not persistent).
    pub attach_command: String,
    /// Lives in the machine's agent, so it outlives the window. False for
    /// sessions on machines without an agent (Windows, for now), which run in
    /// the app's terminal and end with it.
    pub persistent: bool,
    /// What its work changed in its folder's git checkout (see git.rs).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub git: Option<git::GitStatus>,
    /// The box whose agent this is (see fleet::boxes).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub box_id: Option<String>,
    /// It came back after its machine or the machine's agent restarted (the
    /// agent saves each session as it goes), until it's restarted: "resumed"
    /// (its agent continues its conversation), "fresh" (its agent started
    /// again without it), "shell" (a new shell) or "exited" (it had exited,
    /// and is as it was). Agents from 0.6 do this.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restored: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub restored_at: Option<DateTime<Utc>>,
    /// What ran in front of its shell before a restart and wasn't started
    /// again by itself: the command and why. `Control::Rerun` runs it once.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub held: Option<Held>,
    /// The session that started this one (a helper): `<machine-id>/<name>`.
    /// An agent in a Muxin session started it through Muxin's MCP server or
    /// CLI. It ends with that session unless `keep`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// A helper that goes on after the session that started it ends.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub keep: bool,
    /// The desktop app it runs in rather than Muxin's terminal
    /// ("claude-desktop": Claude's desktop app), which opens it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// That app's own id for the session ("local_…").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub app_session: Option<String>,
    /// What it asks while `state` is "needs_you": "permission", "question" or
    /// "sign_in".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_kind: Option<String>,
    /// What it asks, in one clean line, while `state` is "needs_you".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_msg: Option<String>,
    /// How far along it is (0-100), while `state` is "working".
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state_progress: Option<u8>,
}

impl SessionInfo {
    /// The link that opens it in its app, for one that runs in an app.
    pub fn app_link(&self) -> Option<String> {
        let id = self.app_session.as_deref().filter(|i| i.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'))?;
        (self.app.as_deref() == Some("claude-desktop")).then(|| format!("claude://code/continue?session={id}"))
    }
}

/// What a session shows beside it, the most urgent last: a machine or a list
/// of sessions shows its most urgent one's (see `rollup`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Mark {
    Idle,
    /// It finished its turn, and nobody opened it since.
    Done,
    Working,
    /// It exited with an error, and nobody opened it since.
    Failed,
    /// A question or an approval waits (or it rang the bell).
    NeedsYou,
}

impl Mark {
    /// A few words for it: "Needs you", "Working", ...
    pub fn label(self) -> &'static str {
        match self {
            Mark::NeedsYou => "Needs you",
            Mark::Failed => "Exited",
            Mark::Working => "Working",
            Mark::Done => "Done",
            Mark::Idle => "Idle",
        }
    }
}

impl SessionInfo {
    /// What it asks, while it needs you: its own words, else by kind.
    pub fn asks_text(&self) -> Option<String> {
        if self.state != "needs_you" {
            return None;
        }
        if let Some(m) = &self.state_msg {
            return Some(m.clone());
        }
        Some(match self.state_kind.as_deref()? {
            "permission" => "Asks for permission",
            "question" => "Asks a question",
            "sign_in" => "Needs you to sign in",
            _ => return None,
        }.to_string())
    }

    /// How far along it is, while it works: "40%".
    pub fn progress_text(&self) -> Option<String> {
        let p = self.state_progress?;
        (self.state == "working").then(|| format!("{p}%"))
    }

    /// How it came back after a restart, in a few words; none when it didn't.
    pub fn restored_text(&self) -> Option<&'static str> {
        Some(match self.restored.as_deref()? {
            "resumed" => "Continued after a restart",
            "fresh" => "Started again after a restart",
            "shell" => "A new shell after a restart",
            _ => "Back after a restart",
        })
    }

    /// What to show beside it. "Done" lasts until it's opened (its unread
    /// notice), "needs you" as long as it does.
    pub fn mark(&self) -> Mark {
        if self.status == "exited" {
            return if self.attention.is_some() && self.exit_code.is_some_and(|c| c != 0) { Mark::Failed } else { Mark::Idle };
        }
        match self.state.as_str() {
            "needs_you" => Mark::NeedsYou,
            _ if self.attention.as_deref() == Some("bell") => Mark::NeedsYou,
            "working" => Mark::Working,
            "done" if self.attention.is_some() => Mark::Done,
            _ => Mark::Idle,
        }
    }
}

/// The session id under column `col` of a line of terminal text, if the word
/// there looks like one: `beelink/codex-3f9a`, or a name on its own
/// (`codex-3f9a`, `box-7k2m9q`). Whether it's a session Muxin knows is the
/// caller's to check.
pub fn session_id_at(line: &[char], col: usize) -> Option<String> {
    let part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/');
    if col >= line.len() || !part(line[col]) {
        return None;
    }
    let (mut a, mut b) = (col, col);
    while a > 0 && part(line[a - 1]) {
        a -= 1;
    }
    while b + 1 < line.len() && part(line[b + 1]) {
        b += 1;
    }
    let word: String = line[a..=b].iter().collect();
    let word = word.trim_matches(|c| matches!(c, '.' | '/' | '-' | '_'));
    looks_like_session_id(word).then(|| word.to_string())
}

/// `<machine-id>/<name>` or a name alone, a name being `<agent>-<id>`.
fn looks_like_session_id(word: &str) -> bool {
    let (machine, name) = match word.split_once('/') {
        Some((m, n)) => (Some(m), n),
        None => (None, word),
    };
    let machine_ok = machine.is_none_or(|m| !m.is_empty() && m.len() <= 64 && m.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.')));
    let Some((kind, id)) = name.split_once('-') else { return false };
    let kind_ok = kind == "box" || AGENTS.iter().any(|a| a.id == kind);
    let id_ok = (4..=24).contains(&id.len()) && id.chars().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    machine_ok && kind_ok && id_ok
}

/// Helpers (machine, name) whose parent is on another machine and gone from
/// it, by machines read in the last two minutes without an error.
fn far_orphans(all: &[(String, MachineSessions)], now: DateTime<Utc>) -> Vec<(String, String)> {
    let fresh = |id: &str| all.iter().find(|(m, f)| m == id && f.error.is_none() && f.checked_at.is_some_and(|t| now - t < chrono::Duration::minutes(2))).map(|(_, f)| f);
    let mut out = Vec::new();
    for (machine, found) in all {
        for s in found.sessions.iter().filter(|s| !s.keep) {
            let Some((pm, pn)) = s.parent.as_deref().and_then(|p| p.split_once('/')) else { continue };
            if pm == machine {
                continue;
            }
            if fresh(pm).is_some_and(|f| !f.sessions.iter().any(|x| x.name == pn)) {
                out.push((machine.clone(), s.name.clone()));
            }
        }
    }
    out
}

/// Sessions in the order a list shows them: each one followed by its helpers
/// (the ones it started, see `SessionInfo::parent`), theirs under them, with
/// how deep each is. A helper whose parent isn't among them is at the top.
pub fn tree<'a>(sessions: &[&'a SessionInfo]) -> Vec<(usize, &'a SessionInfo)> {
    let ids: std::collections::HashSet<&str> = sessions.iter().map(|s| s.id.as_str()).collect();
    let mut out = Vec::with_capacity(sessions.len());
    let mut placed = std::collections::HashSet::new();
    fn place<'a>(s: &'a SessionInfo, depth: usize, all: &[&'a SessionInfo], placed: &mut std::collections::HashSet<String>, out: &mut Vec<(usize, &'a SessionInfo)>) {
        if !placed.insert(s.id.clone()) {
            return;
        }
        out.push((depth, s));
        for h in all.iter().filter(|h| h.parent.as_deref() == Some(s.id.as_str())) {
            place(h, depth + 1, all, placed, out);
        }
    }
    for s in sessions.iter().filter(|s| s.parent.as_deref().is_none_or(|p| !ids.contains(p) || p == s.id)) {
        place(s, 0, sessions, &mut placed, &mut out);
    }
    // Helpers of each other only (it can't happen, but): at the top.
    for s in sessions {
        place(s, 0, sessions, &mut placed, &mut out);
    }
    out
}

/// Which rows of a `tree` a folded list shows: the first `keep` sessions with
/// their helpers, and any other one that needs you, failed or is `also` (its
/// helpers too).
pub fn folded(tree: &[(usize, &SessionInfo)], keep: usize, also: impl Fn(&SessionInfo) -> bool) -> Vec<bool> {
    let mut shown = vec![false; tree.len()];
    let mut start = 0;
    let mut tops = 0;
    while start < tree.len() {
        let end = tree[start + 1..].iter().position(|(d, _)| *d == 0).map_or(tree.len(), |p| start + 1 + p);
        let urgent = tree[start..end].iter().any(|(_, s)| s.mark() >= Mark::Failed || also(s));
        if tops < keep || urgent {
            shown[start..end].fill(true);
        }
        tops += 1;
        start = end;
    }
    shown
}

/// The most urgent mark among sessions: needs you, then an error, working, done.
pub fn rollup<'a>(sessions: impl IntoIterator<Item = &'a SessionInfo>) -> Mark {
    sessions.into_iter().map(SessionInfo::mark).max().unwrap_or(Mark::Idle)
}

/// What the last discovery found on one machine.
#[derive(Debug, Clone, Default)]
pub struct MachineSessions {
    #[cfg_attr(not(feature = "gui"), allow(dead_code))]
    pub checked_at: Option<DateTime<Utc>>,
    /// The agent's version, once it's set up there.
    pub agent_version: Option<String>,
    /// Ids of the agent CLIs found on PATH.
    pub agents: Vec<String>,
    pub agents_checked_at: Option<DateTime<Utc>>,
    /// The GitHub CLI there, looked up with the agent CLIs.
    pub gh: Option<crate::fleet::model::GhCli>,
    pub sessions: Vec<SessionInfo>,
    /// Its boxes (see fleet::boxes).
    pub boxes: Vec<crate::fleet::boxes::BoxInfo>,
    /// Recent bells and exits the agent saw, oldest first.
    pub events: Vec<RawEvent>,
    pub error: Option<String>,
    /// Muxin's hooks there, per agent CLI ("on", "off", "none" or what went
    /// wrong), as the agent last applied them; and whether that was for on.
    pub hooks: Option<Value>,
    pub hooks_sent: Option<bool>,
}

/// A bell or an exit, as the agent reports it.
#[derive(Debug, Clone, PartialEq)]
pub struct RawEvent {
    pub at: i64,
    /// "bell" or "exited".
    pub kind: String,
    /// The session's name.
    pub session: String,
    /// Exit status for "exited".
    pub detail: String,
}

/// Something a session wants you to know: it rang the bell, went quiet after
/// working (finished, or waiting for an answer), or its agent exited.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionNotice {
    pub id: u64,
    pub session_id: String,
    pub machine_id: String,
    /// "waiting", "bell" or "exited".
    pub kind: String,
    pub title: String,
    pub message: String,
    pub at: DateTime<Utc>,
}

/// What `start_session` needs.
#[derive(Debug, Clone, Default)]
pub struct StartSession {
    pub machine_id: String,
    pub agent: String,
    /// Folder on the machine; "~" or empty for home.
    pub cwd: String,
    pub title: Option<String>,
    /// Initial prompt for the agent.
    pub prompt: Option<String>,
    pub cols: u16,
    pub rows: u16,
    /// Run straight over ssh in the app's terminal instead of in the agent
    /// (machines without one, Windows for now). Ends when the window closes.
    pub direct: bool,
    /// A command to run instead of the agent's own (direct sessions only).
    pub command: Option<String>,
    /// Text typed into the terminal once it's up, without pressing Enter: a
    /// command for the user to look at and run themselves.
    pub typed: Option<String>,
    /// The session it's started from (a helper): its name when it's on the
    /// same machine, else `<machine-id>/<name>`. The machine refuses it when
    /// the user turned helpers off (Settings › Agents).
    pub parent: Option<String>,
    /// A helper that goes on after its parent ends.
    pub keep: bool,
}

/// A session without the agent: what to run when its terminal opens.
#[derive(Debug, Clone)]
pub struct DirectSession {
    pub info: SessionInfo,
    run: String,
    windows: bool,
}

/// A command held after a restart, and why it wasn't started again by itself.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Held {
    pub command: String,
    pub why: String,
}

pub enum Control<'a> {
    Stop,
    Restart,
    /// Runs the held command once, at the shell's prompt.
    Rerun,
    Send { text: &'a str, enter: bool },
    /// Typed for an agent or a script (`session_send`): it waits while a
    /// person is typing in the session (see agent/src/daemon.rs, `send`).
    SendUnlessTyping { text: &'a str, enter: bool },
    Read { lines: u32 },
}

/// How to attach a terminal: a program and its arguments, run in a local PTY.
#[derive(Debug, Clone)]
pub struct AttachCommand {
    pub program: String,
    pub args: Vec<String>,
}

impl Engine {
    /// Sets up the machine's agent if needed, then re-reads its sessions (and,
    /// now and then, which agent CLIs are installed).
    pub async fn refresh_sessions(self: &Arc<Self>, machine_id: &str) -> Result<MachineSessions, String> {
        self.discover_sessions(machine_id, false).await
    }

    /// `refresh_sessions`, looking up the installed CLIs (and the GitHub CLI's
    /// login) now rather than when they're due: a sign-in there changes them.
    pub async fn refresh_tools(self: &Arc<Self>, machine_id: &str) -> Result<MachineSessions, String> {
        self.discover_sessions(machine_id, true).await
    }

    async fn discover_sessions(self: &Arc<Self>, machine_id: &str, tools: bool) -> Result<MachineSessions, String> {
        if let Some(world) = self.demo_world() {
            let found = self.sessions_of(machine_id).unwrap_or_else(|| world.sessions(machine_id));
            self.maybe_look_at_git(machine_id, Some(&found), &found);
            return Ok(found);
        }
        let (spec, probe) = self.machine(machine_id).ok_or_else(|| format!("No machine called {machine_id}."))?;
        if !spec.is_checkable() {
            return Err(format!("{} has no host to connect to.", spec.name));
        }
        spec.refuse_if_disconnected()?;
        let previous = self.sessions_of(&spec.id);
        // Hooks go in (or out) with the look at the installed tools: also
        // when the setting changed since this machine last had them applied.
        let choices = self.settings().agents;
        let hooks_due = previous.as_ref().is_none_or(|p| p.hooks_sent != Some(choices.hooks));
        let detect = tools || hooks_due || previous.as_ref().and_then(|p| p.agents_checked_at).is_none_or(|t| Utc::now() - t > AGENTS_EVERY);
        let agents: Vec<&str> = if detect { AGENTS.iter().map(|a| a.command).filter(|c| !c.is_empty()).collect() } else { Vec::new() };
        // The choices go with when they were made: the machine keeps the newest (agent/src/settings.rs).
        let request = json!({ "op": "discover", "agents": agents, "settings": choices.for_machines() });
        let result = match agent::ensure(&spec, probe.as_ref()).await {
            Ok(()) => agent::ctl(&spec, &request).await,
            Err(e) => Err(e),
        };
        let found = match result {
            Ok(reply) => {
                let mut found = parse_discovery(&spec, &reply);
                // Agents before 0.1.1 keep sessions whose shell exited (or whose
                // agent quit cleanly); close those like the current one does.
                let done: Vec<String> = found.sessions.iter().filter(|s| closes_on_exit(s)).map(|s| s.name.clone()).collect();
                for name in &done {
                    let _ = agent::ctl(&spec, &json!({ "op": "stop", "name": name })).await;
                }
                found.sessions.retain(|s| !done.contains(&s.name));
                if found.agents_checked_at.is_none() {
                    // Not looked up this time: keep what we knew.
                    if let Some(p) = &previous {
                        found.agents = p.agents.clone();
                        found.agents_checked_at = p.agents_checked_at;
                        found.gh = p.gh.clone();
                        found.hooks = p.hooks.clone();
                        found.hooks_sent = p.hooks_sent;
                    }
                } else {
                    // What the machine went by (agents before 0.6 ignore it all).
                    found.hooks_sent = Some(reply["settings"]["hooks"]["on"].as_bool().unwrap_or(choices.hooks));
                }
                // A newer choice made in another Muxin: this one takes it.
                if reply["settings"].is_object() {
                    self.adopt_agent_settings(&reply["settings"]);
                }
                self.guess_states(&spec, previous.as_ref(), &mut found).await;
                found
            }
            Err(e) => MachineSessions {
                checked_at: Some(Utc::now()),
                error: Some(e),
                // Keep what we knew; the machine may just be briefly unreachable.
                ..previous.clone().unwrap_or_default()
            },
        };
        self.set_sessions(&spec.id, found.clone());
        if found.error.is_none() {
            self.maybe_look_at_git(&spec.id, previous.as_ref(), &found);
            self.end_far_helpers();
        }
        // Working now: look again once it should have gone quiet, rather than
        // only trusting the agent to say so.
        if found.sessions.iter().any(|s| s.busy) {
            self.settle_sessions(&spec.id);
        }
        Ok(found)
    }

    /// The states of sessions whose agent doesn't say (no hooks, an older
    /// agent): one that went quiet after working is done, or needs you when a
    /// question Muxin knows is on its screen (question.rs). It stays so until
    /// it works again.
    async fn guess_states(&self, spec: &MachineSpec, previous: Option<&MachineSessions>, found: &mut MachineSessions) {
        for s in found.sessions.iter_mut().filter(|s| s.state_source == "output" && s.status == "running" && s.state == "idle") {
            let Some(b) = previous.and_then(|p| p.sessions.iter().find(|b| b.name == s.name)) else { continue };
            if s.agent.is_empty() || s.agent == "shell" {
                continue;
            }
            let guessed = matches!(b.state.as_str(), "needs_you" | "done") && matches!(b.state_source.as_str(), "output" | "screen");
            let printed = b.last_output_at != s.last_output_at;
            // Quiet as it was: as it was.
            if guessed && !printed {
                (s.state, s.state_source) = (b.state.clone(), b.state_source.clone());
                continue;
            }
            // Working, then quiet (or it printed since the last guess): its screen says which.
            if b.state == "working" || guessed {
                let read = agent::ctl(spec, &json!({ "op": "read", "name": s.name, "lines": 60 })).await;
                let screen = read.ok().and_then(|r| r["text"].as_str().map(str::to_string)).unwrap_or_default();
                let asks = !screen.is_empty() && question::read(&screen).options.len() >= 2;
                (s.state, s.state_source) = if asks { ("needs_you".into(), "screen".into()) } else { ("done".into(), "output".into()) };
            }
        }
    }

    /// Ends helpers on another machine than the session that started them,
    /// once that session is gone: their own machine can't tell (it ends the
    /// ones whose parent is beside them itself). Only by what was read from
    /// the parent's machine just now, so a machine that's away ends nothing.
    fn end_far_helpers(self: &Arc<Self>) {
        let all = self.all_sessions();
        for (machine, name) in far_orphans(&all, Utc::now()) {
            let me = self.clone();
            let id = format!("{machine}/{name}");
            tokio::spawn(async move {
                let _ = me.control_session(&id, Control::Stop).await;
            });
        }
    }

    /// One more look at a machine's sessions a moment after a busy one should
    /// have gone quiet (one pending look per machine).
    fn settle_sessions(self: &Arc<Self>, machine_id: &str) {
        static PENDING: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::OnceLock::new();
        let pending = PENDING.get_or_init(Default::default);
        if !pending.lock().unwrap().insert(machine_id.to_string()) {
            return;
        }
        let (me, id) = (self.clone(), machine_id.to_string());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(BUSY_WINDOW_SECS as u64 + 1)).await;
            pending.lock().unwrap().remove(&id);
            let _ = me.refresh_sessions(&id).await;
        });
    }

    /// Starts an agent (or shell) in a new session and returns it.
    pub async fn start_session(self: &Arc<Self>, req: StartSession) -> Result<SessionInfo, String> {
        let kind = agent(&req.agent).ok_or_else(|| {
            format!("Unknown agent \"{}\". Use one of: {}.", req.agent, AGENTS.iter().map(|a| a.id).collect::<Vec<_>>().join(", "))
        })?;
        let (spec, probe) = self.machine(&req.machine_id).ok_or_else(|| format!("No machine called {}.", req.machine_id))?;
        let name = format!("{}-{}", kind.id, super::workspaces::random_id(4));
        let cwd = if req.cwd.trim().is_empty() { "~".to_string() } else { req.cwd.trim().to_string() };
        let title = req.title.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| default_title(kind, &cwd));
        // "Shell · home", "Shell · home 2", ... so sessions on a machine are told apart
        // (knowing which it has: the CLI starts without having asked).
        if self.sessions_of(&spec.id).is_none_or(|f| f.checked_at.is_none()) && self.demo_world().is_none() {
            let _ = self.refresh_sessions(&spec.id).await;
        }
        let taken: Vec<String> = self.sessions_of(&spec.id).map(|f| f.sessions.into_iter().map(|s| s.title).collect()).unwrap_or_default();
        let title = unique_title(&title, &taken);

        let windows = matches!(shell_for(&spec, probe.as_ref()), Shell::Powershell);
        if req.direct {
            return Ok(self.start_direct(&spec, kind, name, cwd, title, &req, windows));
        }
        if let Some(world) = self.demo_world() {
            let info = world.start_session(&spec, kind, &name, &cwd, &title);
            let mut found = self.sessions_of(&spec.id).unwrap_or_else(|| world.sessions(&spec.id));
            found.sessions.insert(0, info.clone());
            self.set_sessions(&spec.id, found);
            return Ok(info);
        }
        agent::ensure(&spec, probe.as_ref()).await?;

        // The agent's command line; the prompt rides along when the CLI takes one.
        let prompt = req.prompt.as_deref().map(str::trim).filter(|p| !p.is_empty());
        let run_line = match &req.command {
            Some(c) => c.clone(),
            None => launch_line(kind, prompt, windows).0,
        };
        let mut request = json!({
            "op": "start",
            "name": name,
            "agent": kind.id,
            "title": title,
            "cwd": cwd,
            "run": run_line,
            // What it runs when it comes back after a restart without its conversation: never the task again.
            "fresh": if req.command.is_some() { "" } else { kind.command },
            "cols": req.cols.clamp(40, 500),
            "rows": req.rows.clamp(10, 200),
        });
        // A helper: the machine notes its parent, and refuses it when helpers are
        // off (the newest choice: this app's, sent along, or the one it kept).
        if let Some(parent) = req.parent.as_deref().filter(|p| !p.is_empty()) {
            request["parent"] = json!(parent);
            request["keep"] = json!(req.keep);
            request["settings"] = self.settings().agents.for_machines();
        }
        agent::ctl(&spec, &request).await?;

        // A CLI without a prompt argument gets the prompt typed in once it's up.
        if let (Some(p), false) = (prompt, kind.prompt_arg || kind.command.is_empty()) {
            let me = self.clone();
            let id = format!("{}/{name}", spec.id);
            let p = p.to_string();
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_secs(3)).await;
                let _ = me.control_session(&id, Control::Send { text: &p, enter: true }).await;
            });
        }

        // Typed in for the user to run (Enter is theirs to press).
        if let Some(t) = req.typed.clone().filter(|t| !t.trim().is_empty()) {
            let me = self.clone();
            let id = format!("{}/{name}", spec.id);
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                let _ = me.control_session(&id, Control::Send { text: &t, enter: false }).await;
            });
        }

        // A missing CLI or a broken login shell fails within moments.
        tokio::time::sleep(Duration::from_millis(700)).await;
        let found = self.refresh_sessions(&spec.id).await?;
        let session = found.sessions.into_iter().find(|s| s.name == name);
        match session {
            Some(s) if s.status == "running" => Ok(s),
            exited => {
                let id = format!("{}/{name}", spec.id);
                let output = self.control_session(&id, Control::Read { lines: 20 }).await.unwrap_or_default();
                let _ = self.control_session(&id, Control::Stop).await;
                let code = exited.and_then(|s| s.exit_code);
                let why = match code {
                    Some(127) => format!("{} isn't installed on {} (or isn't on its PATH).", kind.name, spec.name),
                    Some(c) => format!("{} exited right away with code {c} on {}.", kind.name, spec.name),
                    None => format!("{} exited right away on {}.", kind.name, spec.name),
                };
                let last = output.lines().rev().map(str::trim).find(|l| !l.is_empty() && !l.starts_with("[exited with code")).unwrap_or("");
                Err(if last.is_empty() { why } else { format!("{why} It said: {last}") })
            }
        }
    }

    /// Stops, restarts, types into or reads a session. `Read` returns the screen
    /// and scrollback text; the others return an empty string.
    /// What a waiting session is asking, read off its screen: a choice, or
    /// the end of what it said (see question.rs).
    pub async fn session_question(self: &Arc<Self>, id: &str) -> Result<question::Question, String> {
        let screen = self.control_session(id, Control::Read { lines: 60 }).await?;
        Ok(question::read(&screen))
    }

    /// Picks one of a waiting session's choices (`key`, as the question gave
    /// it; `selected`, the one its cursor was on; `confirm`, the menu wants
    /// Enter after a number), and marks it read.
    pub async fn answer_session(self: &Arc<Self>, id: &str, key: &str, selected: Option<&str>, confirm: bool) -> Result<(), String> {
        let (keys, enter) = question::keys_for(key, selected, confirm);
        self.control_session(id, Control::Send { text: &keys, enter }).await?;
        self.ack_session(id);
        Ok(())
    }

    pub async fn control_session(self: &Arc<Self>, id: &str, action: Control<'_>) -> Result<String, String> {
        if self.direct_session(id).is_some() {
            return match action {
                Control::Stop => {
                    self.remove_direct(id);
                    Ok(String::new())
                }
                Control::Restart => {
                    self.set_direct_status(id, "running");
                    Ok(String::new())
                }
                _ => Err(format!("{id} runs only in the Muxin window, so it can't be read or typed into from here.")),
            };
        }
        let (machine_id, name) = split_id(id)?;
        let (spec, probe) = self.machine(machine_id).ok_or_else(|| format!("No machine called {machine_id}."))?;
        if let Some(world) = self.demo_world() {
            let text = world.control_session(&spec.id, name, &action);
            if matches!(action, Control::Stop) {
                if let Some(mut found) = self.sessions_of(&spec.id) {
                    found.sessions.retain(|s| s.name != name);
                    self.set_sessions(&spec.id, found);
                }
            }
            return text;
        }
        agent::ensure(&spec, probe.as_ref()).await?;
        let request = match &action {
            Control::Stop => json!({ "op": "stop", "name": name }),
            Control::Restart => json!({ "op": "restart", "name": name }),
            Control::Rerun => json!({ "op": "rerun", "name": name }),
            Control::Send { text, enter } => json!({ "op": "send", "name": name, "text": text, "enter": enter }),
            Control::SendUnlessTyping { text, enter } => json!({ "op": "send", "name": name, "text": text, "enter": enter, "unless_typing": true }),
            Control::Read { lines } => json!({ "op": "read", "name": name, "lines": lines.clamp(&1, &50_000) }),
        };
        let reply = agent::ctl(&spec, &request).await?;
        if !matches!(action, Control::Read { .. }) {
            let me = self.clone();
            let machine = spec.id.clone();
            tokio::spawn(async move {
                // Give the agent a moment to react before re-reading.
                tokio::time::sleep(Duration::from_millis(400)).await;
                let _ = me.refresh_sessions(&machine).await;
            });
        }
        Ok(reply["text"].as_str().unwrap_or("").to_string())
    }

    /// Gives a session a new title (kept by the agent on its machine, so every
    /// Muxin sees it). An empty title goes back to the one it started with.
    pub async fn rename_session(self: &Arc<Self>, id: &str, title: &str) -> Result<SessionInfo, String> {
        let title = clean_title(title)?;
        if let Some(d) = self.direct_session(id) {
            let title = if title.is_empty() { agent(&d.info.agent).map(|k| default_title(k, &d.info.cwd)).unwrap_or_else(|| d.info.name.clone()) } else { title };
            return self.set_direct_title(id, &title).ok_or_else(|| format!("No session {id}."));
        }
        let (machine_id, name) = split_id(id)?;
        let (spec, probe) = self.machine(machine_id).ok_or_else(|| format!("No machine called {machine_id}."))?;
        if self.demo_world().is_some() {
            let mut found = self.sessions_of(&spec.id).ok_or_else(|| format!("No session {id}."))?;
            let s = found.sessions.iter_mut().find(|s| s.name == name).ok_or_else(|| format!("No session {id}."))?;
            s.title = if title.is_empty() { agent(&s.agent).map(|k| default_title(k, &s.cwd)).unwrap_or_else(|| s.name.clone()) } else { title };
            let renamed = s.clone();
            self.set_sessions(&spec.id, found);
            return Ok(renamed);
        }
        agent::ensure(&spec, probe.as_ref()).await?;
        agent::ctl(&spec, &json!({ "op": "rename", "name": name, "title": title })).await?;
        let found = self.refresh_sessions(&spec.id).await?;
        found.sessions.into_iter().find(|s| s.name == name).ok_or_else(|| format!("{id} ended."))
    }

    /// The command that attaches a terminal to a session from this computer.
    pub fn attach_command(&self, id: &str) -> Result<AttachCommand, String> {
        let (machine_id, name) = split_id(id)?;
        let (spec, _) = self.machine(machine_id).ok_or_else(|| format!("No machine called {machine_id}."))?;
        if let Some(d) = self.direct_session(id) {
            return Ok(direct_command(&spec, &d));
        }
        if spec.is_local() {
            let home = std::env::var("HOME").unwrap_or_default();
            let program = agent::REMOTE_PATH.replacen('~', &home, 1);
            return Ok(AttachCommand { program, args: vec!["attach".into(), name.into(), "--app".into()] });
        }
        // Same connection options as checks, but with a terminal.
        let mut args: Vec<String> = probe::ssh_args(&spec).into_iter().map(|a| if a == "-T" { "-tt".into() } else { a }).collect();
        args.push("--".into());
        args.push(if agent::is_windows(&spec) { agent::command(&spec, &format!("attach {name} --app")) } else { format!("{} attach {} --app", agent::REMOTE_PATH, sh_quote(name)) });
        Ok(AttachCommand { program: "ssh".into(), args })
    }

    fn start_direct(&self, spec: &MachineSpec, kind: &AgentKind, name: String, cwd: String, title: String, req: &StartSession, windows: bool) -> SessionInfo {
        let prompt = req.prompt.as_deref().map(str::trim).filter(|p| !p.is_empty());
        let run = match &req.command {
            Some(c) => c.clone(),
            None => launch_line(kind, prompt, windows).0,
        };
        let info = SessionInfo {
            id: format!("{}/{name}", spec.id),
            machine_id: spec.id.clone(),
            agent: kind.id.to_string(),
            agent_name: kind.name.to_string(),
            title,
            cwd,
            status: "running".into(),
            exit_code: None,
            state: "idle".into(),
            state_source: "output".into(),
            conversation_id: None,
            busy: false,
            attention: None,
            clients: 1,
            created_at: Some(Utc::now()),
            last_output_at: None,
            attach_command: String::new(),
            persistent: false,
            git: None,
            box_id: None,
            restored: None,
            restored_at: None,
            held: None,
            parent: None,
            keep: false,
            app: None,
            app_session: None,
            state_kind: None,
            state_msg: None,
            state_progress: None,
            name,
        };
        self.add_direct(DirectSession { info: info.clone(), run, windows });
        info
    }

    /// Machines whose sessions should be re-read on the timer.
    /// (And with a box that isn't paused: it pauses on its machine, with no
    /// session left to say so.)
    pub(crate) fn machines_with_sessions(&self) -> Vec<String> {
        self.all_sessions().into_iter().filter(|(_, m)| !m.sessions.is_empty() || m.boxes.iter().any(|b| b.state != "paused")).map(|(id, _)| id).collect()
    }
}

/// Notices from a new discovery: events logged since `since`, and sessions
/// that came to need you or finished. `before` is the previous discovery.
pub(crate) fn new_notices(before: &MachineSessions, after: &MachineSessions, since: i64, machine: &str) -> Vec<(String, String, String, String)> {
    let mut out = Vec::new();
    let find = |name: &str| after.sessions.iter().chain(before.sessions.iter()).find(|s| s.name == name);
    for e in after.events.iter().filter(|e| e.at > since) {
        let Some(s) = find(&e.session) else { continue };
        let who = if s.agent_name.is_empty() { "The session".to_string() } else { s.agent_name.clone() };
        let (title, kind) = match e.kind.as_str() {
            "bell" => (format!("{who} needs you"), "bell"),
            "exited" => match e.detail.as_str() {
                "" | "0" => (format!("{who} exited"), "exited"),
                code => (format!("{who} exited with code {code}"), "exited"),
            },
            _ => continue,
        };
        out.push((s.id.clone(), kind.to_string(), title, format!("{} · {machine}", s.title)));
    }
    // It came to need you, or finished its turn (a shell only when it says so).
    for s in after.sessions.iter().filter(|s| s.status == "running") {
        let Some(b) = before.sessions.iter().find(|b| b.name == s.name) else { continue };
        let said = matches!(s.state_source.as_str(), "hook" | "escape");
        let who = if s.agent_name.is_empty() || (s.agent == "shell" && said) { "The session".to_string() } else { s.agent_name.clone() };
        if s.state == b.state || (s.agent == "shell" && !said) {
            continue;
        }
        let title = match s.state.as_str() {
            "needs_you" => format!("{who} needs you"),
            "done" => format!("{who} is done"),
            _ => continue,
        };
        out.push((s.id.clone(), "waiting".into(), title, format!("{} · {machine}", s.title)));
    }
    out
}

/// What a direct session's terminal runs: the agent in the user's login shell,
/// in its folder, over ssh (or locally).
fn direct_command(spec: &MachineSpec, d: &DirectSession) -> AttachCommand {
    let cwd = d.info.cwd.trim();
    if d.windows {
        let dir = match cwd {
            "" | "~" => "$HOME".to_string(),
            c => ps_quote(c),
        };
        let script = if d.run.is_empty() {
            format!("powershell -NoLogo -NoExit -Command \"Set-Location {dir}\"")
        } else {
            format!("powershell -NoLogo -Command \"Set-Location {dir}; {}\"", d.run.replace('"', "\\\""))
        };
        // This computer: PowerShell itself.
        if spec.is_local() {
            let mut args = vec!["-NoLogo".to_string()];
            if d.run.is_empty() {
                args.extend(["-NoExit".into(), "-Command".into(), format!("Set-Location {dir}")]);
            } else {
                args.extend(["-Command".into(), format!("Set-Location {dir}; {}", d.run)]);
            }
            return AttachCommand { program: "powershell".into(), args };
        }
        let mut args: Vec<String> = probe::ssh_args(spec).into_iter().map(|a| if a == "-T" { "-tt".into() } else { a }).collect();
        args.push("--".into());
        args.push(script);
        return AttachCommand { program: "ssh".into(), args };
    }
    let cd = match cwd {
        "" | "~" => "cd \"$HOME\"".to_string(),
        c if c.starts_with("~/") => format!("cd \"$HOME\"/{}", sh_quote(&c[2..])),
        c => format!("cd {}", sh_quote(c)),
    };
    let shell = "\"${SHELL:-/bin/sh}\"";
    let run = if d.run.is_empty() { format!("exec {shell} -l") } else { format!("exec {shell} -l -i -c {}", sh_quote(&d.run)) };
    let script = format!("{cd} || {{ echo \"No folder {cwd} on this machine.\"; exit 1; }}; {run}");
    if spec.is_local() {
        return AttachCommand { program: "/bin/sh".into(), args: vec!["-c".into(), script] };
    }
    let mut args: Vec<String> = probe::ssh_args(spec).into_iter().map(|a| if a == "-T" { "-tt".into() } else { a }).collect();
    args.push("--".into());
    args.push(format!("sh -c {}", sh_quote(&script)));
    AttachCommand { program: "ssh".into(), args }
}

/// An exited session that should just go away: a shell, or an agent that quit cleanly.
fn closes_on_exit(s: &SessionInfo) -> bool {
    s.status == "exited" && (s.agent == "shell" || s.exit_code == Some(0))
}

#[cfg(test)]
#[test]
fn titles_name_the_folder() {
    let shell = agent("shell").unwrap();
    for (cwd, title) in [("~", "Shell · home"), ("/home/adib", "Shell · home"), ("/Users/adib/", "Shell · home"), ("/root", "Shell · home"), ("~/code/api", "Shell · api"), ("/home/adib/openrunner", "Shell · openrunner")] {
        assert_eq!(default_title(shell, cwd), title, "{cwd}");
    }
}

/// `title`, or `title 2`, `title 3`, ... when a session already has it.
fn unique_title(title: &str, taken: &[String]) -> String {
    if !taken.iter().any(|t| t == title) {
        return title.to_string();
    }
    (2..).map(|n| format!("{title} {n}")).find(|t| !taken.contains(t)).unwrap_or_else(|| title.to_string())
}

/// A title as the user typed it, on one line. Empty is allowed (it means "the
/// one it started with").
fn clean_title(title: &str) -> Result<String, String> {
    let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
    if title.chars().count() > 80 || title.chars().any(char::is_control) {
        return Err("That title is too long or has odd characters.".into());
    }
    Ok(title)
}

/// A short default title: the agent and the folder it works in.
fn default_title(kind: &AgentKind, cwd: &str) -> String {
    let path = cwd.trim_end_matches('/');
    // The home folder, however it's written: "~", /home/adib, /Users/adib, /root.
    let parts: Vec<&str> = path.split('/').collect();
    let home = path.is_empty() || path == "~" || path == "/root" || matches!(parts[..], ["", "home" | "Users", user] if !user.is_empty());
    let folder = if home { "home" } else { path.rsplit('/').next().filter(|f| !f.is_empty()).unwrap_or("home") };
    format!("{} · {folder}", kind.name)
}

fn split_id(id: &str) -> Result<(&str, &str), String> {
    id.split_once('/')
        .filter(|(m, n)| !m.is_empty() && !n.is_empty())
        .ok_or_else(|| format!("\"{id}\" isn't a session id; they look like <machine-id>/<name>, e.g. beelink/claude-3f9a."))
}

/// The paste-into-your-terminal attach command (detach with Ctrl-] then d).
fn user_attach_command(spec: &MachineSpec, name: &str) -> String {
    let attach = if agent::is_windows(spec) { agent::command(spec, &format!("attach {name}")) } else { format!("{} attach {name}", agent::REMOTE_PATH) };
    if spec.is_local() {
        return attach;
    }
    let mut ssh = String::from("ssh -t");
    if let Some(port) = spec.port {
        ssh.push_str(&format!(" -p {port}"));
    }
    let host = spec.host.trim();
    match spec.user.as_deref().filter(|u| !u.is_empty()) {
        Some(user) if !host.contains('@') => ssh.push_str(&format!(" {user}@{host}")),
        _ => ssh.push_str(&format!(" {host}")),
    }
    format!("{ssh} {attach}")
}

/// The agent's `discover` reply as what the engine keeps.
pub(crate) fn parse_discovery(spec: &MachineSpec, reply: &Value) -> MachineSessions {
    let now = reply["now"].as_i64().unwrap_or_else(|| Utc::now().timestamp());
    let ts = |v: &Value| v.as_i64().filter(|t| *t > 0).and_then(|t| Utc.timestamp_opt(t, 0).single());
    let mut found = MachineSessions {
        checked_at: Some(Utc::now()),
        agent_version: reply["version"].as_str().map(str::to_string),
        agents: reply["agents"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str()).filter_map(|c| AGENTS.iter().find(|k| k.command == c)).map(|k| k.id.to_string()).collect())
            .unwrap_or_default(),
        agents_checked_at: reply["agents_checked"].as_bool().unwrap_or(false).then(Utc::now),
        gh: reply["gh"].is_object().then(|| crate::fleet::model::GhCli {
            installed: reply["gh"]["installed"].as_bool().unwrap_or(false),
            logged_in: reply["gh"]["logged_in"].as_bool().unwrap_or(false),
            account: reply["gh"]["account"].as_str().map(str::to_string),
            path: reply["gh"]["path"].as_str().map(str::to_string),
        }),
        boxes: crate::fleet::boxes::parse(&spec.id, reply),
        hooks: reply.get("hooks").filter(|h| h.is_object()).cloned(),
        ..Default::default()
    };
    for s in reply["sessions"].as_array().into_iter().flatten() {
        let name = s["name"].as_str().unwrap_or("").to_string();
        if name.is_empty() {
            continue;
        }
        let kind = s["agent"].as_str().and_then(agent).or_else(|| name.split('-').next().and_then(agent));
        let running = s["status"].as_str() == Some("running");
        let last_output = s["last_output"].as_i64();
        // The same rule as the agent's (its "sessions" event comes when this turns false).
        let printing = running && last_output.is_some_and(|a| now - a < BUSY_WINDOW_SECS);
        // What its agent says (agents from 0.6, with hooks), else what its output says.
        let reported = s["state"].as_str().filter(|st| running && ["working", "needs_you", "done", "idle"].contains(st));
        let (state, state_source) = match reported {
            Some(st) => (st.to_string(), s["state_source"].as_str().filter(|x| !x.is_empty()).unwrap_or("hook").to_string()),
            None => (if printing { "working" } else { "idle" }.to_string(), "output".to_string()),
        };
        let clean = |k: &str| s[k].as_str().map(str::trim).filter(|x| !x.is_empty()).map(str::to_string);
        let needs_you = state == "needs_you";
        let state_progress = if state == "working" { s["state_progress"].as_u64().map(|p| p.min(100) as u8) } else { None };
        found.sessions.push(SessionInfo {
            id: format!("{}/{name}", spec.id),
            machine_id: spec.id.clone(),
            agent: kind.map(|k| k.id.to_string()).unwrap_or_default(),
            agent_name: kind.map(|k| k.name.to_string()).unwrap_or_default(),
            title: s["title"].as_str().filter(|t| !t.is_empty()).map(str::to_string).unwrap_or_else(|| name.clone()),
            cwd: s["cwd"].as_str().unwrap_or("").to_string(),
            status: if running { "running".into() } else { "exited".into() },
            exit_code: s["exit_code"].as_i64().map(|c| c as i32),
            busy: state == "working",
            state,
            state_source,
            conversation_id: s["conversation"].as_str().filter(|c| !c.is_empty()).map(str::to_string),
            attention: None,
            clients: s["clients"].as_u64().unwrap_or(0) as u32,
            created_at: ts(&s["created"]),
            last_output_at: last_output.and_then(|t| Utc.timestamp_opt(t, 0).single()),
            // One in a desktop app has no terminal to attach to.
            attach_command: if s["app"].is_string() { String::new() } else { user_attach_command(spec, &name) },
            persistent: true,
            git: None,
            box_id: crate::fleet::boxes::box_of_session(&name, &found.boxes).map(|b| b.id.clone()),
            restored: s["restored"].as_str().filter(|r| !r.is_empty()).map(str::to_string),
            restored_at: ts(&s["restored_at"]),
            held: s["held"]["command"].as_str().filter(|c| !c.is_empty()).map(|command| Held {
                command: command.to_string(),
                why: s["held"]["why"].as_str().unwrap_or("").to_string(),
            }),
            // A parent here is a name; one on another machine is already `<machine-id>/<name>`.
            parent: s["parent"].as_str().filter(|p| !p.is_empty()).map(|p| if p.contains('/') { p.to_string() } else { format!("{}/{p}", spec.id) }),
            keep: s["keep"].as_bool().unwrap_or(false),
            app: s["app"].as_str().filter(|a| !a.is_empty()).map(str::to_string),
            app_session: s["app_session"].as_str().filter(|a| !a.is_empty()).map(str::to_string),
            state_kind: if needs_you { clean("state_kind") } else { None },
            state_msg: if needs_you { clean("state_msg") } else { None },
            state_progress,
            name,
        });
    }
    for e in reply["events"].as_array().into_iter().flatten() {
        if let (Some(at), Some(kind), Some(session)) = (e["at"].as_i64(), e["kind"].as_str(), e["session"].as_str()) {
            found.events.push(RawEvent { at, kind: kind.into(), session: session.into(), detail: e["detail"].as_str().unwrap_or("").into() });
        }
    }
    // Newest first.
    found.sessions.sort_by_key(|s| std::cmp::Reverse(s.created_at));
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_folded_list_keeps_the_first_few_and_whatever_needs_you() {
        let s = |name: &str, parent: Option<&str>, state: &str| SessionInfo { id: format!("m/{name}"), machine_id: "m".into(), name: name.into(), parent: parent.map(|p| format!("m/{p}")), state: state.into(), status: "running".into(), ..Default::default() };
        let all = [s("a", None, "idle"), s("a1", Some("a"), "idle"), s("b", None, "working"), s("c", None, "idle"), s("d", None, "needs_you"), s("e", None, "idle")];
        let refs: Vec<&SessionInfo> = all.iter().collect();
        let t = tree(&refs);
        let names = |shown: Vec<bool>| t.iter().zip(shown).filter(|(_, v)| *v).map(|((_, x), _)| x.name.as_str()).collect::<Vec<_>>();
        // Two sessions with their helpers, then d because it waits for you.
        assert_eq!(names(folded(&t, 2, |_| false)), ["a", "a1", "b", "d"]);
        assert_eq!(names(folded(&t, 10, |_| false)).len(), all.len());
        // The one open stays, with the session above it.
        assert_eq!(names(folded(&t, 1, |x| x.name == "a1")), ["a", "a1", "d"]);
        assert_eq!(names(folded(&t, 1, |x| x.name == "e")), ["a", "a1", "d", "e"]);
    }

    #[test]
    fn helpers_on_another_machine_end_once_their_parent_is_gone_there() {
        let now = Utc::now();
        let s = |machine: &str, name: &str, parent: Option<&str>, keep: bool| SessionInfo { id: format!("{machine}/{name}"), machine_id: machine.into(), name: name.into(), parent: parent.map(str::to_string), keep, ..Default::default() };
        let read = |sessions: Vec<SessionInfo>, ago: i64, error: bool| MachineSessions { sessions, checked_at: Some(now - chrono::Duration::seconds(ago)), error: error.then(|| "unreachable".to_string()), ..Default::default() };
        let beelink = read(vec![s("beelink", "codex-1", Some("mac/claude-a"), false), s("beelink", "codex-2", Some("mac/claude-a"), true), s("beelink", "codex-3", Some("beelink/claude-b"), false)], 1, false);
        // The Mac has claude-a still: nothing ends.
        let all = vec![("beelink".to_string(), beelink.clone()), ("mac".to_string(), read(vec![s("mac", "claude-a", None, false)], 1, false))];
        assert!(far_orphans(&all, now).is_empty());
        // Gone from the Mac: its helper there ends (not the kept one, nor one whose parent is beside it).
        let all = vec![("beelink".to_string(), beelink.clone()), ("mac".to_string(), read(vec![], 1, false))];
        assert_eq!(far_orphans(&all, now), [("beelink".to_string(), "codex-1".to_string())]);
        // The Mac didn't answer, or was read long ago: nothing ends.
        let all = vec![("beelink".to_string(), beelink.clone()), ("mac".to_string(), read(vec![], 1, true))];
        assert!(far_orphans(&all, now).is_empty());
        let all = vec![("beelink".to_string(), beelink), ("mac".to_string(), read(vec![], 600, false))];
        assert!(far_orphans(&all, now).is_empty());
    }

    #[test]
    fn session_ids_in_terminal_text_are_found_under_the_pointer() {
        let line: Vec<char> = "Started beelink/codex-3f9a (Codex). Wait: box-7k2m9q, see ~/a/b and claude-x.".chars().collect();
        let at = |word: &str| line.iter().collect::<String>().find(word).unwrap() + 2;
        assert_eq!(session_id_at(&line, at("beelink/codex")).as_deref(), Some("beelink/codex-3f9a"));
        assert_eq!(session_id_at(&line, at("codex-3f9a")).as_deref(), Some("beelink/codex-3f9a"));
        assert_eq!(session_id_at(&line, at("box-7k2m9q")).as_deref(), Some("box-7k2m9q"));
        // Not ids: words, paths, a name too short to be one.
        for w in ["Started", "(Codex)", "~/a/b", "claude-x"] {
            assert_eq!(session_id_at(&line, at(w)), None, "{w}");
        }
        assert_eq!(session_id_at(&line, 1000), None);
        assert_eq!(session_id_at(&"mac-studio/shell-ab12.".chars().collect::<Vec<_>>(), 0).as_deref(), Some("mac-studio/shell-ab12"));
    }

    #[test]
    fn helpers_list_under_the_session_that_started_them() {
        let s = |id: &str, parent: Option<&str>| SessionInfo { id: id.into(), parent: parent.map(str::to_string), ..Default::default() };
        let all = [s("m/a", None), s("m/b", Some("m/a")), s("m/c", None), s("m/d", Some("m/b")), s("m/e", Some("m/a")), s("m/f", Some("other/x"))];
        let refs: Vec<&SessionInfo> = all.iter().collect();
        let order: Vec<(usize, &str)> = tree(&refs).into_iter().map(|(d, s)| (d, s.id.as_str())).collect();
        assert_eq!(order, [(0, "m/a"), (1, "m/b"), (2, "m/d"), (1, "m/e"), (0, "m/c"), (0, "m/f")]);
        // Two that say they started each other still show, once each.
        let odd = [s("m/x", Some("m/y")), s("m/y", Some("m/x"))];
        let refs: Vec<&SessionInfo> = odd.iter().collect();
        assert_eq!(tree(&refs).len(), 2);
    }

    fn spec(host: &str) -> MachineSpec {
        let mut s: MachineSpec = toml::from_str(&format!("name = \"Beelink\"\nhost = \"{host}\"")).unwrap();
        s.id = "beelink".into();
        s
    }

    fn reply(now: i64, claude_output: i64, events: Value) -> Value {
        json!({
            "ok": true, "version": "0.1.0", "agents": ["claude", "codex"], "agents_checked": true, "now": now,
            "sessions": [
                { "name": "claude-ab12", "agent": "claude", "title": "Claude Code · app", "cwd": "/home/adib/app",
                  "created": 900, "status": "running", "exit_code": null, "last_output": claude_output, "clients": 1 },
                { "name": "shell-cd34", "agent": "shell", "title": "", "cwd": "/home/adib",
                  "created": 950, "status": "exited", "exit_code": 2, "last_output": 960, "clients": 0 }
            ],
            "events": events,
        })
    }

    #[test]
    fn parses_discovery() {
        let found = parse_discovery(&spec("beelink"), &reply(1000, 997, json!([])));
        assert_eq!(found.agent_version.as_deref(), Some("0.1.0"));
        assert_eq!(found.agents, vec!["claude", "codex"]);
        assert!(found.agents_checked_at.is_some());
        assert_eq!(found.sessions.len(), 2);
        let shell = &found.sessions[0];
        assert_eq!(shell.id, "beelink/shell-cd34");
        assert_eq!((shell.status.as_str(), shell.exit_code), ("exited", Some(2)));
        assert_eq!(shell.title, "shell-cd34");
        let claude = &found.sessions[1];
        assert_eq!(claude.agent_name, "Claude Code");
        assert!(claude.busy && claude.persistent);
        assert_eq!(claude.clients, 1);
        assert_eq!(claude.attach_command, "ssh -t beelink ~/.muxen/bin/muxen-agent attach claude-ab12");
    }

    #[test]
    fn a_session_in_claudes_desktop_app_opens_there() {
        let mut r = reply(1000, 998, json!([]));
        r["sessions"] = json!([{ "name": "desktop-claude-4da6", "agent": "claude", "app": "claude-desktop", "app_session": "local_4da6", "title": "Fix the login", "cwd": "/Users/me/api", "status": "running", "state": "needs_you", "state_source": "hook", "created": 900, "last_output": 990 }]);
        let found = parse_discovery(&spec("beelink"), &r);
        let s = &found.sessions[0];
        assert_eq!((s.id.as_str(), s.agent.as_str(), s.title.as_str(), s.state.as_str()), ("beelink/desktop-claude-4da6", "claude", "Fix the login", "needs_you"));
        assert_eq!(s.app.as_deref(), Some("claude-desktop"));
        assert_eq!(s.app_link().as_deref(), Some("claude://code/continue?session=local_4da6"));
        assert!(s.attach_command.is_empty(), "no terminal to attach to");
        // Muxin's own sessions have no app.
        let own = parse_discovery(&spec("beelink"), &reply(1000, 998, json!([])));
        assert!(own.sessions.iter().all(|s| s.app.is_none() && s.app_link().is_none()));
    }

    #[test]
    fn notices_from_events_and_quiet_agents() {
        let before = parse_discovery(&spec("beelink"), &reply(1000, 998, json!([{ "at": 950, "kind": "bell", "session": "claude-ab12", "detail": "" }])));
        let after = parse_discovery(
            &spec("beelink"),
            &reply(1100, 1000, json!([
                { "at": 950, "kind": "bell", "session": "claude-ab12", "detail": "" },
                { "at": 1050, "kind": "exited", "session": "shell-cd34", "detail": "2" }
            ])),
        );
        // Working, then quiet: the guess (guess_states) says it's done.
        assert_eq!((before.sessions[1].state.as_str(), after.sessions[1].state.as_str()), ("working", "idle"));
        let mut after = after;
        after.sessions[1].state = "done".into();
        let notices = new_notices(&before, &after, 950, "Beelink");
        let kinds: Vec<(&str, &str)> = notices.iter().map(|(id, kind, _, _)| (id.as_str(), kind.as_str())).collect();
        // The old bell doesn't repeat; the exit is new; Claude finished.
        assert_eq!(kinds, vec![("beelink/shell-cd34", "exited"), ("beelink/claude-ab12", "waiting")]);
        assert_eq!(notices[0].2, "Shell exited with code 2");
        assert_eq!(notices[1].2, "Claude Code is done");
        assert_eq!(notices[1].3, "Claude Code · app · Beelink");
        // Once: still done is no news.
        assert!(new_notices(&after, &after, 1050, "Beelink").is_empty());
    }

    #[test]
    fn a_session_back_after_a_restart_says_so() {
        let mut r = reply(1000, 900, json!([]));
        r["sessions"][0]["restored"] = json!("resumed");
        r["sessions"][0]["restored_at"] = json!(990);
        let found = parse_discovery(&spec("beelink"), &r);
        let claude = found.sessions.iter().find(|s| s.name == "claude-ab12").unwrap();
        assert_eq!((claude.restored.as_deref(), claude.restored_at.map(|t| t.timestamp())), (Some("resumed"), Some(990)));
        assert_eq!(claude.restored_text(), Some("Continued after a restart"));
        let json = serde_json::to_value(claude).unwrap();
        assert_eq!((json["restored"].as_str(), json["restoredAt"].is_string()), (Some("resumed"), true));
        // One that didn't come back says nothing (an older agent's either).
        let shell = found.sessions.iter().find(|s| s.name == "shell-cd34").unwrap();
        assert!(shell.restored.is_none() && shell.restored_text().is_none());
        assert!(serde_json::to_value(shell).unwrap().get("restored").is_none());
    }

    #[test]
    fn a_command_held_after_a_restart_is_read_with_its_why() {
        let mut r = reply(1000, 900, json!([]));
        r["sessions"][1]["held"] = json!({ "command": "make deploy", "why": "it isn't one of the programs that are started again by themselves" });
        r["sessions"][0]["held"] = json!({ "command": "", "why": "x" });
        let found = parse_discovery(&spec("beelink"), &r);
        let shell = found.sessions.iter().find(|s| s.name == "shell-cd34").unwrap();
        let held = shell.held.as_ref().unwrap();
        assert_eq!((held.command.as_str(), held.why.starts_with("it isn't")), ("make deploy", true));
        // An empty command or an older agent's null: nothing held.
        let claude = found.sessions.iter().find(|s| s.name == "claude-ab12").unwrap();
        assert!(claude.held.is_none() && serde_json::to_value(claude).unwrap().get("held").is_none());
    }

    #[test]
    fn what_an_agent_asks_is_read_while_it_asks() {
        let with = |state: &str, f: &dyn Fn(&mut Value)| {
            let mut r = reply(1000, 900, json!([]));
            r["sessions"][0]["state"] = json!(state);
            f(&mut r["sessions"][0]);
            parse_discovery(&spec("beelink"), &r).sessions.remove(1)
        };
        let both = with("needs_you", &|s| {
            s["state_kind"] = json!("permission");
            s["state_msg"] = json!("Wants to use Bash");
        });
        assert_eq!((both.state_kind.as_deref(), both.asks_text().as_deref()), (Some("permission"), Some("Wants to use Bash")));
        let kind = with("needs_you", &|s| s["state_kind"] = json!("question"));
        assert_eq!(kind.asks_text().as_deref(), Some("Asks a question"));
        let empty = with("needs_you", &|s| s["state_msg"] = json!(""));
        assert!(empty.state_msg.is_none() && empty.asks_text().is_none());
        // Progress counts while it works, up to 100; a question doesn't.
        let working = with("working", &|s| {
            s["state_progress"] = json!(140);
            s["state_kind"] = json!("question");
            s["state_msg"] = json!("Which one?");
        });
        assert_eq!((working.state_progress, working.progress_text().as_deref()), (Some(100), Some("100%")));
        assert!(working.state_kind.is_none() && working.state_msg.is_none() && working.asks_text().is_none());
        let idle = with("idle", &|s| {
            s["state_progress"] = json!(10);
            s["state_kind"] = json!("question");
        });
        assert!(idle.state_kind.is_none() && idle.state_progress.is_none() && idle.asks_text().is_none() && idle.progress_text().is_none());
        let json = serde_json::to_value(&idle).unwrap();
        assert!(json.get("stateMsg").is_none() && json.get("stateKind").is_none() && json.get("stateProgress").is_none());
        assert_eq!(serde_json::to_value(&both).unwrap()["stateMsg"], "Wants to use Bash");
    }

    #[test]
    fn what_agents_report_is_their_state() {
        let mut r = reply(1000, 900, json!([]));
        r["sessions"][0]["state"] = json!("needs_you");
        r["sessions"][0]["state_source"] = json!("hook");
        r["sessions"][0]["conversation"] = json!("5f0c-conv");
        let found = parse_discovery(&spec("beelink"), &r);
        let claude = &found.sessions[1];
        assert_eq!((claude.state.as_str(), claude.state_source.as_str(), claude.busy), ("needs_you", "hook", false));
        assert_eq!(claude.conversation_id.as_deref(), Some("5f0c-conv"));
        // Without a report (an older agent, no hooks): the output says.
        let busy = parse_discovery(&spec("beelink"), &reply(1000, 999, json!([])));
        assert_eq!((busy.sessions[1].state.as_str(), busy.sessions[1].state_source.as_str(), busy.sessions[1].busy), ("working", "output", true));
        // A state on an exited session means nothing.
        let mut gone = reply(1000, 900, json!([]));
        gone["sessions"][1]["state"] = json!("working");
        assert_eq!(parse_discovery(&spec("beelink"), &gone).sessions[0].state, "idle");
        // Needing you is news; so is a hook-reporting shell finishing (a program in it said).
        let before = parse_discovery(&spec("beelink"), &reply(1000, 999, json!([])));
        let notices = new_notices(&before, &found, 1000, "Beelink");
        assert_eq!(notices.iter().map(|n| n.2.as_str()).collect::<Vec<_>>(), vec!["Claude Code needs you"]);
    }

    #[test]
    fn marks_and_their_rollup() {
        let s = |state: &str, attention: Option<&str>| SessionInfo { status: "running".into(), state: state.into(), attention: attention.map(str::to_string), ..Default::default() };
        assert_eq!(s("working", None).mark(), Mark::Working);
        assert_eq!(s("needs_you", None).mark(), Mark::NeedsYou, "needs you as long as it does, opened or not");
        assert_eq!(s("idle", Some("bell")).mark(), Mark::NeedsYou);
        assert_eq!(s("done", Some("waiting")).mark(), Mark::Done);
        assert_eq!(s("done", None).mark(), Mark::Idle, "done until it's opened");
        let failed = SessionInfo { status: "exited".into(), exit_code: Some(1), attention: Some("exited".into()), ..Default::default() };
        assert_eq!(failed.mark(), Mark::Failed);
        let all = [s("done", Some("waiting")), s("working", None), s("idle", None)];
        assert_eq!(rollup(&all), Mark::Working);
        assert_eq!(rollup(&[s("done", Some("waiting")), failed.clone(), s("needs_you", None)]), Mark::NeedsYou);
        assert_eq!(rollup(&[failed, s("working", None)]), Mark::Failed);
        assert_eq!(rollup(&[]), Mark::Idle);
    }

    #[test]
    fn titles_and_ids() {
        assert_eq!(default_title(agent("claude").unwrap(), "~/code/api/"), "Claude Code · api");
        assert_eq!(default_title(agent("agy").unwrap(), "~/code/api/"), "Antigravity · api");
        // On the user's own machines an agent asks before it acts: only a box's container turns that off.
        assert_eq!(launch_line(agent("agy").unwrap(), None, false).0, "agy");
        assert_eq!(launch_line(agent("agy").unwrap(), Some("fix tests"), false).0, "agy -i 'fix tests'");
        assert_eq!(launch_line(agent("claude").unwrap(), Some("fix tests"), false).0, "claude 'fix tests'");
        assert_eq!(launch_line(agent("copilot").unwrap(), Some("fix tests"), false).0, "copilot -i 'fix tests'");
        assert_eq!(launch_line(agent("cursor").unwrap(), Some("fix tests"), false).0, "cursor-agent 'fix tests'");
        assert_eq!(launch_line(agent("qwen").unwrap(), Some("fix tests"), false).0, "qwen -i 'fix tests'");
        assert_eq!(launch_line(agent("droid").unwrap(), Some("fix tests"), false).0, "droid 'fix tests'");
        assert_eq!(launch_line(agent("kimi").unwrap(), Some("fix tests"), false), ("kimi".to_string(), Some("fix tests".to_string())));
        assert_eq!(launch_line(agent("freehand").unwrap(), Some("fix tests"), false), ("freehand".to_string(), Some("fix tests".to_string())));
        assert_eq!(default_title(agent("cursor").unwrap(), "~/code/api"), "Cursor Agent · api");
        // Every agent's session ids are found in terminal text (`cursor-3f9a`).
        for a in AGENTS {
            assert!(looks_like_session_id(&format!("beelink/{}-3f9a", a.id)), "{}", a.id);
            assert!(!a.id.contains('-'), "{}: a session name is <agent>-<id>", a.id);
        }
        assert_eq!(default_title(agent("shell").unwrap(), "~"), "Shell · home");
        assert!(split_id("beelink/claude-1").is_ok());
        assert!(split_id("claude-1").is_err());
        assert_eq!(user_attach_command(&spec("local"), "x"), "~/.muxen/bin/muxen-agent attach x");
        let taken = vec!["Shell · home".to_string(), "Shell · home 2".to_string()];
        assert_eq!(unique_title("Shell · home", &taken), "Shell · home 3");
        assert_eq!(unique_title("Shell · tmp", &taken), "Shell · tmp");
        assert_eq!(clean_title("  API\n server ").unwrap(), "API server");
        assert_eq!(clean_title("   ").unwrap(), "");
        assert!(clean_title(&"x".repeat(81)).is_err());
    }
}
