# 0022. Role overrides append to the universal role by default

- Status: Accepted
- Date: 2026-12-15

## Context

Roles are mostly universal, but some parts are project-specific; the `dl-*` designer was all Nuxt UI, Storybook and Playwright. Projects need to adapt roles without losing improvements to the base role.

## Decision

A preset or project adapts a role with a markdown file (`.devlore/roles/<role>.md`). By default it is appended to the universal role; frontmatter `mode: replace` swaps the role out entirely. Extensions apply in layer order: universal role, preset chain, project. `devlore role show <role>` prints the final text, and `devlore doctor` lists replaced roles.

## Consequences

- Projects that append keep getting improvements to the universal roles on upgrade.
- A replaced role has to be maintained by the project when the base role changes.
