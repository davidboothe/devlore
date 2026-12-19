//! The forge contract suite live against Gitea (issue #9, AC15): one test
//! per AC1–AC11.
//!
//! Every test is `#[ignore]`d, so a plain `cargo test` lists them as
//! ignored and sends nothing. Run them with `--ignored` and
//! `DEVLORE_LIVE_GITEA=1`; `--ignored` without the variable fails each test
//! at once, before any request, rather than passing untested.
//!
//! # Setting up the Gitea
//!
//! A Docker Gitea 28.4.0 with users `agent`, `reviewer` and an admin
//! `david`, and a repo `test/devlore-contract` with issue dependencies on:
//!
//! ```text
//! docker run -d --name devlore-gitea -p 3000:3000 \
//!   -e GITEA__security__INSTALL_LOCK=true \
//!   -e GITEA__database__DB_TYPE=sqlite3 \
//!   gitea/gitea:28.4.0
//!
//! # users (inside the container, as the git user)
//! docker exec -u git devlore-gitea gitea admin user create \
//!   --username david --password '…' --email david@example.test --admin --must-change-password=false
//! docker exec -u git devlore-gitea gitea admin user create \
//!   --username agent --password '…' --email agent@example.test --must-change-password=false
//! docker exec -u git devlore-gitea gitea admin user create \
//!   --username reviewer --password '…' --email reviewer@example.test --must-change-password=false
//!
//! # one token per user, scopes write:repository,write:issue,read:user
//! docker exec -u git devlore-gitea gitea admin user generate-access-token \
//!   --username agent --token-name devlore --scopes write:repository,write:issue,read:user --raw
//! # (same for reviewer and david)
//!
//! # as david: an org `test`, the repo with a `main` branch (auto-init),
//! # issue dependencies enabled, agent and reviewer as write collaborators
//! curl -X POST -H "Authorization: token $DAVID" -H 'Content-Type: application/json' \
//!   http://localhost:3000/api/v1/orgs -d '{"username":"test"}'
//! curl -X POST -H "Authorization: token $DAVID" -H 'Content-Type: application/json' \
//!   http://localhost:3000/api/v1/orgs/test/repos \
//!   -d '{"name":"devlore-contract","auto_init":true,"default_branch":"main"}'
//! curl -X PATCH -H "Authorization: token $DAVID" -H 'Content-Type: application/json' \
//!   http://localhost:3000/api/v1/repos/test/devlore-contract \
//!   -d '{"internal_tracker":{"enable_issue_dependencies":true,"enable_time_tracker":false,"allow_only_contributors_to_track_time":false}}'
//! for u in agent reviewer; do
//!   curl -X PUT -H "Authorization: token $DAVID" -H 'Content-Type: application/json' \
//!     http://localhost:3000/api/v1/repos/test/devlore-contract/collaborators/$u \
//!     -d '{"permission":"write"}'
//! done
//! ```
//!
//! # Running
//!
//! ```text
//! DEVLORE_LIVE_GITEA=1 \
//! DEVLORE_LIVE_GITEA_AGENT_TOKEN=… DEVLORE_LIVE_GITEA_REVIEWER_TOKEN=… \
//! DEVLORE_LIVE_GITEA_ADMIN_TOKEN=… \
//!   cargo test -p devlore-forge --test contract_gitea -- --ignored
//! ```
//!
//! | Variable | Default | |
//! | --- | --- | --- |
//! | `DEVLORE_LIVE_GITEA` | unset | must be `1` when run with `--ignored` |
//! | `DEVLORE_LIVE_GITEA_URL` | `http://localhost:3000` | the Gitea, without `/api/v1` |
//! | `DEVLORE_LIVE_GITEA_REPO` | `test/devlore-contract` | `owner/repo` |
//! | `DEVLORE_LIVE_GITEA_AGENT_TOKEN` | required | the `agent` account |
//! | `DEVLORE_LIVE_GITEA_REVIEWER_TOKEN` | required | the `reviewer` account |
//! | `DEVLORE_LIVE_GITEA_ADMIN_TOKEN` | optional | used by fixture hooks instead of the agent's token (milestone, branches, statuses) when set |
//!
//! Every test makes its own issues, branches and PRs with unique names, so
//! the suite runs in parallel and can be rerun against the same repo. The
//! fixture creates an open `contract` milestone the first time.

use std::sync::Arc;
use std::time::Duration;

use base64::Engine;
use serde::Deserialize;
use serde_json::json;

use devlore_forge::contract::{self, BranchCommit, CommentFault, ContractFixture, Who};
use devlore_forge::gitea::GiteaForge;
use devlore_forge::http::{FaultTransport, HttpClient, Method, ReqwestTransport, Token, Transport};
use devlore_forge::{CheckState, ForgeError, Result};

const LIVE: &str = "DEVLORE_LIVE_GITEA";

/// Two Gitea handles on the live repo plus raw clients for the hooks.
struct GiteaFixture {
    agent: GiteaForge,
    reviewer: GiteaForge,
    /// The agent's transport, for AC3's injected faults.
    faults: Arc<FaultTransport>,
    /// Raw clients for what the `Forge` trait can't do.
    agent_http: HttpClient,
    reviewer_http: HttpClient,
    /// The admin's client when a token is given, else the agent's.
    hooks_http: HttpClient,
    /// A handle as the admin, when its token is given.
    admin: Option<GiteaForge>,
    owner: String,
    repo: String,
    base: String,
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn token(name: &str) -> Token {
    match std::env::var(name) {
        Ok(v) if !v.trim().is_empty() => Token::new(v),
        _ => panic!("{name} must be set when {LIVE}=1"),
    }
}

fn client(transport: Arc<dyn Transport>, api: &str, token: Token) -> HttpClient {
    HttpClient::new(transport, api).with_token(GiteaForge::TOKEN_SCHEME, token)
}

impl GiteaFixture {
    /// The fixture for the live Gitea named by the environment. Tests call
    /// it only after `contract::require_live`.
    fn live() -> Self {
        let api = GiteaForge::api_url(&env_or("DEVLORE_LIVE_GITEA_URL", "http://localhost:3000"));
        let full = env_or("DEVLORE_LIVE_GITEA_REPO", "test/devlore-contract");
        let (owner, repo) = full
            .split_once('/')
            .unwrap_or_else(|| panic!("DEVLORE_LIVE_GITEA_REPO `{full}` is not owner/repo"));
        let real: Arc<dyn Transport> = Arc::new(ReqwestTransport::new().expect("HTTP client"));
        let faults = Arc::new(FaultTransport::new(real.clone()));
        let agent_token = token("DEVLORE_LIVE_GITEA_AGENT_TOKEN");
        let agent_http = client(faults.clone(), &api, agent_token.clone());
        let reviewer_http = client(
            real.clone(),
            &api,
            token("DEVLORE_LIVE_GITEA_REVIEWER_TOKEN"),
        );
        let admin_http = match std::env::var("DEVLORE_LIVE_GITEA_ADMIN_TOKEN") {
            Ok(v) if !v.trim().is_empty() => Some(client(real.clone(), &api, Token::new(v))),
            _ => None,
        };
        let hooks_http = admin_http
            .clone()
            .unwrap_or_else(|| client(real, &api, agent_token));
        #[derive(Deserialize)]
        struct Repo {
            default_branch: String,
        }
        let info: Repo = hooks_http
            .get_json(&format!("/repos/{owner}/{repo}"))
            .unwrap_or_else(|e| panic!("reading {full}: {e}"));
        GiteaFixture {
            agent: GiteaForge::new(agent_http.clone(), owner, repo),
            reviewer: GiteaForge::new(reviewer_http.clone(), owner, repo),
            faults,
            agent_http,
            reviewer_http,
            hooks_http,
            admin: admin_http.map(|http| GiteaForge::new(http, owner, repo)),
            owner: owner.to_string(),
            repo: repo.to_string(),
            base: info.default_branch,
        }
    }

    fn repo_path(&self, rest: &str) -> String {
        format!("/repos/{}/{}{rest}", self.owner, self.repo)
    }
}

impl ContractFixture for GiteaFixture {
    type Forge = GiteaForge;

    fn agent(&self) -> &GiteaForge {
        &self.agent
    }

    fn reviewer(&self) -> &GiteaForge {
        &self.reviewer
    }

    fn base_branch(&self) -> String {
        self.base.clone()
    }

    fn milestone(&self) -> Result<u64> {
        #[derive(Deserialize)]
        struct Ms {
            id: u64,
            title: String,
        }
        let find = || -> Result<Option<u64>> {
            let all: Vec<Ms> = self
                .hooks_http
                .get_all(&self.repo_path("/milestones?state=open&limit=50"))?;
            Ok(all
                .into_iter()
                .filter(|m| m.title == "contract")
                .map(|m| m.id)
                .min())
        };
        if let Some(id) = find()? {
            return Ok(id);
        }
        let _: serde_json::Value = self.hooks_http.send_json(
            Method::Post,
            &self.repo_path("/milestones"),
            &json!({ "title": "contract", "description": "devlore contract suite" }),
        )?;
        // Parallel tests may both create one; all agree on the lowest id.
        find()?.ok_or_else(|| ForgeError::not_found("the contract milestone"))
    }

    fn make_branch_with_commit(&self) -> Result<BranchCommit> {
        #[derive(Deserialize)]
        struct Commit {
            sha: String,
        }
        #[derive(Deserialize)]
        struct Created {
            commit: Commit,
        }
        let branch = self.unique("contract/branch");
        let path = format!("contract/{}.txt", branch.trim_start_matches("contract/"));
        let text = format!("first line of {branch}\nsecond line\nthird line\n");
        let created: Created = self.hooks_http.send_json(
            Method::Post,
            &self.repo_path(&format!("/contents/{path}")),
            &json!({
                "content": base64::engine::general_purpose::STANDARD.encode(text),
                "message": format!("contract: add {path}"),
                "branch": self.base,
                "new_branch": branch,
            }),
        )?;
        Ok(BranchCommit {
            branch,
            sha: created.commit.sha,
            path,
            lines: 3,
        })
    }

    fn set_status(&self, sha: &str, name: &str, state: CheckState) -> Result<()> {
        let _: serde_json::Value = self.hooks_http.send_json(
            Method::Post,
            &self.repo_path(&format!("/statuses/{sha}")),
            &json!({ "state": state.as_str(), "context": name, "description": "devlore contract suite" }),
        )?;
        Ok(())
    }

    fn edit_comment(&self, who: Who, comment_id: u64, body: &str) -> Result<()> {
        // Gitea stores whole seconds: make `updated_at` later than `created_at`.
        std::thread::sleep(Duration::from_millis(1100));
        let http = match who {
            Who::Agent => &self.agent_http,
            Who::Reviewer => &self.reviewer_http,
        };
        let _: serde_json::Value = http.send_json(
            Method::Patch,
            &self.repo_path(&format!("/issues/comments/{comment_id}")),
            &json!({ "body": body }),
        )?;
        Ok(())
    }

    fn shares_history(&self, a: &str, b: &str) -> Result<bool> {
        #[derive(Deserialize)]
        struct Commit {
            sha: String,
        }
        let commits = |branch: &str| -> Result<Vec<String>> {
            let list: Vec<Commit> = self
                .hooks_http
                .get_json(&self.repo_path(&format!("/commits?sha={branch}&limit=50&stat=false")))?;
            Ok(list.into_iter().map(|c| c.sha).collect())
        };
        let a = commits(a)?;
        Ok(commits(b)?.iter().any(|sha| a.contains(sha)))
    }

    fn admin(&self) -> Option<&GiteaForge> {
        self.admin.as_ref()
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
}

// [#9-AC15] [#9-AC1]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
fn gitea_ac1_issue_round_trip() {
    contract::require_live(LIVE);
    let fx = GiteaFixture::live();
    contract::ac1_issue_round_trip(&fx);
}

// [#9-AC15] [#9-AC2]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
fn gitea_ac2_comments_with_authors_and_edits() {
    contract::require_live(LIVE);
    let fx = GiteaFixture::live();
    contract::ac2_comments_with_authors_and_edits(&fx);
}

// [#9-AC15] [#9-AC3]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
fn gitea_ac3_comment_create_is_idempotent() {
    contract::require_live(LIVE);
    let fx = GiteaFixture::live();
    contract::ac3_comment_create_is_idempotent(&fx);
    assert_eq!(fx.faults.armed(), 0, "every armed fault was hit");
}

// [#9-AC15] [#9-AC4]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
fn gitea_ac4_labels() {
    contract::require_live(LIVE);
    let fx = GiteaFixture::live();
    contract::ac4_labels(&fx);
}

// [#9-AC15] [#9-AC5]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
fn gitea_ac5_comments_paginate() {
    contract::require_live(LIVE);
    let fx = GiteaFixture::live();
    contract::ac5_comments_paginate(&fx);
}

// [#9-AC15] [#9-AC6]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
fn gitea_ac6_blockers() {
    contract::require_live(LIVE);
    let fx = GiteaFixture::live();
    contract::ac6_blockers(&fx);
}

// [#9-AC15] [#9-AC7]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
fn gitea_ac7_children() {
    contract::require_live(LIVE);
    let fx = GiteaFixture::live();
    contract::ac7_children(&fx);
}

// [#9-AC15] [#9-AC8]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
fn gitea_ac8_pr_create_and_get() {
    contract::require_live(LIVE);
    let fx = GiteaFixture::live();
    contract::ac8_pr_create_and_get(&fx);
}

// [#9-AC15] [#9-AC9]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
fn gitea_ac9_merge_checks_the_head() {
    contract::require_live(LIVE);
    let fx = GiteaFixture::live();
    contract::ac9_merge_checks_the_head(&fx);
}

// [#9-AC15] [#9-AC10]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
fn gitea_ac10_review_with_inline_comments() {
    contract::require_live(LIVE);
    let fx = GiteaFixture::live();
    contract::ac10_review_with_inline_comments(&fx);
}

// [#9-AC15] [#9-AC11]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
fn gitea_ac11_statuses() {
    contract::require_live(LIVE);
    let fx = GiteaFixture::live();
    contract::ac11_statuses(&fx);
}

#[test]
#[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
fn gitea_own_permission_allows_writes() {
    contract::require_live(LIVE);
    let fx = GiteaFixture::live();
    contract::own_permission_allows_writes(&fx);
}

#[test]
#[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
fn gitea_file_get_reads_one_branch() {
    contract::require_live(LIVE);
    let fx = GiteaFixture::live();
    contract::file_get_reads_one_branch(&fx);
}

#[test]
#[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
fn gitea_orphan_branch_is_unsupported_and_writes_nothing() {
    contract::require_live(LIVE);
    contract::orphan_branch_shares_no_history(&GiteaFixture::live());
}

#[test]
#[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
fn gitea_branch_create_from_base() {
    contract::require_live(LIVE);
    contract::branch_create_from_base(&GiteaFixture::live());
}

#[test]
#[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
fn gitea_file_put_creates_and_replaces() {
    contract::require_live(LIVE);
    contract::file_put_creates_and_replaces(&GiteaFixture::live());
}

#[test]
#[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
fn gitea_protection_round_trips() {
    contract::require_live(LIVE);
    contract::protection_round_trips(&GiteaFixture::live());
}

#[test]
#[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
fn gitea_labels_read_back() {
    contract::require_live(LIVE);
    contract::labels_read_back(&GiteaFixture::live());
}

#[test]
#[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
fn gitea_pr_list_files_and_milestones() {
    contract::require_live(LIVE);
    contract::pr_list_files_and_milestones(&GiteaFixture::live());
}

#[test]
#[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
fn gitea_branch_merge_keeps_a_branch_up_to_date() {
    contract::require_live(LIVE);
    contract::branch_merge_keeps_a_branch_up_to_date(&GiteaFixture::live());
}

#[test]
#[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
fn gitea_file_create_never_replaces() {
    contract::require_live(LIVE);
    contract::file_create_never_replaces(&GiteaFixture::live());
}
