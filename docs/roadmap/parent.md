# devlore 0.x CLI: idea to merged PR, end to end

## Goal

Ship the 0.x `devlore` CLI that takes work from a spec to a merged pull request on GitHub or Gitea, starting its own agents in worktrees. It is done when the whole lifecycle (spec, AI and human spec review, build, PR review, merge) and one milestone have run end to end on content-planner (ADR 0027). This parent holds the shared design. It is never built: its children are the stages, built in order.

## Decisions

- **The design docs are the shared design.** `docs/design/*.md` and ADRs 0001 to 0028 are the source of truth. A child that needs to change them changes them in its own PR, with a new ADR when a decision changes.
- **Build in nine stages, pure core first** (proposed). Order and reasons:
  1. Stage 0 gives a binary that builds, tests and releases before any logic exists.
  2. Stage 1 builds the pure core (events, hash, config). Most of devlore's logic and tests sit on it, and it needs no network.
  3. Stage 2 builds the forge layer behind one contract suite, so both backends are proven the same way.
  4. Stage 3, the spec lifecycle, is the first vertical slice. It touches every layer (config, core, events, forge, bundled skill), and it lets devlore spec its own remaining stages.
  5. Stage 4 builds `next` before anything launches agents, so the build lifecycle can be stepped through by hand.
  6. Stage 5 automates those steps with the local launcher.
  7. Stages 6 to 8 add installation, milestones and optional backends. None of them is needed to prove the lifecycle.
- **Dogfood from stage 3** (proposed). Stages 0 to 2 are tracked with `dl-spec`. Stage 4 onward is specced through `devlore spec`, and built through devlore once stage 5 ships.
- **Synchronous I/O** (proposed). `reqwest::blocking`, with no async runtime. The milestone runner uses threads. The `Forge` trait sketch in forge.md is already synchronous, and a CLI that does a few dozen requests per command doesn't need async.
- **Libraries** (proposed): `clap` (derive) for arguments; `serde` and `serde_json`; `reqwest` (blocking, rustls); `sha2`; `ulid` for event ids; `keyring` for the OS keychain; `rust-embed` for `content/`; `insta` for snapshot tests; `assert_cmd` for `cli` tests; `fs4` for the run lock.
- **Needs decision: the YAML parser.** `config show --origin` and errors "with file and line" need a parser that keeps source positions for every value. `serde_yaml` is unmaintained and only gives positions in errors. Options: `saphyr` (keeps markers), `yaml-rust2` (keeps markers), or parse with `serde_yaml`'s fork `serde_norway` and accept errors without per-value origins. The recommendation is `saphyr` plus a small typed layer of our own.
- **AC levels and test ids for this repo** as in [README.md](README.md#conventions-used-in-every-spec) (proposed).
- **Rust edition 2024, MSRV is the latest stable at stage 0** (proposed), bumped deliberately.

## Constraints

- `devlore-core` has no network access, no filesystem access and no clock. It takes inputs as values (ADR 0004).
- All workflow state lives on the forge. A fresh clone plus tokens must reproduce every decision devlore makes (ADR 0002).
- Forge backends call REST directly, never `gh` or `tea`, except `gh auth token` as one token source for the human identity (ADR 0005).
- Every agent write goes through `devlore` (README principle 3).
- macOS and Linux only for v1 (ADR 0024). Releases stay on 0.x (ADR 0027).
- Dual licensed MIT OR Apache-2.0 (ADR 0025).

## Visuals

Not applicable: the parent has no surface of its own. Each child shows its commands' output.

## Diagrams

Which stage builds which part of the architecture (AC1, AC2):

```mermaid
flowchart TB
  subgraph Skills["content/ (bundled skills, roles, presets)"]
    sk3["devlore-spec, spec-reviewer: Stage 3"]
    sk5["devlore-build, developer, reviewer, tie-breaker, qa: Stage 4-5"]
    sk7["devlore-milestone, sequencer, integration-reviewer: Stage 7"]
  end
  subgraph Bin["crates/devlore (commands)"]
    c0["--version, --help: Stage 0"]
    c1["config *: Stage 1"]
    c2["auth *: Stage 2"]
    c3["spec *, skill *, role show: Stage 3"]
    c4["next, stage, review, pr, findings: Stage 4"]
    c5["run *: Stage 5"]
    c6["init, forge setup/protect, doctor: Stage 6"]
    c7["milestone *: Stage 7"]
    c8["asset, ac coverage, config diff/migrate, self update: Stage 8"]
  end
  subgraph Core["crates/devlore-core (pure)"]
    e1["events, hash, config resolution: Stage 1"]
    e3["spec render/read/validate, spec reducer: Stage 3"]
    e4["build reducer, findings, guards, next, merge policy: Stage 4"]
  end
  subgraph Forge["crates/devlore-forge"]
    f2["Forge trait, fake, Gitea, GitHub: Stage 2"]
    f6["file_put, protection_apply: Stage 6"]
  end
  subgraph Launch["crates/devlore-launch"]
    l5["Launcher trait, local launcher: Stage 5"]
    l8["orca launcher, orca presence: Stage 8"]
  end
  Skills --> Bin --> Core
  Bin --> Forge
  Bin --> Launch
```

The lifecycle, with the stage that makes each step work (AC1):

```mermaid
flowchart LR
  B["Brainstorm: later"] --> S["Spec: Stage 3"]
  S --> SR["Spec review AI: Stage 3"]
  SR --> SH["Spec review human: Stage 3"]
  SH -- changes --> S
  SH -- approve --> D["Drift check: Stage 4"]
  D --> Dev["Develop + PR: Stage 4-5"]
  Dev --> R["PR review AI: Stage 4"]
  R -- findings --> Resp["Developer responds: Stage 4"]
  Resp -- disputes --> T["Tie-breaker: Stage 4"]
  Resp --> FC["Fix check: Stage 4"]
  T --> FC
  FC --> QA["QA: Stage 4"]
  QA --> M{"Merge policy: Stage 4"}
  M -- agent may merge --> Merged
  M -- human required --> H["Human approves: Stage 4"] --> Merged
```

## Behavior and acceptance criteria

### End to end

**AC1.** *(live)*
- GIVEN content-planner on its Gitea, configured with `devlore init`
- WHEN a new feature goes from `devlore spec start` to a merged PR
- THEN every step in the lifecycle diagram ran through `devlore` commands, and no agent called `tea`, `git push` to `main`, or the Gitea API directly

**AC2.** *(live)*
- GIVEN a content-planner milestone of at least three issues with at least one blocker edge between them
- WHEN `devlore milestone run` is left running
- THEN every issue merges into the milestone branch, the milestone PR into `main` gets an integration review, and a human merges it

**AC3.** *(live)*
- GIVEN the repo state at the end of AC1
- WHEN a different machine with a fresh clone and the same tokens runs `devlore next <n>` for each issue
- THEN it returns the same action as the original machine, because no local state was needed

## Data scenarios

- **content-planner**: the Gitea repo `Fynix/content-planner`, with the `agent` and `reviewer` users, the `webapp-nuxt` preset and the config from config.md's example.

## Out of scope and deferred

- 1.0 and its stability promise (ADR 0027).
- Windows, Homebrew, GitHub Enterprise Server, remote presets, cross-repo blockers.
- The brainstorm skill: it only produces input for `spec start`, and can come after the lifecycle works.

<details>
<summary>Original request</summary>

Using the dl-spec skill as a guide, build the devlore CLI in stages. Each stage leaves something runnable; the build order is pure core first, then the forge, then the spec lifecycle as the first vertical slice, then the build lifecycle, the launcher, installation, milestones and optional backends.

</details>
