//! `cli` test for issue #12's `devlore-build` skill: `devlore skill load
//! build`, the built binary run as a subprocess in a scratch project.

#[path = "support/no_orca.rs"]
mod no_orca;
use std::fs;
use std::path::PathBuf;

use assert_cmd::Command;

const BUILD_SKILL: &str = include_str!("../../../content/skills/build/SKILL.md");

/// The ids of every role `next` can name, and the modes that are not also
/// plain English words (`build`, `fix`, `full`, `ci` are).
const ROLE_AND_MODE_IDS: &[&str] = &[
    "developer",
    "reviewer",
    "tie-breaker",
    "qa",
    "drift-check",
    "fix-check",
    "respond",
];

fn load_build_skill() -> String {
    let dir = tempfile::tempdir().unwrap();
    let root: PathBuf = dir.path().join("project");
    fs::create_dir_all(root.join(".devlore")).unwrap();
    fs::create_dir_all(dir.path().join("home")).unwrap();
    fs::write(
        root.join(".devlore/config.yaml"),
        "version: 1\nextends: base\n",
    )
    .unwrap();
    let mut cmd = Command::cargo_bin("devlore").unwrap();
    cmd.env("PATH", no_orca::path());
    for (key, _) in std::env::vars_os() {
        if key.to_string_lossy().starts_with("DEVLORE_") {
            cmd.env_remove(&key);
        }
    }
    let out = cmd
        .current_dir(&root)
        .env("HOME", dir.path().join("home"))
        .env_remove("XDG_CONFIG_HOME")
        .args(["skill", "load", "build"])
        .output()
        .unwrap();
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert_eq!(out.status.code(), Some(0), "stderr: {stderr}");
    assert_eq!(stderr, "");
    String::from_utf8(out.stdout).unwrap()
}

/// The text from the heading line containing `heading` to the next heading
/// of the same or a higher level.
fn section<'a>(text: &'a str, heading: &str) -> &'a str {
    let start = text
        .lines()
        .position(|l| l.starts_with('#') && l.contains(heading))
        .unwrap_or_else(|| panic!("no heading with {heading}"));
    let lines: Vec<&str> = text.lines().collect();
    let level = lines[start].chars().take_while(|c| *c == '#').count();
    let end = lines[start + 1..]
        .iter()
        .position(|l| {
            let hashes = l.chars().take_while(|c| *c == '#').count();
            hashes > 0 && hashes <= level
        })
        .map(|i| start + 1 + i)
        .unwrap_or(lines.len());
    let from = text.find(lines[start]).unwrap();
    let to = if end == lines.len() {
        text.len()
    } else {
        text.find(lines[end]).unwrap()
    };
    &text[from..to]
}

/// Whether `word` appears in `text` as a whole word (a role or mode id,
/// not part of a longer name such as `devlore-build`).
fn has_word(text: &str, word: &str) -> bool {
    let is_word = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
    text.match_indices(word).any(|(i, _)| {
        let before = text[..i].chars().next_back();
        let after = text[i + word.len()..].chars().next();
        !before.is_some_and(is_word) && !after.is_some_and(is_word)
    })
}

// [#12-AC12]
#[test]
fn build_skill_loops_over_next_starts_launcher_roles_and_has_no_routing_table() {
    let skill = load_build_skill();
    // No placeholders: the loaded skill is the bundled text.
    assert_eq!(skill, BUILD_SKILL);

    // The loop: ask `next`, act, ask again.
    assert!(skill.contains("devlore next <n> --json"));
    assert!(skill.contains("Go back to step 1"));
    // `via: launcher` roles start through the launcher and are polled.
    let launcher = section(&skill, r#"`"via": "launcher"`"#);
    assert!(launcher.contains("devlore run start <n>"), "{launcher}");
    assert!(launcher.contains("devlore run status <n>"), "{launcher}");
    // `via: subagent` roles run in a sub-agent with the role's text.
    let subagent = section(&skill, r#"`"via": "subagent"`"#);
    assert!(subagent.contains("devlore role show <role>"), "{subagent}");
    // Retries are bounded: a sub-agent once more, then stop; a refused
    // merge `next` asks for again at the same head, stop.
    assert!(subagent.contains("Run it once more"), "{subagent}");
    assert!(subagent.contains("stop and report"), "{subagent}");
    let merge = section(&skill, "### `merge`");
    assert!(
        merge.contains("devlore pr merge <pr> --head <head>"),
        "merge"
    );
    assert!(merge.contains("same PR at the same head"), "{merge}");
    assert!(merge.contains("stop and report the refusal"), "{merge}");
    // It stops on `ask-human`, `blocked` and `done`.
    let stop = section(&skill, "`ask-human`, `blocked`, `done`");
    assert!(stop.contains("Stop the loop"), "{stop}");
    for action in ["**`ask-human`**", "**`blocked`**", "**`done`**"] {
        let line = stop.lines().find(|l| l.contains(action)).unwrap();
        assert!(line.contains("stop"), "{line}");
    }
    // The rules.
    for rule in [
        "Never act as the human",
        "Never push to the target branch",
        "Never bypass `next`",
        "one run per worktree",
    ] {
        assert!(skill.contains(rule), "missing rule: {rule}");
    }

    // No routing table (ADR 0001): `next` decides, so the skill never maps
    // a state to a role. It has no markdown table, no arrow, and names no
    // role or role-specific mode at all (it takes them from `next`'s JSON),
    // so no line can say which role follows which state.
    for line in skill.lines() {
        assert!(!line.trim_start().starts_with('|'), "table row: {line}");
        for arrow in ["→", "->", "=>", "⇒"] {
            assert!(!line.contains(arrow), "arrow `{arrow}`: {line}");
        }
    }
    let lower = skill.to_lowercase();
    for id in ROLE_AND_MODE_IDS {
        assert!(!has_word(&lower, id), "names the role or mode `{id}`");
    }

    // The loop's outline: every heading and command line, as the agent
    // reads it.
    let mut in_code = false;
    let outline: Vec<&str> = skill
        .lines()
        .filter(|l| {
            if l.trim_start().starts_with("```") {
                in_code = !in_code;
                return false;
            }
            in_code || l.starts_with('#')
        })
        .collect();
    insta::assert_snapshot!("build_skill_outline", outline.join("\n"));
}
