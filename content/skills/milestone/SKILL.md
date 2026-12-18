---
name: devlore-milestone
description: "Run a milestone of issues through devlore: start its branch, let the sequencer order the issues, run `devlore milestone run` so each issue builds and merges into the milestone branch unattended, then hand the milestone PR to the human. Use it to start, run, check on or finish a milestone."
---

# Running a milestone with devlore

A milestone builds on its own branch, `milestone/<slug>`, unattended. Each issue of the milestone branches from it and its PR targets it; agents may merge there. When every issue is merged, devlore opens one milestone PR into the default branch, an integration reviewer reviews it, and a human merges it.

You don't drive the issues yourself: `devlore milestone run` is a plain process that does, on a timer. Your job is to help the human start it, check on it, and act on what it says needs the human.

Name the milestone by its slug (`v1-editor` for "v1 editor"), its title or its number.

## 1. Start the milestone (the human's decision)

These are the human's decisions. Show the human the command and let them run it, or run it only after they said so in their own words. devlore refuses both inside a launched agent run.

```
devlore milestone configure <m> --merge agent|human   # optional: who merges the issue PRs
devlore milestone start <m>                           # creates milestone/<slug> from the default branch
```

`configure` can only make merging stricter than the rule for `milestone/*` in `.devlore/config.yaml`: its output says what the setting resolves to. `start` records the branch in the milestone's description; from then on every issue PR in the milestone targets it.

Every issue needs an approved spec before it builds: use the `devlore-spec` skill (`devlore skill load spec`) for the issues that don't have one.

## 2. Run it

```
devlore milestone run <m>
```

It runs until stopped, in any terminal. Every `milestone.tick_minutes` it:

- merges the default branch into the milestone branch when it moved (holding back while an open PR changes the same files, and sending that PR's developer to merge it in first, in `update` mode);
- starts the sequencer when issues joined the milestone with no blocker edges, so they build in a sensible order;
- starts each ready issue's next role in its own worktree (an issue is ready when its spec is approved and every blocker is closed or merged into the milestone branch), at most `milestone.max_parallel_issues` at once;
- merges what devlore's merge policy allows into the milestone branch, and closes each merged issue with an event linking its PR;
- once every issue is closed, opens the milestone PR and starts its integration review.

Ctrl-C stops it after the current tick. Killing it loses nothing: a new `devlore milestone run <m>` picks up from the forge, and starts only what isn't already running. One runner per milestone: a second one is refused.

## 3. Check on it

```
devlore milestone status <m>
```

lists each issue with its stage, its blockers and its live run with the log's path, then what waits on whom, the milestone PR, and when the next tick is. `devlore run log <issue>` prints a run's log.

## 4. Act on what needs the human

`milestone status` says `waiting on you` for:

- **An escalation, a merge approval or major drift** on an issue: give the human the issue's question and link (`devlore next <issue>` prints them). They answer on the forge or in chat; the runner starts the right role again on its next tick.
- **A spec not approved**: the spec skill's hand-off.
- **A role that ran twice without a result**, or the sequencer: show the human the run's log.
- **The milestone PR**, once its integration review passed: the human reviews and merges it on the forge. Neither you nor the runner ever merge it. When its body starts with **Policy change**, point the human at the `.devlore/` diff first: merging it changes devlore's rules on the default branch.
- **An integration review that asked for changes**: its notes propose fix issues. The human decides which to file into the milestone (offer to draft them with the `devlore-spec` skill); the runner builds them like any other issue, and the integration review runs again on the milestone PR's new head.

## Rules

- **Never act as the human.** Don't run `devlore milestone start`, `devlore milestone configure`, `devlore pr approve`, `devlore escalation resolve` or any command with `--by <login>` on your own.
- **Never merge the milestone PR**, and never push to the default branch or the milestone branch.
- **Never start an issue's roles yourself** while the runner runs: it starts them, one run per worktree. To build one issue outside a milestone, use the `devlore-build` skill.
- **Never call `gh`, `tea`, `curl` or the forge API.** Every write goes through `devlore`.
