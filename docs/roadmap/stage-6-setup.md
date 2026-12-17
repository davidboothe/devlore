# Stage 6: `init`, `forge setup`, `doctor`

## Goal

A team can adopt devlore on a new repo by following only the quickstart. `devlore init` writes the project config, skill stubs, agent wrappers and permissions in one commit-ready change. `devlore forge setup` prepares the forge (labels, assets branch, token checks, optional protection). `devlore doctor` checks everything and says what to fix.

## Decisions

- **`init` does what distribution.md lists**, in that order: config, skill stubs, agent wrappers, permissions, `.gitignore`, then it offers `forge setup`.
- **`init` is interactive by default, with a flag for every answer** (distribution.md). With `--yes`, any answer not given as a flag takes its default, and a missing required answer is an error.
- **Skill stubs** go to `.agents/skills/devlore-*/SKILL.md`. `.claude/skills` is linked to that folder; if `.claude/skills` is already a real folder, each devlore skill is linked into it one by one (ADR 0023).
- **`init` is idempotent.** A file it owns carries the `devlore:stub v1` marker or a generated-file header, and only those files are rewritten. `.claude/settings.json` is merged: only `Bash(devlore:*)` is added to `permissions.allow`, and nothing else in the file changes.
- **`init --refresh`** rewrites only stubs and wrappers. When the binary has a newer stub set than the project, every command prints a one-line notice to run it (proposed: the stub set has its own version number, stored in each stub's marker).
- **The forge gains `file_put`, `branch_create` and `protection_apply`** in this stage. The assets branch is an orphan branch: proposed implementation is the git data API (empty tree, a commit with no parents, a ref) on GitHub, and the contents API with a new branch on Gitea.
- **`forge setup` is idempotent** and does: labels, assets branch, `whoami` and repo permission per identity, and on Gitea a check that issue dependencies are enabled. Protection is applied only with `--protect` or by `devlore forge protect` (forge.md).
- **`doctor`** checks binary version against the project's `devlore:` range, config, stubs, tokens, forge setup, agent commands, the launcher and presence it picked and why, protection drift, and ignored events (markers from the wrong author, edited events) on open issues (proposed: open issues only, to bound the requests).
- **Exit codes** (proposed): `doctor` exits 0 when everything passes, 1 when anything fails, and 0 with warnings printed when only warnings exist.

## Constraints

- `init` never deletes a file it didn't create, and never overwrites a file without the devlore marker.
- Account creation stays manual. `forge setup` checks accounts but never creates them.
- Codex's equivalent of the permissions step is to be confirmed when this stage is built (distribution.md). If there is none, `init` prints what to do by hand.

## Visuals

`init`, interactive:

```
$ devlore init
Forge         gitea  http://fynix-dev:3000  Fynix/content-planner   (from git remote origin)
Preset        › webapp-nuxt
Identities    agent: agent   reviewer: reviewer   (Enter to accept)

Writing
  + .devlore/config.yaml
  + .agents/skills/devlore-spec/SKILL.md
  + .agents/skills/devlore-build/SKILL.md
  + .agents/skills/devlore-milestone/SKILL.md
  ~ .claude/skills -> ../.agents/skills
  + .claude/agents/devlore-reviewer.md
  + .claude/agents/devlore-spec-reviewer.md
  ~ .claude/settings.json            (added Bash(devlore:*))
  ~ .gitignore                       (added .devlore/config.local.yaml)

Run `devlore forge setup` now? [Y/n]
```

`init` run again with nothing to change:

```
$ devlore init --yes
Everything is up to date. 0 files changed.
```

A generated stub:

```markdown
---
name: devlore-spec
description: "Turn an idea or issue into a spec an agent can build without asking anything …"
---
<!-- devlore:stub v1 -->
Run `devlore skill load spec` and follow the instructions it prints exactly.
```

`doctor`:

```
$ devlore doctor
Binary      ✓ 0.6.2 satisfies >=0.6 (.devlore/config.yaml)
Config      ✓ all layers valid
Stubs       ! stub set v2 available, project has v1: run `devlore init --refresh`
Tokens      ✓ agent (keychain)   ✓ reviewer (keychain)
Forge       ✓ labels   ✓ assets branch devlore-assets
            ✗ issue dependencies are disabled: Settings › Repository › Enable issue dependencies
Protection  ! main: forge allows agent merges, config says human. Run `devlore forge protect`
Agents      ✓ claude (claude -p)   ✗ codex: `codex` not on PATH (roles.reviewer.agent)
Launcher    local  (orca CLI not on PATH)
Presence    none   (orca CLI not on PATH)
Events      ! #42: comment 118 has a devlore marker from david, an identity-only event kind; ignored
3 failed, 3 warnings
$ echo $?
1
```

## Diagrams

What `init` does (AC1 to AC6):

```mermaid
flowchart TD
  S[devlore init] --> R{"git remote found?"}
  R -- yes --> DET["Detect forge kind, URL, repo"]
  R -- no --> ASK["Ask, or require --forge flags"]
  DET & ASK --> CFG{".devlore/config.yaml exists?"}
  CFG -- no --> WC["Write config from answers (AC1)"]
  CFG -- yes --> KEEP["Keep it, never rewrite (AC2)"]
  WC & KEEP --> STUB["Write stubs to .agents/skills (AC1)"]
  STUB --> CS{".claude/skills"}
  CS -- missing --> LN1["Link the folder"]
  CS -- "real folder" --> LN2["Link each devlore skill inside it (AC4)"]
  CS -- "link already" --> LN3[Leave it]
  LN1 & LN2 & LN3 --> WR["Write .claude/agents/devlore-role.md wrappers"]
  WR --> SET["Merge Bash(devlore:*) into .claude/settings.json (AC3)"]
  SET --> GI["Add config.local.yaml to .gitignore"]
  GI --> OFF{"Offer forge setup (AC5)"}
```

`forge setup` (AC7 to AC10):

```mermaid
sequenceDiagram
  participant D as devlore forge setup
  participant F as Forge
  D->>F: labels_ensure devlore/* (AC7)
  D->>F: does branch devlore-assets exist?
  alt missing
    D->>F: create orphan branch with README (AC8)
  end
  loop each identity
    D->>F: whoami as identity, repo permission
  end
  opt Gitea
    D->>F: read repo settings, dependencies enabled? (AC9)
  end
  opt --protect
    D->>F: apply branch protection or rulesets from merge.rules (AC10)
  end
  D-->>D: print summary, exit 1 on any failure
```

What `doctor` checks, and what each depends on (AC11 to AC13):

```mermaid
flowchart LR
  B[Binary version] --> C[Config valid]
  C --> ST[Stubs current]
  C --> T[Tokens resolve]
  T --> FS[Forge setup]
  FS --> P[Protection matches merge.rules]
  T --> EV[Ignored events on open issues]
  C --> AG[Agent commands on PATH]
  C --> LP["Launcher and presence picked, with reason"]
```

## Behavior and acceptance criteria

### `init`

**AC1.** *(cli)*
- GIVEN the Fresh Nuxt repo
- WHEN `devlore init --preset webapp-nuxt --yes` runs
- THEN it writes exactly the files listed in Visuals, and `devlore config validate` passes on the result

**AC2.** *(cli)*
- GIVEN a repo where `init` already ran, and the user then edited `.devlore/config.yaml` and a stub
- WHEN `devlore init --yes` runs again
- THEN the config file is untouched, the edited stub is restored, and running it a third time changes 0 files

**AC3.** *(cli)*
- GIVEN the Repo with existing .claude scenario
- WHEN `init` runs
- THEN `.claude/settings.json` has `Bash(devlore:*)` added to `permissions.allow`, and every other key, value and the existing ordering are unchanged

**AC4.** *(cli)*
- GIVEN `.claude/skills` is a real folder holding a skill of the user's
- WHEN `init` runs
- THEN the user's skill is untouched, and each `devlore-*` skill is a link inside that folder

**AC5.** *(cli)*
- GIVEN `init --yes` without `--forge-setup`
- WHEN it finishes
- THEN it prints the `devlore forge setup` command and doesn't run it

**AC6.** *(cli)*
- GIVEN a project whose stubs carry `devlore:stub v1` and a binary whose stub set is v2
- WHEN any devlore command runs
- THEN it prints one line suggesting `devlore init --refresh`, and `init --refresh` updates stubs and wrappers only

### `forge setup` and `forge protect`

**AC7.** *(contract)*
- GIVEN a repo with none of devlore's labels, and one with a `devlore/stage:review` label of the wrong colour
- WHEN `forge setup` runs twice
- THEN after the first run every label exists with the configured colour and description, and the second run changes nothing

**AC8.** *(contract)*
- GIVEN a repo without the assets branch
- WHEN `forge setup` runs
- THEN `devlore-assets` exists with no history shared with the default branch

**AC9.** *(live)*
- GIVEN the Gitea without dependencies scenario
- WHEN `forge setup` runs
- THEN it reports the disabled setting with where to turn it on, and exits 1

**AC10.** *(live)*
- GIVEN the default merge rules (`milestone/*` agent, `main` human)
- WHEN `devlore forge protect` runs
- THEN on Gitea `main` has a merge whitelist of human accounts only and `milestone/*` allows the agent account; on GitHub `main` has a ruleset requiring one approving review

### `doctor`

**AC11.** *(cli)*
- GIVEN the Broken setup scenario
- WHEN `devlore doctor` runs
- THEN it prints each check's result as in Visuals and exits 1

**AC12.** *(contract)*
- GIVEN an open issue with a spec approval marker posted by the reviewer identity, and an edited devlore event
- WHEN `doctor` runs
- THEN both are listed under Events with the issue, comment and reason

**AC13.** *(cli)*
- GIVEN `launcher: auto` and no `orca` on `PATH`
- WHEN `doctor` runs
- THEN it reports `Launcher local` and `Presence none`, each with the reason `orca CLI not on PATH`

## Data scenarios

- **Fresh Nuxt repo**: a git repo with a `package.json` and a remote `http://fynix-dev:3000/Fynix/example.git`, and no `.claude` or `.agents` folders.
- **Repo with existing .claude**: `.claude/settings.json` with 6 allowed commands, a hook, and a custom key; `.claude/skills/` holding one user skill.
- **Gitea without dependencies**: Docker Gitea with issue dependencies disabled on the repo.
- **Broken setup**: dependencies disabled, `codex` missing, protection loosened on `main`, an outdated stub set, and one wrong-author marker.

## Out of scope and deferred

- Creating forge accounts or tokens.
- Homebrew and `self update`: stage 8.
- The wiki quickstart itself (ADR 0026); this stage only makes it possible.

<details>
<summary>Original request</summary>

Stage 6, Install and setup: `init` (stubs, agent wrappers, permissions, `--refresh`), `forge setup/protect`, `doctor`. Done when a fresh repo reaches a first merged PR by following only the quickstart.

</details>
