//! `cli` tests for issue #7: the built binary run as a subprocess.

#[path = "support/no_orca.rs"]
mod no_orca;
use std::path::{Path, PathBuf};
use std::process::Command as StdCommand;

use assert_cmd::Command;

const HELLO_SKILL: &str = include_str!("../../../content/skills/hello/SKILL.md");

/// The `devlore` binary built for this test run, with an environment that
/// doesn't leak into its output.
fn devlore() -> Command {
    let mut cmd = Command::cargo_bin("devlore").unwrap();
    cmd.env("PATH", no_orca::path());
    cmd.env_remove("DEVLORE_CONTENT_DIR")
        .env_remove("CLICOLOR_FORCE")
        .env("NO_COLOR", "1");
    cmd
}

fn workspace_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../..")
        .canonicalize()
        .unwrap()
}

fn git(args: &[&str]) -> Option<String> {
    let out = StdCommand::new("git")
        .current_dir(workspace_root())
        .args(args)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8(out.stdout).unwrap().trim().to_string())
}

fn stdout_of(out: &std::process::Output) -> String {
    String::from_utf8(out.stdout.clone()).unwrap()
}

fn stderr_of(out: &std::process::Output) -> String {
    String::from_utf8(out.stderr.clone()).unwrap()
}

// [#7-AC1]
#[test]
fn version_names_crate_version_commit_and_date() {
    let out = devlore().arg("--version").output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    let stdout = stdout_of(&out);

    let prefix = format!("devlore {} (", env!("CARGO_PKG_VERSION"));
    let inner = stdout
        .strip_prefix(&prefix)
        .and_then(|rest| rest.strip_suffix(")\n"))
        .unwrap_or_else(|| panic!("unexpected --version output: {stdout:?}"));
    if inner == "unknown commit" {
        // Only a build outside this repository's checkout (e.g. a source
        // archive) may lack the commit.
        let toplevel =
            git(&["rev-parse", "--show-toplevel"]).and_then(|t| std::fs::canonicalize(t).ok());
        assert_ne!(
            toplevel,
            std::fs::canonicalize(workspace_root()).ok(),
            "built in this repository's checkout but no commit was recorded"
        );
        return;
    }
    let (sha, date) = inner
        .split_once(' ')
        .unwrap_or_else(|| panic!("no space in {inner:?}"));
    assert!(
        sha.len() >= 7
            && sha
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase()),
        "short sha {sha:?}"
    );
    let date_shape: Vec<usize> = date.split('-').map(str::len).collect();
    assert_eq!(date_shape, [4, 2, 2], "date {date:?}");
    assert!(
        date.bytes().all(|b| b.is_ascii_digit() || b == b'-'),
        "date {date:?}"
    );

    // The commit the binary was built from is the checked-out HEAD.
    if let (Some(head), Some(head_date)) = (
        git(&["rev-parse", "--short=7", "HEAD"]),
        git(&["log", "-1", "--format=%cs"]),
    ) {
        assert_eq!(sha, head);
        assert_eq!(date, head_date);
    }

    insta::with_settings!({filters => vec![
        (r"\([0-9a-f]{7,} \d{4}-\d{2}-\d{2}\)", "([sha] [date])"),
    ]}, {
        insta::assert_snapshot!("version", stdout);
    });
}

// [#7-AC2]
#[test]
fn unknown_subcommand_prints_error_and_usage_and_exits_2() {
    let out = devlore().arg("frobnicate").output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(stdout_of(&out), "");
    let stderr = stderr_of(&out);
    assert_eq!(
        stderr,
        "error: unrecognized subcommand 'frobnicate'\n\n\
         Usage: devlore <COMMAND>\n\n\
         For more information, try '--help'.\n"
    );
    insta::assert_snapshot!("unknown_subcommand_stderr", stderr);
}

#[test]
fn help_matches_the_spec() {
    let out = devlore().arg("--help").output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stderr_of(&out), "");
    insta::assert_snapshot!("help", stdout_of(&out));
}

#[test]
fn bare_devlore_prints_usage_and_exits_2() {
    let out = devlore().output().unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert_eq!(stdout_of(&out), "");
    assert!(stderr_of(&out).contains("Usage: devlore <COMMAND>"));
}

// [#7-AC4]
#[test]
fn release_build_prints_the_embedded_skill_without_content_dir() {
    // Build a release binary in its own target dir, so it doesn't contend for
    // the lock of the build running this test.
    let root = workspace_root();
    let target_dir = Path::new(env!("CARGO_TARGET_TMPDIR")).join("ac4-release");
    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let out = StdCommand::new(cargo)
        .current_dir(&root)
        .args([
            "build",
            "--locked",
            "--release",
            "--package",
            "devlore",
            "--bin",
            "devlore",
            "--message-format=json",
        ])
        .env("CARGO_TARGET_DIR", &target_dir)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "release build failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );

    // Cargo reports where it put the binary, wherever build config moves it.
    let built = String::from_utf8(out.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .filter(|msg| msg["reason"] == "compiler-artifact" && msg["target"]["name"] == "devlore")
        .find_map(|msg| msg["executable"].as_str().map(PathBuf::from))
        .expect("cargo reported no devlore executable");

    // The content is embedded in the binary, not read from the repo on disk.
    let bytes = std::fs::read(&built).unwrap();
    assert!(
        bytes
            .windows(HELLO_SKILL.len())
            .any(|w| w == HELLO_SKILL.as_bytes()),
        "release binary does not embed content/skills/hello/SKILL.md"
    );

    // Copy it somewhere with no `content/` nearby.
    let bin_name = format!("devlore{}", std::env::consts::EXE_SUFFIX);
    let empty = tempfile::tempdir().unwrap();
    let bin = empty.path().join(&bin_name);
    std::fs::copy(&built, &bin).unwrap();
    assert!(!empty.path().join("content").exists());

    let out = Command::new(&bin)
        .current_dir(empty.path())
        .env_remove("DEVLORE_CONTENT_DIR")
        .args(["skill", "show", "hello"])
        .output()
        .unwrap();
    assert_eq!(stderr_of(&out), "");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stdout_of(&out), HELLO_SKILL);
}

fn fixture_content() -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    let skill = dir.path().join("skills/hello");
    std::fs::create_dir_all(&skill).unwrap();
    std::fs::write(skill.join("SKILL.md"), "fixture\n").unwrap();
    dir
}

// [#7-AC5]
#[test]
fn content_dir_env_overrides_bundled_content() {
    let dir = fixture_content();
    let out = devlore()
        .env("DEVLORE_CONTENT_DIR", dir.path())
        .args(["skill", "show", "hello"])
        .output()
        .unwrap();
    assert_eq!(stderr_of(&out), "");
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stdout_of(&out), "fixture\n");
}

// [#7-AC5]
#[test]
fn missing_skill_exits_1_naming_it() {
    let dir = fixture_content();
    let out = devlore()
        .env("DEVLORE_CONTENT_DIR", dir.path())
        .args(["skill", "show", "missing"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stdout_of(&out), "");
    assert_eq!(stderr_of(&out), "error: no skill named 'missing'\n");
}

#[test]
fn missing_skill_in_bundled_content_exits_1() {
    let out = devlore()
        .args(["skill", "show", "missing"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(stderr_of(&out), "error: no skill named 'missing'\n");
}

#[test]
fn debug_build_prints_bundled_hello_skill() {
    let out = devlore().args(["skill", "show", "hello"]).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert_eq!(stdout_of(&out), HELLO_SKILL);
}

#[test]
fn unreadable_content_file_names_the_path() {
    // A directory where SKILL.md should be: the file exists but can't be read.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("skills/odd/SKILL.md");
    std::fs::create_dir_all(&path).unwrap();
    let out = devlore()
        .env("DEVLORE_CONTENT_DIR", dir.path())
        .args(["skill", "show", "odd"])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
    let stderr = stderr_of(&out);
    assert!(
        stderr.starts_with(&format!(
            "error: could not read content file {}",
            path.display()
        )),
        "{stderr:?}"
    );
}
