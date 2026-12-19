//! `devlore run supervise`: the process a local run lives under.
//!
//! The supervisor reads a [`SuperviseRequest`] (JSON) on stdin, then:
//!
//! 1. starts its own session, so it outlives the `run start` that spawned
//!    it and no terminal signal reaches it; its pid is then the session id
//!    of the watchdog, the agent and whatever they start (`process_group`
//!    changes the group, never the session), which is how a command tells
//!    it runs inside a launched run even without `DEVLORE_RUN`;
//! 2. opens `<gitdir>/devlore/run.json` and takes an exclusive `flock` on it,
//!    held until it exits (if another process holds it, it says
//!    [`BUSY`] and exits). If the previous record has no end and its
//!    process group still runs (its supervisor was killed, but not its
//!    agent), it says [`BUSY`] too and leaves the record alone. Otherwise
//!    it at once rewrites the record as this run's, with no process ids
//!    and no end, so a previous run's ids are never read under this run's
//!    lock;
//! 3. starts the **watchdog** (`devlore run supervise --watchdog`) as the
//!    leader of a new process group and records the group (its id and the
//!    leader's start time; if that write fails, it kills the watchdog and
//!    starts no agent), then the agent in that group: its
//!    command, in the worktree, the prompt on stdin, stdout and stderr to
//!    the log, without the environment variables the request removes and
//!    with `DEVLORE_RUN=<issue>:<role>` (the log is created mode 0600);
//! 4. writes the record (pids, the boot id and the leader's start time
//!    included) in place on the locked file, and says `ready <record>` on
//!    stdout: `run start` returns then;
//! 5. waits for the agent; then kills what is left of the group (anything
//!    the agent left running, and the watchdog), records how the run ended
//!    (`stopped by user` when `run stop` left its marker and a signal ended
//!    the agent; its own exit status otherwise), and only then
//!    reaps the watchdog and exits, which frees the lock.
//!
//! **Orphans.** If the supervisor itself is killed (SIGKILL included), the
//! lock frees at once, and the agent must not keep working in the worktree
//! unnoticed. The watchdog's stdin is a pipe only the supervisor writes to,
//! so it reads end-of-file the moment the supervisor dies; it then sends
//! SIGTERM to the run's group, waits [`WATCHDOG_GRACE`], and sends SIGKILL
//! (to itself too). It ignores SIGTERM, SIGINT and SIGHUP meanwhile (they
//! are blocked, not handled). This works the same on Linux and macOS, with
//! no `unsafe` (`PR_SET_PDEATHSIG` would need `pre_exec`, exists only on
//! Linux, and only reaches the agent, not what it spawned).
//!
//! Because the watchdog leads the group, the group id stays taken while it
//! lives, and while the supervisor hasn't reaped it. A held lock alone does
//! not prove that (a `run status` holds the lock for an instant on a record
//! that ended long ago, and a new supervisor holds it before it has
//! written its own ids), so `run stop` signals only a group it has
//! verified: the record read under the held lock has no `end`, its
//! supervisor is alive, and the group's leader is that supervisor's child,
//! started when the record says. The supervisor writes `end` before it
//! reaps the watchdog, so a record without an end always names an
//! unreaped leader.
//!
//! What still escapes: a process the agent moves to another session or
//! group (a daemon), and killing the supervisor and the watchdog together.
//! For the second, liveness looks at the record's group: if it still has
//! running members after the lock freed, the run counts as live, unless
//! the record is from another boot or the group's leader is a later
//! process with the same pid (its start time differs): then the group is
//! someone else's.
//!
//! **Environment.** The agent inherits devlore's environment (so `PATH`,
//! `HOME`, and the token of each identity its role's `devlore` commands
//! act as), minus the variables the request removes: the human's token
//! variables, and the token variables of identities its role doesn't use
//! (`devlore_core::run::agent_env_removals`). That is hardening, not a
//! boundary: the agent runs as the same OS user, so it could still read
//! the human's keychain entry, token file or `gh` login, or another
//! identity's keychain entry, itself. devlore never hands them over, and
//! every write an agent makes goes through `devlore`, which only ever uses
//! the identities' tokens.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, ExitStatus, Stdio};
use std::time::Duration;

use devlore_core::run::{LAUNCHED_RUN_VAR, Outcome, RunEnd, RunRecord, launched_run_value};
use fs4::FileExt;
use nix::sys::signal::{SigSet, SigmaskHow, Signal, sigprocmask};
use nix::unistd::{getpgrp, setsid};
use serde::{Deserialize, Serialize};

use crate::kill::{GroupProof, signal_group};
use crate::local::{RECORD, STOP_MARKER, group_is_the_runs, read_record, write_record};
use crate::process::{boot_id, now, process_info};

/// The supervisor's first line once the run is live, followed by the
/// record as one line of JSON.
pub const READY: &str = "ready ";
/// The supervisor's only line when another process holds the lock.
pub const BUSY: &str = "busy";
/// The watchdog's arguments after the devlore binary: `run stop` checks a
/// run's group leader has them before it signals the group.
pub const WATCHDOG_ARGS: &[&str] = &["run", "supervise", "--watchdog"];
/// How long the watchdog waits between SIGTERM and SIGKILL.
pub const WATCHDOG_GRACE: Duration = Duration::from_secs(2);

/// What `run start` hands the supervisor.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SuperviseRequest {
    pub worktree: PathBuf,
    /// `<gitdir>/devlore`.
    pub run_dir: PathBuf,
    /// The record, without pids or an end.
    pub record: RunRecord,
    pub command: Vec<String>,
    pub prompt: String,
    pub env_remove: Vec<String>,
}

/// Runs the supervisor: reads the request from `input`, answers on `out`,
/// returns the exit code.
pub fn supervise(input: impl Read, mut out: impl Write) -> i32 {
    let mut say = |line: &str| {
        let _ = writeln!(out, "{line}");
        let _ = out.flush();
    };
    // Its own session: `run start` and its terminal can go away, and the
    // session id is this pid, which `refuse_in_launched_run` checks. (It
    // fails only for a process group leader, which `run start` never makes
    // it; one already leading its session is as good.)
    if let Err(e) = setsid()
        && crate::process::session_id() != Some(std::process::id())
    {
        say(&format!("error: could not start a session of its own: {e}"));
        return 1;
    }
    let mut text = String::new();
    let mut input = input;
    if let Err(e) = input.read_to_string(&mut text) {
        say(&format!("error: could not read the run request: {e}"));
        return 1;
    }
    let req: SuperviseRequest = match serde_json::from_str(&text) {
        Ok(r) => r,
        Err(e) => {
            say(&format!("error: the run request doesn't parse: {e}"));
            return 1;
        }
    };
    match run(&req, &mut say) {
        Ok(()) => 0,
        Err(Failed::Busy) => {
            say(BUSY);
            1
        }
        Err(Failed::Message(m)) => {
            say(&format!("error: {m}"));
            1
        }
    }
}

enum Failed {
    Busy,
    Message(String),
}

fn failed(m: impl Into<String>) -> Failed {
    Failed::Message(m.into())
}

/// Takes the lock, retrying briefly: a `run status` checking the lock
/// holds it for an instant.
fn lock(file: &File) -> Result<(), Failed> {
    for _ in 0..40 {
        match FileExt::try_lock(file) {
            Ok(()) => return Ok(()),
            Err(fs4::TryLockError::WouldBlock) => std::thread::sleep(Duration::from_millis(25)),
            Err(fs4::TryLockError::Error(e)) => {
                return Err(failed(format!("could not lock the run record: {e}")));
            }
        }
    }
    Err(Failed::Busy)
}

fn outcome(status: io::Result<ExitStatus>) -> Outcome {
    use std::os::unix::process::ExitStatusExt;
    match status {
        Ok(s) => match (s.code(), s.signal()) {
            (Some(code), _) => Outcome::Exited { code },
            (None, Some(signal)) => Outcome::Killed { signal },
            (None, None) => Outcome::Failed {
                error: format!("unknown exit status {s}"),
            },
        },
        Err(e) => Outcome::Failed {
            error: format!("could not wait for the agent: {e}"),
        },
    }
}

/// How a run ended, from the agent's exit status and whether `run stop`
/// left its marker. `stopped by user` only when the marker is there *and*
/// a signal ended the agent: `run stop` writes the marker just before its
/// SIGTERM, so an agent that exits by itself meanwhile (before the signal,
/// or handling it and exiting with a status of its own) is recorded as it
/// exited.
fn recorded_outcome(marker: bool, status: io::Result<ExitStatus>) -> Outcome {
    use std::os::unix::process::ExitStatusExt;
    let signalled = status.as_ref().is_ok_and(|s| s.signal().is_some());
    if marker && signalled {
        Outcome::StoppedByUser
    } else {
        outcome(status)
    }
}

fn run(req: &SuperviseRequest, say: &mut dyn FnMut(&str)) -> Result<(), Failed> {
    fs::create_dir_all(&req.run_dir)
        .map_err(|e| failed(format!("could not create {}: {e}", req.run_dir.display())))?;
    let path = req.run_dir.join(RECORD);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(&path)
        .map_err(|e| failed(format!("could not open {}: {e}", path.display())))?;
    lock(&file)?;
    // A previous run whose supervisor is gone may still be running: its
    // record has no end and its group still has members that are its
    // (the same check liveness makes). Then this run doesn't start, and
    // the record stays as it is.
    if let Ok(previous) = read_record(&file)
        && previous.end.is_none()
        && previous
            .pgid
            .is_some_and(|g| group_is_the_runs(&previous, g))
    {
        return Err(Failed::Busy);
    }
    // First thing under the lock: claim the record, so nothing reads the
    // previous run's process ids while this one holds the lock.
    let mut record = req.record.clone();
    record.supervisor = Some(std::process::id());
    record.boot_id = boot_id();
    record.pid = None;
    record.pgid = None;
    record.leader_start = None;
    record.end = None;
    write_record(&file, &record)
        .map_err(|e| failed(format!("could not write {}: {e}", path.display())))?;
    let marker = req.run_dir.join(STOP_MARKER);
    let _ = fs::remove_file(&marker);

    // Fails the run before the agent started, recording why.
    let fail_run = |record: &mut RunRecord, error: String| {
        record.end = Some(RunEnd {
            at: now().rfc3339,
            outcome: Outcome::Failed {
                error: error.clone(),
            },
        });
        let _ = write_record(&file, record);
        failed(error)
    };

    let log_path = PathBuf::from(&req.record.log);
    if let Some(dir) = log_path.parent()
        && let Err(e) = fs::create_dir_all(dir)
    {
        return Err(fail_run(
            &mut record,
            format!("could not create {}: {e}", dir.display()),
        ));
    }
    // Only the user reads a log: it holds whatever the agent printed.
    let log = match OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&log_path)
    {
        Ok(log) => log,
        Err(e) => {
            return Err(fail_run(
                &mut record,
                format!("could not open the log {}: {e}", log_path.display()),
            ));
        }
    };
    let log_err = match log.try_clone() {
        Ok(l) => l,
        Err(e) => {
            return Err(fail_run(
                &mut record,
                format!("could not open the log: {e}"),
            ));
        }
    };

    let exe = match std::env::current_exe() {
        Ok(exe) => exe,
        Err(e) => {
            return Err(fail_run(
                &mut record,
                format!("could not find the devlore binary: {e}"),
            ));
        }
    };
    let spawned = Command::new(exe)
        .args(WATCHDOG_ARGS)
        .process_group(0)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let mut watchdog = match spawned {
        Ok(w) => w,
        Err(e) => {
            return Err(fail_run(
                &mut record,
                format!("could not start the watchdog: {e}"),
            ));
        }
    };
    // Held open until the run ends: its end-of-file is what wakes the
    // watchdog if this process dies.
    let watchdog_pipe = watchdog.stdin.take();
    let pgid = watchdog.id();
    // The watchdog is this process's unreaped child and leads its own
    // group: every signal below is to a group this process created.
    let kill_group = || {
        let _ = signal_group(pgid, Signal::SIGKILL, GroupProof::Spawned);
    };
    record.pgid = Some(pgid);
    // Read while the watchdog is this process's unreaped child: its pid
    // can't have been reused.
    record.leader_start = process_info(pgid).map(|i| i.start);
    // The group goes on record before anything else joins it: if this
    // process dies from here on, liveness still finds the agent's group.
    // No record, no agent.
    if let Err(e) = write_record(&file, &record) {
        kill_group();
        let error = fail_run(
            &mut record,
            format!("could not write {}: {e}", path.display()),
        );
        let _ = watchdog.wait();
        drop(watchdog_pipe);
        return Err(error);
    }

    let program = req.command.first().cloned().unwrap_or_default();
    let mut cmd = Command::new(&program);
    cmd.args(req.command.iter().skip(1))
        .current_dir(&req.worktree)
        .process_group(pgid as i32)
        .stdin(Stdio::piped())
        .stdout(log)
        .stderr(log_err);
    for var in &req.env_remove {
        cmd.env_remove(var);
    }
    // Marks the agent's environment as a launched run's: the commands that
    // record a human's decision refuse there.
    cmd.env(
        LAUNCHED_RUN_VAR,
        launched_run_value(req.record.issue, &req.record.role),
    );
    let mut agent = match cmd.spawn() {
        Ok(child) => child,
        Err(e) => {
            kill_group();
            // `end` before the watchdog is reaped: see the end of the run.
            let error = fail_run(&mut record, format!("could not start `{program}`: {e}"));
            let _ = watchdog.wait();
            drop(watchdog_pipe);
            return Err(error);
        }
    };
    record.pid = Some(agent.id());
    if let Err(e) = write_record(&file, &record) {
        kill_group();
        let _ = agent.wait();
        let _ = watchdog.wait();
        return Err(failed(format!("could not write {}: {e}", path.display())));
    }

    // The prompt, from a thread: an agent that never reads its stdin
    // mustn't stop the run from going live.
    let prompt = req.prompt.clone();
    let stdin = agent.stdin.take();
    let feeder = std::thread::spawn(move || {
        if let Some(mut stdin) = stdin {
            let _ = stdin.write_all(prompt.as_bytes());
        }
    });

    let line = serde_json::to_string(&record).expect("records serialize");
    say(&format!("{READY}{line}"));

    let status = agent.wait();
    // Whatever the agent left running in the worktree goes with it, and the
    // watchdog with them. The watchdog isn't reaped yet, so the group id is
    // still this run's.
    kill_group();
    let outcome = recorded_outcome(marker.exists(), status);
    let _ = fs::remove_file(&marker);
    record.end = Some(RunEnd {
        at: now().rfc3339,
        outcome,
    });
    // `end` is written before the watchdog is reaped: from the moment the
    // group id could go to another process, the record says the run ended,
    // and `run stop` never signals a run whose record has an end.
    let written = write_record(&file, &record);
    let _ = watchdog.wait();
    drop(watchdog_pipe);
    let _ = feeder.join();
    written.map_err(|e| failed(format!("could not write {}: {e}", path.display())))?;
    // Exiting closes the file, which frees the lock.
    Ok(())
}

/// Runs the watchdog: waits for end-of-file on `input` (its supervisor
/// died, or ended the run), then ends its process group.
pub fn watchdog(mut input: impl Read) -> i32 {
    let mut blocked = SigSet::empty();
    for s in [Signal::SIGTERM, Signal::SIGINT, Signal::SIGHUP] {
        blocked.add(s);
    }
    let _ = sigprocmask(SigmaskHow::SIG_BLOCK, Some(&blocked), None);
    let mut sink = [0u8; 256];
    loop {
        match input.read(&mut sink) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => break,
        }
    }
    // The watchdog leads its own group (its supervisor started it with
    // `process_group(0)`); `OwnLed` refuses any other.
    let Ok(group) = u32::try_from(getpgrp().as_raw()) else {
        return 1;
    };
    if signal_group(group, Signal::SIGTERM, GroupProof::OwnLed).is_err() {
        return 1;
    }
    std::thread::sleep(WATCHDOG_GRACE);
    let _ = signal_group(group, Signal::SIGKILL, GroupProof::OwnLed);
    0
}

#[cfg(test)]
mod tests {
    use std::os::unix::process::ExitStatusExt;

    use super::*;

    /// A wait status: `code` as an exit, or `signal` as a kill.
    fn exited(code: i32) -> io::Result<ExitStatus> {
        Ok(ExitStatus::from_raw(code << 8))
    }

    fn killed(signal: i32) -> io::Result<ExitStatus> {
        Ok(ExitStatus::from_raw(signal))
    }

    #[test]
    fn a_stop_marker_and_a_signal_record_stopped_by_user() {
        assert_eq!(recorded_outcome(true, killed(15)), Outcome::StoppedByUser);
        assert_eq!(recorded_outcome(true, killed(9)), Outcome::StoppedByUser);
    }

    #[test]
    fn an_agent_that_exits_by_itself_despite_the_marker_is_recorded_as_it_exited() {
        // `run stop` wrote its marker, but the agent exited on its own
        // first (or handled the SIGTERM and exited with its own status).
        assert_eq!(
            recorded_outcome(true, exited(0)),
            Outcome::Exited { code: 0 }
        );
        assert_eq!(
            recorded_outcome(true, exited(143)),
            Outcome::Exited { code: 143 }
        );
    }

    #[test]
    fn a_signal_without_the_marker_is_a_kill() {
        assert_eq!(
            recorded_outcome(false, killed(9)),
            Outcome::Killed { signal: 9 }
        );
        assert_eq!(
            recorded_outcome(false, exited(3)),
            Outcome::Exited { code: 3 }
        );
    }
}
