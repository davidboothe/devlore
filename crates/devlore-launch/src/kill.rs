//! The one way devlore signals a process group.
//!
//! Every group signal goes through [`signal_group`], which refuses a group
//! it can't vouch for. A process group id that devlore reads back from a
//! file in a worktree's git directory (`run.json`, `orca-agent.pid`) is
//! untrusted input: the agent running in that worktree can write it. A
//! forged id must never make `devlore run stop`, or a liveness clean-up,
//! signal a group of the human's. So, whatever the proof:
//!
//! - group ids 0 and 1 (and anything that isn't a positive `i32`) are
//!   refused: `killpg(0)` is the caller's own group, and group 1 is init's;
//! - this process's own group and own session are refused (except
//!   [`GroupProof::OwnLed`], for the watchdog that ends its own group,
//!   which still refuses its session);
//!
//! and a group named by a record ([`GroupProof::Recorded`]) is signalled
//! only when its leader is still the process the record names (its start
//! time matches, where one is recorded) and carries devlore's mark: the
//! launched-run environment variable devlore set on it, or the command
//! line of the devlore process that started it, under the expected parent.

use std::path::PathBuf;

pub use nix::sys::signal::Signal;
use nix::sys::signal::killpg;
use nix::unistd::{Pid, getpgrp, getpid, getsid};

use crate::process::{command_line, process_info};

/// How devlore knows a group is one it may signal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GroupProof<'a> {
    /// This process started the group's leader as its child and hasn't
    /// reaped it, so the id can't have been reused.
    Spawned,
    /// A group whose leader this process started, checked against the
    /// start time it read itself (held in memory, never from a file): the
    /// leader must still be that process. For a handler that may run after
    /// the leader was reaped.
    Started {
        /// The leader's start time as this process read it.
        leader_start: &'a str,
    },
    /// This process's own group, which it leads (the local launcher's
    /// watchdog ends its own group).
    OwnLed,
    /// A group named by a file devlore reads back: its leader must match.
    Recorded {
        /// The leader's start time as recorded, if it was.
        leader_start: Option<&'a str>,
        /// What marks the leader as devlore's.
        mark: LeaderMark<'a>,
    },
}

/// What marks a recorded group's leader as one devlore started.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeaderMark<'a> {
    /// Its environment holds `name=value` (devlore set `DEVLORE_RUN` on the
    /// agent it started).
    Env { name: &'a str, value: &'a str },
    /// Its command line ends with `args` (a devlore subcommand), and its
    /// parent is `parent`, when one is given.
    Args {
        args: &'a [&'a str],
        parent: Option<u32>,
    },
}

/// Why a group wasn't signalled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Refused(pub String);

impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "devlore refused to signal that process group: {}",
            self.0
        )
    }
}

/// Parses a process group id read from an untrusted file: a positive
/// decimal integer above 1 that fits an `i32`, nothing else.
pub fn parse_pgid(text: &str) -> Option<u32> {
    let text = text.trim();
    if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) || text.len() > 10 {
        return None;
    }
    let n: u32 = text.parse().ok()?;
    (n > 1 && i32::try_from(n).is_ok()).then_some(n)
}

/// Whether devlore may signal process group `pgid` under `proof`; `Ok` is
/// the group as a `Pid`.
pub fn check_group(pgid: u32, proof: GroupProof<'_>) -> Result<Pid, Refused> {
    let raw = i32::try_from(pgid)
        .ok()
        .filter(|r| *r > 1)
        .ok_or_else(|| Refused(format!("{pgid} is not a process group devlore signals")))?;
    let own_group = getpgrp().as_raw();
    let own_session = getsid(None).map(|s| s.as_raw()).ok();
    if own_session == Some(raw) {
        return Err(Refused(format!("{pgid} is devlore's own session")));
    }
    if raw == own_group && proof != GroupProof::OwnLed {
        return Err(Refused(format!("{pgid} is devlore's own process group")));
    }
    match proof {
        GroupProof::Spawned => {}
        GroupProof::Started { leader_start } => {
            if process_info(pgid).is_none_or(|leader| leader.start != leader_start) {
                return Err(Refused(format!(
                    "process group {pgid}'s leader is no longer the process devlore started"
                )));
            }
        }
        GroupProof::OwnLed => {
            if raw != own_group || raw != getpid().as_raw() {
                return Err(Refused(format!("{pgid} is not a group this process leads")));
            }
        }
        GroupProof::Recorded { leader_start, mark } => {
            check_leader(pgid, leader_start, mark)?;
        }
    }
    Ok(Pid::from_raw(raw))
}

/// How long [`check_group`] looks for a leader's mark before refusing.
const MARK_WAIT: std::time::Duration = std::time::Duration::from_millis(250);

fn check_leader(
    pgid: u32,
    leader_start: Option<&str>,
    mark: LeaderMark<'_>,
) -> Result<(), Refused> {
    let Some(leader) = process_info(pgid) else {
        return Err(Refused(format!(
            "process group {pgid}'s leader is gone, so devlore can't confirm the group is the \
             run's"
        )));
    };
    if let Some(start) = leader_start
        && leader.start != start
    {
        return Err(Refused(format!(
            "process group {pgid}'s leader is not the process the run recorded (its start time \
             differs)"
        )));
    }
    let marked = || match mark {
        LeaderMark::Env { name, value } => environment_has(pgid, name, value),
        LeaderMark::Args { args, parent } => {
            parent.is_none_or(|p| p == leader.ppid)
                && command_line(pgid).is_some_and(|cmd| cmd.ends_with_args(args))
        }
    };
    // A leader that was spawned a moment ago may not show its new command
    // line and environment yet (`spawn` returns as `execve` closes its
    // close-on-exec pipe, a little before the kernel sets them): look again
    // for a short while before refusing.
    let deadline = std::time::Instant::now() + MARK_WAIT;
    let mut ok = marked();
    while !ok && std::time::Instant::now() < deadline {
        std::thread::sleep(std::time::Duration::from_millis(10));
        ok = marked();
    }
    if !ok {
        return Err(Refused(format!(
            "process group {pgid}'s leader is not a process devlore started for this run"
        )));
    }
    Ok(())
}

trait EndsWith {
    fn ends_with_args(&self, args: &[&str]) -> bool;
}

impl EndsWith for Vec<String> {
    fn ends_with_args(&self, args: &[&str]) -> bool {
        self.len() > args.len()
            && self[self.len() - args.len()..]
                .iter()
                .zip(args)
                .all(|(a, b)| a == b)
    }
}

/// Whether process `pid`'s environment holds `name=value`. On Linux from
/// `/proc/<pid>/environ`; elsewhere (macOS) from `ps -E`, whose output
/// splits on whitespace.
fn environment_has(pid: u32, name: &str, value: &str) -> bool {
    let want = format!("{name}={value}");
    if cfg!(target_os = "linux") {
        return std::fs::read(PathBuf::from(format!("/proc/{pid}/environ")))
            .is_ok_and(|bytes| bytes.split(|b| *b == 0).any(|e| e == want.as_bytes()));
    }
    std::process::Command::new("ps")
        .args(["-E", "-ww", "-o", "command=", "-p", &pid.to_string()])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .output()
        .is_ok_and(|out| {
            out.status.success()
                && String::from_utf8_lossy(&out.stdout)
                    .split_whitespace()
                    .any(|w| w == want)
        })
}

/// Sends `signal` to process group `pgid`, if [`check_group`] allows it.
pub fn signal_group(pgid: u32, signal: Signal, proof: GroupProof<'_>) -> Result<(), Refused> {
    let group = check_group(pgid, proof)?;
    let _ = killpg(group, signal);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const MARK: LeaderMark<'static> = LeaderMark::Env {
        name: "DEVLORE_KILL_TEST",
        value: "1",
    };

    fn recorded(start: Option<&str>) -> GroupProof<'_> {
        GroupProof::Recorded {
            leader_start: start,
            mark: MARK,
        }
    }

    /// A `sleep` leading a group of its own; killed (and reaped) on drop.
    struct Leader(std::process::Child);
    impl Drop for Leader {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }
    fn leader(marked: bool) -> Leader {
        use std::os::unix::process::CommandExt;
        let mut cmd = std::process::Command::new("sleep");
        cmd.arg("30").process_group(0);
        if marked {
            cmd.env("DEVLORE_KILL_TEST", "1");
        }
        Leader(cmd.spawn().unwrap())
    }

    #[test]
    fn refuses_group_zero_and_one_whatever_the_proof() {
        for proof in [
            GroupProof::Spawned,
            GroupProof::OwnLed,
            GroupProof::Started { leader_start: "x" },
            recorded(None),
        ] {
            assert!(check_group(0, proof).is_err());
            assert!(check_group(1, proof).is_err());
            assert!(signal_group(0, Signal::SIGCONT, proof).is_err());
            assert!(signal_group(1, Signal::SIGCONT, proof).is_err());
        }
        assert!(check_group(u32::MAX, GroupProof::Spawned).is_err());
    }

    #[test]
    fn refuses_its_own_group_and_session() {
        let own = u32::try_from(getpgrp().as_raw()).unwrap();
        assert!(check_group(own, GroupProof::Spawned).is_err());
        assert!(check_group(own, recorded(None)).is_err());
        let session = u32::try_from(getsid(None).unwrap().as_raw()).unwrap();
        if session > 1 {
            assert!(check_group(session, GroupProof::Spawned).is_err());
            assert!(check_group(session, GroupProof::OwnLed).is_err());
        }
        // The test harness doesn't lead its group (or, if it does, the
        // group is its session's): OwnLed refuses either way unless this
        // process leads a group that isn't its session.
        if getpgrp() != getpid() {
            assert!(check_group(own, GroupProof::OwnLed).is_err());
        }
    }

    #[test]
    fn refuses_a_recorded_group_whose_leader_started_at_another_time() {
        let child = leader(true);
        let pgid = child.0.id();
        let start = process_info(pgid).unwrap().start;
        assert!(check_group(pgid, recorded(Some(&start))).is_ok());
        assert!(check_group(pgid, recorded(Some("not-its-start"))).is_err());
    }

    #[test]
    fn refuses_a_recorded_group_whose_leader_lacks_devlores_mark() {
        let child = leader(false);
        let pgid = child.0.id();
        let start = process_info(pgid).unwrap().start;
        assert!(check_group(pgid, recorded(Some(&start))).is_err());
        assert!(check_group(pgid, recorded(None)).is_err());
        let args = LeaderMark::Args {
            args: &["30"],
            parent: Some(std::process::id()),
        };
        let by_args = |mark| GroupProof::Recorded {
            leader_start: None,
            mark,
        };
        assert!(check_group(pgid, by_args(args)).is_ok());
        let wrong_parent = LeaderMark::Args {
            args: &["30"],
            parent: Some(1),
        };
        assert!(check_group(pgid, by_args(wrong_parent)).is_err());
    }

    #[test]
    fn a_started_group_needs_its_leaders_start_time_not_a_mark() {
        let child = leader(false);
        let pgid = child.0.id();
        let start = process_info(pgid).unwrap().start;
        assert!(
            check_group(
                pgid,
                GroupProof::Started {
                    leader_start: &start
                }
            )
            .is_ok()
        );
        assert!(
            check_group(
                pgid,
                GroupProof::Started {
                    leader_start: "other"
                }
            )
            .is_err()
        );
        assert!(
            check_group(
                1,
                GroupProof::Started {
                    leader_start: &start
                }
            )
            .is_err()
        );
    }

    #[test]
    fn refuses_a_recorded_group_whose_leader_is_gone() {
        let mut child = std::process::Command::new("true").spawn().unwrap();
        let pid = child.id();
        child.wait().unwrap();
        assert!(check_group(pid, recorded(None)).is_err());
    }

    #[test]
    fn signals_a_marked_group_it_may() {
        let mut child = leader(true);
        let pgid = child.0.id();
        signal_group(pgid, Signal::SIGKILL, recorded(None)).unwrap();
        let status = child.0.wait().unwrap();
        assert!(!status.success());
    }

    #[test]
    fn parses_only_plain_group_ids_above_one() {
        assert_eq!(parse_pgid("1234\n"), Some(1234));
        for bad in [
            "",
            "0",
            "1",
            "-5",
            "+5",
            "12a",
            "1 2",
            "99999999999",
            "2147483648",
        ] {
            assert_eq!(parse_pgid(bad), None, "{bad:?}");
        }
    }
}
