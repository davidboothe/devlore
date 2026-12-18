//! The fields of each spec lifecycle event (forge.md, "Events"; issue #10).
//!
//! Each payload type converts to and from an [`Event`]'s fields, so the
//! commands that write events and the reducer that reads them agree on one
//! shape. Fields the type doesn't know (`actor`, `agent`, ...) are allowed
//! and ignored when reading.

use std::collections::BTreeMap;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};

use super::model::{Ac, Spec};
use super::render::tidy;
use crate::event::{Event, EventKind};
use crate::hash::body_hash;

/// A spec event's fields, typed.
pub trait Payload: Serialize + DeserializeOwned {
    /// The event kind this payload belongs to.
    const KIND: EventKind;

    /// An event carrying this payload. `id` is the `ev_…` id the binary
    /// generated; `body` is the readable markdown after the marker.
    fn to_event(&self, id: impl Into<String>, body: impl Into<String>) -> Event {
        let Value::Object(fields) = serde_json::to_value(self).expect("payloads serialize") else {
            unreachable!("payloads are structs");
        };
        Event {
            id: id.into(),
            kind: Self::KIND,
            fields,
            body: body.into(),
        }
    }

    /// Reads the payload from an event of [`Self::KIND`]. Fails with
    /// serde's message when a field is missing or has the wrong type.
    fn from_event(event: &Event) -> Result<Self, String> {
        if event.kind != Self::KIND {
            return Err(format!("expected a {} event", Self::KIND));
        }
        serde_json::from_value(Value::Object(event.fields.clone())).map_err(|e| e.to_string())
    }
}

/// `spec_start`: the original request was recorded. The event's markdown
/// carries the request text verbatim.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecStart {
    /// [`request_hash`] of the request text.
    pub request_hash: String,
}

impl Payload for SpecStart {
    const KIND: EventKind = EventKind::SpecStart;
}

/// The hash recorded for an original request: the body hash of the text as
/// the original-request block holds it (surrounding blank lines dropped).
/// `spec start` records it; validation recomputes it from the body.
pub fn request_hash(text: &str) -> String {
    body_hash(tidy(text))
}

/// `spec_submit`: the author submits the spec for AI review at `hash`,
/// closing change requests.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecSubmit {
    /// The body hash submitted.
    pub hash: String,
    /// Outcomes for change requests, by id.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changes: Vec<ChangeOutcome>,
}

impl Payload for SpecSubmit {
    const KIND: EventKind = EventKind::SpecSubmit;
}

/// How the author closed one change request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeOutcome {
    /// `C1`, `C2`, ...
    pub id: String,
    pub outcome: Outcome,
    /// What was done, or why it was declined (shown to the human).
    #[serde(default)]
    pub note: String,
}

/// A change request's outcome (ADR 0013).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Done,
    Declined,
}

impl Outcome {
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Done => "done",
            Outcome::Declined => "declined",
        }
    }
}

/// `spec_review`: the AI spec review's result at `hash`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecReview {
    /// The body hash reviewed.
    pub hash: String,
    /// The review round, from 1.
    pub round: u32,
    pub verdict: Verdict,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub gaps: Vec<Gap>,
    /// The agent that reviewed, e.g. `codex`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

impl Payload for SpecReview {
    const KIND: EventKind = EventKind::SpecReview;
}

/// An AI review's verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Verdict {
    Passed,
    Gaps,
}

/// One gap the AI review found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Gap {
    pub category: GapCategory,
    pub text: String,
}

/// How a gap is sorted, as dl-spec's builder check sorts them.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GapCategory {
    /// Answered: fix the wording.
    Answered,
    /// The author's call: the author decides and records it.
    Author,
    /// The human's: must be asked.
    Human,
}

impl GapCategory {
    /// The heading the gaps comment lists it under.
    pub fn heading(self) -> &'static str {
        match self {
            GapCategory::Answered => "Answered",
            GapCategory::Author => "Author's call",
            GapCategory::Human => "Human's",
        }
    }
}

/// `review_request`: the spec is handed to the human at `hash`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewRequest {
    /// The body hash handed off.
    pub hash: String,
    /// The hand-off round, from 1.
    pub round: u32,
    /// Every AC id in the spec (as a string, `"1"`), with its fingerprint.
    #[serde(default)]
    pub acs: BTreeMap<String, AcFingerprint>,
}

impl Payload for ReviewRequest {
    const KIND: EventKind = EventKind::ReviewRequest;
}

/// What a hand-off remembers of one AC: short hashes of its normalized
/// WHEN and THEN, enough to tell an edit from a different criterion.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcFingerprint {
    pub when: String,
    pub then: String,
}

/// Normalizes AC text for fingerprints: trimmed, whitespace runs collapsed
/// to one space, lowercased.
pub fn normalize_ac_text(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn short_hash(text: &str) -> String {
    let digest = Sha256::digest(normalize_ac_text(text).as_bytes());
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

/// An AC's fingerprint.
pub fn fingerprint(ac: &Ac) -> AcFingerprint {
    AcFingerprint {
        when: short_hash(&ac.when),
        then: short_hash(&ac.then),
    }
}

/// The `acs` field of a hand-off: every AC that has an id, by id.
pub fn handoff_acs(spec: &Spec) -> BTreeMap<String, AcFingerprint> {
    spec.acs
        .iter()
        .filter_map(|ac| Some((ac.id?.to_string(), fingerprint(ac))))
        .collect()
}

/// `change_request`: the human's feedback, numbered.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeRequests {
    pub requests: Vec<ChangeRequest>,
}

impl Payload for ChangeRequests {
    const KIND: EventKind = EventKind::ChangeRequest;
}

/// One numbered change request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeRequest {
    /// `C1`, `C2`, ...: numbered across rounds.
    pub id: String,
    pub text: String,
}

/// The number in a change request id: `C3` is 3.
pub fn change_request_number(id: &str) -> Option<u32> {
    id.strip_prefix('C')?.parse().ok()
}

/// `spec_approval`: a human approves the spec at `hash`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpecApproval {
    /// The body hash approved.
    pub hash: String,
    /// The human's login.
    pub by: String,
    /// [`VIA_CHAT`] when written by `spec approve --by` after the human's
    /// words in chat.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub via: Option<String>,
}

impl Payload for SpecApproval {
    const KIND: EventKind = EventKind::SpecApproval;
}

/// The `via` of an approval recorded from chat.
pub const VIA_CHAT: &str = "chat";
/// The `via` the reducer reports for an approval line posted on the forge.
pub const VIA_FORGE: &str = "forge";
