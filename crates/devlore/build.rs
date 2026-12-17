//! Records the commit the binary was built from, for `devlore --version`.
//!
//! Sets `DEVLORE_BUILD_INFO` to `<short sha> <commit date>`, or to
//! `unknown commit` when git or the repository isn't available (for example a
//! build from a source archive).

use std::path::{Path, PathBuf};
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=build.rs");

    let manifest_dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());

    let info = match (
        git(&manifest_dir, &["rev-parse", "--short", "HEAD"]),
        git(&manifest_dir, &["log", "-1", "--format=%cs"]),
    ) {
        (Some(sha), Some(date)) => format!("{sha} {date}"),
        _ => "unknown commit".to_string(),
    };
    println!("cargo:rustc-env=DEVLORE_BUILD_INFO={info}");

    watch_git_head(&manifest_dir);
}

/// Runs git in `dir` and returns its trimmed stdout, or `None` on any failure.
fn git(dir: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .current_dir(dir)
        .args(args)
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (!s.is_empty()).then_some(s)
}

/// Asks cargo to rerun this script when HEAD moves.
///
/// Asks git for the git directory rather than assuming `.git` is a directory,
/// so worktrees (where `.git` is a file) work too. Only paths that exist are
/// watched: cargo reruns on every build for a missing path.
fn watch_git_head(dir: &Path) {
    let resolve = |p: String| {
        let p = PathBuf::from(p);
        if p.is_absolute() { p } else { dir.join(p) }
    };
    let Some(git_dir) = git(dir, &["rev-parse", "--git-dir"]).map(resolve) else {
        return;
    };
    let common_dir = git(dir, &["rev-parse", "--git-common-dir"])
        .map(resolve)
        .unwrap_or_else(|| git_dir.clone());

    let mut watch = vec![git_dir.join("HEAD"), common_dir.join("packed-refs")];
    if let Some(head_ref) = git(dir, &["symbolic-ref", "-q", "HEAD"]) {
        watch.push(common_dir.join(head_ref));
    }
    for path in watch.into_iter().filter(|p| p.exists()) {
        println!("cargo:rerun-if-changed={}", path.display());
    }
}
