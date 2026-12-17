# Stage 2: forge layer (trait, fake, Gitea, GitHub, auth)

## Goal

One `Forge` interface that the rest of devlore uses without knowing which forge it's talking to, with three implementations that pass the same contract suite: an in-process fake, Gitea and GitHub. After this stage `devlore auth set` and `devlore auth check` work against a real repo, and later stages can write events, labels, PRs and reviews through the trait.

## Decisions

- **The trait surface is forge.md's sketch, minus file and protection calls** (proposed). `file_put`, `branch_create` and `protection_apply` move to stage 6, where `forge setup` first needs them.
- **Calls take issue and PR numbers.** Backends look up GitHub's global ids themselves, and cache them for the life of the process (forge.md).
- **Gitea first, then GitHub** (proposed). Live tests against Gitea in Docker are free and fast, and Gitea gives one account per identity. GitHub must pass the same suite before stage 3, because this repo lives on GitHub and dogfooding needs it.
- **`merge` takes the expected head SHA** and fails with `HeadMoved` if the PR head differs (forge.md).
- **Writes are idempotent** (forge.md). Before posting a comment that carries an event id, the backend lists recent comments and returns the existing one if that id is already there. Proposed: the check runs only on a retry after an ambiguous failure (timeout, connection reset, 5xx), so the common path costs no extra request.
- **Comments carry a visible actor header** under the marker (ADR 0006): `**reviewer · codex** · Review round 1: changes requested`. The trait takes the header fields; backends don't format them.
- **Edited comments are detectable.** `Comment` exposes `created_at` and `updated_at`, so the reducer can ignore edited events (forge.md trust rules).
- **Token lookup order** (forge.md): `DEVLORE_TOKEN_<IDENTITY>`, then the OS keychain, then a token file from personal config, then, for the human identity on GitHub only, `gh auth token`.
- **GitHub rate limits** (forge.md): conditional requests with ETags. Proposed: the ETag cache is in memory per process, plus on disk under `paths.cache`, keyed by token hash and URL.
- **Retries** (proposed): up to 3 retries with exponential backoff on 5xx, connection errors and GitHub secondary rate limits (honouring `Retry-After`). 4xx errors other than 429 are never retried.
- **GitHub reviews by the machine account are `COMMENT` reviews.** On Gitea the native approve or request-changes state is set as well (forge.md).

## Constraints

- No `gh` or `tea` calls, except `gh auth token` as the last token source (ADR 0005).
- Tokens never appear in logs, errors, or `--verbose` output. Request logging redacts the `Authorization` header.
- The fake forge lives in `devlore-forge` behind a `fake` feature, so other crates' tests can use it.
- The contract suite is one set of tests, generic over `impl Forge`. A backend is done only when it passes all of them.

## Visuals

`auth set`:

```
$ devlore auth set reviewer
Token for identity `reviewer` on gitea http://fynix-dev:3000 (input hidden):
Checking… authenticated as `reviewer`.
Stored in the macOS keychain as `devlore-fynix-reviewer`.
```

`auth check`, one identity failing:

```
$ devlore auth check
IDENTITY   ACCOUNT    SOURCE                    STATUS
agent      agent      keychain                  ok
reviewer   -          env DEVLORE_TOKEN_REVIEWER  401 Unauthorized: token rejected
human      david      gh auth token             ok
$ echo $?
1
```

A comment as it appears on GitHub. The marker is invisible, and the header names the logical actor:

```
┌─ devlore-bot commented ──────────────────────────────────┐
│ reviewer · codex · Review round 1: changes requested      │
│                                                           │
│ Two blocking findings. R1.1 …                             │
└───────────────────────────────────────────────────────────┘
```

## Diagrams

The contract suite runs unchanged against every backend (AC1 to AC11, AC15, AC16):

```mermaid
flowchart LR
  Suite["Contract suite<br/>generic over impl Forge"] --> Fake["FakeForge<br/>in-process, always"]
  Suite --> Gitea["GiteaForge<br/>Docker 28.4.0<br/>DEVLORE_LIVE_GITEA=1"]
  Suite --> GitHub["GitHubForge<br/>scratch repo<br/>DEVLORE_LIVE_GITHUB=1"]
  Rec["Recorded HTTP fixtures"] --> Unit["Backend unit tests<br/>ETag, retries, id lookup"]
```

An idempotent comment write after a timeout (AC3):

```mermaid
sequenceDiagram
  participant C as devlore command
  participant B as Backend
  participant F as Forge API
  C->>B: comment_create(n, reviewer, body with ev_01J…)
  B->>F: POST comment
  F-->>F: stores comment
  F--xB: timeout, response lost
  B->>F: GET recent comments on n
  F-->>B: list includes ev_01J…
  B-->>C: existing comment, no second POST
```

Finding a token (AC12):

```mermaid
flowchart TD
  S[Token for identity X] --> E{"DEVLORE_TOKEN_X set?"}
  E -- yes --> U[Use it]
  E -- no --> K{"Keychain entry from auth.X?"}
  K -- yes --> U
  K -- no --> TF{"Token file from auth.X?"}
  TF -- yes --> U
  TF -- no --> H{"GitHub and X is the human identity?"}
  H -- yes --> G{"gh auth token succeeds?"}
  G -- yes --> U
  H -- no --> N["Error: no token for X, with the auth set command to fix it"]
  G -- no --> N
```

Adding a blocker on GitHub vs Gitea (AC6):

```mermaid
sequenceDiagram
  participant D as devlore
  participant GH as GitHub
  participant GT as Gitea
  Note over D,GH: add_blocker(42, 41)
  D->>GH: GET issues/41 for its global id
  GH-->>D: id 2000123
  D->>GH: POST issues/42/dependencies/blocked_by with issue_id 2000123
  Note over D,GT: add_blocker(42, 41)
  D->>GT: POST issues/42/dependencies with owner, repo, index 41
```

## Behavior and acceptance criteria

### Issues and comments

**AC1.** *(contract)*
- GIVEN any backend
- WHEN an issue is created, read, has its body replaced, and is closed and reopened
- THEN each read returns what was last written: title, body, state, labels, milestone and author

**AC2.** *(contract)*
- GIVEN an issue with comments from two accounts, one of them edited after posting
- WHEN `comments(n)` is called
- THEN it returns them oldest first, each with author login, `created_at` and `updated_at`, and the edited one has `updated_at > created_at`

**AC3.** *(contract)*
- GIVEN the fake forge set to accept a comment and then fail the response
- WHEN `comment_create` is called with an event id, and retried by the backend
- THEN exactly one comment with that event id exists, and the call returns it

**AC4.** *(contract)*
- GIVEN an issue
- WHEN labels are added and removed, and `labels_ensure` runs twice with the same specs
- THEN the issue's labels match the last call, and the second `labels_ensure` changes nothing

**AC5.** *(contract)*
- GIVEN an issue with 250 comments
- WHEN `comments(n)` is called
- THEN all 250 are returned, in order

### Relationships

**AC6.** *(contract)*
- GIVEN issues 41 and 42
- WHEN `add_blocker(42, 41)`, `blockers(42)`, `remove_blocker(42, 41)`, `blockers(42)` run
- THEN the reads return `[41]` and `[]`

**AC7.** *(contract)*
- GIVEN parent 12 and children 13 and 14
- WHEN `add_child` runs for each, then `children(12)`
- THEN it returns `[13, 14]`. On GitHub they are native sub-issues; on Gitea the parent body holds the task list `- [ ] #13` and `- [ ] #14`

### Pull requests and reviews

**AC8.** *(contract)*
- GIVEN a branch with one commit ahead of the base
- WHEN `pr_create` and then `pr_get` run
- THEN `pr_get` returns the head SHA, base, body and a mergeable flag

**AC9.** *(contract)*
- GIVEN an open PR whose head is `abc`
- WHEN `merge(n, squash, "def")` runs
- THEN it fails with `HeadMoved { expected: "def", actual: "abc" }` and the PR stays open
- AND `merge(n, squash, "abc")` merges it

**AC10.** *(contract)*
- GIVEN an open PR
- WHEN the reviewer identity submits a review with a body and two inline comments on file and line
- THEN `reviews(n)` returns it with both inline comments in place, as a `COMMENT` review on GitHub, and with the requested native state on Gitea

**AC11.** *(contract)*
- GIVEN a commit with two CI statuses, one passing and one failing
- WHEN `statuses(sha)` runs
- THEN both are returned with their names and states

### Auth

**AC12.** *(unit)*
- GIVEN each combination of token sources in the diagram above
- WHEN a token is looked up
- THEN the first available source in the diagram's order wins, and with none it fails with the `devlore auth set` hint

**AC13.** *(cli)*
- GIVEN identities `agent` and `reviewer`, where the reviewer's token is rejected
- WHEN `devlore auth check` runs
- THEN it prints the table in Visuals and exits 1
- AND no token, or any part of one, appears in its output with `--verbose`

### GitHub specifics

**AC14.** *(unit)*
- GIVEN a recorded GitHub response with an ETag, followed by a recorded `304 Not Modified` for the same request
- WHEN the same read runs twice
- THEN the second returns the cached body and sends `If-None-Match`

### Live

**AC15.** *(live)*
- GIVEN Docker Gitea 28.4.0 with users `agent` and `reviewer`, and `DEVLORE_LIVE_GITEA=1`
- WHEN the contract suite runs
- THEN every test passes

**AC16.** *(live)*
- GIVEN a scratch GitHub repo, a machine account token, and `DEVLORE_LIVE_GITHUB=1`
- WHEN the contract suite runs
- THEN every test passes

## Data scenarios

- **Two identities on Gitea**: a Docker Gitea 28.4.0 with users `agent`, `reviewer` and `david`, a repo `test/devlore-contract` with issue dependencies enabled.
- **GitHub machine account**: one bot account with write access to a scratch repo, plus the human's own `gh` login.
- **Flaky network**: recorded HTTP where the first POST times out after the server accepted it, and a 502 followed by success.

## Out of scope and deferred

- `file_put`, `branch_create`, `protection_apply`: stage 6.
- `config validate`'s forge checks (repo exists, identities resolve): included here only as `auth check`; the full check is part of `doctor` in stage 6.
- GitHub Enterprise Server, cross-repo blockers.

<details>
<summary>Original request</summary>

Stage 2, Forge layer: `Forge` trait, fake forge, contract suite, Gitea backend then GitHub backend, identities, `auth set/check`, idempotent writes using event ids. Done when the contract suite passes against the fake, and live against Docker Gitea.

</details>
