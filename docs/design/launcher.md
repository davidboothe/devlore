# Launcher

How devlore starts an agent in an issue's worktree, knows whether it is still running, and stops it (decision [0028](../decisions/0028-devlore-launches-agents-orca-optional.md), issue #12). Only the `local` launcher exists so far. The `orca` launcher comes later.

## The `Launcher` trait

`crates/devlore-launch` has four operations:

| Operation | `local` does |
| --- | --- |
| Prepare a worktree | `git worktree add` at `<paths.worktrees>/<repo>/<issue>`, or reuses the worktree that is already there, uncommitted files included |
| Start a run | Spawns `devlore run supervise`, which starts the agent's headless command in the worktree. Returns once the run is live, and never waits for the agent |
| Check liveness | Tries the run record's file lock |
| Stop a run | SIGTERM to the run's process group, a bounded wait, then SIGKILL |

The pure parts are in `devlore_core::run`: paths, branch names, the run record, the prompt, and which environment variables an agent must not inherit.

## Worktrees and branches

- **Path:** `<paths.worktrees>/<repo>/<issue>`, where `<repo>` is the name part of `forge.repo` (the main checkout's directory name when that is unset). `paths.worktrees` is required, e.g. `~/dev/worktrees`.
- **Branch:** the PR's head branch once a PR exists. Before that it is `<branches.task_prefix><n>-<slug>` (`task/` by default), with the slug taken from the issue title: `task/42-export-campaign`.
- **Created from:** an existing task branch is reused (local first, then `origin/<branch>`). Otherwise the branch is created from the PR's target branch, or the default branch (`forge.default_branch`, else `main`) when there is no PR yet. `origin/<base>` is used when it exists, after a best-effort `git fetch origin`.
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
  "started": "2026-12-20T10:15:00Z",
  "log": "/home/me/.cache/devlore/runs/content-planner/42/20261220T101500-reviewer.log",
  "end": { "at": "2026-12-20T10:21:13Z", "outcome": "exited", "code": 0 }
}
```

`end` is written when the run ends. `outcome` is `exited` (with `code`), `killed` (with `signal`), `stopped-by-user`, or `failed` (the agent never started, with `error`). A record with no `end` belongs to a run that is still going, or whose supervisor was killed.

- **Agent and prompt:** the role's agent is `roles.<role>.agent`, and its command is `agents.<agent>.command`, split into words like a shell would (`codex exec`). The program must be on `PATH`, or be a path, before anything is created. Otherwise `run start` fails, naming the program and the config key. The prompt goes to the agent's stdin: the role text as `devlore role show <role>` prints it, a `---` line, and then the `next` action as one line of JSON, last.
- **Logs:** stdout and stderr together go to `<paths.cache>/runs/<repo>/<issue>/<YYYYMMDDTHHMMSS>-<role>.log`, with the time in UTC. A run that starts in the same second as an earlier run of the same role (a crashed run started again at once) gets `<YYYYMMDDTHHMMSS>-<role>-2.log`, `-3`, and so on, so no two runs share a log. `paths.cache` defaults to `$XDG_CACHE_HOME/devlore`, else `~/.cache/devlore`.
- **`via`:** `run start` refuses a role whose `roles.<role>.via` is `subagent`, because the orchestrator runs that role itself. So a role never runs both ways.

### The supervisor and its lock

`devlore run supervise` is a small process that runs in its own session. It takes an exclusive `flock` (through `fs4`) on `run.json` and holds it for the whole run. It rewrites the record in place on the locked file, because an atomic rename would move the record to a new inode without the lock. The OS frees the lock when the supervisor exits, however it exits, and on reboot.

| The lock is | The run is |
| --- | --- |
| free | stopped (or there never was one) |
| held | live |
| impossible to check (the record can't be opened or locked), or held while the record can't be read | live, with the reason reported |
| free, but the record has no `end` and its process group still has a running member | live, with the reason reported |

devlore never decides from a pid alone. The last row only ever makes devlore more cautious.

`run start` spawns the supervisor detached and sends it the run's details on a pipe. It returns when the supervisor writes `ready` on its stdout, which it does after it holds the lock, has started the agent and has written the record. If the supervisor exits before that, the start fails. Whatever the supervisor recorded then already has an `end`, so it never looks live.

### Process groups, stopping and orphans

The supervisor first starts a **watchdog** (`devlore run supervise --watchdog`) as the leader of a new process group. It then starts the agent in that group, with its working directory set to the worktree. Everything the agent spawns joins the group too.

- **When the agent exits,** the supervisor SIGKILLs whatever is left in the group, including the watchdog, and reaps the watchdog. It then writes `end` and exits, which frees the lock.
- **`run stop <issue>`** only signals while the lock shows the run is live. While the lock is held, the supervisor hasn't reaped the group leader, so the group id can't belong to anyone else. `run stop` leaves a stop marker, sends SIGTERM to the group, waits up to 10 seconds, and then sends SIGKILL. The supervisor sees the marker and records `stopped by user`. If the supervisor couldn't record it, `run stop` writes it once the lock is free.
- **If the supervisor is killed,** even with SIGKILL, the watchdog sees end-of-file on the pipe that only the supervisor writes to. It sends SIGTERM to the group, waits 2 seconds, and then sends SIGKILL to the group, itself included. So the agent never keeps working in a worktree that looks free. The watchdog blocks SIGTERM, SIGINT and SIGHUP. This works the same on Linux and macOS and needs no `unsafe` code.
- **What still escapes:** a process that moves itself to another session or group (a daemon), and killing the supervisor and the watchdog together. The second case is caught by the last row of the liveness table. Windows process groups are out of scope (ADR 0024).

On Linux, "still running" is read from `/proc`, and a zombie doesn't count: in a container whose init never reaps orphans, a dead agent stays a zombie but can't touch the worktree. On macOS it is `kill(pgid, 0)`, and launchd reaps orphans.

### What an agent inherits

The agent inherits devlore's environment: `PATH`, `HOME`, and the identity tokens `devlore` reads when the agent runs `devlore … submit`. It does not inherit the variables that can hold the human's token: `DEVLORE_TOKEN_HUMAN`, the variable `human.env` names, and `GH_TOKEN`, `GITHUB_TOKEN`, `GH_ENTERPRISE_TOKEN`, `GITHUB_ENTERPRISE_TOKEN` and `GITEA_TOKEN`. Those are removed when the agent starts, unless an identity's `auth.<id>.env` names one of them.

The agent runs as the same OS user, so it could still read the human's keychain entry, token file or `gh` login itself. devlore never hands these to it, and every write an agent makes goes through `devlore`, which only uses the identities' tokens (ADR 0006).

## Commands

```
devlore run start <issue> [--role r] [--mode m]   # prepare the worktree, start the role next asks for (or --role)
devlore run status [<issue>]                      # one issue's run, or every worktree under paths.worktrees/<repo>/
devlore run stop <issue>                          # end the live run: the agent and everything it spawned
devlore run log <issue>                           # print the latest run's log
devlore run supervise                             # internal: the process a run lives under
```

`run start` with no `--role` starts what `next` asks for. It refuses when `next` isn't `run-role`, and when a run is live in the worktree:

```
$ devlore run start 42 --role developer --mode fix
refused: a run is live in ~/dev/worktrees/content-planner/42
  reviewer · fix-check · codex · started 4 min ago · pid 48211
Wait for it, or stop it with: devlore run stop 42
```

When liveness can't be determined, one more line under the run says why. `run status` prints one row per worktree (ISSUE, ROLE, MODE, AGENT, STATE, STARTED, LOG). Below the rows, one `#<issue>: …` line per run says how it ended (`exit status 3`, `stopped by user`) or why it counts as live.
