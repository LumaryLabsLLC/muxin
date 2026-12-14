//! What a session's program comes back as after a restart (daemon.rs
//! `restore`): an agent with the flags it was started with, a shell with the
//! program that ran in it (a dev server, ssh, tail -f), and never anything
//! that isn't on the lists here.
//!
//! Each agent has one table of rules (`RULES`): the flags that come back
//! (and how many values each takes), the ones that stop it from coming back
//! at all (a run that was meant to end), and how its conversation is
//! continued. Every other flag is left out, the task text with them, and
//! with the flags that pick a conversation (we add our own). A flag comes
//! back only when the original line had it.

#![cfg_attr(not(unix), allow(dead_code))]

use serde_json::{Value, json};

/// Why runs that were meant to end aren't started again.
const ONCE: &str = "it was started to answer once and stop";
const AWAY: &str = "it ran in the background or in the cloud";
const JOB: &str = "it was started to do one job and stop";
/// Why nothing in a shell is started again when that's turned off.
pub const OFF: &str = "starting what ran in a shell again is off in Settings";

/// How one agent's command line comes back.
pub struct Rules {
    pub agent: &'static str,
    /// The line that continues a conversation: `{keep}` is the flags that come back, `{id}` the conversation.
    pub resume: &'static str,
    /// Flags that come back, with how many values follow each (`--flag=value` too).
    pub keep: &'static [(&'static str, usize)],
    /// Flags that mean it isn't started again, and why.
    pub refuse: &'static [(&'static str, &'static str)],
    /// First words (subcommands) that mean the same.
    pub refuse_words: &'static [&'static str],
}

pub const RULES: &[Rules] = &[
    Rules {
        agent: "claude",
        resume: "claude {keep} --resume {id}",
        // From `claude --help`. Not: the system prompt flags (their text may be private), the flags that pick a conversation, names and prompts.
        keep: &[
            ("--model", 1),
            ("--permission-mode", 1),
            ("--dangerously-skip-permissions", 0),
            ("--allow-dangerously-skip-permissions", 0),
            ("--add-dir", 1),
            ("--allowed-tools", 1),
            ("--allowedTools", 1),
            ("--disallowed-tools", 1),
            ("--disallowedTools", 1),
            ("--tools", 1),
            ("--mcp-config", 1),
            ("--strict-mcp-config", 0),
            ("--settings", 1),
            ("--setting-sources", 1),
            ("--agent", 1),
            ("--fallback-model", 1),
            ("--plugin-dir", 1),
            ("--effort", 1),
            ("--verbose", 0),
            ("--ide", 0),
            ("--chrome", 0),
            ("--no-chrome", 0),
            ("--disable-slash-commands", 0),
        ],
        refuse: &[("-p", ONCE), ("--print", ONCE), ("--bg", AWAY), ("--background", AWAY), ("--cloud", AWAY), ("--teleport", AWAY), ("--desktop", AWAY)],
        refuse_words: &[],
    },
    Rules {
        agent: "codex",
        resume: "codex resume {keep} {id}",
        // From `codex resume --help`: what its resume accepts. Not: -C/--cd (its folder is the session's), images, prompts.
        keep: &[
            ("-c", 1),
            ("--config", 1),
            ("-m", 1),
            ("--model", 1),
            ("--oss", 0),
            ("--local-provider", 1),
            ("-p", 1),
            ("--profile", 1),
            ("-s", 1),
            ("--sandbox", 1),
            ("-a", 1),
            ("--ask-for-approval", 1),
            ("--approve-for-me", 0),
            ("--dangerously-bypass-approvals-and-sandbox", 0),
            ("--add-dir", 1),
            ("--search", 0),
            ("--no-alt-screen", 0),
            ("--enable", 1),
            ("--disable", 1),
            ("--strict-config", 0),
        ],
        refuse: &[],
        refuse_words: &["exec", "e", "review"],
    },
    Rules {
        agent: "copilot",
        resume: "copilot {keep} --resume={id}",
        // Not installed here: only the model and what it may do without asking.
        keep: &[("--model", 1), ("--allow-all-tools", 0), ("--allow-all", 0), ("--yolo", 0)],
        refuse: &[("-p", ONCE), ("--prompt", ONCE)],
        refuse_words: &[],
    },
    Rules {
        agent: "qwen",
        resume: "qwen {keep} --resume {id}",
        keep: &[("-m", 1), ("--model", 1), ("--approval-mode", 1), ("-y", 0), ("--yolo", 0)],
        refuse: &[("-p", ONCE), ("--prompt", ONCE)],
        refuse_words: &[],
    },
    Rules {
        agent: "kimi",
        resume: "kimi {keep} --session {id}",
        keep: &[("-m", 1), ("--model", 1), ("-y", 0), ("--yolo", 0)],
        refuse: &[("-p", ONCE), ("--prompt", ONCE), ("--print", ONCE)],
        refuse_words: &[],
    },
];

pub fn rules(agent: &str) -> Option<&'static Rules> {
    RULES.iter().find(|r| r.agent == agent)
}

/// What comes back of an agent's command line.
#[derive(Clone, Default, Debug, PartialEq)]
pub struct Keep {
    /// The flags (and their values) that come back, as separate words.
    pub flags: Vec<String>,
    /// Why it doesn't come back at all, in plain words.
    pub refused: Option<String>,
}

/// The words of a command line, as a shell reads them (quotes and backslashes).
/// None when it isn't plain words: it has an operator (`;`, `|`, `&`, `>`,
/// `<`, a backtick, a new line), a `$`, or starts with `NAME=value`.
pub fn words(line: &str) -> Option<Vec<String>> {
    if let Some((name, _)) = line.split_whitespace().next().and_then(|t| t.split_once('='))
        && !name.is_empty()
        && !name.starts_with(|c: char| c.is_ascii_digit())
        && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    {
        return None;
    }
    let mut out = Vec::new();
    let (mut cur, mut open) = (String::new(), false);
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                open = true;
                loop {
                    match chars.next()? {
                        // PowerShell writes a quote inside single quotes by doubling it (as `quote` does there).
                        '\'' if cfg!(windows) && chars.clone().next() == Some('\'') => {
                            chars.next();
                            cur.push('\'');
                        }
                        '\'' => break,
                        c => cur.push(c),
                    }
                }
            }
            '"' => {
                open = true;
                loop {
                    match chars.next()? {
                        '"' => break,
                        '\\' => match chars.next()? {
                            c @ ('"' | '\\') => cur.push(c),
                            c => {
                                cur.push('\\');
                                cur.push(c);
                            }
                        },
                        '$' | '`' => return None,
                        c => cur.push(c),
                    }
                }
            }
            '\\' if !cfg!(windows) => {
                open = true;
                cur.push(chars.next()?);
            }
            ';' | '|' | '&' | '>' | '<' | '`' | '$' | '\n' | '\r' => return None,
            c if c.is_whitespace() => {
                if open || !cur.is_empty() {
                    out.push(std::mem::take(&mut cur));
                    open = false;
                }
            }
            c => cur.push(c),
        }
    }
    if open || !cur.is_empty() {
        out.push(cur);
    }
    Some(out)
}

/// A word as a shell takes it: as it is when plain, else in single quotes.
pub fn quote(word: &str) -> String {
    if !word.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric() || "_./:=,@+-".contains(c)) {
        word.to_string()
    } else if cfg!(windows) {
        format!("'{}'", word.replace('\'', "''"))
    } else {
        format!("'{}'", word.replace('\'', "'\\''"))
    }
}

pub fn join(words: &[String]) -> String {
    words.iter().map(|w| quote(w)).collect::<Vec<_>>().join(" ")
}

fn base(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

/// What comes back of a command line that starts `agent` (`run`, as the app gave it).
pub fn keep(agent: &str, run: &str) -> Keep {
    words(run).map(|w| keep_of(agent, &w)).unwrap_or_default()
}

/// What comes back of `argv`, by the agent's rules.
pub fn keep_of(agent: &str, argv: &[String]) -> Keep {
    let Some(rules) = rules(agent) else { return Keep::default() };
    // Under another program (a wrapper, a shell script), it isn't the agent's own command line.
    if !argv.first().is_some_and(|a| base(a).eq_ignore_ascii_case(agent)) {
        return Keep::default();
    }
    let refused = |why: &str| Keep { flags: Vec::new(), refused: Some(why.to_string()) };
    let mut out = Keep::default();
    let (mut words, mut i) = (0, 1);
    while i < argv.len() {
        let a = &argv[i];
        i += 1;
        if a == "--" {
            break;
        }
        if !a.starts_with('-') || a == "-" {
            if words == 0 && rules.refuse_words.contains(&a.as_str()) {
                return refused(JOB);
            }
            words += 1;
            continue;
        }
        let (name, inline) = match a.split_once('=') {
            Some((n, v)) if n.starts_with("--") => (n, Some(v.to_string())),
            _ => (a.as_str(), None),
        };
        if let Some((_, why)) = rules.refuse.iter().find(|(f, _)| *f == name) {
            return refused(why);
        }
        match rules.keep.iter().find(|(f, _)| *f == name) {
            Some((_, 0)) if inline.is_none() => out.flags.push(name.to_string()),
            Some((_, 1)) => {
                let value = inline.or_else(|| {
                    i += 1;
                    argv.get(i - 1).cloned()
                });
                if let Some(value) = value {
                    out.flags.push(name.to_string());
                    out.flags.push(value);
                }
            }
            _ => {}
        }
    }
    out
}

/// A conversation's id as the agents' hooks say it; nothing else is typed into a shell.
pub fn id_like(id: &str) -> bool {
    !id.is_empty() && id.len() <= 100 && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The command that continues an agent's conversation, with the flags that come back.
pub fn resume_line(agent: &str, conversation: &str, flags: &[String]) -> Option<String> {
    let rules = rules(agent).filter(|_| id_like(conversation))?;
    let mut line = Vec::new();
    for word in rules.resume.split(' ') {
        match word {
            "{keep}" => line.extend(flags.iter().map(|f| quote(f))),
            w => line.push(w.replace("{id}", conversation)),
        }
    }
    Some(line.join(" "))
}

/// The agent's command on its own (`fresh`) with the flags that come back,
/// when that is all it is (an app's own longer one is left as it is).
pub fn with_flags(agent: &str, fresh: &str, flags: &[String]) -> String {
    if flags.is_empty() || !fresh.eq_ignore_ascii_case(agent) {
        return fresh.to_string();
    }
    format!("{fresh} {}", join(flags))
}

/// What ran in front in a shell, as last seen (saved in `session.json`).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Foreground {
    pub pid: i32,
    /// The program's name; empty when it couldn't be read.
    pub program: String,
    /// What is started again (the agent's flags only, never its task); None when it isn't.
    pub argv: Option<Vec<String>>,
    /// The command line as it was, to offer it again by hand; empty for an agent (it has its own way back).
    pub line: String,
    /// Why it isn't started again, in plain words.
    pub why: String,
    /// The folder it ran in, when that could be read.
    pub cwd: Option<String>,
    pub since: i64,
}

/// Programs that start another from their own words: what runs under them isn't theirs.
const WRAPPERS: &[&str] = &["env", "sudo", "doas", "nohup", "time", "nice", "exec", "command", "xargs", "watch", "sandbox-exec", "caffeinate", "timeout", "script"];
/// Programs a script runs under (`node /usr/bin/npm`): the script is the program.
const INTERPRETERS: &[&str] = &["node", "bun", "python", "python3"];
/// What `npm` and the like start again: `run <script>`, `dev`, `start`.
const PACKAGE_TOOLS: &[&str] = &["npm", "pnpm", "yarn", "bun"];

fn allowed_name(name: &str) -> bool {
    rules(name).is_some() || PACKAGE_TOOLS.contains(&name) || ["ssh", "mosh", "tail", "htop", "btop", "top"].contains(&name)
}

/// What a program that ran in front of a shell comes back as: started again
/// by itself (an agent with its flags, ssh, mosh, a followed tail, top, a
/// package tool's run/dev/start), or not, with why.
pub fn classify(argv: &[String]) -> (String, Result<Vec<String>, String>) {
    let mut argv = argv.to_vec();
    // `node /path/npm run dev`: the program is the script.
    if argv.first().is_some_and(|a| INTERPRETERS.contains(&base(a))) && argv.get(1).is_some_and(|s| !s.starts_with('-') && allowed_name(base(s))) {
        argv.remove(0);
    }
    let Some(first) = argv.first() else { return (String::new(), Err(String::new())) };
    let program = base(first).to_string();
    argv[0] = program.clone();
    let no = |why: &str| (program.clone(), Err(why.to_string()));
    if WRAPPERS.contains(&program.as_str()) {
        return no("it was started through another program, which isn't started again by itself");
    }
    if rules(&program).is_some() {
        let kept = keep_of(&program, &argv);
        return match kept.refused {
            Some(why) => no(&why),
            None => (program.clone(), Ok(std::iter::once(program.clone()).chain(kept.flags).collect())),
        };
    }
    let args = &argv[1..];
    if program == "ssh" || program == "mosh" {
        return if one_destination(&program, args) { (program, Ok(argv)) } else { no("it ran a command on the other machine") };
    }
    let ok = match program.as_str() {
        "htop" | "btop" | "top" => true,
        "tail" => args.iter().any(|a| a == "--follow" || a.starts_with("--follow=") || (a.starts_with('-') && !a.starts_with("--") && a.contains(['f', 'F']))),
        t if PACKAGE_TOOLS.contains(&t) => match args.first().map(String::as_str) {
            Some("dev" | "start") => true,
            // `run dev`, `run dev:api`, `run watch-css`: scripts that serve or watch, not ones that build, deploy or publish.
            Some("run" | "run-script") => args.get(1).is_some_and(|script| ["dev", "start", "serve", "watch"].contains(&script.split([':', '-']).next().unwrap_or(""))),
            _ => false,
        },
        _ => {
            return no("it isn't one of the programs that are started again by themselves");
        }
    };
    if ok { (program, Ok(argv)) } else if program == "tail" { no("tail is only started again when it follows a file") } else { no("only its dev, start, serve and watch commands are started again by themselves") }
}

/// ssh's options that take the next word as their value (when it isn't attached: `-p2222`).
const SSH_VALUES: &str = "BbcDEeFIiJLlmOopQRSWw";
/// mosh's long options that take the next word as their value (when it isn't `--opt=value`).
const MOSH_VALUES: [&str; 9] = ["--port", "--ssh", "--predict", "--bind-server", "--family", "--server", "--client", "--experimental-remote-ip", "--local"];

/// Whether an ssh or mosh line is a login to one machine and nothing more:
/// options, then one destination, and no command to run there (`ssh host
/// deploy.sh` isn't started again by itself, nor `ssh -o RemoteCommand=…
/// host`). `-O` (a control command) and mosh's `--` aren't logins either.
fn one_destination(program: &str, args: &[String]) -> bool {
    let mut destinations = 0;
    let mut words = args.iter();
    while let Some(a) = words.next() {
        if destinations > 0 || a == "--" {
            return false;
        }
        if program == "mosh" && a.starts_with("--") {
            if MOSH_VALUES.contains(&a.as_str()) {
                words.next();
            }
        } else if let Some(flags) = a.strip_prefix('-').filter(|f| !f.is_empty()) {
            // A cluster such as `-tt` or `-Np 2222`: a flag taking a value ends it, its value attached or next.
            for (at, c) in flags.char_indices() {
                if program == "ssh" && c == 'O' {
                    return false;
                }
                let takes = if program == "ssh" { SSH_VALUES.contains(c) } else { c == 'p' };
                if takes {
                    let rest = &flags[at + c.len_utf8()..];
                    let value = if rest.is_empty() { words.next().map(String::as_str) } else { Some(rest) };
                    // An option that runs a command there: `-o RemoteCommand=…` (or `-o "RemoteCommand …"`).
                    if program == "ssh" && c == 'o' && value.is_some_and(|o| o.trim_start().split(['=', ' ', '\t']).next().is_some_and(|k| k.eq_ignore_ascii_case("RemoteCommand"))) {
                        return false;
                    }
                    break;
                }
            }
        } else {
            destinations += 1;
        }
    }
    destinations == 1
}

/// A command line as the program says it now. One that renamed itself
/// (Node's `process.title`, which npm sets to "npm run dev") wrote the name
/// over its arguments: one word with spaces, then empty ones. Its words are
/// that name's.
#[cfg(any(unix, test))]
fn retitled(mut argv: Vec<String>) -> Vec<String> {
    let empty = argv.iter().rev().take_while(|w| w.is_empty()).count();
    argv.truncate(argv.len() - empty);
    if empty > 0 && argv.len() == 1 && argv[0].contains(' ') {
        return argv[0].split_whitespace().map(str::to_string).collect();
    }
    argv
}

/// What runs in front of a shell now, as seen at `now`.
#[cfg(unix)]
pub fn observe(pid: i32, now: i64) -> Foreground {
    let mut fg = Foreground { pid, since: now, ..Default::default() };
    let Some(argv) = argv_of(pid).map(retitled).filter(|a| !a.is_empty()) else { return fg };
    let (program, result) = classify(&argv);
    fg.program = program;
    fg.cwd = cwd_of(pid);
    // An agent comes back by its own rules, and its line may hold its task: not kept.
    let own = rules(&fg.program).is_some();
    match result {
        Ok(a) => fg.argv = Some(a),
        Err(why) => fg.why = why,
    }
    if !own {
        let mut shown = argv;
        shown[0] = base(&shown[0]).to_string();
        fg.line = join(&shown);
    }
    fg
}

impl Foreground {
    pub fn to_json(&self) -> Value {
        json!({ "program": self.program, "argv": self.argv, "line": self.line, "why": self.why, "cwd": self.cwd, "since": self.since })
    }

    pub fn from_json(v: &Value) -> Option<Foreground> {
        v.is_object().then(|| Foreground {
            pid: 0,
            program: v["program"].as_str().unwrap_or("").to_string(),
            argv: v["argv"].as_array().map(|a| a.iter().filter_map(|w| w.as_str().map(String::from)).collect()).filter(|a: &Vec<String>| !a.is_empty()),
            line: v["line"].as_str().unwrap_or("").to_string(),
            why: v["why"].as_str().unwrap_or("").to_string(),
            cwd: v["cwd"].as_str().filter(|c| !c.is_empty()).map(String::from),
            since: v["since"].as_i64().unwrap_or(0),
        })
    }
}

/// A command kept for the person to run again by hand, and why it wasn't.
pub type Held = (String, String);

pub fn held_json(held: &Option<Held>) -> Value {
    match held {
        Some((command, why)) => json!({ "command": command, "why": why }),
        None => Value::Null,
    }
}

pub fn held_from(v: &Value) -> Option<Held> {
    let command = v["command"].as_str().filter(|c| !c.is_empty())?;
    Some((command.to_string(), v["why"].as_str().unwrap_or("").to_string()))
}

/// What a shell session comes back as.
#[derive(Debug, PartialEq)]
pub struct Comeback {
    /// What the shell runs (empty: a new shell).
    pub command: String,
    pub how: &'static str,
    /// The dim line at the end of its screen.
    pub note: String,
    pub held: Option<Held>,
}

/// What a shell session comes back as, from what ran in front of it when it
/// was saved. `guarded`: what was started again last time stopped within
/// seconds, so nothing is now. `rerun`: whether a shell's programs are
/// started again at all (Settings › Agents); off, the shell comes back on its
/// own, what ran in it kept to run by hand. `conversation` gives an agent's
/// conversation.
#[allow(clippy::too_many_arguments)]
pub fn shell_comeback(fg: Option<&Foreground>, held: Option<Held>, guarded: bool, resume: bool, rerun: bool, folder_ok: &dyn Fn(&str) -> bool, conversation: &dyn Fn(&str) -> Option<String>) -> Comeback {
    let plain = |note: String, held: Option<Held>| Comeback { command: String::new(), how: "shell", note, held };
    let Some(fg) = fg else { return plain("[After a restart: a new shell]".into(), held) };
    // Not started again: said why, and kept (when it can be typed) to run by hand.
    let not = |why: &str, argv: Option<&Vec<String>>| {
        let line = if fg.line.is_empty() { argv.map(|a| join(a)).unwrap_or_default() } else { fg.line.clone() };
        let shown = if line.is_empty() { fg.program.clone() } else { line.clone() };
        let note = if shown.is_empty() { "[After a restart: a new shell]".to_string() } else { format!("[After a restart: a new shell. {shown} was not started again: {why}]") };
        let kept = (!line.is_empty() && rules(&fg.program).is_none()).then(|| (line, why.to_string())).or(held.clone());
        plain(note, kept)
    };
    let Some(argv) = &fg.argv else { return not(&fg.why, None) };
    if !rerun {
        return not(OFF, Some(argv));
    }
    if guarded {
        return not("it stopped within seconds of being started again last time", Some(argv));
    }
    if fg.cwd.as_deref().is_some_and(|c| !folder_ok(c)) {
        return not("its folder isn't there any more", Some(argv));
    }
    let (line, how, what) = match rules(&fg.program) {
        Some(_) => match conversation(&fg.program).filter(|_| resume).and_then(|c| resume_line(&fg.program, &c, &argv[1..])) {
            Some(line) => (line, "resumed", "continuing the conversation"),
            None => (join(argv), "fresh", "a new conversation"),
        },
        None => (join(argv), "shell", "running again"),
    };
    let cd = fg.cwd.as_deref().map(|c| format!("cd {} && ", quote(c))).unwrap_or_default();
    Comeback { command: format!("{cd}{line}; exec \"$SHELL\" -l"), how, note: format!("[After a restart: {what}: {line}]"), held: None }
}

/// A program's command line, from the system.
#[cfg(target_os = "linux")]
pub fn argv_of(pid: i32) -> Option<Vec<String>> {
    let raw = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
    let mut words: Vec<String> = raw.split(|b| *b == 0).map(|w| String::from_utf8_lossy(w).into_owned()).collect();
    if words.last().is_some_and(String::is_empty) {
        words.pop();
    }
    Some(words)
}

#[cfg(target_os = "linux")]
pub fn cwd_of(pid: i32) -> Option<String> {
    std::fs::read_link(format!("/proc/{pid}/cwd")).ok().map(|p| p.display().to_string())
}

/// What `sysctl` KERN_PROCARGS2 says of a process: its argument count, its
/// executable's path, then the arguments, each ended by a NUL (the
/// environment follows).
#[cfg_attr(not(any(target_os = "macos", test)), allow(dead_code))]
fn parse_procargs2(buf: &[u8]) -> Option<Vec<String>> {
    let argc = i32::from_ne_bytes(buf.get(..4)?.try_into().ok()?) as usize;
    let rest = &buf[4..];
    let rest = &rest[rest.iter().position(|b| *b == 0)?..];
    let rest = &rest[rest.iter().position(|b| *b != 0)?..];
    let args: Vec<String> = rest.split(|b| *b == 0).take(argc).map(|a| String::from_utf8_lossy(a).into_owned()).collect();
    (argc > 0 && args.len() == argc).then_some(args)
}

#[cfg(target_os = "macos")]
pub fn argv_of(pid: i32) -> Option<Vec<String>> {
    let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
    let mut size = 0usize;
    // SAFETY: sysctl with a name of three numbers, asking the size first and then reading into a buffer of that size.
    unsafe {
        if libc::sysctl(mib.as_mut_ptr(), 3, std::ptr::null_mut(), &mut size, std::ptr::null_mut(), 0) != 0 || size == 0 {
            return None;
        }
        let mut buf = vec![0u8; size];
        if libc::sysctl(mib.as_mut_ptr(), 3, buf.as_mut_ptr().cast(), &mut size, std::ptr::null_mut(), 0) != 0 {
            return None;
        }
        buf.truncate(size);
        parse_procargs2(&buf)
    }
}

#[cfg(target_os = "macos")]
pub fn cwd_of(pid: i32) -> Option<String> {
    // SAFETY: proc_pidinfo fills a buffer of the size it's given.
    unsafe {
        let mut info: libc::proc_vnodepathinfo = std::mem::zeroed();
        let size = std::mem::size_of::<libc::proc_vnodepathinfo>() as i32;
        if libc::proc_pidinfo(pid, libc::PROC_PIDVNODEPATHINFO, 0, (&mut info as *mut libc::proc_vnodepathinfo).cast(), size) != size {
            return None;
        }
        let path = std::ffi::CStr::from_ptr(info.pvi_cdir.vip_path.as_ptr().cast()).to_str().ok()?;
        (!path.is_empty()).then(|| path.to_string())
    }
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub fn argv_of(_pid: i32) -> Option<Vec<String>> {
    None
}

#[cfg(all(unix, not(any(target_os = "linux", target_os = "macos"))))]
pub fn cwd_of(_pid: i32) -> Option<String> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(line: &str) -> Vec<String> {
        words(line).unwrap()
    }

    fn flags(agent: &str, run: &str) -> Vec<String> {
        keep(agent, run).flags
    }

    #[test]
    fn a_command_line_is_split_as_a_shell_does_and_refused_when_it_isnt_plain_words() {
        assert_eq!(w(r##"claude --model opus 'fix the "login" bug' "it's \"x\"""##), ["claude", "--model", "opus", "fix the \"login\" bug", "it's \"x\""]);
        // A backslash escapes the next character in a Unix shell; in PowerShell and cmd it is only text (a path).
        #[cfg(not(windows))]
        {
            assert_eq!(w(r"claude a\ b"), ["claude", "a b"]);
            assert_eq!(words("claude a\\"), None);
        }
        #[cfg(windows)]
        assert_eq!(w(r"claude a\ b"), ["claude", "a\\", "b"]);
        assert_eq!(w("claude ''"), ["claude", ""]);
        for line in ["claude; rm x", "claude | tee", "claude && x", "claude > f", "claude < f", "claude `x`", "claude $(x)", "claude $HOME", "claude \"$HOME\"", "claude\nls", "FOO=1 claude", "claude 'open"] {
            assert_eq!(words(line), None, "{line}");
        }
        // Operators and dollars inside single quotes are only text; `=` in a flag isn't an assignment.
        assert_eq!(w("claude 'a; b | $c' --model=x"), ["claude", "a; b | $c", "--model=x"]);
    }

    #[test]
    fn words_are_quoted_so_a_shell_reads_them_back_the_same() {
        assert_eq!(quote("opus-4.1/x:y=z,a@b+c"), "opus-4.1/x:y=z,a@b+c");
        assert_eq!(quote(""), "''");
        assert_eq!(quote("a b"), "'a b'");
        // A single quote inside single quotes: closed, escaped and opened again in sh; doubled in PowerShell.
        assert_eq!(quote("it's"), if cfg!(windows) { "'it''s'" } else { "'it'\\''s'" });
        for word in ["a b", "it's $HOME `x`; y", "", "\"q\""] {
            assert_eq!(w(&quote(word)), [word]);
        }
    }

    #[test]
    fn claude_keeps_its_flags_and_drops_the_task_and_what_picks_a_conversation() {
        let run = "claude --model opus --permission-mode=plan --system-prompt 'be rude' --resume abc -c --fork-session --verbose --add-dir ../x 'fix the login bug'";
        assert_eq!(flags("claude", run), ["--model", "opus", "--permission-mode", "plan", "--verbose", "--add-dir", "../x"]);
        assert_eq!(keep("claude", "claude 'hello'"), Keep::default());
        // Meant to end: not continued.
        for run in ["claude -p 'x'", "claude --model opus --print x", "claude --bg"] {
            assert!(keep("claude", run).refused.is_some(), "{run}");
            assert!(keep("claude", run).flags.is_empty());
        }
        assert_eq!(keep("claude", "claude -p x").refused.as_deref(), Some(ONCE));
        // Not its own command line.
        assert_eq!(keep("claude", "env X=1 claude --model opus"), Keep::default());
        assert_eq!(keep("claude", "sandbox-exec -f p claude --model opus"), Keep::default());
        assert_eq!(keep("claude", "/opt/bin/claude --model opus").flags, ["--model", "opus"]);
        assert_eq!(keep("claude", "claude --model opus; ls"), Keep::default());
    }

    #[test]
    fn a_kept_flag_comes_back_only_when_the_original_line_had_it() {
        assert!(flags("claude", "claude --model opus").iter().all(|f| f != "--dangerously-skip-permissions"));
        assert_eq!(flags("claude", "claude --dangerously-skip-permissions"), ["--dangerously-skip-permissions"]);
        // A value that looks like a flag is a value of the one before; nothing is added.
        assert_eq!(flags("claude", "claude --model"), Vec::<String>::new());
        assert_eq!(flags("claude", "claude --verbose=false"), Vec::<String>::new());
        assert_eq!(resume_line("claude", "abc-1", &flags("claude", "claude --model opus")).unwrap(), "claude --model opus --resume abc-1");
    }

    #[test]
    fn codex_keeps_what_its_resume_accepts_and_resumes_with_them() {
        let k = keep("codex", "codex -m gpt-5 --sandbox=workspace-write -c 'model_reasoning_effort=\"high\"' --cd /x --search 'do the task'");
        assert_eq!(k.flags, ["-m", "gpt-5", "--sandbox", "workspace-write", "-c", "model_reasoning_effort=\"high\"", "--search"]);
        assert_eq!(resume_line("codex", "019a_ff", &k.flags[..2]).unwrap(), "codex resume -m gpt-5 019a_ff");
        assert_eq!(keep("codex", "codex exec 'x'").refused.as_deref(), Some(JOB));
        assert!(keep("codex", "codex 'exec the plan'").refused.is_none());
        assert_eq!(with_flags("codex", "codex", &k.flags[..2]), "codex -m gpt-5");
    }

    #[test]
    fn copilot_qwen_and_kimi_keep_only_their_model_and_approval_flags() {
        assert_eq!(flags("copilot", "copilot --model gpt-5 --allow-all-tools --log-level debug 'task'"), ["--model", "gpt-5", "--allow-all-tools"]);
        assert_eq!(flags("qwen", "qwen -m qwen3 --approval-mode yolo --debug 'task'"), ["-m", "qwen3", "--approval-mode", "yolo"]);
        assert_eq!(flags("kimi", "kimi --model k2 --yolo --thinking 'task'"), ["--model", "k2", "--yolo"]);
        assert!(keep("qwen", "qwen -p 'x'").refused.is_some());
        assert_eq!(resume_line("copilot", "320d-1", &["--model".into(), "gpt-5".into()]).unwrap(), "copilot --model gpt-5 --resume=320d-1");
        assert_eq!(resume_line("kimi", "session_1", &[]).unwrap(), "kimi  --session session_1".replace("  ", " "));
        assert_eq!(resume_line("claude", "x; rm -rf ~", &[]), None);
        assert_eq!(resume_line("opencode", "abc", &[]), None);
    }

    #[test]
    fn every_agent_has_its_rules_in_one_table() {
        for agent in ["claude", "codex", "copilot", "qwen", "kimi"] {
            let r = rules(agent).unwrap();
            assert!(r.resume.starts_with(agent) && r.resume.contains("{keep}") && r.resume.contains("{id}"), "{agent}");
            // Nothing that could hold private text or pick a conversation is kept.
            assert!(!r.keep.iter().any(|(f, _)| f.contains("prompt") || f.contains("resume") || f.contains("session") || f.contains("continue")), "{agent}");
        }
    }

    #[test]
    fn what_ran_in_a_shell_is_started_again_only_when_its_on_the_list() {
        let c = |line: &str| classify(&w(line)).1;
        assert_eq!(c("ssh -i key host"), Ok(w("ssh -i key host")));
        assert_eq!(c("mosh host"), Ok(w("mosh host")));
        // ssh and mosh: a login to one machine comes back, a command run there never does.
        for line in ["ssh host", "ssh -p 2222 host", "ssh -p2222 -l me host", "ssh -N -L 8080:x:80 host", "ssh -tt -J jump host", "ssh -o ServerAliveInterval=30 -oProxyJump=jump host", "mosh --ssh=ssh -p 22 host", "mosh -p 60001 host"] {
            assert_eq!(c(line), Ok(w(line)), "{line}");
        }
        for line in ["ssh host deploy.sh", "ssh host rm -rf x", "ssh -t host sudo reboot", "ssh -p 2222 host ls", "ssh -O exit host", "ssh -o RemoteCommand=make\\ deploy host", "ssh -oRemoteCommand=ls host", "ssh -o 'remotecommand ls' host", "ssh -t -o RemoteCommand=top host", "ssh", "mosh host -- top", "mosh host htop"] {
            assert_eq!(c(line), Err("it ran a command on the other machine".to_string()), "{line}");
        }
        assert_eq!(c("tail -f /var/log/x"), Ok(w("tail -f /var/log/x")));
        assert_eq!(c("tail -F x"), Ok(w("tail -F x")));
        assert_eq!(c("tail --follow=name x"), Ok(w("tail --follow=name x")));
        assert!(c("tail -n 5 x").is_err());
        assert_eq!(c("htop"), Ok(w("htop")));
        assert_eq!(c("npm run dev"), Ok(w("npm run dev")));
        assert_eq!(c("npm run dev:api -- --port 1"), Ok(w("npm run dev:api -- --port 1")));
        assert_eq!(c("pnpm dev"), Ok(w("pnpm dev")));
        assert_eq!(c("yarn start"), Ok(w("yarn start")));
        // The script a package tool is run as.
        assert_eq!(classify(&w("node /usr/lib/node_modules/npm/bin/npm run dev")).1, Ok(w("npm run dev")));
        // npm renames itself: its arguments read back as "npm run dev" and empty words (Linux and macOS alike).
        let renamed = |title: &str, empty: usize| retitled(std::iter::once(title.to_string()).chain(std::iter::repeat_n(String::new(), empty)).collect());
        assert_eq!(classify(&renamed("npm run dev", 57)).1, Ok(w("npm run dev")));
        assert_eq!(classify(&renamed("npm run deploy", 3)).1.map_err(|_| ()), Err(()));
        assert_eq!(join(&renamed("npm run dev", 3)), "npm run dev");
        // A name with spaces that wasn't written over anything stays one word.
        assert_eq!(retitled(vec!["/Applications/My App.app/Contents/MacOS/x".into()]), vec!["/Applications/My App.app/Contents/MacOS/x".to_string()]);
        assert_eq!(retitled(w("tail -f x")), w("tail -f x"));
        for line in ["npm run", "npm run deploy", "npm run build", "npm install", "npm publish", "make", "less x", "man ls", "env X=1 claude", "sudo ssh host", "nohup npm run dev", "bash deploy.sh", "node server.js", "sandbox-exec -f p claude"] {
            assert!(c(line).is_err(), "{line}");
        }
        // An agent comes back as itself, with its flags and without its task.
        assert_eq!(c("claude --model opus 'fix the bug'"), Ok(w("claude --model opus")));
        assert_eq!(classify(&w("/usr/local/bin/claude -p x")).1, Err(ONCE.to_string()));
    }

    #[test]
    fn a_shell_comes_back_running_what_was_in_front_and_says_so() {
        let fg = |line: &str, cwd: Option<&str>| {
            let (program, result) = classify(&w(line));
            let own = rules(&program).is_some();
            let (argv, why) = match result {
                Ok(a) => (Some(a), String::new()),
                Err(w) => (None, w),
            };
            Foreground { program, argv, why, line: if own { String::new() } else { line.to_string() }, cwd: cwd.map(String::from), ..Default::default() }
        };
        let (any, none) = (&|_: &str| true, &|_: &str| None);
        let back = |fg: &Foreground, guarded: bool, convo: &dyn Fn(&str) -> Option<String>, ok: &dyn Fn(&str) -> bool| shell_comeback(Some(fg), None, guarded, true, true, ok, convo);
        let c = back(&fg("npm run dev", Some("/srv/app")), false, none, any);
        assert_eq!(c.command, "cd /srv/app && npm run dev; exec \"$SHELL\" -l");
        assert_eq!((c.how, c.note.as_str(), c.held), ("shell", "[After a restart: running again: npm run dev]", None));
        // Not on the list: a new shell, said why, kept to run by hand.
        let c = back(&fg("npm run deploy", None), false, none, any);
        assert_eq!((c.command.as_str(), c.how), ("", "shell"));
        assert_eq!(c.held, Some(("npm run deploy".to_string(), "only its dev, start, serve and watch commands are started again by themselves".to_string())));
        assert!(c.note.contains("npm run deploy was not started again: only its dev"), "{}", c.note);
        // Stopped within seconds last time, or its folder is gone.
        let c = back(&fg("ssh host", None), true, none, any);
        assert!(c.command.is_empty() && c.note.contains("stopped within seconds"), "{}", c.note);
        assert_eq!(c.held.unwrap().0, "ssh host");
        let c = back(&fg("ssh host", Some("/gone")), false, none, &|_| false);
        assert!(c.command.is_empty() && c.note.contains("folder isn't there"), "{}", c.note);
        // An agent continues its conversation with its flags when it's known.
        let agent = fg("claude --model opus 'task'", None);
        let c = back(&agent, false, &|a| (a == "claude").then(|| "abc-1".to_string()), any);
        assert_eq!((c.how, c.command.as_str()), ("resumed", "claude --model opus --resume abc-1; exec \"$SHELL\" -l"));
        assert_eq!(c.note, "[After a restart: continuing the conversation: claude --model opus --resume abc-1]");
        let c = back(&agent, false, none, any);
        assert_eq!((c.how, c.note.as_str()), ("fresh", "[After a restart: a new conversation: claude --model opus]"));
        // Meant to end (an agent's -p): not started, and not offered either.
        let c = back(&fg("claude -p x", None), false, none, any);
        assert!(c.command.is_empty() && c.held.is_none() && c.note.contains("answer once and stop"), "{}", c.note);
        assert_eq!(shell_comeback(None, None, false, true, true, any, none).note, "[After a restart: a new shell]");
        // Turned off in Settings: nothing is started again, an agent neither; what it can be is kept to run by hand.
        for line in ["npm run dev", "ssh host", "tail -f x"] {
            let c = shell_comeback(Some(&fg(line, None)), None, false, true, false, any, none);
            assert_eq!((c.command.as_str(), c.how), ("", "shell"), "{line}");
            assert_eq!(c.held, Some((line.to_string(), OFF.to_string())), "{line}");
            assert!(c.note.contains("was not started again: starting what ran in a shell again is off"), "{}", c.note);
        }
        let c = shell_comeback(Some(&agent), None, false, true, false, any, &|_| Some("abc-1".to_string()));
        assert!(c.command.is_empty() && c.held.is_none(), "{c:?}");
    }

    #[test]
    fn what_is_saved_of_a_foreground_reads_back() {
        let fg = Foreground { pid: 9, program: "ssh".into(), argv: Some(w("ssh host")), line: "ssh host".into(), why: String::new(), cwd: Some("/srv".into()), since: 5 };
        assert_eq!(Foreground::from_json(&fg.to_json()), Some(Foreground { pid: 0, ..fg }));
        assert_eq!(Foreground::from_json(&Value::Null), None);
        let held = Some(("make".to_string(), "why".to_string()));
        assert_eq!(held_from(&held_json(&held)), held);
        assert_eq!(held_from(&held_json(&None)), None);
    }

    #[test]
    fn a_process_arguments_are_read_from_the_systems_layout() {
        let mut buf = 3i32.to_ne_bytes().to_vec();
        buf.extend(b"/usr/bin/tail\0\0\0tail\0-f\0\0x y\0PATH=/bin\0");
        assert_eq!(parse_procargs2(&buf), Some(vec!["tail".to_string(), "-f".to_string(), String::new()]));
        buf[..4].copy_from_slice(&4i32.to_ne_bytes());
        assert_eq!(parse_procargs2(&buf).map(|a| a.len()), Some(4));
        assert_eq!(parse_procargs2(&[1, 0]), None);
    }

    /// Against a real process (macOS: sysctl KERN_PROCARGS2; Linux: /proc).
    #[cfg(all(unix, any(target_os = "linux", target_os = "macos")))]
    #[test]
    fn a_running_programs_arguments_and_folder_are_read() {
        let dir = std::env::temp_dir().canonicalize().unwrap();
        let mut child = std::process::Command::new("sleep").arg("30").current_dir(&dir).spawn().unwrap();
        let pid = child.id() as i32;
        // Linux shows no arguments for a moment between the program starting and its image being set up.
        let mut argv = argv_of(pid);
        for _ in 0..100 {
            if argv.as_ref().is_some_and(|a| !a.is_empty()) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            argv = argv_of(pid);
        }
        let (cwd, seen) = (cwd_of(pid), observe(pid, 7));
        let _ = child.kill();
        let _ = child.wait();
        assert_eq!(argv, Some(vec!["sleep".to_string(), "30".to_string()]));
        assert_eq!(cwd.map(std::path::PathBuf::from).and_then(|p| p.canonicalize().ok()), Some(dir));
        assert_eq!((seen.program.as_str(), seen.line.as_str(), seen.since, seen.argv), ("sleep", "sleep 30", 7, None));
    }
}
