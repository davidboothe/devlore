# 0023. Projects commit skill stubs; the binary serves the skill text

- Status: Accepted
- Date: 2026-12-15

## Context

[0015](0015-skills-bundled-in-binary.md) bundles skills in the binary and had `devlore init` copy them into each project, with `devlore skills update` to refresh them. Copies drift: a teammate with an older or newer binary would read skills that call commands their binary lacks, and the refresh step is easy to forget.

## Decision

`devlore init` commits thin stubs to `.agents/skills/devlore-*/SKILL.md` (linked into `.claude/skills` for Claude Code). A stub holds the skill's name and description, for discovery, and one instruction: run `devlore skill load <name>` and follow it. That command prints the full skill from the binary, with the project's role extensions and config values resolved. `devlore skill show <name>` prints it for reading. When the binary ships a newer stub set, it tells the user to run `devlore init --refresh`. This replaces the copy-and-update part of 0015; the rest of 0015 stands.

## Consequences

- The skill an agent follows always matches the binary that runs it, and upgrading the binary upgrades every project's skills.
- Each skill run costs one extra command.
- The full skill text isn't browsable in the project repo.
