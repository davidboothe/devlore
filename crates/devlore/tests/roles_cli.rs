//! `cli` tests for the universal roles: `devlore role show <role>` for
//! `developer`, `reviewer`, `tie-breaker`, `qa` and `drift-check` (issue
//! #11), and `sequencer` and `integration-reviewer` (issue #14), the
//! built binary run as a subprocess in a scratch project with no role
//! overrides.

#[path = "support/no_orca.rs"]
mod no_orca;
use std::fs;
use std::process::Output;

use assert_cmd::Command;

/// Every command a role can return a result through (issue #11, "Command
/// names", plus stage 3's spec review).
const RESULT_COMMANDS: &[&str] = &[
    "devlore pr open",
    "devlore review respond",
    "devlore drift submit",
    "devlore review submit",
    "devlore fixcheck submit",
    "devlore ruling submit",
    "devlore qa submit",
    "devlore spec review submit",
    "devlore milestone deps submit",
    "devlore milestone review submit",
];

/// Each universal role, its bundled text, and the exact submit commands
/// its last line must name.
const ROLES: &[(&str, &str, &[&str])] = &[
    (
        "developer",
        include_str!("../../../content/roles/developer.md"),
        &[
            "devlore pr open <issue>",
            "devlore review respond <pr> --file r.json",
        ],
    ),
    (
        "reviewer",
        include_str!("../../../content/roles/reviewer.md"),
        &[
            "devlore review submit <pr> --head <sha> --findings f.json",
            "devlore fixcheck submit <pr> --head <sha> --file fc.json",
        ],
    ),
    (
        "tie-breaker",
        include_str!("../../../content/roles/tie-breaker.md"),
        &["devlore ruling submit <pr> --file rulings.json"],
    ),
    (
        "qa",
        include_str!("../../../content/roles/qa.md"),
        &["devlore qa submit <pr> --head <sha> --verdict pass|fail --notes qa.md"],
    ),
    (
        "drift-check",
        include_str!("../../../content/roles/drift-check.md"),
        &["devlore drift submit <issue> --verdict minor|major --notes notes.md"],
    ),
    (
        "sequencer",
        include_str!("../../../content/roles/sequencer.md"),
        &["devlore milestone deps submit <milestone> --file deps.json"],
    ),
    (
        "integration-reviewer",
        include_str!("../../../content/roles/integration-reviewer.md"),
        &[
            "devlore milestone review submit <milestone> --head <sha> --verdict passed|changes --notes notes.md",
        ],
    ),
];

/// Phrases that hand a result back some other way than a devlore command:
/// the `dl-*` suite's "Return exactly: VERDICT: …" and its relatives.
const OTHER_CHANNELS: &[&str] = &[
    "return exactly",
    "verdict:",
    "reply with",
    "respond with",
    "answer with",
    "return your",
    "return the result",
    "return a result",
    "output your",
    "print your",
    "in your reply",
    "as your answer",
    "as your final answer",
    "end your reply",
    "end your message",
];

fn role_show(role: &str) -> Output {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join("project");
    let home = dir.path().join("home");
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&home).unwrap();
    let mut cmd = Command::cargo_bin("devlore").unwrap();
    cmd.env("PATH", no_orca::path());
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("DEVLORE_") {
            cmd.env_remove(&key);
        }
    }
    cmd.current_dir(&root)
        .env("HOME", &home)
        .env_remove("XDG_CONFIG_HOME")
        .env("NO_COLOR", "1")
        .args(["role", "show", role])
        .output()
        .unwrap()
}

fn shown(role: &str) -> String {
    let out = role_show(role);
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "role show {role}: {stderr}");
    assert_eq!(stderr, "", "role show {role}");
    String::from_utf8(out.stdout).unwrap()
}

// [#11-AC20]
#[test]
fn each_universal_role_ends_with_its_submit_command_and_names_no_other_channel() {
    for (role, bundled, commands) in ROLES {
        let text = shown(role);
        assert_eq!(
            text.trim_end(),
            bundled.trim_end(),
            "{role}: the bundled text"
        );

        // It ends by telling the agent which command to run.
        let last = text
            .lines()
            .rev()
            .find(|l| !l.trim().is_empty())
            .unwrap_or_default();
        assert!(
            last.starts_with("When you are done, run ") && last.ends_with(", and stop."),
            "{role}: the last line must tell the agent to run its command: {last:?}"
        );
        for command in *commands {
            assert!(
                last.contains(&format!("`{command}`")),
                "{role}: the last line must name `{command}`: {last:?}"
            );
        }
        let last_heading = text.lines().rfind(|l| l.starts_with("## ")).unwrap();
        assert_eq!(
            last_heading, "## Submit",
            "{role}: Submit is the last section"
        );

        // No other way to return a result.
        let lower = text.to_lowercase();
        for phrase in OTHER_CHANNELS {
            assert!(
                !lower.contains(phrase),
                "{role}: mentions another result channel: {phrase:?}"
            );
        }
        for other in RESULT_COMMANDS {
            if commands.iter().any(|c| c.starts_with(other)) {
                continue;
            }
            assert!(
                !text.contains(other),
                "{role}: names another role's result command `{other}`"
            );
        }
        assert!(
            text.contains("only through one command"),
            "{role}: says the command is the only way its result goes back"
        );
    }
}

#[test]
fn role_show_finds_every_universal_role_and_refuses_an_unknown_one() {
    for (role, _, _) in ROLES {
        assert!(shown(role).starts_with("# "), "{role}");
    }
    let out = role_show("dl-reviewer");
    assert_ne!(out.status.code(), Some(0));
    assert!(String::from_utf8_lossy(&out.stderr).contains("no role named 'dl-reviewer'"));
}
