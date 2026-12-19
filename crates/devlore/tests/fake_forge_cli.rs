//! `cli` tests for the cross-process fake forge (issue #12, test support for
//! AC10 and AC11): separate `devlore` processes, built with the test-only
//! `test-fake-forge` feature, act on one `FakeHub` through its state file
//! (`DEVLORE_TEST_FAKE_FORGE`), each logged in as the account its command's
//! identity is configured to use.
//!
//! The hook exists only in debug builds (`debug_assertions`), so these
//! tests do too: `cargo test --release` leaves them out.

#![cfg(debug_assertions)]

#[path = "support/no_orca.rs"]
mod no_orca;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use assert_cmd::Command;
use devlore_forge::fake::FakeHub;
use devlore_forge::{Forge, Permission};
use serde_json::Value;

const WORKTREE: &str = "\
version: 1
extends: base
forge: { kind: github, repo: acme/app }
identities:
  agent: { user: agent }
  reviewer: { user: reviewer }
";

const MAIN: &str = "\
version: 1
extends: base
identities:
  agent: { user: agent }
  reviewer: { user: reviewer }
";

/// A scratch project and a file-backed fake forge.
struct Setup {
    dir: tempfile::TempDir,
}

impl Setup {
    fn new(worktree: &str) -> Self {
        let setup = Setup {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir_all(setup.root().join(".devlore")).unwrap();
        fs::create_dir_all(setup.home()).unwrap();
        fs::write(setup.root().join(".devlore/config.yaml"), worktree).unwrap();
        let hub = FakeHub::new();
        hub.put_file("main", ".devlore/config.yaml", MAIN).unwrap();
        hub.set_permission("david", Permission::Write);
        hub.with_state_file(setup.state()).unwrap();
        setup
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("project")
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn state(&self) -> PathBuf {
        self.dir.path().join("forge.json")
    }

    /// The hub as the test sees it: the same state file.
    fn hub(&self) -> FakeHub {
        FakeHub::open(self.state()).unwrap()
    }

    /// `devlore` in the project, on the fake forge, with no token anywhere.
    fn devlore(&self) -> Command {
        let mut cmd = Command::cargo_bin("devlore").unwrap();
        cmd.env("PATH", no_orca::path());
        for (key, _) in std::env::vars_os() {
            let text = key.to_string_lossy();
            if text.starts_with("DEVLORE_") || text.to_lowercase().ends_with("_proxy") {
                cmd.env_remove(&key);
            }
        }
        cmd.current_dir(self.root())
            .env("HOME", self.home())
            .env_remove("XDG_CONFIG_HOME")
            .env("NO_COLOR", "1")
            .env("DEVLORE_TEST_FAKE_FORGE", self.state());
        cmd
    }
}

fn stdout_of(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

fn stderr_of(out: &Output) -> String {
    String::from_utf8(out.stderr.clone()).unwrap()
}

fn success(out: &Output) -> String {
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr_of(out));
    stdout_of(out)
}

fn issue_number(state: &Path) -> u64 {
    let hub = FakeHub::open(state).unwrap();
    let issues = hub
        .login("anyone")
        .issue_list(&devlore_forge::IssueQuery::default())
        .unwrap();
    assert_eq!(issues.len(), 1, "{issues:?}");
    issues[0].number
}

#[test]
fn separate_processes_see_each_others_writes_through_the_state_file() {
    let setup = Setup::new(WORKTREE);

    // Nothing on the forge yet: `next` in its own process finds no issue.
    let out = setup
        .devlore()
        .args(["next", "1", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{}", stdout_of(&out));

    // One process writes: a new issue and its start event, as the agent.
    let out = setup
        .devlore()
        .args(["spec", "start", "--title", "Export campaign"])
        .write_stdin("Editors want to export a campaign as a zip\n")
        .output()
        .unwrap();
    success(&out);
    let n = issue_number(&setup.state());
    let issue = setup.hub().login("anyone").issue_get(n).unwrap();
    assert_eq!(issue.title, "Export campaign");
    // Logged in as the agent identity's account, not a token's.
    assert_eq!(issue.author, "agent");
    assert!(
        setup
            .hub()
            .login("anyone")
            .comments(n)
            .unwrap()
            .iter()
            .any(|c| c.author == "agent" && c.body.contains("spec_start")),
        "no start event on #{n}"
    );

    // Other processes read it: `next` sees the unapproved spec at the hash
    // `spec hash` prints.
    let out = setup
        .devlore()
        .args(["next", &n.to_string(), "--json"])
        .output()
        .unwrap();
    let next: Value = serde_json::from_str(&success(&out)).unwrap();
    assert_eq!(next["action"], "blocked", "{next}");
    assert_eq!(next["reason"], "spec_not_approved", "{next}");
    let out = setup
        .devlore()
        .args(["spec", "hash", &n.to_string()])
        .output()
        .unwrap();
    assert_eq!(success(&out).trim(), next["current"].as_str().unwrap());

    // And a write made outside any process (the test's own hub) reaches
    // the next one.
    setup
        .hub()
        .login("david")
        .issue_set_state(n, devlore_forge::IssueState::Closed)
        .unwrap();
    let out = setup
        .devlore()
        .args(["next", &n.to_string(), "--json"])
        .output()
        .unwrap();
    let next: Value = serde_json::from_str(&success(&out)).unwrap();
    assert_eq!(next["action"], "done", "{next}");
}

#[test]
fn the_fake_forge_keeps_the_identity_account_checks() {
    // The agent identity configured as the human's own account: refused
    // exactly as with a real forge's token.
    let setup = Setup::new(&format!("{WORKTREE}human: {{ user: agent }}\n"));
    let out = setup
        .devlore()
        .args(["next", "1", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stderr_of(&out),
        "error: identity `agent`'s token: signed in as `agent`, the human's account \
         (human.user); identity `agent` must have an account of its own\n"
    );
}

#[test]
fn a_missing_state_file_is_an_error() {
    let setup = Setup::new(WORKTREE);
    let out = setup
        .devlore()
        .env(
            "DEVLORE_TEST_FAKE_FORGE",
            setup.dir.path().join("nope.json"),
        )
        .args(["next", "1", "--json"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr_of(&out)
            .starts_with("error: DEVLORE_TEST_FAKE_FORGE: could not open the fake forge: "),
        "{}",
        stderr_of(&out)
    );
}

/// `spec approve --by` and `escalation resolve --by` in a launched agent
/// run (`DEVLORE_RUN` set) are refused before any forge read, and nothing
/// is posted; `pr approve` and `stage set` likewise (issue #12).
#[test]
fn launched_runs_cant_approve_a_spec_or_resolve_an_escalation() {
    let setup = Setup::new(WORKTREE);
    let out = setup
        .devlore()
        .args(["spec", "start", "--title", "Export campaign"])
        .write_stdin("Editors want to export a campaign as a zip\n")
        .output()
        .unwrap();
    success(&out);
    let n = issue_number(&setup.state()).to_string();
    let comments = || {
        setup
            .hub()
            .login("anyone")
            .comments(n.parse().unwrap())
            .unwrap()
    };
    let before = comments();
    let notes = setup.dir.path().join("notes.md");
    fs::write(&notes, "Go ahead.\n").unwrap();
    let notes = notes.to_string_lossy().into_owned();
    let refusal = "human decisions can't be recorded from a launched agent run; ask the human\n";

    let attempts: [&[&str]; 4] = [
        &["spec", "approve", &n, "--by", "david"],
        &[
            "escalation",
            "resolve",
            &n,
            "--by",
            "david",
            "--notes",
            &notes,
        ],
        &["pr", "approve", "2", "--by", "david", "--head", "abc1234"],
        &["stage", "set", &n, "awaiting-merge"],
    ];
    for args in attempts {
        let out = setup
            .devlore()
            .args(args)
            .env("DEVLORE_RUN", format!("{n}:developer"))
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}: {}", stderr_of(&out));
        assert_eq!(stderr_of(&out), refusal, "{args:?}");
        assert_eq!(stdout_of(&out), "", "{args:?}");
        // Before any forge read: with no forge at all, the same refusal.
        let out = setup
            .devlore()
            .args(args)
            .env("DEVLORE_RUN", format!("{n}:developer"))
            .env(
                "DEVLORE_TEST_FAKE_FORGE",
                setup.dir.path().join("missing.json"),
            )
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        assert_eq!(stderr_of(&out), refusal, "{args:?} without a forge");
    }
    assert_eq!(comments(), before);
}
