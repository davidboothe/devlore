# 0011. AI spec review is required by default; the reviewer is config

- Status: Accepted
- Date: 2026-12-14

## Context

The lifecycle has an AI review of each spec, in a clean context, before a human reviews it. Some people have only one AI subscription.

## Decision

AI spec review is required by default and can be turned off per spec type. A human only receives a spec that passed AI review at its current body hash. Who reviews is config (`spec.reviewer`). The default is a fresh sub-agent of the same agent, with no context; a different agent (e.g. Codex as an Orca agent) is opt-in.

## Consequences

- A spec edited after its review is reviewed again before a human sees it.
- Works with a single subscription; a second model can be added for more diverse review.
