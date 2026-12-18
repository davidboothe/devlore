//! The fields of each build event (forge.md, "Events"; issue #11).
//!
//! Each payload implements [`Payload`], so the submit commands that write
//! events and the reducer that reads them agree on one shape. Fields a type
//! doesn't know (`actor`, ...) are allowed and ignored when reading, so an
//! event written by a newer binary still reads.
//!
//! | Kind | Type | Written by | Lives on |
//! | --- | --- | --- | --- |
//! | `pr_open` | [`PrOpen`] | agent identity (`pr open`) | issue |
//! | `drift` | [`Drift`] | an identity (`drift submit`) | issue |
//! | `escalation` | [`Escalation`] | `open`: an identity; `resolve`: a human, or the agent identity with `"via":"chat"` (`escalation resolve --by`) | issue |
//! | `review` | [`Review`] | the reviewer identity (`review submit`) | PR |
//! | `response` | [`Response`] | an identity (`review respond`) | PR |
//! | `ruling` | [`Rulings`] | the reviewer identity (`ruling submit`) | PR |
//! | `fix_check` | [`FixCheck`] | the reviewer identity (`fixcheck submit`) | PR |
//! | `qa` | [`Qa`] | an identity (`qa submit`) | PR |
//! | `merge_approval` | [`MergeApproval`] | a human, or the agent identity with `"via":"chat"` (`pr approve --head`) | PR |

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::event::EventKind;
pub use crate::spec::events::Payload;

/// `pr_open`: the developer opened the issue's PR. The latest one names the
/// issue's PR.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrOpen {
    /// The PR number.
    pub pr: u64,
    /// The PR's head branch.
    pub branch: String,
    /// The PR's target branch.
    pub base: String,
    /// The head commit when the PR was opened.
    pub head: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

impl Payload for PrOpen {
    const KIND: EventKind = EventKind::PrOpen;
}

/// A drift check's verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DriftVerdict {
    /// Small differences: the build continues.
    Minor,
    /// The build drifted from the approved spec: a human decides.
    Major,
}

impl DriftVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            DriftVerdict::Minor => "minor",
            DriftVerdict::Major => "major",
        }
    }
}

/// `drift`: a drift check at the approved spec hash. The notes are the
/// event's markdown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Drift {
    /// The spec body hash checked: the current, approved hash.
    pub hash: String,
    pub verdict: DriftVerdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

impl Payload for Drift {
    const KIND: EventKind = EventKind::Drift;
}

/// `escalation`: something is escalated to a human (`open`, by an
/// identity), or a human resolves every open escalation (`resolve`).
///
/// Escalations for the fix check limit are derived, not written: a finding
/// whose failed fix checks reach `workflow.review.fix_check_limit` is
/// escalated. A `resolve` pins what it resolved, so it never depends on
/// the order of issue and PR comments: the failed fix check count of each
/// finding, the ids of `open` events, and the drift hashes. Build it with
/// [`BuildState::resolution`](super::reduce::BuildState::resolution).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum Escalation {
    /// An agent escalates: the event's markdown explains.
    Open {
        /// The question for the human, one line.
        question: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent: Option<String>,
    },
    /// A human resolves. Their notes are the event's markdown.
    Resolve {
        /// The human's login.
        by: String,
        /// `chat` when written by `escalation resolve --by` after the
        /// human's words in chat.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        via: Option<String>,
        /// Per finding id, the failed fix check count resolved.
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        findings: BTreeMap<String, u32>,
        /// Event ids of `open` escalations resolved.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        escalations: Vec<String>,
        /// Spec hashes whose major drift is resolved.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        drift: Vec<String>,
    },
}

impl Payload for Escalation {
    const KIND: EventKind = EventKind::Escalation;
}

/// A finding's severity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// Must be fixed (or dropped by the tie-breaker) before merging.
    Blocking,
    /// May be declined with a reason.
    Nit,
}

impl Severity {
    pub fn as_str(self) -> &'static str {
        match self {
            Severity::Blocking => "blocking",
            Severity::Nit => "nit",
        }
    }
}

impl fmt::Display for Severity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One review finding, as the reviewer submits it and the event keeps it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Finding {
    /// `R<round>.<k>`, e.g. `R1.2`. Never reused.
    pub id: String,
    pub severity: Severity,
    /// The file, relative to the repo root.
    pub file: String,
    /// The line in the new version of the file, from 1.
    pub line: u64,
    /// One line: what is wrong.
    pub summary: String,
    /// The full explanation, posted as the inline comment.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body: String,
}

/// The round and number in a finding id: `R1.2` is `(1, 2)`. Both are
/// positive, written without leading zeros.
pub fn parse_finding_id(id: &str) -> Option<(u32, u32)> {
    let (round, k) = id.strip_prefix('R')?.split_once('.')?;
    let number = |s: &str| -> Option<u32> {
        let valid = !s.is_empty() && s.chars().all(|c| c.is_ascii_digit()) && !s.starts_with('0');
        valid.then(|| s.parse().ok()).flatten()
    };
    Some((number(round)?, number(k)?))
}

/// The id of finding `k` in `round`.
pub fn finding_id(round: u32, k: u32) -> String {
    format!("R{round}.{k}")
}

/// The first line of an inline review comment for a finding, so a command
/// reading the PR's review comments can map each finding to its thread
/// ([`inline_finding_id`]).
pub fn inline_comment_body(finding: &Finding) -> String {
    let mut text = format!(
        "**{}** ({}) {}",
        finding.id, finding.severity, finding.summary
    );
    if !finding.body.is_empty() {
        text.push_str("\n\n");
        text.push_str(&finding.body);
    }
    text
}

/// The finding id an inline comment written by [`inline_comment_body`]
/// starts with.
pub fn inline_finding_id(comment: &str) -> Option<String> {
    let id = comment.trim_start().strip_prefix("**")?.split_once("**")?.0;
    parse_finding_id(id).map(|_| id.to_string())
}

/// A review's verdict, derived from its findings ([`Review::new`]).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewVerdict {
    /// No blocking findings.
    Approved,
    /// At least one blocking finding.
    Changes,
}

/// `review`: the one full review of the PR, round 1.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Review {
    /// Always 1: later rounds are fix checks.
    pub round: u32,
    pub verdict: ReviewVerdict,
    /// The PR head reviewed.
    pub head: String,
    #[serde(default)]
    pub findings: Vec<Finding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

impl Payload for Review {
    const KIND: EventKind = EventKind::Review;
}

impl Review {
    /// The full review at `head`, with its verdict derived from the
    /// findings.
    pub fn new(head: impl Into<String>, findings: Vec<Finding>, agent: Option<String>) -> Self {
        Review {
            round: 1,
            verdict: verdict_for(&findings),
            head: head.into(),
            findings,
            agent,
        }
    }
}

/// `changes` when any finding is blocking, else `approved`.
pub fn verdict_for(findings: &[Finding]) -> ReviewVerdict {
    if findings.iter().any(|f| f.severity == Severity::Blocking) {
        ReviewVerdict::Changes
    } else {
        ReviewVerdict::Approved
    }
}

/// What the developer did about a finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResponseAction {
    /// Fixed, and pushed.
    Fixed,
    /// Not fixed, with a reason. Nits only (ADR 0013's rule for findings).
    Declined,
    /// Argued against. Blocking findings only; the tie-breaker rules.
    Disputed,
}

impl ResponseAction {
    pub fn as_str(self) -> &'static str {
        match self {
            ResponseAction::Fixed => "fixed",
            ResponseAction::Declined => "declined",
            ResponseAction::Disputed => "disputed",
        }
    }
}

/// The developer's response to one finding.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FindingResponse {
    pub id: String,
    pub action: ResponseAction,
    /// What was done, why it was declined, or the argument.
    #[serde(default)]
    pub note: String,
}

/// `response`: the developer's response to findings, after pushing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Response {
    /// The PR head after the developer's push.
    pub head: String,
    pub responses: Vec<FindingResponse>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

impl Payload for Response {
    const KIND: EventKind = EventKind::Response;
}

/// The tie-breaker's ruling on a disputed finding (ADR 0007).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RulingKind {
    /// The finding stands: it becomes `must_fix`.
    #[serde(alias = "FIX")]
    Fix,
    /// The finding is dropped.
    #[serde(alias = "DROP")]
    Drop,
}

impl RulingKind {
    pub fn as_str(self) -> &'static str {
        match self {
            RulingKind::Fix => "fix",
            RulingKind::Drop => "drop",
        }
    }
}

/// One ruling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ruling {
    pub id: String,
    pub ruling: RulingKind,
    #[serde(default)]
    pub reason: String,
}

/// `ruling`: the tie-breaker's rulings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Rulings {
    pub rulings: Vec<Ruling>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

impl Payload for Rulings {
    const KIND: EventKind = EventKind::Ruling;
}

/// A fix check's result for one finding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FixResult {
    /// The fix holds at the head.
    Verified,
    /// The fix isn't done: the finding goes back to `open`.
    NotDone,
}

/// One fix check result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixCheckResult {
    pub id: String,
    pub result: FixResult,
    #[serde(default)]
    pub note: String,
}

/// `fix_check`: the reviewer checks fixes at `head`. Round 2 onwards; new
/// findings it raises take ids in its round.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FixCheck {
    pub round: u32,
    /// The PR head checked.
    pub head: String,
    #[serde(default)]
    pub results: Vec<FixCheckResult>,
    /// New findings, e.g. a regression after a push.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub findings: Vec<Finding>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

impl Payload for FixCheck {
    const KIND: EventKind = EventKind::FixCheck;
}

/// A QA verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QaVerdict {
    Pass,
    Fail,
}

impl QaVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            QaVerdict::Pass => "pass",
            QaVerdict::Fail => "fail",
        }
    }
}

/// `qa`: a QA result at `head`. The notes are the event's markdown.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Qa {
    pub head: String,
    pub verdict: QaVerdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

impl Payload for Qa {
    const KIND: EventKind = EventKind::Qa;
}

/// `merge_approval`: a human approves merging the PR at `head`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeApproval {
    pub head: String,
    /// The human's login.
    pub by: String,
    /// `chat` when written by `pr approve --by` after the human's words in
    /// chat ([`VIA_CHAT`](crate::spec::events::VIA_CHAT)).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
}

impl Payload for MergeApproval {
    const KIND: EventKind = EventKind::MergeApproval;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finding_ids_parse_strictly() {
        assert_eq!(parse_finding_id("R1.2"), Some((1, 2)));
        assert_eq!(parse_finding_id("R12.30"), Some((12, 30)));
        for bad in [
            "R1", "R1.", "R.1", "r1.1", "R0.1", "R1.0", "R01.1", "R1.1a", "R1.-1", "",
        ] {
            assert_eq!(parse_finding_id(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn inline_comment_carries_the_finding_id() {
        let f = Finding {
            id: "R1.3".into(),
            severity: Severity::Nit,
            file: "a.rs".into(),
            line: 3,
            summary: "Rename".into(),
            body: "Because.".into(),
        };
        let body = inline_comment_body(&f);
        assert_eq!(body, "**R1.3** (nit) Rename\n\nBecause.");
        assert_eq!(inline_finding_id(&body).as_deref(), Some("R1.3"));
        assert_eq!(inline_finding_id("**bold** text"), None);
    }

    #[test]
    fn rulings_accept_the_tie_breakers_capitals() {
        let r: Ruling = serde_json::from_str(r#"{"id":"R1.1","ruling":"FIX"}"#).unwrap();
        assert_eq!(r.ruling, RulingKind::Fix);
        assert_eq!(serde_json::to_value(r.ruling).unwrap(), "fix");
    }

    #[test]
    fn escalation_actions_are_tagged() {
        let e = Escalation::Resolve {
            by: "david".into(),
            via: None,
            findings: [("R1.1".to_string(), 2)].into(),
            escalations: vec![],
            drift: vec![],
        };
        let json = serde_json::to_string(&e).unwrap();
        assert_eq!(
            json,
            r#"{"action":"resolve","by":"david","findings":{"R1.1":2}}"#
        );
    }
}
