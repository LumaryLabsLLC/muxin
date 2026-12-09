//! Machine checks. A small read-only script runs on each machine (directly for
//! `host = "local"`, otherwise over the system `ssh`, so ~/.ssh/config, keys and
//! agents all just work) and reports resource usage plus installed runners.

use std::process::Stdio;
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

use crate::config::MachineSpec;

const PROBE_SH: &str = include_str!("scripts/probe.sh");
const PROBE_PS1: &str = include_str!("scripts/probe.ps1");
const TIMEOUT: Duration = Duration::from_secs(45);
/// `-Command -` runs stdin line by line and breaks multi-line blocks; read it whole instead.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Shell {
    Sh,
    Powershell,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProbeResult {
    pub checked_at: DateTime<Utc>,
    pub duration_ms: u64,
    pub ok: bool,
    pub error: Option<String>,
    pub shell: Option<Shell>,
    pub hostname: Option<String>,
    pub os: Option<String>,
    pub arch: Option<String>,
    pub os_version: Option<String>,
    /// "laptop" | "desktop", when the machine says.
    #[serde(default)]
    pub form_factor: Option<String>,
    /// Whether it has a graphical session to show (Linux: an X server). None: not said.
    #[serde(default)]
    pub desktop: Option<bool>,
    pub cores: Option<u32>,
    pub cpu_pct: Option<f64>,
    pub mem_total: Option<u64>,
    pub mem_used: Option<u64>,
    pub disk_total: Option<u64>,
    /// Free right now (`df`).
    pub disk_free: Option<u64>,
    /// On a Mac, what Finder calls available: `disk_free` plus what macOS
    /// clears by itself when the space is needed (caches, local snapshots,
    /// purgeable files). None elsewhere.
    pub disk_available: Option<u64>,
    pub disk_path: Option<String>,
    pub uptime_sec: Option<u64>,
    pub load: Vec<f64>,
    pub runners: Vec<ProbedRunner>,
    /// Docker server version when the machine's user can talk to the daemon.
    pub docker: Option<String>,
    /// Why Docker is installed but unusable (e.g. "permission denied").
    pub docker_error: Option<String>,
    /// Linux only: "root" | "passwordless" | "password" — whether services can be installed.
    pub sudo: Option<String>,
    /// The last time a check reached the machine (this one, when it did).
    pub last_seen_at: Option<DateTime<Utc>>,
    /// The network card it's reached by: its address (to wake the machine
    /// with), and its IPv4 address and broadcast. Kept while it's offline.
    #[serde(default)]
    pub mac: Option<String>,
    #[serde(default)]
    pub lan_ip: Option<String>,
    #[serde(default)]
    pub lan_broadcast: Option<String>,
    /// Linux: updates want a reboot (/var/run/reboot-required).
    #[serde(default)]
    pub reboot_required: bool,
    /// Linux: systemd services that failed (the first few).
    #[serde(default)]
    pub failed_units: Vec<String>,
    /// What it runs in when it's virtual ("kvm", "qemu", "vmware", "docker",
    /// "apple", ...): a VM or a container. None: real hardware, or not said.
    #[serde(default)]
    pub virt: Option<String>,
    /// Its Docker containers that publish ports, running or not.
    #[serde(default)]
    pub published: Vec<PublishedContainer>,
    /// Where ssh really goes for it, from ~/.ssh/config.
    #[serde(default)]
    pub route: Option<SshRoute>,
    /// Linux: it has /dev/kvm, so it can run VMs (Windows in Docker, say).
    #[serde(default)]
    pub kvm: bool,
    /// The account the machine turned away before asking for its password,
    /// after the key wasn't accepted for one ssh guessed: there's no such
    /// account there, or ssh there doesn't let it in.
    #[serde(default)]
    pub refused_user: Option<String>,
    /// The key the machine accepted and ssh couldn't sign in with: it has a
    /// passphrase, and no ssh agent ssh can reach holds it.
    #[serde(default)]
    pub locked_key: Option<String>,
    /// Its ssh server's software as it names itself ("OpenSSH_for_Windows_9.5"),
    /// from a sign-in that failed: how a Windows PC never reached yet tells.
    #[serde(default)]
    pub ssh_server: Option<String>,
    /// It's asleep (its agent said so, or the check found it in a dark wake:
    /// awake for a moment, its display off). Not `ok`: Muxin leaves it alone.
    #[serde(default)]
    pub asleep: bool,
    /// The connection its agent says it woke on: the end of it at the app
    /// that stays open (see fleet::quiet). None: nobody is told, so only a
    /// check finds it awake.
    #[serde(default)]
    pub wake_notice: Option<String>,
    /// Asleep with its lid closed (a laptop).
    #[serde(default)]
    pub lid_closed: bool,
}

/// A Docker container that publishes ports on its machine.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PublishedContainer {
    pub name: String,
    /// Docker's state: "running" | "exited" | "created" | "paused" | ...
    pub state: String,
    pub image: String,
    pub ports: Vec<PublishedPort>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PublishedPort {
    /// The machine's address it listens on ("" or "0.0.0.0": all of them).
    pub host_ip: String,
    pub host_port: u16,
    /// Inside the container: "22/tcp".
    pub target: String,
}

/// Where ssh goes for a machine: through a jump host (`ProxyJump`, its last
/// hop), and the address and port at the end. And as whom: the account it
/// signs in as there (its config's User, else this computer's login name).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SshRoute {
    pub jump: Option<String>,
    pub hostname: String,
    pub port: u16,
    pub user: Option<String>,
}

impl ProbeResult {
    /// A failed check keeps what describes the machine itself (its shell, OS,
    /// name) and when it was last reached, from the check before.
    pub fn after(mut self, previous: Option<&ProbeResult>) -> ProbeResult {
        if self.ok {
            self.last_seen_at = Some(self.checked_at);
            return self;
        }
        if let Some(p) = previous {
            self.last_seen_at = if p.ok { Some(p.checked_at) } else { p.last_seen_at };
            self.shell = self.shell.or(p.shell);
            self.hostname = self.hostname.take().or_else(|| p.hostname.clone());
            self.os = self.os.take().or_else(|| p.os.clone());
            self.arch = self.arch.take().or_else(|| p.arch.clone());
            self.os_version = self.os_version.take().or_else(|| p.os_version.clone());
            self.form_factor = self.form_factor.take().or_else(|| p.form_factor.clone());
            // How to wake it, from when it was on.
            self.mac = self.mac.take().or_else(|| p.mac.clone());
            self.lan_ip = self.lan_ip.take().or_else(|| p.lan_ip.clone());
            self.lan_broadcast = self.lan_broadcast.take().or_else(|| p.lan_broadcast.clone());
            self.virt = self.virt.take().or_else(|| p.virt.clone());
            // Its containers as last seen, to explain the machines in them.
            if self.published.is_empty() {
                self.published = p.published.clone();
            }
            self.route = self.route.take().or_else(|| p.route.clone());
            if !self.ok {
                self.desktop = self.desktop.or(p.desktop);
            }
            // Asleep, and this look got no answer (it wakes more slowly than
            // the look waits, or its name isn't answered in its sleep): it's
            // still asleep, not gone, and what it promised stands. One that
            // answered and turned this computer away is something else.
            let turned_away = self.locked_key.is_some() || matches!(crate::fleet::build::unreachable_kind(self.error.as_deref().unwrap_or("")), "auth" | "host-key");
            if p.asleep && !self.asleep && !turned_away {
                self.asleep = true;
                self.wake_notice = p.wake_notice.clone();
                self.lid_closed = p.lid_closed;
            }
        }
        self
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ProbedRunner {
    pub dir: String,
    /// agentName from .runner; falls back to the folder name.
    pub name: String,
    /// gitHubUrl from .runner, e.g. https://github.com/acme or https://github.com/acme/api
    pub url: Option<String>,
    pub version: Option<String>,
    pub service: Option<String>,
    pub service_state: Option<String>,
    pub listener_pid: Option<u32>,
    pub worker_pid: Option<u32>,
    /// Set when the runner lives in a Docker container (`dir` is then `docker://<container>`).
    pub container: Option<String>,
    pub image: Option<String>,
    /// Docker's state: "running" | "exited" | "restarting" | "created" | "paused" | "dead"
    pub container_state: Option<String>,
    /// How many times Docker restarted it (a climbing count means it's crash-looping).
    pub restarts: Option<u32>,
}

/// "name|state|image|127.0.0.1:2222->22/tcp :::8080->80/tcp ..." from the probe.
fn parse_published(value: &str) -> Option<PublishedContainer> {
    let mut parts = value.splitn(4, '|');
    let (name, state, image, ports) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    let ports: Vec<PublishedPort> = ports
        .split_whitespace()
        .filter_map(|p| {
            let (host, target) = p.split_once("->")?;
            let (ip, port) = host.rsplit_once(':')?;
            Some(PublishedPort { host_ip: ip.to_string(), host_port: port.parse().ok()?, target: target.to_string() })
        })
        .collect();
    (!name.is_empty() && !ports.is_empty()).then(|| PublishedContainer { name: name.into(), state: state.into(), image: image.into(), ports })
}

/// The `dir` of a runner that lives in a container.
pub fn container_dir(container: &str) -> String {
    format!("docker://{container}")
}

/// What a check of a machine that's asleep says, word for word.
pub const ASLEEP: &str = "Asleep";

impl ProbeResult {
    pub fn failed(started: Instant, error: impl Into<String>) -> ProbeResult {
        ProbeResult {
            checked_at: Utc::now(),
            duration_ms: started.elapsed().as_millis() as u64,
            ok: false,
            error: Some(error.into()),
            ..Default::default()
        }
    }

    /// The machine is asleep, as its agent said (`told`) or now does.
    pub fn asleep(started: Instant, told: &crate::fleet::asleep::Told) -> ProbeResult {
        ProbeResult { asleep: true, wake_notice: told.notice.clone(), lid_closed: told.lid_closed, ..ProbeResult::failed(started, ASLEEP) }
    }
}

/// Checks one machine. Never fails: problems are reported in `ProbeResult::error`.
pub async fn probe(spec: &MachineSpec, remembered: Option<Shell>) -> ProbeResult {
    let mut r = check(spec, remembered).await;
    // ssh's route and sign-in only matter where ssh runs (not an iPad).
    if spec.is_checkable() && !spec.is_local() && !cfg!(target_os = "ios") {
        r.route = ssh_route(spec).await;
        let log = sign_in_log(spec, &r).await;
        r.ssh_server = log.as_deref().and_then(server_software);
        r.locked_key = match log.as_deref() {
            Some(log) => locked_key(log).await,
            None => None,
        };
        // A machine that accepted the key has the account, too.
        if r.locked_key.is_none() {
            r.refused_user = refused_user(spec, &r).await;
        }
    }
    r
}

/// What `ssh -v` says signing in to a machine that turned ssh away: asked
/// once, after that failure, for the key it accepted and its server's name.
async fn sign_in_log(spec: &MachineSpec, r: &ProbeResult) -> Option<String> {
    if crate::fleet::build::unreachable_kind(r.error.as_deref()?) != "auth" {
        return None;
    }
    let mut cmd = Command::new("ssh");
    // ssh keeps the first value it's given for an option.
    cmd.args(["-v", "-o", "ControlPath=none"]).args(ssh_args(spec)).arg("true");
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true);
    let out = tokio::time::timeout(Duration::from_secs(15), cmd.output()).await.ok()?.ok()?;
    Some(String::from_utf8_lossy(&out.stderr).into_owned())
}

/// The key a machine already has but ssh couldn't use, when it has a
/// passphrase: ssh in BatchMode can only use one through an agent, and says
/// just "Permission denied" without one.
async fn locked_key(log: &str) -> Option<String> {
    let key = accepted_key(log)?;
    has_passphrase(&key).await.then_some(key)
}

/// The server's software from `ssh -v`'s "Remote protocol version 2.0, remote
/// software version OpenSSH_for_Windows_9.5": the last one said, the
/// machine's own behind any jump host.
fn server_software(log: &str) -> Option<String> {
    log.lines().filter_map(|l| l.split_once("remote software version ").map(|(_, v)| v.trim().to_string())).filter(|v| !v.is_empty()).last()
}

/// Whether a machine runs Windows, as far as is known: its last check that
/// got in, its settings, or the name its ssh server gave when it turned ssh away.
pub fn is_windows(spec: &MachineSpec, p: Option<&ProbeResult>) -> bool {
    p.and_then(|p| p.os.as_deref()).is_some_and(|os| os.eq_ignore_ascii_case("windows"))
        || spec.platform.as_deref().is_some_and(|pl| pl.to_ascii_lowercase().starts_with("windows"))
        || p.and_then(|p| p.ssh_server.as_deref()).is_some_and(|s| s.contains("Windows"))
}

/// The key `ssh -v` last saw a server accept, from a line like "debug1: Server
/// accepts key: /home/a/.ssh/id_ed25519 ED25519 SHA256:abc explicit", unless
/// it then got in: that was a jump host's, and the machine behind it refused.
fn accepted_key(log: &str) -> Option<String> {
    let mut key = None;
    for line in log.lines() {
        if let Some((_, rest)) = line.split_once("Server accepts key: ") {
            // The name may have spaces: it's all that's before the type and fingerprint.
            let words: Vec<&str> = rest.split(' ').collect();
            let fingerprint = words.iter().position(|w| w.starts_with("SHA256:") || w.starts_with("MD5:"));
            key = fingerprint.filter(|&at| at >= 2).map(|at| words[..at - 1].join(" "));
        } else if line.contains("Authenticated to ") {
            key = None;
        }
    }
    key
}

/// Whether a private key file needs a passphrase: ssh-keygen says so, without
/// asking, when it's given an empty one. A key in an agent isn't a file: no.
async fn has_passphrase(key: &str) -> bool {
    let mut cmd = Command::new("ssh-keygen");
    cmd.args(["-y", "-P", "", "-f", key]).stdin(Stdio::null()).kill_on_drop(true);
    match tokio::time::timeout(Duration::from_secs(5), cmd.output()).await {
        Ok(Ok(out)) => !out.status.success() && String::from_utf8_lossy(&out.stderr).contains("passphrase"),
        _ => false,
    }
}

/// The account a machine turns away, when its key wasn't accepted for one
/// ssh guessed (the host names none). Asked once, after that failure, and
/// only of a machine that offers keyboard-interactive sign-in: see `turns_away`.
async fn refused_user(spec: &MachineSpec, r: &ProbeResult) -> Option<String> {
    let error = r.error.as_deref()?;
    if names_user(spec) || crate::fleet::build::unreachable_kind(error) != "auth" || !error.contains("keyboard-interactive") {
        return None;
    }
    let user = ssh_user(spec, Some(r))?;
    turns_away(spec).await.then_some(user)
}

/// Whether the machine's host or settings say which account to sign in as.
fn names_user(spec: &MachineSpec) -> bool {
    spec.host.contains('@') || spec.user.as_deref().is_some_and(|u| !u.is_empty())
}

/// The account ssh signs in to a machine as: the one its host or settings
/// name, else ssh's config's (from the last check), else the one its error
/// names, else this computer's login name.
pub fn ssh_user(spec: &MachineSpec, p: Option<&ProbeResult>) -> Option<String> {
    let named = spec.host.trim().rsplit_once('@').map(|(u, _)| u.to_string()).or_else(|| spec.user.clone());
    named
        .or_else(|| p.and_then(|p| p.route.as_ref()?.user.clone()))
        .or_else(|| p.and_then(|p| signed_in_as(p.error.as_deref()?)))
        .or_else(|| std::env::var("USER").or_else(|_| std::env::var("LOGNAME")).ok())
        .filter(|u| !u.is_empty())
}

/// Who ssh signed in as, from its "adib@box.local: Permission denied (...)"
/// (after a known-hosts warning, say: a check's error is one line).
fn signed_in_as(error: &str) -> Option<String> {
    error
        .lines()
        .find_map(|l| l.split_once(": Permission denied"))
        .and_then(|(who, _)| who.split_whitespace().last()?.rsplit_once('@'))
        .map(|(u, _)| u.to_string())
        .filter(|u| !u.is_empty())
}

/// The command that gives a machine this computer's public key (like
/// "~/.ssh/id_ed25519.pub"; ssh-copy-id's own pick without one), signed in as
/// `user` when the host names no one: ssh-copy-id alone guesses this
/// computer's login name, which may not be an account there.
pub fn copy_id_command(spec: &MachineSpec, user: Option<&str>, key: Option<&str>) -> String {
    let key = key.map(|k| format!(" -i {k}")).unwrap_or_default();
    let port = spec.port.map(|p| format!(" -p {p}")).unwrap_or_default();
    format!("ssh-copy-id{key}{port} {}", ssh_target(spec, user))
}

/// The same for a Windows PC, where ssh-copy-id can't work: it runs sh there,
/// which Windows doesn't have, and an administrator's keys aren't read from
/// the file it writes. The key goes over stdin to PowerShell, which puts it
/// where WINDOWS_KEYS says. ssh asks for the password on the terminal.
pub fn windows_copy_id_command(spec: &MachineSpec, user: Option<&str>, key: Option<&str>) -> String {
    let key = key.map(str::to_string).or_else(default_ssh_key).unwrap_or_else(|| "~/.ssh/id_ed25519.pub".into());
    let port = spec.port.map(|p| format!(" -p {p}")).unwrap_or_default();
    format!("cat {key} | ssh{port} {} {}", ssh_target(spec, user), encoded_powershell(&windows_take_key()))
}

/// The command for a machine: Windows' or ssh-copy-id.
pub fn key_setup_command(spec: &MachineSpec, p: Option<&ProbeResult>, user: Option<&str>, key: Option<&str>) -> String {
    if is_windows(spec, p) { windows_copy_id_command(spec, user, key) } else { copy_id_command(spec, user, key) }
}

/// Who ssh signs in as at a machine: its host, with `user` when it names no one.
fn ssh_target(spec: &MachineSpec, user: Option<&str>) -> String {
    let host = spec.host.trim();
    match user.filter(|u| !u.is_empty()) {
        Some(u) if !host.contains('@') => format!("{u}@{host}"),
        _ => host.to_string(),
    }
}

/// Where a Windows account's keys go, in `$f`: an administrator's (`$admin`)
/// in C:\ProgramData\ssh\administrators_authorized_keys, readable only by
/// Administrators and SYSTEM, as Windows' OpenSSH reads them; anyone else's
/// in their own .ssh\authorized_keys.
pub(crate) const WINDOWS_KEYS: &str = "$admin = ([Security.Principal.WindowsPrincipal][Security.Principal.WindowsIdentity]::GetCurrent()).IsInRole([Security.Principal.WindowsBuiltInRole]::Administrator)\n\
     if ($admin) { $f = Join-Path $env:ProgramData 'ssh\\administrators_authorized_keys' } else { $d = Join-Path $env:USERPROFILE '.ssh'; New-Item -ItemType Directory -Force $d | Out-Null; $f = Join-Path $d 'authorized_keys' }\n";

/// Takes the public key on stdin's first line (only that line is read:
/// Windows' OpenSSH doesn't always pass on the end of stdin) and adds it
/// where WINDOWS_KEYS says, unless it's there. Written whole, line by line,
/// and Administrators and SYSTEM by their SIDs, as `fleet::ssh::authorize` does.
fn windows_take_key() -> String {
    format!(
        "$ErrorActionPreference = 'Stop'\n$ProgressPreference = 'SilentlyContinue'\n\
         $line = (New-Object IO.StreamReader -ArgumentList ([Console]::OpenStandardInput())).ReadLine()\n\
         if (-not $line) {{ throw 'No key came in: check the key file.' }}\n\
         $line = $line.Trim()\n{WINDOWS_KEYS}\
         $key = ($line -split ' ')[0..1] -join ' '\n\
         $have = @(if (Test-Path $f) {{ Get-Content $f }})\n\
         if (-not ($have | Where-Object {{ $_.StartsWith($key) }})) {{ Set-Content -Path $f -Value ($have + $line) -Encoding ascii }}\n\
         if ($admin) {{ icacls $f /inheritance:r /grant '*S-1-5-32-544:F' /grant '*S-1-5-18:F' | Out-Null; if ($LASTEXITCODE -ne 0) {{ throw \"icacls couldn't limit $f to Administrators and SYSTEM\" }} }}\n\
         \"Your key is in $f. Check again in Muxin.\"\n"
    )
}

/// A PowerShell script as one command line, whatever shell sshd starts.
fn encoded_powershell(script: &str) -> String {
    use base64::Engine as _;
    let utf16: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    format!("powershell -NoProfile -NonInteractive -EncodedCommand {}", base64::engine::general_purpose::STANDARD.encode(utf16))
}

/// Whether the machine closes the connection for ssh's account before it
/// asks for a password: it has no such account, or doesn't let it in (a Mac's
/// Remote Login can allow only some users). A password sign-in can't tell:
/// servers ask for one even for accounts they don't have. Keyboard-interactive
/// on a Mac says no first. ssh is stopped at the prompt when there is one, so
/// nothing is ever typed or sent.
#[cfg(unix)]
async fn turns_away(spec: &MachineSpec) -> bool {
    let Some(askpass) = askpass_stop() else { return false };
    let mut cmd = Command::new("ssh");
    // ssh keeps the first value it's given for an option: these go before
    // ssh_args' BatchMode=yes, which turns keyboard-interactive off.
    cmd.args([
        "-o", "BatchMode=no",
        "-o", "PreferredAuthentications=keyboard-interactive",
        "-o", "KbdInteractiveAuthentication=yes",
        "-o", "PubkeyAuthentication=no",
        "-o", "NumberOfPasswordPrompts=1",
        "-o", "ControlPath=none",
    ]);
    cmd.args(ssh_args(spec)).arg("true");
    cmd.env("SSH_ASKPASS", askpass).env("SSH_ASKPASS_REQUIRE", "force");
    cmd.stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped()).kill_on_drop(true);
    // Without the terminal Muxin may have been started from: an older ssh
    // would ask there instead of through SSH_ASKPASS.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    match tokio::time::timeout(Duration::from_secs(15), cmd.output()).await {
        Ok(Ok(out)) => closed_before_asking(&String::from_utf8_lossy(&out.stderr)),
        _ => false,
    }
}

#[cfg(not(unix))]
async fn turns_away(_spec: &MachineSpec) -> bool {
    false
}

/// What `turns_away` gives ssh as SSH_ASKPASS: it says ssh asked (ASKED, on
/// ssh's stderr) and ends ssh, its parent, before an answer goes out. An
/// askpass that only fails would have ssh send an empty one.
#[cfg(unix)]
const ASKPASS_STOP: &str = "#!/bin/sh\necho \"muxin: asked: $1\" >&2\nkill -TERM \"$PPID\"\nexit 1\n";
#[cfg_attr(not(unix), allow(dead_code))]
const ASKED: &str = "muxin: asked:";

/// ASKPASS_STOP as a file to run, in this user's cache folder.
#[cfg(unix)]
fn askpass_stop() -> Option<std::path::PathBuf> {
    static PATH: std::sync::OnceLock<Option<std::path::PathBuf>> = std::sync::OnceLock::new();
    PATH.get_or_init(|| {
        use std::os::unix::fs::PermissionsExt;
        let dir = dirs::cache_dir()?.join("muxen");
        std::fs::create_dir_all(&dir).ok()?;
        let path = dir.join("askpass-stop");
        let tmp = dir.join(format!("askpass-stop.{}", std::process::id()));
        std::fs::write(&tmp, ASKPASS_STOP).ok()?;
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o700)).ok()?;
        std::fs::rename(&tmp, &path).ok()?;
        Some(path)
    })
    .clone()
}

/// From ssh's stderr in `turns_away`: the machine closed the connection
/// ("Connection closed by fe80::1%en0 port 22"), and nothing asked for a
/// password first.
#[cfg_attr(not(unix), allow(dead_code))]
fn closed_before_asking(stderr: &str) -> bool {
    !stderr.contains(ASKED) && stderr.lines().any(|l| l.trim().starts_with("Connection closed by ") && l.contains(" port "))
}

/// Where ssh goes for the machine (its config resolved by `ssh -G`).
pub async fn ssh_route(spec: &MachineSpec) -> Option<SshRoute> {
    let out = tokio::time::timeout(Duration::from_secs(3), Command::new("ssh").arg("-G").args(ssh_args(spec)).output()).await.ok()?.ok()?;
    parse_route(&String::from_utf8_lossy(&out.stdout))
}

/// `ssh -G` output to a route: its HostName, Port and the last ProxyJump hop
/// (as a bare host: no user, no port).
pub fn parse_route(text: &str) -> Option<SshRoute> {
    let get = |key: &str| text.lines().find_map(|l| l.strip_prefix(key).map(|v| v.trim().to_string()));
    let hostname = get("hostname ").filter(|h| !h.is_empty())?;
    let port = get("port ").and_then(|p| p.parse().ok()).unwrap_or(22);
    let user = get("user ").filter(|u| !u.is_empty());
    let jump = get("proxyjump ").filter(|j| !j.is_empty() && j != "none").and_then(|j| {
        let hop = j.rsplit(',').next()?.trim().trim_start_matches("ssh://");
        let hop = hop.rsplit_once('@').map(|(_, h)| h).unwrap_or(hop);
        let host = match hop.strip_prefix('[') {
            Some(rest) => rest.split(']').next().unwrap_or(rest),
            None => hop.split(':').next().unwrap_or(hop),
        };
        (!host.is_empty()).then(|| host.to_string())
    });
    Some(SshRoute { jump, hostname, port, user })
}

async fn check(spec: &MachineSpec, remembered: Option<Shell>) -> ProbeResult {
    let started = Instant::now();
    if !spec.is_checkable() {
        return ProbeResult::failed(started, "No host configured");
    }
    let shell = spec.shell.or(remembered).unwrap_or(if spec.is_local() && cfg!(windows) {
        Shell::Powershell
    } else {
        Shell::Sh
    });

    let first = run(spec, shell).await;
    let result = match first {
        // A Windows host without a POSIX shell: try PowerShell once, unless the
        // user pinned the shell. Its shell's complaint about `sh` is in the
        // machine's language, so this goes by ssh getting through; when
        // PowerShell doesn't answer either, the first error stands.
        Err(e @ RunError::Output { code, .. }) if shell == Shell::Sh && spec.shell.is_none() && !spec.is_local() && ssh_got_through(code) => {
            match run(spec, Shell::Powershell).await {
                Ok(out) => Ok((out, Shell::Powershell)),
                Err(_) => Err(e),
            }
        }
        other => other.map(|out| (out, shell)),
    };

    // The usual host didn't answer from this network, but the machine is on
    // the tailnet: try it there, and keep using that while it works.
    let result = match result {
        Err(e) if !spec.is_local() && matches!(crate::fleet::build::unreachable_kind(&e.to_string()), "offline" | "unknown-host") => {
            match crate::fleet::tailscale::ssh_fallback(&spec.id) {
                Some(address) => {
                    crate::fleet::tailscale::use_ssh_fallback(&spec.id, true);
                    match run(spec, shell).await {
                        Ok(out) => {
                            tracing::info!("{} answers over Tailscale ({address}), not at {}", spec.name, spec.host.trim());
                            Ok((out, shell))
                        }
                        Err(_) => {
                            crate::fleet::tailscale::use_ssh_fallback(&spec.id, false);
                            Err(e)
                        }
                    }
                }
                None => Err(e),
            }
        }
        other => other,
    };

    match result {
        Ok((stdout, shell)) => {
            let mut r = parse(&stdout);
            r.shell = Some(shell);
            r.checked_at = Utc::now();
            r.duration_ms = started.elapsed().as_millis() as u64;
            if !r.ok {
                r.error = Some("The machine answered, but the check printed nothing usable.".into());
            } else if r.asleep && !spec.is_local() {
                // The check itself woke it for a moment: it's asleep, and
                // what it said about itself is kept.
                r.ok = false;
                r.error = Some(ASLEEP.into());
            } else {
                r.asleep = false;
            }
            r
        }
        Err(RunError::Asleep(told)) => ProbeResult::asleep(started, &told),
        Err(e) => ProbeResult::failed(started, e.to_string()),
    }
}

#[derive(Debug)]
enum RunError {
    Spawn(String),
    Timeout,
    Output { code: Option<i32>, stderr: String },
    /// Its agent said the machine is asleep.
    Asleep(crate::fleet::asleep::Told),
}

impl std::fmt::Display for RunError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            RunError::Spawn(e) => write!(f, "{e}"),
            RunError::Timeout => write!(f, "Timed out after {}s", TIMEOUT.as_secs()),
            RunError::Asleep(_) => write!(f, "{ASLEEP}"),
            RunError::Output { code, stderr } => {
                let msg = last_lines(stderr, 3);
                match (msg.is_empty(), code) {
                    (false, _) => write!(f, "{msg}"),
                    (true, Some(c)) => write!(f, "Exited with status {c}"),
                    (true, None) => write!(f, "Terminated by a signal"),
                }
            }
        }
    }
}

async fn run(spec: &MachineSpec, shell: Shell) -> Result<String, RunError> {
    let script = script_for(spec, shell);
    // Over the machine's live link when one is up (no ssh handshake). A check
    // doesn't make an ssh link (it's also how Muxin first reaches a machine),
    // only a direct one to a paired machine.
    if shell == Shell::Sh && !spec.is_local() {
        let asked = Instant::now();
        if let Some(link) = crate::fleet::link::current_or_direct(spec).await {
            let req = serde_json::json!({ "op": "sh", "script": script, "login": false, "timeout": TIMEOUT.as_secs() });
            if let Ok(reply) = link.request(req, TIMEOUT).await {
                let stdout = reply["stdout"].as_str().unwrap_or("").to_string();
                if stdout.lines().any(|l| l.starts_with("probe=")) {
                    return Ok(stdout);
                }
            }
        }
        // Its agent answered that the machine is asleep: ssh would only
        // keep it up, to hear the same.
        if let Some(told) = crate::fleet::asleep::told_since(&spec.id, asked) {
            return Err(RunError::Asleep(told));
        }
    }
    let mut child = if spec.is_local() {
        let c = match shell {
            Shell::Sh => {
                let mut c = Command::new("/bin/sh");
                c.arg("-s");
                c
            }
            Shell::Powershell => {
                let mut c = Command::new("powershell");
                c.args(crate::ops::remote::ps_stdin_args());
                c
            }
        };
        crate::fleet::child::Child::local(c).map_err(|e| RunError::Spawn(format!("Couldn't start the check: {e}")))?
    } else {
        let shell = match shell {
            Shell::Sh => "sh -s".to_string(),
            Shell::Powershell => format!("powershell {}", crate::ops::remote::ps_stdin_args().join(" ")),
        };
        match crate::fleet::child::ssh(spec, &shell).await {
            Ok(c) => c,
            // Muxin's own client: it didn't get in (what ssh says on stderr, exiting 255).
            Err(e) if cfg!(target_os = "ios") => return Err(RunError::Output { code: Some(255), stderr: e }),
            Err(e) => return Err(RunError::Spawn(e)),
        }
    };
    let mut stdin = child.take_stdin().expect("piped stdin");
    let output = async move {
        // The script is small; ignore write errors (e.g. ssh exiting early) and read why from stderr.
        let script = if shell == Shell::Powershell { crate::ops::remote::ps_sendable(&script) } else { script };
        let _ = stdin.write_all(script.as_bytes()).await;
        drop(stdin);
        child.wait_with_output().await
    };
    let output = tokio::time::timeout(TIMEOUT, output)
        .await
        .map_err(|_| RunError::Timeout)?
        .map_err(|e| RunError::Spawn(e.to_string()))?;

    let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
    // Scripts end with key=value output even if one command inside failed; only treat it as a
    // failure when nothing came back.
    if !output.status.success() && !stdout.lines().any(|l| l.starts_with("probe=")) {
        return Err(RunError::Output {
            code: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        });
    }
    Ok(stdout)
}

/// The public key ssh offers by default (the first of its default identities
/// that exists here), as "~/.ssh/id_ed25519.pub".
pub fn default_ssh_key() -> Option<String> {
    let ssh = dirs::home_dir()?.join(".ssh");
    ["id_rsa", "id_ecdsa", "id_ecdsa_sk", "id_ed25519", "id_ed25519_sk"]
        .iter()
        .find(|k| ssh.join(format!("{k}.pub")).is_file() && ssh.join(k).is_file())
        .map(|k| format!("~/.ssh/{k}.pub"))
}

/// The public key ssh offers this machine (its config's IdentityFile, else a
/// default one), as a path like "~/.ssh/id_ed25519.pub".
#[cfg_attr(not(feature = "gui"), allow(dead_code))]
pub async fn ssh_key_for(spec: &MachineSpec) -> Option<String> {
    let home = dirs::home_dir()?;
    let out = tokio::process::Command::new("ssh").arg("-G").args(ssh_args(spec)).output().await.ok()?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.strip_prefix("identityfile ").map(|p| p.trim().to_string()))
        .find(|p| {
            let full = p.strip_prefix("~/").map(|rest| home.join(rest)).unwrap_or_else(|| p.into());
            full.is_file() && std::path::PathBuf::from(format!("{}.pub", full.display())).is_file()
        })
        .map(|p| format!("{p}.pub"))
}

/// Sets SSH_AUTH_SOCK when this process has no working one and an ssh agent is
/// at a usual place: an app started from a launcher doesn't get what a shell's
/// profile exports, so ssh works in a terminal and not here. In the environment
/// and not as ssh's `-o IdentityAgent`, so `IdentityAgent` in the user's ssh
/// config still wins, and all Muxin starts gets it (ssh, sftp, rsync, an editor).
///
/// `main` calls it first: the environment can't change once there are threads.
#[cfg(all(unix, not(target_os = "ios")))]
pub fn find_ssh_agent() {
    let current = std::env::var_os("SSH_AUTH_SOCK").map(std::path::PathBuf::from);
    let runtime = std::env::var_os("XDG_RUNTIME_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(format!("/run/user/{}", unsafe { libc::getuid() })));
    let mut candidates = vec![
        runtime.join("ssh-agent.socket"),
        runtime.join("ssh-agent"),
        runtime.join("gcr/ssh"),
        runtime.join("keyring/ssh"),
        runtime.join("gnupg/S.gpg-agent.ssh"),
    ];
    if let Some(home) = dirs::home_dir() {
        candidates.push(home.join(".gnupg/S.gpg-agent.ssh"));
    }
    if let Some(agent) = agent_from(current.as_deref(), &candidates) {
        unsafe { std::env::set_var("SSH_AUTH_SOCK", agent) };
    }
}

/// The agent to use when `current` doesn't answer (none, or left from an agent
/// that's gone): the first candidate something listens on.
#[cfg(all(unix, not(target_os = "ios")))]
fn agent_from(current: Option<&std::path::Path>, candidates: &[std::path::PathBuf]) -> Option<std::path::PathBuf> {
    let answers = |p: &std::path::Path| std::os::unix::net::UnixStream::connect(p).is_ok();
    if current.is_some_and(answers) {
        return None;
    }
    candidates.iter().find(|p| answers(p)).cloned()
}

pub fn ssh_args(spec: &MachineSpec) -> Vec<String> {
    let mut args: Vec<String> = [
        "-T",
        "-o", "BatchMode=yes",
        "-o", "ConnectTimeout=8",
        "-o", "ServerAliveInterval=5",
        "-o", "ServerAliveCountMax=3",
        "-o", "StrictHostKeyChecking=accept-new",
    ]
    .iter()
    .map(|s| s.to_string())
    .collect();
    if let Some(port) = spec.port {
        args.extend(["-p".into(), port.to_string()]);
    }
    if let Some(user) = spec.user.as_deref().filter(|u| !u.is_empty()) {
        args.extend(["-l".into(), user.to_string()]);
    }
    args.extend(spec.ssh_options.iter().cloned());
    // Away from home, through Tailscale, when the usual host only works there
    // (ssh's config still supplies the user, key and port).
    if let Some(address) = crate::fleet::tailscale::ssh_override(&spec.id) {
        args.extend(["-o".into(), format!("HostName={address}")]);
    }
    args.push(spec.host.trim().to_string());
    args
}

fn script_for(spec: &MachineSpec, shell: Shell) -> String {
    match shell {
        Shell::Sh => {
            let dirs = spec.runner_dirs.join("\n").replace('\'', r"'\''");
            format!("OR_DIRS='{dirs}'\n{PROBE_SH}")
        }
        Shell::Powershell => {
            let dirs: Vec<String> = spec.runner_dirs.iter().map(|d| crate::ops::remote::ps_quote(d)).collect();
            format!("$OR_DIRS = @({})\n{PROBE_PS1}", dirs.join(", "))
        }
    }
}

/// Whether ssh reached the machine and its shell ran the command (ssh exits
/// 255 for its own failures: refused, keys, host keys, ...).
fn ssh_got_through(code: Option<i32>) -> bool {
    code.is_some_and(|c| c != 255)
}

fn last_lines(s: &str, n: usize) -> String {
    let lines: Vec<&str> = s.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
    lines[lines.len().saturating_sub(n)..].join(" ")
}

/// Parses the probe's key=value output. Unknown keys and noise (e.g. a chatty
/// shell profile) are ignored.
pub fn parse(out: &str) -> ProbeResult {
    let mut r = ProbeResult::default();
    let mut runners: Vec<(usize, ProbedRunner)> = Vec::new();
    let mut containers: Vec<(usize, ContainerLines)> = Vec::new();

    for line in out.lines() {
        let Some((key, value)) = line.split_once('=') else { continue };
        let value = value.trim();
        let text = || (!value.is_empty()).then(|| value.to_string());
        match key.trim() {
            "probe" => r.ok = true,
            "os" => r.os = text(),
            "arch" => r.arch = text(),
            "hostname" => r.hostname = text(),
            "os_version" => r.os_version = text().filter(|v| v != "macOS"),
            "form_factor" => r.form_factor = text(),
            "desktop" => r.desktop = Some(value == "yes"),
            "cores" => r.cores = value.parse().ok(),
            "cpu_pct" => r.cpu_pct = value.parse::<f64>().ok().map(|v| v.clamp(0.0, 100.0)),
            "mem_total" => r.mem_total = value.parse().ok().filter(|v| *v > 0),
            "mem_used" => r.mem_used = value.parse().ok(),
            "disk_total" => r.disk_total = value.parse().ok().filter(|v| *v > 0),
            "disk_free" => r.disk_free = value.parse().ok(),
            "disk_available" => r.disk_available = value.parse().ok(),
            "disk_path" => r.disk_path = text(),
            "uptime_s" => r.uptime_sec = value.parse().ok(),
            "load" => r.load = value.split_whitespace().filter_map(|v| v.parse().ok()).take(3).collect(),
            "docker" => r.docker = text(),
            "docker_error" => r.docker_error = text(),
            "sudo" => r.sudo = text(),
            "mac" => r.mac = text().filter(|m| m.len() == 17 && m != "00:00:00:00:00:00"),
            "lan" => {
                let mut parts = value.split_whitespace();
                r.lan_ip = parts.next().map(|a| a.split('/').next().unwrap_or(a).to_string());
                r.lan_broadcast = parts.next().map(str::to_string);
            }
            "reboot_required" => r.reboot_required = value == "yes",
            "failed_units" => r.failed_units = value.split_whitespace().map(str::to_string).collect(),
            "virt" => r.virt = text().filter(|v| v != "none"),
            "kvm" => r.kvm = value == "yes",
            "asleep" => r.asleep = value == "1",
            "published" => r.published.extend(parse_published(value)),
            k if k.starts_with('c') && k.contains('.') => {
                let (idx, field) = k[1..].split_once('.').unwrap();
                let Ok(idx) = idx.parse::<usize>() else { continue };
                let pos = match containers.iter().position(|(i, _)| *i == idx) {
                    Some(p) => p,
                    None => {
                        containers.push((idx, ContainerLines::default()));
                        containers.len() - 1
                    }
                };
                containers[pos].1.set(field, value);
            }
            k if k.starts_with('r') && k.contains('.') => {
                let (idx, field) = k[1..].split_once('.').unwrap();
                let Ok(idx) = idx.parse::<usize>() else { continue };
                let pos = match runners.iter().position(|(i, _)| *i == idx) {
                    Some(p) => p,
                    None => {
                        runners.push((idx, ProbedRunner::default()));
                        runners.len() - 1
                    }
                };
                let runner = &mut runners[pos].1;
                match field {
                    "dir" => runner.dir = value.to_string(),
                    "config" => {
                        if let Some((name, url)) = parse_runner_config(value) {
                            runner.name = name;
                            runner.url = url;
                        }
                    }
                    "listener" => runner.listener_pid = value.parse().ok(),
                    "worker" => runner.worker_pid = value.parse().ok(),
                    "version" => runner.version = text().map(|v| v.trim_start_matches('v').to_string()),
                    "service" => runner.service = text(),
                    "service_state" => runner.service_state = text(),
                    _ => {}
                }
            }
            _ => {}
        }
    }

    if let (Some(total), Some(used)) = (r.mem_total, r.mem_used) {
        r.mem_used = Some(used.min(total));
    }
    r.runners = runners
        .into_iter()
        .map(|(_, mut runner)| {
            if runner.name.is_empty() {
                runner.name = runner.dir.rsplit(['/', '\\']).next().unwrap_or_default().to_string();
            }
            runner
        })
        .filter(|runner| !runner.dir.is_empty())
        .collect();
    r.runners.extend(containers.into_iter().filter_map(|(_, c)| c.into_runner()));
    r
}

/// One `c<N>.<field>=` group from the probe: a runner container.
#[derive(Default)]
struct ContainerLines {
    container: String,
    state: String,
    image: String,
    label_name: String,
    label_scope: String,
    restarts: Option<u32>,
    listener: Option<u32>,
    worker: Option<u32>,
    config: Option<(String, Option<String>)>,
    version: Option<String>,
}

impl ContainerLines {
    fn set(&mut self, field: &str, value: &str) {
        match field {
            "container" => self.container = value.to_string(),
            "state" => self.state = value.to_string(),
            "image" => self.image = value.to_string(),
            "name" => self.label_name = value.to_string(),
            "scope" => self.label_scope = value.to_string(),
            "restarts" => self.restarts = value.parse().ok(),
            "listener" => self.listener = value.parse().ok(),
            "worker" => self.worker = value.parse().ok(),
            "config" => self.config = parse_runner_config(value),
            "version" => self.version = (!value.is_empty()).then(|| value.trim_start_matches('v').to_string()),
            _ => {}
        }
    }

    fn into_runner(self) -> Option<ProbedRunner> {
        if self.container.is_empty() {
            return None;
        }
        // The runner's own config wins; then Muxin's label; then the container name.
        let (config_name, config_url) = self.config.unwrap_or_default();
        let name = [config_name, self.label_name, self.container.clone()].into_iter().find(|n| !n.is_empty())?;
        let url = config_url.or_else(|| (!self.label_scope.is_empty()).then(|| format!("https://github.com/{}", self.label_scope)));
        // An image tagged with the runner version tells us the version of a stopped container.
        let tag_version = self.image.rsplit_once(':').map(|(_, t)| t).filter(|t| t.split('.').count() == 3 && t.chars().all(|c| c.is_ascii_digit() || c == '.'));
        let running = self.state == "running";
        Some(ProbedRunner {
            dir: container_dir(&self.container),
            name,
            url,
            version: self.version.or_else(|| tag_version.map(str::to_string)),
            service: None,
            service_state: None,
            listener_pid: if running { self.listener } else { None },
            worker_pid: if running { self.worker } else { None },
            container: Some(self.container),
            image: (!self.image.is_empty()).then_some(self.image),
            container_state: (!self.state.is_empty()).then_some(self.state),
            restarts: self.restarts,
        })
    }
}

/// Reads agentName and gitHubUrl from a runner's `.runner` JSON (which may start with a BOM).
fn parse_runner_config(raw: &str) -> Option<(String, Option<String>)> {
    let v: serde_json::Value = serde_json::from_str(raw.trim_start_matches('\u{feff}')).ok()?;
    let name = v.get("agentName")?.as_str()?.to_string();
    let url = v.get("gitHubUrl").and_then(|u| u.as_str()).map(str::to_string);
    Some((name, url))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_check_remembers_the_machine() {
        let ok = ProbeResult { ok: true, checked_at: Utc::now(), shell: Some(Shell::Sh), os: Some("linux".into()), ..Default::default() }.after(None);
        assert_eq!(ok.last_seen_at, Some(ok.checked_at));
        let failed = ProbeResult { ok: false, error: Some("Host is down".into()), ..Default::default() }.after(Some(&ok));
        assert_eq!((failed.last_seen_at, failed.shell, failed.os.as_deref()), (Some(ok.checked_at), Some(Shell::Sh), Some("linux")));
        // Still down: still the last time it answered.
        let again = ProbeResult { ok: false, ..Default::default() }.after(Some(&failed));
        assert_eq!(again.last_seen_at, Some(ok.checked_at));
    }

    /// A machine that's asleep isn't `ok`, and keeps what was known of it:
    /// what it is, when it was last up, how to wake it.
    #[test]
    fn a_check_that_finds_it_asleep_says_so() {
        // In a dark wake (the check woke it): the Mac's own words for it.
        let dark = parse("probe=1\nos=darwin\narch=arm64\nhostname=book\nasleep=1\nmac=3c:22:fb:9a:41:07\n");
        assert!(dark.ok && dark.asleep, "parsed as it answered; the check then calls it asleep");
        assert!(!parse("probe=1\nos=darwin\n").asleep);
        assert!(!parse("probe=1\nos=linux\nasleep=0\n").asleep);

        let up = ProbeResult { ok: true, checked_at: Utc::now() - chrono::Duration::minutes(9), shell: Some(Shell::Sh), os: Some("darwin".into()), hostname: Some("book".into()), mac: Some("3c:22:fb:9a:41:07".into()), ..Default::default() }.after(None);
        // Its agent said so, and the app waits to hear it wake.
        let told = crate::fleet::asleep::Told { notice: Some("192.168.1.20:61234".into()), lid_closed: true };
        let asleep = ProbeResult::asleep(Instant::now(), &told).after(Some(&up));
        assert!(!asleep.ok && asleep.asleep && asleep.lid_closed);
        assert_eq!((asleep.error.as_deref(), asleep.wake_notice.as_deref()), (Some(ASLEEP), Some("192.168.1.20:61234")));
        assert_eq!((asleep.last_seen_at, asleep.os.as_deref(), asleep.mac.as_deref()), (Some(up.checked_at), Some("darwin"), Some("3c:22:fb:9a:41:07")));
        // Not a kind of trouble a later check should chase.
        assert!(!crate::fleet::build::comes_back_by_itself(crate::fleet::build::unreachable_kind(ASLEEP)));
        // A look that gets no answer (it wakes too slowly for the look, or
        // its name isn't answered while it sleeps) leaves it asleep, with
        // what it promised: not offline, to be reached for every 30 seconds.
        for silence in ["ssh: connect to host book.local port 22: Operation timed out", "ssh: Could not resolve hostname book.local: nodename nor servname provided, or not known", "192.168.1.9:47821: no answer (is UDP port 47821 open?)", "Timed out after 30s"] {
            let still = ProbeResult::failed(Instant::now(), silence).after(Some(&asleep));
            assert!(!still.ok && still.asleep && still.lid_closed, "{silence}");
            assert_eq!((still.wake_notice.as_deref(), still.last_seen_at), (Some("192.168.1.20:61234"), Some(up.checked_at)), "{silence}");
            assert!(still.checked_at >= asleep.checked_at);
        }
        // One that answered and turned this computer away isn't asleep.
        let denied = ProbeResult::failed(Instant::now(), "ahanna@book.local: Permission denied (publickey).").after(Some(&asleep));
        assert!(!denied.ok && !denied.asleep && denied.wake_notice.is_none());
        // A machine that wasn't asleep and doesn't answer is offline, as ever.
        assert!(!ProbeResult::failed(Instant::now(), "ssh: connect to host book.local port 22: Operation timed out").after(Some(&up)).asleep);
        // Awake again: nothing of the sleep is left.
        let back = ProbeResult { ok: true, checked_at: Utc::now(), ..Default::default() }.after(Some(&asleep));
        assert!(back.ok && !back.asleep && back.wake_notice.is_none() && !back.lid_closed);
        // A file from before this (or another Muxin's) reads as awake.
        let old: ProbeResult = serde_json::from_str(r#"{"ok":true,"checkedAt":"2026-11-01T00:00:00Z"}"#).unwrap();
        assert!(!old.asleep && old.wake_notice.is_none());
        let kept: ProbeResult = serde_json::from_str(&serde_json::to_string(&asleep).unwrap()).unwrap();
        assert!(kept.asleep && kept.wake_notice.is_some() && kept.lid_closed);
    }

    #[test]
    fn parses_probe_output() {
        let out = "\
Welcome to my shell profile!
probe=1
os=darwin
arch=arm64
hostname=studio
os_version=macOS 15.6
cores=24
load=1.20 1.05 0.98
uptime_s=10022400
mem_total=137438953472
mem_used=40000000000
cpu_pct=43.0
disk_total=994662584320
disk_free=106000000000
disk_available=412000000000
disk_path=/System/Volumes/Data
r0.dir=/Users/ci/actions-runner-01
r0.config=\u{feff}{  \"agentId\": 12,  \"agentName\": \"mac-studio-01\",  \"gitHubUrl\": \"https://github.com/acme\",  \"workFolder\": \"_work\"}
r0.listener=4242
r0.worker=
r0.version=2.328.0
r0.service=actions.runner.acme.mac-studio-01
r0.service_state=active
r1.dir=/Users/ci/runners/broken
r1.config=not json
r1.listener=
";
        let r = parse(out);
        assert!(r.ok);
        assert_eq!(r.os.as_deref(), Some("darwin"));
        assert_eq!(r.cores, Some(24));
        assert_eq!(r.load, vec![1.2, 1.05, 0.98]);
        assert_eq!(r.cpu_pct, Some(43.0));
        assert_eq!(r.disk_free, Some(106_000_000_000));
        // And what Finder calls available, with what macOS can clear.
        assert_eq!(r.disk_available, Some(412_000_000_000));
        assert_eq!(r.runners.len(), 2);
        assert_eq!(r.runners[0].name, "mac-studio-01");
        assert_eq!(r.runners[0].url.as_deref(), Some("https://github.com/acme"));
        assert_eq!(r.runners[0].listener_pid, Some(4242));
        assert_eq!(r.runners[0].worker_pid, None);
        assert_eq!(r.runners[0].service_state.as_deref(), Some("active"));
        assert_eq!(r.runners[1].name, "broken");
    }

    #[test]
    fn parses_virtual_machines_and_published_ports() {
        let r = parse("probe=1\nvirt=qemu\npublished=zn-win11|exited|dockurr/windows|127.0.0.1:2222->22/tcp :::8006->8006/tcp 100.1.2.3:47822->47821/udp \npublished=bare|running|alpine|\n");
        assert_eq!(r.virt.as_deref(), Some("qemu"));
        assert_eq!(r.published.len(), 1, "a container without ports isn't listed");
        let c = &r.published[0];
        assert_eq!((c.name.as_str(), c.state.as_str()), ("zn-win11", "exited"));
        assert_eq!(c.ports[0], PublishedPort { host_ip: "127.0.0.1".into(), host_port: 2222, target: "22/tcp".into() });
        assert_eq!((c.ports[1].host_ip.as_str(), c.ports[1].host_port), ("::", 8006));
        assert_eq!(c.ports.len(), 3);
    }

    #[test]
    fn reads_where_ssh_goes() {
        let r = parse_route("user adib\nhostname 127.0.0.1\nport 2222\nproxyjump beelink\n").unwrap();
        assert_eq!(r, SshRoute { jump: Some("beelink".into()), hostname: "127.0.0.1".into(), port: 2222, user: Some("adib".into()) });
        let r = parse_route("hostname 10.0.0.5\nport 22\nproxyjump a@bastion:2200,ssh://me@[fd00::1]:22\n").unwrap();
        assert_eq!(r.jump.as_deref(), Some("fd00::1"));
        let r = parse_route("hostname adib-ser\nport 22\n").unwrap();
        assert_eq!(r.jump, None);
    }

    #[test]
    fn knows_which_account_ssh_signs_in_as() {
        let inv = crate::config::Inventory::parse("[[machine]]\nname = \"A\"\nhost = \"ahanna@a.local\"\n\n[[machine]]\nname = \"B\"\nhost = \"b.local\"\nuser = \"bee\"\n\n[[machine]]\nname = \"C\"\nhost = \"c.local\"\n").unwrap();
        let (a, b, c) = (&inv.machines[0], &inv.machines[1], &inv.machines[2]);
        let route = |user: &str| ProbeResult { route: Some(SshRoute { hostname: "c.local".into(), port: 22, user: Some(user.into()), ..Default::default() }), ..Default::default() };
        assert_eq!(ssh_user(a, Some(&route("adib"))).as_deref(), Some("ahanna"));
        assert_eq!(ssh_user(b, Some(&route("adib"))).as_deref(), Some("bee"));
        assert_eq!(ssh_user(c, Some(&route("adib"))).as_deref(), Some("adib"));
        let denied = ProbeResult { error: Some("cee@c.local: Permission denied (publickey).".into()), ..Default::default() };
        assert_eq!(ssh_user(c, Some(&denied)).as_deref(), Some("cee"));
        // A check's error is ssh's last lines, joined.
        let error = "Warning: Permanently added 'c.local' (ED25519) to the list of known hosts. cee@c.local: Permission denied (publickey,password,keyboard-interactive).";
        assert_eq!(signed_in_as(error).as_deref(), Some("cee"));
        assert_eq!(signed_in_as("Permission denied, please try again."), None);
        assert!(names_user(a) && names_user(b) && !names_user(c));

        assert_eq!(copy_id_command(c, Some("adib"), Some("~/.ssh/id_ed25519.pub")), "ssh-copy-id -i ~/.ssh/id_ed25519.pub adib@c.local");
        assert_eq!(copy_id_command(a, Some("adib"), None), "ssh-copy-id ahanna@a.local");
        assert_eq!(copy_id_command(c, None, None), "ssh-copy-id c.local");
    }

    /// A Windows PC gets its key through PowerShell: ssh-copy-id runs sh there,
    /// and writes where an administrator's keys aren't read from.
    #[test]
    fn gives_a_windows_pc_its_key_through_powershell() {
        use base64::Engine as _;
        let inv = crate::config::Inventory::parse("[[machine]]\nname = \"PC\"\nhost = \"pc.local\"\nport = 2222\n").unwrap();
        let pc = &inv.machines[0];
        let turned_away = ProbeResult { ssh_server: Some("OpenSSH_for_Windows_9.5".into()), ..Default::default() };
        assert!(is_windows(pc, Some(&turned_away)));
        assert!(is_windows(pc, Some(&ProbeResult { os: Some("windows".into()), ..Default::default() })));
        assert!(!is_windows(pc, Some(&ProbeResult { ssh_server: Some("OpenSSH_10.0p2 Debian-7".into()), ..Default::default() })));
        assert!(!is_windows(pc, None));

        let cmd = key_setup_command(pc, Some(&turned_away), Some("Adib"), Some("~/.ssh/id_ed25519.pub"));
        let prefix = "cat ~/.ssh/id_ed25519.pub | ssh -p 2222 Adib@pc.local powershell -NoProfile -NonInteractive -EncodedCommand ";
        assert!(cmd.starts_with(prefix), "{cmd}");
        let utf16 = base64::engine::general_purpose::STANDARD.decode(&cmd[prefix.len()..]).unwrap();
        let script = String::from_utf16(&utf16.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>()).unwrap();
        // One line of stdin, not to its end, and where an administrator's keys go.
        assert!(script.contains("OpenStandardInput())).ReadLine()"), "{script}");
        assert!(script.contains("'ssh\\administrators_authorized_keys'") && script.contains("icacls $f /inheritance:r"), "{script}");
        assert!(!script.contains("ReadToEnd"));
        // Not Windows: ssh-copy-id as before.
        assert_eq!(key_setup_command(pc, None, Some("adib"), Some("~/.ssh/id_ed25519.pub")), "ssh-copy-id -i ~/.ssh/id_ed25519.pub -p 2222 adib@pc.local");
    }

    /// What ssh 10.5 -v says signing in to Windows' OpenSSH, behind a jump host.
    #[test]
    fn reads_the_ssh_servers_name() {
        let log = "debug1: Remote protocol version 2.0, remote software version OpenSSH_10.0p2 Debian-7+deb13u4\n\
            debug1: Authenticated to bastion ([10.0.0.1]:22) using \"publickey\".\n\
            debug1: Remote protocol version 2.0, remote software version OpenSSH_for_Windows_9.5\n\
            debug1: compat_banner: match: OpenSSH_for_Windows_9.5 pat OpenSSH* compat 0x04000000\n\
            Adib@evo-t2s.local: Permission denied (publickey,password,keyboard-interactive).\n";
        assert_eq!(server_software(log).as_deref(), Some("OpenSSH_for_Windows_9.5"));
        assert_eq!(server_software("ssh: connect to host pc.local port 22: Connection refused\n"), None);
    }

    #[test]
    fn tells_a_turned_away_account_from_a_password_prompt() {
        // macOS: no such account, or Remote Login doesn't allow it.
        assert!(closed_before_asking("Connection closed by fe80::1c2b:3d4e:5f60:7a8b%en0 port 22\n"));
        assert!(closed_before_asking("Connection closed by 192.168.1.20 port 22\r\n"));
        // It asked: the account is there.
        assert!(!closed_before_asking("muxin: asked: (ahanna@mac-webtech-025.local) Password:\n"));
        assert!(!closed_before_asking("muxin: asked: (ahanna@host) Password:\nConnection closed by 10.0.0.2 port 22\n"));
        // It doesn't offer keyboard-interactive, or never got that far: can't tell.
        assert!(!closed_before_asking("adib@box: Permission denied (publickey,password).\n"));
        assert!(!closed_before_asking("kex_exchange_identification: Connection closed by remote host\n"));
        assert!(!closed_before_asking("ssh: connect to host box port 22: Operation timed out\n"));
    }

    #[test]
    fn parses_docker_and_runner_containers() {
        let out = "\
probe=1
os=linux
sudo=password
docker=29.8.1
c0.container=muxen-beelink-01
c0.state=running
c0.image=ghcr.io/actions/actions-runner:2.338.0
c0.name=beelink-01
c0.scope=acme
c0.restarts=0
c0.listener=4242
c0.worker=4300
c0.config={\"agentName\":\"beelink-01\",\"gitHubUrl\":\"https://github.com/acme\"}
c0.version=2.339.1
c1.container=old-runner
c1.state=exited
c1.image=ghcr.io/actions/actions-runner:2.329.0
c1.name=
c1.scope=
c1.restarts=7
";
        let r = parse(out);
        assert_eq!(r.docker.as_deref(), Some("29.8.1"));
        assert_eq!(r.sudo.as_deref(), Some("password"));
        assert_eq!(r.runners.len(), 2);
        let a = &r.runners[0];
        assert_eq!(a.name, "beelink-01");
        assert_eq!(a.dir, "docker://muxen-beelink-01");
        assert_eq!(a.container.as_deref(), Some("muxen-beelink-01"));
        assert_eq!((a.listener_pid, a.worker_pid), (Some(4242), Some(4300)));
        assert_eq!(a.version.as_deref(), Some("2.339.1"), "the running binary wins over the image tag");
        assert_eq!(a.url.as_deref(), Some("https://github.com/acme"));
        // A stopped container from someone else: named after the container, version from the tag.
        let b = &r.runners[1];
        assert_eq!(b.name, "old-runner");
        assert_eq!(b.container_state.as_deref(), Some("exited"));
        assert_eq!(b.listener_pid, None);
        assert_eq!(b.version.as_deref(), Some("2.329.0"));
        assert_eq!(b.restarts, Some(7));
        assert_eq!(b.url, None);
    }

    #[test]
    fn empty_output_is_not_ok() {
        assert!(!parse("").ok);
    }

    #[test]
    fn tries_powershell_whenever_ssh_got_through() {
        // cmd.exe's 9009 and PowerShell's 1, whatever language they complain in.
        assert!(ssh_got_through(Some(9009)));
        assert!(ssh_got_through(Some(1)));
        // ssh's own failures, or killed: not a shell's answer.
        assert!(!ssh_got_through(Some(255)));
        assert!(!ssh_got_through(None));
    }

    #[test]
    fn says_which_key_a_machine_accepted() {
        // What ssh 10.2 says for a key with a passphrase and no agent.
        let locked = "debug1: Will attempt key: /home/a/.ssh/id_ed25519 ED25519 SHA256:Hy4U explicit\n\
            debug1: Offering public key: /home/a/.ssh/id_ed25519 ED25519 SHA256:Hy4U explicit\n\
            debug1: Server accepts key: /home/a/.ssh/id_ed25519 ED25519 SHA256:Hy4U explicit\n\
            debug1: No more authentication methods to try.\n\
            a@box: Permission denied (publickey).\n";
        assert_eq!(accepted_key(locked).as_deref(), Some("/home/a/.ssh/id_ed25519"));
        // ssh's default keys carry no "explicit", and a name can have spaces.
        assert_eq!(accepted_key("debug1: Server accepts key: /home/a b/.ssh/id_rsa RSA SHA256:x\n").as_deref(), Some("/home/a b/.ssh/id_rsa"));
        assert_eq!(accepted_key("debug1: Server accepts key: me@laptop ED25519 SHA256:x agent\n").as_deref(), Some("me@laptop"));

        // The machine doesn't have it.
        let unknown = "debug1: Offering public key: /home/a/.ssh/id_ed25519 ED25519 SHA256:Hy4U explicit\n\
            debug1: No more authentication methods to try.\n\
            a@box: Permission denied (publickey).\n";
        assert_eq!(accepted_key(unknown), None);
        // Signed in: nothing's locked.
        let signed_in = "debug1: Server accepts key: /home/a/.ssh/id_ed25519 ED25519 SHA256:Hy4U explicit\n\
            Authenticated to box ([10.0.0.2]:22) using \"publickey\".\n";
        assert_eq!(accepted_key(signed_in), None);
        // A jump host took the key, and the machine behind it didn't.
        let behind = format!("{signed_in}debug1: Offering public key: /home/a/.ssh/id_ed25519 ED25519 SHA256:Hy4U explicit\na@box: Permission denied (publickey).\n");
        assert_eq!(accepted_key(&behind), None);
        // An ssh too old to name the key: nothing to go on.
        assert_eq!(accepted_key("debug1: Server accepts key: pkalg ssh-ed25519 blen 51\n"), None);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn tells_a_key_with_a_passphrase() {
        let dir = std::env::temp_dir().join(format!("muxin-passphrase-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let make = |name: &str, passphrase: &str| {
            let key = dir.join(name);
            let made = std::process::Command::new("ssh-keygen").args(["-q", "-t", "ed25519", "-N", passphrase, "-f"]).arg(&key).status().unwrap();
            assert!(made.success());
            key.display().to_string()
        };
        assert!(has_passphrase(&make("locked", "not empty")).await);
        assert!(!has_passphrase(&make("plain", "")).await);
        // An agent's key has a comment for a name, and no file.
        assert!(!has_passphrase("me@laptop").await);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[cfg(all(unix, not(target_os = "ios")))]
    #[test]
    fn finds_an_agent_for_a_launcher_started_app() {
        use std::os::unix::net::UnixListener;
        let dir = std::env::temp_dir().join(format!("muxin-agent-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let live = dir.join("live");
        let _agent = UnixListener::bind(&live).unwrap();
        // A socket left by an agent that's gone, and a folder of that name.
        let dead = dir.join("dead");
        drop(UnixListener::bind(&dead).unwrap());
        let folder = dir.join("folder");
        std::fs::create_dir_all(&folder).unwrap();
        let gone = dir.join("gone");

        // Nothing here: the agent that's there, past what isn't one.
        let candidates = [gone.clone(), dead.clone(), folder.clone(), live.clone()];
        assert_eq!(agent_from(None, &candidates), Some(live.clone()));
        // What it was given doesn't work: same.
        assert_eq!(agent_from(Some(&gone), &candidates), Some(live.clone()));
        assert_eq!(agent_from(Some(&dead), &candidates), Some(live.clone()));
        // What it was given works: nothing to do.
        assert_eq!(agent_from(Some(&live), &candidates), None);
        // No agent anywhere: nothing to set.
        assert_eq!(agent_from(None, &[gone, dead, folder]), None);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn builds_ssh_args() {
        let spec: MachineSpec = toml::from_str(
            "name = \"x\"\nhost = \"ci@studio\"\nport = 2222\nssh_options = [\"-i\", \"~/.ssh/ci\"]",
        )
        .unwrap();
        let args = ssh_args(&spec);
        assert_eq!(args.last().unwrap(), "ci@studio");
        assert!(args.windows(2).any(|w| w == ["-p", "2222"]));
        assert!(args.windows(2).any(|w| w == ["-i", "~/.ssh/ci"]));
    }
}
