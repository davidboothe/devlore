//! Checks every submit command runs before it writes anything (issue #11,
//! Constraints), and the reducer runs again on every event it reads.
//!
//! Two steps, both pure:
//!
//! 1. **Parse** the role's JSON file strictly ([`parse_findings_file`],
//!    [`parse_response_file`], [`parse_rulings_file`],
//!    [`parse_fix_check_file`]): unknown keys, missing fields and wrong
//!    types are errors. The file formats:
//!
//!    ```text
//!    findings.json  {"findings": [{"id": "R1.1", "severity": "blocking"|"nit",
//!                                  "file": "app/export.ts", "line": 42,
//!                                  "summary": "…", "body": "…"?}]}
//!    response.json  {"responses": [{"id": "R1.1", "action": "fixed"|"declined"|"disputed",
//!                                   "note": "…"}]}
//!    rulings.json   {"rulings": [{"id": "R1.2", "ruling": "fix"|"drop", "reason": "…"}]}
//!    fixcheck.json  {"results": [{"id": "R1.1", "result": "verified"|"not_done", "note": "…"?}],
//!                    "findings": [ …as in findings.json, ids in the fix check's round… ]?}
//!    ```
//!
//! 2. **Validate** the payload against the PR's current
//!    [`BuildState`] ([`validate_review`], [`validate_response`],
//!    [`validate_rulings`], [`validate_fix_check`]): finding ids, severities,
//!    file and line, and which transitions the finding lifecycle allows.
//!
//! Every error is a [`ValidationError`]; a check returns all it found.

use std::collections::BTreeSet;
use std::fmt;

use serde::de::DeserializeOwned;
use serde_json::Value;

use super::events::{
    Finding, FindingResponse, FixCheck, FixCheckResult, FixResult, Response, ResponseAction,
    Review, Ruling, Rulings, Severity, parse_finding_id, verdict_for,
};
use super::reduce::{BuildState, FindingStatus};

/// What the developer sees when declining a blocking finding (AC14).
pub const ONLY_NITS_DECLINED: &str = "only nits can be declined";
/// What the developer sees when disputing a nit (AC14).
pub const ONLY_BLOCKING_DISPUTED: &str = "only blocking findings can be disputed";

/// One problem with a submission.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidationError {
    /// The finding it concerns, when it concerns one.
    pub finding: Option<String>,
    pub message: String,
}

impl ValidationError {
    fn new(finding: Option<&str>, message: impl Into<String>) -> Self {
        ValidationError {
            finding: finding.map(str::to_string),
            message: message.into(),
        }
    }
}

impl fmt::Display for ValidationError {
    /// `R1.1: only nits can be declined`, or the message alone.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.finding {
            Some(id) => write!(f, "{id}: {}", self.message),
            None => f.write_str(&self.message),
        }
    }
}

/// The result of a check: every error found.
pub type Checked<T = ()> = Result<T, Vec<ValidationError>>;

fn done(errors: Vec<ValidationError>) -> Checked {
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

// ---------------------------------------------------------------------------
// Strict parsing of the role's files.

const FINDING_KEYS: &[&str] = &["id", "severity", "file", "line", "summary", "body"];
const RESPONSE_KEYS: &[&str] = &["id", "action", "note"];
const RULING_KEYS: &[&str] = &["id", "ruling", "reason"];
const RESULT_KEYS: &[&str] = &["id", "result", "note"];

/// Parses `findings.json`.
pub fn parse_findings_file(text: &str) -> Checked<Vec<Finding>> {
    let root = parse_root(text, &["findings"])?;
    list(&root, "findings", FINDING_KEYS, true)
}

/// Parses the `review respond` file.
pub fn parse_response_file(text: &str) -> Checked<Vec<FindingResponse>> {
    let root = parse_root(text, &["responses"])?;
    list(&root, "responses", RESPONSE_KEYS, true)
}

/// Parses `rulings.json`.
pub fn parse_rulings_file(text: &str) -> Checked<Vec<Ruling>> {
    let root = parse_root(text, &["rulings"])?;
    list(&root, "rulings", RULING_KEYS, true)
}

/// Parses the `fixcheck submit` file: the results, and any new findings.
pub fn parse_fix_check_file(text: &str) -> Checked<(Vec<FixCheckResult>, Vec<Finding>)> {
    let root = parse_root(text, &["results", "findings"])?;
    let results = list(&root, "results", RESULT_KEYS, true);
    let findings = list(&root, "findings", FINDING_KEYS, false);
    match (results, findings) {
        (Ok(r), Ok(f)) => Ok((r, f)),
        (r, f) => Err(r.err().into_iter().chain(f.err()).flatten().collect()),
    }
}

fn parse_root(text: &str, keys: &[&str]) -> Checked<serde_json::Map<String, Value>> {
    let value: Value = serde_json::from_str(text)
        .map_err(|e| vec![ValidationError::new(None, format!("not valid JSON: {e}"))])?;
    let Value::Object(map) = value else {
        return Err(vec![ValidationError::new(None, "expected a JSON object")]);
    };
    let unknown: Vec<ValidationError> = map
        .keys()
        .filter(|k| !keys.contains(&k.as_str()))
        .map(|k| {
            let expected = keys.join("`, `");
            ValidationError::new(None, format!("unknown key `{k}` (expected `{expected}`)"))
        })
        .collect();
    if unknown.is_empty() {
        Ok(map)
    } else {
        Err(unknown)
    }
}

fn list<T: DeserializeOwned>(
    root: &serde_json::Map<String, Value>,
    key: &str,
    item_keys: &[&str],
    required: bool,
) -> Checked<Vec<T>> {
    let items = match root.get(key) {
        Some(Value::Array(items)) => items,
        Some(_) => {
            return Err(vec![ValidationError::new(
                None,
                format!("`{key}` must be a list"),
            )]);
        }
        None if required => {
            return Err(vec![ValidationError::new(None, format!("missing `{key}`"))]);
        }
        None => return Ok(Vec::new()),
    };
    let mut out = Vec::new();
    let mut errors = Vec::new();
    for (i, item) in items.iter().enumerate() {
        let id = item.get("id").and_then(Value::as_str);
        let at = |what: String| ValidationError::new(id, format!("{key}[{i}]: {what}"));
        let Value::Object(map) = item else {
            errors.push(at("expected an object".into()));
            continue;
        };
        let unknown: Vec<&String> = map
            .keys()
            .filter(|k| !item_keys.contains(&k.as_str()))
            .collect();
        if !unknown.is_empty() {
            for k in unknown {
                errors.push(at(format!("unknown key `{k}`")));
            }
            continue;
        }
        match serde_json::from_value::<T>(item.clone()) {
            Ok(t) => out.push(t),
            Err(e) => errors.push(at(e.to_string())),
        }
    }
    if errors.is_empty() {
        Ok(out)
    } else {
        Err(errors)
    }
}

// ---------------------------------------------------------------------------
// Validation against the PR's state.

/// Checks new findings for round `round`: ids `R<round>.1`, `R<round>.2`, …
/// in order, none already used on the PR; a relative file path; a line from
/// 1; a one-line summary.
pub fn validate_findings(findings: &[Finding], round: u32, state: &BuildState) -> Checked {
    let mut errors = Vec::new();
    for (i, f) in findings.iter().enumerate() {
        let id = Some(f.id.as_str());
        let expected = super::events::finding_id(round, i as u32 + 1);
        match parse_finding_id(&f.id) {
            None => errors.push(ValidationError::new(
                id,
                format!("a finding id is R<round>.<k>, e.g. {expected}"),
            )),
            Some(_) if state.finding(&f.id).is_some() => errors.push(ValidationError::new(
                id,
                "this id is already used on the PR: finding ids are never reused",
            )),
            Some(_) if f.id != expected => errors.push(ValidationError::new(
                id,
                format!(
                    "expected {expected}: round {round}'s findings are numbered from 1, in order"
                ),
            )),
            Some(_) => {}
        }
        if f.file.trim().is_empty() {
            errors.push(ValidationError::new(id, "`file` is empty"));
        } else if f.file.starts_with('/')
            || f.file.contains('\\')
            || f.file
                .split('/')
                .any(|part| part == ".." || part.is_empty())
        {
            errors.push(ValidationError::new(
                id,
                format!(
                    "`file` must be a path relative to the repo root, got `{}`",
                    f.file
                ),
            ));
        }
        if f.line == 0 {
            errors.push(ValidationError::new(id, "`line` counts from 1"));
        }
        if f.summary.trim().is_empty() {
            errors.push(ValidationError::new(id, "`summary` is empty"));
        } else if f.summary.contains('\n') {
            errors.push(ValidationError::new(id, "`summary` must be one line"));
        }
    }
    done(errors)
}

/// Checks the full review before `review submit` writes it: the PR has no
/// full review yet, round 1, the verdict matches the findings.
pub fn validate_review(review: &Review, state: &BuildState) -> Checked {
    let mut errors = Vec::new();
    if state.review.is_some() {
        errors.push(ValidationError::new(
            None,
            "the PR already has its full review: later rounds are fix checks",
        ));
    }
    if review.round != 1 {
        errors.push(ValidationError::new(None, "the full review is round 1"));
    }
    if review.head.is_empty() {
        errors.push(ValidationError::new(None, "`head` is empty"));
    }
    if review.verdict != verdict_for(&review.findings) {
        errors.push(ValidationError::new(
            None,
            "the verdict must be `changes` when a finding is blocking, else `approved`",
        ));
    }
    if let Err(e) = validate_findings(&review.findings, 1, state) {
        errors.extend(e);
    }
    done(errors)
}

/// Checks the developer's response (AC14): each finding exists; `declined`
/// only for nits, with a reason; `disputed` only for blocking findings,
/// with an argument, and not after a ruling; `fixed` only for `open` or
/// `must_fix` findings.
pub fn validate_response(response: &Response, state: &BuildState) -> Checked {
    let mut errors = Vec::new();
    if response.head.is_empty() {
        errors.push(ValidationError::new(None, "`head` is empty"));
    }
    if response.responses.is_empty() {
        errors.push(ValidationError::new(None, "no responses"));
    }
    let mut seen = BTreeSet::new();
    for r in &response.responses {
        let id = Some(r.id.as_str());
        let err = |m: String| ValidationError::new(id, m);
        if !seen.insert(r.id.as_str()) {
            errors.push(err("responded to twice".into()));
            continue;
        }
        let Some(f) = state.finding(&r.id) else {
            errors.push(err("no such finding on the PR".into()));
            continue;
        };
        let status = f.status;
        match r.action {
            ResponseAction::Declined if f.finding.severity != Severity::Nit => {
                errors.push(err(ONLY_NITS_DECLINED.into()));
            }
            ResponseAction::Disputed if f.finding.severity != Severity::Blocking => {
                errors.push(err(ONLY_BLOCKING_DISPUTED.into()));
            }
            ResponseAction::Disputed if f.ruling.is_some() => {
                errors.push(err(
                    "the tie-breaker already ruled on it: a ruling is final".into(),
                ));
            }
            ResponseAction::Fixed
                if !matches!(status, FindingStatus::Open | FindingStatus::MustFix) =>
            {
                errors.push(err(format!(
                    "it is {status}: only open or must_fix findings can be fixed"
                )));
            }
            ResponseAction::Declined | ResponseAction::Disputed
                if status != FindingStatus::Open =>
            {
                errors.push(err(format!(
                    "it is {status}: only open findings can be {}",
                    r.action.as_str()
                )));
            }
            ResponseAction::Declined if r.note.trim().is_empty() => {
                errors.push(err("a decline needs a reason in `note`".into()));
            }
            ResponseAction::Disputed if r.note.trim().is_empty() => {
                errors.push(err("a dispute needs an argument in `note`".into()));
            }
            _ => {}
        }
    }
    done(errors)
}

/// Checks the tie-breaker's rulings: each on a `disputed` finding, once,
/// with a reason.
pub fn validate_rulings(rulings: &Rulings, state: &BuildState) -> Checked {
    let mut errors = Vec::new();
    if rulings.rulings.is_empty() {
        errors.push(ValidationError::new(None, "no rulings"));
    }
    let mut seen = BTreeSet::new();
    for r in &rulings.rulings {
        let id = Some(r.id.as_str());
        if !seen.insert(r.id.as_str()) {
            errors.push(ValidationError::new(id, "ruled on twice"));
            continue;
        }
        match state.finding(&r.id) {
            None => errors.push(ValidationError::new(id, "no such finding on the PR")),
            Some(f) if f.status != FindingStatus::Disputed => errors.push(ValidationError::new(
                id,
                format!("it is {}: only disputed findings can be ruled on", f.status),
            )),
            Some(_) => {}
        }
        if r.reason.trim().is_empty() {
            errors.push(ValidationError::new(id, "a ruling needs a reason"));
        }
    }
    done(errors)
}

/// Checks a fix check: the full review exists; its round is the PR's next
/// ([`BuildState::next_round`]); every `fixed` finding has a result; results
/// only for `fixed` findings (`verified` is terminal), once each; new findings as
/// [`validate_findings`] in its round.
pub fn validate_fix_check(fix_check: &FixCheck, state: &BuildState) -> Checked {
    let mut errors = Vec::new();
    if state.review.is_none() {
        errors.push(ValidationError::new(
            None,
            "the PR has no full review yet: a fix check follows it",
        ));
    }
    if fix_check.round != state.next_round {
        errors.push(ValidationError::new(
            None,
            format!("this fix check is round {}", state.next_round),
        ));
    }
    if fix_check.head.is_empty() {
        errors.push(ValidationError::new(None, "`head` is empty"));
    }
    let mut seen = BTreeSet::new();
    for r in &fix_check.results {
        let id = Some(r.id.as_str());
        if !seen.insert(r.id.as_str()) {
            errors.push(ValidationError::new(id, "checked twice"));
            continue;
        }
        match state.finding(&r.id) {
            None => errors.push(ValidationError::new(id, "no such finding on the PR")),
            Some(f) if f.status != FindingStatus::Fixed => {
                // `verified` is terminal: a regression is a new finding.
                errors.push(ValidationError::new(
                    id,
                    format!(
                        "it is {}: only fixed findings can be fix-checked (a regression \
                         of a verified finding is a new finding)",
                        f.status
                    ),
                ));
            }
            Some(_) => {}
        }
        if r.result == FixResult::NotDone && r.note.trim().is_empty() {
            errors.push(ValidationError::new(
                id,
                "`not_done` needs a note saying what is missing",
            ));
        }
    }
    for f in &state.findings {
        if f.status == FindingStatus::Fixed && !seen.contains(f.finding.id.as_str()) {
            errors.push(ValidationError::new(
                Some(&f.finding.id),
                "it is fixed and needs a result",
            ));
        }
    }
    if let Err(e) = validate_findings(&fix_check.findings, fix_check.round, state) {
        errors.extend(e);
    }
    done(errors)
}
