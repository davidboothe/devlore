# Stage 7: milestones and the milestone runner

## Goal

A milestone builds on its own branch, unattended. `devlore milestone run <m>` is a long-running process that ticks on a timer: it starts ready issues in their own worktrees, starts an agent again when a human answers, merges what policy allows into the milestone branch, closes merged issues, keeps the branch up to date with `main`, and finally opens one milestone PR into `main` with an integration review. An LLM is involved only for judgment: the sequencer that proposes dependencies, and the roles it starts.

## Decisions

- **Milestones build on `milestone/<slug>`** (ADR 0009), created from `main` by `milestone start`, and recorded in the milestone description: `<!-- devlore:milestone v1 {"merge":"agent","branch":"milestone/v1-editor"} -->`.
- **Issue PRs target the milestone branch.** An issue is done when its PR merges there, and devlore closes it itself with an event linking the PR, because `Closes #n` only works on the default branch (forge.md).
- **The runner is a plain process, not an LLM loop** (README §6). Each tick reads forge state, decides, acts and sleeps for `milestone.tick_minutes`. It stops on Ctrl-C after finishing the current tick (proposed).
- **At most `milestone.max_parallel_issues` live runs** at a time (config.md).
- **An issue is ready** when its spec is approved and every blocker is closed or merged into the milestone branch (forge.md).
- **The sequencer** proposes blocker edges between the milestone's issues, using each spec and the parent's Decisions. It submits them with `devlore milestone deps submit <m> --file deps.json` (proposed), and devlore adds them only after checking for cycles. It runs when an issue joins the milestone without any edges recorded.
- **Keeping up with `main`**: each tick, if `main` has moved, the runner merges `main` into the milestone branch. On a conflict it starts the developer of the affected open PRs in `update` mode (forge.md).
- **The milestone PR** is opened when every issue is closed. Its body lists each issue, its approved spec hash, its PR and its QA notes. It always gets an `integration-reviewer` run, then follows the `main` rule (forge.md).
- **`milestone status`** lists issues, their stages and live runs with log paths: this is how a human sees progress without Orca (README).
- **New commands**: `milestone start <m>`, `milestone configure <m> --merge agent|human`, `milestone run <m>`, `milestone status <m>`, `milestone deps submit <m>`.

## Constraints

- A tick never starts a second run in a worktree with a live run (stage 5's rule).
- A milestone setting can only tighten the branch rule, never loosen it (ADR 0008).
- Killing the runner loses nothing: a new runner picks up from forge state.
- The tick logic is a pure function in core: given the milestone's state, it returns a list of actions. The runner only executes them.

## Visuals

`milestone status`:

```
$ devlore milestone status v1-editor
Milestone v1-editor · branch milestone/v1-editor (2 commits behind main) · merge: agent
ISSUE  TITLE                    STAGE           BLOCKED BY  RUN
41     Campaign list            done            -           -
42     Export campaign          review          -           reviewer · fix-check · live 3m  ~/.cache/…/42/…-reviewer.log
43     Import campaign          ready           42          -
44     Export settings          awaiting-human  -           -   (escalation on PR #61)
1 done · 1 in progress · 1 waiting on blockers · 1 waiting on you
Next tick in 4m
```

The runner's log:

```
$ devlore milestone run v1-editor
10:00  tick: merged main into milestone/v1-editor (fast)
10:00  #42 next: reviewer fix-check → started (codex, pid 48211)
10:00  #43 blocked by #42
10:00  #44 waiting on human: escalation on PR #61
10:05  tick: #42 run still live
10:10  #42 next: merge → merged PR #57 into milestone/v1-editor, closed #42
10:10  #43 ready → started developer build (claude, pid 48530)
```

The milestone PR body (abridged):

```
Milestone v1-editor into main

| Issue | Spec hash | PR  | QA                |
| #41   | 1a2b3c4d  | #55 | passed, demo.webm |
| #42   | 9c41e07b  | #57 | passed            |
| #43   | 77aa01fe  | #60 | passed            |
| #44   | 0b9e33c2  | #61 | passed            |

Integration review: integration-reviewer · codex · pending
```

## Diagrams

Branches over a milestone's life (AC1, AC4, AC7, AC9):

```mermaid
gitGraph
  commit id: "main"
  branch milestone-v1-editor
  checkout milestone-v1-editor
  branch task-41
  commit id: "41 work"
  checkout milestone-v1-editor
  merge task-41 id: "PR 55, agent merges"
  branch task-42
  commit id: "42 work"
  checkout main
  commit id: "hotfix on main"
  checkout milestone-v1-editor
  merge main id: "runner syncs main"
  merge task-42 id: "PR 57, agent merges"
  checkout main
  merge milestone-v1-editor id: "milestone PR, human merges"
```

(In the real repo the branches are `milestone/v1-editor` and `task/41-…`; mermaid's gitGraph is drawn with dashes.)

One tick (AC2 to AC8):

```mermaid
flowchart TD
  T([tick]) --> SY{"main moved?"}
  SY -- yes --> MM["Merge main into milestone branch (AC7)"]
  MM -- conflict --> UP["Start developer in update mode for affected PRs (AC8)"]
  MM -- clean --> IS
  SY -- no --> IS
  UP --> IS
  IS["For each open issue in the milestone"] --> LV{"Run live in its worktree?"}
  LV -- yes --> SKIP[Leave it]
  LV -- no --> N["next issue"]
  N -- run-role --> CAP{"Live runs below max_parallel_issues?"}
  CAP -- yes --> ST["Start the role (AC3)"]
  CAP -- no --> Q["Queue for next tick (AC4)"]
  N -- merge --> MG["pr merge, then close issue with event (AC5)"]
  N -- "ask-human, wait, blocked" --> REP[Report in status]
  N -- done --> D[Nothing]
  SKIP & ST & Q & MG & REP & D --> ALL{"All issues closed and no milestone PR?"}
  ALL -- yes --> MP["Open milestone PR, start integration review (AC9)"]
  ALL -- no --> SL([sleep tick_minutes])
  MP --> SL
```

Readiness of an issue (AC2):

```mermaid
flowchart TD
  I[Issue in milestone] --> A{"Spec approved at current hash?"}
  A -- no --> NR1["Not ready: spec"]
  A -- yes --> B{"Every blocker closed, or merged into milestone branch?"}
  B -- no --> NR2["Not ready: blocked by"]
  B -- yes --> R[Ready]
```

The sequencer (AC11, AC12):

```mermaid
sequenceDiagram
  participant Run as milestone runner
  participant D as devlore
  participant S as sequencer agent
  participant F as Forge
  Run->>D: issue 45 joined with no edges
  D->>S: run-role sequencer with milestone specs
  S->>D: milestone deps submit v1-editor, 45 blocked by 42
  D->>D: check for a cycle (AC12)
  D->>F: add_blocker 45, 42
```

Milestone states (AC1, AC9, AC10):

```mermaid
stateDiagram-v2
  [*] --> configured: milestone configure
  configured --> running: milestone start, branch created
  running --> integrating: all issues closed, milestone PR opened
  integrating --> running: integration review finds issues, fix issues filed
  integrating --> awaiting_human: integration review passed
  awaiting_human --> merged: human merges milestone PR
  merged --> [*]
```

## Behavior and acceptance criteria

### Setup

**AC1.** *(contract)*
- GIVEN milestone "v1 editor" on the forge
- WHEN `devlore milestone start v1-editor` runs
- THEN `milestone/v1-editor` exists at `main`'s head, and the milestone description has the devlore block naming the branch

### Ticks

**AC2.** *(unit)*
- GIVEN the Three-issue chain scenario, with #41 merged
- WHEN readiness is computed
- THEN #42 is ready, and #43 is not ready, blocked by #42

**AC3.** *(contract)*
- GIVEN two ready issues and `max_parallel_issues: 2`
- WHEN one tick runs
- THEN both have live runs of the role `next` asked for

**AC4.** *(contract)*
- GIVEN three ready issues and `max_parallel_issues: 2`
- WHEN one tick runs
- THEN two runs start and the third issue is listed as queued in `milestone status`

**AC5.** *(contract)*
- GIVEN an issue whose `next` is `merge` into the milestone branch with an agent merger
- WHEN a tick runs
- THEN the PR is merged, the issue is closed, and an event on the issue links the PR

**AC6.** *(contract)*
- GIVEN an issue at `ask-human` whose escalation the human then resolved
- WHEN the next tick runs
- THEN a fresh run of the role `next` names starts on the same branch

### Keeping up with `main`

**AC7.** *(contract)*
- GIVEN `main` gained a commit that touches no file the milestone touched
- WHEN a tick runs
- THEN `main` is merged into the milestone branch and the open issue PRs are unaffected

**AC8.** *(contract)*
- GIVEN the Conflict on sync scenario
- WHEN a tick runs
- THEN the milestone branch is unchanged, and the developer of the conflicting PR starts in `update` mode

### Finishing

**AC9.** *(contract)*
- GIVEN every issue in the milestone closed
- WHEN a tick runs
- THEN one milestone PR into `main` is opened with the body in Visuals, an `integration-reviewer` run starts, and a second tick opens no second PR

**AC10.** *(contract)*
- GIVEN the milestone PR with a passing integration review and `main`'s rule `merger: human`
- WHEN ticks run
- THEN the runner never merges it, and `milestone status` says it is waiting on a human

### Sequencing

**AC11.** *(contract)*
- GIVEN the Diamond scenario's issues with no edges, and a fake sequencer that proposes the diamond's edges
- WHEN a tick runs
- THEN the four edges exist on the forge, and #45 starts only after #43 and #44 are both merged

**AC12.** *(unit)*
- GIVEN existing edge 43 blocked by 42
- WHEN the sequencer submits 42 blocked by 43
- THEN `deps submit` refuses with the cycle `42 → 43 → 42` and adds nothing

### Resilience

**AC13.** *(contract)*
- GIVEN a runner killed mid-tick after starting one of two runs
- WHEN a new runner starts on the same milestone
- THEN it starts only the second run, and the first keeps running untouched

## Data scenarios

- **Three-issue chain**: #41 → #42 → #43, each blocked by the one before, all with approved specs.
- **Diamond**: #42 first; #43 and #44 both depend on #42; #45 depends on #43 and #44.
- **Main moves**: one commit to `main` mid-milestone, touching only `README.md`.
- **Conflict on sync**: a commit to `main` that edits the same lines of `app/export.ts` as #42's open PR.

## Out of scope and deferred

- Cross-repo milestones and blockers.
- Letting agents merge the milestone PR into `main` (possible later through `allow_agent_when: [milestone]`, but not on by default).
- Orca board cards for milestone issues: stage 8.

<details>
<summary>Original request</summary>

Stage 7, Milestones: milestone branches, `milestone start/configure/run/status`, the sequencer role, blocker edges, the milestone PR with integration review. Done when a milestone of 3 or more issues merges into `milestone/*` unattended.

</details>
