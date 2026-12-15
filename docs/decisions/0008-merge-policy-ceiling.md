# 0008. Merge rules: the branch rule is the ceiling; all merges go through devlore

- Status: Accepted
- Date: 2026-12-14

## Context

Sometimes a human should merge (a single issue into `main`); sometimes agents should (bulk milestone work). The setting needs to work at the level of config, milestone and issue without any of them silently loosening another.

## Decision

Merging requires gates (spec approved at its current hash, reviewer approval at the head, findings closed, QA and CI passing, no open escalation) and a permitted merger. The merger comes from a rule per target branch in committed config. That rule is the ceiling: a milestone or issue can only make merging stricter, unless the rule explicitly allows it to loosen (`allow_agent_when`). Every approval and merge goes through `devlore`; agents never merge on the forge directly. Optionally, devlore writes matching branch protection or rulesets as a backstop.

## Consequences

- Loosening merge rules requires a change to committed config, which goes through review.
- `devlore pr merge` is the single merge path, and checks the expected head SHA.
