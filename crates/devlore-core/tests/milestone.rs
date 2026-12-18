//! `unit` tests for issue #14's pure milestone logic: readiness (AC2),
//! the sequencer's edges and cycles (AC12), and one tick of the runner,
//! with the spec's data scenarios (Three-issue chain, Diamond, Main moves,
//! Conflict on sync).

use std::collections::{BTreeMap, BTreeSet};

use devlore_core::build::inputs::PrState;
use devlore_core::build::next::{
    Action, AskHuman, AskReason, BlockReason, Blocked, Done, MergeAction, Mode, Role, RunRole,
};
use devlore_core::build::stage::Stage;
use devlore_core::config::model::{MergeMethod, Merger};
use devlore_core::milestone::{
    DepsRefusal, Edge, IntegrationVerdict, IssueInput, IssuePr, IssueStatus, LiveRun, MilestonePr,
    PolicyChange, PrBodyRow, PrStatus, Readiness, SequencerStatus, StatusHeader, SyncStatus,
    TickAction, TickInput, check_deps, cycle_text, integration_line, marks, milestone_pr_body,
    readiness, render_status, replace_integration_line, run_key, tick,
};
use devlore_core::spec::reduce::{Comment, Trust};

const BRANCH: &str = "milestone/v1-editor";

fn run_role(role: Role, mode: Option<Mode>, issue: u64) -> RunRole {
    RunRole {
        role,
        mode,
        agent: Some("claude".into()),
        via: None,
        issue,
        pr: None,
        head: None,
        last_reviewed_head: None,
        findings: Vec::new(),
        checks: Vec::new(),
        upstream: None,
        milestone: None,
    }
}

/// An open issue with an approved spec and no PR: `next` asks for the
/// developer's build.
fn ready(n: u64, title: &str, blockers: &[u64]) -> IssueInput {
    IssueInput {
        number: n,
        title: title.into(),
        open: true,
        spec_approved: true,
        spec_hash: format!("{n:08x}aabbccdd"),
        sequenced: true,
        blockers: blockers.to_vec(),
        next: Action::RunRole(run_role(Role::Developer, Some(Mode::Build), n)),
        stage: Stage::Building,
        pr: None,
        live: None,
        requests: Vec::new(),
        task_branch: format!("task/{n}-x"),
    }
}

fn pr(n: u64, state: PrState, files: &[&str]) -> IssuePr {
    IssuePr {
        number: n,
        head: format!("head{n}"),
        head_ref: format!("task/{n}"),
        base: BRANCH.into(),
        state,
        files: files.iter().map(|f| f.to_string()).collect(),
        has_upstream: false,
    }
}

/// An issue whose PR merged into the milestone branch and that devlore
/// closed.
fn closed(n: u64, title: &str, pr_number: u64) -> IssueInput {
    let mut i = ready(n, title, &[]);
    i.open = false;
    i.pr = Some(pr(pr_number, PrState::Merged, &[]));
    i.next = Action::Done(Done { issue: n });
    i.stage = Stage::Done;
    i
}

fn live(role: &str, mode: Option<&str>) -> LiveRun {
    LiveRun {
        role: role.into(),
        mode: mode.map(String::from),
        agent: "codex".into(),
        seconds: Some(180),
        log: "~/.cache/…/42/…-reviewer.log".into(),
        unknown: None,
    }
}

fn input(issues: Vec<IssueInput>, max: usize) -> TickInput {
    TickInput {
        milestone: "v1-editor".into(),
        branch: BRANCH.into(),
        default_branch: "main".into(),
        max_parallel: max,
        behind: 0,
        ahead: 1,
        upstream_head: "mainhead".into(),
        upstream_files: Vec::new(),
        upstream_files_truncated: false,
        sync_by_agent: true,
        issues,
        outside_blockers: BTreeMap::new(),
        other_live: 0,
        runs_unknown: false,
        milestone_pr: None,
        merged_pr: None,
    }
}

fn starts(actions: &[TickAction]) -> Vec<(u64, Role, Option<Mode>)> {
    actions
        .iter()
        .filter_map(|a| match a {
            TickAction::Start(s) => Some((s.worktree, s.action.role, s.action.mode)),
            _ => None,
        })
        .collect()
}

fn status(plan: &devlore_core::milestone::TickPlan, n: u64) -> &IssueStatus {
    &plan.rows.iter().find(|r| r.number == n).unwrap().status
}

/// Three-issue chain: #41 → #42 → #43, each blocked by the one before.
fn chain() -> Vec<IssueInput> {
    vec![
        closed(41, "Campaign list", 55),
        ready(42, "Export campaign", &[41]),
        ready(43, "Import campaign", &[42]),
    ]
}

// [#14-AC2]
#[test]
fn in_the_three_issue_chain_with_41_merged_42_is_ready_and_43_is_blocked_by_42() {
    // Readiness itself: approved spec, sequenced, every blocker done.
    assert_eq!(readiness(true, true, &[(41, true)]), Readiness::Ready);
    assert_eq!(
        readiness(true, true, &[(42, false)]),
        Readiness::BlockedBy(vec![42])
    );
    assert_eq!(
        readiness(false, true, &[(41, true)]),
        Readiness::SpecNotApproved
    );
    assert_eq!(readiness(true, false, &[]), Readiness::Unsequenced);

    // And as a tick sees it: #41 merged and closed, #42 starts, #43 waits.
    let plan = tick(&input(chain(), 2));
    assert_eq!(*status(&plan, 41), IssueStatus::Done);
    assert!(
        matches!(status(&plan, 42), IssueStatus::Starting(r) if r.role == Role::Developer),
        "{plan:#?}"
    );
    assert_eq!(*status(&plan, 43), IssueStatus::Blocked(vec![42]));
    let row = plan.rows.iter().find(|r| r.number == 43).unwrap();
    assert_eq!(
        (row.stage.as_str(), row.blocked_by.as_slice()),
        ("ready", &[42][..])
    );
    assert_eq!(
        starts(&plan.actions),
        [(42, Role::Developer, Some(Mode::Build))]
    );
}

#[test]
fn a_blocker_merged_into_the_milestone_branch_counts_as_done_before_it_closes() {
    let mut issues = chain();
    // #41's PR merged, but devlore hasn't closed it yet.
    issues[0].open = true;
    let plan = tick(&input(issues, 2));
    assert_eq!(*status(&plan, 41), IssueStatus::Closing { pr: 55 });
    assert!(
        plan.actions
            .contains(&TickAction::Close { issue: 41, pr: 55 })
    );
    assert!(matches!(status(&plan, 42), IssueStatus::Starting(_)));
}

#[test]
fn a_blocker_outside_the_milestone_counts_only_when_closed() {
    let mut i = input(vec![ready(42, "Export", &[7])], 2);
    let plan = tick(&i);
    assert_eq!(*status(&plan, 42), IssueStatus::Blocked(vec![7]));
    i.outside_blockers.insert(7, true);
    assert!(matches!(status(&tick(&i), 42), IssueStatus::Starting(_)));
}

// [#14-AC12]
#[test]
fn deps_submit_refuses_a_cycle_through_an_existing_edge_and_adds_nothing() {
    let members: BTreeSet<u64> = [42, 43].into();
    let existing = [Edge {
        issue: 43,
        blocked_by: 42,
    }];
    let proposed = [Edge {
        issue: 42,
        blocked_by: 43,
    }];
    let refusal = check_deps(&members, &existing, &proposed).unwrap_err();
    assert_eq!(refusal, DepsRefusal::Cycle(vec![42, 43, 42]));
    assert_eq!(refusal.message(), "the edges make a cycle: 42 → 43 → 42");
    assert_eq!(cycle_text(&[42, 43, 42]), "42 → 43 → 42");
}

#[test]
fn the_diamonds_edges_are_accepted_and_a_longer_cycle_is_named_in_full() {
    let members: BTreeSet<u64> = [42, 43, 44, 45].into();
    let e = |issue, blocked_by| Edge { issue, blocked_by };
    let diamond = [e(43, 42), e(44, 42), e(45, 43), e(45, 44)];
    assert_eq!(check_deps(&members, &[], &diamond), Ok(diamond.to_vec()));
    // 42 blocked by 45 closes a loop through the diamond.
    let refusal = check_deps(&members, &diamond, &[e(42, 45)]).unwrap_err();
    assert_eq!(refusal, DepsRefusal::Cycle(vec![42, 45, 43, 42]));
}

// ---------------------------------------------------------------------------
// Starting runs, and the cap.

#[test]
fn two_ready_issues_with_a_cap_of_two_both_start_the_role_next_asks_for() {
    let mut a = ready(42, "Export", &[]);
    let mut r = run_role(Role::Reviewer, Some(Mode::FixCheck), 42);
    r.pr = Some(57);
    r.head = Some("head57".into());
    a.next = Action::RunRole(r);
    a.pr = Some(pr(57, PrState::Open, &[]));
    let plan = tick(&input(vec![a, ready(43, "Import", &[])], 2));
    assert_eq!(
        starts(&plan.actions),
        [
            (42, Role::Reviewer, Some(Mode::FixCheck)),
            (43, Role::Developer, Some(Mode::Build))
        ]
    );
    // An issue with a PR runs on its head branch; one without on its task
    // branch made from the milestone branch.
    let s: Vec<(String, String)> = plan
        .actions
        .iter()
        .filter_map(|a| match a {
            TickAction::Start(s) => Some((s.branch.clone(), s.base.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        s,
        [
            ("task/57".to_string(), BRANCH.to_string()),
            ("task/43-x".to_string(), BRANCH.to_string())
        ]
    );
}

#[test]
fn a_third_ready_issue_is_queued_when_the_cap_is_two() {
    let plan = tick(&input(
        vec![
            ready(41, "A", &[]),
            ready(42, "B", &[]),
            ready(43, "C", &[]),
        ],
        2,
    ));
    assert_eq!(starts(&plan.actions).len(), 2);
    assert!(
        matches!(status(&plan, 43), IssueStatus::Queued(_)),
        "{plan:#?}"
    );
    assert_eq!(plan.rows[2].stage, "ready");
}

#[test]
fn live_runs_count_against_the_cap_and_are_left_alone() {
    let mut a = ready(41, "A", &[]);
    a.live = Some(live("developer", Some("build")));
    let plan = tick(&input(vec![a, ready(42, "B", &[]), ready(43, "C", &[])], 2));
    assert_eq!(plan.live, 1);
    assert_eq!(
        starts(&plan.actions),
        [(42, Role::Developer, Some(Mode::Build))]
    );
    assert!(matches!(status(&plan, 41), IssueStatus::Live(_)));
    assert!(matches!(status(&plan, 43), IssueStatus::Queued(_)));
    // A cap already filled starts nothing.
    let mut full = input(vec![ready(42, "B", &[])], 1);
    full.issues[0].live = None;
    let mut other = ready(41, "A", &[]);
    other.live = Some(live("qa", None));
    full.issues.push(other);
    assert!(starts(&tick(&full).actions).is_empty());
}

#[test]
fn a_role_that_ran_twice_for_the_same_situation_waits_on_the_human() {
    let mut a = ready(42, "B", &[]);
    let Action::RunRole(r) = &a.next else {
        unreachable!()
    };
    let key = run_key(r, &format!("spec@{}", a.spec_hash));
    a.requests = vec![key.clone()];
    // One retry...
    assert_eq!(starts(&tick(&input(vec![a.clone()], 2)).actions).len(), 1);
    // ... then no more.
    a.requests.push(key);
    let plan = tick(&input(vec![a], 2));
    assert!(starts(&plan.actions).is_empty());
    assert!(
        matches!(status(&plan, 42), IssueStatus::Human(why) if why.contains("ran twice")),
        "{plan:#?}"
    );
}

#[test]
fn a_resolved_escalation_lets_the_role_next_names_start_again() {
    let mut a = ready(44, "Export settings", &[]);
    a.pr = Some(pr(61, PrState::Open, &[]));
    a.next = Action::AskHuman(AskHuman {
        issue: 44,
        reason: AskReason::Escalation,
        question: "q".into(),
        link: "l".into(),
    });
    let plan = tick(&input(vec![a.clone()], 2));
    assert_eq!(
        *status(&plan, 44),
        IssueStatus::Human("escalation on PR #61".into())
    );
    assert!(starts(&plan.actions).is_empty());
    let row = &plan.rows[0];
    assert_eq!(row.stage, "awaiting-human");

    // The human resolved it: `next` names the developer's fix.
    let mut r = run_role(Role::Developer, Some(Mode::Fix), 44);
    r.pr = Some(61);
    r.head = Some("head61".into());
    a.next = Action::RunRole(r);
    let plan = tick(&input(vec![a], 2));
    let TickAction::Start(s) = &plan.actions[0] else {
        panic!("{plan:#?}")
    };
    assert_eq!(
        (s.action.role, s.action.mode),
        (Role::Developer, Some(Mode::Fix))
    );
    assert_eq!(s.branch, "task/61");
}

// ---------------------------------------------------------------------------
// Merging and closing.

#[test]
fn an_issue_whose_next_is_merge_is_merged_at_its_head() {
    let mut a = ready(42, "Export", &[]);
    a.pr = Some(pr(57, PrState::Open, &[]));
    a.next = Action::Merge(MergeAction {
        issue: 42,
        pr: 57,
        head: "head57".into(),
        merger: Merger::Agent,
        method: MergeMethod::Squash,
    });
    let plan = tick(&input(vec![a], 2));
    assert_eq!(
        plan.actions,
        [TickAction::Merge {
            issue: 42,
            pr: 57,
            head: "head57".into()
        }]
    );
}

#[test]
fn a_pr_that_conflicts_with_its_target_sends_its_developer_to_update() {
    let mut a = ready(42, "Export", &[]);
    a.pr = Some(pr(57, PrState::Open, &[]));
    a.next = Action::Blocked(Blocked {
        issue: 42,
        reason: BlockReason::NotMergeable,
        current: None,
        approved: None,
        pr: Some(57),
    });
    let plan = tick(&input(vec![a], 2));
    let TickAction::Start(s) = &plan.actions[0] else {
        panic!("{plan:#?}")
    };
    assert_eq!(s.action.mode, Some(Mode::Update));
    assert_eq!(s.action.upstream.as_deref(), Some(BRANCH));
}

#[test]
fn a_closed_issue_with_its_pr_still_open_waits_on_the_human() {
    let mut a = ready(42, "Export", &[]);
    a.open = false;
    a.pr = Some(pr(57, PrState::Open, &[]));
    let mut i = input(vec![a], 2);
    let plan = tick(&i);
    assert!(matches!(status(&plan, 42), IssueStatus::Human(w) if w.contains("PR #57")));
    // ... and the milestone PR doesn't open over it.
    assert_eq!(plan.milestone_pr, PrStatus::NotYet);
    i.issues[0].pr = None;
    assert_eq!(tick(&i).milestone_pr, PrStatus::Opening);
}

// ---------------------------------------------------------------------------
// Keeping up with main.

#[test]
fn main_moving_on_files_no_open_pr_touches_is_merged_first_at_the_head_read() {
    let mut a = ready(42, "Export", &[]);
    a.pr = Some(pr(57, PrState::Open, &["app/export.ts"]));
    a.next = Action::Wait(devlore_core::build::next::Wait {
        issue: 42,
        pr: 57,
        on: devlore_core::build::next::WaitOn::Ci,
        checks: vec!["test".into()],
    });
    let mut i = input(vec![a, ready(43, "Import", &[])], 2);
    // Main moves: one commit touching only README.md.
    i.behind = 1;
    i.upstream_files = vec!["README.md".into()];
    let plan = tick(&i);
    assert_eq!(plan.sync, SyncStatus::Merge { behind: 1 });
    assert_eq!(
        plan.actions[0],
        TickAction::SyncUpstream {
            head: "mainhead".into()
        }
    );
    // The open PR is left as it is.
    assert!(matches!(status(&plan, 42), IssueStatus::Waiting(_)));
}

#[test]
fn main_editing_a_file_an_open_pr_edits_holds_the_sync_and_starts_its_developer_in_update() {
    let mut a = ready(42, "Export", &[]);
    a.pr = Some(pr(57, PrState::Open, &["app/export.ts", "app/zip.ts"]));
    // Even with the PR ready to merge, it waits: it would hit the conflict.
    a.next = Action::Merge(MergeAction {
        issue: 42,
        pr: 57,
        head: "head57".into(),
        merger: Merger::Agent,
        method: MergeMethod::Squash,
    });
    let mut i = input(vec![a], 2);
    i.behind = 1;
    i.upstream_files = vec!["app/export.ts".into()];
    let plan = tick(&i);
    assert_eq!(
        plan.sync,
        SyncStatus::Held {
            behind: 1,
            prs: vec![(42, 57)]
        }
    );
    assert!(!plan.actions.iter().any(|a| matches!(
        a,
        TickAction::SyncUpstream { .. } | TickAction::Merge { .. }
    )));
    let TickAction::Start(s) = &plan.actions[0] else {
        panic!("{plan:#?}")
    };
    assert_eq!((s.worktree, s.action.role), (42, Role::Developer));
    assert_eq!(s.action.mode, Some(Mode::Update));
    assert_eq!(s.action.upstream.as_deref(), Some("main"));
    assert_eq!(s.action.head.as_deref(), Some("head57"));
    // Once its head has main's, the sync goes ahead, then the merge.
    i.issues[0].pr.as_mut().unwrap().has_upstream = true;
    let plan = tick(&i);
    assert!(matches!(plan.actions[0], TickAction::SyncUpstream { .. }));
    assert!(matches!(plan.actions[1], TickAction::Merge { .. }));
}

#[test]
fn an_update_for_a_new_main_head_is_a_new_situation() {
    let mut a = ready(42, "Export", &[]);
    a.pr = Some(pr(57, PrState::Open, &["app/export.ts"]));
    let mut i = input(vec![a], 2);
    i.behind = 1;
    i.upstream_files = vec!["app/export.ts".into()];
    let TickAction::Start(s) = tick(&i).actions[0].clone() else {
        panic!()
    };
    i.issues[0].requests = vec![s.key.clone(), s.key.clone()];
    assert!(starts(&tick(&i).actions).is_empty());
    i.upstream_head = "newer".into();
    assert_eq!(starts(&tick(&i).actions).len(), 1);
}

// ---------------------------------------------------------------------------
// The sequencer.

#[test]
fn issues_with_no_edges_wait_for_the_sequencer_which_runs_once_per_set() {
    let mut issues: Vec<IssueInput> = [42, 43, 44, 45]
        .into_iter()
        .map(|n| {
            let mut i = ready(n, "x", &[]);
            i.sequenced = false;
            i
        })
        .collect();
    let plan = tick(&input(issues.clone(), 2));
    assert_eq!(starts(&plan.actions), [(42, Role::Sequencer, None)]);
    let TickAction::Start(s) = &plan.actions[0] else {
        unreachable!()
    };
    assert_eq!(s.action.milestone.as_deref(), Some("v1-editor"));
    assert_eq!(
        plan.sequencer,
        SequencerStatus::Needed {
            issues: vec![42, 43, 44, 45],
            host: 42
        }
    );
    for n in [42, 43, 44, 45] {
        assert_eq!(*status(&plan, n), IssueStatus::Unsequenced);
    }
    // While it runs, nothing else starts for them.
    issues[0].live = Some(live("sequencer", None));
    let plan = tick(&input(issues.clone(), 2));
    assert!(starts(&plan.actions).is_empty());
    // The diamond is recorded: #42 starts; #45 waits on #43 and #44.
    let mut diamond = vec![
        ready(42, "a", &[]),
        ready(43, "b", &[42]),
        ready(44, "c", &[42]),
        ready(45, "d", &[43, 44]),
    ];
    let plan = tick(&input(diamond.clone(), 4));
    assert_eq!(
        starts(&plan.actions),
        [(42, Role::Developer, Some(Mode::Build))]
    );
    assert_eq!(*status(&plan, 45), IssueStatus::Blocked(vec![43, 44]));
    // #42 and #43 merged: #44 runs, #45 still waits on #44.
    diamond[0] = closed(42, "a", 50);
    diamond[1] = closed(43, "b", 51);
    let plan = tick(&input(diamond.clone(), 4));
    assert_eq!(*status(&plan, 45), IssueStatus::Blocked(vec![44]));
    diamond[2] = closed(44, "c", 52);
    let plan = tick(&input(diamond, 4));
    assert_eq!(
        starts(&plan.actions),
        [(45, Role::Developer, Some(Mode::Build))]
    );
}

#[test]
fn a_sequencer_that_ran_twice_without_edges_waits_on_the_human() {
    let mut a = ready(42, "x", &[]);
    a.sequenced = false;
    a.requests = vec!["sequencer:42".into(), "sequencer:42".into()];
    let plan = tick(&input(vec![a], 2));
    assert!(starts(&plan.actions).is_empty());
    assert!(matches!(plan.sequencer, SequencerStatus::Stuck { .. }));
    assert!(matches!(status(&plan, 42), IssueStatus::Human(w) if w.contains("deps submit")));
}

// ---------------------------------------------------------------------------
// The milestone PR.

#[test]
fn every_issue_closed_opens_one_milestone_pr_then_reviews_it() {
    let issues = vec![closed(41, "a", 55), closed(42, "b", 57)];
    let plan = tick(&input(issues.clone(), 2));
    assert_eq!(plan.milestone_pr, PrStatus::Opening);
    assert_eq!(plan.actions, [TickAction::OpenMilestonePr { review: true }]);
    // Once it is open, the next tick opens none and starts the review.
    let mut i = input(issues, 2);
    i.milestone_pr = Some(MilestonePr {
        number: 70,
        head: "mh".into(),
        review: None,
        live: None,
        requests: Vec::new(),
    });
    let plan = tick(&i);
    assert_eq!(
        starts(&plan.actions),
        [(70, Role::IntegrationReviewer, None)]
    );
    assert!(
        !plan
            .actions
            .iter()
            .any(|a| matches!(a, TickAction::OpenMilestonePr { .. }))
    );
    // No slot free: it waits for one, and still opens no PR.
    let mut busy = i.clone();
    busy.max_parallel = 0;
    assert_eq!(tick(&busy).milestone_pr, PrStatus::QueuedReview { pr: 70 });
}

#[test]
fn a_reviewed_milestone_pr_is_never_merged_by_the_runner() {
    let mut i = input(vec![closed(41, "a", 55)], 2);
    i.milestone_pr = Some(MilestonePr {
        number: 70,
        head: "mh".into(),
        review: Some(IntegrationVerdict::Passed),
        live: None,
        requests: Vec::new(),
    });
    for _ in 0..3 {
        let plan = tick(&i);
        assert!(plan.actions.is_empty(), "{plan:#?}");
        assert_eq!(
            plan.milestone_pr,
            PrStatus::WaitingOnHuman {
                pr: 70,
                head: "mh".into()
            }
        );
    }
}

#[test]
fn a_merged_milestone_pr_or_an_empty_branch_opens_nothing() {
    let mut i = input(vec![closed(41, "a", 55)], 2);
    i.merged_pr = Some(70);
    assert_eq!(tick(&i).milestone_pr, PrStatus::Merged { pr: 70 });
    i.merged_pr = None;
    i.ahead = 0;
    assert_eq!(tick(&i).milestone_pr, PrStatus::Empty);
    assert!(tick(&i).actions.is_empty());
}

// ---------------------------------------------------------------------------
// Status, the PR body and events.

#[test]
fn status_reads_like_the_visual() {
    let mut i42 = ready(42, "Export campaign", &[]);
    i42.pr = Some(pr(57, PrState::Open, &[]));
    i42.live = Some(live("reviewer", Some("fix-check")));
    i42.stage = Stage::Review;
    let mut i44 = ready(44, "Export settings", &[]);
    i44.pr = Some(pr(61, PrState::Open, &[]));
    i44.next = Action::AskHuman(AskHuman {
        issue: 44,
        reason: AskReason::Escalation,
        question: "q".into(),
        link: "l".into(),
    });
    let mut i = input(
        vec![
            closed(41, "Campaign list", 55),
            i42,
            ready(43, "Import campaign", &[42]),
            i44,
        ],
        2,
    );
    i.behind = 2;
    let plan = tick(&i);
    let header = StatusHeader {
        milestone: "v1-editor".into(),
        branch: BRANCH.into(),
        default_branch: "main".into(),
        behind: 2,
        merger: "agent".into(),
        runner: "Next tick in 4m".into(),
    };
    let text = render_status(&header, &plan);
    let expected = "\
Milestone v1-editor · branch milestone/v1-editor (2 commits behind main) · merge: agent
ISSUE  TITLE            STAGE           BLOCKED BY  RUN
41     Campaign list    done            -           -
42     Export campaign  review          -           reviewer · fix-check · live 3m  ~/.cache/…/42/…-reviewer.log
43     Import campaign  ready           42          -
44     Export settings  awaiting-human  -           -   (escalation on PR #61)
1 done · 1 in progress · 1 waiting on blockers · 1 waiting on you
Next tick in 4m
";
    assert_eq!(text, expected);
}

#[test]
fn the_milestone_pr_body_lists_each_issue_and_the_review_line() {
    let body = milestone_pr_body(
        "v1-editor",
        "main",
        &[
            PrBodyRow {
                issue: 41,
                spec_hash: "1a2b3c4dffff".into(),
                pr: Some(55),
                qa: "passed".into(),
            },
            PrBodyRow {
                issue: 42,
                spec_hash: "9c41e07b0000".into(),
                pr: Some(57),
                qa: "passed".into(),
            },
        ],
        &integration_line(Some("codex"), "pending"),
        &PolicyChange::None,
    );
    assert_eq!(
        body,
        "Milestone v1-editor into main\n\n\
         | Issue | Spec hash | PR | QA |\n\
         | --- | --- | --- | --- |\n\
         | #41 | 1a2b3c4d | #55 | passed |\n\
         | #42 | 9c41e07b | #57 | passed |\n\n\
         Integration review: integration-reviewer · codex · pending\n"
    );
    let after = replace_integration_line(&body, &integration_line(Some("codex"), "passed at abc"));
    assert!(after.contains("integration-reviewer · codex · passed at abc\n"));
    assert!(!after.contains("pending"));
}

#[test]
fn milestone_events_count_only_from_their_identity_and_unedited() {
    let trust = Trust::new(["agent", "reviewer"], Some("agent")).with_reviewer(Some("reviewer"));
    let c = |author: &str, body: &str, edited: bool| Comment {
        id: 1,
        author: author.into(),
        body: body.into(),
        edited,
    };
    let seq = "<!-- devlore:v1 {\"id\":\"ev_1\",\"kind\":\"sequence\",\"milestone\":1,\"issues\":[42],\"edges\":[]} -->";
    let req = "<!-- devlore:v1 {\"id\":\"ev_2\",\"kind\":\"run_request\",\"role\":\"developer\",\"key\":\"k\"} -->";
    let rev = "<!-- devlore:v1 {\"id\":\"ev_3\",\"kind\":\"integration_review\",\"head\":\"h\",\"verdict\":\"passed\"} -->";
    let m = marks(
        &[
            c("mallory", seq, false),
            c("agent", req, true),
            c("agent", rev, false),
        ],
        &trust,
    );
    assert!(!m.sequenced_in(1) && m.requests.is_empty() && m.reviews.is_empty());
    let m = marks(
        &[
            c("agent", seq, false),
            c("agent", req, false),
            c("reviewer", rev, false),
        ],
        &trust,
    );
    assert!(m.sequenced_in(1));
    // Sequenced in milestone 1, not in another one it moves to.
    assert!(!m.sequenced_in(2));
    assert_eq!(m.requests, ["k"]);
    assert_eq!(m.review_at("h"), Some(IntegrationVerdict::Passed));
    assert_eq!(m.review_at("other"), None);
}

#[test]
fn the_runner_merges_main_into_the_milestone_branch_only_when_its_merger_is_agent() {
    let mut i = input(vec![ready(42, "Export", &[])], 2);
    i.behind = 1;
    i.upstream_files = vec!["README.md".into()];
    i.sync_by_agent = false;
    let plan = tick(&i);
    assert_eq!(plan.sync, SyncStatus::NeedsHuman { behind: 1 });
    assert!(
        !plan
            .actions
            .iter()
            .any(|a| matches!(a, TickAction::SyncUpstream { .. }))
    );
}

#[test]
fn runs_of_closed_and_unreadable_issues_count_against_the_cap() {
    // A closed issue whose run is still live.
    let mut done = closed(41, "a", 55);
    done.live = Some(live("developer", Some("fix")));
    let mut i = input(vec![done, ready(42, "b", &[]), ready(43, "c", &[])], 2);
    let plan = tick(&i);
    assert_eq!(plan.live, 1);
    assert_eq!(
        starts(&plan.actions),
        [(42, Role::Developer, Some(Mode::Build))]
    );
    assert!(matches!(status(&plan, 43), IssueStatus::Queued(_)));
    // And one in the worktree of an issue that couldn't be read.
    i.other_live = 1;
    let plan = tick(&i);
    assert_eq!(plan.live, 2);
    assert!(starts(&plan.actions).is_empty());
    // A worktree whose run can't be checked: nothing starts.
    i.other_live = 0;
    i.issues[0].live = None;
    i.runs_unknown = true;
    let plan = tick(&i);
    assert!(starts(&plan.actions).is_empty(), "{plan:#?}");
    assert!(matches!(status(&plan, 42), IssueStatus::Queued(_)));
}

#[test]
fn a_cut_short_list_of_mains_files_holds_the_sync_for_every_open_pr() {
    let mut a = ready(42, "Export", &[]);
    a.pr = Some(pr(57, PrState::Open, &["app/export.ts"]));
    let mut i = input(vec![a], 2);
    i.behind = 900;
    i.upstream_files = vec!["README.md".into()];
    i.upstream_files_truncated = true;
    let plan = tick(&i);
    assert!(matches!(plan.sync, SyncStatus::Held { .. }), "{plan:#?}");
}

#[test]
fn a_milestone_pr_with_open_fix_issues_waits_for_them_before_its_review() {
    let mut i = input(
        vec![
            closed(41, "a", 55),
            ready(46, "Fix: one export helper", &[]),
        ],
        2,
    );
    i.milestone_pr = Some(MilestonePr {
        number: 70,
        head: "new".into(),
        review: None,
        live: None,
        requests: Vec::new(),
    });
    let plan = tick(&i);
    assert_eq!(plan.milestone_pr, PrStatus::WaitingOnIssues { pr: 70 });
    assert_eq!(
        starts(&plan.actions),
        [(46, Role::Developer, Some(Mode::Build))]
    );
}

#[test]
fn a_milestone_pr_of_a_milestone_with_no_issues_waits_on_the_human() {
    let mut i = input(Vec::new(), 2);
    i.milestone_pr = Some(MilestonePr {
        number: 70,
        head: "h".into(),
        review: None,
        live: None,
        requests: Vec::new(),
    });
    let plan = tick(&i);
    assert_eq!(plan.milestone_pr, PrStatus::NoIssues { pr: 70 });
    assert!(plan.actions.is_empty());
    let line = devlore_core::milestone::pr_line(&plan.milestone_pr, "main").unwrap();
    assert!(
        line.contains("has no issues") && line.contains("waiting on you"),
        "{line}"
    );
}

#[test]
fn the_runner_merges_and_closes_only_prs_into_the_milestone_branch() {
    // A PR into main whose `next` is merge: not the runner's to merge.
    let mut a = ready(42, "Export", &[]);
    let mut p = pr(57, PrState::Open, &[]);
    p.base = "main".into();
    a.pr = Some(p);
    a.next = Action::Merge(MergeAction {
        issue: 42,
        pr: 57,
        head: "head57".into(),
        merger: Merger::Human,
        method: MergeMethod::Squash,
    });
    // A PR that merged into main while its issue is open: not the runner's
    // to close.
    let mut b = ready(43, "Import", &[]);
    let mut q = pr(58, PrState::Merged, &[]);
    q.base = "main".into();
    b.pr = Some(q);
    b.next = Action::Done(Done { issue: 43 });
    let plan = tick(&input(vec![a, b], 2));
    assert!(plan.actions.is_empty(), "{plan:#?}");
    assert!(matches!(status(&plan, 42), IssueStatus::Human(w) if w.contains("targets `main`")));
    assert!(matches!(status(&plan, 43), IssueStatus::Human(w) if w.contains("merged into `main`")));
}

#[test]
fn the_milestone_pr_body_flags_changes_to_devlores_own_files() {
    let rows = [PrBodyRow {
        issue: 41,
        spec_hash: "1a2b3c4dffff".into(),
        pr: Some(55),
        qa: "passed".into(),
    }];
    let files = vec!["app/x.ts".to_string(), ".devlore/config.yaml".to_string()];
    let change = PolicyChange::of(&files, false);
    assert_eq!(
        change,
        PolicyChange::Changed(vec![".devlore/config.yaml".into()])
    );
    let body = milestone_pr_body("v1-editor", "main", &rows, "Integration review: x", &change);
    assert!(
        body.starts_with(
            "Milestone v1-editor into main\n\n**Policy change:** this milestone changes \
             `.devlore/config.yaml`."
        ),
        "{body}"
    );
    assert_eq!(
        PolicyChange::of(&["app/x.ts".into()], false),
        PolicyChange::None
    );
    let unknown = PolicyChange::of(&["app/x.ts".into()], true);
    assert_eq!(unknown, PolicyChange::Unknown);
    let body = milestone_pr_body(
        "v1-editor",
        "main",
        &rows,
        "Integration review: x",
        &unknown,
    );
    assert!(body.contains("**Policy change unknown:**"), "{body}");
}

#[test]
fn a_newly_approved_spec_resets_the_build_retry_budget() {
    let mut a = ready(42, "Export", &[]);
    let Action::RunRole(r) = a.next.clone() else {
        unreachable!()
    };
    let under_a = run_key(&r, &format!("spec@{}", a.spec_hash));
    a.requests = vec![under_a.clone(), under_a];
    let plan = tick(&input(vec![a.clone()], 2));
    assert!(
        starts(&plan.actions).is_empty(),
        "two attempts under hash A"
    );
    // The spec is revised and approved at hash B: the build starts again.
    a.spec_hash = "bbbbbbbbbbbbbbbb".into();
    let plan = tick(&input(vec![a.clone()], 2));
    assert_eq!(
        starts(&plan.actions),
        [(42, Role::Developer, Some(Mode::Build))]
    );
    // Attempts under B count together again.
    let TickAction::Start(s) = &plan.actions[0] else {
        unreachable!()
    };
    a.requests.extend([s.key.clone(), s.key.clone()]);
    assert!(starts(&tick(&input(vec![a], 2)).actions).is_empty());
}
