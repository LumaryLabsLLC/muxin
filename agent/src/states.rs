//! What each session's agent says it's doing, rather than a guess from its
//! output: `working`, `needs_you` (a question or an approval waits), `done`
//! (it finished its turn) or `idle`.
//!
//! Two ways in:
//! - Hooks in Claude Code's and Codex's settings (see hooks.rs) run
//!   `muxen-agent report <agent>` with the hook's JSON on stdin. It finds its
//!   session by `MUXEN_SESSION`, which the session server sets in every
//!   session it starts.
//! - Any program can print `ESC ] 7501 ; state=<state> BEL` (herdr's code),
//!   which the session server reads from the output (see `Escapes`). With
//!   `state=`, it may add `kind=`, `msg=` (base64) and `progress=`.
//!
//! Besides the state, a report may say what the agent asks (`kind`: why it
//! needs the person, `msg`: one line for them) and how far along it is
//! (`progress`, 0-100). Each report replaces the last wholly.
//!
//! Either way the state lands in `~/.muxen/state/<session>.json`. A file, not
//! the session server's memory, so it works with a session server of any
//! version (it goes on running the build it started with) and with `listen`
//! and `link`, which read it too. The agent's own id for the conversation is
//! kept there as well, for resuming it later.

use std::io::Read;
use std::path::PathBuf;

use serde_json::{Map, Value, json};

use crate::{home_dir, now};

/// A reported "working" holds while the agent prints (Claude Code and Codex
/// animate while they work). Quiet this long, it stopped without saying so
/// (Claude Code says nothing when Esc interrupts it): back to guessing.
pub const WORKING_QUIET: i64 = 45;
/// What's printed this soon after someone typed is an echo, not the agent
/// reacting to an answer.
const ECHO: i64 = 2;

pub const STATES: [&str; 4] = ["working", "needs_you", "done", "idle"];
/// The longest line an agent may say to the person.
const MSG_MAX: usize = 200;

/// A line for the person: no control characters, whitespace collapsed,
/// trimmed, and cut (with "…") at `MSG_MAX` characters. `None` when empty.
fn clean_msg(text: &str) -> Option<String> {
    let flat: String = text.chars().map(|c| if c.is_whitespace() { ' ' } else { c }).filter(|c| !c.is_control()).collect();
    let line = flat.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.is_empty() {
        return None;
    }
    if line.chars().count() <= MSG_MAX {
        return Some(line);
    }
    Some(line.chars().take(MSG_MAX - 1).collect::<String>() + "…")
}

fn dir() -> PathBuf {
    home_dir().join("state")
}

/// A session's name as a file name (the server refuses names with slashes).
fn file(name: &str) -> Option<PathBuf> {
    let ok = !name.is_empty() && name.len() <= 200 && !name.starts_with('.') && !name.contains(['/', '\\', '\0']);
    ok.then(|| dir().join(format!("{name}.json")))
}

pub fn read(name: &str) -> Option<Value> {
    let text = std::fs::read_to_string(file(name)?).ok()?;
    serde_json::from_str::<Value>(&text).ok().filter(Value::is_object)
}

/// Writes a session's report as it is (the session server, on a restart).
pub fn replace(name: &str, report: &Value) -> std::io::Result<()> {
    write(name, report)
}

fn write(name: &str, report: &Value) -> std::io::Result<()> {
    let path = file(name).ok_or_else(|| std::io::Error::other("not a session name"))?;
    std::fs::create_dir_all(dir())?;
    let tmp = path.with_extension(format!("json.{}", std::process::id()));
    std::fs::write(&tmp, report.to_string())?;
    std::fs::rename(&tmp, &path)
}

/// Forgets a session's state: it ended, or starts over.
pub fn remove(name: &str) {
    if let Some(path) = file(name) {
        let _ = std::fs::remove_file(path);
    }
}

/// Every session's report, by session name.
pub fn all() -> Map<String, Value> {
    let mut out = Map::new();
    let Ok(entries) = std::fs::read_dir(dir()) else { return out };
    for e in entries.flatten() {
        let file_name = e.file_name().to_string_lossy().to_string();
        let Some(name) = file_name.strip_suffix(".json") else { continue };
        if let Some(v) = std::fs::read_to_string(e.path()).ok().and_then(|t| serde_json::from_str::<Value>(&t).ok()).filter(Value::is_object) {
            out.insert(name.to_string(), v);
        }
    }
    out
}

/// Forgets one session's state (an app's session that's over: apps.rs).
pub fn forget(name: &str) {
    remove(name);
}

/// Forgets the states of sessions that are gone (`names`: the ones there are).
/// Sessions in desktop apps aren't the session server's: apps.rs has their rule.
pub fn prune(names: &[&str]) {
    for name in all().keys().filter(|n| !n.starts_with(crate::apps::PREFIX)) {
        if !names.contains(&name.as_str()) {
            remove(name);
        }
    }
}

/// The state a report still stands for, given what the session did since:
/// `working` while it prints, `needs_you` until someone answers and it
/// reacts, `done` and `idle` until the next report. `None`: it stopped
/// holding (or there's none), so the app goes by the output.
pub fn holds(report: &Value, last_output: i64, last_input: i64, now: i64) -> Option<&str> {
    let state = report["state"].as_str().filter(|s| STATES.contains(s))?;
    let at = report["at"].as_i64().unwrap_or(0);
    match state {
        "working" if now - last_output.max(at) > WORKING_QUIET => None,
        // Answered from the terminal: typed since, and it printed after that.
        "needs_you" if last_input > at && last_output > last_input + ECHO => None,
        s => Some(s),
    }
}

/// Adds what's reported to a session list's entries (`sessions` of the
/// server's `list`): `state`, `state_at`, `state_source` and, when the report
/// has them, `state_kind`, `state_msg` and `state_progress`, while the report
/// holds, and `conversation` whenever it's known.
pub fn annotate(sessions: &mut Value, reports: &Map<String, Value>, now: i64) {
    for s in sessions.as_array_mut().into_iter().flatten() {
        let Some(r) = s["name"].as_str().and_then(|n| reports.get(n)) else { continue };
        if let Some(c) = r["conversation"].as_str().filter(|c| !c.is_empty()) {
            s["conversation"] = json!(c);
        }
        let running = s["status"].as_str() == Some("running");
        let (out, input) = (s["last_output"].as_i64().unwrap_or(0), s["last_input"].as_i64().unwrap_or(0));
        if let Some(state) = holds(r, out, input, now).filter(|_| running) {
            s["state"] = json!(state);
            s["state_at"] = r["at"].clone();
            s["state_source"] = r["source"].clone();
            for (key, field) in [("state_kind", "kind"), ("state_msg", "msg"), ("state_progress", "progress")] {
                if !r[field].is_null() {
                    s[key] = r[field].clone();
                }
            }
        }
    }
}

// MARK: Hooks

/// What a hook event means for the session: a state, `Some(None)` for "keep
/// the state" (the conversation id may still be news), `None` to ignore it.
fn meaning(input: &Value) -> Option<Option<&'static str>> {
    // A subagent's own events (Claude Code's Task tool) aren't the session's.
    // Kimi Code calls the session's own agent "main".
    let subagent = match input.get("agent_id") {
        None | Some(Value::Null) => false,
        Some(Value::String(a)) => !a.is_empty() && a != "main",
        Some(_) => true,
    };
    if subagent {
        return None;
    }
    let event = input["hook_event_name"].as_str().unwrap_or("");
    Some(match event {
        // A new conversation (or a resumed one) waits for its first message;
        // a compaction happens in the middle of work.
        "SessionStart" => match input["source"].as_str() {
            Some("compact") => None,
            _ => Some("idle"),
        },
        "UserPromptSubmit" | "PostToolUse" | "PostToolUseFailure" => Some("working"),
        // Claude Code's question tool waits for an answer.
        "PreToolUse" => Some(if input["tool_name"].as_str() == Some("AskUserQuestion") { "needs_you" } else { "working" }),
        "PermissionRequest" => Some("needs_you"),
        "Notification" => {
            let kind = input["notification_type"].as_str().unwrap_or("");
            let message = input["message"].as_str().unwrap_or("").to_lowercase();
            // Not "waiting for your input" after a minute's quiet: that's done, still.
            let asks = matches!(kind, "permission_prompt" | "elicitation_dialog" | "elicitation_url_dialog" | "agent_needs_input") || kind.starts_with("auth") || (kind.is_empty() && message.contains("permission"));
            if !asks {
                return None;
            }
            Some("needs_you")
        }
        "Stop" | "StopFailure" => Some("done"),
        // Codex: Esc stopped it, the user is right there.
        "Interrupt" | "SessionEnd" => Some("idle"),
        _ => return None,
    })
}

/// What a hook that needs the person asks: why, and a line for them.
fn asks(agent: &str, input: &Value) -> (Option<&'static str>, Option<String>) {
    let event = input["hook_event_name"].as_str().unwrap_or("");
    let kind = input["notification_type"].as_str().unwrap_or("").to_lowercase();
    let message = input["message"].as_str().and_then(clean_msg);
    let lower = message.as_deref().unwrap_or("").to_lowercase();
    let signs_in = kind.starts_with("auth") || ["sign in", "log in", "authenticate"].iter().any(|w| lower.contains(w));
    let (why, said) = match event {
        "PreToolUse" => {
            let tool = &input["tool_input"];
            let question = tool["questions"][0]["question"].as_str().or_else(|| tool["question"].as_str());
            ("question", question.and_then(clean_msg))
        }
        "Notification" if kind.contains("elicitation") || kind == "agent_needs_input" => ("question", message),
        // Claude Code's own notice names the tool, not its arguments. Other
        // agents' notices may quote them (a command, with a token in it): theirs,
        // like every other request, say only the tool's name.
        "Notification" if agent == "claude" => ("permission", message.or_else(|| permission_line(input))),
        _ => ("permission", permission_line(input)),
    };
    (Some(if signs_in { "sign_in" } else { why }), said)
}

/// What a tool wants, when its hook said nothing of it.
/// Its name only, never its arguments: a command can hold a token, and this
/// line reaches the window, the session list and the phone's alerts.
fn permission_line(input: &Value) -> Option<String> {
    clean_msg(&format!("Wants to use {}", input["tool_name"].as_str()?))
}

/// The program that ran this hook: the first of this process's ancestors
/// that isn't a shell (hooks run through one or two).
fn hook_owner() -> Option<u32> {
    let mut pid = parent_of(std::process::id())?;
    for _ in 0..8 {
        let (name, parent) = process(pid)?;
        if !matches!(name.trim_start_matches('-'), "sh" | "bash" | "zsh" | "dash" | "fish" | "ksh" | "mksh" | "ash" | "tcsh" | "csh" | "busybox") {
            return Some(pid);
        }
        pid = parent;
    }
    None
}

fn parent_of(pid: u32) -> Option<u32> {
    process(pid).map(|(_, parent)| parent)
}

/// A process's name and parent.
#[cfg(target_os = "linux")]
fn process(pid: u32) -> Option<(String, u32)> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // "pid (name) state ppid ...": the name can hold spaces and parentheses.
    let (open, close) = (stat.find('(')?, stat.rfind(')')?);
    let name = stat[open + 1..close].to_string();
    let ppid = stat[close + 1..].split_whitespace().nth(1)?.parse().ok()?;
    Some((name, ppid))
}

#[cfg(target_os = "macos")]
fn process(pid: u32) -> Option<(String, u32)> {
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of::<libc::proc_bsdinfo>() as libc::c_int;
    let got = unsafe { libc::proc_pidinfo(pid as libc::c_int, libc::PROC_PIDTBSDINFO, 0, &mut info as *mut _ as *mut libc::c_void, size) };
    if got != size {
        return None;
    }
    let name = unsafe { std::ffi::CStr::from_ptr(info.pbi_comm.as_ptr()) }.to_string_lossy().to_string();
    Some((name, info.pbi_ppid))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn process(_pid: u32) -> Option<(String, u32)> {
    None
}

#[cfg(unix)]
fn alive(pid: u32) -> bool {
    unsafe { libc::kill(pid as libc::pid_t, 0) == 0 || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM) }
}

#[cfg(not(unix))]
fn alive(_pid: u32) -> bool {
    false
}

/// Whether a report from the program `pid` speaks for the session, which
/// `before` last heard from. Another agent CLI that the session's own one
/// started (a `claude -p` in its Bash tool, say) runs the same hooks in the
/// same session: it doesn't, while the one it heard from still runs. Unless
/// it's where the session's conversation went on (`took_over`: Claude Code
/// moved it to the background, to a process of its own, and the one it heard
/// from stays as the window).
fn speaks_for(before: Option<&Value>, pid: Option<u32>, alive: impl Fn(u32) -> bool, took_over: impl FnOnce(&Value) -> bool) -> bool {
    let (Some(before), Some(pid)) = (before, pid) else { return true };
    if before["source"].as_str() != Some("hook") {
        return true;
    }
    match before["pid"].as_u64().map(|p| p as u32) {
        Some(owner) => owner == pid || !alive(owner) || took_over(before),
        None => true,
    }
}

/// Whether the conversation a hook names has a message by now. An agent saves
/// it only then: one without can't be continued after a restart.
fn has_messages(input: &Value) -> bool {
    match input["hook_event_name"].as_str() {
        Some("SessionStart") => matches!(input["source"].as_str(), Some("resume" | "compact")),
        // Signing in, say, can come before the first one.
        Some("Notification") => input["notification_type"].as_str() == Some("permission_prompt"),
        Some("SessionEnd" | "Interrupt") => false,
        _ => true,
    }
}

/// The report a hook makes of `input`, given the session's last one; `None`
/// when it changes nothing.
fn from_hook(agent: &str, input: &Value, before: Option<&Value>, pid: Option<u32>, at: i64, alive: impl Fn(u32) -> bool) -> Option<Value> {
    let state = meaning(input)?;
    if !speaks_for(before, pid, alive, |b| agent == "claude" && crate::continued::took_over(b, input)) {
        return None;
    }
    // An empty conversation doesn't replace this agent's last one (an escape code's report names no agent).
    let id = input["session_id"].as_str().filter(|c| !c.is_empty() && c.len() <= 200);
    let kept = before.filter(|b| b["agent"].as_str().is_none_or(|a| a.is_empty() || a == agent)).and_then(|b| b["conversation"].as_str());
    let conversation = id.filter(|_| has_messages(input)).or(kept);
    // Where its transcript is (Claude Code's hooks say): to follow the conversation later (continued.rs).
    // The hook's is only for the conversation the hook names.
    let same = |b: &&Value| b["conversation"].as_str() == conversation;
    let transcript = input["transcript_path"].as_str().filter(|p| !p.is_empty() && p.len() <= 4096 && id.is_some() && id == conversation).map(str::to_string).or_else(|| before.filter(same).and_then(|b| b["transcript"].as_str().map(str::to_string)));
    let state = state.map(str::to_string).or_else(|| before.and_then(|b| b["state"].as_str().map(str::to_string)));
    let mut report = json!({
        "state": state,
        "at": at,
        "source": "hook",
        "agent": agent,
        "event": input["hook_event_name"],
        "conversation": conversation,
    });
    if let Some(transcript) = transcript {
        report["transcript"] = json!(transcript);
    }
    if let Some(pid) = pid {
        report["pid"] = json!(pid);
    }
    if report["state"] == "needs_you" {
        let (kind, msg) = asks(agent, input);
        if let Some(kind) = kind {
            report["kind"] = json!(kind);
        }
        if let Some(msg) = msg {
            report["msg"] = json!(msg);
        }
    }
    if before.is_some_and(|b| b["state"] == report["state"] && b["conversation"] == report["conversation"] && b["transcript"] == report["transcript"] && b["pid"] == report["pid"] && b["msg"] == report["msg"] && b["kind"] == report["kind"]) && state_kept(input) {
        return None;
    }
    Some(report)
}

/// Events that say nothing new when the state is already that one (and so
/// needn't touch the file): every tool call is two of them.
fn state_kept(input: &Value) -> bool {
    matches!(input["hook_event_name"].as_str(), Some("PreToolUse" | "PostToolUse" | "PostToolUseFailure"))
}

/// What Claude Code is told when it starts in a Muxin session: its hook's
/// JSON output, which it adds to the conversation. Only at the start of a
/// conversation (not after a compaction), and only for agents known to read it.
fn session_context(agent: &str, input: &Value, session: &str, host: &str) -> Option<String> {
    let starts = input["hook_event_name"].as_str() == Some("SessionStart") && matches!(input["source"].as_str(), Some("startup" | "resume" | "clear"));
    if agent != "claude" || !starts {
        return None;
    }
    let (name, host) = (clean_msg(session)?, clean_msg(host).unwrap_or_else(|| "this machine".into()));
    let text = format!("This terminal is the Muxin session {name} on the machine {host}. When you use Muxin's tools, this session is {name}; helpers you start appear under it.");
    Some(json!({ "hookSpecificOutput": { "hookEventName": "SessionStart", "additionalContext": text } }).to_string())
}

fn hostname() -> String {
    let mut buf = [0u8; 256];
    #[cfg(unix)]
    if unsafe { libc::gethostname(buf.as_mut_ptr() as *mut libc::c_char, buf.len()) } == 0 {
        let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
        return String::from_utf8_lossy(&buf[..end]).to_string();
    }
    std::env::var("COMPUTERNAME").unwrap_or_default()
}

/// `muxen-agent report <agent>`, run by a hook with its JSON on stdin. Quiet,
/// and always a success: whatever happens, the agent goes on. (Claude Code
/// adds what some hooks print to the conversation, so nothing is printed,
/// except what `session_context` says at the start of its conversation.)
pub fn report(args: &[String]) -> i32 {
    let session = std::env::var("MUXIN_SESSION").ok().filter(|s| !s.is_empty()).or_else(|| std::env::var("MUXEN_SESSION").ok().filter(|s| !s.is_empty()));
    let agent = args.first().map(String::as_str).unwrap_or("").chars().filter(char::is_ascii_alphanumeric).take(20).collect::<String>();
    // Outside Muxin's sessions, only a session in Claude's desktop app (apps.rs).
    let (session, app_session) = match session {
        Some(s) => (s, None),
        None => match crate::apps::from_env(&agent) {
            Some((name, id)) => (name, Some(id)),
            None => return 0,
        },
    };
    let mut text = String::new();
    let _ = std::io::stdin().take(32 << 20).read_to_string(&mut text);
    let Ok(mut input) = serde_json::from_str::<Value>(&text) else { return 0 };
    normalize(&mut input, args.get(1).map(String::as_str));
    if app_session.is_none()
        && let Some(context) = session_context(&agent, &input, &session, &hostname())
    {
        println!("{context}");
    }
    let before = read(&session);
    if let Some(mut report) = from_hook(&agent, &input, before.as_ref(), hook_owner(), now(), alive) {
        if let Some(id) = &app_session {
            crate::apps::annotate_report(&mut report, id, &input);
        }
        let _ = write(&session, &report);
    }
    0
}

/// A hook's input in Claude Code's terms, which the others mostly use too:
/// Copilot CLI says `sessionId` in some, and names no event in its
/// PermissionRequest (its hooks name it on their command line: `event`).
fn normalize(input: &mut Value, event: Option<&str>) {
    let Some(obj) = input.as_object_mut() else { return };
    if !obj.get("hook_event_name").is_some_and(Value::is_string) {
        let named = obj.get("hookEventName").and_then(Value::as_str).map(str::to_string).or_else(|| event.map(str::to_string));
        if let Some(e) = named.filter(|e| !e.is_empty() && e.len() <= 64) {
            obj.insert("hook_event_name".into(), json!(e));
        }
    }
    if !obj.get("session_id").is_some_and(Value::is_string)
        && let Some(id) = obj.get("sessionId").and_then(Value::as_str).map(str::to_string)
    {
        obj.insert("session_id".into(), json!(id));
    }
}

// MARK: The escape code

/// The states the escape code can set, as herdr and Muxin name them.
fn escape_state(word: &str) -> Option<Option<&'static str>> {
    Some(match word.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "working" | "busy" | "running" | "thinking" => Some("working"),
        "blocked" | "needs_you" | "waiting" | "input" | "question" => Some("needs_you"),
        "done" | "finished" | "complete" | "completed" => Some("done"),
        "idle" => Some("idle"),
        // Back to guessing from the output.
        "clear" | "reset" | "none" | "auto" | "unknown" => None,
        _ => return None,
    })
}

/// What one escape code said: the state (`None`: back to guessing) and, with
/// it, why it needs the person, a line for them and how far along it is.
#[derive(Debug, Default, PartialEq)]
pub struct Said {
    pub state: Option<&'static str>,
    pub kind: Option<&'static str>,
    pub msg: Option<String>,
    pub progress: Option<u8>,
}

/// What one escape code's text (`state=blocked;kind=question;...`) says: nothing
/// unless it names a state. `msg` is base64, standard or URL-safe.
fn parse_escape(body: &str) -> Option<Said> {
    let mut state = None;
    let (mut kind, mut msg, mut progress) = (None, None, None);
    for (k, v) in body.split(';').filter_map(|kv| kv.split_once('=')) {
        match k.trim() {
            "state" => state = state.or(escape_state(v)),
            "kind" => kind = match v.trim().to_ascii_lowercase().replace('-', "_").as_str() {
                "permission" => Some("permission"),
                "question" => Some("question"),
                "auth" | "sign_in" => Some("sign_in"),
                _ => None,
            },
            "msg" => {
                use base64::Engine as _;
                let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(v.trim().trim_end_matches('=')).or_else(|_| base64::engine::general_purpose::STANDARD_NO_PAD.decode(v.trim().trim_end_matches('='))).ok();
                msg = bytes.and_then(|b| String::from_utf8(b).ok()).and_then(|t| clean_msg(&t));
            }
            "progress" => progress = v.trim().parse::<i64>().ok().map(|p| p.clamp(0, 100) as u8),
            _ => {}
        }
    }
    let state = state?;
    Some(Said {
        state,
        kind: kind.filter(|_| state == Some("needs_you")),
        msg: msg.filter(|_| state.is_some()),
        progress: progress.filter(|_| state == Some("working")),
    })
}

/// Someone typed into a session through Muxin (`send`): an agent that was
/// waiting (it needed you, or it was done and Enter sends the message) is
/// working on that now, and says so itself a moment later. Until then, the
/// old state isn't the answer to what was just asked (`session_wait`). The
/// report from before, to put back should the typing fail.
pub fn typed(name: &str, enter: bool, at: i64) -> Option<Value> {
    let before = read(name)?;
    let next = after_typing(&before, enter, at)?;
    write(name, &next).ok()?;
    Some(before)
}

fn after_typing(report: &Value, enter: bool, at: i64) -> Option<Value> {
    let waiting = match report["state"].as_str() {
        Some("needs_you") => true,
        Some("done") => enter,
        _ => false,
    };
    if !waiting {
        return None;
    }
    let mut next = report.clone();
    next["state"] = json!("working");
    next["at"] = json!(at);
    next["event"] = json!("typed");
    // What it asked was answered.
    if let Some(next) = next.as_object_mut() {
        next.remove("kind");
        next.remove("msg");
    }
    Some(next)
}

/// Records what a session's program printed (no state: forget it).
pub fn from_escape(name: &str, said: &Said) {
    let Some(state) = said.state else {
        remove(name);
        return;
    };
    let before = read(name);
    let conversation = before.as_ref().and_then(|b| b["conversation"].as_str().map(str::to_string));
    let mut report = json!({ "state": state, "at": now(), "source": "escape", "conversation": conversation });
    if let Some(transcript) = before.as_ref().and_then(|b| b["transcript"].as_str()) {
        report["transcript"] = json!(transcript);
    }
    if let Some(kind) = said.kind {
        report["kind"] = json!(kind);
    }
    if let Some(msg) = &said.msg {
        report["msg"] = json!(msg);
    }
    if let Some(progress) = said.progress {
        report["progress"] = json!(progress);
    }
    let _ = write(name, &report);
}

const ESCAPE: &[u8] = b"\x1b]7501;";
/// Longer than this, it isn't one.
const ESCAPE_MAX: usize = 1024;

/// Finds OSC 7501 in a session's output as it comes, across reads.
#[derive(Default)]
pub struct Escapes {
    carry: Vec<u8>,
}

impl Escapes {
    /// What the escape codes in this output said, in order.
    pub fn feed(&mut self, bytes: &[u8]) -> Vec<Said> {
        // The usual case: nothing carried over, no escape code in it.
        if self.carry.is_empty() && !bytes.windows(4).any(|w| w == b"\x1b]75") {
            self.carry = partial_start(bytes).to_vec();
            return Vec::new();
        }
        let mut buf = std::mem::take(&mut self.carry);
        buf.extend_from_slice(bytes);
        let mut out = Vec::new();
        let mut at = 0;
        let mut keep = None;
        while let Some(found) = buf[at..].windows(ESCAPE.len()).position(|w| w == ESCAPE) {
            let body = at + found + ESCAPE.len();
            match buf[body..].iter().position(|&b| b == 0x07 || b == 0x1b) {
                // ESC needs its backslash after it (ST), which may come next time.
                Some(n) if buf[body + n] == 0x1b && body + n + 1 >= buf.len() => {
                    keep = Some(at + found);
                    break;
                }
                Some(n) if n <= ESCAPE_MAX => {
                    if let Some(said) = parse_escape(&String::from_utf8_lossy(&buf[body..body + n])) {
                        out.push(said);
                    }
                    at = body + n + 1;
                }
                Some(n) => at = body + n,
                None => {
                    if buf.len() - body <= ESCAPE_MAX {
                        keep = Some(at + found);
                    }
                    break;
                }
            }
        }
        self.carry = match keep {
            Some(from) => buf[from..].to_vec(),
            None => partial_start(&buf[at.min(buf.len())..]).to_vec(),
        };
        out
    }
}

/// The end of `bytes` that could be the start of an escape code.
fn partial_start(bytes: &[u8]) -> &[u8] {
    for n in (1..ESCAPE.len()).rev() {
        if bytes.len() >= n && bytes[bytes.len() - n..] == ESCAPE[..n] {
            return &bytes[bytes.len() - n..];
        }
    }
    &[]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hook(event: &str) -> Value {
        json!({ "session_id": "conv-1", "hook_event_name": event })
    }

    #[test]
    fn hook_events_become_states() {
        let state = |input: Value| from_hook("claude", &input, None, Some(10), 100, |_| true).map(|r| r["state"].as_str().unwrap_or("").to_string());
        assert_eq!(state(hook("UserPromptSubmit")).as_deref(), Some("working"));
        assert_eq!(state(hook("PreToolUse")).as_deref(), Some("working"));
        assert_eq!(state(json!({ "session_id": "c", "hook_event_name": "PreToolUse", "tool_name": "AskUserQuestion" })).as_deref(), Some("needs_you"));
        assert_eq!(state(hook("PermissionRequest")).as_deref(), Some("needs_you"));
        assert_eq!(state(json!({ "hook_event_name": "Notification", "notification_type": "permission_prompt", "message": "Claude needs your permission to use Bash" })).as_deref(), Some("needs_you"));
        assert_eq!(state(json!({ "hook_event_name": "Notification", "message": "Claude needs your permission to use Bash" })).as_deref(), Some("needs_you"));
        // A minute's quiet after it finished isn't a question.
        assert_eq!(state(json!({ "hook_event_name": "Notification", "notification_type": "idle_prompt", "message": "Claude is waiting for your input" })), None);
        assert_eq!(state(hook("Stop")).as_deref(), Some("done"));
        assert_eq!(state(hook("Interrupt")).as_deref(), Some("idle"));
        assert_eq!(state(json!({ "session_id": "c", "hook_event_name": "SessionStart", "source": "startup" })).as_deref(), Some("idle"));
        // A subagent's events aren't the session's.
        assert_eq!(state(json!({ "hook_event_name": "Stop", "agent_id": "a1" })), None);
        assert_eq!(state(hook("SubagentStop")), None);
        assert_eq!(state(hook("Bogus")), None);
    }

    #[test]
    fn other_agents_hooks_read_as_claude_codes() {
        let state = |mut input: Value, event: Option<&str>| {
            normalize(&mut input, event);
            from_hook("copilot", &input, None, Some(10), 100, |_| true).map(|r| (r["state"].as_str().unwrap_or("").to_string(), r["conversation"].as_str().unwrap_or("").to_string()))
        };
        // Copilot CLI 1.0's PermissionRequest and Notification, as they came.
        let want = Some(("needs_you".to_string(), "320d".to_string()));
        assert_eq!(state(json!({ "toolName": "bash", "sessionId": "320d" }), Some("PermissionRequest")), want);
        assert_eq!(state(json!({ "hook_event_name": "Notification", "notification_type": "permission_prompt", "message": "Run command: touch x", "sessionId": "320d" }), Some("Notification")), want);
        // What an event says of itself wins over the name on the command line.
        assert_eq!(state(json!({ "hook_event_name": "Stop", "session_id": "320d" }), Some("PermissionRequest")), Some(("done".to_string(), "320d".to_string())));
        // Qwen Code's idle notice right after a tool call is no question.
        assert_eq!(state(json!({ "hook_event_name": "Notification", "notification_type": "idle_prompt", "message": "Qwen Code is waiting for your input", "session_id": "q" }), None), None);
        // Kimi Code's PermissionRequest names its own agent "main".
        assert_eq!(state(json!({ "hook_event_name": "PermissionRequest", "session_id": "session_6c29", "agent_id": "main", "tool_name": "Bash" }), None), Some(("needs_you".to_string(), "session_6c29".to_string())));
        // Kimi Code's ids.
        assert_eq!(state(json!({ "hook_event_name": "SessionStart", "source": "resume", "session_id": "session_671af367" }), None), Some(("idle".to_string(), "session_671af367".to_string())));
        let mut odd = json!("not an object");
        normalize(&mut odd, Some("Stop"));
        assert_eq!(odd, json!("not an object"));
    }

    #[test]
    fn the_conversation_is_kept_and_compaction_keeps_the_state() {
        let start = from_hook("claude", &json!({ "session_id": "conv-9", "hook_event_name": "SessionStart", "source": "startup" }), None, Some(10), 100, |_| true).unwrap();
        // No message yet: nothing to continue.
        assert_eq!((start["conversation"].as_str(), start["agent"].as_str(), start["pid"].as_u64()), (None, Some("claude"), Some(10)));
        let working = from_hook("claude", &json!({ "session_id": "conv-9", "hook_event_name": "UserPromptSubmit" }), Some(&start), Some(10), 101, |_| true).unwrap();
        assert_eq!((working["state"].as_str(), working["conversation"].as_str()), (Some("working"), Some("conv-9")));
        // An event without an id keeps the last one.
        let done = from_hook("claude", &json!({ "hook_event_name": "Stop" }), Some(&working), Some(10), 102, |_| true).unwrap();
        assert_eq!((done["state"].as_str(), done["conversation"].as_str()), (Some("done"), Some("conv-9")));
        let compact = from_hook("claude", &json!({ "session_id": "conv-9", "hook_event_name": "SessionStart", "source": "compact" }), Some(&working), Some(10), 102, |_| true);
        // Nothing new: the file isn't touched.
        assert!(compact.is_none_or(|c| c["state"] == "working"));
        // Another tool call while working changes nothing either.
        assert!(from_hook("claude", &hook("PostToolUse"), Some(&json!({ "state": "working", "conversation": "conv-1", "pid": 10, "source": "hook" })), Some(10), 103, |_| true).is_none());
    }

    #[test]
    fn an_empty_conversation_doesnt_replace_the_one_to_continue() {
        for agent in ["claude", "codex", "copilot", "qwen", "kimi"] {
            let hook = |event: &str, source: &str, id: &str, before: &Value| from_hook(agent, &json!({ "session_id": id, "hook_event_name": event, "source": source }), Some(before), Some(10), 100, |_| true).unwrap();
            let kept = |r: &Value| r["conversation"].as_str().unwrap_or("").to_string();
            let old = json!({ "state": null, "source": "hook", "agent": agent, "conversation": "old" });
            for source in ["startup", "clear"] {
                let started = hook("SessionStart", source, "new", &old);
                assert_eq!(kept(&started), "old", "{agent} {source}");
                // Quit without a message.
                assert_eq!(kept(&hook("SessionEnd", "", "new", &started)), "old", "{agent} {source}");
                // The first message.
                let asked = hook("UserPromptSubmit", "", "new", &started);
                assert_eq!(kept(&asked), "new", "{agent} {source}");
                assert_eq!(kept(&hook("SessionEnd", "", "new", &asked)), "new", "{agent} {source}");
            }
            // These have messages already.
            for source in ["resume", "compact"] {
                assert_eq!(kept(&hook("SessionStart", source, "other", &old)), "other", "{agent} {source}");
            }
            // Signing in comes before any message.
            let notice = json!({ "session_id": "new", "hook_event_name": "Notification", "notification_type": "auth_required" });
            assert_eq!(kept(&from_hook(agent, &notice, Some(&old), Some(10), 100, |_| true).unwrap()), "old", "{agent}");
        }
    }

    #[test]
    fn a_transcript_stays_with_its_conversation() {
        let hook = |event: &str, id: &str, before: &Value| from_hook("claude", &json!({ "session_id": id, "hook_event_name": event, "source": "startup", "transcript_path": format!("/p/{id}.jsonl") }), Some(before), Some(10), 100, |_| true).unwrap();
        let kept = |r: &Value| (r["conversation"].as_str().unwrap_or("").to_string(), r["transcript"].as_str().unwrap_or("").to_string());
        let pair = |id: &str, path: &str| (id.to_string(), path.to_string());
        let old = json!({ "state": null, "source": "hook", "agent": "claude", "conversation": "old", "transcript": "/p/old.jsonl" });
        // An empty conversation changes neither.
        let started = hook("SessionStart", "new", &old);
        assert_eq!(kept(&started), pair("old", "/p/old.jsonl"));
        assert_eq!(kept(&hook("SessionEnd", "new", &started)), pair("old", "/p/old.jsonl"));
        // Its first message changes both.
        assert_eq!(kept(&hook("UserPromptSubmit", "new", &started)), pair("new", "/p/new.jsonl"));
        // An older report has no transcript: not the new one's.
        let older = json!({ "state": null, "source": "hook", "agent": "claude", "conversation": "old" });
        assert_eq!(kept(&hook("SessionStart", "new", &older)), pair("old", ""));
        // Nothing to continue yet: no transcript either.
        assert_eq!(kept(&hook("SessionStart", "new", &json!({ "source": "hook", "agent": "claude" }))), pair("", ""));
    }

    #[test]
    fn another_agents_conversation_isnt_kept() {
        let start = json!({ "session_id": "new", "hook_event_name": "SessionStart", "source": "startup" });
        // A shell that ran Claude Code, and now Codex.
        let claudes = json!({ "state": "idle", "source": "hook", "agent": "claude", "conversation": "old", "pid": 10 });
        let started = from_hook("codex", &start, Some(&claudes), Some(20), 100, |_| false).unwrap();
        assert_eq!((started["agent"].as_str(), started["conversation"].as_str()), (Some("codex"), None));
        // An escape code's report names no agent.
        let escaped = json!({ "state": "done", "source": "escape", "conversation": "old" });
        assert_eq!(from_hook("codex", &start, Some(&escaped), Some(20), 100, |_| true).unwrap()["conversation"], "old");
    }

    #[test]
    fn an_agent_run_by_the_sessions_agent_doesnt_speak_for_it() {
        let owner = json!({ "state": "working", "source": "hook", "pid": 10, "conversation": "outer" });
        // `claude -p` in the outer one's Bash tool: its Stop isn't the session's.
        assert!(from_hook("claude", &hook("Stop"), Some(&owner), Some(20), 100, |_| true).is_none());
        // The outer one is gone (quit, restarted): the new one speaks.
        assert!(from_hook("claude", &hook("SessionStart"), Some(&owner), Some(20), 100, |_| false).is_some());
        assert!(from_hook("claude", &hook("Stop"), Some(&owner), Some(10), 100, |_| true).is_some());
        // An escape code doesn't own the session.
        let escaped = json!({ "state": "working", "source": "escape" });
        assert!(from_hook("codex", &hook("Stop"), Some(&escaped), Some(20), 100, |_| true).is_some());
    }

    #[test]
    fn a_conversation_moved_to_the_background_is_followed_and_a_claude_p_still_isnt() {
        let dir = std::env::temp_dir().join(format!("muxen-states-moved-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = |id: &str| dir.join(format!("{id}.jsonl")).to_string_lossy().to_string();
        let write = |id: &str, records: &[Value]| std::fs::write(path(id), records.iter().map(|r| r.to_string() + "\n").collect::<String>()).unwrap();
        let input = |id: &str, event: &str| json!({ "session_id": id, "hook_event_name": event, "transcript_path": path(id) });
        let derived = |me: &str, via: &str| json!({ "type": "derived-from", "v": 1, "sessionId": me, "sessions": [{ "type": "claude_code_session", "id": "old-1", "via": via, "started": me }] });
        // The window (pid 10) started the conversation, and the report says where its transcript is.
        write("old-1", &[json!({ "type": "user", "message": { "content": "hi" } })]);
        let window = from_hook("claude", &input("old-1", "UserPromptSubmit"), None, Some(10), 100, |_| true).unwrap();
        assert_eq!(window["transcript"].as_str(), Some(path("old-1").as_str()));
        // Moved to the background: a new process (pid 20) runs it under a new id, the window still runs.
        write("new-2", &[derived("new-2", "fork")]);
        // Until the old transcript says it went on there, it isn't the session's (as before).
        assert!(from_hook("claude", &input("new-2", "SessionStart"), Some(&window), Some(20), 101, |_| true).is_none());
        write("old-1", &[json!({ "type": "user", "message": { "content": "hi" } }), json!({ "type": "continued-in", "continuedInSessionId": "new-2" })]);
        // It speaks from its start; its id and transcript follow together, with its first message.
        let started = from_hook("claude", &input("new-2", "SessionStart"), Some(&window), Some(20), 101, |_| true).unwrap();
        assert_eq!((started["conversation"].as_str(), started["transcript"].as_str(), started["pid"].as_u64()), (Some("old-1"), Some(path("old-1").as_str()), Some(20)));
        assert_eq!(from_hook("claude", &input("new-2", "UserPromptSubmit"), Some(&started), Some(20), 102, |_| true).unwrap()["conversation"], "new-2");
        let moved = from_hook("claude", &input("new-2", "UserPromptSubmit"), Some(&window), Some(20), 102, |_| true).unwrap();
        assert_eq!((moved["state"].as_str(), moved["conversation"].as_str(), moved["pid"].as_u64()), (Some("working"), Some("new-2"), Some(20)));
        assert_eq!(moved["transcript"].as_str(), Some(path("new-2").as_str()));
        // Now it speaks for the session, and the window, with the old conversation, doesn't.
        assert_eq!(from_hook("claude", &input("new-2", "Stop"), Some(&moved), Some(20), 103, |_| true).unwrap()["state"].as_str(), Some("done"));
        assert!(from_hook("claude", &input("old-1", "Stop"), Some(&moved), Some(10), 103, |_| true).is_none());
        // A `claude -p` the session's agent runs is still its own, even with the window's old id as its parent.
        write("sub-3", &[derived("sub-3", "subprocess")]);
        assert!(from_hook("claude", &input("sub-3", "Stop"), Some(&window), Some(30), 104, |_| true).is_none());
        assert!(from_hook("claude", &input("sub-3", "Stop"), Some(&moved), Some(30), 104, |_| true).is_none());
        // Another agent's hooks aren't read for it.
        let codex = json!({ "state": "working", "source": "hook", "pid": 10, "conversation": "old-1", "agent": "codex" });
        assert!(from_hook("codex", &input("new-2", "Stop"), Some(&codex), Some(20), 105, |_| true).is_none());
        // A hook that doesn't say where its transcript is keeps the one of the same conversation.
        let next = from_hook("claude", &json!({ "session_id": "new-2", "hook_event_name": "UserPromptSubmit" }), Some(&moved), Some(20), 106, |_| true).unwrap();
        assert_eq!(next["transcript"].as_str(), Some(path("new-2").as_str()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn reports_hold_until_the_session_says_otherwise() {
        let r = |state: &str, at: i64| json!({ "state": state, "at": at, "source": "hook" });
        // Working holds while it prints, not after a long quiet.
        assert_eq!(holds(&r("working", 100), 140, 0, 141), Some("working"));
        assert_eq!(holds(&r("working", 100), 100, 0, 100 + WORKING_QUIET + 1), None);
        // A question holds until someone answers and it reacts (an echo isn't that).
        assert_eq!(holds(&r("needs_you", 100), 105, 0, 200), Some("needs_you"));
        assert_eq!(holds(&r("needs_you", 100), 111, 110, 200), Some("needs_you"));
        assert_eq!(holds(&r("needs_you", 100), 115, 110, 200), None);
        assert_eq!(holds(&r("done", 100), 300, 250, 400), Some("done"));
        assert_eq!(holds(&json!({ "state": "nonsense" }), 0, 0, 0), None);
    }

    #[test]
    fn annotates_the_session_list() {
        let mut sessions = json!([
            { "name": "claude-1", "status": "running", "last_output": 100, "last_input": 0 },
            { "name": "codex-2", "status": "exited", "last_output": 100, "last_input": 0 },
            { "name": "shell-3", "status": "running", "last_output": 100, "last_input": 0 }
        ]);
        let mut reports = Map::new();
        reports.insert("claude-1".into(), json!({ "state": "needs_you", "at": 99, "source": "hook", "conversation": "c1" }));
        reports.insert("codex-2".into(), json!({ "state": "working", "at": 99, "source": "hook", "conversation": "c2" }));
        annotate(&mut sessions, &reports, 101);
        assert_eq!((sessions[0]["state"].as_str(), sessions[0]["state_source"].as_str(), sessions[0]["conversation"].as_str()), (Some("needs_you"), Some("hook"), Some("c1")));
        // An exited one keeps its conversation, not a state.
        assert_eq!((sessions[1]["state"].as_str(), sessions[1]["conversation"].as_str()), (None, Some("c2")));
        assert!(sessions[2].get("state").is_none());
    }

    fn states(said: Vec<Said>) -> Vec<Option<&'static str>> {
        said.into_iter().map(|s| s.state).collect()
    }

    #[test]
    fn finds_escape_codes_across_reads() {
        let mut e = Escapes::default();
        assert_eq!(states(e.feed(b"hello \x1b]7501;state=blocked\x07 world")), vec![Some("needs_you")]);
        // Split in its middle, and ended by ST.
        assert!(e.feed(b"text \x1b]75").is_empty());
        assert!(e.feed(b"01;state=wor").is_empty());
        assert_eq!(states(e.feed(b"king\x1b\\ more")), vec![Some("working")]);
        // ST split between ESC and the backslash.
        assert!(e.feed(b"\x1b]7501;state=done\x1b").is_empty());
        assert_eq!(states(e.feed(b"\\")), vec![Some("done")]);
        // Two in one read, herdr's names and ours, other fields beside it.
        assert_eq!(states(e.feed(b"\x1b]7501;agent=x;state=idle\x07\x1b]7501;state=needs-you\x07")), vec![Some("idle"), Some("needs_you")]);
        assert_eq!(states(e.feed(b"\x1b]7501;state=clear\x07")), vec![None]);
        // Not ours, or too long: nothing, and nothing kept forever.
        assert!(e.feed(b"\x1b]7502;state=done\x07\x1b]0;title\x07").is_empty());
        assert!(e.feed(&[b"\x1b]7501;".as_slice(), &[b'x'; 1100]].concat()).is_empty());
        assert!(e.carry.len() < 16, "{}", e.carry.len());
        assert!(e.feed(b"plain").is_empty());
        assert!(e.carry.is_empty());
    }

    fn escape(body: &str) -> Said {
        parse_escape(body).unwrap()
    }

    #[test]
    fn escapes_say_what_they_ask_and_how_far_along() {
        use base64::Engine as _;
        let b64 = |t: &str| base64::engine::general_purpose::STANDARD.encode(t);
        let said = escape(&format!("state=needs_you;kind=question;msg={}", b64("Which branch?")));
        assert_eq!((said.state, said.kind, said.msg.as_deref(), said.progress), (Some("needs_you"), Some("question"), Some("Which branch?"), None));
        assert_eq!(escape("state=blocked;kind=auth").kind, Some("sign_in"));
        assert_eq!(escape("state=blocked;kind=sign-in").kind, Some("sign_in"));
        assert_eq!(escape("state=blocked;kind=nonsense").kind, None);
        // URL-safe, no padding ("?>" encodes with - and _), padded standard too.
        let url = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode("a?>>b~~");
        assert!(url.contains(['-', '_']) && !url.ends_with('='));
        assert_eq!(escape(&format!("state=needs_you;msg={url}")).msg.as_deref(), Some("a?>>b~~"));
        assert_eq!(escape(&format!("state=needs_you;msg={}", b64("ab"))).msg.as_deref(), Some("ab"));
        // Invalid base64 or not UTF-8: no msg, the state still counts.
        assert_eq!(escape("state=needs_you;msg=!!!not base64").msg, None);
        assert_eq!(escape(&format!("state=needs_you;msg={}", base64::engine::general_purpose::STANDARD.encode([0xff, 0xfe]))).msg, None);
        assert_eq!(escape("state=needs_you;msg=!!!").state, Some("needs_you"));
        // Control characters go, whitespace collapses.
        let messy = escape(&format!("state=needs_you;msg={}", b64("  Run\x1b[31m  this\n\tnow\u{7f}\u{85}x  ")));
        assert_eq!(messy.msg.as_deref(), Some("Run[31m this now x"));
        // Long: cut on a character boundary, with an ellipsis.
        let long = escape(&format!("state=needs_you;msg={}", b64(&"é".repeat(500)))).msg.unwrap();
        assert_eq!(long.chars().count(), MSG_MAX);
        assert!(long.ends_with('…'));
        // Progress is for working, clamped, numbers only.
        assert_eq!(escape("state=working;progress=42").progress, Some(42));
        assert_eq!(escape("state=working;progress=250").progress, Some(100));
        assert_eq!(escape("state=working;progress=-5").progress, Some(0));
        assert_eq!(escape("state=working;progress=lots").progress, None);
        assert_eq!(escape("state=done;progress=50").progress, None);
        // Kind is for needs_you only; without a state nothing is said.
        assert_eq!(escape("state=working;kind=question").kind, None);
        assert!(parse_escape("kind=question;msg=YQ").is_none());
    }

    #[test]
    fn a_long_escape_split_across_reads_still_comes_whole() {
        use base64::Engine as _;
        let msg = base64::engine::general_purpose::STANDARD.encode("x".repeat(200));
        let code = format!("\x1b]7501;state=needs_you;kind=permission;progress=3;msg={msg}\x07");
        let mut e = Escapes::default();
        let (a, rest) = code.as_bytes().split_at(100);
        let (b, c) = rest.split_at(150);
        assert!(e.feed(a).is_empty() && e.feed(b).is_empty());
        let said = e.feed(c);
        assert_eq!(said.len(), 1);
        assert_eq!((said[0].kind, said[0].msg.as_deref().map(str::len)), (Some("permission"), Some(200)));
    }

    #[test]
    fn hooks_say_what_they_ask() {
        let report = |input: Value| from_hook("claude", &input, None, Some(10), 100, |_| true).unwrap();
        let ask = report(json!({ "hook_event_name": "PreToolUse", "tool_name": "AskUserQuestion", "tool_input": { "questions": [{ "question": "Which\ndatabase?", "options": [] }] } }));
        assert_eq!((ask["state"].as_str(), ask["kind"].as_str(), ask["msg"].as_str()), (Some("needs_you"), Some("question"), Some("Which database?")));
        let ask = report(json!({ "hook_event_name": "PreToolUse", "tool_name": "AskUserQuestion", "tool_input": { "question": "Sure?" } }));
        assert_eq!(ask["msg"], "Sure?");
        // A tool's arguments never show: a command can hold a token.
        let ask = report(json!({ "hook_event_name": "PermissionRequest", "tool_name": "Bash", "message": "Run curl -H 'Authorization: Bearer sk-test-123'?", "tool_input": { "command": "curl -H 'Authorization: Bearer sk-test-123' x" } }));
        assert_eq!((ask["kind"].as_str(), ask["msg"].as_str()), (Some("permission"), Some("Wants to use Bash")));
        assert!(!ask.to_string().contains("sk-test-123"), "{ask}");
        let ask = report(json!({ "hook_event_name": "PermissionRequest", "tool_name": "Edit", "tool_input": { "file_path": "a" } }));
        assert_eq!(ask["msg"], "Wants to use Edit");
        let ask = report(json!({ "hook_event_name": "PermissionRequest", "tool_name": "x".repeat(500) }));
        assert_eq!(ask["msg"].as_str().unwrap().chars().count(), MSG_MAX);
        assert!(report(json!({ "hook_event_name": "PermissionRequest" })).get("msg").is_none());
        let ask = report(json!({ "hook_event_name": "Notification", "notification_type": "permission_prompt", "message": "Claude needs your permission to use Bash" }));
        assert_eq!((ask["kind"].as_str(), ask["msg"].as_str()), (Some("permission"), Some("Claude needs your permission to use Bash")));
        let ask = report(json!({ "hook_event_name": "Notification", "message": "Claude needs your permission to use Bash" }));
        assert_eq!(ask["kind"], "permission");
        // Another agent's notice may quote the command: only the tool's name shows.
        for agent in ["copilot", "qwen", "kimi"] {
            let notice = json!({ "hook_event_name": "Notification", "notification_type": "permission_prompt", "tool_name": "shell", "message": "Allow: curl -H 'Authorization: Bearer sk-test-123' x?" });
            let ask = from_hook(agent, &notice, None, Some(10), 100, |_| true).unwrap();
            assert_eq!((ask["kind"].as_str(), ask["msg"].as_str()), (Some("permission"), Some("Wants to use shell")), "{agent}");
            assert!(!ask.to_string().contains("sk-test-123"), "{agent}: {ask}");
        }
        for kind in ["elicitation_dialog", "elicitation_url_dialog", "agent_needs_input"] {
            let ask = report(json!({ "hook_event_name": "Notification", "notification_type": kind, "message": "Pick one" }));
            assert_eq!((ask["kind"].as_str(), ask["msg"].as_str()), (Some("question"), Some("Pick one")), "{kind}");
        }
        // Signing in.
        let ask = report(json!({ "hook_event_name": "Notification", "notification_type": "auth_required", "message": "Needed" }));
        assert_eq!(ask["kind"], "sign_in");
        let ask = report(json!({ "hook_event_name": "Notification", "notification_type": "elicitation_dialog", "message": "Please Sign In to GitHub" }));
        assert_eq!(ask["kind"], "sign_in");
        // Not waiting: no kind or msg, and a new report drops the old ones.
        let working = from_hook("claude", &hook("PostToolUse"), Some(&ask), Some(10), 101, |_| true).unwrap();
        assert!(working.get("kind").is_none() && working.get("msg").is_none());
    }

    #[test]
    fn annotate_shows_what_it_asks_only_while_it_holds() {
        let mut sessions = json!([{ "name": "a", "status": "running", "last_output": 100, "last_input": 0 }, { "name": "b", "status": "running", "last_output": 100, "last_input": 0 }]);
        let mut reports = Map::new();
        reports.insert("a".into(), json!({ "state": "needs_you", "at": 99, "source": "hook", "kind": "question", "msg": "Which?" }));
        reports.insert("b".into(), json!({ "state": "working", "at": 99, "source": "escape", "progress": 40 }));
        annotate(&mut sessions, &reports, 101);
        assert_eq!((sessions[0]["state_kind"].as_str(), sessions[0]["state_msg"].as_str(), sessions[0].get("state_progress")), (Some("question"), Some("Which?"), None));
        assert_eq!((sessions[1]["state_progress"].as_i64(), sessions[1].get("state_kind")), (Some(40), None));
        // Working, quiet for long: it doesn't hold, and nothing of it shows.
        let mut quiet = json!([{ "name": "b", "status": "running", "last_output": 100, "last_input": 0 }]);
        annotate(&mut quiet, &reports, 100 + WORKING_QUIET + 1);
        assert!(quiet[0].get("state_progress").is_none() && quiet[0].get("state").is_none());
    }

    #[test]
    fn typing_forgets_what_was_asked() {
        let asks = json!({ "state": "needs_you", "at": 10, "kind": "question", "msg": "Which?" });
        let next = after_typing(&asks, false, 20).unwrap();
        assert!(next.get("kind").is_none() && next.get("msg").is_none());
    }

    #[test]
    fn claude_is_told_its_session_at_the_start_of_a_conversation() {
        let start = |source: &str| json!({ "hook_event_name": "SessionStart", "source": source });
        let text = |v: &Option<String>| serde_json::from_str::<Value>(v.as_deref().unwrap()).unwrap()["hookSpecificOutput"]["additionalContext"].as_str().unwrap().to_string();
        for source in ["startup", "resume", "clear"] {
            let said = session_context("claude", &start(source), "claude-1", "studio");
            let text = text(&said);
            assert!(text.contains("Muxin session claude-1") && text.contains("machine studio"), "{text}");
            assert_eq!(serde_json::from_str::<Value>(said.as_deref().unwrap()).unwrap()["hookSpecificOutput"]["hookEventName"], "SessionStart");
        }
        // Not after a compaction, not another event, not another agent.
        assert!(session_context("claude", &start("compact"), "claude-1", "studio").is_none());
        assert!(session_context("claude", &json!({ "hook_event_name": "SessionStart" }), "claude-1", "studio").is_none());
        for event in ["UserPromptSubmit", "Stop", "PreToolUse", "SessionEnd"] {
            assert!(session_context("claude", &json!({ "hook_event_name": event, "source": "startup" }), "claude-1", "studio").is_none());
        }
        for agent in ["codex", "copilot", "qwen", "kimi", ""] {
            assert!(session_context(agent, &start("startup"), "claude-1", "studio").is_none());
        }
    }

    #[test]
    fn typing_into_a_waiting_agent_puts_it_to_work() {
        let done = json!({ "state": "done", "at": 10, "source": "hook", "conversation": "c1", "pid": 7 });
        // A message with Enter: working now, and the rest kept (who said it, the conversation).
        let next = after_typing(&done, true, 20).unwrap();
        assert_eq!((next["state"].as_str(), next["at"].as_i64(), next["conversation"].as_str(), next["pid"].as_u64()), (Some("working"), Some(20), Some("c1"), Some(7)));
        // Typing without Enter isn't a message yet.
        assert!(after_typing(&done, false, 20).is_none());
        // Any answer to a question is.
        let asks = json!({ "state": "needs_you", "at": 10, "source": "hook" });
        assert_eq!(after_typing(&asks, false, 20).unwrap()["state"], "working");
        // Already working, or idle: nothing to change.
        assert!(after_typing(&json!({ "state": "working", "at": 10 }), true, 20).is_none());
        assert!(after_typing(&json!({ "state": "idle", "at": 10 }), true, 20).is_none());
    }
}
