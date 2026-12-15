# 0024. v1 targets macOS and Linux

- Status: Accepted
- Date: 2026-12-15

## Context

devlore shells out to git, Orca and Docker and handles many paths. Each platform adds differences to all of those.

## Decision

v1 releases target macOS (Apple Silicon and Intel) and Linux (x86-64 and ARM64), built with `dist` and published as GitHub Releases with an install script and `devlore self update`. Windows comes later.

## Consequences

- Covers the developer's machines and typical CI.
- Adding Windows later means one more build target plus testing every command that touches paths and shells.
