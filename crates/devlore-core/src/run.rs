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

/// The environment variables a launched agent must not inherit, because
/// they can hold the human's token (ADR 0006: agents never act as the
/// human): `DEVLORE_TOKEN_HUMAN`, the variable `human.env` names, and the
/// usual forge token variables ([`FORGE_TOKEN_VARS`]) unless an identity's
/// `auth.<id>.env` names it. `human.env` is removed even if an identity
/// names it too.
pub fn agent_env_removals(config: &Config) -> Vec<String> {
    let identity_vars: Vec<&str> = config
        .auth
        .iter()
        .flatten()
        .filter_map(|(_, source)| source.env.as_deref())
        .collect();
    let mut out = vec![HUMAN_TOKEN_VAR.to_string()];
    if let Some(var) = config
        .human
        .as_ref()
        .and_then(|h| h.env.as_deref())
        .filter(|v| !v.is_empty())
    {
        out.push(var.to_string());
    }
    for var in FORGE_TOKEN_VARS {
        if !identity_vars.contains(var) {
            out.push((*var).to_string());
        }
    }
    out.sort();
    out.dedup();
    out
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

#[cfg(test)]
mod tests {
    use super::*;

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
