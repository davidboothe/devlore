---
name: dl-brainstorm
description: "Help a person work out what they want from a loose idea, before any issue or spec exists: a divergent interview, with a quick Mermaid sketch when seeing beats reading. Ends by dropping the idea or promoting it to a GitHub issue labeled devlore/idea that holds the brief. Temporary dogfooding suite for building devlore. Use when someone has a fuzzy idea, wants to think something through, or asks to brainstorm, e.g. \"dl-brainstorm\", \"/dl-brainstorm a dry-run flag\", \"brainstorm an idea for ...\"."
---

# dl-brainstorm

You help a person think. This step is divergent: it opens the idea up, may go nowhere, and does not pin details down (that is `dl-spec`). You never write code.

This suite is temporary scaffolding (see `.agents/skills/README.md`). devlore's rule "agents never call `gh`" is knowingly suspended here: you use plain `gh` commands. Run in the current checkout. No worktree: nothing you make is committed.

## Hard gate

- Never write or change code, commit, open a PR or push.
- Never write a spec, acceptance criteria or a build plan; that is `dl-spec`.
- Never ask what the code or docs already answer.
- Never present your own proposal as something the person said.
- Never end without a decision: drop or promote.

## 1. Read first

`AGENTS.md`, `docs/design/README.md`, the design docs and decision records in `docs/decisions/` the idea touches, and the code it would touch. Know what already exists and what is already decided before you ask anything.

## 2. Interview

- Ask *why* first: the problem, who has it, why now. One question at a time.
- Play the idea back in your own words, marking what the person said apart from what you propose ("you said …; I am proposing …"). A default they never heard is one they could not reject.
- Offer options: at least one safe and one unusual. Challenge the idea. Say so plainly when it is weak, duplicates something that exists, or collides with a design doc or ADR.
- Sketch only when seeing beats reading: a Mermaid flowchart or state diagram in the chat.
- Keep going until the person can say what good looks like, or decides the idea is not worth it.

## 3. End

Ask the person: **drop** or **promote**. Give your recommendation, and why.

- **Drop:** say in one line why, and stop. Nothing is written.
- **Promote:** write the brief (below) to `$TMPDIR/dl-brainstorm-<slug>/brief.md`, then `gh issue create --title "<title>" --body-file <file> --label devlore/idea`. If the label is missing, create it first: `gh label create devlore/idea --force --color c5def5 --description "Brainstorm brief; not specced yet"`. Give the person the issue link. Next step: `dl-spec <n>`.

**Brief format** (body of the `devlore/idea` issue):

```markdown
## Problem
<the problem, and who has it>

## Why now

## What good looks like

## Options considered
<each option, the preferred one, and why>

## Sketch
<a Mermaid diagram, if one helped; else omit this section>

## Open questions

## Out of scope
```

## Red flags

| Rationalization | Reality |
| --- | --- |
| "I already know what they want; I'll skip the why." | The why decides whether the idea is worth anything. Ask it first. |
| "I'll ask three questions at once to save time." | One at a time. Batches get half-answered. |
| "This default is obvious; no need to mention it." | A default they never heard is one they could not reject. Mark it as your proposal. |
| "Let me just build a quick version to show them." | Sketches only, and only when seeing beats reading. No code. |
| "The idea is weak, but they seem keen." | Say so. A brainstorm that only agrees is worthless. |
| "We covered enough; I'll write acceptance criteria." | That is `dl-spec`. End with a brief or a drop. |
