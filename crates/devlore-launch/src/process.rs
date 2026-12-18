//! Asking the OS about processes without signalling them, and the clock.
//!
//! A zombie (exited, not yet reaped) counts as gone: in a container whose
//! init never reaps orphans, a dead agent stays a zombie for good, and it
//! can no longer touch the worktree. On Linux that is read from
//! `/proc/<pid>/stat`; elsewhere `kill(pid, 0)` answers, which counts a
//! zombie as alive (on macOS, launchd reaps orphans promptly).

use std::path::{Path, PathBuf};

use nix::errno::Errno;
use nix::sys::signal::{kill, killpg};
use nix::unistd::Pid;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use time::macros::format_description;

/// Whether process `pid` exists and hasn't exited.
pub fn process_alive(pid: u32) -> bool {
    if cfg!(target_os = "linux") {
        return match proc_stat(&PathBuf::from(format!("/proc/{pid}/stat"))) {
            Some((state, _)) => !matches!(state, 'Z' | 'X'),
            None => false,
        };
    }
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    !matches!(kill(Pid::from_raw(pid), None), Err(Errno::ESRCH))
}

/// Whether process group `pgid` has a member that hasn't exited. Only asks;
/// never signals. An answer the OS won't give (`EPERM`) counts as alive:
/// devlore errs towards "still running".
pub fn group_alive(pgid: u32) -> bool {
    if cfg!(target_os = "linux")
        && let Ok(entries) = std::fs::read_dir("/proc")
    {
        return entries.flatten().any(|e| {
            let is_pid = e
                .file_name()
                .to_str()
                .is_some_and(|n| n.parse::<u32>().is_ok());
            is_pid
                && proc_stat(&e.path().join("stat"))
                    .is_some_and(|(state, pgrp)| pgrp == pgid && !matches!(state, 'Z' | 'X'))
        });
    }
    let Ok(pgid) = i32::try_from(pgid) else {
        return false;
    };
    !matches!(killpg(Pid::from_raw(pgid), None), Err(Errno::ESRCH))
}

/// The state letter and process group from a `/proc/<pid>/stat` file.
fn proc_stat(path: &Path) -> Option<(char, u32)> {
    let text = std::fs::read_to_string(path).ok()?;
    // `pid (comm) state ppid pgrp ...`; comm may hold spaces and parens.
    let rest = &text[text.rfind(')')? + 1..];
    let mut fields = rest.split_whitespace();
    let state = fields.next()?.chars().next()?;
    let _ppid = fields.next()?;
    let pgrp = fields.next()?.parse().ok()?;
    Some((state, pgrp))
}

/// The time now, as a run record and a log file name write it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Now {
    /// RFC 3339 in UTC, to the second: `2026-12-20T10:15:00Z`.
    pub rfc3339: String,
    /// `20261220T101500`, for log file names.
    pub stamp: String,
}

pub fn now() -> Now {
    let t = OffsetDateTime::now_utc()
        .replace_nanosecond(0)
        .unwrap_or(OffsetDateTime::now_utc());
    Now {
        rfc3339: t.format(&Rfc3339).unwrap_or_default(),
        stamp: t
            .format(format_description!(
                "[year][month][day]T[hour][minute][second]"
            ))
            .unwrap_or_default(),
    }
}

/// Seconds from an RFC 3339 time until now; `None` when it doesn't parse.
pub fn seconds_since(rfc3339: &str) -> Option<i64> {
    let t = OffsetDateTime::parse(rfc3339, &Rfc3339).ok()?;
    Some((OffsetDateTime::now_utc() - t).whole_seconds())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn this_process_is_alive_and_a_reaped_child_is_not() {
        assert!(process_alive(std::process::id()));
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        assert!(!process_alive(pid));
    }

    #[test]
    fn clock_formats() {
        let n = now();
        assert_eq!(n.rfc3339.len(), 20, "{}", n.rfc3339);
        assert!(n.rfc3339.ends_with('Z'));
        assert_eq!(n.stamp.len(), 15, "{}", n.stamp);
        let s = seconds_since(&n.rfc3339).unwrap();
        assert!((0..5).contains(&s), "{s}");
    }
}
