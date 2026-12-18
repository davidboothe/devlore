//! The spec reducer: a spec's state from its issue comments (spec.md, "Spec
//! lifecycle"; forge.md, "Events" and trust rules; issue #10).
//!
//! The reducer reads comments only, never labels: labels are a projection
//! of [`State`] that commands keep in sync ([`State::label`]).
//!
//! # Trust rules
//!
//! - Agent events (`spec_start`, `spec_submit`, `spec_review`,
//!   `review_request`, `change_request`) count only from an identity login.
//! - Human events (`spec_approval`, and the approval line in a plain
//!   comment) count only from a trusted human ([`human_trust`]): an account
//!   that is not an identity and has write access or higher, as the caller
//!   looked it up ([`Trust::permissions`]). A `spec_approval` also counts
//!   from the agent identity with `"via":"chat"`.
//! - A non-chat `spec_approval` counts only when its `by` is the comment's
//!   author.
//! - An approval (line or event) counts only while the spec is
//!   `awaiting_approval`, and only when it pins the handed-off hash (the
//!   line's 12-digit prefix of it, an event's full hash); any other time it
//!   is ignored ("not awaiting approval", "stale: not the handed-off
//!   hash") and the state is unchanged.
//! - A `spec_review` counts only while the spec is in `ai_review` and only
//!   for the submitted hash; otherwise it is ignored ("stale: not the
//!   submitted hash"), though its round number is still used up.
//! - A `spec_submit` counts only from a draft: one made while the spec was
//!   in `ai_review`, `awaiting_approval` or `approved` at the submitted hash
//!   is ignored, so it can't clear a pinned approval.
//! - An edited comment never counts.
//!
//! Anything that doesn't count is listed in [`SpecState::ignored`] with the
//! reason, for `doctor`. Events of other kinds (PR reviews, drift, ...)
//! aren't spec events and are skipped without a report.
//!
//! # States
//!
//! Events move the state in order: `spec_submit` → `ai_review`;
//! `spec_review` with gaps → `draft`; `review_request` →
//! `awaiting_approval`; `change_request` → `draft`; an approval →
//! `approved`. Then the current body hash is checked: an approval that
//! doesn't pin it is stale and the state is `draft`; so is a hand-off or a
//! submit at another hash.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use super::approval::{parse_approval_line, pins};
use super::events::{
    AcFingerprint, ChangeRequests, Gap, Outcome, Payload, ReviewRequest, SpecApproval, SpecReview,
    SpecStart, SpecSubmit, VIA_CHAT, VIA_FORGE, Verdict, change_request_number,
};
use super::validate::{HandoffRecord, History};
use crate::config::Config;
use crate::event::{EventKind, Parsed, parse};

/// One issue comment, as the reducer needs it. Build it from a forge
/// `Comment`: `author`, `body`, `id`, and `edited: comment.is_edited()`.
/// Deserializes from `{"id", "author", "body", "edited"?}` (test fixtures).
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct Comment {
    /// The forge's comment id, echoed in [`Ignored`].
    pub id: u64,
    /// The author's login.
    pub author: String,
    /// The full markdown, marker line included.
    pub body: String,
    /// Edited after it was posted.
    #[serde(default)]
    pub edited: bool,
}

/// A forge account's permission on the repo, looked up by the caller (core
/// has no network). Map the forge's levels onto these: GitHub `maintain` is
/// [`Permission::Write`], `triage` is [`Permission::Read`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Permission {
    Admin,
    Write,
    Read,
    /// No access at all.
    None,
    /// The lookup failed, or wasn't made.
    Unknown,
}

/// Who is who: the logins of every identity, the agent identity's, and the
/// repo permission of each non-identity author whose human event matters.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Trust {
    /// Every `identities.*.user`, lowercased.
    pub identities: BTreeSet<String>,
    /// `identities.agent.user`, lowercased, when configured.
    pub agent: Option<String>,
    /// `identities.reviewer.user`, lowercased, when configured: the account
    /// that writes reviews, fix checks and rulings (forge.md, "Identities").
    pub reviewer: Option<String>,
    /// Repo permission by lowercased login. A login missing here counts as
    /// [`Permission::Unknown`]. [`permission_lookups`] lists the logins to
    /// look up.
    pub permissions: BTreeMap<String, Permission>,
}

impl Trust {
    /// Trust from logins as configured (case is ignored).
    pub fn new<I, S>(identities: I, agent: Option<&str>) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Trust {
            identities: identities
                .into_iter()
                .map(|s| s.as_ref().to_lowercase())
                .collect(),
            agent: agent.map(str::to_lowercase),
            reviewer: None,
            permissions: BTreeMap::new(),
        }
    }

    /// Names the reviewer identity's login (case is ignored).
    pub fn with_reviewer(mut self, login: Option<&str>) -> Self {
        self.reviewer = login.map(str::to_lowercase);
        self
    }

    /// Records a login's repo permission (case is ignored).
    pub fn with_permission(mut self, login: &str, permission: Permission) -> Self {
        self.permissions.insert(login.to_lowercase(), permission);
        self
    }

    /// A login's recorded permission; [`Permission::Unknown`] if none.
    pub fn permission(&self, login: &str) -> Permission {
        self.permissions
            .get(&login.to_lowercase())
            .copied()
            .unwrap_or(Permission::Unknown)
    }

    /// Trust from `identities.*.user` in config; the agent identity is the
    /// one keyed `agent`.
    pub fn from_config(config: &Config) -> Self {
        let identities = config.identities.as_ref();
        let logins = identities
            .into_iter()
            .flat_map(|ids| ids.values())
            .filter_map(|id| id.user.clone());
        let agent = identities
            .and_then(|ids| ids.get("agent"))
            .and_then(|id| id.user.as_deref());
        let reviewer = identities
            .and_then(|ids| ids.get("reviewer"))
            .and_then(|id| id.user.as_deref());
        Trust::new(logins, agent).with_reviewer(reviewer)
    }

    /// Whether `login` is a devlore identity (case is ignored).
    pub fn is_identity(&self, login: &str) -> bool {
        self.identities.contains(&login.to_lowercase())
    }

    /// Whether `login` is the reviewer identity (case is ignored); with no
    /// reviewer configured, the agent identity writes the reviewer's
    /// events.
    pub fn is_reviewer(&self, login: &str) -> bool {
        let reviewer = self.reviewer.as_deref().or(self.agent.as_deref());
        reviewer == Some(login.to_lowercase().as_str())
    }

    /// Whether `login` is the agent identity (case is ignored).
    pub fn is_agent(&self, login: &str) -> bool {
        self.agent.as_deref() == Some(login.to_lowercase().as_str())
    }
}

/// The one trust rule for human events (an approval, the approval line):
/// `Ok` when `login` is a trusted human, otherwise why not, phrased to
/// follow "from" (`identity account `reviewer``). A trusted human is an
/// account that is not a devlore identity and has write access or higher
/// (forge.md, trust rules; decided by the owner in #10). The personal
/// `human` key is not what this checks.
pub fn human_trust(login: &str, trust: &Trust) -> Result<(), String> {
    if trust.is_identity(login) {
        return Err(format!("identity account `{login}`"));
    }
    match trust.permission(login) {
        Permission::Admin | Permission::Write => Ok(()),
        Permission::Read | Permission::None => Err(format!("`{login}`: no write access")),
        Permission::Unknown => Err(format!("`{login}`: permission lookup failed")),
    }
}

/// The non-identity authors whose repo permission the reducer will need:
/// those of unedited comments carrying the approval line or a
/// `spec_approval` event, lowercased. The caller looks each up and fills
/// [`Trust::permissions`].
pub fn permission_lookups(comments: &[Comment], trust: &Trust) -> BTreeSet<String> {
    comments
        .iter()
        .filter(|c| !c.edited && !trust.is_identity(&c.author))
        .filter(|c| match parse(&c.body) {
            Parsed::Event(e) => e.kind == EventKind::SpecApproval,
            Parsed::NotAnEvent => parse_approval_line(&c.body).is_some(),
            Parsed::Ignored { .. } => false,
        })
        .map(|c| c.author.to_lowercase())
        .collect()
}

/// A spec's state (spec.md's lifecycle diagram).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum State {
    Draft,
    AiReview,
    AwaitingApproval,
    Approved,
}

impl State {
    pub const ALL: [State; 4] = [
        State::Draft,
        State::AiReview,
        State::AwaitingApproval,
        State::Approved,
    ];

    /// The state's name, as `spec` commands print it.
    pub fn as_str(self) -> &'static str {
        match self {
            State::Draft => "draft",
            State::AiReview => "ai_review",
            State::AwaitingApproval => "awaiting_approval",
            State::Approved => "approved",
        }
    }

    /// The label that projects this state (ADR 0014).
    pub fn label(self) -> &'static str {
        match self {
            State::Draft => "devlore/spec:draft",
            State::AiReview => "devlore/spec:ai-review",
            State::AwaitingApproval => "devlore/spec:awaiting-approval",
            State::Approved => "devlore/spec:approved",
        }
    }
}

impl fmt::Display for State {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An AI review result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewRecord {
    pub hash: String,
    pub round: u32,
    pub verdict: Verdict,
    pub gaps: Vec<Gap>,
    pub agent: Option<String>,
}

/// A change request and how it was closed, if it was.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ChangeRequestState {
    pub id: String,
    pub text: String,
    pub outcome: Option<(Outcome, String)>,
}

/// An approval that counted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Approval {
    /// The approved body hash, or the prefix an approval line gave.
    pub hash: String,
    /// The human's login: `by` from the event, or the approval line's author.
    pub by: String,
    /// `chat` (spec approve --by), `forge` (the approval line), or the
    /// event's own `via`, if any.
    pub via: Option<String>,
}

/// A comment that looked like a spec event but didn't count.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ignored {
    pub comment_id: u64,
    pub author: String,
    /// The event kind (`spec_approval`, ...), `approval_line`, or what the
    /// marker said when the kind is unknown; `None` for a malformed marker.
    pub kind: Option<String>,
    pub reason: String,
}

/// What the reducer reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpecState {
    pub state: State,
    /// A `spec_start` event was seen.
    pub started: bool,
    /// The original request's hash, from the first `spec_start`.
    pub request_hash: Option<String>,
    /// The request text: the first `spec_start`'s markdown after the marker.
    pub request_text: Option<String>,
    /// The hash of the latest submit.
    pub submitted: Option<String>,
    /// The latest AI review, passed or not.
    pub last_review: Option<ReviewRecord>,
    /// The latest passing AI review, unless gaps came after it.
    pub ai_pass: Option<ReviewRecord>,
    /// In `ai_review` with a pass at the current hash (the `ai_passed`
    /// substate hand-off needs).
    pub ai_passed: bool,
    /// Every hand-off, in order.
    pub handoffs: Vec<ReviewRequest>,
    /// Every change request, in order.
    pub change_requests: Vec<ChangeRequestState>,
    /// The number for the next change request (`C<n>`).
    pub next_change_request: u32,
    /// The round for the next AI review.
    pub next_review_round: u32,
    /// The round for the next hand-off.
    pub next_handoff_round: u32,
    /// The approval in force, stale or not.
    pub approval: Option<Approval>,
    /// The approval doesn't pin the current body hash; the state is `draft`.
    pub stale_approval: bool,
    /// Comments that didn't count, and why.
    pub ignored: Vec<Ignored>,
}

impl SpecState {
    /// Change requests with no outcome yet.
    pub fn open_change_requests(&self) -> Vec<&ChangeRequestState> {
        self.change_requests
            .iter()
            .filter(|cr| cr.outcome.is_none())
            .collect()
    }

    /// What validation needs from the history: the AC fingerprints at each
    /// hand-off and the recorded request hash.
    pub fn history(&self) -> History {
        History {
            handoffs: self
                .handoffs
                .iter()
                .enumerate()
                .map(|(i, h)| HandoffRecord {
                    number: i + 1,
                    acs: h
                        .acs
                        .iter()
                        .filter_map(|(id, fp)| Some((id.parse().ok()?, fp.clone())))
                        .collect::<BTreeMap<u64, AcFingerprint>>(),
                })
                .collect(),
            request_hash: self.request_hash.clone(),
        }
    }
}

/// Why a review result was ignored: it isn't for the body under review.
const STALE_SUBMIT: &str = "stale: not the submitted hash";

/// Why an approval was ignored: it names another hash than the one handed
/// off, so the human approved something else than what they were shown.
const STALE_HANDOFF: &str = "stale: not the handed-off hash";

/// Why an approval was ignored: it came while the spec wasn't handed off.
fn not_awaiting(state: State) -> String {
    format!("not awaiting approval (the spec was {state})")
}

/// Reduces an issue's comments, oldest first, given the current body hash.
pub fn reduce(comments: &[Comment], trust: &Trust, current_hash: &str) -> SpecState {
    let mut s = SpecState {
        state: State::Draft,
        started: false,
        request_hash: None,
        request_text: None,
        submitted: None,
        last_review: None,
        ai_pass: None,
        ai_passed: false,
        handoffs: Vec::new(),
        change_requests: Vec::new(),
        next_change_request: 1,
        next_review_round: 1,
        next_handoff_round: 1,
        approval: None,
        stale_approval: false,
        ignored: Vec::new(),
    };
    let mut handoff_hash: Option<String> = None;

    for c in comments {
        let ignore = |s: &mut SpecState, kind: Option<&str>, reason: String| {
            s.ignored.push(Ignored {
                comment_id: c.id,
                author: c.author.clone(),
                kind: kind.map(str::to_string),
                reason,
            });
        };
        let event = match parse(&c.body) {
            Parsed::Event(event) => event,
            Parsed::NotAnEvent => {
                let Some(prefix) = parse_approval_line(&c.body) else {
                    continue;
                };
                let kind = Some("approval_line");
                if c.edited {
                    ignore(&mut s, kind, "edited after posting".into());
                } else if let Err(why) = human_trust(&c.author, trust) {
                    ignore(&mut s, kind, format!("approval line from {why}"));
                } else if s.state != State::AwaitingApproval {
                    let reason = not_awaiting(s.state);
                    ignore(&mut s, kind, reason);
                } else if !handoff_hash.as_deref().is_some_and(|h| pins(&prefix, h)) {
                    ignore(&mut s, kind, STALE_HANDOFF.into());
                } else {
                    s.approval = Some(Approval {
                        hash: prefix,
                        by: c.author.clone(),
                        via: Some(VIA_FORGE.into()),
                    });
                    s.stale_approval = false;
                    s.state = State::Approved;
                }
                continue;
            }
            Parsed::Ignored { reason, raw } => {
                let kind = raw
                    .as_ref()
                    .and_then(|r| r.get("kind"))
                    .and_then(|k| k.as_str());
                ignore(&mut s, kind, reason.as_str().to_string());
                continue;
            }
        };
        let kind = event.kind.as_str();
        let is_spec_event = matches!(
            event.kind,
            EventKind::SpecStart
                | EventKind::SpecSubmit
                | EventKind::SpecReview
                | EventKind::ReviewRequest
                | EventKind::ChangeRequest
                | EventKind::SpecApproval
        );
        if !is_spec_event {
            continue;
        }
        if c.edited {
            ignore(&mut s, Some(kind), "edited after posting".into());
            continue;
        }
        if event.kind == EventKind::SpecApproval {
            let approval = match SpecApproval::from_event(&event) {
                Ok(a) => a,
                Err(e) => {
                    ignore(&mut s, Some(kind), format!("malformed: {e}"));
                    continue;
                }
            };
            let via_chat = approval.via.as_deref() == Some(VIA_CHAT);
            let chat = via_chat && trust.is_agent(&c.author);
            if !chat && let Err(why) = human_trust(&c.author, trust) {
                let reason = if trust.is_agent(&c.author) {
                    format!(
                        "approval from agent identity `{}` without \"via\":\"chat\"",
                        c.author
                    )
                } else {
                    format!("human event from {why}")
                };
                ignore(&mut s, Some(kind), reason);
                continue;
            }
            if !chat && !approval.by.eq_ignore_ascii_case(&c.author) {
                let reason = format!(
                    "approval by `{}` posted from `{}`: only the approver may post it",
                    approval.by, c.author
                );
                ignore(&mut s, Some(kind), reason);
                continue;
            }
            if s.state != State::AwaitingApproval {
                let reason = not_awaiting(s.state);
                ignore(&mut s, Some(kind), reason);
                continue;
            }
            if !handoff_hash
                .as_deref()
                .is_some_and(|h| pins(&approval.hash, h))
            {
                ignore(&mut s, Some(kind), STALE_HANDOFF.into());
                continue;
            }
            s.approval = Some(Approval {
                hash: approval.hash,
                by: approval.by,
                via: approval.via,
            });
            s.stale_approval = false;
            s.state = State::Approved;
            continue;
        }

        // Agent events.
        if !trust.is_identity(&c.author) {
            let reason = format!(
                "agent event from `{}`, which is not a devlore identity",
                c.author
            );
            ignore(&mut s, Some(kind), reason);
            continue;
        }
        let result = match event.kind {
            EventKind::SpecStart => SpecStart::from_event(&event).map(|start| {
                if s.started {
                    ignore(&mut s, Some(kind), "the spec was already started".into());
                } else {
                    s.started = true;
                    s.request_hash = Some(start.request_hash);
                    s.request_text = Some(event.body.trim_start_matches('\n').to_string());
                }
            }),
            EventKind::SpecSubmit => SpecSubmit::from_event(&event).map(|submit| {
                // The state as it stood for the submitted body: a step
                // taken at another hash no longer held when it was edited.
                let held = match s.state {
                    State::Approved => s
                        .approval
                        .as_ref()
                        .is_some_and(|a| pins(&a.hash, &submit.hash)),
                    State::AwaitingApproval => handoff_hash.as_deref() == Some(&submit.hash),
                    State::AiReview => s.submitted.as_deref() == Some(&submit.hash),
                    State::Draft => false,
                };
                if held {
                    let reason = format!(
                        "submitted while {} at the same hash: only a draft can be submitted",
                        s.state
                    );
                    ignore(&mut s, Some(kind), reason);
                    return;
                }
                for change in submit.changes {
                    if let Some(cr) = s.change_requests.iter_mut().find(|cr| cr.id == change.id) {
                        cr.outcome = Some((change.outcome, change.note));
                    }
                }
                s.submitted = Some(submit.hash);
                s.approval = None;
                s.stale_approval = false;
                s.state = State::AiReview;
            }),
            EventKind::SpecReview => SpecReview::from_event(&event).map(|review| {
                let record = ReviewRecord {
                    hash: review.hash,
                    round: review.round,
                    verdict: review.verdict,
                    gaps: review.gaps,
                    agent: review.agent,
                };
                // Rounds stay unique even for results that don't count.
                s.next_review_round = s.next_review_round.max(record.round + 1);
                if s.state != State::AiReview
                    || s.submitted.as_deref() != Some(record.hash.as_str())
                {
                    ignore(&mut s, Some(kind), STALE_SUBMIT.into());
                    return;
                }
                match record.verdict {
                    Verdict::Passed => s.ai_pass = Some(record.clone()),
                    Verdict::Gaps => {
                        s.ai_pass = None;
                        s.state = State::Draft;
                    }
                }
                s.last_review = Some(record);
            }),
            EventKind::ReviewRequest => ReviewRequest::from_event(&event).map(|handoff| {
                s.next_handoff_round = s.next_handoff_round.max(handoff.round + 1);
                handoff_hash = Some(handoff.hash.clone());
                s.handoffs.push(handoff);
                s.state = State::AwaitingApproval;
            }),
            EventKind::ChangeRequest => ChangeRequests::from_event(&event).map(|crs| {
                for cr in crs.requests {
                    if let Some(n) = change_request_number(&cr.id) {
                        s.next_change_request = s.next_change_request.max(n + 1);
                    }
                    s.change_requests.push(ChangeRequestState {
                        id: cr.id,
                        text: cr.text,
                        outcome: None,
                    });
                }
                s.approval = None;
                s.stale_approval = false;
                s.state = State::Draft;
            }),
            _ => unreachable!("only spec events reach here"),
        };
        if let Err(e) = result {
            ignore(&mut s, Some(kind), format!("malformed: {e}"));
        }
    }

    // The current body hash decides whether the last step still holds.
    match s.state {
        State::Approved => {
            let pinned = s
                .approval
                .as_ref()
                .is_some_and(|a| pins(&a.hash, current_hash));
            if !pinned {
                s.stale_approval = true;
                s.state = State::Draft;
            }
        }
        State::AwaitingApproval if handoff_hash.as_deref() != Some(current_hash) => {
            s.state = State::Draft;
        }
        State::AiReview if s.submitted.as_deref() != Some(current_hash) => {
            s.state = State::Draft;
        }
        _ => {}
    }
    s.ai_passed =
        s.state == State::AiReview && s.ai_pass.as_ref().is_some_and(|p| p.hash == current_hash);
    s
}
