# 0015. Skills ship inside the binary; releases on GitHub

- Status: Accepted; install and update refined by [0023](0023-skill-stubs.md)
- Date: 2026-12-14

## Context

The skills call CLI commands, so the two must stay in step. The skills must also work for more than one agent runtime (Claude, Codex, …), which rules out a Claude-only plugin as the only channel.

## Decision

Skills, roles and presets are embedded in the `devlore` binary. `devlore init` installs them into a project (with wrappers for each agent runtime), and `devlore skills update` refreshes them after an upgrade. The binary is distributed through GitHub Releases of this public repo to start with.

## Consequences

- A skill never calls a command its binary lacks.
- Updating skills means updating the binary.
- Package managers (Homebrew tap and so on) can be added later without changing this.
