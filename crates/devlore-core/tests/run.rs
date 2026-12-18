//! `unit` tests for issue #12's pure run logic: where an issue's worktree
//! and task branch go, and what a launched agent must not inherit.

use devlore_core::config::Config;
use devlore_core::run::{agent_env_removals, repo_name, task_branch, task_prefix, worktree_path};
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
    let removed = agent_env_removals(&c);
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
