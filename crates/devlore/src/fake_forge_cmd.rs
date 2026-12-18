//! `devlore fake-forge push` (debug builds with feature `test-fake-forge`
//! only): a `git
//! push` to the file-backed fake forge, for fake agents in tests (issue
//! #12, AC10 and AC11).
//!
//! The fake forge has no git: a branch there is a SHA and a set of files
//! ([`FakeHub::push`]). A fake developer commits in its worktree as a real
//! one would, then runs this instead of `git push`: it reads the checked-out
//! branch and the files its commits changed against the base branch, and
//! pushes them to the fake named by `DEVLORE_TEST_FAKE_FORGE`. Release
//! builds never contain it.

use std::path::Path;
use std::process::Command;

use devlore_forge::fake::FakeHub;

use devlore::{Failure, Output};

use crate::auth_cmd::TEST_FAKE_FORGE_ENV;

fn fail(message: impl Into<String>) -> Failure {
    Failure::Message(message.into())
}

fn git(dir: &Path, args: &[&str]) -> Result<String, Failure> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| fail(format!("could not run git: {e}")))?;
    if !out.status.success() {
        return Err(fail(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `devlore fake-forge push [--base <branch>]`, in the checkout `cwd`:
/// pushes the checked-out branch, with every file its commits changed
/// against `base` (default: the fake's default branch) as committed.
pub fn push(cwd: &Path, base: Option<&str>) -> Result<Output, Failure> {
    let state = std::env::var_os(TEST_FAKE_FORGE_ENV)
        .filter(|p| !p.is_empty())
        .ok_or_else(|| fail(format!("{TEST_FAKE_FORGE_ENV} is not set: no fake forge")))?;
    let hub = FakeHub::open(&state).map_err(|e| {
        fail(format!(
            "{TEST_FAKE_FORGE_ENV}: could not open the fake forge: {e}"
        ))
    })?;
    let base = base.unwrap_or(hub.default_branch()).to_string();
    let branch = git(cwd, &["rev-parse", "--abbrev-ref", "HEAD"])?
        .trim()
        .to_string();
    if branch.is_empty() || branch == "HEAD" {
        return Err(fail("no branch is checked out: nothing to push"));
    }
    let range = format!("{base}...HEAD");
    let changed = git(
        cwd,
        &[
            "diff",
            "--name-only",
            "--diff-filter=d",
            "--end-of-options",
            &range,
        ],
    )?;
    let mut files = Vec::new();
    for path in changed.lines().filter(|l| !l.is_empty()) {
        let text = git(cwd, &["show", &format!("HEAD:{path}")])?;
        files.push((path.to_string(), text));
    }
    let sha = hub.push(&branch, &base, &files).map_err(|e| {
        fail(format!(
            "the fake forge refused the push of `{branch}`: {e}"
        ))
    })?;
    Ok(Output::ok(format!(
        "Pushed {branch} to the fake forge at {sha} ({} files changed against {base})\n",
        files.len()
    )))
}
