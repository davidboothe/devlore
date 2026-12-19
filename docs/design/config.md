# Config

Status: **v1 design, in progress**. Read [README.md](README.md) first.

Config is how one universal workflow fits many projects: a Nuxt webapp, a Godot game, a CLI tool. The skills, the state machine and the event protocol never change between projects. Everything that does change is config.

## Goals

- **A small project file.** A project states only how it differs from a preset, usually a dozen lines.
- **Shared policy can't be loosened locally.** Merge rules, spec rules and gates are the team's agreement. A developer's personal overrides can't weaken them, and neither can a PR branch.
- **Personal choices stay personal.** Which agent you use, your tokens and your local paths don't belong in the committed file.
- **Mistakes fail loudly.** An unknown key, a wrong type or a bad value is an error, never silently ignored.

## Layers

Config is resolved from these layers, lowest priority first:

```mermaid
flowchart BT
  D["1. Built-in defaults<br/>(compiled into devlore)"] --> P["2. Preset chain<br/>extends: game-godot → game → base"]
  P --> R["3. Project config<br/>.devlore/config.yaml (committed)"]
  R --> U["4. User config<br/>~/.config/devlore/config.yaml"]
  U --> L["5. Local config<br/>.devlore/config.local.yaml (gitignored)"]
  L --> E["6. Environment and flags<br/>DEVLORE_*, --set key=value"]
```

| Layer | Who writes it | Typical contents |
| --- | --- | --- |
| 1. Built-in defaults | devlore | Stages, event protocol defaults, the `base` preset |
| 2. Presets | devlore (bundled), or a project's own file | Spec types, AC levels, commands, role extensions for a kind of project |
| 3. Project | The team, through PRs | Forge, repo, identities, merge rules, commands, overrides |
| 4. User | You, once per machine | Your agent preferences, token locations |
| 5. Local | You, per checkout | Machine-specific paths and ports |
| 6. Environment and flags | Scripts, tests, one-off runs | Anything allowed at layers 4 and 5 |

`devlore config show --resolved` prints the merged result with the layer each value came from:

```
merge.rules[0].merger = agent        # project (.devlore/config.yaml:31)
roles.reviewer.agent  = codex        # user (~/.config/devlore/config.yaml:4)
spec.ac.levels        = [unit, …]    # preset game
```

## Shared and personal keys

Every key is either **shared** or **personal**. This is the rule that keeps policy safe:

| Kind | Examples | Allowed in layers |
| --- | --- | --- |
| **Shared** (team policy) | `forge.*`, `identities.*`, `merge.*`, `spec.*`, `workflow.*`, `labels.*`, `assets.*` | 1 to 3 only |
| **Personal** | `roles.*.agent`, `roles.*.via`, `launcher`, `presence`, `agents.*`, `auth.*`, `human.*`, `paths.*`, `ports.*`, `orca.*` | Any |

Setting a shared key at layers 4 to 6 is an error, and the error names the key and the layer.

Role-to-agent assignment is personal on purpose. One developer may have only Claude; another may want Codex to review. The result is the same protocol either way (decision [0016](../decisions/0016-agent-agnostic-roles.md)), so who runs a role doesn't affect the team.

### Policy is read from the target branch

A PR branch could edit `.devlore/config.yaml` to loosen its own merge rule and then merge itself. So when devlore checks **gates and merge permission**, it reads the shared config from the PR's **target branch on the forge** (through the contents API), not from the worktree. Everything else (commands, spec types for drafting) comes from the worktree as usual.

A change to merge policy therefore takes effect only after it's merged, by whoever is allowed to merge into that branch.

## Merge rules between layers

- **Maps merge key by key**, deeply.
- **Lists replace** the lower layer's list whole. For example, a project setting `spec.ac.levels` replaces the preset's levels instead of appending to them.
- **`null` removes** a key set by a lower layer, e.g. dropping a preset's spec type with `spec.types.mechanic: null`.
- **Keyed collections are maps, not lists**, so they merge naturally: spec types, roles, agents, identities, commands. Inside a spec type, `sections` is a list and replaces whole, because section order matters.

Merge rules (`merge.rules`) are a list for the same reason: order decides which rule matches first.

## Presets

A preset is a config file like any other, with a name and optional `extends`:

```yaml
# bundled preset: game
name: game
extends: base
spec:
  ac:
    levels: [unit, integration, playtest, perf]
  types:
    mechanic: { … }
    level:    { … }
    bug:      { … }
roles:
  designer:
    extension: roles/designer-game.md   # bundled role extension, see "Role overrides"
```

- **Bundled presets** ship in the binary (decision [0015](../decisions/0015-skills-bundled-in-binary.md)): `base`, `webapp`, `webapp-nuxt`, `game` (AC levels `unit / integration / playtest / perf` and the `mechanic` spec type from [spec.md](spec.md)) and `game-godot` (`game` with Godot's commands). Exact list to be settled with the first projects.
- **A project can extend a local file**: `extends: ./presets/studio.yaml`. That's how a team shares house rules across its repos by copying one file, until remote presets exist.
- **Chains are allowed** (`game-godot` → `game` → `base`). Cycles are an error.
- **Presets change with devlore versions.** `devlore config diff --since <version>` shows what changed in the resolved config after an upgrade, and the changelog lists preset changes. A project can pin `devlore: ">=1.2"` to refuse an older binary.

### Upgrades: `config diff` and `config migrate`

`config diff --since <version>` (issue #15) resolves the project's preset chain twice, from its `extends` alone (so neither side holds the project's own values): once with the bundled defaults and presets of release `<version>`, once with this binary's. It prints each changed value with the layer it comes from now, then whether the project, user or local file sets any of the changed keys (that value wins, so the change doesn't reach the project):

```
$ devlore config diff --since 0.5.0
spec.types.feature.sections      + { id: risks, heading: Risks, required: false }   (preset webapp)
workflow.review.fix_check_limit  2 → 3                                              (built-in default)
No changes from your project, user or local files.
```

Changes from presets come first, then those from the built-in defaults, each group in key order. A list is shown as the items it gained (`+`) and lost (`-`); a key that came or went as `(unset)`. The binary keeps a snapshot of every earlier release's defaults and presets it can name, in `content/releases/<version>/` (embedded with the rest of `content/`); a version it has no snapshot of is an error listing the ones it knows. Each release adds its own snapshot before it is tagged (`content/releases/README.md`). There have been no releases yet, so the binary knows none, and the tests use a snapshot of their own.

`config migrate` rewrites a config file whose `version:` is older than this binary's schema version to the current one, one migration step at a time. Every edit is made to the text in place (keys renamed where they stand, the version number replaced), so comments, key order and formatting stay. A migration declares the keys it renames; after each step devlore checks that every other key is still there with the same value and refuses the whole migration otherwise, so a migration can never drop or weaken a shared key, a merge rule or any other policy setting. The migrated files must pass `config validate` before any is written, and they are written all or none: each to a new file next to it first, then all renamed into place. Schema version 1 is the only one so far, so there are no migrations yet; the framework is tested with a test-only version 0.

## Role overrides

Roles are markdown files bundled with devlore (`developer`, `reviewer`, `tie-breaker`, `qa`, `designer`, `drift-check`, `spec-reviewer`, `sequencer`, `integration-reviewer`). Most of a role is universal, but some parts are project-specific (the `dl-*` designer was all Nuxt UI, Storybook and Playwright).

A preset or project adds to a role with a markdown file:

```
.devlore/roles/designer.md
```

```markdown
---
mode: append        # append (default) | replace
---
## Mockups in this project
Build mockups as Storybook stories with real Nuxt UI components …
```

- **`append`** (the default) adds the file under the universal role, so the project gets improvements to the base role on upgrade.
- **`replace`** swaps the role out entirely. That's for roles a project does completely differently, and `devlore doctor` lists replaced roles so they aren't forgotten when the base role changes.
- **Resolution order** follows the layers: universal role, then preset extensions in chain order, then the project's file.
- `devlore role show <role>` prints the final text an agent will receive.

## The schema

Top-level keys:

| Key | Kind | Holds |
| --- | --- | --- |
| `version` | shared | Config schema version (`1`) |
| `extends` | shared | Preset name or file path |
| `devlore` | shared | Required devlore version range (optional) |
| `project` | shared | `name` |
| `forge` | shared | `kind` (github, gitea), `url`, `repo`, `default_branch` |
| `identities` | shared | Logical actors and their accounts ([forge.md](forge.md#identities)) |
| `workflow` | shared | Toggles: `brainstorm`, `drift_check`, `qa`; `review.fix_check_limit` (escalate after this many failed fix checks) |
| `spec` | shared | `ai_review`, AC levels, lint, spec types ([spec.md](spec.md)) |
| `merge` | shared | `method`, `rules`, `required_checks`, `milestone_branches` (`enabled`, `prefix`: read from the default branch, it decides which branch a milestone's issue PRs may target) ([forge.md](forge.md#merge-policy)) |
| `milestone` | shared | `max_parallel_issues` (default 2: runs live at once in a milestone), `tick_minutes` (default 5: the runner's tick), read from the milestone branch ([forge.md](forge.md#milestone-branches)) |
| `branches` | shared | `task_prefix`, `spec_prefix` |
| `labels` | shared | Label colors and descriptions (names are fixed under `devlore/`, decision [0014](../decisions/0014-namespaced-labels.md)) |
| `assets` | shared | `branch` |
| `commands` | shared | Named project commands: `install`, `verify`, `verify_ui`, `dev`, … |
| `docs` | shared | Wiki pages and repo docs to read always / when relevant |
| `roles` | personal | Per role: `agent`, `via` (`subagent`, or `launcher` for its own agent in the issue's worktree); `extension` is shared |
| `launcher` | personal | Where devlore starts agents: `auto` (default), `local` or `orca` ([README.md](README.md#launchers-and-presence)) |
| `presence` | personal | How a human sees progress: `auto` (default), `orca` or `none` |
| `agents` | personal | Known agents: headless command for the `local` launcher (e.g. `claude -p`), Orca agent id, whether it supports sub-agents |
| `orca` | personal | `repo` selector, board column ids per stage; used only when the launcher or presence is `orca` |
| `ports` | personal | Per-issue port formulas, e.g. `app: "4000+n"` |
| `paths` | personal | `cache` (default `$XDG_CACHE_HOME/devlore`, else `~/.cache/devlore`), `worktrees` (where the `local` launcher puts issue worktrees, as `<worktrees>/<repo>/<issue>`; required to use it, [launcher.md](launcher.md)) |
| `docker` | shared | `compose_prefix` |
| `auth` | personal | Token sources per identity (env var name, keychain entry, file) — never the token itself |
| `human` | personal | You, the human: `user` (your forge login) and your token's sources `env`, `keychain`, `file` (as in `auth`). Not an identity: agents never act as the human ([forge.md](forge.md#the-human)) |

`roles` mixes kinds: `agent` and `via` are personal, while `extension` is shared, because it changes what the role does.

## Example: content-planner on devlore

The 86-line `.agents/dl.yaml` becomes:

```yaml
# .devlore/config.yaml
version: 1
extends: webapp-nuxt
project: { name: Content Campaign Studio }

forge:
  kind: gitea
  url: http://fynix-dev:3000
  repo: Fynix/content-planner

identities:
  agent:    { user: agent }
  reviewer: { user: reviewer }

docs:
  always_read: [wiki:Scope]
  read_when_relevant: [wiki:Architecture, wiki:Data-Layer, wiki:Roadmap]

docker: { compose_prefix: cp- }
```

Everything else comes from `webapp-nuxt`: the pnpm commands, the Storybook designer extension, the AC levels `unit / route / story / qa`, the spec types, and default merge rules (agents merge into `milestone/*`, humans into `main`). Personal settings go in your user file:

```yaml
# ~/.config/devlore/config.yaml
roles:
  spec-reviewer: { agent: claude, via: subagent }
  reviewer:      { agent: codex,  via: launcher }
auth:
  gitea/agent:    { keychain: devlore-fynix-agent }
  gitea/reviewer: { keychain: devlore-fynix-reviewer }
human: { user: david }   # your own forge login; see forge.md, "The human"
```

`human` is personal like `auth`: each developer names their own account, so it belongs in the user file (or `.devlore/config.local.yaml`), not the committed one.

## Validation and tooling

- **Strict parsing:** unknown keys, wrong types and shared keys at personal layers are errors with file and line.
- **JSON Schema:** `devlore config schema` prints it, so editors give autocomplete and inline errors for `.devlore/config.yaml`.
- **Commands:**

```
devlore config show [--resolved] [--origin]   # merged config, optionally with where each value came from
devlore config get <key>                      # one value, for skills and scripts
devlore config validate                       # all layers, plus checks against the forge (repo exists, identities resolve)
devlore config diff --since <version>         # what changed after an upgrade (see "Upgrades")
devlore config schema                         # JSON Schema
devlore config migrate                        # rewrite an older `version:` to the current one, in place
```

## Decisions

Recorded in [`../decisions/`](../decisions/README.md): [0018](../decisions/0018-layered-yaml-config.md) layered YAML, [0019](../decisions/0019-shared-and-personal-config-keys.md) shared and personal keys, [0020](../decisions/0020-policy-read-from-target-branch.md) policy from the target branch, [0021](../decisions/0021-bundled-and-local-presets.md) presets, [0022](../decisions/0022-role-overrides-append.md) role overrides, [0028](../decisions/0028-devlore-launches-agents-orca-optional.md) launcher and presence.
