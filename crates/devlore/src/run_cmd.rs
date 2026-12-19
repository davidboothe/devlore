//! `devlore run ...` (issue #12; ADR 0028): start, watch, stop and read an
//! agent's run in an issue's worktree, through the `local` launcher.
//!
//! | Command | Does |
//! | --- | --- |
//! | [`start`] | Prepares `<paths.worktrees>/<repo>/<issue>` on the task branch and starts the role `next` asks for (or `--role`), unless a run is live there |
//! | [`status`] | One issue's run, or every issue worktree of the repo |
//! | [`stop`] | Ends the live run: the agent and everything it spawned |
//! | [`log`] | Prints the latest run's log |
//! | `run supervise` | Internal: the process a run lives under (`devlore_launch::supervise`) |
//!
//! `start` refuses a role whose `roles.<role>.via` is `subagent` (the
//! orchestrator runs it itself), so the two ways of running a role never
//! overlap, and one whose `via` is unset (config doesn't say how it runs).
//! The agent reads the role's text (as `devlore role show` prints it) and then the `next` action as JSON on stdin; it makes every
//! write through `devlore`, so `next` and the guards still decide.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use devlore_core::build::next::{Action, Mode, Role, RunRole};
use devlore_core::config::Config;
use devlore_core::config::model::{Launcher as LauncherKind, Via};
use devlore_core::run::{
    self as core_run, LAUNCHED_RUN_REFUSAL, LAUNCHED_RUN_VAR, RunRecord, agent_env_removals,
    ago_long, ago_short, is_orca_agent_command, is_supervisor_command, launched_by, log_file_name,
    task_branch, task_prefix,
};
use devlore_forge::Forge;
use devlore_launch::local::{self, find_program, main_checkout};
use devlore_launch::orca::{self as orca, Launchers, OrcaCli, OrcaLauncher};
use devlore_launch::process::{ancestors, command_line, now, seconds_since, session_id};
use devlore_launch::{
    LaunchError, Launcher, Liveness, LocalLauncher, RunRequest, StopResult, WorktreeOrigin,
    WorktreeRequest,
};

use crate::build_cmd::{self, PolicyFn};
use crate::config_cmd::project_root;
use crate::content::Source;
use crate::spec_cmd::fail;
use crate::text_cmd;
use crate::{Failure, Output};

/// What the `run` commands need from outside the config: where they run,
/// the home directory `~` means, and the binary that supervises runs.
#[derive(Debug, Clone)]
pub struct RunEnv {
    /// devlore's working directory: somewhere in the repository.
    pub cwd: PathBuf,
    pub home: Option<PathBuf>,
    /// The `devlore` binary that runs `devlore run supervise`.
    pub supervisor: PathBuf,
    /// Bundled content, for the role text.
    pub content: Source,
    /// `paths.cache` when it is unset: `$XDG_CACHE_HOME/devlore`, else
    /// `~/.cache/devlore`.
    pub default_cache: Option<PathBuf>,
    /// How long `run stop` waits after SIGTERM before SIGKILL.
    pub stop_grace: Duration,
    /// The `orca` CLI, when it is on `PATH`: runs it started are asked
    /// about through it, and `launcher: auto` starts runs through it when
    /// the app answers.
    pub orca: Option<PathBuf>,
    /// The token values an Orca run's agent gets, by variable name;
    /// `None` reads them from this process's environment (tests set it,
    /// since they can't change the process environment safely).
    pub tokens: Option<BTreeMap<String, String>>,
}

impl RunEnv {
    /// The environment of this process.
    pub fn from_process() -> Result<Self, Failure> {
        let cwd = std::env::current_dir()
            .map_err(|e| fail(format!("could not read the working directory: {e}")))?;
        let home = std::env::var_os("HOME")
            .filter(|h| !h.is_empty())
            .map(PathBuf::from);
        let xdg = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute());
        let default_cache = match xdg {
            Some(dir) => Some(dir.join("devlore")),
            None => home.as_ref().map(|h| h.join(".cache/devlore")),
        };
        let supervisor = std::env::current_exe()
            .map_err(|e| fail(format!("could not find the devlore binary: {e}")))?;
        Ok(RunEnv {
            cwd,
            home,
            supervisor,
            content: Source::from_env(),
            default_cache,
            stop_grace: Duration::from_secs(10),
            orca: find_program("orca", &std::env::current_dir().unwrap_or_default()),
            tokens: None,
        })
    }

    /// The launchers, for looking at and stopping runs: each run through
    /// the launcher that started it. Nothing starts through these.
    fn launcher(&self) -> Launchers {
        self.launchers(false, BTreeMap::new())
    }

    /// The launchers; new runs start through Orca when `use_orca`, its
    /// wrapper keeping the token variables `token_keep`.
    fn launchers(&self, use_orca: bool, token_keep: BTreeMap<String, Option<String>>) -> Launchers {
        let mut local = LocalLauncher::new(&self.supervisor);
        local.stop_grace = self.stop_grace;
        let orca = self.orca.as_ref().map(|program| {
            let mut o = OrcaLauncher::new(OrcaCli::new(program), &self.supervisor);
            o.local = local.clone();
            o.token_keep = token_keep;
            o.terminals = self
                .default_cache
                .as_ref()
                .map(|c| c.join("orca-terminals"));
            o
        });
        Launchers {
            local,
            orca,
            use_orca,
        }
    }

    /// `~/x` with the home directory; anything else as is, relative to
    /// the working directory.
    fn expand(&self, path: &str) -> PathBuf {
        let p = match (path.strip_prefix('~'), &self.home) {
            (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with('/') => {
                home.join(rest.trim_start_matches('/'))
            }
            _ => PathBuf::from(path),
        };
        if p.is_absolute() { p } else { self.cwd.join(p) }
    }

    /// `path` with the home directory shown as `~`.
    fn tilde(&self, path: &Path) -> String {
        if let Some(home) = &self.home
            && let Ok(rest) = path.strip_prefix(home)
        {
            return format!("~/{}", rest.display());
        }
        path.display().to_string()
    }
}

/// Where this repository's runs go.
struct Places {
    /// `paths.worktrees` as configured (`~` unexpanded).
    worktrees_setting: String,
    /// The repository's name.
    repo: String,
    /// `<paths.worktrees>/<repo>`, expanded.
    worktrees: PathBuf,
    /// `<cache>/runs/<repo>`, expanded.
    logs: PathBuf,
}

impl Places {
    /// `<paths.worktrees>/<repo>/<issue>`, expanded: the path
    /// `devlore_core::run::worktree_path` computes.
    fn worktree(&self, env: &RunEnv, issue: u64) -> PathBuf {
        env.expand(&core_run::worktree_path(
            &self.worktrees_setting,
            &self.repo,
            issue,
        ))
    }

    /// The issues that have a worktree directory under
    /// `<paths.worktrees>/<repo>/`, in order.
    fn issues(&self) -> std::io::Result<Vec<u64>> {
        let mut issues: Vec<u64> = match std::fs::read_dir(&self.worktrees) {
            Ok(entries) => entries
                .flatten()
                .filter(|e| e.path().is_dir())
                .filter_map(|e| e.file_name().to_str()?.parse().ok())
                .collect(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(e) => return Err(e),
        };
        issues.sort_unstable();
        Ok(issues)
    }
}

/// devlore's cache directory: `paths.cache`, else `$XDG_CACHE_HOME/devlore`,
/// else `~/.cache/devlore`. `None` when none of them can be worked out.
pub fn cache_dir(config: &Config, env: &RunEnv) -> Option<PathBuf> {
    match config
        .paths
        .as_ref()
        .and_then(|p| p.cache.as_deref())
        .filter(|c| !c.is_empty())
    {
        Some(c) => Some(env.expand(c)),
        None => env.default_cache.clone(),
    }
}

fn places(config: &Config, env: &RunEnv) -> Result<Places, Failure> {
    let mut places = worktree_places(config, env)?;
    let cache = cache_dir(config, env)
        .ok_or_else(|| fail("paths.cache is not set and there is no home directory"))?;
    places.logs = cache.join("runs").join(&places.repo);
    Ok(places)
}

/// [`places`] without the logs (`logs` is empty): where the worktrees are,
/// for what only scans them.
fn worktree_places(config: &Config, env: &RunEnv) -> Result<Places, Failure> {
    let worktrees = config
        .paths
        .as_ref()
        .and_then(|p| p.worktrees.as_deref())
        .filter(|w| !w.is_empty())
        .ok_or_else(|| {
            fail(
                "paths.worktrees is not set: say where issue worktrees go in your user \
                 config, e.g. `paths: { worktrees: ~/dev/worktrees }`",
            )
        })?;
    let repo = match core_run::repo_name(config) {
        Some(name) => name.to_string(),
        None => main_checkout(&env.cwd)
            .ok()
            .flatten()
            .and_then(|m| m.file_name().map(|n| n.to_string_lossy().into_owned()))
            .ok_or_else(|| fail("can't tell the repository's name: set forge.repo"))?,
    };
    Ok(Places {
        worktrees_setting: worktrees.to_string(),
        worktrees: env.expand(&core_run::repo_worktrees(worktrees, &repo)),
        logs: PathBuf::new(),
        repo,
    })
}

/// Which launcher new runs start through: `local`, or `orca` when the
/// setting picks it (`auto` with the app answering, or `orca`). `orca`
/// set explicitly while Orca isn't there is an error, naming why.
fn pick_start_launcher(config: &Config, env: &RunEnv) -> Result<bool, Failure> {
    if config.launcher == Some(LauncherKind::Local) {
        return Ok(false);
    }
    let state = orca::probe(env.orca.as_deref());
    let picked = core_run::pick_launcher(config.launcher, state);
    if picked.unusable {
        return Err(fail(picked.reason));
    }
    Ok(picked.name == core_run::ORCA)
}

/// The token variables an Orca run's agent gets: those the role's
/// identities read (`DEVLORE_TOKEN_<ID>`, and `auth.<id>.env`), each with
/// devlore's own value (`tokens` when set, else this process's
/// environment). The wrapper never takes a value from Orca's environment,
/// which may be the human's (ADR 0006).
fn token_keep(
    config: &Config,
    role: &str,
    tokens: Option<&BTreeMap<String, String>>,
) -> BTreeMap<String, Option<String>> {
    let value = |name: &str| match tokens {
        Some(map) => map.get(name).cloned(),
        None => std::env::var(name).ok(),
    };
    let mut keep = BTreeMap::new();
    for id in core_run::role_identities(role) {
        let mut names = vec![core_run::token_var(id)];
        names.extend(core_run::identity_auth_env(config, id));
        for name in names {
            let v = value(&name).filter(|v| !v.is_empty());
            keep.insert(name, v);
        }
    }
    keep
}

const ROLES: [Role; 7] = [
    Role::Developer,
    Role::Reviewer,
    Role::TieBreaker,
    Role::Qa,
    Role::DriftCheck,
    Role::Sequencer,
    Role::IntegrationReviewer,
];
const MODES: [Mode; 7] = [
    Mode::Build,
    Mode::Respond,
    Mode::Fix,
    Mode::Ci,
    Mode::Full,
    Mode::FixCheck,
    Mode::Update,
];

fn parse_role(name: &str) -> Result<Role, Failure> {
    ROLES
        .into_iter()
        .find(|r| r.as_str() == name)
        .ok_or_else(|| {
            let names: Vec<_> = ROLES.iter().map(|r| r.as_str()).collect();
            fail(format!(
                "no role named `{name}` to run: one of {}",
                names.join(", ")
            ))
        })
}

fn parse_mode(name: &str) -> Result<Mode, Failure> {
    MODES
        .into_iter()
        .find(|m| m.as_str() == name)
        .ok_or_else(|| {
            let names: Vec<_> = MODES.iter().map(|m| m.as_str()).collect();
            fail(format!(
                "no mode named `{name}`: one of {}",
                names.join(", ")
            ))
        })
}

/// `<role> · <mode> · <agent>` for a record.
fn who(record: &RunRecord) -> String {
    record.who()
}

/// The line under a refusal: who runs, since when, as which pid.
fn run_line(record: &RunRecord) -> String {
    let mut line = who(record);
    if let Some(s) = seconds_since(&record.started) {
        line.push_str(&format!(" · started {}", ago_long(s)));
    }
    if let Some(pid) = record.pid {
        line.push_str(&format!(" · pid {pid}"));
    }
    line
}

/// The refusal `run start` prints when a run is (or may be) live.
fn live_refusal(env: &RunEnv, worktree: &Path, issue: u64, liveness: &Liveness) -> Failure {
    let mut text = format!("refused: a run is live in {}\n", env.tilde(worktree));
    if let Some(r) = liveness.record() {
        text.push_str(&format!("  {}\n", run_line(r)));
    }
    match liveness {
        Liveness::Live {
            unknown: Some(why), ..
        } if why == orca::AGENT_OUTLIVED => {
            text.push_str(&format!("  {why}\nStop it with: devlore run stop {issue}"))
        }
        Liveness::Live {
            unknown: Some(why), ..
        } => {
            text.push_str(&format!(
                "  devlore can't tell whether it is still running, so it counts as live: {why}\n"
            ));
            text.push_str(&unknown_advice(env, worktree, liveness));
        }
        _ => text.push_str(&format!(
            "Wait for it, or stop it with: devlore run stop {issue}"
        )),
    }
    Failure::Rendered(text)
}

/// What to do about a run devlore can't tell is live: `run stop` only
/// signals a run it can verify, so it won't help. Two lines, no newline
/// at the end. Removing the record is only advised once nothing can still
/// be running it: while another process holds its lock (its supervisor,
/// most likely), removing it would let a second run start beside the
/// first, so the advice is to find that process instead.
fn unknown_advice(env: &RunEnv, worktree: &Path, liveness: &Liveness) -> String {
    let record = local::run_dir(worktree)
        .map(|d| d.join(local::RECORD))
        .map_or_else(
            |_| format!("{}/<gitdir>/devlore/{}", env.tilde(worktree), local::RECORD),
            |p| env.tilde(&p),
        );
    let group = liveness
        .record()
        .and_then(|r| r.pgid)
        .map(|g| format!(" (process group {g})"))
        .unwrap_or_default();
    let first = "`devlore run stop` only signals a run it can verify, so it can't end this one.";
    let shown = env.tilde(worktree);
    if liveness.record().is_some() {
        // The record was read with its lock free: no supervisor runs it.
        return format!(
            "{first}\nCheck that no agent is still working in {shown}{group}, then remove the \
             run record: rm {record}"
        );
    }
    match local::record_lock_held(worktree) {
        Some(true) => format!(
            "{first}\nAnother process holds the lock on its run record {record} (its devlore \
             supervisor, most likely, so the run may be live): wait for it, or find it \
             (`lsof {record}`) and end it. Don't remove the record while it is locked."
        ),
        _ => format!(
            "{first}\nIf no devlore supervisor (`devlore run supervise`) is running for {shown} \
             and no agent is still working in it, then remove the run record: rm {record}"
        ),
    }
}

fn launch_failure(env: &RunEnv, issue: u64, err: LaunchError) -> Failure {
    match err {
        LaunchError::Live { worktree, liveness } => live_refusal(env, &worktree, issue, &liveness),
        other => fail(other.to_string()),
    }
}

/// The role, mode and `next` action a run starts with.
fn pick_action(
    next: Action,
    role: Option<&str>,
    mode: Option<&str>,
    issue: u64,
    pr: Option<(u64, String)>,
) -> Result<RunRole, Failure> {
    let mode = mode.map(parse_mode).transpose()?;
    let from_next = match next {
        Action::RunRole(r) => Ok(r),
        other => Err(other),
    };
    let mut action = match (role.map(parse_role).transpose()?, from_next) {
        (None, Ok(r)) => r,
        (Some(role), Ok(r)) if r.role == role => r,
        (Some(role), _) => RunRole {
            role,
            mode: None,
            agent: None,
            via: None,
            issue,
            pr: pr.as_ref().map(|p| p.0),
            head: pr.map(|p| p.1),
            last_reviewed_head: None,
            findings: Vec::new(),
            checks: Vec::new(),
            upstream: None,
            milestone: None,
        },
        (None, Err(other)) => {
            return Err(fail(format!(
                "refused: #{issue}'s next action is `{}` ({}), not a role to run; pass \
                 --role to start one anyway",
                other.name(),
                other.describe()
            )));
        }
    };
    if mode.is_some() {
        action.mode = mode;
    }
    Ok(action)
}

/// `devlore run start <issue> [--role r] [--mode m]`.
pub fn start(
    forge: &dyn Forge,
    config: &Config,
    policy: PolicyFn<'_>,
    env: &RunEnv,
    issue: u64,
    role: Option<&str>,
    mode: Option<&str>,
) -> Result<Output, Failure> {
    places(config, env)?;
    let g = build_cmd::gather(forge, config, policy, issue)?;
    let next = devlore_core::build::next(&g.ctx(config));
    let pr_head = g.pr.as_ref().map(|p| (p.number, p.head.clone()));
    let mut action = pick_action(next, role, mode, issue, pr_head)?;
    if let Some(m) = &g.target.milestone {
        action
            .milestone
            .get_or_insert_with(|| devlore_core::milestone::slug(&m.title));
    }
    // The worktree's branch: the PR's head branch once there is a PR, made
    // from its target; before that the task branch, made from the branch
    // the PR will target (the milestone's branch for an issue in a started
    // milestone, else the default branch).
    let (branch, base) = match &g.pr {
        Some(pr) => (
            forge
                .pr_get(pr.number)
                .map_err(crate::spec_cmd::forge_err)?
                .head_ref,
            pr.base.clone(),
        ),
        None => (
            task_branch(task_prefix(config), issue, &g.issue.title),
            g.target.branch.clone(),
        ),
    };
    let launched = launch(
        config,
        env,
        &Launch {
            worktree: issue,
            branch,
            base,
            action,
            checkout: None,
        },
        &std::sync::Mutex::new(()),
    )?;
    let origin = match &launched.worktree.origin {
        WorktreeOrigin::Reused => "reused".to_string(),
        WorktreeOrigin::ExistingBranch => "existing branch".to_string(),
        WorktreeOrigin::FromBase(base) => format!("from {base}"),
    };
    let record = &launched.record;
    let warnings: String = launched.warnings.iter().map(|w| format!("{w}\n")).collect();
    let pid = match (&record.terminal, record.pid) {
        (Some(t), _) => format!("  (Orca terminal {t})"),
        (None, Some(p)) => format!("  (pid {p})"),
        (None, None) => String::new(),
    };
    Ok(Output {
        stdout: format!(
            "Worktree  {}  ({}, {origin})\nRun       {}{pid}\nLog       {}\n",
            env.tilde(&launched.worktree.path),
            launched.worktree.branch,
            who(record),
            env.tilde(Path::new(&record.log)),
        ),
        stderr: warnings,
        success: true,
    })
}

/// A run to start in worktree `<paths.worktrees>/<repo>/<worktree>`, on
/// `branch` (made from `base` when it doesn't exist), with `action` as the
/// agent's last line of input. `run start` builds one from `next`; the
/// milestone runner from its tick.
#[derive(Debug, Clone)]
pub struct Launch {
    pub worktree: u64,
    pub branch: String,
    pub base: String,
    pub action: RunRole,
    /// A commit the worktree must be at before the run starts (detached):
    /// the milestone PR's head for its integration review. The run doesn't
    /// start when it can't be checked out.
    pub checkout: Option<String>,
}

/// A run that started.
#[derive(Debug, Clone)]
pub struct Launched {
    pub worktree: devlore_launch::Worktree,
    pub record: RunRecord,
    /// Warnings for stderr (an Orca terminal that didn't open under
    /// `launcher: auto`, so the run started locally).
    pub warnings: Vec<String>,
}

/// Starts `run` through the local launcher: checks how the role runs
/// (`roles.<role>.via` must be `launcher`, with an agent and its command),
/// refuses when a run is live in the worktree, prepares the worktree (under
/// `git`, so concurrent starts never run git in one repository at once),
/// and starts the run. Returns once the run is live.
pub fn launch(
    config: &Config,
    env: &RunEnv,
    run: &Launch,
    git: &std::sync::Mutex<()>,
) -> Result<Launched, Failure> {
    let use_orca = pick_start_launcher(config, env)?;
    let places = places(config, env)?;
    let issue = run.worktree;
    let mut action = run.action.clone();
    let role = action.role.as_str();
    let role_config = config.roles.as_ref().and_then(|r| r.get(role));

    // Which agent, and how it is started.
    let via = role_config.and_then(|r| r.via).or(action.via);
    match via {
        Some(Via::Launcher) => {}
        Some(Via::Subagent) => {
            return Err(fail(format!(
                "refused: roles.{role}.via is `subagent`: the orchestrator runs {role} itself \
                 as a sub-agent. To run it through the launcher, set roles.{role}.via: launcher"
            )));
        }
        // The build skill stops and reports an action with no `via`; so
        // does `run start`, rather than guess.
        None => {
            return Err(fail(format!(
                "refused: roles.{role}.via is not set, so config doesn't say how {role} \
                 runs: set roles.{role}.via: launcher to run it through `devlore run start` \
                 (or `subagent` to have the orchestrator run it itself)"
            )));
        }
    }
    let agent = role_config
        .and_then(|r| r.agent.as_deref())
        .filter(|a| !a.is_empty())
        .ok_or_else(|| {
            fail(format!(
                "roles.{role}.agent is not set: say which agent plays {role}, e.g. \
                 `roles: {{ {role}: {{ agent: claude, via: launcher }} }}`"
            ))
        })?
        .to_string();
    action.agent = Some(agent.clone());
    action.via = via;
    let key = format!("agents.{agent}.command");
    let line = config
        .agents
        .as_ref()
        .and_then(|a| a.get(&agent))
        .and_then(|a| a.command.as_deref())
        .filter(|c| !c.trim().is_empty())
        .ok_or_else(|| {
            fail(format!(
                "{key} is not set: give {agent}'s headless command, e.g. `claude -p`"
            ))
        })?;
    let command =
        shell_words::split(line).map_err(|e| fail(format!("{key} `{line}` doesn't parse: {e}")))?;
    let program = command.first().cloned().unwrap_or_default();
    // A program on PATH is checked before anything is created; one given
    // as a relative path is checked in the worktree, still before any run
    // is recorded.
    if !program.contains('/') && find_program(&program, &env.cwd).is_none() {
        return Err(fail(
            LaunchError::MissingProgram { program, key }.to_string(),
        ));
    }

    // The worktree, refusing before touching it if a run is live there.
    let launcher = env.launchers(use_orca, token_keep(config, role, env.tokens.as_ref()));
    let path = places.worktree(env, issue);
    if path.exists() {
        let liveness = launcher.liveness(&path);
        if liveness.is_live() {
            return Err(live_refusal(env, &path, issue, &liveness));
        }
    }
    let worktree = {
        let _git = git.lock().unwrap_or_else(|e| e.into_inner());
        let prepared = launcher
            .prepare(&WorktreeRequest {
                repo: env.cwd.clone(),
                path,
                branch: run.branch.clone(),
                base: run.base.clone(),
            })
            .map_err(|e| launch_failure(env, issue, e))?;
        if let Some(sha) = &run.checkout {
            checkout_detached(&prepared.path, sha).map_err(|why| {
                fail(format!(
                    "refused: can't check {} out at {sha} ({why}); nothing was started",
                    env.tilde(&prepared.path)
                ))
            })?;
        }
        prepared
    };

    let role_text = text_cmd::role_show(&env.content, &project_root(&env.cwd), role)?.stdout;
    let prompt = core_run::prompt(
        &role_text,
        &build_cmd::action_json(&Action::RunRole(action.clone())),
    );
    let time = now();
    let log = new_log(&places.logs.join(issue.to_string()), &time.stamp, role);
    let request = RunRequest {
        issue,
        role: role.to_string(),
        mode: action.mode.map(|m| m.as_str().to_string()),
        agent,
        command,
        command_key: key,
        prompt,
        log,
        started: time.rfc3339,
        env_remove: agent_env_removals(config, role, &present_vars()),
    };
    let mut warnings = Vec::new();
    let record = match launcher.start(&worktree.path, &request) {
        // Under `auto`, Orca answered but opened no terminal: nothing was
        // recorded, so the run starts locally, with a warning. `launcher:
        // orca` set explicitly fails instead.
        Err(LaunchError::OrcaUnavailable(why)) if config.launcher != Some(LauncherKind::Orca) => {
            warnings.push(format!(
                "warning: {why}; started #{issue}'s run with the local launcher instead"
            ));
            let local = Launchers {
                use_orca: false,
                ..launcher
            };
            local.start(&worktree.path, &request)
        }
        other => other,
    }
    .map_err(|e| launch_failure(env, issue, e))?;
    Ok(Launched {
        worktree,
        record,
        warnings,
    })
}

/// The names of the environment variables set now.
fn present_vars() -> Vec<String> {
    std::env::vars_os()
        .filter_map(|(k, _)| k.into_string().ok())
        .collect()
}

/// A log path no earlier run used: `<stamp>-<role>.log`, or, when a run
/// of the same role started in the same second (say a crashed run started
/// again at once), `<stamp>-<role>-2.log`, `-3`, …, so each run's output
/// stays its own.
fn new_log(dir: &Path, stamp: &str, role: &str) -> PathBuf {
    let mut log = dir.join(log_file_name(stamp, role));
    let mut n = 2;
    while log.exists() {
        log = dir.join(log_file_name(stamp, &format!("{role}-{n}")));
        n += 1;
    }
    log
}

/// One row of `run status`.
struct Row {
    issue: u64,
    cells: [String; 7],
    note: Option<String>,
}

/// `~/.cache/devlore/runs/…/42/…-reviewer.log`: the log's directory above
/// the repo, then the issue and the role.
fn short_log(env: &RunEnv, log: &str) -> String {
    let path = Path::new(log);
    let file = path.file_name().map(|f| f.to_string_lossy().into_owned());
    let issue_dir = path.parent();
    let top = issue_dir.and_then(Path::parent).and_then(Path::parent);
    match (file, issue_dir.and_then(Path::file_name), top) {
        (Some(file), Some(issue), Some(top)) => {
            let tail = file
                .split_once('-')
                .map_or(file.clone(), |(_, t)| format!("…-{t}"));
            format!("{}/…/{}/{tail}", env.tilde(top), issue.to_string_lossy())
        }
        _ => env.tilde(path),
    }
}

fn row(env: &RunEnv, issue: u64, liveness: &Liveness, full_log: bool) -> Row {
    let state = match liveness {
        Liveness::NoRun => "no run",
        Liveness::Live { .. } => "live",
        Liveness::Stopped { .. } => "stopped",
    };
    let note = match liveness {
        Liveness::Live {
            unknown: Some(why), ..
        } => Some(format!("counted as live: {why}")),
        Liveness::Stopped { record: Some(r) } => Some(match &r.end {
            Some(end) => end.outcome.describe(),
            None => "its supervisor ended without recording how the run ended".into(),
        }),
        _ => None,
    };
    let dash = || "-".to_string();
    let cells = match liveness.record() {
        Some(r) => [
            issue.to_string(),
            r.role.clone(),
            r.mode.clone().unwrap_or_else(dash),
            r.agent.clone(),
            state.to_string(),
            seconds_since(&r.started).map_or_else(dash, ago_short),
            if full_log {
                env.tilde(Path::new(&r.log))
            } else {
                short_log(env, &r.log)
            },
        ],
        None => [
            issue.to_string(),
            dash(),
            dash(),
            dash(),
            state.to_string(),
            dash(),
            dash(),
        ],
    };
    Row { issue, cells, note }
}

fn table(rows: &[Row]) -> String {
    const HEAD: [&str; 7] = ["ISSUE", "ROLE", "MODE", "AGENT", "STATE", "STARTED", "LOG"];
    let mut widths = HEAD.map(|h| h.chars().count());
    for r in rows {
        for (w, c) in widths.iter_mut().zip(&r.cells) {
            *w = (*w).max(c.chars().count());
        }
    }
    let line = |cells: [&str; 7]| {
        let mut s = String::new();
        for (i, c) in cells.iter().enumerate() {
            if i == cells.len() - 1 {
                s.push_str(c);
            } else {
                let pad = widths[i] + 2 - c.chars().count();
                s.push_str(c);
                s.push_str(&" ".repeat(pad));
            }
        }
        s.trim_end().to_string() + "\n"
    };
    let mut out = line(HEAD);
    for r in rows {
        out.push_str(&line(r.cells.each_ref().map(String::as_str)));
    }
    for r in rows {
        if let Some(note) = &r.note {
            out.push_str(&format!("#{}: {note}\n", r.issue));
        }
    }
    out
}

/// `devlore run status [<issue>]`: one issue's run, or every issue
/// worktree under `<paths.worktrees>/<repo>/`.
pub fn status(config: &Config, env: &RunEnv, issue: Option<u64>) -> Result<Output, Failure> {
    let places = places(config, env)?;
    let launcher = env.launcher();
    let rows = match issue {
        Some(n) => vec![row(
            env,
            n,
            &launcher.liveness(&places.worktree(env, n)),
            true,
        )],
        None => {
            let issues = places.issues().map_err(|e| {
                fail(format!(
                    "could not list {}: {e}",
                    env.tilde(&places.worktrees)
                ))
            })?;
            if issues.is_empty() {
                return Ok(Output::ok(format!(
                    "No issue worktrees in {}\n",
                    env.tilde(&places.worktrees)
                )));
            }
            issues
                .into_iter()
                .map(|n| row(env, n, &launcher.liveness(&places.worktree(env, n)), false))
                .collect()
        }
    };
    Ok(Output::ok(table(&rows)))
}

/// `devlore run stop <issue>`.
pub fn stop(config: &Config, env: &RunEnv, issue: u64) -> Result<Output, Failure> {
    let places = places(config, env)?;
    let path = places.worktree(env, issue);
    let shown = env.tilde(&path);
    let launcher = env.launcher();
    let liveness = launcher.liveness(&path);
    // An Orca agent that outlived its terminal is verified (its group and
    // leader): `run stop` ends it.
    if let Liveness::Live {
        unknown: Some(why), ..
    } = &liveness
        && why != orca::AGENT_OUTLIVED
    {
        return Err(Failure::Rendered(format!(
            "refused: can't tell whether the run in {shown} is live, so it wasn't signalled: \
             {why}\n{}",
            unknown_advice(env, &path, &liveness)
        )));
    }
    match launcher.stop(&path) {
        Ok(StopResult::Stopped(record)) => {
            let how = record
                .end
                .as_ref()
                .map(|e| e.outcome.describe())
                .unwrap_or_else(|| "stopped".into());
            Ok(Output::ok(format!(
                "Stopped {} in {shown}: {how}\n",
                who(&record)
            )))
        }
        // `stop` never reports a live run as not live; if it ever did,
        // say so rather than "nothing to stop".
        Ok(StopResult::NotLive(liveness)) if liveness.is_live() => Err(fail(format!(
            "a run is live in {shown}, but nothing was signalled: check `devlore run status`, \
             then stop it again"
        ))),
        Ok(StopResult::NotLive(Liveness::NoRun)) => {
            Ok(Output::ok(format!("No run in {shown}: nothing to stop\n")))
        }
        Ok(StopResult::NotLive(_)) => Ok(Output::ok(format!(
            "No live run in {shown}: nothing to stop\n"
        ))),
        Err(e) => Err(fail(e.to_string())),
    }
}

/// `devlore run log <issue>`: the latest run's log, as it is.
pub fn log(config: &Config, env: &RunEnv, issue: u64) -> Result<Output, Failure> {
    let places = places(config, env)?;
    let liveness = env.launcher().liveness(&places.worktree(env, issue));
    let path = match liveness.record() {
        Some(r) => PathBuf::from(&r.log),
        None => {
            let dir = places.logs.join(issue.to_string());
            // The newest: by modification time, then name (stamps sort).
            let mut logs: Vec<(Option<std::time::SystemTime>, PathBuf)> = std::fs::read_dir(&dir)
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|x| x == "log"))
                .map(|p| (std::fs::metadata(&p).and_then(|m| m.modified()).ok(), p))
                .collect();
            logs.sort();
            logs.pop()
                .map(|(_, p)| p)
                .ok_or_else(|| fail(format!("#{issue} has no run log in {}", env.tilde(&dir))))?
        }
    };
    let text = std::fs::read(&path)
        .map_err(|e| fail(format!("could not read {}: {e}", env.tilde(&path))))?;
    Ok(Output::ok(String::from_utf8_lossy(&text).into_owned()))
}

// ---------------------------------------------------------------------------
// Launched runs never record a human's decision

/// Refuses, posting nothing, when this process runs inside a launched
/// agent run: the commands that record a human's decision (`spec approve`,
/// `pr approve`, `escalation resolve`) and `stage set` call it first, before
/// they read anything from the forge, so an agent that a prompt injection
/// or confusion talks into "approving" is stopped.
///
/// It is a launched run when any of these holds:
///
/// - [`LAUNCHED_RUN_VAR`] is set (each supervisor sets it for its agent);
/// - this process's session leader, or one of its ancestors, is a
///   `devlore run supervise` process ([`is_supervisor_command`]): each
///   supervisor leads its own session, so that catches an agent that
///   cleared the variable, whatever config it sees; or a `devlore run
///   orca-agent` wrapper ([`is_orca_agent_command`]), the parent of every
///   agent the `orca` launcher starts;
/// - this process's session id, or one of its ancestors, is the supervisor
///   pid of a live run under `<paths.worktrees>/<repo>/` ([`launched_by`]):
///   that catches a run whose supervisor is gone but whose agent isn't. An
///   Orca run's "supervisor" is its wrapper's pid, which the wrapper
///   records when it starts; a live Orca run whose wrapper hasn't recorded
///   it yet (or whose liveness Orca can't tell) makes the check refuse.
///
/// It fails closed: when that scan can't tell (the worktrees directory
/// can't be read, a run's liveness is unknown or its record names no
/// supervisor), it refuses too. Without `paths.worktrees` there is nothing
/// to scan, and the first two checks decide.
///
/// Hardening against injected or confused agents, not a security boundary:
/// a same-user process set on evading it can start a session of its own
/// and detach from the supervisor. The boundary is the human's native
/// approval and branch protection.
pub fn refuse_in_launched_run(config: &Config) -> Result<(), Failure> {
    let refuse = || Err(Failure::Rendered(LAUNCHED_RUN_REFUSAL.to_string()));
    if marked_or_under_a_run() {
        return refuse();
    }
    match live_supervisors(config) {
        Ok(live) if in_a_live_run(&live) => refuse(),
        Ok(_) => Ok(()),
        Err(why) => Err(Failure::Rendered(format!(
            "human decisions can't be recorded while devlore can't tell whether this is a \
             launched agent run ({why}); nothing was written"
        ))),
    }
}

/// The first two checks of [`refuse_in_launched_run`]: `DEVLORE_RUN` is
/// set, or the session leader or an ancestor is a run's supervisor or Orca
/// wrapper.
fn marked_or_under_a_run() -> bool {
    if std::env::var_os(LAUNCHED_RUN_VAR).is_some() {
        return true;
    }
    session_id()
        .into_iter()
        .chain(ancestors())
        .filter(|pid| *pid != std::process::id())
        .any(|pid| {
            command_line(pid)
                .is_some_and(|args| is_supervisor_command(&args) || is_orca_agent_command(&args))
        })
}

/// Whether this process's session, an ancestor or its process group is
/// one of `live` (live runs' supervisors, wrappers and process groups).
fn in_a_live_run(live: &[u32]) -> bool {
    launched_by(session_id(), &ancestors(), live)
        // In a live run's process group: its agent, or something it
        // started (an Orca agent whose wrapper is gone, say).
        || devlore_launch::process::process_group_id().is_some_and(|g| live.contains(&g))
}

/// The guard for `devlore self update` (issue #15): the same checks as
/// [`refuse_in_launched_run`], with the worktree scan over every
/// repository under `paths.worktrees` (`self update` can run anywhere,
/// outside any repository). It fails closed the same way. With no
/// `paths.worktrees` (say the config didn't resolve and the user file
/// doesn't set it), only the variable and process checks apply: weaker
/// than the human-decision guard, which is acceptable because all `self
/// update` can do is install the genuine, checksum-verified latest
/// release.
pub fn refuse_self_update_in_launched_run(config: &Config) -> Result<(), String> {
    if marked_or_under_a_run() {
        return Err("this is a launched agent run".into());
    }
    let env = RunEnv::from_process().map_err(|e| match e {
        Failure::Message(m) | Failure::Rendered(m) => m,
        Failure::Silent => "the run environment can't be read".into(),
    })?;
    let Some(setting) = config
        .paths
        .as_ref()
        .and_then(|p| p.worktrees.as_deref())
        .filter(|w| !w.is_empty())
    else {
        return Ok(());
    };
    let root = env.expand(setting);
    let repos: Vec<String> = match std::fs::read_dir(&root) {
        Ok(entries) => entries
            .flatten()
            .filter(|e| e.path().is_dir())
            .filter_map(|e| e.file_name().to_str().map(str::to_string))
            .filter(|n| !n.starts_with('.'))
            .collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        Err(e) => return Err(format!("{} can't be read: {e}", env.tilde(&root))),
    };
    let mut live = Vec::new();
    for repo in repos {
        let places = Places {
            worktrees_setting: setting.to_string(),
            worktrees: env.expand(&core_run::repo_worktrees(setting, &repo)),
            logs: PathBuf::new(),
            repo,
        };
        live.extend(live_in(&env, &places)?);
    }
    if in_a_live_run(&live) {
        return Err("this is a launched agent run".into());
    }
    Ok(())
}

/// The supervisor pids of the live runs (or runs that count as live) under
/// `<paths.worktrees>/<repo>/`; none when there's nothing to scan (no
/// `paths.worktrees`). `Err` when it can't tell: the repository's name
/// can't be worked out, the directory can't be read, or a run
/// counts as live without a record that names its supervisor.
fn live_supervisors(config: &Config) -> Result<Vec<u32>, String> {
    let env = RunEnv::from_process().map_err(|e| match e {
        Failure::Message(m) | Failure::Rendered(m) => m,
        Failure::Silent => "the run environment can't be read".into(),
    })?;
    // Nothing to scan without `paths.worktrees`; any other reason the
    // places can't be worked out means devlore can't tell: refuse.
    let configured = config
        .paths
        .as_ref()
        .and_then(|p| p.worktrees.as_deref())
        .is_some_and(|w| !w.is_empty());
    if !configured {
        return Ok(Vec::new());
    }
    let places = worktree_places(config, &env).map_err(|e| match e {
        Failure::Message(m) | Failure::Rendered(m) => m,
        Failure::Silent => "the worktrees can't be found".into(),
    })?;
    live_in(&env, &places)
}

/// The supervisor pids (Orca wrappers' too) and process groups of the
/// live runs in `places`' worktrees; `Err` when one counts as live without
/// a record that names its supervisor.
fn live_in(env: &RunEnv, places: &Places) -> Result<Vec<u32>, String> {
    let launcher = env.launcher();
    let issues = places
        .issues()
        .map_err(|e| format!("{} can't be read: {e}", env.tilde(&places.worktrees)))?;
    let mut live = Vec::new();
    for n in issues {
        let worktree = places.worktree(env, n);
        let liveness = launcher.liveness(&worktree);
        if !liveness.is_live() {
            continue;
        }
        // The run's process group too (the agent's, for an Orca run).
        live.extend(liveness.record().and_then(|r| r.pgid));
        match liveness.record().and_then(|r| r.supervisor) {
            Some(pid) => live.push(pid),
            None => {
                let why = match &liveness {
                    Liveness::Live {
                        unknown: Some(why), ..
                    } => why.clone(),
                    _ => "its run record names no supervisor".into(),
                };
                return Err(format!("#{n}'s run in {}: {why}", env.tilde(&worktree)));
            }
        }
    }
    Ok(live)
}

/// The run record file of an issue's worktree, for tests and tools.
pub fn record_path(config: &Config, env: &RunEnv, issue: u64) -> Result<PathBuf, Failure> {
    let places = places(config, env)?;
    local::run_dir(&places.worktree(env, issue))
        .map(|d| d.join(local::RECORD))
        .map_err(fail)
}

// ---------------------------------------------------------------------------
// For the milestone runner (issue #14)

/// The run live in `<paths.worktrees>/<repo>/<n>`, as `milestone status`
/// shows it; `None` when no run is live there.
pub fn live_run(
    config: &Config,
    env: &RunEnv,
    n: u64,
) -> Result<Option<devlore_core::milestone::LiveRun>, Failure> {
    let places = places(config, env)?;
    let liveness = env.launcher().liveness(&places.worktree(env, n));
    if !liveness.is_live() {
        return Ok(None);
    }
    let unknown = match &liveness {
        Liveness::Live { unknown, .. } => unknown.clone(),
        _ => None,
    };
    Ok(Some(match liveness.record() {
        Some(r) => devlore_core::milestone::LiveRun {
            role: r.role.clone(),
            mode: r.mode.clone(),
            agent: r.agent.clone(),
            seconds: seconds_since(&r.started),
            log: short_log(env, &r.log),
            unknown,
        },
        None => devlore_core::milestone::LiveRun {
            role: "unknown".into(),
            mode: None,
            agent: "unknown".into(),
            seconds: None,
            log: String::new(),
            unknown,
        },
    }))
}

/// The milestone runner's lock file for milestone `slug`, next to the run
/// records: `<paths.worktrees>/<repo>/.milestone-<slug>.lock`. With
/// `create`, its directory is created (the runner); without, nothing is
/// written (`status`).
pub fn runner_lock_path(
    config: &Config,
    env: &RunEnv,
    slug: &str,
    create: bool,
) -> Result<PathBuf, Failure> {
    let places = worktree_places(config, env)?;
    if create {
        std::fs::create_dir_all(&places.worktrees).map_err(|e| {
            fail(format!(
                "could not create {}: {e}",
                env.tilde(&places.worktrees)
            ))
        })?;
    }
    Ok(places.worktrees.join(format!(".milestone-{slug}.lock")))
}

/// Checks `worktree` out at commit `sha`, detached: `git fetch origin`
/// (when there is an `origin`; best effort), `git checkout --detach`, then
/// `git rev-parse HEAD` must be `sha`.
fn checkout_detached(worktree: &Path, sha: &str) -> Result<(), String> {
    if sha.len() < 7 || !sha.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(format!("`{sha}` is not a commit SHA"));
    }
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .arg("-C")
            .arg(worktree)
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|e| format!("could not run git: {e}"))
    };
    let remotes = git(&["remote"])?;
    if String::from_utf8_lossy(&remotes.stdout)
        .lines()
        .any(|l| l == "origin")
    {
        let _ = git(&["fetch", "--quiet", "origin"]);
    }
    let out = git(&["checkout", "--quiet", "--detach", sha])?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let head = git(&["rev-parse", "HEAD"])?;
    let head = String::from_utf8_lossy(&head.stdout).trim().to_string();
    if head != sha {
        return Err(format!("HEAD is {head} after the checkout"));
    }
    Ok(())
}
