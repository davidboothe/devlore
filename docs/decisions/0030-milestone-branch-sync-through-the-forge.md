# 0030. The milestone runner merges the default branch into a milestone branch through the forge, held while an open PR touches the same files

- Status: Accepted
- Date: 2026-12-18

## Context

[0009](0009-milestone-branches.md) says the milestone branch must be kept up to date with the default branch, and that conflicts go back to the issue's developer. The milestone runner (issue #14) does it on every tick, unattended, so it needs a way to merge one branch into another that:

- goes through the forge's REST API, like every other devlore write ([0005](0005-direct-rest-forge-backends.md)), with no local checkout in the runner;
- merges exactly the head the tick read (heads are pinned for every merge devlore makes), and merges nothing if the default branch moved since;
- leaves the milestone branch unchanged on a conflict.

GitHub has `POST /repos/{o}/{r}/merges` (base, head, message), which merges a branch or a commit SHA into a branch: 201 merged, 204 nothing to merge, 409 conflict. Gitea (28.4.0) has no endpoint that merges branches. Its options are pushing with git (the runner would need a checkout and the human's git credentials, as [0029](0029-gitea-assets-branch-via-git.md) does once for the assets branch), or a pull request from the default branch into the milestone branch, merged through `POST /pulls/{n}/merge` with `head_commit_id`, which Gitea refuses if the head moved.

A real conflict between the default branch and the milestone branch is rare: the milestone branch only holds merged issue work. The common case is the one the spec's "Conflict on sync" names: the default branch edits lines an **open** issue PR edits. Merging the default branch then succeeds, and the issue PR is the one that can no longer merge, after the milestone branch already moved.

## Decision

- **`Forge::branch_merge(base, head, expected_head, message)`** returns `Merged { sha }`, `UpToDate` or `Conflict`, and fails with `HeadMoved` when `head` is no longer at `expected_head`.
  - GitHub: `POST /merges` with the expected head's **SHA** as `head`, after checking the branch is still there.
  - Gitea: a **sync PR** from the default branch into the milestone branch (reused while open), merged as a merge commit with `head_commit_id` set to the expected head. A sync PR that can't merge stays open, so the conflict is visible on the forge, and the next tick reuses it. `compare` first: nothing to merge writes nothing.
  - The fake forge keeps a commit graph and reports a conflict when both sides changed a file since the merge base, to different texts.
- **The sync is held while an open PR would hit it.** Before merging, the runner compares the milestone branch with the default branch (`Forge::compare`: the files the default branch changed since the merge base) and reads each open issue PR's files (`Forge::pr_files`). An open PR into the milestone branch that changes one of those files, and whose head doesn't already contain the default branch's head, is a **conflicting PR**. While any exists, the milestone branch is left unchanged, those PRs don't merge, and each one's developer starts in **`update` mode**: merge the default branch into the task branch, resolve, push. Once the PR's head has the default branch's head, the sync goes ahead, and then the PR merges.
- **When the file list can't be trusted, hold.** GitHub's compare lists at most 300 files; at the cap every open PR counts as touching main's files.
- **File level, not line level.** Two changes to one file count as conflicting even when the lines differ. It is conservative: at worst a developer merges a default branch that would have merged cleanly anyway.
- A conflict the forge reports with no open PR to blame (with work already merged into the milestone branch) is left to a human; the runner says so every tick and changes nothing.
- An issue PR the forge reports as unmergeable into its target is the same situation from the other side: its developer starts in `update` mode with the target branch as `upstream`.

## Consequences

- The runner needs no git checkout and no human credentials: the agent identity merges into `milestone/*`, which the `milestone/*` rule and its protection allow (`merger: agent`).
- On Gitea, sync PRs appear in the PR list, opened by the agent identity. devlore finds issue PRs through their `pr_open` events and the milestone PR by its head and base, so they never mistake one for the other.
- A developer in `update` mode merges, never rebases, so the reviewer's fix check still reads the delta from the last reviewed head.
- Squash-merged issue PRs lose the default branch's head from their ancestry; the runner syncs first in each tick, so a PR that merged the default branch in lands after the sync, not before.
