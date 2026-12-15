# 0018. Config is layered YAML, strictly validated

- Status: Accepted
- Date: 2026-12-15

## Context

One universal workflow has to fit many projects, each stating only how it differs. Config holds deeply nested data (spec types with lists of sections, ordered merge rules). The `dl-*` suite used a YAML subset parsed in bash.

## Decision

Config is YAML, resolved from six layers, lowest priority first: built-in defaults, the preset chain, the project's `.devlore/config.yaml`, the user's `~/.config/devlore/config.yaml`, a gitignored `.devlore/config.local.yaml`, then environment variables and flags. Maps merge key by key; lists replace the lower layer's list whole; `null` removes a key. Collections that should combine (spec types, roles, agents, identities, commands) are maps keyed by id. Unknown keys and wrong types are errors with file and line, and devlore publishes a JSON Schema for editors.

## Consequences

- A project file is short, and `devlore config show --resolved --origin` explains every value.
- A list in your file is always the whole list; to extend a preset's list you restate it.
- The config schema is versioned (`version: 1`), with `devlore config migrate` for upgrades.
