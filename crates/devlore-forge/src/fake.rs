//! `FakeForge`: an in-process forge for tests (feature `fake`).
//!
//! A [`FakeHub`] is one forge with one repository. Each [`FakeForge`] handle
//! acts as one login on it, like a token does on a real forge:
//!
//! ```
//! use devlore_forge::{Forge, NewIssue};
//! use devlore_forge::fake::FakeHub;
//!
//! let hub = FakeHub::new();
//! let agent = hub.login("agent");
//! let issue = agent.issue_create(&NewIssue { title: "t".into(), ..NewIssue::default() }).unwrap();
//! assert_eq!(issue.author, "agent");
//! ```
//!
//! It behaves like the real backends where the contract suite looks: labels
//! and milestones must exist before use, issues and PRs share numbers, a PR
//! needs a real head branch, merges check the expected head, inline review
//! comments must point at a changed line, and the clock ticks one second per
//! write so edits are visible in `updated_at`.
//!
//! The merge-gate knobs: [`FakeHub::push_commit`] moves a PR's head
//! ([`FakeHub::push`] does too, with the files a push carries, creating the
//! branch from its base when new),
//! [`FakeHub::set_status`] sets a CI status on a SHA,
//! [`FakeHub::set_mergeable`] makes a PR conflict (or "still computing"),
//! [`FakeHub::merges`] lists the merges done, and [`FakeHub::put_file`] /
//! [`FakeHub::delete_file`] commit files that [`Forge::file_get`] reads
//! (a branch starts with its base's files; a merge copies the head's files
//! onto the base).
//!
//! Permissions are what [`FakeHub::set_permission`] set; a login never set
//! is [`Permission::None`]. [`FakeHub::fail_next_permission`] makes the next
//! `permission` call fail with a 5xx.
//!
//! Faults ([`FakeFault`]) make the next `comment_create` fail the way a
//! network does. `comment_create` goes through the same
//! [`idempotent::create_once`](crate::idempotent::create_once) path real
//! backends use.
//!
//! With feature `fake-state`, [`FakeHub::with_state_file`] and
//! [`FakeHub::open`] keep the hub's world in a JSON file under an exclusive
//! file lock, so several processes (the `devlore` binary, fake agents) share
//! one fake forge. Like the rest of this module it is test-only.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};

use sha2::{Digest, Sha256};

use crate::comment::NewComment;
use crate::error::{ForgeError, NetworkErrorKind, Result};
use crate::forge::Forge;
use crate::http::{RetryPolicy, hex};
use crate::idempotent;
use crate::types::{
    BranchInfo, BranchMerge, BranchProtection, BranchStart, Compare, FileUrl, PrQuery,
    ProtectionSupport, RepoInfo,
};
use crate::types::{
    Capabilities, CheckState, CheckStatus, Comment, Issue, IssueQuery, IssueState, LabelSpec,
    LabelsEnsured, MergeMethod, MergeResult, Milestone, MilestoneInfo, MilestoneRef, NewIssue,
    NewPr, NewReview, Permission, Pr, PrState, Review, ReviewComment, ReviewState, Timestamp, User,
};

/// A failure the next `comment_create` on the hub hits.
#[cfg_attr(feature = "fake-state", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FakeFault {
    /// The comment is stored, then the response is lost (a timeout).
    AcceptThenTimeout,
    /// The request fails with this 5xx status before anything is stored.
    ServerErrorBeforeAccept(u16),
}

#[cfg_attr(feature = "fake-state", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
struct IssueRec {
    title: String,
    body: String,
    state: IssueState,
    labels: BTreeSet<String>,
    milestone: Option<u64>,
    author: String,
    pr: Option<PrRec>,
}

#[cfg_attr(feature = "fake-state", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
struct PrRec {
    head_ref: String,
    /// The head SHA when merged or closed; otherwise read from the branch.
    frozen_head: Option<String>,
    base: String,
    merged: bool,
    /// What [`FakeHub::set_mergeable`] set; `None` means the default (open
    /// PRs are mergeable).
    mergeable: Option<Option<bool>>,
}

#[cfg_attr(feature = "fake-state", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
struct CommentRec {
    id: u64,
    issue: u64,
    author: String,
    body: String,
    created: i64,
    updated: i64,
}

#[cfg_attr(feature = "fake-state", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone)]
struct Branch {
    sha: String,
    /// Files changed against the base, with their line counts.
    changed: BTreeMap<String, u64>,
    /// Every file on the branch, with its text ([`Forge::file_get`]).
    files: BTreeMap<String, String>,
    /// The branch's first commit: branches made from one another share
    /// it, an orphan branch has its own ([`FakeHub::shares_history`]).
    #[cfg_attr(feature = "fake-state", serde(default))]
    root: String,
}

/// A commit: its parents, the files it changed against its first parent,
/// and every file on it. Branches point at commits; merges have two
/// parents, so [`Forge::compare`] and [`Forge::branch_merge`] work on the
/// commit graph as on a real forge.
#[cfg_attr(feature = "fake-state", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, Default)]
struct FakeCommit {
    parents: Vec<String>,
    changed: BTreeSet<String>,
    files: BTreeMap<String, String>,
}

/// A branch merge the hub performed ([`Forge::branch_merge`]), as
/// [`FakeHub::branch_merges`] lists it.
#[cfg_attr(feature = "fake-state", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeBranchMerge {
    pub base: String,
    pub head: String,
    /// The head SHA that was merged.
    pub head_sha: String,
    /// The login whose handle merged.
    pub by: String,
}

/// A merge the hub performed, as [`FakeHub::merges`] lists it.
#[cfg_attr(feature = "fake-state", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FakeMerge {
    pub pr: u64,
    pub method: MergeMethod,
    /// The head SHA that was merged (the expected head the caller passed).
    pub head: String,
    /// The login whose handle merged.
    pub by: String,
}

#[cfg_attr(feature = "fake-state", derive(serde::Serialize, serde::Deserialize))]
#[derive(Debug, Default)]
struct World {
    clock: i64,
    next_number: u64,
    next_id: u64,
    issues: BTreeMap<u64, IssueRec>,
    comments: Vec<CommentRec>,
    labels: BTreeMap<String, LabelSpec>,
    milestones: BTreeMap<u64, Milestone>,
    blockers: BTreeMap<u64, BTreeSet<u64>>,
    children: BTreeMap<u64, Vec<u64>>,
    branches: BTreeMap<String, Branch>,
    statuses: BTreeMap<String, Vec<CheckStatus>>,
    reviews: Vec<(u64, Review)>,
    merges: Vec<FakeMerge>,
    faults: VecDeque<FakeFault>,
    permissions: BTreeMap<String, Permission>,
    /// 5xx statuses the next `permission` calls fail with.
    permission_faults: VecDeque<u16>,
    /// Branch protection by pattern ([`Forge::protection_apply`]).
    #[cfg_attr(feature = "fake-state", serde(default))]
    protections: BTreeMap<String, BranchProtection>,
    /// "Enable issue dependencies" is off ([`FakeHub::set_issue_dependencies`]).
    #[cfg_attr(feature = "fake-state", serde(default))]
    dependencies_off: bool,
    /// Every commit, by SHA.
    #[cfg_attr(feature = "fake-state", serde(default))]
    commits: BTreeMap<String, FakeCommit>,
    /// Branch merges ([`Forge::branch_merge`]).
    #[cfg_attr(feature = "fake-state", serde(default))]
    branch_merges: Vec<FakeBranchMerge>,
}

impl World {
    fn tick(&mut self) -> i64 {
        self.clock += 1;
        self.clock
    }

    fn id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn sha(&mut self) -> String {
        let n = self.id();
        hex(&Sha256::digest(format!("fake commit {n}").as_bytes()))[..40].to_string()
    }

    /// Records a commit and returns its SHA.
    fn commit(
        &mut self,
        parents: Vec<String>,
        files: BTreeMap<String, String>,
        changed: BTreeSet<String>,
    ) -> String {
        let sha = self.sha();
        self.commits.insert(
            sha.clone(),
            FakeCommit {
                parents,
                changed,
                files,
            },
        );
        sha
    }

    /// A branch's head SHA, or `rev` itself when it is a known commit.
    fn resolve(&self, rev: &str) -> Option<String> {
        match self.branches.get(rev) {
            Some(b) => Some(b.sha.clone()),
            None => self.commits.contains_key(rev).then(|| rev.to_string()),
        }
    }

    /// `sha` and every commit it descends from.
    fn ancestors(&self, sha: &str) -> BTreeSet<String> {
        let mut seen = BTreeSet::new();
        let mut todo = vec![sha.to_string()];
        while let Some(c) = todo.pop() {
            if !seen.insert(c.clone()) {
                continue;
            }
            if let Some(commit) = self.commits.get(&c) {
                todo.extend(commit.parents.iter().cloned());
            }
        }
        seen
    }

    /// The commits reachable from `head` and not from `base`, and the files
    /// they change.
    fn ahead(&self, base: &str, head: &str) -> (usize, BTreeSet<String>) {
        let theirs = self.ancestors(base);
        let ahead: Vec<String> = self
            .ancestors(head)
            .into_iter()
            .filter(|c| !theirs.contains(c))
            .collect();
        let files = ahead
            .iter()
            .filter_map(|c| self.commits.get(c))
            .flat_map(|c| c.changed.iter().cloned())
            .collect();
        (ahead.len(), files)
    }

    /// The files on commit `sha`: its recorded snapshot, or a branch's at
    /// that SHA.
    fn files_at(&self, sha: &str) -> BTreeMap<String, String> {
        match self.commits.get(sha) {
            Some(c) => c.files.clone(),
            None => self
                .branches
                .values()
                .find(|b| b.sha == sha)
                .map(|b| b.files.clone())
                .unwrap_or_default(),
        }
    }

    /// Moves `branch` to a new commit on top of it with `files`, `changed`
    /// against its head. Returns the SHA.
    fn advance(
        &mut self,
        branch: &str,
        files: BTreeMap<String, String>,
        changed: BTreeSet<String>,
    ) -> String {
        let parent = self
            .branches
            .get(branch)
            .map(|b| b.sha.clone())
            .filter(|s| !s.is_empty());
        let sha = self.commit(parent.into_iter().collect(), files.clone(), changed);
        if let Some(b) = self.branches.get_mut(branch) {
            b.sha = sha.clone();
            b.files = files;
        }
        sha
    }

    fn issue(&self, n: u64) -> Result<&IssueRec> {
        match self.issues.get(&n) {
            Some(rec) if rec.pr.is_none() => Ok(rec),
            _ => Err(ForgeError::not_found(format!("issue #{n}"))),
        }
    }

    fn issue_mut(&mut self, n: u64) -> Result<&mut IssueRec> {
        match self.issues.get_mut(&n) {
            Some(rec) if rec.pr.is_none() => Ok(rec),
            _ => Err(ForgeError::not_found(format!("issue #{n}"))),
        }
    }

    fn pr(&self, n: u64) -> Result<(&IssueRec, &PrRec)> {
        match self.issues.get(&n) {
            Some(rec) => match &rec.pr {
                Some(pr) => Ok((rec, pr)),
                None => Err(ForgeError::not_found(format!("pull request #{n}"))),
            },
            None => Err(ForgeError::not_found(format!("pull request #{n}"))),
        }
    }

    fn head_sha(&self, pr: &PrRec) -> String {
        pr.frozen_head.clone().unwrap_or_else(|| {
            self.branches
                .get(&pr.head_ref)
                .map(|b| b.sha.clone())
                .unwrap_or_default()
        })
    }

    fn check_labels(&self, names: &[&str]) -> Result<()> {
        for name in names {
            if !self.labels.contains_key(*name) {
                return Err(ForgeError::Rejected {
                    status: 422,
                    message: format!("label `{name}` does not exist"),
                });
            }
        }
        Ok(())
    }

    fn to_issue(&self, n: u64, rec: &IssueRec) -> Issue {
        Issue {
            number: n,
            title: rec.title.clone(),
            body: rec.body.clone(),
            state: rec.state,
            labels: rec.labels.iter().cloned().collect(),
            milestone: rec.milestone.and_then(|m| {
                self.milestones.get(&m).map(|ms| MilestoneInfo {
                    number: m,
                    title: ms.title.clone(),
                })
            }),
            author: rec.author.clone(),
        }
    }

    fn to_pr(&self, n: u64, rec: &IssueRec, pr: &PrRec) -> Pr {
        Pr {
            number: n,
            title: rec.title.clone(),
            body: rec.body.clone(),
            state: if pr.merged {
                PrState::Merged
            } else if rec.state == IssueState::Closed {
                PrState::Closed
            } else {
                PrState::Open
            },
            head_ref: pr.head_ref.clone(),
            head_sha: self.head_sha(pr),
            base: pr.base.clone(),
            mergeable: if pr.merged || rec.state != IssueState::Open {
                Some(false)
            } else {
                pr.mergeable.unwrap_or(Some(true))
            },
            author: rec.author.clone(),
        }
    }

    fn milestone_number(&self, m: &MilestoneRef) -> Result<u64> {
        match m {
            MilestoneRef::Number(n) if self.milestones.contains_key(n) => Ok(*n),
            MilestoneRef::Title(t) => self
                .milestones
                .iter()
                .find(|(_, ms)| &ms.title == t)
                .map(|(n, _)| *n)
                .ok_or_else(|| ForgeError::not_found(format!("milestone `{t}`"))),
            MilestoneRef::Number(n) => Err(ForgeError::not_found(format!("milestone {n}"))),
        }
    }
}

/// One fake forge with one repository. Cloning shares it.
#[derive(Debug, Clone)]
pub struct FakeHub {
    world: Arc<Mutex<World>>,
    capabilities: Capabilities,
    default_branch: String,
    /// The JSON file the world lives in, when it is shared across
    /// processes (feature `fake-state`).
    #[cfg(feature = "fake-state")]
    state: Option<Arc<state::StateFile>>,
}

/// The hub's world, locked. With a state file it was read from the file
/// under an exclusive lock, and is written back (if changed) when the
/// guard drops, before the file lock is released.
struct WorldGuard<'a> {
    world: MutexGuard<'a, World>,
    #[cfg(feature = "fake-state")]
    file: Option<(&'a state::StateFile, std::fs::File)>,
    #[cfg(feature = "fake-state")]
    dirty: bool,
}

impl std::ops::Deref for WorldGuard<'_> {
    type Target = World;
    fn deref(&self) -> &World {
        &self.world
    }
}

impl std::ops::DerefMut for WorldGuard<'_> {
    fn deref_mut(&mut self) -> &mut World {
        #[cfg(feature = "fake-state")]
        {
            self.dirty = true;
        }
        &mut self.world
    }
}

#[cfg(feature = "fake-state")]
impl Drop for WorldGuard<'_> {
    fn drop(&mut self) {
        if let Some((state, _lock)) = &self.file
            && self.dirty
            && let Err(err) = state.save(&self.world)
            && !std::thread::panicking()
        {
            panic!("fake forge state {}: {err}", state.path.display());
        }
        // `_lock` (the locked file) closes after this, releasing the lock.
    }
}

impl Default for FakeHub {
    fn default() -> Self {
        Self::new()
    }
}

/// The fake clock's zero: 2026-01-01T00:00:00Z.
const EPOCH: i64 = 1_767_225_600;

fn timestamp(tick: i64) -> Timestamp {
    Timestamp::from_unix_timestamp(EPOCH + tick).expect("in range")
}

impl FakeHub {
    /// A forge with Gitea-like capabilities (native review states) and
    /// native sub-issues, and a `main` branch.
    pub fn new() -> Self {
        Self::with_capabilities(Capabilities {
            native_review_state: true,
            native_sub_issues: true,
        })
    }

    /// A forge reporting `capabilities`. With `native_review_state` false,
    /// every review is stored as `Comment`, as on GitHub.
    pub fn with_capabilities(capabilities: Capabilities) -> Self {
        let hub = FakeHub {
            world: Arc::default(),
            capabilities,
            default_branch: "main".into(),
            #[cfg(feature = "fake-state")]
            state: None,
        };
        {
            let mut w = hub.lock();
            let sha = w.commit(Vec::new(), BTreeMap::new(), BTreeSet::new());
            w.branches.insert(
                "main".into(),
                Branch {
                    root: sha.clone(),
                    sha,
                    changed: BTreeMap::new(),
                    files: BTreeMap::new(),
                },
            );
        }
        hub
    }

    /// A handle acting as `login`.
    pub fn login(&self, login: &str) -> FakeForge {
        FakeForge {
            hub: self.clone(),
            login: login.to_string(),
            policy: RetryPolicy::instant(),
        }
    }

    /// The default branch, `main`.
    pub fn default_branch(&self) -> &str {
        &self.default_branch
    }

    /// Creates an open milestone and returns its number.
    pub fn create_milestone(&self, title: &str, description: &str) -> u64 {
        let mut w = self.lock();
        let n = w.milestones.len() as u64 + 1;
        w.milestones.insert(
            n,
            Milestone {
                number: n,
                title: title.to_string(),
                description: description.to_string(),
                state: IssueState::Open,
            },
        );
        n
    }

    /// Creates `branch` one commit ahead of `base`, changing `path` to a file
    /// of `lines` lines. Returns the new head SHA.
    pub fn branch_with_commit(
        &self,
        branch: &str,
        base: &str,
        path: &str,
        lines: u64,
    ) -> Result<String> {
        let mut w = self.lock();
        let Some((base_files, root, base_sha)) = w
            .branches
            .get(base)
            .map(|b| (b.files.clone(), b.root.clone(), b.sha.clone()))
        else {
            return Err(ForgeError::not_found(format!("branch `{base}`")));
        };
        if w.branches.contains_key(branch) {
            return Err(ForgeError::Rejected {
                status: 422,
                message: format!("branch `{branch}` exists"),
            });
        }
        let mut changed = BTreeMap::new();
        changed.insert(path.to_string(), lines);
        let mut files = base_files;
        files.insert(
            path.to_string(),
            (1..=lines).map(|i| format!("line {i}\n")).collect(),
        );
        let sha = w.commit(
            vec![base_sha],
            files.clone(),
            BTreeSet::from([path.to_string()]),
        );
        w.branches.insert(
            branch.to_string(),
            Branch {
                sha: sha.clone(),
                changed,
                files,
                root,
            },
        );
        Ok(sha)
    }

    /// Commits `path` with `text` to `branch` (a push that writes one file,
    /// e.g. `.devlore/config.yaml` on `main`), returning the new head SHA.
    /// Any branch's PR head moves with it. On a branch other than the
    /// default one the file also counts as changed, so inline comments may
    /// point at its lines.
    pub fn put_file(&self, branch: &str, path: &str, text: &str) -> Result<String> {
        let mut w = self.lock();
        if !w.branches.contains_key(branch) {
            return Err(ForgeError::not_found(format!("branch `{branch}`")));
        }
        let default = branch == self.default_branch;
        let mut files = w.branches[branch].files.clone();
        files.insert(path.to_string(), text.to_string());
        let sha = w.advance(branch, files, BTreeSet::from([path.to_string()]));
        let b = w.branches.get_mut(branch).expect("checked above");
        if !default {
            b.changed
                .insert(path.to_string(), text.lines().count().max(1) as u64);
        }
        Ok(sha)
    }

    /// The bytes of `path` on `branch`, whatever they are (tests).
    pub fn file_bytes(&self, branch: &str, path: &str) -> Option<Vec<u8>> {
        let w = self.lock();
        w.branches
            .get(branch)
            .and_then(|b| b.files.get(path))
            .map(|s| load(s))
    }

    /// Deletes `path` from `branch` (a commit), returning the new head SHA.
    /// Deleting a missing file is `NotFound`.
    pub fn delete_file(&self, branch: &str, path: &str) -> Result<String> {
        let mut w = self.lock();
        let b = w
            .branches
            .get_mut(branch)
            .ok_or_else(|| ForgeError::not_found(format!("branch `{branch}`")))?;
        let mut files = b.files.clone();
        if files.remove(path).is_none() {
            return Err(ForgeError::not_found(format!("`{path}` on `{branch}`")));
        }
        b.changed.remove(path);
        Ok(w.advance(branch, files, BTreeSet::from([path.to_string()])))
    }

    /// Sets what `pr_get` reports as PR `n`'s `mergeable` while it is open:
    /// `Some(false)` for a conflict (and `merge` then fails with
    /// `NotMergeable`), `None` for "still computing". Merged and closed PRs
    /// always read `Some(false)`.
    pub fn set_mergeable(&self, n: u64, mergeable: Option<bool>) -> Result<()> {
        let mut w = self.lock();
        w.pr(n)?;
        if let Some(pr) = w.issues.get_mut(&n).and_then(|rec| rec.pr.as_mut()) {
            pr.mergeable = Some(mergeable);
        }
        Ok(())
    }

    /// Every merge the hub performed, oldest first. A merge refused (head
    /// moved, not mergeable) isn't listed.
    pub fn merges(&self) -> Vec<FakeMerge> {
        self.lock().merges.clone()
    }

    /// Adds a commit to `branch` (a push), returning the new head SHA.
    pub fn push_commit(&self, branch: &str) -> Result<String> {
        let mut w = self.lock();
        let files = w
            .branches
            .get(branch)
            .ok_or_else(|| ForgeError::not_found(format!("branch `{branch}`")))?
            .files
            .clone();
        Ok(w.advance(branch, files, BTreeSet::new()))
    }

    /// A `git merge` of `from` into `branch` pushed to the forge, as a
    /// developer does in `update` mode: one merge commit whose parents are
    /// both heads, with `files` (path, text) as the merge left them on top
    /// of `branch`'s files. Returns the new head SHA.
    pub fn push_merge(
        &self,
        branch: &str,
        from: &str,
        files: &[(String, String)],
    ) -> Result<String> {
        let mut w = self.lock();
        let ours = w
            .branches
            .get(branch)
            .ok_or_else(|| ForgeError::not_found(format!("branch `{branch}`")))?
            .clone();
        let theirs = w
            .resolve(from)
            .ok_or_else(|| ForgeError::not_found(format!("`{from}`")))?;
        let (_, theirs_changed) = w.ahead(&ours.sha, &theirs);
        let their_files = w.files_at(&theirs);
        let mut merged = ours.files.clone();
        for path in &theirs_changed {
            match their_files.get(path) {
                Some(text) => merged.insert(path.clone(), text.clone()),
                None => merged.remove(path),
            };
        }
        let mut changed = theirs_changed;
        for (path, text) in files {
            merged.insert(path.clone(), text.clone());
            changed.insert(path.clone());
        }
        let sha = w.commit(vec![ours.sha, theirs], merged.clone(), changed.clone());
        let b = w.branches.get_mut(branch).expect("read above");
        b.sha = sha.clone();
        b.files = merged;
        for path in changed {
            let lines = b.files.get(&path).map_or(1, |t| t.lines().count().max(1)) as u64;
            b.changed.insert(path, lines);
        }
        Ok(sha)
    }

    /// Moves `branch` to a commit named `sha` on top of its head, with the
    /// same files: a push whose SHA a test chose (a real git commit's, so a
    /// local checkout can check the forge's head out). Any PR on the branch
    /// moves with it.
    pub fn set_head(&self, branch: &str, sha: &str) -> Result<()> {
        let mut w = self.lock();
        let b = w
            .branches
            .get(branch)
            .cloned()
            .ok_or_else(|| ForgeError::not_found(format!("branch `{branch}`")))?;
        w.commits.insert(
            sha.to_string(),
            FakeCommit {
                parents: vec![b.sha.clone()],
                changed: BTreeSet::new(),
                files: b.files.clone(),
            },
        );
        w.branches.get_mut(branch).expect("read above").sha = sha.to_string();
        Ok(())
    }

    /// Every branch merge the hub performed ([`Forge::branch_merge`]),
    /// oldest first.
    pub fn branch_merges(&self) -> Vec<FakeBranchMerge> {
        self.lock().branch_merges.clone()
    }

    /// A `git push` of `branch` whose commits leave `files` (path, text) as
    /// they are on the branch: one new head SHA. A branch the hub doesn't
    /// have yet is created from `base`'s files, as pushing a new branch
    /// does. Each file counts as changed, so inline comments may point at
    /// any of its lines. Returns the new head SHA.
    pub fn push(&self, branch: &str, base: &str, files: &[(String, String)]) -> Result<String> {
        let mut w = self.lock();
        if branch == self.default_branch {
            return Err(ForgeError::Rejected {
                status: 403,
                message: format!("pushing to the default branch `{branch}` is not allowed"),
            });
        }
        if !w.branches.contains_key(branch) {
            let Some((base_files, root, base_sha)) = w
                .branches
                .get(base)
                .map(|b| (b.files.clone(), b.root.clone(), b.sha.clone()))
            else {
                return Err(ForgeError::not_found(format!("branch `{base}`")));
            };
            w.branches.insert(
                branch.to_string(),
                Branch {
                    sha: base_sha,
                    changed: BTreeMap::new(),
                    files: base_files,
                    root,
                },
            );
        }
        let mut all = w.branches[branch].files.clone();
        let mut changed = BTreeSet::new();
        for (path, text) in files {
            all.insert(path.clone(), text.clone());
            changed.insert(path.clone());
        }
        let sha = w.advance(branch, all, changed);
        let b = w.branches.get_mut(branch).expect("present above");
        for (path, text) in files {
            b.changed
                .insert(path.clone(), text.lines().count().max(1) as u64);
        }
        Ok(sha)
    }

    /// Sets the CI status `name` on `sha`, replacing an earlier one.
    pub fn set_status(&self, sha: &str, name: &str, state: CheckState) {
        let mut w = self.lock();
        let list = w.statuses.entry(sha.to_string()).or_default();
        list.retain(|s| s.name != name);
        list.push(CheckStatus {
            name: name.to_string(),
            state,
        });
    }

    /// Edits a comment as `login`, as a human would in the forge's UI.
    /// Only its author may.
    pub fn edit_comment(&self, login: &str, id: u64, body: &str) -> Result<()> {
        let mut w = self.lock();
        let now = w.tick();
        let c = w
            .comments
            .iter_mut()
            .find(|c| c.id == id)
            .ok_or_else(|| ForgeError::not_found(format!("comment {id}")))?;
        if c.author != login {
            return Err(ForgeError::Forbidden {
                message: format!("{login} can't edit {}'s comment", c.author),
            });
        }
        c.body = body.to_string();
        c.updated = now;
        Ok(())
    }

    /// Sets `login`'s permission on the repository. A login never set is
    /// [`Permission::None`]. Logins match case-insensitively, as on GitHub
    /// and Gitea.
    pub fn set_permission(&self, login: &str, permission: Permission) {
        self.lock()
            .permissions
            .insert(login.to_lowercase(), permission);
    }

    /// Whether branches `a` and `b` share history (both exist and grew from
    /// one first commit). An orphan branch shares none.
    pub fn shares_history(&self, a: &str, b: &str) -> bool {
        let w = self.lock();
        match (w.branches.get(a), w.branches.get(b)) {
            (Some(a), Some(b)) => a.root == b.root,
            _ => false,
        }
    }

    /// Turns the repository's issue dependencies on or off (Gitea's
    /// "Enable issue dependencies"); [`Forge::repo_info`] reports it. On by
    /// default.
    pub fn set_issue_dependencies(&self, enabled: bool) {
        self.lock().dependencies_off = !enabled;
    }

    /// Sets the protection on `protection.pattern` directly, as an admin
    /// would in the forge's settings (to test what `forge protect` finds).
    pub fn set_protection(&self, protection: BranchProtection) {
        self.lock()
            .protections
            .insert(protection.pattern.clone(), protection);
    }

    /// Makes the next `permission` call (by any login) fail with a
    /// [`ForgeError::Server`] of `status`, as a forge's 5xx would.
    pub fn fail_next_permission(&self, status: u16) {
        self.lock().permission_faults.push_back(status);
    }

    /// Whether `login` may change protection: admin permission, as on
    /// both forges.
    fn can_administer(&self, login: &str) -> bool {
        self.lock().permissions.get(&login.to_lowercase()) == Some(&Permission::Admin)
    }

    /// Queues a fault for the next `comment_create` (by any login).
    pub fn inject(&self, fault: FakeFault) {
        self.lock().faults.push_back(fault);
    }

    /// Faults queued but not yet hit.
    pub fn pending_faults(&self) -> usize {
        self.lock().faults.len()
    }

    /// The world, locked: across threads always, and across processes too
    /// when the hub has a state file (then it is read from the file now and
    /// written back when the guard drops).
    fn lock(&self) -> WorldGuard<'_> {
        #[allow(unused_mut)]
        let mut world = self.world.lock().unwrap_or_else(|e| e.into_inner());
        #[cfg(feature = "fake-state")]
        let file = self.state.as_deref().map(|state| {
            let locked = state
                .acquire()
                .unwrap_or_else(|err| panic!("fake forge state {}: {err}", state.path.display()));
            *world = state
                .load()
                .unwrap_or_else(|err| panic!("fake forge state {}: {err}", state.path.display()));
            (state, locked)
        });
        WorldGuard {
            world,
            #[cfg(feature = "fake-state")]
            file,
            #[cfg(feature = "fake-state")]
            dirty: false,
        }
    }
}

/// A hub whose world lives in a JSON file (feature `fake-state`), so
/// separate processes (the `devlore` binary run by a test, fake agents'
/// shell scripts) act on one forge. Every access takes an exclusive lock on
/// `<file>.lock`, reads the file, and writes it back (atomically, by
/// rename) if it changed, so concurrent writers never lose a write.
/// Test-only, like the rest of the fake.
#[cfg(feature = "fake-state")]
impl FakeHub {
    /// Saves this hub's world to `path` and returns a hub backed by that
    /// file. Clones of `self` made before this keep the in-memory world;
    /// use the returned hub (or [`FakeHub::open`]) from here on.
    pub fn with_state_file(self, path: impl Into<std::path::PathBuf>) -> std::io::Result<Self> {
        let state = state::StateFile {
            path: path.into(),
            capabilities: self.capabilities,
            default_branch: self.default_branch.clone(),
        };
        {
            let _locked = state.acquire()?;
            state.save(&self.lock())?;
        }
        Ok(FakeHub {
            state: Some(Arc::new(state)),
            ..self
        })
    }

    /// A hub backed by the state file at `path`, as
    /// [`FakeHub::with_state_file`] wrote it.
    pub fn open(path: impl Into<std::path::PathBuf>) -> std::io::Result<Self> {
        let path = path.into();
        let (capabilities, default_branch) = state::StateFile::header(&path)?;
        Ok(FakeHub {
            world: Arc::default(),
            capabilities,
            default_branch: default_branch.clone(),
            state: Some(Arc::new(state::StateFile {
                path,
                capabilities,
                default_branch,
            })),
        })
    }

    /// The state file, if the hub has one.
    pub fn state_file(&self) -> Option<&std::path::Path> {
        self.state.as_deref().map(|s| s.path.as_path())
    }
}

#[cfg(feature = "fake-state")]
mod state {
    use std::fs::{self, File, OpenOptions};
    use std::io;
    use std::path::{Path, PathBuf};

    use serde::{Deserialize, Serialize};

    use super::World;
    use crate::types::Capabilities;

    /// Where a hub's world lives, and the hub's fixed settings.
    #[derive(Debug)]
    pub(super) struct StateFile {
        pub path: PathBuf,
        pub capabilities: Capabilities,
        pub default_branch: String,
    }

    #[derive(Serialize)]
    struct Saved<'a> {
        capabilities: Capabilities,
        default_branch: &'a str,
        world: &'a World,
    }

    #[derive(Deserialize)]
    struct Loaded {
        capabilities: Capabilities,
        default_branch: String,
        #[serde(default)]
        world: World,
    }

    fn invalid(path: &Path, err: serde_json::Error) -> io::Error {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("{}: {err}", path.display()),
        )
    }

    impl StateFile {
        fn lock_path(&self) -> PathBuf {
            let mut name = self.path.clone().into_os_string();
            name.push(".lock");
            PathBuf::from(name)
        }

        /// Takes the exclusive lock (blocking). It is released when the
        /// returned file closes.
        pub fn acquire(&self) -> io::Result<File> {
            let file = OpenOptions::new()
                .create(true)
                .truncate(false)
                .write(true)
                .open(self.lock_path())?;
            fs4::FileExt::lock(&file)?;
            Ok(file)
        }

        fn read(path: &Path) -> io::Result<Loaded> {
            let text = fs::read_to_string(path)?;
            serde_json::from_str(&text).map_err(|e| invalid(path, e))
        }

        /// The capabilities and default branch saved in `path`.
        pub fn header(path: &Path) -> io::Result<(Capabilities, String)> {
            let loaded = Self::read(path)?;
            Ok((loaded.capabilities, loaded.default_branch))
        }

        /// Reads the world. Call with the lock held.
        pub fn load(&self) -> io::Result<World> {
            Ok(Self::read(&self.path)?.world)
        }

        /// Writes the world (to a temporary file, then renamed over the
        /// state file). Call with the lock held.
        pub fn save(&self, world: &World) -> io::Result<()> {
            let saved = Saved {
                capabilities: self.capabilities,
                default_branch: &self.default_branch,
                world,
            };
            let text = serde_json::to_string(&saved).map_err(|e| invalid(&self.path, e))?;
            let mut tmp = self.path.clone().into_os_string();
            tmp.push(".tmp");
            fs::write(&tmp, text)?;
            fs::rename(&tmp, &self.path)
        }
    }
}

/// A handle on a [`FakeHub`] acting as one login.
#[derive(Debug, Clone)]
pub struct FakeForge {
    hub: FakeHub,
    login: String,
    policy: RetryPolicy,
}

impl FakeForge {
    /// The hub this handle acts on.
    pub fn hub(&self) -> &FakeHub {
        &self.hub
    }

    /// The login this handle acts as.
    pub fn login(&self) -> &str {
        &self.login
    }

    fn lock(&self) -> WorldGuard<'_> {
        self.hub.lock()
    }

    /// One attempt at posting a comment, honouring a queued fault.
    fn post_comment(&self, n: u64, body: &str) -> Result<Comment> {
        let mut w = self.lock();
        if !w.issues.contains_key(&n) {
            return Err(ForgeError::not_found(format!("issue #{n}")));
        }
        let fault = w.faults.pop_front();
        if let Some(FakeFault::ServerErrorBeforeAccept(status)) = fault {
            return Err(ForgeError::Server {
                status,
                message: "injected failure".into(),
            });
        }
        let now = w.tick();
        let id = w.id();
        let rec = CommentRec {
            id,
            issue: n,
            author: self.login.clone(),
            body: body.to_string(),
            created: now,
            updated: now,
        };
        w.comments.push(rec.clone());
        if fault == Some(FakeFault::AcceptThenTimeout) {
            return Err(ForgeError::Network {
                kind: NetworkErrorKind::Timeout,
                message: "injected timeout after the comment was stored".into(),
            });
        }
        Ok(to_comment(&rec))
    }
}

fn to_comment(c: &CommentRec) -> Comment {
    Comment {
        id: c.id,
        author: c.author.clone(),
        body: c.body.clone(),
        created_at: timestamp(c.created),
        updated_at: timestamp(c.updated),
    }
}

/// How the fake keeps a file that isn't UTF-8 text: this prefix (which no
/// text file starts with) and the bytes in base64, so every file stays a
/// string in the state file and `file_get` refuses it as a real forge
/// does.
const BINARY: &str = "\u{0}devlore-fake-binary:";

/// A file's bytes as the fake keeps them.
fn store(bytes: &[u8]) -> String {
    use base64::Engine;
    match std::str::from_utf8(bytes) {
        Ok(text) if !text.starts_with(BINARY) => text.to_string(),
        _ => format!(
            "{BINARY}{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        ),
    }
}

/// A file's bytes from how the fake keeps them.
fn load(stored: &str) -> Vec<u8> {
    use base64::Engine;
    match stored.strip_prefix(BINARY) {
        Some(b64) => base64::engine::general_purpose::STANDARD
            .decode(b64)
            .unwrap_or_default(),
        None => stored.as_bytes().to_vec(),
    }
}

/// The fake's link for a file, every path segment percent-encoded.
fn fake_link(branch: &str, path: &str) -> String {
    let enc = |p: &str| {
        p.split('/')
            .map(|seg| {
                seg.bytes()
                    .map(|b| {
                        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~') {
                            (b as char).to_string()
                        } else {
                            format!("%{b:02X}")
                        }
                    })
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("/")
    };
    format!("fake://raw/{}/{}", enc(branch), enc(path))
}

impl Forge for FakeForge {
    fn capabilities(&self) -> Capabilities {
        self.hub.capabilities
    }

    fn whoami(&self) -> Result<User> {
        Ok(User {
            login: self.login.clone(),
        })
    }

    fn permission(&self, login: &str) -> Result<Permission> {
        let mut w = self.lock();
        if let Some(status) = w.permission_faults.pop_front() {
            return Err(ForgeError::Server {
                status,
                message: "injected failure".into(),
            });
        }
        Ok(w.permissions
            .get(&login.to_lowercase())
            .copied()
            .unwrap_or(Permission::None))
    }

    fn issue_get(&self, n: u64) -> Result<Issue> {
        let w = self.lock();
        let rec = w.issue(n)?;
        Ok(w.to_issue(n, rec))
    }

    fn issue_create(&self, new: &NewIssue) -> Result<Issue> {
        let mut w = self.lock();
        let labels: Vec<&str> = new.labels.iter().map(String::as_str).collect();
        w.check_labels(&labels)?;
        if let Some(m) = new.milestone {
            w.milestone_number(&MilestoneRef::Number(m))?;
        }
        w.tick();
        w.next_number += 1;
        let n = w.next_number;
        let rec = IssueRec {
            title: new.title.clone(),
            body: new.body.clone(),
            state: IssueState::Open,
            labels: new.labels.iter().cloned().collect(),
            milestone: new.milestone,
            author: self.login.clone(),
            pr: None,
        };
        w.issues.insert(n, rec.clone());
        Ok(w.to_issue(n, &rec))
    }

    fn issue_edit_body(&self, n: u64, body: &str) -> Result<()> {
        let mut w = self.lock();
        w.tick();
        w.issue_mut(n)?.body = body.to_string();
        Ok(())
    }

    fn issue_set_state(&self, n: u64, state: IssueState) -> Result<()> {
        let mut w = self.lock();
        w.tick();
        w.issue_mut(n)?.state = state;
        Ok(())
    }

    fn issue_labels(&self, n: u64, add: &[&str], remove: &[&str]) -> Result<()> {
        let mut w = self.lock();
        w.check_labels(add)?;
        w.tick();
        let rec = w.issue_mut(n)?;
        for name in add {
            rec.labels.insert(name.to_string());
        }
        for name in remove {
            rec.labels.remove(*name);
        }
        Ok(())
    }

    fn issue_list(&self, q: &IssueQuery) -> Result<Vec<Issue>> {
        let w = self.lock();
        Ok(w.issues
            .iter()
            .filter(|(_, rec)| rec.pr.is_none())
            .filter(|(_, rec)| q.state.is_none_or(|s| rec.state == s))
            .filter(|(_, rec)| q.labels.iter().all(|l| rec.labels.contains(l)))
            .filter(|(_, rec)| q.milestone.is_none_or(|m| rec.milestone == Some(m)))
            .map(|(n, rec)| w.to_issue(*n, rec))
            .collect())
    }

    fn comments(&self, n: u64) -> Result<Vec<Comment>> {
        let w = self.lock();
        if !w.issues.contains_key(&n) {
            return Err(ForgeError::not_found(format!("issue #{n}")));
        }
        Ok(w.comments
            .iter()
            .filter(|c| c.issue == n)
            .map(to_comment)
            .collect())
    }

    fn comment_create(&self, n: u64, comment: &NewComment) -> Result<Comment> {
        let body = comment.render();
        idempotent::create_once(
            &self.policy,
            comment.event_id(),
            || self.post_comment(n, &body),
            |id| Ok(idempotent::find_by_event_id(self.comments(n)?, id)),
        )
    }

    fn blockers(&self, n: u64) -> Result<Vec<u64>> {
        let w = self.lock();
        w.issue(n)?;
        Ok(w.blockers
            .get(&n)
            .map(|b| b.iter().copied().collect())
            .unwrap_or_default())
    }

    fn add_blocker(&self, n: u64, blocker: u64) -> Result<()> {
        let mut w = self.lock();
        w.issue(n)?;
        w.issue(blocker)?;
        if n == blocker {
            return Err(ForgeError::invalid("an issue can't block itself"));
        }
        w.tick();
        w.blockers.entry(n).or_default().insert(blocker);
        Ok(())
    }

    fn remove_blocker(&self, n: u64, blocker: u64) -> Result<()> {
        let mut w = self.lock();
        w.issue(n)?;
        w.tick();
        if let Some(b) = w.blockers.get_mut(&n) {
            b.remove(&blocker);
        }
        Ok(())
    }

    fn children(&self, parent: u64) -> Result<Vec<u64>> {
        let w = self.lock();
        w.issue(parent)?;
        Ok(w.children.get(&parent).cloned().unwrap_or_default())
    }

    fn add_child(&self, parent: u64, child: u64) -> Result<()> {
        let mut w = self.lock();
        w.issue(parent)?;
        w.issue(child)?;
        if parent == child {
            return Err(ForgeError::invalid("an issue can't be its own child"));
        }
        w.tick();
        let list = w.children.entry(parent).or_default();
        if !list.contains(&child) {
            list.push(child);
        }
        Ok(())
    }

    fn milestone_get(&self, m: &MilestoneRef) -> Result<Milestone> {
        let w = self.lock();
        let n = w.milestone_number(m)?;
        Ok(w.milestones[&n].clone())
    }

    fn milestone_edit(&self, m: &MilestoneRef, description: &str) -> Result<()> {
        let mut w = self.lock();
        let n = w.milestone_number(m)?;
        w.tick();
        if let Some(ms) = w.milestones.get_mut(&n) {
            ms.description = description.to_string();
        }
        Ok(())
    }

    fn milestone_list(&self) -> Result<Vec<Milestone>> {
        Ok(self.lock().milestones.values().cloned().collect())
    }

    fn pr_get(&self, n: u64) -> Result<Pr> {
        let w = self.lock();
        let (rec, pr) = w.pr(n)?;
        Ok(w.to_pr(n, rec, pr))
    }

    fn pr_list(&self, q: &PrQuery) -> Result<Vec<Pr>> {
        let w = self.lock();
        Ok(w.issues
            .iter()
            .filter_map(|(n, rec)| rec.pr.as_ref().map(|pr| w.to_pr(*n, rec, pr)))
            .filter(|p| q.head.as_ref().is_none_or(|h| *h == p.head_ref))
            .filter(|p| q.base.as_ref().is_none_or(|b| *b == p.base))
            .filter(|p| !q.open_only || p.state == PrState::Open)
            .collect())
    }

    fn pr_files(&self, n: u64) -> Result<Vec<String>> {
        let w = self.lock();
        let (_, pr) = w.pr(n)?;
        let head = w.head_sha(pr);
        let base = w.resolve(&pr.base).unwrap_or_default();
        Ok(w.ahead(&base, &head).1.into_iter().collect())
    }

    fn pr_create(&self, new: &NewPr) -> Result<Pr> {
        let mut w = self.lock();
        for branch in [&new.head, &new.base] {
            if !w.branches.contains_key(branch) {
                return Err(ForgeError::Rejected {
                    status: 422,
                    message: format!("branch `{branch}` does not exist"),
                });
            }
        }
        if new.head == new.base {
            return Err(ForgeError::Rejected {
                status: 422,
                message: "head and base are the same branch".into(),
            });
        }
        w.tick();
        w.next_number += 1;
        let n = w.next_number;
        let rec = IssueRec {
            title: new.title.clone(),
            body: new.body.clone(),
            state: IssueState::Open,
            labels: BTreeSet::new(),
            milestone: None,
            author: self.login.clone(),
            pr: Some(PrRec {
                head_ref: new.head.clone(),
                frozen_head: None,
                base: new.base.clone(),
                merged: false,
                mergeable: None,
            }),
        };
        w.issues.insert(n, rec);
        let (rec, pr) = w.pr(n)?;
        Ok(w.to_pr(n, rec, pr))
    }

    fn pr_edit_body(&self, n: u64, body: &str) -> Result<()> {
        let mut w = self.lock();
        w.pr(n)?;
        w.tick();
        if let Some(rec) = w.issues.get_mut(&n) {
            rec.body = body.to_string();
        }
        Ok(())
    }

    fn reviews(&self, n: u64) -> Result<Vec<Review>> {
        let w = self.lock();
        w.pr(n)?;
        Ok(w.reviews
            .iter()
            .filter(|(pr, _)| *pr == n)
            .map(|(_, r)| r.clone())
            .collect())
    }

    fn review_submit(&self, n: u64, review: &NewReview) -> Result<Review> {
        let mut w = self.lock();
        let (_, pr) = w.pr(n)?;
        let head = w.head_sha(pr);
        let changed = w
            .branches
            .get(&pr.head_ref)
            .map(|b| b.changed.clone())
            .unwrap_or_default();
        for c in &review.comments {
            match changed.get(&c.path) {
                Some(lines) if c.line >= 1 && c.line <= *lines => {}
                _ => {
                    return Err(ForgeError::Rejected {
                        status: 422,
                        message: format!("{}:{} is not a line in the diff", c.path, c.line),
                    });
                }
            }
        }
        w.tick();
        let id = w.id();
        let mut comments = Vec::new();
        for c in &review.comments {
            let cid = w.id();
            comments.push(ReviewComment {
                id: cid,
                author: self.login.clone(),
                path: c.path.clone(),
                line: c.line,
                body: c.body.clone(),
            });
        }
        let state = if self.hub.capabilities.native_review_state {
            review.state
        } else {
            ReviewState::Comment
        };
        let stored = Review {
            id,
            author: self.login.clone(),
            state,
            body: review.body.render(),
            commit_sha: Some(head),
            comments,
        };
        w.reviews.push((n, stored.clone()));
        Ok(stored)
    }

    fn review_reply(&self, n: u64, comment_id: u64, reply: &NewComment) -> Result<ReviewComment> {
        let mut w = self.lock();
        w.pr(n)?;
        let (path, line) = w
            .reviews
            .iter()
            .filter(|(pr, _)| *pr == n)
            .flat_map(|(_, r)| r.comments.iter())
            .find(|c| c.id == comment_id)
            .map(|c| (c.path.clone(), c.line))
            .ok_or_else(|| ForgeError::not_found(format!("review comment {comment_id}")))?;
        w.tick();
        let id = w.id();
        let created = ReviewComment {
            id,
            author: self.login.clone(),
            path,
            line,
            body: reply.render(),
        };
        // A reply is filed as a one-comment review, as GitHub shows it.
        let review_id = w.id();
        w.reviews.push((
            n,
            Review {
                id: review_id,
                author: self.login.clone(),
                state: ReviewState::Comment,
                body: String::new(),
                commit_sha: None,
                comments: vec![created.clone()],
            },
        ));
        Ok(created)
    }

    fn statuses(&self, sha: &str) -> Result<Vec<CheckStatus>> {
        Ok(self.lock().statuses.get(sha).cloned().unwrap_or_default())
    }

    fn merge(&self, n: u64, method: MergeMethod, expected_head: &str) -> Result<MergeResult> {
        let mut w = self.lock();
        let (rec, pr) = w.pr(n)?;
        if pr.merged || rec.state == IssueState::Closed {
            return Err(ForgeError::NotMergeable {
                message: format!("pull request #{n} is not open"),
            });
        }
        let actual = w.head_sha(pr);
        if actual != expected_head {
            return Err(ForgeError::HeadMoved {
                expected: expected_head.to_string(),
                actual,
            });
        }
        if pr.mergeable == Some(Some(false)) {
            return Err(ForgeError::NotMergeable {
                message: format!("pull request #{n} has conflicts"),
            });
        }
        let base = pr.base.clone();
        let head_files = w.files_at(&actual);
        let base_sha = w.branches.get(&base).map(|b| b.sha.clone());
        // What the head changed since the merge base lands on the base.
        let (_, changed) = base_sha
            .as_deref()
            .map(|b| w.ahead(b, &actual))
            .unwrap_or_default();
        w.tick();
        let mut files = w
            .branches
            .get(&base)
            .map(|b| b.files.clone())
            .unwrap_or_default();
        for path in &changed {
            match head_files.get(path) {
                Some(text) => files.insert(path.clone(), text.clone()),
                None => files.remove(path),
            };
        }
        let mut parents: Vec<String> = base_sha.into_iter().collect();
        if method == MergeMethod::Merge {
            parents.push(actual.clone());
        }
        let sha = w.commit(parents, files.clone(), changed);
        if let Some(b) = w.branches.get_mut(&base) {
            b.sha = sha.clone();
            b.files = files;
        }
        w.merges.push(FakeMerge {
            pr: n,
            method,
            head: actual.clone(),
            by: self.login.clone(),
        });
        if let Some(rec) = w.issues.get_mut(&n) {
            rec.state = IssueState::Closed;
            if let Some(pr) = rec.pr.as_mut() {
                pr.merged = true;
                pr.frozen_head = Some(actual);
            }
        }
        Ok(MergeResult { sha: Some(sha) })
    }

    fn file_get(&self, branch: &str, path: &str) -> Result<Option<String>> {
        // The same path rules as the real backends.
        crate::contents::request_path(branch, path, |s| s.to_string())?;
        let w = self.lock();
        let Some(b) = w.branches.get(branch) else {
            return Ok(None);
        };
        if let Some(stored) = b.files.get(path) {
            if stored.starts_with(BINARY) {
                return Err(ForgeError::decode(format!("`{path}` is not UTF-8 text")));
            }
            return Ok(Some(stored.clone()));
        }
        let dir = format!("{path}/");
        if b.files.keys().any(|f| f.starts_with(&dir)) {
            return Err(ForgeError::invalid(format!(
                "`{path}` is a directory, not a file"
            )));
        }
        Ok(None)
    }

    fn file_put(&self, branch: &str, path: &str, bytes: &[u8], message: &str) -> Result<FileUrl> {
        crate::contents::request_path(branch, path, |s| s.to_string())?;
        let _ = message;
        let commit = self.hub.put_file(branch, path, &store(bytes))?;
        Ok(FileUrl {
            url: fake_link(branch, path),
            commit,
        })
    }

    fn file_create(
        &self,
        branch: &str,
        path: &str,
        bytes: &[u8],
        message: &str,
    ) -> Result<Option<FileUrl>> {
        crate::contents::request_path(branch, path, |s| s.to_string())?;
        let _ = message;
        // Checked and written under one lock, as the forges do it.
        let mut w = self.lock();
        let b = w
            .branches
            .get(branch)
            .ok_or_else(|| ForgeError::not_found(format!("branch `{branch}`")))?;
        if b.files.contains_key(path) {
            return Ok(None);
        }
        let dir = format!("{path}/");
        if b.files.keys().any(|f| f.starts_with(&dir)) {
            return Err(ForgeError::invalid(format!(
                "`{path}` is a directory, not a file"
            )));
        }
        let mut files = b.files.clone();
        files.insert(path.to_string(), store(bytes));
        let commit = w.advance(branch, files, BTreeSet::from([path.to_string()]));
        Ok(Some(FileUrl {
            url: fake_link(branch, path),
            commit,
        }))
    }

    fn file_bytes(&self, branch: &str, path: &str) -> Result<Option<Vec<u8>>> {
        crate::contents::request_path(branch, path, |s| s.to_string())?;
        let w = self.lock();
        Ok(w.branches
            .get(branch)
            .and_then(|b| b.files.get(path))
            .map(|stored| load(stored)))
    }

    fn compare(&self, base: &str, head: &str) -> Result<Compare> {
        let w = self.lock();
        let b = w
            .resolve(base)
            .ok_or_else(|| ForgeError::not_found(format!("`{base}`")))?;
        let h = w
            .resolve(head)
            .ok_or_else(|| ForgeError::not_found(format!("`{head}`")))?;
        let (ahead_by, files) = w.ahead(&b, &h);
        Ok(Compare {
            ahead_by: ahead_by as u64,
            files: files.into_iter().collect(),
            truncated: false,
        })
    }

    fn branch_merge(
        &self,
        base: &str,
        head: &str,
        expected_head: &str,
        message: &str,
    ) -> Result<BranchMerge> {
        let _ = message;
        let mut w = self.lock();
        let base_branch = w
            .branches
            .get(base)
            .cloned()
            .ok_or_else(|| ForgeError::not_found(format!("branch `{base}`")))?;
        let actual = w
            .branches
            .get(head)
            .map(|b| b.sha.clone())
            .ok_or_else(|| ForgeError::not_found(format!("branch `{head}`")))?;
        if actual != expected_head {
            return Err(ForgeError::HeadMoved {
                expected: expected_head.to_string(),
                actual,
            });
        }
        let (ahead, theirs) = w.ahead(&base_branch.sha, &actual);
        if ahead == 0 {
            return Ok(BranchMerge::UpToDate);
        }
        let (_, ours) = w.ahead(&actual, &base_branch.sha);
        let their_files = w.files_at(&actual);
        // A file both sides changed since the merge base, to different
        // texts, is a conflict.
        let conflict = theirs
            .intersection(&ours)
            .any(|path| their_files.get(path) != base_branch.files.get(path));
        if conflict {
            return Ok(BranchMerge::Conflict);
        }
        let mut files = base_branch.files.clone();
        for path in &theirs {
            match their_files.get(path) {
                Some(text) => files.insert(path.clone(), text.clone()),
                None => files.remove(path),
            };
        }
        w.tick();
        let sha = w.commit(
            vec![base_branch.sha.clone(), actual.clone()],
            files.clone(),
            theirs,
        );
        let b = w.branches.get_mut(base).expect("read above");
        b.sha = sha.clone();
        b.files = files;
        w.branch_merges.push(FakeBranchMerge {
            base: base.to_string(),
            head: head.to_string(),
            head_sha: actual,
            by: self.login.clone(),
        });
        Ok(BranchMerge::Merged { sha })
    }

    fn repo_info(&self) -> Result<RepoInfo> {
        let w = self.lock();
        Ok(RepoInfo {
            default_branch: self.hub.default_branch.clone(),
            issue_dependencies: Some(!w.dependencies_off),
        })
    }

    fn branch_get(&self, name: &str) -> Result<Option<BranchInfo>> {
        Ok(self.lock().branches.get(name).map(|b| BranchInfo {
            name: name.to_string(),
            sha: b.sha.clone(),
        }))
    }

    fn branch_create(&self, name: &str, start: &BranchStart) -> Result<BranchInfo> {
        let mut w = self.lock();
        if name.is_empty() || name.starts_with('-') {
            return Err(ForgeError::invalid(format!(
                "`{name}` is not a branch name"
            )));
        }
        if w.branches.contains_key(name) {
            return Err(ForgeError::Rejected {
                status: 422,
                message: format!("branch `{name}` exists"),
            });
        }
        let branch = match start {
            BranchStart::From(base) => {
                let b = w
                    .branches
                    .get(base)
                    .ok_or_else(|| ForgeError::not_found(format!("branch `{base}`")))?;
                Branch {
                    sha: b.sha.clone(),
                    changed: BTreeMap::new(),
                    files: b.files.clone(),
                    root: b.root.clone(),
                }
            }
            BranchStart::Orphan { files, .. } => {
                let mut texts = BTreeMap::new();
                for (path, bytes) in files {
                    crate::contents::request_path(name, path, |s| s.to_string())?;
                    texts.insert(path.clone(), store(bytes));
                }
                let changed = texts.keys().cloned().collect();
                let sha = w.commit(Vec::new(), texts.clone(), changed);
                Branch {
                    root: sha.clone(),
                    sha,
                    changed: BTreeMap::new(),
                    files: texts,
                }
            }
        };
        let info = BranchInfo {
            name: name.to_string(),
            sha: branch.sha.clone(),
        };
        w.branches.insert(name.to_string(), branch);
        Ok(info)
    }

    fn protection_support(&self) -> ProtectionSupport {
        // A GitHub-like hub (no native review states) protects like
        // GitHub's rulesets; otherwise like Gitea.
        if !self.hub.capabilities.native_review_state {
            return ProtectionSupport {
                push_lists: false,
                merge_lists: false,
                approver_lists: false,
                last_push_approval: true,
                dismiss_stale: true,
                block_on_rejected: false,
                deletable_protected_branches: true,
            };
        }
        // Gitea-like: per-account lists, no last-push rule.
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
        Ok(self.lock().protections.get(pattern).cloned())
    }

    fn protection_overlaps(&self, pattern: &str) -> Result<Vec<String>> {
        if !self.hub.capabilities.native_review_state {
            // GitHub-like: rulesets stack.
            return Ok(Vec::new());
        }
        // Gitea-like: one rule per branch.
        Ok(self
            .lock()
            .protections
            .keys()
            .filter(|other| devlore_core::protect::gitea_rules_overlap(pattern, other))
            .cloned()
            .collect())
    }

    fn protection_apply(&self, rules: &[BranchProtection]) -> Result<()> {
        if !self.hub.can_administer(&self.login) {
            return Err(ForgeError::Forbidden {
                message: format!("{} is not a repository admin", self.login),
            });
        }
        let mut w = self.lock();
        for rule in rules {
            w.protections.insert(rule.pattern.clone(), rule.clone());
        }
        w.tick();
        Ok(())
    }

    fn labels(&self) -> Result<Vec<LabelSpec>> {
        Ok(self.lock().labels.values().cloned().collect())
    }

    fn labels_ensure(&self, labels: &[LabelSpec]) -> Result<LabelsEnsured> {
        let mut w = self.lock();
        let mut report = LabelsEnsured::default();
        for spec in labels {
            let spec = LabelSpec::new(spec.name.clone(), &spec.color, spec.description.clone());
            match w.labels.get(&spec.name) {
                None => report.created.push(spec.name.clone()),
                Some(existing) if *existing != spec => report.updated.push(spec.name.clone()),
                Some(_) => continue,
            }
            w.labels.insert(spec.name.clone(), spec);
        }
        if !report.is_unchanged() {
            w.tick();
        }
        Ok(report)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(feature = "fake-state")]
    #[test]
    fn hubs_on_one_state_file_share_writes() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("forge.json");
        let hub = FakeHub::with_capabilities(Capabilities {
            native_review_state: false,
            native_sub_issues: true,
        });
        hub.set_permission("david", Permission::Write);
        let hub = hub.with_state_file(&path).unwrap();
        assert_eq!(hub.state_file(), Some(path.as_path()));

        let other = FakeHub::open(&path).unwrap();
        assert_eq!(
            other.login("x").capabilities(),
            hub.login("x").capabilities()
        );
        assert_eq!(
            other.login("agent").permission("david").unwrap(),
            Permission::Write
        );
        let issue = hub
            .login("agent")
            .issue_create(&NewIssue {
                title: "t".into(),
                ..NewIssue::default()
            })
            .unwrap();
        assert_eq!(
            other.login("bot").issue_get(issue.number).unwrap().title,
            "t"
        );
        assert!(FakeHub::open(dir.path().join("missing.json")).is_err());
    }

    #[cfg(feature = "fake-state")]
    #[test]
    fn concurrent_writers_on_one_state_file_lose_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("forge.json");
        let hub = FakeHub::new().with_state_file(&path).unwrap();
        let n = hub
            .login("agent")
            .issue_create(&NewIssue::default())
            .unwrap()
            .number;
        let threads: Vec<_> = (0..4)
            .map(|t| {
                let path = path.clone();
                std::thread::spawn(move || {
                    // A hub of its own per thread: only the file lock
                    // keeps them apart, as between processes.
                    let forge = FakeHub::open(&path).unwrap().login("agent");
                    for i in 0..10 {
                        forge
                            .comment_create(n, &NewComment::plain(format!("{t}-{i}")))
                            .unwrap();
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        assert_eq!(hub.login("agent").comments(n).unwrap().len(), 40);
    }

    #[test]
    fn issues_and_prs_share_numbers_but_not_reads() {
        let hub = FakeHub::new();
        let agent = hub.login("agent");
        let issue = agent
            .issue_create(&NewIssue {
                title: "i".into(),
                ..NewIssue::default()
            })
            .unwrap();
        hub.branch_with_commit("b", "main", "f.txt", 3).unwrap();
        let pr = agent
            .pr_create(&NewPr {
                title: "p".into(),
                body: String::new(),
                head: "b".into(),
                base: "main".into(),
            })
            .unwrap();
        assert_eq!(pr.number, issue.number + 1);
        assert!(matches!(
            agent.issue_get(pr.number),
            Err(ForgeError::NotFound { .. })
        ));
        assert!(matches!(
            agent.pr_get(issue.number),
            Err(ForgeError::NotFound { .. })
        ));
        assert_eq!(agent.issue_list(&IssueQuery::default()).unwrap().len(), 1);
    }

    #[test]
    fn unknown_labels_and_milestones_are_rejected() {
        let agent = FakeHub::new().login("agent");
        let err = agent
            .issue_create(&NewIssue {
                labels: vec!["nope".into()],
                ..NewIssue::default()
            })
            .unwrap_err();
        assert!(matches!(err, ForgeError::Rejected { status: 422, .. }));
        let err = agent
            .issue_create(&NewIssue {
                milestone: Some(9),
                ..NewIssue::default()
            })
            .unwrap_err();
        assert!(matches!(err, ForgeError::NotFound { .. }));
    }

    #[test]
    fn a_pushed_head_moves_the_pr() {
        let hub = FakeHub::new();
        let agent = hub.login("agent");
        let first = hub.branch_with_commit("b", "main", "f", 2).unwrap();
        let pr = agent
            .pr_create(&NewPr {
                title: "p".into(),
                body: String::new(),
                head: "b".into(),
                base: "main".into(),
            })
            .unwrap();
        let second = hub.push_commit("b").unwrap();
        let err = agent
            .merge(pr.number, MergeMethod::Squash, &first)
            .unwrap_err();
        assert_eq!(
            err,
            ForgeError::HeadMoved {
                expected: first,
                actual: second.clone()
            }
        );
        agent
            .merge(pr.number, MergeMethod::Squash, &second)
            .unwrap();
        assert!(matches!(
            agent.merge(pr.number, MergeMethod::Squash, &second),
            Err(ForgeError::NotMergeable { .. })
        ));
    }

    fn open_pr(hub: &FakeHub, agent: &FakeForge, branch: &str) -> (u64, String) {
        let head = hub.branch_with_commit(branch, "main", "f.txt", 2).unwrap();
        let pr = agent
            .pr_create(&NewPr {
                title: "p".into(),
                body: String::new(),
                head: branch.into(),
                base: "main".into(),
            })
            .unwrap();
        (pr.number, head)
    }

    #[test]
    fn files_are_per_branch_and_merge_onto_the_base() {
        let hub = FakeHub::new();
        let agent = hub.login("agent");
        hub.put_file("main", ".devlore/config.yaml", "merger: human\n")
            .unwrap();
        let (n, _) = open_pr(&hub, &agent, "b");
        // The branch starts with main's files, then changes one.
        assert_eq!(
            agent
                .file_get("b", ".devlore/config.yaml")
                .unwrap()
                .as_deref(),
            Some("merger: human\n")
        );
        let head = hub
            .put_file("b", ".devlore/config.yaml", "merger: agent\n")
            .unwrap();
        assert_eq!(agent.pr_get(n).unwrap().head_sha, head);
        // The target branch still has its own text.
        assert_eq!(
            agent
                .file_get("main", ".devlore/config.yaml")
                .unwrap()
                .as_deref(),
            Some("merger: human\n")
        );
        assert_eq!(
            agent.file_get("b", "f.txt").unwrap().as_deref(),
            Some("line 1\nline 2\n")
        );
        assert_eq!(agent.file_get("main", "f.txt").unwrap(), None);
        assert_eq!(agent.file_get("nope", "f.txt").unwrap(), None);
        assert!(matches!(
            agent.file_get("main", ".devlore"),
            Err(ForgeError::Invalid { .. })
        ));
        assert!(matches!(
            agent.file_get("main", "/etc/passwd"),
            Err(ForgeError::Invalid { .. })
        ));
        agent.merge(n, MergeMethod::Merge, &head).unwrap();
        assert_eq!(
            agent
                .file_get("main", ".devlore/config.yaml")
                .unwrap()
                .as_deref(),
            Some("merger: agent\n")
        );
        hub.delete_file("main", "f.txt").unwrap();
        assert_eq!(agent.file_get("main", "f.txt").unwrap(), None);
        assert!(hub.delete_file("main", "f.txt").is_err());
    }

    #[test]
    fn a_push_creates_the_branch_from_its_base_then_moves_its_head() {
        let hub = FakeHub::new();
        let agent = hub.login("agent");
        hub.put_file("main", "README.md", "app\n").unwrap();
        let files = |text: &str| vec![("app/export.ts".to_string(), text.to_string())];
        let first = hub.push("b", "main", &files("a\nb\nc\n")).unwrap();
        assert_eq!(
            agent.file_get("b", "README.md").unwrap().as_deref(),
            Some("app\n")
        );
        let pr = agent
            .pr_create(&NewPr {
                title: "p".into(),
                body: String::new(),
                head: "b".into(),
                base: "main".into(),
            })
            .unwrap();
        assert_eq!(pr.head_sha, first);
        let second = hub.push("b", "main", &files("a\nb\nc\nd\n")).unwrap();
        assert_ne!(first, second);
        assert_eq!(agent.pr_get(pr.number).unwrap().head_sha, second);
        assert_eq!(
            agent.file_get("b", "app/export.ts").unwrap().as_deref(),
            Some("a\nb\nc\nd\n")
        );
        // Every line of a pushed file is in the diff.
        agent
            .review_submit(
                pr.number,
                &NewReview {
                    body: NewComment {
                        marker: None,
                        header: None,
                        body: "r".into(),
                    },
                    state: ReviewState::Comment,
                    comments: vec![crate::types::NewInlineComment {
                        path: "app/export.ts".into(),
                        line: 4,
                        body: "x".into(),
                    }],
                },
            )
            .unwrap();
        assert!(hub.push("main", "main", &files("x\n")).is_err());
        assert!(hub.push("c", "nope", &files("x\n")).is_err());
    }

    #[test]
    fn merges_are_recorded_with_method_head_and_login() {
        let hub = FakeHub::new();
        let agent = hub.login("agent");
        let (n, head) = open_pr(&hub, &agent, "b");
        assert!(agent.merge(n, MergeMethod::Squash, "stale").is_err());
        assert!(hub.merges().is_empty(), "a refused merge is not recorded");
        agent.merge(n, MergeMethod::Squash, &head).unwrap();
        assert_eq!(
            hub.merges(),
            [FakeMerge {
                pr: n,
                method: MergeMethod::Squash,
                head,
                by: "agent".into(),
            }]
        );
    }

    #[test]
    fn a_push_after_the_gates_were_read_fails_the_merge_with_head_moved() {
        let hub = FakeHub::new();
        let agent = hub.login("agent");
        let (n, _) = open_pr(&hub, &agent, "b");
        let checked = agent.pr_get(n).unwrap().head_sha;
        hub.set_status(&checked, "test", CheckState::Success);
        let pushed = hub.push_commit("b").unwrap();
        assert_eq!(
            agent.merge(n, MergeMethod::Squash, &checked).unwrap_err(),
            ForgeError::HeadMoved {
                expected: checked.clone(),
                actual: pushed.clone(),
            }
        );
        let pr = agent.pr_get(n).unwrap();
        assert_eq!(pr.state, PrState::Open);
        assert_eq!(pr.head_sha, pushed);
        assert!(hub.merges().is_empty());
        // Statuses belong to a SHA: the new head has none yet.
        assert!(agent.statuses(&pushed).unwrap().is_empty());
        assert_eq!(agent.statuses(&checked).unwrap().len(), 1);
    }

    #[test]
    fn mergeable_can_be_set_and_a_conflict_refuses_the_merge() {
        let hub = FakeHub::new();
        let agent = hub.login("agent");
        let (n, head) = open_pr(&hub, &agent, "b");
        assert_eq!(agent.pr_get(n).unwrap().mergeable, Some(true));
        hub.set_mergeable(n, None).unwrap();
        assert_eq!(agent.pr_get(n).unwrap().mergeable, None);
        hub.set_mergeable(n, Some(false)).unwrap();
        assert_eq!(agent.pr_get(n).unwrap().mergeable, Some(false));
        assert!(matches!(
            agent.merge(n, MergeMethod::Squash, &head),
            Err(ForgeError::NotMergeable { .. })
        ));
        hub.set_mergeable(n, Some(true)).unwrap();
        agent.merge(n, MergeMethod::Squash, &head).unwrap();
        let pr = agent.pr_get(n).unwrap();
        assert_eq!((pr.state, pr.mergeable), (PrState::Merged, Some(false)));
        assert!(hub.set_mergeable(999, Some(true)).is_err());
    }

    #[test]
    fn only_the_author_edits_a_comment() {
        let hub = FakeHub::new();
        let agent = hub.login("agent");
        let n = agent.issue_create(&NewIssue::default()).unwrap().number;
        let c = agent.comment_create(n, &NewComment::plain("x")).unwrap();
        assert!(hub.edit_comment("reviewer", c.id, "y").is_err());
        hub.edit_comment("agent", c.id, "y").unwrap();
    }

    #[test]
    fn permission_logins_ignore_case() {
        let hub = FakeHub::new();
        hub.set_permission("David", Permission::Write);
        let agent = hub.login("agent");
        assert_eq!(agent.permission("david").unwrap(), Permission::Write);
        assert_eq!(agent.permission("DAVID").unwrap(), Permission::Write);
        hub.set_permission("DAVID", Permission::Read);
        assert_eq!(agent.permission("David").unwrap(), Permission::Read);
    }

    #[test]
    fn permissions_are_set_per_login_and_default_to_none() {
        let hub = FakeHub::new();
        let agent = hub.login("agent");
        assert_eq!(agent.permission("agent").unwrap(), Permission::None);
        hub.set_permission("agent", Permission::Write);
        hub.set_permission("david", Permission::Admin);
        assert_eq!(agent.permission("agent").unwrap(), Permission::Write);
        assert_eq!(
            hub.login("reviewer").permission("david").unwrap(),
            Permission::Admin
        );
        assert_eq!(agent.permission("stranger").unwrap(), Permission::None);
    }

    #[test]
    fn a_failed_permission_lookup_is_an_error_once() {
        let hub = FakeHub::new();
        hub.set_permission("agent", Permission::Write);
        hub.fail_next_permission(503);
        let agent = hub.login("agent");
        assert!(matches!(
            agent.permission("agent"),
            Err(ForgeError::Server { status: 503, .. })
        ));
        assert_eq!(agent.permission("agent").unwrap(), Permission::Write);
    }

    #[test]
    fn github_like_hub_stores_comment_reviews() {
        let hub = FakeHub::with_capabilities(Capabilities {
            native_review_state: false,
            native_sub_issues: true,
        });
        let agent = hub.login("bot");
        hub.branch_with_commit("b", "main", "f", 2).unwrap();
        let pr = agent
            .pr_create(&NewPr {
                title: "p".into(),
                body: String::new(),
                head: "b".into(),
                base: "main".into(),
            })
            .unwrap();
        let review = agent
            .review_submit(
                pr.number,
                &NewReview {
                    body: NewComment::plain("r"),
                    state: ReviewState::Approve,
                    comments: vec![],
                },
            )
            .unwrap();
        assert_eq!(review.state, ReviewState::Comment);
    }
}
