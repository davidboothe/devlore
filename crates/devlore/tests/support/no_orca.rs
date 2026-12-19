//! `PATH` without any directory that holds an `orca` program, so a test
//! that runs `devlore` (or a fake agent that does) never drives a real Orca
//! on the machine running the tests: `launcher` and `presence` default to
//! `auto`, which would pick one that answers (issue #15).

use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;

/// This process's `PATH`, minus every directory with an executable `orca`.
pub fn path() -> OsString {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let kept = std::env::split_paths(&path).filter(|dir| {
        !dir.join("orca")
            .metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    });
    std::env::join_paths(kept).unwrap_or_default()
}
