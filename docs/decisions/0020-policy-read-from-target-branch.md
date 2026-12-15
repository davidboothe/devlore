# 0020. Merge policy is read from the target branch on the forge

- Status: Accepted
- Date: 2026-12-15

## Context

The merge rules live in the committed config. A PR branch can edit that file, so a PR could loosen its own merge rule and then merge itself.

## Decision

When checking gates and merge permission, devlore reads the shared config from the PR's target branch on the forge, through the contents API, not from the worktree. Other config (commands, spec types for drafting) comes from the worktree.

## Consequences

- A change to merge policy takes effect only after it's merged, by someone allowed to merge into that branch.
- Merge checks need one extra API call to fetch the target branch's config.
