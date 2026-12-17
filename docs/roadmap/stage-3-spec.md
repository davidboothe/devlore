# Stage 3: spec lifecycle, first vertical slice

## Goal

A spec goes from an idea to an approved issue body entirely through `devlore`: the agent hands devlore structured JSON, devlore renders and validates the body, an AI reviewer checks it cold, the human asks for changes or approves, and approval is pinned to the body hash. This is the first stage that touches every layer (config, core, events, forge, bundled skill), and from here on devlore's own remaining stages are specced with it.

## Decisions

- **The issue body is the only copy of a spec** (ADR 0003). There are no spec files in the repo.
- **Agents submit JSON; devlore renders** (ADR 0012). Section order and AC format come from the spec type in config. The same input always renders the same bytes.
- **devlore owns the header and the original request.** The `<!-- devlore:spec v1 {…} -->` header is the first line, and the original request sits in a collapsed `<details>` block at the bottom, copied from what was recorded at `spec start`. Both are inside the hashed body (spec.md).
- **The spec states** are `draft`, `ai_review`, `awaiting_approval` and `approved`, computed by a reducer over issue events. Labels (`devlore/spec:draft` …) are a projection the reducer never reads (forge.md, ADR 0014).
- **AI spec review is required by default** (ADR 0011). Gaps are sorted as dl-spec's builder check sorts them: **answered**, **author's call**, **human's**.
- **Change requests are numbered `C1`, `C2`… across rounds**, and each is closed as `done` or `declined` with a visible reason (ADR 0013). Hand-off is refused while any is open.
- **Approval** is either `devlore spec approve --by <login>` after the human's words in chat (an event with `"via":"chat"` from the agent identity), or the approval line posted on the forge from a human account. Either one pins the current body hash.
- **Needs decision: the forge approval line.** Recommendation: carry over `dl-spec`'s approval line from content-planner verbatim, with the hash prefix it already uses. Its exact text needs to be copied in before this spec is approved.
- **Removed ACs stay retired** (proposed). An AC may be deleted, but its id is never used again. Validation compares against every id recorded at earlier hand-offs.
- **Skills come from the binary** (ADR 0023): `skill load spec` prints the `devlore-spec` skill with config values filled in. The skill is ported from `dl-spec`'s writing guide; the templates are dropped, because `spec template` replaces them.
- **Role overrides** (ADR 0022): `.devlore/roles/<role>.md` appends to the universal role by default, or replaces it with `mode: replace`. `role show` prints the final text.
- **Presets `webapp` and `webapp-nuxt` are bundled in this stage** (proposed), with the `feature` and `bug` spec types from spec.md.

## Constraints

- Render, read and validate are pure functions in `devlore-core`. Commands only fetch, call them and write.
- `spec read` must parse a body written by `spec write`, and also one a human edited on the forge, as long as its headings are intact.
- Validation errors block `submit`, `handoff` and `approve`. Warnings never block.
- The body hash is stage 1's.

## Visuals

`spec template feature` (abridged):

```
$ devlore spec template feature
{
  "type": "feature",
  "ui": false,
  "sections": {
    "goal": "",
    "decisions": "",
    "constraints": "",
    "visuals": "",
    "diagrams": "",
    "data": "",
    "out_of_scope": ""
  },
  "acs": [
    { "id": 1, "group": "", "level": "unit|route|story|qa",
      "given": "", "when": "", "then": "", "extra": "" }
  ]
}
```

`spec validate` on a draft with problems:

```
$ devlore spec validate 42
error  diagrams      required section is empty
error  AC3           level `e2e` is not one of: unit, route, story, qa
error  AC2           id was used at hand-off 1 for a different criterion; use a new id (next free: AC6)
warn   constraints   code reference `app/export.ts:42`: specs describe behavior, not files
warn   diagrams      mermaid block 2 doesn't mention any AC
2 errors, 2 warnings
$ echo $?
1
```

`spec write`:

```
$ devlore spec write 42 --file spec.json
Validated: 0 errors, 1 warning.
Wrote issue #42 body.
hash 9c41e07b2f6d…
```

The rendered body as it appears on the forge (abridged):

```
## Goal
Editors can export a campaign as a zip …

## Behavior and acceptance criteria
### Export file
**AC1.** (unit)
  • GIVEN the Typical campaign
  • WHEN it is exported
  • THEN the zip holds one file per post, named as in the table below
    | Field | Written as |
    | title | front matter `title` |
…
▸ Original request
```

The hand-off comment the human receives:

```
agent · claude · Spec ready for your review

AI review passed at 9c41e07b (round 2, reviewer: codex).

Change requests from your last review:
  C1  done      Exported file names use the post slug
  C2  declined  "Add PDF export": out of scope for this issue; listed under Out of scope

Approve in chat, or reply with the approval line.
```

## Diagrams

Spec states (AC10 to AC17):

```mermaid
stateDiagram-v2
  [*] --> draft: spec start (AC1, AC2)
  draft --> ai_review: spec submit, validation passes (AC10)
  ai_review --> draft: gaps raised (AC11)
  ai_review --> ai_passed: no gaps, at hash H (AC11)
  ai_passed --> draft: body edited, hash changed (AC12)
  ai_passed --> awaiting_approval: spec handoff (AC12)
  awaiting_approval --> draft: human asks for changes (AC13)
  awaiting_approval --> approved: approval at hash H (AC14, AC16)
  approved --> draft: body edited, approval stale (AC15)
  approved --> [*]
```

`ai_passed` is a substate of `ai_review` in spec.md's diagram. It's drawn separately here because hand-off checks it.

Rendering (AC3 to AC5, AC9):

```mermaid
flowchart LR
  J[Spec JSON] --> T["Look up type in config"]
  T --> O["Order sections as the type lists them (AC4)"]
  O --> A["Format ACs: group, AC id, level, GIVEN WHEN THEN (AC4)"]
  A --> H["Add header block (AC1)"]
  H --> R["Add original request block from recorded event (AC8)"]
  R --> B["Body: same input gives same bytes (AC3)"]
  B --> X["Hash (AC19)"]
  B -.-> RD["spec read: back to JSON (AC5)"]
```

Validation (AC6 to AC8):

```mermaid
flowchart TD
  I[Body or JSON] --> H{"Header present, type known?"}
  H -- no --> E1[error]
  H -- yes --> S{"Required sections present, none unknown?"}
  S -- no --> E2[error]
  S -- yes --> U{"ui true and Visuals empty?"}
  U -- yes --> E3[error]
  U -- no --> MC{"must_contain met: mermaid, table?"}
  MC -- no --> E4[error]
  MC -- yes --> AC{"Every AC has id, valid level, given, when, then?"}
  AC -- no --> E5[error]
  AC -- yes --> ID{"AC ids new or unchanged since every earlier hand-off?"}
  ID -- no --> E6[error]
  ID -- yes --> OR{"Original request hash unchanged?"}
  OR -- no --> E7[error]
  OR -- yes --> W["Warnings: code refs, unlabeled diagrams, image hosts"]
  W --> OK[valid]
```

One full round, author to approval (AC10 to AC14):

```mermaid
sequenceDiagram
  actor Human
  participant A as Spec author agent
  participant D as devlore
  participant F as Forge
  participant R as Spec reviewer agent
  A->>D: spec start --title "Export campaign"
  D->>F: create issue, record original request
  A->>D: spec write 42 --file spec.json
  D->>F: replace body, prints hash H1
  A->>D: spec submit 42
  D->>F: event submitted at H1
  R->>D: spec read 42 --json
  R->>D: spec review submit 42 --file gaps.json
  D->>F: event review gaps at H1
  A->>D: spec write 42 (fixes gaps), H2
  A->>D: spec submit 42
  R->>D: spec review submit 42 (no gaps)
  D->>F: event review passed at H2
  A->>D: spec handoff 42
  D->>F: hand-off comment, labels
  Human->>A: "C1: use the slug for file names"
  A->>D: spec changes add 42 --file cr.json
  A->>D: spec write, submit, review, handoff again at H3
  Human->>A: "approved"
  A->>D: spec approve 42 --by david
  D->>F: approval event via chat at H3
```

Who may approve (AC14, AC16):

```mermaid
flowchart TD
  E["Approval event or line on issue"] --> W{Author}
  W -- "human account, not an identity" --> HH{"Hash equals current body hash?"}
  W -- "agent identity" --> V{"via chat, written by spec approve --by?"}
  W -- "other identity" --> IG["Ignored, reported by doctor"]
  V -- yes --> HH
  V -- no --> IG
  HH -- yes --> AP[approved]
  HH -- no --> ST["stale: state stays draft"]
```

## Behavior and acceptance criteria

### Starting a spec

**AC1.** *(contract)*
- GIVEN a repo on the fake forge
- WHEN `devlore spec start --title "Export campaign"` runs with the request text on stdin
- THEN an issue is created whose body is the header block plus the request in the original-request block, an event records the request's hash, and the spec state is `draft`

**AC2.** *(contract)*
- GIVEN an existing issue #42 written by a human, with no devlore header
- WHEN `devlore spec start 42` runs
- THEN the existing body becomes the original request, the body is rewritten with the header and that block, and the state is `draft`

### Render and read

**AC3.** *(unit)*
- GIVEN the Export campaign JSON, and the same JSON with its keys in a different order
- WHEN each is rendered
- THEN the two bodies are byte-identical

**AC4.** *(unit)*
- GIVEN the Export campaign JSON with sections in reverse order and ACs in two groups
- WHEN it is rendered
- THEN sections appear in the `feature` type's order and ACs are grouped, each as `**ACn.** *(level)*` followed by GIVEN / WHEN / THEN bullets and their `extra` (snapshot)

**AC5.** *(unit)*
- GIVEN every bundled spec type and a filled example of each
- WHEN an example is rendered and then read back
- THEN the result equals the input

**AC6.** *(unit)*
- GIVEN the Edited on forge body
- WHEN it is read and validated
- THEN it reads into JSON, and validation reports exactly the problems listed in that scenario

### Validation

**AC7.** *(unit)*
- GIVEN a spec whose history has AC1 to AC5 at hand-off 1
- WHEN a new version drops AC2 and adds a different criterion as AC2
- THEN validation fails on AC2 and names the next free id
- AND a version that drops AC2 and adds AC6 is valid

**AC8.** *(unit)*
- GIVEN a body whose original-request block was edited
- WHEN it is validated
- THEN validation fails with `original request changed`

**AC9.** *(unit)*
- GIVEN one spec for each row of spec.md's validation table that should fail
- WHEN each is validated
- THEN each produces exactly that row's error or warning, at that level

### Review and hand-off

**AC10.** *(contract)*
- GIVEN a draft spec with one validation error
- WHEN `devlore spec submit 42` runs
- THEN it exits 1, prints the error, and writes no event
- AND after the error is fixed, submit writes a `submitted` event at the current hash and the state is `ai_review`

**AC11.** *(contract)*
- GIVEN a spec in `ai_review`
- WHEN the reviewer submits gaps (one answered, one author's call, one human's)
- THEN a comment lists them under those three headings and the state is `draft`
- AND when the reviewer submits no gaps, the event records `passed` at the current hash

**AC12.** *(contract)*
- GIVEN `spec.ai_review: required`, and an AI review that passed at hash H1, after which the body changed to H2
- WHEN `devlore spec handoff 42` runs
- THEN it refuses with `AI review passed at H1, but the body is now H2: submit again`
- AND at H1 it succeeds, posts the hand-off comment, and sets the `devlore/spec:awaiting-approval` label

**AC13.** *(contract)*
- GIVEN a spec with change requests C1 and C2 from round 1
- WHEN the human asks for one more change in round 2 and `spec changes add` records it
- THEN it is numbered C3
- AND `spec handoff` refuses while any of C1 to C3 has no `done` or `declined` outcome, and lists the open ones

### Approval

**AC14.** *(contract)*
- GIVEN a spec awaiting approval at hash H
- WHEN `devlore spec approve 42 --by david` runs
- THEN an approval event with `"via":"chat"`, `"by":"david"` and hash H is written by the agent identity, the state is `approved`, and the `devlore/spec:approved` label is set

**AC15.** *(unit)*
- GIVEN an approved spec
- WHEN its body is edited, giving a new hash
- THEN the state is `draft` and the approval is reported as stale

**AC16.** *(unit)*
- GIVEN the approval line posted at the current hash, once from a human account and once from the reviewer identity
- WHEN the history is reduced
- THEN the human's approves the spec, and the identity's is ignored and listed in the reducer's ignored events

**AC17.** *(contract)*
- GIVEN parent #12 with children #13 and #14, each awaiting approval
- WHEN `devlore spec approve 12 --by david --children 13,14` runs
- THEN all three are approved, each pinned to its own body hash

### Skills and roles

**AC18.** *(cli)*
- GIVEN a project whose `commands.verify` is `pnpm check`, and a `.devlore/roles/spec-reviewer.md` with no front matter
- WHEN `devlore skill load spec` and `devlore role show spec-reviewer` run
- THEN the skill text has `pnpm check` filled in wherever it names the verify command, and the role prints the universal text followed by the project's file
- AND with `mode: replace` in that file, the role prints only the project's file

**AC19.** *(cli)*
- GIVEN issue #42
- WHEN `devlore spec hash 42` runs
- THEN it prints the same hash as stage 1's function over the current body

## Data scenarios

- **Export campaign**: the `feature` spec from spec.md ("Editors can export a campaign as a zip"), with 5 ACs in 2 groups, `ui: true`, one screenshot link and one mermaid diagram.
- **Login bug**: a `bug` spec with steps to reproduce, expected vs actual, and 1 AC.
- **Edited on forge**: Export campaign after a human edited it on the forge. One AC lost its THEN line, a new section `## Notes` was added, and a diagram block was unlabeled. Expected: two errors (AC fields, unknown section) and one warning.
- **Two review rounds**: an event history with one gap round, a pass, a hand-off, C1 and C2, a second hand-off, and an approval.

## Out of scope and deferred

- `devlore ac coverage`: stage 8.
- Uploading images (`asset put`): stage 8. Links are only checked here.
- Opening Orca tabs at hand-off: stage 8.
- The brainstorm skill.

<details>
<summary>Original request</summary>

Stage 3, Spec lifecycle (first vertical slice): spec types from config, `spec template/render/read/validate/write/hash`, `submit`, `review submit`, `changes add`, `handoff`, `approve`, the spec part of the reducer, `skill load/show`, and the `devlore-spec` skill ported from `dl-spec`. Done when a real issue goes from draft to approved, with approval pinned to its hash.

</details>
