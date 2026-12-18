//! Domain types the [`Forge`](crate::Forge) trait takes and returns. They are
//! forge-neutral: backends translate their JSON into these.

use std::fmt;

pub use devlore_core::config::model::MergeMethod;
pub use devlore_core::protect::{Allow, BranchProtection, ProtectionSupport};

use crate::error::{ForgeError, Result};

/// A point in time as the forge reports it (`created_at`, `updated_at`).
pub type Timestamp = time::OffsetDateTime;

/// Parses an RFC 3339 timestamp as both forges write them
/// (`2026-01-02T03:04:05Z`, `2026-01-02T03:04:05+01:00`).
pub fn parse_timestamp(text: &str) -> Result<Timestamp> {
    Timestamp::parse(text, &time::format_description::well_known::Rfc3339)
        .map_err(|e| ForgeError::decode(format!("bad timestamp `{text}`: {e}")))
}

/// A forge account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct User {
    /// The login, e.g. `reviewer` or `devlore-bot`.
    pub login: String,
}

/// An account's permission on the repository, as
/// [`Forge::permission`](crate::Forge::permission) reports it. Ordered from
/// least to most: `None < Read < Write < Admin`.
///
/// Both forges' finer roles fold into these four the way GitHub's legacy
/// `permission` field folds them: `maintain` is `Write`, `triage` is
/// `Read`, and Gitea's `owner` is `Admin`.
#[cfg_attr(feature = "fake-state", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Permission {
    /// No access: not a collaborator on a private repository, or no such
    /// account.
    None,
    /// Read (GitHub `read` and `triage`).
    Read,
    /// Push (GitHub `write` and `maintain`).
    Write,
    /// Administer (GitHub `admin`, Gitea `admin` and `owner`).
    Admin,
}

impl Permission {
    /// `none`, `read`, `write` or `admin`.
    pub fn as_str(self) -> &'static str {
        match self {
            Permission::None => "none",
            Permission::Read => "read",
            Permission::Write => "write",
            Permission::Admin => "admin",
        }
    }

    /// Whether this is `Write` or `Admin`.
    pub fn can_write(self) -> bool {
        self >= Permission::Write
    }
}

impl fmt::Display for Permission {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Open or closed.
#[cfg_attr(feature = "fake-state", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IssueState {
    Open,
    Closed,
}

impl IssueState {
    /// `open` or `closed`, as both forges' APIs spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            IssueState::Open => "open",
            IssueState::Closed => "closed",
        }
    }
}

/// The milestone an issue belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MilestoneInfo {
    /// The forge's milestone number (GitHub) or id (Gitea): what
    /// [`NewIssue::milestone`] takes.
    pub number: u64,
    pub title: String,
}

/// An issue (never a PR: backends filter PRs out of issue reads and lists).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Issue {
    pub number: u64,
    pub title: String,
    pub body: String,
    pub state: IssueState,
    /// Label names, sorted.
    pub labels: Vec<String>,
    pub milestone: Option<MilestoneInfo>,
    /// The author's login.
    pub author: String,
}

/// What [`Forge::issue_create`](crate::Forge::issue_create) takes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewIssue {
    pub title: String,
    pub body: String,
    /// Label names. Each must exist ([`Forge::labels_ensure`](crate::Forge::labels_ensure)).
    pub labels: Vec<String>,
    /// A milestone number ([`MilestoneInfo::number`]).
    pub milestone: Option<u64>,
}

/// Filters for [`Forge::issue_list`](crate::Forge::issue_list). Every set
/// filter must match.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct IssueQuery {
    /// `None` lists open and closed issues.
    pub state: Option<IssueState>,
    /// Issues carrying every one of these labels.
    pub labels: Vec<String>,
    /// A milestone number.
    pub milestone: Option<u64>,
}

/// A conversation comment on an issue or PR.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Comment {
    pub id: u64,
    /// The author's login.
    pub author: String,
    /// The full markdown, marker line included.
    pub body: String,
    pub created_at: Timestamp,
    /// Later than `created_at` when the comment was edited after posting.
    pub updated_at: Timestamp,
}

impl Comment {
    /// Whether the comment was edited after it was posted. The reducer
    /// ignores edited events (forge.md, trust rules).
    pub fn is_edited(&self) -> bool {
        self.updated_at > self.created_at
    }

    /// The event id in the comment's marker line, if it has one.
    pub fn event_id(&self) -> Option<String> {
        crate::comment::event_id(&self.body)
    }
}

/// A label's name, color and description.
#[cfg_attr(feature = "fake-state", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LabelSpec {
    pub name: String,
    /// Six hex digits, lowercase, without `#` (see [`LabelSpec::new`]).
    pub color: String,
    pub description: String,
}

impl LabelSpec {
    /// A label spec, with `color` normalized: a leading `#` dropped and
    /// lowercased, so `#D73A4A` and `d73a4a` are the same.
    pub fn new(
        name: impl Into<String>,
        color: impl AsRef<str>,
        description: impl Into<String>,
    ) -> Self {
        LabelSpec {
            name: name.into(),
            color: normalize_color(color.as_ref()),
            description: description.into(),
        }
    }
}

/// `#D73A4A` → `d73a4a`.
pub fn normalize_color(color: &str) -> String {
    color.trim().trim_start_matches('#').to_ascii_lowercase()
}

/// What [`Forge::labels_ensure`](crate::Forge::labels_ensure) changed. Both
/// empty means the forge already matched.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct LabelsEnsured {
    pub created: Vec<String>,
    /// Labels whose color or description was changed.
    pub updated: Vec<String>,
}

impl LabelsEnsured {
    /// Whether nothing changed.
    pub fn is_unchanged(&self) -> bool {
        self.created.is_empty() && self.updated.is_empty()
    }
}

/// Names a milestone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MilestoneRef {
    /// The forge's milestone number (GitHub) or id (Gitea).
    Number(u64),
    /// The milestone's title.
    Title(String),
}

/// A milestone. Its description holds devlore's milestone settings.
#[cfg_attr(feature = "fake-state", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Milestone {
    pub number: u64,
    pub title: String,
    pub description: String,
    pub state: IssueState,
}

/// Open, closed without merging, or merged.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrState {
    Open,
    Closed,
    Merged,
}

/// A pull request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pr {
    pub number: u64,
    pub title: String,
    pub body: String,
    pub state: PrState,
    /// The head branch name.
    pub head_ref: String,
    /// The head commit SHA.
    pub head_sha: String,
    /// The base (target) branch name.
    pub base: String,
    /// Whether the forge says it can merge. `None` while the forge is still
    /// computing it; backends poll briefly before returning `None`.
    pub mergeable: Option<bool>,
    /// The author's login.
    pub author: String,
}

/// What [`Forge::pr_create`](crate::Forge::pr_create) takes.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NewPr {
    pub title: String,
    pub body: String,
    /// The head branch name.
    pub head: String,
    /// The base branch name.
    pub base: String,
}

/// Filters for [`Forge::pr_list`](crate::Forge::pr_list). Every set filter
/// must match.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PrQuery {
    /// The head branch name (in this repository).
    pub head: Option<String>,
    /// The base (target) branch name.
    pub base: Option<String>,
    /// Only open PRs; otherwise open, closed and merged ones.
    pub open_only: bool,
}

/// What [`Forge::compare`](crate::Forge::compare) reports: what `head` has
/// that `base` doesn't.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Compare {
    /// The commits reachable from `head` and not from `base` (`0`: `base`
    /// already has everything `head` has).
    pub ahead_by: u64,
    /// The files those commits change (sorted, each once): what `head`
    /// changed since the merge base.
    pub files: Vec<String>,
    /// The forge cut `files` short (GitHub lists at most 300): callers
    /// must assume any file may have changed.
    pub truncated: bool,
}

/// What [`Forge::branch_merge`](crate::Forge::branch_merge) did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchMerge {
    /// `head` was merged into `base`, which is now at `sha`.
    Merged { sha: String },
    /// `base` already had everything `head` has: nothing was written.
    UpToDate,
    /// The forge can't merge `head` into `base` without a conflict:
    /// `base` is unchanged.
    Conflict,
}

/// What a merge did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeResult {
    /// The merge commit's SHA, when the forge reports it.
    pub sha: Option<String>,
}

/// A review's verdict as the forge records it.
#[cfg_attr(feature = "fake-state", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ReviewState {
    Approve,
    RequestChanges,
    Comment,
}

/// An inline comment to add with a review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewInlineComment {
    /// The file path, relative to the repo root.
    pub path: String,
    /// The line in the new version of the file, from 1.
    pub line: u64,
    pub body: String,
}

/// What [`Forge::review_submit`](crate::Forge::review_submit) takes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewReview {
    /// The review body: marker, actor header and markdown.
    pub body: crate::comment::NewComment,
    /// The requested state. Backends without native review states for this
    /// account ([`Capabilities::native_review_state`]) submit `Comment`.
    pub state: ReviewState,
    pub comments: Vec<NewInlineComment>,
}

/// An inline review comment.
#[cfg_attr(feature = "fake-state", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewComment {
    /// The forge's id for the comment. 0 means not known yet: a review
    /// whose inline comments could not be read back after it was posted
    /// returns the comments it sent with id 0, and
    /// [`Forge::reviews`](crate::Forge::reviews) reads the real ids.
    pub id: u64,
    pub author: String,
    pub path: String,
    pub line: u64,
    pub body: String,
}

/// A submitted review with its inline comments.
#[cfg_attr(feature = "fake-state", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Review {
    pub id: u64,
    pub author: String,
    pub state: ReviewState,
    pub body: String,
    /// The commit the review was made at, when the forge reports it.
    pub commit_sha: Option<String>,
    pub comments: Vec<ReviewComment>,
}

/// A CI status's state.
#[cfg_attr(feature = "fake-state", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum CheckState {
    Pending,
    Success,
    Failure,
    Error,
}

impl CheckState {
    /// `pending`, `success`, `failure` or `error`, as both commit status APIs
    /// spell it.
    pub fn as_str(self) -> &'static str {
        match self {
            CheckState::Pending => "pending",
            CheckState::Success => "success",
            CheckState::Failure => "failure",
            CheckState::Error => "error",
        }
    }
}

impl fmt::Display for CheckState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One CI result on a commit: the latest state for its name (context).
#[cfg_attr(feature = "fake-state", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckStatus {
    /// The status context or check name, e.g. `ci/test`.
    pub name: String,
    pub state: CheckState,
}

/// The repository, as [`Forge::repo_info`](crate::Forge::repo_info) reads
/// it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RepoInfo {
    /// The default branch, e.g. `main`.
    pub default_branch: String,
    /// Whether issue dependencies are enabled: `Some(false)` on a Gitea
    /// repository with "Enable issue dependencies" off (or issues off),
    /// `None` where they are always on (GitHub).
    pub issue_dependencies: Option<bool>,
}

/// A branch and its head.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchInfo {
    pub name: String,
    /// The head commit SHA.
    pub sha: String,
}

/// Where [`Forge::branch_create`](crate::Forge::branch_create) starts a
/// branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchStart {
    /// At another branch's head.
    From(String),
    /// An orphan branch: one commit with no parent holding `files` (path,
    /// bytes), so it shares no history with any other branch (the assets
    /// branch, ADR 0010).
    Orphan {
        files: Vec<(String, Vec<u8>)>,
        message: String,
    },
}

/// A file [`Forge::file_put`](crate::Forge::file_put) wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileUrl {
    /// The link that shows the file's raw bytes (forge.md, "Assets").
    pub url: String,
    /// The commit that wrote it.
    pub commit: String,
}

/// What a backend can do natively. The contract suite reads these to know
/// what to expect; devlore's logic never depends on them.
#[cfg_attr(feature = "fake-state", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    /// Reviews keep the requested approve / request-changes state. False on
    /// GitHub, where the machine account's reviews are `COMMENT` reviews.
    pub native_review_state: bool,
    /// Parent/child is native (GitHub sub-issues) rather than a task list in
    /// the parent's body (Gitea).
    pub native_sub_issues: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colors_are_normalized() {
        assert_eq!(LabelSpec::new("a", "#D73A4A", "").color, "d73a4a");
        assert_eq!(LabelSpec::new("a", "d73a4a", "").color, "d73a4a");
    }

    #[test]
    fn permissions_order_from_none_to_admin() {
        assert!(Permission::None < Permission::Read);
        assert!(Permission::Read < Permission::Write);
        assert!(Permission::Write < Permission::Admin);
        assert!(Permission::Admin.can_write() && Permission::Write.can_write());
        assert!(!Permission::Read.can_write() && !Permission::None.can_write());
    }

    #[test]
    fn timestamps_parse_with_any_offset() {
        let a = parse_timestamp("2026-01-02T03:04:05Z").unwrap();
        let b = parse_timestamp("2026-01-02T04:04:05+01:00").unwrap();
        assert_eq!(a, b);
        assert!(parse_timestamp("yesterday").is_err());
    }
}
