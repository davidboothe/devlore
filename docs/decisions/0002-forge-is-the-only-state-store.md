# 0002. All workflow state lives on the forge

- Status: Accepted
- Date: 2026-12-14

## Context

devlore must work for more than one developer and machine. State kept on one developer's machine would diverge as soon as a second person or agent joined.

## Decision

GitHub or Gitea is the only store of workflow state. devlore keeps no local state that matters: a fresh clone with a token knows everything.

## Consequences

- Any developer, agent or machine sees the same state.
- Every state read is an API call, so GitHub's rate limits and caching matter (ETags, see [forge.md](../design/forge.md)).
- State must be encoded in things the forge stores: issue bodies, comments, reviews, labels, milestones.
