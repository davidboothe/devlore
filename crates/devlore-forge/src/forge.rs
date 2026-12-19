//! The `Forge` trait: everything devlore does on a forge, by issue and PR
//! number (forge.md, "The `Forge` trait").

use crate::comment::NewComment;
use crate::error::Result;
use crate::types::{
    BranchInfo, BranchMerge, BranchProtection, BranchStart, Capabilities, CheckStatus, Comment,
    Compare, FileUrl, Issue, IssueQuery, IssueState, LabelSpec, LabelsEnsured, MergeMethod,
    MergeResult, Milestone, MilestoneRef, NewIssue, NewPr, NewReview, Permission, Pr, PrQuery,
    ProtectionSupport, RepoInfo, Review, ReviewComment, User,
};

/// One forge account acting on one repository.
///
/// A handle acts as exactly one account: the identity whose token it holds.
/// devlore makes one handle per identity (on Gitea, `agent` and `reviewer`
/// are different accounts; on GitHub, every identity's handle holds the
/// machine account's token and the comment header names the actor).
///
/// Every call is synchronous and takes issue and PR **numbers**. Backends
/// translate to whatever the forge needs (GitHub's global ids) and cache
/// those lookups for the life of the handle.
///
/// Writes that carry an event id are idempotent: see
/// [`Forge::comment_create`].
///
/// A handle is `Send + Sync`: the milestone runner reads a milestone's
/// issues from several threads through one handle.
pub trait Forge: Send + Sync {
    /// What this backend does natively.
    fn capabilities(&self) -> Capabilities;

    /// The account this handle acts as. `devlore auth check` calls this.
    fn whoami(&self) -> Result<User>;

    /// `login`'s permission on the repository (the trust rules ask whether
    /// an event's author may write to it). An account that doesn't exist,
    /// or isn't a collaborator on a private repository, is
    /// [`Permission::None`]; on a public repository a non-collaborator may
    /// read as [`Permission::Read`].
    ///
    /// Anything the backend can't answer is an error, never a guess: a
    /// transport failure, a 5xx, a permission string it doesn't know, or a
    /// 403 because this handle may not ask about other accounts (Gitea lets
    /// a non-admin ask only about itself). Callers treat an error as "not
    /// trusted".
    fn permission(&self, login: &str) -> Result<Permission>;

    // Issues

    /// An issue's title, body, state, labels, milestone and author. A PR's
    /// number is `NotFound`.
    fn issue_get(&self, n: u64) -> Result<Issue>;
    /// Creates an issue authored by this handle's account.
    fn issue_create(&self, new: &NewIssue) -> Result<Issue>;
    /// Replaces an issue's body.
    fn issue_edit_body(&self, n: u64, body: &str) -> Result<()>;
    /// Closes or reopens an issue.
    fn issue_set_state(&self, n: u64, state: IssueState) -> Result<()>;
    /// Adds and removes labels by name. Adding a label the issue has, or
    /// removing one it lacks, is not an error. Every added label must exist.
    fn issue_labels(&self, n: u64, add: &[&str], remove: &[&str]) -> Result<()>;
    /// Issues matching `q`, every page, oldest first. PRs are left out.
    fn issue_list(&self, q: &IssueQuery) -> Result<Vec<Issue>>;
    /// An issue's or PR's conversation comments, every page, oldest first.
    fn comments(&self, n: u64) -> Result<Vec<Comment>>;
    /// Posts a comment on an issue or PR, rendered with
    /// [`NewComment::render`].
    ///
    /// When the comment carries an event id and the POST fails ambiguously
    /// (timeout, connection reset, 5xx), the backend lists recent comments
    /// and returns the one carrying that id instead of posting again
    /// ([`crate::idempotent::create_once`]). The common path costs no extra
    /// request.
    fn comment_create(&self, n: u64, comment: &NewComment) -> Result<Comment>;

    /// Adds labels to an issue. Shorthand for [`Forge::issue_labels`].
    fn labels_add(&self, n: u64, labels: &[&str]) -> Result<()> {
        self.issue_labels(n, labels, &[])
    }
    /// Removes labels from an issue. Shorthand for [`Forge::issue_labels`].
    fn labels_remove(&self, n: u64, labels: &[&str]) -> Result<()> {
        self.issue_labels(n, &[], labels)
    }

    // Relationships

    /// The issues blocking `n`, ascending.
    fn blockers(&self, n: u64) -> Result<Vec<u64>>;
    /// Records "`n` is blocked by `blocker`". Adding an existing edge is
    /// not an error.
    fn add_blocker(&self, n: u64, blocker: u64) -> Result<()>;
    /// Removes "`n` is blocked by `blocker`". Removing a missing edge is not
    /// an error.
    fn remove_blocker(&self, n: u64, blocker: u64) -> Result<()>;
    /// `parent`'s children, in the order they were added.
    fn children(&self, parent: u64) -> Result<Vec<u64>>;
    /// Makes `child` a child of `parent`: a native sub-issue on GitHub, a
    /// `- [ ] #child` task list entry in the parent's body on Gitea. Adding
    /// an existing child is not an error.
    fn add_child(&self, parent: u64, child: u64) -> Result<()>;

    // Milestones

    fn milestone_get(&self, m: &MilestoneRef) -> Result<Milestone>;
    /// Every milestone, open and closed, oldest first.
    fn milestone_list(&self) -> Result<Vec<Milestone>>;
    /// Replaces a milestone's description.
    fn milestone_edit(&self, m: &MilestoneRef, description: &str) -> Result<()>;

    // Pull requests

    /// A PR's head SHA, base, body, state and mergeable flag.
    fn pr_get(&self, n: u64) -> Result<Pr>;
    fn pr_create(&self, new: &NewPr) -> Result<Pr>;
    /// Replaces a PR's body.
    fn pr_edit_body(&self, n: u64, body: &str) -> Result<()>;
    /// PRs matching `q`, every page, lowest number first.
    fn pr_list(&self, q: &PrQuery) -> Result<Vec<Pr>>;
    /// The files a PR changes (sorted, each once): what its head changed
    /// since the merge base with its target branch.
    fn pr_files(&self, n: u64) -> Result<Vec<String>>;
    /// A PR's submitted reviews, oldest first, each with its inline
    /// comments.
    fn reviews(&self, n: u64) -> Result<Vec<Review>>;
    /// Submits a review as this handle's account, at the PR's current head.
    /// Where the account can't set native states
    /// ([`Capabilities::native_review_state`] is false) it is a `Comment`
    /// review; the verdict lives in the event.
    ///
    /// Once the review is posted the call succeeds: if its inline comments
    /// can't be read back, it returns the ones it sent with id 0 (not known
    /// yet; [`Forge::reviews`] reads the real ids).
    fn review_submit(&self, n: u64, review: &NewReview) -> Result<Review>;
    /// Replies to an inline review comment, on the same file, side and
    /// line.
    fn review_reply(&self, n: u64, comment_id: u64, reply: &NewComment) -> Result<ReviewComment>;
    /// The latest CI status for each name on a commit. A state the backend
    /// doesn't know reads as [`CheckState::Error`](crate::CheckState::Error)
    /// rather than failing the whole call.
    fn statuses(&self, sha: &str) -> Result<Vec<CheckStatus>>;
    /// Merges a PR, but only if its head is still `expected_head`: otherwise
    /// it fails with [`ForgeError::HeadMoved`](crate::ForgeError::HeadMoved)
    /// and the PR stays open.
    fn merge(&self, n: u64, method: MergeMethod, expected_head: &str) -> Result<MergeResult>;

    // Files

    /// The text of the file at `path` (relative to the repository root, e.g.
    /// `.devlore/config.yaml`) on `branch`, or `None` when the file isn't
    /// there. devlore reads merge policy from a PR's target branch this way
    /// (ADR 0020), never from the PR's own branch.
    ///
    /// The forge answers "no such file" and "no such branch" alike, so both
    /// are `None`. A path that is empty, absolute or has a `.`/`..` segment
    /// is [`ForgeError::Invalid`](crate::ForgeError::Invalid) before any
    /// request; so is a path naming a directory or anything else that isn't
    /// a regular file. A file that isn't UTF-8 text is
    /// [`ForgeError::Decode`](crate::ForgeError::Decode).
    fn file_get(&self, branch: &str, path: &str) -> Result<Option<String>>;

    /// Writes `bytes` to `path` on `branch` as one commit with `message`,
    /// creating the file or replacing it, and returns its raw link. The
    /// path rules are [`Forge::file_get`]'s. The branch must exist.
    fn file_put(&self, branch: &str, path: &str, bytes: &[u8], message: &str) -> Result<FileUrl>;

    /// Creates `path` on `branch` with `bytes` as one commit, only if no
    /// file is there: `Ok(None)` when one is (it is left as it was, even
    /// when another writer created it a moment ago). The path rules are
    /// [`Forge::file_get`]'s; a path naming a directory is
    /// [`ForgeError::Invalid`](crate::ForgeError::Invalid). The link is
    /// [`Forge::file_put`]'s. `devlore asset put` writes this way, so an
    /// upload never replaces an earlier one (issue #15).
    fn file_create(
        &self,
        branch: &str,
        path: &str,
        bytes: &[u8],
        message: &str,
    ) -> Result<Option<FileUrl>> {
        let _ = (branch, path, bytes, message);
        Err(crate::ForgeError::Unsupported {
            what: "creating a file only when it is missing".into(),
        })
    }

    /// The bytes of the file at `path` on `branch`, whatever they hold
    /// (`devlore asset get`), or `None` when it isn't there. The path rules
    /// are [`Forge::file_get`]'s.
    fn file_bytes(&self, branch: &str, path: &str) -> Result<Option<Vec<u8>>> {
        let _ = (branch, path);
        Err(crate::ForgeError::Unsupported {
            what: "reading a file's bytes".into(),
        })
    }

    // Repository and branches

    /// What `head` has that `base` doesn't: the commits reachable from
    /// `head` and not from `base`, and the files they change. Each is a
    /// branch name or a commit SHA. An unknown one is `NotFound`.
    fn compare(&self, base: &str, head: &str) -> Result<Compare>;
    /// Merges branch `head` into branch `base` (a merge commit with
    /// `message`), but only at `expected_head`: if `head` has moved on it
    /// fails with [`ForgeError::HeadMoved`](crate::ForgeError::HeadMoved)
    /// and nothing is merged. A conflict leaves `base` unchanged and is
    /// [`BranchMerge::Conflict`], not an error. devlore uses it to keep a
    /// milestone branch up to date with the default branch (ADR 0030):
    /// GitHub merges through `POST /merges`; Gitea, which has no such
    /// endpoint, through a sync PR from `head` into `base` merged with the
    /// expected head.
    fn branch_merge(
        &self,
        base: &str,
        head: &str,
        expected_head: &str,
        message: &str,
    ) -> Result<BranchMerge>;

    /// The default branch, and whether issue dependencies are enabled.
    fn repo_info(&self) -> Result<RepoInfo>;
    /// Branch `name`'s head, or `None` when there is no such branch.
    fn branch_get(&self, name: &str) -> Result<Option<BranchInfo>>;
    /// Creates branch `name`. An existing branch is
    /// [`ForgeError::Rejected`](crate::ForgeError::Rejected) (422): callers
    /// check with [`Forge::branch_get`] first. A backend whose API can't
    /// make a commit without a parent (Gitea) answers
    /// [`BranchStart::Orphan`] with
    /// [`ForgeError::Unsupported`](crate::ForgeError::Unsupported), before
    /// any write.
    fn branch_create(&self, name: &str, start: &BranchStart) -> Result<BranchInfo>;

    // Protection (forge.md, "Native protection as a backstop")

    /// What this forge's branch protection can express.
    fn protection_support(&self) -> ProtectionSupport;
    /// The protection devlore manages for branch pattern `pattern` (Gitea:
    /// the protection rule named `pattern`; GitHub: the ruleset named
    /// `devlore: <pattern>`), or `None` when there is none (or it isn't
    /// enforced). Reading it needs admin rights on both forges.
    fn protection_get(&self, pattern: &str) -> Result<Option<BranchProtection>>;
    /// Writes each rule exactly as given, creating or replacing the one for
    /// its pattern; settings devlore doesn't model are left as the forge
    /// has them. It never decides what to write: callers merge with what
    /// the forge has first, so protection only gets stricter
    /// (`devlore_core::protect::tighten`).
    fn protection_apply(&self, rules: &[BranchProtection]) -> Result<()>;
    /// Other protection the forge has that can apply to branches
    /// `pattern` matches **instead of** devlore's rule for it, by name.
    /// Gitea applies one rule per branch (the first match), so another
    /// rule that matches the same branches can hide devlore's, or be
    /// hidden by it: callers refuse to write then. On GitHub rulesets
    /// stack (every one applies), so there are none.
    fn protection_overlaps(&self, pattern: &str) -> Result<Vec<String>>;

    // Labels

    /// Every label in the repository, colors normalized.
    fn labels(&self) -> Result<Vec<LabelSpec>>;

    /// Creates missing labels and updates ones whose color or description
    /// differ. Labels not in `labels` are left alone.
    fn labels_ensure(&self, labels: &[LabelSpec]) -> Result<LabelsEnsured>;
}
