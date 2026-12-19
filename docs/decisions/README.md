# Decision records

One file per decision: why devlore works the way it does. The design docs in [`../design/`](../design/) describe the system as it is now; these records explain how it got that way.

## Rules

- A record is never edited once accepted, apart from its status line and typo fixes.
- To change a decision, write a new record that **supersedes** the old one, and set the old one's status to `Superseded by NNNN`.
- Number records in order; never reuse a number. Start from [`template.md`](template.md).

## Index

| # | Decision | Status |
| --- | --- | --- |
| [0001](0001-cli-decides-skills-think.md) | A Rust CLI holds the deterministic workflow; skills handle conversation | Accepted, refined by 0028 |
| [0002](0002-forge-is-the-only-state-store.md) | All workflow state lives on the forge | Accepted |
| [0003](0003-issue-body-is-the-only-spec.md) | The issue body is the only copy of a spec | Accepted |
| [0004](0004-structured-events-and-reducer.md) | State is structured events in comments, folded by a pure reducer | Accepted |
| [0005](0005-direct-rest-forge-backends.md) | Forge backends call REST directly, not `gh` or `tea` | Accepted |
| [0006](0006-forge-identities.md) | One account per role on Gitea; one bot account on GitHub | Accepted |
| [0007](0007-tie-breaker-settles-disputes.md) | A tie-breaker agent settles review disputes | Accepted |
| [0008](0008-merge-policy-ceiling.md) | Merge rules: the branch rule is the ceiling; all merges go through devlore | Accepted |
| [0009](0009-milestone-branches.md) | Milestones build on their own branch | Accepted |
| [0010](0010-assets-branch.md) | Screenshots and media live on an assets branch | Accepted, refined by 0029 |
| [0011](0011-ai-spec-review.md) | AI spec review is required by default; the reviewer is config | Accepted |
| [0012](0012-specs-as-structured-input.md) | Agents submit specs as JSON; devlore renders the body | Accepted |
| [0013](0013-declinable-change-requests.md) | Change requests can be declined, with a visible reason | Accepted |
| [0014](0014-namespaced-labels.md) | devlore's labels are namespaced `devlore/` | Accepted |
| [0015](0015-skills-bundled-in-binary.md) | Skills ship inside the binary; releases on GitHub | Accepted, refined by 0023 |
| [0016](0016-agent-agnostic-roles.md) | Roles are agent-agnostic; config assigns agents to roles | Accepted, refined by 0028 |
| [0017](0017-docs-in-repo-adrs-wiki-for-users.md) | Design docs and decisions in the repo; the wiki is for users | Accepted |
| [0018](0018-layered-yaml-config.md) | Config is layered YAML, strictly validated | Accepted |
| [0019](0019-shared-and-personal-config-keys.md) | Config keys are shared or personal; role-to-agent assignment is personal | Accepted |
| [0020](0020-policy-read-from-target-branch.md) | Merge policy is read from the target branch on the forge | Accepted |
| [0021](0021-bundled-and-local-presets.md) | Presets are bundled or local files; no remote presets in v1 | Accepted |
| [0022](0022-role-overrides-append.md) | Role overrides append to the universal role by default | Accepted |
| [0023](0023-skill-stubs.md) | Projects commit skill stubs; the binary serves the skill text | Accepted |
| [0024](0024-v1-platforms.md) | v1 targets macOS and Linux | Accepted |
| [0025](0025-dual-license.md) | devlore is dual-licensed MIT OR Apache-2.0 | Accepted |
| [0026](0026-wiki-authoring.md) | Wiki pages are written in the wiki; the config reference is generated | Accepted |
| [0027](0027-zero-x-until-end-to-end.md) | Stay on 0.x until the lifecycle has run end to end on a real project | Accepted |
| [0028](0028-devlore-launches-agents-orca-optional.md) | devlore launches agents itself; Orca is an optional backend | Accepted |
| [0029](0029-gitea-assets-branch-via-git.md) | On Gitea, the assets branch's first commit is pushed with git | Accepted |
| [0030](0030-milestone-branch-sync-through-the-forge.md) | The milestone runner merges the default branch into a milestone branch through the forge, held while an open PR touches the same files | Accepted |
| [0031](0031-self-update-verifies-dist-artifacts.md) | `self update` installs dist's release archive itself, checksum first, and never runs what it downloads | Proposed |
