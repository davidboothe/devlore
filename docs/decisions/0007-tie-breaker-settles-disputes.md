# 0007. A tie-breaker agent settles review disputes

- Status: Accepted
- Date: 2026-12-14

## Context

When the developer disputes a blocking review finding, someone has to decide. Options were a third agent, a back-and-forth until reviewer and developer agree, or a human.

## Decision

A tie-breaker role reads the spec, the finding, the developer's argument and the code, and rules `FIX` or `DROP` on each disputed finding. A ruling is final: `FIX` isn't disputed again and `DROP` isn't raised again.

## Consequences

- Disputes can't loop.
- The tie-breaker weighs, in order: the spec and the human's decisions, the project's hard rules, correctness. Preference is dropped.
