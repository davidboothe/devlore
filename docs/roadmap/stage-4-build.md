# Stage 4: build reducer, `next`, guards and merge policy

## Goal

Everything that happens between an approved spec and a merged PR is decided in code. `devlore next <n> --json` returns the one next action, every role submits its result through a devlore command, findings have a tracked lifecycle, and `devlore pr merge` refuses unless every gate passes and the merge policy allows this merger. After this stage a human (or an agent following instructions) can step an issue from approved to merged by running `next` and doing what it says. Stage 5 automates the stepping.

## Decisions

- **`next` replaces `dl-build-issue`'s routing table** (README §1). It's a pure function over the issue's and PR's events, config, PR head and CI statuses. Actions: `run-role` (with role, mode, agent), `ask-human` (question and link), `wait` (on what), `merge`, `done`, `blocked` (reason).
- **Precedence is fixed and checked in this order** (proposed), as in the decision tree below: done, escalation, spec approval, drift, PR, review, findings, fix check, QA, CI, merge.
- **Stages** (proposed): `spec`, `ready`, `building`, `review`, `fixing`, `qa`, `awaiting-merge`, `done`. A stage is derived from events like every other state. `stage set` exists for the human, and checks the same guards.
- **Finding lifecycle** as in README §4: `open`, `fixed`, `declined` (nits only), `disputed` (blocking only), `must_fix`, `dropped`, `verified`. Finding ids are `R<round>.<k>` and never reused.
- **One full review, then fix checks** (dl-* behaviour kept). A push after the reviewer approved needs a fix check at the new head, not a new full review (proposed).
- **Escalation after `workflow.review.fix_check_limit` failed fix checks** on the same finding (README, config.md). Proposed default: 2.
- **Drift check** runs once per approved spec hash, before the first build. `minor` drift continues; `major` drift asks the human (proposed, following `dl-*`).
- **Merge gates and merger resolution** exactly as forge.md § Merge policy. The branch rule is the ceiling; a milestone or issue can only tighten it (ADR 0008).
- **Policy is read from the target branch** (ADR 0020). The forge trait gains `file_get(branch, path)` for this (proposed). Gates and merge permission use the target branch's `.devlore/config.yaml`; everything else uses the worktree's.
- **Command names** (proposed, where the design docs don't name them):

  | Who | Command |
  | --- | --- |
  | developer | `devlore pr open <issue>`, `devlore review respond <pr> --file r.json` |
  | drift-check | `devlore drift submit <issue> --verdict minor\|major --notes notes.md` |
  | reviewer | `devlore review submit <pr> --findings f.json`, `devlore fixcheck submit <pr> --file fc.json` |
  | tie-breaker | `devlore ruling submit <pr> --file rulings.json` |
  | qa | `devlore qa submit <pr> --verdict pass\|fail --notes qa.md` |
  | human, via agent | `devlore pr approve <pr> --by <login>`, `devlore escalation resolve <issue> --by <login> --notes n.md` |
  | anyone | `devlore next <issue> --json`, `devlore findings <pr>`, `devlore stage set <issue> <stage>`, `devlore pr merge <pr>` |

- **The universal roles** `developer`, `reviewer`, `tie-breaker`, `qa` and `drift-check` are written in this stage, ported from the `dl-*` suite, and end by calling the command in the table instead of returning text (README §3).

## Constraints

- `next`, the reducer, guards and merge policy are pure functions in `devlore-core`. The command gathers inputs (events, head, statuses, both configs) and calls them.
- Every submit command validates its JSON against a schema before writing anything (finding ids, severities, file and line).
- `pr merge` passes the head the gates were checked at as the expected head (forge.md).
- `next` never writes. Running it twice in a row gives the same answer.

## Visuals

`next --json` for each kind of action:

```
$ devlore next 42 --json
{ "action": "run-role", "role": "reviewer", "mode": "fix-check",
  "agent": "codex", "via": "launcher", "issue": 42, "pr": 57, "head": "3f2a9c1…" }

$ devlore next 42 --json
{ "action": "ask-human", "issue": 42, "reason": "escalation",
  "question": "R1.2 failed its fix check twice. Fix it yourself, rule it out, or give the developer direction.",
  "link": "https://github.com/acme/app/pull/57#discussion_r123" }

$ devlore next 42 --json
{ "action": "wait", "issue": 42, "pr": 57, "on": "ci", "checks": ["test", "lint"] }

$ devlore next 42 --json
{ "action": "merge", "issue": 42, "pr": 57, "head": "3f2a9c1…", "merger": "agent", "method": "squash" }
```

`next` without `--json` is for people:

```
$ devlore next 42
#42 Export campaign · stage review · PR #57 at 3f2a9c1
Next: reviewer (codex) runs a fix check on R1.1, R1.3
```

`findings`:

```
$ devlore findings 57
ID     SEVERITY  STATE      WHERE                      SUMMARY
R1.1   blocking  verified   app/export.ts:42           Zip entries use title, not slug
R1.2   blocking  must_fix   app/export.ts:88           Empty campaign produces an invalid zip
R1.3   nit       declined   app/zip.ts:10              Rename helper  (reason: matches existing naming)
R1.4   blocking  dropped    server/api/export.ts:5     Auth check missing  (ruling: covered by middleware)
2 of 3 blocking findings resolved · merge blocked by R1.2
```

`pr merge` refused, naming the failed gate:

```
$ devlore pr merge 57
Gates for PR #57 at 3f2a9c1:
  ✓ spec #42 approved at 9c41e07b (current)
  ✓ review approved at 3f2a9c1
  ✗ blocking findings: R1.2 is must_fix
  ✓ QA passed at 3f2a9c1
  ✓ required checks: test, lint
  ✓ no open escalation
  ✓ mergeable
Merger for main: human (rule `main` in .devlore/config.yaml on main)
Refused: 1 gate failed.
$ echo $?
1
```

## Diagrams

`next` as a decision tree, checked top to bottom (AC1 to AC12):

```mermaid
flowchart TD
  S([next issue]) --> D0{"Issue closed or PR merged?"}
  D0 -- yes --> DONE["done (AC1)"]
  D0 -- no --> D1{"Open escalation?"}
  D1 -- yes --> AH1["ask-human: escalation (AC9)"]
  D1 -- no --> D2{"Spec approved at current hash?"}
  D2 -- no --> BL["blocked: spec not approved (AC2)"]
  D2 -- yes --> D3{"Drift check enabled and none at this spec hash?"}
  D3 -- yes --> RD["run-role drift-check (AC3)"]
  D3 -- no --> D3b{"Drift major and unresolved?"}
  D3b -- yes --> AH2["ask-human: drift (AC3)"]
  D3b -- no --> D4{"PR exists?"}
  D4 -- no --> RB["run-role developer build (AC4)"]
  D4 -- yes --> D5{"Full review exists?"}
  D5 -- no --> RR["run-role reviewer full (AC5)"]
  D5 -- yes --> D6{"Open findings without a response this round?"}
  D6 -- yes --> RP["run-role developer respond (AC6)"]
  D6 -- no --> D7{"Disputed findings without a ruling?"}
  D7 -- yes --> TB["run-role tie-breaker (AC7)"]
  D7 -- no --> D8{"Blocking findings not verified or dropped, or head moved since approval?"}
  D8 -- "yes, fixes pushed" --> FC["run-role reviewer fix-check (AC8)"]
  D8 -- "yes, must_fix or failed fix check" --> FX["run-role developer fix (AC8)"]
  D8 -- no --> D9{"QA enabled and no pass at head?"}
  D9 -- "yes, none yet" --> QA["run-role qa (AC10)"]
  D9 -- "yes, failed" --> FX2["run-role developer fix (AC10)"]
  D9 -- no --> D10{"Required checks at head?"}
  D10 -- pending --> W["wait: ci (AC11)"]
  D10 -- failing --> FX3["run-role developer fix, mode ci (AC11)"]
  D10 -- passing --> D11{"Merger for target branch"}
  D11 -- agent --> MG["merge (AC12)"]
  D11 -- human --> D12{"Human merge approval at head?"}
  D12 -- yes --> MG
  D12 -- no --> AH3["ask-human: merge approval (AC12)"]
```

Finding lifecycle (AC13, AC14):

```mermaid
stateDiagram-v2
  [*] --> open: review submit
  open --> fixed: developer fixes
  open --> declined: developer declines, nits only (AC14)
  open --> disputed: developer disputes, blocking only (AC14)
  disputed --> must_fix: tie-breaker rules FIX
  disputed --> dropped: tie-breaker rules DROP
  must_fix --> fixed: developer fixes
  fixed --> verified: fix check confirms at head (AC13)
  fixed --> open: fix check says not done (AC13)
  verified --> [*]
  dropped --> [*]
  declined --> [*]
```

Stages and their guards (AC15):

```mermaid
stateDiagram-v2
  [*] --> spec
  spec --> ready: spec approved at current hash
  ready --> building: drift none or minor
  building --> review: PR open
  review --> fixing: blocking findings not resolved
  fixing --> review: fixes pushed
  review --> qa: review approved at head, QA enabled
  review --> awaiting_merge: review approved at head, QA off
  qa --> fixing: QA failed
  qa --> awaiting_merge: QA passed at head
  awaiting_merge --> done: merged through devlore
  done --> [*]
```

Who may merge (AC16 to AC19):

```mermaid
flowchart TD
  P["pr merge 57"] --> T["Read shared config from the target branch on the forge (AC18)"]
  T --> R["First merge rule matching target branch: the ceiling"]
  R --> MS{"Milestone setting?"}
  MS -- "stricter, or allowed by allow_agent_when" --> M1[Apply it]
  MS -- "looser and not allowed" --> M0["Ignore it (AC17)"]
  MS -- none --> IS
  M1 --> IS{"Issue header merge setting?"}
  M0 --> IS
  IS -- stricter --> I1[Apply it]
  IS -- "looser and not allowed" --> I0["Ignore it (AC17)"]
  IS -- none --> RES
  I1 --> RES[Resolved merger]
  I0 --> RES
  RES --> G{"All gates pass at head H? (AC16)"}
  G -- no --> REF["Refuse, list gates (AC16)"]
  G -- yes --> WHO{"Merger"}
  WHO -- agent --> MERGE["Forge merge with expected head H (AC19)"]
  WHO -- human --> HA{"Human merge approval at H?"}
  HA -- yes --> MERGE
  HA -- no --> REF2["Refuse: needs human approval (AC12)"]
```

A full round on one PR (AC5 to AC8, AC10, AC12):

```mermaid
sequenceDiagram
  participant Dev as developer
  participant D as devlore
  participant Rev as reviewer
  participant TB as tie-breaker
  participant QA as qa
  Dev->>D: pr open 42
  Rev->>D: review submit 57, findings R1.1 R1.2 R1.3
  Dev->>D: review respond 57, R1.1 fixed, R1.2 disputed, R1.3 declined
  TB->>D: ruling submit 57, R1.2 FIX
  Dev->>D: push fix, review respond 57, R1.2 fixed
  Rev->>D: fixcheck submit 57, R1.1 R1.2 verified
  QA->>D: qa submit 57 pass
  Dev->>D: next 42 says merge
  Dev->>D: pr merge 57
```

## Behavior and acceptance criteria

### `next`

**AC1.** *(unit)*
- GIVEN the Clean pass history ending with the PR merged
- WHEN `next` runs
- THEN it returns `done`

**AC2.** *(unit)*
- GIVEN an issue whose spec approval is stale (body edited after approval)
- WHEN `next` runs
- THEN it returns `blocked` with reason `spec_not_approved` and the current and approved hashes

**AC3.** *(unit)*
- GIVEN `workflow.drift_check: true` and an approved spec with no drift event at its hash
- WHEN `next` runs
- THEN it returns `run-role drift-check`
- AND after `drift submit --verdict major`, it returns `ask-human` with reason `drift`; after `minor`, it moves on

**AC4.** *(unit)*
- GIVEN an approved spec, drift resolved, and no PR
- WHEN `next` runs
- THEN it returns `run-role developer` with mode `build` and the agent from `roles.developer.agent`

**AC5.** *(unit)*
- GIVEN an open PR with no review
- WHEN `next` runs
- THEN it returns `run-role reviewer` with mode `full` and the PR head

**AC6.** *(unit)*
- GIVEN a review round 1 with open findings and no developer response in that round
- WHEN `next` runs
- THEN it returns `run-role developer` with mode `respond`

**AC7.** *(unit)*
- GIVEN a response that disputes R1.2 and no ruling on it
- WHEN `next` runs
- THEN it returns `run-role tie-breaker` for R1.2

**AC8.** *(unit)*
- GIVEN the Typical review history
- WHEN `next` runs after each event
- THEN it returns, in order: reviewer full, developer respond, reviewer fix-check, developer fix, reviewer fix-check, then qa

**AC9.** *(unit)*
- GIVEN the Fix check limit history with `fix_check_limit: 2`
- WHEN `next` runs
- THEN it returns `ask-human` with reason `escalation`, naming the finding and linking its thread
- AND after `escalation resolve`, it returns to the developer

**AC10.** *(unit)*
- GIVEN `workflow.qa: true` and a review approved at head
- WHEN `next` runs, then QA fails, then the fix is pushed and fix-checked
- THEN it returns `run-role qa`, then `run-role developer` mode `fix`, then `run-role qa` at the new head

**AC11.** *(unit)*
- GIVEN `merge.required_checks: [test, lint]` and everything else passing
- WHEN `test` is pending, then failing, then passing
- THEN `next` returns `wait` on `ci`, then `run-role developer` mode `ci`, then the merge decision

**AC12.** *(unit)*
- GIVEN every gate passing on a PR into `main`, whose rule is `merger: human`
- WHEN `next` runs before and after `pr approve 57 --by david` at the current head
- THEN it returns `ask-human` with reason `merge_approval`, then `merge` with merger `human`

### Findings

**AC13.** *(unit)*
- GIVEN finding R1.1 marked `fixed`
- WHEN a fix check at the current head confirms it, or a fix check says it isn't done
- THEN it becomes `verified`, or goes back to `open` and the failed fix check count rises by one

**AC14.** *(contract)*
- GIVEN a review with a blocking finding R1.1 and a nit R1.2
- WHEN the developer tries to decline R1.1, or dispute R1.2
- THEN `review respond` refuses with `only nits can be declined` / `only blocking findings can be disputed`, and writes nothing

### Guards

**AC15.** *(contract)*
- GIVEN an issue in stage `review` with an unresolved blocking finding
- WHEN `devlore stage set 42 awaiting-merge` runs
- THEN it refuses and names the failed guard

### Merge

**AC16.** *(contract)*
- GIVEN each gate in forge.md § Gates failing in turn, with all the others passing
- WHEN `devlore pr merge 57` runs
- THEN it refuses, prints the gate list with that gate marked ✗, exits 1, and the PR stays open

**AC17.** *(unit)*
- GIVEN the merger resolution table below
- WHEN the merger is resolved
- THEN it matches the table's result

  | Branch rule | `allow_agent_when` | Milestone | Issue header | Result |
  | --- | --- | --- | --- | --- |
  | `milestone/*` → agent | `[]` | none | none | agent |
  | `milestone/*` → agent | `[]` | none | `human` | human |
  | `main` → human | `[]` | `agent` | none | human |
  | `main` → human | `[milestone]` | `agent` | none | agent |
  | `main` → human | `[milestone]` | `agent` | `human` | human |

**AC18.** *(contract)*
- GIVEN the Loosening PR scenario
- WHEN `devlore pr merge` runs on it
- THEN the merger is `human`, from the target branch's config, and the output names the target branch as the source

**AC19.** *(contract)*
- GIVEN all gates checked at head `abc`, after which a commit is pushed
- WHEN the merge call reaches the forge
- THEN it fails with `head moved`, and `next` returns a fix check at the new head

### Roles

**AC20.** *(cli)*
- GIVEN each universal role from this stage
- WHEN `devlore role show <role>` runs
- THEN the text ends by telling the agent which `devlore … submit` command to run, and mentions no other way to return a result

### Parity with the `dl-*` suite

**AC21.** *(unit)*
- GIVEN every row of `dl-build-issue`'s routing table, each as a recorded history
- WHEN `next` runs on it
- THEN it returns the action that row prescribes, and the test names the row

## Data scenarios

Each is a recorded event history in `tests/fixtures/histories/`, replayed through the reducer.

- **Clean pass**: approved spec, PR, review with no findings, QA pass, agent merge into `milestone/v1`.
- **Typical review**: 3 findings; R1.1 fixed and verified; R1.2 fixed, fails its first fix check, then verified; R1.3 a nit, declined.
- **Disputed blocker**: R1.1 disputed, tie-breaker rules DROP; R1.2 disputed, rules FIX.
- **Fix check limit**: R1.1 fails two fix checks.
- **Push after approval**: review approved at `abc`, developer pushes `def`.
- **Loosening PR**: a PR into `main` whose branch changes `.devlore/config.yaml` to `merger: agent` for `main`.
- **Human merge on main**: everything passes, `main` needs a human, approval given in chat.

## Out of scope and deferred

- Starting agents: stage 5. Here, roles are run by hand or by a sub-agent following `next`.
- Milestone branches and closing issues after a merge into one: stage 7.
- Presence updates (Orca cards, unread marks): stage 8.

<details>
<summary>Original request</summary>

Stage 4, Build reducer and `next`: finding lifecycle, the guards for each transition, `stage set`, `next --json`, `review submit`, respond, tie-breaker ruling, fix check, QA, drift, `pr approve`, `pr merge` with merge policy read from the target branch. Done when every row of the old `dl-build-issue` routing table is a passing reducer test.

</details>
