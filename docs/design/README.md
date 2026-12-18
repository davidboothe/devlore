# devlore design

Status: **v1 design, in progress**. Nothing here is built yet. Decisions are recorded in [`../decisions/`](../decisions/README.md).

devlore is a CLI (`devlore`, written in Rust) plus a set of agent skills that take work from an idea to a merged pull request on GitHub or Gitea, starting agents in worktrees itself, or through Orca when it's installed. It grew out of the `dl-*` suite in content-planner, which proved the protocol in bash. devlore keeps what worked and redesigns what didn't.

| Doc | Covers |
| --- | --- |
| [README.md](README.md) | Principles, what changes from the `dl-*` suite, architecture |
| [forge.md](forge.md) | GitHub and Gitea integration: interface, identities, events, dependencies, assets, merge policy |
| [spec.md](spec.md) | Spec types in config, validation, AI and human review, approval |
| [../decisions/](../decisions/README.md) | Why: one record per decision |
| [config.md](config.md) | Config layers, shared vs personal keys, presets, role overrides, schema |
| [launcher.md](launcher.md) | The `Launcher` trait, the `local` launcher (worktrees, supervisor, file lock, run record, logs) and the `devlore run` commands |
| [distribution.md](distribution.md) | Releases, `devlore init`, skill stubs, forge setup, repo layout, wiki plan |

## Lifecycle

```mermaid
flowchart LR
  B[Brainstorm] --> S[Spec]
  S --> SR[Spec review: AI]
  SR --> SH[Spec review: human]
  SH -- changes --> S
  SH -- approve --> D[Drift check]
  D --> Dev[Develop + PR]
  Dev --> R[PR review: AI]
  R -- findings --> Resp[Developer responds]
  Resp -- disputes --> T[Tie-breaker]
  Resp --> FC[Fix check]
  T --> FC
  FC --> QA
  QA --> M{Merge policy}
  M -- agent may merge --> Merged
  M -- human required --> H[Human approves] --> Merged
```

Brainstorm is optional; work can start at Spec.

## Principles

1. **The forge is the database.** All state lives on GitHub or Gitea, so any developer, machine or agent sees the same thing. devlore keeps no local state that matters; a fresh clone with a token knows everything.
2. **The tool decides, the agent thinks.** Anything that must happen the same way every time (what comes next, whether a transition is allowed, whether a merge is permitted) is code in `devlore`, not prose in a skill. Skills handle conversation and judgment.
3. **Every write goes through devlore.** Agents never call `gh`, `tea` or the forge API directly, and never approve or merge any other way. This is what makes gates enforceable.
4. **Config over forks.** Workflow behavior that differs between projects (commands, AC levels, merge rules, which agent plays which role) is config. The skills and the state machine are universal.
5. **Agent-agnostic.** Roles are plain markdown any agent can follow. Which agent (Claude, Codex, …) plays a role is config, and a role's output goes through devlore, not through the agent's own return channel.

## What changes from the `dl-*` suite

The `dl-*` suite got the hard parts right: state on the forge, approvals pinned to a hash of the issue body, one review round followed by fix checks, a tie-breaker for disputes, the drift check, parent/child specs. devlore keeps all of that. These are the weaknesses it fixes.

### 1. The state machine moves out of the prose

**Today:** `dl-build-issue/SKILL.md` holds a routing table ("`review: ... stale` → 3, fix check"). The LLM reads `gitea.sh state`, matches a row and decides. That is the most important logic in the system, and it is executed by a model.

**devlore:** `devlore next <n> --json` returns the one next action, computed in code:

```json
{ "action": "run-role", "role": "reviewer", "mode": "fix-check",
  "agent": "codex", "issue": 42, "pr": 57, "head": "3f2a…" }
```

Other actions: `ask-human` (with the question and link), `wait` (on what), `merge`, `done`, `blocked` (with the reason). The orchestrator skill becomes a short loop: ask `next`, do it, repeat. Skills shrink, and the workflow is unit-testable.

### 2. Structured events instead of parsed prose

**Today:** state comes from regexes over comment text: marker prefixes, `R1.<k>` ids in markdown, failed fix checks counted by the heading `## Fix check`. Changing the wording of a role can break the state.

**devlore:** every comment devlore writes carries one versioned, machine-readable block, with the readable markdown below it:

```html
<!-- devlore:v1 {"kind":"review","round":1,"verdict":"changes","head":"3f2a…","actor":"reviewer","agent":"codex","findings":["R1.1","R1.2"]} -->
```

State is a pure function (a reducer) over the issue's and PR's event history. The reducer has no network access, so it can be tested exhaustively with recorded histories. The prose can change freely without breaking anything.

### 3. Role results go through devlore, not the agent's return text

**Today:** roles end with "Return exactly: VERDICT: …", and the orchestrator parses the sub-agent's reply. That only works when the orchestrator spawned the sub-agent itself, so Codex can't review for a Claude orchestrator.

**devlore:** a role submits its result with a command, such as `devlore review submit 57 --head 3f2a9c1 --findings findings.json` or `devlore drift submit 42 --verdict minor --notes notes.md`. devlore checks it against a schema (finding ids, severities, file and line), writes the forge comment and inline comments, and records the event. The orchestrator then reads `next`. A role can run as a sub-agent of the orchestrator or as a separate agent of a different kind, started by a launcher; the protocol is the same either way.

### 4. Findings are first-class

Each review finding has a stable id and a lifecycle, tracked by the reducer:

```mermaid
stateDiagram-v2
  [*] --> open
  open --> fixed: developer fixes
  open --> declined: developer declines (nits only)
  open --> disputed: developer disputes (blocking)
  disputed --> must_fix: tie-breaker rules FIX
  disputed --> dropped: tie-breaker rules DROP
  must_fix --> fixed
  fixed --> verified: fix check confirms at head
  fixed --> open: fix check says not done
  verified --> [*]
  dropped --> [*]
  declined --> [*]
```

`devlore findings <pr>` shows them. The merge gate requires every blocking finding to be `verified` or `dropped`.

### 5. Transitions are guarded

**Today:** `set-stage.sh` sets whatever stage it's given.

**devlore:** stages and transitions come from the workflow definition, and each transition has guards (spec approved at the current hash, review approved at the current head, QA passed at the head, no open escalation). `devlore stage set` refuses a transition whose guards fail and says which guard failed.

### 6. The milestone loop stops spending tokens

**Today:** `dl-build-milestone` is an LLM that sleeps, runs `milestone-tick.sh`, reads the report and repeats, spending context on every tick.

**devlore:** `devlore milestone run <m>` is a long-running process (in any terminal, or an Orca pane) that ticks on a timer: it starts ready issues in their own worktrees through the [launcher](#launchers-and-presence), starts an agent again when a human answers, cleans up merged work and merges what the merge policy allows. An LLM gets involved only for judgment, namely the sequencer that proposes dependencies, and only for issues it starts. Each tick is a pure function of the milestone's state (`devlore_core::milestone::tick`), so killing the runner loses nothing; `devlore milestone status <m>` shows where every issue stands (issue #14, [launcher.md](launcher.md#the-milestone-runner)).

### 7. Merging is policy, not a fixed rule

**Today:** a human always approves the merge.

**devlore:** merge permission is resolved from config, the milestone and the issue, and can depend on the target branch (for example, agents may merge into `milestone/*` branches, but merges into `main` need a human). See [forge.md § Merge policy](forge.md#merge-policy).

### 8. Identities are visible on every forge

Gitea gets separate accounts per role, as today. GitHub can't do that cleanly, but every devlore comment states its logical actor and agent in a visible header (for example **reviewer · codex**), so you can see who did what on either forge.

## Architecture

```mermaid
flowchart TB
  subgraph Skills["Skills (markdown, bundled in the binary)"]
    brainstorm & spec & build & milestone
    roles["roles/*.md"]
  end
  Skills -->|devlore commands| CLI
  subgraph CLI["devlore (Rust)"]
    cmd[Commands] --> wf[Workflow engine: reducer, next, guards, merge policy]
    wf --> forge[Forge trait]
    wf --> launch[Launcher trait]
    wf --> presence[Presence trait]
    cfg[Config: base, preset, project, local] --> wf
  end
  forge --> GH[GitHub REST]
  forge --> GT[Gitea REST]
  launch --> LOC[local: git worktree + agent CLI]
  launch --> OC[orca CLI]
  presence --> OC
  presence --> NONE[none]
```

- **Workflow engine:** pure and forge-agnostic. It reads events and config and decides. This is where most tests live.
- **Forge trait:** GitHub and Gitea backends over REST (`reqwest`). No dependency on `gh` or `tea`.
- **Launcher and presence:** where agents run, and how a human sees them. Orca is one backend of each, and devlore works fully without it. See below.

### Launchers and presence

devlore starts agents itself (decision [0028](../decisions/0028-devlore-launches-agents-orca-optional.md)). Two small traits keep that separate from the workflow engine:

| Trait | Does | v1 backends |
| --- | --- | --- |
| **Launcher** | Prepares an issue's worktree, starts an agent in it with a role and prompt, says whether the run is alive, stops it | `local`: `git worktree add`, then the agent's headless command (`claude -p`, `codex exec`, …) as a background process, logged to the cache. `orca`: the same through the `orca` CLI, in a visible terminal |
| **Presence** | Shows a human what's happening: board cards per stage, tabs for the issue and PR, unread marks | `orca`, `none` |

- **Picking backends:** both are personal config (`launcher`, `presence`) and default to `auto`: Orca when its CLI is on `PATH` and the app answers, otherwise `local` and `none`. `devlore doctor` says which it picked and why.
- **Runs can be thrown away.** Every role resumes from forge state through `devlore next`, so to wake an agent (a human answered, a review landed), the runner just starts a fresh run of the role on the same branch. A launcher may wake a live agent in place instead (Orca can message its terminal), but nothing depends on it.
- **One run per worktree:** each run's record (launcher, role, pid or Orca terminal id) lives in the worktree's git directory. Locally, a `devlore` supervisor holds an OS file lock on it for the whole run, so a free lock means the run has stopped. With Orca, devlore asks whether the recorded terminal's agent is still running. An existing worktree is reused when no run is live there and waited on when one is. If liveness is unknown, devlore assumes the run is live and reports it, so two agents never share a checkout. `devlore run stop <issue>` ends a stuck run, and its record says `stopped by user`. [launcher.md](launcher.md) has the details and the `devlore run` commands.
- **Visibility without Orca:** `devlore milestone status` lists live runs and their log paths.
- **Skills and roles** are bundled into the binary. Projects commit thin stubs that load the skill text from the binary, so a skill never calls a command its binary lacks ([distribution.md](distribution.md)).
