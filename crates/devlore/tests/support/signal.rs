//! Checked signals for tests: a test never signals pid or group 0 or 1,
//! nor its own process, process group or session, whatever a record it
//! reads says. (`kill -KILL -0` is the caller's own group; `-1` is every
//! process the caller may signal.)

#![allow(dead_code)]

use std::process::Command;

fn refuse_unsafe(what: &str, id: u32) {
    assert!(id > 1, "refusing to signal {what} {id}");
    assert!(i32::try_from(id).is_ok(), "refusing to signal {what} {id}");
    assert_ne!(
        id,
        std::process::id(),
        "refusing to signal this test's own process"
    );
    assert_ne!(
        Some(id),
        devlore_launch::process::process_group_id(),
        "refusing to signal this test's own process group"
    );
    assert_ne!(
        Some(id),
        devlore_launch::process::session_id(),
        "refusing to signal this test's own session"
    );
}

/// `kill -<signal> <pid>`, for a single process; whether it succeeded.
pub fn kill_pid(signal: &str, pid: u32) -> bool {
    refuse_unsafe("pid", pid);
    Command::new("kill")
        .args(["-s", signal, "--", &pid.to_string()])
        .status()
        .is_ok_and(|s| s.success())
}

/// `kill -<signal> -<pgid>`, for a process group; whether it succeeded.
pub fn kill_group(signal: &str, pgid: u32) -> bool {
    refuse_unsafe("process group", pgid);
    Command::new("kill")
        .args(["-s", signal, "--", &format!("-{pgid}")])
        .status()
        .is_ok_and(|s| s.success())
}
