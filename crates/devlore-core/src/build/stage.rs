//! Stages and their guards (issue #11, "Stages and their guards"; README
//! §5).
//!
//! A stage is derived from state like everything else ([`stage`]); labels
//! (`devlore/stage:<stage>`) are a projection. `devlore stage set` checks the
//! same guards ([`check_stage`]) and refuses, naming the guard that failed.

use std::fmt;

use super::events::QaVerdict;
use super::inputs::{Context, PrState, short};
use super::merge::required_checks;
use super::next::{Action, AskReason, BlockReason, Mode, Role, route};

/// An issue's stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Stage {
    Spec,
    Ready,
    Building,
    Review,
    Fixing,
    Qa,
    AwaitingMerge,
    Done,
}

impl Stage {
    pub const ALL: [Stage; 8] = [
        Stage::Spec,
        Stage::Ready,
        Stage::Building,
        Stage::Review,
        Stage::Fixing,
        Stage::Qa,
        Stage::AwaitingMerge,
        Stage::Done,
    ];

    /// The name `stage set` takes and the label uses.
    pub fn as_str(self) -> &'static str {
        match self {
            Stage::Spec => "spec",
            Stage::Ready => "ready",
            Stage::Building => "building",
            Stage::Review => "review",
            Stage::Fixing => "fixing",
            Stage::Qa => "qa",
            Stage::AwaitingMerge => "awaiting-merge",
            Stage::Done => "done",
        }
    }

    /// The stage named `name`.
    pub fn from_name(name: &str) -> Option<Stage> {
        Stage::ALL.into_iter().find(|s| s.as_str() == name)
    }

    /// The label that projects it (ADR 0014).
    pub fn label(self) -> String {
        format!("devlore/stage:{}", self.as_str())
    }
}

impl fmt::Display for Stage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The issue's stage, derived from the same tree as `next`. An open
/// escalation doesn't change the stage: it's the stage the escalation
/// interrupted.
pub fn stage(ctx: &Context<'_>) -> Stage {
    match route(ctx, false) {
        Action::Done(_) => Stage::Done,
        Action::Blocked(b) => match b.reason {
            BlockReason::SpecNotApproved => Stage::Spec,
            BlockReason::PrClosed => Stage::Building,
            BlockReason::NotMergeable | BlockReason::IssueClosedPrOpen => Stage::AwaitingMerge,
        },
        Action::AskHuman(a) => match a.reason {
            AskReason::Drift => Stage::Ready,
            AskReason::MergeApproval | AskReason::Escalation => Stage::AwaitingMerge,
        },
        Action::RunRole(r) => match (r.role, r.mode) {
            (Role::DriftCheck, _) => Stage::Ready,
            (Role::Developer, Some(Mode::Build)) => Stage::Building,
            (Role::Developer, _) => Stage::Fixing,
            (Role::Reviewer | Role::TieBreaker | Role::IntegrationReviewer, _) => Stage::Review,
            (Role::Qa, _) => Stage::Qa,
            (Role::Sequencer, _) => Stage::Ready,
        },
        Action::Wait(_) | Action::Merge(_) => Stage::AwaitingMerge,
    }
}

/// A guard on entering a stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Guard {
    /// The spec is approved at the current body hash.
    SpecApproved,
    /// No drift check is needed, or its verdict is minor, or a human
    /// resolved major drift.
    DriftResolved,
    /// The issue's PR is open.
    PrOpen,
    /// The PR has its full review.
    FullReview,
    /// The developer has something to fix: a blocking finding not
    /// resolved, QA failed at the head, or a required check failing.
    WorkToFix,
    /// The reviewer approved at the PR head.
    ReviewApprovedAtHead,
    /// Every blocking finding is `verified` or `dropped`.
    BlockingResolved,
    /// `workflow.qa` is on.
    QaEnabled,
    /// QA passed at the head, or QA is off.
    QaPassedAtHead,
    /// No open escalation.
    NoOpenEscalation,
    /// Every required CI check passes at the head.
    RequiredChecksPass,
    /// The forge reports the open PR as mergeable.
    Mergeable,
    /// The PR merged, or the issue is closed.
    Merged,
}

impl Guard {
    /// A stable name, printed by `stage set`.
    pub fn as_str(self) -> &'static str {
        match self {
            Guard::SpecApproved => "spec_approved",
            Guard::DriftResolved => "drift_resolved",
            Guard::PrOpen => "pr_open",
            Guard::FullReview => "full_review",
            Guard::WorkToFix => "work_to_fix",
            Guard::ReviewApprovedAtHead => "review_approved_at_head",
            Guard::BlockingResolved => "blocking_findings_resolved",
            Guard::QaEnabled => "qa_enabled",
            Guard::QaPassedAtHead => "qa_passed_at_head",
            Guard::NoOpenEscalation => "no_open_escalation",
            Guard::RequiredChecksPass => "required_checks_pass",
            Guard::Mergeable => "mergeable",
            Guard::Merged => "merged",
        }
    }
}

impl fmt::Display for Guard {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One guard's result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GuardResult {
    pub guard: Guard,
    pub pass: bool,
    /// What was found, e.g. `R1.2 is must_fix`.
    pub detail: String,
}

/// The guards on entering each stage (the stage diagram's edges).
pub fn guards_for(stage: Stage) -> &'static [Guard] {
    use Guard::*;
    match stage {
        Stage::Spec => &[],
        Stage::Ready => &[SpecApproved],
        Stage::Building => &[SpecApproved, DriftResolved],
        Stage::Review => &[SpecApproved, PrOpen],
        Stage::Fixing => &[PrOpen, FullReview, WorkToFix],
        Stage::Qa => &[
            PrOpen,
            ReviewApprovedAtHead,
            BlockingResolved,
            QaEnabled,
            NoOpenEscalation,
        ],
        Stage::AwaitingMerge => &[
            SpecApproved,
            DriftResolved,
            PrOpen,
            ReviewApprovedAtHead,
            BlockingResolved,
            QaPassedAtHead,
            NoOpenEscalation,
            RequiredChecksPass,
            Mergeable,
        ],
        Stage::Done => &[Merged],
    }
}

/// Checks one guard.
pub fn check_guard(guard: Guard, ctx: &Context<'_>) -> GuardResult {
    let build = ctx.build;
    let head = ctx.open_pr().map(|p| p.head.as_str());
    let (pass, detail) = match guard {
        Guard::SpecApproved => (
            ctx.spec_approved(),
            if ctx.spec_approved() {
                format!("approved at {}", short(ctx.current_hash, 8))
            } else {
                format!("not approved at {}", short(ctx.current_hash, 8))
            },
        ),
        Guard::DriftResolved => {
            let verdict = build.drift_at(ctx.current_hash);
            if build.drift_unresolved(ctx.current_hash) {
                (false, "major drift, not resolved".into())
            } else if ctx.drift_check() && verdict.is_none() {
                (false, "no drift check at this spec hash".into())
            } else {
                let what = verdict.map_or("none", |v| v.as_str());
                (true, format!("drift: {what}"))
            }
        }
        Guard::PrOpen => match ctx.pr {
            Some(p) if p.state == PrState::Open => (true, format!("PR #{} open", p.number)),
            Some(p) => (false, format!("PR #{} is not open", p.number)),
            None => (false, "no PR".into()),
        },
        Guard::FullReview => (
            build.review.is_some(),
            if build.review.is_some() {
                "full review done".into()
            } else {
                "no full review yet".into()
            },
        ),
        Guard::WorkToFix => {
            let mut reasons: Vec<String> = build
                .unresolved_blocking()
                .iter()
                .map(|f| format!("{} is {}", f.finding.id, f.status))
                .collect();
            if let Some(h) = head {
                if build.qa_at(h) == Some(QaVerdict::Fail) {
                    reasons.push(format!("QA failed at {}", short(h, 7)));
                }
                let checks = required_checks(ctx);
                reasons.extend(checks.failing.iter().map(|c| format!("{c} failing")));
            }
            if reasons.is_empty() {
                (false, "nothing to fix".into())
            } else {
                (true, reasons.join(", "))
            }
        }
        Guard::ReviewApprovedAtHead => match (build.review_approved_at(), head) {
            (Some(at), Some(h)) if at == h => (true, format!("approved at {}", short(h, 7))),
            (Some(at), Some(h)) => (
                false,
                format!("approved at {}, head is {}", short(at, 7), short(h, 7)),
            ),
            (_, None) => (false, "no open PR".into()),
            (None, Some(h)) => (false, format!("not approved at {}", short(h, 7))),
        },
        Guard::BlockingResolved => {
            let open: Vec<String> = build
                .unresolved_blocking()
                .iter()
                .map(|f| format!("{} is {}", f.finding.id, f.status))
                .collect();
            if open.is_empty() {
                (true, "every blocking finding verified or dropped".into())
            } else {
                (false, open.join(", "))
            }
        }
        Guard::QaEnabled => (
            ctx.qa_enabled(),
            if ctx.qa_enabled() {
                "QA on".into()
            } else {
                "QA is off".into()
            },
        ),
        Guard::QaPassedAtHead => {
            if !ctx.qa_enabled() {
                (true, "QA off".into())
            } else {
                match head.map(|h| (h, build.qa_at(h))) {
                    Some((h, Some(QaVerdict::Pass))) => {
                        (true, format!("passed at {}", short(h, 7)))
                    }
                    Some((h, Some(QaVerdict::Fail))) => {
                        (false, format!("failed at {}", short(h, 7)))
                    }
                    Some((h, None)) => (false, format!("no QA at {}", short(h, 7))),
                    None => (false, "no open PR".into()),
                }
            }
        }
        Guard::NoOpenEscalation => {
            let open = build.open_escalations(ctx.fix_check_limit());
            match open.first() {
                None => (true, "none".into()),
                Some(e) => (false, e.summary()),
            }
        }
        Guard::RequiredChecksPass => {
            let checks = required_checks(ctx);
            if checks.required.is_empty() {
                (true, "none required".into())
            } else if checks.passing() {
                (true, format!("passing: {}", checks.required.join(", ")))
            } else {
                let mut parts: Vec<String> = checks
                    .failing
                    .iter()
                    .map(|c| format!("{c} failing"))
                    .collect();
                parts.extend(checks.pending.iter().map(|c| format!("{c} pending")));
                (false, parts.join(", "))
            }
        }
        Guard::Mergeable => match ctx.open_pr() {
            None => (false, "no open PR".into()),
            Some(p) => match p.mergeable {
                Some(true) => (true, "mergeable".into()),
                Some(false) => (false, "not mergeable (conflicts)".into()),
                None => (false, "mergeability not known yet".into()),
            },
        },
        Guard::Merged => {
            let merged = ctx.pr.is_some_and(|p| p.state == PrState::Merged);
            if merged {
                (true, "PR merged".into())
            } else if ctx.issue_closed {
                (true, "issue closed".into())
            } else {
                (false, "not merged".into())
            }
        }
    };
    GuardResult {
        guard,
        pass,
        detail,
    }
}

/// Checks every guard on entering `target`: `Ok` with them all, or `Err`
/// with the ones that failed.
pub fn check_stage(target: Stage, ctx: &Context<'_>) -> Result<Vec<GuardResult>, Vec<GuardResult>> {
    let results: Vec<GuardResult> = guards_for(target)
        .iter()
        .map(|g| check_guard(*g, ctx))
        .collect();
    if results.iter().all(|r| r.pass) {
        Ok(results)
    } else {
        Err(results.into_iter().filter(|r| !r.pass).collect())
    }
}
