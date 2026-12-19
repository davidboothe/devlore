//! The `local` launcher: `git worktree add`, then the agent's headless
//! command as a background process under `devlore run supervise`.
//!
//! - **Worktrees**: on the task branch, which is reused when it exists
//!   (locally, then as `origin/<branch>`) and otherwise created from the
//!   target branch (`origin/<base>`, then `<base>`). An existing worktree is
//!   reused as it is. A path that is the main checkout, or inside it, is
//!   refused: no agent ever runs there.
//! - **Liveness** comes from an exclusive `flock` (via `fs4`) on
//!   `<gitdir>/devlore/run.json`, held by the supervisor for the whole run.
//!   The OS drops it when the supervisor exits, however it exits, and on
//!   reboot. Lock free: stopped. Lock held: live. Anything else (the lock
//!   can't be checked, the record can't be read while locked): live, and
//!   [`Liveness::Live::unknown`] says why. One more cautious case: the
//!   lock is free but the record has no end (its supervisor was killed)
//!   and the run's process group still has a running member: live, unless
//!   the record is from another boot, or the group's leader is a later
//!   process that got the same pid (its start time isn't the recorded
//!   one).
//! - **Start** spawns the supervisor detached (its own session, stdin a
//!   pipe that carries the request and then closes, stderr null) and
//!   returns once it says `ready` on its stdout: by then it holds the lock
//!   and the agent is running. A supervisor that exits before that fails
//!   the start; whatever it recorded has an end, so it is never live.
//! - **Stop** sends SIGTERM to the run's process group, waits, then
//!   SIGKILL, leaving a stop marker (read by the supervisor when the agent
//!   exits) just before the SIGTERM. A held lock alone doesn't prove the
//!   recorded group is the run's: a `run status` or `run start` checking
//!   liveness holds it for an instant on a record that ended long ago, and
//!   a new supervisor holds it before it has written its own ids. So stop
//!   signals only after checking, right before each signal, that the
//!   record read while the lock is held has no `end`, that its supervisor
//!   is alive, and that the group's leader is that supervisor's child
//!   (`/proc/<pgid>/stat` on Linux, `ps` on macOS) and started when the
//!   record says. The supervisor writes `end` before it reaps the leader,
//!   so a record without an end names an unreaped leader. What remains is
//!   the instant between the last check and the signal.

use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use devlore_core::run::{LOCAL, Outcome, RunEnd, RunRecord};
use fs4::FileExt;
use nix::sys::signal::Signal;

use crate::kill::{GroupProof, LeaderMark, signal_group};
use crate::process::{boot_id, group_alive, now, process_alive, process_info};
use crate::supervise::{READY, SuperviseRequest, WATCHDOG_ARGS, WATCHDOG_GRACE};
use crate::{
    LaunchError, Launcher, Liveness, RunRequest, StopResult, Worktree, WorktreeOrigin,
    WorktreeRequest,
};

/// The run record's file name in `<gitdir>/devlore/`.
pub const RECORD: &str = "run.json";
/// The marker `run stop` leaves for the supervisor.
pub const STOP_MARKER: &str = "stop-requested";
/// How long `stop` looks again at a locked record that doesn't name a run
/// it can signal (yet).
const VERIFY_WAIT: Duration = Duration::from_secs(1);

/// The `local` launcher.
#[derive(Debug, Clone)]
pub struct LocalLauncher {
    /// The `devlore` binary that runs `devlore run supervise`.
    pub supervisor: PathBuf,
    /// How long `stop` waits after SIGTERM before SIGKILL.
    pub stop_grace: Duration,
    /// How long `start` waits for the supervisor to say it is ready.
    pub ready_timeout: Duration,
}

impl LocalLauncher {
    /// A launcher whose supervisor is the `devlore` binary at `supervisor`.
    pub fn new(supervisor: impl Into<PathBuf>) -> Self {
        LocalLauncher {
            supervisor: supervisor.into(),
            stop_grace: Duration::from_secs(10),
            ready_timeout: Duration::from_secs(30),
        }
    }
}

fn other(message: impl Into<String>) -> LaunchError {
    LaunchError::Other(message.into())
}

// ---------------------------------------------------------------------------
// git

/// Runs git in `dir`; its trimmed stdout, or its stderr as the error.
fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("could not run git: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
    } else {
        Err(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

fn git_ok(dir: &Path, args: &[&str]) -> bool {
    git(dir, args).is_ok()
}

/// `path` made absolute against `base`, with `.` and `..` resolved
/// lexically.
fn absolute(base: &Path, path: &Path) -> PathBuf {
    let joined = if path.is_absolute() {
        path.to_path_buf()
    } else {
        base.join(path)
    };
    let mut out = PathBuf::new();
    for c in joined.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other),
        }
    }
    out
}

/// `path` with symlinks resolved as far as it exists: the deepest existing
/// ancestor canonicalized, the rest appended.
fn resolved(path: &Path) -> PathBuf {
    let mut missing = Vec::new();
    let mut cur = path.to_path_buf();
    loop {
        if let Ok(real) = cur.canonicalize() {
            return missing
                .iter()
                .rev()
                .fold(real, |p, c: &std::ffi::OsString| p.join(c));
        }
        match (cur.file_name().map(|f| f.to_os_string()), cur.parent()) {
            (Some(name), Some(parent)) => {
                missing.push(name);
                cur = parent.to_path_buf();
            }
            _ => return path.to_path_buf(),
        }
    }
}

/// The repository's common git directory, canonical.
fn common_dir(dir: &Path) -> Result<PathBuf, String> {
    let common = git(dir, &["rev-parse", "--git-common-dir"])?;
    Ok(resolved(&absolute(dir, Path::new(&common))))
}

/// The main checkout of the repository `dir` is in: the directory holding
/// its common `.git`. `None` for a bare repository.
pub fn main_checkout(dir: &Path) -> Result<Option<PathBuf>, String> {
    let common = common_dir(dir)?;
    if common.file_name().is_some_and(|n| n == ".git") {
        Ok(common.parent().map(Path::to_path_buf))
    } else {
        Ok(None)
    }
}

/// A worktree's own git directory, absolute: where its run record goes.
pub fn worktree_gitdir(worktree: &Path) -> Result<PathBuf, String> {
    let dir = git(worktree, &["rev-parse", "--git-dir"])?;
    Ok(absolute(worktree, Path::new(&dir)))
}

/// `<gitdir>/devlore`: the run record's directory.
pub fn run_dir(worktree: &Path) -> Result<PathBuf, String> {
    Ok(worktree_gitdir(worktree)?.join("devlore"))
}

/// Refuses a path that is the main checkout or inside it.
fn refuse_main_checkout(main: Option<&Path>, path: &Path) -> Result<(), LaunchError> {
    if let Some(main) = main
        && resolved(path).starts_with(main)
    {
        return Err(other(format!(
            "refused: {} is in the main checkout ({}); agents only run in issue worktrees: \
             set paths.worktrees outside the repository",
            path.display(),
            main.display()
        )));
    }
    Ok(())
}

fn ref_exists(repo: &Path, full: &str) -> bool {
    git_ok(repo, &["show-ref", "--verify", "--quiet", full])
}

// ---------------------------------------------------------------------------
// The run record and its lock

/// What trying the lock on a record found.
enum Lock {
    /// No record.
    Missing,
    /// We hold it now (the run stopped); released when the file drops.
    Acquired(File),
    /// Another process holds it: the run is live.
    Held(File),
    /// The lock couldn't be checked.
    Error(String),
}

fn try_lock(path: &Path) -> Lock {
    let file = match File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Lock::Missing,
        Err(e) => return Lock::Error(format!("could not open {}: {e}", path.display())),
    };
    match FileExt::try_lock(&file) {
        Ok(()) => Lock::Acquired(file),
        Err(fs4::TryLockError::WouldBlock) => Lock::Held(file),
        Err(fs4::TryLockError::Error(e)) => Lock::Error(format!(
            "could not check the lock on {}: {e}",
            path.display()
        )),
    }
}

pub(crate) fn read_record(mut file: &File) -> Result<RunRecord, String> {
    let mut text = String::new();
    file.rewind().map_err(|e| e.to_string())?;
    file.read_to_string(&mut text).map_err(|e| e.to_string())?;
    RunRecord::from_json(&text)
}

/// Rewrites a record in place, on the open (and locked) file: a rename
/// would put the record on a new inode and lose the lock.
pub fn write_record(mut file: &File, record: &RunRecord) -> io::Result<()> {
    file.set_len(0)?;
    file.rewind()?;
    file.write_all(record.to_json().as_bytes())?;
    file.sync_data()
}

/// Liveness from the record at `<run_dir>/run.json`. A record that can't
/// be read while another process holds its lock is read again for up to
/// [`VERIFY_WAIT`]: the supervisor rewrites it in place (truncate, then
/// write), so a reader can catch it empty or half written.
fn record_liveness(run_dir: &Path) -> Liveness {
    let deadline = Instant::now() + VERIFY_WAIT;
    loop {
        match record_liveness_once(run_dir) {
            (_, Unreadable::Yes) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(25));
            }
            (liveness, _) => return liveness,
        }
    }
}

/// Whether [`record_liveness_once`] found a held lock on a record that
/// can't be read (yet).
#[derive(PartialEq)]
enum Unreadable {
    Yes,
    No,
}

/// [`record_liveness`], looking once.
fn record_liveness_once(run_dir: &Path) -> (Liveness, Unreadable) {
    let liveness = match try_lock(&run_dir.join(RECORD)) {
        Lock::Missing => Liveness::NoRun,
        Lock::Error(why) => Liveness::Live {
            record: None,
            unknown: Some(why),
        },
        Lock::Held(file) => match read_record(&file) {
            Ok(record) => Liveness::Live {
                record: Some(record),
                unknown: None,
            },
            Err(e) => {
                let liveness = Liveness::Live {
                    record: None,
                    unknown: Some(format!(
                        "its run record is locked by another process but can't be read ({e})"
                    )),
                };
                return (liveness, Unreadable::Yes);
            }
        },
        Lock::Acquired(file) => {
            let record = read_record(&file).ok();
            drop(file);
            match record {
                Some(r) if r.end.is_none() && r.pgid.is_some_and(|g| group_is_the_runs(&r, g)) => {
                    let pgid = r.pgid.unwrap_or_default();
                    Liveness::Live {
                        record: Some(r),
                        unknown: Some(format!(
                            "its supervisor is gone, but process group {pgid} is still running"
                        )),
                    }
                }
                record => Liveness::Stopped { record },
            }
        }
    };
    (liveness, Unreadable::No)
}

/// Whether another process holds the lock on a worktree's run record:
/// `Some(true)` when one does (a supervisor, most likely: don't remove the
/// record then), `Some(false)` when none does or there is no record,
/// `None` when it can't be checked.
pub fn record_lock_held(worktree: &Path) -> Option<bool> {
    match try_lock(&run_dir(worktree).ok()?.join(RECORD)) {
        Lock::Held(_) => Some(true),
        Lock::Missing | Lock::Acquired(_) => Some(false),
        Lock::Error(_) => None,
    }
}

/// Whether process group `pgid`, recorded by a run whose supervisor is
/// gone, still has running members that are the run's. Not when the record
/// is from another boot, nor when the group's leader is a later process
/// that got the same pid (its start time isn't the recorded one: while the
/// run's group had members, its id couldn't go to a new process). Without
/// a boot id or a start time to compare (an older record), any running
/// member counts.
pub(crate) fn group_is_the_runs(record: &RunRecord, pgid: u32) -> bool {
    if let (Some(then), Some(now)) = (&record.boot_id, boot_id())
        && *then != now
    {
        return false;
    }
    if !group_alive(pgid) {
        return false;
    }
    match (&record.leader_start, process_info(pgid)) {
        (Some(start), Some(leader)) => leader.start == *start,
        _ => true,
    }
}

/// Why the run a record names can't be signalled now, if it can't: the
/// checks `stop` makes right before each signal. `Ok` is the process group.
fn signallable(record: &RunRecord) -> Result<u32, String> {
    if let Some(end) = &record.end {
        return Err(format!("it ended ({})", end.outcome.describe()));
    }
    let (Some(pgid), Some(supervisor)) = (record.pgid, record.supervisor) else {
        return Err("its record has no process group yet".into());
    };
    if let (Some(then), Some(now)) = (&record.boot_id, boot_id())
        && *then != now
    {
        return Err("its record is from another boot".into());
    }
    if !process_alive(supervisor) {
        return Err(format!("its supervisor (pid {supervisor}) is gone"));
    }
    let Some(leader) = process_info(pgid) else {
        return Err(format!("its process group's leader (pid {pgid}) is gone"));
    };
    if leader.ppid != supervisor {
        return Err(format!(
            "pid {pgid} is not its supervisor's child (its parent is {})",
            leader.ppid
        ));
    }
    if let Some(start) = &record.leader_start
        && leader.start != *start
    {
        return Err(format!("pid {pgid} is a later process than its leader"));
    }
    Ok(pgid)
}

/// The record read while another process holds its lock, when that record
/// can be signalled. `Err` says why not; `Ok(None)` means the lock isn't
/// held (the run stopped, or there is none).
fn held_and_signallable(path: &Path) -> Result<Option<(RunRecord, u32)>, String> {
    match try_lock(path) {
        Lock::Held(file) => {
            let record =
                read_record(&file).map_err(|e| format!("its run record can't be read ({e})"))?;
            let pgid = signallable(&record)?;
            Ok(Some((record, pgid)))
        }
        Lock::Error(why) => Err(why),
        Lock::Missing | Lock::Acquired(_) => Ok(None),
    }
}

/// `stop`'s error when the run it verified changed before the signal (it
/// ended, most likely) and a run is live there again.
fn changed_before_signal(worktree: &Path) -> LaunchError {
    other(format!(
        "a run is live in {}, but nothing was signalled: the run devlore checked changed \
         before it could be signalled (it may have ended and another started). Check \
         `devlore run status`, then stop it again",
        worktree.display()
    ))
}

// ---------------------------------------------------------------------------
// Finding the agent's program

/// Where `program` is: a path (relative to `cwd`) when it has a `/`, else
/// the first match on `PATH`. Only executable files count.
pub fn find_program(program: &str, cwd: &Path) -> Option<PathBuf> {
    let executable = |p: &Path| {
        p.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    };
    if program.contains('/') {
        let p = absolute(cwd, Path::new(program));
        return executable(&p).then_some(p);
    }
    if program.is_empty() {
        return None;
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| absolute(cwd, &dir).join(program))
        .find(|p| executable(p))
}

// ---------------------------------------------------------------------------

impl Launcher for LocalLauncher {
    fn prepare(&self, req: &WorktreeRequest) -> Result<Worktree, LaunchError> {
        let repo = &req.repo;
        // `git worktree add -b <branch>` hands the branch on to `git branch`
        // with no `--`: a name starting with `-` would be read as an option
        // there (`-D` deletes the base branch). Git never names a branch so.
        for (what, name) in [("task branch", &req.branch), ("target branch", &req.base)] {
            if name.is_empty() || name.starts_with('-') {
                return Err(other(format!(
                    "refused: the {what} `{name}` is not a branch name git allows"
                )));
            }
        }
        let main = main_checkout(repo).map_err(other)?;
        let path = absolute(repo, &req.path);
        refuse_main_checkout(main.as_deref(), &path)?;

        if path.exists() {
            let ours = common_dir(repo).map_err(other)?;
            let theirs = common_dir(&path).ok();
            let top = git(&path, &["rev-parse", "--show-toplevel"])
                .ok()
                .map(|t| resolved(Path::new(&t)));
            if theirs.as_ref() != Some(&ours) || top.as_ref() != Some(&resolved(&path)) {
                return Err(other(format!(
                    "{} exists but is not a worktree of this repository: move it away",
                    path.display()
                )));
            }
            let branch = git(&path, &["rev-parse", "--abbrev-ref", "HEAD"]).map_err(other)?;
            return Ok(Worktree {
                path,
                branch,
                origin: WorktreeOrigin::Reused,
            });
        }

        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| other(format!("could not create {}: {e}", parent.display())))?;
        }
        // A worktree directory deleted by hand stays registered until pruned.
        let _ = git(repo, &["worktree", "prune"]);
        let has_origin = git(repo, &["remote"])
            .map(|r| r.lines().any(|l| l == "origin"))
            .unwrap_or(false);
        if has_origin {
            // Best effort: offline, the refs already fetched are used.
            let _ = git(repo, &["fetch", "--quiet", "origin"]);
        }
        // Branch names and paths come from config and the forge: each goes
        // after `--end-of-options`, or as `-b`'s value (which git takes as
        // is, leading `-` and all), so none is ever read as an option.
        let b = req.branch.as_str();
        let p = path.to_string_lossy().into_owned();
        let remote_branch = format!("origin/{b}");
        let origin = if ref_exists(repo, &format!("refs/heads/{b}")) {
            git(
                repo,
                &["worktree", "add", "--quiet", "--end-of-options", &p, b],
            )
            .map_err(other)?;
            WorktreeOrigin::ExistingBranch
        } else if ref_exists(repo, &format!("refs/remotes/origin/{b}")) {
            git(
                repo,
                &[
                    "worktree",
                    "add",
                    "--quiet",
                    "--track",
                    "-b",
                    b,
                    "--end-of-options",
                    &p,
                    &remote_branch,
                ],
            )
            .map_err(other)?;
            WorktreeOrigin::ExistingBranch
        } else {
            let base = &req.base;
            let start = if ref_exists(repo, &format!("refs/remotes/origin/{base}")) {
                format!("origin/{base}")
            } else if ref_exists(repo, &format!("refs/heads/{base}")) {
                base.clone()
            } else {
                return Err(other(format!(
                    "the target branch `{base}` is not in this repository (as origin/{base} \
                     or {base}): fetch it first"
                )));
            };
            git(
                repo,
                &[
                    "worktree",
                    "add",
                    "--quiet",
                    "--no-track",
                    "-b",
                    b,
                    "--end-of-options",
                    &p,
                    &start,
                ],
            )
            .map_err(other)?;
            WorktreeOrigin::FromBase(base.clone())
        };
        Ok(Worktree {
            path,
            branch: req.branch.clone(),
            origin,
        })
    }

    fn start(&self, worktree: &Path, run: &RunRequest) -> Result<RunRecord, LaunchError> {
        // Never in the main checkout, whatever the caller prepared.
        let gitdir = worktree_gitdir(worktree).map_err(other)?;
        let common = common_dir(worktree).map_err(other)?;
        if resolved(&gitdir) == common {
            return Err(other(format!(
                "refused: {} is the main checkout; agents only run in issue worktrees",
                worktree.display()
            )));
        }
        // The program first: a missing agent records nothing.
        let program = run.command.first().cloned().unwrap_or_default();
        if find_program(&program, worktree).is_none() {
            return Err(LaunchError::MissingProgram {
                program,
                key: run.command_key.clone(),
            });
        }
        let liveness = self.liveness(worktree);
        if liveness.is_live() {
            return Err(LaunchError::Live {
                worktree: worktree.to_path_buf(),
                liveness: Box::new(liveness),
            });
        }

        let request = SuperviseRequest {
            worktree: worktree.to_path_buf(),
            run_dir: gitdir.join("devlore"),
            record: RunRecord {
                launcher: LOCAL.into(),
                issue: run.issue,
                role: run.role.clone(),
                mode: run.mode.clone(),
                agent: run.agent.clone(),
                pid: None,
                pgid: None,
                supervisor: None,
                boot_id: None,
                leader_start: None,
                terminal: None,
                started: run.started.clone(),
                log: run.log.to_string_lossy().into_owned(),
                end: None,
            },
            command: run.command.clone(),
            prompt: run.prompt.clone(),
            env_remove: run.env_remove.clone(),
        };
        let mut cmd = Command::new(&self.supervisor);
        cmd.args(["run", "supervise"])
            .current_dir("/")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null());
        for var in &run.env_remove {
            cmd.env_remove(var);
        }
        let mut child = cmd.spawn().map_err(|e| {
            other(format!(
                "could not start the supervisor {}: {e}",
                self.supervisor.display()
            ))
        })?;
        let json = serde_json::to_string(&request).expect("requests serialize");
        if let Some(mut stdin) = child.stdin.take() {
            // A supervisor that died early shows up below, as no `ready`.
            let _ = stdin.write_all(json.as_bytes());
        }
        let stdout = child.stdout.take().expect("piped");
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            let read = BufReader::new(stdout).read_line(&mut line);
            let _ = tx.send(read.map(|_| line));
        });
        let line = match rx.recv_timeout(self.ready_timeout) {
            Ok(Ok(line)) => line,
            Ok(Err(e)) => format!("error: could not read the supervisor's answer: {e}"),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(other(format!(
                    "the supervisor did not say it was ready within {}s; it was killed",
                    self.ready_timeout.as_secs()
                )));
            }
        };
        if let Some(json) = line.trim_end().strip_prefix(READY) {
            // The supervisor runs on. `start` never waits for it, but a
            // long-lived caller (a test, the runner) must reap it when it
            // exits, or it stays a zombie: a detached thread does.
            std::thread::spawn(move || {
                let _ = child.wait();
            });
            return RunRecord::from_json(json.trim())
                .map_err(|e| other(format!("the supervisor's record doesn't parse: {e}")));
        }
        let status = child.wait().ok();
        let line = line.trim();
        if line == crate::supervise::BUSY {
            return Err(LaunchError::Live {
                worktree: worktree.to_path_buf(),
                liveness: Box::new(self.liveness(worktree)),
            });
        }
        let why = match line.strip_prefix("error: ") {
            Some(m) => m.to_string(),
            None => format!(
                "the supervisor exited before the run started ({})",
                status.map_or_else(|| "unknown status".into(), |s| s.to_string())
            ),
        };
        Err(other(why))
    }

    fn liveness(&self, worktree: &Path) -> Liveness {
        if !worktree.join(".git").exists() {
            return Liveness::NoRun;
        }
        match run_dir(worktree) {
            Ok(dir) => record_liveness(&dir),
            Err(e) => Liveness::Live {
                record: None,
                unknown: Some(format!("its git directory can't be found ({e})")),
            },
        }
    }

    fn stop(&self, worktree: &Path) -> Result<StopResult, LaunchError> {
        if !worktree.join(".git").exists() {
            return Ok(StopResult::NotLive(Liveness::NoRun));
        }
        let dir = run_dir(worktree).map_err(other)?;
        let path = dir.join(RECORD);

        // A run to signal: the record read while its supervisor holds the
        // lock, checked. A held lock on a record that doesn't check out may
        // be a moment's (a liveness check, a supervisor about to write its
        // ids): look again for a while before giving up.
        let deadline = Instant::now() + VERIFY_WAIT;
        let (record, pgid) = loop {
            match held_and_signallable(&path) {
                Ok(Some(found)) => break found,
                Ok(None) => {
                    let liveness = record_liveness(&dir);
                    if let Liveness::Live {
                        unknown: Some(why), ..
                    } = &liveness
                    {
                        return Err(other(format!(
                            "can't tell whether the run in {} is live, so it wasn't \
                             signalled: {why}",
                            worktree.display()
                        )));
                    }
                    if liveness.is_live() && Instant::now() >= deadline {
                        return Err(other(format!(
                            "the run record {} is locked, but nothing was signalled: no \
                             record devlore could verify was read while it was",
                            path.display()
                        )));
                    }
                    if liveness.is_live() {
                        // Held again by now: look again.
                        std::thread::sleep(Duration::from_millis(25));
                        continue;
                    }
                    return Ok(StopResult::NotLive(liveness));
                }
                Err(why) if Instant::now() >= deadline => {
                    return Err(other(format!(
                        "the run record {} is locked, but nothing was signalled: {why}",
                        path.display()
                    )));
                }
                Err(_) => std::thread::sleep(Duration::from_millis(25)),
            }
        };
        let same = |found: &Result<Option<(RunRecord, u32)>, String>| {
            matches!(found, Ok(Some((r, g)))
                if *g == pgid && r.supervisor == record.supervisor && r.started == record.started)
        };
        // The record is in the worktree's git directory, where the agent
        // can write: the group is signalled only while its leader is still
        // the run's watchdog, started by its supervisor (`signal_group`
        // checks; a forged id is refused).
        let proof = GroupProof::Recorded {
            leader_start: record.leader_start.as_deref(),
            mark: LeaderMark::Args {
                args: WATCHDOG_ARGS,
                parent: record.supervisor,
            },
        };
        let refused = |why: crate::kill::Refused| {
            other(format!(
                "the run's process group {pgid} wasn't signalled: {why}; the run still \
                 counts as live"
            ))
        };
        let held = || matches!(try_lock(&path), Lock::Held(_));
        let wait_free = |limit: Duration| {
            let deadline = Instant::now() + limit;
            while Instant::now() < deadline {
                if !held() {
                    return true;
                }
                std::thread::sleep(Duration::from_millis(25));
            }
            !held()
        };

        // The marker just before the SIGTERM, and only if it is sent: a run
        // that ends by itself meanwhile is recorded as it ended.
        let marker = dir.join(STOP_MARKER);
        fs::write(&marker, b"")
            .map_err(|e| other(format!("could not write the stop marker: {e}")))?;
        let mut signalled = false;
        if same(&held_and_signallable(&path)) {
            if let Err(why) = signal_group(pgid, Signal::SIGTERM, proof) {
                let _ = fs::remove_file(&marker);
                return Err(refused(why));
            }
            signalled = true;
        } else {
            let _ = fs::remove_file(&marker);
        }
        // Not signalled: the run ended by itself; its supervisor is about
        // to free the lock. If the lock stays held, something else holds
        // it now (a new run): say so, never "nothing to stop".
        let mut freed = if signalled {
            wait_free(self.stop_grace)
        } else if wait_free(VERIFY_WAIT) {
            true
        } else {
            return Err(changed_before_signal(worktree));
        };
        if !freed && same(&held_and_signallable(&path)) {
            signal_group(pgid, Signal::SIGKILL, proof).map_err(refused)?;
            freed = wait_free(Duration::from_secs(5));
        }
        if !freed {
            return Err(other(format!(
                "the run's supervisor (pid {}) still holds the lock after SIGKILL to its \
                 process group {pgid}",
                record.supervisor.unwrap_or_default()
            )));
        }

        // The supervisor records how the run ended; if it couldn't (it was
        // killed itself), say it here, but only once the run's group is
        // gone: an agent that ignores SIGTERM may outlive its supervisor
        // for the watchdog's grace (or for good, if the watchdog died too).
        // While it runs, the record keeps no end, so the run counts as live.
        let group_gone = || !group_is_the_runs(&record, pgid);
        if signalled {
            let deadline = Instant::now() + WATCHDOG_GRACE + Duration::from_secs(1);
            while !group_gone() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(25));
            }
        }
        let result = match try_lock(&path) {
            Lock::Acquired(file) => {
                let mut current = read_record(&file).unwrap_or_else(|_| record.clone());
                if current.end.is_none() && signalled {
                    if !group_gone() {
                        drop(file);
                        let _ = fs::remove_file(&marker);
                        return Err(other(format!(
                            "the run's supervisor (pid {}) is gone, but its process group \
                             {pgid} is still running after SIGTERM and SIGKILL: the run \
                             still counts as live; check `devlore run status`",
                            record.supervisor.unwrap_or_default()
                        )));
                    }
                    current.end = Some(RunEnd {
                        at: now().rfc3339,
                        outcome: Outcome::StoppedByUser,
                    });
                    let rw = OpenOptions::new().write(true).open(&path);
                    if let Ok(rw) = rw {
                        let _ = write_record(&rw, &current);
                    }
                }
                if signalled {
                    StopResult::Stopped(current)
                } else {
                    StopResult::NotLive(Liveness::Stopped {
                        record: Some(current),
                    })
                }
            }
            _ if signalled => StopResult::Stopped(record),
            _ => match self.liveness(worktree) {
                liveness if liveness.is_live() => return Err(changed_before_signal(worktree)),
                liveness => StopResult::NotLive(liveness),
            },
        };
        if signalled {
            let _ = fs::remove_file(&marker);
        }
        Ok(result)
    }
}
