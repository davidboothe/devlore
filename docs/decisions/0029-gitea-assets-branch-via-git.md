# 0029. On Gitea, the assets branch's first commit is pushed with git

- Status: Accepted
- Date: 2026-12-18

## Context

[0010](0010-assets-branch.md) puts assets on an orphan branch written through the forge's file contents API, "the same mechanism on both forges, without a local git checkout". Creating that orphan branch needs a commit with no parent. GitHub's git data API makes one (blobs, a tree, a commit with no parents, a ref). Gitea's API (28.4.0) can't: its contents API and `POST /branches` always start from an existing branch, so a branch made that way shares the default branch's history.

## Decision

On Gitea, `devlore forge setup` makes the orphan commit once with git, in the human's checkout (`git hash-object`, `git mktree`, `git commit-tree`, never touching the working tree), and pushes it, without force, to `origin`. Before pushing it checks that `origin` has exactly one push URL and that it is the configured repository on the configured forge (host, port and sub-path of `forge.url`). The push uses the human's own git credentials. After that first commit, every asset write goes through the contents API as 0010 says, on both forges.

## Consequences

- 0010's "without a local git checkout" holds for every asset write, but not for creating the branch on Gitea: that one step needs the human's checkout and git credentials.
- On GitHub nothing changes: the branch is made through the API.
- A checkout whose `origin` points elsewhere (a mirror, several push URLs) can't make the branch; `forge setup` says to create it by hand.
