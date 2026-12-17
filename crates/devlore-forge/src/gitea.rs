//! The Gitea backend: [`GiteaForge`], the [`Forge`] trait over Gitea's REST
//! API (`/api/v1`, Gitea 28.4.0).
//!
//! # Setup
//!
//! A handle is an [`HttpClient`] whose base URL is the API root,
//! `<gitea url>/api/v1` ([`GiteaForge::api_url`]), with the identity's token
//! in the `token` scheme ([`GiteaForge::TOKEN_SCHEME`]):
//!
//! ```no_run
//! use std::sync::Arc;
//! use devlore_forge::Forge;
//! use devlore_forge::gitea::GiteaForge;
//! use devlore_forge::http::{HttpClient, ReqwestTransport, Token};
//!
//! let http = HttpClient::new(
//!     Arc::new(ReqwestTransport::new().unwrap()),
//!     GiteaForge::api_url("http://localhost:3000"),
//! )
//! .with_token(GiteaForge::TOKEN_SCHEME, Token::new("…"));
//! let forge = GiteaForge::new(http, "test", "devlore-contract");
//! println!("{}", forge.whoami().unwrap().login);
//! ```
//!
//! # How the trait maps onto Gitea
//!
//! - **Issues** are `/repos/{o}/{r}/issues`. Gitea serves PRs there too;
//!   reads filter them out (`pull_request` is set), and `issue_get` on a PR
//!   number is `NotFound`. Label writes go by id: names are looked up in the
//!   repo's labels. `issue_labels` adds with the additive
//!   `POST /issues/{n}/labels` and removes label by label, never replacing
//!   the whole set, so a concurrent label change is not lost.
//! - **Lists** are read with `?limit=50`, following `Link` pages, or, where
//!   Gitea 28.4.0 sends only `X-Total-Count` (labels, milestones, reviews),
//!   `page=2, 3, …` until the count is reached ([`HttpClient::get_all`]).
//!   An issue's comments come in one page whatever the limit.
//! - **Comments**: `comment_create` goes through
//!   [`create_once`], so a POST whose response is lost is not repeated.
//! - **Blockers** are Gitea's native issue dependencies:
//!   `POST`/`DELETE /issues/{n}/dependencies` with body
//!   `{owner, repo, index}` (the blocker's **number**). The repo must have
//!   "Enable issue dependencies" on. Gitea answers 500 to adding an existing
//!   edge or removing a missing one, so both read the current list first.
//! - **Children** have no native support: the parent's body holds a task
//!   list, one `- [ ] #13` line per child (forge.md). `add_child` appends a
//!   line when the child isn't listed, sending the body's `content_version`
//!   so Gitea refuses the write (409) if the body changed since it was read;
//!   then it re-reads and tries again. A Gitea that reports no
//!   `content_version` gets `Unsupported` rather than an unguarded write.
//!   `children` reads every task-list entry `- [ ] #n` / `- [x] #n` in order.
//! - **Milestones** are named by id (`MilestoneRef::Number`) or title.
//!   `issue_list` filters by milestone id itself rather than through
//!   Gitea's `milestones=` parameter, which tries titles before ids.
//! - **PRs**: `pr_get` polls briefly while Gitea hasn't settled `mergeable`
//!   yet. `merge` reads the head first and fails with `HeadMoved` before
//!   asking Gitea, and also passes `head_commit_id`, so a push between the
//!   two is caught by Gitea itself.
//! - **Reviews** keep their native state (`APPROVED`, `REQUEST_CHANGES`,
//!   `COMMENT`); inline comments are placed with `new_position` (the line in
//!   the new file). Gitea has no API to reply to an inline comment, so
//!   `review_reply` posts a one-comment `COMMENT` review on the same file,
//!   side and line (`new_position`, or `old_position` for a comment on the
//!   old side), which Gitea shows in the same conversation. Gitea stores a
//!   review's inline comments in a pending review before submitting it, so
//!   after a review POST fails with a 500 and the lookup doesn't find it,
//!   the account's own pending review is deleted before the re-post (else
//!   the re-post would absorb it and carry every inline comment twice).
//!   After a timeout, a connection error or a 502/503/504 the POST may
//!   still be running, so a review the lookup doesn't find is not
//!   re-posted: the call fails with the ambiguous error. Every review write
//!   with an event id looks it up before posting, so a later call finds a
//!   review that landed.
//! - **Statuses** come from `/commits/{sha}/statuses`; the newest status per
//!   context wins. Gitea's `warning` counts as `Failure` and `skipped` as
//!   `Success`.

use std::collections::BTreeMap;
use std::time::Duration;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use crate::comment::NewComment;
use crate::error::{ForgeError, Result};
use crate::forge::Forge;
use crate::http::{HttpClient, Method};
use crate::idempotent::{create_once, find_by_event_id};
use crate::types::{
    Capabilities, CheckState, CheckStatus, Comment, Issue, IssueQuery, IssueState, LabelSpec,
    LabelsEnsured, MergeMethod, MergeResult, Milestone, MilestoneInfo, MilestoneRef, NewIssue,
    NewPr, NewReview, Pr, PrState, Review, ReviewComment, ReviewState, User, normalize_color,
    parse_timestamp,
};

/// Page size for list calls (Gitea's default maximum is 50).
const PAGE: &str = "limit=50";

/// How many times `pr_get` re-reads a PR whose `mergeable` is still false,
/// and how long it waits between reads.
const MERGEABLE_POLLS: u32 = 5;
const MERGEABLE_WAIT: Duration = Duration::from_millis(400);

/// How many times `add_child` re-reads and re-writes a parent body that
/// changed under it.
const BODY_EDIT_ATTEMPTS: u32 = 5;

/// A [`Forge`] on one Gitea repository, acting as the account whose token
/// the [`HttpClient`] holds. See the module docs.
#[derive(Debug, Clone)]
pub struct GiteaForge {
    http: HttpClient,
    owner: String,
    repo: String,
}

impl GiteaForge {
    /// The `Authorization` scheme Gitea tokens use: `token <value>`.
    pub const TOKEN_SCHEME: &'static str = "token";

    /// A handle on `owner/repo` acting through `http`, whose base URL must
    /// be the API root (`http://host:3000/api/v1`, see
    /// [`GiteaForge::api_url`]) and whose token uses
    /// [`GiteaForge::TOKEN_SCHEME`].
    pub fn new(http: HttpClient, owner: &str, repo: &str) -> Self {
        GiteaForge {
            http,
            owner: owner.to_string(),
            repo: repo.to_string(),
        }
    }

    /// The API root for a Gitea at `url`: `http://host:3000` →
    /// `http://host:3000/api/v1`. A URL already ending in `/api/v1` is kept.
    pub fn api_url(url: &str) -> String {
        let url = url.trim_end_matches('/');
        if url.ends_with("/api/v1") {
            url.to_string()
        } else {
            format!("{url}/api/v1")
        }
    }

    /// The HTTP client this handle sends through.
    pub fn http(&self) -> &HttpClient {
        &self.http
    }

    /// `/repos/{owner}/{repo}{rest}`.
    fn path(&self, rest: &str) -> String {
        format!("/repos/{}/{}{rest}", enc(&self.owner), enc(&self.repo))
    }

    fn get<T: DeserializeOwned>(&self, rest: &str) -> Result<T> {
        self.http.get_json(&self.path(rest))
    }

    /// Every page of a list under the repo, `limit=50` per page.
    fn get_all<T: DeserializeOwned>(&self, rest: &str) -> Result<Vec<T>> {
        let sep = if rest.contains('?') { '&' } else { '?' };
        self.http.get_all(&self.path(&format!("{rest}{sep}{PAGE}")))
    }

    /// Sends `body` as JSON and ignores the response body.
    fn send_body(&self, method: Method, rest: &str, body: &Value) -> Result<()> {
        let mut request = self.http.request(method, &self.path(rest)).json(body)?;
        if method != Method::Post {
            request = request.idempotent();
        }
        self.http.send(request).map(drop)
    }

    fn raw_issue(&self, n: u64) -> Result<RawIssue> {
        let issue: RawIssue = self.get(&format!("/issues/{n}"))?;
        if issue.pull_request.is_some() {
            return Err(ForgeError::not_found(format!(
                "issue #{n} (it is a pull request)"
            )));
        }
        Ok(issue)
    }

    fn repo_labels(&self) -> Result<Vec<RawLabel>> {
        self.get_all("/labels")
    }

    /// The ids of the repo labels named `names`, in order. A missing name is
    /// `NotFound`.
    fn label_ids(&self, labels: &[RawLabel], names: &[&str]) -> Result<Vec<u64>> {
        names
            .iter()
            .map(|name| {
                labels
                    .iter()
                    .find(|l| l.name == *name)
                    .map(|l| l.id)
                    .ok_or_else(|| {
                        ForgeError::not_found(format!(
                            "label `{name}` in {}/{} (create it with labels_ensure)",
                            self.owner, self.repo
                        ))
                    })
            })
            .collect()
    }

    fn raw_pr(&self, n: u64) -> Result<RawPr> {
        self.get(&format!("/pulls/{n}"))
    }

    fn raw_blockers(&self, n: u64) -> Result<Vec<u64>> {
        let deps: Vec<RawDependency> = self.get_all(&format!("/issues/{n}/dependencies"))?;
        let mut numbers: Vec<u64> = deps
            .into_iter()
            .filter(|d| self.is_this_repo(d.repository.as_ref()))
            .map(|d| d.number)
            .collect();
        numbers.sort_unstable();
        numbers.dedup();
        Ok(numbers)
    }

    fn is_this_repo(&self, repo: Option<&RawRepoRef>) -> bool {
        match repo {
            None => true,
            Some(r) => {
                r.owner.eq_ignore_ascii_case(&self.owner) && r.name.eq_ignore_ascii_case(&self.repo)
            }
        }
    }

    fn dependency_body(&self, blocker: u64) -> Value {
        json!({ "owner": self.owner, "repo": self.repo, "index": blocker })
    }

    fn milestone_raw(&self, m: &MilestoneRef) -> Result<RawMilestone> {
        match m {
            MilestoneRef::Number(id) => self.get(&format!("/milestones/{id}")),
            MilestoneRef::Title(title) => {
                let all: Vec<RawMilestone> = self.get_all("/milestones?state=all")?;
                all.into_iter()
                    .filter(|ms| ms.title == *title)
                    .min_by_key(|ms| ms.id)
                    .ok_or_else(|| ForgeError::not_found(format!("milestone `{title}`")))
            }
        }
    }

    fn review_comments(&self, n: u64, review_id: u64) -> Result<Vec<ReviewComment>> {
        let mut raw: Vec<RawReviewComment> =
            self.get(&format!("/pulls/{n}/reviews/{review_id}/comments"))?;
        raw.sort_by_key(|c| c.id);
        Ok(raw
            .into_iter()
            .map(RawReviewComment::into_comment)
            .collect())
    }

    /// Inline comment `comment_id` on PR `n` as Gitea returns it, with
    /// both positions (which side of the diff it is on).
    fn raw_review_comment(&self, n: u64, comment_id: u64) -> Result<RawReviewComment> {
        for review in self.raw_reviews(n)? {
            if review_state(&review.state).is_none() || review.comments_count == Some(0) {
                continue;
            }
            let comments: Vec<RawReviewComment> =
                self.get(&format!("/pulls/{n}/reviews/{}/comments", review.id))?;
            if let Some(found) = comments.into_iter().find(|c| c.id == comment_id) {
                return Ok(found);
            }
        }
        Err(ForgeError::not_found(format!(
            "review comment {comment_id} on #{n}"
        )))
    }

    fn review_with_comments(&self, n: u64, raw: RawReview) -> Result<Option<Review>> {
        let Some(state) = review_state(&raw.state) else {
            return Ok(None);
        };
        let comments = if raw.comments_count == Some(0) {
            Vec::new()
        } else {
            self.review_comments(n, raw.id)?
        };
        Ok(Some(Review {
            id: raw.id,
            author: login_of(raw.user.as_ref()),
            state,
            body: raw.body,
            commit_sha: raw.commit_id.filter(|s| !s.is_empty()),
            comments,
        }))
    }

    /// Posts a review (a JSON body for `POST /pulls/{n}/reviews`) and reads
    /// it back with its comments. Idempotent by `event_id`, by the rules of
    /// [`GiteaForge::review_create_once`].
    fn post_review(&self, n: u64, body: &Value, event_id: Option<&str>) -> Result<Review> {
        self.review_create_once(
            n,
            body,
            event_id,
            || {
                let raw: RawReview = self.http.send_json(
                    Method::Post,
                    &self.path(&format!("/pulls/{n}/reviews")),
                    body,
                )?;
                let Some(state) = review_state(&raw.state) else {
                    return Err(ForgeError::decode(format!(
                        "review on #{n} came back without a state"
                    )));
                };
                // The review is posted: from here on a failed read may not
                // turn this into a failure, or `create_once` would look for
                // it and a caller would report a review that exists as
                // failed.
                let author = login_of(raw.user.as_ref());
                let comments = if raw.comments_count == Some(0) {
                    Vec::new()
                } else {
                    match self.review_comments(n, raw.id) {
                        Ok(comments) => comments,
                        // Reading the inline comments back failed: return
                        // the ones we sent, with id 0 (not known yet;
                        // `reviews` reads them with their ids).
                        Err(_) => sent_inline_comments(body, &author),
                    }
                };
                Ok(Review {
                    id: raw.id,
                    author,
                    state,
                    body: raw.body,
                    commit_sha: raw.commit_id.filter(|s| !s.is_empty()),
                    comments,
                })
            },
            |id, raw| match raw.iter().find(|r| {
                review_state(&r.state).is_some()
                    && crate::comment::event_id(&r.body).as_deref() == Some(id)
            }) {
                Some(r) => self.review_with_comments(n, r.clone()),
                None => Ok(None),
            },
        )
    }

    /// [`create_once`] for a review POST (`post`, sending the body `sent`),
    /// with the lookup `find` given the PR's reviews as
    /// [`GiteaForge::raw_reviews`] reads them.
    ///
    /// With an `event_id`, the review is looked up first, on every call:
    /// a review an earlier call posted (whose answer was lost) is returned
    /// without posting. Reviews are rare, so the extra GET is cheap.
    ///
    /// After a failed POST, which failures may be re-posted depends on
    /// whether Gitea finished the request:
    /// - A timeout, a connection error, or a 502, 503 or 504 (a proxy or
    ///   gateway gave up; Gitea may still be working on it): the POST may
    ///   still be running. If the lookup doesn't find the review, the
    ///   POST's own ambiguous error is returned, without a re-post or a
    ///   delete, and the caller retries later through the lookup. A
    ///   duplicated review would show every inline comment twice; an
    ///   ambiguous error is recoverable.
    /// - Any other 5xx (a 500) comes from Gitea itself: the request is
    ///   over. A review it left half made (pending) is ours to delete, and
    ///   then the review is posted again (see
    ///   [`GiteaForge::discard_own_pending_reviews`]).
    ///
    /// A window remains, because Gitea has no server-side idempotency: a
    /// POST still running on the server when a later call's lookup runs
    /// isn't found yet, so that call posts the review again.
    fn review_create_once<T>(
        &self,
        n: u64,
        sent: &Value,
        event_id: Option<&str>,
        mut post: impl FnMut() -> Result<T>,
        mut find: impl FnMut(&str, &[RawReview]) -> Result<Option<T>>,
    ) -> Result<T> {
        if let Some(id) = event_id
            && let Some(found) = find(id, &self.raw_reviews(n)?)?
        {
            return Ok(found);
        }
        let unfinished = std::cell::Cell::new(false);
        create_once(
            self.http.policy(),
            event_id,
            || {
                let result = post();
                unfinished.set(matches!(
                    result,
                    Err(ForgeError::Network { .. }
                        | ForgeError::Server {
                            status: 502..=504,
                            ..
                        })
                ));
                result
            },
            |id| {
                let raw = self.raw_reviews(n)?;
                if let Some(found) = find(id, &raw)? {
                    return Ok(Some(found));
                }
                if unfinished.get() {
                    // A failed lookup makes `create_once` return the POST's
                    // own ambiguous error instead of posting again.
                    return Err(ForgeError::invalid(
                        "review POST may still be running: not posting it again",
                    ));
                }
                // Not posted: clear a half-made one before the re-post.
                self.discard_own_pending_reviews(n, &raw, sent)?;
                Ok(None)
            },
        )
    }

    /// Every review on PR `n` as Gitea lists it, pending ones included
    /// (Gitea shows a pending review to its author only).
    fn raw_reviews(&self, n: u64) -> Result<Vec<RawReview>> {
        self.get_all(&format!("/pulls/{n}/reviews"))
    }

    /// Deletes the review a failed POST of `sent` (the request body) left
    /// pending on PR `n` (`reviews` as [`GiteaForge::raw_reviews`] read
    /// them).
    ///
    /// Gitea creates a review by first storing each inline comment in a
    /// pending review, then submitting it. A POST that fails in between
    /// with a 500 leaves that pending review behind, and the next review
    /// POST by the same account absorbs it, so a re-post would carry every
    /// inline comment twice. The review paths call this only after a 500
    /// or another 5xx from Gitea itself (the request is over), once the
    /// lookup has shown the review was not submitted, and before posting
    /// again. After a timeout, a connection error or a 502/503/504 they
    /// don't re-post at all (see [`GiteaForge::review_create_once`]).
    ///
    /// Such a half-made review has an empty body (Gitea sets the body only
    /// on submit), so it can't be told apart by event id. It is ours when
    /// it is this account's and each of its inline comments is one we sent
    /// (same path and body; a reply's body carries its event id). Another
    /// pending review of the account (say another devlore process's review
    /// still in flight) is left alone. If one of those holds exactly the
    /// comments we sent, it is deleted too: the two can't be told apart.
    /// And one left alone is absorbed by the re-post. devlore never leaves
    /// a review pending on purpose.
    fn discard_own_pending_reviews(
        &self,
        n: u64,
        reviews: &[RawReview],
        sent: &Value,
    ) -> Result<()> {
        let pending: Vec<&RawReview> = reviews.iter().filter(|r| r.state == "PENDING").collect();
        if pending.is_empty() {
            return Ok(());
        }
        let sent = sent_inline_comments(sent, "");
        // An admin sees other accounts' pending reviews: only delete ours.
        let me = self.whoami()?.login;
        for review in pending {
            if !login_of(review.user.as_ref()).eq_ignore_ascii_case(&me) {
                continue;
            }
            let comments = self.review_comments(n, review.id)?;
            let from_our_post = !comments.is_empty()
                && comments
                    .iter()
                    .all(|c| sent.iter().any(|s| s.path == c.path && s.body == c.body));
            if !from_our_post {
                continue;
            }
            let path = self.path(&format!("/pulls/{n}/reviews/{}", review.id));
            match self.http.send(self.http.request(Method::Delete, &path)) {
                // Gone already: a retried DELETE that had landed.
                Ok(_) | Err(ForgeError::NotFound { .. }) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
}

/// Percent-encodes a path segment (owner, repo, label or milestone name).
fn enc(segment: &str) -> String {
    let mut out = String::with_capacity(segment.len());
    for b in segment.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The child numbers in a parent body's task list, in order, each once:
/// lines like `- [ ] #13` or `* [x] #14 title`. References to other repos
/// (`owner/repo#13`) and plain mentions are not children.
pub fn task_list_children(body: &str) -> Vec<u64> {
    let mut children = Vec::new();
    for line in body.lines() {
        if let Some(n) = task_list_entry(line)
            && !children.contains(&n)
        {
            children.push(n);
        }
    }
    children
}

/// The issue number of one task-list line, if it is `- [ ] #n…`.
fn task_list_entry(line: &str) -> Option<u64> {
    let rest = line.trim_start();
    let rest = rest
        .strip_prefix("- ")
        .or_else(|| rest.strip_prefix("* "))
        .or_else(|| rest.strip_prefix("+ "))?
        .trim_start();
    let rest = rest
        .strip_prefix("[ ]")
        .or_else(|| rest.strip_prefix("[x]"))
        .or_else(|| rest.strip_prefix("[X]"))?;
    let rest = rest.strip_prefix(' ')?.trim_start().strip_prefix('#')?;
    let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
    let after = rest[digits.len()..].chars().next();
    if digits.is_empty() || after.is_some_and(|c| c.is_alphanumeric() || c == '_') {
        return None;
    }
    digits.parse().ok()
}

/// `body` with a `- [ ] #child` line appended: straight after a trailing
/// task list, otherwise after a blank line.
pub fn append_task_list_child(body: &str, child: u64) -> String {
    let trimmed = body.trim_end();
    let line = format!("- [ ] #{child}");
    if trimmed.is_empty() {
        return line;
    }
    let last = trimmed.lines().last().unwrap_or_default();
    if task_list_entry(last).is_some() {
        format!("{trimmed}\n{line}")
    } else {
        format!("{trimmed}\n\n{line}")
    }
}

fn review_state(state: &str) -> Option<ReviewState> {
    match state {
        "APPROVED" => Some(ReviewState::Approve),
        "REQUEST_CHANGES" => Some(ReviewState::RequestChanges),
        "COMMENT" => Some(ReviewState::Comment),
        // PENDING (a draft), REQUEST_REVIEW (a review request), ...
        _ => None,
    }
}

fn review_event(state: ReviewState) -> &'static str {
    match state {
        ReviewState::Approve => "APPROVED",
        ReviewState::RequestChanges => "REQUEST_CHANGES",
        ReviewState::Comment => "COMMENT",
    }
}

fn check_state(status: &str) -> CheckState {
    match status {
        "pending" => CheckState::Pending,
        "success" | "skipped" => CheckState::Success,
        "failure" | "warning" => CheckState::Failure,
        // `error`, and any state a newer Gitea adds: an unknown state must
        // not make the whole status list unreadable, and it is not a pass.
        _ => CheckState::Error,
    }
}

fn issue_state(state: &str) -> Result<IssueState> {
    match state {
        "open" => Ok(IssueState::Open),
        "closed" => Ok(IssueState::Closed),
        other => Err(ForgeError::decode(format!("unknown state `{other}`"))),
    }
}

fn merge_do(method: MergeMethod) -> &'static str {
    match method {
        MergeMethod::Squash => "squash",
        MergeMethod::Merge => "merge",
        MergeMethod::Rebase => "rebase",
    }
}

fn login_of(user: Option<&RawUser>) -> String {
    user.map(|u| u.login.clone())
        .unwrap_or_else(|| "ghost".to_string())
}

impl Forge for GiteaForge {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            native_review_state: true,
            native_sub_issues: false,
        }
    }

    fn whoami(&self) -> Result<User> {
        let user: RawUser = self.http.get_json("/user")?;
        Ok(User { login: user.login })
    }

    fn issue_get(&self, n: u64) -> Result<Issue> {
        self.raw_issue(n)?.into_issue()
    }

    fn issue_create(&self, new: &NewIssue) -> Result<Issue> {
        let names: Vec<&str> = new.labels.iter().map(String::as_str).collect();
        let label_ids = if names.is_empty() {
            Vec::new()
        } else {
            self.label_ids(&self.repo_labels()?, &names)?
        };
        let mut body = json!({ "title": new.title, "body": new.body });
        if !label_ids.is_empty() {
            body["labels"] = json!(label_ids);
        }
        if let Some(m) = new.milestone {
            body["milestone"] = json!(m);
        }
        let raw: RawIssue = self
            .http
            .send_json(Method::Post, &self.path("/issues"), &body)?;
        let n = raw.number;
        // Gitea drops labels and milestone it won't let this account set on
        // create; set them afterwards so the issue matches what was asked
        // (or the call fails with the forge's reason).
        let mut issue = raw.into_issue()?;
        let mut wanted: Vec<String> = new.labels.clone();
        wanted.sort();
        wanted.dedup();
        if issue.labels != wanted && !label_ids.is_empty() {
            // Additive, like `issue_labels`: never replaces the set.
            let request = self
                .http
                .request(Method::Post, &self.path(&format!("/issues/{n}/labels")))
                .json(&json!({ "labels": label_ids }))?
                .idempotent();
            self.http.send(request)?;
            issue = self.issue_get(n)?;
        }
        if let Some(m) = new.milestone
            && issue.milestone.as_ref().map(|x| x.number) != Some(m)
        {
            self.send_body(
                Method::Patch,
                &format!("/issues/{n}"),
                &json!({ "milestone": m }),
            )?;
            issue = self.issue_get(n)?;
        }
        Ok(issue)
    }

    fn issue_edit_body(&self, n: u64, body: &str) -> Result<()> {
        self.send_body(
            Method::Patch,
            &format!("/issues/{n}"),
            &json!({ "body": body }),
        )
    }

    fn issue_set_state(&self, n: u64, state: IssueState) -> Result<()> {
        self.send_body(
            Method::Patch,
            &format!("/issues/{n}"),
            &json!({ "state": state.as_str() }),
        )
    }

    /// Adds with `POST /issues/{n}/labels` (additive) and removes with
    /// one `DELETE /issues/{n}/labels/{id}` per label, so labels someone
    /// else adds or removes meanwhile are kept: nothing writes the whole
    /// set from a snapshot.
    fn issue_labels(&self, n: u64, add: &[&str], remove: &[&str]) -> Result<()> {
        if add.is_empty() && remove.is_empty() {
            return Ok(());
        }
        let issue = self.raw_issue(n)?;
        let current: Vec<&RawLabel> = issue.labels.iter().flatten().collect();
        let add_ids = if add.is_empty() {
            Vec::new()
        } else {
            self.label_ids(&self.repo_labels()?, add)?
        };
        let mut missing: Vec<u64> = add_ids
            .into_iter()
            .filter(|id| !current.iter().any(|l| l.id == *id))
            .collect();
        missing.sort_unstable();
        missing.dedup();
        if !missing.is_empty() {
            let request = self
                .http
                .request(Method::Post, &self.path(&format!("/issues/{n}/labels")))
                .json(&json!({ "labels": missing }))?
                // Adding a label twice is harmless: safe to retry.
                .idempotent();
            self.http.send(request)?;
        }
        // Removing a label the issue doesn't have is a 204 too, so a
        // retried DELETE is harmless.
        let mut removed = Vec::new();
        for label in current {
            let name = label.name.as_str();
            if remove.contains(&name) && !add.contains(&name) && !removed.contains(&label.id) {
                self.http.send(self.http.request(
                    Method::Delete,
                    &self.path(&format!("/issues/{n}/labels/{}", label.id)),
                ))?;
                removed.push(label.id);
            }
        }
        Ok(())
    }

    fn issue_list(&self, q: &IssueQuery) -> Result<Vec<Issue>> {
        let state = q.state.map_or("all", IssueState::as_str);
        let mut rest = format!("/issues?type=issues&state={state}");
        if !q.labels.is_empty() {
            let names: Vec<String> = q.labels.iter().map(|l| enc(l)).collect();
            rest.push_str(&format!("&labels={}", names.join(",")));
        }
        // No `milestones=` filter: Gitea reads each value as a milestone
        // title first and only then as an id, so the id 5 would select a
        // milestone titled "5". The milestone is filtered by id below.
        let raw: Vec<RawIssue> = self.get_all(&rest)?;
        let mut issues = Vec::new();
        for r in raw {
            if r.pull_request.is_some() {
                continue;
            }
            let issue = r.into_issue()?;
            let state_ok = q.state.is_none_or(|s| s == issue.state);
            let labels_ok = q.labels.iter().all(|l| issue.labels.contains(l));
            let milestone_ok = q
                .milestone
                .is_none_or(|m| issue.milestone.as_ref().map(|x| x.number) == Some(m));
            if state_ok && labels_ok && milestone_ok {
                issues.push(issue);
            }
        }
        issues.sort_by_key(|i| i.number);
        issues.dedup_by_key(|i| i.number);
        Ok(issues)
    }

    fn comments(&self, n: u64) -> Result<Vec<Comment>> {
        let raw: Vec<RawComment> = self.get_all(&format!("/issues/{n}/comments"))?;
        let mut comments = raw
            .into_iter()
            .map(RawComment::into_comment)
            .collect::<Result<Vec<_>>>()?;
        comments.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
        Ok(comments)
    }

    fn comment_create(&self, n: u64, comment: &NewComment) -> Result<Comment> {
        let body = json!({ "body": comment.render() });
        let path = self.path(&format!("/issues/{n}/comments"));
        create_once(
            self.http.policy(),
            comment.event_id(),
            || {
                let raw: RawComment = self.http.send_json(Method::Post, &path, &body)?;
                raw.into_comment()
            },
            |id| Ok(find_by_event_id(self.comments(n)?, id)),
        )
    }

    fn blockers(&self, n: u64) -> Result<Vec<u64>> {
        self.raw_blockers(n)
    }

    fn add_blocker(&self, n: u64, blocker: u64) -> Result<()> {
        if self.raw_blockers(n)?.contains(&blocker) {
            return Ok(());
        }
        let body = self.dependency_body(blocker);
        match self.send_body(Method::Post, &format!("/issues/{n}/dependencies"), &body) {
            // Gitea answers 500 to a duplicate edge: a racing add, or one
            // that went through before a lost response.
            Err(e) if e.is_ambiguous() && self.raw_blockers(n)?.contains(&blocker) => Ok(()),
            other => other,
        }
    }

    fn remove_blocker(&self, n: u64, blocker: u64) -> Result<()> {
        if !self.raw_blockers(n)?.contains(&blocker) {
            return Ok(());
        }
        let body = self.dependency_body(blocker);
        match self.send_body(Method::Delete, &format!("/issues/{n}/dependencies"), &body) {
            Err(e) if e.is_ambiguous() && !self.raw_blockers(n)?.contains(&blocker) => Ok(()),
            other => other,
        }
    }

    fn children(&self, parent: u64) -> Result<Vec<u64>> {
        let issue = self.raw_issue(parent)?;
        Ok(task_list_children(
            issue.body.as_deref().unwrap_or_default(),
        ))
    }

    /// Appends `- [ ] #child` to the parent's body with Gitea's optimistic
    /// lock: the PATCH carries the `content_version` that was read, and
    /// Gitea refuses it (409) if the body changed since (another
    /// `add_child`, a human's edit). Then the body is read again and the
    /// line appended to the new one, up to `BODY_EDIT_ATTEMPTS` times.
    ///
    /// A Gitea that doesn't report `content_version` can't refuse a stale
    /// write, so an edit made meanwhile could be lost without notice:
    /// `add_child` fails with [`ForgeError::Unsupported`] instead, before
    /// writing anything. Gitea 28.x always reports it. This assumes a Gitea
    /// that reports `content_version` also honours it on edit (refusing a
    /// stale one with 409), as 28.x does.
    fn add_child(&self, parent: u64, child: u64) -> Result<()> {
        if parent == child {
            return Err(ForgeError::invalid(format!(
                "issue #{parent} can't be its own child"
            )));
        }
        for _ in 0..BODY_EDIT_ATTEMPTS {
            let issue = self.raw_issue(parent)?;
            let body = issue.body.unwrap_or_default();
            // Also how a PATCH that landed before its answer was lost ends:
            // the client's retry gets 409, and the re-read finds the line.
            if task_list_children(&body).contains(&child) {
                return Ok(());
            }
            let Some(version) = issue.content_version else {
                return Err(ForgeError::Unsupported {
                    what: format!(
                        "Gitea did not return content_version for #{parent}; add_child \
                         needs Gitea's optimistic lock (Gitea 1.19+/28.x)"
                    ),
                });
            };
            let patch = json!({
                "body": append_task_list_child(&body, child),
                "content_version": version,
            });
            match self.send_body(Method::Patch, &format!("/issues/{parent}"), &patch) {
                Ok(()) => return Ok(()),
                Err(ForgeError::Rejected { status: 409, .. }) => continue,
                Err(e) => return Err(e),
            }
        }
        Err(ForgeError::Rejected {
            status: 409,
            message: format!(
                "issue #{parent}'s body kept changing: #{child} not added after \
                 {BODY_EDIT_ATTEMPTS} attempts"
            ),
        })
    }

    fn milestone_get(&self, m: &MilestoneRef) -> Result<Milestone> {
        self.milestone_raw(m)?.into_milestone()
    }

    fn milestone_edit(&self, m: &MilestoneRef, description: &str) -> Result<()> {
        let id = match m {
            MilestoneRef::Number(id) => *id,
            MilestoneRef::Title(_) => self.milestone_raw(m)?.id,
        };
        self.send_body(
            Method::Patch,
            &format!("/milestones/{id}"),
            &json!({ "description": description }),
        )
    }

    fn pr_get(&self, n: u64) -> Result<Pr> {
        let mut raw = self.raw_pr(n)?;
        // Gitea checks mergeability in the background after a push or a new
        // PR; until it's done `mergeable` reads false.
        let mut polls = 0;
        while raw.state == "open" && !raw.merged && !raw.mergeable && polls < MERGEABLE_POLLS {
            self.http.policy().sleep(MERGEABLE_WAIT);
            raw = self.raw_pr(n)?;
            polls += 1;
        }
        raw.into_pr()
    }

    fn pr_create(&self, new: &NewPr) -> Result<Pr> {
        let raw: RawPr = self.http.send_json(
            Method::Post,
            &self.path("/pulls"),
            &json!({
                "title": new.title,
                "body": new.body,
                "head": new.head,
                "base": new.base,
            }),
        )?;
        raw.into_pr()
    }

    fn pr_edit_body(&self, n: u64, body: &str) -> Result<()> {
        self.send_body(
            Method::Patch,
            &format!("/pulls/{n}"),
            &json!({ "body": body }),
        )
    }

    fn reviews(&self, n: u64) -> Result<Vec<Review>> {
        let raw = self.raw_reviews(n)?;
        let mut reviews = Vec::new();
        for r in raw {
            if let Some(review) = self.review_with_comments(n, r)? {
                reviews.push(review);
            }
        }
        reviews.sort_by_key(|r| r.id);
        Ok(reviews)
    }

    fn review_submit(&self, n: u64, review: &NewReview) -> Result<Review> {
        let head = self.raw_pr(n)?.head.sha;
        let comments: Vec<Value> = review
            .comments
            .iter()
            .map(|c| json!({ "path": c.path, "body": c.body, "new_position": c.line }))
            .collect();
        let body = json!({
            "body": review.body.render(),
            "event": review_event(review.state),
            "commit_id": head,
            "comments": comments,
        });
        self.post_review(n, &body, review.body.event_id())
    }

    fn review_reply(&self, n: u64, comment_id: u64, reply: &NewComment) -> Result<ReviewComment> {
        let original = self.raw_review_comment(n, comment_id)?;
        let text = reply.render();
        // Same side as the original: Gitea reports a comment on the old
        // side of the diff with `position` 0 and its line in
        // `original_position`, and takes it back as `old_position`.
        let inline = if original.position > 0 {
            json!({ "path": original.path, "body": text, "new_position": original.position })
        } else if original.original_position > 0 {
            json!({ "path": original.path, "body": text, "old_position": original.original_position })
        } else {
            // No line on either side (a file-level comment, or one Gitea
            // lost the line of): `old_position: 0` would not anchor anywhere.
            return Err(ForgeError::invalid(format!(
                "review comment {comment_id} on #{n} has no line to reply at"
            )));
        };
        let head = self.raw_pr(n)?.head.sha;
        let body = json!({
            "body": "",
            "event": "COMMENT",
            "commit_id": head,
            "comments": [inline],
        });
        // Gitea has no reply endpoint: the reply is a one-comment review.
        // Idempotent by the reply's event id, found as the inline comment
        // carrying it (the wrapping review's body is empty).
        self.review_create_once(
            n,
            &body,
            reply.event_id(),
            || {
                self.post_review(n, &body, None)?
                    .comments
                    .into_iter()
                    .find(|c| c.body == text)
                    .ok_or_else(|| {
                        ForgeError::decode(format!("reply on #{n} came back without its comment"))
                    })
            },
            |id, raw| {
                for r in raw.iter().cloned() {
                    if let Some(review) = self.review_with_comments(n, r)?
                        && let Some(found) = review
                            .comments
                            .into_iter()
                            .find(|c| crate::comment::event_id(&c.body).as_deref() == Some(id))
                    {
                        return Ok(Some(found));
                    }
                }
                Ok(None)
            },
        )
    }

    fn statuses(&self, sha: &str) -> Result<Vec<CheckStatus>> {
        let raw: Vec<RawStatus> = self.get_all(&format!("/commits/{}/statuses", enc(sha)))?;
        // The newest status (highest id) per context.
        let mut latest: BTreeMap<String, RawStatus> = BTreeMap::new();
        for s in raw {
            match latest.get(&s.context) {
                Some(seen) if seen.id >= s.id => {}
                _ => {
                    latest.insert(s.context.clone(), s);
                }
            }
        }
        Ok(latest
            .into_values()
            .map(|s| CheckStatus {
                state: check_state(&s.status),
                name: s.context,
            })
            .collect())
    }

    fn merge(&self, n: u64, method: MergeMethod, expected_head: &str) -> Result<MergeResult> {
        let pr = self.raw_pr(n)?;
        if pr.merged {
            return Err(ForgeError::NotMergeable {
                message: format!("PR #{n} is already merged"),
            });
        }
        if pr.state != "open" {
            return Err(ForgeError::NotMergeable {
                message: format!("PR #{n} is closed"),
            });
        }
        if pr.head.sha != expected_head {
            return Err(ForgeError::HeadMoved {
                expected: expected_head.to_string(),
                actual: pr.head.sha,
            });
        }
        let body = json!({
            "Do": merge_do(method),
            "head_commit_id": expected_head,
            "delete_branch_after_merge": false,
        });
        let path = format!("/pulls/{n}/merge");
        let mut attempt = 0;
        loop {
            match self.send_body(Method::Post, &path, &body) {
                Ok(()) => break,
                Err(ForgeError::Rejected { status, message }) => {
                    // A push between our read and the merge: Gitea refuses
                    // because of `head_commit_id`.
                    let now = self.raw_pr(n)?;
                    if now.head.sha != expected_head {
                        return Err(ForgeError::HeadMoved {
                            expected: expected_head.to_string(),
                            actual: now.head.sha,
                        });
                    }
                    if now.merged {
                        break;
                    }
                    // 405 "try again later" while Gitea is still checking.
                    if status == 405
                        && message.to_ascii_lowercase().contains("try again")
                        && attempt < MERGEABLE_POLLS
                    {
                        self.http.policy().sleep(MERGEABLE_WAIT);
                        attempt += 1;
                        continue;
                    }
                    return Err(ForgeError::NotMergeable {
                        message: format!("{status}: {message}"),
                    });
                }
                Err(e) if e.is_ambiguous() => {
                    // No answer: the merge may have happened. Only a merge
                    // of the head we checked counts as ours.
                    let now = self.raw_pr(n)?;
                    if !now.merged {
                        return Err(e);
                    }
                    if now.head.sha != expected_head {
                        return Err(ForgeError::HeadMoved {
                            expected: expected_head.to_string(),
                            actual: now.head.sha,
                        });
                    }
                    break;
                }
                Err(e) => return Err(e),
            }
        }
        let merged = self.raw_pr(n)?;
        Ok(MergeResult {
            sha: merged.merge_commit_sha.filter(|s| !s.is_empty()),
        })
    }

    fn labels_ensure(&self, labels: &[LabelSpec]) -> Result<LabelsEnsured> {
        let existing = self.repo_labels()?;
        let mut result = LabelsEnsured::default();
        for spec in labels {
            // `LabelSpec::color` is public, so it may arrive un-normalized.
            let color = normalize_color(&spec.color);
            match existing.iter().find(|l| l.name == spec.name) {
                None => {
                    self.send_body(
                        Method::Post,
                        "/labels",
                        &json!({
                            "name": spec.name,
                            "color": format!("#{color}"),
                            "description": spec.description,
                        }),
                    )?;
                    result.created.push(spec.name.clone());
                }
                Some(label)
                    if normalize_color(&label.color) != color
                        || label.description.as_deref().unwrap_or_default() != spec.description =>
                {
                    self.send_body(
                        Method::Patch,
                        &format!("/labels/{}", label.id),
                        &json!({
                            "color": format!("#{color}"),
                            "description": spec.description,
                        }),
                    )?;
                    result.updated.push(spec.name.clone());
                }
                Some(_) => {}
            }
        }
        Ok(result)
    }
}

// Gitea's JSON, as much of it as devlore reads.

/// A string that may be `null` or missing: both read as empty.
fn nullable<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<String, D::Error> {
    Ok(Option::<String>::deserialize(d)?.unwrap_or_default())
}

#[derive(Debug, Clone, Deserialize)]
struct RawUser {
    login: String,
}

#[derive(Debug, Deserialize)]
struct RawLabel {
    id: u64,
    name: String,
    #[serde(default, deserialize_with = "nullable")]
    color: String,
    #[serde(default)]
    description: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawMilestone {
    id: u64,
    title: String,
    #[serde(default, deserialize_with = "nullable")]
    description: String,
    #[serde(default, deserialize_with = "nullable")]
    state: String,
}

impl RawMilestone {
    fn into_milestone(self) -> Result<Milestone> {
        Ok(Milestone {
            number: self.id,
            title: self.title,
            description: self.description,
            state: issue_state(&self.state)?,
        })
    }
}

#[derive(Debug, Deserialize)]
struct RawIssue {
    number: u64,
    title: String,
    #[serde(default)]
    body: Option<String>,
    state: String,
    #[serde(default)]
    labels: Option<Vec<RawLabel>>,
    #[serde(default)]
    milestone: Option<RawMilestone>,
    #[serde(default)]
    user: Option<RawUser>,
    #[serde(default)]
    pull_request: Option<Value>,
    /// Bumped on every body edit; a PATCH that sends it is refused with 409
    /// when the body changed since.
    #[serde(default)]
    content_version: Option<u64>,
}

impl RawIssue {
    fn into_issue(self) -> Result<Issue> {
        let mut labels: Vec<String> = self
            .labels
            .unwrap_or_default()
            .into_iter()
            .map(|l| l.name)
            .collect();
        labels.sort();
        labels.dedup();
        Ok(Issue {
            number: self.number,
            title: self.title,
            body: self.body.unwrap_or_default(),
            state: issue_state(&self.state)?,
            labels,
            milestone: self.milestone.map(|m| MilestoneInfo {
                number: m.id,
                title: m.title,
            }),
            author: login_of(self.user.as_ref()),
        })
    }
}

#[derive(Debug, Deserialize)]
struct RawComment {
    id: u64,
    #[serde(default)]
    user: Option<RawUser>,
    #[serde(default, deserialize_with = "nullable")]
    body: String,
    created_at: String,
    updated_at: String,
}

impl RawComment {
    fn into_comment(self) -> Result<Comment> {
        Ok(Comment {
            id: self.id,
            author: login_of(self.user.as_ref()),
            body: self.body,
            created_at: parse_timestamp(&self.created_at)?,
            updated_at: parse_timestamp(&self.updated_at)?,
        })
    }
}

#[derive(Debug, Deserialize)]
struct RawRepoRef {
    #[serde(default, deserialize_with = "nullable")]
    owner: String,
    #[serde(default, deserialize_with = "nullable")]
    name: String,
}

#[derive(Debug, Deserialize)]
struct RawDependency {
    number: u64,
    #[serde(default)]
    repository: Option<RawRepoRef>,
}

#[derive(Debug, Deserialize)]
struct RawBranch {
    #[serde(rename = "ref", default, deserialize_with = "nullable")]
    name: String,
    #[serde(default, deserialize_with = "nullable")]
    sha: String,
}

#[derive(Debug, Deserialize)]
struct RawPr {
    number: u64,
    title: String,
    #[serde(default, deserialize_with = "nullable")]
    body: String,
    state: String,
    #[serde(default)]
    merged: bool,
    #[serde(default)]
    mergeable: bool,
    head: RawBranch,
    base: RawBranch,
    #[serde(default)]
    user: Option<RawUser>,
    #[serde(default)]
    merge_commit_sha: Option<String>,
}

impl RawPr {
    fn into_pr(self) -> Result<Pr> {
        let state = if self.merged {
            PrState::Merged
        } else {
            match issue_state(&self.state)? {
                IssueState::Open => PrState::Open,
                IssueState::Closed => PrState::Closed,
            }
        };
        Ok(Pr {
            number: self.number,
            title: self.title,
            body: self.body,
            state,
            head_ref: self.head.name,
            head_sha: self.head.sha,
            base: self.base.name,
            mergeable: Some(self.mergeable),
            author: login_of(self.user.as_ref()),
        })
    }
}

/// The inline comments of a review request body (as `post_review` takes
/// it), as the review comments they become, with id 0: not known yet,
/// [`Forge::reviews`] reads them with their ids.
fn sent_inline_comments(body: &Value, author: &str) -> Vec<ReviewComment> {
    let text = |c: &Value, key: &str| c[key].as_str().unwrap_or_default().to_string();
    body["comments"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
        .iter()
        .map(|c| ReviewComment {
            id: 0,
            author: author.to_string(),
            path: text(c, "path"),
            line: c["new_position"]
                .as_u64()
                .or_else(|| c["old_position"].as_u64())
                .unwrap_or(0),
            body: text(c, "body"),
        })
        .collect()
}

#[derive(Debug, Clone, Deserialize)]
struct RawReview {
    id: u64,
    #[serde(default)]
    user: Option<RawUser>,
    #[serde(default, deserialize_with = "nullable")]
    state: String,
    #[serde(default, deserialize_with = "nullable")]
    body: String,
    #[serde(default)]
    commit_id: Option<String>,
    #[serde(default)]
    comments_count: Option<u64>,
}

#[derive(Debug, Deserialize)]
struct RawReviewComment {
    id: u64,
    #[serde(default)]
    user: Option<RawUser>,
    #[serde(default, deserialize_with = "nullable")]
    path: String,
    #[serde(default, deserialize_with = "nullable")]
    body: String,
    /// The line in the new file; 0 when the comment is on the old side.
    #[serde(default)]
    position: u64,
    #[serde(default)]
    original_position: u64,
}

impl RawReviewComment {
    fn into_comment(self) -> ReviewComment {
        ReviewComment {
            id: self.id,
            author: login_of(self.user.as_ref()),
            path: self.path,
            line: if self.position > 0 {
                self.position
            } else {
                self.original_position
            },
            body: self.body,
        }
    }
}

#[derive(Debug, Deserialize)]
struct RawStatus {
    id: u64,
    #[serde(default, deserialize_with = "nullable")]
    context: String,
    #[serde(default, deserialize_with = "nullable")]
    status: String,
}

#[cfg(test)]
mod tests;
