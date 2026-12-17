# Roadmap: building the devlore CLI in stages

Status: **draft**. These files are issue bodies, ready to paste into GitHub. Nothing here has been approved.

The build is planned the way `dl-spec` plans work: one **parent spec** holds the shared design and is never built. Each **child spec** is one stage. The build order comes from the parent's Decisions and becomes blocker edges between the issues.

| File | Issue title | Blocked by |
| --- | --- | --- |
| [parent.md](parent.md) | devlore 0.x CLI: idea to merged PR, end to end | none (never built) |
| [stage-0-skeleton.md](stage-0-skeleton.md) | Stage 0: workspace skeleton, CI and release | none |
| [stage-1-core.md](stage-1-core.md) | Stage 1: core foundations (events, body hash, layered config) | Stage 0 |
| [stage-2-forge.md](stage-2-forge.md) | Stage 2: forge layer (trait, fake, Gitea, GitHub, auth) | Stage 1 |
| [stage-3-spec.md](stage-3-spec.md) | Stage 3: spec lifecycle, first vertical slice | Stage 1, Stage 2 |
| [stage-4-build.md](stage-4-build.md) | Stage 4: build reducer, `next`, guards and merge policy | Stage 3 |
| [stage-5-launcher.md](stage-5-launcher.md) | Stage 5: local launcher and build orchestrator | Stage 4 |
| [stage-6-setup.md](stage-6-setup.md) | Stage 6: `init`, `forge setup`, `doctor` | Stage 5 |
| [stage-7-milestones.md](stage-7-milestones.md) | Stage 7: milestones and the milestone runner | Stage 6 |
| [stage-8-extras.md](stage-8-extras.md) | Stage 8: Orca backends, assets, AC coverage, config upgrades | Stage 5, Stage 7 |

## Build order

```mermaid
flowchart LR
  P{{Parent: devlore 0.x CLI}}
  subgraph DL["Tracked with dl-spec"]
    S0[Stage 0: Skeleton] --> S1[Stage 1: Core foundations]
    S1 --> S2[Stage 2: Forge layer]
  end
  subgraph DV["Tracked with devlore itself"]
    S3[Stage 3: Spec lifecycle] --> S4[Stage 4: Build reducer and next]
    S4 --> S5[Stage 5: Local launcher]
    S5 --> S6[Stage 6: init, setup, doctor]
    S6 --> S7[Stage 7: Milestones]
    S7 --> S8[Stage 8: Extras]
    S5 --> S8
  end
  S1 --> S3
  S2 --> S3
  P -.- S0 & S3 & S7
```

**Dogfooding switch.** Stages 0 to 2 are specced and approved with `dl-spec`. Once stage 3 ships, the specs for stages 4 to 8 are adopted with `devlore spec start <n>` and taken through devlore's own review and approval. Once stage 5 ships, they're also built with devlore.

## Filing these on GitHub

1. Create the parent issue from `parent.md`.
2. Create each stage issue, then add it as a **sub-issue** of the parent.
3. Add the **blocked by** edges from the table above.
4. Copy everything below the first heading of each file into the issue body. The `<details>` block at the bottom is the original request, and stays unchanged from then on.

The bodies leave out the `<!-- devlore:spec v1 … -->` header line. `devlore spec start <n>` adds it when an issue is adopted after stage 3.

## Conventions used in every spec

- **AC levels** for this repo:

  | Level | Means | Runs |
  | --- | --- | --- |
  | `unit` | A pure function in `devlore-core`, or a backend against recorded HTTP | Every `cargo test` |
  | `contract` | The forge contract suite, or a command run in-process against the fake forge | Every `cargo test` |
  | `cli` | The built binary run as a subprocess, with output snapshot-tested | Every `cargo test` |
  | `live` | A real Gitea in Docker, a scratch GitHub repo, or a real release | Opt-in: `DEVLORE_LIVE_GITEA=1`, `DEVLORE_LIVE_GITHUB=1`, on tag |

- **Test ids.** Every test that proves an AC carries `[#<issue>-AC<n>]` in a comment directly above it, so `devlore ac coverage` can find it in stage 8:

  ```rust
  // [#14-AC9]
  #[test]
  fn shared_key_at_user_layer_is_an_error() { … }
  ```

- **Decisions** cite an ADR when one exists. A decision marked **(proposed)** is new in this roadmap, and the human approves it along with the spec. A line marked **Needs decision** has to be settled before the spec can be approved.
