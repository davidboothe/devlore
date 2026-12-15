# 0006. One account per role on Gitea; one bot account on GitHub

- Status: Accepted
- Date: 2026-12-14

## Context

On Gitea, separate `agent` and `reviewer` accounts make it obvious who did what. GitHub's terms allow a person only one extra (machine) account, and a PR's author can't approve or request changes on it. If agents used the human's own token, devlore couldn't tell a human's approval from an agent's.

## Decision

Identities map logical actors (agent, reviewer, …) to accounts. On Gitea, each identity is its own account. On GitHub, one bot account acts for every identity, and each comment's visible header names the actor and agent (for example **reviewer · codex**). Review verdicts live in devlore events; native review states are set where the forge allows.

## Consequences

- "Human or agent" is always decidable from a comment's author, on both forges.
- On GitHub, the bot's reviews are `COMMENT` reviews; GitHub's UI shows less than Gitea's.
- GitHub projects need a bot account set up.
