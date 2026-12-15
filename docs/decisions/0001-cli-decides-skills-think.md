# 0001. A Rust CLI holds the deterministic workflow; skills handle conversation

- Status: Accepted, refined by 0028
- Date: 2026-12-14

## Context

In content-planner's `dl-*` suite, the most important workflow logic (which step comes next, given the issue's state) lived as a routing table in a skill's prose, and a model picked the row. Bash scripts did the forge calls. The logic couldn't be unit-tested, and each project carried its own copy of the scripts.

## Decision

devlore is a CLI written in Rust. Anything that must happen the same way every time lives in it: forge calls, state, transition guards, merge policy and the next action (`devlore next`). Skills handle conversation and judgment, and reach the forge and Orca only through `devlore`. Orca is driven through an adapter around the `orca` CLI, with a no-op backend so devlore also works without Orca.

## Consequences

- Workflow behavior is testable code, and skills get much shorter.
- Agents can't bypass gates, because they have no other way to write.
- Every new deterministic need becomes a CLI command, so the CLI's surface grows with the workflow.
