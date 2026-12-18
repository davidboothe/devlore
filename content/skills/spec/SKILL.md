---
name: devlore-spec
description: "Write a spec as an issue body through devlore, get it reviewed by an AI reviewer and the human, and record approval pinned to the body hash. Use it to start, write, revise, hand off or approve a spec."
---

# Writing a spec with devlore

A spec is the contract an agent builds and a human approves. It lives in one place: the issue body. You never edit that body yourself, and you never call the forge directly. Every step goes through a `devlore spec` command. devlore renders the body, checks it, records each step as an event, and works out the spec's state from those events.

This skill has two parts: the workflow (which commands, in which order) and the writing guide (what a good spec says).

## Part 1: the workflow

### States

A spec moves through four states: `draft`, `ai_review`, `awaiting_approval` and `approved`.

- `spec submit` moves a draft to `ai_review`, if validation passes.
- The reviewer's gaps move it back to `draft`. A pass lets you hand off.
- `spec handoff` moves it to `awaiting_approval`.
- The human's change requests move it back to `draft`. Their approval moves it to `approved`.
- Any edit to an approved body makes the approval stale, and the spec is a draft again.

Labels such as `devlore/spec:draft` are only for people. The state comes from events, so don't set labels by hand.

### 1. Start the spec

For a new idea, pass the request on stdin:

```
echo "Editors want to export a campaign as a zip" | devlore spec start --title "Export campaign"
```

To adopt an issue a human already wrote:

```
devlore spec start 42
```

Either way, devlore records the original request and keeps it in a collapsed block at the bottom of the body. Nobody may change it, and validation fails if it changes.

The spec type defaults to `feature`. For another type, pass `--type`, for example `devlore spec start 42 --type bug`. The types come from config (`devlore spec template <type>` lists them when you name one it doesn't know).

### 2. Get the template

```
devlore spec template feature
```

This prints the JSON skeleton for a spec type: its sections, and one empty AC. The types and their sections come from config, so ask devlore rather than guessing. AC levels for this project are {{spec.ac.levels}}.

### 3. Write the JSON

Fill in the skeleton, following the writing guide in part 2. Keep the file outside the repo, or delete it when you're done: the issue body is the only copy of the spec.

The JSON has `type`, `ui` (true when the change has a visual surface), `sections` by id, and `acs`. Each AC has `id`, `group`, `level`, `given`, `when`, `then`, and an optional `extra`. You never write the header line or the original request. devlore adds both.

### 4. Preview and check

```
devlore spec render --file spec.json      # the body it would write
devlore spec validate --file spec.json    # every check, without writing
devlore spec validate 42                  # the same checks, on the current body
```

Errors block submit, hand-off and approval. Warnings don't block, but the reviewer sees them, so fix them or have a reason not to.

### 5. Write the body

```
devlore spec write 42 --file spec.json
```

devlore validates, renders and replaces the body, then prints the new hash. The same JSON always gives the same body, so the hash changes only when the content does.

To revise a spec someone else wrote, or one a human edited on the forge, start from the current body:

```
devlore spec read 42 --json > spec.json
```

### 6. Submit for AI review

```
devlore spec submit 42
```

If the human asked for changes in an earlier round, close each one as you submit:

```
devlore spec submit 42 --changes outcomes.json
```

```json
[
  { "id": "C1", "outcome": "done", "note": "File names use the post slug" },
  { "id": "C2", "outcome": "declined", "note": "PDF export is out of scope for this issue; listed under Out of scope" }
]
```

A `done` note says in one line what changed. A `declined` note gives a reason the human will read. Decline when a request conflicts with another decision, and say which one. Never drop a request silently.

### 7. The AI review

The `spec-reviewer` role reviews the spec in a clean context, with nothing but the issue. Launch it as config assigns it (by default, a fresh sub-agent with no context). Don't pass it your notes, and don't review your own spec in the same context. It reads the spec with `devlore spec read 42 --json`, which also prints the body hash on stderr, and submits its result against that hash:

```
devlore spec review submit 42 --hash <hash from spec read> --file gaps.json
```

```json
[
  { "category": "answered", "text": "AC3 says 'the file' but the export makes a zip of files. Which file?" },
  { "category": "author", "text": "Nothing says what happens to drafts. Are they exported?" },
  { "category": "human", "text": "Should export be limited to admins?" }
]
```

An empty list `[]` means the review passed at that hash. A result for a body you have changed since is refused, so don't edit the spec while it is in review. Any gap sends the spec back to `draft`.

### 8. Resolve the gaps

Each category is resolved differently:

- **Answered.** The spec already answers it, but a builder could miss it. Fix the wording so it can't be missed.
- **Author's call.** You decide. Record the decision under Decisions, with who decided (you) and why, marked **(proposed)** so the human approves it with the spec.
- **Human's.** Only the human can decide. Ask them in chat and record their answer as a Decision in their name. If you can't ask now, add a **Needs decision** line with your recommendation. The spec can't be approved while one is open.

Then write the body again and submit again. Repeat until the review passes.

### 9. Hand off to the human

```
devlore spec handoff 42
```

Hand-off needs a passing AI review at the current body hash. If you changed the body after the review, submit again first. Hand-off is also refused while any change request has no outcome.

devlore posts the hand-off comment. It names the hash, the change requests and their outcomes, and the exact approval line the human can post. Tell the human the spec is ready and link the issue.

### 10. Turn feedback into change requests

The human may answer in chat, in forge comments, or in notes on the page. Turn each distinct thing they ask for into one change request, in their words where you can:

```
devlore spec changes add 42 --file cr.json
```

```json
[
  { "text": "Exported file names use the post slug" },
  { "text": "Add PDF export" }
]
```

devlore numbers them `C1`, `C2`… and keeps counting across rounds, so round 2's first request may be `C3`. Don't number them yourself. Then revise the spec, and close each request with `spec submit --changes` (step 6).

If the human asks a question rather than for a change, answer it. If the answer changes the spec, it's a change request too.

### 11. Approval

Approval is the human's alone, and it is pinned to the body hash. There are two ways:

- **In chat.** Only after the human has explicitly approved in their own words ("approved", "ship it", "yes, approve #42"), run:

  ```
  devlore spec approve 42 --by <their forge login> --hash <hash from the hand-off comment>
  ```

  For a parent spec whose approval covers its children:

  ```
  devlore spec approve 12 --by <login> --children 13,14 --hash 12=<hash>,13=<hash>,14=<hash>
  ```

  Each child is pinned to its own hash.

  Pass `--hash` with the hash from each hand-off comment (its first 12 digits are enough). The human approves what they saw, and `--hash` makes devlore refuse, and write nothing, if a body changed since then.

- **On the forge.** The human posts this line as a comment, from their own account:

  ```
  devlore: approved at <first 12 hex digits of the body hash>
  ```

  The hand-off comment shows the line with the right hash filled in. The line counts only from an account with write access to the repository, and only while the spec is awaiting approval. On Gitea, devlore usually can't check that access, so the line is ignored and reported there: have the human approve in chat instead. Never ask for the agent identity to be made a repository admin to get around this.

Never fake an approval. Don't run `spec approve` on a hint, a thumbs-up to something else, or your own reading of their mood. If you're unsure, ask: "Do you approve #42 as it stands?" Don't post the approval line yourself: devlore ignores it from an agent account, and reports it.

Any edit to the body after approval changes the hash, and the approval goes stale. The spec must go through review and approval again.

To print the current hash:

```
devlore spec hash 42
```

## Part 2: the writing guide

Write for a builder who has only the issue. They can't ask you what you meant. Every sentence should either tell them what to build, or tell them why.

Use plain English and short sentences. Use the same word for the same thing throughout. Don't pad.

### Goal

What changes for whom, and why it matters, in a few sentences. Say what "done" looks like from the outside. No implementation.

### Decisions

Every choice the spec makes that someone could reasonably have made differently. One bullet each, with the choice in bold first.

- **Say who decided and why.** "Export is a zip of markdown files (david, simpler to diff)." A decision without a reason gets reopened.
- **Cite ADRs** when one exists: "(ADR 0012)". Don't restate the ADR, just apply it.
- **Mark new decisions (proposed).** A proposed decision is yours, and the human approves it along with the spec.
- **Needs decision.** Something only the human can settle. Name the options and give your recommendation. The spec can't be approved while one is open.
- Point to the ACs a decision shapes ("See AC2"), so a reader can follow it to behavior.

### Constraints

Limits the build must respect but that aren't behavior of this feature: platforms, performance budgets, what must not change, which layer something must live in, compatibility. Each one should be checkable. Don't list what is always true, such as "run `{{commands.verify}}` and keep it passing".

### Visuals

Show the proposed states only: what the change will look like, not what it looks like today. Use screenshots, mockups, or for a CLI, the exact commands and their output in a code block. Cover the empty, error and edge states, not just the happy path.

Visuals are required when `ui` is true. When there's no visual surface, say so in one line and why.

Image links should point at the project's assets branch. Links elsewhere may disappear, and validation warns about them.

### Diagrams

Mermaid diagrams of behavior: state machines, flows, sequences between actors. Each one shows how the system behaves, not how the code is laid out.

- Label every diagram with the ACs it covers, in its title line and on its edges: "Spec states (AC10 to AC17)", `draft --> ai_review: submit (AC10)`. Validation warns about a diagram that names no AC.
- One idea per diagram. Two small diagrams beat one crowded one.
- If a diagram and an AC disagree, the spec is wrong. Fix one of them.

### Acceptance criteria

The ACs are the contract. A builder writes one test per AC, and the reviewer checks each one.

- **GIVEN / WHEN / THEN.** GIVEN is the starting situation, WHEN is one action, THEN is what can be observed afterwards. Add AND lines for further results of the same action.
- **One behavior each.** If an AC needs two WHENs, it's two ACs. If THEN is a list of unrelated checks, split it.
- **Observable results.** THEN says what a user, a caller or a test can see: output, state, a file, an error message and exit code. Not which function was called.
- **Concrete.** Name the data scenario, the exact command, the exact message. "An error" isn't testable; "exits 1 with `title is required`" is.
- **A level per AC**, from {{spec.ac.levels}}. Pick the cheapest level that really proves the behavior.
- **`extra`** holds what doesn't fit in one line: a table of inputs and outputs, an example file, an exact message. It renders under the THEN.
- **Groups.** Give related ACs the same `group`, such as "Starting a spec" or "Approval", so the list reads in sections.
- **Never renumber or reuse an id.** Once a spec has been handed off, every AC id in it is fixed. To change a criterion's meaning, retire its id and add a new one. To remove one, delete it and leave its id retired: the next new AC takes the next unused number, not the gap. Validation compares every id with the ids recorded at earlier hand-offs and fails on reuse, naming the next free id.
- Cover the failures as well as the success: bad input, missing permission, the state that refuses.

Each AC becomes a test the builder adds, and the project's checks run it: `{{commands.verify}}`. Read each AC as the builder will, and ask what test, at the level you gave it, would fail before the change and pass after it under `{{commands.verify}}`. If you can't say, the AC is too vague.

### Data scenarios

Named sets of data the ACs reuse: "Typical campaign: 12 posts, 2 drafts, one with no title". Name each scenario once, here, and refer to it by name in GIVEN lines. Make them small and specific enough to build fixtures from. Include the awkward cases: empty, very large, malformed, edited by hand.

### Out of scope and deferred

What a reasonable reader might expect this spec to do, but it doesn't. Say where it goes instead if you know ("stage 8", "#57"). This is also where declined change requests usually land.

### Incidental how

Specs describe behavior, not code. Don't name files, functions or line numbers (`app/export.ts:42`). The builder decides those, and they go stale the moment code moves. Validation can warn about code references.

Some how is not incidental, and belongs in the spec:

- A public interface others depend on: a command and its flags, an API route, a config key, a file format, an event's fields.
- A decision with a reason: "synchronous I/O, because …", "uses library X, because …". Put it under Decisions.
- A constraint the build must respect: "no network access in the core crate".

Everything else is incidental. If you're unsure, ask whether the human would care if the builder did it differently. If not, leave it out.

### Before you submit: the builder check

Read the spec cold, as a builder with only the issue, before the reviewer does. For each AC and each decision, ask what a builder would still have to guess. Sort each gap:

- **Answered.** The spec answers it, but too quietly. Fix the wording.
- **Author's call.** Nothing answers it, and you can decide. Decide, and record it as a **(proposed)** Decision.
- **Human's.** Nothing answers it, and it's a product or policy choice only the human can make. Ask, or record a **Needs decision** with your recommendation.

The reviewer sorts its gaps the same way, so a spec that survives your check usually passes quickly.

### Change requests and approval

A change request is closed as `done` with a one-line note, or `declined` with a reason the human will read. The human can overrule a decline in one reply, so be clear about why.

Approval covers the exact body at one hash. A typo fix after approval is still an edit, so make every change before you hand off, not after.
