# Stage 5: local launcher and build orchestrator

## Goal

devlore starts agents itself (ADR 0028). The `local` launcher prepares an issue's worktree, starts the configured agent's headless command in it with a role and prompt, knows whether that run is still alive, and stops it. The `devlore-build` skill becomes a short loop over `next`. After this stage one issue goes from an approved spec to a merged PR with no human input except the merge approval that policy requires.

## Decisions

- **The `Launcher` trait** has four operations: prepare a worktree, start a run, check whether a run is alive, stop a run (README, ADR 0028). Only `local` is built here; `orca` is stage 8.
- **Worktrees** go under `paths.worktrees/<repo>/<issue>` (proposed), on branch `<branches.task_prefix><n>-<slug>`, created from the PR's target branch. An existing worktree is reused.
- **One run per worktree** (ADR 0028). A run record (launcher, role, mode, agent, pid, start time, log path) is written to the worktree's git directory, as `<gitdir>/devlore/run.json`.
- **Liveness from an OS file lock.** The agent runs under a small `devlore run supervise` process that holds an exclusive lock on the run record for the whole run. A free lock means the run has stopped; no pid is ever guessed at. If liveness can't be determined, the run counts as live and is reported.
- **Agents start in their own process group** (proposed), so `run stop` ends the agent and everything it spawned.
- **Logs** go to `paths.cache/runs/<repo>/<issue>/<timestamp>-<role>.log` (proposed), stdout and stderr together.
- **The prompt** for a run is the role text from `devlore role show <role>`, followed by the `next` action as JSON (proposed). The agent's command comes from `agents.<name>.command`, e.g. `claude -p` or `codex exec`, with the prompt on stdin.
- **`via: subagent` vs `via: launcher`** (ADR 0016, 0028). `next` reports `via`. With `subagent`, the orchestrating agent runs the role itself. With `launcher`, it calls `devlore run start`. Proposed: `run start` refuses a role whose `via` is `subagent`, so the two paths can't both run.
- **Runs can be thrown away.** To wake an agent, the runner starts a fresh run of the role on the same branch. Waking a live agent in place is not built here.
- **New commands** (proposed): `devlore run start <issue> [--role r --mode m]` (defaults to what `next` says), `devlore run status [<issue>]`, `devlore run stop <issue>`, `devlore run log <issue>`, and the internal `devlore run supervise`.

## Constraints

- No agent runs in the main checkout, ever. Runs only happen in issue worktrees.
- The supervisor must release the lock however the run ends: normal exit, crash, `kill -9` of the agent, or a reboot. That's why it's an OS file lock and not a pid file.
- `run start` never waits for the agent to finish. It returns once the supervisor holds the lock.
- Tests use fake agent commands (shell scripts that run `devlore` submit commands) and the fake forge. No real agent is needed in CI.

## Visuals

`run start`:

```
$ devlore run start 42
Worktree  ~/dev/worktrees/content-planner/42  (task/42-export-campaign, from milestone/v1-editor)
Run       reviewer · fix-check · codex  (pid 48211)
Log       ~/.cache/devlore/runs/content-planner/42/20261220T101500-reviewer.log
```

Trying to start a second run in the same worktree:

```
$ devlore run start 42 --role developer --mode fix
refused: a run is live in ~/dev/worktrees/content-planner/42
  reviewer · fix-check · codex · started 4 min ago · pid 48211
Wait for it, or stop it with: devlore run stop 42
$ echo $?
1
```

`run status`:

```
$ devlore run status
ISSUE  ROLE       MODE       AGENT   STATE     STARTED   LOG
42     reviewer   fix-check  codex   live      4m ago    ~/.cache/devlore/runs/…/42/…-reviewer.log
43     developer  build      claude  stopped   1h ago    ~/.cache/devlore/runs/…/43/…-developer.log
44     -          -          -       no run    -         -
```

A run record:

```json
{
  "launcher": "local",
  "issue": 42,
  "role": "reviewer",
  "mode": "fix-check",
  "agent": "codex",
  "pid": 48211,
  "started": "2026-12-20T10:15:00Z",
  "log": "/home/me/.cache/devlore/runs/content-planner/42/20261220T101500-reviewer.log"
}
```

## Diagrams

Processes during a run (AC3, AC4, AC7):

```mermaid
flowchart TB
  CLI["devlore run start 42<br/>returns once the lock is held"] -- spawns, detached --> SUP
  SUP["devlore run supervise<br/>holds exclusive lock on run.json"] -- "spawns in new process group,<br/>prompt on stdin, output to log" --> AG
  AG["agent: codex exec"] --> T1["devlore review / fixcheck submit ..."]
  AG --> T2["git, tests, project commands"]
  SUP -. "agent exits: write exit status,<br/>release lock" .-> REC[("worktree gitdir<br/>devlore/run.json")]
```

Run lifecycle (AC3 to AC7):

```mermaid
stateDiagram-v2
  [*] --> none
  none --> starting: run start
  starting --> live: supervisor holds lock (AC3)
  starting --> none: agent command missing (AC9)
  live --> stopped: agent exits (AC4)
  live --> stopped: supervisor killed, OS frees lock (AC5)
  live --> stopped: run stop (AC7)
  stopped --> starting: run start, worktree reused (AC6)
  stopped --> [*]
```

Deciding whether a worktree is free (AC5, AC6, AC8):

```mermaid
flowchart TD
  S[run start 42] --> W{"Worktree exists?"}
  W -- no --> C["git worktree add on task branch (AC2)"] --> START[Start supervisor]
  W -- yes --> R{"run.json exists?"}
  R -- no --> START
  R -- yes --> L{"Try the lock"}
  L -- acquired --> FREE["Previous run stopped: reuse worktree (AC6)"] --> START
  L -- held --> LIVE["Refuse: run is live (AC8)"]
  L -- "error, unknown" --> UNK["Treat as live, report why (AC8)"]
```

The `devlore-build` skill's loop (AC10, AC11):

```mermaid
sequenceDiagram
  participant O as Orchestrator agent, devlore-build skill
  participant D as devlore
  participant L as Local launcher
  loop until done, ask-human or blocked
    O->>D: next 42 --json
    alt run-role via launcher
      D-->>O: run-role reviewer fix-check
      O->>D: run start 42
      D->>L: prepare worktree, start supervisor
      O->>D: run status 42, until stopped
    else run-role via subagent
      O->>O: run the role in a sub-agent
    else merge
      O->>D: pr merge 57
    else wait
      O->>O: sleep, then ask again
    end
  end
  D-->>O: ask-human or done
```

## Behavior and acceptance criteria

### Worktrees

**AC1.** *(unit)*
- GIVEN config with `paths.worktrees: ~/dev/worktrees` and `branches.task_prefix: task/`
- WHEN the worktree path and branch for issue 42 "Export campaign" are computed
- THEN they are `~/dev/worktrees/<repo>/42` and `task/42-export-campaign`

**AC2.** *(contract)*
- GIVEN a temporary git repo and no worktree for issue 42
- WHEN `devlore run start 42` runs with a fake agent
- THEN a worktree exists at that path on that branch, created from the PR's target branch (or the default branch when there's no PR yet)

### Runs and liveness

**AC3.** *(contract)*
- GIVEN a fake agent that sleeps for 5 seconds
- WHEN `devlore run start 42` returns
- THEN the run record exists, its lock is held, and `run status 42` says `live`

**AC4.** *(contract)*
- GIVEN a live run whose fake agent exits with status 3
- WHEN `run status 42` runs afterwards
- THEN it says `stopped`, with exit status 3, and the log holds the agent's output

**AC5.** *(contract)*
- GIVEN a live run
- WHEN the supervisor process is killed with SIGKILL
- THEN `run status 42` says `stopped`, because the OS released the lock

**AC6.** *(contract)*
- GIVEN a worktree whose last run stopped
- WHEN `run start 42` runs again
- THEN it reuses the worktree, keeps the uncommitted files the earlier run left, and starts a new run

**AC7.** *(contract)*
- GIVEN a live run whose fake agent has started a child process
- WHEN `devlore run stop 42` runs
- THEN the agent and its child have both exited, the run record shows `stopped by user`, and `run status` agrees

**AC8.** *(contract)*
- GIVEN a live run in worktree 42, or a run record whose lock state can't be read
- WHEN `run start 42` runs
- THEN it refuses with the message in Visuals, exits 1, and starts nothing

**AC9.** *(contract)*
- GIVEN `agents.codex.command` names a program that isn't on `PATH`
- WHEN `run start 42` runs for a role assigned to codex
- THEN it fails before creating a run record, naming the missing program and the config key

### Orchestration

**AC10.** *(contract)*
- GIVEN the fake forge, an approved spec for #42, fake agents for every role that submit the Typical review history's results, and `merge.rules` allowing the agent to merge
- WHEN the orchestration loop runs `next` and acts on it until it stops
- THEN #42's PR is merged, every role ran in the worktree through the launcher, and no two runs overlapped

**AC11.** *(contract)*
- GIVEN the same setup, but the target branch needs a human merger
- WHEN the loop runs
- THEN it stops at `ask-human` with reason `merge_approval`, and after `pr approve --by david` a new loop merges the PR

**AC12.** *(cli)*
- GIVEN the bundled `devlore-build` skill
- WHEN `devlore skill load build` runs
- THEN the skill tells the agent to loop over `devlore next`, start `via: launcher` roles with `devlore run start`, and stop on `ask-human`, `blocked` or `done`, and it contains no routing table

## Data scenarios

- **Fake agents**: shell scripts per role under `tests/fixtures/agents/`, each reading the `next` JSON from stdin and running the matching submit command with a canned file.
- **Crashed agent**: a fake agent that exits 137 halfway through, before submitting.
- **Stale record after reboot**: a `run.json` left behind with no process holding its lock.
- **Missing agent**: `agents.codex.command: codex-not-installed exec`.

## Out of scope and deferred

- The `orca` launcher and presence: stage 8.
- Waking a live agent in place.
- Running several issues at once: stage 7's milestone runner.
- Windows process groups (ADR 0024).

<details>
<summary>Original request</summary>

Stage 5, Local launcher and orchestrator: `Launcher` trait, the `local` backend (worktree, supervisor that holds a file lock, run record, logs), `run stop`, and the `devlore-build` skill as a loop over `next`. Done when one issue goes from approved spec to merged PR with no human input except the merge.

</details>
