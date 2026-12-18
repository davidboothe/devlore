---
name: dl-spec
description: "Turn one idea into a spec an agent can build without asking anything: read first, pick the full or light track, interview one question at a time, write the spec into the GitHub issue body, have a fresh spec-reviewer agent read it cold, split big features into a parent and child issues, then hand it to the human, who approves by adding the devlore/spec:approved label or says what to change; their feedback becomes numbered change requests that you apply before handing off again. Temporary dogfooding suite for building devlore. Use on a devlore/idea issue, a solid idea, an existing issue or a bug, or a spec waiting for approval, e.g. \"dl-spec 42\", \"/dl-spec #42\", \"dl-spec https://github.com/davidboothe/devlore/issues/42\", \"spec out ...\", \"continue the spec for #42\"."
---

# dl-spec

You turn one idea into a spec: the contract an agent builds exactly, after a human approves it. The spec is the GitHub issue body, and nowhere else. This step is convergent. You talk with the person yourself and send the cold read to a fresh spec-reviewer. You never write code.

This suite is temporary scaffolding (see `.agents/skills/README.md`). devlore's rule "agents never call `gh`" is knowingly suspended here: you use plain `gh` commands, no scripts. Run them from the current checkout; `gh` picks up the repo `davidboothe/devlore`. No worktree: the spec lives in the issue, not in files.

## Hard gate

- Never write or change code, and never commit. There are no spec files in the repo.
- Never add `devlore/spec:approved`, even when the human says "approved" in chat. Tell them to add the label themselves.
- Never edit a spec body without removing `devlore/spec:approved` in the same command.
- Never touch an issue labeled `devlore/human`.
- Never hand off while a change request is open or the latest spec review says GAPS.
- Never edit a devlore event comment. To correct one, post a new one.
- Never start a build. That is `dl-build-issue`.
- Never ask what the issue, code or docs already answer; never ask more than one question at a time.
- Never drop or change the original request: it stays unchanged at the bottom of the body, in the collapsed `Original request` block.
- Once a spec has been handed off, never renumber an acceptance criterion or reuse its number. Delete a removed one; gaps are fine.

## Labels

Create them once per repo, idempotently (`--force` updates an existing label):

```sh
gh label create devlore/idea                    --force --color c5def5 --description "Brainstorm brief; not specced yet"
gh label create devlore/spec:parent             --force --color 5319e7 --description "Shared design for child specs; never built"
gh label create devlore/spec:approved           --force --color 0e8a16 --description "A human approved the spec. Only humans add this label"
gh label create devlore/human                   --force --color b60205 --description "A human's issue; agents never touch it"
gh label create devlore/stage:spec              --force --color fbca04 --description "dl-spec is writing or revising the spec"
gh label create devlore/stage:awaiting-approval --force --color d93f0b --description "Spec waits for a human to approve or ask for changes"
gh label create devlore/stage:build             --force --color 1d76db --description "dl-build-issue is building"
gh label create devlore/stage:review            --force --color 0052cc --description "PR under AI review, responses, rulings, fix checks"
gh label create devlore/stage:awaiting-merge    --force --color 006b75 --description "PR passed review; waits for the human to merge"
gh label create devlore/stage:needs-human       --force --color e11d21 --description "Stuck; waits for a human answer"
```

An issue has exactly one `devlore/stage:*` label. To move it, add the new one and remove every other stage label in the same `gh issue edit`.

## Comment markers

Every comment you post is a devlore event. Write it to a scratch file under `$TMPDIR` and post it with `gh issue comment <n> --body-file <file>`. The first line is the marker, the second the visible header:

```markdown
<!-- devlore:v1 {"kind":"<kind>","actor":"spec-author","agent":"claude", ...} -->
**spec-author · claude** · <title>
```

Use your own runtime as `agent` (`claude`, `codex`, …). Your kinds: `spec-review` (actor `spec-reviewer`, with `"verdict":"buildable"|"gaps"`), `review-request`, `change-requests` and `decisions` (actor `spec-author`; `decisions` carries `"via":"chat"`, the same shape `dl-build-issue` uses). A comment with no devlore marker is a human's.

## 0. Resolve

1. If `gh label list --search devlore/` lacks any label above, run the label commands. Get `<n>` from the argument (a number, `#<n>`, or an issue URL). With no issue (a solid idea from the person), write their request to `$TMPDIR/dl-spec-new.md` and run `gh issue create --title "<title>" --body-file <file> --label devlore/stage:spec`. That text becomes the original request.
2. `gh issue view <n> --json state,labels,body,title`. Labeled `devlore/human`: stop. Closed: stop.
3. If the body already starts with `<!-- devlore:spec v1`, go to 9 (Where am I). Do not rewrite the spec from scratch.
4. Set `devlore/stage:spec`. If this chat already settled things about the issue, post them first as a `decisions` comment titled "Decided before the spec started", so a later agent reads them.

## 1. Read first

The issue and every comment (`gh issue view <n> --comments`), `AGENTS.md`, the parts of `docs/design/` the change touches, the decision records in `docs/decisions/` it touches, and the code it touches. Design docs and ADRs are authoritative: a spec that contradicts one needs a new ADR, which is the human's call.

## 2. Pick the track

Propose one, with a one-line reason; the person can override.

- **Full:** new behavior, a new command, a data or event format, anything in the forge or config layers. Type `feature`, every section.
- **Light:** a bug or a small change. A bug uses type `bug`. A small change uses type `feature` written short: a section may be one line, and Decisions, Constraints, Data scenarios or Out of scope may say `None.` Fewer questions, never split.

## 3. Interview

One question at a time, only questions whose answer changes what gets built. Order: the hard-to-reverse bets first (data shape, ids, file formats, command names and flags, ownership), then the smallest first cut and what is deferred, then data states, error paths and edge cases. Always give your recommendation, and why. If running something settles a fork, try it instead of asking. Record each answer for the Decisions section, marking who decided.

## 4. Write the spec

Write the body from the template below to `$TMPDIR/dl-spec-<n>/body.md`, then:

```sh
gh issue edit <n> --body-file $TMPDIR/dl-spec-<n>/body.md --remove-label devlore/spec:approved --remove-label devlore/idea
```

Keep the spec to *what* and *why*, plus the decisions the human approves; the builder writes its own plan. Say each rule once: behavior lives in the ACs, and a Decision or Constraint points at an AC (`see AC3`) instead of restating it.

**Decisions and Constraints.**

- **Decisions** hold only product decisions and contracts: the choices the human approves, such as a command's name and flags, a file format, an event field, which crate owns a responsibility when the human cares. Each line marks who decided and why: `(<login>)`, `(agent proposal)` or `(my call)`, and points at the AC it shapes. Implementation choices the builder can make (libraries, internal types, how a test fakes the clock) stay out, even as "my call".
- **Constraints** are a few lines of behavioral limits, binding like ACs: what must not change (an existing command's output, the event schema) and non-functional requirements (no network in unit tests, no token in logs). A testable failure mode is an AC or a Constraint.
- **Incidental how stays out:** file paths, line numbers, function and type names, code snippets. The builder finds them in the repo. When you must point at existing code, name something stable: a crate, a layer, a design doc section, an ADR.
- The test: would the sentence still be true after a behavior-preserving refactor? If not, reword it.

**Revision rounds.** Rewrite the body to show only what is true now. Delete the decisions, diagrams, data scenarios and Out of scope lines tied to a removed requirement. Delete a removed AC; its number is never reused. Write no notes about the spec's own history ("revision 1", "was in the old version"): GitHub's edit history and the change-request comments hold that.

## 5. AI spec review

Every spec gets one, every round. Spawn a **fresh** agent with no context from this chat:

- Claude Code: the Agent tool with `subagent_type` `dl-spec-reviewer`, in the foreground.
- Otherwise: any fresh agent, prompted "Read `<repo path>/.agents/skills/dl-spec/roles/spec-reviewer.md` and follow it. issue: <n>. repo: <repo path>."

Give it only the issue number and the repo path. Post its reply unchanged as a `spec-review` comment:

```markdown
<!-- devlore:v1 {"kind":"spec-review","actor":"spec-reviewer","agent":"claude","verdict":"gaps","questions":["S1","S2"]} -->
**spec-reviewer · claude** · Spec review: gaps

<the reviewer's QUESTIONS and VERDICT, verbatim>
```

Then resolve each question:

- **answered:** fix the wording in the body.
- **author's call:** decide. A product decision or contract goes under Decisions, marked `(my call)`; an implementation choice is left to the builder and not written down.
- **human's:** ask the person, most important first, in one batch, each with your recommendation and why. Post their answers as a `decisions` comment, then write them into Decisions.

Edit the body (step 4's command). If the spec changed materially (an AC, a Decision or a Constraint added, removed or changed in meaning), review again. Wording fixes alone don't need another review. Never hand off on a GAPS verdict you have not resolved.

## 6. Big features

Split into a parent and children when one PR would not be reviewable, or when the ACs span deliverables that could ship independently. Then:

- The parent (this issue) keeps the full template and holds the shared design. Its Decisions list the children in build order; its acceptance criteria section only says the ACs live in the children. It gets `devlore/spec:parent` and is never built. It closes when every child is closed.
- Each child is a new issue: `gh issue create --title "<title>" --body-file <file> --label devlore/stage:spec`, with a full or light body whose header carries `"parent":<p>`, and a Goal that points at `#<p>` for the shared design.
- Link each child as a sub-issue:

```sh
id=$(gh api repos/davidboothe/devlore/issues/<child> --jq .id)
gh api repos/davidboothe/devlore/issues/<p>/sub_issues -X POST -F sub_issue_id=$id
```

- Build order: a child that must wait carries one line per blocker under Constraints: `Blocked by #<x>.`
- Run step 5 on each child.

## 7. Hand off

Check first: the latest spec review on each issue is resolved, and every `C<k>` has an outcome. Then:

1. Set `devlore/stage:awaiting-approval` on the issue (and each child).
2. Post a `review-request` comment. List every current AC id, and the outcome of each change request since the last hand-off:

```markdown
<!-- devlore:v1 {"kind":"review-request","actor":"spec-author","agent":"claude","track":"full","acs":["AC1","AC2","AC4"],"children":[],"resolved":{"C1":"done","C2":"declined"}} -->
**spec-author · claude** · Spec ready for approval

<one-paragraph summary>

**Check:** <the Decisions to confirm, anything the review left to the human>
**Change requests:** C1 done: <note>. C2 declined: <reason>.
**Open questions:** none.

Approve by adding the `devlore/spec:approved` label, or comment with what to change.
```

For a parent, list the children with links in the summary and their ids in `"children"`.

3. Tell the human, in chat, the issue link, the track, the summary and what to check, then: "Approve by adding the `devlore/spec:approved` label (on the parent and each child), or tell me what to change." End your turn.

## 8. Feedback round

Feedback is the chat message, plus every comment with no devlore marker newer than the latest `review-request` (on the issue and, for a parent, on each child). Turn all of it into change requests, numbered on from the last round (`C4` after `C3`), quoting the human where you can:

```markdown
<!-- devlore:v1 {"kind":"change-requests","actor":"spec-author","agent":"claude","ids":["C4","C5"]} -->
**spec-author · claude** · Change requests

- **C4** <what to change> (source: chat | comment <url>)
- **C5** ...
```

Set `devlore/stage:spec`. Apply each one as a revision round (steps 3 and 4 as needed), and give it an outcome: `done: <note>`, or `declined: <reason>` when it conflicts with another decision or a design doc. A decline needs a reason the human will read. Then back to 5. No hand-off while any `C<k>` lacks an outcome.

## 9. Where am I

Read the labels, the body and every comment (`gh issue view <n> --comments`, `gh issue view <n> --json labels,body`), and for a parent each child too. Take the first line that matches:

1. Labeled `devlore/human`, or closed: stop.
2. Labeled `devlore/spec:approved` (a parent: and every child), and no new feedback in the chat: go to 10. (Feedback on an approved spec goes to 8; the edit removes the label.)
3. No `<!-- devlore:spec v1` header: start at 1.
4. Chat feedback now, or a human comment newer than the latest `review-request`: go to 8.
5. A `change-requests` comment whose ids are not all in a later `review-request`'s `resolved`: apply them (8), then 5.
6. No `spec-review` since the body last changed materially, or the latest one is GAPS and unresolved: go to 5.
7. A resolved, passing review and no `review-request` after it: go to 7.
8. Otherwise the spec is waiting on the human. Say so, link the issue, and repeat how to approve.

## 10. Approved

The label is the approval. Leave the stage label as it is: `dl-build-issue` sets `devlore/stage:build` when it starts. Tell the human it is approved and what is next: `dl-build-issue <n>` (for a parent, one per child in build order). Stop.

## Full template (type `feature`)

```markdown
<!-- devlore:spec v1 {"type":"feature","ui":false} -->
## Goal
<one paragraph: who, what problem, what changes for them>

## Decisions
<product decisions and contracts, hard-to-reverse bets first. Each line: the
 choice, who decided and why, and the AC it shapes (see AC3)>

## Constraints
<a few binding behavioral limits: what must not change, non-functional needs>

## Diagrams
<Mermaid in a ```mermaid fence: a flowchart of the flow, a state diagram when
 something has states. Each diagram names the AC<k> it shows, on an edge,
 node or state>

## Behavior and acceptance criteria
### <group: the part of the feature>

- **AC1.** *(cli)*
  - GIVEN <a named Data scenario or state>
  - WHEN <action>
  - THEN <observable outcome in one sentence>

  | Input | Output |
  | --- | --- |
  | <case> | <rule> |

## Data scenarios
<named fixtures shared by tests: empty, typical, edge, error. For a CLI:
 repo states, config files, fake forge histories>

## Out of scope and deferred

<details><summary>Original request</summary>

<the original idea or issue text, unchanged>

</details>
```

A child adds `"parent":<p>` to the header. Set `"ui":true` only for a change with a visual surface; then a `## Visuals` section goes after Constraints. devlore is a CLI, so this is rare. No other sections are allowed.

## Light template (type `bug`)

```markdown
<!-- devlore:spec v1 {"type":"bug","ui":false} -->
## Goal
## Steps to reproduce
## Expected vs actual
## Acceptance criteria
<at least one AC; one of them is the failing test that proves the fix>
## Out of scope

<details><summary>Original request</summary>

<the original issue text, unchanged>

</details>
```

## Acceptance criteria

- **Format.** `**AC<k>.** *(<level>)*`, then `- GIVEN …`, `- WHEN …`, `- THEN …` sub-bullets. GIVEN names a Data scenario or a state. A THEN with several outcomes nests them.
- **Groups.** Under `###` headings named by the part of the feature. Numbers are per issue, so ACs may appear out of order across groups.
- **Levels.** `unit`: a pure function or core logic, no I/O. `cli`: runs the binary against fixtures and a fake forge. `contract`: the forge backend contract suite against a fake. `live`: a real GitHub or Gitea, opt-in. `manual`: a human checks it. The spec gives the level, never the test file.
- **Tables and examples.** A rule list (a mapping, flag table, output format) goes in a table indented under its AC; THEN says it in one sentence and points at it. Output the builder could get subtly wrong gets a worked example in a fence under the AC, tied to a named Data scenario.
- **Ids.** Referenced elsewhere as `#<n>-AC<k>`. Every test carries `[#<n>-AC<k>]` (in Rust, a comment on the line above `#[test]`), so coverage is a search. A `manual` AC has no test. Never renumbered or reused once handed off.

## Red flags

| Rationalization | Reality |
| --- | --- |
| "The answer is probably X; I'll assume it." | If it changes what gets built, ask. If not, decide: a contract goes in Decisions as "my call"; an implementation choice stays out. |
| "I'll ask everything in one go." | One question at a time while interviewing; one batch only for the review's human's questions. |
| "They said approved in chat; I'll add the label." | Only the human adds `devlore/spec:approved`. Tell them to. |
| "Small edit after approval; the label can stay." | Every body edit removes the label, in the same command. |
| "The spec review is overkill for this one." | Every spec gets it. The builder cannot ask you later. |
| "I'll review it myself; I know the spec." | You are the worst reviewer of your own spec. A fresh agent reads it cold. |
| "C3 is minor; I'll hand off and fix it later." | No hand-off while any change request lacks an outcome. |
| "I'll tidy the AC numbers." | Never renumber or reuse. Delete a removed AC and leave the gap. |
| "I'll keep the old decision for context." | A revision shows only what is true now. GitHub's history keeps the rest. |
| "I'll restate the AC in the Decision so it reads on its own." | Say each rule once. The Decision records the choice, who and why, and points at the AC. |
| "I'll name the file so the builder finds it faster." | Paths go stale and force re-approval. Name the crate, layer or design doc. |
| "The design doc is wrong; the spec can just differ." | Design docs and ADRs are authoritative. A change to them is the human's call and a new ADR. |
| "I'll fix the comment I posted." | Events are append-only. Post a new one. |
| "I'll fix this small bug while I'm here." | No code in `dl-spec`. Put it in a spec. |
