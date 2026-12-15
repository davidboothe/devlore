# 0019. Config keys are shared or personal; role-to-agent assignment is personal

- Status: Accepted
- Date: 2026-12-15

## Context

Some settings are the team's agreement (merge rules, spec rules, forge, identities) and must not be weakened by one developer's local file. Others depend on the individual: which agent subscriptions they have, where their tokens are, their local paths and ports.

## Decision

Every key is either shared or personal. Shared keys can be set only in the built-in defaults, presets and the committed project file; setting one in a user, local, environment or flag layer is an error. Personal keys can be set anywhere. Which agent plays a role and how it's launched (`roles.<role>.agent`, `roles.<role>.via`) is personal, with an optional team default in a preset or the project file; a role's `extension` is shared, because it changes what the role does.

The AI spec reviewer is configured as the `spec-reviewer` role, under `roles`, replacing the `spec.reviewer` key named in [0011](0011-ai-spec-review.md). The rest of 0011 stands.

## Consequences

- Team policy can only change through the committed config.
- Developers with different subscriptions can work on the same project; results go through the same protocol either way ([0016](0016-agent-agnostic-roles.md)).
