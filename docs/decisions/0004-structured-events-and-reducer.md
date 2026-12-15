# 0004. State is structured events in comments, folded by a pure reducer

- Status: Accepted
- Date: 2026-12-14

## Context

The `dl-*` suite derived state by matching text in comments (marker prefixes, finding ids in markdown, a `## Fix check` heading counted to detect failed fix checks). Rewording a role's output could silently break state.

## Decision

Every comment devlore writes starts with one versioned, machine-readable block (`<!-- devlore:v1 {...} -->`), followed by readable markdown. State is a pure function over the event history. Events are accepted only from allowed authors, edited events are ignored, and labels are a projection for humans that the reducer never reads.

## Consequences

- The prose can change freely; only the event schema is a contract.
- The reducer can be tested exhaustively without a network.
- The event schema is versioned, and devlore must keep reading every version it has written.
