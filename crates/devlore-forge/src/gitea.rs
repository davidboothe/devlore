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
//!   the new file). `review_reply` uses Gitea's native reply endpoint
//!   (`POST /pulls/{n}/comments/{id}/replies`), which keeps the original
//!   comment's file, side and line. A review POST absorbs the account's
//!   pending review (draft) on the PR, so a review is not posted (it fails
//!   with `Conflict`) while the account has any pending review there,
//!   including a half-made one a failed POST left. devlore never deletes a
//!   pending review: it is deleted or submitted by hand, then the call is
//!   retried. Review and reply writes with an event id look it up before
//!   posting, so a later call finds one that landed. After a timeout, a
//!   connection error or a 502/503/504 the POST may still be running, so a
//!   write the lookup doesn't find is not re-posted: the call fails with
//!   the ambiguous error. After a 500 it is posted again, unless the
//!   account now has a pending review on the PR (then `Conflict`).
//! - **Permissions** are `GET /collaborators/{login}/permission`'s
//!   `permission` (`none`, `read`, `write`, `admin`, `owner`; `owner` is
//!   `Admin`). Gitea answers 404 for an account that doesn't exist (`None`),
//!   and an existing non-collaborator with `read` on a public repo or `none`
//!   on a private one. Only a site admin or a repo admin may ask about
//!   another account: anyone else gets 403, which stays an error.
//! - **Statuses** come from `/commits/{sha}/statuses`; the newest status per
//!   context wins. Gitea's `warning` counts as `Failure` and `skipped` as
//!   `Success`.
//! - **Files** are `GET /contents/{path}?ref={branch}` (base64); a 404 is
//!   `None`.

use std::collections::{BTreeMap, BTreeSet};
use std::time::Duration;

use base64::Engine;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::{Value, json};

use crate::comment::NewComment;
use crate::error::{ForgeError, Result};
use crate::forge::Forge;
use crate::http::{HttpClient, Method};
use crate::idempotent::{create_once, find_by_event_id};
use crate::types::{
    Allow, BranchInfo, BranchMerge, BranchProtection, BranchStart, Compare, FileUrl, PrQuery,
    ProtectionSupport, RepoInfo,
};
use crate::types::{
    Capabilities, CheckState, CheckStatus, Comment, Issue, IssueQuery, IssueState, LabelSpec,
    LabelsEnsured, MergeMethod, MergeResult, Milestone, MilestoneInfo, MilestoneRef, NewIssue,
    NewPr, NewReview, Permission, Pr, PrState, Review, ReviewComment, ReviewState, User,
    normalize_color, parse_timestamp,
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

    /// The Gitea's web root: the API root without `/api/v1`.
    fn web_url(&self) -> String {
        let base = self.http.base_url().trim_end_matches('/');
        base.strip_suffix("/api/v1").unwrap_or(base).to_string()
    }

    /// A file's raw link (forge.md, "Assets"), every segment encoded.
    fn raw_link(&self, branch: &str, path: &str) -> String {
        let segs = |p: &str| p.split('/').map(enc).collect::<Vec<_>>().join("/");
        format!(
            "{}/{}/{}/raw/branch/{}/{}",
            self.web_url(),
            enc(&self.owner),
            enc(&self.repo),
            segs(branch),
            segs(path)
        )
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

    /// The id of the review holding inline comment `comment_id` on PR `n`.
    fn review_of_comment(&self, n: u64, comment_id: u64) -> Result<u64> {
        for review in self.raw_reviews(n)? {
            if review_state(&review.state).is_none() || review.comments_count == Some(0) {
                continue;
            }
            let comments: Vec<RawReviewComment> =
                self.get(&format!("/pulls/{n}/reviews/{}/comments", review.id))?;
            if comments.iter().any(|c| c.id == comment_id) {
                return Ok(review.id);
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

    /// A submitted review (`raw`, known to be posted) with its inline
    /// comments. If they can't be read, the ones in the request `body` are
    /// returned, with id 0 (not known yet; `reviews` reads them with their
    /// ids): the review exists, so a failed read may not turn the write
    /// into a failure. `None` for a review that isn't submitted.
    fn posted_review(&self, n: u64, raw: RawReview, body: &Value) -> Option<Review> {
        let state = review_state(&raw.state)?;
        let author = login_of(raw.user.as_ref());
        let comments = if raw.comments_count == Some(0) {
            Vec::new()
        } else {
            self.review_comments(n, raw.id)
                .unwrap_or_else(|_| sent_inline_comments(body, &author))
        };
        Some(Review {
            id: raw.id,
            author,
            state,
            body: raw.body,
            commit_sha: raw.commit_id.filter(|s| !s.is_empty()),
            comments,
        })
    }

    /// Posts a review (a JSON body for `POST /pulls/{n}/reviews`) and reads
    /// it back with its comments, idempotent by `event_id` by the rules of
    /// [`GiteaForge::create_guarded`].
    ///
    /// Gitea's review POST absorbs the account's pending review (draft) on
    /// the PR, inline comments and all. So before every POST (the first,
    /// and a re-post after a 500), any pending review of the account on the
    /// PR fails the call with [`ForgeError::Conflict`], with nothing more
    /// posted and nothing deleted (see
    /// [`GiteaForge::check_own_pending_reviews`]).
    fn post_review(&self, n: u64, body: &Value, event_id: Option<&str>) -> Result<Review> {
        // The reviews as the last lookup read them, for the pending check
        // that follows it.
        let seen: std::cell::RefCell<Option<Vec<RawReview>>> = Default::default();
        self.create_guarded(
            event_id,
            || {
                let raw: RawReview = self.http.send_json(
                    Method::Post,
                    &self.path(&format!("/pulls/{n}/reviews")),
                    body,
                )?;
                self.posted_review(n, raw, body).ok_or_else(|| {
                    ForgeError::decode(format!("review on #{n} came back without a state"))
                })
            },
            |id| {
                let raw = self.raw_reviews(n)?;
                let found = raw
                    .iter()
                    .find(|r| {
                        review_state(&r.state).is_some()
                            && crate::comment::event_id(&r.body).as_deref() == Some(id)
                    })
                    .cloned();
                *seen.borrow_mut() = Some(raw);
                Ok(found.and_then(|r| self.posted_review(n, r, body)))
            },
            |after_500| {
                let raw = match seen.borrow_mut().take() {
                    Some(raw) => raw,
                    None => self.raw_reviews(n)?,
                };
                self.check_own_pending_reviews(n, &raw, body, after_500)
            },
        )
    }

    /// Creates something once by its event id, for writes a re-post would
    /// visibly duplicate (reviews, replies): `post` writes it, `lookup`
    /// finds it by event id, and `before_post` runs before every POST (a
    /// check; its error ends the call with nothing more posted).
    /// `before_post` is told whether a POST of this call failed with a
    /// finished request (a 500) just before.
    ///
    /// With an `event_id`, `lookup` runs first, on every call: a write an
    /// earlier call made (whose answer was lost) is returned without
    /// posting. Reviews and replies are rare, so the extra GET is cheap.
    ///
    /// After a failed POST, which failures may be re-posted depends on
    /// whether Gitea finished the request:
    /// - A timeout, a connection error, or a 502, 503 or 504 (a proxy or
    ///   gateway gave up; Gitea may still be working on it): the POST may
    ///   still be running. If the lookup doesn't find the write, the POST's
    ///   own ambiguous error is returned, without a re-post, and the caller
    ///   retries later through the lookup. A duplicate is visible noise; an
    ///   ambiguous error is recoverable.
    /// - Any other 5xx (a 500) comes from Gitea itself: the request is
    ///   over. `before_post(true)` runs, then the write is posted again.
    ///
    /// A window remains, because Gitea has no server-side idempotency: a
    /// POST still running on the server when a later call's lookup runs
    /// isn't found yet, so that call posts again.
    fn create_guarded<T>(
        &self,
        event_id: Option<&str>,
        mut post: impl FnMut() -> Result<T>,
        mut lookup: impl FnMut(&str) -> Result<Option<T>>,
        mut before_post: impl FnMut(bool) -> Result<()>,
    ) -> Result<T> {
        if let Some(id) = event_id
            && let Some(found) = lookup(id)?
        {
            return Ok(found);
        }
        before_post(false)?;
        let unfinished = std::cell::Cell::new(false);
        // An error of `before_post` during recovery: `create_once` would
        // replace it with the POST's error, so it is kept here.
        let refused: std::cell::RefCell<Option<ForgeError>> = Default::default();
        let result = create_once(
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
                if let Some(found) = lookup(id)? {
                    return Ok(Some(found));
                }
                if unfinished.get() {
                    // A failed lookup makes `create_once` return the POST's
                    // own ambiguous error instead of posting again.
                    return Err(ForgeError::invalid(
                        "the POST may still be running: not posting it again",
                    ));
                }
                if let Err(e) = before_post(true) {
                    *refused.borrow_mut() = Some(e.clone());
                    return Err(e);
                }
                Ok(None)
            },
        );
        match (result, refused.into_inner()) {
            (Err(_), Some(refusal)) => Err(refusal),
            (result, _) => result,
        }
    }

    /// Every review on PR `n` as Gitea lists it, pending ones included
    /// (Gitea shows a pending review to its author only). Gitea pages the
    /// list before hiding other accounts' pending reviews, so a page can
    /// come back empty before a later one holds ours: every page the total
    /// count implies is read ([`HttpClient::get_all`]), and a list that
    /// can't be read in full is an error, so the pending-review check
    /// never takes a short list for "no draft".
    fn raw_reviews(&self, n: u64) -> Result<Vec<RawReview>> {
        self.get_all(&format!("/pulls/{n}/reviews"))
    }

    /// Checks this account's pending reviews on PR `n` (`reviews` as
    /// [`GiteaForge::raw_reviews`] read them) before posting the review
    /// `sent` (the request body); `after_500` when a POST of this same call
    /// just failed with a 500.
    ///
    /// Gitea creates a review by first storing each inline comment in a
    /// pending review, then submitting it, and a review POST absorbs the
    /// account's pending review on the PR. A POST that fails in between
    /// leaves its pending review behind; a re-post would carry every inline
    /// comment twice, and a draft (a person's in the web UI, or another
    /// devlore process's review in flight) would be submitted with ours.
    ///
    /// So any pending review of the account fails with
    /// [`ForgeError::Conflict`], and nothing is ever deleted: matching
    /// inline comments (path and body) can't prove a draft is the one our
    /// POST left, since a person's draft may hold the same text on another
    /// line. The message says which case it likely is: after a 500, that
    /// the POST failed and the draft may hold its comments; otherwise
    /// whether the draft holds exactly this review's comments (probably an
    /// earlier failed attempt) or is unrelated. Either way the draft keeps
    /// blocking until someone deletes or submits it (a manual step).
    /// devlore never leaves a review pending on purpose.
    fn check_own_pending_reviews(
        &self,
        n: u64,
        reviews: &[RawReview],
        sent: &Value,
        after_500: bool,
    ) -> Result<()> {
        let pending: Vec<&RawReview> = reviews.iter().filter(|r| r.state == "PENDING").collect();
        if pending.is_empty() {
            return Ok(());
        }
        let sent = sent_inline_comments(sent, "");
        // An admin sees other accounts' pending reviews: only ours count.
        let me = self.whoami()?.login;
        // Drafts holding exactly this review's comments, and other ones.
        let (mut matching, mut unrelated) = (Vec::new(), Vec::new());
        for review in pending {
            if !login_of(review.user.as_ref()).eq_ignore_ascii_case(&me) {
                continue;
            }
            let comments = self.review_comments(n, review.id)?;
            let matches = !comments.is_empty()
                && comments
                    .iter()
                    .all(|c| sent.iter().any(|s| s.path == c.path && s.body == c.body));
            if matches {
                matching.push(review.id);
            } else {
                unrelated.push(review.id);
            }
        }
        let message = if after_500 {
            let Some(id) = matching.first().or(unrelated.first()) else {
                return Ok(());
            };
            format!(
                "the review POST on PR #{n} failed with 500, and account {me} has a \
                 pending review #{id} that may hold its comments; delete or submit it, \
                 then retry"
            )
        } else if let Some(id) = unrelated.first() {
            format!(
                "account {me} has an unrelated pending review #{id} on PR #{n}; \
                 submit or delete it first"
            )
        } else if let Some(id) = matching.first() {
            format!(
                "account {me} has a pending review #{id} on PR #{n} holding this \
                 review's comments, probably from an earlier failed attempt; \
                 delete or submit it, then retry"
            )
        } else {
            return Ok(());
        };
        Err(ForgeError::Conflict { message })
    }
}

/// Percent-encodes a revision (a branch name or SHA) for a compare path,
/// keeping its `/`s: `milestone/v1` stays one revision in
/// `/compare/{base}...{head}`.
fn enc_rev(rev: &str) -> String {
    rev.split('/').map(enc).collect::<Vec<_>>().join("/")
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
/// (`owner/repo#13`), plain mentions and lines inside fenced code blocks
/// (```` ``` ```` or `~~~`) are not children.
pub fn task_list_children(body: &str) -> Vec<u64> {
    let mut children = Vec::new();
    for line in unfenced_lines(body).0 {
        if let Some(n) = task_list_entry(line)
            && !children.contains(&n)
        {
            children.push(n);
        }
    }
    children
}

/// The lines of `body` outside fenced code blocks (the fence lines
/// themselves left out), and the fence still open at the end, if any.
fn unfenced_lines(body: &str) -> (Vec<&str>, Option<String>) {
    let mut lines = Vec::new();
    // The open fence: its character and length.
    let mut open: Option<(char, usize)> = None;
    for line in body.lines() {
        let trimmed = line.trim_start();
        // At most 3 spaces of indent (4 make an indented code line), and
        // a backtick fence's info string has no backtick (```` ```a``` ````
        // is inline code).
        let indent = line.len() - trimmed.len();
        let fence = trimmed
            .chars()
            .next()
            .filter(|c| matches!(c, '`' | '~') && indent < 4)
            .map(|c| (c, trimmed.chars().take_while(|&x| x == c).count()))
            .filter(|&(c, len)| len >= 3 && !(c == '`' && trimmed[len..].contains('`')));
        match (open, fence) {
            (None, Some(f)) => open = Some(f),
            // A closing fence: the same character, at least as long, and
            // nothing after it.
            (Some((c, len)), Some((fc, flen)))
                if fc == c && flen >= len && trimmed[flen..].trim().is_empty() =>
            {
                open = None;
            }
            (Some(_), _) => {}
            (None, None) => lines.push(line),
        }
    }
    (lines, open.map(|(c, len)| c.to_string().repeat(len)))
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
/// task list, otherwise after a blank line. A code block left open at the
/// end is closed first, so the line is not code.
pub fn append_task_list_child(body: &str, child: u64) -> String {
    let trimmed = body.trim_end();
    let line = format!("- [ ] #{child}");
    if trimmed.is_empty() {
        return line;
    }
    if let (_, Some(fence)) = unfenced_lines(trimmed) {
        return format!("{trimmed}\n{fence}\n\n{line}");
    }
    let last = trimmed.lines().last().unwrap_or_default();
    // A closing fence line is no task entry, so a list inside a code
    // block at the end is not continued.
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

/// Gitea's access mode names (`AccessMode.ToString()`).
fn permission_of(text: &str) -> Result<Permission> {
    match text {
        "none" => Ok(Permission::None),
        "read" => Ok(Permission::Read),
        "write" => Ok(Permission::Write),
        "admin" | "owner" => Ok(Permission::Admin),
        other => Err(ForgeError::decode(format!("unknown permission `{other}`"))),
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

    fn permission(&self, login: &str) -> Result<Permission> {
        let path = format!("/collaborators/{}/permission", enc(login));
        match self.get::<RawPermission>(&path) {
            Ok(raw) => permission_of(&raw.permission),
            // No such account.
            Err(ForgeError::NotFound { .. }) => Ok(Permission::None),
            Err(e) => Err(e),
        }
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
    /// line appended to the new one, up to `BODY_EDIT_ATTEMPTS` times;
    /// after the last 409 the body is read once more, and the child found
    /// there counts as added.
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
        // The last 409 may be a retried PATCH of ours that had landed, or
        // another writer that added the child: read once more, no PATCH.
        let body = self.raw_issue(parent)?.body.unwrap_or_default();
        if task_list_children(&body).contains(&child) {
            return Ok(());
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

    fn milestone_list(&self) -> Result<Vec<Milestone>> {
        let mut all: Vec<RawMilestone> = self.get_all("/milestones?state=all")?;
        all.sort_by_key(|m| m.id);
        all.into_iter().map(RawMilestone::into_milestone).collect()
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

    fn pr_list(&self, q: &PrQuery) -> Result<Vec<Pr>> {
        // Gitea's list filters by state only: head and base are matched
        // here, and only PRs whose head is in this repository count (a PR
        // from a fork, or whose head repository is gone, never does).
        let state = if q.open_only { "open" } else { "all" };
        let raw: Vec<RawPr> = self.get_all(&format!("/pulls?state={state}"))?;
        let mut out = Vec::new();
        for pr in raw {
            // Only PRs from this repository's own branches: a fork's
            // branch may carry any name (`milestone/v1`, `main`).
            let own = same_repo(pr.head.repo.as_ref(), pr.base.repo.as_ref());
            if !own
                || q.head.as_ref().is_some_and(|h| *h != pr.head.name)
                || q.base.as_ref().is_some_and(|b| *b != pr.base.name)
            {
                continue;
            }
            out.push(pr.into_pr()?);
        }
        out.retain(|p| !q.open_only || p.state == PrState::Open);
        out.sort_by_key(|p| p.number);
        Ok(out)
    }

    fn pr_files(&self, n: u64) -> Result<Vec<String>> {
        let files: Vec<RawChangedFile> = self.get_all(&format!("/pulls/{n}/files"))?;
        let set: BTreeSet<String> = files.into_iter().map(|f| f.filename).collect();
        Ok(set.into_iter().collect())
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

    /// Gitea 28's native reply (`POST /pulls/{n}/comments/{id}/replies`):
    /// Gitea places the reply on the original comment's file, side and
    /// line and stores it in the original's review. Idempotent by the
    /// reply's event id, looked up in that review, by the rules of
    /// `GiteaForge::create_guarded`. A reply is a plain comment, not a
    /// review: it creates no pending review and doesn't absorb one (checked
    /// against Gitea 28.4), so no pending-review check is needed.
    fn review_reply(&self, n: u64, comment_id: u64, reply: &NewComment) -> Result<ReviewComment> {
        let review_id = self.review_of_comment(n, comment_id)?;
        let body = json!({ "body": reply.render() });
        self.create_guarded(
            reply.event_id(),
            || {
                let created: RawReviewComment = self.http.send_json(
                    Method::Post,
                    &self.path(&format!("/pulls/{n}/comments/{comment_id}/replies")),
                    &body,
                )?;
                Ok(created.into_comment())
            },
            |id| {
                let comments: Vec<RawReviewComment> =
                    self.get(&format!("/pulls/{n}/reviews/{review_id}/comments"))?;
                Ok(comments
                    .into_iter()
                    .find(|c| crate::comment::event_id(&c.body).as_deref() == Some(id))
                    .map(RawReviewComment::into_comment))
            },
            |_| Ok(()),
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

    fn file_get(&self, branch: &str, path: &str) -> Result<Option<String>> {
        let rest = crate::contents::request_path(branch, path, enc)?;
        match self.get::<Value>(&rest) {
            Ok(value) => crate::contents::decode(path, value).map(Some),
            Err(ForgeError::NotFound { .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn file_put(&self, branch: &str, path: &str, bytes: &[u8], message: &str) -> Result<FileUrl> {
        let rest = crate::contents::request_path(branch, path, enc)?;
        // The file's blob SHA when it exists: Gitea updates with PUT and it.
        let existing = match self.get::<Value>(&rest) {
            Ok(value) => value.get("sha").and_then(Value::as_str).map(str::to_string),
            Err(ForgeError::NotFound { .. }) => None,
            Err(e) => return Err(e),
        };
        let file = rest.split('?').next().unwrap_or(&rest).to_string();
        let mut body = json!({
            "content": base64::engine::general_purpose::STANDARD.encode(bytes),
            "message": message,
            "branch": branch,
        });
        let method = match existing {
            Some(sha) => {
                body["sha"] = json!(sha);
                Method::Put
            }
            None => Method::Post,
        };
        let written: RawFileWritten = self.http.send_json(method, &self.path(&file), &body)?;
        Ok(FileUrl {
            url: self.raw_link(branch, path),
            commit: written.commit.sha,
        })
    }

    /// `POST /contents/{path}`, which Gitea answers 422 when the file
    /// exists: never a PUT, so a file another writer created a moment ago
    /// is never replaced.
    fn file_create(
        &self,
        branch: &str,
        path: &str,
        bytes: &[u8],
        message: &str,
    ) -> Result<Option<FileUrl>> {
        let rest = crate::contents::request_path(branch, path, enc)?;
        let file = rest.split('?').next().unwrap_or(&rest).to_string();
        let body = json!({
            "content": base64::engine::general_purpose::STANDARD.encode(bytes),
            "message": message,
            "branch": branch,
        });
        match self
            .http
            .send_json::<RawFileWritten>(Method::Post, &self.path(&file), &body)
        {
            Ok(written) => Ok(Some(FileUrl {
                url: self.raw_link(branch, path),
                commit: written.commit.sha,
            })),
            Err(ForgeError::Rejected { status: 422, .. }) if self.get::<Value>(&rest).is_ok() => {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }

    /// `GET /raw/{path}?ref={branch}`: the bytes as they are.
    fn file_bytes(&self, branch: &str, path: &str) -> Result<Option<Vec<u8>>> {
        let rest = crate::contents::request_path(branch, path, enc)?;
        let raw = rest.replacen("/contents/", "/raw/", 1);
        let request = self
            .http
            .request(Method::Get, &self.path(&raw))
            .idempotent();
        match self.http.send(request) {
            Ok(response) => Ok(Some(response.body)),
            Err(ForgeError::NotFound { .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn compare(&self, base: &str, head: &str) -> Result<Compare> {
        let raw: RawCompare =
            self.get(&format!("/compare/{}...{}", enc_rev(base), enc_rev(head)))?;
        let files: BTreeSet<String> = raw
            .commits
            .iter()
            .flat_map(|c| c.files.iter().flatten())
            .map(|f| f.filename.clone())
            .collect();
        // The file list comes from the commits Gitea listed: when it listed
        // fewer than it counts, or a commit came without its files, the
        // list may be short (callers then hold the sync).
        let truncated = (raw.commits.len() as u64) < raw.total_commits
            || raw.commits.iter().any(|c| c.files.is_none());
        Ok(Compare {
            ahead_by: raw.total_commits,
            files: files.into_iter().collect(),
            truncated,
        })
    }

    /// Gitea has no endpoint that merges one branch into another, so this
    /// opens (or reuses) a sync PR from `head` into `base` and merges it
    /// with `expected_head` as its head commit: Gitea refuses the merge if
    /// `head` moved since. A sync PR that can't merge stays open, so the
    /// conflict is visible on the forge, and the next call reuses it.
    fn branch_merge(
        &self,
        base: &str,
        head: &str,
        expected_head: &str,
        message: &str,
    ) -> Result<BranchMerge> {
        // The head first, as on every backend: a moved head merges
        // nothing, even when what it was is already merged.
        let actual = self
            .branch_get(head)?
            .ok_or_else(|| ForgeError::not_found(format!("branch `{head}`")))?
            .sha;
        if actual != expected_head {
            return Err(ForgeError::HeadMoved {
                expected: expected_head.to_string(),
                actual,
            });
        }
        if self.compare(base, expected_head)?.ahead_by == 0 {
            return Ok(BranchMerge::UpToDate);
        }
        let query = PrQuery {
            head: Some(head.to_string()),
            base: Some(base.to_string()),
            open_only: true,
        };
        let existing = self.pr_list(&query)?.into_iter().next();
        let n = match existing {
            Some(pr) => pr.number,
            None => {
                let title = message.lines().next().unwrap_or(message).to_string();
                let created = self.pr_create(&NewPr {
                    title,
                    body: message.to_string(),
                    head: head.to_string(),
                    base: base.to_string(),
                });
                match created {
                    Ok(pr) => pr.number,
                    // Another caller opened it meanwhile.
                    Err(e @ (ForgeError::Rejected { .. } | ForgeError::Conflict { .. })) => {
                        match self.pr_list(&query)?.into_iter().next() {
                            Some(pr) => pr.number,
                            None => return Err(e),
                        }
                    }
                    Err(e) => return Err(e),
                }
            }
        };
        let pr = self.pr_get(n)?;
        if pr.head_sha != expected_head {
            return Err(ForgeError::HeadMoved {
                expected: expected_head.to_string(),
                actual: pr.head_sha,
            });
        }
        if pr.mergeable == Some(false) {
            return Ok(BranchMerge::Conflict);
        }
        match self.merge(n, MergeMethod::Merge, expected_head) {
            Ok(merged) => Ok(BranchMerge::Merged {
                sha: merged.sha.unwrap_or_default(),
            }),
            Err(ForgeError::NotMergeable { .. }) => Ok(BranchMerge::Conflict),
            Err(e) => Err(e),
        }
    }

    fn repo_info(&self) -> Result<RepoInfo> {
        let raw: RawRepo = self.get("")?;
        let dependencies = match (raw.has_issues, raw.internal_tracker) {
            (Some(false), _) => Some(false),
            (_, Some(tracker)) => Some(tracker.enable_issue_dependencies),
            // An external tracker: Gitea's dependencies can't be used.
            (_, None) => Some(false),
        };
        Ok(RepoInfo {
            default_branch: raw.default_branch,
            issue_dependencies: dependencies,
        })
    }

    fn branch_get(&self, name: &str) -> Result<Option<BranchInfo>> {
        match self.get::<RawBranchInfo>(&format!("/branches/{}", enc(name))) {
            Ok(b) => Ok(Some(BranchInfo {
                name: b.name,
                sha: b.commit.id,
            })),
            Err(ForgeError::NotFound { .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn branch_create(&self, name: &str, start: &BranchStart) -> Result<BranchInfo> {
        let base = match start {
            BranchStart::From(base) => base,
            BranchStart::Orphan { .. } => {
                return Err(ForgeError::Unsupported {
                    what: "orphan branches: Gitea's API can't make a commit without a parent; \
                           push one with git"
                        .into(),
                });
            }
        };
        let created: RawBranchInfo = self.http.send_json(
            Method::Post,
            &self.path("/branches"),
            &json!({ "new_branch_name": name, "old_ref_name": base }),
        )?;
        Ok(BranchInfo {
            name: created.name,
            sha: created.commit.id,
        })
    }

    fn protection_support(&self) -> ProtectionSupport {
        ProtectionSupport {
            push_lists: true,
            merge_lists: true,
            approver_lists: true,
            last_push_approval: false,
            dismiss_stale: true,
            block_on_rejected: true,
            deletable_protected_branches: false,
        }
    }

    fn protection_get(&self, pattern: &str) -> Result<Option<BranchProtection>> {
        match self.get::<RawProtection>(&format!("/branch_protections/{}", enc(pattern))) {
            Ok(raw) => Ok(Some(raw.into_protection(pattern))),
            Err(ForgeError::NotFound { .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn protection_overlaps(&self, pattern: &str) -> Result<Vec<String>> {
        #[derive(Deserialize)]
        struct Named {
            rule_name: String,
        }
        let all: Vec<Named> = self.get_all("/branch_protections")?;
        Ok(all
            .into_iter()
            .map(|r| r.rule_name)
            .filter(|other| devlore_core::protect::gitea_rules_overlap(pattern, other))
            .collect())
    }

    fn protection_apply(&self, rules: &[BranchProtection]) -> Result<()> {
        for rule in rules {
            // Never let devlore's rule and another one fight over a branch:
            // Gitea applies only one of them.
            let others = self.protection_overlaps(&rule.pattern)?;
            if !others.is_empty() {
                return Err(ForgeError::Conflict {
                    message: format!(
                        "protection rule(s) {} also match `{}`, and Gitea applies one rule per \
                         branch",
                        others.join(", "),
                        rule.pattern
                    ),
                });
            }
            let mut body = protection_body(rule);
            let path = format!("/branch_protections/{}", enc(&rule.pattern));
            match self.get::<Value>(&path) {
                Ok(_) => self.send_body(Method::Patch, &path, &body)?,
                Err(ForgeError::NotFound { .. }) => {
                    body["rule_name"] = json!(rule.pattern);
                    match self.send_body(Method::Post, "/branch_protections", &body) {
                        Ok(()) => {}
                        // Created by a run that was interrupted after the
                        // POST: set it as asked.
                        Err(ForgeError::Rejected { .. }) | Err(ForgeError::Server { .. })
                            if self.get::<Value>(&path).is_ok() =>
                        {
                            body.as_object_mut().map(|o| o.remove("rule_name"));
                            self.send_body(Method::Patch, &path, &body)?;
                        }
                        Err(e) => return Err(e),
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn labels(&self) -> Result<Vec<LabelSpec>> {
        Ok(self
            .repo_labels()?
            .into_iter()
            .map(|l| LabelSpec::new(l.name, &l.color, l.description.unwrap_or_default()))
            .collect())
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

/// A Gitea team in a whitelist, kept as `team:<name>` among the logins.
const TEAM: &str = "team:";

/// A Gitea whitelist (users and teams) as an [`Allow`] list.
fn allow_list(users: &[String], teams: &[String]) -> BTreeSet<String> {
    users
        .iter()
        .map(|u| u.to_lowercase())
        .chain(teams.iter().map(|t| format!("{TEAM}{t}")))
        .collect()
}

/// An [`Allow`] list back as Gitea's users and teams.
fn split_list(set: &BTreeSet<String>) -> (Vec<String>, Vec<String>) {
    let (teams, users): (Vec<&String>, Vec<&String>) =
        set.iter().partition(|s| s.starts_with(TEAM));
    (
        users.into_iter().cloned().collect(),
        teams
            .into_iter()
            .map(|t| t.trim_start_matches(TEAM).to_string())
            .collect(),
    )
}

/// The protection fields devlore writes (PATCH leaves the rest alone).
fn protection_body(rule: &BranchProtection) -> Value {
    let mut body = json!({
        "required_approvals": rule.required_approvals,
        "dismiss_stale_approvals": rule.dismiss_stale_approvals,
        "block_on_rejected_reviews": rule.block_on_rejected_reviews,
        "block_on_codeowner_reviews": rule.require_code_owner_review,
        "enable_force_push": rule.allow_force_push,
    });
    match &rule.push {
        Allow::Anyone => {
            body["enable_push"] = json!(true);
            body["enable_push_whitelist"] = json!(false);
        }
        Allow::Only(set) if set.is_empty() => {
            body["enable_push"] = json!(false);
            body["enable_push_whitelist"] = json!(false);
        }
        Allow::Only(set) => {
            let (users, teams) = split_list(set);
            body["enable_push"] = json!(true);
            body["enable_push_whitelist"] = json!(true);
            body["push_whitelist_usernames"] = json!(users);
            body["push_whitelist_teams"] = json!(teams);
        }
    }
    match &rule.merge {
        Allow::Anyone => body["enable_merge_whitelist"] = json!(false),
        Allow::Only(set) => {
            let (users, teams) = split_list(set);
            body["enable_merge_whitelist"] = json!(true);
            body["merge_whitelist_usernames"] = json!(users);
            body["merge_whitelist_teams"] = json!(teams);
        }
    }
    match &rule.approvers {
        Allow::Anyone => body["enable_approvals_whitelist"] = json!(false),
        Allow::Only(set) => {
            let (users, teams) = split_list(set);
            body["enable_approvals_whitelist"] = json!(true);
            body["approvals_whitelist_username"] = json!(users);
            body["approvals_whitelist_teams"] = json!(teams);
        }
    }
    let (users, teams) = split_list(&rule.bypass);
    body["enable_bypass_allowlist"] = json!(!rule.bypass.is_empty());
    body["bypass_allowlist_usernames"] = json!(users);
    body["bypass_allowlist_teams"] = json!(teams);
    body
}

// Gitea's JSON, as much of it as devlore reads.

#[derive(Debug, Deserialize)]
struct RawTracker {
    #[serde(default)]
    enable_issue_dependencies: bool,
}

#[derive(Debug, Deserialize)]
struct RawRepo {
    default_branch: String,
    #[serde(default)]
    has_issues: Option<bool>,
    #[serde(default)]
    internal_tracker: Option<RawTracker>,
}

#[derive(Debug, Deserialize)]
struct RawCommitId {
    id: String,
}

#[derive(Debug, Deserialize)]
struct RawBranchInfo {
    name: String,
    commit: RawCommitId,
}

#[derive(Debug, Deserialize)]
struct RawCommitSha {
    sha: String,
}

#[derive(Debug, Deserialize)]
struct RawFileWritten {
    commit: RawCommitSha,
}

/// A list that may be `null`.
fn list<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<Vec<String>, D::Error> {
    Ok(Option::<Vec<String>>::deserialize(d)?.unwrap_or_default())
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
struct RawProtection {
    enable_push: bool,
    enable_push_whitelist: bool,
    #[serde(deserialize_with = "list")]
    push_whitelist_usernames: Vec<String>,
    #[serde(deserialize_with = "list")]
    push_whitelist_teams: Vec<String>,
    enable_force_push: bool,
    enable_merge_whitelist: bool,
    #[serde(deserialize_with = "list")]
    merge_whitelist_usernames: Vec<String>,
    #[serde(deserialize_with = "list")]
    merge_whitelist_teams: Vec<String>,
    required_approvals: u32,
    enable_approvals_whitelist: bool,
    #[serde(deserialize_with = "list")]
    approvals_whitelist_username: Vec<String>,
    #[serde(deserialize_with = "list")]
    approvals_whitelist_teams: Vec<String>,
    dismiss_stale_approvals: bool,
    block_on_rejected_reviews: bool,
    block_on_codeowner_reviews: bool,
    enable_bypass_allowlist: bool,
    #[serde(deserialize_with = "list")]
    bypass_allowlist_usernames: Vec<String>,
    #[serde(deserialize_with = "list")]
    bypass_allowlist_teams: Vec<String>,
}

impl RawProtection {
    fn into_protection(self, pattern: &str) -> BranchProtection {
        let push = if !self.enable_push {
            Allow::no_one()
        } else if self.enable_push_whitelist {
            Allow::Only(allow_list(
                &self.push_whitelist_usernames,
                &self.push_whitelist_teams,
            ))
        } else {
            Allow::Anyone
        };
        let only = |on: bool, users: &[String], teams: &[String]| {
            if on {
                Allow::Only(allow_list(users, teams))
            } else {
                Allow::Anyone
            }
        };
        BranchProtection {
            pattern: pattern.to_string(),
            push,
            merge: only(
                self.enable_merge_whitelist,
                &self.merge_whitelist_usernames,
                &self.merge_whitelist_teams,
            ),
            required_approvals: self.required_approvals,
            approvers: only(
                self.enable_approvals_whitelist,
                &self.approvals_whitelist_username,
                &self.approvals_whitelist_teams,
            ),
            dismiss_stale_approvals: self.dismiss_stale_approvals,
            block_on_rejected_reviews: self.block_on_rejected_reviews,
            require_last_push_approval: false,
            require_code_owner_review: self.block_on_codeowner_reviews,
            allow_force_push: self.enable_force_push,
            allow_deletion: false,
            bypass: if self.enable_bypass_allowlist {
                allow_list(
                    &self.bypass_allowlist_usernames,
                    &self.bypass_allowlist_teams,
                )
            } else {
                BTreeSet::new()
            },
            // A Gitea rule is named after its pattern.
            covers_pattern: true,
        }
    }
}

/// A string that may be `null` or missing: both read as empty.
fn nullable<'de, D: Deserializer<'de>>(d: D) -> std::result::Result<String, D::Error> {
    Ok(Option::<String>::deserialize(d)?.unwrap_or_default())
}

#[derive(Debug, Clone, Deserialize)]
struct RawUser {
    login: String,
}

#[derive(Debug, Deserialize)]
struct RawPermission {
    permission: String,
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
struct RawChangedFile {
    filename: String,
}

#[derive(Debug, Deserialize)]
struct RawCompareCommit {
    #[serde(default)]
    files: Option<Vec<RawChangedFile>>,
}

#[derive(Debug, Deserialize)]
struct RawCompare {
    total_commits: u64,
    #[serde(default)]
    commits: Vec<RawCompareCommit>,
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
    /// The repository the branch is in: a fork's, for a PR from a fork.
    #[serde(default)]
    repo: Option<RawFullName>,
}

#[derive(Debug, Deserialize)]
struct RawFullName {
    #[serde(default)]
    id: Option<u64>,
    #[serde(default, deserialize_with = "nullable")]
    full_name: String,
}

/// Whether a PR's head is in the repository its base is in: by id, else
/// by full name, both from the same response (so a renamed or moved
/// repository still matches itself). A missing head repository (a deleted
/// fork) never does.
fn same_repo(head: Option<&RawFullName>, base: Option<&RawFullName>) -> bool {
    match (head, base) {
        (Some(h), Some(b)) => match (h.id, b.id) {
            (Some(h), Some(b)) => h == b,
            _ => !h.full_name.is_empty() && h.full_name.eq_ignore_ascii_case(&b.full_name),
        },
        _ => false,
    }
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
