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
use nix::unistd::{Pid, getppid, getsid};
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
    if pgid <= 1 {
        // Group 0 is "the caller's own"; 1 is init's: never a run's.
        return false;
    }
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
    let fields = proc_stat_fields(path)?;
    let state = fields.first()?.chars().next()?;
    let pgrp = fields.get(2)?.parse().ok()?;
    Some((state, pgrp))
}

/// The fields of a `/proc/<pid>/stat` file after `pid (comm)`: field 3
/// (the state) first.
fn proc_stat_fields(path: &Path) -> Option<Vec<String>> {
    let text = std::fs::read_to_string(path).ok()?;
    // `pid (comm) state ppid pgrp ...`; comm may hold spaces and parens.
    let rest = &text[text.rfind(')')? + 1..];
    Some(rest.split_whitespace().map(String::from).collect())
}

/// This process's session id; `None` when the OS won't say.
pub fn session_id() -> Option<u32> {
    getsid(None)
        .ok()
        .and_then(|sid| u32::try_from(sid.as_raw()).ok())
}

/// This process's process group id.
pub fn process_group_id() -> Option<u32> {
    u32::try_from(nix::unistd::getpgrp().as_raw()).ok()
}

/// This process's ancestors, parent first, up to (not including) pid 1:
/// its parent from `getppid`, then each one's parent from
/// [`process_info`] (`/proc/<pid>/stat` on Linux, `ps` on macOS). Stops
/// early where the OS won't say.
pub fn ancestors() -> Vec<u32> {
    let mut out = Vec::new();
    let Ok(mut pid) = u32::try_from(getppid().as_raw()) else {
        return out;
    };
    // A bound, in case of a cycle (a pid reused mid-walk).
    while pid > 1 && out.len() < 256 && !out.contains(&pid) {
        out.push(pid);
        match process_info(pid) {
            Some(info) => pid = info.ppid,
            None => break,
        }
    }
    out
}

/// Process `pid`'s command line, its arguments split; `None` when there is
/// no such process (or the OS won't say). On Linux from
/// `/proc/<pid>/cmdline`; elsewhere (macOS) from `ps -o args= -p <pid>`,
/// split on whitespace (an argument with spaces comes back as several).
pub fn command_line(pid: u32) -> Option<Vec<String>> {
    if cfg!(target_os = "linux") {
        let bytes = std::fs::read(format!("/proc/{pid}/cmdline")).ok()?;
        return Some(
            bytes
                .split(|b| *b == 0)
                .filter(|a| !a.is_empty())
                .map(|a| String::from_utf8_lossy(a).into_owned())
                .collect(),
        );
    }
    let out = std::process::Command::new("ps")
        .args(["-o", "args=", "-p", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&out.stdout)
            .split_whitespace()
            .map(String::from)
            .collect(),
    )
}

/// What devlore checks about a process before it signals the group the
/// process leads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProcessInfo {
    /// Its parent's pid.
    pub ppid: u32,
    /// When it started, as an opaque string that differs between two
    /// processes that had the same pid: on Linux `/proc/<pid>/stat` field
    /// 22 (clock ticks after boot), elsewhere `ps -o lstart=` (to the
    /// second).
    pub start: String,
}

/// Process `pid`'s parent and start time, zombie or not; `None` when there
/// is no such process (or the OS won't say).
///
/// On Linux it reads `/proc/<pid>/stat`. Elsewhere (macOS) it runs
/// `ps -o ppid=,lstart= -p <pid>`, the best that needs no `unsafe`
/// (`proc_pidinfo` would): its start time is to the second.
pub fn process_info(pid: u32) -> Option<ProcessInfo> {
    if cfg!(target_os = "linux") {
        let fields = proc_stat_fields(&PathBuf::from(format!("/proc/{pid}/stat")))?;
        // Field 4 is the ppid, field 22 the start time.
        return Some(ProcessInfo {
            ppid: fields.get(1)?.parse().ok()?,
            start: fields.get(19)?.clone(),
        });
    }
    let out = std::process::Command::new("ps")
        .args(["-o", "ppid=,lstart=", "-p", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let text = text.trim();
    let (ppid, start) = text.split_once(char::is_whitespace)?;
    Some(ProcessInfo {
        ppid: ppid.parse().ok()?,
        start: start.split_whitespace().collect::<Vec<_>>().join(" "),
    })
}

/// This boot's identity, so a record written before a reboot is never
/// taken for this boot's: on Linux `/proc/sys/kernel/random/boot_id`,
/// elsewhere (macOS) `sysctl -n kern.boottime`. `None` when neither can
/// be read; devlore then can't tell boots apart and stays cautious.
pub fn boot_id() -> Option<String> {
    let id = if cfg!(target_os = "linux") {
        std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?
    } else {
        let out = std::process::Command::new("sysctl")
            .args(["-n", "kern.boottime"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        if !out.status.success() {
            return None;
        }
        String::from_utf8_lossy(&out.stdout).into_owned()
    };
    let id = id.trim();
    (!id.is_empty()).then(|| id.to_string())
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

/// RFC 3339 in UTC, to the second, `seconds` from now (the milestone
/// runner's next tick).
pub fn rfc3339_in(seconds: i64) -> String {
    let t = OffsetDateTime::now_utc()
        .replace_nanosecond(0)
        .unwrap_or(OffsetDateTime::now_utc())
        + time::Duration::seconds(seconds);
    t.format(&Rfc3339).unwrap_or_default()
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
    fn a_childs_parent_is_this_process_and_its_start_time_is_stable() {
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        let info = process_info(child.id()).unwrap();
        assert_eq!(info.ppid, std::process::id());
        assert_eq!(process_info(child.id()).unwrap().start, info.start);
        assert!(!info.start.is_empty());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(process_info(child.id()).is_none());
        assert!(boot_id().is_some());
        assert_eq!(boot_id(), boot_id());
    }

    #[test]
    fn this_process_has_a_session() {
        assert!(session_id().is_some_and(|sid| sid > 0));
    }

    #[test]
    fn a_child_sees_this_process_among_its_ancestors_and_its_command_line() {
        // This process's own ancestors start with its parent.
        let mine = ancestors();
        assert_eq!(
            mine.first().copied(),
            u32::try_from(getppid().as_raw()).ok().filter(|p| *p > 1)
        );
        assert!(!mine.contains(&std::process::id()));
        let mut child = std::process::Command::new("sleep")
            .arg("5")
            .spawn()
            .unwrap();
        // Between fork and exec the child's command line is empty or still
        // this process's own: poll (up to 2 s) until it has exec'd `sleep`.
        let own = command_line(std::process::id()).unwrap_or_default();
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
        let mut args = command_line(child.id()).unwrap_or_default();
        while (args.is_empty() || args == own) && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(5));
            args = command_line(child.id()).unwrap_or_default();
        }
        assert_eq!(args.last().map(String::as_str), Some("5"), "{args:?}");
        assert_eq!(process_info(child.id()).unwrap().ppid, std::process::id());
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(command_line(child.id()).is_none_or(|a| a.is_empty()));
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
