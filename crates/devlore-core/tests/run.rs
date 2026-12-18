//! `unit` tests for issue #12's pure run logic: where an issue's worktree
//! and task branch go, and what a launched agent must not inherit.

use devlore_core::config::Config;
use devlore_core::run::{
    agent_env_removals, repo_name, task_branch, task_prefix, token_var, worktree_path,
};
use serde_json::json;

fn config(value: serde_json::Value) -> Config {
    serde_json::from_value(value).expect("config")
}

// [#12-AC1]
#[test]
fn worktree_path_and_branch_for_issue_42() {
    let c = config(json!({
        "forge": {"kind": "gitea", "repo": "Fynix/content-planner"},
        "paths": {"worktrees": "~/dev/worktrees"},
        "branches": {"task_prefix": "task/"},
    }));
    let worktrees = c.paths.as_ref().unwrap().worktrees.as_deref().unwrap();
    let repo = repo_name(&c).unwrap();
    assert_eq!(repo, "content-planner");
    assert_eq!(
        worktree_path(worktrees, repo, 42),
        "~/dev/worktrees/content-planner/42"
    );
    assert_eq!(
        task_branch(task_prefix(&c), 42, "Export campaign"),
        "task/42-export-campaign"
    );
}

#[test]
fn task_prefix_defaults_to_task() {
    let c = config(json!({}));
    assert_eq!(task_prefix(&c), "task/");
    assert_eq!(worktree_path("/w/", "app", 7), "/w/app/7");
}

#[test]
fn agents_never_inherit_the_humans_token_variables() {
    let c = config(json!({
        "human": {"user": "david", "env": "MY_GH_TOKEN"},
        "auth": {"agent": {"env": "GITHUB_TOKEN"}},
    }));
    let removed = agent_env_removals(&c, "developer", &[]);
    for var in [
        "DEVLORE_TOKEN_HUMAN",
        "MY_GH_TOKEN",
        "GH_TOKEN",
        "GITEA_TOKEN",
    ] {
        assert!(removed.contains(&var.to_string()), "{var}: {removed:?}");
    }
    // An identity's own token variable stays: agents write through it.
    assert!(
        !removed.contains(&"GITHUB_TOKEN".to_string()),
        "{removed:?}"
    );
    assert!(!removed.iter().any(|v| v == "DEVLORE_TOKEN_AGENT"));
}

#[test]
fn an_agent_gets_only_the_token_variables_of_the_identities_its_role_uses() {
    let c = config(json!({
        "forge": {"kind": "github"},
        "identities": {"agent": {"user": "a"}, "reviewer": {"user": "r"}, "qa-bot": {"user": "q"}},
        "auth": {
            "github/reviewer": {"env": "REVIEWER_PAT"},
            "agent": {"env": "AGENT_PAT"},
            "qa-bot": {"env": "GITHUB_TOKEN"},
        },
    }));
    let present = vec![
        "DEVLORE_TOKEN_AGENT".to_string(),
        "DEVLORE_TOKEN_REVIEWER".to_string(),
        "DEVLORE_TOKEN_SOMEONE_ELSE".to_string(),
        "PATH".to_string(),
    ];
    // The developer's commands act as `agent` only.
    let dev = agent_env_removals(&c, "developer", &present);
    for var in [
        "DEVLORE_TOKEN_REVIEWER",
        "REVIEWER_PAT",
        "DEVLORE_TOKEN_QA_BOT",
        "GITHUB_TOKEN",
        "DEVLORE_TOKEN_SOMEONE_ELSE",
        "DEVLORE_TOKEN_HUMAN",
    ] {
        assert!(dev.contains(&var.to_string()), "{var}: {dev:?}");
    }
    for var in ["DEVLORE_TOKEN_AGENT", "AGENT_PAT", "PATH"] {
        assert!(!dev.contains(&var.to_string()), "{var}: {dev:?}");
    }
    // The reviewer's and the tie-breaker's submit as `reviewer` too.
    for role in ["reviewer", "tie-breaker"] {
        let rev = agent_env_removals(&c, role, &present);
        for var in [
            "DEVLORE_TOKEN_AGENT",
            "AGENT_PAT",
            "DEVLORE_TOKEN_REVIEWER",
            "REVIEWER_PAT",
        ] {
            assert!(!rev.contains(&var.to_string()), "{role} {var}: {rev:?}");
        }
        assert!(rev.contains(&"DEVLORE_TOKEN_QA_BOT".to_string()), "{rev:?}");
    }
    assert_eq!(token_var("qa-bot"), "DEVLORE_TOKEN_QA_BOT");
}

#[test]
fn an_agent_keeps_only_the_variable_its_identity_reads_on_this_forge() {
    // A Gitea project whose config also names a GitHub variable for
    // `agent`: the developer's `devlore` reads `auth.gitea/agent`.
    let c = config(json!({
        "forge": {"kind": "gitea"},
        "human": {"user": "david", "env": "AGENT_PAT_TOO"},
        "auth": {
            "github/agent": {"env": "GH_TOKEN"},
            "gitea/agent": {"env": "AGENT_PAT"},
            "github/reviewer": {"env": "OTHER_FORGE_PAT"},
        },
    }));
    let dev = agent_env_removals(&c, "developer", &[]);
    assert!(!dev.contains(&"AGENT_PAT".to_string()), "{dev:?}");
    for var in [
        "GH_TOKEN",
        "OTHER_FORGE_PAT",
        "AGENT_PAT_TOO",
        "DEVLORE_TOKEN_HUMAN",
    ] {
        assert!(dev.contains(&var.to_string()), "{var}: {dev:?}");
    }
    // Unqualified when the forge's own key is missing.
    let c = config(json!({
        "forge": {"kind": "gitea"},
        "auth": {"github/agent": {"env": "GH_TOKEN"}, "agent": {"env": "AGENT_PAT"}},
    }));
    let dev = agent_env_removals(&c, "developer", &[]);
    assert!(!dev.contains(&"AGENT_PAT".to_string()), "{dev:?}");
    assert!(dev.contains(&"GH_TOKEN".to_string()), "{dev:?}");
    // The human's variable goes even when an identity names it.
    let c = config(json!({
        "forge": {"kind": "gitea"},
        "human": {"user": "david", "env": "SHARED_PAT"},
        "auth": {"agent": {"env": "SHARED_PAT"}},
    }));
    let dev = agent_env_removals(&c, "developer", &[]);
    assert!(dev.contains(&"SHARED_PAT".to_string()), "{dev:?}");
}
