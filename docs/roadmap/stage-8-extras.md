# Stage 8: Orca backends, assets, AC coverage, config upgrades

## Goal

The optional parts that make devlore pleasant to use but aren't needed to prove the lifecycle: Orca as a launcher and presence backend, uploading screenshots and media to the assets branch, checking that every AC has a test, showing what changed in config after an upgrade, and updating the binary. Each part is optional, and devlore works fully without any of them (ADR 0028).

This spec has five independent groups. It can be filed as one issue, or as five child issues, one per group, with no blockers between them.

## Decisions

### Orca

- **`orca` launcher**: the same four operations as `local`, through the `orca` CLI, so the agent runs in a visible Orca terminal. Liveness asks Orca whether the recorded terminal still exists and its agent is running. If Orca doesn't answer, the run counts as live (ADR 0028).
- **`orca` presence**: moves a board card per stage (columns from `orca.columns.<stage>`), opens tabs for the issue and PR at hand-off and at `awaiting-merge`, and marks cards unread when a human is needed (README, forge.md).
- **`auto` picks Orca** when its CLI is on `PATH` and the app answers, otherwise `local` and `none`. The reason is shown in `doctor`.
- **Presence is fire-and-forget** (proposed). A presence failure is logged and reported by `doctor`, and never fails the command that triggered it.

### Assets

- **`asset put <n> <file> --role r`** uploads to `devlore-assets` at `issues/<n>/<role>/<name>.<ext>` and prints the markdown to embed (ADR 0010, forge.md). If the name is taken, it adds a numeric suffix instead of overwriting (proposed), so older spec versions keep their images.
- **`asset get <url>`** downloads with the right token, so an agent can look at an image in a private repo.
- **Files over the contents API limit** (proposed: 25 MB) are pushed with git to the assets branch instead.

### AC coverage

- **`ac coverage <n>`** lists each AC of the spec and the tests carrying its id, found by `spec.ac.test_id_pattern` (spec.md). Proposed: it searches files tracked by git in the worktree, and an AC with no test is a warning, not an error.

### Config upgrades

- **`config diff --since <version>`** shows which resolved values changed between the bundled defaults and presets of that version and this one (config.md). The binary keeps the bundled content of every earlier 0.x release it can name (proposed: as compressed snapshots, only for presets and defaults).
- **`config migrate`** rewrites an older `version:` to the current one. There is only version 1 at this stage, so this lands as the framework plus a test migration.

### Self update and presets

- **`self update`** uses dist's updater (distribution.md).
- **The `game` and `game-godot` presets** are bundled in this stage (proposed), with the `mechanic` type from spec.md.

## Constraints

- No other stage may need Orca, assets, AC coverage or `config diff` to work.
- Tests for the Orca backends use a fake `orca` on `PATH`, as content-planner's tests already do (forge.md § Testing).
- `asset put` uses the agent identity and never writes to any branch except the assets branch.

## Visuals

`asset put`:

```
$ devlore asset put 42 empty-state-desktop.png --role designer
Uploaded issues/42/designer/empty-state-desktop.png to devlore-assets
![empty-state-desktop](https://github.com/acme/app/blob/devlore-assets/issues/42/designer/empty-state-desktop.png?raw=true)
```

`ac coverage`:

```
$ devlore ac coverage 42
AC    LEVEL  TESTS
AC1   unit   app/export.test.ts:12  [#42-AC1]
AC2   unit   app/export.test.ts:31  [#42-AC2]
AC3   route  server/api/export.test.ts:8  [#42-AC3]
AC4   story  -
AC5   qa     (qa level: checked by the QA role, not by tests)
4 of 5 covered · 1 missing: AC4
```

`config diff`:

```
$ devlore config diff --since 0.5.0
spec.types.feature.sections   + { id: risks, heading: Risks, required: false }   (preset webapp)
workflow.review.fix_check_limit  2 → 3                                          (built-in default)
No changes from your project, user or local files.
```

The Orca board, as presence keeps it:

```
┌ Spec ──────────┬ Review ────────┬ Fixing ────────┬ Awaiting merge ┐
│ #45 Settings   │ #42 Export  ●  │ #44 Settings   │ #43 Import  ●  │
│                │  reviewer·codex│  developer     │  needs you     │
└────────────────┴────────────────┴────────────────┴────────────────┘
● = unread: a human is needed
```

## Diagrams

Picking backends (AC1, AC2):

```mermaid
flowchart TD
  S["launcher or presence = auto"] --> P{"orca on PATH?"}
  P -- no --> L["local and none, reason: not on PATH"]
  P -- yes --> A{"orca app answers within 2s?"}
  A -- no --> L2["local and none, reason: app not running"]
  A -- yes --> O["orca and orca"]
  X["launcher = local or orca, explicit"] --> E["Use it; orca not available is an error"]
```

Presence reacting to stage changes (AC4, AC5):

```mermaid
sequenceDiagram
  participant D as devlore
  participant P as Orca presence
  participant O as Orca app
  D->>P: stage changed, #42 to review
  P->>O: move card to Review column
  D->>P: spec hand-off, #45
  P->>O: open issue tab, mark unread
  D->>P: awaiting-merge, #43
  P->>O: open PR tab, mark unread
  Note over P,O: on any failure, log it and carry on (AC5)
```

AC coverage (AC9, AC10):

```mermaid
flowchart LR
  S["spec read 42: AC ids and levels"] --> Pat["test_id_pattern with issue 42"]
  Pat --> G["Search files tracked by git"]
  G --> M["Match ids to files and lines"]
  M --> R{"Each AC"}
  R -- "has tests" --> OK[covered]
  R -- "qa level" --> QA["not expected in tests"]
  R -- none --> W["missing: warning"]
```

Where an asset goes (AC6 to AC8):

```mermaid
flowchart TD
  F[file] --> SZ{"Under 25 MB?"}
  SZ -- yes --> N{"Name free at issues/n/role/?"}
  N -- yes --> PUT["Contents API put"]
  N -- no --> SUF["Add -2, -3 … suffix (AC7)"] --> PUT
  SZ -- no --> GIT["git push to the assets branch (AC8)"]
  PUT & GIT --> MD["Print markdown link for this forge (AC6)"]
```

## Behavior and acceptance criteria

### Orca

**AC1.** *(contract)*
- GIVEN `launcher: auto`, and a fake `orca` on `PATH` that answers
- WHEN `devlore run start 42` runs
- THEN the fake receives a request to open a terminal in the worktree with the agent command, and the run record names the Orca terminal id

**AC2.** *(contract)*
- GIVEN a fake `orca` on `PATH` that never answers
- WHEN `doctor` runs, and `run status 42` runs on an Orca run record
- THEN `doctor` reports `local` and `none` with reason `app not running`, and the run is reported live with reason `orca did not answer`

**AC3.** *(contract)*
- GIVEN a live Orca run
- WHEN `devlore run stop 42` runs
- THEN the fake receives a request to close that terminal, and the record shows `stopped by user`

**AC4.** *(contract)*
- GIVEN `presence: orca` and the column ids in config
- WHEN an issue moves from `review` to `awaiting-merge`
- THEN the fake receives a move to the awaiting-merge column, a PR tab open, and an unread mark

**AC5.** *(contract)*
- GIVEN a fake `orca` that fails every presence call
- WHEN `devlore spec handoff 42` runs
- THEN the hand-off succeeds, exits 0, and the failure appears in the log and in `doctor`

### Assets

**AC6.** *(contract)*
- GIVEN an image file
- WHEN `devlore asset put 42 shot.png --role designer` runs on each forge
- THEN the file is on the assets branch at `issues/42/designer/shot.png`, and the printed markdown uses that forge's link format from forge.md

**AC7.** *(contract)*
- GIVEN `issues/42/designer/shot.png` already exists
- WHEN the same name is uploaded again
- THEN the new file is `shot-2.png`, and the first is unchanged

**AC8.** *(live)*
- GIVEN a 40 MB video
- WHEN `asset put` runs
- THEN it is pushed with git to the assets branch, and the printed link works

### AC coverage

**AC9.** *(cli)*
- GIVEN issue 42's spec with AC1 to AC5 and the Coverage repo scenario
- WHEN `devlore ac coverage 42` runs
- THEN it prints the table in Visuals and exits 0

**AC10.** *(unit)*
- GIVEN `test_id_pattern: "\\[#{issue}-AC{n}\\]"`
- WHEN the ids of issue 42 are matched
- THEN `[#42-AC1]` matches AC1, and `[#142-AC1]` and `[#42-AC10]` don't match AC1

### Config upgrades

**AC11.** *(cli)*
- GIVEN a project that sets none of the changed keys, and a binary whose preset gained a section since 0.5.0
- WHEN `devlore config diff --since 0.5.0` runs
- THEN it lists that change with its source, as in Visuals

**AC12.** *(unit)*
- GIVEN a test-only schema version 0 file and a migration from 0 to 1
- WHEN `devlore config migrate` runs
- THEN the file is rewritten as version 1, comments and key order are kept, and `config validate` passes

### Self update and presets

**AC13.** *(live)*
- GIVEN an installed 0.x release older than the latest
- WHEN `devlore self update` runs
- THEN `--version` reports the latest release

**AC14.** *(unit)*
- GIVEN the bundled `game-godot` preset
- WHEN config extending it is resolved
- THEN `spec.ac.levels` is `[unit, integration, playtest, perf]` and the `mechanic` type exists with the sections from spec.md

## Data scenarios

- **Fake orca**: a script on `PATH` that records each call to a file and replies as configured (answering, silent, failing).
- **Coverage repo**: a git repo with tests carrying `[#42-AC1]` to `[#42-AC3]`, one test tagged `[#142-AC1]`, and none for AC4.
- **Large video**: a 40 MB generated file.

## Out of scope and deferred

- Pruning old assets.
- Waking a live Orca agent in place (possible, never needed for correctness).
- Homebrew tap, Windows.

<details>
<summary>Original request</summary>

Stage 8, Optional backends and extras: Orca launcher and presence, `asset put/get`, `ac coverage`, `config diff/migrate`, `self update`. Each one is optional, and devlore works without it (ADR 0028).

</details>
