//! The GitHub backend: REST at `https://api.github.com`, versioned with
//! `X-GitHub-Api-Version`, on [`HttpClient`] (issue #9; forge.md, "GitHub").
//!
//! - **Numbers in, global ids inside.** The dependency and sub-issue APIs
//!   take an issue's global `id`, not its number. [`GitHubForge`] looks the
//!   id up (`GET /issues/{n}`) and keeps it for the life of the handle; any
//!   issue it reads along the way fills the same cache.
//! - **ETags.** Every GET goes through an ETag cache (the `etag` module): with a
//!   cached ETag the request carries `If-None-Match`, and a `304` (free
//!   against the rate limit) is answered with the cached body. The cache is
//!   in memory, and on disk when [`GitHubForge::with_etag_cache_dir`] is
//!   set, keyed by the token's SHA-256 and the URL. A 304 is per URL and per
//!   token, and GitHub changes the ETag whenever the resource changes, so a
//!   read after a write is never stale.
//! - **Rate limits.** [`HttpClient`] retries 429s and 403s with
//!   `Retry-After` or `x-ratelimit-remaining: 0`. GitHub can also answer a
//!   secondary limit with a bare 403 or 429 ("You have exceeded a secondary
//!   rate limit"); this backend turns on
//!   [`HttpClient::with_secondary_rate_limit`], so the client waits a
//!   minute for those, as GitHub's docs ask, in its one retry loop.
//! - **Reviews** by the machine account are always `COMMENT` reviews:
//!   GitHub doesn't let a PR's author approve or request changes, and the
//!   machine account authors both ([`Capabilities::native_review_state`] is
//!   false). Inline comments go on the new side (`side: RIGHT`).
//!   `review_submit` reads the inline comments back only when it sent some;
//!   if that read fails after the POST succeeded, it still returns the
//!   review, with the comments it sent and id 0 (unknown until `reviews`).
//! - **Parent/child** is native sub-issues ([`Capabilities::native_sub_issues`]).
//! - **Merges** check the head first and pass it as `sha`, so a push in
//!   between fails with [`ForgeError::HeadMoved`] instead of merging.
//! - **Permissions** are `GET /collaborators/{username}/permission`'s
//!   legacy `permission` field (`maintain` reads as write, `triage` as
//!   read). A 404 (no such account, or not a collaborator) is `None`.
//! - **CI** is the combined commit status plus check runs (GitHub Actions
//!   reports through check runs). A fine-grained token needs read access to
//!   commit statuses and checks.
//! - **Files** are `GET /contents/{path}?ref={branch}` (base64), through the
//!   ETag cache; a 404 is `None`.
//!
//! The live contract suite is `tests/contract_github.rs`.

mod etag;
mod protect;
mod wire;

#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Mutex;
use std::time::Duration;

use base64::Engine;
use serde::de::DeserializeOwned;
use serde_json::json;

use crate::comment::NewComment;
use crate::error::{ForgeError, Result};
use crate::forge::Forge;
use crate::http::{HttpClient, Method, Request, Response};
use crate::idempotent;
use crate::types::{
    BranchInfo, BranchMerge, BranchProtection, BranchStart, Compare, FileUrl, PrQuery,
    ProtectionSupport, RepoInfo,
};
use crate::types::{
    Capabilities, CheckState, CheckStatus, Comment, Issue, IssueQuery, IssueState, LabelSpec,
    LabelsEnsured, MergeMethod, MergeResult, Milestone, MilestoneRef, NewIssue, NewPr, NewReview,
    Permission, Pr, PrState, Review, ReviewComment, User, normalize_color,
};
use etag::{Cached, EtagCache};
use wire::{
    GhCheckRuns, GhCombinedStatus, GhComment, GhIssue, GhLabel, GhMerged, GhMilestone,
    GhPermission, GhPull, GhReview, GhReviewComment, GhStatus, GhUser,
};

/// The most files GitHub's compare lists.
const COMPARE_FILES_CAP: usize = 300;

/// GitHub's REST API base URL.
pub const API_URL: &str = "https://api.github.com";

/// The `Accept` header GitHub recommends.
pub const ACCEPT: &str = "application/vnd.github+json";

/// The REST API version this backend is written against.
pub const API_VERSION: &str = "2022-11-28";

/// Page size for every list (GitHub's maximum).
const PER_PAGE: u32 = 100;

/// The most pages a list follows: a guard against a `Link` loop.
const MAX_PAGES: usize = 1000;

/// How many times [`Forge::pr_get`] re-reads a PR whose `mergeable` GitHub
/// is still computing (waits of 1s, then 2s each: about 9s in all).
const MERGEABLE_POLLS: u32 = 5;

/// How long to wait after a secondary rate limit that names no
/// `Retry-After` ("wait at least one minute", GitHub's docs).
const SECONDARY_LIMIT_WAIT: Duration = Duration::from_secs(60);

/// A [`Forge`] on one GitHub repository, acting as the token's account.
///
/// ```no_run
/// use std::sync::Arc;
/// use devlore_forge::Forge;
/// use devlore_forge::github::{API_URL, GitHubForge};
/// use devlore_forge::http::{HttpClient, ReqwestTransport, Token};
///
/// let http = HttpClient::new(Arc::new(ReqwestTransport::new().unwrap()), API_URL)
///     .with_token("Bearer", Token::new("ghp_…"));
/// let forge = GitHubForge::new(http, "octo", "repo");
/// println!("{}", forge.whoami().unwrap().login);
/// ```
#[derive(Debug)]
pub struct GitHubForge {
    http: HttpClient,
    owner: String,
    repo: String,
    etags: EtagCache,
    /// Issue number → global id.
    ids: Mutex<HashMap<u64, u64>>,
}

impl GitHubForge {
    /// A handle on `owner/repo` over `http`: a client for [`API_URL`] with
    /// the token set as `Bearer`. Adds the `Accept` and
    /// `X-GitHub-Api-Version` headers. The ETag cache is in memory only
    /// until [`GitHubForge::with_etag_cache_dir`].
    pub fn new(http: HttpClient, owner: &str, repo: &str) -> Self {
        let token_hash = http
            .token()
            .filter(|t| !t.is_empty())
            .map_or_else(|| "anonymous".to_string(), |t| t.sha256_hex());
        GitHubForge {
            http: http
                .with_header("Accept", ACCEPT)
                .with_header("X-GitHub-Api-Version", API_VERSION)
                .with_secondary_rate_limit(SECONDARY_LIMIT_WAIT),
            owner: owner.to_string(),
            repo: repo.to_string(),
            etags: EtagCache::new(token_hash),
            ids: Mutex::new(HashMap::new()),
        }
    }

    /// Also keeps the ETag cache on disk in `dir` (created on first write;
    /// pass a directory of its own under `paths.cache`), so later processes
    /// start warm. Files are named by a hash and never hold the token.
    pub fn with_etag_cache_dir(mut self, dir: PathBuf) -> Self {
        self.etags.set_dir(dir);
        self
    }

    /// The `owner/repo` this handle acts on.
    pub fn repo_slug(&self) -> String {
        format!("{}/{}", self.owner, self.repo)
    }

    /// The HTTP client, headers set: for fixtures that need calls the
    /// trait doesn't make.
    pub fn http(&self) -> &HttpClient {
        &self.http
    }

    /// A file's `?raw=true` link (forge.md, "Assets"), every segment
    /// encoded.
    fn blob_link(&self, branch: &str, path: &str) -> String {
        let segs = |p: &str| p.split('/').map(segment).collect::<Vec<_>>().join("/");
        format!(
            "https://github.com/{}/{}/blob/{}/{}?raw=true",
            segment(&self.owner),
            segment(&self.repo),
            segs(branch),
            segs(path)
        )
    }

    /// `/repos/{owner}/{repo}{rest}`.
    fn repo_path(&self, rest: &str) -> String {
        format!(
            "/repos/{}/{}{rest}",
            segment(&self.owner),
            segment(&self.repo)
        )
    }

    // HTTP

    /// Sends `request` through the client, which retries rate limits
    /// (secondary ones included) and ambiguous failures on one budget.
    fn send(&self, request: Request) -> Result<Response> {
        self.http.send(request)
    }

    /// GETs `path` (or an absolute URL) through the ETag cache: sends
    /// `If-None-Match` when an ETag is cached for the URL, answers a 304
    /// from the cache, and caches a 200 that carries an ETag.
    fn get(&self, path: &str) -> Result<Response> {
        let url = self.http.url(path);
        let cached = self.etags.get(&url);
        let mut request = Request::new(Method::Get, url.clone());
        if let Some(entry) = &cached {
            request = request.header("If-None-Match", entry.etag.clone());
        }
        let response = self.send(request)?;
        if response.status == 304 {
            return cached.map(|c| c.to_response()).ok_or_else(|| {
                ForgeError::decode(format!("304 Not Modified for {url} with nothing cached"))
            });
        }
        if let Some(entry) = Cached::from_response(&url, &response) {
            self.etags.put(&url, entry);
        }
        Ok(response)
    }

    fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.http.json(&self.get(path)?)
    }

    /// Every page of a list: `path` gets `per_page=100`, then each
    /// `Link: rel="next"` is followed, unless it leads off the API's origin
    /// ([`HttpClient::next_page_url`]).
    fn get_pages(&self, path: &str) -> Result<Vec<Response>> {
        let sep = if path.contains('?') { '&' } else { '?' };
        let mut url = format!("{path}{sep}per_page={PER_PAGE}");
        let mut pages = Vec::new();
        for _ in 0..MAX_PAGES {
            let response = self.get(&url)?;
            let next = response.next_link();
            pages.push(response);
            match next {
                Some(next) => url = self.http.next_page_url(&next)?,
                None => return Ok(pages),
            }
        }
        Err(ForgeError::decode(format!(
            "more than {MAX_PAGES} pages at {path}"
        )))
    }

    /// Every item of a JSON-array list, across pages.
    fn get_all<T: DeserializeOwned>(&self, path: &str) -> Result<Vec<T>> {
        let mut items = Vec::new();
        for page in self.get_pages(path)? {
            let mut list: Vec<T> = self.http.json(&page)?;
            items.append(&mut list);
        }
        Ok(items)
    }

    /// Sends `body` as JSON with `method` and parses the response.
    fn write_json<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: &serde_json::Value,
    ) -> Result<T> {
        self.http
            .json(&self.send(self.http.request(method, path).json(body)?)?)
    }

    /// Sends `body` as JSON with `method`, ignoring the response body.
    fn write(&self, request: Request, body: &serde_json::Value) -> Result<()> {
        self.send(request.json(body)?).map(|_| ())
    }

    // Issues and global ids

    /// Records an issue's global id.
    fn remember_id(&self, issue: &GhIssue) {
        self.lock_ids().insert(issue.number, issue.id);
    }

    fn lock_ids(&self) -> std::sync::MutexGuard<'_, HashMap<u64, u64>> {
        self.ids.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Issue `n` as the issues API returns it (PRs included).
    fn raw_issue(&self, n: u64) -> Result<GhIssue> {
        let issue: GhIssue = self.get_json(&self.repo_path(&format!("/issues/{n}")))?;
        self.remember_id(&issue);
        Ok(issue)
    }

    /// Issue `n`'s global id, looked up once per handle.
    pub(crate) fn global_id(&self, n: u64) -> Result<u64> {
        if let Some(id) = self.lock_ids().get(&n) {
            return Ok(*id);
        }
        Ok(self.raw_issue(n)?.id)
    }

    /// Issues in a list response, ids remembered.
    fn issues_in(&self, list: Vec<GhIssue>) -> Vec<GhIssue> {
        for issue in &list {
            self.remember_id(issue);
        }
        list
    }

    /// Whether an issue from a relationship list is in this repository.
    fn in_this_repo(&self, issue: &GhIssue) -> bool {
        issue.repository_url.as_deref().is_none_or(|url| {
            url.to_ascii_lowercase()
                .ends_with(&format!("/repos/{}/{}", self.owner, self.repo).to_ascii_lowercase())
        })
    }

    /// The issues of a relationship list that are in this repository.
    /// Filter before [`GitHubForge::issues_in`]: an issue in another repo
    /// with the same number must not land in the number → id cache.
    fn only_this_repo(&self, list: Vec<GhIssue>) -> Vec<GhIssue> {
        list.into_iter().filter(|i| self.in_this_repo(i)).collect()
    }

    fn label_exists(&self, name: &str) -> Result<()> {
        match self.get(&self.repo_path(&format!("/labels/{}", segment(name)))) {
            Ok(_) => Ok(()),
            Err(ForgeError::NotFound { .. }) => {
                Err(ForgeError::not_found(format!("label `{name}`")))
            }
            Err(e) => Err(e),
        }
    }

    // Pull requests

    fn raw_pull(&self, n: u64) -> Result<GhPull> {
        self.get_json(&self.repo_path(&format!("/pulls/{n}")))
    }

    /// The inline comments of review `review_id` on PR `n`.
    fn review_comments(&self, n: u64, review_id: u64) -> Result<Vec<ReviewComment>> {
        let list: Vec<GhReviewComment> =
            self.get_all(&self.repo_path(&format!("/pulls/{n}/reviews/{review_id}/comments")))?;
        Ok(list
            .into_iter()
            .map(GhReviewComment::into_comment)
            .collect())
    }

    /// The full ruleset devlore manages for `pattern`
    /// ([`protect::ruleset_name`]), if there is one.
    fn ruleset(&self, pattern: &str) -> Result<Option<serde_json::Value>> {
        let name = protect::ruleset_name(pattern);
        let list: Vec<serde_json::Value> =
            self.get_all(&self.repo_path("/rulesets?includes_parents=false"))?;
        let Some(id) = list
            .iter()
            .find(|r| r["name"].as_str() == Some(name.as_str()))
            .and_then(|r| r["id"].as_u64())
        else {
            return Ok(None);
        };
        let full = self.send(
            self.http
                .request(Method::Get, &self.repo_path(&format!("/rulesets/{id}"))),
        )?;
        Ok(Some(self.http.json(&full)?))
    }

    /// The submitted review on `n` whose body carries `event_id`.
    fn find_review(&self, n: u64, event_id: &str) -> Result<Option<Review>> {
        Ok(self
            .reviews(n)?
            .into_iter()
            .find(|r| crate::comment::event_id(&r.body).as_deref() == Some(event_id)))
    }

    /// The inline review comment on `n` whose body carries `event_id`.
    fn find_review_comment(&self, n: u64, event_id: &str) -> Result<Option<ReviewComment>> {
        let list: Vec<GhReviewComment> =
            self.get_all(&self.repo_path(&format!("/pulls/{n}/comments")))?;
        Ok(list
            .into_iter()
            .find(|c| crate::comment::event_id(&c.body).as_deref() == Some(event_id))
            .map(GhReviewComment::into_comment))
    }
}

/// How bad a CI state is, for merging two results under one name:
/// error and failure over pending over success.
fn severity(state: CheckState) -> u8 {
    match state {
        CheckState::Success => 0,
        CheckState::Pending => 1,
        CheckState::Failure => 2,
        CheckState::Error => 3,
    }
}

/// `text` percent-encoded for one URL path segment or query value: every
/// byte but `A-Z a-z 0-9 - . _ ~` becomes `%XX` (so a label named
/// `devlore/stage:review` stays one segment).
/// The commit SHA of a contents API write.
fn written_commit(written: &serde_json::Value) -> Result<String> {
    written["commit"]["sha"]
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| ForgeError::decode("file write without a commit sha"))
}

fn segment(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

impl Forge for GitHubForge {
    fn capabilities(&self) -> Capabilities {
        Capabilities {
            native_review_state: false,
            native_sub_issues: true,
        }
    }

    fn whoami(&self) -> Result<User> {
        let user: GhUser = self.get_json("/user")?;
        Ok(User { login: user.login })
    }

    fn permission(&self, login: &str) -> Result<Permission> {
        let path = self.repo_path(&format!("/collaborators/{}/permission", segment(login)));
        match self.get_json::<GhPermission>(&path) {
            Ok(raw) => raw.into_permission(),
            // No such account, or not a collaborator.
            Err(ForgeError::NotFound { .. }) => Ok(Permission::None),
            Err(e) => Err(e),
        }
    }

    // Issues

    fn issue_get(&self, n: u64) -> Result<Issue> {
        let issue = self.raw_issue(n)?;
        if issue.is_pr() {
            return Err(ForgeError::not_found(format!(
                "issue #{n} (it is a pull request)"
            )));
        }
        Ok(issue.into_issue())
    }

    fn issue_create(&self, new: &NewIssue) -> Result<Issue> {
        let mut body = json!({
            "title": new.title,
            "body": new.body,
            "labels": new.labels,
        });
        if let Some(m) = new.milestone {
            body["milestone"] = json!(m);
        }
        let issue: GhIssue = self.write_json(Method::Post, &self.repo_path("/issues"), &body)?;
        self.remember_id(&issue);
        Ok(issue.into_issue())
    }

    fn issue_edit_body(&self, n: u64, body: &str) -> Result<()> {
        self.write(
            self.http
                .request(Method::Patch, &self.repo_path(&format!("/issues/{n}"))),
            &json!({ "body": body }),
        )
    }

    fn issue_set_state(&self, n: u64, state: IssueState) -> Result<()> {
        self.write(
            self.http
                .request(Method::Patch, &self.repo_path(&format!("/issues/{n}"))),
            &json!({ "state": state.as_str() }),
        )
    }

    fn issue_labels(&self, n: u64, add: &[&str], remove: &[&str]) -> Result<()> {
        // GitHub creates a missing label on add; the trait says it must
        // exist, so check first (a 304 costs no rate limit).
        for name in add {
            self.label_exists(name)?;
        }
        if !add.is_empty() {
            self.write(
                self.http
                    .request(
                        Method::Post,
                        &self.repo_path(&format!("/issues/{n}/labels")),
                    )
                    .idempotent(),
                &json!({ "labels": add }),
            )?;
        }
        for name in remove {
            let path = self.repo_path(&format!("/issues/{n}/labels/{}", segment(name)));
            match self.send(self.http.request(Method::Delete, &path)) {
                Ok(_) => {}
                // The issue doesn't have it: not an error.
                Err(ForgeError::NotFound { what }) if what.contains("Label does not exist") => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }

    fn issue_list(&self, q: &IssueQuery) -> Result<Vec<Issue>> {
        let state = q.state.map_or("all", IssueState::as_str);
        let mut path = self.repo_path(&format!("/issues?state={state}&sort=created&direction=asc"));
        if !q.labels.is_empty() {
            path.push_str(&format!("&labels={}", segment(&q.labels.join(","))));
        }
        if let Some(m) = q.milestone {
            path.push_str(&format!("&milestone={m}"));
        }
        let list: Vec<GhIssue> = self.get_all(&path)?;
        Ok(self
            .issues_in(list)
            .into_iter()
            .filter(|i| !i.is_pr())
            .map(GhIssue::into_issue)
            .collect())
    }

    fn comments(&self, n: u64) -> Result<Vec<Comment>> {
        let list: Vec<GhComment> =
            self.get_all(&self.repo_path(&format!("/issues/{n}/comments")))?;
        list.into_iter().map(GhComment::into_comment).collect()
    }

    fn comment_create(&self, n: u64, comment: &NewComment) -> Result<Comment> {
        let body = json!({ "body": comment.render() });
        let path = self.repo_path(&format!("/issues/{n}/comments"));
        idempotent::create_once(
            self.http.policy(),
            comment.event_id(),
            || {
                // A plain POST: never auto-retried by the client.
                let created: GhComment = self.write_json(Method::Post, &path, &body)?;
                created.into_comment()
            },
            |id| Ok(idempotent::find_by_event_id(self.comments(n)?, id)),
        )
    }

    // Relationships

    fn blockers(&self, n: u64) -> Result<Vec<u64>> {
        let list: Vec<GhIssue> =
            self.get_all(&self.repo_path(&format!("/issues/{n}/dependencies/blocked_by")))?;
        let mut numbers: Vec<u64> = self
            .issues_in(self.only_this_repo(list))
            .iter()
            .map(|i| i.number)
            .collect();
        numbers.sort_unstable();
        numbers.dedup();
        Ok(numbers)
    }

    fn add_blocker(&self, n: u64, blocker: u64) -> Result<()> {
        if n == blocker {
            return Err(ForgeError::invalid("an issue can't block itself"));
        }
        let issue_id = self.global_id(blocker)?;
        let request = self
            .http
            .request(
                Method::Post,
                &self.repo_path(&format!("/issues/{n}/dependencies/blocked_by")),
            )
            .idempotent();
        match self.write(request, &json!({ "issue_id": issue_id })) {
            Ok(()) => Ok(()),
            // Already blocked by it (or a retried POST that had landed).
            Err(e @ ForgeError::Rejected { .. }) => {
                if self.blockers(n)?.contains(&blocker) {
                    Ok(())
                } else {
                    Err(e)
                }
            }
            Err(e) => Err(e),
        }
    }

    fn remove_blocker(&self, n: u64, blocker: u64) -> Result<()> {
        let issue_id = self.global_id(blocker)?;
        let path = self.repo_path(&format!("/issues/{n}/dependencies/blocked_by/{issue_id}"));
        match self.send(self.http.request(Method::Delete, &path)) {
            Ok(_) => Ok(()),
            // No such edge: fine, as long as `n` itself exists.
            Err(ForgeError::NotFound { .. }) => self.global_id(n).map(|_| ()),
            Err(e) => Err(e),
        }
    }

    fn children(&self, parent: u64) -> Result<Vec<u64>> {
        let list: Vec<GhIssue> =
            self.get_all(&self.repo_path(&format!("/issues/{parent}/sub_issues")))?;
        Ok(self
            .issues_in(self.only_this_repo(list))
            .iter()
            .map(|i| i.number)
            .collect())
    }

    fn add_child(&self, parent: u64, child: u64) -> Result<()> {
        if parent == child {
            return Err(ForgeError::invalid("an issue can't be its own child"));
        }
        let sub_issue_id = self.global_id(child)?;
        let request = self
            .http
            .request(
                Method::Post,
                &self.repo_path(&format!("/issues/{parent}/sub_issues")),
            )
            .idempotent();
        match self.write(request, &json!({ "sub_issue_id": sub_issue_id })) {
            Ok(()) => Ok(()),
            // Already a child (or a retried POST that had landed).
            Err(e @ ForgeError::Rejected { .. }) => {
                if self.children(parent)?.contains(&child) {
                    Ok(())
                } else {
                    Err(e)
                }
            }
            Err(e) => Err(e),
        }
    }

    // Milestones

    fn milestone_get(&self, m: &MilestoneRef) -> Result<Milestone> {
        match m {
            MilestoneRef::Number(n) => {
                let ms: GhMilestone =
                    self.get_json(&self.repo_path(&format!("/milestones/{n}")))?;
                Ok(ms.into_milestone())
            }
            MilestoneRef::Title(title) => {
                let list: Vec<GhMilestone> =
                    self.get_all(&self.repo_path("/milestones?state=all"))?;
                list.into_iter()
                    .find(|ms| ms.title == *title)
                    .map(GhMilestone::into_milestone)
                    .ok_or_else(|| ForgeError::not_found(format!("milestone `{title}`")))
            }
        }
    }

    fn milestone_list(&self) -> Result<Vec<Milestone>> {
        let mut list: Vec<GhMilestone> = self.get_all(&self.repo_path("/milestones?state=all"))?;
        list.sort_by_key(|m| m.number);
        Ok(list.into_iter().map(GhMilestone::into_milestone).collect())
    }

    fn milestone_edit(&self, m: &MilestoneRef, description: &str) -> Result<()> {
        let number = match m {
            MilestoneRef::Number(n) => *n,
            MilestoneRef::Title(_) => self.milestone_get(m)?.number,
        };
        self.write(
            self.http.request(
                Method::Patch,
                &self.repo_path(&format!("/milestones/{number}")),
            ),
            &json!({ "description": description }),
        )
    }

    // Pull requests

    fn pr_get(&self, n: u64) -> Result<Pr> {
        let mut pr = self.raw_pull(n)?.into_pr();
        // GitHub computes `mergeable` in the background after a push or a
        // base change; it reads `null` until then.
        let policy = self.http.policy();
        let mut attempt = 0;
        while pr.mergeable.is_none() && pr.state == PrState::Open && attempt < MERGEABLE_POLLS {
            policy.sleep(policy.backoff(attempt.min(1)));
            pr = self.raw_pull(n)?.into_pr();
            attempt += 1;
        }
        Ok(pr)
    }

    fn pr_create(&self, new: &NewPr) -> Result<Pr> {
        let pull: GhPull = self.write_json(
            Method::Post,
            &self.repo_path("/pulls"),
            &json!({
                "title": new.title,
                "body": new.body,
                "head": new.head,
                "base": new.base,
            }),
        )?;
        Ok(pull.into_pr())
    }

    fn pr_edit_body(&self, n: u64, body: &str) -> Result<()> {
        self.write(
            self.http
                .request(Method::Patch, &self.repo_path(&format!("/pulls/{n}"))),
            &json!({ "body": body }),
        )
    }

    fn pr_list(&self, q: &PrQuery) -> Result<Vec<Pr>> {
        let state = if q.open_only { "open" } else { "all" };
        let mut path = format!("/pulls?state={state}");
        if let Some(head) = &q.head {
            path.push_str(&format!(
                "&head={}",
                segment(&format!("{}:{head}", self.owner))
            ));
        }
        if let Some(base) = &q.base {
            path.push_str(&format!("&base={}", segment(base)));
        }
        let pulls: Vec<GhPull> = self.get_all(&self.repo_path(&path))?;
        // Only PRs whose head is in this repository: a fork's branch may
        // carry any name (`milestone/v1`, `main`).
        let mut out: Vec<Pr> = pulls
            .into_iter()
            .filter(|p| wire::GhRepoName::same(p.head.repo.as_ref(), p.base.repo.as_ref()))
            .map(GhPull::into_pr)
            .filter(|p| q.head.as_ref().is_none_or(|h| *h == p.head_ref))
            .filter(|p| q.base.as_ref().is_none_or(|b| *b == p.base))
            .filter(|p| !q.open_only || p.state == PrState::Open)
            .collect();
        out.sort_by_key(|p| p.number);
        Ok(out)
    }

    fn pr_files(&self, n: u64) -> Result<Vec<String>> {
        let files: Vec<serde_json::Value> =
            self.get_all(&self.repo_path(&format!("/pulls/{n}/files")))?;
        let mut names: Vec<String> = files
            .iter()
            .filter_map(|f| f["filename"].as_str().map(str::to_string))
            .collect();
        names.sort();
        names.dedup();
        Ok(names)
    }

    fn reviews(&self, n: u64) -> Result<Vec<Review>> {
        let reviews: Vec<GhReview> =
            self.get_all(&self.repo_path(&format!("/pulls/{n}/reviews")))?;
        let inline: Vec<GhReviewComment> =
            self.get_all(&self.repo_path(&format!("/pulls/{n}/comments")))?;
        let mut by_review: HashMap<u64, Vec<ReviewComment>> = HashMap::new();
        for c in inline {
            if let Some(review_id) = c.pull_request_review_id {
                by_review
                    .entry(review_id)
                    .or_default()
                    .push(c.into_comment());
            }
        }
        Ok(reviews
            .into_iter()
            .filter(GhReview::is_submitted)
            .map(|r| {
                let comments = by_review.remove(&r.id).unwrap_or_default();
                r.into_review(comments)
            })
            .collect())
    }

    fn review_submit(&self, n: u64, review: &NewReview) -> Result<Review> {
        // Always a COMMENT review: the machine account authors the PR, and
        // GitHub won't let an author approve or request changes. The
        // verdict lives in the event in the body.
        let comments: Vec<serde_json::Value> = review
            .comments
            .iter()
            .map(|c| {
                json!({
                    "path": c.path,
                    "line": c.line,
                    "side": "RIGHT",
                    "body": c.body,
                })
            })
            .collect();
        let body = json!({
            "body": review.body.render(),
            "event": "COMMENT",
            "comments": comments,
        });
        let path = self.repo_path(&format!("/pulls/{n}/reviews"));
        idempotent::create_once(
            self.http.policy(),
            review.body.event_id(),
            || {
                let created: GhReview = self.write_json(Method::Post, &path, &body)?;
                // The review is posted: from here on nothing may turn this
                // into a failure, or `create_once` would look for it and a
                // caller would report a review that exists as failed.
                if review.comments.is_empty() {
                    return Ok(created.into_review(Vec::new()));
                }
                let inline = match self.review_comments(n, created.id) {
                    Ok(inline) => inline,
                    // Reading the inline comments back failed: return the
                    // ones we sent, with id 0 (not known yet; `reviews`
                    // reads them with their ids).
                    Err(_) => {
                        let author = wire::login(&created.user);
                        review
                            .comments
                            .iter()
                            .map(|c| ReviewComment {
                                id: 0,
                                author: author.clone(),
                                path: c.path.clone(),
                                line: c.line,
                                body: c.body.clone(),
                            })
                            .collect()
                    }
                };
                Ok(created.into_review(inline))
            },
            |id| self.find_review(n, id),
        )
    }

    fn review_reply(&self, n: u64, comment_id: u64, reply: &NewComment) -> Result<ReviewComment> {
        let body = json!({ "body": reply.render() });
        let path = self.repo_path(&format!("/pulls/{n}/comments/{comment_id}/replies"));
        idempotent::create_once(
            self.http.policy(),
            reply.event_id(),
            || {
                let created: GhReviewComment = self.write_json(Method::Post, &path, &body)?;
                Ok(created.into_comment())
            },
            |id| self.find_review_comment(n, id),
        )
    }

    fn statuses(&self, sha: &str) -> Result<Vec<CheckStatus>> {
        let sha = segment(sha);
        let mut out: Vec<CheckStatus> = Vec::new();
        // The combined status already holds the latest state per context.
        for page in self.get_pages(&self.repo_path(&format!("/commits/{sha}/status")))? {
            let combined: GhCombinedStatus = self.http.json(&page)?;
            out.extend(combined.statuses.into_iter().map(GhStatus::into_status));
        }
        // Check runs (GitHub Actions); `filter=latest` is the default. A
        // token without the Checks permission (a fine-grained PAT, some
        // apps) gets 403 or 404 here: that reads as no check runs, and the
        // commit statuses above still count.
        let pages = match self.get_pages(&self.repo_path(&format!("/commits/{sha}/check-runs"))) {
            Ok(pages) => pages,
            Err(ForgeError::Forbidden { .. } | ForgeError::NotFound { .. }) => Vec::new(),
            Err(e) => return Err(e),
        };
        for page in pages {
            let runs: GhCheckRuns = self.http.json(&page)?;
            out.extend(runs.check_runs.into_iter().map(|r| r.into_status()));
        }
        // A commit status and a check run can share a name: keep the worse
        // state, so a failing check run is never hidden behind a passing
        // status (or the other way round).
        let mut by_name: std::collections::BTreeMap<String, CheckStatus> =
            std::collections::BTreeMap::new();
        for status in out {
            match by_name.get_mut(&status.name) {
                Some(seen) if severity(status.state) > severity(seen.state) => *seen = status,
                Some(_) => {}
                None => {
                    by_name.insert(status.name.clone(), status);
                }
            }
        }
        Ok(by_name.into_values().collect())
    }

    fn merge(&self, n: u64, method: MergeMethod, expected_head: &str) -> Result<MergeResult> {
        // `pr_get` waits for `mergeable`: merging while GitHub still
        // computes it can fail spuriously.
        let pr = self.pr_get(n)?;
        if pr.state != PrState::Open {
            return Err(ForgeError::NotMergeable {
                message: format!("pull request #{n} is not open"),
            });
        }
        if pr.head_sha != expected_head {
            return Err(ForgeError::HeadMoved {
                expected: expected_head.to_string(),
                actual: pr.head_sha,
            });
        }
        let request = self
            .http
            .request(Method::Put, &self.repo_path(&format!("/pulls/{n}/merge")));
        let body = json!({ "merge_method": method.as_str(), "sha": expected_head });
        let error = match self.send(request.json(&body)?) {
            Ok(response) => {
                let merged: GhMerged = self.http.json(&response)?;
                return Ok(MergeResult { sha: merged.sha });
            }
            // 405 "not mergeable", 409 "head branch was modified", or no
            // answer at all. The PUT is idempotent, so the client retries an
            // ambiguous failure, and a retry after a merge whose response
            // was lost gets 405: re-read the PR before blaming it.
            Err(
                e @ ForgeError::Rejected {
                    status: 405 | 409, ..
                },
            ) => e,
            Err(e) if e.is_ambiguous() => e,
            Err(e) => return Err(e),
        };
        let now = self.raw_pull(n)?;
        if now.head.sha != expected_head {
            // Someone pushed after our check.
            return Err(ForgeError::HeadMoved {
                expected: expected_head.to_string(),
                actual: now.head.sha,
            });
        }
        if now.is_merged() {
            return Ok(MergeResult {
                sha: now.merge_commit_sha.filter(|s| !s.is_empty()),
            });
        }
        Err(match error {
            ForgeError::Rejected {
                status: 405,
                message,
            } => ForgeError::NotMergeable { message },
            // With `sha` set, 409 means the head did not match it. The head
            // reads as expected again, so it moved away and back: which head
            // GitHub saw is not known.
            ForgeError::Rejected { status: 409, .. } => ForgeError::HeadMoved {
                expected: expected_head.to_string(),
                actual: ForgeError::HEAD_MOVED_BACK.to_string(),
            },
            other => other,
        })
    }

    fn file_put(&self, branch: &str, path: &str, bytes: &[u8], message: &str) -> Result<FileUrl> {
        let rest = crate::contents::request_path(branch, path, segment)?;
        // Not through the ETag cache: the blob SHA must be the current one.
        let existing = match self.send(self.http.request(Method::Get, &self.repo_path(&rest))) {
            Ok(response) => self
                .http
                .json::<serde_json::Value>(&response)?
                .get("sha")
                .and_then(|v| v.as_str())
                .map(str::to_string),
            Err(ForgeError::NotFound { .. }) => None,
            Err(e) => return Err(e),
        };
        let file = rest.split('?').next().unwrap_or(&rest).to_string();
        let mut body = json!({
            "message": message,
            "content": base64::engine::general_purpose::STANDARD.encode(bytes),
            "branch": branch,
        });
        if let Some(sha) = existing {
            body["sha"] = json!(sha);
        }
        let written: serde_json::Value =
            self.write_json(Method::Put, &self.repo_path(&file), &body)?;
        Ok(FileUrl {
            url: self.blob_link(branch, path),
            commit: written_commit(&written)?,
        })
    }

    /// A `PUT /contents/{path}` without a blob SHA, which GitHub answers
    /// 422 when the file exists, so another writer's file is never
    /// replaced. A directory at `path` is refused before the PUT.
    fn file_create(
        &self,
        branch: &str,
        path: &str,
        bytes: &[u8],
        message: &str,
    ) -> Result<Option<FileUrl>> {
        let rest = crate::contents::request_path(branch, path, segment)?;
        let exists = |this: &Self| -> Result<bool> {
            match this.send(this.http.request(Method::Get, &this.repo_path(&rest))) {
                Ok(response) => {
                    let value: serde_json::Value = this.http.json(&response)?;
                    if value.is_array() {
                        return Err(ForgeError::invalid(format!(
                            "`{path}` is a directory, not a file"
                        )));
                    }
                    Ok(true)
                }
                Err(ForgeError::NotFound { .. }) => Ok(false),
                Err(e) => Err(e),
            }
        };
        if exists(self)? {
            return Ok(None);
        }
        let file = rest.split('?').next().unwrap_or(&rest).to_string();
        let body = json!({
            "message": message,
            "content": base64::engine::general_purpose::STANDARD.encode(bytes),
            "branch": branch,
        });
        match self.write_json::<serde_json::Value>(Method::Put, &self.repo_path(&file), &body) {
            Ok(written) => Ok(Some(FileUrl {
                url: self.blob_link(branch, path),
                commit: written_commit(&written)?,
            })),
            Err(ForgeError::Rejected {
                status: 409 | 422, ..
            }) if exists(self)? => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// `GET /contents/{path}` with the raw media type: the bytes as they
    /// are (up to GitHub's 100 MB).
    fn file_bytes(&self, branch: &str, path: &str) -> Result<Option<Vec<u8>>> {
        let rest = crate::contents::request_path(branch, path, segment)?;
        let request = self
            .http
            .request(Method::Get, &self.repo_path(&rest))
            .header("Accept", "application/vnd.github.raw+json");
        match self.send(request) {
            Ok(response) => {
                let raw = response
                    .header("content-type")
                    .is_some_and(|t| t.contains("vnd.github.raw"));
                if !raw && response.body.first() == Some(&b'[') {
                    return Err(ForgeError::invalid(format!(
                        "`{path}` is a directory, not a file"
                    )));
                }
                Ok(Some(response.body))
            }
            Err(ForgeError::NotFound { .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn compare(&self, base: &str, head: &str) -> Result<Compare> {
        let rev = |r: &str| r.split('/').map(segment).collect::<Vec<_>>().join("/");
        let cmp: serde_json::Value =
            self.get_json(&self.repo_path(&format!("/compare/{}...{}", rev(base), rev(head))))?;
        let ahead_by = cmp["ahead_by"]
            .as_u64()
            .ok_or_else(|| ForgeError::decode("a comparison without ahead_by"))?;
        let mut files: Vec<String> = cmp["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| f["filename"].as_str().map(str::to_string))
            .collect();
        // GitHub lists at most 300 files, and only on the first page: a
        // list that long may be cut short.
        let truncated = files.len() >= COMPARE_FILES_CAP;
        files.sort();
        files.dedup();
        Ok(Compare {
            ahead_by,
            files,
            truncated,
        })
    }

    /// `POST /merges` with the expected head's SHA as `head`, so exactly
    /// that commit is merged: 201 merged, 204 nothing to merge, 409 a
    /// conflict. The branch is read first, so a head that moved fails with
    /// `HeadMoved` as for PR merges.
    fn branch_merge(
        &self,
        base: &str,
        head: &str,
        expected_head: &str,
        message: &str,
    ) -> Result<BranchMerge> {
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
        let request = self.http.request(Method::Post, &self.repo_path("/merges"));
        let body = json!({ "base": base, "head": expected_head, "commit_message": message });
        match self.send(request.json(&body)?) {
            Ok(response) if response.status == 204 => Ok(BranchMerge::UpToDate),
            Ok(response) => {
                let merged: serde_json::Value = self.http.json(&response)?;
                let sha = merged["sha"]
                    .as_str()
                    .ok_or_else(|| ForgeError::decode("a merge without a sha"))?;
                Ok(BranchMerge::Merged {
                    sha: sha.to_string(),
                })
            }
            Err(ForgeError::Rejected { status: 409, .. }) => Ok(BranchMerge::Conflict),
            Err(e) => Err(e),
        }
    }

    fn repo_info(&self) -> Result<RepoInfo> {
        let repo: serde_json::Value = self.get_json(&self.repo_path(""))?;
        let default_branch = repo["default_branch"]
            .as_str()
            .ok_or_else(|| ForgeError::decode("repository without a default_branch"))?
            .to_string();
        Ok(RepoInfo {
            default_branch,
            // Issue dependencies are always on.
            issue_dependencies: None,
        })
    }

    fn branch_get(&self, name: &str) -> Result<Option<BranchInfo>> {
        let path = self.repo_path(&format!("/branches/{}", segment(name)));
        match self.send(self.http.request(Method::Get, &path)) {
            Ok(response) => {
                let b: serde_json::Value = self.http.json(&response)?;
                let sha = b["commit"]["sha"]
                    .as_str()
                    .ok_or_else(|| ForgeError::decode("branch without a commit sha"))?;
                Ok(Some(BranchInfo {
                    name: name.to_string(),
                    sha: sha.to_string(),
                }))
            }
            Err(ForgeError::NotFound { .. }) => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn branch_create(&self, name: &str, start: &BranchStart) -> Result<BranchInfo> {
        let sha = match start {
            BranchStart::From(base) => {
                self.branch_get(base)?
                    .ok_or_else(|| ForgeError::not_found(format!("branch `{base}`")))?
                    .sha
            }
            BranchStart::Orphan { files, message } => {
                // The git data API: blobs, a tree with no base, a commit
                // with no parents.
                let mut tree = Vec::new();
                for (path, bytes) in files {
                    crate::contents::request_path(name, path, segment)?;
                    let blob: serde_json::Value = self.write_json(
                        Method::Post,
                        &self.repo_path("/git/blobs"),
                        &json!({
                            "content": base64::engine::general_purpose::STANDARD.encode(bytes),
                            "encoding": "base64",
                        }),
                    )?;
                    let sha = blob["sha"]
                        .as_str()
                        .ok_or_else(|| ForgeError::decode("blob without a sha"))?;
                    tree.push(
                        json!({ "path": path, "mode": "100644", "type": "blob", "sha": sha }),
                    );
                }
                let tree: serde_json::Value = self.write_json(
                    Method::Post,
                    &self.repo_path("/git/trees"),
                    &json!({ "tree": tree }),
                )?;
                let commit: serde_json::Value = self.write_json(
                    Method::Post,
                    &self.repo_path("/git/commits"),
                    &json!({ "message": message, "tree": tree["sha"], "parents": [] }),
                )?;
                commit["sha"]
                    .as_str()
                    .ok_or_else(|| ForgeError::decode("commit without a sha"))?
                    .to_string()
            }
        };
        let _: serde_json::Value = self.write_json(
            Method::Post,
            &self.repo_path("/git/refs"),
            &json!({ "ref": format!("refs/heads/{name}"), "sha": sha }),
        )?;
        Ok(BranchInfo {
            name: name.to_string(),
            sha,
        })
    }

    fn protection_support(&self) -> ProtectionSupport {
        protect::SUPPORT
    }

    fn protection_get(&self, pattern: &str) -> Result<Option<BranchProtection>> {
        let Some(ruleset) = self.ruleset(pattern)? else {
            return Ok(None);
        };
        // `~DEFAULT_BRANCH` in the includes covers the pattern only when
        // it names the default branch.
        let default = self.repo_info()?.default_branch;
        protect::from_ruleset(pattern, Some(&default), &ruleset)
            .map_err(|message| ForgeError::Conflict { message })
    }

    fn protection_overlaps(&self, _pattern: &str) -> Result<Vec<String>> {
        // Rulesets and branch protection stack: every one applies.
        Ok(Vec::new())
    }

    fn protection_apply(&self, rules: &[BranchProtection]) -> Result<()> {
        for rule in rules {
            let existing = self.ruleset(&rule.pattern)?;
            let body = protect::ruleset_body(rule, existing.as_ref());
            match existing.as_ref().and_then(|e| e["id"].as_u64()) {
                Some(id) => self.write(
                    self.http
                        .request(Method::Put, &self.repo_path(&format!("/rulesets/{id}"))),
                    &body,
                )?,
                None => self.write(
                    self.http
                        .request(Method::Post, &self.repo_path("/rulesets")),
                    &body,
                )?,
            }
        }
        Ok(())
    }

    // Labels

    fn file_get(&self, branch: &str, path: &str) -> Result<Option<String>> {
        let rest = crate::contents::request_path(branch, path, segment)?;
        // Through the ETag cache: rereading an unchanged config is a 304.
        let response = match self.get(&self.repo_path(&rest)) {
            Ok(response) => response,
            Err(ForgeError::NotFound { .. }) => return Ok(None),
            Err(e) => return Err(e),
        };
        let value: serde_json::Value = self.http.json(&response)?;
        crate::contents::decode(path, value).map(Some)
    }

    fn labels(&self) -> Result<Vec<LabelSpec>> {
        let list: Vec<GhLabel> = self.get_all(&self.repo_path("/labels"))?;
        Ok(list
            .into_iter()
            .map(|l| LabelSpec::new(l.name, &l.color, l.description.unwrap_or_default()))
            .collect())
    }

    fn labels_ensure(&self, labels: &[LabelSpec]) -> Result<LabelsEnsured> {
        let existing: Vec<GhLabel> = self.get_all(&self.repo_path("/labels"))?;
        // GitHub label names are case-insensitive.
        let existing: HashMap<String, GhLabel> = existing
            .into_iter()
            .map(|l| (l.name.to_lowercase(), l))
            .collect();
        let mut report = LabelsEnsured::default();
        for spec in labels {
            let color = normalize_color(&spec.color);
            match existing.get(&spec.name.to_lowercase()) {
                None => {
                    self.write(
                        self.http.request(Method::Post, &self.repo_path("/labels")),
                        &json!({
                            "name": spec.name,
                            "color": color,
                            "description": spec.description,
                        }),
                    )?;
                    report.created.push(spec.name.clone());
                }
                Some(label)
                    if label.name != spec.name
                        || normalize_color(&label.color) != color
                        || label.description.as_deref().unwrap_or("") != spec.description =>
                {
                    let path = self.repo_path(&format!("/labels/{}", segment(&label.name)));
                    self.write(
                        self.http.request(Method::Patch, &path),
                        &json!({
                            "new_name": spec.name,
                            "color": color,
                            "description": spec.description,
                        }),
                    )?;
                    report.updated.push(spec.name.clone());
                }
                Some(_) => {}
            }
        }
        Ok(report)
    }
}
