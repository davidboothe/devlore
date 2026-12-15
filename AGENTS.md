# AGENTS.md

devlore is a Rust CLI plus a set of agent skills that take work from an idea to a merged pull request on GitHub or Gitea: brainstorm, spec, AI and human spec review, build, PR review, merge. The workflow state lives on the forge, and the CLI decides what happens next. Start with [docs/design/README.md](docs/design/README.md).

## Repo map

| Path | What it holds |
| --- | --- |
| `docs/design/` | How devlore works now: principles, forge, specs, config, distribution |
| `docs/decisions/` | One decision record (ADR) per decision. New ones start from [`template.md`](docs/decisions/template.md); the rules are in [its README](docs/decisions/README.md) |
| `.agents/skills/` | The temporary `dl-*` skill suite we use to build devlore. See [its README](.agents/skills/README.md) |
| `.claude/` | Claude Code wiring: `skills` links to `.agents/skills`; `agents/` holds the role wrappers |

## Rules

- **Design docs and ADRs are authoritative.** If your work needs a different decision, say so and record it as a new ADR that supersedes the old one. Never edit an accepted ADR beyond its status line and typos.
- **Verify before you hand off:** `cargo fmt --check && cargo clippy -- -D warnings && cargo test`. Until a `Cargo.toml` exists, verify is "n/a (no Cargo workspace yet)"; say so rather than inventing a check. The Rust toolchain is 1.100.
- **Commits** are `<area>: <what>`, e.g. `spec: parse the header block`.
- **Never amend or force-push** a branch someone else may have.
- **PRs go to `main`. Only the human merges.**
- **Never touch an issue labeled `devlore/human`.**

## How work flows

- The forge is GitHub, `davidboothe/devlore`, used through `gh`.
- Ideas go through `dl-brainstorm` to a `devlore/idea` issue.
- Specs live in GitHub issue bodies, never in repo files. Write them with `dl-spec`. The human approves by adding the `devlore/spec:approved` label.
- Approved issues are built with `dl-build-issue`.
- Tests carry the id of the acceptance criterion they prove, `[#<issue>-AC<k>]`, in a comment on the line above `#[test]`; the function is named `ac<k>_<what>`.
