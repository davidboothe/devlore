//! `unit` tests for issue #11: `next`, the finding lifecycle, merger
//! resolution, gates and guards, over the recorded histories in
//! `fixtures/histories/`.

mod common;

use common::history::{History, World, describe, expected_sequence, replay};
use devlore_core::build::events::{
    Finding, FindingResponse, FixCheck, FixCheckResult, FixResult, Response, ResponseAction,
    Review, Ruling, RulingKind, Rulings, Severity,
};
use devlore_core::build::merge::{Gate, Refusal, StepOutcome, findings_summary, resolve_merger};
use devlore_core::build::next::{Action, AskReason, BlockReason, Mode, Role, WaitOn};
use devlore_core::build::reduce::FindingStatus;
use devlore_core::build::stage::{Guard, Stage, check_stage};
use devlore_core::build::validate::{
    ONLY_BLOCKING_DISPUTED, ONLY_NITS_DECLINED, parse_findings_file, parse_fix_check_file,
    parse_response_file, validate_findings, validate_fix_check, validate_response,
    validate_rulings,
};
use devlore_core::config::Config;
use devlore_core::config::model::{MergeLevel, Merger};
use serde_json::{Value, json};

const CLEAN_PASS: &str = include_str!("fixtures/histories/clean-pass.json");
const TYPICAL_REVIEW: &str = include_str!("fixtures/histories/typical-review.json");
const DISPUTED_BLOCKER: &str = include_str!("fixtures/histories/disputed-blocker.json");
const FIX_CHECK_LIMIT: &str = include_str!("fixtures/histories/fix-check-limit.json");
const PUSH_AFTER_APPROVAL: &str = include_str!("fixtures/histories/push-after-approval.json");
const LOOSENING_PR: &str = include_str!("fixtures/histories/loosening-pr.json");
const HUMAN_MERGE_ON_MAIN: &str = include_str!("fixtures/histories/human-merge-on-main.json");

const H1: &str = "9c41e07b2f6d0a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293";
const H2: &str = "51a0e2d4c6b8a0f1e3d5c7b9a1f0e2d4c6b8a0f1e3d5c7b9a1f0e2d4c6b8a0f1";

/// The world after the steps up to and including the one labelled `label`.
fn world_at(h: &History, label: &str) -> World {
    let mut world = World::new(h);
    for step in &h.steps {
        world.apply(step);
        if step.get("label").and_then(Value::as_str) == Some(label) {
            return world;
        }
    }
    panic!("{}: no step labelled {label}", h.name);
}

fn run_role(action: &Action) -> &devlore_core::build::next::RunRole {
    match action {
        Action::RunRole(r) => r,
        other => panic!("expected run-role, got {}", other.to_json()),
    }
}

/// Every history replays with its expectations met.
#[test]
fn every_history_replays() {
    for text in [
        CLEAN_PASS,
        TYPICAL_REVIEW,
        DISPUTED_BLOCKER,
        FIX_CHECK_LIMIT,
        PUSH_AFTER_APPROVAL,
        LOOSENING_PR,
        HUMAN_MERGE_ON_MAIN,
    ] {
        let h = History::parse(text);
        let (world, _) = replay(&h);
        assert!(
            world.build().ignored.is_empty(),
            "{}: {:?}",
            h.name,
            world.build().ignored
        );
    }
}

// [#11-AC1]
#[test]
fn clean_pass_ending_merged_is_done() {
    let h = History::parse(CLEAN_PASS);
    let (world, outcomes) = replay(&h);
    assert_eq!(
        world.next().to_json(),
        json!({"action": "done", "issue": 42})
    );
    assert_eq!(outcomes.last().unwrap().stage, Stage::Done);
    // The merge before it was the agent's, into milestone/v1.
    let merge = &outcomes[outcomes.len() - 2].json;
    assert_eq!(merge["action"], "merge");
    assert_eq!(merge["merger"], "agent");
}

// [#11-AC2]
#[test]
fn stale_spec_approval_blocks_with_both_hashes() {
    let h = History::parse(CLEAN_PASS);
    let mut world = world_at(&h, "pr open");
    world.apply(&json!({"forge": {"body_hash": H2}}));
    let action = world.next();
    assert_eq!(
        action.to_json(),
        json!({
            "action": "blocked",
            "issue": 42,
            "reason": "spec_not_approved",
            "current": H2,
            "approved": H1,
        })
    );
    assert_eq!(world.stage(), Stage::Spec);
}

// [#11-AC3]
#[test]
fn drift_check_runs_once_per_hash_and_major_asks_the_human() {
    let h = History::parse(CLEAN_PASS);
    let approved = world_at(&h, "approved");
    let r = run_role(&approved.next()).clone();
    assert_eq!((r.role, r.mode), (Role::DriftCheck, None));
    assert_eq!(r.agent.as_deref(), Some("claude"));
    assert_eq!(approved.stage(), Stage::Ready);

    let mut major = approved.clone();
    major.apply(
        &json!({"comment": {"author": "agent", "kind": "drift", "hash": H1, "verdict": "major"}}),
    );
    let Action::AskHuman(ask) = major.next() else {
        panic!("expected ask-human, got {}", major.next().to_json())
    };
    assert_eq!(ask.reason, AskReason::Drift);
    assert_eq!(ask.link, common::history::ISSUE_URL);
    assert_eq!(major.stage(), Stage::Ready);

    // A human resolves the drift: the build goes on.
    let resolve = major.with_context(|ctx| {
        ctx.build
            .resolution(ctx.fix_check_limit(), ctx.current_hash, "david", None)
            .expect("drift to resolve")
    });
    let mut fields = serde_json::to_value(&resolve).unwrap();
    fields["author"] = json!("david");
    fields["kind"] = json!("escalation");
    major.apply(&json!({ "comment": fields }));
    assert_eq!(describe(&major.next().to_json()), "developer build");

    let mut minor = approved.clone();
    minor.apply(
        &json!({"comment": {"author": "agent", "kind": "drift", "hash": H1, "verdict": "minor"}}),
    );
    assert_eq!(describe(&minor.next().to_json()), "developer build");

    // Drift check off, in the worktree and on the target branch: straight
    // to the build. (Either one turning it on is enough.)
    let mut off = approved.clone();
    off.config.workflow.as_mut().unwrap().drift_check = Some(false);
    assert_eq!(describe(&off.next().to_json()), "drift-check");
    off.policy.workflow.as_mut().unwrap().drift_check = Some(false);
    assert_eq!(describe(&off.next().to_json()), "developer build");
}

// [#11-AC4]
#[test]
fn approved_spec_without_a_pr_builds_with_the_configured_agent() {
    let h = History::parse(CLEAN_PASS);
    let world = world_at(&h, "drift minor");
    assert_eq!(
        world.next().to_json(),
        json!({"action": "run-role", "role": "developer", "mode": "build",
               "agent": "claude", "via": "launcher", "issue": 42})
    );
    assert_eq!(world.stage(), Stage::Building);
    let mut other = world.clone();
    other
        .config
        .roles
        .as_mut()
        .unwrap()
        .get_mut("developer")
        .unwrap()
        .agent = Some("codex".into());
    assert_eq!(run_role(&other.next()).agent.as_deref(), Some("codex"));
}

// [#11-AC5]
#[test]
fn open_pr_without_review_runs_the_full_review_at_the_head() {
    let h = History::parse(CLEAN_PASS);
    let world = world_at(&h, "pr open");
    assert_eq!(
        world.next().to_json(),
        json!({"action": "run-role", "role": "reviewer", "mode": "full", "agent": "codex",
               "via": "launcher", "issue": 42, "pr": 57, "head": "3f2a9c1aa0"})
    );
    assert_eq!(world.stage(), Stage::Review);
}

// [#11-AC6]
#[test]
fn open_findings_without_a_response_go_to_the_developer() {
    let h = History::parse(TYPICAL_REVIEW);
    let world = world_at(&h, "review");
    let r = run_role(&world.next()).clone();
    assert_eq!((r.role, r.mode), (Role::Developer, Some(Mode::Respond)));
    assert_eq!(r.findings, ["R1.1", "R1.2", "R1.3"]);
    assert_eq!(world.stage(), Stage::Fixing);
}

// [#11-AC7]
#[test]
fn disputed_finding_without_a_ruling_goes_to_the_tie_breaker() {
    // Only R1.2 disputed; R1.1 fixed.
    let h = History::parse(DISPUTED_BLOCKER);
    let mut world = world_at(&h, "review");
    world.apply(
        &json!({"comment": {"author": "agent", "kind": "response", "head": "3f2a9c1aa0",
        "responses": [
            {"id": "R1.1", "action": "fixed", "note": "Added the check."},
            {"id": "R1.2", "action": "disputed", "note": "Not reachable."}
        ]}}),
    );
    let r = run_role(&world.next()).clone();
    assert_eq!(r.role, Role::TieBreaker);
    assert_eq!(r.findings, ["R1.2"]);
    // And in the Disputed blocker history, after its rulings: DROP then FIX.
    let (world, _) = replay(&h);
    let b = world.build();
    assert_eq!(b.finding("R1.1").unwrap().status, FindingStatus::Dropped);
    assert_eq!(b.finding("R1.2").unwrap().status, FindingStatus::Verified);
}

// [#11-AC8]
#[test]
fn typical_review_steps_through_review_fixes_and_qa_in_order() {
    let h = History::parse(TYPICAL_REVIEW);
    let (_, outcomes) = replay(&h);
    let sequence = expected_sequence(&h, &outcomes);
    let from = sequence.iter().position(|s| s == "reviewer full").unwrap();
    assert_eq!(
        sequence[from..from + 6],
        [
            "reviewer full",
            "developer respond",
            "reviewer fix-check",
            "developer fix",
            "reviewer fix-check",
            "qa",
        ]
    );
}

// [#11-AC9]
#[test]
fn fix_check_limit_escalates_and_resolving_returns_to_the_developer() {
    let h = History::parse(FIX_CHECK_LIMIT);
    let world = world_at(&h, "fails twice");
    assert_eq!(
        world.next().to_json(),
        json!({
            "action": "ask-human",
            "issue": 42,
            "reason": "escalation",
            "question": "R1.1 failed its fix check twice. Fix it yourself, rule it out, or give the developer direction.",
            "link": "https://github.com/acme/app/pull/57#discussion_r123",
        })
    );
    // One failure isn't enough.
    let once = world_at(&h, "fails once");
    assert_eq!(describe(&once.next().to_json()), "developer fix");

    // The resolution the command would write is the one in the history.
    let built = world.with_context(|ctx| {
        ctx.build
            .resolution(ctx.fix_check_limit(), ctx.current_hash, "david", None)
            .unwrap()
    });
    let resolved = world_at(&h, "resolved");
    let recorded = h
        .steps
        .iter()
        .find(|s| s.get("label").and_then(Value::as_str) == Some("resolved"))
        .unwrap();
    let mut expected = recorded["comment"].clone();
    expected.as_object_mut().unwrap().remove("author");
    expected.as_object_mut().unwrap().remove("kind");
    assert_eq!(serde_json::to_value(&built).unwrap(), expected);
    let r = run_role(&resolved.next()).clone();
    assert_eq!((r.role, r.mode), (Role::Developer, Some(Mode::Fix)));
    assert_eq!(r.findings, ["R1.1"]);

    // A limit of 3, on the target branch and in the worktree, doesn't
    // escalate after two.
    let set_limit = |c: &mut Config, n: i64| {
        c.workflow
            .as_mut()
            .unwrap()
            .review
            .as_mut()
            .unwrap()
            .fix_check_limit = Some(n);
    };
    let mut lenient = world.clone();
    set_limit(&mut lenient.config, 3);
    set_limit(&mut lenient.policy, 3);
    assert_eq!(describe(&lenient.next().to_json()), "developer fix");
}

/// A PR can't raise its own fix check limit: the lower of the worktree's
/// and the target branch's applies.
#[test]
fn a_pr_raising_the_fix_check_limit_does_not_put_off_the_escalation() {
    let h = History::parse(FIX_CHECK_LIMIT);
    let mut world = world_at(&h, "fails twice");
    world
        .config
        .workflow
        .as_mut()
        .unwrap()
        .review
        .as_mut()
        .unwrap()
        .fix_check_limit = Some(5);
    assert_eq!(world.with_context(|ctx| ctx.fix_check_limit()), 2);
    let Action::AskHuman(ask) = world.next() else {
        panic!("expected ask-human, got {}", world.next().to_json())
    };
    assert_eq!(ask.reason, AskReason::Escalation);
    assert!(
        world
            .gates()
            .iter()
            .any(|g| g.gate == Gate::NoOpenEscalation && !g.pass)
    );
}

/// The Clean pass, up to its review approved at `3f2a9c1aa0`.
fn approved_clean_pass() -> World {
    world_at(&History::parse(CLEAN_PASS), "review approved")
}

// [#11-AC10]
#[test]
fn qa_runs_then_failure_goes_to_the_developer_then_qa_at_the_new_head() {
    let mut world = approved_clean_pass();
    let r = run_role(&world.next()).clone();
    assert_eq!((r.role, r.head.as_deref()), (Role::Qa, Some("3f2a9c1aa0")));
    assert_eq!(world.stage(), Stage::Qa);

    world.apply(&json!({"comment": {"author": "agent", "kind": "qa", "head": "3f2a9c1aa0", "verdict": "fail"}}));
    let r = run_role(&world.next()).clone();
    assert_eq!((r.role, r.mode), (Role::Developer, Some(Mode::Fix)));
    assert_eq!(world.stage(), Stage::Fixing);

    world.apply(&json!({"forge": {"head": "3f2a9c1dd0"}}));
    let r = run_role(&world.next()).clone();
    assert_eq!((r.role, r.mode), (Role::Reviewer, Some(Mode::FixCheck)));
    world.apply(
        &json!({"comment": {"author": "reviewer", "kind": "fix_check", "round": 2,
        "head": "3f2a9c1dd0", "results": []}}),
    );
    let r = run_role(&world.next()).clone();
    assert_eq!((r.role, r.head.as_deref()), (Role::Qa, Some("3f2a9c1dd0")));
}

// [#11-AC11]
#[test]
fn required_checks_pending_then_failing_then_passing() {
    let mut world = approved_clean_pass();
    world.config.merge.as_mut().unwrap().required_checks = Some(vec!["test".into(), "lint".into()]);
    world.policy = world.config.clone();
    world.apply(&json!({"comment": {"author": "agent", "kind": "qa", "head": "3f2a9c1aa0", "verdict": "pass"}}));
    world.apply(&json!({"forge": {"checks": {"test": "pending", "lint": "success"}}}));
    assert_eq!(
        world.next().to_json(),
        json!({"action": "wait", "issue": 42, "pr": 57, "on": "ci", "checks": ["test"]})
    );
    assert_eq!(world.stage(), Stage::AwaitingMerge);

    world.apply(&json!({"forge": {"checks": {"test": "failure"}}}));
    let r = run_role(&world.next()).clone();
    assert_eq!((r.role, r.mode), (Role::Developer, Some(Mode::Ci)));
    assert_eq!(r.checks, ["test"]);

    world.apply(&json!({"forge": {"checks": {"test": "success"}}}));
    assert_eq!(
        world.next().to_json(),
        json!({"action": "merge", "issue": 42, "pr": 57, "head": "3f2a9c1aa0",
               "merger": "agent", "method": "squash"})
    );
}

// [#11-AC12]
#[test]
fn human_merger_asks_for_approval_then_merges() {
    let h = History::parse(HUMAN_MERGE_ON_MAIN);
    let before = world_at(&h, "gates pass");
    let Action::AskHuman(ask) = before.next() else {
        panic!()
    };
    assert_eq!(ask.reason, AskReason::MergeApproval);
    assert_eq!(before.stage(), Stage::AwaitingMerge);
    assert!(before.gates().iter().all(|g| g.pass));
    assert_eq!(
        before.merge_decision().refusal(),
        Some(Refusal::NeedsHumanApproval)
    );

    let after = world_at(&h, "approved in chat");
    assert_eq!(
        after.next().to_json(),
        json!({"action": "merge", "issue": 42, "pr": 57, "head": "3f2a9c1aa0",
               "merger": "human", "method": "squash"})
    );
    assert_eq!(after.merge_decision().refusal(), None);

    // An approval at an older head doesn't count once the head moves.
    let mut moved = after.clone();
    moved.apply(
        &json!({"forge": {"head": "3f2a9c1ee0", "checks": {"test": "success", "lint": "success"}}}),
    );
    moved.apply(
        &json!({"comment": {"author": "reviewer", "kind": "fix_check", "round": 2,
        "head": "3f2a9c1ee0", "results": []}}),
    );
    moved.apply(&json!({"comment": {"author": "agent", "kind": "qa", "head": "3f2a9c1ee0", "verdict": "pass"}}));
    let Action::AskHuman(ask) = moved.next() else {
        panic!()
    };
    assert_eq!(ask.reason, AskReason::MergeApproval);
}

#[test]
fn merge_approval_trust_rules() {
    let h = History::parse(HUMAN_MERGE_ON_MAIN);
    let base = world_at(&h, "gates pass");
    let head = "3f2a9c1aa0";
    for (author, extra, counts) in [
        ("agent", json!({"by": "david", "via": "chat"}), true),
        ("david", json!({"by": "david"}), true),
        ("agent", json!({"by": "david"}), false),
        ("reviewer", json!({"by": "david", "via": "chat"}), false),
        ("mallory", json!({"by": "mallory"}), false),
        ("david", json!({"by": "someone"}), false),
    ] {
        let mut w = base.clone();
        let mut comment = json!({"author": author, "kind": "merge_approval", "head": head});
        common::history::merge_json(&mut comment, &extra);
        w.apply(&json!({ "comment": comment }));
        assert_eq!(w.next().name() == "merge", counts, "{author} {extra}");
        if !counts {
            assert_eq!(w.build().ignored.len(), 1, "{author} {extra}");
        }
    }
    // Edited: never counts.
    let mut w = base.clone();
    w.apply(
        &json!({"comment": {"author": "david", "kind": "merge_approval", "head": head,
        "by": "david", "edited": true}}),
    );
    assert_eq!(w.next().name(), "ask-human");
    // A native approval by a human with write access counts.
    let mut w = base.clone();
    w.apply(&json!({"forge": {"native_approval": {"author": "david", "head": head}}}));
    assert_eq!(w.next().name(), "merge");
    let mut w = base;
    w.apply(&json!({"forge": {"native_approval": {"author": "reviewer", "head": head}}}));
    assert_eq!(w.next().name(), "ask-human");
}

/// A chat event from the agent identity may not name an identity as the
/// human.
#[test]
fn a_chat_event_naming_an_identity_as_the_human_does_not_count() {
    let h = History::parse(HUMAN_MERGE_ON_MAIN);
    let base = world_at(&h, "gates pass");
    for by in ["reviewer", "Agent"] {
        let mut w = base.clone();
        w.apply(
            &json!({"comment": {"author": "agent", "kind": "merge_approval",
            "head": "3f2a9c1aa0", "by": by, "via": "chat"}}),
        );
        assert_eq!(w.next().name(), "ask-human", "{by}");
        let ignored = w.build().ignored;
        assert_eq!(ignored.len(), 1);
        assert!(
            ignored[0].reason.contains("a devlore identity"),
            "{ignored:?}"
        );
    }
}

/// `verified` is terminal: a fix check may not report on a verified
/// finding, and the reducer ignores one that does.
#[test]
fn a_fix_check_on_a_verified_finding_is_refused_and_ignored() {
    let h = History::parse(TYPICAL_REVIEW);
    let mut world = world_at(&h, "fix check 1");
    let state = world.build();
    assert_eq!(
        state.finding("R1.1").unwrap().status,
        FindingStatus::Verified
    );
    let fc = FixCheck {
        round: state.next_round,
        head: "h".into(),
        results: vec![FixCheckResult {
            id: "R1.1".into(),
            result: FixResult::NotDone,
            note: "Broke again.".into(),
        }],
        findings: vec![],
        agent: None,
    };
    let text = err_text(validate_fix_check(&fc, &state));
    assert!(
        text.contains("R1.1: it is verified: only fixed findings"),
        "{text}"
    );
    world.apply(
        &json!({"comment": {"author": "reviewer", "kind": "fix_check",
        "round": state.next_round, "head": "h",
        "results": [{"id": "R1.1", "result": "not_done", "note": "Broke again."}]}}),
    );
    let after = world.build();
    assert_eq!(
        after.finding("R1.1").unwrap().status,
        FindingStatus::Verified
    );
    assert_eq!(after.ignored.len(), 1);
}

// [#11-AC13]
#[test]
fn fix_checks_verify_or_reopen_and_count_failures() {
    let h = History::parse(TYPICAL_REVIEW);
    let fixed = world_at(&h, "response").build();
    for id in ["R1.1", "R1.2"] {
        assert_eq!(fixed.finding(id).unwrap().status, FindingStatus::Fixed);
        assert_eq!(fixed.finding(id).unwrap().failed_fix_checks, 0);
    }
    assert_eq!(
        fixed.finding("R1.3").unwrap().status,
        FindingStatus::Declined
    );

    let checked = world_at(&h, "fix check 1").build();
    assert_eq!(
        checked.finding("R1.1").unwrap().status,
        FindingStatus::Verified
    );
    let r12 = checked.finding("R1.2").unwrap();
    assert_eq!(r12.status, FindingStatus::Open);
    assert_eq!(r12.failed_fix_checks, 1);
    assert_eq!(
        r12.fix_check_note.as_deref(),
        Some("Still invalid with zero posts.")
    );

    let done = world_at(&h, "fix check 2").build();
    let r12 = done.finding("R1.2").unwrap();
    assert_eq!(r12.status, FindingStatus::Verified);
    assert_eq!(r12.failed_fix_checks, 1);
    assert_eq!(done.next_round, 4);
    assert_eq!(done.review_approved_at(), Some("3f2a9c1cc0"));
}

#[test]
fn finding_ids_are_never_reused() {
    let h = History::parse(TYPICAL_REVIEW);
    let world = world_at(&h, "fix check 1");
    let state = world.build();
    let reused = vec![Finding {
        id: "R1.1".into(),
        severity: Severity::Nit,
        file: "a.ts".into(),
        line: 1,
        summary: "x".into(),
        body: String::new(),
    }];
    let errors = validate_findings(&reused, 1, &state).unwrap_err();
    assert!(errors[0].message.contains("never reused"), "{errors:?}");
    // New findings in a fix check take its round.
    let fc = FixCheck {
        round: 3,
        head: "h".into(),
        results: vec![],
        findings: vec![Finding {
            id: "R3.1".into(),
            ..reused[0].clone()
        }],
        agent: None,
    };
    // R1.2 is open, not fixed: nothing to check, the new finding is fine.
    assert_eq!(validate_fix_check(&fc, &state), Ok(()));
    let wrong = FixCheck { round: 2, ..fc };
    assert!(validate_fix_check(&wrong, &state).is_err());
}

#[test]
fn response_rules() {
    let h = History::parse(TYPICAL_REVIEW);
    let state = world_at(&h, "review").build();
    let respond = |id: &str, action, note: &str| Response {
        head: "h".into(),
        responses: vec![FindingResponse {
            id: id.into(),
            action,
            note: note.into(),
        }],
        agent: None,
    };
    let err = |r: Response| {
        validate_response(&r, &state)
            .unwrap_err()
            .iter()
            .map(ToString::to_string)
            .collect::<Vec<_>>()
    };
    assert_eq!(
        err(respond("R1.1", ResponseAction::Declined, "no")),
        [format!("R1.1: {ONLY_NITS_DECLINED}")]
    );
    assert_eq!(
        err(respond("R1.3", ResponseAction::Disputed, "no")),
        [format!("R1.3: {ONLY_BLOCKING_DISPUTED}")]
    );
    assert_eq!(
        err(respond("R1.3", ResponseAction::Declined, " ")),
        ["R1.3: a decline needs a reason in `note`"]
    );
    assert_eq!(
        err(respond("R9.9", ResponseAction::Fixed, "")),
        ["R9.9: no such finding on the PR"]
    );
    assert!(validate_response(&respond("R1.1", ResponseAction::Fixed, ""), &state).is_ok());
    assert!(
        validate_response(&respond("R1.3", ResponseAction::Declined, "naming"), &state).is_ok()
    );
    assert!(validate_response(&respond("R1.2", ResponseAction::Disputed, "why"), &state).is_ok());

    // A ruling is final: no second dispute.
    let d = History::parse(DISPUTED_BLOCKER);
    let ruled = world_at(&d, "rulings").build();
    let again = Response {
        head: "h".into(),
        responses: vec![FindingResponse {
            id: "R1.2".into(),
            action: ResponseAction::Disputed,
            note: "still".into(),
        }],
        agent: None,
    };
    assert!(err_text(validate_response(&again, &ruled)).contains("a ruling is final"));
    let rule_again = Rulings {
        rulings: vec![Ruling {
            id: "R1.1".into(),
            ruling: RulingKind::Fix,
            reason: "x".into(),
        }],
        agent: None,
    };
    assert!(err_text(validate_rulings(&rule_again, &ruled)).contains("only disputed findings"));
}

fn err_text(r: Result<(), Vec<devlore_core::build::validate::ValidationError>>) -> String {
    r.unwrap_err()
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}

#[test]
fn invalid_events_do_not_count_and_are_reported() {
    let h = History::parse(TYPICAL_REVIEW);
    let mut world = world_at(&h, "review");
    // Declining a blocking finding through a hand-written event.
    world.apply(
        &json!({"comment": {"author": "agent", "kind": "response", "head": "h",
        "responses": [{"id": "R1.1", "action": "declined", "note": "no"}]}}),
    );
    // A review from a non-identity.
    world.apply(
        &json!({"comment": {"author": "mallory", "kind": "qa", "head": "h", "verdict": "pass"}}),
    );
    let b = world.build();
    assert_eq!(b.finding("R1.1").unwrap().status, FindingStatus::Open);
    assert_eq!(b.ignored.len(), 2);
    assert!(b.ignored[0].reason.contains(ONLY_NITS_DECLINED));
    assert!(b.ignored[1].reason.contains("not a devlore identity"));
}

#[test]
fn submit_files_parse_strictly() {
    let findings = parse_findings_file(
        r#"{"findings":[{"id":"R1.1","severity":"blocking","file":"a.ts","line":3,"summary":"s"}]}"#,
    )
    .unwrap();
    assert_eq!(findings[0].severity, Severity::Blocking);
    for bad in [
        r#"{"findings":[{"id":"R1.1","severity":"major","file":"a.ts","line":3,"summary":"s"}]}"#,
        r#"{"findings":[{"id":"R1.1","severity":"nit","file":"a.ts","line":3,"summary":"s","extra":1}]}"#,
        r#"{"findings":[{"id":"R1.1","severity":"nit","file":"a.ts","summary":"s"}]}"#,
        r#"{"finding":[]}"#,
        r#"[]"#,
        "not json",
    ] {
        assert!(parse_findings_file(bad).is_err(), "{bad}");
    }
    let state = devlore_core::build::BuildState {
        next_round: 1,
        ..Default::default()
    };
    for (file, line, ok) in [
        ("a.ts", 1, true),
        ("/abs.ts", 1, false),
        ("../up.ts", 1, false),
        ("a.ts", 0, false),
        ("", 1, false),
    ] {
        let f = vec![Finding {
            id: "R1.1".into(),
            severity: Severity::Nit,
            file: file.into(),
            line,
            summary: "s".into(),
            body: String::new(),
        }];
        assert_eq!(
            validate_findings(&f, 1, &state).is_ok(),
            ok,
            "{file}:{line}"
        );
    }
    let out_of_order = vec![Finding {
        id: "R1.2".into(),
        severity: Severity::Nit,
        file: "a".into(),
        line: 1,
        summary: "s".into(),
        body: String::new(),
    }];
    assert!(validate_findings(&out_of_order, 1, &state).is_err());
    assert!(
        parse_response_file(r#"{"responses":[{"id":"R1.1","action":"fixed","note":""}]}"#).is_ok()
    );
    let (results, new) =
        parse_fix_check_file(r#"{"results":[{"id":"R1.1","result":"not_done","note":"x"}]}"#)
            .unwrap();
    assert_eq!((results[0].result, new.len()), (FixResult::NotDone, 0));
    assert!(parse_fix_check_file(r#"{"results":[{"id":"R1.1","result":"maybe"}]}"#).is_err());
    let _ = FixCheckResult {
        id: String::new(),
        result: FixResult::Verified,
        note: String::new(),
    };
    let _ = Review::new("h", vec![], None);
}

#[test]
fn push_after_approval_needs_a_fix_check_not_a_new_review() {
    let h = History::parse(PUSH_AFTER_APPROVAL);
    let (_, outcomes) = replay(&h);
    let pushed = outcomes
        .iter()
        .find(|o| o.label.as_deref() == Some("push def"))
        .unwrap();
    assert_eq!(describe(&pushed.json), "reviewer fix-check");
    assert_eq!(pushed.json["head"], "def");
    assert_eq!(pushed.stage, Stage::Review);
}

// ---------------------------------------------------------------------------
// Merger resolution.

fn policy(rule_target: &str, merger: &str, allow: &[&str]) -> Config {
    serde_json::from_value(json!({"merge": {"rules": [
        {"target": rule_target, "merger": merger, "allow_agent_when": allow},
        {"target": "*", "merger": "human"}
    ]}}))
    .unwrap()
}

fn merger(text: &str) -> Option<Merger> {
    devlore_core::build::merge::parse_merger(text)
}

/// Branch rule target, target branch, rule merger, `allow_agent_when`,
/// milestone, issue header, result.
type Row = (
    &'static str,
    &'static str,
    &'static str,
    &'static [&'static str],
    &'static str,
    &'static str,
    &'static str,
);

// [#11-AC17]
#[test]
fn merger_resolution_table() {
    // | Branch rule | allow_agent_when | Milestone | Issue header | Result |
    let table: [Row; 5] = [
        (
            "milestone/*",
            "milestone/v1",
            "agent",
            &[],
            "none",
            "none",
            "agent",
        ),
        (
            "milestone/*",
            "milestone/v1",
            "agent",
            &[],
            "none",
            "human",
            "human",
        ),
        ("main", "main", "human", &[], "agent", "none", "human"),
        (
            "main",
            "main",
            "human",
            &["milestone"],
            "agent",
            "none",
            "agent",
        ),
        (
            "main",
            "main",
            "human",
            &["milestone"],
            "agent",
            "human",
            "human",
        ),
    ];
    for (target, branch, rule_merger, allow, milestone, issue, result) in table {
        let r = resolve_merger(
            &policy(target, rule_merger, allow),
            branch,
            merger(milestone),
            merger(issue),
        );
        assert_eq!(
            r.merger.as_str(),
            result,
            "rule {target} → {rule_merger}, allow {allow:?}, milestone {milestone}, issue {issue}"
        );
        assert_eq!(r.rule.as_ref().unwrap().target, target);
    }
}

#[test]
fn merger_resolution_reports_its_source() {
    let r = resolve_merger(
        &policy("main", "human", &[]),
        "main",
        Some(Merger::Agent),
        None,
    );
    assert_eq!(r.steps[0].level, MergeLevel::Milestone);
    assert_eq!(r.steps[0].outcome, StepOutcome::Ignored);
    assert_eq!(
        r.describe("main"),
        "human (rule `main` in .devlore/config.yaml on main; milestone setting agent ignored: the rule doesn't allow it)"
    );
    let plain = resolve_merger(&policy("main", "human", &[]), "main", None, None);
    assert_eq!(
        plain.describe("main"),
        "human (rule `main` in .devlore/config.yaml on main)"
    );
    // No rule matches: human.
    let none: Config = serde_json::from_value(
        json!({"merge": {"rules": [{"target": "main", "merger": "agent"}]}}),
    )
    .unwrap();
    let r = resolve_merger(&none, "dev", None, None);
    assert_eq!((r.merger, r.rule), (Merger::Human, None));
}

#[test]
fn loosening_pr_uses_the_target_branch_rule() {
    let h = History::parse(LOOSENING_PR);
    let (world, _) = replay(&h);
    let decision = world.merge_decision();
    assert_eq!(decision.merger.merger, Merger::Human);
    assert_eq!(decision.merger.rule.as_ref().unwrap().target, "main");
    assert_eq!(
        decision.merger.describe("main"),
        "human (rule `main` in .devlore/config.yaml on main)"
    );
    assert_eq!(decision.refusal(), Some(Refusal::NeedsHumanApproval));
}

// ---------------------------------------------------------------------------
// Gates.

/// The Human merge on main history at its approval: every gate passes.
fn all_gates_pass() -> World {
    world_at(&History::parse(HUMAN_MERGE_ON_MAIN), "approved in chat")
}

#[test]
fn gates_pass_and_print_as_in_the_visual() {
    let world = all_gates_pass();
    let gates = world.gates();
    assert_eq!(gates.iter().map(|g| g.gate).collect::<Vec<_>>(), Gate::ALL);
    let lines: Vec<&str> = gates.iter().map(|g| g.text.as_str()).collect();
    assert_eq!(
        lines,
        [
            "spec #42 approved at 9c41e07b (current)",
            "review approved at 3f2a9c1",
            "blocking findings: none",
            "QA passed at 3f2a9c1",
            "required checks: test, lint",
            "no open escalation",
            "mergeable",
        ]
    );
    assert!(gates.iter().all(|g| g.pass));
}

/// Breaks one gate.
type Breaker = Box<dyn Fn(&mut World)>;

#[test]
fn each_gate_fails_alone() {
    let failing: Vec<(Gate, Breaker)> = vec![
        (Gate::SpecApproved, Box::new(|w| w.body_hash = H2.into())),
        (
            Gate::ReviewApproved,
            Box::new(|w| {
                // A new head with its QA and checks, but no fix check there.
                w.apply(&json!({"forge": {"head": "3f2a9c1ff0", "checks": {"test": "success", "lint": "success"}}}));
                w.apply(&json!({"comment": {"author": "agent", "kind": "qa", "head": "3f2a9c1ff0", "verdict": "pass"}}));
            }),
        ),
        (
            Gate::Qa,
            Box::new(|w| {
                w.apply(&json!({"comment": {"author": "agent", "kind": "qa", "head": "3f2a9c1aa0", "verdict": "fail"}}))
            }),
        ),
        (
            Gate::RequiredChecks,
            Box::new(|w| w.apply(&json!({"forge": {"checks": {"lint": "failure"}}}))),
        ),
        (
            Gate::NoOpenEscalation,
            Box::new(|w| {
                w.apply(
                    &json!({"comment": {"author": "agent", "kind": "escalation", "action": "open",
                    "question": "Is the export format right?"}}),
                )
            }),
        ),
        (
            Gate::Mergeable,
            Box::new(|w| w.apply(&json!({"forge": {"mergeable": false}}))),
        ),
    ];
    for (gate, break_it) in failing {
        let mut world = all_gates_pass();
        break_it(&mut world);
        let gates = world.gates();
        let failed: Vec<Gate> = gates.iter().filter(|g| !g.pass).map(|g| g.gate).collect();
        assert_eq!(failed, [gate], "{gates:#?}");
        assert_eq!(
            world.merge_decision().refusal(),
            Some(Refusal::GatesFailed(1))
        );
    }
}

#[test]
fn blocking_findings_gate_names_the_finding() {
    let h = History::parse(TYPICAL_REVIEW);
    let world = world_at(&h, "fix check 1");
    let gate = world
        .gates()
        .into_iter()
        .find(|g| g.gate == Gate::BlockingFindings)
        .unwrap();
    assert!(!gate.pass);
    assert_eq!(gate.text, "blocking findings: R1.2 is open");
    assert_eq!(
        findings_summary(&world.build()),
        "1 of 2 blocking findings resolved · merge blocked by R1.2"
    );
    // Head moved after the gates were checked.
    let all = all_gates_pass();
    let moved = all.with_context(|ctx| devlore_core::build::merge::gates(ctx, "0ld0ld0"));
    let mergeable = moved.iter().find(|g| g.gate == Gate::Mergeable).unwrap();
    assert!(!mergeable.pass);
    assert!(
        mergeable.text.starts_with("head moved"),
        "{}",
        mergeable.text
    );
}

// ---------------------------------------------------------------------------
// Stage guards.

#[test]
fn awaiting_merge_with_an_unresolved_blocking_finding_names_the_guard() {
    let h = History::parse(TYPICAL_REVIEW);
    let world = world_at(&h, "fix check 1");
    assert_eq!(world.stage(), Stage::Fixing);
    let failed = world
        .with_context(|ctx| check_stage(Stage::AwaitingMerge, ctx))
        .unwrap_err();
    let names: Vec<Guard> = failed.iter().map(|g| g.guard).collect();
    assert!(names.contains(&Guard::BlockingResolved), "{failed:?}");
    let blocking = failed
        .iter()
        .find(|g| g.guard == Guard::BlockingResolved)
        .unwrap();
    assert_eq!(blocking.detail, "R1.2 is open");
    // Fixing is allowed: there is work to fix.
    assert!(
        world
            .with_context(|ctx| check_stage(Stage::Fixing, ctx))
            .is_ok()
    );
}

#[test]
fn stage_guards_follow_the_diagram() {
    let clean = History::parse(CLEAN_PASS);
    let unapproved = World::new(&clean);
    assert_eq!(unapproved.stage(), Stage::Spec);
    let fail = |w: &World, s: Stage| -> Vec<Guard> {
        w.with_context(|ctx| check_stage(s, ctx))
            .err()
            .unwrap_or_default()
            .iter()
            .map(|g| g.guard)
            .collect()
    };
    assert_eq!(fail(&unapproved, Stage::Ready), [Guard::SpecApproved]);
    assert!(fail(&unapproved, Stage::Spec).is_empty());

    let approved = world_at(&clean, "approved");
    assert!(fail(&approved, Stage::Ready).is_empty());
    assert_eq!(fail(&approved, Stage::Building), [Guard::DriftResolved]);
    let drift = world_at(&clean, "drift minor");
    assert!(fail(&drift, Stage::Building).is_empty());
    assert_eq!(fail(&drift, Stage::Review), [Guard::PrOpen]);

    let review = world_at(&clean, "review approved");
    assert!(fail(&review, Stage::Qa).is_empty());
    assert_eq!(fail(&review, Stage::AwaitingMerge), [Guard::QaPassedAtHead]);
    assert_eq!(fail(&review, Stage::Fixing), [Guard::WorkToFix]);
    let qa = world_at(&clean, "qa pass");
    assert!(fail(&qa, Stage::AwaitingMerge).is_empty());
    // Awaiting merge also needs the required checks and mergeability, as
    // the merge gates do.
    let mut conflicts = qa.clone();
    conflicts.apply(&json!({"forge": {"mergeable": false}}));
    assert_eq!(fail(&conflicts, Stage::AwaitingMerge), [Guard::Mergeable]);
    let mut ci = qa.clone();
    ci.policy.merge.as_mut().unwrap().required_checks = Some(vec!["test".into()]);
    assert_eq!(fail(&ci, Stage::AwaitingMerge), [Guard::RequiredChecksPass]);
    ci.apply(&json!({"forge": {"checks": {"test": "success"}}}));
    assert!(fail(&ci, Stage::AwaitingMerge).is_empty());
    assert_eq!(fail(&qa, Stage::Done), [Guard::Merged]);
    let merged = world_at(&clean, "merged");
    assert!(fail(&merged, Stage::Done).is_empty());
}

#[test]
fn escalation_does_not_change_the_stage() {
    let h = History::parse(FIX_CHECK_LIMIT);
    let world = world_at(&h, "fails twice");
    assert_eq!(world.next().name(), "ask-human");
    assert_eq!(world.stage(), Stage::Fixing);
    let blocked = world
        .with_context(|ctx| check_stage(Stage::Qa, ctx))
        .unwrap_err();
    assert!(blocked.iter().any(|g| g.guard == Guard::NoOpenEscalation));
}

#[test]
fn closed_pr_and_conflicts_block() {
    let mut w = approved_clean_pass();
    w.apply(&json!({"comment": {"author": "agent", "kind": "qa", "head": "3f2a9c1aa0", "verdict": "pass"}}));
    let mut conflicts = w.clone();
    conflicts.apply(&json!({"forge": {"mergeable": false}}));
    let Action::Blocked(b) = conflicts.next() else {
        panic!()
    };
    assert_eq!(b.reason, BlockReason::NotMergeable);
    let mut unknown = w.clone();
    unknown.apply(&json!({"forge": {"mergeable": null}}));
    let Action::Wait(wait) = unknown.next() else {
        panic!()
    };
    assert_eq!(wait.on, WaitOn::Mergeable);
    let mut closed = w;
    closed.apply(&json!({"forge": {"state": "closed"}}));
    let Action::Blocked(b) = closed.next() else {
        panic!()
    };
    assert_eq!(b.reason, BlockReason::PrClosed);
}

#[test]
fn describe_reads_like_the_visual() {
    let h = History::parse(TYPICAL_REVIEW);
    let w = world_at(&h, "response");
    assert_eq!(
        w.next().describe(),
        "reviewer (codex) runs a fix check on R1.1, R1.2"
    );
}

// ---------------------------------------------------------------------------
// Review round 2 of PR #20.

/// The review gate means the reviewer has nothing pending at the head: an
/// unresolved must_fix finding fails the blocking-findings gate alone
/// (#11's `pr merge` Visual).
#[test]
fn a_must_fix_finding_fails_the_blocking_gate_not_the_review_gate() {
    let h = History::parse(DISPUTED_BLOCKER);
    let world = world_at(&h, "rulings");
    let gates = world.with_context(|ctx| {
        let head = ctx.build.last_reviewed_head.clone().unwrap();
        devlore_core::build::merge::gates(ctx, &head)
    });
    let review = gates
        .iter()
        .find(|g| g.gate == Gate::ReviewApproved)
        .unwrap();
    assert!(review.pass, "{}", review.text);
    let blocking = gates
        .iter()
        .find(|g| g.gate == Gate::BlockingFindings)
        .unwrap();
    assert!(!blocking.pass);
    assert_eq!(blocking.text, "blocking findings: R1.2 is must_fix");
    // Nothing else changes for `next`: the developer fixes R1.2.
    assert_eq!(describe(&world.next().to_json()), "developer fix");
}

/// A nit a fix check reopened goes back to the developer.
#[test]
fn a_nit_reopened_by_a_fix_check_goes_back_to_the_developer() {
    let h = History::parse(TYPICAL_REVIEW);
    let mut world = world_at(&h, "review");
    world.apply(&json!({"forge": {"head": "h2"}}));
    world.apply(
        &json!({"comment": {"author": "agent", "kind": "response", "head": "h2",
        "responses": [
            {"id": "R1.1", "action": "fixed", "note": "slug"},
            {"id": "R1.2", "action": "fixed", "note": "zip"},
            {"id": "R1.3", "action": "fixed", "note": "renamed"}]}}),
    );
    world.apply(
        &json!({"comment": {"author": "reviewer", "kind": "fix_check", "round": 2,
        "head": "h2", "results": [
            {"id": "R1.1", "result": "verified"},
            {"id": "R1.2", "result": "verified"},
            {"id": "R1.3", "result": "not_done", "note": "Still `mk`."}]}}),
    );
    assert!(
        world.build().ignored.is_empty(),
        "{:?}",
        world.build().ignored
    );
    let r = run_role(&world.next()).clone();
    assert_eq!((r.role, r.mode), (Role::Developer, Some(Mode::Fix)));
    assert_eq!(r.findings, ["R1.3"]);
}

/// Reviews, fix checks and rulings count only from the reviewer identity.
#[test]
fn reviewer_events_count_only_from_the_reviewer_identity() {
    let h = History::parse(DISPUTED_BLOCKER);
    let mut world = world_at(&h, "disputes");
    world.apply(&json!({"comment": {"author": "agent", "kind": "ruling",
        "rulings": [{"id": "R1.1", "ruling": "drop", "reason": "r"},
                    {"id": "R1.2", "ruling": "fix", "reason": "r"}]}}));
    let b = world.build();
    assert_eq!(b.finding("R1.1").unwrap().status, FindingStatus::Disputed);
    assert!(
        b.ignored
            .iter()
            .any(|i| i.reason.contains("not the reviewer identity")),
        "{:?}",
        b.ignored
    );
    assert_eq!(describe(&world.next().to_json()), "tie-breaker");

    let clean = History::parse(CLEAN_PASS);
    let mut world = world_at(&clean, "pr open");
    world.apply(
        &json!({"comment": {"author": "agent", "kind": "review", "round": 1,
        "verdict": "approved", "head": "3f2a9c1aa0", "findings": []}}),
    );
    assert!(world.build().review.is_none());
    assert_eq!(describe(&world.next().to_json()), "reviewer full");
}

/// An escalation resolution covers only what happened before it: it can't
/// resolve fix check failures, escalations or drift still to come.
#[test]
fn a_resolution_cannot_resolve_future_escalations() {
    let h = History::parse(FIX_CHECK_LIMIT);
    let once = h
        .steps
        .iter()
        .position(|s| s.get("label").and_then(Value::as_str) == Some("fails once"))
        .unwrap();
    let twice = h
        .steps
        .iter()
        .position(|s| s.get("label").and_then(Value::as_str) == Some("fails twice"))
        .unwrap();
    let mut world = world_at(&h, "fails once");
    world.apply(&json!({"comment": {"author": "david", "kind": "escalation",
        "action": "resolve", "by": "david", "findings": {"R1.1": 5},
        "escalations": ["ev_future"], "drift": [H2]}}));
    for step in &h.steps[once + 1..=twice] {
        world.apply(step);
    }
    let b = world.build();
    assert_eq!(b.resolved_findings.get("R1.1"), Some(&1));
    assert!(b.resolved_escalations.is_empty());
    assert!(b.resolved_drift.is_empty());
    let Action::AskHuman(ask) = world.next() else {
        panic!("expected ask-human, got {}", world.next().to_json())
    };
    assert_eq!(ask.reason, AskReason::Escalation);
}

/// Tighten only: a milestone's `human` caps the issue's `agent`, even when
/// the rule lets issues opt in.
#[test]
fn a_milestones_human_caps_the_issues_agent() {
    let p = policy("main", "human", &["milestone", "issue"]);
    let r = resolve_merger(&p, "main", merger("human"), merger("agent"));
    assert_eq!(r.merger, Merger::Human);
    assert_eq!(r.steps[1].outcome, StepOutcome::Ignored);
    // Without the milestone's word, the issue may opt in.
    let r = resolve_merger(&p, "main", None, merger("agent"));
    assert_eq!(r.merger, Merger::Agent);
}

/// Drift is a merge precondition, as in `next`: no drift check at the
/// current spec hash fails the spec gate; unresolved major drift fails the
/// escalation gate. The awaiting-merge guard checks the same.
#[test]
fn drift_fails_the_spec_or_escalation_gate() {
    let fail = |w: &World| -> Vec<(Gate, String)> {
        w.gates()
            .into_iter()
            .filter(|g| !g.pass)
            .map(|g| (g.gate, g.text))
            .collect()
    };
    let guards = |w: &World| -> Vec<Guard> {
        w.with_context(|ctx| check_stage(Stage::AwaitingMerge, ctx))
            .err()
            .unwrap_or_default()
            .iter()
            .map(|g| g.guard)
            .collect()
    };
    let h8 = &H1[..8];
    let pass = all_gates_pass();
    assert!(fail(&pass).is_empty());

    // The drift check record is gone: no drift check at this hash.
    let mut none = World::new(&History::parse(CLEAN_PASS));
    let h = History::parse(CLEAN_PASS);
    for step in &h.steps {
        let is_drift = step
            .get("comment")
            .and_then(|c| c.get("kind"))
            .and_then(Value::as_str)
            == Some("drift");
        if !is_drift {
            none.apply(step);
        }
        if step.get("label").and_then(Value::as_str) == Some("qa pass") {
            break;
        }
    }
    assert_eq!(
        fail(&none),
        [(
            Gate::SpecApproved,
            format!("spec #42 approved at {h8}, but no drift check at {h8}")
        )]
    );
    assert_eq!(guards(&none), [Guard::DriftResolved]);

    // Major drift no human resolved.
    let mut major = pass.clone();
    major.apply(
        &json!({"comment": {"author": "agent", "kind": "drift", "hash": H1, "verdict": "major"}}),
    );
    assert_eq!(
        fail(&major),
        [(
            Gate::NoOpenEscalation,
            format!("open escalation: major drift at {h8} unresolved")
        )]
    );
    assert_eq!(guards(&major), [Guard::DriftResolved]);
}

/// Issue #14: devlore closes issues itself once their PR merges into a
/// milestone branch, so a closed issue whose own PR is still open is work
/// that never landed: blocked, not done. Closed with no open PR is done.
#[test]
fn a_closed_issue_is_done_only_once_its_pr_is_not_open() {
    let h = History::parse(CLEAN_PASS);
    let mut world = world_at(&h, "pr open");
    world.apply(&json!({"forge": {"issue_closed": true}}));
    let action = world.next();
    assert_eq!(action.name(), "blocked", "{}", action.to_json());
    assert_eq!(action.to_json()["reason"], "issue_closed_pr_open");
    assert_eq!(world.stage(), Stage::AwaitingMerge);
    world.apply(&json!({"forge": {"state": "closed"}}));
    assert_eq!(world.next().name(), "done");
    // Closed before any PR: done.
    let mut world = world_at(&h, "pr open");
    world.apply(&json!({"forge": {"state": "merged"}}));
    assert_eq!(world.next().name(), "done");
}
