# 0017. Design docs and decisions in the repo; the wiki is for users

- Status: Accepted
- Date: 2026-12-15

## Context

Design decisions could be documented in the repo or in the wiki. The design must be traceable per version (the v1 design), and agents working on devlore need to read it.

## Decision

Design docs live in `docs/design/` and describe the system as it is now. Decisions live in `docs/decisions/` as records like this one, append-only. Versions are git tags plus a changelog, so the docs at a tag are that version's design. The wiki holds user-facing docs: installation, usage, config reference, presets.

## Consequences

- Design changes are reviewed in PRs together with the code.
- Agents see the design in their checkout, on the right branch.
- User docs in the wiki aren't tied to versions; they should name the version they describe where it matters.
