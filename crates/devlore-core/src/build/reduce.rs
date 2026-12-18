//! The build reducer: everything between an approved spec and a merge, from
//! the issue's and PR's comments (forge.md, "Events" and trust rules;
//! README §4; issue #11).
//!
//! # Input
//!
//! The issue's comments and the PR's comments and review bodies, merged
//! into **one list, oldest first** (by creation time), each as a
//! [`Comment`]. Escalation resolutions pin what they resolve, so the order
//! between issue and PR comments matters only within each kind.
//!
//! # Trust rules
//!
//! - Agent events (`pr_open`, `drift`, `escalation` `open`, `review`,
//!   `response`, `ruling`, `fix_check`, `qa`) count only from a devlore
//!   identity.
//! - Human events (`merge_approval`, `escalation` `resolve`) count only from
//!   a trusted human ([`human_trust`]: not an identity, write access or
//!   higher), or from the agent identity with `"via":"chat"`. A non-chat
//!   one counts only when its `by` is its author. Native forge approvals
//!   count the same way ([`BuildState::with_native_approvals`]).
//! - An edited comment never counts.
//! - An event that breaks the finding lifecycle (the checks in
//!   [`validate`](super::validate)) doesn't count.
//!
//! Anything that doesn't count is listed in [`BuildState::ignored`] with
//! the reason, for `doctor`. Spec events are the spec reducer's and are
//! skipped here.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use super::events::{
    Drift, DriftVerdict, Escalation, Finding, FixCheck, FixResult, MergeApproval, Payload, PrOpen,
    Qa, QaVerdict, Response, ResponseAction, Review, ReviewVerdict, RulingKind, Rulings, Severity,
};
use super::validate::{validate_fix_check, validate_response, validate_review, validate_rulings};
use crate::event::{EventKind, Parsed, parse};
use crate::spec::events::VIA_CHAT;
pub use crate::spec::reduce::{Comment, Ignored, Permission, Trust, human_trust};

/// A finding's state (README §4).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FindingStatus {
    Open,
    Fixed,
    Declined,
    Disputed,
    MustFix,
    Dropped,
    Verified,
}

impl FindingStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            FindingStatus::Open => "open",
            FindingStatus::Fixed => "fixed",
            FindingStatus::Declined => "declined",
            FindingStatus::Disputed => "disputed",
            FindingStatus::MustFix => "must_fix",
            FindingStatus::Dropped => "dropped",
            FindingStatus::Verified => "verified",
        }
    }

    /// `verified` or `dropped`: what the merge gate needs of a blocking
    /// finding.
    pub fn is_resolved_blocking(self) -> bool {
        matches!(self, FindingStatus::Verified | FindingStatus::Dropped)
    }
}

impl fmt::Display for FindingStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// A finding and where it stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FindingState {
    pub finding: Finding,
    /// The round that raised it.
    pub round: u32,
    pub status: FindingStatus,
    /// The developer has responded to it at least once.
    pub responded: bool,
    /// The developer's latest note: what was fixed, the decline reason, or
    /// the dispute's argument.
    pub note: Option<String>,
    /// The tie-breaker's ruling and reason, once made (final).
    pub ruling: Option<(RulingKind, String)>,
    /// Fix checks that said it isn't done.
    pub failed_fix_checks: u32,
    /// The latest fix check note.
    pub fix_check_note: Option<String>,
}

impl FindingState {
    pub fn is_blocking(&self) -> bool {
        self.finding.severity == Severity::Blocking
    }
}

/// The PR as `pr_open` recorded it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrRecord {
    pub pr: u64,
    pub branch: String,
    pub base: String,
    pub head: String,
}

/// A drift check that counted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DriftRecord {
    pub hash: String,
    pub verdict: DriftVerdict,
}

/// The full review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewRecord {
    pub head: String,
    pub verdict: ReviewVerdict,
    pub agent: Option<String>,
}

/// A fix check that counted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FixCheckRecord {
    pub round: u32,
    pub head: String,
    pub verified: Vec<String>,
    pub not_done: Vec<String>,
    pub new_findings: Vec<String>,
}

/// A QA result that counted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QaRecord {
    pub head: String,
    pub verdict: QaVerdict,
}

/// A human merge approval that counted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeApprovalRecord {
    pub head: String,
    pub by: String,
    /// `chat`, `forge` (a native approval), or the event's own `via`.
    pub via: Option<String>,
}

/// A native approving review on the forge, given by the caller: its author
/// and the commit it was made at.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NativeApproval {
    pub author: String,
    pub head: String,
}

/// An escalation an agent opened.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RaisedEscalation {
    /// The `open` event's id.
    pub event_id: String,
    pub question: String,
}

/// An open escalation ([`BuildState::open_escalations`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OpenEscalation {
    /// A finding failed `failed` fix checks, at or over the limit.
    FixCheckLimit { finding: String, failed: u32 },
    /// An agent escalated.
    Raised(RaisedEscalation),
}

impl OpenEscalation {
    /// The question `next` asks the human.
    pub fn question(&self) -> String {
        match self {
            OpenEscalation::FixCheckLimit { finding, failed } => format!(
                "{finding} failed its fix check {}. Fix it yourself, rule it out, or give the developer direction.",
                times(*failed)
            ),
            OpenEscalation::Raised(r) => r.question.clone(),
        }
    }

    /// One line for the gate list.
    pub fn summary(&self) -> String {
        match self {
            OpenEscalation::FixCheckLimit { finding, failed } => {
                format!("{finding} failed its fix check {}", times(*failed))
            }
            OpenEscalation::Raised(r) => r.question.clone(),
        }
    }
}

fn times(n: u32) -> String {
    match n {
        1 => "once".into(),
        2 => "twice".into(),
        n => format!("{n} times"),
    }
}

/// What the reducer reports.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BuildState {
    /// The latest `pr_open`.
    pub pr: Option<PrRecord>,
    /// Every drift check, in order.
    pub drift: Vec<DriftRecord>,
    /// The full review.
    pub review: Option<ReviewRecord>,
    /// Every fix check, in order.
    pub fix_checks: Vec<FixCheckRecord>,
    /// The head of the latest review or fix check.
    pub last_reviewed_head: Option<String>,
    /// Every finding, in the order raised.
    pub findings: Vec<FindingState>,
    /// The round for the next review or fix check: 1 before the review.
    pub next_round: u32,
    /// Every QA result, in order.
    pub qa: Vec<QaRecord>,
    /// Every human merge approval, in order.
    pub merge_approvals: Vec<MergeApprovalRecord>,
    /// Escalations agents opened, in order.
    pub raised: Vec<RaisedEscalation>,
    /// Per finding, the highest failed fix check count a human resolved.
    pub resolved_findings: BTreeMap<String, u32>,
    /// Ids of `open` escalations a human resolved.
    pub resolved_escalations: BTreeSet<String>,
    /// Spec hashes whose major drift a human resolved.
    pub resolved_drift: BTreeSet<String>,
    /// Comments that looked like build events but didn't count.
    pub ignored: Vec<Ignored>,
}

/// Is this a build event kind?
pub fn is_build_kind(kind: EventKind) -> bool {
    matches!(
        kind,
        EventKind::PrOpen
            | EventKind::Drift
            | EventKind::Escalation
            | EventKind::Review
            | EventKind::Response
            | EventKind::Ruling
            | EventKind::FixCheck
            | EventKind::Qa
            | EventKind::MergeApproval
    )
}

/// The non-identity authors whose repo permission the reducer will need:
/// those of unedited `merge_approval` and `escalation` comments,
/// lowercased. The caller looks each up and fills [`Trust::permissions`]
/// (also for native approvers).
pub fn permission_lookups(comments: &[Comment], trust: &Trust) -> BTreeSet<String> {
    comments
        .iter()
        .filter(|c| !c.edited && !trust.is_identity(&c.author))
        .filter(|c| match parse(&c.body) {
            Parsed::Event(e) => matches!(e.kind, EventKind::MergeApproval | EventKind::Escalation),
            _ => false,
        })
        .map(|c| c.author.to_lowercase())
        .collect()
}

/// Reduces the issue's and PR's comments, oldest first.
pub fn reduce(comments: &[Comment], trust: &Trust) -> BuildState {
    let mut s = BuildState {
        next_round: 1,
        ..BuildState::default()
    };
    for c in comments {
        let ignore = |s: &mut BuildState, kind: &str, reason: String| {
            s.ignored.push(Ignored {
                comment_id: c.id,
                author: c.author.clone(),
                kind: Some(kind.to_string()),
                reason,
            });
        };
        let event = match parse(&c.body) {
            Parsed::Event(e) if is_build_kind(e.kind) => e,
            // Spec events, plain comments and broken markers are the spec
            // reducer's to report.
            _ => continue,
        };
        let kind = event.kind.as_str();
        if c.edited {
            ignore(&mut s, kind, "edited after posting".into());
            continue;
        }

        // Human events.
        let human_event = match event.kind {
            EventKind::MergeApproval => true,
            EventKind::Escalation => matches!(
                Escalation::from_event(&event),
                Ok(Escalation::Resolve { .. })
            ),
            _ => false,
        };
        if human_event {
            let (by, via) = match event.kind {
                EventKind::MergeApproval => match MergeApproval::from_event(&event) {
                    Ok(a) => (a.by, a.via),
                    Err(e) => {
                        ignore(&mut s, kind, format!("malformed: {e}"));
                        continue;
                    }
                },
                _ => match Escalation::from_event(&event) {
                    Ok(Escalation::Resolve { by, via, .. }) => (by, via),
                    _ => unreachable!("checked above"),
                },
            };
            if let Err(reason) = human_author(&c.author, &by, via.as_deref(), trust) {
                ignore(&mut s, kind, reason);
                continue;
            }
            match event.kind {
                EventKind::MergeApproval => {
                    let a = MergeApproval::from_event(&event).expect("parsed above");
                    s.merge_approvals.push(MergeApprovalRecord {
                        head: a.head,
                        by: a.by,
                        via: a.via,
                    });
                }
                _ => {
                    let Ok(Escalation::Resolve {
                        findings,
                        escalations,
                        drift,
                        ..
                    }) = Escalation::from_event(&event)
                    else {
                        unreachable!("checked above")
                    };
                    // A resolution covers only what has happened by now:
                    // each count is capped at the finding's failed fix
                    // checks so far, and only escalations raised and major
                    // drift recorded before it count, so it can't resolve
                    // future escalations in advance.
                    for (id, n) in findings {
                        let Some(failed) = s.finding(&id).map(|f| f.failed_fix_checks) else {
                            continue;
                        };
                        let entry = s.resolved_findings.entry(id).or_default();
                        *entry = (*entry).max(n.min(failed));
                    }
                    let raised: BTreeSet<&str> =
                        s.raised.iter().map(|r| r.event_id.as_str()).collect();
                    let known: Vec<String> = escalations
                        .into_iter()
                        .filter(|e| raised.contains(e.as_str()))
                        .collect();
                    s.resolved_escalations.extend(known);
                    let major: Vec<String> = drift
                        .into_iter()
                        .filter(|h| s.drift_at(h) == Some(DriftVerdict::Major))
                        .collect();
                    s.resolved_drift.extend(major);
                }
            }
            continue;
        }

        // Agent events.
        if !trust.is_identity(&c.author) {
            let reason = format!(
                "agent event from `{}`, which is not a devlore identity",
                c.author
            );
            ignore(&mut s, kind, reason);
            continue;
        }
        // The reviewer's events count only from the reviewer identity
        // (forge.md, "Identities": reviews, rulings, fix checks).
        let reviewer_event = matches!(
            event.kind,
            EventKind::Review | EventKind::FixCheck | EventKind::Ruling
        );
        if reviewer_event && !trust.is_reviewer(&c.author) {
            let reason = format!(
                "{kind} event from `{}`, which is not the reviewer identity",
                c.author
            );
            ignore(&mut s, kind, reason);
            continue;
        }
        let result: Result<Result<(), String>, String> = match event.kind {
            EventKind::PrOpen => PrOpen::from_event(&event).map(|p| {
                s.pr = Some(PrRecord {
                    pr: p.pr,
                    branch: p.branch,
                    base: p.base,
                    head: p.head,
                });
                Ok(())
            }),
            EventKind::Drift => Drift::from_event(&event).map(|d| {
                s.drift.push(DriftRecord {
                    hash: d.hash,
                    verdict: d.verdict,
                });
                Ok(())
            }),
            EventKind::Escalation => Escalation::from_event(&event).map(|e| {
                if let Escalation::Open { question, .. } = e {
                    s.raised.push(RaisedEscalation {
                        event_id: event.id.clone(),
                        question,
                    });
                }
                Ok(())
            }),
            EventKind::Review => Review::from_event(&event).map(|r| s.apply_review(r)),
            EventKind::Response => Response::from_event(&event).map(|r| s.apply_response(r)),
            EventKind::Ruling => Rulings::from_event(&event).map(|r| s.apply_rulings(r)),
            EventKind::FixCheck => FixCheck::from_event(&event).map(|f| s.apply_fix_check(f)),
            EventKind::Qa => Qa::from_event(&event).map(|q| {
                s.qa.push(QaRecord {
                    head: q.head,
                    verdict: q.verdict,
                });
                Ok(())
            }),
            _ => unreachable!("human events handled above"),
        };
        match result {
            Err(e) => ignore(&mut s, kind, format!("malformed: {e}")),
            Ok(Err(reason)) => ignore(&mut s, kind, reason),
            Ok(Ok(())) => {}
        }
    }
    s
}

/// The trust rule for a human event: `Err` with the reason when it doesn't
/// count.
fn human_author(author: &str, by: &str, via: Option<&str>, trust: &Trust) -> Result<(), String> {
    let chat = via == Some(VIA_CHAT) && trust.is_agent(author);
    if chat {
        // The human named in chat can't be an identity: an agent can't
        // approve or decide in its own name.
        if trust.is_identity(by) {
            return Err(format!(
                "chat event names `{by}`, a devlore identity, as the human"
            ));
        }
        return Ok(());
    }
    if trust.is_agent(author) {
        return Err(format!(
            "human event from agent identity `{author}` without \"via\":\"chat\""
        ));
    }
    human_trust(author, trust).map_err(|why| format!("human event from {why}"))?;
    if !by.eq_ignore_ascii_case(author) {
        return Err(format!(
            "`by` is `{by}` but posted from `{author}`: only that human may post it"
        ));
    }
    Ok(())
}

fn joined(errors: Vec<super::validate::ValidationError>) -> String {
    errors
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("; ")
}

impl BuildState {
    fn apply_review(&mut self, review: Review) -> Result<(), String> {
        validate_review(&review, self).map_err(joined)?;
        self.add_findings(review.findings, 1);
        self.last_reviewed_head = Some(review.head.clone());
        self.review = Some(ReviewRecord {
            head: review.head,
            verdict: review.verdict,
            agent: review.agent,
        });
        self.next_round = 2;
        Ok(())
    }

    fn add_findings(&mut self, findings: Vec<Finding>, round: u32) {
        for finding in findings {
            self.findings.push(FindingState {
                finding,
                round,
                status: FindingStatus::Open,
                responded: false,
                note: None,
                ruling: None,
                failed_fix_checks: 0,
                fix_check_note: None,
            });
        }
    }

    fn apply_response(&mut self, response: Response) -> Result<(), String> {
        validate_response(&response, self).map_err(joined)?;
        for r in response.responses {
            let f = self.finding_mut(&r.id).expect("validated");
            f.responded = true;
            f.note = Some(r.note);
            f.status = match r.action {
                ResponseAction::Fixed => FindingStatus::Fixed,
                ResponseAction::Declined => FindingStatus::Declined,
                ResponseAction::Disputed => FindingStatus::Disputed,
            };
        }
        Ok(())
    }

    fn apply_rulings(&mut self, rulings: Rulings) -> Result<(), String> {
        validate_rulings(&rulings, self).map_err(joined)?;
        for r in rulings.rulings {
            let f = self.finding_mut(&r.id).expect("validated");
            f.status = match r.ruling {
                RulingKind::Fix => FindingStatus::MustFix,
                RulingKind::Drop => FindingStatus::Dropped,
            };
            f.ruling = Some((r.ruling, r.reason));
        }
        Ok(())
    }

    fn apply_fix_check(&mut self, fc: FixCheck) -> Result<(), String> {
        validate_fix_check(&fc, self).map_err(joined)?;
        let mut record = FixCheckRecord {
            round: fc.round,
            head: fc.head.clone(),
            verified: Vec::new(),
            not_done: Vec::new(),
            new_findings: fc.findings.iter().map(|f| f.id.clone()).collect(),
        };
        for r in fc.results {
            let f = self.finding_mut(&r.id).expect("validated");
            f.fix_check_note = Some(r.note);
            match r.result {
                FixResult::Verified => {
                    f.status = FindingStatus::Verified;
                    record.verified.push(r.id);
                }
                FixResult::NotDone => {
                    f.status = FindingStatus::Open;
                    f.failed_fix_checks += 1;
                    record.not_done.push(r.id);
                }
            }
        }
        self.add_findings(fc.findings, fc.round);
        self.last_reviewed_head = Some(fc.head);
        self.next_round = fc.round + 1;
        self.fix_checks.push(record);
        Ok(())
    }

    fn finding_mut(&mut self, id: &str) -> Option<&mut FindingState> {
        self.findings.iter_mut().find(|f| f.finding.id == id)
    }

    /// Adds native forge approvals (a non-identity account's approving
    /// review at a commit) that pass [`human_trust`]; the others go to
    /// [`BuildState::ignored`] with comment id 0.
    pub fn with_native_approvals(mut self, approvals: &[NativeApproval], trust: &Trust) -> Self {
        for a in approvals {
            match human_trust(&a.author, trust) {
                Ok(()) => self.merge_approvals.push(MergeApprovalRecord {
                    head: a.head.clone(),
                    by: a.author.clone(),
                    via: Some(crate::spec::events::VIA_FORGE.into()),
                }),
                Err(why) => self.ignored.push(Ignored {
                    comment_id: 0,
                    author: a.author.clone(),
                    kind: Some("native_approval".into()),
                    reason: format!("native approval from {why}"),
                }),
            }
        }
        self
    }

    /// A finding by id.
    pub fn finding(&self, id: &str) -> Option<&FindingState> {
        self.findings.iter().find(|f| f.finding.id == id)
    }

    /// Findings in a status.
    pub fn with_status(&self, status: FindingStatus) -> Vec<&FindingState> {
        self.findings
            .iter()
            .filter(|f| f.status == status)
            .collect()
    }

    /// Blocking findings that are neither `verified` nor `dropped`.
    pub fn unresolved_blocking(&self) -> Vec<&FindingState> {
        self.findings
            .iter()
            .filter(|f| f.is_blocking() && !f.status.is_resolved_blocking())
            .collect()
    }

    /// Open findings the developer has never responded to (README §4: "open
    /// findings without a response this round"). A finding a fix check
    /// reopened has had its response and is not listed.
    pub fn awaiting_response(&self) -> Vec<&FindingState> {
        self.findings
            .iter()
            .filter(|f| f.status == FindingStatus::Open && !f.responded)
            .collect()
    }

    /// The head the reviewer approved at: the head of the latest review or
    /// fix check, once the reviewer has nothing pending (no finding awaits
    /// a fix check). `None` before the full review or while a fix awaits
    /// its check. Blocking findings the developer or tie-breaker still owe
    /// don't hold it back: the blocking-findings gate reports those
    /// (#11's `pr merge` Visual).
    pub fn review_approved_at(&self) -> Option<&str> {
        self.review.as_ref()?;
        let pending = self
            .findings
            .iter()
            .any(|f| f.status == FindingStatus::Fixed);
        if pending {
            return None;
        }
        self.last_reviewed_head.as_deref()
    }

    /// The latest QA verdict at `head`.
    pub fn qa_at(&self, head: &str) -> Option<QaVerdict> {
        self.qa
            .iter()
            .rev()
            .find(|q| q.head == head)
            .map(|q| q.verdict)
    }

    /// The first human merge approval at `head`.
    pub fn merge_approval_at(&self, head: &str) -> Option<&MergeApprovalRecord> {
        self.merge_approvals.iter().find(|a| a.head == head)
    }

    /// The latest drift verdict at a spec hash.
    pub fn drift_at(&self, hash: &str) -> Option<DriftVerdict> {
        self.drift
            .iter()
            .rev()
            .find(|d| d.hash == hash)
            .map(|d| d.verdict)
    }

    /// Major drift at `hash` that no human resolved.
    pub fn drift_unresolved(&self, hash: &str) -> bool {
        self.drift_at(hash) == Some(DriftVerdict::Major) && !self.resolved_drift.contains(hash)
    }

    /// Open escalations, findings first in the order raised: each finding
    /// with at least `fix_check_limit` failed fix checks, more than a human
    /// resolved; then each agent escalation not resolved.
    pub fn open_escalations(&self, fix_check_limit: u32) -> Vec<OpenEscalation> {
        let limit = fix_check_limit.max(1);
        let findings = self.findings.iter().filter_map(|f| {
            let failed = f.failed_fix_checks;
            let resolved = self
                .resolved_findings
                .get(&f.finding.id)
                .copied()
                .unwrap_or(0);
            (failed >= limit && failed > resolved).then(|| OpenEscalation::FixCheckLimit {
                finding: f.finding.id.clone(),
                failed,
            })
        });
        let raised = self
            .raised
            .iter()
            .filter(|r| !self.resolved_escalations.contains(&r.event_id))
            .map(|r| OpenEscalation::Raised(r.clone()));
        findings.chain(raised).collect()
    }

    /// The `escalation resolve` payload that resolves everything open now:
    /// each open escalation, and major drift at `spec_hash` if unresolved.
    /// `None` when there is nothing to resolve.
    pub fn resolution(
        &self,
        fix_check_limit: u32,
        spec_hash: &str,
        by: &str,
        via: Option<&str>,
    ) -> Option<Escalation> {
        let mut findings = BTreeMap::new();
        let mut escalations = Vec::new();
        for e in self.open_escalations(fix_check_limit) {
            match e {
                OpenEscalation::FixCheckLimit { finding, failed } => {
                    findings.insert(finding, failed);
                }
                OpenEscalation::Raised(r) => escalations.push(r.event_id),
            }
        }
        let drift: Vec<String> = self
            .drift_unresolved(spec_hash)
            .then(|| spec_hash.to_string())
            .into_iter()
            .collect();
        if findings.is_empty() && escalations.is_empty() && drift.is_empty() {
            return None;
        }
        Some(Escalation::Resolve {
            by: by.to_string(),
            via: via.map(str::to_string),
            findings,
            escalations,
            drift,
        })
    }
}
