//! The forge contract suite (feature `contract`): one set of tests, generic
//! over `impl Forge`, that every backend must pass (issue #9, AC1–AC11).
//!
//! A backend plugs in by implementing [`ContractFixture`]: two handles (the
//! `agent` and `reviewer` identities) plus a few hooks for what the `Forge`
//! trait deliberately can't do (push a branch, set a CI status, edit a
//! comment, inject a network fault). Then it writes one `#[test]` per AC
//! that builds a fixture and calls the matching function here, e.g.
//!
//! ```text
//! // [#<issue>-AC<n>] tag goes here
//! #[test]
//! #[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
//! fn gitea_ac1_issue_round_trip() {
//!     contract::require_live("DEVLORE_LIVE_GITEA"); // panics unless DEVLORE_LIVE_GITEA=1
//!     contract::ac1_issue_round_trip(&GiteaFixture::live());
//! }
//! ```
//!
//! `tests/contract_fake.rs` does exactly that for [`FakeFixture`] in every
//! `cargo test`.
//!
//! Every function makes its own issues, branches and PRs with unique names,
//! so tests can run in parallel against one live repository. Give each test
//! its own fixture: the fault hook arms the fixture's own transport.

use std::collections::BTreeSet;

use devlore_core::event::{Event, EventKind};
use serde_json::{Map, Value};

use crate::comment::{ActorHeader, NewComment, new_event_id};
use crate::error::{ForgeError, Result};
use crate::forge::Forge;
use crate::types::{
    Allow, BranchMerge, BranchProtection, BranchStart, CheckState, IssueState, LabelSpec,
    MergeMethod, NewInlineComment, NewIssue, NewPr, NewReview, PrQuery, PrState, ReviewState,
};

/// Which identity a fixture hook acts as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Who {
    Agent,
    Reviewer,
}

/// A network fault for the next comment POST (AC3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CommentFault {
    /// The forge stores the comment, then the response is lost (timeout).
    /// Live backends: [`FaultTransport::accept_then_timeout`](crate::http::FaultTransport::accept_then_timeout).
    AcceptThenTimeout,
    /// A 502 before the forge stores anything. Live backends:
    /// [`FaultTransport::fail_with_status`](crate::http::FaultTransport::fail_with_status).
    BadGateway,
}

/// A branch one commit ahead of the base.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchCommit {
    pub branch: String,
    /// The branch's head SHA.
    pub sha: String,
    /// A file the commit adds or changes.
    pub path: String,
    /// The file's line count; at least 2 (AC10 comments on lines 1 and 2).
    pub lines: u64,
}

/// What the contract suite needs from a backend besides the `Forge` trait.
pub trait ContractFixture {
    type Forge: Forge;

    /// The `agent` identity's handle.
    fn agent(&self) -> &Self::Forge;
    /// The `reviewer` identity's handle. On Gitea a different account; on
    /// GitHub it may be the same machine account.
    fn reviewer(&self) -> &Self::Forge;
    /// The branch PRs target, e.g. `main`.
    fn base_branch(&self) -> String;
    /// An existing open milestone's number, for AC1.
    fn milestone(&self) -> Result<u64>;
    /// Creates a new branch, uniquely named, one commit ahead of
    /// [`ContractFixture::base_branch`], that adds a file of at least two
    /// lines. Live backends use the contents API or git.
    fn make_branch_with_commit(&self) -> Result<BranchCommit>;
    /// Sets the CI status `name` on `sha`.
    fn set_status(&self, sha: &str, name: &str, state: CheckState) -> Result<()>;
    /// Edits a comment as `who`, after enough time that the forge's
    /// `updated_at` is later than `created_at` (live forges store seconds:
    /// wait a little over a second first).
    fn edit_comment(&self, who: Who, comment_id: u64, body: &str) -> Result<()>;
    /// Arms `fault` for the next comment POST made through
    /// [`ContractFixture::agent`].
    fn arm_comment_fault(&self, fault: CommentFault) -> Result<()>;

    /// Posts `bodies` as comments on `n`, oldest first (AC5). Override to
    /// pace requests if the forge rate-limits comment creation.
    fn seed_comments(&self, n: u64, bodies: &[String]) -> Result<()> {
        for body in bodies {
            self.agent()
                .comment_create(n, &NewComment::plain(body.clone()))?;
        }
        Ok(())
    }

    /// Whether branches `a` and `b` share any commit (issue #13, AC8).
    fn shares_history(&self, a: &str, b: &str) -> Result<bool>;

    /// A handle with admin rights on the repository, for protection
    /// (`None` when the fixture has none: the protection checks are then
    /// skipped).
    fn admin(&self) -> Option<&Self::Forge> {
        None
    }

    /// A unique name starting with `prefix`.
    fn unique(&self, prefix: &str) -> String {
        format!("{prefix}-{}", ulid::Ulid::new().to_string().to_lowercase())
    }
}

/// Checks that the live suite named by `var` (`DEVLORE_LIVE_GITEA`,
/// `DEVLORE_LIVE_GITHUB`) was asked for: the variable is `1`. Live tests are
/// `#[ignore]`d, so a plain `cargo test` never reaches this; one run with
/// `--ignored` but without the variable panics here, before any request,
/// instead of passing without testing anything.
pub fn require_live(var: &str) {
    let on = std::env::var(var).is_ok_and(|v| v == "1");
    assert!(
        on,
        "live contract test run without {var}=1: set {var}=1 (and the suite's \
         token variables) to run it against a live forge; nothing was sent"
    );
}

fn ok<T>(what: &str, result: Result<T>) -> T {
    match result {
        Ok(value) => value,
        Err(e) => panic!("{what}: {e}"),
    }
}

fn login<F: Forge>(f: &F) -> String {
    ok("whoami", f.whoami()).login
}

fn new_issue<X: ContractFixture>(fx: &X, what: &str) -> u64 {
    ok(
        "issue_create",
        fx.agent().issue_create(&NewIssue {
            title: fx.unique(&format!("contract {what}")),
            body: format!("Created by the devlore contract suite ({what})."),
            labels: Vec::new(),
            milestone: None,
        }),
    )
    .number
}

fn event(kind: EventKind, body: &str) -> Event {
    let mut fields = Map::new();
    fields.insert("actor".into(), Value::from("reviewer"));
    Event {
        id: new_event_id(),
        kind,
        fields,
        body: body.to_string(),
    }
}

fn new_pr<X: ContractFixture>(fx: &X) -> (u64, BranchCommit, String) {
    let branch = ok("make_branch_with_commit", fx.make_branch_with_commit());
    let body = format!("Contract PR for {}.", branch.branch);
    let pr = ok(
        "pr_create",
        fx.agent().pr_create(&NewPr {
            title: fx.unique("contract pr"),
            body: body.clone(),
            head: branch.branch.clone(),
            base: fx.base_branch(),
        }),
    );
    (pr.number, branch, body)
}

/// AC1: an issue is created, read, has its body replaced, and is closed and
/// reopened; each read returns what was last written: title, body, state,
/// labels, milestone and author.
pub fn ac1_issue_round_trip<X: ContractFixture>(fx: &X) {
    let agent = fx.agent();
    let me = login(agent);
    let label = LabelSpec::new("contract/ac1", "#1d76db", "devlore contract suite: AC1");
    ok("labels_ensure", agent.labels_ensure(&[label]));
    let milestone = ok("milestone", fx.milestone());
    let title = fx.unique("contract ac1");
    let created = ok(
        "issue_create",
        agent.issue_create(&NewIssue {
            title: title.clone(),
            body: "first body".into(),
            labels: vec!["contract/ac1".into()],
            milestone: Some(milestone),
        }),
    );
    let n = created.number;
    let check = |body: &str, state: IssueState| {
        let issue = ok("issue_get", agent.issue_get(n));
        assert_eq!(issue.number, n);
        assert_eq!(issue.title, title);
        assert_eq!(issue.body, body);
        assert_eq!(issue.state, state);
        assert_eq!(issue.labels, ["contract/ac1"]);
        assert_eq!(issue.milestone.as_ref().map(|m| m.number), Some(milestone));
        assert_eq!(issue.author, me);
    };
    assert_eq!(created.title, title);
    assert_eq!(created.author, me);
    check("first body", IssueState::Open);
    ok("issue_edit_body", agent.issue_edit_body(n, "second body"));
    check("second body", IssueState::Open);
    ok("close", agent.issue_set_state(n, IssueState::Closed));
    check("second body", IssueState::Closed);
    ok("reopen", agent.issue_set_state(n, IssueState::Open));
    check("second body", IssueState::Open);
}

/// AC2: comments from two accounts, one edited after posting, come back
/// oldest first with author, `created_at` and `updated_at`; the edited one
/// has `updated_at > created_at`.
pub fn ac2_comments_with_authors_and_edits<X: ContractFixture>(fx: &X) {
    let n = new_issue(fx, "ac2");
    let first = ok(
        "agent comment",
        fx.agent()
            .comment_create(n, &NewComment::plain("from the agent")),
    );
    let second = ok(
        "reviewer comment",
        fx.reviewer()
            .comment_create(n, &NewComment::plain("from the reviewer")),
    );
    ok(
        "edit_comment",
        fx.edit_comment(Who::Reviewer, second.id, "from the reviewer, edited"),
    );
    let comments = ok("comments", fx.agent().comments(n));
    assert_eq!(
        comments.iter().map(|c| c.id).collect::<Vec<_>>(),
        [first.id, second.id]
    );
    assert_eq!(comments[0].author, login(fx.agent()));
    assert_eq!(comments[1].author, login(fx.reviewer()));
    assert_eq!(comments[0].body, "from the agent");
    assert_eq!(comments[1].body, "from the reviewer, edited");
    assert!(comments[0].created_at <= comments[1].created_at);
    assert!(!comments[0].is_edited(), "unedited: {:?}", comments[0]);
    assert!(
        comments[1].updated_at > comments[1].created_at,
        "edited: {:?}",
        comments[1]
    );
}

/// AC3: a comment the forge accepts but whose response is lost is retried
/// by the backend, and exactly one comment with the event id exists. Also
/// covers a 502 before the forge stored anything.
pub fn ac3_comment_create_is_idempotent<X: ContractFixture>(fx: &X) {
    let n = new_issue(fx, "ac3");
    let header = ActorHeader::new(
        "reviewer",
        Some("codex"),
        "Review round 1: changes requested",
    );
    for fault in [CommentFault::AcceptThenTimeout, CommentFault::BadGateway] {
        let comment = NewComment::event(event(EventKind::Review, "Findings."), header.clone());
        let id = comment.event_id().expect("has an event").to_string();
        ok("arm_comment_fault", fx.arm_comment_fault(fault));
        let created = ok("comment_create", fx.agent().comment_create(n, &comment));
        assert_eq!(
            created.event_id().as_deref(),
            Some(id.as_str()),
            "{fault:?}"
        );
        let matching: Vec<_> = ok("comments", fx.agent().comments(n))
            .into_iter()
            .filter(|c| c.event_id().as_deref() == Some(id.as_str()))
            .collect();
        assert_eq!(matching.len(), 1, "{fault:?}: {matching:?}");
        assert_eq!(matching[0].id, created.id, "{fault:?}");
        assert_eq!(matching[0].body, comment.render(), "{fault:?}");
    }
}

/// AC4: labels are added and removed, and `labels_ensure` runs twice with
/// the same specs; the issue's labels match the last call and the second
/// `labels_ensure` changes nothing.
pub fn ac4_labels<X: ContractFixture>(fx: &X) {
    let agent = fx.agent();
    // A fresh description makes the first call change something, even on a
    // live repo where the labels exist from an earlier run.
    let run = fx.unique("run");
    let specs = [
        LabelSpec::new("contract/ac4-a", "#0e8a16", format!("contract AC4 a {run}")),
        LabelSpec::new("contract/ac4-b", "#D93F0B", format!("contract AC4 b {run}")),
    ];
    let first = ok("labels_ensure", agent.labels_ensure(&specs));
    assert!(!first.is_unchanged(), "first ensure changed nothing");
    let second = ok("labels_ensure again", agent.labels_ensure(&specs));
    assert!(second.is_unchanged(), "second ensure changed {second:?}");

    let n = new_issue(fx, "ac4");
    ok(
        "add both",
        agent.labels_add(n, &["contract/ac4-a", "contract/ac4-b"]),
    );
    assert_eq!(
        ok("issue_get", agent.issue_get(n)).labels,
        ["contract/ac4-a", "contract/ac4-b"]
    );
    ok("remove a", agent.labels_remove(n, &["contract/ac4-a"]));
    assert_eq!(
        ok("issue_get", agent.issue_get(n)).labels,
        ["contract/ac4-b"]
    );
    ok(
        "swap",
        agent.issue_labels(n, &["contract/ac4-a"], &["contract/ac4-b"]),
    );
    assert_eq!(
        ok("issue_get", agent.issue_get(n)).labels,
        ["contract/ac4-a"]
    );
}

/// AC5: an issue with 250 comments returns all 250, in order.
pub fn ac5_comments_paginate<X: ContractFixture>(fx: &X) {
    let n = new_issue(fx, "ac5");
    let bodies: Vec<String> = (0..250).map(|i| format!("comment {i:03}")).collect();
    ok("seed_comments", fx.seed_comments(n, &bodies));
    let got: Vec<String> = ok("comments", fx.agent().comments(n))
        .into_iter()
        .map(|c| c.body.trim().to_string())
        .collect();
    assert_eq!(got.len(), 250);
    assert_eq!(got, bodies);
}

/// AC6: `add_blocker(b, a)`, `blockers(b)`, `remove_blocker(b, a)`,
/// `blockers(b)` read `[a]` then `[]`.
pub fn ac6_blockers<X: ContractFixture>(fx: &X) {
    let a = new_issue(fx, "ac6 blocker");
    let b = new_issue(fx, "ac6 blocked");
    let agent = fx.agent();
    ok("add_blocker", agent.add_blocker(b, a));
    assert_eq!(ok("blockers", agent.blockers(b)), [a]);
    ok("remove_blocker", agent.remove_blocker(b, a));
    assert_eq!(ok("blockers", agent.blockers(b)), Vec::<u64>::new());
}

/// AC7: after `add_child` for each child, `children(parent)` returns them in
/// order. (Whether they are native sub-issues or a task list is checked by
/// each backend's own tests.)
pub fn ac7_children<X: ContractFixture>(fx: &X) {
    let parent = new_issue(fx, "ac7 parent");
    let first = new_issue(fx, "ac7 child 1");
    let second = new_issue(fx, "ac7 child 2");
    let agent = fx.agent();
    ok("add_child", agent.add_child(parent, first));
    ok("add_child", agent.add_child(parent, second));
    assert_eq!(ok("children", agent.children(parent)), [first, second]);
}

/// AC8: `pr_create` on a branch one commit ahead, then `pr_get`, returns the
/// head SHA, base, body and a mergeable flag.
pub fn ac8_pr_create_and_get<X: ContractFixture>(fx: &X) {
    let (n, branch, body) = new_pr(fx);
    let pr = ok("pr_get", fx.agent().pr_get(n));
    assert_eq!(pr.number, n);
    assert_eq!(pr.head_sha, branch.sha);
    assert_eq!(pr.head_ref, branch.branch);
    assert_eq!(pr.base, fx.base_branch());
    assert_eq!(pr.body, body);
    assert_eq!(pr.state, PrState::Open);
    assert_eq!(pr.mergeable, Some(true));
    assert_eq!(pr.author, login(fx.agent()));
}

/// AC9: merging with a stale expected head fails with `HeadMoved` and leaves
/// the PR open; merging with the real head merges it.
pub fn ac9_merge_checks_the_head<X: ContractFixture>(fx: &X) {
    let (n, branch, _) = new_pr(fx);
    let agent = fx.agent();
    let stale = "0123456789abcdef0123456789abcdef01234567";
    match agent.merge(n, MergeMethod::Squash, stale) {
        Err(ForgeError::HeadMoved { expected, actual }) => {
            assert_eq!(expected, stale);
            assert_eq!(actual, branch.sha);
        }
        other => panic!("expected HeadMoved, got {other:?}"),
    }
    assert_eq!(ok("pr_get", agent.pr_get(n)).state, PrState::Open);
    ok("merge", agent.merge(n, MergeMethod::Squash, &branch.sha));
    assert_eq!(ok("pr_get", agent.pr_get(n)).state, PrState::Merged);
}

/// AC10: the reviewer's review with a body and two inline comments comes
/// back from `reviews` with both comments in place, in the requested native
/// state where the backend has one, and as `Comment` where it doesn't
/// (GitHub's machine account).
pub fn ac10_review_with_inline_comments<X: ContractFixture>(fx: &X) {
    let (n, branch, _) = new_pr(fx);
    let header = ActorHeader::new(
        "reviewer",
        Some("codex"),
        "Review round 1: changes requested",
    );
    let body = NewComment::event(event(EventKind::Review, "Two findings."), header);
    let submitted = ok(
        "review_submit",
        fx.reviewer().review_submit(
            n,
            &NewReview {
                body: body.clone(),
                state: ReviewState::RequestChanges,
                comments: vec![
                    NewInlineComment {
                        path: branch.path.clone(),
                        line: 1,
                        body: "R1.1 first line".into(),
                    },
                    NewInlineComment {
                        path: branch.path.clone(),
                        line: 2,
                        body: "R1.2 second line".into(),
                    },
                ],
            },
        ),
    );
    let expected_state = if fx.reviewer().capabilities().native_review_state {
        ReviewState::RequestChanges
    } else {
        ReviewState::Comment
    };
    let reviews = ok("reviews", fx.agent().reviews(n));
    let review = reviews
        .iter()
        .find(|r| r.id == submitted.id)
        .unwrap_or_else(|| panic!("review {} not in {reviews:?}", submitted.id));
    assert_eq!(review.author, login(fx.reviewer()));
    assert_eq!(review.state, expected_state);
    assert_eq!(review.body, body.render());
    let inline: BTreeSet<(String, u64, String)> = review
        .comments
        .iter()
        .map(|c| (c.path.clone(), c.line, c.body.clone()))
        .collect();
    let want: BTreeSet<(String, u64, String)> = [
        (branch.path.clone(), 1, "R1.1 first line".to_string()),
        (branch.path.clone(), 2, "R1.2 second line".to_string()),
    ]
    .into_iter()
    .collect();
    assert_eq!(inline, want);
}

/// AC11: a commit with a passing and a failing status returns both, with
/// their names and states.
pub fn ac11_statuses<X: ContractFixture>(fx: &X) {
    let branch = ok("make_branch_with_commit", fx.make_branch_with_commit());
    ok(
        "set_status",
        fx.set_status(&branch.sha, "contract/pass", CheckState::Success),
    );
    ok(
        "set_status",
        fx.set_status(&branch.sha, "contract/fail", CheckState::Failure),
    );
    let statuses = ok("statuses", fx.agent().statuses(&branch.sha));
    let mine: BTreeSet<(String, CheckState)> = statuses
        .into_iter()
        .filter(|s| s.name.starts_with("contract/"))
        .map(|s| (s.name, s.state))
        .collect();
    let want: BTreeSet<(String, CheckState)> = [
        ("contract/fail".to_string(), CheckState::Failure),
        ("contract/pass".to_string(), CheckState::Success),
    ]
    .into_iter()
    .collect();
    assert_eq!(mine, want);
}

/// Not an AC (issue #11 reads merge policy from the target branch with it,
/// ADR 0020): `file_get` returns a file's text on the branch that has it,
/// and `None` for the same path on the base branch, for a path no branch
/// has, and for a branch that doesn't exist.
pub fn file_get_reads_one_branch<X: ContractFixture>(fx: &X) {
    let branch = ok("make_branch_with_commit", fx.make_branch_with_commit());
    let agent = fx.agent();
    let text = ok("file_get", agent.file_get(&branch.branch, &branch.path))
        .unwrap_or_else(|| panic!("{} not found on {}", branch.path, branch.branch));
    assert_eq!(
        text.lines().count() as u64,
        branch.lines,
        "{} on {}: {text:?}",
        branch.path,
        branch.branch
    );
    assert_eq!(
        ok("file_get", agent.file_get(&fx.base_branch(), &branch.path)),
        None,
        "{} must not be on the base branch",
        branch.path
    );
    let missing = format!("{}.missing", branch.path);
    assert_eq!(
        ok("file_get", agent.file_get(&branch.branch, &missing)),
        None
    );
    let no_branch = fx.unique("contract/no-such-branch");
    assert_eq!(
        ok("file_get", agent.file_get(&no_branch, &branch.path)),
        None
    );
    assert!(matches!(
        agent.file_get(&branch.branch, "../outside"),
        Err(ForgeError::Invalid { .. })
    ));
}

/// Not an AC of #9 (issue #10 reads it for trust): the `agent` and
/// `reviewer` identities each read their own permission, and both may
/// write (they create issues, comment and review). Asking about oneself is
/// allowed on every forge, admin or not.
pub fn own_permission_allows_writes<X: ContractFixture>(fx: &X) {
    for (who, f) in [("agent", fx.agent()), ("reviewer", fx.reviewer())] {
        let me = login(f);
        let permission = ok("permission", f.permission(&me));
        assert!(
            permission.can_write(),
            "{who} ({me}) has {permission}, want write or admin"
        );
    }
}

/// Issue #13, AC8: an orphan branch made with [`BranchStart::Orphan`]
/// holds its files and shares no history with the default branch. A
/// backend that can't make orphans (Gitea: `forge setup` pushes one with
/// git instead) answers `Unsupported` and writes nothing.
pub fn orphan_branch_shares_no_history<X: ContractFixture>(fx: &X) {
    let agent = fx.agent();
    let name = fx.unique("contract-assets");
    let start = BranchStart::Orphan {
        files: vec![("README.md".into(), b"assets\n".to_vec())],
        message: "contract: orphan".into(),
    };
    match agent.branch_create(&name, &start) {
        Err(ForgeError::Unsupported { .. }) => {
            assert_eq!(ok("branch_get", agent.branch_get(&name)), None);
            return;
        }
        Err(e) => panic!("branch_create: {e}"),
        Ok(info) => assert_eq!(info.name, name),
    }
    let got = ok("branch_get", agent.branch_get(&name)).expect("the branch exists");
    assert_eq!(
        ok("file_get", agent.file_get(&name, "README.md")).as_deref(),
        Some("assets\n")
    );
    assert!(!got.sha.is_empty());
    assert!(
        !ok(
            "shares_history",
            fx.shares_history(&name, &fx.base_branch())
        ),
        "{name} shares history with {}",
        fx.base_branch()
    );
    assert!(matches!(
        agent.branch_create(&name, &start),
        Err(ForgeError::Rejected { .. })
    ));
}

/// Issue #13: a branch made from another starts at its head and shares
/// its history; `branch_get` of a missing branch is `None`.
pub fn branch_create_from_base<X: ContractFixture>(fx: &X) {
    let agent = fx.agent();
    let base = ok("branch_get", agent.branch_get(&fx.base_branch())).expect("base exists");
    let name = fx.unique("contract/from");
    let made = ok(
        "branch_create",
        agent.branch_create(&name, &BranchStart::From(fx.base_branch())),
    );
    assert_eq!(made.sha, base.sha);
    assert!(ok(
        "shares_history",
        fx.shares_history(&name, &fx.base_branch())
    ));
    assert_eq!(
        ok("branch_get", agent.branch_get(&fx.unique("contract/none"))),
        None
    );
}

/// Issue #13: `labels` reads back what `labels_ensure` wrote, colors
/// normalized (`doctor` compares them without writing).
pub fn labels_read_back<X: ContractFixture>(fx: &X) {
    let agent = fx.agent();
    let spec = LabelSpec::new(
        format!("contract/{}", fx.unique("read")),
        "#5319E7",
        "contract: read back",
    );
    ok(
        "labels_ensure",
        agent.labels_ensure(std::slice::from_ref(&spec)),
    );
    let all = ok("labels", agent.labels());
    assert!(all.contains(&spec), "{spec:?} not in {all:?}");
}

/// Issue #13: `file_put` creates a file and then replaces it, and
/// `file_get` reads each version.
pub fn file_put_creates_and_replaces<X: ContractFixture>(fx: &X) {
    let branch = ok("make_branch_with_commit", fx.make_branch_with_commit());
    let agent = fx.agent();
    let path = format!("contract/{}.md", fx.unique("put"));
    let first = ok(
        "file_put",
        agent.file_put(&branch.branch, &path, b"one\n", "contract: put"),
    );
    assert!(
        !first.commit.is_empty() && first.url.contains(&path),
        "{first:?}"
    );
    assert_eq!(
        ok("file_get", agent.file_get(&branch.branch, &path)).as_deref(),
        Some("one\n")
    );
    ok(
        "file_put again",
        agent.file_put(&branch.branch, &path, b"two\n", "contract: put again"),
    );
    assert_eq!(
        ok("file_get", agent.file_get(&branch.branch, &path)).as_deref(),
        Some("two\n")
    );
}

/// Issue #15 (`asset put`): `file_create` creates a file only where none
/// is, never replacing one, keeps bytes that aren't text, and
/// `file_bytes` reads them back.
pub fn file_create_never_replaces<X: ContractFixture>(fx: &X) {
    let branch = ok("make_branch_with_commit", fx.make_branch_with_commit());
    let agent = fx.agent();
    let path = format!("contract/{}.png", fx.unique("create"));
    let png: &[u8] = &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0xff, 0x00];
    let first = ok(
        "file_create",
        agent.file_create(&branch.branch, &path, png, "contract: create"),
    )
    .expect("the path was free");
    assert!(!first.commit.is_empty(), "{first:?}");
    assert_eq!(
        ok(
            "file_create again",
            agent.file_create(&branch.branch, &path, b"other", "contract: again"),
        ),
        None
    );
    assert_eq!(
        ok("file_bytes", agent.file_bytes(&branch.branch, &path)).as_deref(),
        Some(png)
    );
    let missing = format!("contract/{}.png", fx.unique("missing"));
    assert_eq!(
        ok("file_bytes", agent.file_bytes(&branch.branch, &missing)),
        None
    );
}

/// Issue #13: protection written by an admin reads back as written
/// (after [`BranchProtection::fit`]), writing it again is harmless, and
/// the agent identity (not an admin) can't change it.
pub fn protection_round_trips<X: ContractFixture>(fx: &X) {
    let Some(admin) = fx.admin() else {
        return;
    };
    let agent_login = login(fx.agent()).to_lowercase();
    let admin_login = login(admin).to_lowercase();
    let pattern = fx.unique("contract-protected");
    let rule = BranchProtection {
        pattern: pattern.clone(),
        push: Allow::no_one(),
        merge: Allow::only([admin_login.as_str()]),
        required_approvals: 1,
        approvers: Allow::only([admin_login.as_str()]),
        dismiss_stale_approvals: true,
        block_on_rejected_reviews: true,
        require_last_push_approval: true,
        require_code_owner_review: false,
        allow_force_push: false,
        allow_deletion: false,
        bypass: Default::default(),
        covers_pattern: true,
    }
    .fit(&admin.protection_support());
    assert_eq!(ok("protection_get", admin.protection_get(&pattern)), None);
    ok(
        "protection_apply",
        admin.protection_apply(std::slice::from_ref(&rule)),
    );
    assert_eq!(
        ok("protection_get", admin.protection_get(&pattern)).as_ref(),
        Some(&rule)
    );
    ok(
        "protection_apply again",
        admin.protection_apply(std::slice::from_ref(&rule)),
    );
    assert_eq!(
        ok("protection_get", admin.protection_get(&pattern)).as_ref(),
        Some(&rule)
    );
    let mut looser = rule.clone();
    looser.merge = Allow::only([admin_login.as_str(), agent_login.as_str()]);
    assert!(
        fx.agent().protection_apply(&[looser]).is_err(),
        "the agent identity changed protection"
    );
    assert_eq!(
        ok("protection_get", admin.protection_get(&pattern)).as_ref(),
        Some(&rule)
    );
}

/// Issue #14: `pr_list` finds a PR by head and base, `pr_files` lists
/// what it changes, and `milestone_list` includes the fixture's milestone.
pub fn pr_list_files_and_milestones<X: ContractFixture>(fx: &X) {
    let agent = fx.agent();
    let (n, branch, _) = new_pr(fx);
    let query = PrQuery {
        head: Some(branch.branch.clone()),
        base: Some(fx.base_branch()),
        open_only: true,
    };
    let found = ok("pr_list", agent.pr_list(&query));
    assert_eq!(
        found.iter().map(|p| p.number).collect::<Vec<_>>(),
        [n],
        "{found:?}"
    );
    let other = PrQuery {
        head: Some(fx.unique("contract/none")),
        ..query
    };
    assert!(ok("pr_list", agent.pr_list(&other)).is_empty());
    assert_eq!(
        ok("pr_files", agent.pr_files(n)),
        std::slice::from_ref(&branch.path)
    );
    let milestone = ok("milestone", fx.milestone());
    let all = ok("milestone_list", agent.milestone_list());
    assert!(
        all.iter().any(|m| m.number == milestone),
        "{milestone} not in {all:?}"
    );
}

/// Issue #14 (ADR 0030): `compare` says what the base branch gained, and
/// `branch_merge` merges it into another branch at the expected head:
/// a moved head merges nothing, a second merge is up to date, and a
/// conflict leaves the branch as it was.
pub fn branch_merge_keeps_a_branch_up_to_date<X: ContractFixture>(fx: &X) {
    let agent = fx.agent();
    // An upstream of its own, not the base branch: other tests merge into
    // the base branch in parallel on a live forge.
    let upstream = fx.unique("contract/upstream");
    ok(
        "branch_create",
        agent.branch_create(&upstream, &BranchStart::From(fx.base_branch())),
    );
    let target = fx.unique("contract/milestone");
    ok(
        "branch_create",
        agent.branch_create(&target, &BranchStart::From(upstream.clone())),
    );
    let before = ok("branch_get", agent.branch_get(&upstream)).expect("base exists");
    let path = format!("contract/{}.md", fx.unique("upstream"));
    ok(
        "file_put",
        agent.file_put(&upstream, &path, b"from upstream\n", "contract: upstream"),
    );
    let head = ok("branch_get", agent.branch_get(&upstream))
        .expect("base exists")
        .sha;
    let cmp = ok("compare", agent.compare(&target, &upstream));
    assert!(cmp.ahead_by >= 1, "{cmp:?}");
    assert!(cmp.files.contains(&path), "{cmp:?}");
    assert_eq!(ok("compare", agent.compare(&upstream, &target)).ahead_by, 0);

    // A head that moved since it was read merges nothing.
    let moved = agent.branch_merge(&target, &upstream, &before.sha, "contract: stale");
    assert!(
        matches!(moved, Err(ForgeError::HeadMoved { .. })),
        "{moved:?}"
    );
    assert_eq!(ok("file_get", agent.file_get(&target, &path)), None);

    let merged = ok(
        "branch_merge",
        agent.branch_merge(&target, &upstream, &head, "contract: merge upstream"),
    );
    assert!(matches!(merged, BranchMerge::Merged { .. }), "{merged:?}");
    assert_eq!(
        ok("file_get", agent.file_get(&target, &path)).as_deref(),
        Some("from upstream\n")
    );
    assert_eq!(ok("compare", agent.compare(&target, &upstream)).ahead_by, 0);
    assert_eq!(
        ok(
            "branch_merge again",
            agent.branch_merge(&target, &upstream, &head, "contract: again"),
        ),
        BranchMerge::UpToDate
    );

    // Both sides change one file: a conflict, and the target is unchanged.
    let clash = format!("contract/{}.md", fx.unique("clash"));
    ok(
        "file_put",
        agent.file_put(&target, &clash, b"ours\n", "contract: ours"),
    );
    let ours = ok("branch_get", agent.branch_get(&target))
        .expect("target exists")
        .sha;
    ok(
        "file_put",
        agent.file_put(&upstream, &clash, b"theirs\n", "contract: theirs"),
    );
    let head = ok("branch_get", agent.branch_get(&upstream))
        .expect("base exists")
        .sha;
    assert_eq!(
        ok(
            "branch_merge",
            agent.branch_merge(&target, &upstream, &head, "contract: clash"),
        ),
        BranchMerge::Conflict
    );
    assert_eq!(
        ok("branch_get", agent.branch_get(&target))
            .expect("target exists")
            .sha,
        ours
    );
    assert_eq!(
        ok("file_get", agent.file_get(&target, &clash)).as_deref(),
        Some("ours\n")
    );
}

#[cfg(feature = "fake")]
pub use fake_fixture::FakeFixture;

#[cfg(feature = "fake")]
mod fake_fixture {
    use super::*;
    use crate::fake::{FakeFault, FakeForge, FakeHub};
    use crate::types::{Capabilities, Permission};

    /// The contract fixture for [`FakeForge`]: a fresh hub with `agent` and
    /// `reviewer` logins, both with write permission, and one milestone.
    #[derive(Debug, Clone)]
    pub struct FakeFixture {
        pub hub: FakeHub,
        agent: FakeForge,
        reviewer: FakeForge,
        admin: FakeForge,
        milestone: u64,
    }

    impl Default for FakeFixture {
        fn default() -> Self {
            Self::new()
        }
    }

    impl FakeFixture {
        /// Gitea-like: native review states.
        pub fn new() -> Self {
            Self::with_hub(FakeHub::new())
        }

        /// A hub with `capabilities` (e.g. GitHub-like reviews).
        pub fn with_capabilities(capabilities: Capabilities) -> Self {
            Self::with_hub(FakeHub::with_capabilities(capabilities))
        }

        fn with_hub(hub: FakeHub) -> Self {
            let milestone = hub.create_milestone("contract", "devlore contract suite");
            hub.set_permission("agent", Permission::Write);
            hub.set_permission("reviewer", Permission::Write);
            hub.set_permission("david", Permission::Admin);
            FakeFixture {
                agent: hub.login("agent"),
                reviewer: hub.login("reviewer"),
                admin: hub.login("david"),
                hub,
                milestone,
            }
        }
    }

    impl ContractFixture for FakeFixture {
        type Forge = FakeForge;

        fn agent(&self) -> &FakeForge {
            &self.agent
        }

        fn reviewer(&self) -> &FakeForge {
            &self.reviewer
        }

        fn base_branch(&self) -> String {
            self.hub.default_branch().to_string()
        }

        fn milestone(&self) -> Result<u64> {
            Ok(self.milestone)
        }

        fn make_branch_with_commit(&self) -> Result<BranchCommit> {
            let branch = self.unique("contract/branch");
            let path = format!("contract/{branch}.txt");
            let sha = self
                .hub
                .branch_with_commit(&branch, &self.base_branch(), &path, 3)?;
            Ok(BranchCommit {
                branch,
                sha,
                path,
                lines: 3,
            })
        }

        fn set_status(&self, sha: &str, name: &str, state: CheckState) -> Result<()> {
            self.hub.set_status(sha, name, state);
            Ok(())
        }

        fn edit_comment(&self, who: Who, comment_id: u64, body: &str) -> Result<()> {
            let login = match who {
                Who::Agent => self.agent.login(),
                Who::Reviewer => self.reviewer.login(),
            };
            self.hub.edit_comment(login, comment_id, body)
        }

        fn arm_comment_fault(&self, fault: CommentFault) -> Result<()> {
            self.hub.inject(match fault {
                CommentFault::AcceptThenTimeout => FakeFault::AcceptThenTimeout,
                CommentFault::BadGateway => FakeFault::ServerErrorBeforeAccept(502),
            });
            Ok(())
        }

        fn shares_history(&self, a: &str, b: &str) -> Result<bool> {
            Ok(self.hub.shares_history(a, b))
        }

        fn admin(&self) -> Option<&FakeForge> {
            Some(&self.admin)
        }
    }
}
