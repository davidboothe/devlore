# 0016. Roles are agent-agnostic; config assigns agents to roles

- Status: Accepted, refined by 0028
- Date: 2026-12-14

## Context

devlore should work with any agent Orca runs, starting with Claude and Codex, and allow giving different jobs to different agents, such as Codex reviewing code Claude wrote. In the `dl-*` suite, a role's result came back through the sub-agent's reply, which only works when the orchestrator spawned it in its own runtime.

## Decision

Roles are plain markdown any agent can follow. Config assigns an agent and a launch method to each role (a sub-agent of the orchestrator, or its own Orca agent). A role submits its result through `devlore` (for example `devlore review submit`), never through its reply, and the orchestrator reads state with `devlore next`.

## Consequences

- Any agent can play any role, and mixing agents needs no protocol changes.
- devlore generates the per-runtime wrappers (for example `.claude/agents/*.md`).
