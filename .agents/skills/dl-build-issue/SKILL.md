---
name: dl-build-issue
description: "Build one GitHub issue whose spec a human approved, up to a pull request that is ready for the human to merge, by orchestrating sub-agents (developer, reviewer, tie-breaker). Refuses an issue without the devlore/spec:approved label, a spec parent, or a human's issue. Resumable at any point: it works out where the issue stands from the PR's comments. Never merges. Use when asked to build an approved issue, given its number or URL, e.g. \"dl-build-issue 42\", \"/dl-build-issue #42\", \"dl-build-issue https://github.com/davidboothe/devlore/issues/42\", \"build issue 42\", \"continue the build of #42\"."
---

# dl-build-issue

You are the orchestrator for one issue whose spec a human approved. You route work; sub-agents do it. Keep your own context small: do not read code, diffs or long threads yourself. The PR's comments are the record of where the issue stands. Sub-agents return short results; long content (reviews, responses, rulings) goes on the PR.

This is a temporary, slim suite that stands in for devlore until devlore exists. The forge is GitHub, through plain `gh` commands. devlore's rule that agents never call `gh` is knowingly suspended for this suite. There are no scripts: every step below is a `gh`, `git` or `orca` command.

## One account, comments as events

One GitHub account does everything: the human, you and every sub-agent. GitHub forbids approving or requesting changes on your own PR, so:

- Never run `gh pr review --approve` or `--request-changes`. Never use inline review threads.
- Every review, fix check, response, ruling, escalation, decision and piece of feedback is a PR comment: write the body to a temp file and run `gh pr comment <pr> --body-file <file>`. Findings cite `path:line` in the body.
- Each such comment is an event. Its first line is a marker, its second a visible header:

```markdown
<!-- devlore:v1 {"kind":"<kind>","actor":"<role>","agent":"claude", ...} -->
**<actor> · <agent>** · <title>
```

- Never edit an event comment. To correct one, post a new one.
- A comment on the PR without a marker was written by the human.

| kind | Posted by | Extra fields |
| --- | --- | --- |
| `review` | reviewer | `"round":1,"verdict":"approve"\|"changes","head":"<full sha>","findings":["R1.1","N1.1",...]` |
| `response` | developer | `"head":"<full sha after its push>","disputed":["R1.2",...]` (empty list if none) |
| `ruling` | tie-breaker | `"fix":["R1.2",...],"drop":["R1.3",...]` |
| `fix-check` | reviewer | `"verdict":"approve"\|"changes","head":"<full sha>","failed":<consecutive failed fix checks, this one included>` |
| `escalation` | orchestrator | `"findings":[...]` (open ids, may be empty) |
| `decisions` | orchestrator | `"via":"chat"` |
| `feedback` | orchestrator | `"findings":["F1","F2",...]` |

Finding ids: blocking `R<round>.<k>`, nits `N<round>.<k>`, the human's feedback `F<k>`. A finding is `open`, then `fixed`, `declined` (nits only) or `disputed`. A disputed finding is ruled `must_fix` (FIX) or `dropped` (DROP). A fixed finding is `verified` when a fix check confirms it at the head.

## Hard gate

- Never build, or let a sub-agent build, an issue without the `devlore/spec:approved` label. Only the human adds that label. Never add it yourself.
- Never build a `devlore/spec:parent` issue, and never touch a `devlore/human` issue.
- Never edit the issue body. Changing the spec is `dl-spec`'s job.
- Never merge. No agent ever runs `gh pr merge`. The human merges.
- Never answer a question for the human, and never invent a decision they did not give.

## Red flags

| Rationalization | Reality |
| --- | --- |
| "The spec is clearly fine; the human just forgot the label." | No label, no build. Send them to `dl-spec <n>`. |
| "This gap in the spec is small; the developer can decide." | Minor *how* calls are fine. Anything that changes *what* gets built goes back to `dl-spec` and the human. |
| "Review and fix check passed, so I'll merge to save the human a click." | The human merges. Always. |
| "I'll read the diff myself to save a sub-agent." | Your context is for routing. Sub-agents read code. |
| "The third fix check will surely pass." | A second failed fix check in a row escalates. Do not loop. |
| "The developer pushed a one-line change after approval; no need to check it." | Any new commit moves the head and needs a fix check. |
| "I'll approve the PR on GitHub so it looks green." | One account cannot approve its own PR. The verdict lives in the event comment. |

## Spawning sub-agents

Each role is a file next to this one: `roles/developer.md`, `roles/reviewer.md`, `roles/tie-breaker.md`.

- Claude Code: the Agent tool with `subagent_type` set to `dl-developer`, `dl-reviewer` or `dl-tie-breaker`, in the foreground.
- Any other agent: spawn any fresh agent with the prompt "Read `<worktree>/.agents/skills/dl-build-issue/roles/<role>.md` and follow it."

Start a fresh sub-agent for every step, one at a time (they share the worktree). Give each this inputs block, filled in, plus the step's extra lines (`source:`, `disputed:`):

```
issue: <n>
issue-url: <url>
worktree: <absolute path>
branch: task/<n>-<slug>
pr: <number, or none>
mode: <mode>
```

If a sub-agent returns `BLOCKED`, or fails without a usable result, escalate (below) with its reason.

## Setting the stage

Exactly one stage label at a time: `devlore/stage:build`, `devlore/stage:review`, `devlore/stage:awaiting-merge` or `devlore/stage:needs-human`. Read the current one from `gh issue view <n> --json labels`, then:

```sh
gh issue edit <n> --add-label devlore/stage:<new> --remove-label devlore/stage:<old>
```

Leave out `--remove-label` when there is no stage label yet. If a label is missing on the repo, run the label commands in `dl-spec`'s "Labels" section (same names, colours and descriptions).

## Asking the human and escalating

For a sub-agent `BLOCKED`, a second failed fix check in a row, or anything only the human can decide:

1. Post an `escalation` comment (on the PR, or on the issue with `gh issue comment` if there is no PR yet): what is stuck, the open finding ids or the sub-agent's reason with one line each, the options, and your recommendation with why.
2. Set the stage to `needs-human`.
3. Ask in the chat: what you need, the options, your recommendation, and the link. End your turn.
4. When the human answers in the chat, post a `decisions` comment that quotes their answer verbatim. Decisions bind every later step: the reviewer does not raise a finding they close, and the tie-breaker rules by them. A decision never changes the spec; if the answer changes what gets built, send it to `dl-spec <n>` instead.
5. If the decisions ask for code changes, spawn `dl-developer` with `mode: respond` and `source: decisions comment <url>`, then a fix check. A decision resets the count of failed fix checks.

## 0. Resolve

1. Get `<n>` from the argument: a number, `#<n>`, or a URL ending in `/issues/<n>`.
2. `gh issue view <n> --json number,url,title,state,labels,body --jq '{number,url,title,state,labels:[.labels[].name],spec:(.body|startswith("<!-- devlore:spec v1"))}'`
   - Labeled `devlore/human`: stop; it is a human's.
   - Labeled `devlore/spec:parent`: stop. Parents are never built; their children are. Offer the next unblocked child: list the children with `gh api repos/{owner}/{repo}/issues/<n>/sub_issues --jq '.[] | select(.state=="open") | .number'`; pick one labeled `devlore/spec:approved`, with no open PR, whose `Blocked by #<x>.` lines (under Constraints in its body, written by `dl-spec`) all name closed issues (`gh issue view <x> --json state`). No such lines means no blockers.
   - `spec` is false: stop; the issue has no spec. Tell the human to run `dl-spec <n>`.
   - Not labeled `devlore/spec:approved`: stop; tell the human the spec is not approved and to run `dl-spec <n>`.
   - Closed: if its PR is merged, go to 7 (cleanup, only when asked). Otherwise report that and stop.
3. Find the worktree, on branch `task/<n>-*`.
   - If `git branch --show-current` is such a branch, you are in it. Continue at 4.
   - Else, if `orca worktree list --json` shows one, tell the human to open that worktree's chat and say "Use the dl-build-issue skill: <n>" there, and stop.
   - Else pick a slug of two to five words from the title, `git fetch origin`, then create it with its own chat agent:

```sh
orca worktree create --repo name:Devlore --name <n>-<slug> --branch task/<n>-<slug> \
  --base-branch origin/main --comment "#<n> | <issue-url>" \
  --agent claude --surface chat --prompt "Use the dl-build-issue skill: <n>" --json
```

   Tell the human to continue in that worktree's chat, and stop. Without Orca: `git worktree add --no-track -b task/<n>-<slug> ../devlore-<n> origin/main`, and build from the current chat.
4. Work out where you are (next section) and continue at that step.

## Where am I

Look up the PR and its events, without reading the comment bodies:

```sh
gh pr view task/<n>-<slug> --json number,url,state,headRefOid,mergeStateStatus \
  --jq '{number,url,state,head:.headRefOid,merge:.mergeStateStatus}'
gh pr view task/<n>-<slug> --json comments --jq '.comments[] | (.url + "  " + (.body|split("\n")[0]))'
```

The second command prints one line per comment: its URL and its marker (or the human's first line). Read only the markers. "Latest" means the latest event comment. Use the first row that matches:

| What you see | Go to |
| --- | --- |
| No PR | 1, unless the issue's comments (same `--jq` on `gh issue view <n> --json comments`) hold an `escalation` with no `decisions` after it: ask again |
| PR merged | 7 |
| An `escalation` with no `decisions` after it | Ask the human again (step 3 of "Asking the human") |
| Latest is `decisions` | Step 5 of "Asking the human", or a fix check if it asks for no code change |
| Human comments (no marker) after the latest event | 6, feedback |
| Latest is `feedback` | 4, `source: feedback comment <url>` |
| No `review` | 2, full review |
| Latest is `review` or `fix-check` with `"verdict":"changes"` | 4 (a fix check with `"failed":2` or more: escalate) |
| Latest is `response` with a non-empty `disputed` list | 5, `disputed: <those ids>` |
| Latest is `ruling` with a non-empty `fix` list | 4, `source: ruling comment <url>` |
| Latest is `response`, or a `ruling` with only `drop` | 3, fix check |
| Latest `review` or `fix-check` approves, but its `head` is not the PR head | 3, fix check |
| Latest approves at the PR head | 6 |

## 1. Build

Set the stage to `build`. Spawn `dl-developer` with `mode: build`. It implements the spec in the issue body, writes tests carrying the AC ids, runs verify, pushes and opens the PR. It returns `RESULT`, `PR`, `HEAD` and a one-line `SUMMARY`; keep the summary for the human. Then go to 2.

## 2. Full review

Set the stage to `review`. Spawn `dl-reviewer` with `mode: full`. It reviews the whole change once against the spec, posts one `review` event and returns `VERDICT`, `BLOCKING` ids (`R1.<k>`) and `NITS` ids (`N1.<k>`).

- `APPROVE` with no nits: go to 6.
- `APPROVE` with nits, or `CHANGES`: go to 4.

Review is one round. The reviewer does one full review; the developer answers it once (fixes, disputes, declines); the tie-breaker settles disputes. From then on every reviewer step is a fix check. A fix check raises nothing new and no nits; it only confirms the promised fixes are done at the new head and that verify passes.

## 3. Fix check

Set the stage to `review`. Spawn `dl-reviewer` with `mode: fix-check`. It returns `VERDICT` and the ids not done.

- `APPROVE`: go to 6.
- `CHANGES`: go to 4. The developer fixes what is not done (fix-check items are never disputed), and another fix check follows. A second failed fix check in a row escalates instead of looping.

## 4. Respond

If the latest fix check shows `"failed":2` or more, the fixes are not converging: escalate with the ids it named, and do not spawn the developer until the human answers.

Spawn `dl-developer` with `mode: respond` and `source: <review | fix check | ruling | feedback | decisions> comment <url>`. It answers every finding in one `response` event and returns each finding's outcome, `PUSHED` and the new `HEAD`.

- Any blocking finding `DISPUTED`: go to 5.
- Otherwise, if the source asked for changes or the developer pushed: go to 3.
- Otherwise (an approval whose nits were all declined, nothing pushed): go to 6.

## 5. Tie-break

Spawn `dl-tie-breaker` with `disputed: <ids>` (on resume: `disputed: check`). It posts one `ruling` event and returns `FIX` or `DROP` per id. The ruling is final.

- Any `FIX`: spawn `dl-developer` with `mode: respond` and `source: ruling comment <url>`. Rulings are fixed, not disputed again.
- Then go to 3. Even with everything dropped, the reviewer must approve the head.

## 6. Ready for the human

1. Check the PR is up to date: if `mergeStateStatus` is `BEHIND` or `DIRTY`, spawn `dl-developer` with `mode: update` (it merges `origin/main`, never rebases), then go to 3.
2. Set the stage to `awaiting-merge`.
3. In the chat: the PR link, the developer's one-line summary, the verify result, and "PR #<pr> is ready for you to review and merge." End your turn.

When the human gives feedback, in the chat or as PR comments: post a `feedback` event that quotes each point verbatim as `F1`, `F2`... (for PR comments, link them too). Set the stage to `review`. Spawn `dl-developer` with `mode: respond` and `source: feedback comment <url>`, then go to 3. Feedback resets the count of failed fix checks. If a point changes what the spec says to build, it is a spec change: say so and send it to `dl-spec <n>` instead.

Any new commit moves the head, so it needs a fix check before the PR is ready again. That is deliberate.

## 7. Clean up

Only when the human asks, or on a re-run that finds the PR merged:

1. Remove the stage label: `gh issue edit <n> --remove-label devlore/stage:<current>`.
2. Remove the worktree and its local branch: `orca worktree rm --worktree branch:task/<n>-<slug> --delete-branch --force --json` (without Orca: `git worktree remove --force <path> && git branch -D task/<n>-<slug>`). If you are running inside it, give the human that command to run from another checkout.
3. Tell the human in one short message: merged (PR link), cleaned up.

If any step fails in a way you cannot route, say exactly what failed, with the command's output, and stop.
