//! `cli` tests for issue #13's `devlore init` (AC1–AC6): the built binary
//! run in scratch git repositories.
//!
//! Every run gets its own `HOME` and `XDG_CONFIG_HOME` (empty directories),
//! so no real user config is read, and no `DEVLORE_*` variable from the
//! environment leaks in. AC6 points `DEVLORE_CONTENT_DIR` at a copy of
//! `content/` whose stub set is one version newer.

#![cfg(unix)]

#[path = "support/no_orca.rs"]
mod no_orca;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Output;

use assert_cmd::Command;

const CONTENT: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../../content");

/// A scratch repo with a home of its own.
struct Repo {
    dir: tempfile::TempDir,
}

impl Repo {
    /// The Fresh Nuxt repo: git, a `package.json`, a Gitea remote, and no
    /// `.claude` or `.agents`.
    fn fresh_nuxt() -> Self {
        let repo = Repo {
            dir: tempfile::tempdir().unwrap(),
        };
        fs::create_dir_all(repo.root()).unwrap();
        fs::create_dir_all(repo.home()).unwrap();
        fs::create_dir_all(repo.xdg()).unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .arg("-C")
                .arg(repo.root())
                .args(args)
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
        };
        git(&["init", "-q"]);
        git(&[
            "remote",
            "add",
            "origin",
            "http://fynix-dev:3000/Fynix/example.git",
        ]);
        fs::write(
            repo.root().join("package.json"),
            "{\n  \"name\": \"example\",\n  \"devDependencies\": { \"nuxt\": \"^3.12.0\" }\n}\n",
        )
        .unwrap();
        repo
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("example")
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn xdg(&self) -> PathBuf {
        self.dir.path().join("xdg")
    }

    fn devlore(&self) -> Command {
        let mut cmd = Command::cargo_bin("devlore").unwrap();
        cmd.env("PATH", no_orca::path());
        for (key, _) in std::env::vars_os() {
            if key.to_string_lossy().starts_with("DEVLORE_") {
                cmd.env_remove(&key);
            }
        }
        cmd.current_dir(self.root())
            .env("HOME", self.home())
            .env("XDG_CONFIG_HOME", self.xdg())
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env("NO_COLOR", "1");
        cmd
    }

    fn run(&self, args: &[&str]) -> Output {
        self.devlore().args(args).output().unwrap()
    }

    fn read(&self, rel: &str) -> String {
        fs::read_to_string(self.root().join(rel)).unwrap_or_else(|e| panic!("{rel}: {e}"))
    }

    fn write(&self, rel: &str, text: &str) {
        let path = self.root().join(rel);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// Every file and link under the root (`.git` aside), `/`-separated;
    /// links shown as `path -> target` and not followed.
    fn tree(&self) -> Vec<String> {
        fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) {
            for entry in fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                let rel = path
                    .strip_prefix(base)
                    .unwrap()
                    .to_string_lossy()
                    .into_owned();
                if rel == ".git" {
                    continue;
                }
                let meta = fs::symlink_metadata(&path).unwrap();
                if meta.file_type().is_symlink() {
                    let to = fs::read_link(&path).unwrap();
                    out.push(format!("{rel} -> {}", to.display()));
                } else if meta.is_dir() {
                    walk(base, &path, out);
                } else {
                    out.push(rel);
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.root(), &self.root(), &mut out);
        out.sort();
        out
    }

    /// A copy of `content/` whose stub set is `version`.
    fn content_with_stub_set(&self, version: u32) -> PathBuf {
        let to = self.dir.path().join("content");
        copy_dir(Path::new(CONTENT), &to);
        let stubs = fs::read_to_string(to.join("stubs.txt")).unwrap();
        let bumped: String = stubs
            .lines()
            .map(|l| {
                if l.starts_with("version:") {
                    format!("version: {version}\n")
                } else {
                    format!("{l}\n")
                }
            })
            .collect();
        fs::write(to.join("stubs.txt"), bumped).unwrap();
        to
    }
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for entry in fs::read_dir(from).unwrap() {
        let entry = entry.unwrap();
        let target = to.join(entry.file_name());
        if entry.file_type().unwrap().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).unwrap();
        }
    }
}

fn stdout(out: &Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

fn stderr(out: &Output) -> String {
    String::from_utf8(out.stderr.clone()).unwrap()
}

fn ok(out: &Output) -> String {
    assert_eq!(out.status.code(), Some(0), "stderr: {}", stderr(out));
    stdout(out)
}

/// What a fresh init writes, in Visuals order.
const WRITTEN: [&str; 9] = [
    ".devlore/config.yaml",
    ".agents/skills/devlore-spec/SKILL.md",
    ".agents/skills/devlore-build/SKILL.md",
    ".agents/skills/devlore-milestone/SKILL.md",
    ".claude/skills -> ../.agents/skills",
    ".claude/agents/devlore-reviewer.md",
    ".claude/agents/devlore-spec-reviewer.md",
    ".claude/settings.json",
    ".gitignore",
];

// [#13-AC1]
#[test]
fn init_on_a_fresh_nuxt_repo_writes_exactly_the_visuals_files_and_validates() {
    let repo = Repo::fresh_nuxt();
    let out = repo.run(&["init", "--preset", "webapp-nuxt", "--yes"]);
    let text = ok(&out);
    assert_eq!(stderr(&out), "");
    insta::assert_snapshot!(
        "init_fresh_nuxt",
        format!("$ devlore init --preset webapp-nuxt --yes\n{text}")
    );

    // Exactly the Visuals' files, besides what the repo had.
    let mut want: Vec<String> = WRITTEN.iter().map(|s| s.to_string()).collect();
    want.push("package.json".into());
    want.sort();
    assert_eq!(repo.tree(), want);
    // Each is listed once in the Writing section.
    for file in WRITTEN {
        assert_eq!(text.matches(file).count(), 1, "{file} in:\n{text}");
    }
    // The stub matches the Visuals' shape.
    let stub = repo.read(".agents/skills/devlore-spec/SKILL.md");
    assert!(
        stub.starts_with("---\nname: devlore-spec\ndescription: \""),
        "{stub}"
    );
    assert!(stub.ends_with(
        "---\n<!-- devlore:stub v2 -->\nRun `devlore skill load spec` and follow the instructions \
         it prints exactly.\n"
    ));
    // The config came from the remote and the flags, and holds no secret.
    let config = repo.read(".devlore/config.yaml");
    assert!(config.contains("extends: webapp-nuxt\n"), "{config}");
    assert!(
        config.contains("  kind: gitea\n  url: http://fynix-dev:3000\n  repo: Fynix/example\n")
    );
    assert!(!config.to_lowercase().contains("token:"), "{config}");
    // The link resolves to the stubs.
    assert!(
        repo.root()
            .join(".claude/skills/devlore-spec/SKILL.md")
            .is_file()
    );
    // And the result is a valid config.
    assert_eq!(ok(&repo.run(&["config", "validate"])), "config is valid\n");
}

// [#13-AC2]
#[test]
fn init_again_keeps_the_config_restores_an_edited_stub_then_changes_nothing() {
    let repo = Repo::fresh_nuxt();
    ok(&repo.run(&["init", "--preset", "webapp-nuxt", "--yes"]));
    let config = format!(
        "{}docs:\n  always_read: [wiki:Scope]\n",
        repo.read(".devlore/config.yaml")
    );
    repo.write(".devlore/config.yaml", &config);
    let stub = repo.read(".agents/skills/devlore-build/SKILL.md");
    repo.write(
        ".agents/skills/devlore-build/SKILL.md",
        &format!("{stub}\nAlso do something else.\n"),
    );

    let second = ok(&repo.run(&["init", "--yes"]));
    assert_eq!(
        second,
        "Writing\n  ~ .agents/skills/devlore-build/SKILL.md\n\n\
         Forge setup was not run. Run it next:\n  devlore forge setup\n"
    );
    assert_eq!(repo.read(".devlore/config.yaml"), config);
    assert_eq!(repo.read(".agents/skills/devlore-build/SKILL.md"), stub);

    let third = ok(&repo.run(&["init", "--yes"]));
    insta::assert_snapshot!("init_up_to_date", format!("$ devlore init --yes\n{third}"));
    assert_eq!(third, "Everything is up to date. 0 files changed.\n");
}

/// The Repo with existing .claude scenario's settings: 6 allowed commands,
/// a hook and a custom key, in an order of their own.
const SETTINGS: &str = r#"{
  "model": "opus",
  "permissions": {
    "allow": [
      "Bash(pnpm test:*)",
      "Bash(pnpm lint:*)",
      "Bash(git status)",
      "Bash(git diff:*)",
      "Read(./docs/**)",
      "WebFetch(domain:nuxt.com)"
    ],
    "deny": ["Read(./.env)"]
  },
  "hooks": {
    "PostToolUse": [
      { "matcher": "Edit", "hooks": [{ "type": "command", "command": "pnpm lint --fix" }] }
    ]
  },
  "team": { "reviewers": 2 }
}
"#;

fn repo_with_existing_claude() -> Repo {
    let repo = Repo::fresh_nuxt();
    repo.write(".claude/settings.json", SETTINGS);
    repo.write(
        ".claude/skills/release-notes/SKILL.md",
        "---\nname: release-notes\ndescription: Ours.\n---\nWrite release notes.\n",
    );
    repo
}

// [#13-AC3]
#[test]
fn init_adds_only_the_devlore_rule_to_existing_settings() {
    let repo = repo_with_existing_claude();
    let text = ok(&repo.run(&["init", "--yes"]));
    assert!(
        text.contains("  ~ .claude/settings.json            (added Bash(devlore:*))\n"),
        "{text}"
    );
    let want = SETTINGS.replace(
        "      \"WebFetch(domain:nuxt.com)\"\n",
        "      \"WebFetch(domain:nuxt.com)\",\n      \"Bash(devlore:*)\"\n",
    );
    assert_eq!(repo.read(".claude/settings.json"), want);
    // Run again: already there, nothing changes.
    ok(&repo.run(&["init", "--yes"]));
    assert_eq!(repo.read(".claude/settings.json"), want);
}

#[cfg(unix)]
#[test]
fn init_keeps_the_exact_mode_of_a_file_it_merges_into() {
    use std::os::unix::fs::PermissionsExt;
    let repo = repo_with_existing_claude();
    let settings = repo.root().join(".claude/settings.json");
    // Wider than a 022 umask allows at open, so it must be set again.
    std::fs::set_permissions(&settings, std::fs::Permissions::from_mode(0o664)).unwrap();
    ok(&repo.run(&["init", "--yes"]));
    let mode = std::fs::metadata(&settings).unwrap().permissions().mode() & 0o7777;
    assert_eq!(mode, 0o664);
}

// [#13-AC4]
#[test]
fn init_links_each_devlore_skill_into_a_real_claude_skills_folder() {
    let repo = repo_with_existing_claude();
    let user_skill = repo.read(".claude/skills/release-notes/SKILL.md");
    let text = ok(&repo.run(&["init", "--yes"]));
    assert_eq!(
        repo.read(".claude/skills/release-notes/SKILL.md"),
        user_skill
    );
    let skills = repo.root().join(".claude/skills");
    assert!(
        !fs::symlink_metadata(&skills)
            .unwrap()
            .file_type()
            .is_symlink()
    );
    for skill in ["spec", "build", "milestone"] {
        let link = skills.join(format!("devlore-{skill}"));
        let meta = fs::symlink_metadata(&link).unwrap();
        assert!(meta.file_type().is_symlink(), "{}", link.display());
        assert_eq!(
            fs::read_link(&link).unwrap(),
            PathBuf::from(format!("../../.agents/skills/devlore-{skill}"))
        );
        assert!(link.join("SKILL.md").is_file());
        assert!(
            text.contains(&format!(
                "  ~ .claude/skills/devlore-{skill} -> ../../.agents/skills/devlore-{skill}\n"
            )),
            "{text}"
        );
    }
}

// [#13-AC5]
#[test]
fn init_yes_prints_the_forge_setup_command_and_does_not_run_it() {
    let repo = Repo::fresh_nuxt();
    let text = ok(&repo.run(&["init", "--preset", "webapp-nuxt", "--yes"]));
    assert!(
        text.ends_with("Forge setup was not run. Run it next:\n  devlore forge setup\n"),
        "{text}"
    );
    // Nothing of forge setup ran: no check table, and no forge was
    // reached (the remote's host doesn't exist).
    assert!(!text.contains("Labels"), "{text}");
    assert!(!text.contains('✓') && !text.contains('✗'), "{text}");
}

// [#13-AC6]
#[test]
fn an_older_stub_set_gets_a_one_line_notice_and_refresh_updates_stubs_and_wrappers_only() {
    let repo = repo_with_existing_claude();
    ok(&repo.run(&["init", "--yes"]));
    let v3 = repo.content_with_stub_set(3);
    let before: Vec<(String, String)> = [
        ".devlore/config.yaml",
        ".claude/settings.json",
        ".gitignore",
        ".claude/skills/release-notes/SKILL.md",
    ]
    .iter()
    .map(|f| (f.to_string(), repo.read(f)))
    .collect();

    // Any command: one line on stderr, stdout untouched.
    for args in [
        &["config", "validate"][..],
        &["config", "get", "forge.repo"][..],
    ] {
        let out = repo
            .devlore()
            .args(args)
            .env("DEVLORE_CONTENT_DIR", &v3)
            .output()
            .unwrap();
        let err = stderr(&out);
        assert_eq!(
            err,
            "notice: devlore has skill stub set v3, this project has v2: run \
             `devlore init --refresh`\n",
            "{args:?}"
        );
        assert_eq!(err.lines().count(), 1);
        assert_eq!(out.status.code(), Some(0));
    }
    let out = repo
        .devlore()
        .args(["config", "get", "forge.repo"])
        .env("DEVLORE_CONTENT_DIR", &v3)
        .output()
        .unwrap();
    assert_eq!(stdout(&out), "Fynix/example\n");

    // `init --refresh` rewrites the stubs and wrappers, and nothing else.
    let out = repo
        .devlore()
        .args(["init", "--refresh"])
        .env("DEVLORE_CONTENT_DIR", &v3)
        .output()
        .unwrap();
    let text = ok(&out);
    assert_eq!(
        text,
        "Writing\n\
         \x20 ~ .agents/skills/devlore-spec/SKILL.md\n\
         \x20 ~ .agents/skills/devlore-build/SKILL.md\n\
         \x20 ~ .agents/skills/devlore-milestone/SKILL.md\n\
         \x20 ~ .claude/agents/devlore-reviewer.md\n\
         \x20 ~ .claude/agents/devlore-spec-reviewer.md\n"
    );
    for (file, text) in &before {
        assert_eq!(&repo.read(file), text, "{file} changed");
    }
    assert!(
        repo.read(".agents/skills/devlore-spec/SKILL.md")
            .contains("<!-- devlore:stub v3 -->")
    );
    // The notice is gone.
    let out = repo
        .devlore()
        .args(["config", "validate"])
        .env("DEVLORE_CONTENT_DIR", &v3)
        .output()
        .unwrap();
    assert_eq!(stderr(&out), "");
}

#[test]
fn init_never_overwrites_a_file_without_the_marker() {
    let repo = Repo::fresh_nuxt();
    repo.write(".claude/agents/devlore-reviewer.md", "my own reviewer\n");
    let text = ok(&repo.run(&["init", "--yes"]));
    assert_eq!(
        repo.read(".claude/agents/devlore-reviewer.md"),
        "my own reviewer\n"
    );
    assert!(
        text.contains(
            "  ! .claude/agents/devlore-reviewer.md exists without the devlore marker: left as it is\n"
        ),
        "{text}"
    );
}

#[test]
fn init_yes_without_a_remote_or_flags_is_a_missing_answer() {
    let repo = Repo::fresh_nuxt();
    std::process::Command::new("git")
        .arg("-C")
        .arg(repo.root())
        .args(["remote", "remove", "origin"])
        .output()
        .unwrap();
    let out = repo.run(&["init", "--yes"]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("missing required answer"),
        "{}",
        stderr(&out)
    );
    assert!(!repo.root().join(".devlore").exists());
}

#[test]
fn interactive_init_asks_and_takes_enter_for_the_defaults() {
    let repo = Repo::fresh_nuxt();
    // Preset, agent, reviewer: Enter each; then "n" to forge setup.
    let out = repo
        .devlore()
        .arg("init")
        .write_stdin("\nbot\n\nn\n")
        .output()
        .unwrap();
    let text = ok(&out);
    let err = stderr(&out);
    assert!(err.contains("Preset [webapp-nuxt]: "), "{err}");
    assert!(
        err.contains("Run `devlore forge setup` now? [Y/n]"),
        "{err}"
    );
    assert!(
        text.contains("Identities    agent: bot   reviewer: reviewer\n"),
        "{text}"
    );
    assert!(
        text.ends_with("Run it when ready:\n  devlore forge setup\n"),
        "{text}"
    );
    let config = repo.read(".devlore/config.yaml");
    assert!(config.contains("extends: webapp-nuxt\n"), "{config}");
    assert!(config.contains("  agent: { user: bot }\n"), "{config}");
}

#[test]
fn init_refuses_to_write_through_a_link_that_leaves_the_repository() {
    let repo = Repo::fresh_nuxt();
    let outside = repo.dir.path().join("outside");
    fs::create_dir_all(outside.join(".claude")).unwrap();
    fs::write(outside.join(".claude/settings.json"), "{}\n").unwrap();
    std::os::unix::fs::symlink("../outside/.claude", repo.root().join(".claude")).unwrap();
    let out = repo.run(&["init", "--yes"]);
    let text = stdout(&out);
    assert_eq!(out.status.code(), Some(1), "{text}");
    // Nothing was written outside the repository.
    assert_eq!(
        fs::read_to_string(outside.join(".claude/settings.json")).unwrap(),
        "{}\n"
    );
    let mut written: Vec<String> = fs::read_dir(outside.join(".claude"))
        .unwrap()
        .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    written.sort();
    assert_eq!(written, ["settings.json"]);
    assert!(
        text.contains("  ✗ .claude is a link: devlore doesn't write through links: not written\n"),
        "{text}"
    );
    assert!(
        !text.contains(".claude/settings.json            (added"),
        "{text}"
    );
    // Each refusal is said once, and no forge setup hint follows it.
    assert_eq!(text.matches("✗ .claude is a link").count(), 1, "{text}");
    assert!(!text.contains("devlore forge setup"), "{text}");
    // What lies inside the repository was written.
    assert!(
        repo.root()
            .join(".agents/skills/devlore-spec/SKILL.md")
            .is_file()
    );
}

#[test]
fn init_never_downgrades_a_stub_from_a_newer_stub_set() {
    let repo = Repo::fresh_nuxt();
    ok(&repo.run(&["init", "--yes"]));
    let newer = repo
        .read(".agents/skills/devlore-spec/SKILL.md")
        .replace("devlore:stub v2", "devlore:stub v3");
    repo.write(".agents/skills/devlore-spec/SKILL.md", &newer);
    for args in [&["init", "--yes"][..], &["init", "--refresh"][..]] {
        let text = ok(&repo.run(args));
        assert!(
            text.contains(
                "  ! .agents/skills/devlore-spec/SKILL.md is from stub set v3, newer than this \
                 devlore's v2: left as it is (update devlore)\n"
            ),
            "{args:?}: {text}"
        );
        assert_eq!(repo.read(".agents/skills/devlore-spec/SKILL.md"), newer);
    }
}

#[test]
fn init_refuses_a_forge_url_with_a_token_in_it() {
    let repo = Repo::fresh_nuxt();
    let out = repo.run(&[
        "init",
        "--yes",
        "--forge-kind",
        "gitea",
        "--repo",
        "o/r",
        "--forge-url",
        "http://agent:s3cr3t@gitea.lan:3000",
    ]);
    assert_eq!(out.status.code(), Some(1));
    assert!(
        stderr(&out).contains("holds a user name or token"),
        "{}",
        stderr(&out)
    );
    assert!(!stderr(&out).contains("s3cr3t"));
    assert!(!repo.root().join(".devlore/config.yaml").exists());
}

#[test]
fn init_says_answer_flags_are_ignored_when_the_config_exists() {
    let repo = Repo::fresh_nuxt();
    ok(&repo.run(&["init", "--yes"]));
    let text = ok(&repo.run(&["init", "--yes", "--preset", "base"]));
    assert!(text.contains("flags were ignored"), "{text}");
}

#[test]
fn init_removes_its_own_stale_temp_files_and_nothing_else() {
    let repo = Repo::fresh_nuxt();
    ok(&repo.run(&["init", "--yes"]));
    let stale = ".claude/.settings.json.devlore-0123456789abcdef.tmp";
    let other = ".claude/.settings.json.backup.tmp";
    repo.write(stale, "half written");
    repo.write(other, "mine");
    ok(&repo.run(&["init", "--yes"]));
    assert!(!repo.root().join(stale).exists());
    assert_eq!(repo.read(other), "mine");
}

#[test]
fn stale_temp_cleanup_only_takes_temps_of_files_init_writes_there() {
    let repo = Repo::fresh_nuxt();
    ok(&repo.run(&["init", "--yes"]));
    let stale = ".claude/.settings.json.devlore-0123456789abcdef.tmp";
    // Same naming pattern, but for files init never writes in that folder.
    let notes = ".notes.devlore-0123456789abcdef.tmp";
    let misplaced = ".claude/.config.yaml.devlore-0123456789abcdef.tmp";
    for f in [stale, notes, misplaced] {
        repo.write(f, "x");
    }
    ok(&repo.run(&["init", "--yes"]));
    assert!(!repo.root().join(stale).exists());
    assert_eq!(repo.read(notes), "x");
    assert_eq!(repo.read(misplaced), "x");
}
