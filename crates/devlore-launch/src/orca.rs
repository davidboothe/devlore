//! The `orca` launcher and presence backend (issue #15; ADR 0028): the
//! same four operations as [`crate::local`], through the `orca` CLI, so an
//! agent runs in a visible Orca terminal; and board cards, tabs and unread
//! marks for a human to see.
//!
//! # The `orca` CLI (an assumption)
//!
//! Orca's CLI isn't documented anywhere devlore's authors could read, so
//! this module assumes the small interface below, and every command line
//! devlore builds for it is made in [`OrcaCli`] and nowhere else
//! (launcher.md, "The orca CLI"). Each call passes `--json` and expects one
//! JSON object on stdout and exit status 0; anything else is a failure.
//! Every value goes as `--key=value`, so none can be read as an option,
//! and the terminal's command goes as separate arguments after `--`, never
//! as a shell string.
//!
//! | Call | Answer |
//! | --- | --- |
//! | `orca status --json` | `{"ok": true}` |
//! | `orca terminal open --json --cwd=<dir> --title=<t> -- <argv…>` | `{"terminal": "<id>"}` |
//! | `orca terminal show --json --id=<id>` | `{"exists": bool, "running": bool}` |
//! | `orca terminal close --json --id=<id>` | `{}` |
//! | `orca card move --json --repo=<r> --issue=<n> --column=<c>` | `{}` |
//! | `orca tab open --json --repo=<r> --url=<url>` | `{}` |
//! | `orca card unread --json --repo=<r> --issue=<n>` | `{}` |
//!
//! The CLI runs with a small allowlisted environment ([`CLI_ENV`]): no
//! token of any kind ever reaches it. A call that doesn't finish within
//! its timeout (two seconds for questions) is killed, with its process
//! group, and counts as "Orca did not answer".
//!
//! # Runs
//!
//! The terminal doesn't run the agent directly: it runs
//! `devlore run orca-agent --request <file> -- <agent command>`
//! ([`orca_agent`]). The request file (mode 0600, created new, in the
//! worktree's git directory, deleted as soon as it is read) carries the
//! prompt, the agent's command and the environment changes, so the prompt
//! never passes through Orca or a shell. The wrapper removes the same
//! token variables the local supervisor does (and every `DEVLORE_TOKEN_*`
//! the role doesn't use, since the terminal inherits Orca's environment,
//! not devlore's), sets `DEVLORE_RUN`, feeds the prompt on stdin, copies
//! the agent's output to the terminal and to the run's log (mode 0600),
//! and records its own pid and how the run ended next to the run record.
//! Its pid stands in the record's `supervisor` field, so the human-decision
//! guard recognises Orca runs as it does local ones.
//!
//! Liveness asks Orca whether the recorded terminal still exists and its
//! agent runs. When Orca doesn't answer, the run counts as live, with the
//! reason `orca did not answer` (ADR 0028).

use std::collections::BTreeMap;
use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use devlore_core::run::{
    LAUNCHED_RUN_VAR, ORCA, Outcome, RunEnd, RunRecord, TOKEN_VAR_PREFIX, launched_run_value,
};
use nix::sys::signal::Signal;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::kill::{GroupProof, LeaderMark, signal_group};
use crate::local::{LocalLauncher, RECORD, run_dir, worktree_gitdir};
use crate::process::now;
use crate::{LaunchError, Launcher, Liveness, RunRequest, StopResult, Worktree, WorktreeRequest};

/// How long a question to Orca may take: `auto` picks Orca only when the
/// app answers within this (README, "Launchers and presence").
pub const ANSWER_TIMEOUT: Duration = Duration::from_secs(2);
/// How long a command that changes something in Orca may take.
pub const ACTION_TIMEOUT: Duration = Duration::from_secs(10);
/// The liveness reason when Orca doesn't answer.
pub const NO_ANSWER: &str = "orca did not answer";

/// The only environment variables the `orca` CLI gets.
pub const CLI_ENV: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "TMPDIR",
    "XDG_RUNTIME_DIR",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "DISPLAY",
    "WAYLAND_DISPLAY",
    "DBUS_SESSION_BUS_ADDRESS",
];

/// Why an Orca call didn't succeed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OrcaError {
    /// The `orca` program couldn't be started at all: nothing reached Orca.
    NotRun(String),
    /// It didn't finish within its timeout.
    NoAnswer,
    /// It ran and failed, or answered something devlore can't read.
    Failed(String),
}

impl std::fmt::Display for OrcaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            OrcaError::NotRun(why) => write!(f, "orca could not be run: {why}"),
            OrcaError::NoAnswer => f.write_str(NO_ANSWER),
            OrcaError::Failed(why) => write!(f, "orca failed: {why}"),
        }
    }
}

/// What Orca says about a terminal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TerminalState {
    pub exists: bool,
    /// Its agent (the wrapper) still runs.
    pub running: bool,
}

/// The `orca` CLI: every command line devlore sends it is built here.
#[derive(Debug, Clone)]
pub struct OrcaCli {
    /// The `orca` program (found on `PATH`).
    pub program: PathBuf,
    /// The limit for questions ([`ANSWER_TIMEOUT`]).
    pub answer_timeout: Duration,
    /// The limit for actions ([`ACTION_TIMEOUT`]).
    pub action_timeout: Duration,
}

/// `--key=value`.
fn opt(key: &str, value: &str) -> String {
    format!("--{key}={value}")
}

impl OrcaCli {
    pub fn new(program: impl Into<PathBuf>) -> Self {
        OrcaCli {
            program: program.into(),
            answer_timeout: ANSWER_TIMEOUT,
            action_timeout: ACTION_TIMEOUT,
        }
    }

    /// Runs `orca <args>` with the allowlisted environment, killing it
    /// (and its process group) after `timeout`; its stdout as JSON.
    fn call(&self, args: &[String], timeout: Duration) -> Result<Value, OrcaError> {
        let mut cmd = Command::new(&self.program);
        cmd.args(args)
            .env_clear()
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        for var in CLI_ENV {
            if let Some(v) = std::env::var_os(var) {
                cmd.env(var, v);
            }
        }
        let mut child = cmd
            .spawn()
            .map_err(|e| OrcaError::NotRun(format!("{}: {e}", self.program.display())))?;
        let read = |pipe: Option<Box<dyn Read + Send>>| {
            std::thread::spawn(move || {
                let mut buf = Vec::new();
                if let Some(mut p) = pipe {
                    let _ = p.read_to_end(&mut buf);
                }
                buf
            })
        };
        let out = read(
            child
                .stdout
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
        );
        let err = read(
            child
                .stderr
                .take()
                .map(|p| Box::new(p) as Box<dyn Read + Send>),
        );
        // The deadline covers both the CLI's exit and its output: a CLI
        // that exits but leaves a process holding its stdout or stderr
        // open counts as not answering, rather than hanging devlore.
        let deadline = Instant::now() + timeout;
        let mut status = None;
        loop {
            if status.is_none() {
                match child.try_wait() {
                    Ok(s) => status = s,
                    Err(e) => {
                        return Err(OrcaError::Failed(format!("could not wait for orca: {e}")));
                    }
                }
            }
            if status.is_some() && out.is_finished() && err.is_finished() {
                break;
            }
            if Instant::now() >= deadline {
                if status.is_none() {
                    // The CLI leads a group of its own (`process_group(0)`)
                    // and isn't reaped yet, so the id is still its group's.
                    let _ = signal_group(child.id(), Signal::SIGKILL, GroupProof::Spawned);
                    let _ = child.kill();
                    let _ = child.wait();
                } else if crate::process::group_alive(child.id()) {
                    // Reaped, but what holds its pipes is still in the group
                    // it created, and a group id isn't reused while the
                    // group has members.
                    let _ = signal_group(child.id(), Signal::SIGKILL, GroupProof::Spawned);
                }
                return Err(OrcaError::NoAnswer);
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let status = status.expect("the loop ends with a status");
        let stdout = out.join().unwrap_or_default();
        let stderr = err.join().unwrap_or_default();
        if !status.success() {
            let msg = String::from_utf8_lossy(&stderr).trim().to_string();
            let msg = msg.lines().next().unwrap_or_default().to_string();
            return Err(OrcaError::Failed(if msg.is_empty() {
                format!(
                    "`orca {}` exited with {status}",
                    args.first().map_or("", |a| a.as_str())
                )
            } else {
                msg
            }));
        }
        let text = String::from_utf8_lossy(&stdout);
        let text = text.trim();
        if text.is_empty() {
            return Ok(Value::Object(Default::default()));
        }
        serde_json::from_str(text)
            .map_err(|e| OrcaError::Failed(format!("orca's answer isn't JSON ({e})")))
    }

    fn words(parts: &[&str]) -> Vec<String> {
        parts.iter().map(|s| s.to_string()).collect()
    }

    /// Whether the app answers: `orca status --json`.
    /// Only `{"ok": true}` counts: an `orca` that exits 0 with anything
    /// else (or nothing) on stdout hasn't answered.
    pub fn status(&self) -> Result<(), OrcaError> {
        let answer = self.call(&Self::words(&["status", "--json"]), self.answer_timeout)?;
        match answer.get("ok").and_then(Value::as_bool) {
            Some(true) => Ok(()),
            _ => Err(OrcaError::Failed(
                "orca's status answer isn't {\"ok\": true}".into(),
            )),
        }
    }

    /// Opens a terminal in `cwd` titled `title` running `argv`; its id.
    pub fn terminal_open(
        &self,
        cwd: &Path,
        title: &str,
        argv: &[String],
    ) -> Result<String, OrcaError> {
        let mut args = Self::words(&["terminal", "open", "--json"]);
        args.push(opt("cwd", &cwd.to_string_lossy()));
        args.push(opt("title", title));
        args.push("--".into());
        args.extend(argv.iter().cloned());
        let answer = self.call(&args, self.action_timeout)?;
        answer
            .get("terminal")
            .and_then(Value::as_str)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .ok_or_else(|| OrcaError::Failed("orca opened no terminal (no `terminal` id)".into()))
    }

    /// Whether terminal `id` exists and its agent runs.
    pub fn terminal_show(&self, id: &str) -> Result<TerminalState, OrcaError> {
        let mut args = Self::words(&["terminal", "show", "--json"]);
        args.push(opt("id", id));
        let answer = self.call(&args, self.answer_timeout)?;
        let flag = |k: &str| answer.get(k).and_then(Value::as_bool);
        match (flag("exists"), flag("running")) {
            (Some(exists), running) => Ok(TerminalState {
                exists,
                running: exists && running.unwrap_or(false),
            }),
            _ => Err(OrcaError::Failed(
                "orca's answer about the terminal has no `exists`".into(),
            )),
        }
    }

    /// Closes terminal `id`, ending what runs in it.
    pub fn terminal_close(&self, id: &str) -> Result<(), OrcaError> {
        let mut args = Self::words(&["terminal", "close", "--json"]);
        args.push(opt("id", id));
        self.call(&args, self.action_timeout).map(drop)
    }

    fn repo_args(sub: &[&str], repo: Option<&str>) -> Vec<String> {
        let mut args = Self::words(sub);
        args.push("--json".into());
        if let Some(r) = repo {
            args.push(opt("repo", r));
        }
        args
    }

    /// Moves issue `issue`'s card to board column `column`.
    pub fn card_move(&self, repo: Option<&str>, issue: u64, column: &str) -> Result<(), OrcaError> {
        let mut args = Self::repo_args(&["card", "move"], repo);
        args.push(opt("issue", &issue.to_string()));
        args.push(opt("column", column));
        self.call(&args, self.action_timeout).map(drop)
    }

    /// Opens a tab on `url`.
    pub fn tab_open(&self, repo: Option<&str>, url: &str) -> Result<(), OrcaError> {
        let mut args = Self::repo_args(&["tab", "open"], repo);
        args.push(opt("url", url));
        self.call(&args, self.action_timeout).map(drop)
    }

    /// Marks issue `issue`'s card unread: a human is needed.
    pub fn card_unread(&self, repo: Option<&str>, issue: u64) -> Result<(), OrcaError> {
        let mut args = Self::repo_args(&["card", "unread"], repo);
        args.push(opt("issue", &issue.to_string()));
        self.call(&args, self.action_timeout).map(drop)
    }
}

/// What devlore found about Orca for `auto`: `program` is the `orca` on
/// `PATH`, if any.
pub fn probe(program: Option<&Path>) -> devlore_core::run::OrcaState {
    use devlore_core::run::OrcaState;
    match program {
        None => OrcaState::NotOnPath,
        Some(p) => match OrcaCli::new(p).status() {
            Ok(()) => OrcaState::Answering,
            Err(_) => OrcaState::NotRunning,
        },
    }
}

// ---------------------------------------------------------------------------
// Run records

/// The wrapper's pid, next to the run record.
pub const PID_FILE: &str = "orca-agent.pid";
/// How the wrapper saw its agent end, next to the run record.
pub const END_FILE: &str = "orca-end.json";
/// The prefix of the request files the wrapper reads.
const REQUEST_PREFIX: &str = "orca-request-";
/// What a request is renamed to once a wrapper has claimed it.
const CLAIMED_PREFIX: &str = "orca-claimed-";

/// Claims a request: renames `orca-request-<x>.json` to
/// `orca-claimed-<x>.json` in place, atomically. Exactly one of the wrapper
/// (claiming) and `run start` (withdrawing the request after Orca didn't
/// confirm the terminal) wins: a claimed request can't be withdrawn, a
/// withdrawn one can't be claimed.
fn claim(request: &Path) -> Result<PathBuf, String> {
    let name = request
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(|n| n.strip_prefix(REQUEST_PREFIX))
        .filter(|rest| rest.ends_with(".json") && !rest.contains('/'))
        .ok_or_else(|| format!("{} is not a devlore run request", request.display()))?;
    let claimed = request.with_file_name(format!("{CLAIMED_PREFIX}{name}"));
    fs::rename(request, &claimed).map_err(|e| {
        format!(
            "the run request {} is gone ({e}): the run was withdrawn or already started; \
             nothing was started",
            request.display()
        )
    })?;
    Ok(claimed)
}

/// The launcher a worktree's run record names (`local`, `orca`), read
/// without any lock; `None` when there is no record or it can't be read.
pub fn recorded_launcher(worktree: &Path) -> Option<String> {
    let dir = run_dir(worktree).ok()?;
    let text = fs::read_to_string(dir.join(RECORD)).ok()?;
    RunRecord::from_json(&text).ok().map(|r| r.launcher)
}

/// Writes `text` to `path` through a temporary file in the same directory
/// (mode 0600) and a rename.
fn write_atomic(path: &Path, text: &str) -> io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    let tmp = dir.join(format!(
        ".{}.{}.tmp",
        path.file_name().and_then(|n| n.to_str()).unwrap_or("f"),
        std::process::id()
    ));
    let _ = fs::remove_file(&tmp);
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(text.as_bytes())?;
    f.sync_data()?;
    fs::rename(&tmp, path)
}

/// `command` with its program resolved as devlore finds it from
/// `worktree` (an absolute path); `None` when it can't be found.
fn resolved_command(command: &[String], worktree: &Path) -> Option<Vec<String>> {
    let (program, args) = command.split_first()?;
    let found = crate::local::find_program(program, worktree)?;
    let found = if found.is_absolute() {
        found
    } else {
        worktree.join(found)
    };
    let mut out = vec![found.to_string_lossy().into_owned()];
    out.extend(args.iter().cloned());
    Some(out)
}

/// Writes `record` as the run record only while the record there is still
/// the same run's (same `started`): a run that started while `run stop`
/// was ending this one keeps its record. Whether it was written. (Not
/// atomic with the read; it narrows the window to that instant.)
fn publish_if_current(dir: &Path, record: &RunRecord) -> io::Result<bool> {
    let path = dir.join(RECORD);
    let current = fs::read_to_string(&path)
        .ok()
        .and_then(|t| RunRecord::from_json(&t).ok());
    if current.is_some_and(|c| c.started != record.started) {
        return Ok(false);
    }
    write_atomic(&path, &record.to_json())?;
    Ok(true)
}

/// The end the wrapper recorded for the run that started at `started`.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct EndFile {
    started: String,
    end: RunEnd,
}

/// What the Orca terminal's wrapper reads (`devlore run orca-agent`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OrcaAgentRequest {
    pub worktree: PathBuf,
    /// `<gitdir>/devlore`.
    pub run_dir: PathBuf,
    pub issue: u64,
    pub role: String,
    /// When the run started, as its record says.
    pub started: String,
    pub command: Vec<String>,
    pub prompt: String,
    pub log: PathBuf,
    /// Variables the agent must not inherit
    /// (`devlore_core::run::agent_env_removals`).
    pub env_remove: Vec<String>,
    /// The token variables the role's identities read, with devlore's
    /// own value for each (`None`: devlore had none). The wrapper removes
    /// every one of them it inherited (from Orca's environment, which may
    /// be the human's) and sets only these values; every other
    /// `DEVLORE_TOKEN_*` is removed too. The request file carries them:
    /// it is created new, mode 0600, read through `O_NOFOLLOW`, and
    /// deleted as the wrapper claims it, before the agent starts.
    pub token_keep: BTreeMap<String, Option<String>>,
}

/// The `orca` launcher.
#[derive(Debug, Clone)]
pub struct OrcaLauncher {
    pub cli: OrcaCli,
    /// The `devlore` binary the terminal runs as `devlore run orca-agent`.
    pub devlore: PathBuf,
    /// Worktrees are prepared as the local launcher prepares them.
    pub local: LocalLauncher,
    /// The variables the role's identities read their tokens from, with
    /// devlore's own values: the only token values the agent gets.
    pub token_keep: BTreeMap<String, Option<String>>,
    /// Where devlore registers the terminals it opened
    /// (`<cache>/orca-terminals`), outside any worktree: `run stop` closes
    /// only a terminal registered for the run, since a run record's
    /// terminal id is agent-writable. `None`: none is ever closed.
    pub terminals: Option<PathBuf>,
}

/// A terminal devlore opened, as registered in [`OrcaLauncher::terminals`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OpenedTerminal {
    /// The run's directory, `<gitdir>/devlore`.
    run_dir: PathBuf,
    /// When the run started.
    started: String,
}

impl OrcaLauncher {
    /// The registry file for terminal `id`: its name is the id in hex, so
    /// no id can name another path.
    fn terminal_entry(&self, id: &str) -> Option<PathBuf> {
        let dir = self.terminals.as_ref()?;
        let hex: String = id.bytes().map(|b| format!("{b:02x}")).collect();
        (!hex.is_empty()).then(|| dir.join(format!("{hex}.json")))
    }

    /// Registers terminal `id` as opened for the run in `run_dir`.
    fn register_terminal(&self, id: &str, run_dir: &Path, started: &str) -> io::Result<()> {
        let Some(path) = self.terminal_entry(id) else {
            return Ok(());
        };
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }
        let entry = OpenedTerminal {
            run_dir: run_dir.to_path_buf(),
            started: started.to_string(),
        };
        write_atomic(
            &path,
            &serde_json::to_string(&entry).expect("entries serialize"),
        )
    }

    /// Whether devlore opened terminal `id` for the run in `run_dir` that
    /// started at `started`.
    fn opened_for(&self, id: &str, run_dir: &Path, started: &str) -> bool {
        self.terminal_entry(id)
            .and_then(|p| fs::read_to_string(p).ok())
            .and_then(|t| serde_json::from_str::<OpenedTerminal>(&t).ok())
            .is_some_and(|e| e.run_dir == run_dir && e.started == started)
    }

    fn forget_terminal(&self, id: &str) {
        if let Some(path) = self.terminal_entry(id) {
            let _ = fs::remove_file(path);
        }
    }

    pub fn new(cli: OrcaCli, devlore: impl Into<PathBuf>) -> Self {
        let devlore = devlore.into();
        OrcaLauncher {
            cli,
            local: LocalLauncher::new(&devlore),
            devlore,
            token_keep: BTreeMap::new(),
            terminals: None,
        }
    }

    fn record(&self, worktree: &Path) -> Result<Option<RunRecord>, String> {
        let dir = run_dir(worktree)?;
        match fs::read_to_string(dir.join(RECORD)) {
            Ok(text) => RunRecord::from_json(&text).map(Some),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(format!("could not read its run record: {e}")),
        }
    }
}

fn other(m: impl Into<String>) -> LaunchError {
    LaunchError::Other(m.into())
}

/// `record` with the wrapper's end (when it wrote one for this run) and
/// its pid filled in.
fn with_wrapper_state(dir: &Path, mut record: RunRecord) -> RunRecord {
    if record.end.is_none()
        && let Ok(text) = fs::read_to_string(dir.join(END_FILE))
        && let Ok(end) = serde_json::from_str::<EndFile>(&text)
        && end.started == record.started
    {
        record.end = Some(end.end);
    }
    // The pid file is in the worktree's git directory, where the agent can
    // write: it is parsed strictly (no unknown fields), ids 0 and 1 are
    // dropped, and every signal checks the group anyway (`signal_group`).
    if let Ok(text) = fs::read_to_string(dir.join(PID_FILE))
        && let Ok(mut pids) = serde_json::from_str::<PidFile>(&text)
        && pids.started == record.started
        && pids.wrapper > 1
    {
        pids.pgid = pids.pgid.filter(|p| *p > 1 && i32::try_from(*p).is_ok());
        record.supervisor = record.supervisor.or(Some(pids.wrapper));
        record.pgid = record.pgid.or(pids.pgid);
        record.pid = record.pid.or(pids.pgid).or(Some(pids.wrapper));
        record.leader_start = record.leader_start.or(pids.leader_start);
    }
    record
}

/// What the wrapper records about itself and its agent
/// ([`PID_FILE`]): its pid, then the agent's process group (the agent
/// leads it) and when its leader started, once the agent runs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct PidFile {
    started: String,
    wrapper: u32,
    #[serde(default)]
    pgid: Option<u32>,
    #[serde(default)]
    leader_start: Option<String>,
}

/// How long the wrapper waits after SIGTERM to its agent's group before
/// SIGKILL.
const WRAPPER_GRACE: Duration = Duration::from_secs(2);

/// SIGTERM to process group `pgid`, up to `grace` for it to go, then
/// SIGKILL; each signal only if [`signal_group`] allows it under `proof`.
fn end_group(pgid: u32, grace: Duration, proof: GroupProof<'_>) {
    if signal_group(pgid, Signal::SIGTERM, proof).is_err() {
        return;
    }
    let deadline = Instant::now() + grace;
    while crate::process::group_alive(pgid) && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(25));
    }
    if crate::process::group_alive(pgid) {
        let _ = signal_group(pgid, Signal::SIGKILL, proof);
    }
}

/// What marks an Orca run's agent as the one devlore started: the
/// launched-run variable the wrapper set on it, with this run's value
/// (`run` is [`launched_run_value`]'s).
fn agent_mark(run: &str) -> LeaderMark<'_> {
    LeaderMark::Env {
        name: LAUNCHED_RUN_VAR,
        value: run,
    }
}

/// Why an Orca run counts as live after its terminal (or its wrapper) is
/// gone: `run stop` can still end it.
pub const AGENT_OUTLIVED: &str =
    "its Orca terminal or wrapper is gone, but its agent's process group still runs";

/// The agent's process group when it still runs (the wrapper recorded it,
/// and its leader is the process it started).
fn agent_group_of(record: &RunRecord) -> Option<u32> {
    let pgid = record.pgid?;
    agent_group_running(pgid, record.leader_start.as_deref()).then_some(pgid)
}

/// Whether process group `pgid`, led by the agent an Orca run's wrapper
/// started at `leader_start`, still has running members that are the
/// run's (not a later process that got the same pid). Errs towards "live":
/// it asks for no mark (an agent may exec with a scrubbed environment), so
/// a forged pid file can make a run read live, never stopped; `run stop`
/// then checks the mark before it signals anything (`signal_group`).
fn agent_group_running(pgid: u32, leader_start: Option<&str>) -> bool {
    if !crate::process::group_alive(pgid) {
        return false;
    }
    match (leader_start, crate::process::process_info(pgid)) {
        (Some(start), Some(leader)) => leader.start == start,
        // The leader is gone (reaped) but members run: still the run's,
        // since the group id stays taken while it has members.
        (Some(_), None) => true,
        (None, _) => true,
    }
}

impl Launcher for OrcaLauncher {
    fn prepare(&self, req: &WorktreeRequest) -> Result<Worktree, LaunchError> {
        self.local.prepare(req)
    }

    fn start(&self, worktree: &Path, run: &RunRequest) -> Result<RunRecord, LaunchError> {
        let gitdir = worktree_gitdir(worktree).map_err(other)?;
        // The program as devlore found it, passed on resolved: Orca's
        // terminal may have another `PATH`, where the bare name finds
        // nothing or something else.
        let Some(command) = resolved_command(&run.command, worktree) else {
            return Err(LaunchError::MissingProgram {
                program: run.command.first().cloned().unwrap_or_default(),
                key: run.command_key.clone(),
            });
        };
        let liveness = self.liveness(worktree);
        if liveness.is_live() {
            return Err(LaunchError::Live {
                worktree: worktree.to_path_buf(),
                liveness: Box::new(liveness),
            });
        }
        let dir = gitdir.join("devlore");
        fs::create_dir_all(&dir)
            .map_err(|e| other(format!("could not create {}: {e}", dir.display())))?;
        // A previous run's leftovers.
        for stale in [PID_FILE, END_FILE] {
            let _ = fs::remove_file(dir.join(stale));
        }
        if let Ok(entries) = fs::read_dir(&dir) {
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with(REQUEST_PREFIX) || name.starts_with(CLAIMED_PREFIX) {
                    let _ = fs::remove_file(e.path());
                }
            }
        }
        let request = OrcaAgentRequest {
            worktree: worktree.to_path_buf(),
            run_dir: dir.clone(),
            issue: run.issue,
            role: run.role.clone(),
            started: run.started.clone(),
            command: command.clone(),
            prompt: run.prompt.clone(),
            log: run.log.clone(),
            env_remove: run.env_remove.clone(),
            token_keep: self.token_keep.clone(),
        };
        let stamp: String = run
            .started
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .collect();
        let request_path = dir.join(format!("{REQUEST_PREFIX}{stamp}.json"));
        {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&request_path)
                .map_err(|e| other(format!("could not write {}: {e}", request_path.display())))?;
            let json = serde_json::to_string(&request).expect("requests serialize");
            f.write_all(json.as_bytes())
                .and_then(|()| f.sync_data())
                .map_err(|e| other(format!("could not write {}: {e}", request_path.display())))?;
        }
        if let Some(parent) = run.log.parent() {
            let _ = fs::create_dir_all(parent);
        }
        let mut argv = vec![
            self.devlore.to_string_lossy().into_owned(),
            "run".into(),
            "orca-agent".into(),
            "--request".into(),
            request_path.to_string_lossy().into_owned(),
            "--".into(),
        ];
        argv.extend(command.iter().cloned());
        let mut title = format!("#{} {}", run.issue, run.role);
        if let Some(mode) = &run.mode {
            title.push_str(&format!(" · {mode}"));
        }
        title.push_str(&format!(" · {}", run.agent));
        // The record goes first, without a terminal id (which reads as
        // live): from the moment Orca may start an agent, there is a
        // record of it. No record, no agent.
        let mut record = RunRecord {
            launcher: ORCA.into(),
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
        };
        let record_path = dir.join(RECORD);
        if let Err(e) = write_atomic(&record_path, &record.to_json()) {
            let _ = fs::remove_file(&request_path);
            return Err(other(format!("could not write the run record: {e}")));
        }
        // Nothing started: the request and the record go.
        let withdraw_all = |e: &OrcaError| {
            let _ = fs::remove_file(&record_path);
            LaunchError::OrcaUnavailable(format!("could not open an Orca terminal: {e}"))
        };
        let terminal = match self.cli.terminal_open(worktree, &title, &argv) {
            Ok(id) => id,
            // Nothing reached Orca: no terminal, no agent.
            Err(e @ OrcaError::NotRun(_)) => {
                let _ = fs::remove_file(&request_path);
                return Err(withdraw_all(&e));
            }
            Err(e) => {
                // Orca may have opened the terminal anyway. Its wrapper
                // claims the request (renames it) before it starts the
                // agent; withdrawing the request first decides who won.
                match fs::remove_file(&request_path) {
                    // Withdrawn: a wrapper that starts later finds nothing
                    // to claim and starts no agent.
                    Ok(()) => return Err(withdraw_all(&e)),
                    // Claimed: an agent may be running in that terminal.
                    // The record (no terminal id) keeps the run live until
                    // devlore can tell; fail.
                    Err(_) => {
                        return Err(other(format!(
                            "Orca didn't confirm the terminal for #{} ({e}), but its agent \
                             already took the run's request: the run is recorded without a \
                             terminal and counts as live. Check Orca, end the agent there, \
                             then remove the run record {}",
                            run.issue,
                            record_path.display()
                        )));
                    }
                }
            }
        };
        // Registered outside the worktree, so `run stop` can tell this
        // terminal is devlore's (the record's id is agent-writable).
        let registered = self.register_terminal(&terminal, &dir, &run.started);
        record.terminal = Some(terminal.clone());
        write_atomic(&record_path, &record.to_json()).map_err(|e| {
            other(format!(
                "Orca opened terminal {terminal}, but the run record couldn't name it ({e}): \
                 the run is recorded without a terminal and counts as live"
            ))
        })?;
        if let Err(e) = registered {
            return Err(other(format!(
                "Orca opened terminal {terminal}, but devlore couldn't register it ({e}), so \
                 `run stop` won't close it: the run is live; close the terminal in Orca to \
                 end it"
            )));
        }
        Ok(record)
    }

    fn liveness(&self, worktree: &Path) -> Liveness {
        if !worktree.join(".git").exists() {
            return Liveness::NoRun;
        }
        let dir = match run_dir(worktree) {
            Ok(d) => d,
            Err(e) => {
                return Liveness::Live {
                    record: None,
                    unknown: Some(format!("its git directory can't be found ({e})")),
                };
            }
        };
        let record = match self.record(worktree) {
            Ok(Some(r)) => with_wrapper_state(&dir, r),
            Ok(None) => return Liveness::NoRun,
            Err(why) => {
                return Liveness::Live {
                    record: None,
                    unknown: Some(why),
                };
            }
        };
        // The agent leads a process group of its own, which a closed
        // terminal doesn't end: while it runs, so does the run, whatever
        // the record or Orca says.
        let outlived = |record: RunRecord| Liveness::Live {
            record: Some(record),
            unknown: Some(AGENT_OUTLIVED.into()),
        };
        if record.end.is_some() {
            if agent_group_of(&record).is_some() {
                return outlived(record);
            }
            return Liveness::Stopped {
                record: Some(record),
            };
        }
        let Some(id) = record.terminal.clone() else {
            return Liveness::Live {
                record: Some(record),
                unknown: Some("its run record names no Orca terminal".into()),
            };
        };
        match self.cli.terminal_show(&id) {
            Ok(TerminalState { running: true, .. }) => Liveness::Live {
                record: Some(record),
                unknown: None,
            },
            Ok(_) if agent_group_of(&record).is_some() => outlived(record),
            Ok(_) => Liveness::Stopped {
                record: Some(record),
            },
            Err(OrcaError::NoAnswer) => Liveness::Live {
                record: Some(record),
                unknown: Some(NO_ANSWER.into()),
            },
            Err(e) => Liveness::Live {
                record: Some(record),
                unknown: Some(e.to_string()),
            },
        }
    }

    fn stop(&self, worktree: &Path) -> Result<StopResult, LaunchError> {
        let liveness = self.liveness(worktree);
        let (record, terminal_open) = match &liveness {
            Liveness::Live {
                record: Some(r),
                unknown: None,
            } => (r.clone(), true),
            // The terminal is gone, but the agent's group (verified) runs:
            // end the group.
            Liveness::Live {
                record: Some(r),
                unknown: Some(why),
            } if why == AGENT_OUTLIVED => (r.clone(), false),
            Liveness::Live {
                unknown: Some(why), ..
            } => {
                return Err(other(format!(
                    "can't tell whether the run in {} is live, so its terminal wasn't closed: \
                     {why}",
                    worktree.display()
                )));
            }
            _ => return Ok(StopResult::NotLive(liveness)),
        };
        let dir = run_dir(worktree).map_err(other)?;
        // The record's terminal id is agent-writable: close only a terminal
        // devlore registered for this run (a forged id names someone
        // else's). An unregistered one is left open; the agent's group is
        // still ended below.
        if terminal_open
            && let Some(id) = record.terminal.clone()
            && self.opened_for(&id, &dir, &record.started)
        {
            self.cli
                .terminal_close(&id)
                .map_err(|e| other(format!("could not close Orca terminal {id}: {e}")))?;
            self.forget_terminal(&id);
        }
        // Closing the terminal may not end the agent (it runs in a process
        // group of its own): end it as the local launcher does, SIGTERM,
        // a bounded wait, SIGKILL, and only then say how it ended.
        let mut record = with_wrapper_state(&dir, record);
        // A wrapper that has only just started its agent records the
        // agent's group a moment later.
        let deadline = Instant::now() + Duration::from_secs(1);
        while record.pgid.is_none()
            && record.supervisor.is_some_and(crate::process::process_alive)
            && Instant::now() < deadline
        {
            std::thread::sleep(Duration::from_millis(25));
            record = with_wrapper_state(&dir, record);
        }
        if record.pgid.is_none() && record.supervisor.is_some_and(crate::process::process_alive) {
            return Err(other(format!(
                "the Orca run's wrapper (pid {}) still runs but hasn't recorded its agent's \
                 process group, so devlore can't confirm the agent is gone: the run still \
                 counts as live; try `devlore run stop` again",
                record.supervisor.unwrap_or_default()
            )));
        }
        if let Some(pgid) = record.pgid {
            // The pid file is in the worktree's git directory, where the
            // agent can write: the group is signalled only while its leader
            // is still the agent devlore started (`signal_group` checks).
            let leader_start = record.leader_start.clone();
            let run = launched_run_value(record.issue, &record.role);
            let proof = GroupProof::Recorded {
                leader_start: leader_start.as_deref(),
                mark: agent_mark(&run),
            };
            let running = || agent_group_running(pgid, leader_start.as_deref());
            let wait = |limit: Duration| {
                let deadline = Instant::now() + limit;
                while running() && Instant::now() < deadline {
                    std::thread::sleep(Duration::from_millis(25));
                }
                !running()
            };
            let refused = |why: crate::kill::Refused| {
                other(format!(
                    "the Orca run's agent (process group {pgid}) still runs, but {why}: the \
                     run still counts as live; end that group yourself if it is the run's"
                ))
            };
            if running() {
                signal_group(pgid, Signal::SIGTERM, proof).map_err(refused)?;
            }
            if !wait(self.local.stop_grace) {
                signal_group(pgid, Signal::SIGKILL, proof).map_err(refused)?;
                if !wait(Duration::from_secs(5)) {
                    return Err(other(format!(
                        "the Orca run's agent (process group {pgid}) is still running after \
                         SIGTERM and SIGKILL: the run still counts as live"
                    )));
                }
            }
        }
        let mut stopped = record;
        stopped.end = Some(RunEnd {
            at: now().rfc3339,
            outcome: Outcome::StoppedByUser,
        });
        publish_if_current(&dir, &stopped)
            .map_err(|e| other(format!("could not write the run record: {e}")))?;
        Ok(StopResult::Stopped(stopped))
    }
}

// ---------------------------------------------------------------------------
// Both launchers

/// The launchers a command can use: runs start through `orca` when
/// `use_orca` (and it is there), else `local`; liveness and stopping go by
/// the launcher the worktree's run record names, so a run is always asked
/// about through the launcher that started it.
#[derive(Debug, Clone)]
pub struct Launchers {
    pub local: LocalLauncher,
    /// `None` when there is no `orca` CLI on `PATH`.
    pub orca: Option<OrcaLauncher>,
    /// Start new runs through Orca.
    pub use_orca: bool,
}

impl Launchers {
    /// Whether new runs start through Orca.
    pub fn starts_with_orca(&self) -> bool {
        self.use_orca && self.orca.is_some()
    }

    /// An Orca run's liveness without the `orca` CLI: stopped when its
    /// record (or the wrapper) says how it ended, else live, since devlore
    /// can't ask.
    fn orca_offline(worktree: &Path) -> Liveness {
        let Ok(dir) = run_dir(worktree) else {
            return Liveness::Live {
                record: None,
                unknown: Some("its git directory can't be found".into()),
            };
        };
        let record = fs::read_to_string(dir.join(RECORD))
            .ok()
            .and_then(|t| RunRecord::from_json(&t).ok())
            .map(|r| with_wrapper_state(&dir, r));
        match record {
            Some(r) if r.end.is_some() && agent_group_of(&r).is_none() => {
                Liveness::Stopped { record: Some(r) }
            }
            record => Liveness::Live {
                record,
                unknown: Some(
                    "it was started through Orca, and the orca CLI is not on PATH to ask".into(),
                ),
            },
        }
    }
}

impl Launcher for Launchers {
    fn prepare(&self, req: &WorktreeRequest) -> Result<Worktree, LaunchError> {
        self.local.prepare(req)
    }

    fn start(&self, worktree: &Path, run: &RunRequest) -> Result<RunRecord, LaunchError> {
        let liveness = self.liveness(worktree);
        if liveness.is_live() {
            return Err(LaunchError::Live {
                worktree: worktree.to_path_buf(),
                liveness: Box::new(liveness),
            });
        }
        match (&self.orca, self.use_orca) {
            (Some(orca), true) => orca.start(worktree, run),
            (None, true) => Err(other(
                "launcher is `orca`, but the orca CLI is not on PATH: install Orca, or set \
                 `launcher: local` (or `auto`)",
            )),
            _ => self.local.start(worktree, run),
        }
    }

    fn liveness(&self, worktree: &Path) -> Liveness {
        match recorded_launcher(worktree).as_deref() {
            Some(ORCA) => match &self.orca {
                Some(orca) => orca.liveness(worktree),
                None => Self::orca_offline(worktree),
            },
            _ => self.local.liveness(worktree),
        }
    }

    fn stop(&self, worktree: &Path) -> Result<StopResult, LaunchError> {
        match recorded_launcher(worktree).as_deref() {
            Some(ORCA) => match &self.orca {
                Some(orca) => orca.stop(worktree),
                None => match Self::orca_offline(worktree) {
                    l @ Liveness::Stopped { .. } => Ok(StopResult::NotLive(l)),
                    _ => Err(other(
                        "the run was started through Orca, and the orca CLI is not on PATH: \
                         close its terminal in Orca",
                    )),
                },
            },
            _ => self.local.stop(worktree),
        }
    }
}

// ---------------------------------------------------------------------------
// The wrapper in the Orca terminal

/// Reads a request file: opened without following a link, then checked on
/// the open handle (a regular file of this user's, mode 0600), and read
/// from that same handle, so it can't be swapped between the check and the
/// read. With `delete`, it is removed once read.
fn read_request(path: &Path, delete: bool) -> Result<OrcaAgentRequest, String> {
    let name_ok = path.file_name().and_then(|n| n.to_str()).is_some_and(|n| {
        (n.starts_with(REQUEST_PREFIX) || n.starts_with(CLAIMED_PREFIX)) && n.ends_with(".json")
    });
    if !name_ok {
        return Err(format!("{} is not a devlore run request", path.display()));
    }
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(nix::libc::O_NOFOLLOW | nix::libc::O_NONBLOCK)
        .open(path)
        .map_err(|e| format!("can't open the run request {}: {e}", path.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("can't read the run request {}: {e}", path.display()))?;
    if !meta.file_type().is_file() {
        return Err(format!("{} is not a regular file", path.display()));
    }
    if meta.uid() != nix::unistd::getuid().as_raw() || meta.permissions().mode() & 0o077 != 0 {
        return Err(format!(
            "{} is not a private file of this user's (mode 0600)",
            path.display()
        ));
    }
    let mut text = String::new();
    file.read_to_string(&mut text)
        .map_err(|e| format!("can't read the run request {}: {e}", path.display()))?;
    if delete {
        let _ = fs::remove_file(path);
    }
    serde_json::from_str(&text).map_err(|e| format!("the run request doesn't parse: {e}"))
}

/// `devlore run orca-agent --request <file> -- <command>`: runs a launched
/// agent inside its Orca terminal. `trailing` is the command after `--`,
/// which must be the request's (it is only there so the terminal shows
/// what runs). Returns the exit code.
pub fn orca_agent(request: &Path, trailing: &[String]) -> i32 {
    let present: Vec<String> = std::env::vars_os()
        .filter_map(|(k, _)| k.into_string().ok())
        .collect();
    // First, without deleting it: which variables must go.
    let peek = match read_request(request, false) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("devlore: {e}");
            return 1;
        }
    };
    if trailing != peek.command.as_slice() {
        eprintln!("devlore: the command after `--` is not the run request's; nothing was started");
        return 1;
    }
    // The wrapper itself must not hold a token its agent may not have
    // (an agent can read its parent's environment): while any is set,
    // start again in place without them (same pid, a clean environment).
    let removals: Vec<String> = wrapper_removals(&peek, &present)
        .into_iter()
        .filter(|v| present.contains(v))
        .collect();
    if !removals.is_empty() {
        let exe = match std::env::current_exe() {
            Ok(e) => e,
            Err(e) => {
                eprintln!("devlore: can't find this binary to drop the token variables: {e}");
                return 1;
            }
        };
        let mut cmd = Command::new(exe);
        cmd.args(std::env::args_os().skip(1));
        for var in &removals {
            cmd.env_remove(var);
        }
        let e = cmd.exec();
        eprintln!("devlore: could not restart without the token variables: {e}");
        return 1;
    }
    let req = match claim(request).and_then(|claimed| read_request(&claimed, true)) {
        Ok(r) => r,
        Err(e) => {
            eprintln!("devlore: {e}");
            return 1;
        }
    };
    if trailing != req.command.as_slice() {
        eprintln!("devlore: the command after `--` is not the run request's; nothing was started");
        return 1;
    }
    let pids = PidFile {
        started: req.started.clone(),
        wrapper: std::process::id(),
        pgid: None,
        leader_start: None,
    };
    if let Err(e) = write_atomic(
        &req.run_dir.join(PID_FILE),
        &serde_json::to_string(&pids).expect("pids serialize"),
    ) {
        eprintln!("devlore: could not record this run's pid: {e}");
        return 1;
    }
    let outcome = run_agent(&req, pids);
    let code = match &outcome {
        Outcome::Exited { code } => *code,
        _ => 1,
    };
    let end = EndFile {
        started: req.started.clone(),
        end: RunEnd {
            at: now().rfc3339,
            outcome,
        },
    };
    let _ = write_atomic(
        &req.run_dir.join(END_FILE),
        &serde_json::to_string(&end).expect("ends serialize"),
    );
    code
}

/// What the wrapper removes from its inherited (Orca's) environment,
/// given the names of the variables set now: the request's list, every
/// `DEVLORE_TOKEN_*`, and every kept token variable. A token value never
/// comes from Orca's environment, which may hold the human's; the agent
/// gets only the values devlore put in the request ([`agent_env`]).
pub fn wrapper_removals(req: &OrcaAgentRequest, present: &[String]) -> Vec<String> {
    let mut out: Vec<String> = req.env_remove.clone();
    out.extend(
        present
            .iter()
            .filter(|v| v.starts_with(TOKEN_VAR_PREFIX) || req.token_keep.contains_key(*v))
            .cloned(),
    );
    out.extend(req.token_keep.keys().cloned());
    out.sort();
    out.dedup();
    out
}

/// The token variables the agent gets, with devlore's values: the kept
/// ones devlore had a value for, minus anything the request removes (the
/// human's variables are removed even when an identity names them, as the
/// local launcher does).
pub fn agent_env(req: &OrcaAgentRequest) -> Vec<(String, String)> {
    req.token_keep
        .iter()
        .filter(|(k, _)| !req.env_remove.contains(k))
        .filter_map(|(k, v)| v.clone().map(|v| (k.clone(), v)))
        .collect()
}

fn run_agent(req: &OrcaAgentRequest, mut pids: PidFile) -> Outcome {
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(&req.log);
    let log = match log {
        Ok(f) => Arc::new(Mutex::new(f)),
        Err(e) => {
            return Outcome::Failed {
                error: format!("could not open the log {}: {e}", req.log.display()),
            };
        }
    };
    let Some((program, args)) = req.command.split_first() else {
        return Outcome::Failed {
            error: "the run has no command".into(),
        };
    };
    let present: Vec<String> = std::env::vars_os()
        .filter_map(|(k, _)| k.into_string().ok())
        .collect();
    let mut cmd = Command::new(program);
    cmd.args(args)
        .current_dir(&req.worktree)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for var in wrapper_removals(req, &present) {
        cmd.env_remove(var);
    }
    for (var, value) in agent_env(req) {
        cmd.env(var, value);
    }
    cmd.env(LAUNCHED_RUN_VAR, launched_run_value(req.issue, &req.role));
    // The agent leads a process group of its own, so `run stop` can end
    // it and everything it starts, whatever the terminal does. Since the
    // terminal's SIGHUP then doesn't reach it, the wrapper passes it on:
    // on SIGHUP, SIGTERM or SIGINT it ends the agent's group (SIGTERM, a
    // short wait, SIGKILL). The handler is in place before the agent
    // exists. (A SIGKILLed wrapper can't do this; liveness still sees the
    // group running and counts the run as live.)
    cmd.process_group(0);
    let group = Arc::new(std::sync::atomic::AtomicU32::new(0));
    let signals = signal_hook::iterator::Signals::new([
        signal_hook::consts::SIGHUP,
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGINT,
    ]);
    // The agent's start time, once it runs, for the handler's check. It is
    // read by this process and held in memory, so it is trusted; no mark
    // in the agent's environment is needed (an agent may exec with a
    // scrubbed environment).
    let leader_start: Arc<Mutex<Option<String>>> = Arc::new(Mutex::new(None));
    if let Ok(mut signals) = signals {
        let group = Arc::clone(&group);
        let leader_start = Arc::clone(&leader_start);
        std::thread::spawn(move || {
            for _ in signals.forever() {
                let pgid = group.load(std::sync::atomic::Ordering::SeqCst);
                let start = leader_start.lock().ok().and_then(|s| s.clone());
                // The agent may have been reaped (and its pid reused) by
                // now: signal only while the group's leader is still the
                // agent this wrapper started.
                if pgid != 0
                    && let Some(start) = start
                {
                    end_group(
                        pgid,
                        WRAPPER_GRACE,
                        GroupProof::Started {
                            leader_start: &start,
                        },
                    );
                }
            }
        });
    }
    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return Outcome::Failed {
                error: format!("could not start `{program}`: {e}"),
            };
        }
    };
    group.store(child.id(), std::sync::atomic::Ordering::SeqCst);
    pids.pgid = Some(child.id());
    pids.leader_start = crate::process::process_info(child.id()).map(|i| i.start);
    if let Ok(mut s) = leader_start.lock() {
        s.clone_from(&pids.leader_start);
    }
    let _ = write_atomic(
        &req.run_dir.join(PID_FILE),
        &serde_json::to_string(&pids).expect("pids serialize"),
    );
    let prompt = req.prompt.clone();
    let stdin = child.stdin.take();
    let feeder = std::thread::spawn(move || {
        if let Some(mut s) = stdin {
            let _ = s.write_all(prompt.as_bytes());
        }
    });
    let tee = |pipe: Option<Box<dyn Read + Send>>, to_stderr: bool| {
        let log = Arc::clone(&log);
        std::thread::spawn(move || {
            let Some(pipe) = pipe else { return };
            let mut reader = io::BufReader::new(pipe);
            let mut line = Vec::new();
            while let Ok(n) = reader.read_until(b'\n', &mut line) {
                if n == 0 {
                    break;
                }
                if to_stderr {
                    let _ = io::stderr().write_all(&line);
                } else {
                    let _ = io::stdout().write_all(&line);
                    let _ = io::stdout().flush();
                }
                if let Ok(mut f) = log.lock() {
                    let _ = f.write_all(&line);
                }
                line.clear();
            }
        })
    };
    let out = tee(
        child
            .stdout
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
        false,
    );
    let err = tee(
        child
            .stderr
            .take()
            .map(|p| Box::new(p) as Box<dyn Read + Send>),
        true,
    );
    let status = child.wait();
    // Whatever the agent left running in its group goes with it, before
    // the end is recorded (so a recorded end means the group is gone).
    // The agent is reaped, but this wrapper created its group, and a group
    // id isn't reused while the group has members.
    if crate::process::group_alive(child.id()) {
        end_group(child.id(), WRAPPER_GRACE, GroupProof::Spawned);
    }
    let _ = feeder.join();
    let _ = out.join();
    let _ = err.join();
    use std::os::unix::process::ExitStatusExt;
    match status {
        Ok(s) => match (s.code(), s.signal()) {
            (Some(code), _) => Outcome::Exited { code },
            (None, Some(signal)) => Outcome::Killed { signal },
            _ => Outcome::Failed {
                error: format!("unknown exit status {s}"),
            },
        },
        Err(e) => Outcome::Failed {
            error: format!("could not wait for the agent: {e}"),
        },
    }
}

// ---------------------------------------------------------------------------
// Presence

/// How a human sees progress (ADR 0028): board cards, tabs and unread
/// marks. Each call says whether it worked; callers treat a failure as
/// fire-and-forget (log it, carry on).
pub trait Presence {
    /// Moves issue `issue`'s card to the column of `stage` (a stage name:
    /// `review`, `awaiting-merge`). Nothing when no column is configured
    /// for it.
    fn stage(&self, issue: u64, stage: &str) -> Result<(), String>;
    /// Opens a tab on `url` (the issue or its PR).
    fn open_tab(&self, url: &str) -> Result<(), String>;
    /// Marks issue `issue`'s card unread: a human is needed.
    fn unread(&self, issue: u64) -> Result<(), String>;
}

/// `presence: none`.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoPresence;

impl Presence for NoPresence {
    fn stage(&self, _: u64, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn open_tab(&self, _: &str) -> Result<(), String> {
        Ok(())
    }
    fn unread(&self, _: u64) -> Result<(), String> {
        Ok(())
    }
}

/// `presence: orca`: the board's columns are `orca.columns.<stage>`, the
/// repository selector `orca.repo`.
#[derive(Debug, Clone)]
pub struct OrcaPresence {
    pub cli: OrcaCli,
    pub repo: Option<String>,
    pub columns: BTreeMap<String, String>,
}

impl Presence for OrcaPresence {
    fn stage(&self, issue: u64, stage: &str) -> Result<(), String> {
        let Some(column) = self.columns.get(stage) else {
            return Ok(());
        };
        self.cli
            .card_move(self.repo.as_deref(), issue, column)
            .map_err(|e| format!("moving #{issue}'s card to `{column}`: {e}"))
    }
    fn open_tab(&self, url: &str) -> Result<(), String> {
        self.cli
            .tab_open(self.repo.as_deref(), url)
            .map_err(|e| format!("opening a tab on {url}: {e}"))
    }
    fn unread(&self, issue: u64) -> Result<(), String> {
        self.cli
            .card_unread(self.repo.as_deref(), issue)
            .map_err(|e| format!("marking #{issue}'s card unread: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(keep: &[(&str, Option<&str>)]) -> OrcaAgentRequest {
        OrcaAgentRequest {
            worktree: PathBuf::new(),
            run_dir: PathBuf::new(),
            issue: 1,
            role: "developer".into(),
            started: "s".into(),
            command: vec![],
            prompt: String::new(),
            log: PathBuf::new(),
            env_remove: vec!["DEVLORE_TOKEN_HUMAN".into(), "GH_TOKEN".into()],
            token_keep: keep
                .iter()
                .map(|(k, v)| (k.to_string(), v.map(String::from)))
                .collect(),
        }
    }

    #[test]
    fn wrapper_removes_every_token_it_inherited_kept_ones_too() {
        let req = request(&[("DEVLORE_TOKEN_AGENT", Some("devlore's"))]);
        let present = [
            "DEVLORE_TOKEN_AGENT",
            "DEVLORE_TOKEN_REVIEWER",
            "DEVLORE_TOKEN_OTHER",
            "PATH",
        ]
        .map(String::from);
        assert_eq!(
            wrapper_removals(&req, &present),
            [
                "DEVLORE_TOKEN_AGENT",
                "DEVLORE_TOKEN_HUMAN",
                "DEVLORE_TOKEN_OTHER",
                "DEVLORE_TOKEN_REVIEWER",
                "GH_TOKEN"
            ]
        );
    }

    #[test]
    fn the_agent_gets_only_devlores_values_never_a_removed_one() {
        let req = request(&[
            ("DEVLORE_TOKEN_AGENT", Some("devlore's")),
            ("FORGE_AGENT_TOKEN", None),
            ("GH_TOKEN", Some("named by human.env too")),
        ]);
        assert_eq!(
            agent_env(&req),
            [("DEVLORE_TOKEN_AGENT".to_string(), "devlore's".to_string())]
        );
    }

    // CodeRabbit review: a CLI that exits but leaves a process holding its
    // stdout must not hang devlore past the deadline.
    #[test]
    fn a_cli_that_leaves_its_output_open_counts_as_not_answering_in_time() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let program = dir.path().join("orca");
        fs::write(
            &program,
            "#!/bin/sh\necho '{\"ok\":true}'\nsleep 30 &\nexit 0\n",
        )
        .unwrap();
        fs::set_permissions(&program, fs::Permissions::from_mode(0o755)).unwrap();
        let mut cli = OrcaCli::new(&program);
        cli.answer_timeout = Duration::from_millis(500);
        let started = Instant::now();
        let answer = cli.status();
        assert!(matches!(answer, Err(OrcaError::NoAnswer)), "{answer:?}");
        assert!(started.elapsed() < Duration::from_secs(10));
    }

    // CodeRabbit review: `run stop` never replaces a newer run's record.
    #[test]
    fn a_stop_result_is_written_only_over_the_same_runs_record() {
        let dir = tempfile::tempdir().unwrap();
        let run = |started: &str| RunRecord {
            launcher: ORCA.into(),
            issue: 1,
            role: "developer".into(),
            mode: None,
            agent: "a".into(),
            pid: None,
            pgid: None,
            supervisor: None,
            boot_id: None,
            leader_start: None,
            terminal: None,
            started: started.into(),
            log: String::new(),
            end: None,
        };
        let newer = run("2026-12-19T10:00:00Z");
        write_atomic(&dir.path().join(RECORD), &newer.to_json()).unwrap();
        let stopped = run("2026-12-19T09:00:00Z");
        assert!(!publish_if_current(dir.path(), &stopped).unwrap());
        let text = fs::read_to_string(dir.path().join(RECORD)).unwrap();
        assert_eq!(RunRecord::from_json(&text).unwrap().started, newer.started);
        assert!(publish_if_current(dir.path(), &newer).unwrap());
    }

    // CodeRabbit review: the wrapper gets the program devlore found, not a
    // bare name Orca's `PATH` would look up again.
    #[test]
    fn the_command_carries_the_program_devlore_found() {
        let dir = tempfile::tempdir().unwrap();
        let command = resolved_command(&["sh".into(), "-c".into(), "true".into()], dir.path())
            .expect("sh is on PATH");
        assert!(Path::new(&command[0]).is_absolute(), "{command:?}");
        assert!(command[0].ends_with("/sh"), "{command:?}");
        assert_eq!(command[1..], ["-c", "true"]);
        assert!(resolved_command(&["no-such-program-x9".into()], dir.path()).is_none());
    }
}
