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
- **Updating:** `devlore self update` (issue #15; ADR [0031](../decisions/0031-self-update-verifies-dist-artifacts.md)) installs the latest release from dist's release artifacts, without dist's updater program or install script. It reads the latest release's `dist-manifest.json`, and goes on only when that version is newer than the binary's (never an older or equal one; a 0.x minor bump is flagged as possibly breaking). It downloads `devlore-<target>.tar.xz` for its own target and the checksum dist publishes (`<archive>.sha256`, else `sha256.sum`), refuses unless the archive's SHA-256 matches exactly (or when there is no checksum), unpacks the `devlore` binary in memory, and replaces itself atomically: a new file next to it with the same permissions, renamed over it. Nothing downloaded is ever run. It never pushes a tag or makes a release, and it refuses inside a launched agent run (the checks the human's decisions use, scanning every repository under `paths.worktrees`, read from the user file alone when the config doesn't resolve; ADR 0031 says where it is weaker). It always updates from this repository's releases: the `DEVLORE_RELEASES_URL` override exists only in test builds, since whoever sets it would control the archive and its checksum alike. Redirects stay `https://`, only a checksum line naming the archive counts in `sha256.sum`, pre-releases are refused, the unpacked size is capped, and setuid and setgid bits are never kept. The checksum guards against a corrupt or swapped download; it comes from the same release, so it can't vouch for a release published with stolen rights. Re-running the install script also works.
- **From source:** `cargo install --git https://github.com/davidboothe/devlore devlore` for anyone with Rust.
- **Later:** a Homebrew tap, which dist can generate from the same release.

## Installing into a project

```sh
cd my-project
devlore init --preset webapp-nuxt
```

`devlore init` is interactive by default (with flags for every answer, so agents and scripts can run it non-interactively). It:

1. **Writes `.devlore/config.yaml`**: the preset, the forge kind, URL and repo (detected from `git remote origin`), identities, and `devlore: ">=<this binary's major.minor>"`. It never asks for or writes a token: tokens go in with `devlore auth set`. An existing config is never rewritten.
2. **Installs skill stubs** into `.agents/skills/devlore-*/SKILL.md`, which Codex and other agents read, and links `.claude/skills` to the same folder for Claude Code, as content-planner already does. If `.claude/skills` is already a real folder, it links each devlore skill individually instead (`.claude/skills/devlore-spec -> ../../.agents/skills/devlore-spec`).
3. **Generates agent wrappers** for roles that run as Claude Code sub-agents (`.claude/agents/devlore-<role>.md`; the stub set names `reviewer` and `spec-reviewer`), with each role's tool restrictions: `Bash, Read, Grep, Glob`, no file edits. A wrapper only tells the sub-agent to run `devlore role show <role>` and follow it.
4. **Adds permissions**: `Bash(devlore:*)` to `.claude/settings.json`, merged into the existing file as a text edit: the rule is appended to `permissions.allow` and every other key, value and the order stay as they were. A file that isn't a JSON object is left alone and reported. **Codex:** no Codex permissions file could be confirmed when this was built, so `init` prints that `devlore` commands have to be allowed in Codex's own approval settings by hand. Because every forge, worktree and agent launch goes through devlore, this one rule covers the whole workflow, and devlore's own gates keep it safe.
5. **Adds `.devlore/config.local.yaml` to `.gitignore`.**
6. **Offers `devlore forge setup`** (below): interactively it asks; with `--yes` it only prints the command, unless `--forge-setup` is given.

Everything `init` writes goes in one commit-ready change, and `devlore init` run again is safe: it updates what it owns and leaves everything else alone. A file `init` owns carries the `<!-- devlore:stub v<n> -->` marker; a file without it is never overwritten (it's reported), and `init` never deletes a file. A stub or wrapper from a newer stub set than the binary's is left alone too (an older binary never downgrades it). `init` never writes through a link (a `.claude` that links elsewhere, say) or to a path that resolves outside the repository: it reports the file as not written and exits 1. Every write goes to a temporary file in the same folder first and is then renamed into place. A second run with nothing to change prints `Everything is up to date. 0 files changed.`

`init` is interactive by default, with a flag for every answer: `--preset`, `--forge-kind`, `--forge-url`, `--repo`, `--agent-user`, `--reviewer-user`. With `--yes`, any answer not given takes its default (the remote's forge, a preset guessed from `package.json`, `agent` and `reviewer` on Gitea), and a missing required answer (no remote and no `--repo`; GitHub's machine account) is an error before anything is written.

### Skill stubs: the content comes from the binary

The committed skill files are **thin stubs**. A stub holds only what an agent needs to discover the skill (its name and description), plus one instruction:

```markdown
---
name: devlore-spec
description: "Turn an idea or issue into a spec an agent can build without asking anything …"
---
<!-- devlore:stub v2 -->
Run `devlore skill load spec` and follow the instructions it prints exactly.
```

`devlore skill load spec` prints the full skill from the binary, with the project's role extensions ([0022](../decisions/0022-role-overrides-append.md)) and config values already resolved.

Why stubs instead of copying the full skills into each repo:

- **The skill always matches the binary that runs it.** With copies, a teammate with an older binary would read skills that call commands their binary lacks, or the reverse.
- **No update step to forget.** Upgrading the binary upgrades every skill in every project at once.
- **Config is resolved for the agent.** The skill text can say "run the verify command" with the actual command filled in, instead of telling the agent to look it up.

The cost is one extra command per skill run, and the full text isn't browsable in the project repo; `devlore skill show <name>` prints it for reading.

Stubs change rarely (only when a skill is added, removed or renamed, or its description changes). The stub set has its own version, in `content/stubs.txt` with the list of skills and agent wrappers, and each stub and wrapper's marker carries it. When the binary has a newer stub set than the project's oldest stub, every command prints one line on stderr (stdout stays machine-readable):

```
notice: devlore has skill stub set v2, this project has v1: run `devlore init --refresh`
```

`devlore init --refresh` rewrites only the stubs and wrappers. `doctor` reports the same thing in its Stubs row.

### Version alignment

- A project can require a minimum binary: `devlore: ">=0.4"` in `.devlore/config.yaml`. `devlore doctor` checks it (comparisons `>=`, `>`, `<=`, `<`, `=`, comma-separated). Refusing to run every other command there is still to come.
- Three versions are independent: the **binary** (semver), the **config schema** (`version: 1`, with `devlore config migrate`) and the **event schema** (`devlore:v1`, which every later binary keeps reading, [0004](../decisions/0004-structured-events-and-reducer.md)).

## Setting up the forge

`devlore forge setup` prepares a repo for devlore. It's idempotent, so it's safe to run again after an upgrade or an interrupted run:

- creates or updates the `devlore/` labels (colors and descriptions from `labels.*` in config, else devlore's),
- creates the assets branch ([0010](../decisions/0010-assets-branch.md)) as an orphan branch with a README, when it's missing (on Gitea with git from your checkout, see [forge.md](forge.md#assets-screenshots-videos)),
- checks each identity's token (`whoami`) and its permission on the repo: write is needed, admin is a warning (an admin agent could change protection),
- on Gitea, checks that issue dependencies are enabled in the repo settings,
- with `--protect`, applies branch protection or rulesets matching the merge rules, as the human ([0008](../decisions/0008-merge-policy-ceiling.md); `devlore forge protect` does only this step, and it never loosens what the forge has: [forge.md](forge.md#native-protection-as-a-backstop)).

It prints one row per step and exits 1 when any fails:

```
Labels      ✓ labels: 12 created
Assets      ✓ assets branch devlore-assets created (git push)
Identities  ✓ agent (agent, write)   ✓ reviewer (reviewer, write)
Forge       ✗ issue dependencies are disabled: Settings › Repository › Enable issue dependencies
Protection  - not applied: run `devlore forge protect` (or `forge setup --protect`)
1 failed
```

Account creation stays manual, with the wiki walking through it: the Gitea `agent` and `reviewer` users, or the GitHub bot account. Tokens go in with `devlore auth set <identity>`.

`devlore doctor` checks everything at once and says what to fix. It never writes, and never prints a token, whole or in part: the Tokens row names only where each token came from.

| Row | Checks |
| --- | --- |
| Binary | this binary against the project's `devlore:` range |
| Config | every layer resolves; the default branch's `.devlore/config.yaml` exists and names identities (without them every agent event is ignored) |
| Stubs | the project's stub set against the binary's |
| Tokens | each identity's token, and the human's, is found and signs in as its account |
| Forge | labels, the assets branch, Gitea's issue dependencies |
| Protection | the forge's protection against what `forge protect` would write (with the human's token, which can read it) |
| Agents | the command of each agent a launched role uses is on `PATH` |
| Launcher, Presence | which backend `auto` picked, and why (`local  (orca CLI not on PATH)`, `(orca app not running)`), and the last presence call that failed, if any |
| Events | devlore markers on open issues and their PRs that don't count: from the wrong author, edited after posting, malformed; with the issue, comment and reason |

It exits 0 when every check passes, 0 with the warnings (`!`) printed when there are only warnings, and 1 when any check fails (`✗`).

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
│   ├── presets/               # base, webapp, webapp-nuxt, game, game-godot
│   └── releases/              # earlier releases' defaults and presets, for `config diff --since`
│   └── stubs.txt              # the skill stub set `devlore init` writes, and its version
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

Recorded in [`../decisions/`](../decisions/README.md): [0015](../decisions/0015-skills-bundled-in-binary.md) skills bundled in the binary, [0023](../decisions/0023-skill-stubs.md) skill stubs, [0024](../decisions/0024-v1-platforms.md) platforms, [0025](../decisions/0025-dual-license.md) licence, [0026](../decisions/0026-wiki-authoring.md) wiki authoring, [0027](../decisions/0027-zero-x-until-end-to-end.md) 0.x until end to end, [0028](../decisions/0028-devlore-launches-agents-orca-optional.md) Orca optional, [0031](../decisions/0031-self-update-verifies-dist-artifacts.md) `self update`.
