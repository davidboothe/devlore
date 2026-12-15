# 0009. Milestones build on their own branch

- Status: Accepted
- Date: 2026-12-14

## Context

Agents working through a milestone should be able to merge without waiting on a human for every issue, while `main` stays human-gated.

## Decision

A milestone can have its own branch (`milestone/<slug>`). Its issues branch from it and their PRs target it, where agents may merge. An issue is done, and devlore closes it, when its PR merges into the milestone branch. When every issue is merged, devlore opens one milestone PR into `main`. That PR always gets an AI integration review, then follows the `main` rule (a human merges).

## Consequences

- A human reviews the milestone once, as a whole, instead of per issue.
- devlore closes issues itself, because `Closes #n` only fires on merges into the default branch.
- The milestone branch must be kept up to date with `main`; conflicts go back to the issue's developer role.
