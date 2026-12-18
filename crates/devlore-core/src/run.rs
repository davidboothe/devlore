//! Runs of an agent in an issue's worktree (issue #12; ADR 0028): the pure
//! parts. Where a worktree and its branch go, the run record's shape, the
//! prompt a run's agent receives, which environment variables an agent
//! must never inherit, and how a run's age reads.
//!
//! Nothing here touches the filesystem, a process or the clock: paths are
//! strings (`~` stays unexpanded; the launcher expands it), and times are
//! passed in.

use serde::{Deserialize, Serialize};

use crate::config::Config;

/// The task prefix when `branches.task_prefix` is unset.
pub const DEFAULT_TASK_PREFIX: &str = "task/";

/// The longest slug a task branch gets, in characters.
const SLUG_MAX: usize = 40;

/// The slug of an issue title: lowercase ASCII letters and digits, runs of
/// anything else as one `-`, at most 40 characters cut at a `-`.
/// `Export campaign` → `export-campaign`.
pub fn slug(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    let mut out = out.trim_end_matches('-').to_string();
    if out.len() > SLUG_MAX {
        let cut = out[..=SLUG_MAX].rfind('-').unwrap_or(SLUG_MAX);
        out.truncate(cut);
        out = out.trim_end_matches('-').to_string();
    }
    out
}

/// An issue's task branch: `<task_prefix><n>-<slug>`, or `<prefix><n>` for
/// a title with no letters or digits.
pub fn task_branch(task_prefix: &str, issue: u64, title: &str) -> String {
    match slug(title) {
        s if s.is_empty() => format!("{task_prefix}{issue}"),
        s => format!("{task_prefix}{issue}-{s}"),
    }
}

/// `branches.task_prefix`, or [`DEFAULT_TASK_PREFIX`].
pub fn task_prefix(config: &Config) -> &str {
    config
        .branches
        .as_ref()
        .and_then(|b| b.task_prefix.as_deref())
        .unwrap_or(DEFAULT_TASK_PREFIX)
}

/// An issue's worktree: `<worktrees>/<repo>/<issue>`, `~` kept as given.
pub fn worktree_path(worktrees: &str, repo: &str, issue: u64) -> String {
    format!("{}/{repo}/{issue}", worktrees.trim_end_matches('/'))
}

/// The directory a repo's issue worktrees live in: `<worktrees>/<repo>`.
pub fn repo_worktrees(worktrees: &str, repo: &str) -> String {
    format!("{}/{repo}", worktrees.trim_end_matches('/'))
}

/// The directory an issue's run logs go in: `<cache>/runs/<repo>/<issue>`.
pub fn log_dir(cache: &str, repo: &str, issue: u64) -> String {
    format!("{}/runs/{repo}/{issue}", cache.trim_end_matches('/'))
}

/// A run's log file name: `<stamp>-<role>.log`, the stamp as
/// `YYYYMMDDTHHMMSS` (UTC).
pub fn log_file_name(stamp: &str, role: &str) -> String {
    format!("{stamp}-{role}.log")
}

/// The repo's name: `forge.repo`'s part after `/`, when set.
pub fn repo_name(config: &Config) -> Option<&str> {
    let full = config.forge.as_ref()?.repo.as_deref()?;
    let name = full.rsplit('/').next()?;
    (!name.is_empty()).then_some(name)
}

/// The launcher a run went through. Only `local` exists before stage 8.
pub const LOCAL: &str = "local";

/// A run record: `<worktree gitdir>/devlore/run.json`. Written by the
/// supervisor when the run starts, and again with [`RunRecord::end`] when
/// it ends.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRecord {
    pub launcher: String,
    pub issue: u64,
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    pub agent: String,
    /// The agent's process id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    /// The run's process group: the agent, everything it spawns, and the
    /// supervisor's watchdog (which leads it).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pgid: Option<u32>,
    /// The supervisor's process id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supervisor: Option<u32>,
    /// The boot the run started in (Linux: `/proc/sys/kernel/random/boot_id`;
    /// macOS: `kern.boottime`). A record from another boot names processes
    /// that are long gone, whatever now has their ids.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub boot_id: Option<String>,
    /// When the process group's leader (the watchdog) started, as
    /// `devlore_launch::process::process_info` reads it: tells the run's
    /// leader from a later process that got the same pid.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader_start: Option<String>,
    /// RFC 3339, UTC: `2026-12-20T10:15:00Z`.
    pub started: String,
    /// The log's absolute path.
    pub log: String,
    /// How the run ended; absent while it runs, and when its supervisor
    /// was killed before it could say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end: Option<RunEnd>,
}

/// How and when a run ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunEnd {
    /// RFC 3339, UTC.
    pub at: String,
    #[serde(flatten)]
    pub outcome: Outcome,
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub enum Outcome {
    /// The agent exited with `code`.
    Exited { code: i32 },
    /// The agent was killed by `signal`.
    Killed { signal: i32 },
    /// `devlore run stop` ended it.
    StoppedByUser,
    /// The agent never started.
    Failed { error: String },
}

impl Outcome {
    /// `exit status 3`, `killed by signal 9`, `stopped by user`, …
    pub fn describe(&self) -> String {
        match self {
            Outcome::Exited { code } => format!("exit status {code}"),
            Outcome::Killed { signal } => format!("killed by signal {signal}"),
            Outcome::StoppedByUser => "stopped by user".into(),
            Outcome::Failed { error } => format!("failed to start: {error}"),
        }
    }
}

impl RunRecord {
    /// `reviewer · fix-check · codex`: role, mode when there is one, agent.
    pub fn who(&self) -> String {
        let mut parts = vec![self.role.as_str()];
        if let Some(mode) = &self.mode {
            parts.push(mode);
        }
        parts.push(&self.agent);
        parts.join(" · ")
    }

    /// The record as `run.json` holds it: pretty JSON and a newline.
    pub fn to_json(&self) -> String {
        let mut text = serde_json::to_string_pretty(self).expect("records serialize");
        text.push('\n');
        text
    }

    pub fn from_json(text: &str) -> Result<Self, String> {
        serde_json::from_str(text).map_err(|e| e.to_string())
    }
}

/// The prompt a run's agent reads on stdin: the role's text as `devlore
/// role show <role>` prints it, then the run's `next` action as one line of
/// JSON, last.
pub fn prompt(role_text: &str, action_json: &str) -> String {
    format!(
        "{}\n\n---\n\nThis run's action, as `devlore next <issue> --json` prints it:\n\n{}\n",
        role_text.trim_end(),
        action_json.trim()
    )
}

/// The variable devlore reads the human's token from first
/// (`devlore_forge::auth`, `DEVLORE_TOKEN_<IDENTITY>` for `human`).
pub const HUMAN_TOKEN_VAR: &str = "DEVLORE_TOKEN_HUMAN";

/// Variables other tools read a person's forge token from. An agent never
/// inherits them, unless config names one as an identity's token
/// variable (`auth.<id>.env`).
pub const FORGE_TOKEN_VARS: &[&str] = &[
    "GH_TOKEN",
    "GITHUB_TOKEN",
    "GH_ENTERPRISE_TOKEN",
    "GITHUB_ENTERPRISE_TOKEN",
    "GITEA_TOKEN",
];

/// The variable devlore reads an identity's token from first:
/// `DEVLORE_TOKEN_<NAME>`, the name uppercased with anything but ASCII
/// letters and digits as `_` (`reviewer` → `DEVLORE_TOKEN_REVIEWER`).
/// `devlore_forge::auth::env_var` is this.
pub fn token_var(name: &str) -> String {
    let suffix: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("DEVLORE_TOKEN_{suffix}")
}

/// The prefix of every identity's (and the human's) token variable.
pub const TOKEN_VAR_PREFIX: &str = "DEVLORE_TOKEN_";

/// The identities a launched role's `devlore` commands act as, as the
/// `devlore` binary picks them: every build command acts as `agent`, and
/// `review submit`, `fixcheck submit` and `ruling submit` (the reviewer's
/// and the tie-breaker's), and `milestone review submit` (the integration
/// reviewer's), also as `reviewer`.
pub fn role_identities(role: &str) -> &'static [&'static str] {
    match role {
        "reviewer" | "tie-breaker" | "integration-reviewer" => &["agent", "reviewer"],
        _ => &["agent"],
    }
}

/// The environment variables a launched agent playing `role` must not
/// inherit:
///
/// - those that can hold the human's token (ADR 0006: agents never act as
///   the human): `DEVLORE_TOKEN_HUMAN`, the variable `human.env` names,
///   and the usual forge token variables ([`FORGE_TOKEN_VARS`]) unless an
///   identity the role uses reads it on this forge ([`identity_auth_env`]);
///   `DEVLORE_TOKEN_HUMAN` and `human.env` are removed even if an identity
///   names them too;
/// - the token variables of the identities the role doesn't use
///   ([`role_identities`]): `DEVLORE_TOKEN_<ID>` and `auth.<id>.env`, for
///   every configured identity and every `DEVLORE_TOKEN_*` among
///   `present` (the names of the variables set now), and every other
///   `auth` key's variable (one for another forge kind, say), unless an
///   identity the role uses reads the same variable on this forge.
///
/// Removing them is hardening, not a boundary: the agent runs as the same
/// OS user as devlore.
pub fn agent_env_removals(config: &Config, role: &str, present: &[String]) -> Vec<String> {
    let used = role_identities(role);
    // `auth` keys are `<id>` or `<forge kind>/<id>`. Every key's variable
    // that's an identity's is a candidate for removal.
    let auth_env = |id: &str| -> Vec<String> {
        config
            .auth
            .iter()
            .flatten()
            .filter(|(key, _)| key.rsplit('/').next() == Some(id))
            .filter_map(|(_, source)| source.env.clone())
            .filter(|v| !v.is_empty())
            .collect()
    };
    let mut keep: Vec<String> = Vec::new();
    for id in used {
        keep.push(token_var(id));
        keep.extend(identity_auth_env(config, id));
    }
    let mut candidates: Vec<String> = Vec::new();
    let mut others: Vec<String> = config
        .identities
        .iter()
        .flatten()
        .map(|(id, _)| id.clone())
        .collect();
    others.extend(
        config
            .auth
            .iter()
            .flatten()
            .filter_map(|(key, _)| key.rsplit('/').next().map(String::from)),
    );
    for id in others.iter().filter(|id| !used.contains(&id.as_str())) {
        candidates.push(token_var(id));
        candidates.extend(auth_env(id));
    }
    candidates.extend(
        present
            .iter()
            .filter(|v| v.starts_with(TOKEN_VAR_PREFIX))
            .cloned(),
    );
    // Any other `auth` variable: one the role's identities don't read on
    // this forge (`auth.github/agent.env` on a Gitea project, say).
    candidates.extend(
        config
            .auth
            .iter()
            .flatten()
            .filter_map(|(_, source)| source.env.clone())
            .filter(|v| !v.is_empty()),
    );
    candidates.extend(FORGE_TOKEN_VARS.iter().map(|v| v.to_string()));
    let mut out: Vec<String> = candidates
        .into_iter()
        .filter(|v| !keep.contains(v))
        .collect();
    out.push(HUMAN_TOKEN_VAR.to_string());
    if let Some(var) = config
        .human
        .as_ref()
        .and_then(|h| h.env.as_deref())
        .filter(|v| !v.is_empty())
    {
        out.push(var.to_string());
    }
    out.sort();
    out.dedup();
    out
}

/// The variable identity `id` reads its token from on this project's
/// forge, if config names one: `auth.<forge kind>/<id>.env`, else
/// `auth.<id>.env`, as `devlore_forge::auth::TokenRequest::from_config`
/// looks it up. Without `forge.kind`, only `auth.<id>`.
pub fn identity_auth_env(config: &Config, id: &str) -> Option<String> {
    let auth = config.auth.as_ref()?;
    let kind = config.forge.as_ref().and_then(|f| f.kind);
    kind.and_then(|k| auth.get(&format!("{}/{id}", k.as_str())))
        .or_else(|| auth.get(id))
        .and_then(|source| source.env.clone())
        .filter(|v| !v.is_empty())
}

/// The variable every launched agent's environment carries, set by its
/// supervisor: `<issue>:<role>` ([`launched_run_value`]). Commands that
/// record a human's decision refuse while it is set.
pub const LAUNCHED_RUN_VAR: &str = "DEVLORE_RUN";

/// What those commands say when they refuse in a launched run.
pub const LAUNCHED_RUN_REFUSAL: &str =
    "human decisions can't be recorded from a launched agent run; ask the human";

/// [`LAUNCHED_RUN_VAR`]'s value for a run: `42:reviewer`.
pub fn launched_run_value(issue: u64, role: &str) -> String {
    format!("{issue}:{role}")
}

/// Whether a process whose session id is `session` belongs to a launched
/// run: each run's supervisor starts its own session, so its pid is the
/// session id of the agent and of everything the agent starts (unless it
/// starts a session of its own). `live_supervisors` are the supervisor pids
/// of the live runs' records. An unknown session is no run's.
pub fn in_launched_session(session: Option<u32>, live_supervisors: &[u32]) -> bool {
    session.is_some_and(|sid| live_supervisors.contains(&sid))
}

/// Whether a process belongs to a launched run, by its session id
/// ([`in_launched_session`]) or its ancestors (`ancestors`, parent first):
/// one of them is a live run's supervisor. The ancestors catch an agent
/// that started a session of its own but is still the supervisor's
/// descendant.
pub fn launched_by(session: Option<u32>, ancestors: &[u32], live_supervisors: &[u32]) -> bool {
    in_launched_session(session, live_supervisors)
        || ancestors.iter().any(|pid| live_supervisors.contains(pid))
}

/// Whether a command line (its arguments, the program first) is a run's
/// supervisor: `devlore run supervise`, not its watchdog
/// (`devlore run supervise --watchdog`). With no record to read (no
/// `paths.worktrees` in the config the process sees, say), that's how a
/// command tells a supervisor leads its session or is its ancestor.
pub fn is_supervisor_command(args: &[String]) -> bool {
    args.len() >= 3 && args.ends_with(&["run".to_string(), "supervise".to_string()])
}

/// How long ago something happened, for `run status`'s STARTED column:
/// `12s ago`, `4m ago`, `1h ago`, `3d ago`.
pub fn ago_short(seconds: i64) -> String {
    let s = seconds.max(0);
    match s {
        0..60 => format!("{s}s ago"),
        60..3600 => format!("{}m ago", s / 60),
        3600..172_800 => format!("{}h ago", s / 3600),
        _ => format!("{}d ago", s / 86_400),
    }
}

/// How long ago something happened, in a sentence: `12 sec ago`,
/// `4 min ago`, `1 hour ago`, `3 days ago`.
pub fn ago_long(seconds: i64) -> String {
    let s = seconds.max(0);
    let plural =
        |n: i64, one: &str, many: &str| format!("{n} {} ago", if n == 1 { one } else { many });
    match s {
        0..60 => format!("{s} sec ago"),
        60..3600 => format!("{} min ago", s / 60),
        3600..172_800 => plural(s / 3600, "hour", "hours"),
        _ => plural(s / 86_400, "day", "days"),
    }
}

/// Which backend `doctor` reports a `launcher` or `presence` setting picks,
/// and why (README, "Launchers and presence").
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picked {
    /// `local`, `orca` or `none`.
    pub name: &'static str,
    /// Why, e.g. `orca CLI not on PATH`.
    pub reason: String,
    /// The pick can't work with this binary (`orca` set explicitly).
    pub unusable: bool,
}

/// The launcher `setting` (`None` reads as `auto`) picks, given whether the
/// `orca` CLI is on `PATH`. `auto` picks Orca only when its CLI is there,
/// and this binary has no Orca launcher yet, so it is `local` either way.
pub fn pick_launcher(
    setting: Option<crate::config::model::Launcher>,
    orca_on_path: bool,
) -> Picked {
    use crate::config::model::Launcher;
    match setting.unwrap_or(Launcher::Auto) {
        Launcher::Local => Picked {
            name: "local",
            reason: "launcher: local".into(),
            unusable: false,
        },
        Launcher::Orca => Picked {
            name: "orca",
            reason: "launcher: orca, which this devlore can't drive yet: set `launcher: local` \
                     or `auto`"
                .into(),
            unusable: true,
        },
        Launcher::Auto if orca_on_path => Picked {
            name: "local",
            reason: "orca CLI found, but this devlore has no orca launcher yet".into(),
            unusable: false,
        },
        Launcher::Auto => Picked {
            name: "local",
            reason: "orca CLI not on PATH".into(),
            unusable: false,
        },
    }
}

/// The presence backend `setting` (`None` reads as `auto`) picks, as
/// [`pick_launcher`] does.
pub fn pick_presence(
    setting: Option<crate::config::model::Presence>,
    orca_on_path: bool,
) -> Picked {
    use crate::config::model::Presence;
    match setting.unwrap_or(Presence::Auto) {
        Presence::None => Picked {
            name: "none",
            reason: "presence: none".into(),
            unusable: false,
        },
        Presence::Orca => Picked {
            name: "orca",
            reason: "presence: orca, which this devlore can't drive yet: set `presence: none` \
                     or `auto`"
                .into(),
            unusable: true,
        },
        Presence::Auto if orca_on_path => Picked {
            name: "none",
            reason: "orca CLI found, but this devlore has no orca presence yet".into(),
            unusable: false,
        },
        Presence::Auto => Picked {
            name: "none",
            reason: "orca CLI not on PATH".into(),
            unusable: false,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_live_supervisor_among_the_ancestors_or_as_the_session_is_a_launched_run() {
        let live = [4100, 5200];
        // The session is a live run's supervisor.
        assert!(launched_by(Some(4100), &[77, 1], &live));
        // A session of its own, but a supervisor's descendant.
        assert!(launched_by(Some(9000), &[9001, 5200, 300], &live));
        assert!(launched_by(None, &[5200], &live));
        // Neither: not a run's, nor with no live runs at all.
        assert!(!launched_by(Some(9000), &[9001, 300], &live));
        assert!(!launched_by(None, &[], &live));
        assert!(!launched_by(Some(4100), &[5200], &[]));
    }

    #[test]
    fn a_supervisors_command_line_is_recognized_but_not_its_watchdogs() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert!(is_supervisor_command(&args(&[
            "/bin/devlore",
            "run",
            "supervise"
        ])));
        // `ps` on macOS splits a path with spaces.
        assert!(is_supervisor_command(&args(&[
            "/My",
            "Apps/devlore",
            "run",
            "supervise"
        ])));
        assert!(!is_supervisor_command(&args(&[
            "/bin/devlore",
            "run",
            "supervise",
            "--watchdog"
        ])));
        assert!(!is_supervisor_command(&args(&["run", "supervise"])));
        assert!(!is_supervisor_command(&args(&[
            "/bin/devlore",
            "run",
            "status"
        ])));
        assert!(!is_supervisor_command(&[]));
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Export campaign"), "export-campaign");
        assert_eq!(
            slug("  Fix: the `run` lock (again)! "),
            "fix-the-run-lock-again"
        );
        assert_eq!(slug("Ünïcode only"), "n-code-only");
        assert_eq!(slug("!!!"), "");
        let long = slug("a very long title that goes on and on and on past the limit");
        assert!(long.len() <= SLUG_MAX, "{long}");
        assert!(!long.ends_with('-'), "{long}");
        assert_eq!(task_branch("task/", 7, "???"), "task/7");
    }

    #[test]
    fn record_round_trips_and_omits_what_is_unset() {
        let mut r = RunRecord {
            launcher: LOCAL.into(),
            issue: 42,
            role: "reviewer".into(),
            mode: Some("fix-check".into()),
            agent: "codex".into(),
            pid: Some(48211),
            pgid: Some(48210),
            supervisor: Some(48209),
            boot_id: Some("b".into()),
            leader_start: Some("123".into()),
            started: "2026-12-20T10:15:00Z".into(),
            log: "/l.log".into(),
            end: None,
        };
        let json = r.to_json();
        assert!(!json.contains("\"end\""), "{json}");
        assert_eq!(RunRecord::from_json(&json).unwrap(), r);
        r.end = Some(RunEnd {
            at: "2026-12-20T10:20:00Z".into(),
            outcome: Outcome::Exited { code: 3 },
        });
        let json = r.to_json();
        assert!(json.contains("\"outcome\": \"exited\""), "{json}");
        assert_eq!(RunRecord::from_json(&json).unwrap(), r);
        assert_eq!(r.who(), "reviewer · fix-check · codex");
        assert_eq!(
            Outcome::StoppedByUser.describe(),
            "stopped by user".to_string()
        );
    }

    #[test]
    fn prompt_ends_with_the_action() {
        let p = prompt("# Reviewer\n\nReview.\n\n", "{\"action\": \"run-role\"}\n");
        assert!(p.starts_with("# Reviewer\n\nReview.\n\n---\n"), "{p}");
        assert!(p.ends_with("\n\n{\"action\": \"run-role\"}\n"), "{p}");
    }

    #[test]
    fn a_session_led_by_a_live_runs_supervisor_is_a_launched_run() {
        assert_eq!(launched_run_value(42, "reviewer"), "42:reviewer");
        assert!(in_launched_session(Some(4810), &[4700, 4810]));
        // The human's shell leads its own session: no supervisor's pid.
        assert!(!in_launched_session(Some(1234), &[4700, 4810]));
        assert!(!in_launched_session(Some(4810), &[]));
        // getsid failed: nothing to match.
        assert!(!in_launched_session(None, &[4810]));
    }

    #[test]
    fn ages() {
        assert_eq!(ago_short(5), "5s ago");
        assert_eq!(ago_short(240), "4m ago");
        assert_eq!(ago_short(3700), "1h ago");
        assert_eq!(ago_short(3 * 86_400), "3d ago");
        assert_eq!(ago_long(240), "4 min ago");
        assert_eq!(ago_long(3600), "1 hour ago");
        assert_eq!(ago_long(7300), "2 hours ago");
        assert_eq!(ago_long(-3), "0 sec ago");
    }
}
