//! Claude Code conversations that went on under another id.
//!
//! Moving a session to the background (`/background`, or ← on an empty
//! prompt) doesn't keep its conversation: Claude Code forks it to a new id,
//! which a new process runs (under `claude daemon run`), and the old one
//! stays as it was. The window it was in goes on running. Claude Code links
//! the two transcripts: the old one gets
//! `{"type":"continued-in","continuedInSessionId":"<new id>"}`, and the new
//! one a `derived-from` record whose `sessions` name where it came from and
//! how (`via`). Every conversation one starts has that record too: `via` is
//! `subprocess` for a `claude -p` it ran, `launch` for one it started, and
//! those are new conversations, not the old one going on.
//!
//! Neither record is documented. So the session's conversation moves on
//! only when one says so: a missing or unreadable file, a loop or an id that
//! isn't one leaves it where it was.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};

use serde_json::Value;

use crate::resume::id_like;

/// A transcript is read this far at most.
const READ_MAX: u64 = 1 << 30;
/// Longer lines aren't link records (those are about a hundred bytes): not parsed.
const RECORD_MAX: usize = 16 << 10;
/// How many conversations a chain is followed through at most.
const HOPS: usize = 32;

/// The records of a Claude Code transcript whose `type` is `kind`, in order.
fn records(transcript: &Path, kind: &str) -> Vec<Value> {
    let Ok(file) = std::fs::File::open(transcript) else { return Vec::new() };
    let mut reader = BufReader::new(file.take(READ_MAX));
    let (mut line, mut out) = (Vec::new(), Vec::new());
    let tag = format!("\"{kind}\"");
    loop {
        line.clear();
        match reader.read_until(b'\n', &mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
        if line.len() > RECORD_MAX || !contains(&line, tag.as_bytes()) {
            continue;
        }
        // The words in a message (this very text, quoted) aren't a record: only a line that is one.
        if let Ok(v) = serde_json::from_slice::<Value>(&line)
            && v["type"] == kind
        {
            out.push(v);
        }
    }
    out
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    !needle.is_empty() && hay.windows(needle.len()).any(|w| w == needle)
}

/// The conversations `transcript` says it continued in, oldest first.
fn continued_in(transcript: &Path) -> Vec<String> {
    records(transcript, "continued-in").iter().filter_map(|r| r["continuedInSessionId"].as_str()).filter(|id| id_like(id)).map(str::to_string).collect()
}

/// Whether the conversation `me` (its transcript: `transcript`) is one that
/// `from` started (a `claude -p` it ran, one it launched) rather than `from`
/// going on: what its `derived-from` records say.
fn started_by(transcript: &Path, me: &str, from: &str) -> bool {
    records(transcript, "derived-from").iter().flat_map(|r| r["sessions"].as_array().cloned().unwrap_or_default()).any(|s| {
        let started = s["started"].as_str();
        s["id"].as_str() == Some(from) && matches!(s["via"].as_str(), Some("subprocess" | "launch")) && started.is_none_or(|x| x == me)
    })
}

/// A transcript's file name without `.jsonl`: its conversation's id.
fn id_of(path: &Path) -> Option<&str> {
    path.file_name()?.to_str()?.strip_suffix(".jsonl")
}

/// Whether a hook (`input`) comes from where the session's conversation went
/// on: its last report (`before`) names a conversation whose transcript says
/// it continued in the hook's, and the hook's wasn't started by it. That's
/// Claude Code's process running the conversation it moved to the background.
pub fn took_over(before: &Value, input: &Value) -> bool {
    let (Some(old), Some(new)) = (before["conversation"].as_str(), input["session_id"].as_str()) else { return false };
    if old == new || !id_like(old) || !id_like(new) {
        return false;
    }
    let new_path = input["transcript_path"].as_str().filter(|p| !p.is_empty()).map(PathBuf::from);
    // Where the last report said its transcript is, else beside the hook's (the same project).
    let saved = before["transcript"].as_str().map(PathBuf::from).filter(|p| id_of(p) == Some(old));
    let Some(old_path) = saved.or_else(|| new_path.as_ref().and_then(|p| p.parent()).map(|d| d.join(format!("{old}.jsonl")))) else { return false };
    if new_path.as_deref().is_some_and(|p| started_by(p, new, old)) {
        return false;
    }
    continued_in(&old_path).iter().any(|id| id == new)
}

/// Claude Code's folders: where its transcripts are, under `projects`.
fn config_dirs() -> Vec<PathBuf> {
    let home = crate::sys::user_home();
    let mut dirs: Vec<PathBuf> = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()).map(PathBuf::from).into_iter().collect();
    dirs.push(home.join(".claude"));
    dirs.push(home.join(".config/claude"));
    dirs
}

/// Where the transcript of conversation `id` is: in `near` (the folder of
/// the one it went on from) or in any project of Claude Code's (`roots`).
fn find(id: &str, near: Option<&Path>, roots: &[PathBuf]) -> Option<PathBuf> {
    if !id_like(id) {
        return None;
    }
    let name = format!("{id}.jsonl");
    if let Some(p) = near.map(|d| d.join(&name)).filter(|p| p.is_file()) {
        return Some(p);
    }
    roots.iter().filter_map(|r| std::fs::read_dir(r.join("projects")).ok()).flat_map(|e| e.flatten()).map(|e| e.path().join(&name)).find(|p| p.is_file())
}

/// The conversation to continue for `id`, whose transcript the last report
/// said is `transcript`: the newest in the chain of `continued-in` records
/// from it. `id` itself when its transcript says nothing of the kind or
/// can't be found; the chain stops before one whose transcript isn't there
/// (there's nothing to resume) and where it would go round.
pub fn latest(id: &str, transcript: Option<&Path>) -> String {
    latest_in(id, transcript, &config_dirs())
}

fn latest_in(id: &str, transcript: Option<&Path>, roots: &[PathBuf]) -> String {
    let saved = transcript.filter(|p| id_of(p) == Some(id) && p.is_file()).map(Path::to_path_buf);
    let Some(mut path) = saved.or_else(|| find(id, None, roots)) else { return id.to_string() };
    let mut seen = vec![id.to_string()];
    while seen.len() <= HOPS {
        let Some(next) = continued_in(&path).pop() else { break };
        if seen.contains(&next) {
            break;
        }
        let Some(next_path) = find(&next, path.parent(), roots) else { break };
        seen.push(next);
        path = next_path;
    }
    seen.pop().unwrap_or_else(|| id.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("muxen-continued-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    /// A transcript of `records` in `dir`, as Claude Code writes one: a JSON record a line.
    fn transcript(dir: &Path, id: &str, records: &[Value]) -> PathBuf {
        let path = dir.join(format!("{id}.jsonl"));
        std::fs::write(&path, records.iter().map(|r| r.to_string() + "\n").collect::<String>()).unwrap();
        path
    }

    fn message(text: &str) -> Value {
        json!({ "type": "user", "message": { "role": "user", "content": text } })
    }

    fn continued(id: &str) -> Value {
        json!({ "type": "continued-in", "continuedInSessionId": id })
    }

    /// The `derived-from` record of `me`, from `from` by `via`, as Claude Code 2.1 writes it.
    fn derived(me: &str, from: &str, via: &str) -> Value {
        json!({ "type": "derived-from", "v": 1, "sessionId": me, "sessions": [{ "type": "claude_code_session", "id": from, "via": via, "started": me }] })
    }

    #[test]
    fn a_chain_of_continued_conversations_is_followed_to_its_newest() {
        let dir = tmp("chain").join("projects/-work-app");
        std::fs::create_dir_all(&dir).unwrap();
        let roots = [dir.parent().unwrap().parent().unwrap().to_path_buf()];
        let a = transcript(&dir, "aaa-1", &[message("hi"), continued("bbb-2"), message("later, in the window")]);
        transcript(&dir, "bbb-2", &[derived("bbb-2", "aaa-1", "fork"), message("hi"), continued("ccc-3")]);
        transcript(&dir, "ccc-3", &[message("still going")]);
        assert_eq!(latest_in("aaa-1", Some(&a), &roots), "ccc-3");
        // Found without the saved path too (a report from before this was kept), and from the middle.
        assert_eq!(latest_in("aaa-1", None, &roots), "ccc-3");
        assert_eq!(latest_in("bbb-2", None, &roots), "ccc-3");
        // Nothing says it went on: itself.
        assert_eq!(latest_in("ccc-3", None, &roots), "ccc-3");
    }

    #[test]
    fn a_chain_stops_at_a_missing_transcript_a_loop_and_what_isnt_an_id() {
        let dir = tmp("stops");
        let roots = [dir.join("no-such-root")];
        // What it went on in has no transcript: nothing to resume, so the last one that has.
        let a = transcript(&dir, "aaa-1", &[continued("bbb-2")]);
        transcript(&dir, "bbb-2", &[continued("gone-9")]);
        assert_eq!(latest_in("aaa-1", Some(&a), &roots), "bbb-2");
        // No transcript at all: the id as it was.
        assert_eq!(latest_in("nowhere-1", None, &roots), "nowhere-1");
        assert_eq!(latest_in("nowhere-1", Some(&dir.join("nowhere-1.jsonl")), &roots), "nowhere-1");
        // A saved path that isn't this conversation's isn't read.
        assert_eq!(latest_in("other-5", Some(&a), &roots), "other-5");
        // A loop: back where it started, it stops.
        transcript(&dir, "bbb-2", &[continued("aaa-1")]);
        assert_eq!(latest_in("aaa-1", Some(&a), &roots), "bbb-2");
        transcript(&dir, "aaa-1", &[continued("aaa-1")]);
        assert_eq!(latest_in("aaa-1", Some(&a), &roots), "aaa-1");
        // An id that a shell would read as more than one: not followed.
        transcript(&dir, "aaa-1", &[continued("x; rm -rf ~"), continued("../bbb-2")]);
        assert_eq!(latest_in("aaa-1", Some(&a), &roots), "aaa-1");
        // Records in a message's text, a broken line, a record of another kind: not records.
        transcript(&dir, "aaa-1", &[message(&continued("bbb-2").to_string()), json!({ "type": "continued-out", "continuedInSessionId": "bbb-2" })]);
        std::fs::write(&a, std::fs::read_to_string(&a).unwrap() + "{\"type\":\"continued-in\",\"continuedInSessionId\":\"bbb-2\"\n").unwrap();
        assert_eq!(latest_in("aaa-1", Some(&a), &roots), "aaa-1");
    }

    #[test]
    fn the_newest_of_several_continued_records_is_followed() {
        let dir = tmp("several");
        let roots: [PathBuf; 0] = [];
        let a = transcript(&dir, "aaa-1", &[continued("bbb-2"), continued("ccc-3")]);
        transcript(&dir, "bbb-2", &[]);
        transcript(&dir, "ccc-3", &[]);
        assert_eq!(latest_in("aaa-1", Some(&a), &roots), "ccc-3");
    }

    #[test]
    fn the_process_a_conversation_moved_to_takes_over_and_a_claude_p_it_ran_doesnt() {
        let dir = tmp("took-over");
        let old = transcript(&dir, "old-1", &[message("hi"), continued("new-2")]);
        let new = transcript(&dir, "new-2", &[message("hi"), derived("new-2", "old-1", "fork")]);
        let before = json!({ "state": "working", "source": "hook", "pid": 10, "conversation": "old-1", "transcript": old });
        let hook = |id: &str, path: &Path| json!({ "session_id": id, "hook_event_name": "UserPromptSubmit", "transcript_path": path });
        assert!(took_over(&before, &hook("new-2", &new)));
        // Without the saved path, its transcript is the one beside the hook's.
        let older = json!({ "state": "working", "source": "hook", "pid": 10, "conversation": "old-1" });
        assert!(took_over(&older, &hook("new-2", &new)));
        // A hook that doesn't say where its transcript is: the old one's word is enough.
        assert!(took_over(&before, &json!({ "session_id": "new-2", "hook_event_name": "Stop" })));
        // The same conversation, or nothing to go by: no.
        assert!(!took_over(&before, &hook("old-1", &old)));
        assert!(!took_over(&older, &json!({ "session_id": "new-2", "hook_event_name": "Stop" })));
        assert!(!took_over(&json!({ "pid": 10 }), &hook("new-2", &new)));
        // A `claude -p` the session's agent ran: its own conversation, which the old one doesn't continue in.
        let p = transcript(&dir, "sub-3", &[derived("sub-3", "old-1", "subprocess"), message("one question")]);
        assert!(!took_over(&before, &hook("sub-3", &p)));
        // Even if the old one named it (it doesn't), one it started isn't it going on.
        transcript(&dir, "old-1", &[continued("sub-3"), continued("new-2")]);
        assert!(!took_over(&before, &hook("sub-3", &p)));
        let launched = transcript(&dir, "launched-4", &[derived("launched-4", "old-1", "launch")]);
        transcript(&dir, "old-1", &[continued("launched-4")]);
        assert!(!took_over(&before, &hook("launched-4", &launched)));
        // The old transcript gone, or saying nothing: no.
        let _ = std::fs::remove_file(&old);
        assert!(!took_over(&before, &hook("new-2", &new)));
    }
}
