# Temporary dl- skill suite

These skills are **temporary scaffolding**. They let us dogfood devlore's spec and build process while we build devlore itself. They are a slim port of the `dl-*` suite from content-planner, with GitHub and plain `gh` in place of Gitea and scripts.

They will be deleted when devlore ships its own skills. Those are bundled in the binary and installed as stubs ([ADR 0015](../../docs/decisions/0015-skills-bundled-in-binary.md), [ADR 0023](../../docs/decisions/0023-skill-stubs.md)) and are named `devlore-*`, so the two sets never collide.

The skills are authoritative. This file only maps and summarises them.

| Skill | Starts from | Ends with |
| --- | --- | --- |
| [`dl-brainstorm`](dl-brainstorm/SKILL.md) | A loose idea | Dropped, or a `devlore/idea` issue holding the brief |
| [`dl-spec`](dl-spec/SKILL.md) | An idea issue, a solid idea, a bug, or a spec waiting for approval | A spec in the issue body, AI-reviewed, waiting for the human to add `devlore/spec:approved` |
| [`dl-build-issue`](dl-build-issue/SKILL.md) | An approved issue | A PR, reviewed, ready for the human to merge |

## What replaces what

Each part of this suite is a stand-in for a devlore milestone. When the milestone lands, that part goes.

| Part of this suite | Replaced by |
| --- | --- |
| Spec format and body, written by hand from templates | M1: spec model render / parse / hash, spec validation |
| Labels as state; AI spec review, change requests; approval by adding a label | M1: spec lifecycle (hash-pinned approval returns) || `<!-- devlore:v1 … -->` comment markers, written by hand | M1: event format |
| Build loop, finding ids, the tie-breaker | M1: build lifecycle + `next`; merge policy and gates |
| Raw `gh` calls; `Blocked by #x.` lines in place of blocker edges | M2: forge backends |
| Orca worktree commands | M3: commands / Orca |
| Skill and role prose | M4: skills / roles content |

## What was cut

Left out on purpose, to keep the suite small:

- The `state` command and the resume table. The orchestrator reads the issue itself and uses a short "Where am I" checklist.
- Hash-pinned approval. Approval is the `devlore/spec:approved` label, added only by the human; any spec edit removes it.
- The designer role, screenshots, assets and page notes.
- QA.
- The drift check.
- The milestone runner and the sequencer.
- The wiki.
- Everything specific to content-planner.

## Conventions

- **Forge:** GitHub, `davidboothe/devlore`, through plain `gh`. devlore's rule "agents never call `gh`" is knowingly suspended for this suite.
- **Spec:** the issue body is the only copy. First line `<!-- devlore:spec v1 {"type":"feature","ui":false} -->`; sections per [spec.md](../../docs/design/spec.md); the original request stays unchanged at the bottom.
- **ACs:** `**AC<k>.** *(<level>)*` with GIVEN / WHEN / THEN; levels `unit | cli | contract | live | manual`; never renumbered; tests carry `[#<issue>-AC<k>]` in a comment on the line above `#[test]`.
- **Events:** each comment starts `<!-- devlore:v1 {"kind":…,"actor":…,"agent":…} -->`, then a visible `**<actor> · <agent>** · <title>` line. Actors: `spec-author` and `spec-reviewer` (dl-spec), `orchestrator`, `developer`, `reviewer` and `tie-breaker` (dl-build-issue). `decisions` events carry `"via":"chat"` in both skills. Never edited; corrections are new comments. A comment with no marker is a human's.
- **Ids:** spec-review questions `S1…`; change requests `C1…`, numbered on across rounds, each closed `done` or `declined` before hand-off.
- **Labels:** `devlore/idea`, `devlore/spec:parent`, `devlore/spec:approved` (human only), `devlore/human` (agents never touch), and exactly one `devlore/stage:*` of `spec`, `awaiting-approval`, `build`, `review`, `awaiting-merge`, `needs-human`.
- **Roles:** `spec-reviewer`, `developer`, `reviewer`, `tie-breaker`, each in its skill's `roles/`.
- **Verify:** `cargo fmt --check && cargo clippy -- -D warnings && cargo test`; with no `Cargo.toml` yet, "n/a (no Cargo workspace yet)".
- **Build order:** a child waits on `Blocked by #<x>.` lines under its Constraints; `dl-build-issue` treats it as unblocked when every `#<x>` is closed.

## Layout

- `.agents/skills/<skill>/SKILL.md` and `roles/*.md`: plain markdown any agent can follow.
- `.claude/skills` is a symlink to `.agents/skills`, so Claude Code finds the same files.
- `.claude/agents/dl-<role>.md` are thin Claude Code wrappers that point at the role files.
