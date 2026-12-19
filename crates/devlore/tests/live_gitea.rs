//! `live` tests for issue #13 (AC9, AC10): `forge setup` and `forge
//! protect` run in-process against a real Gitea, each on a new repository
//! of its own.
//!
//! Every test is `#[ignore]`d, so a plain `cargo test` sends nothing. Run
//! them with `--ignored` and `DEVLORE_LIVE_GITEA=1`; `--ignored` without
//! the variable fails each test before any request. The Gitea is the one
//! `crates/devlore-forge/tests/contract_gitea.rs` describes (Docker Gitea
//! 28.4.0, users `agent`, `reviewer` and the admin `david`, an org `test`):
//!
//! ```text
//! DEVLORE_LIVE_GITEA=1 \
//! DEVLORE_LIVE_GITEA_AGENT_TOKEN=… DEVLORE_LIVE_GITEA_REVIEWER_TOKEN=… \
//! DEVLORE_LIVE_GITEA_ADMIN_TOKEN=… \
//!   cargo test -p devlore --test live_gitea -- --ignored
//! ```
//!
//! `DEVLORE_LIVE_GITEA_URL` (default `http://localhost:3000`) and
//! `DEVLORE_LIVE_GITEA_ORG` (default `test`) say where. The admin token is
//! the human's: it creates the repository and applies protection; the
//! assets branch is pushed with git as the human, as `forge setup` does on
//! Gitea.

use std::path::Path;
use std::sync::Arc;

use devlore::build_cmd::PolicyFn;
use devlore::config_cmd::{self, Failure};
use devlore::content::Source;
use devlore::forge_cmd::{self, Setup};
use devlore_core::config::{Config, FileInput, Inputs};
use devlore_forge::gitea::GiteaForge;
use devlore_forge::http::{HttpClient, Method, ReqwestTransport, Token};
use devlore_forge::{BranchStart, Forge, MergeMethod, NewPr};
use serde_json::{Value, json};

const LIVE: &str = "DEVLORE_LIVE_GITEA";

fn require_live() {
    assert!(
        std::env::var(LIVE).is_ok_and(|v| v == "1"),
        "live test run without {LIVE}=1: set it (and the token variables) to run against a \
         live Gitea; nothing was sent"
    );
}

/// A name no earlier run used.
fn unique() -> String {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("{nanos:x}{:x}", std::process::id())
}

fn env_or(name: &str, default: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| default.to_string())
}

fn token(name: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| panic!("{name} must be set when {LIVE}=1"))
}

/// A new repository on the live Gitea, with `agent` and `reviewer` as write
/// collaborators, and handles as each account.
struct Live {
    url: String,
    org: String,
    repo: String,
    admin_token: String,
    admin: GiteaForge,
    agent: GiteaForge,
    reviewer: GiteaForge,
    raw: HttpClient,
    checkout: tempfile::TempDir,
}

impl Live {
    fn new(dependencies: bool) -> Self {
        let url = env_or("DEVLORE_LIVE_GITEA_URL", "http://localhost:3000");
        let org = env_or("DEVLORE_LIVE_GITEA_ORG", "test");
        let api = GiteaForge::api_url(&url);
        let transport = Arc::new(ReqwestTransport::new().expect("HTTP client"));
        let client = |t: &str| {
            HttpClient::new(transport.clone(), &api)
                .with_token(GiteaForge::TOKEN_SCHEME, Token::new(t))
        };
        let admin_token = token("DEVLORE_LIVE_GITEA_ADMIN_TOKEN");
        let raw = client(&admin_token);
        let repo = format!("devlore-setup-{}", unique());
        let _: Value = raw
            .send_json(
                Method::Post,
                &format!("/orgs/{org}/repos"),
                &json!({ "name": repo, "auto_init": true, "default_branch": "main" }),
            )
            .expect("creating the repository");
        let _: Value = raw
            .send_json(
                Method::Patch,
                &format!("/repos/{org}/{repo}"),
                // Gitea applies `internal_tracker` only with `has_issues`.
                &json!({ "has_issues": true, "internal_tracker": {
                    "enable_issue_dependencies": dependencies,
                    "enable_time_tracker": false,
                    "allow_only_contributors_to_track_time": false } }),
            )
            .expect("setting issue dependencies");
        for user in ["agent", "reviewer"] {
            raw.send(
                raw.request(
                    Method::Put,
                    &format!("/repos/{org}/{repo}/collaborators/{user}"),
                )
                .json(&json!({ "permission": "write" }))
                .unwrap(),
            )
            .expect("adding a collaborator");
        }
        let forge = |t: &str| GiteaForge::new(client(t), &org, &repo);
        let live = Live {
            admin: forge(&admin_token),
            agent: forge(&token("DEVLORE_LIVE_GITEA_AGENT_TOKEN")),
            reviewer: forge(&token("DEVLORE_LIVE_GITEA_REVIEWER_TOKEN")),
            url,
            org,
            repo,
            admin_token,
            raw,
            checkout: tempfile::tempdir().unwrap(),
        };
        live.clone_checkout();
        live
    }

    /// The project config, committed to `main` as the human.
    fn shared(&self) -> String {
        format!(
            "version: 1\nextends: base\nforge: {{ kind: gitea, url: {}, repo: {}/{} }}\n\
             identities:\n  agent: {{ user: agent }}\n  reviewer: {{ user: reviewer }}\n",
            self.url, self.org, self.repo
        )
    }

    /// A checkout whose `origin` carries the human's credentials, as a
    /// developer's own clone would.
    fn clone_checkout(&self) {
        let host = self
            .url
            .trim_start_matches("http://")
            .trim_start_matches("https://");
        let scheme = if self.url.starts_with("https") {
            "https"
        } else {
            "http"
        };
        let remote = format!(
            "{scheme}://david:{}@{host}/{}/{}.git",
            self.admin_token, self.org, self.repo
        );
        let out = std::process::Command::new("git")
            .args(["clone", "-q", &remote])
            .arg(self.checkout.path().join("repo"))
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git clone: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn root(&self) -> std::path::PathBuf {
        self.checkout.path().join("repo")
    }

    fn config(&self) -> Config {
        let text = format!("{}human: {{ user: david }}\n", self.shared());
        let inputs = Inputs {
            project: Some(FileInput {
                path: ".devlore/config.yaml".into(),
                id: ".devlore/config.yaml".into(),
                text,
            }),
            ..Inputs::default()
        };
        match config_cmd::resolve_inputs(&inputs, Path::new("."), Source::Bundled) {
            Ok(r) => r.config,
            Err(Failure::Message(t) | Failure::Rendered(t)) => panic!("{t}"),
            Err(Failure::Silent) => panic!("config"),
        }
    }

    fn protection(&self, pattern: &str) -> Value {
        let name: String = pattern
            .bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
                    (b as char).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect();
        self.raw
            .get_json(&format!(
                "/repos/{}/{}/branch_protections/{name}",
                self.org, self.repo
            ))
            .expect("reading protection")
    }
}

fn policy(forge: &dyn Forge, branch: &str, text: Option<&str>) -> Result<Config, Failure> {
    Ok(config_cmd::resolve_for_branch_with(
        Inputs::default(),
        Path::new("."),
        Source::Bundled,
        forge,
        branch,
        text,
    )?
    .config)
}

const POLICY: PolicyFn<'static> = &policy;

fn setup(live: &Live, protect: bool) -> devlore::Output {
    let root = live.root();
    let repo = format!("{}/{}", live.org, live.repo);
    let orphan = |branch: &str, files: &[(String, Vec<u8>)], message: &str| {
        forge_cmd::git_orphan(&root, &live.url, &repo, branch, files, message)
    };
    let s = Setup {
        agent: &live.agent,
        identities: vec![
            (
                "agent".into(),
                Ok(Box::new(live.agent.clone()) as Box<dyn Forge>),
            ),
            (
                "reviewer".into(),
                Ok(Box::new(live.reviewer.clone()) as Box<dyn Forge>),
            ),
        ],
        human: protect.then(|| Ok(Box::new(live.admin.clone()) as Box<dyn Forge>)),
        humans: Vec::new(),
        orphan: &orphan,
    };
    forge_cmd::setup(&s, &live.config(), POLICY, protect).expect("setup runs")
}

// [#13-AC9]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
fn gitea_setup_reports_disabled_dependencies_and_exits_1() {
    require_live();
    let live = Live::new(false);
    live.admin
        .file_put(
            "main",
            ".devlore/config.yaml",
            live.shared().as_bytes(),
            "devlore config",
        )
        .unwrap();
    let out = setup(&live, false);
    assert!(!out.success, "{}", out.stdout);
    assert!(
        out.stdout.contains(
            "✗ issue dependencies are disabled: Settings › Repository › Enable issue dependencies"
        ),
        "{}",
        out.stdout
    );
    // Everything else worked: labels, the assets branch (pushed with git:
    // Gitea's API can't make an orphan), the identities.
    assert!(
        out.stdout.contains("Labels      ✓ labels: 12 created"),
        "{}",
        out.stdout
    );
    assert!(
        out.stdout
            .contains("✓ assets branch devlore-assets created (git push)"),
        "{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("✓ agent (agent, write)"),
        "{}",
        out.stdout
    );
    assert!(out.stdout.ends_with("1 failed\n"), "{}", out.stdout);
    // The assets branch shares no commit with main.
    let commits = |branch: &str| -> Vec<String> {
        let list: Vec<Value> = live
            .raw
            .get_json(&format!(
                "/repos/{}/{}/commits?sha={branch}&limit=50&stat=false",
                live.org, live.repo
            ))
            .unwrap();
        list.iter()
            .map(|c| c["sha"].as_str().unwrap().to_string())
            .collect()
    };
    let assets = commits("devlore-assets");
    assert_eq!(assets.len(), 1);
    assert!(!commits("main").contains(&assets[0]));
    // A second run changes nothing and still reports the setting.
    let again = setup(&live, false);
    assert!(
        again.stdout.contains("✓ 12 labels up to date"),
        "{}",
        again.stdout
    );
    assert!(
        again.stdout.contains("✓ assets branch devlore-assets\n"),
        "{}",
        again.stdout
    );
    assert!(!again.success);
}

// [#13-AC10]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
fn gitea_protect_makes_main_need_the_humans_native_approval_and_lets_the_agent_merge() {
    require_live();
    let live = Live::new(true);
    live.admin
        .file_put(
            "main",
            ".devlore/config.yaml",
            live.shared().as_bytes(),
            "devlore config",
        )
        .unwrap();
    let out = forge_cmd::protect_cmd(&live.admin, &live.config(), POLICY, &[]).unwrap();
    assert!(out.success, "{}", out.stdout);

    let main = live.protection("main");
    assert_eq!(main["enable_merge_whitelist"], true);
    // The agent merges through devlore (ADR 0008), so it is on the merge
    // whitelist; only the human's approval counts.
    assert_eq!(main["merge_whitelist_usernames"], json!(["agent", "david"]));
    assert_eq!(main["enable_push"], false);
    assert_eq!(main["required_approvals"], 1);
    assert_eq!(main["enable_approvals_whitelist"], true);
    assert_eq!(main["approvals_whitelist_username"], json!(["david"]));
    assert_eq!(main["dismiss_stale_approvals"], true);
    assert_eq!(main["block_on_rejected_reviews"], true);
    let milestone = live.protection("milestone/*");
    assert_eq!(milestone["enable_merge_whitelist"], true);
    let mergers = milestone["merge_whitelist_usernames"].as_array().unwrap();
    assert!(mergers.contains(&json!("agent")), "{milestone}");
    assert!(!mergers.contains(&json!("reviewer")), "{milestone}");

    // The protection holds against the agent identity: it can't push to
    // main, and can't merge its PR into main with only the reviewer's
    // native approval.
    assert!(
        live.agent
            .file_put("main", "agent.txt", b"x\n", "agent pushes to main")
            .is_err(),
        "the agent pushed to main"
    );
    let branch = format!("task/1-{}", unique());
    live.agent
        .branch_create(&branch, &BranchStart::From("main".into()))
        .unwrap();
    live.agent
        .file_put(&branch, "feature.txt", b"one\ntwo\n", "a feature")
        .unwrap();
    let pr = live
        .agent
        .pr_create(&NewPr {
            title: "A feature".into(),
            body: "Closes #1".into(),
            head: branch.clone(),
            base: "main".into(),
        })
        .unwrap();
    let _ = live.reviewer.review_submit(
        pr.number,
        &devlore_forge::NewReview {
            body: devlore_forge::NewComment::plain("LGTM"),
            state: devlore_forge::ReviewState::Approve,
            comments: Vec::new(),
        },
    );
    let head = live.agent.pr_get(pr.number).unwrap().head_sha;
    let merged = live.agent.merge(pr.number, MergeMethod::Squash, &head);
    // The refusal is one `devlore pr merge` explains with the human's
    // native approval as the remedy.
    assert!(
        matches!(
            merged,
            Err(devlore_forge::ForgeError::NotMergeable { .. }
                | devlore_forge::ForgeError::Forbidden { .. })
        ),
        "the agent merged into main, or the refusal isn't one pr merge explains: {merged:?}"
    );
    // Once the human approved natively, the agent merges: what `devlore pr
    // merge` does after its gates pass (the forge merge as the agent
    // identity; driving the whole command live would need a full spec and
    // review history).
    live.admin
        .review_submit(
            pr.number,
            &devlore_forge::NewReview {
                body: devlore_forge::NewComment::plain("Approved."),
                state: devlore_forge::ReviewState::Approve,
                comments: Vec::new(),
            },
        )
        .unwrap();
    live.agent
        .merge(pr.number, MergeMethod::Squash, &head)
        .expect("the agent merges once the human approved natively");

    // Running again changes nothing.
    let again = forge_cmd::protect_cmd(&live.admin, &live.config(), POLICY, &[]).unwrap();
    assert!(
        again.stdout.contains("✓ main: up to date"),
        "{}",
        again.stdout
    );
    assert_eq!(
        live.protection("main")["merge_whitelist_usernames"],
        json!(["agent", "david"])
    );
}

/// A glob rule that already protects `main` is never hidden by a new
/// `main` rule: Gitea applies one rule per branch.
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITEA=1 and run with --ignored"]
fn gitea_protect_leaves_main_alone_when_a_glob_rule_covers_it() {
    require_live();
    let live = Live::new(true);
    live.admin
        .file_put(
            "main",
            ".devlore/config.yaml",
            live.shared().as_bytes(),
            "devlore config",
        )
        .unwrap();
    let _: Value = live
        .raw
        .send_json(
            Method::Post,
            &format!("/repos/{}/{}/branch_protections", live.org, live.repo),
            &json!({ "rule_name": "ma*", "required_approvals": 2 }),
        )
        .unwrap();
    let out = forge_cmd::protect_cmd(&live.admin, &live.config(), POLICY, &[]).unwrap();
    assert!(!out.success, "{}", out.stdout);
    assert!(
        out.stdout
            .contains("✗ main: not changed: protection rule(s) ma* also match it"),
        "{}",
        out.stdout
    );
    assert_eq!(live.admin.protection_get("main").unwrap(), None);
    assert_eq!(live.protection("ma*")["required_approvals"], 2);
    // milestone/* doesn't overlap it and is protected.
    assert_eq!(
        live.protection("milestone/*")["enable_merge_whitelist"],
        true
    );
}

// [#15-AC8]
#[test]
#[ignore = "live: needs DEVLORE_LIVE_GITEA=1 and a Gitea in Docker"]
fn a_40_mb_video_goes_to_the_assets_branch_by_git_push_and_its_link_works() {
    require_live();
    let live = Live::new(true);
    let out = setup(&live, false);
    assert!(out.stdout.contains("assets branch"), "{}", out.stdout);
    let config = live.config();
    let dir = tempfile::tempdir().unwrap();
    let video = dir.path().join("walkthrough.mp4");
    // 40 MB that doesn't compress away.
    let mut bytes = Vec::with_capacity(40 * 1024 * 1024);
    let mut x: u64 = 0x9e37_79b9_7f4a_7c15;
    while bytes.len() < 40 * 1024 * 1024 {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        bytes.extend_from_slice(&x.to_le_bytes());
    }
    std::fs::write(&video, &bytes).unwrap();
    let agent_token = token("DEVLORE_LIVE_GITEA_AGENT_TOKEN");
    let push = |branch: &str, dir: &str, name: &str, file: &Path| {
        let target = devlore::asset_cmd::push_target(&config, "agent", &agent_token)
            .map_err(|_| "push target".to_string())?;
        devlore::asset_cmd::git_push_large(&target, branch, dir, name, file)
    };
    let out = devlore::asset_cmd::put(
        &live.agent,
        &config,
        42,
        &video,
        "qa",
        devlore_core::assets::CONTENTS_LIMIT,
        &push,
    )
    .unwrap_or_else(|_| panic!("asset put failed"));
    let mut lines = out.stdout.lines();
    assert_eq!(
        lines.next().unwrap(),
        "Uploaded issues/42/qa/walkthrough.mp4 to devlore-assets (git push)"
    );
    let markdown = lines.next().unwrap();
    let link = markdown
        .strip_prefix("![walkthrough](")
        .and_then(|l| l.strip_suffix(')'))
        .unwrap();
    assert_eq!(
        link,
        format!(
            "{}/{}/{}/raw/branch/devlore-assets/issues/42/qa/walkthrough.mp4",
            live.url, live.org, live.repo
        )
    );
    // The printed link serves the file (with the agent's token: the
    // repository may be private).
    let got = reqwest::blocking::Client::new()
        .get(link)
        .header("Authorization", format!("token {agent_token}"))
        .send()
        .unwrap();
    assert!(got.status().is_success(), "{}", got.status());
    assert_eq!(got.bytes().unwrap().len(), bytes.len());
}
