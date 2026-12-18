//! `next`: the one next action for an issue (issue #11, the decision tree;
//! README §1). Pure and deterministic: the same [`Context`] always gives
//! the same [`Action`], and nothing is written.
//!
//! Checked top to bottom, the first match wins:
//!
//! 1. PR merged, or the issue closed with no open PR: [`Action::Done`].
//!    The issue closed while its PR is still open: `blocked`,
//!    `issue_closed_pr_open` (devlore closes issues itself once their PR
//!    merges, so an open PR on a closed issue is work that never landed).
//! 2. An open escalation: `ask-human`, reason `escalation`.
//! 3. Spec not approved at the current hash: `blocked`, `spec_not_approved`.
//! 4. `workflow.drift_check` and no drift check at this hash: `run-role
//!    drift-check`. Major drift no human resolved: `ask-human`, `drift`.
//! 5. No PR: `run-role developer build` (a closed, unmerged PR:
//!    `blocked`, `pr_closed`).
//! 6. No full review: `run-role reviewer full`.
//! 7. Findings never responded to: `run-role developer respond`.
//! 8. Disputed findings without a ruling: `run-role tie-breaker`.
//! 9. Fixed findings: `run-role reviewer fix-check`. Blocking findings
//!    `open` again or `must_fix`, or a nit a fix check reopened: `run-role
//!    developer fix`. The review
//!    approved at another head than the PR's: `run-role reviewer
//!    fix-check` at the new head.
//! 10. QA enabled and no pass at the head: `run-role qa`, or after a fail,
//!     `run-role developer fix`.
//! 11. Required checks at the head: one failing, `run-role developer ci`;
//!     one pending or missing, `wait` on `ci`.
//! 12. The forge says the PR has conflicts: `blocked`, `not_mergeable`;
//!     not known yet: `wait` on `mergeable`.
//! 13. The merger for the target branch: `agent`, `merge`; `human`,
//!     `merge` once a human approved at the head, else `ask-human`,
//!     `merge_approval`.

use serde::Serialize;

use super::inputs::{Context, PrState, short};
use super::merge::{merge_method, required_checks, resolve_merger};
use super::reduce::{FindingStatus, OpenEscalation};
use crate::config::model::{MergeMethod, Merger, Via};

/// A role `next` can ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Role {
    Developer,
    Reviewer,
    TieBreaker,
    Qa,
    DriftCheck,
    /// Proposes blocker edges between a milestone's issues (issue #14). The
    /// milestone runner starts it; `next` never asks for it.
    Sequencer,
    /// Reviews a milestone PR as a whole (issue #14). The milestone runner
    /// starts it; `next` never asks for it.
    IntegrationReviewer,
}

impl Role {
    /// The role's id, as `roles.<id>` in config and `role show` name it.
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Developer => "developer",
            Role::Reviewer => "reviewer",
            Role::TieBreaker => "tie-breaker",
            Role::Qa => "qa",
            Role::DriftCheck => "drift-check",
            Role::Sequencer => "sequencer",
            Role::IntegrationReviewer => "integration-reviewer",
        }
    }
}

/// The mode a role runs in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Mode {
    /// Developer: build the spec and open the PR.
    Build,
    /// Developer: respond to new findings.
    Respond,
    /// Developer: fix `must_fix` findings, findings a fix check reopened,
    /// or what QA found.
    Fix,
    /// Developer: fix failing required checks.
    Ci,
    /// Reviewer: the one full review.
    Full,
    /// Reviewer: check fixes at the head.
    FixCheck,
    /// Developer: merge `upstream` into the task branch and resolve the
    /// conflicts (issue #14). The milestone runner asks for it when the PR
    /// can't merge into its target, or when the default branch moved on in
    /// a way that touches the PR's files.
    Update,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Build => "build",
            Mode::Respond => "respond",
            Mode::Fix => "fix",
            Mode::Ci => "ci",
            Mode::Full => "full",
            Mode::FixCheck => "fix-check",
            Mode::Update => "update",
        }
    }
}

/// `run-role`: start a role.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RunRole {
    pub role: Role,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mode: Option<Mode>,
    /// `roles.<role>.agent`; absent when config doesn't name one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
    /// `roles.<role>.via`, when set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub via: Option<Via>,
    pub issue: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub head: Option<String>,
    /// Reviewer `fix-check`: the head of the last review or fix check. The
    /// reviewer checks the diff from it to `head`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_reviewed_head: Option<String>,
    /// The findings to work on: to respond to, rule on, fix or fix-check.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<String>,
    /// Developer `ci`: the failing required checks.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub checks: Vec<String>,
    /// Developer `update`: the branch to merge into the task branch.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub upstream: Option<String>,
    /// The milestone a sequencer or integration-reviewer run works on, as
    /// `devlore milestone` commands name it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub milestone: Option<String>,
}

/// Why `next` asks the human.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AskReason {
    Escalation,
    Drift,
    MergeApproval,
}

/// `ask-human`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct AskHuman {
    pub issue: u64,
    pub reason: AskReason,
    pub question: String,
    pub link: String,
}

/// What `wait` waits on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum WaitOn {
    /// Required checks pending or not reported yet.
    Ci,
    /// The forge is still computing whether the PR can merge.
    Mergeable,
}

/// `wait`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Wait {
    pub issue: u64,
    pub pr: u64,
    pub on: WaitOn,
    /// For `ci`: the required checks not passed yet.
    pub checks: Vec<String>,
}

/// `merge`: run `devlore pr merge` at `head`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MergeAction {
    pub issue: u64,
    pub pr: u64,
    pub head: String,
    pub merger: Merger,
    pub method: MergeMethod,
}

/// Why `next` can't go on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockReason {
    /// The spec isn't approved at the current body hash.
    SpecNotApproved,
    /// The issue's PR was closed without merging.
    PrClosed,
    /// The forge says the PR can't merge (conflicts).
    NotMergeable,
    /// The issue was closed while its PR is still open.
    IssueClosedPrOpen,
}

/// `blocked`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Blocked {
    pub issue: u64,
    pub reason: BlockReason,
    /// `spec_not_approved`: the body's current hash.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<String>,
    /// `spec_not_approved`: the hash last approved, `null` if none.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub approved: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr: Option<u64>,
}

/// `done`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Done {
    pub issue: u64,
}

/// The one next action. Serializes to the JSON shapes in #11's Visuals,
/// `action` first.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "action", rename_all = "kebab-case")]
pub enum Action {
    RunRole(RunRole),
    AskHuman(AskHuman),
    Wait(Wait),
    Merge(MergeAction),
    Done(Done),
    Blocked(Blocked),
}

impl Action {
    /// The `action` value.
    pub fn name(&self) -> &'static str {
        match self {
            Action::RunRole(_) => "run-role",
            Action::AskHuman(_) => "ask-human",
            Action::Wait(_) => "wait",
            Action::Merge(_) => "merge",
            Action::Done(_) => "done",
            Action::Blocked(_) => "blocked",
        }
    }

    /// The JSON `next --json` prints.
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::to_value(self).expect("actions serialize")
    }

    /// One line for people, after `Next: `, e.g. `reviewer (codex) runs a
    /// fix check on R1.1, R1.3`.
    pub fn describe(&self) -> String {
        match self {
            Action::RunRole(r) => {
                let who = match &r.agent {
                    Some(agent) => format!("{} ({agent})", r.role.as_str()),
                    None => r.role.as_str().to_string(),
                };
                let ids = r.findings.join(", ");
                let head = r.head.as_deref().map(|h| short(h, 7)).unwrap_or_default();
                let what = match (r.role, r.mode) {
                    (Role::Developer, Some(Mode::Build)) => "builds the spec and opens a PR".into(),
                    (Role::Developer, Some(Mode::Respond)) => format!("responds to {ids}"),
                    (Role::Developer, Some(Mode::Fix)) if ids.is_empty() => {
                        "fixes what QA found".into()
                    }
                    (Role::Developer, Some(Mode::Fix)) => format!("fixes {ids}"),
                    (Role::Developer, Some(Mode::Ci)) => {
                        format!("fixes failing checks: {}", r.checks.join(", "))
                    }
                    (Role::Reviewer, Some(Mode::Full)) => format!("runs the full review at {head}"),
                    (Role::Reviewer, Some(Mode::FixCheck)) if ids.is_empty() => {
                        format!("runs a fix check at the new head {head}")
                    }
                    (Role::Reviewer, Some(Mode::FixCheck)) => format!("runs a fix check on {ids}"),
                    (Role::TieBreaker, _) => format!("rules on {ids}"),
                    (Role::Qa, _) => format!("runs QA at {head}"),
                    (Role::DriftCheck, _) => "checks for drift from the approved spec".into(),
                    (Role::Developer, Some(Mode::Update)) => format!(
                        "merges {} into the task branch",
                        r.upstream.as_deref().unwrap_or("the target branch")
                    ),
                    (Role::Sequencer, _) => "proposes the milestone's blocker edges".into(),
                    (Role::IntegrationReviewer, _) => {
                        format!("reviews the milestone PR at {head}")
                    }
                    (role, mode) => format!(
                        "runs {} {}",
                        role.as_str(),
                        mode.map(Mode::as_str).unwrap_or_default()
                    ),
                };
                format!("{who} {what}")
            }
            Action::AskHuman(a) => format!("ask the human: {} ({})", a.question, a.link),
            Action::Wait(w) => match w.on {
                WaitOn::Ci => format!("wait for CI: {}", w.checks.join(", ")),
                WaitOn::Mergeable => "wait for the forge to say whether the PR can merge".into(),
            },
            Action::Merge(m) => format!(
                "merge PR #{} at {} ({}, {})",
                m.pr,
                short(&m.head, 7),
                m.merger.as_str(),
                m.method.as_str()
            ),
            Action::Done(_) => "nothing: done".into(),
            Action::Blocked(b) => match b.reason {
                BlockReason::SpecNotApproved => {
                    "blocked: the spec isn't approved at its current hash".into()
                }
                BlockReason::PrClosed => "blocked: the PR was closed without merging".into(),
                BlockReason::NotMergeable => "blocked: the PR has conflicts".into(),
                BlockReason::IssueClosedPrOpen => format!(
                    "blocked: the issue is closed but PR #{} is still open: reopen the issue, \
                     or close the PR",
                    b.pr.unwrap_or_default()
                ),
            },
        }
    }
}

/// The next action for the issue.
pub fn next(ctx: &Context<'_>) -> Action {
    route(ctx, true)
}

/// The decision tree; `escalations: false` skips step 2 (the stage an
/// escalation interrupts).
pub(crate) fn route(ctx: &Context<'_>, escalations: bool) -> Action {
    let issue = ctx.issue;
    let build = ctx.build;

    // 1. Done: the PR merged, or the issue closed with no open PR. A
    // closed issue whose PR is still open is work that never landed.
    if ctx.pr.is_some_and(|p| p.state == PrState::Merged) {
        return Action::Done(Done { issue });
    }
    if ctx.issue_closed {
        return match ctx.pr.filter(|p| p.state == PrState::Open) {
            Some(pr) => Action::Blocked(Blocked {
                issue,
                reason: BlockReason::IssueClosedPrOpen,
                current: None,
                approved: None,
                pr: Some(pr.number),
            }),
            None => Action::Done(Done { issue }),
        };
    }

    // 2. Escalation.
    if escalations && let Some(e) = build.open_escalations(ctx.fix_check_limit()).first() {
        let link = match e {
            OpenEscalation::FixCheckLimit { finding, .. } => ctx.finding_link(finding),
            OpenEscalation::Raised(_) => ctx.issue_url.to_string(),
        };
        return Action::AskHuman(AskHuman {
            issue,
            reason: AskReason::Escalation,
            question: e.question(),
            link,
        });
    }

    // 3. Spec approval.
    if !ctx.spec_approved() {
        return Action::Blocked(Blocked {
            issue,
            reason: BlockReason::SpecNotApproved,
            current: Some(ctx.current_hash.to_string()),
            approved: Some(ctx.spec.approval.as_ref().map(|a| a.hash.clone())),
            pr: None,
        });
    }

    let open_pr = ctx.open_pr();
    let run = |role: Role, mode: Option<Mode>| {
        let entry = ctx.config.roles.as_ref().and_then(|r| r.get(role.as_str()));
        RunRole {
            role,
            mode,
            agent: entry.and_then(|e| e.agent.clone()),
            via: entry.and_then(|e| e.via),
            issue,
            pr: open_pr.map(|p| p.number),
            head: open_pr.map(|p| p.head.clone()),
            findings: Vec::new(),
            checks: Vec::new(),
            last_reviewed_head: None,
            upstream: None,
            milestone: None,
        }
    };
    let ids = |list: Vec<&super::reduce::FindingState>| -> Vec<String> {
        list.iter().map(|f| f.finding.id.clone()).collect()
    };

    // 4. Drift.
    if ctx.drift_check() && build.drift_at(ctx.current_hash).is_none() {
        return Action::RunRole(run(Role::DriftCheck, None));
    }
    if build.drift_unresolved(ctx.current_hash) {
        return Action::AskHuman(AskHuman {
            issue,
            reason: AskReason::Drift,
            question: format!(
                "The drift check found major drift from the spec approved at {}. Update the spec, or resolve it with `devlore escalation resolve {issue} --by <login> --notes notes.md` to build as approved.",
                short(ctx.current_hash, 8)
            ),
            link: ctx.issue_url.to_string(),
        });
    }

    // 5. PR.
    let Some(pr) = ctx.pr else {
        return Action::RunRole(run(Role::Developer, Some(Mode::Build)));
    };
    if pr.state == PrState::Closed {
        return Action::Blocked(Blocked {
            issue,
            reason: BlockReason::PrClosed,
            current: None,
            approved: None,
            pr: Some(pr.number),
        });
    }

    // 6. Full review.
    if build.review.is_none() {
        return Action::RunRole(run(Role::Reviewer, Some(Mode::Full)));
    }

    // 7. Responses.
    let awaiting = build.awaiting_response();
    if !awaiting.is_empty() {
        let mut r = run(Role::Developer, Some(Mode::Respond));
        r.findings = ids(awaiting);
        return Action::RunRole(r);
    }

    // 8. Disputes.
    let disputed = build.with_status(FindingStatus::Disputed);
    if !disputed.is_empty() {
        let mut r = run(Role::TieBreaker, None);
        r.findings = ids(disputed);
        return Action::RunRole(r);
    }

    // 9. Fixes and fix checks.
    let fixed = build.with_status(FindingStatus::Fixed);
    if !fixed.is_empty() {
        let mut r = run(Role::Reviewer, Some(Mode::FixCheck));
        r.last_reviewed_head = build.last_reviewed_head.clone();
        r.findings = ids(fixed);
        return Action::RunRole(r);
    }
    let to_fix: Vec<_> = build
        .findings
        .iter()
        .filter(|f| {
            let blocking =
                f.is_blocking() && matches!(f.status, FindingStatus::Open | FindingStatus::MustFix);
            // A nit a fix check reopened goes back to the developer too.
            let reopened = f.status == FindingStatus::Open && f.failed_fix_checks > 0;
            blocking || reopened
        })
        .collect();
    if !to_fix.is_empty() {
        let mut r = run(Role::Developer, Some(Mode::Fix));
        r.findings = ids(to_fix);
        return Action::RunRole(r);
    }
    if build.review_approved_at() != Some(pr.head.as_str()) {
        let mut r = run(Role::Reviewer, Some(Mode::FixCheck));
        r.last_reviewed_head = build.last_reviewed_head.clone();
        return Action::RunRole(r);
    }

    // 10. QA.
    if ctx.qa_enabled() {
        match build.qa_at(&pr.head) {
            Some(super::events::QaVerdict::Pass) => {}
            Some(super::events::QaVerdict::Fail) => {
                return Action::RunRole(run(Role::Developer, Some(Mode::Fix)));
            }
            None => return Action::RunRole(run(Role::Qa, None)),
        }
    }

    // 11. CI.
    let checks = required_checks(ctx);
    if !checks.failing.is_empty() {
        let mut r = run(Role::Developer, Some(Mode::Ci));
        r.checks = checks.failing;
        return Action::RunRole(r);
    }
    if !checks.pending.is_empty() {
        return Action::Wait(Wait {
            issue,
            pr: pr.number,
            on: WaitOn::Ci,
            checks: checks.pending,
        });
    }

    // 12. Mergeable.
    match pr.mergeable {
        Some(true) => {}
        Some(false) => {
            return Action::Blocked(Blocked {
                issue,
                reason: BlockReason::NotMergeable,
                current: None,
                approved: None,
                pr: Some(pr.number),
            });
        }
        None => {
            return Action::Wait(Wait {
                issue,
                pr: pr.number,
                on: WaitOn::Mergeable,
                checks: Vec::new(),
            });
        }
    }

    // 13. Merge.
    let merger = resolve_merger(
        ctx.policy,
        &pr.base,
        ctx.merge_settings.milestone,
        ctx.merge_settings.issue,
    )
    .merger;
    if merger == Merger::Human && build.merge_approval_at(&pr.head).is_none() {
        return Action::AskHuman(AskHuman {
            issue,
            reason: AskReason::MergeApproval,
            question: format!(
                "PR #{} into {} passes every gate at {} and needs a human to approve the merge: `devlore pr approve {} --head {} --by <login>`.",
                pr.number,
                pr.base,
                short(&pr.head, 7),
                pr.number,
                short(&pr.head, 7)
            ),
            link: pr.url.clone(),
        });
    }
    Action::Merge(MergeAction {
        issue,
        pr: pr.number,
        head: pr.head.clone(),
        merger,
        method: merge_method(ctx.policy),
    })
}
