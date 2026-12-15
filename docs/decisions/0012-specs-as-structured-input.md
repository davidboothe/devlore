# 0012. Agents submit specs as JSON; devlore renders the body

- Status: Accepted
- Date: 2026-12-14

## Context

In `dl-spec`, templates lived in the skill and the agent wrote the issue body as markdown. Rules like section order, AC format and "never change the original request" depended on the model remembering them.

## Decision

Spec types (sections, required sections, checks, AC levels) are defined in config only. The agent hands devlore the spec as JSON: sections by id and ACs as fields. devlore validates it, renders the body in the configured order and format, and adds the header and the original request itself. `devlore spec read --json` parses a body back, so edits made directly on the forge still work.

## Consequences

- The same input always renders the same body, so the approval hash changes only with the content.
- Template and validator can't disagree, because both come from config.
- devlore needs a parser for its own rendered format.
