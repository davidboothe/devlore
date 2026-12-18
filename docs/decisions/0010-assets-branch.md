# 0010. Screenshots and media live on an assets branch

- Status: Accepted; branch creation on Gitea refined by [0029](0029-gitea-assets-branch-via-git.md)
- Date: 2026-12-14

## Context

Specs and QA need images and videos. Gitea has an attachments API; GitHub has none for issues.

## Decision

Assets are committed to a dedicated orphan branch (`devlore-assets` by default) through the forge's file contents API, at `issues/<n>/<role>/<name>`, and linked from issues and PRs. This is how tools like gitshot do it.

## Consequences

- The same mechanism on both forges, without a local git checkout.
- Images in private repos need auth to fetch; `devlore asset get` handles that for agents.
- The branch only grows; pruning is a possible later command.
