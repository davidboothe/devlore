//! The forge contract suite live against GitHub (issue #9, AC16): the same
//! `devlore_forge::contract` functions the fake passes, run against a
//! scratch repository through [`GitHubForge`].
//!
//! Every test is `#[ignore]`d, so a plain `cargo test` lists them as
//! ignored and sends nothing. Run them with `--ignored` and
//! `DEVLORE_LIVE_GITHUB=1`; `--ignored` without the variable fails each
//! test at once, before any request, rather than passing untested.
//!
//! # Setup
//!
//! 1. A scratch repository the machine account can write to, with at least
//!    one commit on its default branch (create it with a README). Issues
//!    must be enabled. Everything the suite makes (issues, PRs, branches
//!    named `contract/branch-…`, labels named `contract/…`, a milestone
//!    named `devlore contract`) is left behind; delete the repo now and then.
//! 2. A token for the machine account: a classic token with `repo` scope,
//!    or a fine-grained one on the scratch repo with read/write on
//!    contents, issues, pull requests and commit statuses, and read on
//!    checks and metadata.
//! 3. A token for a second account, the reviewer identity, with at least
//!    read/write on issues and pull requests in the scratch repo (a
//!    collaborator). It is required: AC2 and AC10 check that comments and
//!    reviews come back with the right author, which one account can't
//!    show, so the suite fails at once if it is unset or is the agent's
//!    token.
//!
//! ```text
//! DEVLORE_LIVE_GITHUB=1 \
//! DEVLORE_LIVE_GITHUB_REPO=owner/devlore-scratch \
//! DEVLORE_LIVE_GITHUB_AGENT_TOKEN=github_pat_… \
//! DEVLORE_LIVE_GITHUB_REVIEWER_TOKEN=github_pat_… \
//! cargo test -p devlore-forge --test contract_github -- --ignored --test-threads=1
//! ```
//!
//! One thread is kinder to GitHub's secondary rate limits (content
//! creation is limited per minute); the backend waits them out either way.
//! AC5 posts 250 comments, paced a little under one a second, so it takes
//! about four minutes.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use devlore_forge::contract::{self, BranchCommit, CommentFault, ContractFixture, Who};
use devlore_forge::github::{API_URL, GitHubForge};
use devlore_forge::http::{FaultTransport, HttpClient, Method, ReqwestTransport, Token};
use devlore_forge::{CheckState, Forge, ForgeError, NewComment, Result};
use serde_json::{Value, json};

/// The milestone AC1 puts its issue in; created on first use.
const MILESTONE: &str = "devlore contract";

/// The pause between seeded comments (AC5), under GitHub's content
/// creation limit of 80 a minute.
const SEED_PACE: Duration = Duration::from_millis(800);

struct GitHubFixture {
    owner: String,
    repo: String,
    agent: GitHubForge,
    reviewer: GitHubForge,
    /// The repository admin (the human), from
    /// `DEVLORE_LIVE_GITHUB_ADMIN_TOKEN` when set: protection.
    admin: Option<GitHubForge>,
    /// In front of the agent's transport: AC3's faults.
    faults: Arc<FaultTransport>,
}

fn env(name: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| panic!("{name} must be set when DEVLORE_LIVE_GITHUB=1"))
}

impl GitHubFixture {
    /// A fixture from the `DEVLORE_LIVE_GITHUB_*` variables. Panics with
    /// the missing variable's name.
    fn from_env() -> Self {
        let slug = env("DEVLORE_LIVE_GITHUB_REPO");
        let (owner, repo) = slug
            .split_once('/')
            .unwrap_or_else(|| panic!("DEVLORE_LIVE_GITHUB_REPO must be owner/name, not {slug}"));
        let agent_token = env("DEVLORE_LIVE_GITHUB_AGENT_TOKEN");
        let reviewer_token = std::env::var("DEVLORE_LIVE_GITHUB_REVIEWER_TOKEN")
            .ok()
            .filter(|v| !v.trim().is_empty())
            .unwrap_or_else(|| {
                panic!(
                    "DEVLORE_LIVE_GITHUB_REVIEWER_TOKEN must be set when DEVLORE_LIVE_GITHUB=1: \
                     a token for a second GitHub account (the reviewer), not the agent's"
                )
            });
        assert!(
            reviewer_token.trim() != agent_token.trim(),
            "DEVLORE_LIVE_GITHUB_REVIEWER_TOKEN is the agent's token: \
             the reviewer must be a second GitHub account"
        );

        let network = Arc::new(ReqwestTransport::new().expect("an HTTP client"));
        let faults = Arc::new(FaultTransport::new(network.clone()));
        let agent_http =
            HttpClient::new(faults.clone(), API_URL).with_token("Bearer", Token::new(agent_token));
        let admin = std::env::var("DEVLORE_LIVE_GITHUB_ADMIN_TOKEN")
            .ok()
            .filter(|t| !t.trim().is_empty())
            .map(|t| {
                let http =
                    HttpClient::new(network.clone(), API_URL).with_token("Bearer", Token::new(t));
                GitHubForge::new(http, owner, repo)
            });
        let reviewer_http =
            HttpClient::new(network, API_URL).with_token("Bearer", Token::new(reviewer_token));
        let agent = GitHubForge::new(agent_http, owner, repo);
        let reviewer = GitHubForge::new(reviewer_http, owner, repo);
        // Two different tokens can still belong to one account: compare the
        // accounts themselves (logins are case-insensitive on GitHub).
        let agent_login = agent.whoami().expect("whoami as the agent").login;
        let reviewer_login = reviewer.whoami().expect("whoami as the reviewer").login;
        assert!(
            !agent_login.eq_ignore_ascii_case(&reviewer_login),
            "DEVLORE_LIVE_GITHUB_REVIEWER_TOKEN belongs to `{reviewer_login}`, the agent's \
             account: the reviewer must be a second GitHub account"
        );
        GitHubFixture {
            owner: owner.to_string(),
            repo: repo.to_string(),
            agent,
            reviewer,
            admin,
            faults,
        }
    }

    fn forge(&self, who: Who) -> &GitHubForge {
        match who {
            Who::Agent => &self.agent,
            Who::Reviewer => &self.reviewer,
        }
    }

    /// `/repos/{owner}/{repo}{rest}`.
    fn path(&self, rest: &str) -> String {
        format!("/repos/{}/{}{rest}", self.owner, self.repo)
    }

    /// A raw API call as the agent, for what the trait doesn't do. It goes
    /// through the agent's fault transport, whose faults only match
    /// `/comments` POSTs, which no hook sends.
    fn call(&self, method: Method, rest: &str, body: Option<Value>) -> Result<Value> {
        let http = self.agent.http();
        let mut request = http.request(method, &self.path(rest));
        if let Some(body) = body {
            request = request.json(&body)?;
        }
        let response = http.send(request)?;
        if response.body.is_empty() {
            Ok(Value::Null)
        } else {
            response.json()
        }
    }
}

fn field<'a>(value: &'a Value, pointer: &str) -> Result<&'a str> {
    value
        .pointer(pointer)
        .and_then(Value::as_str)
        .ok_or_else(|| ForgeError::decode(format!("no {pointer} in {value}")))
}

impl ContractFixture for GitHubFixture {
    type Forge = GitHubForge;

    fn agent(&self) -> &GitHubForge {
        &self.agent
    }

    fn reviewer(&self) -> &GitHubForge {
        &self.reviewer
    }

    fn base_branch(&self) -> String {
        let repo = self
            .call(Method::Get, "", None)
            .expect("reading the scratch repo");
        field(&repo, "/default_branch")
            .expect("the repo's default branch")
            .to_string()
    }

    fn milestone(&self) -> Result<u64> {
        let find = || -> Result<Option<u64>> {
            let list = self.call(Method::Get, "/milestones?state=open&per_page=100", None)?;
            Ok(list.as_array().into_iter().flatten().find_map(|m| {
                (m["title"] == MILESTONE)
                    .then(|| m["number"].as_u64())
                    .flatten()
            }))
        };
        if let Some(n) = find()? {
            return Ok(n);
        }
        let created = self.call(
            Method::Post,
            "/milestones",
            Some(json!({
                "title": MILESTONE,
                "description": "Used by the devlore contract suite.",
            })),
        );
        match created {
            Ok(m) => m["number"]
                .as_u64()
                .ok_or_else(|| ForgeError::decode(format!("no number in {m}"))),
            // Another test created it first.
            Err(ForgeError::Rejected { status: 422, .. }) => {
                find()?.ok_or_else(|| ForgeError::not_found(MILESTONE))
            }
            Err(e) => Err(e),
        }
    }

    fn make_branch_with_commit(&self) -> Result<BranchCommit> {
        let base = self.base_branch();
        let base_ref = self.call(Method::Get, &format!("/git/ref/heads/{base}"), None)?;
        let base_sha = field(&base_ref, "/object/sha")?.to_string();

        let branch = self.unique("contract/branch");
        self.call(
            Method::Post,
            "/git/refs",
            Some(json!({ "ref": format!("refs/heads/{branch}"), "sha": base_sha })),
        )?;

        let name = branch.trim_start_matches("contract/");
        let path = format!("contract/{name}.txt");
        let lines: u64 = 3;
        let text: String = (1..=lines).map(|i| format!("line {i}\n")).collect();
        let put = self.call(
            Method::Put,
            &format!("/contents/{path}"),
            Some(json!({
                "message": format!("contract: add {path}"),
                "content": base64::engine::general_purpose::STANDARD.encode(text),
                "branch": branch,
            })),
        )?;
        let sha = field(&put, "/commit/sha")?.to_string();
        Ok(BranchCommit {
            branch,
            sha,
            path,
            lines,
        })
    }

    fn set_status(&self, sha: &str, name: &str, state: CheckState) -> Result<()> {
        self.call(
            Method::Post,
            &format!("/statuses/{sha}"),
            Some(json!({
                "state": state.as_str(),
                "context": name,
                "description": "devlore contract suite",
            })),
        )
        .map(|_| ())
    }

    fn edit_comment(&self, who: Who, comment_id: u64, body: &str) -> Result<()> {
        // GitHub stores seconds: make `updated_at` later than `created_at`.
        std::thread::sleep(Duration::from_millis(1100));
        let http = self.forge(who).http();
        let request = http
            .request(
                Method::Patch,
                &self.path(&format!("/issues/comments/{comment_id}")),
            )
            .json(&json!({ "body": body }))?;
        http.send(request).map(|_| ())
    }

    fn arm_comment_fault(&self, fault: CommentFault) -> Result<()> {
        match fault {
            CommentFault::AcceptThenTimeout => {
                self.faults.accept_then_timeout(Method::Post, "/comments")
            }
            CommentFault::BadGateway => {
                self.faults.fail_with_status(Method::Post, "/comments", 502)
            }
        }
        Ok(())
    }

    fn admin(&self) -> Option<&GitHubForge> {
        self.admin.as_ref()
    }

    fn shares_history(&self, a: &str, b: &str) -> Result<bool> {
        // GitHub answers 404 ("No common ancestor") for unrelated histories.
        match self.call(Method::Get, &format!("/compare/{b}...{a}"), None) {
            Ok(_) => Ok(true),
            Err(ForgeError::NotFound { .. }) => Ok(false),
            Err(e) => Err(e),
        }
    }

    fn seed_comments(&self, n: u64, bodies: &[String]) -> Result<()> {
        for body in bodies {
            self.agent
                .comment_create(n, &NewComment::plain(body.clone()))?;
            std::thread::sleep(SEED_PACE);
        }
        Ok(())
    }
}

fn fx() -> GitHubFixture {
    GitHubFixture::from_env()
}

// [#9-AC16] [#9-AC1]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITHUB=1 and run with --ignored"]
fn github_ac1_issue_round_trip() {
    contract::require_live("DEVLORE_LIVE_GITHUB");
    contract::ac1_issue_round_trip(&fx());
}

// [#9-AC16] [#9-AC2]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITHUB=1 and run with --ignored"]
fn github_ac2_comments_with_authors_and_edits() {
    contract::require_live("DEVLORE_LIVE_GITHUB");
    contract::ac2_comments_with_authors_and_edits(&fx());
}

// [#9-AC16] [#9-AC3]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITHUB=1 and run with --ignored"]
fn github_ac3_comment_create_is_idempotent() {
    contract::require_live("DEVLORE_LIVE_GITHUB");
    let fx = fx();
    contract::ac3_comment_create_is_idempotent(&fx);
    assert_eq!(fx.faults.armed(), 0, "every armed fault was hit");
}

// [#9-AC16] [#9-AC4]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITHUB=1 and run with --ignored"]
fn github_ac4_labels() {
    contract::require_live("DEVLORE_LIVE_GITHUB");
    contract::ac4_labels(&fx());
}

// [#9-AC16] [#9-AC5]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITHUB=1 and run with --ignored"]
fn github_ac5_comments_paginate() {
    contract::require_live("DEVLORE_LIVE_GITHUB");
    contract::ac5_comments_paginate(&fx());
}

// [#9-AC16] [#9-AC6]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITHUB=1 and run with --ignored"]
fn github_ac6_blockers() {
    contract::require_live("DEVLORE_LIVE_GITHUB");
    contract::ac6_blockers(&fx());
}

// [#9-AC16] [#9-AC7]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITHUB=1 and run with --ignored"]
fn github_ac7_children() {
    contract::require_live("DEVLORE_LIVE_GITHUB");
    let fx = fx();
    assert!(fx.agent().capabilities().native_sub_issues);
    contract::ac7_children(&fx);
}

// [#9-AC16] [#9-AC8]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITHUB=1 and run with --ignored"]
fn github_ac8_pr_create_and_get() {
    contract::require_live("DEVLORE_LIVE_GITHUB");
    contract::ac8_pr_create_and_get(&fx());
}

// [#9-AC16] [#9-AC9]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITHUB=1 and run with --ignored"]
fn github_ac9_merge_checks_the_head() {
    contract::require_live("DEVLORE_LIVE_GITHUB");
    contract::ac9_merge_checks_the_head(&fx());
}

// [#9-AC16] [#9-AC10]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITHUB=1 and run with --ignored"]
fn github_ac10_review_with_inline_comments() {
    contract::require_live("DEVLORE_LIVE_GITHUB");
    let fx = fx();
    assert!(!fx.reviewer().capabilities().native_review_state);
    contract::ac10_review_with_inline_comments(&fx);
}

// [#9-AC16] [#9-AC11]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITHUB=1 and run with --ignored"]
fn github_ac11_statuses() {
    contract::require_live("DEVLORE_LIVE_GITHUB");
    contract::ac11_statuses(&fx());
}

#[test]
#[ignore = "live: set DEVLORE_LIVE_GITHUB=1 and run with --ignored"]
fn github_own_permission_allows_writes() {
    contract::require_live("DEVLORE_LIVE_GITHUB");
    contract::own_permission_allows_writes(&fx());
}

#[test]
#[ignore = "live: set DEVLORE_LIVE_GITHUB=1 and run with --ignored"]
fn github_file_get_reads_one_branch() {
    contract::require_live("DEVLORE_LIVE_GITHUB");
    contract::file_get_reads_one_branch(&fx());
}

#[test]
#[ignore = "live: set DEVLORE_LIVE_GITHUB=1 and run with --ignored"]
fn github_orphan_branch_shares_no_history() {
    contract::require_live("DEVLORE_LIVE_GITHUB");
    contract::orphan_branch_shares_no_history(&fx());
}

#[test]
#[ignore = "live: set DEVLORE_LIVE_GITHUB=1 and run with --ignored"]
fn github_file_put_creates_and_replaces() {
    contract::require_live("DEVLORE_LIVE_GITHUB");
    contract::file_put_creates_and_replaces(&fx());
}

#[test]
#[ignore = "live: set DEVLORE_LIVE_GITHUB=1 and run with --ignored"]
fn github_labels_read_back() {
    contract::require_live("DEVLORE_LIVE_GITHUB");
    contract::labels_read_back(&fx());
}

#[test]
#[ignore = "live: set DEVLORE_LIVE_GITHUB=1 and run with --ignored"]
fn github_protection_round_trips() {
    contract::require_live("DEVLORE_LIVE_GITHUB");
    contract::protection_round_trips(&fx());
}

#[test]
#[ignore = "live: set DEVLORE_LIVE_GITHUB=1 and run with --ignored"]
fn github_pr_list_files_and_milestones() {
    contract::require_live("DEVLORE_LIVE_GITHUB");
    contract::pr_list_files_and_milestones(&fx());
}

#[test]
#[ignore = "live: set DEVLORE_LIVE_GITHUB=1 and run with --ignored"]
fn github_branch_merge_keeps_a_branch_up_to_date() {
    contract::require_live("DEVLORE_LIVE_GITHUB");
    contract::branch_merge_keeps_a_branch_up_to_date(&fx());
}

#[test]
#[ignore = "live: set DEVLORE_LIVE_GITHUB=1 and run with --ignored"]
fn github_file_create_never_replaces() {
    contract::require_live("DEVLORE_LIVE_GITHUB");
    contract::file_create_never_replaces(&fx());
}
