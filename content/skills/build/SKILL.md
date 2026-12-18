---
name: devlore-build
description: "Take one issue with an approved spec to a merged PR by looping over `devlore next`: start each run devlore asks for, merge when it says merge, and stop when it needs the human. Use it to build, continue or finish an issue."
---

# Building an issue with devlore

You orchestrate one issue, `<n>`, from its approved spec to a merged PR. You don't decide what happens next: `devlore next` does, from the forge's state. You don't write the code, review it or test it yourself: each of those is a role devlore names, and the role submits its own result through `devlore`. Your job is to do what `next` says, then ask it again.

## The loop

Repeat:

1. Ask devlore for the one next action:

   ```
   devlore next <n> --json
   ```

2. Do what its `"action"` says, as below. Take every value (issue, PR, head, role) from that JSON. Never work one out yourself.
3. Go back to step 1. Never act on an old answer.

### `run-role` with `"via": "launcher"`

Start the run devlore asks for:

```
devlore run start <n>
```

It prepares the issue's worktree and starts the configured agent there with the role and the action. It returns at once. Then poll, about every 30 seconds:

```
devlore run status <n>
```

Wait while it says `live`. Once the run has stopped, ask `next` again. Don't pass `--role` or `--mode`: `run start` starts what `next` says.

devlore allows one run per worktree. `run start` refuses while a run is live there: wait for it, never start a second one, and never work in that worktree yourself.

If `next` asks for the same run again right after it stopped, the run ended without submitting a result. Read `devlore run log <n>`. Start it once more if the log shows a one-off failure (a crash, a timeout); if it fails again, stop and report the log's path.

### `run-role` with `"via": "subagent"`

Run the role yourself, in a fresh sub-agent with no context of yours. Give it exactly two things: the role's text, from

```
devlore role show <role>
```

with `<role>` the action's `"role"`, and the action JSON from `next`. The sub-agent submits its result through the `devlore` command its role names; its reply to you carries nothing. When it finishes, ask `next` again.

If `next` asks for the same sub-agent action again right after the sub-agent finished, it ended without submitting a result. Run it once more in a fresh sub-agent; if `next` asks for it yet again, stop and report what the sub-agent said.

If the action has no `"via"`, config doesn't say how to start the role: stop and report it.

### `merge`

```
devlore pr merge <pr> --head <head>
```

with `<pr>` and `<head>` from the action. devlore checks every gate again and merges at that head only. If it refuses, ask `next` again. If `next` then asks to merge the same PR at the same head again, the refusal still stands: don't retry, stop and report the refusal.

If the forge itself refused the merge (`Refused: the forge won't merge it`) because the branch is protected, the forge needs the human's own approval given on the forge: a chat approval satisfies devlore's gates, not the forge's. Tell the human to approve the PR natively on the forge, with the link devlore printed, and stop. When they say it's done, run the merge again.

### `wait`

devlore is waiting on something outside your control (`"on"`: CI or the forge). Sleep about a minute, then ask `next` again.

### `ask-human`, `blocked`, `done`

Stop the loop and report:

- **`ask-human`**: give the human the action's `"question"` and `"link"`, and stop. They answer on the forge or record their decision themselves. When they tell you it is done, start the loop again.
- **`blocked`**: say why (`"reason"`) and stop.
- **`done`**: say the issue is done and stop.

## Rules

- **Never act as the human.** Don't run `devlore pr approve`, `devlore escalation resolve` or any command with `--by <login>` on your own, and never post an approval line. Merge approval and escalations are the human's.
- **Never push to the target branch** (`main` or a milestone branch), and never merge any other way than `devlore pr merge`.
- **Never bypass `next`.** Don't choose a role, skip a step, run `devlore stage set`, or call `gh`, `tea`, `curl` or the forge API. Every write goes through `devlore`.
- **Never do a role's work in your own context.** A launcher role runs through `devlore run start`; a sub-agent role runs in a fresh sub-agent.
