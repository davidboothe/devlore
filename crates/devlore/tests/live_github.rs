//! `live` test for issue #13's AC10 on GitHub: `forge protect` run
//! in-process against a scratch GitHub repository writes the ruleset
//! `devlore: main` requiring a pull request with an approving review.
//!
//! `#[ignore]`d: run with `--ignored` and `DEVLORE_LIVE_GITHUB=1`, which
//! fails at once without the variable, before any request.
//!
//! ```text
//! DEVLORE_LIVE_GITHUB=1 \
//! DEVLORE_LIVE_GITHUB_REPO=owner/devlore-scratch \
//! DEVLORE_LIVE_GITHUB_AGENT_LOGIN=devlore-bot \
//! DEVLORE_LIVE_GITHUB_ADMIN_TOKEN=github_pat_… \
//!   cargo test -p devlore --test live_github -- --ignored
//! ```
//!
//! The admin token is the human's (repository admin: rulesets need it);
//! `DEVLORE_LIVE_GITHUB_AGENT_LOGIN` is the machine account the identities
//! use, and `DEVLORE_LIVE_GITHUB_HUMAN_LOGIN` (default: the admin token's
//! account) the human. Rulesets need a public repository or a paid plan.

use std::path::Path;
use std::sync::Arc;

use devlore::build_cmd::PolicyFn;
use devlore::config_cmd::{self, Failure};
use devlore::content::Source;
use devlore::forge_cmd;
use devlore_core::config::{Config, FileInput, Inputs};
use devlore_forge::Forge;
use devlore_forge::github::{API_URL, GitHubForge};
use devlore_forge::http::{HttpClient, ReqwestTransport, Token};
use serde_json::Value;

const LIVE: &str = "DEVLORE_LIVE_GITHUB";

fn env(name: &str) -> String {
    std::env::var(name)
        .ok()
        .filter(|v| !v.trim().is_empty())
        .unwrap_or_else(|| panic!("{name} must be set when {LIVE}=1"))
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

// [#13-AC10]
#[test]
#[ignore = "live: set DEVLORE_LIVE_GITHUB=1 and run with --ignored"]
fn github_protect_writes_a_main_ruleset_requiring_an_approving_review() {
    assert!(
        std::env::var(LIVE).is_ok_and(|v| v == "1"),
        "live test run without {LIVE}=1; nothing was sent"
    );
    let slug = env("DEVLORE_LIVE_GITHUB_REPO");
    let (owner, repo) = slug.split_once('/').expect("owner/name");
    let http = HttpClient::new(Arc::new(ReqwestTransport::new().unwrap()), API_URL)
        .with_token("Bearer", Token::new(env("DEVLORE_LIVE_GITHUB_ADMIN_TOKEN")));
    let admin = GitHubForge::new(http, owner, repo);
    let human = std::env::var("DEVLORE_LIVE_GITHUB_HUMAN_LOGIN")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| admin.whoami().unwrap().login);
    let bot = env("DEVLORE_LIVE_GITHUB_AGENT_LOGIN");
    let text = format!(
        "version: 1\nextends: base\nforge: {{ kind: github, repo: {slug} }}\n\
         identities:\n  agent: {{ user: {bot} }}\n  reviewer: {{ user: {bot} }}\n\
         human: {{ user: {human} }}\n"
    );
    let inputs = Inputs {
        project: Some(FileInput {
            path: ".devlore/config.yaml".into(),
            id: ".devlore/config.yaml".into(),
            text,
        }),
        ..Inputs::default()
    };
    let config = match config_cmd::resolve_inputs(&inputs, Path::new("."), Source::Bundled) {
        Ok(r) => r.config,
        Err(Failure::Message(t) | Failure::Rendered(t)) => panic!("{t}"),
        Err(Failure::Silent) => panic!("config"),
    };
    let out = forge_cmd::protect_cmd(&admin, &config, POLICY, &[]).unwrap();
    assert!(out.success, "{}", out.stdout);

    let list: Vec<Value> = admin
        .http()
        .get_json(&format!("/repos/{slug}/rulesets?per_page=100"))
        .unwrap();
    let id = list
        .iter()
        .find(|r| r["name"] == "devlore: main")
        .and_then(|r| r["id"].as_u64())
        .expect("the ruleset `devlore: main`");
    let ruleset: Value = admin
        .http()
        .get_json(&format!("/repos/{slug}/rulesets/{id}"))
        .unwrap();
    assert_eq!(ruleset["enforcement"], "active");
    let pr = ruleset["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["type"] == "pull_request")
        .expect("a pull_request rule");
    assert!(
        pr["parameters"]["required_approving_review_count"]
            .as_u64()
            .unwrap()
            >= 1,
        "{ruleset}"
    );
    // Running again changes nothing.
    let again = forge_cmd::protect_cmd(&admin, &config, POLICY, &[]).unwrap();
    assert!(
        again.stdout.contains("✓ main: up to date"),
        "{}",
        again.stdout
    );
}
