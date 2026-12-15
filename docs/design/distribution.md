# Distribution

Status: **v1 design, in progress**. Read [README.md](README.md) and [config.md](config.md) first.

How devlore gets from this repo onto a developer's machine and into a project, and how both stay up to date. The user-facing version of this (install, quickstart, upgrade) goes in the wiki once it's built (decision [0017](../decisions/0017-docs-in-repo-adrs-wiki-for-users.md)).

## The pieces

| Piece | Where it lives | How it gets there |
| --- | --- | --- |
| `devlore` binary | Each developer's machine | GitHub Release, install script |
| Skills, roles, presets | Inside the binary ([0015](../decisions/0015-skills-bundled-in-binary.md)) | Comes with the binary |
| Skill stubs and agent wrappers | The project repo (committed) | `devlore init` |
| Project config | `.devlore/config.yaml` (committed) | `devlore init` |
| Personal config, tokens | `~/.config/devlore/`, OS keychain | `devlore auth set`, by hand |
| Labels, assets branch, protection | The forge | `devlore forge setup` |

## Getting the binary

Releases are built with [`dist`](https://github.com/axodotdev/cargo-dist) (formerly cargo-dist). Pushing a version tag (`v0.3.0`) runs a GitHub Actions workflow that builds every target, generates checksums and creates the GitHub Release with an install script.

```sh
curl -LsSf https://github.com/davidboothe/devlore/releases/latest/download/devlore-installer.sh | sh
devlore --version
```

- **Targets for v1:** macOS (Apple Silicon and Intel) and Linux (x86-64 and ARM64). Windows can be added later as one more target.
- **Updating:** `devlore self update` downloads the latest release (dist supports this through its updater). Re-running the install script also works.
- **From source:** `cargo install --git https://github.com/davidboothe/devlore devlore` for anyone with Rust.
- **Later:** a Homebrew tap, which dist can generate from the same release.

## Installing into a project

```sh
cd my-project
devlore init --preset webapp-nuxt
```

`devlore init` is interactive by default (with flags for every answer, so agents and scripts can run it non-interactively). It:

1. **Writes `.devlore/config.yaml`**: the preset, the forge kind, URL and repo (detected from `git remote`), and identities.
2. **Installs skill stubs** into `.agents/skills/devlore-*/SKILL.md`, which Codex and other agents read, and links `.claude/skills` to the same folder for Claude Code, as content-planner already does. If `.claude/skills` is already a real folder, it links each devlore skill individually instead.
3. **Generates agent wrappers** for roles that run as Claude Code sub-agents (`.claude/agents/devlore-<role>.md`), with each role's tool restrictions.
4. **Adds permissions**: `Bash(devlore:*)` to `.claude/settings.json`, merged into the existing file, never overwriting it. Codex's equivalent is to be confirmed when we build this. Because every forge, worktree and agent launch goes through devlore, this one rule covers the whole workflow, and devlore's own gates keep it safe.
5. **Adds `.devlore/config.local.yaml` to `.gitignore`.**
6. **Offers `devlore forge setup`** (below).

Everything `init` writes goes in one commit-ready change, and `devlore init` run again is safe: it updates what it owns and leaves everything else alone.

### Skill stubs: the content comes from the binary

The committed skill files are **thin stubs**. A stub holds only what an agent needs to discover the skill (its name and description), plus one instruction:

```markdown
---
name: devlore-spec
description: "Turn an idea or issue into a spec an agent can build without asking anything …"
---
<!-- devlore:stub v1 -->
Run `devlore skill load spec` and follow the instructions it prints exactly.
```

`devlore skill load spec` prints the full skill from the binary, with the project's role extensions ([0022](../decisions/0022-role-overrides-append.md)) and config values already resolved.

Why stubs instead of copying the full skills into each repo:

- **The skill always matches the binary that runs it.** With copies, a teammate with an older binary would read skills that call commands their binary lacks, or the reverse.
- **No update step to forget.** Upgrading the binary upgrades every skill in every project at once.
- **Config is resolved for the agent.** The skill text can say "run the verify command" with the actual command filled in, instead of telling the agent to look it up.

The cost is one extra command per skill run, and the full text isn't browsable in the project repo; `devlore skill show <name>` prints it for reading.

Stubs change rarely (only when a skill is added, removed or renamed, or its description changes). When the binary has a newer stub set than the project, devlore prints a one-line notice to run `devlore init --refresh`.

### Version alignment

- A project can require a minimum binary: `devlore: ">=0.4"` in `.devlore/config.yaml`. An older binary refuses to run there and says how to update.
- Three versions are independent: the **binary** (semver), the **config schema** (`version: 1`, with `devlore config migrate`) and the **event schema** (`devlore:v1`, which every later binary keeps reading, [0004](../decisions/0004-structured-events-and-reducer.md)).

## Setting up the forge

`devlore forge setup` prepares a repo for devlore. It's idempotent, so it's safe to run again after an upgrade:

- creates or updates the `devlore/` labels,
- creates the assets branch ([0010](../decisions/0010-assets-branch.md)),
- checks each identity's token (`whoami`) and its permissions on the repo,
- on Gitea, checks that issue dependencies are enabled in the repo settings,
- optionally applies branch protection or rulesets matching the merge rules ([0008](../decisions/0008-merge-policy-ceiling.md)).

Account creation stays manual, with the wiki walking through it: the Gitea `agent` and `reviewer` users, or the GitHub bot account. Tokens go in with `devlore auth set <identity>`.

`devlore doctor` checks everything at once (binary version, config, stubs, tokens, forge setup, agent commands, and which launcher and presence it picked) and says what to fix.

## This repo's layout

```
devlore/
├── Cargo.toml                 # workspace
├── crates/
│   ├── devlore/               # the binary: CLI parsing, commands, wiring
│   ├── devlore-core/          # pure logic: events, reducer, `next`, guards, merge policy, spec render and validate, config resolution
│   ├── devlore-forge/         # Forge trait, GitHub and Gitea backends, fake forge for tests
│   └── devlore-launch/        # Launcher and Presence traits: local and orca launchers, orca and none presence
├── content/                   # embedded in the binary at build time
│   ├── skills/                # devlore-brainstorm, devlore-spec, devlore-build, devlore-milestone, …
│   ├── roles/                 # developer, reviewer, tie-breaker, qa, designer, …
│   └── presets/               # base, webapp, webapp-nuxt, game, game-godot
├── docs/
│   ├── design/
│   └── decisions/
├── CHANGELOG.md
└── .github/workflows/         # CI, and dist's release workflow
```

- `devlore-core` has no network or filesystem access, so the reducer, policy and spec rendering are tested as plain functions.
- `content/` is embedded with a crate such as `rust-embed`. A debug build can read it from disk instead, so skill edits don't need a rebuild while developing.
- devlore is developed with devlore once the build lifecycle works: this repo gets its own `.devlore/config.yaml`.

## The wiki

The wiki is the user manual. Planned pages:

| Page | Covers |
| --- | --- |
| Home | What devlore is, the lifecycle diagram, links |
| Installation | The install script, `self update`, from source |
| Quickstart | `devlore init` on a new project to a first merged PR |
| Forge setup | GitHub bot account; Gitea agent and reviewer users; tokens; protection |
| Configuration | Layers, shared vs personal keys, common recipes |
| Configuration reference | Every key; generated from the JSON Schema |
| Presets | What each bundled preset sets, and how to write your own |
| Skills and roles | What each skill does; how to extend a role |
| Upgrading | Binary, stubs, config migrations, release notes |
| Troubleshooting | `devlore doctor` output explained |

## Decisions

Recorded in [`../decisions/`](../decisions/README.md): [0015](../decisions/0015-skills-bundled-in-binary.md) skills bundled in the binary, [0023](../decisions/0023-skill-stubs.md) skill stubs, [0024](../decisions/0024-v1-platforms.md) platforms, [0025](../decisions/0025-dual-license.md) licence, [0026](../decisions/0026-wiki-authoring.md) wiki authoring, [0027](../decisions/0027-zero-x-until-end-to-end.md) 0.x until end to end, [0028](../decisions/0028-devlore-launches-agents-orca-optional.md) Orca optional.
