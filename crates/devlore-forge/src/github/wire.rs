//! GitHub REST JSON, as much of it as devlore reads, and the conversions to
//! the forge-neutral types.

use serde::Deserialize;

use crate::error::{ForgeError, Result};
use crate::types::{
    CheckState, CheckStatus, Comment, Issue, IssueState, Milestone, MilestoneInfo, Permission, Pr,
    PrState, Review, ReviewComment, ReviewState, parse_timestamp,
};

/// The login shown for a deleted account (`user: null`).
const GHOST: &str = "ghost";

#[derive(Debug, Deserialize)]
pub(crate) struct GhUser {
    pub login: String,
}

pub(crate) fn login(user: &Option<GhUser>) -> String {
    user.as_ref()
        .map_or_else(|| GHOST.to_string(), |u| u.login.clone())
}

/// `GET /collaborators/{username}/permission`. `permission` is the legacy
/// level (`admin`, `write`, `read`, `none`), which already folds `maintain`
/// into `write` and `triage` into `read`; `role_name` (maintain, triage, a
/// custom role) is not read.
#[derive(Debug, Deserialize)]
pub(crate) struct GhPermission {
    pub permission: String,
}

impl GhPermission {
    pub fn into_permission(self) -> Result<Permission> {
        match self.permission.as_str() {
            "none" => Ok(Permission::None),
            "read" | "triage" => Ok(Permission::Read),
            "write" | "maintain" => Ok(Permission::Write),
            "admin" => Ok(Permission::Admin),
            other => Err(ForgeError::decode(format!("unknown permission `{other}`"))),
        }
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct GhLabel {
    pub name: String,
    #[serde(default)]
    pub color: String,
    #[serde(default)]
    pub description: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct GhMilestone {
    pub number: u64,
    pub title: String,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub state: String,
}

impl GhMilestone {
    pub fn into_milestone(self) -> Milestone {
        Milestone {
            number: self.number,
            title: self.title,
            description: self.description.unwrap_or_default(),
            state: state(&self.state),
        }
    }
}

fn state(text: &str) -> IssueState {
    if text == "closed" {
        IssueState::Closed
    } else {
        IssueState::Open
    }
}

/// An issue, or a PR seen through the issues API (`pull_request` set).
#[derive(Debug, Deserialize)]
pub(crate) struct GhIssue {
    /// The global id: what dependencies and sub-issues take.
    pub id: u64,
    pub number: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub labels: Vec<GhLabel>,
    #[serde(default)]
    pub milestone: Option<GhMilestone>,
    #[serde(default)]
    pub user: Option<GhUser>,
    #[serde(default)]
    pub pull_request: Option<serde_json::Value>,
    /// `https://api.github.com/repos/<o>/<r>`.
    #[serde(default)]
    pub repository_url: Option<String>,
}

impl GhIssue {
    pub fn is_pr(&self) -> bool {
        self.pull_request.is_some()
    }

    pub fn into_issue(self) -> Issue {
        let mut labels: Vec<String> = self.labels.into_iter().map(|l| l.name).collect();
        labels.sort();
        Issue {
            number: self.number,
            title: self.title,
            body: self.body.unwrap_or_default(),
            state: state(&self.state),
            labels,
            milestone: self.milestone.map(|m| MilestoneInfo {
                number: m.number,
                title: m.title,
            }),
            author: login(&self.user),
        }
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct GhComment {
    pub id: u64,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub user: Option<GhUser>,
    pub created_at: String,
    pub updated_at: String,
}

impl GhComment {
    pub fn into_comment(self) -> Result<Comment> {
        Ok(Comment {
            id: self.id,
            author: login(&self.user),
            body: self.body.unwrap_or_default(),
            created_at: parse_timestamp(&self.created_at)?,
            updated_at: parse_timestamp(&self.updated_at)?,
        })
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct GhRef {
    #[serde(rename = "ref")]
    pub name: String,
    pub sha: String,
    /// The repository the branch is in: a fork's, for a PR from a fork.
    #[serde(default)]
    pub repo: Option<GhRepoName>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct GhRepoName {
    #[serde(default)]
    pub id: Option<u64>,
    #[serde(default)]
    pub full_name: String,
}

impl GhRepoName {
    /// Whether `head` and `base` name one repository: by id, else by full
    /// name, both from the same response (a renamed or transferred
    /// repository still matches itself). No head repository (a deleted
    /// fork) never does.
    pub fn same(head: Option<&GhRepoName>, base: Option<&GhRepoName>) -> bool {
        match (head, base) {
            (Some(h), Some(b)) => match (h.id, b.id) {
                (Some(h), Some(b)) => h == b,
                _ => !h.full_name.is_empty() && h.full_name.eq_ignore_ascii_case(&b.full_name),
            },
            _ => false,
        }
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct GhPull {
    pub number: u64,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub merged: Option<bool>,
    #[serde(default)]
    pub merged_at: Option<String>,
    #[serde(default)]
    pub mergeable: Option<bool>,
    #[serde(default)]
    pub merge_commit_sha: Option<String>,
    pub head: GhRef,
    pub base: GhRef,
    #[serde(default)]
    pub user: Option<GhUser>,
}

impl GhPull {
    /// Whether the PR is merged.
    pub fn is_merged(&self) -> bool {
        self.merged.unwrap_or(false) || self.merged_at.is_some()
    }

    pub fn into_pr(self) -> Pr {
        let state = if self.is_merged() {
            PrState::Merged
        } else if self.state == "closed" {
            PrState::Closed
        } else {
            PrState::Open
        };
        Pr {
            number: self.number,
            title: self.title,
            body: self.body.unwrap_or_default(),
            state,
            head_ref: self.head.name,
            head_sha: self.head.sha,
            base: self.base.name,
            mergeable: self.mergeable,
            author: login(&self.user),
        }
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct GhReview {
    pub id: u64,
    #[serde(default)]
    pub user: Option<GhUser>,
    #[serde(default)]
    pub body: Option<String>,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub commit_id: Option<String>,
}

impl GhReview {
    /// Whether the review was submitted. `PENDING` reviews are drafts only
    /// their author sees.
    pub fn is_submitted(&self) -> bool {
        self.state != "PENDING"
    }

    pub fn into_review(self, comments: Vec<ReviewComment>) -> Review {
        let state = match self.state.as_str() {
            "APPROVED" => ReviewState::Approve,
            "CHANGES_REQUESTED" => ReviewState::RequestChanges,
            _ => ReviewState::Comment,
        };
        Review {
            id: self.id,
            author: login(&self.user),
            state,
            body: self.body.unwrap_or_default(),
            commit_sha: self.commit_id,
            comments,
        }
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct GhReviewComment {
    pub id: u64,
    #[serde(default)]
    pub pull_request_review_id: Option<u64>,
    #[serde(default)]
    pub user: Option<GhUser>,
    #[serde(default)]
    pub path: String,
    /// The line in the diff's file; `null` once the comment is outdated.
    #[serde(default)]
    pub line: Option<u64>,
    #[serde(default)]
    pub original_line: Option<u64>,
    #[serde(default)]
    pub body: String,
}

impl GhReviewComment {
    pub fn into_comment(self) -> ReviewComment {
        ReviewComment {
            id: self.id,
            author: login(&self.user),
            path: self.path,
            line: self.line.or(self.original_line).unwrap_or(0),
            body: self.body,
        }
    }
}

/// `GET /repos/{o}/{r}/commits/{sha}/status`.
#[derive(Debug, Deserialize)]
pub(crate) struct GhCombinedStatus {
    #[serde(default)]
    pub statuses: Vec<GhStatus>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct GhStatus {
    pub context: String,
    pub state: String,
}

impl GhStatus {
    /// `error`, and any state GitHub may add later, reads as
    /// [`CheckState::Error`]: an unknown state must not make the whole
    /// status list unreadable, and it is not a pass.
    pub fn into_status(self) -> CheckStatus {
        let state = match self.state.as_str() {
            "pending" => CheckState::Pending,
            "success" => CheckState::Success,
            "failure" => CheckState::Failure,
            _ => CheckState::Error,
        };
        CheckStatus {
            name: self.context,
            state,
        }
    }
}

/// `GET /repos/{o}/{r}/commits/{sha}/check-runs`.
#[derive(Debug, Deserialize)]
pub(crate) struct GhCheckRuns {
    #[serde(default)]
    pub check_runs: Vec<GhCheckRun>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct GhCheckRun {
    pub name: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub conclusion: Option<String>,
}

impl GhCheckRun {
    /// A check run as a status: not yet completed is pending; `success`,
    /// `neutral` and `skipped` pass; `cancelled` and `stale` are errors;
    /// anything else (`failure`, `timed_out`, `action_required`, ...) fails.
    pub fn into_status(self) -> CheckStatus {
        let state = if self.status != "completed" {
            CheckState::Pending
        } else {
            match self.conclusion.as_deref() {
                Some("success" | "neutral" | "skipped") => CheckState::Success,
                Some("cancelled" | "stale") => CheckState::Error,
                _ => CheckState::Failure,
            }
        };
        CheckStatus {
            name: self.name,
            state,
        }
    }
}

/// `PUT /repos/{o}/{r}/pulls/{n}/merge`.
#[derive(Debug, Deserialize)]
pub(crate) struct GhMerged {
    #[serde(default)]
    pub sha: Option<String>,
}
