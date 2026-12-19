//! `devlore doctor` (issue #13; distribution.md): checks everything at
//! once and says what to fix. It never writes.
//!
//! | Row | Checks |
//! | --- | --- |
//! | Binary | this binary against the project's `devlore:` range |
//! | Config | every layer resolves; the default branch's shared config exists and names identities |
//! | Stubs | the project's stub set against the binary's |
//! | Tokens | each identity's token (and the human's) is found and signs in as its account |
//! | Forge | labels, the assets branch, Gitea's issue dependencies |
//! | Protection | the forge's protection against the merge rules (needs the human's admin token) |
//! | Agents | each launched role's agent command is on `PATH` |
//! | Launcher, Presence | which backend `auto` picks, and why |
//! | Events | devlore markers on open issues (and their PRs) that don't count, and why |
//!
//! Tokens are never printed, in part or whole: a row names only where a
//! token came from (`keychain`, `env DEVLORE_TOKEN_AGENT`, ...).
//!
//! Exit status: 1 when any check fails (`✗`); 0 when everything passes,
//! warnings (`!`) included.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use devlore_core::config::Config;
use devlore_core::config::model::Via;
use devlore_core::install;
use devlore_core::run::{OrcaState, pick_launcher, pick_presence};
use devlore_forge::{Forge, IssueQuery, IssueState};

use crate::build_cmd::{self, PolicyFn};
use crate::content::Source;
use crate::forge_cmd::{self, PatternDrift};
use crate::init_cmd;
use crate::report::{Mark, Report};
use crate::{Failure, Output};

/// One identity's (or the human's) token, as main found it.
pub struct TokenCheck<'a> {
    /// `agent`, `reviewer`, ... or `human`.
    pub name: String,
    /// Where the token came from (`keychain`), never the token.
    pub source: Option<String>,
    /// A handle signed in with it, or why there is none.
    pub forge: Result<Box<dyn Forge + 'a>, String>,
}

/// Everything `doctor` reads.
pub struct DoctorInput<'a> {
    /// This binary's version.
    pub version: &'a str,
    /// The project root.
    pub root: &'a Path,
    /// Bundled content (the stub set).
    pub content: &'a Source,
    /// The resolved config, or the error resolving it.
    pub config: Result<Config, String>,
    /// Identities first, then the human.
    pub tokens: Vec<TokenCheck<'a>>,
    /// Resolves the default branch's shared config.
    pub policy: PolicyFn<'a>,
    /// Whether a program is on `PATH`.
    pub on_path: &'a dyn Fn(&str) -> bool,
    /// Whether the `orca` CLI is on `PATH` and its app answers.
    pub orca: OrcaState,
    /// The last presence call that failed, as `presence` recorded it
    /// (`crate::presence::last_failure`), if any.
    pub presence_failure: Option<String>,
}

/// `devlore doctor`.
pub fn doctor(input: DoctorInput<'_>) -> Result<Output, Failure> {
    let mut r = Report::new();
    let config = input.config.as_ref().ok();

    // Binary.
    r.row("Binary", &[binary_item(input.version, config)]);

    // Config.
    let mut config_items = Vec::new();
    match &input.config {
        Ok(_) => config_items.push((Mark::Pass, "all layers valid".to_string())),
        Err(e) => config_items.push((
            Mark::Fail,
            e.lines().next().unwrap_or("invalid").to_string(),
        )),
    }
    let agent = input
        .tokens
        .iter()
        .find(|t| t.name == crate::spec_cmd::AGENT)
        .and_then(|t| t.forge.as_ref().ok())
        .map(|f| f.as_ref());
    let human = input
        .tokens
        .iter()
        .find(|t| t.name == devlore_forge::auth::HUMAN)
        .and_then(|t| t.forge.as_ref().ok())
        .map(|f| f.as_ref());
    // The default branch's shared config: what every policy check reads.
    let mut policy: Option<Config> = None;
    let mut default_branch = None;
    if let (Some(config), Some(agent)) = (config, agent) {
        match agent.repo_info() {
            Ok(info) => {
                default_branch = Some(info.default_branch.clone());
                match agent.file_get(
                    &info.default_branch,
                    devlore_core::build::merge::CONFIG_PATH,
                ) {
                    Ok(Some(text)) => {
                        match (input.policy)(agent, &info.default_branch, Some(&text)) {
                            Ok(p) => {
                                if p.identities.as_ref().is_none_or(|i| i.is_empty()) {
                                    config_items.push((
                                    Mark::Warn,
                                    format!(
                                        "{}'s .devlore/config.yaml has no identities: every agent \
                                         event is ignored until it does",
                                        info.default_branch
                                    ),
                                ));
                                }
                                policy = Some(p);
                            }
                            Err(f) => config_items.push((
                                Mark::Fail,
                                format!(
                                    "{}'s .devlore/config.yaml: {}",
                                    info.default_branch,
                                    failure_text(&f)
                                ),
                            )),
                        }
                    }
                    Ok(None) => {
                        config_items.push((
                            Mark::Warn,
                            format!(
                                "{} has no .devlore/config.yaml yet: merge rules come from \
                                 devlore's defaults until it's merged",
                                info.default_branch
                            ),
                        ));
                        policy = Some(config.clone());
                    }
                    Err(e) => config_items.push((Mark::Fail, format!("reading policy: {e}"))),
                }
            }
            Err(e) => config_items.push((Mark::Fail, format!("reading the repository: {e}"))),
        }
    }
    r.row("Config", &config_items);

    // Stubs.
    r.row("Stubs", &[stubs_item(input.root, input.content)]);

    // Tokens.
    let token_items: Vec<(Mark, String)> = if input.tokens.is_empty() {
        vec![(
            Mark::Fail,
            "no identities (identities.*) and no `human` to check".to_string(),
        )]
    } else {
        input
            .tokens
            .iter()
            .map(|t| match (&t.forge, &t.source) {
                (Ok(_), Some(source)) => (Mark::Pass, format!("{} ({source})", t.name)),
                (Ok(_), None) => (Mark::Pass, t.name.clone()),
                (Err(why), _) => (Mark::Fail, format!("{}: {why}", t.name)),
            })
            .collect()
    };
    r.row("Tokens", &token_items);

    // Forge.
    let checked = policy.as_ref().or(config);
    match (agent, checked) {
        (Some(agent), Some(cfg)) => r.row("Forge", &forge_items(agent, cfg)),
        _ => r.row(
            "Forge",
            &[(Mark::Skip, "not checked: no agent token".into())],
        ),
    }

    // Protection.
    match (checked, human.or(agent)) {
        (Some(cfg), Some(forge)) => {
            let humans = forge_cmd::humans(config.unwrap_or(cfg), &[]);
            protection_rows(&mut r, forge, cfg, &humans, human.is_some())
        }
        _ => r.row(
            "Protection",
            &[(Mark::Skip, "not checked: no token to read it with".into())],
        ),
    }

    // Agents.
    match config {
        Some(c) => r.row("Agents", &agent_items(c, input.on_path)),
        None => r.row(
            "Agents",
            &[(Mark::Skip, "not checked: config is invalid".into())],
        ),
    }

    // Launcher and presence.
    let launcher = pick_launcher(config.and_then(|c| c.launcher), input.orca);
    let presence = pick_presence(config.and_then(|c| c.presence), input.orca);
    for (label, picked) in [("Launcher", launcher), ("Presence", presence)] {
        if picked.unusable {
            r.row(
                label,
                &[(Mark::Fail, format!("{}: {}", picked.name, picked.reason))],
            );
        } else {
            r.plain(label, &format!("{:<5}  ({})", picked.name, picked.reason));
        }
        // Presence is fire-and-forget: a failure never failed a command,
        // so doctor is where it shows.
        if label == "Presence"
            && let Some(failure) = &input.presence_failure
        {
            r.row(
                "",
                &[(Mark::Warn, format!("last presence call failed: {failure}"))],
            );
        }
    }

    // Events.
    match (agent, config) {
        (Some(agent), Some(cfg)) => r.row("Events", &event_items(agent, cfg, input.policy)),
        _ => r.row(
            "Events",
            &[(Mark::Skip, "not checked: no agent token".into())],
        ),
    }
    let _ = default_branch;

    let failed = r.failed() > 0;
    Ok(Output {
        stdout: r.render(),
        stderr: String::new(),
        success: !failed,
    })
}

fn failure_text(f: &Failure) -> String {
    match f {
        Failure::Message(m) => m.clone(),
        Failure::Rendered(t) => t.lines().next().unwrap_or_default().to_string(),
        Failure::Silent => "failed".into(),
    }
}

fn binary_item(version: &str, config: Option<&Config>) -> (Mark, String) {
    let Some(range) = config.and_then(|c| c.devlore.clone()) else {
        return (
            Mark::Pass,
            format!("{version} (the project sets no `devlore:` range)"),
        );
    };
    match install::version_satisfies(version, &range) {
        Ok(true) => (
            Mark::Pass,
            format!("{version} satisfies {range} (.devlore/config.yaml)"),
        ),
        Ok(false) => (
            Mark::Fail,
            format!(
                "{version} doesn't satisfy {range} (.devlore/config.yaml): update devlore \
                 (`devlore self update`, or the install script)"
            ),
        ),
        Err(e) => (Mark::Fail, format!("devlore: {e} (.devlore/config.yaml)")),
    }
}

fn stubs_item(root: &Path, content: &Source) -> (Mark, String) {
    let binary = match init_cmd::stub_set(content) {
        Ok(s) => s.version,
        Err(f) => return (Mark::Fail, failure_text(&f)),
    };
    match init_cmd::project_stub_version(root) {
        None => (
            Mark::Warn,
            "no devlore skill stubs in .agents/skills: run `devlore init`".into(),
        ),
        Some(v) if v < binary => (
            Mark::Warn,
            format!("stub set v{binary} available, project has v{v}: run `devlore init --refresh`"),
        ),
        Some(v) => (Mark::Pass, format!("stub set v{v}")),
    }
}

fn forge_items(agent: &dyn Forge, config: &Config) -> Vec<(Mark, String)> {
    let mut items = Vec::new();
    let want = forge_cmd::devlore_labels(config);
    items.push(match agent.labels() {
        Ok(have) => {
            let off: Vec<&str> = want
                .iter()
                .filter(|w| !have.contains(w))
                .map(|w| w.name.as_str())
                .collect();
            if off.is_empty() {
                (Mark::Pass, "labels".to_string())
            } else {
                (
                    Mark::Fail,
                    format!(
                        "{} label(s) missing or different ({}): run `devlore forge setup`",
                        off.len(),
                        off.join(", ")
                    ),
                )
            }
        }
        Err(e) => (Mark::Fail, format!("labels: {e}")),
    });
    let branch = forge_cmd::assets_branch(config);
    items.push(match agent.branch_get(&branch) {
        Ok(Some(_)) => (Mark::Pass, format!("assets branch {branch}")),
        Ok(None) => (
            Mark::Fail,
            format!("assets branch {branch} is missing: run `devlore forge setup`"),
        ),
        Err(e) => (Mark::Fail, format!("assets branch {branch}: {e}")),
    });
    match agent.repo_info() {
        Ok(info) if info.issue_dependencies == Some(false) => {
            items.push(forge_cmd::dependencies_item(Some(false)))
        }
        Ok(_) => {}
        Err(e) => items.push((Mark::Fail, format!("repository settings: {e}"))),
    }
    items
}

fn protection_rows(
    r: &mut Report,
    forge: &dyn Forge,
    config: &Config,
    humans: &[String],
    as_human: bool,
) {
    if humans.is_empty() {
        r.row(
            "Protection",
            &[(
                Mark::Skip,
                "not checked: set human.user to compare protection with the merge rules".into(),
            )],
        );
        return;
    }
    let drift = match forge_cmd::protection_drift(forge, config, humans) {
        Ok(d) => d,
        Err(why) => {
            r.row("Protection", &[(Mark::Warn, why)]);
            return;
        }
    };
    let mut items = Vec::new();
    for PatternDrift {
        pattern,
        drift: result,
        notes,
    } in drift
    {
        let noted = !notes.is_empty();
        for note in notes {
            items.push((Mark::Warn, format!("{pattern}: {note}")));
        }
        match result {
            Ok(d) if d.is_empty() && noted => {}
            Ok(d) if d.is_empty() => items.push((Mark::Pass, pattern)),
            Ok(d) => items.push((
                Mark::Warn,
                format!("{pattern}: {}. Run `devlore forge protect`", d.join("; ")),
            )),
            Err(_) if !as_human => items.push((
                Mark::Skip,
                format!(
                    "{pattern}: not checked: reading protection needs the human's token (set \
                     human.user, then `devlore auth set human`)"
                ),
            )),
            Err(e) => items.push((Mark::Warn, format!("{pattern}: {e}"))),
        }
    }
    if items.is_empty() {
        items.push((Mark::Skip, "merge.rules has no rule to protect".into()));
    }
    r.row("Protection", &items);
}

/// Each agent a launched role uses, and whether its command is on `PATH`.
fn agent_items(config: &Config, on_path: &dyn Fn(&str) -> bool) -> Vec<(Mark, String)> {
    // agent id → the first role that uses it.
    let mut used: BTreeMap<String, String> = BTreeMap::new();
    for (role, r) in config.roles.iter().flat_map(|r| r.iter()) {
        let launched = r.via != Some(Via::Subagent);
        if let Some(agent) = r.agent.as_ref().filter(|a| !a.is_empty())
            && launched
        {
            used.entry(agent.clone()).or_insert_with(|| role.clone());
        }
    }
    if used.is_empty() {
        return vec![(
            Mark::Skip,
            "no role names an agent (roles.<role>.agent)".to_string(),
        )];
    }
    used.into_iter()
        .map(|(agent, role)| {
            let command = config
                .agents
                .as_ref()
                .and_then(|a| a.get(&agent))
                .and_then(|a| a.command.clone());
            let Some(command) = command.filter(|c| !c.trim().is_empty()) else {
                return (
                    Mark::Fail,
                    format!("{agent}: no agents.{agent}.command (roles.{role}.agent)"),
                );
            };
            let program = shell_words::split(&command)
                .ok()
                .and_then(|w| w.into_iter().next())
                .unwrap_or_default();
            if on_path(&program) {
                (Mark::Pass, format!("{agent} ({command})"))
            } else {
                (
                    Mark::Fail,
                    format!("{agent}: `{program}` not on PATH (roles.{role}.agent)"),
                )
            }
        })
        .collect()
}

/// Markers on open issues (and their PRs) that don't count.
fn event_items(agent: &dyn Forge, config: &Config, policy: PolicyFn<'_>) -> Vec<(Mark, String)> {
    let issues = match agent.issue_list(&IssueQuery {
        state: Some(IssueState::Open),
        ..IssueQuery::default()
    }) {
        Ok(list) => list,
        Err(e) => return vec![(Mark::Fail, format!("listing open issues: {e}"))],
    };
    let mut items = Vec::new();
    for issue in &issues {
        let g = match build_cmd::gather(agent, config, policy, issue.number) {
            Ok(g) => g,
            Err(f) => {
                items.push((
                    Mark::Warn,
                    format!("#{}: not checked: {}", issue.number, failure_text(&f)),
                ));
                continue;
            }
        };
        let mut seen = BTreeSet::new();
        for ig in g.spec.ignored.iter().chain(&g.build.ignored) {
            if ig.comment_id != 0 && !seen.insert(ig.comment_id) {
                continue;
            }
            let kind = ig
                .kind
                .as_deref()
                .map(|k| format!(" ({k})"))
                .unwrap_or_default();
            items.push((
                Mark::Warn,
                format!(
                    "#{}: comment {}{kind} from {}: {}; ignored",
                    issue.number, ig.comment_id, ig.author, ig.reason
                ),
            ));
        }
    }
    if items.is_empty() {
        items.push((
            Mark::Pass,
            format!(
                "no ignored events on {} open issue{}",
                issues.len(),
                if issues.len() == 1 { "" } else { "s" }
            ),
        ));
    }
    items
}
