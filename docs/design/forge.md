# Forge integration

Status: **v1 design, in progress**. Read [README.md](README.md) first for the principles.

"Forge" means the code host: GitHub (public, github.com) or Gitea (self-hosted; the reference instance runs 28.4.0 in Docker). devlore talks to both through one interface, and the workflow engine never knows which one it is using.

## Requirements

- All workflow state lives on the forge, readable by any developer or agent with access.
- One interface for both forges. Differences are handled in the backends, or by config where a real choice exists.
- Every approval and merge goes through `devlore`. Where the forge can enforce rules natively (branch protection, rulesets), devlore sets that up as a backstop.
- On Gitea, each role acts as its own account. On GitHub, one machine account acts for all roles, and the comment header names the role.

## The `Forge` trait

A sketch of the surface, not final signatures. Every method takes issue and PR **numbers**; backends translate to whatever the forge needs (GitHub's dependency and sub-issue APIs want global ids).

```rust
trait Forge {
    // Issues
    fn issue_get(&self, n: u64) -> Result<Issue>;            // body, labels, milestone, state, author
    fn issue_create(&self, new: NewIssue) -> Result<Issue>;
    fn issue_edit_body(&self, n: u64, body: &str) -> Result<()>;
    fn issue_set_state(&self, n: u64, open: bool) -> Result<()>;
    fn issue_labels(&self, n: u64, add: &[&str], remove: &[&str]) -> Result<()>;
    fn issue_list(&self, q: IssueQuery) -> Result<Vec<Issue>>; // by milestone, label, state; paginated
    fn comments(&self, n: u64) -> Result<Vec<Comment>>;        // issue and PR conversation comments
    fn comment_create(&self, n: u64, as_: Identity, body: &str) -> Result<Comment>;

    // Relationships
    fn blockers(&self, n: u64) -> Result<Vec<u64>>;
    fn add_blocker(&self, n: u64, blocker: u64) -> Result<()>;
    fn remove_blocker(&self, n: u64, blocker: u64) -> Result<()>;
    fn children(&self, parent: u64) -> Result<Vec<u64>>;
    fn add_child(&self, parent: u64, child: u64) -> Result<()>;

    // Milestones
    fn milestone_get(&self, m: MilestoneRef) -> Result<Milestone>; // description holds devlore settings
    fn milestone_list(&self) -> Result<Vec<Milestone>>;         // `milestone` commands find one by slug
    fn milestone_edit(&self, m: MilestoneRef, desc: &str) -> Result<()>;

    // Pull requests
    fn pr_get(&self, n: u64) -> Result<Pr>;                    // head sha, base, mergeable, body
    fn pr_create(&self, new: NewPr) -> Result<Pr>;
    fn pr_edit_body(&self, n: u64, body: &str) -> Result<()>;
    fn pr_list(&self, q: PrQuery) -> Result<Vec<Pr>>;          // by head, base, open; own-repo heads only (never a fork's)
    fn pr_files(&self, n: u64) -> Result<Vec<String>>;         // what a PR changes since its merge base
    fn reviews(&self, n: u64) -> Result<Vec<Review>>;          // with inline comments
    fn review_submit(&self, n: u64, as_: Identity, r: NewReview) -> Result<Review>;
    fn review_reply(&self, n: u64, comment_id: u64, as_: Identity, body: &str) -> Result<()>;
    fn statuses(&self, sha: &str) -> Result<Vec<CheckStatus>>; // CI results
    fn merge(&self, n: u64, how: MergeMethod, expected_head: &str) -> Result<MergeResult>;

    // Repository, branches and files
    fn repo_info(&self) -> Result<RepoInfo>;                   // default branch, issue dependencies on?
    fn compare(&self, base: &str, head: &str) -> Result<Compare>; // commits and files head has that base lacks
    fn branch_merge(&self, base: &str, head: &str, expected_head: &str, msg: &str)
        -> Result<BranchMerge>;                                 // Merged, UpToDate or Conflict (ADR 0030)
    fn branch_get(&self, name: &str) -> Result<Option<BranchInfo>>;
    fn branch_create(&self, name: &str, start: &BranchStart) -> Result<BranchInfo>; // From(base) or Orphan
    fn file_get(&self, branch: &str, path: &str) -> Result<Option<String>>;
    fn file_put(&self, branch: &str, path: &str, bytes: &[u8], msg: &str) -> Result<FileUrl>;

    // Protection: backstop, see Merge policy
    fn protection_support(&self) -> ProtectionSupport;          // what the forge can express
    fn protection_get(&self, pattern: &str) -> Result<Option<BranchProtection>>;
    fn protection_apply(&self, rules: &[BranchProtection]) -> Result<()>;

    // Labels and identity
    fn labels(&self) -> Result<Vec<LabelSpec>>;
    fn labels_ensure(&self, labels: &[LabelSpec]) -> Result<LabelsEnsured>;
    fn whoami(&self) -> Result<User>;                          // a handle acts as one account
}
```

`branch_create` with `BranchStart::Orphan` makes a branch whose one commit has no parent (the assets branch). GitHub does it with the git data API (blobs, a tree, a commit with no parents, a ref). Gitea's API can't make a commit without a parent, so the Gitea backend answers `Unsupported`, and `devlore forge setup` pushes the orphan commit with git from the human's checkout instead (`git hash-object`, `git mktree`, `git commit-tree`, then a plain, never forced, push of `<commit>:refs/heads/devlore-assets`; the working tree is never touched). Before pushing it checks that `origin`'s push URL (`git remote get-url --push origin`) is the configured repository on the configured forge: same `owner/repo`, same host and, for HTTP(S) remotes, the same port and sub-path as `forge.url`, scheme aside. `origin` must have exactly one push URL (`--push --all`); the push then goes to `origin`, so a URL that may hold a token never appears on a command line. A mirror with the same `owner/repo` elsewhere is refused.

Two rules apply to every call:

- **`merge` takes the expected head SHA.** Both forges support it (Gitea `head_commit_id`, GitHub `sha`), so a merge fails if someone pushed after the gates were checked.
- **Writes are idempotent where possible.** devlore tags each comment it writes with an event id, so a retried command finds its earlier write instead of posting twice.

## Backends and auth

Both backends call the REST API directly with `reqwest`. There is no dependency on `gh` or `tea`, so every machine behaves the same and devlore handles all errors itself.

| | Gitea | GitHub |
| --- | --- | --- |
| Base URL | From config (`forge.url`), e.g. `http://fynix-dev:3000` | `https://api.github.com` (GHES configurable later) |
| API | `/api/v1`, matches the instance's `swagger.v1.json` | REST, versioned with the `X-GitHub-Api-Version` header |
| Token lookup | env `DEVLORE_TOKEN_<IDENTITY>`, then OS keychain, then a token file path from local config | Same, then `gh auth token --hostname github.com` for [the human](#the-human) only, never for an identity |
| Rate limits | Not a concern on a local instance | 5,000 requests/hour per token. Use ETag conditional requests (a 304 doesn't count toward the limit) |

Tokens never go in committed config. `devlore auth set <identity>` stores one in the keychain (`devlore auth set human` stores yours), and `devlore auth check` runs `whoami` for every configured identity, then for the human when `human` is configured.

## Identities

devlore acts through **identities** that map logical actors to forge accounts:

```yaml
# .devlore/config.yaml (committed)
identities:
  agent:    { user: agent }     # issues, labels, pushes, PRs, merges
  reviewer: { user: reviewer }  # reviews, rulings, fix checks
```

| Forge | How it works |
| --- | --- |
| Gitea | One account per identity, as in the `dl-*` suite. Gitea's own UI shows who did what. |
| GitHub | One **machine account** acts for every identity. GitHub's terms allow one machine account alongside a person's account. Each comment's visible header names the actor and the agent, e.g. **reviewer · codex**. |

**Why GitHub still needs one account separate from the human's.** If agents post with your own token, devlore can't tell your comments from theirs. A human approval pasted on GitHub would be indistinguishable from an agent faking one. A single machine account keeps "human or agent" decidable from the comment's author, which every approval rule depends on.

### The human

The human is **not an identity**. Identities are the accounts agents act as; the human is the person whose approvals and decisions agents can't fake, so nothing about the human lives under `identities.*`, and no identity gets the human's token sources. Each developer names their own account with the personal `human` key, in their user file:

```yaml
# ~/.config/devlore/config.yaml (personal)
human:
  user: david              # your forge login
  # optional, as for auth.<id>: env, keychain, file
```

- **Token lookup** for the human: `DEVLORE_TOKEN_HUMAN`, then `human.env`, then the keychain (`human.keychain`, default `devlore-<owner>-human`), then `human.file`, then, on GitHub only, `gh auth token --hostname github.com`. Identities never fall back to `gh`, and agents never use the human's token.
- **`auth check`** prints a `human` row after the identity rows, and flags a token that signs in as someone other than `human.user`. `devlore auth set human` checks and stores the human's token.
- **The name `human` is reserved:** an identity whose token variable would be `DEVLORE_TOKEN_HUMAN` would share the human's token sources, so it's a config error. The rule ignores case and maps anything but letters and digits to `_`, as the variable does: `human`, `Human` and `HUMAN` are refused; `hu-man` (`DEVLORE_TOKEN_HU_MAN`) is fine. An identity whose `auth.<id>.env`, `auth.<id>.keychain` or `auth.<id>.file` is one of the human's sources (`DEVLORE_TOKEN_HUMAN`, `human.env`, the human's keychain entry, `human.file`) is refused too.

The human's login isn't what the trust rules below check: a human event is one from any non-identity account with write access to the repo.

**GitHub reviews by the machine account are `COMMENT` reviews.** GitHub doesn't let a PR's author approve or request changes on it, and the machine account authors both the PR and the review. So the verdict lives in the devlore event, not in GitHub's review state. On Gitea, devlore also sets the native state (approve / request changes) because it's readable in the UI, but the event is authoritative on both forges.

## Events: how state is stored

Every comment devlore writes starts with one machine-readable line, followed by readable markdown:

```html
<!-- devlore:v1 {"id":"ev_01J…","kind":"review","round":1,"verdict":"changes","head":"3f2a9c…","actor":"reviewer","agent":"codex","findings":["R1.1","R1.2"]} -->
**reviewer · codex** · Review round 1: changes requested
…
```

- **Event kinds.** Every `kind` devlore knows; a later stage adds a kind here when it adds one to the code, and an unknown kind is ignored with its fields kept:
  - `review_request`: a spec is handed to a human for review.
  - `change_request`: numbered change requests on a spec.
  - `spec_approval`: a human approves a spec at a body hash.
  - `drift`: a drift check of the build against the approved spec.
  - `escalation`: something is escalated to a human.
  - `review`: a review round on a PR, with its verdict and findings.
  - `response`: the developer's response to review findings.
  - `ruling`: the tie-breaker's ruling on a disputed finding.
  - `fix_check`: a check that a finding's fix holds.
  - `qa`: a QA result.
  - `merge_approval`: a human approves a merge at a head.
  - `decision`: a human's answer to a question devlore asked.
  - `spec_start`: a spec is started; records the original request's hash (`request_hash`), with the request text in the comment.
  - `spec_submit`: a spec is submitted for AI review at a body hash, with the author's `done` / `declined` outcome for each change request.
  - `spec_review`: the AI spec review's result at a body hash: `passed`, or `gaps` sorted as answered, author's call and human's.
  - `pr_open`: the developer opened the issue's PR; records the PR number, its branch, target branch and head, so `next` finds the PR from the issue.
  - `issue_closed`: devlore closed the issue after its PR merged into a branch other than the default one; records the PR, the branch and the head, and links the PR (issue #14).
  - `sequence`: `milestone deps submit` recorded the sequencer's edges; posted on each open issue of the milestone, so the runner starts the sequencer once per new issue (issue #14).
  - `run_request`: the milestone runner started a role for a situation (`key`: role, mode, head, findings, and what an `update` merges); a role that ends twice without a result for one key goes to the human (issue #14).
  - `integration_review`: the integration reviewer's verdict (`passed` or `changes`) on the milestone PR at a head, from the reviewer identity (issue #14).
- **Where events live:** issue comments (spec lifecycle: review requests, change requests, approvals, drift, escalations) and PR comments and reviews (findings, responses, rulings, fix checks, QA, merge approval). The spec itself is the issue body, with its own header block (see spec.md, coming next).
- **Who may write which event (trust rules).** The reducer only accepts an event from an allowed author:
  - Agent events must be authored by a devlore identity account. `review`, `fix_check` and `ruling` events count only from the reviewer identity (`identities.reviewer`; the agent identity when no reviewer is configured), judged by the target branch's config. Others are ignored and reported.
  - Human events (spec approval, merge approval, decisions) must be authored by a non-identity account **with write access (or higher) to the repo**, or by the agent identity with `"via":"chat"`, which only `devlore spec approve --by <login>` / `devlore pr approve <pr> --head <sha> --by <login>` writes (a chat event naming an identity as the human is ignored) after a human's explicit words in chat. devlore looks up the author's permission on the forge; an account with read access or none, or one whose lookup fails, is ignored and reported. (Tightened in #10: before, any non-identity account counted, so anyone able to comment on a public repo could approve.) The lookup is made with the agent identity's token. On Gitea only a repository admin may look up another account's permission, so with a non-admin agent the lookup fails with 403 and an approval line posted on the forge is ignored and reported: on Gitea, forge approval lines aren't trusted unless the lookup succeeds, so the human approves in chat (`devlore spec approve <n> --by <login>`; for merges `devlore pr approve`). That satisfies devlore's own gates. A branch protected with `devlore forge protect` also needs the human's **native** approval on the forge before it merges (see [Native protection](#native-protection-as-a-backstop)): a chat approval can't satisfy the forge. Don't make the agent identity a repo admin to get around this: admin would let agents change branch protection and merge rules. A human event counts only while the spec is awaiting approval, and a non-chat `spec_approval` only when its `by` is its author.
  - Anyone can type a marker, but a marker from the wrong author is ignored, and `devlore doctor` reports it (on open issues and their PRs, with the issue, comment and reason).
- **Edits.** A devlore event whose comment was edited after posting is ignored and reported (`devlore doctor`). Events are append-only, and corrections are new events.
- **Labels are a projection.** devlore keeps labels (`devlore/stage:review`, `devlore/spec:approved`, …) in sync because they're useful for humans and for filtering lists, but the reducer never reads them. A wrong label is a cosmetic bug, not a state bug. (Today the `dl-*` suite already treats `spec/approved` this way; devlore extends it to every label.)
- **Versioning.** `v1` in the marker is the event schema version. The reducer reads every version it has ever written.

## Dependencies and parent/child issues

Both forges have native dependencies, but they're shaped differently. Parent/child is native only on GitHub.

| | Gitea 28.4.0 | GitHub |
| --- | --- | --- |
| Add "n is blocked by b" | `POST /repos/{o}/{r}/issues/{n}/dependencies`, body `{owner, repo, index}` (the issue **number**) | `POST /repos/{o}/{r}/issues/{n}/dependencies/blocked_by`, body `{issue_id}` (the **global id**, looked up from the number) |
| Remove | `DELETE …/issues/{n}/dependencies`, same body | `DELETE …/dependencies/blocked_by/{issue_id}` |
| Reverse view ("n blocks …") | `…/issues/{n}/blocks` (read and write) | `…/dependencies/blocking` (read only) |
| Cross-repo | Yes, through `owner`/`repo` in the body | Not documented; assume same repo |
| Needs enabling | Yes: repo setting "Enable issue dependencies". `devlore forge setup` and `devlore doctor` check it | Always on |
| Parent/child | **None native** | Native sub-issues: `POST …/issues/{p}/sub_issues {sub_issue_id}` (global id; same owner) |

**What devlore does:**

- `blockers` / `add_blocker` map directly onto both APIs. The milestone runner starts an issue only when all its blockers are closed (or merged into the milestone branch; see below).
- **Parent/child on GitHub** uses native sub-issues.
- **Parent/child on Gitea** is recorded in two places: the child's spec header (`parent: 12`, inside the approved body) and a task list in the parent body (`- [ ] #13`), which Gitea renders with a progress bar. `children()` reads the parent's list and checks each child's header.
- In both cases, devlore also adds a blocker edge between siblings when the parent spec gives a build order, so ordering uses one mechanism on both forges.

## Assets (screenshots, videos)

Mockups and QA media are committed to a dedicated orphan branch, **`devlore-assets`** (the name is configurable), using the forge's file contents API. This works the same on both forges and needs no local git checkout.

- **Path:** `issues/<n>/<role>/<name>.<ext>`, e.g. `issues/42/designer/empty-state-desktop.png`. A revision writes new file names, so older spec versions in the edit history still point at their own images.
- **Links:**
  - Gitea: `<url>/<o>/<r>/raw/branch/devlore-assets/<path>`
  - GitHub: `https://github.com/<o>/<r>/blob/devlore-assets/<path>?raw=true` (renders for anyone who can see the repo, including private repos)
- `devlore asset put <n> <file> --role designer` uploads the file as the **agent** identity and prints the markdown to embed (`![<name>](<link>)`, every path segment of the link percent-encoded). It writes only to the assets branch: it refuses a configured `assets.branch` that is the default branch, a milestone, task or spec branch, or a branch a merge rule protects, a `--role` that isn't a lowercase slug, and a file name with `/`, `..`, control characters or a leading `-` or `.`. It never replaces a file: the contents API call is create-only (`POST` on Gitea, a `PUT` without a blob SHA on GitHub), and a taken name gets a suffix, `shot-2.png`, `shot-3.png`, … (issue #15).
- `devlore asset get <url> [--out <file>]` downloads through the forge's API as the agent, so an agent can look at an image in a private repo. The link must be this repository's assets branch on the configured forge (scheme, host, port, owner, repository and branch exactly, a path under `issues/<n>/`), or nothing is requested at all: a token never goes to another host.
- **Creating it:** `devlore forge setup` makes the branch when it's missing, as an orphan with a README. On GitHub through the git data API; on Gitea, whose API can't make a parentless commit, with git from the human's checkout (`origin`'s push URL must be the configured repository on the configured forge).
- **Large files:** the contents API suits screenshots and short clips. A file over 25 MB goes by git push instead: in a scratch bare repository (never the user's checkout), devlore fetches the assets branch's tip, picks a free name, writes one commit adding the file with the tip as its parent, and pushes it as `<commit>:refs/heads/<assets branch>`, never forced; a branch that moved meanwhile rejects it and devlore tries once more. It pushes to the configured repository's HTTPS URL (checked as `forge setup` checks `origin`, ADR 0029), as the agent: the token goes in an `http.<url>.extraHeader` set through git's environment, never on a command line or in a URL, and git runs without the user's global or system config.
- The branch is never rewritten. Pruning assets of long-closed issues is an optional later command.

## Merge policy

Merging is decided in two steps: **gates** (is this PR ready?) and **merger** (who may press the button?). Both are checked by `devlore pr merge`, and it's the only way agents merge.

### Gates (always required)

- The spec is approved at the issue body's current hash.
- The reviewer approved at the current PR head (a full review, then fix checks).
- Every blocking finding is `verified` or `dropped`.
- QA passed at the current head, if the workflow has QA enabled.
- The required CI checks pass at the head (`merge.required_checks` in config; empty means none).
- There's no open escalation.
- The forge reports the PR as mergeable, and the head equals the head the gates were checked at.

The drift check counts too, as in `next`: with `workflow.drift_check` on in the worktree or on the target branch, no drift check at the current spec hash fails the spec gate, and major drift a human hasn't resolved fails the escalation gate.

### Merger: agent or human

The merger is resolved from three levels: **branch rules** in config, then the **milestone**, then the **issue**.

```yaml
# .devlore/config.yaml
merge:
  method: squash                 # squash | merge | rebase
  rules:                         # first rule matching the PR's target branch wins
    - target: "milestone/*"
      merger: agent
    - target: main
      merger: human
      allow_agent_when: []       # e.g. [milestone] would let an opted-in milestone merge into main directly
    - target: "*"
      merger: human
  milestone_branches:
    enabled: true
    prefix: "milestone/"
```

- **The branch rule sets the ceiling.** It lives in the committed config, so changing it goes through a reviewed PR.
- **A milestone or issue can only tighten it**, never loosen it, unless the rule lists that level in `allow_agent_when`.
  - A milestone stores its setting in its description: `<!-- devlore:milestone v1 {"merge":"agent","branch":"milestone/v1-editor"} -->`, set with `devlore milestone configure`.
  - An issue stores its setting in its spec header (`merge: human`). Because that's inside the approved body, the human approves the merge mode together with the spec.
- **When the merger is `human`:** devlore needs a human merge-approval event at the current head, either from chat through `devlore pr approve <pr> --head <sha> --by <login>` (pinned to the head the human saw; a push since refuses) or from a human account's native approval on the forge. On a branch protected with `devlore forge protect`, only the native approval also satisfies the forge, so the human approves the PR on the forge (a chat approval alone gets the merge refused by the forge, and `devlore pr merge` says so). Until then, `devlore pr merge` refuses, and devlore moves the issue to `awaiting-merge` and tells the presence backend, which with Orca marks the card unread and opens the PR tab. Once approved, the agent runs the merge through devlore.

### Milestone branches

Your example, where a single issue needs a human but a milestone merges on its own, falls out of branch rules:

```mermaid
flowchart LR
  main((main)) -->|devlore milestone start| MB[milestone/v1-editor]
  MB --> I1[task/41-…] -->|PR, agent merges| MB
  MB --> I2[task/42-…] -->|PR, agent merges| MB
  MB -->|milestone PR, human merges| main
  main --> S[task/50-… standalone] -->|PR, human merges| main
```

- `devlore milestone start <m>` creates `milestone/<slug>` from `main` and records it in the milestone description. Issue worktrees in that milestone branch from it, and their PRs target it.
- **The target comes from forge state, never from an agent.** An issue's target is its milestone's recorded branch once the milestone is started, else the default branch (read from the forge, `repo_info`). `pr open --base` may only name that target. The description is editable on the forge, so the recorded branch counts only when it is exactly `<merge.milestone_branches.prefix><slug of the milestone's title>` (the prefix read from the default branch's config), isn't the default branch, and exists. Otherwise, and when the devlore block can't be read at all, nothing targets it: `next`, `run start` and `pr open` refuse until the human fixes the description.
- **The block fails closed.** `<!-- devlore:milestone v1 {...} -->` with bad JSON, an unknown `merge` value, another version or a second block reads as `merge: human` (the strictest), and its branch is never trusted. A readable `merge` setting only ever tightens the branch rule (above).
- **An issue is done when its PR merges into the milestone branch.** devlore closes it then.
- When every issue is merged, devlore opens one **milestone PR** into `main`, with a body listing each issue, its approved spec hash, its PR and its QA demo. That PR **always gets an AI integration review** (do the merged changes fit together: conflicting assumptions, duplicated helpers, broken flows across issues) and then follows the `main` rule (a human merges).
- The milestone runner keeps the milestone branch up to date with `main` through the forge (`branch_merge`: GitHub's `POST /merges`, a sync PR on Gitea; ADR [0030](../decisions/0030-milestone-branch-sync-through-the-forge.md)), at the head it read, and only while the milestone branch's merger resolves to `agent` (its rule on the milestone branch, then the milestone's setting): otherwise `milestone status` says a human merges it. An open issue PR that changes a file `main` changed since the merge base (`compare` and `pr_files`, file level) holds the sync: the milestone branch is left as it is, and that PR's developer runs in `update` mode to merge `main` into its task branch first. A PR the forge says can't merge into the milestone branch sends its developer to `update` too, with the milestone branch as upstream.
- An issue PR never comes from the default branch or a branch under the milestone prefix (`pr open` refuses), and `pr_list` only returns PRs whose head is in this repository: a fork's `milestone/<slug>` or `main` is never taken for the milestone PR or the sync PR. GitHub's compare lists at most 300 files; a list that long counts as touching every open PR (the sync is held).
- **The milestone PR** is found on the forge (`pr_list` by head and base) before one is opened, so there is never a second. Its body is a table of each issue, its approved spec hash, its PR and its QA, then `Integration review: integration-reviewer · <agent> · pending`, which `devlore milestone review submit` updates. When the milestone branch changes anything under `.devlore/` against `main` (`compare`), the body opens with a **Policy change** line naming the files (or says it can't tell, when the forge's file list was cut short), and the integration reviewer must call each such change out. The runner merges and closes only issue PRs into the milestone branch, and merges none in a tick whose sync of `main` didn't go through. `milestone start` refuses a branch another milestone already records. The runner always starts an integration review on it and **never merges it**, whatever the rules say: a human does, on the forge. A `changes` verdict proposes fix issues in its notes; the human files them into the milestone, the runner builds them, and the review runs again once every issue is closed.
- **Gotcha:** both forges close issues from `Closes #n` only when the PR merges into the **default** branch. For PRs into a milestone branch, devlore closes the issue itself after the merge, with an event linking the PR.

### Native protection as a backstop

`devlore forge protect` (or `devlore forge setup --protect`) writes the merge rules into the forge, so a stray `git push` or API call by an agent can't skip devlore. It is the real boundary behind the launched-run guard ([launcher.md](launcher.md#launched-runs-cant-record-the-humans-decisions)): an agent that gets past devlore still meets the forge's own rules, and only a human's native approval satisfies them.

**Who runs it.** Protection needs repository admin rights, so `forge protect` acts as **the human** (`human.user`, with the human's token), never as an identity. No identity should be a repository admin: `forge setup` warns when one is, because an admin agent could change protection itself. The humans protection allows are `human.user` plus any `--human <login>`; an identity can't be one of them.

**What it writes.** The merge rules are read from the default branch's `.devlore/config.yaml` (ADR 0020), first match per pattern, as `devlore_core::protect::desired` computes:

| Rule | Direct pushes | Merges | Approvals | Also |
| --- | --- | --- | --- | --- |
| `merger: human` (e.g. `main`) | no one, humans included: everything arrives through a PR | the humans and the agent identity: `devlore pr merge`, which runs as the agent, is the one merge path (ADR 0008) | 1, counted only from the humans, so the forge still needs a human's native approval before anyone merges | stale approvals dismissed on push; a rejecting review blocks; no force pushes; no deletion |
| `merger: agent` (e.g. `milestone/*`), or a `human` rule with `allow_agent_when` | the humans and the agent identity | the humans and the agent identity | not required by the forge (devlore's own gates hold) | no force pushes; no deletion |
| A pattern that matches agents' own branches (`*`, `task/*`) | not protected: protecting it would stop agents pushing their work | | | |

**Never looser.** `forge protect` reads what the forge has for each pattern and merges (`devlore_core::protect::tighten`): every setting ends at least as strict as it was. An identity loses rights a rule doesn't give it; anyone else keeps theirs; a stricter setting (more approvals, a shorter list) is kept and reported; a change that would loosen something (adding the human to an existing list that doesn't have them) isn't made, and is reported with `!`. Running it again changes nothing, and a run interrupted halfway is finished by the next one (each pattern is written on its own, created or replaced as a whole).

| | Gitea | GitHub |
| --- | --- | --- |
| Where | Branch protection rule named after the pattern | Repository ruleset named `devlore: <pattern>`, targeting `refs/heads/<pattern>`. It covers the pattern when its `include` covers `refs/heads/<pattern>` (itself, `~ALL`, `~DEFAULT_BRANCH` for the default branch, or, for a pattern without wildcards, a glob that matches it; a wildcard pattern such as `release/*` counts as covered only by its own entry or `~ALL`) and no `exclude` takes it out. A ruleset that doesn't cover the pattern still protects its other refs: devlore keeps every rule it holds at least as strict, adds the pattern to `include`, drops the excluding entries, and `doctor` reports the gap until then. A disabled ruleset counts as none (its rules aren't in effect). A `devlore: <pattern>` ruleset that targets tags or pushes is refused, never rewritten into a branch ruleset: rename or remove it by hand |
| Push rule | `enable_push` off (no one), or the push whitelist | a `pull_request` rule (no direct pushes) |
| Merge rule | merge whitelist | none: rulesets can't name who merges |
| Approvals | `required_approvals` with the approvals whitelist; `block_on_rejected_reviews`; `dismiss_stale_approvals` | `pull_request` with `required_approving_review_count: 1` and `dismiss_stale_reviews_on_push`. `require_last_push_approval` is never turned on (it would deadlock, see the gaps) but is kept when a human turned it on |
| Force push / deletion | `enable_force_push` off; Gitea never deletes a protected branch | `non_fast_forward` and `deletion` rules |
| Bypass | the bypass allowlist: devlore removes identities and adds no one | `bypass_actors`: devlore adds none, keeps existing ones and reports them |
| Code owners | `block_on_codeowner_reviews` is kept once a human turned it on; devlore never turns it on | `require_code_owner_review` likewise |
| Other rules for the same branches | Gitea applies **one** rule per branch (the first that matches). If any other rule's name can match the same branches (`*`, `ma*`, `**`, a plain `milestone/v1` under `milestone/*`, or a glob such as `**/v1`; two globs count as overlapping unless their literal prefixes diverge or, with only `*`/`?`, their depths differ), devlore writes nothing for that pattern and reports it as failed: a new `main` rule could hide a stricter glob rule, or be hidden by it. Tighten that rule, or remove the overlap, by hand. `doctor` warns about the overlap too | other rulesets and classic branch protection stack on top (every one applies), so they can only add rules; devlore neither reads nor changes them |
| Not touched | every field devlore doesn't model in its own rule (status checks, signed commits, file patterns, admin override) | rules in devlore's ruleset it doesn't model, `pull_request` parameters it doesn't model (`required_reviewers`, `allowed_merge_methods`, ...), and refs a human added to the ruleset's `include` or `exclude` (an `exclude` entry that could take the pattern's own refs out, `refs/heads/main`, a glob such as `refs/heads/ma*`, or `~ALL`/`~DEFAULT_BRANCH`, is removed by `forge protect`: a tightening) |

**Gaps, per forge.** What protection can't stop, and what devlore does about it:

- **GitHub: who approves, and the human-authored PR gap.** Every identity acts as the one machine account, which authors devlore's PRs. GitHub never lets a PR's author approve it, so on `main` an agent's PR needs another account's approval: in practice the human's. The real gap is the other way round: rulesets can't say who may merge or whose approval counts, so for a PR a **human** authored the machine account is a valid approver, and could approve it and then merge it into `main`. Any other write-access account (a second bot) could do the same for any PR. The mitigation is a `CODEOWNERS` file naming only humans plus "Require review from Code Owners" in the ruleset: the machine account is no code owner, so its approval never satisfies the rule. devlore doesn't write `CODEOWNERS`, but keeps the setting once it is on, and `devlore doctor` warns on GitHub for every `human` rule whose ruleset doesn't require code-owner review. Stale approvals are dismissed on push.
- **GitHub: no "approval of the most recent push by someone else".** `require_last_push_approval` would deadlock devlore: agents push with the human's git credentials (below), so the human is the last pusher and can't approve, and the machine account authored the PR and can't approve either. devlore doesn't turn it on (and keeps it if a human did). Giving agent worktrees the agent identity's own git credentials (deferred) would make the agent the last pusher and allow turning it back on.
- **GitHub: rulesets need a public repository or a paid plan.** On a private repository on GitHub Free, the rulesets API answers 404 or 403; `forge protect` reports it and nothing is protected.
- **GitHub: a solo maintainer can't approve their own PR.** With one approval required and no bypass, the human's own PRs to `main` need another reviewer. Add the repository admin role as a bypass actor ("pull requests only") by hand if you work alone; devlore keeps it and lists it, and the machine account must never be an admin.
- **Gitea: admins override.** A repository or site admin can merge past the whitelists unless "block admin merge override" is on. devlore leaves that setting as it is (the human is usually the owner); no identity may be an admin.
- **Gitea: approvals and the agent's merge.** The agent identity is on `main`'s merge whitelist, because `devlore pr merge` runs as the agent (ADR 0008); the approvals whitelist is the humans only, so the forge still refuses that merge until a human approved the PR natively. The reviewer identity's native `APPROVED` review never counts. Under protection, the human's approval must be native: a chat approval (`devlore pr approve`, the way to approve on Gitea when forge approval lines can't be trusted, see trust rules) satisfies devlore's gate but not the forge's, so on a protected branch the human approves on the forge, then the agent merges through devlore. What stays open: an agent holding the human's own *API* token (it runs as the same OS user) could approve as the human; protection can't tell.
- **Agent rules are loose by design.** On `milestone/*` the agent may push and merge (that's what the rule says), so protection there only keeps the reviewer identity and other accounts out and stops force pushes. devlore's own gates decide when the agent merges.
- **Git credentials (SSH keys, credential helpers).** Agents run as the human's OS user, so a `git push` from a worktree uses whatever credentials that user's git has: usually the human's own SSH key or token, not the agent identity's. Protection is what makes that safe: on a `human` rule no one may push directly, humans included, so a push to `main` with the human's credentials is refused too, and a merge still needs the human's native approval, which a git credential can't give. The cost is on GitHub: with the human as the last pusher, "approval of the most recent push by someone else" can't be required (above). On an `agent` rule a push with the human's credentials is allowed (the humans are on the push list), which is no more than the rule already lets the agent do. To attribute agents' pushes to the agent account, give worktrees the agent's credentials (an HTTPS remote with the agent's token through a credential helper, or a separate SSH key with `core.sshCommand`); devlore doesn't set that up yet.

The backstop is optional. `devlore doctor` compares the forge's protection with what `forge protect` would write and reports each looser setting (`! main: forge lets agents merge without a human's approval, config says human. Run devlore forge protect`). Reading protection also needs admin rights, so doctor checks it with the human's token; without one it says it couldn't check.

## Testing

- **Reducer and policy:** pure unit tests over recorded event histories. This is where most cases live: every row of today's routing table, every finding transition, every merge-policy combination.
- **Forge contract suite:** one set of tests that every backend must pass, run against:
  1. an in-process fake forge (always; replaces content-planner's `testing.ts` stub),
  2. the local Docker Gitea (opt-in, e.g. `DEVLORE_LIVE_GITEA=1`),
  3. a scratch GitHub repo (opt-in, on release).
- **The fake across processes (test-only).** Tests where separate processes act on one forge (the built `devlore` binary, and fake agents that are shell scripts running it) keep the fake's state in a JSON file: `FakeHub::with_state_file` / `FakeHub::open` behind the `devlore-forge` feature `fake-state`, with an exclusive file lock around each read-modify-write so concurrent processes never lose a write. A `devlore` binary built with the feature `test-fake-forge`, and run with `DEVLORE_TEST_FAKE_FORGE=<state file>`, acts on that file instead of a real backend, logged in as the account the command's identity is configured to use (`identities.<id>.user`, or `human.user`), without looking up a token; identity selection, the account checks and every guard run as they do against a real forge. Only builds with `devlore`'s dev dependencies enable the feature (a dev-dependency on itself): `cargo test`, and also `cargo build --all-targets`, release profile included. So the hook and the `fake-forge` subcommand are also gated on `debug_assertions`: no release binary contains them, whatever turned the feature on, and the tests that need them (`fake_forge_cli.rs`, `orchestrate.rs`) only build in debug. The fake has no git, so the same builds add a hidden `devlore fake-forge push [--base <branch>]`: run in a checkout instead of `git push`, it pushes the checked-out branch to the fake (`FakeHub::push`), with each file its commits changed against the base branch as committed, creating the branch from the base when it is new. Fake developer agents commit in their worktree as a real one would, then push this way (`crates/devlore/tests/fixtures/agents/`).
- **Launchers:** the `local` launcher against a temporary git repo with a fake agent command; the `orca` launcher and presence against a fake `orca` on `PATH`, as content-planner's tests already do.

## Decisions

Recorded in [`../decisions/`](../decisions/README.md): [0002](../decisions/0002-forge-is-the-only-state-store.md) state on the forge, [0004](../decisions/0004-structured-events-and-reducer.md) events and reducer, [0005](../decisions/0005-direct-rest-forge-backends.md) direct REST, [0006](../decisions/0006-forge-identities.md) identities, [0008](../decisions/0008-merge-policy-ceiling.md) merge policy, [0009](../decisions/0009-milestone-branches.md) milestone branches, [0010](../decisions/0010-assets-branch.md) assets branch, [0029](../decisions/0029-gitea-assets-branch-via-git.md) the Gitea assets branch made with git, [0014](../decisions/0014-namespaced-labels.md) label names.
