//! `PATH` for a test that runs `devlore` (or a fake agent that does), so it
//! never drives a real Orca on the machine running the tests: `launcher`
//! and `presence` default to `auto`, which would pick one that answers
//! (issue #15).
//!
//! Rather than dropping directories from `PATH` (an `orca` may share one
//! with `git` and every other tool a test needs), a directory holding a stub
//! `orca` that never answers goes first: `auto` then finds the "app not
//! running" and picks `local` and `none`, and a real `orca` later on `PATH`
//! is never reached.

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

/// The directory holding the stub `orca` (created once, shared by tests).
fn stub_dir() -> PathBuf {
    static ONCE: std::sync::Once = std::sync::Once::new();
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("no-orca");
    ONCE.call_once(|| {
        let stub = dir.join("orca");
        if stub.is_file() {
            return;
        }
        std::fs::create_dir_all(&dir).unwrap();
        // Written aside and renamed in place: tests in other processes may
        // be writing or running it too.
        let tmp = dir.join(format!(".orca.{}", std::process::id()));
        std::fs::write(
            &tmp,
            "#!/bin/sh\necho 'orca: stub, never answers' >&2\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o755)).unwrap();
        if std::fs::rename(&tmp, &stub).is_err() {
            let _ = std::fs::remove_file(&tmp);
            assert!(stub.is_file(), "could not write {}", stub.display());
        }
    });
    dir
}

/// This process's `PATH`, with the stub `orca`'s directory first.
pub fn path() -> OsString {
    let path = std::env::var_os("PATH").unwrap_or_default();
    std::env::join_paths(std::iter::once(stub_dir()).chain(std::env::split_paths(&path)))
        .unwrap_or_default()
}

/// The stub shadows any `orca` on `PATH`, and every other directory is
/// kept.
#[test]
fn the_stub_orca_comes_first_and_no_directory_is_dropped() {
    let original: Vec<PathBuf> =
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()).collect();
    let ours: Vec<PathBuf> = std::env::split_paths(&path()).collect();
    assert_eq!(ours[0], stub_dir());
    assert_eq!(ours[1..], original[..]);
    let out = std::process::Command::new(stub_dir().join("orca"))
        .args(["status", "--json"])
        .output()
        .unwrap();
    assert!(!out.status.success());
}
