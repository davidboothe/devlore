//! `devlore spec ...` (issue #10; spec.md, "Commands").
//!
//! Every command here fetches from the forge, calls `devlore_core::spec`
//! and writes. None of them holds spec logic: rendering, reading,
//! validation and the state reducer are core's.
//!
//! - The spec state is always computed from the issue's comments
//!   ([`load`]): each non-identity author of an approval is looked up with
//!   [`Forge::permission`], and a failed lookup counts as not trusted and is
//!   reported on stderr.
//! - Writes go through the handle passed in: the agent identity's for
//!   everything but `spec review submit`, which takes the reviewer's.
//! - After every write the `devlore/spec:*` labels are brought in line
//!   with the recomputed state ([`sync_labels`]). They are a projection
//!   only: nothing reads them.

use std::collections::{BTreeMap, BTreeSet};

use devlore_core::config::Config;
use devlore_core::config::model::AiReview;
use devlore_core::hash::body_hash;
use devlore_core::spec::approval::approval_line;
use devlore_core::spec::events::{
    ChangeOutcome, ChangeRequest, ChangeRequests, Gap, GapCategory, Outcome, Payload,
    ReviewRequest, SpecApproval, SpecReview, SpecStart, SpecSubmit, VIA_CHAT, Verdict, handoff_acs,
    request_hash,
};
use devlore_core::spec::model::{self, Spec};
use devlore_core::spec::read::read;
use devlore_core::spec::reduce::{
    self, Permission as TrustPermission, SpecState, State, Trust, permission_lookups,
};
use devlore_core::spec::render::{self, HEADER_PREFIX};
use devlore_core::spec::validate::{self, Diagnostic, History, has_errors, report, summary};
use devlore_forge::comment::new_event_id;
use devlore_forge::{
    ActorHeader, Comment, Forge, ForgeError, Issue, LabelSpec, NewComment, NewIssue, Permission,
};
use serde::Deserialize;

use crate::{Failure, InputFile, Output};

/// The identity that writes the author's events.
pub const AGENT: &str = "agent";
/// The identity that writes the AI review.
pub const REVIEWER: &str = "reviewer";
/// The role whose agent writes the spec (for the comment header).
pub const AUTHOR_ROLE: &str = "spec-author";
/// The role whose agent reviews the spec (for the comment header).
pub const REVIEWER_ROLE: &str = "spec-reviewer";

/// How many hex digits of a hash messages show.
const SHORT: usize = 8;
/// How many the summary lines show (the approval line's length).
const MEDIUM: usize = 12;

fn short(hash: &str, n: usize) -> &str {
    &hash[..hash.len().min(n)]
}

pub(crate) fn forge_err(err: ForgeError) -> Failure {
    Failure::Message(err.to_string())
}

pub(crate) fn fail(message: impl Into<String>) -> Failure {
    Failure::Message(message.into())
}

/// An issue with its comments and the spec state they give.
pub struct Loaded {
    pub issue: Issue,
    pub comments: Vec<reduce::Comment>,
    pub state: SpecState,
    /// The current body's hash.
    pub hash: String,
    /// Warnings for stderr: permission lookups that failed.
    pub warnings: String,
}

/// Maps the forge's permission onto the reducer's.
pub(crate) fn trust_permission(p: Permission) -> TrustPermission {
    match p {
        Permission::Admin => TrustPermission::Admin,
        Permission::Write => TrustPermission::Write,
        Permission::Read => TrustPermission::Read,
        Permission::None => TrustPermission::None,
    }
}

/// The trust inputs: identities from config, and the repo permission of
/// every author whose approval matters.
fn trust_for(forge: &dyn Forge, config: &Config, comments: &[reduce::Comment]) -> (Trust, String) {
    let mut trust = Trust::from_config(config);
    let mut warnings = String::new();
    for login in permission_lookups(comments, &trust) {
        let permission = match forge.permission(&login) {
            Ok(p) => trust_permission(p),
            Err(err) => {
                warnings.push_str(&permission_warning(&login, &err));
                TrustPermission::Unknown
            }
        };
        trust = trust.with_permission(&login, permission);
    }
    (trust, warnings)
}

/// The warning for a failed permission lookup. A 403 is how Gitea answers
/// a non-admin asking about another account: forge approval lines can't be
/// trusted there, so it points at approving in chat. (It never suggests
/// making the agent an admin: that would let agents change branch
/// protection and merge rules.)
pub(crate) fn permission_warning(login: &str, err: &ForgeError) -> String {
    let hint = if matches!(err, ForgeError::Forbidden { .. }) {
        " On Gitea, a forge approval line isn't trusted unless this lookup \
         succeeds: approve in chat instead with `devlore spec approve <n> --by <login>`. \
         Don't make the agent identity a repository admin to get around it."
    } else {
        ""
    };
    format!(
        "warning: could not look up `{login}`'s permission on the repository \
         ({err}); their approval is not trusted.{hint}\n"
    )
}

pub(crate) fn to_reducer(comments: &[Comment]) -> Vec<reduce::Comment> {
    comments
        .iter()
        .map(|c| reduce::Comment {
            id: c.id,
            author: c.author.clone(),
            body: c.body.clone(),
            edited: c.is_edited(),
        })
        .collect()
}

/// Fetches issue `n` and its comments and reduces them.
pub fn load(forge: &dyn Forge, config: &Config, n: u64) -> Result<Loaded, Failure> {
    let issue = forge.issue_get(n).map_err(forge_err)?;
    let comments = to_reducer(&forge.comments(n).map_err(forge_err)?);
    let (trust, warnings) = trust_for(forge, config, &comments);
    let hash = body_hash(&issue.body);
    let state = reduce::reduce(&comments, &trust, &hash);
    Ok(Loaded {
        issue,
        comments,
        state,
        hash,
        warnings,
    })
}

/// The label spec for a state: color and description from `labels.<name>`
/// in config when set, else devlore's defaults.
pub fn label_spec(config: &Config, state: State) -> LabelSpec {
    let (color, description) = match state {
        State::Draft => ("c5def5", "devlore spec state: draft"),
        State::AiReview => ("fbca04", "devlore spec state: AI review"),
        State::AwaitingApproval => ("d93f0b", "devlore spec state: awaiting approval"),
        State::Approved => ("0e8a16", "devlore spec state: approved"),
    };
    let configured = config.labels.as_ref().and_then(|l| l.get(state.label()));
    LabelSpec::new(
        state.label(),
        configured.and_then(|l| l.color.as_deref()).unwrap_or(color),
        configured
            .and_then(|l| l.description.as_deref())
            .unwrap_or(description),
    )
}

/// Makes issue `n` carry `state`'s label and none of the other spec labels.
pub fn sync_labels(
    forge: &dyn Forge,
    config: &Config,
    n: u64,
    state: State,
) -> Result<(), Failure> {
    let specs: Vec<LabelSpec> = State::ALL.iter().map(|s| label_spec(config, *s)).collect();
    forge.labels_ensure(&specs).map_err(forge_err)?;
    let remove: Vec<&str> = State::ALL
        .iter()
        .filter(|s| **s != state)
        .map(|s| s.label())
        .collect();
    forge
        .issue_labels(n, &[state.label()], &remove)
        .map_err(forge_err)
}

/// Recomputes the state after a write and syncs the labels to it.
fn settle(forge: &dyn Forge, config: &Config, n: u64) -> Result<Loaded, Failure> {
    let loaded = load(forge, config, n)?;
    sync_labels(forge, config, n, loaded.state.state)?;
    Ok(loaded)
}

/// The agent playing `role`, from `roles.<role>.agent`.
pub(crate) fn role_agent<'a>(config: &'a Config, role: &str) -> Option<&'a str> {
    config
        .roles
        .as_ref()?
        .get(role)?
        .agent
        .as_deref()
        .filter(|a| !a.is_empty())
}

/// A comment carrying `payload`, with the actor header and `body`.
pub(crate) fn event_comment<P: Payload>(
    payload: &P,
    actor: &str,
    agent: Option<&str>,
    summary: impl Into<String>,
    body: impl Into<String>,
) -> NewComment {
    let mut event = payload.to_event(new_event_id(), body);
    event.fields.insert("actor".into(), actor.into());
    if let Some(agent) = agent {
        event.fields.insert("agent".into(), agent.into());
    }
    NewComment::event(event, ActorHeader::new(actor, agent, summary))
}

fn parse_json<T: for<'de> Deserialize<'de>>(file: &InputFile) -> Result<T, Failure> {
    serde_json::from_str(&file.text).map_err(|e| fail(format!("{}: {e}", file.name)))
}

/// A `--hash` argument: a body hash, or a prefix of at least 12 of its
/// lowercase hex digits.
fn check_hash_arg(hash: &str) -> Result<&str, Failure> {
    let hash = hash.trim();
    let hex = hash
        .chars()
        .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c));
    if hash.len() < MEDIUM || !hex {
        return Err(fail(format!(
            "--hash `{hash}`: give the body hash, or at least its first {MEDIUM} lowercase \
             hex digits"
        )));
    }
    Ok(hash)
}

/// Refuses when the issue has no recorded original request.
fn require_started(loaded: &Loaded) -> Result<(), Failure> {
    if loaded.state.started {
        Ok(())
    } else {
        let n = loaded.issue.number;
        Err(fail(format!(
            "issue #{n} has no recorded original request: run `devlore spec start {n}` first"
        )))
    }
}

/// The body's validation, with the issue's history.
fn validate_current(loaded: &Loaded, config: &Config) -> (Option<Spec>, Vec<Diagnostic>) {
    let (read, diagnostics) =
        validate::validate_body(&loaded.issue.body, config, &loaded.state.history());
    (read.map(|r| r.spec), diagnostics)
}

/// Refuses with the validation report when the body has errors.
fn block_on_errors(n: u64, diagnostics: &[Diagnostic], what: &str) -> Result<(), Failure> {
    if has_errors(diagnostics) {
        Err(Failure::Rendered(format!(
            "{}error: spec #{n} has validation errors; {what}",
            report(diagnostics)
        )))
    } else {
        Ok(())
    }
}

/// Removes leading blank lines and trailing whitespace, as the
/// original-request block holds the text.
fn tidy(text: &str) -> &str {
    let text = text.trim_end();
    let mut rest = text;
    while let Some((line, after)) = rest.split_once('\n') {
        if line.trim().is_empty() {
            rest = after;
        } else {
            break;
        }
    }
    rest
}

// --- spec start -----------------------------------------------------------

/// `devlore spec start [<n>] [--title <t>] [--type <type>]`. With `n`, the
/// existing issue's body is the request; without, `request` (stdin) is,
/// and a new issue titled `title` is created.
pub fn start(
    forge: &dyn Forge,
    config: &Config,
    n: Option<u64>,
    title: Option<&str>,
    spec_type: &str,
    request: Option<&str>,
) -> Result<Output, Failure> {
    let ty = model::spec_type(config, spec_type).map_err(|e| fail(e.to_string()))?;
    let skeleton = Spec {
        spec_type: spec_type.to_string(),
        ..Spec::default()
    };
    let (n, verb) = match n {
        Some(n) => {
            let loaded = load(forge, config, n)?;
            if loaded.state.started {
                return Err(fail(format!("issue #{n} is already a devlore spec")));
            }
            // A spec_start that is there but doesn't count (edited, wrong
            // author, malformed) is never replaced: the request it held may
            // have been tampered with.
            // One from a non-identity account never counted and can't
            // block adoption (it stays in `ignored` for the report).
            let identities = Trust::from_config(config).identities;
            if let Some(bad) = loaded.state.ignored.iter().find(|i| {
                i.kind.as_deref() == Some("spec_start")
                    && identities.contains(&i.author.to_lowercase())
            }) {
                return Err(fail(format!(
                    "issue #{n} has a spec_start event that devlore ignores (comment {} by \
                     `{}`: {}); its original request can't be trusted, so it is not \
                     recorded again; a human must check the issue",
                    bad.comment_id, bad.author, bad.reason
                )));
            }
            if loaded.issue.body.starts_with(HEADER_PREFIX) {
                // A spec whose start event is missing (e.g. a start that
                // failed after writing the body): record the request the
                // body already holds, and leave the body alone.
                let text = read(&loaded.issue.body, config)
                    .map_err(|e| fail(format!("issue #{n}: {e}")))?
                    .original_request
                    .map(|t| tidy(&t).to_string())
                    .filter(|t| !t.is_empty())
                    .ok_or_else(|| {
                        fail(format!(
                            "issue #{n} has a devlore header but no original-request block: \
                             there is no request to record"
                        ))
                    })?;
                record_start(forge, n, &text)?;
                let loaded = settle(forge, config, n)?;
                return Ok(Output {
                    stdout: format!(
                        "Recorded the original request of issue #{n} from its body.\nstate {}\n",
                        loaded.state.state
                    ),
                    stderr: loaded.warnings,
                    success: true,
                });
            }
            let text = tidy(&loaded.issue.body).to_string();
            if text.is_empty() {
                return Err(fail(format!(
                    "issue #{n} has an empty body: there is no request to adopt"
                )));
            }
            if let Some(title) = title
                && title != loaded.issue.title
            {
                return Err(fail(
                    "--title only names a new issue; an adopted issue keeps its title",
                ));
            }
            record_start(forge, n, &text)?;
            let body = render::render(&skeleton, ty, Some(&text));
            forge.issue_edit_body(n, &body).map_err(forge_err)?;
            (n, "Adopted")
        }
        None => {
            let title = title
                .filter(|t| !t.trim().is_empty())
                .ok_or_else(|| fail("give an issue number to adopt, or --title for a new one"))?;
            let text = tidy(request.unwrap_or("")).to_string();
            if text.is_empty() {
                return Err(fail("the request is empty: pass it on stdin"));
            }
            let body = render::render(&skeleton, ty, Some(&text));
            let issue = forge
                .issue_create(&NewIssue {
                    title: title.to_string(),
                    body,
                    ..NewIssue::default()
                })
                .map_err(forge_err)?;
            record_start(forge, issue.number, &text)?;
            (issue.number, "Created")
        }
    };
    let loaded = settle(forge, config, n)?;
    Ok(Output {
        stdout: format!(
            "{verb} issue #{n} and recorded the original request.\nstate {}\n",
            loaded.state.state
        ),
        stderr: loaded.warnings,
        success: true,
    })
}

/// Posts the `spec_start` event: the marker, then the request verbatim (no
/// header, so the event's markdown is exactly the request).
fn record_start(forge: &dyn Forge, n: u64, text: &str) -> Result<(), Failure> {
    let start = SpecStart {
        request_hash: request_hash(text),
    };
    let mut event = start.to_event(new_event_id(), "");
    event.fields.insert("actor".into(), AGENT.into());
    let comment = NewComment {
        marker: Some(event),
        header: None,
        body: text.to_string(),
    };
    forge.comment_create(n, &comment).map_err(forge_err)?;
    Ok(())
}

// --- template, read, validate, render, write, hash --------------------------

/// `devlore spec template <type>`.
pub fn template(config: &Config, spec_type: &str) -> Result<Output, Failure> {
    model::template(config, spec_type)
        .map(Output::ok)
        .map_err(|e| fail(e.to_string()))
}

/// `devlore spec read <n> --json`.
pub fn read_json(forge: &dyn Forge, config: &Config, n: u64) -> Result<Output, Failure> {
    let issue = forge.issue_get(n).map_err(forge_err)?;
    let read = read(&issue.body, config).map_err(|e| fail(format!("issue #{n}: {e}")))?;
    let json = serde_json::to_string_pretty(&read.spec).expect("a spec serializes");
    // The hash of the body just read, for `spec review submit --hash`.
    Ok(Output {
        stdout: format!("{json}\n"),
        stderr: format!("hash {}\n", body_hash(&issue.body)),
        success: true,
    })
}

fn report_output(diagnostics: &[Diagnostic], warnings: String) -> Output {
    Output {
        stdout: report(diagnostics),
        stderr: warnings,
        success: !has_errors(diagnostics),
    }
}

/// `devlore spec validate <n>`: the current body, with the issue's history.
pub fn validate_issue(forge: &dyn Forge, config: &Config, n: u64) -> Result<Output, Failure> {
    let loaded = load(forge, config, n)?;
    let (_, diagnostics) = validate_current(&loaded, config);
    Ok(report_output(&diagnostics, loaded.warnings))
}

/// `devlore spec validate --file <f> [<n>]`: a JSON spec, checked against
/// issue `n`'s history and recorded request when given.
pub fn validate_file(
    forge: Option<&dyn Forge>,
    config: &Config,
    n: Option<u64>,
    file: &InputFile,
) -> Result<Output, Failure> {
    let spec: Spec = parse_json(file)?;
    let (request, history, warnings) = match (forge, n) {
        (Some(forge), Some(n)) => {
            let loaded = load(forge, config, n)?;
            (
                loaded.state.request_text.clone(),
                loaded.state.history(),
                loaded.warnings,
            )
        }
        _ => (None, History::default(), String::new()),
    };
    let diagnostics = validate::validate(&spec, request.as_deref(), config, &history);
    Ok(report_output(&diagnostics, warnings))
}

/// `devlore spec render --file <f>`: the body `spec write` would write,
/// without the original-request block (which only the issue has).
pub fn render_file(config: &Config, file: &InputFile) -> Result<Output, Failure> {
    let spec: Spec = parse_json(file)?;
    let ty = model::spec_type(config, &spec.spec_type).map_err(|e| fail(e.to_string()))?;
    Ok(Output::ok(render::render(&spec, ty, None)))
}

/// `devlore spec write <n> --file <f>`: validate, render with the recorded
/// request, replace the body, print the new hash.
pub fn write(
    forge: &dyn Forge,
    config: &Config,
    n: u64,
    file: &InputFile,
) -> Result<Output, Failure> {
    let spec: Spec = parse_json(file)?;
    let loaded = load(forge, config, n)?;
    require_started(&loaded)?;
    let request = loaded.state.request_text.as_deref();
    let diagnostics = validate::validate(&spec, request, config, &loaded.state.history());
    block_on_errors(n, &diagnostics, "the body was not written")?;
    let ty = model::spec_type(config, &spec.spec_type).map_err(|e| fail(e.to_string()))?;
    let body = render::render(&spec, ty, request);
    forge.issue_edit_body(n, &body).map_err(forge_err)?;
    let after = settle(forge, config, n)?;
    let mut stderr = loaded.warnings;
    for d in &diagnostics {
        stderr.push_str(&format!("{d}\n"));
    }
    Ok(Output {
        stdout: format!(
            "Validated: {}.\nWrote issue #{n} body.\nhash {}\n",
            summary(&diagnostics),
            after.hash
        ),
        stderr,
        success: true,
    })
}

/// `devlore spec hash <n>`: stage 1's hash of the current body.
pub fn hash(forge: &dyn Forge, n: u64) -> Result<Output, Failure> {
    let issue = forge.issue_get(n).map_err(forge_err)?;
    Ok(Output::ok(format!("{}\n", body_hash(&issue.body))))
}

// --- submit ---------------------------------------------------------------

/// `devlore spec submit <n> [--changes outcomes.json]`.
pub fn submit(
    forge: &dyn Forge,
    config: &Config,
    n: u64,
    changes: Option<&InputFile>,
) -> Result<Output, Failure> {
    let loaded = load(forge, config, n)?;
    require_started(&loaded)?;
    if loaded.state.state != State::Draft {
        return Err(fail(format!(
            "spec #{n} is {} at this hash: only a draft can be submitted; \
             nothing was submitted",
            loaded.state.state
        )));
    }
    let (_, diagnostics) = validate_current(&loaded, config);
    block_on_errors(n, &diagnostics, "nothing was submitted")?;
    let changes: Vec<ChangeOutcome> = match changes {
        Some(file) => parse_json(file)?,
        None => Vec::new(),
    };
    let open: BTreeSet<&str> = loaded
        .state
        .open_change_requests()
        .iter()
        .map(|cr| cr.id.as_str())
        .collect();
    let mut seen = BTreeSet::new();
    for change in &changes {
        if !open.contains(change.id.as_str()) {
            return Err(fail(format!(
                "{} is not an open change request on #{n} (open: {})",
                change.id,
                list_or_none(open.iter().copied())
            )));
        }
        if !seen.insert(change.id.as_str()) {
            return Err(fail(format!("{} is closed twice", change.id)));
        }
        if change.note.trim().is_empty() {
            return Err(fail(format!(
                "{}: give a note saying what was done, or why it was declined",
                change.id
            )));
        }
    }
    let unclosed: Vec<&str> = open
        .iter()
        .copied()
        .filter(|id| !seen.contains(id))
        .collect();
    if !unclosed.is_empty() {
        return Err(fail(format!(
            "change requests without an outcome: {}; give each one `done` or `declined` \
             in --changes; nothing was submitted",
            unclosed.join(", ")
        )));
    }
    let payload = SpecSubmit {
        hash: loaded.hash.clone(),
        changes,
    };
    let mut body = String::new();
    for change in &payload.changes {
        body.push_str(&format!(
            "- **{}** {}: {}\n",
            change.id,
            change.outcome.as_str(),
            change.note
        ));
    }
    let comment = event_comment(
        &payload,
        AGENT,
        role_agent(config, AUTHOR_ROLE),
        "Spec submitted for AI review",
        body.trim_end(),
    );
    forge.comment_create(n, &comment).map_err(forge_err)?;
    let after = settle(forge, config, n)?;
    Ok(Output {
        stdout: format!(
            "Submitted #{n} for AI review at {}.\nstate {}\n",
            short(&loaded.hash, MEDIUM),
            after.state.state
        ),
        stderr: loaded.warnings,
        success: true,
    })
}

fn list_or_none<'a>(ids: impl Iterator<Item = &'a str>) -> String {
    let ids: Vec<&str> = ids.collect();
    if ids.is_empty() {
        "none".into()
    } else {
        ids.join(", ")
    }
}

// --- review submit --------------------------------------------------------

/// `devlore spec review submit <n> --file <gaps.json>`, written by the
/// reviewer identity. `[]` is a pass at the current hash.
pub fn review_submit(
    reviewer: &dyn Forge,
    config: &Config,
    n: u64,
    reviewed: &str,
    file: &InputFile,
) -> Result<Output, Failure> {
    let reviewed = check_hash_arg(reviewed)?;
    let gaps: Vec<Gap> = parse_json(file)?;
    if let Some(blank) = gaps.iter().position(|g| g.text.trim().is_empty()) {
        return Err(fail(format!(
            "{}: gap {} has no text",
            file.name,
            blank + 1
        )));
    }
    let loaded = load(reviewer, config, n)?;
    if loaded.state.state != State::AiReview {
        return Err(fail(format!(
            "spec #{n} is {}, not ai_review: the author submits it first",
            loaded.state.state
        )));
    }
    let submitted = loaded.state.submitted.as_deref().unwrap_or("");
    if !loaded.hash.starts_with(reviewed) || !submitted.starts_with(reviewed) {
        return Err(fail(format!(
            "you reviewed {reviewed}, but spec #{n} is now {} (submitted at {}): read it \
             again with `devlore spec read {n} --json`; nothing was recorded",
            short(&loaded.hash, MEDIUM),
            short(submitted, MEDIUM)
        )));
    }
    let round = loaded.state.next_review_round;
    let agent = role_agent(config, REVIEWER_ROLE);
    let verdict = if gaps.is_empty() {
        Verdict::Passed
    } else {
        Verdict::Gaps
    };
    let (summary, body) = match verdict {
        Verdict::Passed => (
            format!("AI review round {round}: passed"),
            format!(
                "No gaps: the spec passed at {}.",
                short(&loaded.hash, MEDIUM)
            ),
        ),
        Verdict::Gaps => (
            format!(
                "AI review round {round}: {} gap{}",
                gaps.len(),
                if gaps.len() == 1 { "" } else { "s" }
            ),
            gaps_markdown(&gaps),
        ),
    };
    let payload = SpecReview {
        hash: loaded.hash.clone(),
        round,
        verdict,
        gaps,
        agent: agent.map(str::to_string),
    };
    let comment = event_comment(&payload, REVIEWER, agent, summary, body);
    reviewer.comment_create(n, &comment).map_err(forge_err)?;
    let after = settle(reviewer, config, n)?;
    let what = match verdict {
        Verdict::Passed => format!("passed at {}", short(&loaded.hash, MEDIUM)),
        Verdict::Gaps => format!("{} gaps", payload.gaps.len()),
    };
    Ok(Output {
        stdout: format!(
            "Recorded AI review round {round} on #{n}: {what}.\nstate {}\n",
            after.state.state
        ),
        stderr: loaded.warnings,
        success: true,
    })
}

/// The gaps under their three headings, in the order answered, author's
/// call, human's. Empty headings are left out.
fn gaps_markdown(gaps: &[Gap]) -> String {
    let mut out = Vec::new();
    for category in [
        GapCategory::Answered,
        GapCategory::Author,
        GapCategory::Human,
    ] {
        let items: Vec<String> = gaps
            .iter()
            .filter(|g| g.category == category)
            .map(|g| format!("- {}", g.text.trim()))
            .collect();
        if !items.is_empty() {
            out.push(format!(
                "### {}\n\n{}",
                category.heading(),
                items.join("\n")
            ));
        }
    }
    out.join("\n\n")
}

// --- changes add ----------------------------------------------------------

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct NewChangeRequest {
    text: String,
}

/// `devlore spec changes add <n> --file <cr.json>`: numbers continue from
/// the last change request on the issue.
pub fn changes_add(
    forge: &dyn Forge,
    config: &Config,
    n: u64,
    file: &InputFile,
) -> Result<Output, Failure> {
    let new: Vec<NewChangeRequest> = parse_json(file)?;
    if new.is_empty() {
        return Err(fail(format!("{}: no change requests", file.name)));
    }
    if let Some(blank) = new.iter().position(|c| c.text.trim().is_empty()) {
        return Err(fail(format!(
            "{}: change request {} has no text",
            file.name,
            blank + 1
        )));
    }
    let loaded = load(forge, config, n)?;
    require_started(&loaded)?;
    let first = loaded.state.next_change_request;
    let requests: Vec<ChangeRequest> = new
        .iter()
        .zip(first..)
        .map(|(c, i)| ChangeRequest {
            id: format!("C{i}"),
            text: c.text.trim().to_string(),
        })
        .collect();
    let ids: Vec<&str> = requests.iter().map(|r| r.id.as_str()).collect();
    let body: Vec<String> = requests
        .iter()
        .map(|r| format!("- **{}** {}", r.id, r.text))
        .collect();
    let summary = format!("Change requests {}", ids.join(", "));
    let stdout_ids = ids.join(", ");
    let payload = ChangeRequests { requests };
    let comment = event_comment(
        &payload,
        AGENT,
        role_agent(config, AUTHOR_ROLE),
        summary,
        body.join("\n"),
    );
    forge.comment_create(n, &comment).map_err(forge_err)?;
    let after = settle(forge, config, n)?;
    Ok(Output {
        stdout: format!(
            "Recorded {stdout_ids} on #{n}.\nstate {}\n",
            after.state.state
        ),
        stderr: loaded.warnings,
        success: true,
    })
}

// --- handoff --------------------------------------------------------------

/// Whether the spec's type (or `spec.ai_review`) requires an AI review.
/// Unset means required (ADR 0011).
fn ai_review_required(config: &Config, spec: Option<&Spec>) -> bool {
    let per_type = spec
        .and_then(|s| model::spec_type(config, &s.spec_type).ok())
        .and_then(|ty| ty.ai_review);
    let global = config.spec.as_ref().and_then(|s| s.ai_review);
    matches!(
        per_type.or(global).unwrap_or(AiReview::Required),
        AiReview::Required
    )
}

/// `devlore spec handoff <n>`: refuses on validation errors, open change
/// requests, or (when required) no passing AI review at the current hash;
/// otherwise posts the hand-off comment and records each AC's fingerprint.
pub fn handoff(forge: &dyn Forge, config: &Config, n: u64) -> Result<Output, Failure> {
    let loaded = load(forge, config, n)?;
    require_started(&loaded)?;
    let state = &loaded.state;
    let (spec, diagnostics) = validate_current(&loaded, config);
    block_on_errors(n, &diagnostics, "it was not handed off")?;
    let spec = spec.expect("a body without errors reads");

    let open = state.open_change_requests();
    if !open.is_empty() {
        let mut message = format!(
            "spec #{n} has change requests without an outcome; close each with \
             `devlore spec submit {n} --changes <outcomes.json>`:\n"
        );
        for cr in &open {
            message.push_str(&format!("  {}  {}\n", cr.id, cr.text));
        }
        return Err(Failure::Rendered(format!("error: {}", message.trim_end())));
    }

    if state.state == State::Approved {
        return Err(fail(format!("spec #{n} is already approved at this hash")));
    }
    if state.state == State::AwaitingApproval {
        return Err(fail(format!(
            "spec #{n} is already awaiting approval at this hash"
        )));
    }

    let required = ai_review_required(config, Some(&spec));
    let pass_here = state.ai_pass.as_ref().filter(|p| p.hash == loaded.hash);
    if required && !state.ai_passed {
        return Err(fail(match &state.ai_pass {
            Some(pass) if pass.hash != loaded.hash => format!(
                "AI review passed at {}, but the body is now {}: submit again",
                short(&pass.hash, SHORT),
                short(&loaded.hash, SHORT)
            ),
            _ => format!(
                "spec #{n} is {}, and spec.ai_review is required: hand-off needs a passing \
                 AI review at the current hash; submit and get a review first",
                state.state
            ),
        }));
    }

    let mut body = Vec::new();
    body.push(match pass_here {
        Some(pass) => {
            let reviewer = pass
                .agent
                .as_deref()
                .map(|a| format!(", reviewer: {a}"))
                .unwrap_or_default();
            format!(
                "AI review passed at {} (round {}{reviewer}).",
                short(&pass.hash, SHORT),
                pass.round
            )
        }
        None => "AI review: none at this hash (spec.ai_review is not required).".to_string(),
    });
    let recent = recent_change_requests(&loaded, config);
    if !recent.is_empty() {
        let mut lines = vec![
            "Change requests from your last review:".to_string(),
            String::new(),
            "```text".to_string(),
        ];
        for cr in recent {
            let line = match &cr.outcome {
                Some((Outcome::Done, _)) => format!("{:<10}{}", "done", cr.text),
                Some((Outcome::Declined, note)) => {
                    format!("{:<10}\"{}\": {}", "declined", cr.text, note)
                }
                None => format!("{:<10}{}", "open", cr.text),
            };
            lines.push(format!("  {:<4}{line}", cr.id));
        }
        lines.push("```".to_string());
        body.push(lines.join("\n"));
    }
    body.push(format!(
        "Approve in chat, or reply with the approval line.\n\n```\n{}\n```",
        approval_line(&loaded.hash)
    ));

    let round = state.next_handoff_round;
    let payload = ReviewRequest {
        hash: loaded.hash.clone(),
        round,
        acs: handoff_acs(&spec),
    };
    let comment = event_comment(
        &payload,
        AGENT,
        role_agent(config, AUTHOR_ROLE),
        "Spec ready for your review",
        body.join("\n\n"),
    );
    forge.comment_create(n, &comment).map_err(forge_err)?;
    let after = settle(forge, config, n)?;
    // The human is needed now: presence (fire-and-forget) shows it.
    crate::presence::notify(crate::presence::Event::Handoff {
        issue: n,
        issue_url: crate::build_cmd::issue_url(config, n),
    });
    Ok(Output {
        stdout: format!(
            "Handed off #{n} at {} (round {round}).\nApproval line: {}\nstate {}\n",
            short(&loaded.hash, MEDIUM),
            approval_line(&loaded.hash),
            after.state.state
        ),
        stderr: loaded.warnings,
        success: true,
    })
}

/// The change requests made since the previous hand-off (all of them when
/// there was none): the ones the human asked for in their last review.
fn recent_change_requests<'a>(
    loaded: &'a Loaded,
    config: &Config,
) -> Vec<&'a reduce::ChangeRequestState> {
    let all = &loaded.state.change_requests;
    let handoffs = loaded.state.handoffs.len();
    if handoffs == 0 {
        return all.iter().collect();
    }
    // Replay the history up to the latest hand-off: change requests after
    // it are new. Agent events need only the identities, so the trust
    // without permissions counts them the same.
    let trust = Trust::from_config(config);
    let before: BTreeSet<String> = (0..=loaded.comments.len())
        .map(|k| reduce::reduce(&loaded.comments[..k], &trust, &loaded.hash))
        .find(|s| s.handoffs.len() == handoffs)
        .map(|s| s.change_requests.into_iter().map(|cr| cr.id).collect())
        .unwrap_or_default();
    all.iter().filter(|cr| !before.contains(&cr.id)).collect()
}

// --- approve --------------------------------------------------------------

/// `devlore spec approve <n> --by <login> [--children 13,14]`: an approval
/// event with `"via":"chat"`, written by the agent identity, on `n` and each
/// child, each pinned to its own body hash. Every issue is checked before
/// any is written.
pub fn approve(
    forge: &dyn Forge,
    config: &Config,
    n: u64,
    by: &str,
    children: &[u64],
) -> Result<Output, Failure> {
    approve_pinned(forge, config, n, by, children, &BTreeMap::new())
}

/// Parses `spec approve --hash`: for one issue a bare hash prefix; with
/// children, `12=<prefix>,13=<prefix>` (every key `n` or a child). Each
/// prefix has at least 12 lowercase hex digits.
pub fn parse_approve_hashes(
    arg: &str,
    n: u64,
    children: &[u64],
) -> Result<BTreeMap<u64, String>, Failure> {
    let mut out = BTreeMap::new();
    if !arg.contains('=') {
        if !children.is_empty() {
            return Err(fail(
                "with --children, --hash names each issue: `--hash 12=<hash>,13=<hash>`",
            ));
        }
        out.insert(n, check_hash_arg(arg)?.to_string());
        return Ok(out);
    }
    for part in arg.split(',') {
        let (issue, hash) = part
            .split_once('=')
            .ok_or_else(|| fail(format!("--hash `{part}` is not `<issue>=<hash>`")))?;
        let issue: u64 = issue
            .trim()
            .trim_start_matches('#')
            .parse()
            .map_err(|_| fail(format!("--hash `{part}`: `{issue}` is not an issue number")))?;
        if issue != n && !children.contains(&issue) {
            return Err(fail(format!(
                "--hash names #{issue}, which is neither #{n} nor one of --children"
            )));
        }
        if out
            .insert(issue, check_hash_arg(hash)?.to_string())
            .is_some()
        {
            return Err(fail(format!("--hash names #{issue} twice")));
        }
    }
    Ok(out)
}

/// Refuses inside a launched agent run
/// ([`crate::run_cmd::refuse_in_launched_run`]), and a `--by` that is empty
/// or names a devlore identity.
fn check_by<'a>(config: &Config, by: &'a str) -> Result<&'a str, Failure> {
    crate::run_cmd::refuse_in_launched_run(config)?;
    let by = by.trim();
    if by.is_empty() {
        return Err(fail("--by needs the human's forge login"));
    }
    if Trust::from_config(config)
        .identities
        .contains(&by.to_lowercase())
    {
        return Err(fail(format!(
            "`{by}` is a devlore identity; --by names the human who approved"
        )));
    }
    Ok(by)
}

/// `spec approve` with `--hash`: each issue in `hashes` is approved only if
/// the hash the human saw is a prefix of both its current and its hand-off
/// hash. Every issue is checked before any is written.
pub fn approve_pinned(
    forge: &dyn Forge,
    config: &Config,
    n: u64,
    by: &str,
    children: &[u64],
    hashes: &BTreeMap<u64, String>,
) -> Result<Output, Failure> {
    let by = check_by(config, by)?;
    let mut issues: Vec<u64> = vec![n];
    for child in children {
        if !issues.contains(child) {
            issues.push(*child);
        }
    }
    let mut checked = Vec::new();
    let mut stderr = String::new();
    for &number in &issues {
        let loaded = load(forge, config, number)?;
        require_started(&loaded)?;
        let (spec, diagnostics) = validate_current(&loaded, config);
        block_on_errors(number, &diagnostics, "nothing was approved")?;
        let parent = spec.and_then(|s| s.parent);
        if number != n && parent != Some(n) {
            let has = parent.map_or("no parent".to_string(), |p| format!("parent #{p}"));
            return Err(fail(format!(
                "#{number} is not a child of #{n} (its header has {has}); nothing was approved"
            )));
        }
        if let Some(last) = loaded.state.handoffs.last()
            && last.hash != loaded.hash
        {
            return Err(fail(format!(
                "spec #{number} was handed off at {}, but the body is now {}: \
                 hand it off again; nothing was approved",
                short(&last.hash, SHORT),
                short(&loaded.hash, SHORT)
            )));
        }
        if loaded.state.state != State::AwaitingApproval {
            return Err(fail(format!(
                "spec #{number} is {}, not awaiting_approval: hand it off first; \
                 nothing was approved",
                loaded.state.state
            )));
        }
        if let Some(seen) = hashes.get(&number) {
            let handed_off = loaded.state.handoffs.last().map_or("", |h| h.hash.as_str());
            if !loaded.hash.starts_with(seen.as_str()) || !handed_off.starts_with(seen.as_str()) {
                return Err(fail(format!(
                    "spec #{number}: the human approved {seen}, but the body is {} (handed \
                     off at {}); nothing was approved",
                    short(&loaded.hash, MEDIUM),
                    short(handed_off, MEDIUM)
                )));
            }
        }
        stderr.push_str(&loaded.warnings);
        checked.push(loaded);
    }
    let mut stdout = String::new();
    for loaded in checked {
        let number = loaded.issue.number;
        let payload = SpecApproval {
            hash: loaded.hash.clone(),
            by: by.to_string(),
            via: Some(VIA_CHAT.to_string()),
        };
        let comment = event_comment(
            &payload,
            AGENT,
            role_agent(config, AUTHOR_ROLE),
            format!("Approved by {by} in chat"),
            "",
        );
        forge.comment_create(number, &comment).map_err(forge_err)?;
        let after = settle(forge, config, number)?;
        stdout.push_str(&format!(
            "Approved #{number} at {} (by {by}, via chat).\nstate {}\n",
            short(&loaded.hash, MEDIUM),
            after.state.state
        ));
    }
    Ok(Output {
        stdout,
        stderr,
        success: true,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_forbidden_permission_lookup_points_to_approving_in_chat() {
        let err = ForgeError::Forbidden {
            message: "user should be an owner or a collaborator with admin write".into(),
        };
        let warning = permission_warning("david", &err);
        assert!(
            warning.starts_with("warning: could not look up `david`'s permission"),
            "{warning}"
        );
        assert!(
            warning
                .contains("approve in chat instead with `devlore spec approve <n> --by <login>`"),
            "{warning}"
        );
        assert!(
            warning.contains("Don't make the agent identity a repository admin"),
            "{warning}"
        );

        let err = ForgeError::Server {
            status: 502,
            message: "bad gateway".into(),
        };
        let warning = permission_warning("david", &err);
        assert!(
            !warning.contains("admin") && !warning.contains("chat"),
            "{warning}"
        );
    }
}
