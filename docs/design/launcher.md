# Launcher

How devlore starts an agent in an issue's worktree, knows whether it is still running, and stops it (decision [0028](../decisions/0028-devlore-launches-agents-orca-optional.md), issue #12), and how a human sees it (presence). Two launchers exist: `local` (issue #12) and `orca` (issue #15, [below](#the-orca-launcher-and-presence)).

## The `Launcher` trait

`crates/devlore-launch` has four operations:

| Operation | `local` does | `orca` does |
| --- | --- | --- |
| Prepare a worktree | `git worktree add` at `<paths.worktrees>/<repo>/<issue>`, or reuses the worktree that is already there, uncommitted files included | The same, with git |
| Start a run | Spawns `devlore run supervise`, which starts the agent's headless command in the worktree. Returns once the run is live, and never waits for the agent | Opens an Orca terminal in the worktree running `devlore run orca-agent`, which starts the agent's command |
| Check liveness | Tries the run record's file lock | Asks Orca whether the recorded terminal exists and its agent runs |
| Stop a run | SIGTERM to the run's process group, a bounded wait, then SIGKILL | Asks Orca to close the terminal |

A run is always looked at and stopped through the launcher its record names (`launcher` in `run.json`), whichever launcher new runs start through.

The pure parts are in `devlore_core::run`: paths, branch names, the run record, the prompt, and which environment variables an agent must not inherit.

## Worktrees and branches

- **Path:** `<paths.worktrees>/<repo>/<issue>`, where `<repo>` is the name part of `forge.repo` (the main checkout's directory name when that is unset). `paths.worktrees` is required, e.g. `~/dev/worktrees`.
- **Branch:** the PR's head branch once a PR exists. Before that it is `<branches.task_prefix><n>-<slug>` (`task/` by default), with the slug taken from the issue title: `task/42-export-campaign`.
- **Git arguments:** the branch and the worktree path come from config and the forge, so each goes after `--end-of-options`, or as `-b`'s value. A task or target branch starting with `-` is refused before git runs: `git worktree add -b` hands the branch on to `git branch` without `--`, where it would be read as an option.
- **Created from:** an existing task branch is reused (local first, then `origin/<branch>`). Otherwise the branch is created from the PR's target branch, or, when there is no PR yet, from the branch the PR will target: the milestone's branch for an issue in a started milestone, else the forge's default branch (`repo_info`; issue #14). `origin/<base>` is used when it exists, after a best-effort `git fetch origin`.
- **Never the main checkout.** A worktree path that is the main checkout, or anywhere inside it, is refused. `start` also refuses any worktree whose git directory is the repository's own.

## Runs

One run per worktree. The run record lives at `<worktree gitdir>/devlore/run.json` (`git rev-parse --git-dir` in the worktree), so it goes away with the worktree:

```json
{
  "launcher": "local",
  "issue": 42,
  "role": "reviewer",
  "mode": "fix-check",
  "agent": "codex",
  "pid": 48211,
  "pgid": 48210,
  "supervisor": 48209,
  "boot_id": "662e1dd4-4e56-4d02-82e9-0b00e39fd125",
  "leader_start": "1834521",
  "started": "2026-12-20T10:15:00Z",
  "log": "/home/me/.cache/devlore/runs/content-planner/42/20261220T101500-reviewer.log",
  "end": { "at": "2026-12-20T10:21:13Z", "outcome": "exited", "code": 0 }
}
```

`boot_id` is the boot the run started in (Linux: `/proc/sys/kernel/random/boot_id`; macOS: `sysctl -n kern.boottime`). `leader_start` is when the process group's leader started (Linux: field 22 of `/proc/<pgid>/stat`; macOS: `ps -o lstart=`, to the second). They tell this run's processes from later ones that got the same ids. `end` is written when the run ends. `outcome` is `exited` (with `code`), `killed` (with `signal`), `stopped-by-user`, or `failed` (the agent never started, with `error`). A record with no `end` belongs to a run that is still going, or whose supervisor was killed.

- **Agent and prompt:** the role's agent is `roles.<role>.agent`, and its command is `agents.<agent>.command`, split into words like a shell would (`codex exec`). The program must be on `PATH`, or be a path, before anything is created. Otherwise `run start` fails, naming the program and the config key. The prompt goes to the agent's stdin: the role text as `devlore role show <role>` prints it, a `---` line, and then the `next` action as one line of JSON, last.
- **Logs:** stdout and stderr together go to `<paths.cache>/runs/<repo>/<issue>/<YYYYMMDDTHHMMSS>-<role>.log`, with the time in UTC. A run that starts in the same second as an earlier run of the same role (a crashed run started again at once) gets `<YYYYMMDDTHHMMSS>-<role>-2.log`, `-3`, and so on, so no two runs share a log. `paths.cache` defaults to `$XDG_CACHE_HOME/devlore`, else `~/.cache/devlore`.
- **`via`:** `run start` refuses a role whose `roles.<role>.via` is `subagent`, because the orchestrator runs that role itself. So a role never runs both ways. It also refuses a role whose `via` is unset (in config and in the `next` action), naming `roles.<role>.via`: the `devlore-build` skill stops and reports an action with no `via`, and `run start` doesn't guess either.
- **Log files** are created with mode `0600`: they hold whatever the agent printed.

### The supervisor and its lock

`devlore run supervise` is a small process that runs in its own session. It takes an exclusive `flock` (through `fs4`) on `run.json` and holds it for the whole run. The first thing it does under the lock is rewrite the record as its own run's, with no process ids and no `end`, so the previous run's ids are never read under the new run's lock. It rewrites the record in place on the locked file, because an atomic rename would move the record to a new inode without the lock. The OS frees the lock when the supervisor exits, however it exits, and on reboot.

| The lock is | The run is |
| --- | --- |
| free | stopped (or there never was one) |
| held | live |
| impossible to check (the record can't be opened or locked), or held while the record can't be read | live, with the reason reported |
| free, but the record has no `end` and its process group still has a running member | live, with the reason reported, unless the record is from another boot or the group's leader is a later process with the same pid (its start time isn't `leader_start`): then the group is someone else's, and the run is stopped |

devlore never decides from a pid alone. The last row only ever makes devlore more cautious. A record without `boot_id` or `leader_start` (written by an older devlore) can't be told apart from a later group, so it stays live.

When a run counts as live only because devlore can't tell, `run stop` can't help: it only signals a run it can verify. So the refusal doesn't suggest it. It says to check that no agent is still working in the worktree (naming the process group), and then to remove the run record, with its path.

`run start` spawns the supervisor detached and sends it the run's details on a pipe. A detached thread reaps the supervisor when it exits, so a long-lived caller (a test, the runner) is never left with zombies. `run start` returns when the supervisor writes `ready` on its stdout, which it does after it holds the lock, has started the agent and has written the record. If the supervisor exits before that, the start fails. Whatever the supervisor recorded then already has an `end`, so it never looks live.

### Process groups, stopping and orphans

Under the lock, the supervisor first reads the previous record. If it has no `end` and its process group checks out as still running (the last row of the liveness table), it says `busy`, leaves the record alone and starts nothing. Otherwise it starts a **watchdog** (`devlore run supervise --watchdog`) as the leader of a new process group and writes the group (`pgid`, `leader_start`) to the record before the agent exists; if that write fails, it kills the watchdog and starts no agent. It then starts the agent in that group, with its working directory set to the worktree. Everything the agent spawns joins the group too.

- **When the agent exits,** the supervisor SIGKILLs whatever is left in the group, including the watchdog. It writes `end`, and only then reaps the watchdog and exits, which frees the lock. So a record with no `end` always names a group whose leader hasn't been reaped, and whose id therefore can't belong to anyone else.
- **`run stop <issue>`** sends SIGTERM to the group, waits up to 10 seconds, and then sends SIGKILL. A held lock alone doesn't prove the recorded group is the run's: a `run status` or `run start` checking liveness holds the lock for an instant on a record that may have ended long ago, and a new supervisor holds it before it has written its own ids. So right before each signal, `run stop` checks the record it reads while the lock is held: it has no `end`, its supervisor is alive, the group's leader is that supervisor's child (Linux: `/proc/<pgid>/stat`; macOS: `ps -o ppid=`), and the leader started at `leader_start`. If the record doesn't check out, it looks again for a second (the lock may be a moment's), and then gives up without signalling anything. What remains is the instant between the last check and the signal.
- **Stopped by user.** `run stop` leaves a stop marker right before its SIGTERM, and removes it if it sends none. The supervisor sees the marker when the agent exits and records `stopped by user`. A run that ends by itself before `run stop` signals it is recorded as it ended. If the supervisor couldn't record it (it was killed), `run stop` writes `stopped by user` once the lock is free and the run's group is gone, waiting out the watchdog's grace. If the group still runs then (an agent that ignores SIGTERM, with the watchdog killed too), it writes no `end`, so the run still counts as live, and says so.
- **If the supervisor is killed,** even with SIGKILL, the watchdog sees end-of-file on the pipe that only the supervisor writes to. It sends SIGTERM to the group, waits 2 seconds, and then sends SIGKILL to the group, itself included. So the agent never keeps working in a worktree that looks free. The watchdog blocks SIGTERM, SIGINT and SIGHUP. This works the same on Linux and macOS and needs no `unsafe` code.
- **What still escapes:** a process that moves itself to another session or group (a daemon), and killing the supervisor and the watchdog together. The second case is caught by the last row of the liveness table. Windows process groups are out of scope (ADR 0024).

On Linux, "still running" is read from `/proc`, and a zombie doesn't count: in a container whose init never reaps orphans, a dead agent stays a zombie but can't touch the worktree. On macOS it is `kill(pgid, 0)`, and launchd reaps orphans.

### What an agent inherits

The agent inherits devlore's environment: `PATH`, `HOME`, and the tokens of the identities its role's `devlore` commands act as. Every build command acts as `agent`; `review submit`, `fixcheck submit`, `ruling submit` and `milestone review submit` also act as `reviewer`. So the reviewer, the tie-breaker and the integration reviewer get `agent` and `reviewer`, and the developer, QA, the drift check and the sequencer get `agent` only (`devlore_core::run::role_identities`).

Removed when the agent starts:

- the variables that can hold the human's token: `DEVLORE_TOKEN_HUMAN`, the variable `human.env` names, and `GH_TOKEN`, `GITHUB_TOKEN`, `GH_ENTERPRISE_TOKEN`, `GITHUB_ENTERPRISE_TOKEN` and `GITEA_TOKEN` (unless the `auth.<id>.env` of an identity the role uses names one of them);
- the token variables of every identity the role doesn't use: `DEVLORE_TOKEN_<ID>` and its `auth.<id>.env`, and any other `DEVLORE_TOKEN_*` that is set, unless an identity the role uses reads the same variable.

This is hardening, not a boundary. The agent runs as the same OS user, so it could still read the human's keychain entry, token file or `gh` login, or another identity's keychain entry or token file, itself. devlore never hands these to it, and every write an agent makes goes through `devlore`, which only uses the identities' tokens (ADR 0006).

So **role separation between agents rests on the role texts.** A developer agent that reads the reviewer's keychain entry or token file could submit a review as `reviewer`; nothing in the OS stops it, because every agent runs as the same user. What keeps a developer from reviewing its own work is that its role text tells it not to, and that every result is an event on the forge, attributed and visible to the human.

### Launched runs can't record the human's decisions

The supervisor sets `DEVLORE_RUN=<issue>:<role>` in the agent's environment. `spec approve`, `pr approve` and `escalation resolve` (the human's decisions, recorded by the agent identity with `"via": "chat"`), `milestone start` and `milestone configure` (issue #14), and `stage set` refuse inside a launched run, before they read or post anything, with exit status 1:

```
human decisions can't be recorded from a launched agent run; ask the human
```

A process is in a launched run when any of these holds:

- `DEVLORE_RUN` is set;
- its session leader or one of its ancestors is a `devlore run supervise` process (Linux: `/proc/<pid>/cmdline`; macOS: `ps -o args=`). The supervisor calls `setsid` first (and refuses to start the run if it can't lead a session), so its pid is the session id of the watchdog, the agent and everything they start: moving them to the run's process group changes their group, not their session. An agent that clears the variable is still caught, and so is one that starts a session of its own, as the supervisor's descendant. This needs no config, so it holds whatever config the agent's `devlore` reads;
- its session id or one of its ancestors (Linux: `/proc/<pid>/stat`; macOS: `ps -o ppid=`) is the supervisor pid of a live run under `<paths.worktrees>/<repo>/`. That catches an agent whose supervisor was killed.

The check fails closed: when that scan can't tell (the repository's name can't be worked out, the worktrees directory can't be read, or a run counts as live without a record that names its supervisor), the command refuses too. Without `paths.worktrees` there is nothing to scan, and the first two checks decide; that is the only case that skips the scan.

The binary makes the check in `main`, for those commands, before it calls them; the library's commands (`build_cmd`, `milestone_cmd`) don't read the process environment for it. So a long-lived process that runs commands in threads (the milestone runner, a test) never decides from a variable another thread or the test harness set, and the runner never sets `DEVLORE_RUN` itself: only a run's supervisor does, for its own agent.

This is hardening against an agent that a prompt injection (text in an issue, a PR or a file) or plain confusion talks into "approving", not a security boundary. A same-user process set on evading it can detach from the supervisor (a daemon in a session of its own) and drop the variable, or read the human's token itself. The real boundary is the human's own approval on the forge, with branch protection requiring it: `devlore forge protect` ([forge.md](forge.md#native-protection-as-a-backstop), which also lists what protection can't stop on each forge).

## The orca launcher and presence

Issue #15; ADR 0028. Both are optional: devlore works fully without Orca.

### Picking backends

`launcher` and `presence` are personal settings, `auto` by default. `auto` picks `orca` (for both) when an `orca` CLI is on `PATH` and its app answers `orca status` with `{"ok": true}` within 2 seconds (an `orca` that exits 0 with anything else hasn't answered); otherwise `local` and `none`, with the reason `doctor` shows: `orca CLI not on PATH` or `orca app not running`. `launcher: orca` (or `presence: orca`) set explicitly when Orca isn't there is an error naming why: `run start` refuses, and `doctor` marks the row failed. Under `auto`, when Orca answers but then opens no terminal, the run may start with the `local` launcher instead (with a warning on stderr), but only when no agent can be running in an Orca terminal: either the `orca` program couldn't be run at all (nothing reached Orca), or devlore withdrew the run's request before any wrapper claimed it (below). Otherwise (a timeout, an answer without a terminal id, after the request was claimed) `run start` fails and records the run without a terminal id, so it counts as live until devlore can tell. Only `run start` (and the milestone runner) asks Orca whether it answers; reading or stopping a run only needs the CLI on `PATH`.

### The orca CLI (an assumption)

Orca's CLI isn't documented anywhere devlore's authors could read, so devlore assumes the small interface below, and builds every `orca` command line in one place (`devlore_launch::orca::OrcaCli`), so it can be adapted when the real interface is known. Each call passes `--json` and expects one JSON object on stdout and exit status 0; anything else is a failure. Every value goes as `--key=value`, so none can be read as an option, and a terminal's command is passed as separate arguments after `--`, never as a shell string.

| Call | Answer |
| --- | --- |
| `orca status --json` | `{"ok": true}` |
| `orca terminal open --json --cwd=<dir> --title=<t> -- <argv…>` | `{"terminal": "<id>"}` |
| `orca terminal show --json --id=<id>` | `{"exists": bool, "running": bool}` |
| `orca terminal close --json --id=<id>` | `{}` |
| `orca card move --json --repo=<orca.repo> --issue=<n> --column=<c>` | `{}` |
| `orca tab open --json --repo=<orca.repo> --url=<url>` | `{}` |
| `orca card unread --json --repo=<orca.repo> --issue=<n>` | `{}` |

The CLI runs with a short allowlist of environment variables (`PATH`, `HOME`, `USER`, locale, `TMPDIR`, display and session-bus variables): no token of any kind reaches it. A question (`status`, `terminal show`) that hasn't finished in 2 seconds, or an action in 10, is killed with its process group and counts as "Orca did not answer".

### Orca runs

`run start` through Orca writes the run's request (prompt, agent command, environment changes, log path) to a new file in the worktree's git directory, `<gitdir>/devlore/orca-request-<stamp>.json`, created exclusively with mode 0600, and opens a terminal running:

```
devlore run orca-agent --request <file> -- <agent command…>
```

The agent's command is repeated after `--` so the terminal shows what runs; the wrapper refuses to start if it isn't the request's. **Claiming.** Before it uses the request, the wrapper renames it atomically to `orca-claimed-<stamp>.json`; when Orca doesn't confirm the terminal, `run start` deletes the request, and it falls back to `local` only if that delete succeeds. Exactly one of them wins: a claimed request can't be withdrawn, and a withdrawn one can't be claimed, so a terminal Orca opens late starts no agent. The wrapper:

- opens the request without following a link and checks it on the open handle (a regular file of this user's, mode 0600) before reading it from that handle, and deletes it once it has started cleanly, so the prompt never passes through Orca, a shell or a command line;
- removes the same variables the local supervisor removes (`agent_env_removals`), every `DEVLORE_TOKEN_*`, and every token variable the role's identities read (`DEVLORE_TOKEN_<ID>`, `auth.<id>.env`), because the terminal inherits Orca's environment, not devlore's, and Orca may have been started from a shell holding the human's token (`GH_TOKEN`, say). It drops them from its own process too: while any is set, it starts itself again in place (same pid) without them, so an agent reading its parent's environment finds none. It then gives the agent only the values devlore itself holds for the kept variables, which `run start` puts in the request (a variable devlore has no value for stays unset): a token value never comes from Orca's environment. The request file carries those values: it is created new with mode 0600 in the worktree's git directory, opened without following links, and deleted as the wrapper claims it, before the agent starts. It sets `DEVLORE_RUN=<issue>:<role>`;
- starts the agent in the worktree, as the leader of a process group of its own, with the prompt on stdin, and copies its output to the terminal and to the run's log (mode 0600). Since the terminal's SIGHUP doesn't reach that group, the wrapper passes it on: on SIGHUP, SIGTERM or SIGINT it ends the agent's group (SIGTERM, 2 seconds, SIGKILL), and when the agent exits it ends whatever the agent left in its group before recording the end. A SIGKILLed wrapper can't do this, and `PR_SET_PDEATHSIG` would need `unsafe` code, which the crate forbids, so liveness covers that case (below);
- records its pid and the agent's process group and start time (`orca-agent.pid`) and, when the agent exits, how it ended (`orca-end.json`), next to the run record.

`run start` writes the run record, without a terminal id (which reads as live), before it asks Orca for the terminal, so no agent ever runs without a record; once Orca answers, it rewrites the record with the terminal's id (`"terminal": "t-7"`), and removes it when nothing was started. The record has `"launcher": "orca"`. The wrapper's pid stands as the run's `supervisor` once it has started.

**Terminals devlore opened.** The run record and `orca-agent.pid` are in the worktree's git directory, where the agent can write. So `run start` also registers each terminal it opens outside the worktree, in `$XDG_CACHE_HOME/devlore/orca-terminals/` (else `~/.cache/devlore/orca-terminals/`; one file per terminal, named by the id in hex, holding the run's directory and start time), and `run stop` closes only a terminal registered for that run: a forged id in `run.json` never closes someone else's terminal. An unregistered terminal is left open (the agent's group is still ended). Every process-group signal goes through one checked helper (`devlore_launch::kill`): it refuses group 0 or 1 and devlore's own group and session, and a group named by a file only while its leader is the recorded process (its start time) and carries devlore's mark (`DEVLORE_RUN` for an Orca agent; the watchdog's command line under its supervisor for a local run).

| Orca says | The run is |
| --- | --- |
| the terminal exists and its agent runs | live |
| the terminal is gone, or its agent has ended, and the agent's process group (recorded by the wrapper, its leader's start time checked) has no running member | stopped (with how it ended, when the wrapper or `run stop` recorded it) |
| the terminal is gone (or the record has an end), but the agent's process group still runs | live (`its Orca terminal or wrapper is gone, but its agent's process group still runs`); `run stop` ends the group |
| the record has no terminal id (Orca never confirmed it) | live, with the reason, until the wrapper records how the run ended |
| nothing within 2 seconds, or an error | live, with the reason (`orca did not answer`) |
| (no `orca` on `PATH`) | stopped if the record has an end, else live, with the reason |

`run stop` asks Orca to close the terminal (only when Orca says it is live, and only a terminal devlore registered for this run). Closing it needn't end the agent, which leads a process group of its own, so `run stop` then signals that group as the local launcher does: SIGTERM, a wait (`stop_grace`), SIGKILL, checking first that the group's leader is the process the wrapper recorded (its start time). Only once the group is gone does it record `stopped by user`; a group that survives SIGKILL leaves the run live, and `run stop` says so. The terminal's own shell, which is Orca's, may still hold tokens Orca was started with: devlore can't scrub Orca's environment. A launched Orca agent can't record a human's decision: `DEVLORE_RUN` is set, the wrapper (`devlore run orca-agent --request …`) is its parent, which the guard recognises as it does a supervisor, and the wrapper's pid and the agent's process group are in the live runs' list the guard scans (a process in a live run's process group is refused too, which catches an agent whose wrapper is gone) (until the wrapper has recorded it, a live Orca run makes the guard refuse, failing closed).

### Presence

Presence is how a human sees progress on Orca's board. It is fire-and-forget: a failed call is written to `<paths.cache>/presence.log`, the latest one to `<paths.cache>/presence-failure.txt` (which `doctor` shows under the Presence row, until a later event's calls all work), and a warning goes to stderr; the command that triggered it never fails because of it, nor when devlore can't work out its environment for presence at all. After one call Orca doesn't answer in time, the command makes no more presence calls, so presence adds at most one timeout to a command.

| When | Presence does |
| --- | --- |
| An issue's stage label changes (any build command, `stage set`) | Moves its card to `orca.columns.<stage>` (nothing when the stage has no column) |
| `spec handoff` | Moves the card to the `spec` column, opens a tab on the issue, marks the card unread |
| The stage becomes `awaiting-merge` | Moves the card, opens a tab on the PR, marks the card unread |

Presence asks Orca whether it answers only when an event happens, so commands that change nothing never wait on it.

## The milestone runner

`devlore milestone run <m>` (issue #14, ADR [0030](../decisions/0030-milestone-branch-sync-through-the-forge.md)) starts runs through the same launcher, one tick at a time:

- **One runner per milestone.** It holds an exclusive lock on `<paths.worktrees>/<repo>/.milestone-<slug>.lock` for as long as it runs; a second runner (or a `milestone` tick) is refused while the lock is held. The OS frees it however the runner ends. The file holds the runner's pid and its next tick, which `milestone status` shows. `status` probes the lock with a shared lock for an instant and never creates the directory; a runner that finds the lock taken tries again for a second before refusing, so a `status` never makes a starting runner refuse.
- **Threads.** Each tick gathers the milestone's issues in threads, then starts its runs in threads, one per worktree. `git` (preparing worktrees) runs one start at a time, under a lock, so no two `git worktree add` or `git fetch` race in one repository. A start still refuses a worktree whose run is live, so two runs never share a worktree, whoever starts them.
- **The cap.** The pure tick counts the live runs in the milestone's worktrees (every member issue's, closed ones and ones whose state couldn't be read included, and the milestone PR's) and starts at most `milestone.max_parallel_issues` minus that many; the rest are queued. When some worktree's run can't be checked, nothing starts that tick. With one runner per milestone, ticks never overlap.
- **Nothing lives in the runner.** Every decision comes again from the forge and the run records. A runner killed mid-tick leaves its started runs running (their supervisors are in sessions of their own), and the next runner sees them live and leaves them alone.
- **Ctrl-C** (or SIGTERM) ends it after the current tick; a second Ctrl-C ends it at once. Its runs keep running.
- **Retries.** After each start the runner posts a `run_request` event (role, mode and the situation's key) on the issue or PR. Before a PR exists the key includes the approved spec hash, so a newly approved spec gets a fresh budget. A role that ends twice for one situation without a result isn't started a third time: `milestone status` says it waits on the human.
- **Worktrees.** An issue's worktree is made from the branch its PR targets: the milestone branch for a started milestone (`run start` does the same). The integration reviewer runs in `<paths.worktrees>/<repo>/<milestone PR>`, checked out detached at the milestone PR's head before every run (`git fetch`, `git checkout --detach <head>`, then `git rev-parse HEAD` must match; otherwise nothing starts and the next tick tries again); the sequencer in the worktree of the first issue it orders.

## Commands

```
devlore run start <issue> [--role r] [--mode m]   # prepare the worktree, start the role next asks for (or --role)
devlore run status [<issue>]                      # one issue's run, or every worktree under paths.worktrees/<repo>/
devlore run stop <issue>                          # end the live run: the agent and everything it spawned
devlore run log <issue>                           # print the latest run's log
devlore run supervise                             # internal: the process a local run lives under
devlore run orca-agent --request <f> -- <cmd…>    # internal: what an Orca terminal runs
```

`run start` with no `--role` starts what `next` asks for. It refuses when `next` isn't `run-role`, and when a run is live in the worktree:

```
$ devlore run start 42 --role developer --mode fix
refused: a run is live in ~/dev/worktrees/content-planner/42
  reviewer · fix-check · codex · started 4 min ago · pid 48211
Wait for it, or stop it with: devlore run stop 42
```

When liveness can't be determined, one more line under the run says why, and in place of the `run stop` hint the refusal says to check the run's process group and then remove the run record (`rm <path>`). `run status` prints one row per worktree (ISSUE, ROLE, MODE, AGENT, STATE, STARTED, LOG). Below the rows, one `#<issue>: …` line per run says how it ended (`exit status 3`, `stopped by user`) or why it counts as live.
