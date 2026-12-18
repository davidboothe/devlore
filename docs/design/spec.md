# Specs

Status: **v1 design, in progress**. Read [README.md](README.md) and [forge.md](forge.md) first.

A spec is the contract an agent builds and a human approves. It lives in exactly one place: the **issue body**. This doc covers how config defines what a spec must contain, how devlore checks it, and how review and approval work.

## What carries over from `dl-spec`

`dl-spec` is a good spec process, and the content rules stay: Goal, Decisions (who decided, and why), Constraints, Visuals of the proposed states only, Mermaid behavior diagrams labeled with the ACs they cover, acceptance criteria written as GIVEN / WHEN / THEN with a test level, named Data scenarios, the original request kept unchanged at the bottom, ACs never renumbered, approval pinned to the body hash, numbered change requests, parent and child specs.

## What changes

| In `dl-spec` | In devlore |
| --- | --- |
| The templates are pasted into `SKILL.md`, and the agent writes the whole body as markdown | Spec **types** are defined in config. The agent hands devlore the spec as **structured data** (sections and ACs as JSON), and devlore renders the body in the configured order and format |
| "Never renumber an AC", "keep the original request unchanged" and "every section present" are rules the model must remember | `devlore spec validate` checks them in code, against the spec's own history |
| AC levels are fixed (`unit / route / story / QA`) | AC levels come from config, so a game can use `unit / integration / playtest / perf` |
| The builder check happens inside `dl-spec`, in the author's own runtime | **Spec review (AI)** is its own role and lifecycle step, run in a clean context, by a different agent if you like (e.g. Codex reviews Claude's spec) |
| Change requests are numbered by hand, and nothing checks they were all addressed | Change requests are tracked like review findings; hand-off is refused while one is unaddressed |
| Test coverage of ACs is checked by a reviewer grepping | `devlore ac coverage <n>` lists each AC and the tests carrying its id |

## Spec lifecycle

```mermaid
stateDiagram-v2
  [*] --> draft: devlore spec start
  draft --> ai_review: devlore spec submit (validation passes)
  ai_review --> draft: reviewer raises gaps
  ai_review --> awaiting_approval: reviewer passes, at this hash
  awaiting_approval --> draft: human asks for changes (change requests)
  awaiting_approval --> approved: human approves at this hash
  approved --> draft: body edited (approval goes stale)
  approved --> [*]: build starts
```

- **`devlore spec submit`** runs validation and refuses on any error.
- **Spec review (AI)** reads the spec cold, from the issue alone, the way a builder would. It submits gaps through `devlore spec review submit`, sorted the way `dl-spec`'s builder check sorts them: **answered** (fix the wording), **author's call** (the spec author decides and records it), **human's** (must be asked). The author resolves each one, and the review repeats if the spec changed materially.
- **Hand-off to the human** requires a passing AI review **at the current body hash**, so a spec edited after its review gets reviewed again. That rule is a config option (see below).
- **Approval** works as in `dl-spec`: the human approves in chat (recorded by `devlore spec approve --by <login>`) or by posting the approval line on the forge from their own account. A parent's approval can cover its children in one batch (each child's header names the parent, and each is pinned to its own hash).
- **The approval line** is `devlore: approved at <hash>`, where `<hash>` is the first 12 lowercase hex digits of the body hash. It must stand on its own line of the comment (surrounding whitespace is ignored; the text is case-sensitive). It counts only when it is a prefix of the **current** body hash (otherwise the approval is stale), only while the spec is awaiting approval, and only from an account that is not a devlore identity and has **write access (or admin) to the repo**, as looked up on the forge (forge.md, trust rules). An account with read access or none, or whose lookup fails, is ignored and reported. The hand-off comment shows the exact line to post.

## Spec header

The first line of the body is a devlore block. It's part of the hashed body, so the human approves it along with the rest:

```html
<!-- devlore:spec v1 {"type":"feature","ui":true,"parent":12,"merge":"human"} -->
```

| Field | Meaning |
| --- | --- |
| `type` | Which spec type from config (decides required sections and checks) |
| `ui` | The change has a visual surface, so Visuals are required |
| `parent` | Child of a parent spec (optional) |
| `merge` | Optional per-issue merge setting; can only make merging stricter (see [forge.md](forge.md#merge-policy)) |

## Spec types in config

Each type defines its sections, which ones are required, and the checks that apply. Presets ship sensible types, and projects override or add their own.

```yaml
# preset: webapp (excerpt)
spec:
  ai_review: required             # required | optional | off; per-type override allowed
  ac:
    levels: [unit, route, story, qa]
    test_id_pattern: "\\[#{issue}-AC{n}\\]"   # how tests carry AC ids, for `devlore ac coverage`
  lint:
    code_references: warn         # flag file paths and line numbers in a spec
  types:
    feature:
      sections:
        - { id: goal,        heading: Goal,        required: true }
        - { id: decisions,   heading: Decisions,   required: true }
        - { id: constraints, heading: Constraints, required: true }
        - { id: visuals,     heading: Visuals,     required: when_ui }
        - { id: diagrams,    heading: Diagrams,    required: true, must_contain: mermaid }
        - { id: acs,         heading: Behavior and acceptance criteria, required: true, kind: acceptance_criteria }
        - { id: data,        heading: Data scenarios, required: true }
        - { id: out_of_scope, heading: Out of scope and deferred, required: true }
    bug:
      sections:
        - { id: goal,    heading: Goal, required: true }
        - { id: repro,   heading: Steps to reproduce, required: true }
        - { id: expected, heading: Expected vs actual, required: true }
        - { id: acs,     heading: Acceptance criteria, required: true, kind: acceptance_criteria, min: 1 }
        - { id: visuals, heading: Visuals, required: when_ui }
        - { id: out_of_scope, heading: Out of scope, required: false }
```

A game preset might define a type for game mechanics:

```yaml
# preset: game (excerpt)
spec:
  ac:
    levels: [unit, integration, playtest, perf]
  types:
    mechanic:
      sections:
        - { id: goal,       heading: Player goal, required: true }
        - { id: feel,       heading: Intended feel, required: true }      # references, juice, timing
        - { id: rules,      heading: Rules, required: true }
        - { id: tuning,     heading: Tuning values, required: true, must_contain: table }
        - { id: states,     heading: States, required: true, must_contain: mermaid }
        - { id: visuals,    heading: Visuals, required: when_ui }
        - { id: acs,        heading: Acceptance criteria, required: true, kind: acceptance_criteria }
        - { id: out_of_scope, heading: Out of scope, required: true }
```

The writing guide (how to word a Decision, what counts as incidental how, how to lay out ACs) stays in the spec skill, because it's universal. Config only defines structure and checks. There are no separate markdown templates: `devlore spec template <type>` prints the JSON skeleton generated from config, so the template and the checks can never disagree.

## Writing a spec: structured input, rendered body

The agent never writes the issue body directly. It gives devlore the spec as JSON, and devlore renders it:

```json
{
  "type": "feature",
  "ui": true,
  "sections": {
    "goal": "Editors can export a campaign as a zip …",
    "decisions": "- Export is a zip of markdown files (david, simpler to diff). See AC2.\n- …",
    "out_of_scope": "- PDF export"
  },
  "acs": [
    { "id": 1, "group": "Export file", "level": "unit",
      "given": "the Typical campaign", "when": "it is exported",
      "then": "the zip holds one file per post, named as in the table below",
      "extra": "| Field | Written as |\n| --- | --- |\n| title | front matter `title` |" }
  ]
}
```

- **Order and format come from config.** Sections are written in the order the type lists them, whatever order the JSON uses. ACs are rendered in the house format (`**AC1.** *(unit)*`, then GIVEN / WHEN / THEN sub-bullets, tables and examples under them, grouped by `group`).
- **devlore adds the parts the agent must not touch:** the header block, and the original request in its collapsed block at the bottom, copied from what it recorded at `spec start`.
- **The same input always gives the same body**, so the hash only changes when the content does.
- **Edits made directly on the forge still work.** `devlore spec read <n> --json` parses a rendered body back into this structure. If a human edits the issue on GitHub or Gitea, the next agent reads the edited version, and validation catches anything malformed.

Who runs the AI spec review is the `spec-reviewer` role's assignment (`roles.spec-reviewer.agent` and `.via`), a personal setting described in [config.md](config.md#shared-and-personal-keys). The default is a fresh sub-agent of the same agent, with no context.

## What `devlore spec validate` checks

Every check is deterministic. Errors block `submit` and `approve`; warnings are shown to the author and the reviewer.

| Check | Level | How |
| --- | --- | --- |
| Header block present, type known | error | Parse the first line |
| Required sections present and not empty | error | Section ids in the input (or `##` headings, for a body edited on the forge) against the type |
| Unknown sections | error | A section id the type doesn't define |
| Conditional sections (`when_ui`) | error | Header `ui: true` → Visuals required |
| `must_contain` (mermaid, table) | error | Look for a ```` ```mermaid ```` fence, a markdown table |
| AC fields | error | Each AC has an id, a level from `ac.levels`, and given / when / then |
| AC ids unique, never reused or renumbered | error | Compare with the AC ids recorded at every earlier hand-off event |
| Original request unchanged | error | Its hash is recorded the first time the spec is written; it must still match |
| Images point at the assets branch | warn | Links to anywhere else may disappear |
| No code references (`file.ts:42`, paths) | configurable | Regex lint (`lint.code_references`) |
| Diagrams label ACs | warn | Each mermaid block mentions at least one `AC<k>` |

**The hash.** As in `dl-spec`: sha256 of the body with line endings normalized to LF, trailing whitespace stripped from each line and trailing blank lines dropped; a non-empty normalized body ends with exactly one `\n` (decided in #8). `devlore spec hash <n>` prints it.

## Change requests

When the human asks for changes, the spec skill turns their feedback (chat, forge comments, Orca page notes) into numbered change requests `C1`, `C2`… through `devlore spec changes add`. devlore records them as events, continuing the numbering across rounds. At the next `submit`, the author marks each one `done` (with a one-line note) or `declined` (with a reason the human will see). devlore refuses to hand off while any is still open. The human sees the list with its outcomes in the review request.

## Parent and child specs

- A parent holds the shared design and screenshots. It's never built, and closes when all its children are closed.
- Children carry `parent` in their header and are linked natively on GitHub (sub-issues) or through the parent's task list on Gitea ([forge.md](forge.md#dependencies-and-parentchild-issues)).
- Build order between children comes from the parent's Decisions and becomes blocker edges.
- One approval on the parent can cover every child, pinned to each child's own hash.

## Commands

```
devlore spec start <n> | --title <t>       # create or adopt the issue, record the original request
devlore spec template <type>               # print the JSON skeleton for a type
devlore spec read <n> --json               # parse the current body back into JSON
devlore spec validate <n> | --file <f.json> # all checks, without writing anything
devlore spec render --file <f.json>        # print the body it would write (for previews)
devlore spec write <n> --file <f.json>     # validate, render, replace the body (prints the new hash)
devlore spec submit <n>                    # draft → ai_review
devlore spec review submit <n> --file <gaps.json>
devlore spec handoff <n>                   # → awaiting_approval: labels, review request, presence (Orca tabs)
devlore spec changes add <n> --file <cr.json>
devlore spec approve <n> --by <login> [--children 13,14]
devlore spec hash <n>
devlore ac coverage <n>                    # each AC and the tests that carry its id
```

## Decisions

Recorded in [`../decisions/`](../decisions/README.md): [0003](../decisions/0003-issue-body-is-the-only-spec.md) issue body is the spec, [0011](../decisions/0011-ai-spec-review.md) AI spec review, [0012](../decisions/0012-specs-as-structured-input.md) structured input, [0013](../decisions/0013-declinable-change-requests.md) declinable change requests.
