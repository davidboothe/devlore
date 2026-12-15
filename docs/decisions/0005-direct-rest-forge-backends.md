# 0005. Forge backends call REST directly, not `gh` or `tea`

- Status: Accepted
- Date: 2026-12-14

## Context

devlore could shell out to `gh` and `tea`, or call the forges' REST APIs itself.

## Decision

One `Forge` trait with GitHub and Gitea backends that call the REST APIs directly. Tokens come from environment variables, the OS keychain or a local token file, never from committed config.

## Consequences

- No dependency on other CLIs being installed or logged in; one error model.
- devlore owns the API differences (for example, GitHub's dependency and sub-issue APIs take global ids, Gitea's take issue numbers).
- A shared contract test suite runs against a fake forge, the local Gitea and a scratch GitHub repo.
