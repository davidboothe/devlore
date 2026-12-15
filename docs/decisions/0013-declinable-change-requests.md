# 0013. Change requests can be declined, with a visible reason

- Status: Accepted
- Date: 2026-12-14

## Context

A human's spec feedback becomes numbered change requests. Sometimes the author finds that a request conflicts with another decision.

## Decision

Each change request must be marked `done` or `declined` before the next hand-off. A decline needs a reason, shown to the human at the next hand-off.

## Consequences

- No request is silently dropped, and the human can overrule a decline in one reply.
