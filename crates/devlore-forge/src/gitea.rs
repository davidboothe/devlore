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
//!   repo's labels.
//! - **Comments** are listed with `?limit=50`, following `Link` pages (Gitea
//!   28.4.0 returns an issue's comments in one page, but the client follows
//!   `rel="next"` if one comes). `comment_create` goes through
//!   [`create_once`], so a POST whose response is lost is not repeated.
//! - **Blockers** are Gitea's native issue dependencies:
//!   `POST`/`DELETE /issues/{n}/dependencies` with body
//!   `{owner, repo, index}` (the blocker's **number**). The repo must have
//!   "Enable issue dependencies" on. Gitea answers 500 to adding an existing
//!   edge or removing a missing one, so both read the current list first.
//! - **Children** have no native support: the parent's body holds a task
//!   list, one `- [ ] #13` line per child (forge.md). `add_child` appends a
//!   line when the child isn't listed; `children` reads every task-list
//!   entry `- [ ] #n` / `- [x] #n` in order.
//! - **Milestones** are named by id (`MilestoneRef::Number`) or title.
//! - **PRs**: `pr_get` polls briefly while Gitea hasn't settled `mergeable`
//!   yet. `merge` reads the head first and fails with `HeadMoved` before
//!   asking Gitea, and also passes `head_commit_id`, so a push between the
//!   two is caught by Gitea itself.
//! - **Reviews** keep their native state (`APPROVED`, `REQUEST_CHANGES`,
//!   `COMMENT`); inline comments are placed with `new_position` (the line in
//!   the new file). Gitea has no API to reply to an inline comment, so
//!   `review_reply` posts a one-comment `COMMENT` review on the same file and
//!   line, which Gitea shows in the same conversation.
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
    /// it back with its comments. Idempotent by `event_id` like comments.
    fn post_review(&self, n: u64, body: &Value, event_id: Option<&str>) -> Result<Review> {
        create_once(
            self.http.policy(),
            event_id,
            || {
                let raw: RawReview = self.http.send_json(
                    Method::Post,
                    &self.path(&format!("/pulls/{n}/reviews")),
                    body,
                )?;
                self.review_with_comments(n, raw)?.ok_or_else(|| {
                    ForgeError::decode(format!("review on #{n} came back without a state"))
                })
            },
            |id| {
                Ok(self
                    .reviews(n)?
                    .into_iter()
                    .find(|r| crate::comment::event_id(&r.body).as_deref() == Some(id)))
            },
        )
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
            self.send_body(
                Method::Put,
                &format!("/issues/{n}/labels"),
                &json!({ "labels": label_ids }),
            )?;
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

    fn issue_labels(&self, n: u64, add: &[&str], remove: &[&str]) -> Result<()> {
        if add.is_empty() && remove.is_empty() {
            return Ok(());
        }
        let issue = self.raw_issue(n)?;
        let add_ids = if add.is_empty() {
            Vec::new()
        } else {
            self.label_ids(&self.repo_labels()?, add)?
        };
        let mut ids: Vec<u64> = issue
            .labels
            .iter()
            .flatten()
            .filter(|l| !remove.contains(&l.name.as_str()) || add.contains(&l.name.as_str()))
            .map(|l| l.id)
            .collect();
        for id in add_ids {
            if !ids.contains(&id) {
                ids.push(id);
            }
        }
        let mut current: Vec<u64> = issue.labels.iter().flatten().map(|l| l.id).collect();
        current.sort_unstable();
        let mut target = ids.clone();
        target.sort_unstable();
        if current == target {
            return Ok(());
        }
        self.send_body(
            Method::Put,
            &format!("/issues/{n}/labels"),
            &json!({ "labels": ids }),
        )
    }

    fn issue_list(&self, q: &IssueQuery) -> Result<Vec<Issue>> {
        let state = q.state.map_or("all", IssueState::as_str);
        let mut rest = format!("/issues?type=issues&state={state}");
        if !q.labels.is_empty() {
            let names: Vec<String> = q.labels.iter().map(|l| enc(l)).collect();
            rest.push_str(&format!("&labels={}", names.join(",")));
        }
        if let Some(m) = q.milestone {
            rest.push_str(&format!("&milestones={m}"));
        }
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

    fn add_child(&self, parent: u64, child: u64) -> Result<()> {
        if parent == child {
            return Err(ForgeError::invalid(format!(
                "issue #{parent} can't be its own child"
            )));
        }
        let issue = self.raw_issue(parent)?;
        let body = issue.body.unwrap_or_default();
        if task_list_children(&body).contains(&child) {
            return Ok(());
        }
        self.issue_edit_body(parent, &append_task_list_child(&body, child))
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
        let raw: Vec<RawReview> = self.get_all(&format!("/pulls/{n}/reviews"))?;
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
        let original = self
            .reviews(n)?
            .into_iter()
            .flat_map(|r| r.comments)
            .find(|c| c.id == comment_id)
            .ok_or_else(|| ForgeError::not_found(format!("review comment {comment_id} on #{n}")))?;
        let head = self.raw_pr(n)?.head.sha;
        let text = reply.render();
        let body = json!({
            "body": "",
            "event": "COMMENT",
            "commit_id": head,
            "comments": [{ "path": original.path, "body": text, "new_position": original.line }],
        });
        // Gitea has no reply endpoint: the reply is a one-comment review.
        // Idempotent by the reply's event id, found as the inline comment
        // carrying it (the wrapping review's body is empty).
        create_once(
            self.http.policy(),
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
            |id| {
                Ok(self
                    .reviews(n)?
                    .into_iter()
                    .flat_map(|r| r.comments)
                    .find(|c| crate::comment::event_id(&c.body).as_deref() == Some(id)))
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
                Err(e) if e.is_ambiguous() && self.raw_pr(n)?.merged => break,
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

#[derive(Debug, Deserialize)]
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

#[derive(Debug, Deserialize)]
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
