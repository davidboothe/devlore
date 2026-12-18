//! The `devlore:v1` event marker (forge.md, "Events: how state is stored";
//! ADR 0004).
//!
//! Every comment devlore writes starts with one machine-readable line,
//! followed by readable markdown:
//!
//! ```text
//! <!-- devlore:v1 {"id":"ev_01J…","kind":"review","round":1,"verdict":"changes"} -->
//! **reviewer · codex** · Review round 1: changes requested
//! ```
//!
//! Only the first line can be a marker. [`parse`] never fails and never
//! panics: a comment is an [`Event`], [`Parsed::NotAnEvent`], or
//! [`Parsed::Ignored`] with the reason kept so `doctor` can report it. Fields
//! this version doesn't know are kept, so re-serializing an event written by
//! a newer binary loses nothing.
//!
//! Event ids are `ev_` followed by a ULID. Core never makes one: it has no
//! clock. The binary generates ids and core carries them as strings.

use std::fmt;

use serde_json::{Map, Value};

/// The event schema version this crate reads and writes.
pub const VERSION: u32 = 1;

/// The start of every marker, up to the version number.
const MARKER_START: &str = "<!-- devlore:v";
/// The end of every marker.
const MARKER_END: &str = "-->";

/// Every event kind devlore knows, from forge.md's list of where events
/// live: the spec lifecycle on issues and the review lifecycle on PRs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum EventKind {
    /// A spec is handed to a human for review.
    ReviewRequest,
    /// Numbered change requests on a spec.
    ChangeRequest,
    /// A human approves a spec at a body hash.
    SpecApproval,
    /// A drift check of the build against the approved spec.
    Drift,
    /// Something is escalated to a human.
    Escalation,
    /// A review round on a PR, with its verdict and findings.
    Review,
    /// The builder's response to review findings.
    Response,
    /// The tie-breaker's ruling on a disputed finding.
    Ruling,
    /// A check that a finding's fix holds.
    FixCheck,
    /// A QA result.
    Qa,
    /// A human approves a merge at a head.
    MergeApproval,
    /// A human's answer to a question devlore asked (`ask-human`).
    Decision,
    /// A spec is started: records the original request's hash.
    SpecStart,
    /// A spec is submitted for AI review at a body hash, with the author's
    /// change-request outcomes.
    SpecSubmit,
    /// The AI spec review's result at a body hash: passed, or gaps.
    SpecReview,
    /// The developer opened the issue's PR: records its number, branch,
    /// target branch and head (issue #11).
    PrOpen,
    /// devlore closed the issue after its PR merged into a branch other
    /// than the default one, linking the PR (issue #14).
    IssueClosed,
    /// The sequencer's blocker edges were recorded for a milestone's issues
    /// (`milestone deps submit`, issue #14).
    Sequence,
    /// The milestone runner started a role on the issue or PR (issue #14).
    RunRequest,
    /// The integration review of a milestone PR at a head (issue #14).
    IntegrationReview,
}

impl EventKind {
    /// Every known kind.
    pub const ALL: [EventKind; 20] = [
        EventKind::ReviewRequest,
        EventKind::ChangeRequest,
        EventKind::SpecApproval,
        EventKind::Drift,
        EventKind::Escalation,
        EventKind::Review,
        EventKind::Response,
        EventKind::Ruling,
        EventKind::FixCheck,
        EventKind::Qa,
        EventKind::MergeApproval,
        EventKind::Decision,
        EventKind::SpecStart,
        EventKind::SpecSubmit,
        EventKind::SpecReview,
        EventKind::PrOpen,
        EventKind::IssueClosed,
        EventKind::Sequence,
        EventKind::RunRequest,
        EventKind::IntegrationReview,
    ];

    /// The `kind` value in the marker JSON.
    pub fn as_str(self) -> &'static str {
        match self {
            EventKind::ReviewRequest => "review_request",
            EventKind::ChangeRequest => "change_request",
            EventKind::SpecApproval => "spec_approval",
            EventKind::Drift => "drift",
            EventKind::Escalation => "escalation",
            EventKind::Review => "review",
            EventKind::Response => "response",
            EventKind::Ruling => "ruling",
            EventKind::FixCheck => "fix_check",
            EventKind::Qa => "qa",
            EventKind::MergeApproval => "merge_approval",
            EventKind::Decision => "decision",
            EventKind::SpecStart => "spec_start",
            EventKind::SpecSubmit => "spec_submit",
            EventKind::SpecReview => "spec_review",
            EventKind::PrOpen => "pr_open",
            EventKind::IssueClosed => "issue_closed",
            EventKind::Sequence => "sequence",
            EventKind::RunRequest => "run_request",
            EventKind::IntegrationReview => "integration_review",
        }
    }

    /// The kind named by a marker's `kind` value, if this version knows it.
    pub fn from_name(name: &str) -> Option<EventKind> {
        EventKind::ALL
            .into_iter()
            .find(|kind| kind.as_str() == name)
    }
}

impl fmt::Display for EventKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One devlore event: the marker's fields and the markdown after it.
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    /// `ev_` followed by a ULID, generated by the binary.
    pub id: String,
    pub kind: EventKind,
    /// Every other marker field, known to this version or not. `id` and
    /// `kind` keys here are ignored when serializing: the struct fields win.
    pub fields: Map<String, Value>,
    /// The markdown after the marker line.
    pub body: String,
}

/// Why a comment that starts with a marker was not read as an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IgnoreReason {
    /// The marker line or its JSON doesn't parse, or `id` or `kind` is
    /// missing or not a string.
    Malformed,
    /// The marker is `devlore:vN` for a version this binary doesn't read.
    UnsupportedVersion,
    /// The `kind` is one this binary doesn't know.
    UnknownKind,
}

impl IgnoreReason {
    /// The reason as `doctor` reports it.
    pub fn as_str(self) -> &'static str {
        match self {
            IgnoreReason::Malformed => "malformed",
            IgnoreReason::UnsupportedVersion => "unsupported_version",
            IgnoreReason::UnknownKind => "unknown_kind",
        }
    }
}

impl fmt::Display for IgnoreReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// The result of parsing a comment.
#[derive(Debug, Clone, PartialEq)]
pub enum Parsed {
    Event(Event),
    /// The first line is not a `devlore:vN` marker.
    NotAnEvent,
    /// The first line is a marker, but it can't be read as an event.
    Ignored {
        reason: IgnoreReason,
        /// The marker's JSON object, when it parsed as one. Always present
        /// for [`IgnoreReason::UnknownKind`]; present for
        /// [`IgnoreReason::UnsupportedVersion`] when the payload is a JSON
        /// object; never present for [`IgnoreReason::Malformed`].
        raw: Option<Map<String, Value>>,
    },
}

/// Parses a comment body. Never panics and never fails.
pub fn parse(comment: &str) -> Parsed {
    let (first, body) = match comment.split_once('\n') {
        Some((first, body)) => (first, body),
        None => (comment, ""),
    };
    let line = first.trim();
    let Some(rest) = line.strip_prefix(MARKER_START) else {
        return Parsed::NotAnEvent;
    };

    let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    let (version, rest) = rest.split_at(digits);
    let payload = rest
        .strip_suffix(MARKER_END)
        .filter(|_| rest.starts_with(' '))
        .map(str::trim);
    if version.is_empty() {
        // `devlore:verbose`, say: not a `devlore:vN` marker at all.
        return Parsed::NotAnEvent;
    }
    if version != VERSION.to_string() {
        let raw = payload.and_then(json_object);
        return ignored(IgnoreReason::UnsupportedVersion, raw);
    }

    let Some(mut fields) = payload.and_then(json_object) else {
        return ignored(IgnoreReason::Malformed, None);
    };
    let (Some(Value::String(id)), Some(Value::String(kind))) =
        (fields.get("id"), fields.get("kind"))
    else {
        return ignored(IgnoreReason::Malformed, None);
    };
    let Some(kind) = EventKind::from_name(kind) else {
        return ignored(IgnoreReason::UnknownKind, Some(fields));
    };
    let id = id.clone();
    fields.remove("id");
    fields.remove("kind");
    Parsed::Event(Event {
        id,
        kind,
        fields,
        body: body.to_string(),
    })
}

fn ignored(reason: IgnoreReason, raw: Option<Map<String, Value>>) -> Parsed {
    Parsed::Ignored { reason, raw }
}

fn json_object(text: &str) -> Option<Map<String, Value>> {
    match serde_json::from_str(text) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

impl Event {
    /// The marker line, without a newline.
    ///
    /// The JSON is one line (serde_json escapes newlines in strings), and any
    /// `-->` or `--!>` inside a string is written as `--\u003e` or
    /// `--!\u003e` so it can't close the
    /// HTML comment early. Fields are written in key order, after `id` and
    /// `kind`.
    pub fn marker(&self) -> String {
        let mut object = Map::new();
        object.insert("id".into(), Value::String(self.id.clone()));
        object.insert("kind".into(), Value::String(self.kind.as_str().into()));
        let mut json =
            serde_json::to_string(&Value::Object(object)).expect("a JSON object always serializes");
        let rest: Map<String, Value> = self
            .fields
            .iter()
            .filter(|(key, _)| key.as_str() != "id" && key.as_str() != "kind")
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
        if !rest.is_empty() {
            let rest = serde_json::to_string(&Value::Object(rest))
                .expect("a JSON object always serializes");
            json.pop();
            json.push(',');
            json.push_str(&rest[1..]);
        }
        // `-->` and `--!>` both close an HTML comment (HTML5); `>` can only
        // occur inside a JSON string here, where `\u003e` means the same.
        let json = json
            .replace(MARKER_END, "--\\u003e")
            .replace("--!>", "--!\\u003e");
        format!("{MARKER_START}{VERSION} {json} {MARKER_END}")
    }

    /// The full comment: the marker line, a newline, then the body.
    pub fn to_comment(&self) -> String {
        format!("{}\n{}", self.marker(), self.body)
    }
}
