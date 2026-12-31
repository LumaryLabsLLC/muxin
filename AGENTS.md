# Working with Muxin as an agent

Muxin is one app for all of the user's machines (reached over `ssh`, or directly for `host = "local"`): agent sessions, desktops, files, GitHub, workspaces, cloud machines, and the self-hosted GitHub Actions runners installed on them.

Use the MCP tools when they're connected: start the server with `muxin mcp`, and see the README for setup. Otherwise use the CLI with `--json`. Both front the same API and return the same shapes.

## Ground rules

1. **Start with `status`** (`muxin status --json`) and read `attention` first. It lists what's wrong, most severe first: each item has an `id` for what it's about (`unreachable`, `runners-offline`, `cloud-gone-<machine id>`) and the `machine_id` or `runner_id` it concerns.
2. **The state may be stale.** `status` uses the last machine check. Look at `last_check_at` and each machine's `checked_at`. Call `check_machines` (or `status` with `refresh: true`) when you need it fresh. Checks are read-only. A machine that's asleep (`status: "asleep"`) is the exception: leave it asleep (see Connections).
3. **Confirm before changing real things.** `install_runners` and `runner_action` with `stop`, `restart`, `remove` or `update` run commands on the user's machines and register or deregister runners on GitHub. Do them when the user asked for exactly that; otherwise say what you'd do and ask. `remove_machine`, `rename_machine` and `connect_machine` only edit `config.toml` (`remove_machine` also unpairs a machine paired for direct connections from this app; it refuses a cloud machine, whose droplet would stay billed with nothing listing it: that's `cloud_destroy`). `add_machine` edits it too, and once the machine answers, Muxin connects to it directly unless the user turned that off (Settings › General › Connections): its agent goes on and runs there as a user service listening on UDP. Pass `direct: false` to keep a machine on ssh; tell the user when you add one either way.
4. **Use the hints.** Errors have a `code`:
   - `not_found`
   - `invalid`
   - `busy`
   - `github`
   - `unreachable`
   - `operation_failed`
   - `internal`

   Many errors also have a `hint`, often a command such as `gh auth refresh -h github.com -s admin:org`. Pass hints to the user verbatim; don't improvise around permission problems.
5. **Long operations wait by default** and return a `log_tail`. With `wait: false` you get an `operation_id`; poll `get_operation` until `status` is no longer `running`. That's the MCP server, which goes on running. A CLI command's own process does the work, so it always waits until it's done and has no `--no-wait`: run a slow one in the background of your shell tool. `muxin install` and `muxin runner` take `--timeout <seconds>`; when it passes, the work stops there and the command exits 1.

## Ids

- **Machine:** a slug of its name, such as `mac-studio`. The display name is accepted too.
- **Runner:** `<machine-id>/<runner-name>`, such as `mac-studio/mac-studio-01`. A runner that GitHub knows but no machine lists is `github/<name>`. A bare runner name works when it's unique.
- **Runner state:** `working`, `idle`, `offline` or `unknown`. `source` says where the state came from:
  - `github`: live;
  - `probe`: the last machine check;
  - `none`: no information yet.

## Common requests

**"Add my server and put two runners on it."**

1. Call `list_ssh_hosts` to find the user's alias, or ask for `user@host`. Its `tailnet` list has the computers on the user's Tailscale network, each with the `host` to add it by; one added that way is reachable from anywhere. Its `network` list has computers on the local network that aren't in Muxin yet, Windows PCs included (`windows: true`). `ssh: false` is a Mac with Remote Login off, which the user turns on in System Settings › General › Sharing, or a Windows PC with OpenSSH Server off, which the user turns on there in PowerShell as administrator (`Add-WindowsCapability -Online -Name OpenSSH.Server~~~~0.0.1.0; Set-Service sshd -StartupType Automatic; Start-Service sshd; Set-NetFirewallRule -Name OpenSSH-Server-In-TCP -Profile Any -RemoteAddress 'LocalSubnet', '100.64.0.0/10', 'fd7a:115c:a1e0::/48'`: the last part lets ssh in from the local network and the tailnet, which Windows calls Public networks where its own rule doesn't) before it can be added.
2. Call `add_machine(name, host)`. Its result includes the first check. If the status is `offline`, the machine isn't reachable with key-based ssh. Show the error and stop.
3. Make sure a GitHub scope is watched (`status.github.watching`). If none is, ask which org or repo to use and call `github_scopes(add: [...])`. A failure there usually needs `admin:org`; show the hint.
4. Call `install_runners(machine_id, count: 2)`. Pass `scope` if more than one org or repo is watched. The default `mode: "auto"` picks a service where possible, else Docker containers (Linux without passwordless sudo), else a background run.sh; the log says which. Use `mode: "docker"` when the user wants isolated runners; only pass `docker_socket: true` if they explicitly want jobs to use Docker and trust the workflows (it's root-equivalent on the host).
5. Report the new runner ids and their states from the result.

**"Why is runner X offline?"**

1. Call `get_machine` on its machine. Check the machine's `status` first: an unreachable machine explains everything on it. `asleep` (`unreachable.kind: "asleep"`) means the machine said it was going to sleep: its runners and sessions wait until it wakes, and there's nothing to fix. Tell the user it's asleep; don't check it to see, and wake it (`wake_machine`) only if they ask. When it's `offline`, `unreachable` says why in plain words. `kind: "offline"` means it didn't answer (shut down, off the network, or asleep without having said so): there's nothing to fix, so tell the user it's off and when it was `last_seen_at`. Other kinds (`refused`, `auth`, `key-locked`, `unknown-host`, `host-key`) come with a `hint` to pass on. `key-locked` means the machine already has the user's key, but it has a passphrase and no ssh agent Muxin can reach holds it: copying the key again won't help. Then check the runner's `state`, `source`, `service_state`, and the diagnostics with its `runner_id`.
2. Call `runner_action(X, "logs")` to read its newest `_diag` log.
3. Explain the cause and propose a fix, such as `runner_action(X, "start")`. Do it only if the user agrees or already asked.

**"Restart everything on machine Y."**

1. Call `get_machine(Y)` to get its runner ids.
2. Call `runner_action(id, "restart")` for each, one at a time. A machine accepts one changing operation at a time; `busy` means wait and retry.
3. Summarize the final states.

**"Why isn't my job starting?"**

1. Call `list_jobs`. A queued job with `matching_online: 0` has no online runner with all of its labels.
2. Compare the job's labels with the runners' labels (`list_runners`). The fix is usually to start an offline runner, or to install one with the missing label (`install_runners(labels: [...])`).
3. To stop a run that shouldn't go on, `cancel_run(job_id)` cancels the job's whole workflow run (GitHub cancels runs, not single jobs). Confirm with the user first.

## Workspaces: borrowing a machine to work on

A workspace is a persistent folder on one of the user's machines, optionally a git checkout, that you use as your own work environment. It's like a remote dev box: `workspace_exec` runs shell commands there with the machine user's login environment. Ids look like `ws-7f3a2c`.

- **Reuse before you create.** Call `workspace_list` first. Use one workspace per task and keep using it across steps.
- **A worktree when the repository is already there.** When `local_checkouts` shows a checkout of the repository on the machine, `workspace_create(machine_id, worktree_of: <its folder>, branch)` makes the workspace a git worktree of it: quicker than a clone, on its own branch, so several agents can work on one repository at once. `workspace_destroy` removes the worktree and keeps the branch; `workspace_list` shows each one's `git`, and a `pull` that's `merged` means its work is done.
- **Destroy when you're done.** Nothing is deleted automatically. Pull or push anything worth keeping first.
- **A non-zero `exit_code` is a normal result,** not a tool error. Read `stderr`.
- **Long-running things go in the background.** Use `background: true` for servers and watchers, then read the returned `log_path` with `workspace_read_file`.
- **It's a real machine.** Commands run as the user, not in a sandbox. Don't do anything outside the workspace that you wouldn't do in their terminal without asking.

**"Run the test suite on Linux."**

1. Call `workspace_create(platform: "linux", repo: "<owner/repo>", ref: "<branch>")`. Omit `machine_id` to get the least-loaded Linux machine.
2. Install dependencies and run the tests with `workspace_exec`, e.g. `npm ci && npm test`. Raise `timeout_secs` if the suite is slow (max 3600).
3. Report the exit code and the failing tests from `stdout`/`stderr`, then `workspace_destroy` unless the user wants to keep it.

**"Start a dev server and check it."**

1. In an existing workspace, call `workspace_exec(command: "npm run dev", background: true)`. Note the `log_path`.
2. Wait a moment, then read the log with `workspace_read_file(path: <log_path>)` and probe the server with `workspace_exec(command: "curl -sS localhost:3000/health")`.
3. Background processes stop when the workspace is destroyed.

**"Push my local changes, run the tests there, and pull the fix back."**

1. Create a workspace on the target machine (no `repo`, or the same repo so `.git` exists), then call `workspace_sync(local_path: "<absolute path to the user's checkout>", direction: "push")`.
2. Run the tests with `workspace_exec`. Fix things with `workspace_write_file` or `workspace_exec`, and review with `workspace_changes`.
3. Confirm with the user, then `workspace_sync(direction: "pull")`. A pull brings files back but never the workspace's `.git`, so commits made there stay there: leave the changes uncommitted, or commit them in the user's checkout. Only pass `delete: true` when they want deletions mirrored into their checkout.

The CLI equivalents are `muxin workspace create|ls|show|exec|cat|write|files|changes|sync|rm|allow`, aliased as `muxin ws`. `ws exec` exits with the command's own exit code.

## Agent sessions: other agents running on the user's machines

The user runs AI agent CLIs (Claude Code, Codex, OpenCode, Gemini CLI, Antigravity, Amp, Pi, Copilot CLI, Cursor Agent, Qwen Code, Droid, Kimi Code) or shells in persistent sessions on their machines (held by Muxin's agent there) and watches them in the app. Ids look like `beelink/claude-3f9a`.

- `session_list` shows every session (agent, folder, `status`, `state`) and which agent CLIs each machine has. `state` is `working`, `needs_you` (a question or an approval waits: read it with `session_question`), `done` (it finished its turn) or `idle`. `stateSource` says how Muxin knows: `hook` or `escape` (the agent said so), `screen` (a known question is on its screen), `output` (a guess from its output). While it needs you, `stateKind` says why (`permission`, `question` or `sign_in`) and `stateMsg` what it asks, in one line (for a permission, only the tool's name); while it works, `stateProgress` says how far along it is (0-100), when its agent says. `busy` (it's working) and `attention` (an unread notice) are kept for older clients. `status` counts them in `agents`, with the ids of those that need you. Its `git` says what the work in a session's folder changed: `branch`, the files, lines and `commits` since the default branch (`base`), `uncommitted` files, whether it's a `worktree`, and the branch's `pull` request with its `checks`.
- `session_action(id, action)` asks a session's agent to `commit`, `commit_push`, open or update the `pull_request`, `review` its branch, `fix_comments` (the pull request's review comments), resolve `conflicts`, or write a `recap`, by typing that action's prompt (the user can change them in Settings). Only when the user asked for it.
- `session_read` returns the screen and recent scrollback as text: use it to see what an agent is doing or asking.
- `session_question` says what a waiting session asks: the question and its `options`, each with a `key` (and the `selected` one), or, when it's simply done, the end of what it said (`options` empty). `session_answer(id, key)` picks an option: it approves or refuses what that agent asked, so only when the user told you to, and say which option.
- Sessions in Claude's desktop app (its Code tab) are listed too, on each machine where Muxin's hooks are on: `app: "claude-desktop"`, with the app's title and folder, and their `state` from the same hooks. They have no terminal, so `session_read`, `session_send`, `session_question`, `session_answer` and the other tools that type or read refuse them; `session_wait` works. The user opens one in Claude by clicking it in Muxin.
- `session_send` types text and presses Enter. While a person is typing in that session (a few seconds after their last key, or up to a minute while what they typed is unsent), it's refused with `busy`: try again in a minute. `session_start` starts one (optionally with a `prompt`); `session_stop` ends it. `session_rename` changes its title (the agent on the machine keeps it; an empty title goes back to the original).
- `session_handoff(id, agent, keep?)` hands a session's work to another agent (or a box's, with a box id): Muxin writes `.muxin/handoff.md` in its folder (the git state, the agent's to-do list, the conversation from its own transcript), starts `agent` there asked to read it, and ends the old session unless `keep`. `source` says what the note came from: `transcript`, `terminal` (an agent whose transcript Muxin can't read) or `none`. The same agent works too: a fresh conversation for one that grew too long. With `machine_id` the work moves to that machine first (its commits that aren't on origin, uncommitted changes and new files, into a workspace there: a worktree of a checkout of the repository, else a clone) and the agent starts there; the folder it left stays as it was. Git checkouts only. Only when the user asked.
- Sessions survive a restart. Muxin's agent saves each one on its machine as it goes, so after a reboot, a crash or `machine_power` restart they come back with their title, folder and recent scrollback, and their programs start again. Claude Code, Codex, Copilot CLI, Qwen Code and Kimi Code continue their conversation there (`claude --resume`, `codex resume`, `copilot --resume`, `qwen --resume`, `kimi --session`); their first task is never given again, and the flags they were started with come back with them (`claude --model sonnet` resumes on Sonnet; a run meant to end, such as `claude -p`, isn't continued). Other agents start fresh. A shell comes back running what ran in it when that's an ssh or mosh login (no command run there), a dev server (`npm`, `pnpm`, `yarn` or `bun` with `dev`, `start`, or `run` of a `dev`, `start`, `serve` or `watch` script), `tail -f` or `top`; anything else is `held` (`{command, why}`): the shell comes back on its own, and the user runs it again from the app. A box isn't brought back this way: it pauses, and `box_send` continues it. `restored` says how a session came back (`resumed`, `fresh`, `shell`, or `exited` for one that had exited), with `restoredAt`, until it's restarted. The user can turn off continuing in Settings › General › Agents, on the Mac or the iPad; sessions still come back, with their agents started fresh. Starting what ran in a shell again has its own switch there (on the Mac); off, every shell comes back on its own.
- These are the user's sessions. Start, type into or stop one only when they asked; reading is fine.
- Helpers are the one exception. When you run in one of Muxin's sessions yourself, you may start helpers for your own task: `session_start(agent, prompt)` from inside a session starts one beside you, on your machine and in your folder unless you pass `machine_id` or `cwd`. Its `parent` is your session; it shows under yours in the app, and it ends when your session ends unless you pass `keep: true`. Then `session_wait(id)` returns once it's `done`, `needs_you` or `exited` (or `ended`), with `text`, the end of what it said, and its `options` when it asks something. Call it again when `timed_out` is true (it waits 50 s unless you pass `timeout_secs`, since many MCP clients stop waiting for a tool after a minute). Ask it more with `session_send`, then wait again. Don't read its screen in a loop. The user can turn helpers off in Settings › General › Agents, on the Mac or the iPad: then `session_start` from inside a session is refused with `invalid`, and you do the work yourself.
- In the app, a session id printed in a terminal (`beelink/codex-3f9a`) is a link: ⌘-click on the Mac (Ctrl-click on Linux and Windows), or tap it on the iPad, to peek at that session without leaving the one you're in.

- `session_watch_pr(session?, pr?, off?)` watches a session's (or a box's) pull request: while the Muxin window is open, a check that fails, a review that asks for changes, a comment on the code, a conflict, or a merge or close types one line marked `[Muxin]` into the session once it is idle or done (a paused box starts again). It names the checks, or who commented where, never what anyone wrote, and only people who can write to the repository wake it. At most one wake per pull request every 10 minutes; it stops when the pull request ends, the session ends, after 10 wakes in a row for comments only, or after 8 failed reads (`watchingPr` in `session_list` says why). Off unless asked; `box_create` takes `watch_pr: true`. Only when the user asked, or for your own session after you opened its pull request.

The CLI equivalents are `muxin session ls|start|read|wait|question|answer|send|do|handoff|watch|attach|restart|rename|stop`. From inside a session, `muxin session start codex --prompt "..."` (no machine) starts a helper, `--keep` lets it outlive yours, and `muxin session wait <id>` waits for it (10 minutes unless `--timeout N`; it exits 2 when it times out).

## Boxes: tasks an agent works on by itself

A box is one task handed to an agent CLI: a fresh checkout of a repo on a new branch, in a Docker container of its own on one of the user's machines, with the agent running in it with its permission prompts off (the container is its sandbox). Ids look like `box-7k2m9q`.

- `box_create(repo, prompt, agent?, machine_id?)` makes one and starts its agent on the task. `repo` can also be a checkout's folder on `machine_id` (from `local_checkouts`): the box starts from it with its uncommitted changes, and pushes where it does (default agent `claude`; default machine: the online one with Docker, `docker` in `status`'s machines, and the most free memory). The first box on a machine builds Muxin's image there, a few minutes. It runs the repo's `.agents/setup` first. The agent can push its branch and open pull requests with the user's GitHub login. Only when the user asked.
- `box_list` shows them: `state` (`running`, `starting`, `paused`), `agentState` while it runs (`working`, `needs_you`, `done`, `idle`), `busy`, `attention`, `session_id` while it runs, its `task`, and `git` (what it changed, its pull request).
- `box_send(box_id, text)` asks its agent more. A paused box starts again and its agent continues the conversation with `text` as the next message; no `text` just starts it. `session_read` and `session_question` work on its `session_id`.
- A box pauses by itself after 15 minutes without output from its agent or a shell in it (an open terminal doesn't keep it going), or when its agent quits; `box_pause` pauses it now. Its files and the conversation stay; processes it started (dev servers) end.
- `box_destroy` deletes the container and the checkout, with unpushed work. Check `git` and confirm with the user first unless they asked for it.
- A box's agent is signed in as it is on that machine (its `~/.claude`, `~/.codex`, ... are shared with the box). If it says it isn't signed in, tell the user to sign it in once from the box's terminal (`/login`); don't ask for tokens.

The user can open shells in a box beside its agent (`muxin box shell`, or splitting its page in the app); they're sessions named `<box id>-sh-<n>`, and pausing the box ends them.

The CLI equivalents are `muxin box new|ls|send|resume|pause|attach|shell|rm`.

## Usage and cost

- `agent_usage(days?, machine_id?)` says what Claude Code and Codex used over the last N days (default 7), from their own logs on each machine: tokens (input, output, cache reads and writes) and requests by model and machine, each day's cost (`daily`) and the busiest folders (`folders`), and the cost at Anthropic's and OpenAI's API list prices (`null` for a model whose price isn't known). With a Claude or ChatGPT plan the user doesn't pay per token: say it's what the same use would cost through the API. Read-only.
- The CLI equivalent is `muxin usage [--days N] [X]`.

## GitHub and the user's code

- `github_inbox` shows what needs the user: review requests, assigned issues, their open PRs. `github_repos` lists their repositories, favorites first (`favorite: true`: the ones they work on most), and `favorites` names them all in the order they were added, including ones that aren't in the list. `github_favorite` stars or unstars one; only when asked.
- Muxin uses one GitHub account at a time. `github_accounts` shows which (`using`) and the alternatives: accounts the GitHub CLI here is signed in to, and other machines' `gh` logins. `github_use_account` switches (only when asked); it changes whose repositories and runners Muxin sees.
- `github_repo` gives a repository's open issues, PRs, recent Actions runs, and its checkouts on the user's machines. `github_item` gives an issue or PR in full (description, comments; for PRs also checks and reviews), from its URL or `owner/name#123`.
- Forks: in `github_repos` and `github_repo`, a fork's `parent` names the repository it came from (`full_name`, `private`, `html_url`, `open_issues`). A fork usually has no issues of its own: they're on the parent, so call `github_repo` and `github_item` on that; they work for any repository this login can read. `parent` is `null` on a fork when GitHub doesn't name it to this login. `can_push` says whether the user can push to a repository, and the parent isn't an entry of `github_repos` unless it's also one of theirs.
- `muxin edit <machine>:<folder>` opens a folder of a machine's in the user's editor here (Zed, Cursor or VS Code, over ssh). It opens a window on the user's screen: only when asked.
- `local_checkouts` lists git checkouts on the machines (branch, ahead/behind, uncommitted files). `git_sync` runs fetch, pull (fast-forward only) or push in one; only when asked.
- To work on an issue: find a checkout with `local_checkouts` and make a worktree of it (`workspace_create(machine_id, worktree_of: <its folder>, branch: "issue-123-short-name")`), or create a workspace with a clone of the repo (`workspace_create(repo, branch: ...)`; for a pull request `ref: "pull/123/head"` checks out its code, forks included). Then `session_start` an agent in that folder with the issue's URL and text as the prompt, or work there yourself with `workspace_exec`.
- An issue on a repository the user can't push to (not `can_push`, or not in `github_repos`) when they have a fork of it: work in the fork. A fork's checkouts are under the fork's name in `local_checkouts`, not the parent's; with none, clone the fork. It may be behind, so start the branch from the parent's default branch. Push to the fork and open the pull request against the parent: `gh pr create --repo <parent> --head <fork owner>:<branch>`. A session's `git.pull` finds that pull request on the parent.
- Before an agent commits or pushes on a machine, `git_status(machine_id)` says whether that works (`can_commit`, `push`). `git_setup` fixes it (identity from the user's GitHub account, credentials through the machine's GitHub CLI); only when asked, since it changes the machine's global git config.
- `github_accounts` also says which permissions the login has (`scopes`), the user's organizations (`orgs`), and `grant_command` when watching organizations needs more: pass that to the user verbatim.

## Connections and desktops

- A machine can be disconnected on purpose (`status: "disconnected"`): Muxin doesn't connect to it, check it or read its sessions (they keep running there), and anything that would reach it fails with "<name> is disconnected. Connect to it first." `connect_machine(machine_id)` connects again (and checks it); `connect_machine(machine_id, connected: false)` disconnects. Only when asked.
- A machine that's asleep has `status: "asleep"` (and `unreachable.kind: "asleep"`). A Mac's agent says when it's going to sleep, and Muxin then leaves it alone: no connection, no check by itself, because a sleeping Mac wakes for any packet sent to it and would never rest. Anything that would reach it fails with "<name> is asleep. Wake it first." (code `unreachable`). Its sessions are still there and go on when it wakes. It's back to `online` by itself: its agent tells the app when it has woken, on a connection the app made to it beforehand and left open with nothing said on it (the agent only answers, so macOS asks nothing on that Mac). Nothing looks at it meanwhile (but once every two hours, in case that word was lost): `unreachable.detail` says "reconnects when it wakes", and `check_machines` and `status` with `refresh` leave it alone. That takes the app being open and a direct connection. Once the app is closed nobody hears it wake, so `check_machines` and `status` with `refresh` look at it again. For a machine the app can't hear from (over ssh, an older agent, or "Let sleeping Macs tell Muxin when they wake" turned off in Settings › General › Connections), `detail` says "looks again at each check": Muxin finds it awake at a scheduled check, each of which wakes it for a moment. A look that gets no answer leaves it `asleep`. `check_machines(machine_id)` always looks, which wakes it for a moment (it stays `asleep` unless it's really awake). `wake_machine` wakes it for real. Don't check or wake it to find out: only when the user asked. Linux and Windows machines don't say when they sleep yet; asleep, they're `offline`.

- `machine_connection` says how Muxin reaches a machine: `direct` (QUIC), `ssh` (one live ssh connection) or `none`, with a measured round trip and the `network` it goes over ("Local network", "Tailscale", ...). `direct_connection(machine_id, enabled)` pairs for direct connections (it installs a user service on the machine; only when asked). Machines added (and cloud machines and VMs made) while the "Connect directly" setting is on are paired once they answer. When a machine is reached over ssh on the local network or the tailnet, `status.attention` has an `info` item asking whether to connect to it directly (it's faster): pass that question on to the user. It goes away once the user connects directly or chooses Keep ssh in the app.
- Muxin for iPad reaches machines directly with a key of its own. The user adds machines there by their address (the iPad has an ssh client of its own: it checks the host key with the user, signs in with its own key or the account's password once, installs the agent and pairs), or from the Mac. `muxin ipad pair` (or Settings › iPads in the app) shows a QR code for the iPad to scan; the user checks that both show the same code and allows it, and the chosen machines trust the iPad's key. It needs a person at the iPad, so it's the user's to start. `muxin ipad ls` lists the paired iPads; `muxin ipad rm <name>` unpairs one (only when asked). With alerts on in the iPad's settings, each machine's agent tells the iPad (through muxin.dev and Apple's push service, encrypted with the iPad's key) when an agent session there is waiting, rang the bell, or exited with an error, even while the iPad's app is closed; unpairing an iPad stops them.
- Tailscale, when it's on this computer, keeps machines reachable away from home: Muxin uses the local network when the machine is on it and Tailscale otherwise, and switches by itself when the network changes. A machine's `tailnet` (in `get_machine` and `machine_connection`) says whether Tailscale sees it online and whether traffic goes peer-to-peer (`path: "direct"`) or through a slower relay (`"relay"`). An `unreachable.kind` of `"tailscale-off"` means Tailscale is off or signed out on this computer: tell the user to turn it on; Muxin never changes Tailscale's settings.
- `machine_ports(machine_id)` lists what's listening on a machine: each port with its program or Docker container, and for web servers (`web: true`) their status and page title. To show the user a server running there, they open it from the machine's page in the app (Servers › Open, at `localhost` on their computer) or run `muxin forward <machine> <port>`; you can check it from the machine itself with `workspace_exec(command: "curl -sS localhost:<port>")`.
- `desktop_screenshot(machine_id)` returns a picture of the machine's screen (Linux with X11, Macs, and Windows with someone signed in). When nobody is signed in there (common on servers), it says so at once: there's no screen to show. Tell the user. They can sign in at the machine, or open its own Remote Desktop or Screen Sharing (the machine's menu in the app, or `muxin desktop rdp|vnc <machine>`), which shows the sign-in screen. `desktop_input(machine_id, events)` clicks, types, scrolls and presses keys there, in that picture's pixels: look first, act, then look again. It's the user's real screen: only when asked, and never type passwords.
- `key` takes the machine's own shortcuts too. On a Mac, `ctrl+left` and `ctrl+right` go to the previous and next Space, `ctrl+up` opens Mission Control and `cmd+tab` switches apps. On Windows, `super` opens Start and `ctrl+shift+escape` Task Manager; Ctrl+Alt+Del and Win+L can't be sent (Windows only takes them from its own keyboard).
- In the app, while a machine's desktop has the keyboard, the shortcuts the user's computer keeps for itself (⌘Tab and Mission Control's on a Mac, Alt+Tab and the Windows key elsewhere) go to the machine: Settings › General › Desktops, on by default. On a Mac it starts once Muxin is allowed under Privacy & Security › Accessibility (the desktop's toolbar asks). Ctrl+Alt (⌃⌥) pressed by themselves gives them back and takes them again, and the toolbar's Keys menu sends combinations by a click (a Mac's Spaces, the Windows key).
- A machine can have several monitors. `desktop_displays(machine_id)` lists them (each with an `id`; Muxin's virtual ones have `virtual: true`); pass `display` to `desktop_screenshot` and `desktop_input` to use one. `desktop_windows(machine_id)` lists the apps' windows (Windows, Macs, Linux on X11); `display: "window:<id>"` shows and uses just that one, even while it's covered (a minimized one is restored, and clicks or keys bring it to the front). `desktop_add_display(machine_id, width?, height?, name?)` adds a virtual monitor to the desktop (Linux and Macs), as if another screen were plugged in, and `desktop_remove_display(machine_id, display)` takes it away. `desktop_set_display(machine_id, display, width?, height?, scale?)` changes a monitor's resolution (one of its `modes`) or the desktop's scale on it (`scales`; on Linux X11 one scale for all monitors; on Windows its Display settings' steps, 1.25 and so on, with the one Windows recommends as `recommended_scale`), on Linux, Macs and Windows: a 4K monitor at scale 2 reads like 1080p and stays sharp. They change the user's real desktop: only when asked.
- `desktop_fit_display(machine_id, width, height, display?, retina?)` makes one of a Mac's screens the size of a view (points; Retina unless `retina: false`): the Mac gets a virtual monitor of that size, which the screen (`display`, by default the main one) then mirrors, in its place. Its desktop is laid out for the view, as if the Mac were plugged into the screen the view is on (2560×1440 Retina: a 5K display). It returns the monitor standing in for the screen, listed by `desktop_displays` with `virtual: true`, `fit: true` and `mirrors` (the screen's id; the screen itself isn't listed meanwhile): pass its id as `display` to see and use it. Again with another size changes it where it is. `desktop_remove_display` on it gives the screen its own size back, and the Mac does by itself once nobody has watched its desktop (an open desktop, a screenshot, of any of its screens) for a minute. Each screen is fitted on its own, so a Mac can have several fitted at once. It's what **Fit** above a Mac's desktop does in the app, where it follows the view's size. It changes the user's real desktop: only when asked.

## Cloud machines

Muxin can create DigitalOcean droplets in the user's account and add them to the user's machines (signed in from Settings › Cloud: an API token, the browser, or doctl).

- `cloud_options` shows the sign-in, regions, sizes with hourly and monthly prices, and the defaults.
- `cloud_create(name, region?, size?)` creates one, sets it up (the user's account and SSH key; Docker, git, gh; Node with Claude Code and Codex; Tailscale, as the user's settings say) and adds it to the user's machines. **It costs money every hour it exists:** tell the user the size and price and get their OK first.
- A new cloud machine is one of the user's machines from the moment DigitalOcean makes it, before it has started: `status` is `manual`, `host` is empty and `cloud.power` is `starting`, until it has an address. It's billed from that moment. So when `cloud_create` fails, stops waiting or is cut off (Muxin quit, a crash), look at `status` before creating again: if the machine is listed, the droplet exists, `cloud_usage` counts it and `cloud_destroy` deletes it. Muxin fills in its address at a machine check once it has started; what was in `install` isn't installed then (use `recipe_apply`). One that hasn't started ten minutes after it was created is in `status.attention` (`cloud-starting-<machine id>`): tell the user what it costs and ask whether to destroy it.
- When DigitalOcean's answer to a create is lost (a timeout, an error of its own), the droplet may have been made all the same. `cloud_create` then looks for it itself, for up to about three minutes, and ends one of two ways: the machine is there, or "DigitalOcean made no droplet for it, so nothing is billed" (create it again). It tells its droplet by name, region, size and when DigitalOcean made it; one of the same name made at another time isn't taken for it. When it can't find out (DigitalOcean can't be asked, or two droplets of that name were made in the same minute), `status.attention` has `cloud-asked-<droplet name>` with why, until a machine check (`check_machines`, `status` with `refresh: true`) settles it; show that item to the user. While one is open, creating a machine of the same name is refused: wait, don't pick another name to get around it.
- A check waits for this catching up (twenty seconds at most), so after `check_machines` the machines and `attention` are level with DigitalOcean. `check_machines(machine_id)` on a machine that's `starting` asks DigitalOcean about it: it gets its address and is checked if it has started, and comes back as it stands if not.
- `cloud.power` `gone` (diagnostic `cloud-gone`, `attention` `cloud-gone-<machine id>`): DigitalOcean has no such droplet in the account Muxin is signed in to. It was deleted there, or the sign-in is another account's or team's. Tell the user; `cloud_destroy` takes it out of the machines.
- `cloud_power(machine_id, "on"|"off")`: a powered-off droplet is still billed. Only `cloud_destroy` stops the charges. One that's still `starting` has nothing to power yet, and is refused.
- `cloud_usage` says what they cost: each one's hourly rate, monthly cap, this month and since created (destroyed ones this month too), the totals, and the account's DigitalOcean bill when the sign-in may read it.
- `cloud_destroy(machine_id)` deletes the droplet and everything on it. Confirm first and make sure work there is pushed. A droplet DigitalOcean is still making can't be deleted yet: it asks again for up to two minutes, and if that isn't enough the machine stays listed (and billed) and the error says to destroy it again in a few minutes.
- A cloud machine's `cloud` field (in `get_machine`) has its region, size, price, cost so far and how long it has been idle.

The CLI equivalents are `muxin cloud options|create|usage|power|destroy|login|logout`.

## VMs on the user's machines

Muxin can make a VM on one of the user's machines and add it to them, shown under that machine: Windows (11, 10, Server 2025 or 2022) in Docker with KVM on a Linux x86-64 machine, or Linux (Ubuntu, Debian, Fedora, Alpine, Arch) as a container with ssh on any machine with Docker, this computer included. Muxin sets up ssh with this computer's key and its agent there, so sessions, files, `workspace_exec` and the desktop work like on any machine.

- `vm_options` lists the machines that can run VMs (and which systems, or why not), the system ids and the defaults.
- `vm_create(name, system, host?, cpus?, memory_gb?, disk_gb?)` makes one; the result names the new `machine_id`. Linux is ready in under a minute. Windows downloads and installs itself, 15-30 minutes the first time: pass `wait: false` and poll `get_operation`. Until it answers, its `unreachable.kind` is `"installing"`.
- `machine_power(machine_id, "on"|"off"|"restart")` starts, stops or restarts it (Windows gets two minutes to shut down cleanly); `vm_destroy(machine_id)` deletes its container and disk and removes it from Muxin. A machine's `vm` field says Muxin made it (and so can destroy it).
- It uses the user's machine, memory and disk: make one when asked, or when a task needs a fresh machine (a clean Windows to test an installer on, say), and destroy it when the task is done unless the user wants it kept. Copy out anything worth keeping first.
- Each VM gets a UDP port on its host forwarded to it (its `direct_address`), so `direct_connection(machine_id, true)` works for it like for any machine. A Linux VM's CPU, memory and uptime are its container's own limits.
- A Windows VM's account password is in the user's Keychain (the app's Copy password button); you don't need it: ssh uses the key.

**"Test this on a clean Windows machine."**

1. `vm_options`: a host that lists `windows-11`. None: say Windows VMs need a Linux machine (x86-64) with Docker and KVM.
2. `vm_create(name: "win-test", system: "windows-11", wait: false)`, then poll `get_operation` until it's done (15-30 minutes).
3. Work there: `workspace_create(machine_id: "win-test")` and `workspace_exec`, or `copy_files` and `session_start`.
4. `vm_destroy("win-test")` when you're done, unless the user wants it kept.

The CLI equivalents are `muxin vm options|create|destroy` and `muxin power <machine> on|off|restart`.

## Recipes: what a machine has installed

A component is one thing a machine can have: git, Docker, the GitHub CLI, Node.js, a language, an agent CLI, Tailscale. Each has a check that says whether it's there, an install step, sometimes an update step, the components it requires, the systems it works on, and whether its steps need root. A recipe is a list of component ids. Muxin has 22 built in: `git`, `docker`, `gh`, `node`, `uv`, `python`, `go`, `rust`, `php`, `ruby`, `java`, `unzip`, `bun`, `deno`, `dotnet`, `claude`, `codex`, `gemini`, `opencode`, `amp`, `pi`, `tailscale`.

A Muxin built without the `recipes` feature (a headless build made with `--no-default-features` alone) has neither these two tools nor `muxin recipe`: when `recipe_check` isn't among your tools, this Muxin doesn't have them.

- `recipe_check(machine_id, components?)` says which components a machine has: its `os`, and each component as `present`, `missing` or `unsupported` (it has no steps for that system). Omit `components` for all of them. What a component requires is checked too, and listed before it: `["claude"]` answers for `node`, then `claude`. Every check runs in one script in the user's login shell, so tools from Homebrew, mise, nvm or `~/.local/bin` count. It uses no network and changes nothing. Read-only.
- `node` is `present` from Node.js 22, which the agent CLIs need. An older Node.js is `missing`, and applying installs 22.
- `recipe_apply(machine_id, components, update?)` installs what's missing, as an operation. It checks first, installs in order (each requirement before what needs it, otherwise the order given), and checks each one again. The result's `components` has one entry each, requirements included: `already`, `installed`, `failed`, `skipped` (not tried: `error` says why, often with a `hint`) or `unsupported`. Nothing is removed or rolled back, so a second run changes nothing.
- With `update: true` it also updates what's there and has a newer version out, and only that: `updated`, or `current` when there's nothing newer. Only the agent CLIs (`claude`, `codex`, `gemini`, `opencode`, `amp`, `pi`) have an update step; they ask npm. Other components that are there stay `already`, and without `update` nothing is updated.
- It fails with `operation_failed` when any component is `failed` or `skipped`. The others may have installed all the same: the error's `details.components` has every result, and its `hint` is the first one a component gave. `failed` means its step failed, or finished while its check (when updating, its up-to-date test) still fails; the operation's `log_tail` has the step's output.
- **Root.** Steps never call sudo themselves. On Linux a component that needs root runs through `sudo -n`. When sudo asks for a password it's `skipped` with nothing of it run, and so is whatever requires it. Pass the hint on (passwordless sudo for the user there, or installing it by hand); don't work around it. The agent CLIs install as the user when the user can write where the step writes: the folder of the copy on PATH when there is one (an update writes there), else npm's own (theirs with a Node.js from mise, nvm or Homebrew). Otherwise they install as root. On a Mac every step runs as the user, and packages come from Homebrew.
- **Systems.** Steps are `sh`, for Linux and macOS. On Linux they're tested on Ubuntu, Debian, Fedora, Alpine and Arch. `deno` and `amp` have no build for Alpine: they're `failed` there, and the log says so. On Arch, a machine whose package lists are old is `failed` with a line asking for `sudo pacman -Syu` first: Muxin doesn't upgrade a whole system to install one tool. `docker`, `python`, `go`, `php`, `ruby`, `java`, `dotnet` and `tailscale` have Linux steps only. On a Windows machine everything is `unsupported` and nothing runs.
- `tailscale` only installs it: joining a tailnet takes a key or the user's approval. `docker` also adds the user to the `docker` group.
- A machine accepts one changing operation at a time; `busy` means wait and retry. It waits by default, up to `timeout_secs` (900). One component's step may take 15 minutes, so a long recipe can outlast that: `finished` is false then, and `get_operation`'s log ends with a line per component.
- **New machines.** `cloud_create` and `vm_create` (Linux) apply their `install` list the same way once the new machine answers ssh, inside the operation that makes it. A component that doesn't install is a `!` line in that log, with the `muxin recipe apply` command that tries again, and the machine is still ready. Both take any component's id, and refuse one that isn't.
- **In the app.** A machine's page has a Components card: what's there, **Install** for the missing ones the user picks, **Update** for the agent CLIs. The user can save what's picked as a recipe (a name and component ids, kept in `recipes.json`), apply a saved one from that page or the command palette (⇧⌘P, which also has the Components card and its Update), or pick one in Add machine, which applies it once the new machine answers. Each is the same `recipe` operation as `recipe_apply`, so you may find one running that you didn't start (`busy`). No tool lists, saves or applies a saved recipe: pass component ids, and when the user names a saved recipe, ask which components it holds.
- `recipe_apply` installs software on the user's real machine, some of it as root. Do it when the user asked for exactly that; otherwise say which components you'd install and ask. `recipe_check` is fine any time.

**"Put Claude Code and the GitHub CLI on beelink."**

1. Call `recipe_check(machine_id: "beelink", components: ["gh", "claude"])`. It answers for `gh`, `node` and `claude`. If all three are `present`, say so and stop.
2. Call `recipe_apply(machine_id: "beelink", components: ["gh", "claude"])`. The user asked for exactly this, so don't ask again.
3. Report each component's result. For one that's `skipped` or `failed`, give its `error`, and its `hint` verbatim.

The CLI equivalents are `muxin recipe check <machine> [ids]` and `muxin recipe apply <machine> <ids> [--update]`. `apply` prints its log as it goes, waits until it's done (the CLI's own process does the applying, so it has no `--no-wait`), and exits 1 when anything failed or was skipped.

## Schedules

A schedule runs a command, or starts an agent session, on one machine at set times. It's kept on that machine and run by Muxin's agent through the machine's own scheduler (cron on Linux, launchd on a Mac, Task Scheduler on Windows), so it runs whether or not Muxin is open anywhere. Times are the machine's own.

- `schedule_list(machine_id?)` lists them with `when_text`, `what`, `enabled`, `running` and `last_run`; `problem` says when a machine can't run them (no cron, as in a container).
- `schedule_save(machine_id, name, when, command | agent + prompt, folder?)` creates one (or changes it, with `id`). `when` is `{every: "minutes"|"hours", n}`, `{every: "day"|"weekdays", at: "09:00"}` or `{every: "week", days: ["mon", "thu"], at}`. An agent schedule starts a session the user sees like any other, waiting for them when it's done; for an agent run that finishes by itself, schedule a command such as `claude -p "..."`.
- `schedule_run(machine_id, schedule_id)` runs one now; `schedule_log(machine_id, schedule_id, started?)` gives its last runs and one run's output.
- `schedule_delete(machine_id, schedule_id)` removes one with its history.
- They run unattended on the user's machines: create one only when asked, and say what it runs and when.

The CLI equivalents are `muxin schedule ls|add|rm|run|log`.

## Several machines at once

- `run_on_machines(machine_ids, command, timeout_secs?)` runs one shell command on each machine, in its login shell from the home folder, without a terminal (nothing interactive). It waits for all of them and returns each one's `exit_code`, `error` and `operation.log_tail`. It runs as the user on their real machines: only when asked, and show the command first.
- Snippets are commands the user saved in Muxin to run with one click (the Run page, the palette, a terminal's Snippets menu), each with a `name`, a `command` and a `folder` (`""` for none), kept in `config.toml` as `[[settings.snippets]]`. `snippet_list` lists them; `snippet_run(name, machine_ids)` runs one like `run_on_machines` (only when asked, and show its command first); `snippet_save(name, command, folder?, replacing?)` adds or changes one and `snippet_delete(name)` deletes one, only when asked. Names are unique, ignoring case.
- A diagnostic's `actions` say what Muxin can do about it, the likely fix first, each with a `label` and a `kind`: `runner_update`, `runner_start`, `runner_restart` and `runner_logs` are `runner_action` on its `runner_id`; `runner_install` is `install_runners`; `machine_restart` is `machine_power(machine_id, "restart")`; `open_services`, `open_processes` and `open_files` are `machine_services`, `machine_processes` and `list_files`; `open_settings` is `github_scopes`. `hint` says how to do it by hand.
- `status.attention` and `get_machine`'s diagnostics include `reboot-required` (a Linux machine's updates want a restart) and `failed-services` (systemd units that failed, by name). Read their logs (`logs_read(kind: "service")`) before suggesting a fix.
- Disk space: `disk_free_bytes` is free right now. On a Mac, `disk_available_bytes` is what Finder calls available: that, plus what macOS clears by itself when the space is needed (caches, local snapshots, purgeable files). A Mac's `low-disk` goes by `disk_available_bytes`, and its message names the volume (`/System/Volumes/Data`) and both figures.
- A warning a machine is meant to have (`low-disk` on a NAS whose system volume is small by design) can be ignored: `ignore_warning(machine_id, warning)` drops it from its diagnostics and from `attention`, and `get_machine`'s `ignored_warnings` lists the ones ignored (`ignored: false` shows one again). It's saved in `config.toml` as `ignore_warnings`. Only when asked.
- A machine can run on another of the user's machines: `get_machine`'s `parent` names that machine, with `relation` `"vm"`, `"container"` or `"inside"` (kind unknown), or `"through"` when ssh only goes through it (a jump host). `container` is the Docker container it runs in there, and `containerState` that container's state. When it can't be reached because of that, `unreachable.kind` is `"host-down"` (the machine it's on is off) or `"stopped"` (its container isn't running): start that machine, or its container.
- `machine_power(machine_id, "on"|"off"|"restart")` starts, stops or restarts the container a VM runs in (stopping gives it two minutes to shut down cleanly), or powers a cloud machine. On any other machine, `off` and `restart` ask its own system, through its agent, and the operation follows it going down and coming back; `on` can't turn one on, so use `wake_machine`. They end its running jobs, and its agent sessions until it's back: they come back then, Claude Code and Codex continuing their conversations. They don't act on this computer. When sudo wants a password it fails with a hint to use the Muxin app, which asks for it. A Mac with FileVault waits for its password at its own screen after a restart. It changes the user's machines: only when asked.
- `wake_machine(machine_id)` wakes a machine. One that's `asleep` is reached (which wakes it for a moment) and woken for real by its agent, as a key press there would: `awake` says whether it is now, and `message` says why not (a laptop with its lid closed can't stay awake). Otherwise it sends Wake on LAN to a machine that's asleep or off, from this computer and from online machines on its network (`sent_from`). That works once Muxin has seen the machine's network card (while it was on) and when the machine is set up to wake that way; Muxin checks it again after 20 and 40 seconds. It wakes the user's machine: only when asked.
- The CLI equivalents are `muxin run --on a,b -- <command>` (`--all` for every machine online; it exits 1 when any failed), `muxin snippet ls|add|rm|run`, `muxin wake <machine>` and `muxin power <machine> on|off|restart`.

## Logs

- `log_sources(machine_id)` lists what a machine has to read: its system log (`kind: "system"`; `"kernel"` on Linux), log files (`readable: false` for root-only ones), Docker containers and running services (`user: true` for the user's own units).
- `logs_read(machine_id, kind, target?, lines?, filter?)` returns a log's last lines (200 by default): a file's path, a container's name or id, a unit as `target`. Use it to find out why something failed before guessing. Read-only.
- The CLI equivalent is `muxin logs <machine> [--list | --kernel | --file <path> | --unit <name> [--user] | --container <name>] [-n N] [--grep X] [--follow]`.

## Services and containers

- `machine_services(machine_id)` lists a machine's services (systemd on Linux, with `at_boot` and `user: true` for the user's own; Homebrew's on a Mac) and Docker containers, failed ones first.
- `service_action(machine_id, name, action)` starts, stops or restarts one, or `enable`/`disable` whether a systemd service starts at boot. It changes the user's machine: only when asked, and say so before stopping anything that could cut the machine off (ssh, tailscaled, the network). The system's services need root: when sudo wants a password it fails with a hint to use the Muxin app, which asks for it; pass that on.
- Each running service and container has `cpu` (percent of one core) and `memory` (bytes); `machine_services` also lists Docker `images` and Compose projects (`compose`, with their files).
- `docker_run(machine_id, image, name?, ports?, env?, volumes?, restart?, command?)`, `docker_pull(machine_id, image)` and `compose_action(machine_id, project, "up" | "down" | "restart" | "pull")` (with `service`: `"start" | "stop" | "restart"` that one service) run as operations and wait by default (their `log_tail` has Docker's output). They change the user's machine: only when asked. `service_action` removes a container (`remove`) too.
- `compose_project(machine_id, project)` describes a Compose project's parts: each service's image, ports, what it waits for (`depends_on`), networks, volumes and mounted files, health check, and its containers' state. Read it before changing a project. The app draws the same as a picture (Services › Compose, a project).
- `machine_processes(machine_id)` lists the busiest few hundred processes (pid, user, name, command, `cpu` in percent of one core, `memory` in bytes, `seconds` running, `gpu_memory` on NVIDIA, `yours`) and the machine's `gpus` (name, `busy` percent, memory used and total). `process_signal(machine_id, pid, signal: "stop"|"kill")` ends one: only when asked, and name the process first. Another user's process needs root; when sudo wants a password it fails with a hint to use the Muxin app.
- Read a failing service's log first with `logs_read(machine_id, kind: "service", target: "<unit>")`; a Compose project's with `kind: "compose", target: "<project>"`.
- The CLI equivalents are `muxin services <machine> [start|stop|restart|enable|disable <name> [--container]]`, `muxin ps <machine>` and `muxin kill <machine> <pid> [--force]`.

## Files

- `list_files(machine_id, path)` lists a folder on any Linux or macOS machine, this computer included.
- `copy_files(from, paths, to, to_dir)` copies files and folders from one machine to another, through Muxin, so the machines don't need to reach each other. Files with the same names in `to_dir` are replaced: `list_files` it first, and confirm with the user before overwriting. It waits by default; with `wait: false`, poll `get_operation` (its `progress`: bytes `done` of `total`), and `cancel_operation` stops a copy (`cancellable`).
- The CLI equivalents are `muxin files <machine>:<folder>` and `muxin cp <machine>:<path>... <machine>:<folder>`.
- Text copied on the user's Mac is shared with machines that have a desktop, and back, when the user has that on (Settings › Clipboard). Don't rely on it to move data; use `copy_files`.

## Muxin itself

- `muxin updates` (`--json`) says whether a newer Muxin is out and how to update this copy: a command (Homebrew, the AUR) or the file to download. Read-only; installing is the user's call.
- `muxin quit` quits the running app, whose window may be closed (it keeps running with an icon in the menu bar or tray). Sessions keep running on their machines. Only when asked. Opening `muxin` while it runs only brings its window forward.

## Don'ts

- Don't edit `config.toml` or `state.json` by hand while the tools can do it.
- Don't pass tokens around. Muxin gets registration tokens itself from the user's `gh` login.
- Don't use `delete_files: true` unless the user wants the runner's folder gone.
- Don't leave workspaces behind, and don't turn workspaces on for a machine (`workspace_allow`) unless the user asks.
- Don't wake a machine that's asleep, or check it by name to see whether it is, unless the user asks: it's asleep on purpose.
