# 0021. Presets are bundled or local files; no remote presets in v1

- Status: Accepted
- Date: 2026-12-15

## Context

Presets capture what a kind of project has in common (spec types, AC levels, commands, role extensions). Teams may want to share house presets across repos. Fetching presets from a git URL would need caching, version pinning and trust decisions.

## Decision

Presets are bundled in the binary (`base`, `webapp`, `webapp-nuxt`, `game`, `game-godot` to start) or are local files a project extends by path (`extends: ./presets/studio.yaml`). Presets may extend other presets; cycles are an error. Remote presets are out of scope for v1.

## Consequences

- Bundled presets change with devlore versions; `devlore config diff --since <version>` and the changelog show what changed, and a project can require a minimum version.
- Sharing a house preset across repos means copying a file for now.
