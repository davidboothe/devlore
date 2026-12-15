# 0014. devlore's labels are namespaced `devlore/`

- Status: Accepted
- Date: 2026-12-14

## Context

devlore creates and rewrites labels freely, in repos that already have labels of their own.

## Decision

All labels devlore owns are prefixed `devlore/`, e.g. `devlore/stage:review`, `devlore/spec:approved`.

## Consequences

- devlore never touches a project's own labels, and its labels sort together.
