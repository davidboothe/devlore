//! Agent launchers for devlore (issue #12; ADR 0028): where an agent runs.
//!
//! A [`Launcher`] prepares an issue's worktree, starts a run of an agent in
//! it, says whether that run is alive, and stops it. One run per worktree:
//! its record lives in the worktree's git directory
//! (`<gitdir>/devlore/run.json`, [`devlore_core::run::RunRecord`]).
//!
//! Two launchers: [`local`], whose runs live under a `devlore run
//! supervise` process that holds an OS file lock on the run record for the
//! whole run ([`supervise`]), so a free lock means the run stopped, and no
//! pid is ever guessed at; and [`orca`], which runs the agent in a visible
//! Orca terminal and asks Orca whether it still runs (issue #15).
//! [`orca::Launchers`] asks each run's liveness through the launcher that
//! started it.
//!
//! Presence (how a human sees runs: board cards, tabs, unread marks) is
//! [`orca::Presence`], with `orca` and `none` backends.

#![forbid(unsafe_code)]

use std::fmt;
use std::path::{Path, PathBuf};

use devlore_core::run::RunRecord;

pub mod kill;
pub mod local;
pub mod orca;
pub mod process;
pub mod supervise;

pub use local::LocalLauncher;
pub use process::{group_alive, process_alive};

/// The worktree a run needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorktreeRequest {
    /// Any directory in the repository (devlore's working directory).
    pub repo: PathBuf,
    /// Where the worktree goes, `~` already expanded.
    pub path: PathBuf,
    /// The task branch to check out.
    pub branch: String,
    /// The branch to create the task branch from when it doesn't exist:
    /// the PR's target branch, or the default branch before a PR exists.
    pub base: String,
}

/// Where a prepared worktree came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum WorktreeOrigin {
    /// It already existed and was reused as it was.
    Reused,
    /// Created on a task branch that already existed.
    ExistingBranch,
    /// Created on a new task branch from this branch.
    FromBase(String),
}

/// A prepared worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Worktree {
    pub path: PathBuf,
    /// The branch checked out in it.
    pub branch: String,
    pub origin: WorktreeOrigin,
}

/// A run to start in a prepared worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunRequest {
    pub issue: u64,
    pub role: String,
    pub mode: Option<String>,
    /// The agent's id, as `roles.<role>.agent` names it.
    pub agent: String,
    /// The agent's command, split into words.
    pub command: Vec<String>,
    /// The config key the command came from, for messages:
    /// `agents.codex.command`.
    pub command_key: String,
    /// What the agent reads on stdin.
    pub prompt: String,
    /// The log file, stdout and stderr together.
    pub log: PathBuf,
    /// When the run starts (RFC 3339, UTC).
    pub started: String,
    /// Environment variables the agent must not inherit.
    pub env_remove: Vec<String>,
}

/// Whether a worktree has a live run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Liveness {
    /// No run was ever recorded there (or it isn't a worktree).
    NoRun,
    /// A run is live. `unknown` says why devlore can't be sure and
    /// assumes it is (the lock couldn't be checked, the record can't be
    /// read, or the supervisor is gone while the run's processes aren't).
    /// `record` is `None` when it can't be read.
    Live {
        record: Option<RunRecord>,
        unknown: Option<String>,
    },
    /// The last run stopped; the worktree is free.
    Stopped { record: Option<RunRecord> },
}

impl Liveness {
    pub fn is_live(&self) -> bool {
        matches!(self, Liveness::Live { .. })
    }

    pub fn record(&self) -> Option<&RunRecord> {
        match self {
            Liveness::Live { record, .. } | Liveness::Stopped { record } => record.as_ref(),
            Liveness::NoRun => None,
        }
    }
}

/// Why a launcher couldn't do what it was asked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LaunchError {
    /// A run is live in the worktree (or might be): nothing was started.
    Live {
        worktree: PathBuf,
        liveness: Box<Liveness>,
    },
    /// The agent's program isn't on `PATH` (or isn't an executable file):
    /// nothing was started and no run was recorded.
    MissingProgram { program: String, key: String },
    /// Orca didn't open a terminal: nothing was started and no run was
    /// recorded, so a caller under `launcher: auto` may start the run
    /// locally instead.
    OrcaUnavailable(String),
    /// Anything else, as one line.
    Other(String),
}

impl fmt::Display for LaunchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LaunchError::Live { worktree, .. } => {
                write!(f, "a run is live in {}", worktree.display())
            }
            LaunchError::MissingProgram { program, key } => write!(
                f,
                "`{program}` (from {key}) is not on PATH: install it, or change {key}"
            ),
            LaunchError::OrcaUnavailable(m) | LaunchError::Other(m) => f.write_str(m),
        }
    }
}

/// What `stop` did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StopResult {
    /// The run was live and has stopped; the record says `stopped by
    /// user` (or how it ended, if it ended on its own meanwhile).
    Stopped(RunRecord),
    /// Nothing was live: no run, or it had already stopped.
    NotLive(Liveness),
}

/// Where agents run (ADR 0028). Four operations; the caller decides what
/// to run and when.
pub trait Launcher {
    /// Creates the issue's worktree on its task branch, or reuses it as it
    /// is (uncommitted files included). Refuses the main checkout.
    fn prepare(&self, req: &WorktreeRequest) -> Result<Worktree, LaunchError>;

    /// Starts a run in a prepared worktree and returns its record once the
    /// run is live. Never waits for the agent. Refuses when a run is live
    /// there, or when the agent's program can't be found (before anything
    /// is recorded).
    fn start(&self, worktree: &Path, run: &RunRequest) -> Result<RunRecord, LaunchError>;

    /// Whether the worktree has a live run. Never guesses: anything it
    /// can't tell counts as live.
    fn liveness(&self, worktree: &Path) -> Liveness;

    /// Stops the worktree's live run: the agent and everything it spawned.
    fn stop(&self, worktree: &Path) -> Result<StopResult, LaunchError>;
}
