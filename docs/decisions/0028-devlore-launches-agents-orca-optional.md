# 0028. devlore launches agents itself; Orca is an optional backend

- Status: Accepted
- Date: 2026-12-15

## Context

The design had Orca behind an adapter with a no-op backend ([0001](0001-cli-decides-skills-think.md)), but the no-op only removed the UI. The milestone runner started issues "in Orca worktrees", and a role ran either as a sub-agent or as "its own Orca agent" ([0016](0016-agent-agnostic-roles.md)). So without Orca, nothing could start an agent: you could not build a milestone without it.

The adapter also mixed two jobs: starting agents in worktrees, and showing a human what is going on (board cards, tabs, unread marks). Only the first is needed to get work done.

## Decision

devlore owns the milestone loop and starts agents itself. Two interfaces replace the Orca adapter:

- **Launcher: where an agent runs.** It prepares a worktree for an issue, starts an agent in it with a role and prompt, reports whether that run is still alive, and stops it. v1 has two launchers:
  - `local`: `git worktree add`, then the agent's headless command (for example `claude -p`, `codex exec`) as a background process with its output logged.
  - `orca`: the same steps through the `orca` CLI, so the agent runs in a visible Orca terminal.
- **Presence: how a human sees it.** Board cards, tabs and unread marks. v1 has `orca` and `none`.

Both are personal config and default to `auto`: Orca when its CLI is on `PATH` and the app answers, otherwise `local` and `none`.

**A run can be thrown away; to wake an agent, devlore starts it again.** Every role resumes from forge state through `devlore next` ([0002](0002-forge-is-the-only-state-store.md), [0016](0016-agent-agnostic-roles.md)), so when a human answers or a review lands, the runner starts a fresh run of the role on the same branch. Waking a live agent in place is an optimisation a launcher may offer (Orca can send a message to its terminal). It is never needed for correctness.

This refines 0001, which says devlore drives Orca with a no-op fallback, and 0016, which says a role's launch method is "a sub-agent or its own Orca agent". Everything else in both records still stands.

## Consequences

- devlore works fully without Orca. Orca adds visibility and interactive terminals; it adds no workflow behaviour.
- A role's `via` becomes `subagent` or `launcher`, and the launcher is chosen separately. Mixing agents still needs no protocol change.
- The `local` launcher needs each agent's headless command in `agents.*`, and a worktree root in `paths`.
- **One run per worktree.** The launcher writes a run record (launcher, role, pid or Orca terminal id, start time) into the worktree's git directory, so the record lives and dies with the worktree and there is no separate registry to lose. To tell a live run from a stopped one:
  - `local`: the agent runs under a small `devlore` supervisor process that holds an OS file lock on the run record for the whole run. The OS releases the lock when the process exits or the machine restarts, so a free lock means the run has stopped, and no pid is ever guessed at.
  - `orca`: devlore asks Orca whether the recorded terminal still exists and its agent is still running.

  When an issue's worktree already exists, the runner reuses it if no run is live there, which is how a stopped role restarts on its branch, and waits if one is live. If liveness can't be determined (for example Orca doesn't answer), devlore treats the run as live and reports it, so two agents never share a checkout. `devlore run stop <issue>` ends a run and clears its record.
- Headless local runs are only visible through their logs. `devlore milestone status` has to show which runs are live and where their logs are.
- The launcher interface stays small enough that other backends can be added later without touching the protocol.
