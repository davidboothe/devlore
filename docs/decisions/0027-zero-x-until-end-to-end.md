# 0027. Stay on 0.x until the lifecycle has run end to end on a real project

- Status: Accepted
- Date: 2026-12-15

## Context

A 1.0 release promises that config and events won't break. The design hasn't yet met real use.

## Decision

devlore stays on 0.x versions until the whole lifecycle (spec, build, review, merge) and at least one milestone have run end to end on a real project, with content-planner as the first candidate. Breaking changes on 0.x are allowed and called out in the changelog.

## Consequences

- The design can still change cheaply while it's being proven.
- Projects using 0.x should pin a minimum version and read the changelog on upgrade.
