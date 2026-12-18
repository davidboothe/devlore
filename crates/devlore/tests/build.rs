//! `contract` tests for issue #11's build commands: each command run
//! in-process against the fake forge (`FakeHub`), with the agent and
//! reviewer identities as separate accounts and `david` as the human. The
//! target branch's `.devlore/config.yaml` lives on `main` in the fake.

use std::path::Path;

use devlore::build_cmd::{self, PolicyFn};
use devlore::config_cmd::{self, Failure};
use devlore::content::Source;
use devlore::{InputFile, Output};
use devlore_core::build::events::{DriftVerdict, QaVerdict};
use devlore_core::config::{Config, FileInput, Inputs};
use devlore_core::event::{Event, EventKind};
use devlore_core::hash::body_hash;
use devlore_forge::comment::new_event_id;
use devlore_forge::fake::{FakeForge, FakeHub};
use devlore_forge::{
    Capabilities, CheckState, CheckStatus, Comment, Forge, Issue, IssueQuery, IssueState,
    LabelSpec, LabelsEnsured, MergeMethod, MergeResult, Milestone, MilestoneRef, NewComment,
    NewIssue, NewPr, NewReview, Permission, Pr, PrState, Review, ReviewComment, User,
};
use serde_json::{Map, Value, json};

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../devlore-core/tests/fixtures/spec"
);

const BRANCH: &str = "task/42-export";
const CONFIG: &str = ".devlore/config.yaml";

/// The worktree's config, with `extra` YAML appended.
fn worktree_yaml(extra: &str) -> String {
    format!(
        "\
version: 1
extends: base
forge: {{ kind: github, repo: acme/app }}
identities:
  agent: {{ user: agent }}
  reviewer: {{ user: reviewer }}
roles:
  developer: {{ agent: claude, via: launcher }}
  reviewer: {{ agent: codex, via: launcher }}
  tie-breaker: {{ agent: claude, via: subagent }}
  qa: {{ agent: claude, via: launcher }}
  drift-check: {{ agent: claude, via: subagent }}
{extra}"
    )
}

/// The shared config on `main`: `main` needs a human unless `main_merger`
/// says otherwise.
fn main_yaml(main_merger: &str, extra: &str) -> String {
    format!(
        "\
version: 1
extends: base
identities:
  agent: {{ user: agent }}
  reviewer: {{ user: reviewer }}
workflow: {{ qa: false, drift_check: false }}
merge:
  method: squash
  rules:
    - {{ target: \"milestone/*\", merger: agent }}
    - {{ target: main, merger: {main_merger}, allow_agent_when: [] }}
    - {{ target: \"*\", merger: human }}
{extra}"
    )
}

const QA_OFF: &str = "workflow: { drift_check: false, qa: false }\n";
const QA_ON: &str = "workflow: { drift_check: false, qa: true }\n";

fn resolve(path: &str, text: Option<&str>) -> Config {
    let inputs = Inputs {
        project: text.map(|t| FileInput {
            path: path.into(),
            id: path.into(),
            text: t.into(),
        }),
        ..Inputs::default()
    };
    match config_cmd::resolve_inputs(&inputs, Path::new(FIXTURES), Source::Bundled) {
        Ok(r) => r.config,
        Err(Failure::Rendered(t) | Failure::Message(t)) => panic!("config: {t}"),
        Err(Failure::Silent) => panic!("config failed"),
    }
}

/// The policy resolver: the target branch's file as the project layer.
/// The policy resolver the binary uses, without the personal layers.
fn policy(forge: &dyn Forge, branch: &str, text: Option<&str>) -> Result<Config, Failure> {
    Ok(config_cmd::resolve_for_branch_with(
        Inputs::default(),
        Path::new(FIXTURES),
        Source::Bundled,
        forge,
        branch,
        text,
    )?
    .config)
}

const POLICY: PolicyFn<'static> = &policy;

struct World {
    hub: FakeHub,
    agent: FakeForge,
    reviewer: FakeForge,
    david: FakeForge,
    config: Config,
}

/// A command's result as the terminal shows it.
#[derive(Debug)]
struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run(result: Result<Output, Failure>) -> Run {
    match result {
        Ok(out) => Run {
            code: if out.success { 0 } else { 1 },
            stdout: out.stdout,
            stderr: out.stderr,
        },
        Err(Failure::Message(m)) => Run {
            code: 1,
            stdout: String::new(),
            stderr: format!("error: {m}\n"),
        },
        Err(Failure::Rendered(t)) => Run {
            code: 1,
            stdout: String::new(),
            stderr: format!("{t}\n"),
        },
        Err(Failure::Silent) => Run {
            code: 1,
            stdout: String::new(),
            stderr: String::new(),
        },
    }
}

fn ok(result: Result<Output, Failure>) -> Run {
    let r = run(result);
    assert_eq!(r.code, 0, "command failed: {r:?}");
    r
}

fn file(name: &str, value: &Value) -> InputFile {
    InputFile::new(name, value.to_string())
}

fn notes(text: &str) -> InputFile {
    InputFile::new("notes.md", text)
}

fn world(worktree_extra: &str, main: &str) -> World {
    world_from(&worktree_yaml(worktree_extra), Some(main))
}

/// A world from the worktree's whole config file, and `main`'s (`None`:
/// main has no `.devlore/config.yaml`).
fn world_from(worktree: &str, main: Option<&str>) -> World {
    let hub = FakeHub::new();
    if let Some(main) = main {
        hub.put_file("main", CONFIG, main).unwrap();
    }
    hub.set_permission("david", Permission::Write);
    World {
        agent: hub.login("agent"),
        reviewer: hub.login("reviewer"),
        david: hub.login("david"),
        hub,
        config: resolve(CONFIG, Some(worktree)),
    }
}

/// A finding for a findings or fix check file.
fn finding(id: &str, severity: &str, line: u64, summary: &str) -> Value {
    json!({"id": id, "severity": severity, "file": "app/export.ts", "line": line,
           "summary": summary, "body": format!("{summary}, in detail.")})
}

impl World {
    /// Posts an event comment as `forge`'s account.
    fn post_event(&self, forge: &FakeForge, n: u64, kind: EventKind, fields: Value) {
        let Value::Object(fields) = fields else {
            panic!("fields")
        };
        let mut fields: Map<String, Value> = fields;
        fields.insert("actor".into(), json!(forge.login()));
        let event = Event {
            id: new_event_id(),
            kind,
            fields,
            body: String::new(),
        };
        let comment = NewComment {
            marker: Some(event),
            header: None,
            body: String::new(),
        };
        forge.comment_create(n, &comment).unwrap();
    }

    /// An issue whose spec david approved at its current body.
    fn approved_issue(&self) -> u64 {
        let body = "The spec of Export campaign.";
        let issue = self
            .agent
            .issue_create(&NewIssue {
                title: "Export campaign".into(),
                body: body.into(),
                ..NewIssue::default()
            })
            .unwrap();
        let hash = body_hash(body);
        self.post_event(
            &self.agent,
            issue.number,
            EventKind::ReviewRequest,
            json!({"hash": hash, "round": 1}),
        );
        self.post_event(
            &self.david,
            issue.number,
            EventKind::SpecApproval,
            json!({"hash": hash, "by": "david"}),
        );
        issue.number
    }

    /// An approved issue with its PR open from `BRANCH`: (issue, PR).
    fn with_pr(&self) -> (u64, u64) {
        let n = self.approved_issue();
        self.hub
            .branch_with_commit(BRANCH, "main", "app/export.ts", 100)
            .unwrap();
        ok(build_cmd::pr_open(
            &self.agent,
            &self.config,
            POLICY,
            n,
            BRANCH,
            None,
            None,
        ));
        let pr = build_cmd::gather(&self.agent, &self.config, POLICY, n)
            .unwrap()
            .build
            .pr
            .unwrap()
            .pr;
        (n, pr)
    }

    /// An approved issue, its PR reviewed with no findings: (issue, PR).
    fn approved_pr(&self) -> (u64, u64) {
        let (n, pr) = self.with_pr();
        self.review(pr, json!([]));
        (n, pr)
    }

    fn head(&self, pr: u64) -> String {
        self.agent.pr_get(pr).unwrap().head_sha
    }

    fn review(&self, pr: u64, findings: Value) -> Run {
        ok(build_cmd::review_submit(
            &self.agent,
            &self.reviewer,
            &self.config,
            POLICY,
            pr,
            &self.head(pr),
            &file("f.json", &json!({ "findings": findings })),
        ))
    }

    fn respond(&self, pr: u64, responses: Value) -> Run {
        run(build_cmd::review_respond(
            &self.agent,
            &self.config,
            POLICY,
            pr,
            &file("r.json", &json!({ "responses": responses })),
        ))
    }

    fn rule(&self, pr: u64, rulings: Value) -> Run {
        ok(build_cmd::ruling_submit(
            &self.agent,
            &self.reviewer,
            &self.config,
            POLICY,
            pr,
            &file("rulings.json", &json!({ "rulings": rulings })),
        ))
    }

    fn fix_check(&self, pr: u64, results: Value) -> Run {
        ok(build_cmd::fixcheck_submit(
            &self.agent,
            &self.reviewer,
            &self.config,
            POLICY,
            pr,
            &self.head(pr),
            &file("fc.json", &json!({ "results": results })),
        ))
    }

    fn next_json(&self, n: u64) -> Value {
        let r = ok(build_cmd::next_cmd(
            &self.agent,
            &self.config,
            POLICY,
            n,
            true,
        ));
        serde_json::from_str(&r.stdout).unwrap()
    }

    fn merge(&self, pr: u64) -> Run {
        run(build_cmd::pr_merge(
            &self.agent,
            &self.config,
            POLICY,
            pr,
            None,
        ))
    }

    /// Comments on the issue and the PR, and reviews on the PR.
    fn writes(&self, n: u64, pr: u64) -> (usize, usize, usize) {
        (
            self.agent.comments(n).unwrap().len(),
            self.agent.comments(pr).unwrap().len(),
            self.agent.reviews(pr).unwrap().len(),
        )
    }

    fn stage_labels(&self, n: u64) -> Vec<String> {
        self.agent
            .issue_get(n)
            .unwrap()
            .labels
            .into_iter()
            .filter(|l| l.starts_with("devlore/stage:"))
            .collect()
    }

    fn assert_open_and_unmerged(&self, pr: u64) {
        assert_eq!(self.agent.pr_get(pr).unwrap().state, PrState::Open);
        assert!(self.hub.merges().is_empty(), "{:?}", self.hub.merges());
    }
}

/// The gate lines of a `pr merge` output: (passed, text).
fn gate_lines(stdout: &str) -> Vec<(bool, String)> {
    stdout
        .lines()
        .filter_map(|l| {
            let l = l.strip_prefix("  ")?;
            if let Some(t) = l.strip_prefix("✓ ") {
                Some((true, t.to_string()))
            } else {
                l.strip_prefix("✗ ").map(|t| (false, t.to_string()))
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Findings and responses

// [#11-AC14]
#[test]
fn respond_refuses_declining_a_blocker_or_disputing_a_nit_and_writes_nothing() {
    let w = world(QA_OFF, &main_yaml("human", ""));
    let (n, pr) = w.with_pr();
    w.review(
        pr,
        json!([
            finding("R1.1", "blocking", 42, "Zip entries use title, not slug"),
            finding("R1.2", "nit", 10, "Rename helper"),
        ]),
    );
    let before = w.writes(n, pr);
    let labels = w.stage_labels(n);

    let decline = w.respond(
        pr,
        json!([{"id": "R1.1", "action": "declined", "note": "Out of scope."}]),
    );
    assert_eq!(decline.code, 1);
    assert!(
        decline.stderr.contains("R1.1: only nits can be declined"),
        "{}",
        decline.stderr
    );
    assert!(decline.stderr.contains("nothing was written"));
    assert_eq!(w.writes(n, pr), before);

    let dispute = w.respond(
        pr,
        json!([{"id": "R1.2", "action": "disputed", "note": "It's fine."}]),
    );
    assert_eq!(dispute.code, 1);
    assert!(
        dispute
            .stderr
            .contains("R1.2: only blocking findings can be disputed"),
        "{}",
        dispute.stderr
    );
    assert_eq!(w.writes(n, pr), before);
    assert_eq!(w.stage_labels(n), labels);

    // The right way round is recorded.
    let r = w.respond(
        pr,
        json!([
            {"id": "R1.1", "action": "disputed", "note": "AC4 says otherwise."},
            {"id": "R1.2", "action": "declined", "note": "matches existing naming"},
        ]),
    );
    assert_eq!(r.code, 0, "{r:?}");
    assert_eq!(w.writes(n, pr).1, before.1 + 1);
    let next = w.next_json(n);
    assert_eq!(next["role"], "tie-breaker");
    assert_eq!(next["findings"], json!(["R1.1"]));
}

#[test]
fn submits_refuse_bad_files_before_writing_anything() {
    let w = world(QA_OFF, &main_yaml("human", ""));
    let (n, pr) = w.with_pr();
    let before = w.writes(n, pr);
    let submit = |findings: Value| {
        run(build_cmd::review_submit(
            &w.agent,
            &w.reviewer,
            &w.config,
            POLICY,
            pr,
            &w.head(pr),
            &file("f.json", &findings),
        ))
    };

    // Unknown keys, a bad id, a line of 0, an absolute path.
    let r = submit(
        json!({"findings": [{"id": "R1.1", "severity": "major", "file": "a",
                                        "line": 1, "summary": "s"}]}),
    );
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("f.json was refused"), "{}", r.stderr);
    let r = submit(json!({"findings": [
        finding("R2.1", "blocking", 1, "Wrong round"),
        {"id": "R1.2", "severity": "nit", "file": "/etc/passwd", "line": 0, "summary": "s"},
    ]}));
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("expected R1.1"), "{}", r.stderr);
    assert!(r.stderr.contains("`line` counts from 1"), "{}", r.stderr);
    assert!(
        r.stderr.contains("relative to the repo root"),
        "{}",
        r.stderr
    );
    // A line the diff doesn't have: the forge refuses the inline comment.
    let r = submit(json!({"findings": [finding("R1.1", "blocking", 999, "Off the diff")]}));
    assert_eq!(r.code, 1);
    assert!(r.stderr.contains("nothing was recorded"), "{}", r.stderr);
    assert_eq!(w.writes(n, pr), before);

    // A ruling on a finding that isn't disputed, a fix check on nothing fixed.
    w.review(
        pr,
        json!([finding("R1.1", "blocking", 42, "Zip entries use title")]),
    );
    let before = w.writes(n, pr);
    let r = run(build_cmd::ruling_submit(
        &w.agent,
        &w.reviewer,
        &w.config,
        POLICY,
        pr,
        &file(
            "rulings.json",
            &json!({"rulings": [{"id": "R1.1", "ruling": "FIX", "reason": "AC3."}]}),
        ),
    ));
    assert!(
        r.stderr
            .contains("R1.1: it is open: only disputed findings can be ruled on"),
        "{}",
        r.stderr
    );
    let r = run(build_cmd::fixcheck_submit(
        &w.agent,
        &w.reviewer,
        &w.config,
        POLICY,
        pr,
        &w.head(pr),
        &file(
            "fc.json",
            &json!({"results": [{"id": "R1.1", "result": "verified"}]}),
        ),
    ));
    assert!(
        r.stderr.contains("only fixed findings can be fix-checked"),
        "{}",
        r.stderr
    );
    // A second full review.
    let r = submit(json!({"findings": []}));
    assert!(
        r.stderr.contains("already has its full review"),
        "{}",
        r.stderr
    );
    assert_eq!(w.writes(n, pr), before);
}

#[test]
fn review_submit_posts_an_inline_comment_per_finding_and_next_links_its_thread() {
    let w = world(
        "workflow: { drift_check: false, qa: false, review: { fix_check_limit: 2 } }\n",
        &main_yaml("human", ""),
    );
    let (n, pr) = w.with_pr();
    w.review(
        pr,
        json!([
            finding("R1.1", "blocking", 42, "Zip entries use title, not slug"),
            finding("R1.2", "nit", 10, "Rename helper"),
        ]),
    );
    let reviews = w.agent.reviews(pr).unwrap();
    assert_eq!(reviews.len(), 1);
    assert_eq!(reviews[0].author, "reviewer");
    let bodies: Vec<&str> = reviews[0]
        .comments
        .iter()
        .map(|c| c.body.as_str())
        .collect();
    assert_eq!(
        bodies,
        [
            "**R1.1** (blocking) Zip entries use title, not slug\n\nZip entries use title, not slug, in detail.",
            "**R1.2** (nit) Rename helper\n\nRename helper, in detail.",
        ]
    );
    let thread = reviews[0].comments[0].id;

    // R1.1 fails two fix checks: next asks the human, linking its thread.
    w.respond(
        pr,
        json!([{"id": "R1.1", "action": "fixed", "note": "Uses the slug."},
               {"id": "R1.2", "action": "declined", "note": "matches existing naming"}]),
    );
    for _ in 0..2 {
        w.hub.push_commit(BRANCH).unwrap();
        w.fix_check(
            pr,
            json!([{"id": "R1.1", "result": "not_done", "note": "Still the title."}]),
        );
        let next = w.next_json(n);
        if next["action"] == "run-role" {
            assert_eq!(next["mode"], "fix");
            w.respond(
                pr,
                json!([{"id": "R1.1", "action": "fixed", "note": "Really the slug now."}]),
            );
        }
    }
    let next = w.next_json(n);
    assert_eq!(next["action"], "ask-human");
    assert_eq!(next["reason"], "escalation");
    assert_eq!(
        next["link"],
        format!("https://github.com/acme/app/pull/{pr}#discussion_r{thread}")
    );

    // The human decides in chat: back to the developer.
    let r = ok(build_cmd::escalation_resolve(
        &w.agent,
        &w.config,
        POLICY,
        n,
        "david",
        &notes("Use the slug helper in app/slug.ts."),
    ));
    assert!(
        r.stdout.contains("R1.1 failed its fix check twice"),
        "{}",
        r.stdout
    );
    let next = w.next_json(n);
    assert_eq!(
        (&next["role"], &next["mode"]),
        (&json!("developer"), &json!("fix"))
    );
    // Nothing left to resolve.
    let again = run(build_cmd::escalation_resolve(
        &w.agent,
        &w.config,
        POLICY,
        n,
        "david",
        &notes("Again."),
    ));
    assert!(
        again.stderr.contains("no open escalation"),
        "{}",
        again.stderr
    );
}

// ---------------------------------------------------------------------------
// Guards

// [#11-AC15]
#[test]
fn stage_set_refuses_awaiting_merge_with_an_unresolved_blocker_and_names_the_guard() {
    let w = world(QA_OFF, &main_yaml("human", ""));
    let (n, pr) = w.with_pr();
    w.review(
        pr,
        json!([finding(
            "R1.1",
            "blocking",
            42,
            "Zip entries use title, not slug"
        )]),
    );
    w.respond(
        pr,
        json!([{"id": "R1.1", "action": "fixed", "note": "Uses the slug."}]),
    );
    assert_eq!(w.stage_labels(n), ["devlore/stage:review"]);

    let r = run(build_cmd::stage_set(
        &w.agent,
        &w.config,
        POLICY,
        n,
        "awaiting-merge",
    ));
    assert_eq!(r.code, 1);
    assert!(
        r.stderr
            .contains(&format!("#{n} can't move from review to awaiting-merge")),
        "{}",
        r.stderr
    );
    assert!(
        r.stderr
            .contains("✗ blocking_findings_resolved: R1.1 is fixed"),
        "{}",
        r.stderr
    );
    assert!(r.stderr.contains("the stage was not changed"));
    assert_eq!(w.stage_labels(n), ["devlore/stage:review"]);

    // A stage whose guards pass is set.
    let r = ok(build_cmd::stage_set(
        &w.agent, &w.config, POLICY, n, "fixing",
    ));
    assert!(r.stdout.contains("is now in stage fixing"), "{}", r.stdout);
    assert_eq!(w.stage_labels(n), ["devlore/stage:fixing"]);
    let r = run(build_cmd::stage_set(
        &w.agent, &w.config, POLICY, n, "merged",
    ));
    assert!(r.stderr.contains("no stage named `merged`"), "{}", r.stderr);
}

// ---------------------------------------------------------------------------
// Merge

/// One AC16 case: the PR refuses with exactly the gates in `failing` marked
/// ✗, each line containing its text.
fn assert_refused_on(w: &World, pr: u64, r: &Run, failing: &[&str]) {
    assert_eq!(r.code, 1, "{r:?}");
    let gates = gate_lines(&r.stdout);
    assert_eq!(gates.len(), 7, "{}", r.stdout);
    let failed: Vec<&String> = gates.iter().filter(|(p, _)| !p).map(|(_, t)| t).collect();
    assert_eq!(failed.len(), failing.len(), "{}", r.stdout);
    for (text, want) in failed.iter().zip(failing) {
        assert!(text.contains(want), "{text:?} should contain {want:?}");
    }
    assert!(
        r.stdout.contains(&format!(
            "Refused: {}.",
            if failing.len() == 1 {
                "1 gate failed".to_string()
            } else {
                format!("{} gates failed", failing.len())
            }
        )),
        "{}",
        r.stdout
    );
    w.assert_open_and_unmerged(pr);
}

// [#11-AC16]
#[test]
fn every_gate_failing_in_turn_refuses_the_merge_and_leaves_the_pr_open() {
    // Every gate passing: the merge goes ahead (main lets an agent merge).
    {
        let w = world(QA_OFF, &main_yaml("agent", ""));
        let (_, pr) = w.approved_pr();
        let r = w.merge(pr);
        assert_eq!(r.code, 0, "{r:?}");
        assert!(
            gate_lines(&r.stdout).iter().all(|(p, _)| *p),
            "{}",
            r.stdout
        );
        assert_eq!(w.hub.merges().len(), 1);
    }

    // The spec approval is stale: the body was edited after approval.
    {
        let w = world(QA_OFF, &main_yaml("agent", ""));
        let (n, pr) = w.approved_pr();
        w.agent.issue_edit_body(n, "An edited spec.").unwrap();
        let r = w.merge(pr);
        assert_refused_on(&w, pr, &r, &["but the body is now"]);
        assert!(r.stdout.contains(&format!("✗ spec #{n} approved at")));
    }

    // The review was approved at an older head.
    {
        let w = world(QA_OFF, &main_yaml("agent", ""));
        let (_, pr) = w.approved_pr();
        let old = w.head(pr);
        let new = w.hub.push_commit(BRANCH).unwrap();
        let r = w.merge(pr);
        assert_refused_on(
            &w,
            pr,
            &r,
            &[&format!(
                "review approved at {}, not at {}",
                &old[..7],
                &new[..7]
            )],
        );
    }

    // A blocking finding the tie-breaker ruled FIX: the reviewer has
    // nothing pending, so only the blocking-findings gate fails (#11's
    // Visual).
    {
        let w = world(QA_OFF, &main_yaml("agent", ""));
        let (_, pr) = w.with_pr();
        w.review(
            pr,
            json!([finding(
                "R1.1",
                "blocking",
                88,
                "Empty campaign produces an invalid zip"
            )]),
        );
        w.respond(
            pr,
            json!([{"id": "R1.1", "action": "disputed", "note": "AC4 allows it."}]),
        );
        w.rule(
            pr,
            json!([{"id": "R1.1", "ruling": "FIX", "reason": "AC4 needs a valid zip."}]),
        );
        let r = w.merge(pr);
        assert_refused_on(&w, pr, &r, &["blocking findings: R1.1 is must_fix"]);
    }

    // QA on and not passed at the head.
    {
        let w = world(QA_ON, &main_yaml("agent", ""));
        let (_, pr) = w.approved_pr();
        let head = w.head(pr);
        let r = w.merge(pr);
        assert_refused_on(&w, pr, &r, &[&format!("no QA at {}", &head[..7])]);
        // QA fails, then passes.
        ok(build_cmd::qa_submit(
            &w.agent,
            &w.config,
            POLICY,
            pr,
            &w.head(pr),
            QaVerdict::Fail,
            &notes("The zip doesn't open."),
        ));
        let r = w.merge(pr);
        assert_refused_on(&w, pr, &r, &[&format!("QA failed at {}", &head[..7])]);
    }

    // A required check failing at the head.
    {
        let w = world(
            QA_OFF,
            &main_yaml("agent", "  required_checks: [test, lint]\n"),
        );
        let (_, pr) = w.approved_pr();
        let head = w.head(pr);
        w.hub.set_status(&head, "lint", CheckState::Success);
        w.hub.set_status(&head, "test", CheckState::Failure);
        let r = w.merge(pr);
        assert_refused_on(&w, pr, &r, &["required checks: test failing"]);
    }

    // An open escalation.
    {
        let w = world(QA_OFF, &main_yaml("agent", ""));
        let (n, pr) = w.approved_pr();
        w.post_event(
            &w.agent,
            n,
            EventKind::Escalation,
            json!({"action": "open", "question": "Should the export include drafts?"}),
        );
        let r = w.merge(pr);
        assert_refused_on(
            &w,
            pr,
            &r,
            &["open escalation: Should the export include drafts?"],
        );
    }

    // The target branch turns the drift check on, and there is none at the
    // current spec hash: the spec gate fails.
    {
        let w = world(QA_OFF, &main_yaml("agent", ""));
        let (n, pr) = w.approved_pr();
        let on = main_yaml("agent", "").replace(
            "workflow: { qa: false, drift_check: false }",
            "workflow: { qa: false, drift_check: true }",
        );
        w.hub.put_file("main", CONFIG, &on).unwrap();
        let hash8 = &body_hash(&w.agent.issue_get(n).unwrap().body)[..8];
        let r = w.merge(pr);
        assert_refused_on(&w, pr, &r, &[&format!("but no drift check at {hash8}")]);
    }

    // Major drift no human resolved: the escalation gate fails.
    {
        let w = world(
            "workflow: { drift_check: true, qa: false }\n",
            &main_yaml("agent", ""),
        );
        let n = w.approved_issue();
        let drift = |verdict| {
            ok(build_cmd::drift_submit(
                &w.agent,
                &w.config,
                POLICY,
                n,
                verdict,
                &notes("Checked."),
            ))
        };
        drift(DriftVerdict::Minor);
        w.hub
            .branch_with_commit(BRANCH, "main", "app/export.ts", 100)
            .unwrap();
        ok(build_cmd::pr_open(
            &w.agent, &w.config, POLICY, n, BRANCH, None, None,
        ));
        let pr = n + 1;
        w.review(pr, json!([]));
        drift(DriftVerdict::Major);
        let hash8 = &body_hash(&w.agent.issue_get(n).unwrap().body)[..8];
        let r = w.merge(pr);
        assert_refused_on(
            &w,
            pr,
            &r,
            &[&format!(
                "open escalation: major drift at {hash8} unresolved"
            )],
        );
    }

    // The forge says the PR conflicts.
    {
        let w = world(QA_OFF, &main_yaml("agent", ""));
        let (_, pr) = w.approved_pr();
        w.hub.set_mergeable(pr, Some(false)).unwrap();
        let r = w.merge(pr);
        assert_refused_on(&w, pr, &r, &["not mergeable (conflicts)"]);
    }

    // The head the caller pinned isn't the PR's head.
    {
        let w = world(QA_OFF, &main_yaml("agent", ""));
        let (_, pr) = w.approved_pr();
        let old = w.head(pr);
        let new = w.hub.push_commit(BRANCH).unwrap();
        let r = run(build_cmd::pr_merge(
            &w.agent,
            &w.config,
            POLICY,
            pr,
            Some(&old),
        ));
        assert_refused_on(
            &w,
            pr,
            &r,
            &[&format!(
                "head moved: gates checked at {}, PR is at {}",
                &old[..7],
                &new[..7]
            )],
        );
    }
}

// [#11-AC18]
#[test]
fn a_pr_that_loosens_its_own_merge_rule_still_needs_a_human_from_the_target_branch() {
    // The worktree (the PR's branch) says an agent may merge into main;
    // main says a human must.
    let loosening = "\
workflow: { drift_check: false, qa: false }
merge:
  rules:
    - { target: main, merger: agent }
    - { target: \"*\", merger: human }
";
    let w = world(loosening, &main_yaml("human", ""));
    let (n, pr) = w.with_pr();
    let branch_config = format!(
        "version: 1\nextends: base\nidentities:\n  agent: {{ user: agent }}\n  \
         reviewer: {{ user: reviewer }}\n{loosening}"
    );
    w.hub.put_file(BRANCH, CONFIG, &branch_config).unwrap();
    w.review(pr, json!([]));
    let head = w.head(pr);

    let r = w.merge(pr);
    assert_eq!(r.code, 1, "{r:?}");
    assert!(
        gate_lines(&r.stdout).iter().all(|(p, _)| *p),
        "{}",
        r.stdout
    );
    assert!(
        r.stdout
            .contains("Merger for main: human (rule `main` in .devlore/config.yaml on main)\n"),
        "{}",
        r.stdout
    );
    assert!(
        r.stdout.ends_with(
            "Refused: the merger is human and no human approved the merge at this head.\n"
        ),
        "{}",
        r.stdout
    );
    w.assert_open_and_unmerged(pr);
    assert_eq!(
        w.next_json(n),
        json!({"action": "ask-human", "issue": n, "reason": "merge_approval",
               "question": format!("PR #{pr} into main passes every gate at {} and needs a human to approve the merge: `devlore pr approve {pr} --head {} --by <login>`.", &head[..7], &head[..7]),
               "link": format!("https://github.com/acme/app/pull/{pr}")})
    );

    // The human approves in chat: the agent merges at that head.
    let r = ok(build_cmd::pr_approve(
        &w.agent,
        &w.config,
        POLICY,
        pr,
        &w.head(pr),
        "david",
    ));
    assert!(
        r.stdout.contains("Recorded david's merge approval"),
        "{}",
        r.stdout
    );
    let next = w.next_json(n);
    assert_eq!(next["action"], "merge");
    assert_eq!(next["merger"], "human");
    let r = w.merge(pr);
    assert_eq!(r.code, 0, "{r:?}");
    assert!(
        r.stdout.contains(&format!(
            "Merge approved by david (via chat) at {}",
            &head[..7]
        )),
        "{}",
        r.stdout
    );
    let merges = w.hub.merges();
    assert_eq!(merges.len(), 1);
    assert_eq!(
        (merges[0].head.as_str(), merges[0].by.as_str()),
        (head.as_str(), "agent")
    );
    assert_eq!(merges[0].method, MergeMethod::Squash);
    assert_eq!(w.next_json(n), json!({"action": "done", "issue": n}));
    assert_eq!(w.stage_labels(n), ["devlore/stage:done"]);

    // A devlore identity can't stand in for the human.
    let r = run(build_cmd::pr_approve(
        &w.agent,
        &w.config,
        POLICY,
        pr,
        &w.head(pr),
        "reviewer",
    ));
    assert!(r.stderr.contains("is a devlore identity"), "{}", r.stderr);
}

/// The agent's handle, except that a commit lands on `branch` right before
/// the forge merge call: a push between the gate check and the merge.
struct PushBeforeMerge {
    inner: FakeForge,
    branch: &'static str,
}

impl Forge for PushBeforeMerge {
    fn capabilities(&self) -> Capabilities {
        self.inner.capabilities()
    }
    fn whoami(&self) -> devlore_forge::Result<User> {
        self.inner.whoami()
    }
    fn permission(&self, login: &str) -> devlore_forge::Result<Permission> {
        self.inner.permission(login)
    }
    fn issue_get(&self, n: u64) -> devlore_forge::Result<Issue> {
        self.inner.issue_get(n)
    }
    fn issue_create(&self, new: &NewIssue) -> devlore_forge::Result<Issue> {
        self.inner.issue_create(new)
    }
    fn issue_edit_body(&self, n: u64, body: &str) -> devlore_forge::Result<()> {
        self.inner.issue_edit_body(n, body)
    }
    fn issue_set_state(&self, n: u64, state: IssueState) -> devlore_forge::Result<()> {
        self.inner.issue_set_state(n, state)
    }
    fn issue_labels(&self, n: u64, add: &[&str], remove: &[&str]) -> devlore_forge::Result<()> {
        self.inner.issue_labels(n, add, remove)
    }
    fn issue_list(&self, q: &IssueQuery) -> devlore_forge::Result<Vec<Issue>> {
        self.inner.issue_list(q)
    }
    fn comments(&self, n: u64) -> devlore_forge::Result<Vec<Comment>> {
        self.inner.comments(n)
    }
    fn comment_create(&self, n: u64, comment: &NewComment) -> devlore_forge::Result<Comment> {
        self.inner.comment_create(n, comment)
    }
    fn blockers(&self, n: u64) -> devlore_forge::Result<Vec<u64>> {
        self.inner.blockers(n)
    }
    fn add_blocker(&self, n: u64, blocker: u64) -> devlore_forge::Result<()> {
        self.inner.add_blocker(n, blocker)
    }
    fn remove_blocker(&self, n: u64, blocker: u64) -> devlore_forge::Result<()> {
        self.inner.remove_blocker(n, blocker)
    }
    fn children(&self, parent: u64) -> devlore_forge::Result<Vec<u64>> {
        self.inner.children(parent)
    }
    fn add_child(&self, parent: u64, child: u64) -> devlore_forge::Result<()> {
        self.inner.add_child(parent, child)
    }
    fn milestone_get(&self, m: &MilestoneRef) -> devlore_forge::Result<Milestone> {
        self.inner.milestone_get(m)
    }
    fn milestone_edit(&self, m: &MilestoneRef, description: &str) -> devlore_forge::Result<()> {
        self.inner.milestone_edit(m, description)
    }
    fn pr_get(&self, n: u64) -> devlore_forge::Result<Pr> {
        self.inner.pr_get(n)
    }
    fn pr_create(&self, new: &NewPr) -> devlore_forge::Result<Pr> {
        self.inner.pr_create(new)
    }
    fn pr_edit_body(&self, n: u64, body: &str) -> devlore_forge::Result<()> {
        self.inner.pr_edit_body(n, body)
    }
    fn reviews(&self, n: u64) -> devlore_forge::Result<Vec<Review>> {
        self.inner.reviews(n)
    }
    fn review_submit(&self, n: u64, review: &NewReview) -> devlore_forge::Result<Review> {
        self.inner.review_submit(n, review)
    }
    fn review_reply(
        &self,
        n: u64,
        comment_id: u64,
        reply: &NewComment,
    ) -> devlore_forge::Result<ReviewComment> {
        self.inner.review_reply(n, comment_id, reply)
    }
    fn statuses(&self, sha: &str) -> devlore_forge::Result<Vec<CheckStatus>> {
        self.inner.statuses(sha)
    }
    fn merge(
        &self,
        n: u64,
        method: MergeMethod,
        expected_head: &str,
    ) -> devlore_forge::Result<MergeResult> {
        self.inner.hub().push_commit(self.branch)?;
        self.inner.merge(n, method, expected_head)
    }
    fn file_put(
        &self,
        branch: &str,
        path: &str,
        bytes: &[u8],
        message: &str,
    ) -> devlore_forge::Result<devlore_forge::FileUrl> {
        self.inner.file_put(branch, path, bytes, message)
    }
    fn milestone_list(&self) -> devlore_forge::Result<Vec<Milestone>> {
        self.inner.milestone_list()
    }
    fn pr_list(&self, q: &devlore_forge::PrQuery) -> devlore_forge::Result<Vec<Pr>> {
        self.inner.pr_list(q)
    }
    fn pr_files(&self, n: u64) -> devlore_forge::Result<Vec<String>> {
        self.inner.pr_files(n)
    }
    fn compare(&self, base: &str, head: &str) -> devlore_forge::Result<devlore_forge::Compare> {
        self.inner.compare(base, head)
    }
    fn branch_merge(
        &self,
        base: &str,
        head: &str,
        expected_head: &str,
        message: &str,
    ) -> devlore_forge::Result<devlore_forge::BranchMerge> {
        self.inner.branch_merge(base, head, expected_head, message)
    }
    fn repo_info(&self) -> devlore_forge::Result<devlore_forge::RepoInfo> {
        self.inner.repo_info()
    }
    fn branch_get(&self, name: &str) -> devlore_forge::Result<Option<devlore_forge::BranchInfo>> {
        self.inner.branch_get(name)
    }
    fn branch_create(
        &self,
        name: &str,
        start: &devlore_forge::BranchStart,
    ) -> devlore_forge::Result<devlore_forge::BranchInfo> {
        self.inner.branch_create(name, start)
    }
    fn labels(&self) -> devlore_forge::Result<Vec<LabelSpec>> {
        self.inner.labels()
    }
    fn protection_support(&self) -> devlore_forge::ProtectionSupport {
        self.inner.protection_support()
    }
    fn protection_get(
        &self,
        pattern: &str,
    ) -> devlore_forge::Result<Option<devlore_forge::BranchProtection>> {
        self.inner.protection_get(pattern)
    }
    fn protection_overlaps(&self, pattern: &str) -> devlore_forge::Result<Vec<String>> {
        self.inner.protection_overlaps(pattern)
    }
    fn protection_apply(
        &self,
        rules: &[devlore_forge::BranchProtection],
    ) -> devlore_forge::Result<()> {
        self.inner.protection_apply(rules)
    }
    fn file_get(&self, branch: &str, path: &str) -> devlore_forge::Result<Option<String>> {
        self.inner.file_get(branch, path)
    }
    fn labels_ensure(&self, labels: &[LabelSpec]) -> devlore_forge::Result<LabelsEnsured> {
        self.inner.labels_ensure(labels)
    }
}

// [#11-AC19]
#[test]
fn a_push_between_the_gate_check_and_the_merge_fails_with_head_moved() {
    let w = world(QA_OFF, &main_yaml("agent", ""));
    let (n, pr) = w.approved_pr();
    let abc = w.head(pr);
    assert_eq!(w.next_json(n)["action"], "merge");

    let racing = PushBeforeMerge {
        inner: w.hub.login("agent"),
        branch: BRANCH,
    };
    let r = run(build_cmd::pr_merge(&racing, &w.config, POLICY, pr, None));
    assert_eq!(r.code, 1, "{r:?}");
    // Every gate passed at abc; the forge refused because the head moved.
    assert!(
        r.stdout
            .starts_with(&format!("Gates for PR #{pr} at {}:\n", &abc[..7]))
    );
    assert!(
        gate_lines(&r.stdout).iter().all(|(p, _)| *p),
        "{}",
        r.stdout
    );
    assert!(r.stdout.contains("Refused: head moved"), "{}", r.stdout);
    w.assert_open_and_unmerged(pr);

    let new = w.head(pr);
    assert_ne!(new, abc);
    assert_eq!(
        w.next_json(n),
        json!({"action": "run-role", "role": "reviewer", "mode": "fix-check",
               "agent": "codex", "via": "launcher", "issue": n, "pr": pr, "head": new,
               "last_reviewed_head": abc})
    );
}

// ---------------------------------------------------------------------------
// The whole round

/// The sequence diagram of #11: one PR from open to merged, `next` after
/// each step, and the `findings` table along the way.
#[test]
fn a_full_round_from_pr_open_to_merged() {
    let w = world(
        "workflow: { drift_check: true, qa: true }\n",
        &main_yaml("human", "  required_checks: [test]\n"),
    );
    let n = w.approved_issue();
    let next = w.next_json(n);
    assert_eq!(next["role"], "drift-check");

    // Drift: refused without notes, then minor.
    let r = run(build_cmd::drift_submit(
        &w.agent,
        &w.config,
        POLICY,
        n,
        DriftVerdict::Minor,
        &notes("  "),
    ));
    assert!(r.stderr.contains("notes.md is empty"), "{}", r.stderr);
    ok(build_cmd::drift_submit(
        &w.agent,
        &w.config,
        POLICY,
        n,
        DriftVerdict::Minor,
        &notes("Nothing moved."),
    ));
    assert_eq!(
        w.next_json(n),
        json!({"action": "run-role", "role": "developer", "mode": "build",
               "agent": "claude", "via": "launcher", "issue": n})
    );

    // pr open
    w.hub
        .branch_with_commit(BRANCH, "main", "app/export.ts", 100)
        .unwrap();
    let r = ok(build_cmd::pr_open(
        &w.agent,
        &w.config,
        POLICY,
        n,
        BRANCH,
        None,
        Some(&InputFile::new("pr.md", "Assumed slugs are unique.")),
    ));
    let pr = n + 1;
    assert!(
        r.stdout
            .starts_with(&format!("Opened PR #{pr} from {BRANCH} into main"))
    );
    let body = w.agent.pr_get(pr).unwrap().body;
    assert!(body.starts_with(&format!("Closes #{n}\n")), "{body}");
    assert!(body.ends_with("Assumed slugs are unique."), "{body}");
    let again = run(build_cmd::pr_open(
        &w.agent, &w.config, POLICY, n, BRANCH, None, None,
    ));
    assert!(again.stderr.contains(&format!("#{n} already has PR #{pr}")));
    let head = w.head(pr);
    assert_eq!(w.next_json(n)["mode"], "full");
    assert_eq!(w.stage_labels(n), ["devlore/stage:review"]);

    // review submit: R1.1, R1.2 blocking, R1.3 nit.
    w.review(
        pr,
        json!([
            finding("R1.1", "blocking", 42, "Zip entries use title, not slug"),
            finding(
                "R1.2",
                "blocking",
                88,
                "Empty campaign produces an invalid zip"
            ),
            finding("R1.3", "nit", 10, "Rename helper"),
        ]),
    );
    assert_eq!(w.next_json(n)["mode"], "respond");

    // review respond: R1.1 fixed, R1.2 disputed, R1.3 declined.
    let fix = w.hub.push_commit(BRANCH).unwrap();
    assert_eq!(
        w.respond(
            pr,
            json!([
                {"id": "R1.1", "action": "fixed", "note": "Uses the slug."},
                {"id": "R1.2", "action": "disputed", "note": "AC4 allows an empty zip."},
                {"id": "R1.3", "action": "declined", "note": "matches existing naming"},
            ]),
        )
        .code,
        0
    );
    assert_eq!(w.next_json(n)["role"], "tie-breaker");

    // ruling submit: R1.2 FIX.
    w.rule(
        pr,
        json!([{"id": "R1.2", "ruling": "fix", "reason": "AC4 needs a valid zip."}]),
    );
    let next = w.next_json(n);
    assert_eq!(
        (&next["role"], &next["findings"]),
        (&json!("reviewer"), &json!(["R1.1"]))
    );

    // findings, mid-way.
    let r = ok(build_cmd::findings(&w.agent, &w.config, POLICY, pr));
    assert_eq!(
        r.stdout,
        "\
ID     SEVERITY  STATE      WHERE                      SUMMARY
R1.1   blocking  fixed      app/export.ts:42           Zip entries use title, not slug
R1.2   blocking  must_fix   app/export.ts:88           Empty campaign produces an invalid zip
R1.3   nit       declined   app/export.ts:10           Rename helper  (reason: matches existing naming)
0 of 2 blocking findings resolved · merge blocked by R1.1, R1.2
"
    );

    // fixcheck submit: R1.1 verified; then the developer fixes R1.2.
    w.fix_check(
        pr,
        json!([{"id": "R1.1", "result": "verified", "note": "Slug used."}]),
    );
    let next = w.next_json(n);
    assert_eq!(
        (&next["mode"], &next["findings"]),
        (&json!("fix"), &json!(["R1.2"]))
    );
    let fix2 = w.hub.push_commit(BRANCH).unwrap();
    w.respond(
        pr,
        json!([{"id": "R1.2", "action": "fixed", "note": "Writes the central directory."}]),
    );
    w.fix_check(pr, json!([{"id": "R1.2", "result": "verified"}]));
    assert_ne!(fix, fix2);

    // qa submit
    let next = w.next_json(n);
    assert_eq!((&next["role"], &next["head"]), (&json!("qa"), &json!(fix2)));
    ok(build_cmd::qa_submit(
        &w.agent,
        &w.config,
        POLICY,
        pr,
        &w.head(pr),
        QaVerdict::Pass,
        &notes("Every AC passes."),
    ));

    // CI, then the human's approval, then merge.
    assert_eq!(
        w.next_json(n),
        json!({"action": "wait", "issue": n, "pr": pr, "on": "ci", "checks": ["test"]})
    );
    w.hub.set_status(&fix2, "test", CheckState::Success);
    assert_eq!(w.next_json(n)["reason"], "merge_approval");
    ok(build_cmd::pr_approve(
        &w.agent,
        &w.config,
        POLICY,
        pr,
        &w.head(pr),
        "david",
    ));
    assert_eq!(
        w.next_json(n),
        json!({"action": "merge", "issue": n, "pr": pr, "head": fix2,
               "merger": "human", "method": "squash"})
    );
    let r = w.merge(pr);
    assert_eq!(r.code, 0, "{r:?}");
    assert_eq!(
        r.stdout.lines().take(9).collect::<Vec<_>>().join("\n"),
        format!(
            "\
Gates for PR #{pr} at {short}:
  ✓ spec #{n} approved at {hash} (current)
  ✓ review approved at {short}
  ✓ blocking findings: all 2 verified or dropped
  ✓ QA passed at {short}
  ✓ required checks: test
  ✓ no open escalation
  ✓ mergeable
Merger for main: human (rule `main` in .devlore/config.yaml on main)",
            short = &fix2[..7],
            hash = &body_hash("The spec of Export campaign.")[..8],
        )
    );
    assert_eq!(w.hub.merges()[0].head, fix2);
    assert_eq!(w.next_json(n)["action"], "done");
    let r = ok(build_cmd::findings(&w.agent, &w.config, POLICY, pr));
    assert!(
        r.stdout.ends_with("2 of 2 blocking findings resolved\n"),
        "{}",
        r.stdout
    );
    assert_eq!(head.len(), 40);
}

#[test]
fn next_prints_two_lines_for_people_and_never_writes() {
    let w = world(QA_OFF, &main_yaml("human", ""));
    let (n, pr) = w.with_pr();
    let reviewed = w.head(pr);
    w.review(
        pr,
        json!([
            finding("R1.1", "blocking", 42, "Zip entries use title, not slug"),
            finding(
                "R1.2",
                "blocking",
                88,
                "Empty campaign produces an invalid zip"
            ),
            finding("R1.3", "blocking", 9, "Auth check missing"),
        ]),
    );
    w.hub.push_commit(BRANCH).unwrap();
    w.respond(
        pr,
        json!([
            {"id": "R1.1", "action": "fixed", "note": "Done."},
            {"id": "R1.2", "action": "disputed", "note": "AC4."},
            {"id": "R1.3", "action": "fixed", "note": "Done."},
        ]),
    );
    w.rule(
        pr,
        json!([{"id": "R1.2", "ruling": "drop", "reason": "covered by middleware"}]),
    );
    let head = w.head(pr);
    let before = w.writes(n, pr);
    let labels = w.agent.issue_get(n).unwrap().labels;
    let human = ok(build_cmd::next_cmd(&w.agent, &w.config, POLICY, n, false));
    assert_eq!(
        human.stdout,
        format!(
            "#{n} Export campaign · stage review · PR #{pr} at {}\nNext: reviewer (codex) runs a fix check on R1.1, R1.3\n",
            &head[..7]
        )
    );
    let json1 = ok(build_cmd::next_cmd(&w.agent, &w.config, POLICY, n, true)).stdout;
    let json2 = ok(build_cmd::next_cmd(&w.agent, &w.config, POLICY, n, true)).stdout;
    assert_eq!(json1, json2);
    assert_eq!(
        json1,
        format!(
            "{{ \"action\": \"run-role\", \"role\": \"reviewer\", \"mode\": \"fix-check\", \"agent\": \"codex\", \"via\": \"launcher\", \"issue\": {n}, \"pr\": {pr}, \"head\": \"{head}\", \"last_reviewed_head\": \"{reviewed}\", \"findings\": [\"R1.1\", \"R1.3\"] }}\n"
        )
    );
    assert_eq!(w.writes(n, pr), before);
    assert_eq!(w.agent.issue_get(n).unwrap().labels, labels);

    let r = ok(build_cmd::findings(&w.agent, &w.config, POLICY, pr));
    assert!(
        r.stdout.contains(
            "R1.2   blocking  dropped    app/export.ts:88           Empty campaign produces an invalid zip  (ruling: covered by middleware)\n"
        ),
        "{}",
        r.stdout
    );
    assert!(
        r.stdout
            .ends_with("1 of 3 blocking findings resolved · merge blocked by R1.1, R1.3\n"),
        "{}",
        r.stdout
    );
}

#[test]
fn commands_refuse_a_pr_that_devlore_did_not_open() {
    let w = world(QA_OFF, &main_yaml("human", ""));
    let n = w.approved_issue();
    w.hub
        .branch_with_commit("stray", "main", "app/x.ts", 5)
        .unwrap();
    let stray = w
        .agent
        .pr_create(&NewPr {
            title: "Stray".into(),
            body: format!("Closes #{n}"),
            head: "stray".into(),
            base: "main".into(),
        })
        .unwrap();
    let r = run(build_cmd::findings(
        &w.agent,
        &w.config,
        POLICY,
        stray.number,
    ));
    assert!(r.stderr.contains("has no PR recorded"), "{}", r.stderr);
    let r = run(build_cmd::pr_merge(
        &w.agent,
        &w.config,
        POLICY,
        stray.number,
        None,
    ));
    assert_eq!(r.code, 1);
    assert!(w.hub.merges().is_empty());

    // An unapproved spec can't open a PR.
    let unapproved = w
        .agent
        .issue_create(&NewIssue {
            title: "Draft".into(),
            body: "Not approved.".into(),
            ..NewIssue::default()
        })
        .unwrap()
        .number;
    let r = run(build_cmd::pr_open(
        &w.agent, &w.config, POLICY, unapproved, "stray", None, None,
    ));
    assert!(
        r.stderr.contains("guard `spec_approved` failed"),
        "{}",
        r.stderr
    );
}

// ---------------------------------------------------------------------------
// The target branch judges (ADR 0020)

const IDENTITIES: &str = "identities:\n  agent: { user: agent }\n  reviewer: { user: reviewer }\n";

/// A local preset the target branch's config extends is read from that
/// branch on the forge: a PR editing the preset (or a stale copy on local
/// disk) can't loosen the rules, and a missing preset fails closed.
#[test]
fn local_presets_of_the_target_branch_are_read_from_that_branch() {
    let main = format!("version: 1\nextends: ./presets/house.yaml\n{IDENTITIES}");
    let house_human = "\
extends: base
workflow: { qa: false, drift_check: false }
merge:
  rules:
    - { target: main, merger: human }
";
    let house_agent = house_human.replace("merger: human", "merger: agent");
    let w = world(QA_OFF, &main);
    w.hub
        .put_file("main", ".devlore/presets/house.yaml", house_human)
        .unwrap();
    let (_, pr) = w.approved_pr();
    // The PR's branch loosens the preset: main's copy still rules.
    w.hub
        .put_file(BRANCH, ".devlore/presets/house.yaml", &house_agent)
        .unwrap();
    w.fix_check(pr, json!([]));
    let r = w.merge(pr);
    assert_eq!(r.code, 1, "{r:?}");
    assert!(
        r.stdout
            .contains("Merger for main: human (rule `main` in .devlore/config.yaml on main)"),
        "{}",
        r.stdout
    );
    w.assert_open_and_unmerged(pr);

    // Main loosens it itself: then an agent merges.
    w.hub
        .put_file("main", ".devlore/presets/house.yaml", &house_agent)
        .unwrap();
    let r = w.merge(pr);
    assert!(r.stdout.contains("Merger for main: agent"), "{}", r.stdout);

    // A preset missing on main, or a path leaving the repository: every
    // command refuses, rather than fall back to defaults or the disk.
    for (extends, why) in [
        (
            "./presets/gone.yaml",
            ".devlore/presets/gone.yaml is not on main",
        ),
        ("../../outside.yaml", "leaves the repository"),
    ] {
        let w = world(
            QA_OFF,
            &format!("version: 1\nextends: {extends}\n{IDENTITIES}"),
        );
        let n = w
            .agent
            .issue_create(&NewIssue {
                title: "t".into(),
                body: "b".into(),
                ..NewIssue::default()
            })
            .unwrap()
            .number;
        let r = run(build_cmd::next_cmd(&w.agent, &w.config, POLICY, n, true));
        assert_eq!(r.code, 1, "{r:?}");
        assert!(r.stderr.contains(why), "{}", r.stderr);
    }
}

/// A PR's branch (the worktree) adding an identity doesn't make that
/// account's markers count: identities come from the target branch.
#[test]
fn an_identity_added_by_the_pr_branch_does_not_make_its_markers_count() {
    let worktree = worktree_yaml(QA_ON).replace(
        "  reviewer: { user: reviewer }\n",
        "  reviewer: { user: reviewer }\n  helper: { user: mallory }\n",
    );
    let w = world_from(&worktree, Some(&main_yaml("agent", "")));
    let (n, pr) = w.approved_pr();
    let head = w.head(pr);
    let mallory = w.hub.login("mallory");
    w.post_event(
        &mallory,
        pr,
        EventKind::Qa,
        json!({"head": head, "verdict": "pass"}),
    );
    assert_eq!(w.next_json(n)["role"], "qa");
    let g = build_cmd::gather(&w.agent, &w.config, POLICY, n).unwrap();
    assert!(
        g.build
            .ignored
            .iter()
            .any(|i| i.author == "mallory" && i.reason.contains("not a devlore identity")),
        "{:?}",
        g.build.ignored
    );
    let r = w.merge(pr);
    assert_eq!(r.code, 1);
    assert!(
        r.stdout.contains(&format!("✗ no QA at {}", &head[..7])),
        "{}",
        r.stdout
    );
    w.assert_open_and_unmerged(pr);
}

/// No `.devlore/config.yaml` on the target branch: the commands that
/// compute gates or the merger warn, `next` reports the fallback (JSON
/// and human), and `pr merge` refuses.
#[test]
fn a_target_branch_without_config_warns_and_needs_a_human() {
    let w = world_from(&worktree_yaml(QA_OFF), None);
    let (n, pr) = w.approved_pr();
    let warning = "warning: main has no .devlore/config.yaml: merge rules, required checks and QA \
                   fall back to devlore's defaults";
    let next = ok(build_cmd::next_cmd(&w.agent, &w.config, POLICY, n, true));
    assert!(next.stderr.contains(warning), "{}", next.stderr);
    let json: Value = serde_json::from_str(&next.stdout).unwrap();
    assert_eq!(
        json["warning"],
        "main has no .devlore/config.yaml: judged with this worktree's identities and \
         devlore's default merge policy; `pr merge` refuses until main has one"
    );
    let human = ok(build_cmd::next_cmd(&w.agent, &w.config, POLICY, n, false));
    assert!(
        human
            .stdout
            .lines()
            .nth(2)
            .unwrap()
            .starts_with("Warning: main has no"),
        "{}",
        human.stdout
    );
    let stage = run(build_cmd::stage_set(
        &w.agent, &w.config, POLICY, n, "review",
    ));
    assert!(stage.stderr.contains(warning), "{stage:?}");
    let r = w.merge(pr);
    assert!(r.stderr.contains(warning), "{}", r.stderr);
    assert!(
        r.stdout
            .contains("Merger for main: human (no rule in .devlore/config.yaml on main matches)"),
        "{}",
        r.stdout
    );
    assert_eq!(r.code, 1);
    assert!(
        r.stdout.ends_with(
            "Refused: main has no .devlore/config.yaml (or no such branch), so there is no \
             merge policy to merge by: commit the shared config to main first.\n"
        ),
        "{}",
        r.stdout
    );
    w.assert_open_and_unmerged(pr);
    // Commands that compute no gates don't warn.
    let f = ok(build_cmd::findings(&w.agent, &w.config, POLICY, pr));
    assert!(!f.stderr.contains("warning"), "{}", f.stderr);
}

// ---------------------------------------------------------------------------
// Review round 2 of PR #20.

/// The reviewer, QA and the human act on the head `next` showed them: a
/// push in between refuses each of the four commands, and nothing is
/// written.
#[test]
fn a_push_after_next_refuses_review_fixcheck_qa_and_approve() {
    let w = world(QA_ON, &main_yaml("human", ""));
    let (n, pr) = w.with_pr();
    let attempt = |w: &World, cmd: &str, seen: &str| -> Run {
        match cmd {
            "review" => run(build_cmd::review_submit(
                &w.agent,
                &w.reviewer,
                &w.config,
                POLICY,
                pr,
                seen,
                &file("f.json", &json!({"findings": []})),
            )),
            "fixcheck" => run(build_cmd::fixcheck_submit(
                &w.agent,
                &w.reviewer,
                &w.config,
                POLICY,
                pr,
                seen,
                &file("fc.json", &json!({"results": []})),
            )),
            "qa" => run(build_cmd::qa_submit(
                &w.agent,
                &w.config,
                POLICY,
                pr,
                seen,
                QaVerdict::Pass,
                &notes("All good."),
            )),
            _ => run(build_cmd::pr_approve(
                &w.agent, &w.config, POLICY, pr, seen, "david",
            )),
        }
    };
    let refused_after_push = |w: &World, cmd: &str| {
        let seen = w.next_json(n)["head"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| w.head(pr));
        w.hub.push_commit(BRANCH).unwrap();
        let before = w.writes(n, pr);
        let r = attempt(w, cmd, &seen);
        assert_eq!(r.code, 1, "{cmd}: {r:?}");
        assert!(
            r.stderr.contains("the head moved since you read it"),
            "{cmd}: {}",
            r.stderr
        );
        assert_eq!(w.writes(n, pr), before, "{cmd} wrote");
    };

    // Full review.
    refused_after_push(&w, "review");
    let r = attempt(&w, "review", &w.head(pr)[..7]);
    assert_eq!(r.code, 0, "{r:?}");
    // Fix check (the push after approval needs one).
    refused_after_push(&w, "fixcheck");
    assert_eq!(attempt(&w, "fixcheck", &w.head(pr)).code, 0);
    // QA.
    refused_after_push(&w, "qa");
    assert_eq!(attempt(&w, "fixcheck", &w.head(pr)).code, 0);
    assert_eq!(attempt(&w, "qa", &w.head(pr)).code, 0);
    // The human's approval.
    assert_eq!(w.next_json(n)["reason"], "merge_approval");
    let seen = w.head(pr);
    w.hub.push_commit(BRANCH).unwrap();
    let before = w.writes(n, pr);
    let r = attempt(&w, "approve", &seen);
    assert!(
        r.stderr.contains("the head moved since you read it"),
        "{}",
        r.stderr
    );
    assert_eq!(w.writes(n, pr), before);

    // A --head too short to name a commit.
    let r = attempt(&w, "approve", "abc");
    assert!(
        r.stderr.contains("at least its first 7 hex digits"),
        "{}",
        r.stderr
    );
    let r = run(build_cmd::pr_merge(
        &w.agent,
        &w.config,
        POLICY,
        pr,
        Some("abc"),
    ));
    assert!(
        r.stderr.contains("at least its first 7 hex digits"),
        "{}",
        r.stderr
    );
    assert!(w.hub.merges().is_empty());
}

/// An issue in no milestone targets the default branch: `--base` may only
/// name it.
#[test]
fn pr_open_refuses_a_base_other_than_the_default_branch() {
    let w = world(QA_OFF, &main_yaml("human", ""));
    let n = w.approved_issue();
    w.hub
        .branch_with_commit(BRANCH, "main", "app/export.ts", 10)
        .unwrap();
    w.hub
        .branch_with_commit("milestone/v1", "main", "x.ts", 1)
        .unwrap();
    let before = w.agent.comments(n).unwrap().len();
    let r = run(build_cmd::pr_open(
        &w.agent,
        &w.config,
        POLICY,
        n,
        BRANCH,
        Some("milestone/v1"),
        None,
    ));
    assert_eq!(r.code, 1);
    assert!(
        r.stderr.contains("targets the default branch `main`"),
        "{}",
        r.stderr
    );
    assert_eq!(w.agent.comments(n).unwrap().len(), before);
    ok(build_cmd::pr_open(
        &w.agent,
        &w.config,
        POLICY,
        n,
        BRANCH,
        Some("main"),
        None,
    ));
}

/// QA waits for the blockers, and says which.
#[test]
fn qa_submit_names_the_unresolved_blockers() {
    let w = world(QA_ON, &main_yaml("human", ""));
    let (n, pr) = w.with_pr();
    w.review(
        pr,
        json!([finding(
            "R1.1",
            "blocking",
            42,
            "Zip entries use title, not slug"
        )]),
    );
    let before = w.writes(n, pr);
    let r = run(build_cmd::qa_submit(
        &w.agent,
        &w.config,
        POLICY,
        pr,
        &w.head(pr),
        QaVerdict::Pass,
        &notes("Looks fine."),
    ));
    assert_eq!(r.code, 1);
    assert!(
        r.stderr
            .contains("unresolved blocking findings (R1.1 is open)"),
        "{}",
        r.stderr
    );
    assert_eq!(w.writes(n, pr), before);
}
