//! `devlore forge setup` and `devlore forge protect` (issue #13;
//! distribution.md, "Setting up the forge"; forge.md, "Native protection
//! as a backstop").
//!
//! `forge setup` is idempotent, and safe to run again after an upgrade or
//! an interrupted run:
//!
//! 1. creates or updates the `devlore/` labels (colors and descriptions
//!    from `labels.*`, else devlore's);
//! 2. creates the assets branch (`assets.branch`) as an orphan branch with
//!    a README, when it's missing. Gitea's API can't make a commit without
//!    a parent, so there it is pushed with git from this checkout (`git
//!    commit-tree` on a new tree, then `git push origin`), with the
//!    human's own git credentials;
//! 3. checks every identity's token (`whoami`) and its permission on the
//!    repository: write is required, admin is a warning (an admin agent
//!    could change branch protection);
//! 4. on Gitea, checks that issue dependencies are enabled;
//! 5. with `--protect`, does what `forge protect` does.
//!
//! It never creates accounts or tokens.
//!
//! `forge protect` writes protection matching the merge rules
//! (`devlore_core::protect`), as the human (protection needs repository
//! admin rights, which no identity should have). It **only tightens**:
//! what the forge has is read first and merged with what config asks for;
//! a stricter setting is kept, and a change that would loosen something
//! is skipped and reported.
//!
//! Policy (labels, assets branch, identities, merge rules) is read from the
//! default branch's `.devlore/config.yaml` on the forge, like every policy
//! check (ADR 0020); the worktree's config is used only when that branch
//! has none yet.

use std::collections::BTreeSet;

use devlore_core::build::stage::Stage;
use devlore_core::config::Config;
use devlore_core::protect::{self, Allow, BranchProtection, Desired};
use devlore_core::spec::reduce::State;
use devlore_forge::{BranchStart, Forge, ForgeError, LabelSpec, Permission, ProtectionSupport};

use crate::build_cmd::{self, PolicyFn};
use crate::report::{Mark, Report};
use crate::{Failure, Output, spec_cmd};

/// The default assets branch (ADR 0010).
pub const DEFAULT_ASSETS: &str = "devlore-assets";

/// What the assets branch's README says.
pub const ASSETS_README: &str = "\
# devlore assets

Screenshots, mockups and QA media for this repository's issues and pull
requests, written by devlore (ADR 0010). Files live at
`issues/<n>/<role>/<name>`.

This branch shares no history with the code and is never merged. devlore
only adds to it.
";

/// Makes an orphan branch some other way, for a forge whose API can't
/// (Gitea): `(branch, files, message)`.
pub type OrphanFallback<'a> = &'a dyn Fn(&str, &[(String, Vec<u8>)], &str) -> Result<(), String>;

/// Every label devlore uses, as config colors them.
pub fn devlore_labels(config: &Config) -> Vec<LabelSpec> {
    State::ALL
        .iter()
        .map(|s| spec_cmd::label_spec(config, *s))
        .chain(
            Stage::ALL
                .iter()
                .map(|s| build_cmd::stage_label_spec(config, *s)),
        )
        .collect()
}

/// The assets branch config names.
pub fn assets_branch(config: &Config) -> String {
    config
        .assets
        .as_ref()
        .and_then(|a| a.branch.clone())
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| DEFAULT_ASSETS.to_string())
}

/// The policy config: the default branch's shared file, or the worktree's
/// when that branch has none (with a warning).
pub fn read_policy(
    forge: &dyn Forge,
    worktree: &Config,
    policy: PolicyFn<'_>,
    branch: &str,
) -> Result<(Config, Option<String>), Failure> {
    let text = forge
        .file_get(branch, devlore_core::build::merge::CONFIG_PATH)
        .map_err(spec_cmd::forge_err)?;
    match text {
        Some(text) => Ok((policy(forge, branch, Some(&text))?, None)),
        None => Ok((
            worktree.clone(),
            Some(format!(
                "{branch} has no {}: using this worktree's config until it's merged",
                devlore_core::build::merge::CONFIG_PATH
            )),
        )),
    }
}

/// Every identity's login, by identity name.
fn identity_logins(config: &Config) -> Vec<(String, Option<String>)> {
    config
        .identities
        .iter()
        .flat_map(|ids| ids.iter())
        .map(|(name, id)| (name.clone(), id.user.clone()))
        .collect()
}

/// An identity's handle on the forge, or why there is none.
pub type Handle = Result<Box<dyn Forge>, String>;

/// A protected pattern and how it differs from config (empty: it
/// matches), or why it couldn't be read.
pub type PatternDrift = (String, Result<Vec<String>, String>);

/// What `forge setup` needs.
pub struct Setup<'a> {
    /// The agent identity's handle: labels, branches, settings.
    pub agent: &'a dyn Forge,
    /// Each identity's handle, or why there is none (no token, wrong
    /// account).
    pub identities: Vec<(String, Handle)>,
    /// The human's handle, for `--protect`.
    pub human: Option<Handle>,
    /// The human accounts protection allows (`human.user`, `--human`).
    pub humans: Vec<String>,
    /// How to make an orphan branch when the forge's API can't.
    pub orphan: OrphanFallback<'a>,
}

fn err(e: ForgeError) -> String {
    e.to_string()
}

/// `devlore forge setup [--protect]`.
pub fn setup(
    s: &Setup<'_>,
    worktree: &Config,
    policy: PolicyFn<'_>,
    with_protect: bool,
) -> Result<Output, Failure> {
    let mut report = Report::new();
    let info = s.agent.repo_info().map_err(spec_cmd::forge_err)?;
    let (config, policy_note) = read_policy(s.agent, worktree, policy, &info.default_branch)?;
    if let Some(note) = &policy_note {
        report.row("Config", &[(Mark::Warn, note.clone())]);
    }

    // 1. Labels.
    let labels = devlore_labels(&config);
    let item = match s.agent.labels_ensure(&labels) {
        Ok(done) if done.is_unchanged() => {
            (Mark::Pass, format!("{} labels up to date", labels.len()))
        }
        Ok(done) => {
            let mut parts = Vec::new();
            if !done.created.is_empty() {
                parts.push(format!("{} created", done.created.len()));
            }
            if !done.updated.is_empty() {
                parts.push(format!(
                    "{} updated ({})",
                    done.updated.len(),
                    done.updated.join(", ")
                ));
            }
            (Mark::Pass, format!("labels: {}", parts.join(", ")))
        }
        Err(e) => (Mark::Fail, format!("labels: {}", err(e))),
    };
    report.row("Labels", &[item]);

    // 2. The assets branch.
    let branch = assets_branch(&config);
    report.row("Assets", &[assets(s, &branch)]);

    // 3. Identities.
    report.row("Identities", &identity_items(s, &config));

    // 4. Gitea's issue dependencies.
    report.row("Forge", &[dependencies_item(info.issue_dependencies)]);

    // 5. Protection.
    if with_protect {
        match &s.human {
            Some(Ok(human)) => protect_rows(
                &mut report,
                human.as_ref(),
                &config,
                &humans(worktree, &s.humans),
            ),
            Some(Err(why)) => report.row("Protection", &[(Mark::Fail, why.clone())]),
            None => report.row(
                "Protection",
                &[(
                    Mark::Fail,
                    "no human account to apply it as: set human.user".into(),
                )],
            ),
        }
    } else {
        report.row(
            "Protection",
            &[(
                Mark::Skip,
                "not applied: run `devlore forge protect` (or `forge setup --protect`)".into(),
            )],
        );
    }
    let failed = report.failed() > 0;
    Ok(Output {
        stdout: report.render(),
        stderr: String::new(),
        success: !failed,
    })
}

/// Creates the assets branch when it's missing.
fn assets(s: &Setup<'_>, branch: &str) -> (Mark, String) {
    match s.agent.branch_get(branch) {
        Ok(Some(_)) => return (Mark::Pass, format!("assets branch {branch}")),
        Ok(None) => {}
        Err(e) => return (Mark::Fail, format!("assets branch {branch}: {}", err(e))),
    }
    let files = vec![("README.md".to_string(), ASSETS_README.as_bytes().to_vec())];
    let message = "Start the devlore assets branch";
    let start = BranchStart::Orphan {
        files: files.clone(),
        message: message.into(),
    };
    match s.agent.branch_create(branch, &start) {
        Ok(_) => (Mark::Pass, format!("assets branch {branch} created")),
        Err(ForgeError::Unsupported { .. }) => match (s.orphan)(branch, &files, message) {
            Ok(()) => (
                Mark::Pass,
                format!("assets branch {branch} created (git push)"),
            ),
            Err(why) => (Mark::Fail, format!("assets branch {branch}: {why}")),
        },
        Err(e) => (Mark::Fail, format!("assets branch {branch}: {}", err(e))),
    }
}

fn identity_items(s: &Setup<'_>, config: &Config) -> Vec<(Mark, String)> {
    let logins = identity_logins(config);
    if logins.is_empty() {
        return vec![(
            Mark::Fail,
            "no identities in .devlore/config.yaml: devlore ignores every agent event without \
             them"
                .into(),
        )];
    }
    let mut items = Vec::new();
    for (name, handle) in &s.identities {
        let forge = match handle {
            Ok(f) => f,
            Err(why) => {
                items.push((Mark::Fail, format!("{name}: {why}")));
                continue;
            }
        };
        let login = match forge.whoami() {
            Ok(u) => u.login,
            Err(e) => {
                items.push((Mark::Fail, format!("{name}: {}", err(e))));
                continue;
            }
        };
        items.push(match forge.permission(&login) {
            Ok(Permission::Write) => (Mark::Pass, format!("{name} ({login}, write)")),
            Ok(Permission::Admin) => (
                Mark::Warn,
                format!(
                    "{name} ({login}) is a repository admin: it could change branch protection; \
                     make it a write collaborator"
                ),
            ),
            Ok(p) => (
                Mark::Fail,
                format!("{name} ({login}) has {p} access: it needs write"),
            ),
            Err(e) => (Mark::Fail, format!("{name} ({login}): {}", err(e))),
        });
    }
    items
}

/// The issue dependencies item: only Gitea can have them off.
pub fn dependencies_item(enabled: Option<bool>) -> (Mark, String) {
    match enabled {
        Some(false) => (
            Mark::Fail,
            "issue dependencies are disabled: Settings › Repository › Enable issue dependencies"
                .into(),
        ),
        _ => (Mark::Pass, "issue dependencies".into()),
    }
}

/// The human accounts protection allows: `human.user` (a personal key,
/// so from the worktree's config, never a branch's) and every `--human`.
pub fn humans(config: &Config, extra: &[String]) -> Vec<String> {
    config
        .human
        .as_ref()
        .and_then(|h| h.user.clone())
        .into_iter()
        .chain(extra.iter().cloned())
        .filter(|h| !h.trim().is_empty())
        .collect()
}

/// The merge rules' protection, fitted to `support`.
pub fn fitted(
    config: &Config,
    humans: &[String],
    support: &ProtectionSupport,
) -> Result<Desired, String> {
    let mut d = protect::desired(config, humans).map_err(|e| e.to_string())?;
    d.rules = d.rules.into_iter().map(|r| r.fit(support)).collect();
    Ok(d)
}

/// How a protection reads in one line.
fn describe(p: &BranchProtection) -> String {
    let mut parts = Vec::new();
    parts.push(match &p.push {
        Allow::Only(s) if s.is_empty() => "no direct pushes".to_string(),
        other => format!("pushes: {other}"),
    });
    parts.push(format!("merges: {}", p.merge));
    if p.required_approvals > 0 {
        parts.push(match &p.approvers {
            Allow::Anyone => format!("{} approval(s)", p.required_approvals),
            who => format!("{} approval(s) from {who}", p.required_approvals),
        });
    }
    parts.join("; ")
}

/// Applies (tightens) protection as `human`, one row item per rule.
/// `humans` come from the personal config (`human.user`) and `--human`;
/// the merge rules and identities from the policy `config`.
fn protect_rows(report: &mut Report, human: &dyn Forge, config: &Config, humans: &[String]) {
    let wanted = match fitted(config, humans, &human.protection_support()) {
        Ok(d) => d,
        Err(why) => {
            report.row("Protection", &[(Mark::Fail, why)]);
            return;
        }
    };
    let mut items = Vec::new();
    let mut details = Vec::new();
    for rule in &wanted.rules {
        let have = match human.protection_get(&rule.pattern) {
            Ok(h) => h,
            Err(e) => {
                items.push((
                    Mark::Fail,
                    format!("{}: {}", rule.pattern, protect_error(e)),
                ));
                continue;
            }
        };
        let t = protect::tighten(have.as_ref(), rule, &wanted.identities);
        for line in t.kept.iter() {
            details.push(format!("{}: kept {line}", rule.pattern));
        }
        for line in t.refused.iter() {
            details.push(format!("{}: {line}", rule.pattern));
        }
        let mark = if t.refused.is_empty() {
            Mark::Pass
        } else {
            Mark::Warn
        };
        if t.unchanged(have.as_ref()) {
            items.push((
                mark,
                format!("{}: up to date ({})", rule.pattern, describe(&t.result)),
            ));
            continue;
        }
        match human.protection_apply(std::slice::from_ref(&t.result)) {
            Ok(()) => items.push((mark, format!("{}: {}", rule.pattern, describe(&t.result)))),
            Err(e) => items.push((
                Mark::Fail,
                format!("{}: {}", rule.pattern, protect_error(e)),
            )),
        }
    }
    for s in &wanted.skipped {
        items.push((
            Mark::Skip,
            format!("{}: not protected: {}", s.pattern, s.reason),
        ));
    }
    if items.is_empty() {
        items.push((Mark::Skip, "merge.rules has no rule to protect".into()));
    }
    // One rule per line: each says a lot.
    for (i, item) in items.into_iter().enumerate() {
        report.row(if i == 0 { "Protection" } else { "" }, &[item]);
    }
    for d in details {
        report.detail(&d);
    }
}

fn protect_error(e: ForgeError) -> String {
    match e {
        ForgeError::Forbidden { .. } | ForgeError::Unauthorized { .. } => format!(
            "{e}: protection needs repository admin rights (the human's account, never an \
             identity's)"
        ),
        ForgeError::NotFound { .. } => format!(
            "{e}: the forge has no branch protection API here (GitHub rulesets need a public \
             repository or a paid plan)"
        ),
        other => other.to_string(),
    }
}

/// `devlore forge protect`: protection only, as the human.
pub fn protect_cmd(
    human: &dyn Forge,
    worktree: &Config,
    policy: PolicyFn<'_>,
    extra: &[String],
) -> Result<Output, Failure> {
    let mut report = Report::new();
    let info = human.repo_info().map_err(spec_cmd::forge_err)?;
    let (config, note) = read_policy(human, worktree, policy, &info.default_branch)?;
    if let Some(note) = note {
        report.row("Config", &[(Mark::Warn, note)]);
    }
    protect_rows(&mut report, human, &config, &humans(worktree, extra));
    let failed = report.failed() > 0;
    Ok(Output {
        stdout: report.render(),
        stderr: String::new(),
        success: !failed,
    })
}

/// The patterns protected and how each differs from what config asks for:
/// `doctor`'s protection check. Each entry is `(pattern, drift)`; an empty
/// drift matches.
pub fn protection_drift(
    forge: &dyn Forge,
    config: &Config,
    humans: &[String],
) -> Result<Vec<PatternDrift>, String> {
    let wanted = fitted(config, humans, &forge.protection_support())?;
    let agent = config
        .identities
        .as_ref()
        .and_then(|i| i.get("agent"))
        .and_then(|a| a.user.clone());
    let _: &BTreeSet<String> = &wanted.identities;
    Ok(wanted
        .rules
        .iter()
        .map(|rule| {
            let drift = forge
                .protection_get(&rule.pattern)
                .map(|have| {
                    protect::drift(have.as_ref(), rule, &wanted.identities, agent.as_deref())
                })
                .map_err(protect_error);
            (rule.pattern.clone(), drift)
        })
        .collect())
}

/// Runs git in `root`, returning trimmed stdout.
fn git_in(root: &std::path::Path, args: &[&str], stdin: Option<&[u8]>) -> Result<String, String> {
    use std::process::{Command as Proc, Stdio};
    let mut cmd = Proc::new("git");
    cmd.arg("-C").arg(root).args(args);
    cmd.stdin(if stdin.is_some() {
        Stdio::piped()
    } else {
        Stdio::null()
    })
    .stdout(Stdio::piped())
    .stderr(Stdio::piped());
    let mut child = cmd.spawn().map_err(|e| format!("could not run git: {e}"))?;
    if let (Some(bytes), Some(mut pipe)) = (stdin, child.stdin.take()) {
        std::io::Write::write_all(&mut pipe, bytes)
            .map_err(|e| format!("could not write to git: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("git failed: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "`git {}` failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// Makes the orphan branch with git where the forge's API can't (Gitea):
/// a commit with no parent holding `files`, pushed to `origin`, which must
/// be the configured repository. Nothing in the checkout changes.
pub fn git_orphan(
    root: &std::path::Path,
    repo: &str,
    branch: &str,
    files: &[(String, Vec<u8>)],
    message: &str,
) -> Result<(), String> {
    let origin = git_in(root, &["remote", "get-url", "origin"], None)
        .map_err(|_| "no git remote `origin` to push the assets branch to".to_string())?;
    let want = repo;
    match crate::init_cmd::parse_remote(&origin) {
        Some((_, _, found)) if found.eq_ignore_ascii_case(want) => {}
        _ => {
            return Err(format!(
                "git remote `origin` isn't {want}: create the orphan branch {branch} there by                  hand (`git switch --orphan {branch}`, commit a README, push)"
            ));
        }
    }
    let mut tree = String::new();
    for (path, bytes) in files {
        if path.contains(['/', '\t', '\n']) {
            return Err(format!("`{path}`: only top-level files"));
        }
        let blob = git_in(root, &["hash-object", "-w", "--stdin"], Some(bytes))?;
        tree.push_str(&format!("100644 blob {blob}\t{path}\n"));
    }
    let tree = git_in(root, &["mktree"], Some(tree.as_bytes()))?;
    let ident = [
        "-c",
        "user.name=devlore",
        "-c",
        "user.email=devlore@localhost",
        "-c",
        "commit.gpgsign=false",
    ];
    let has_name = git_in(root, &["config", "user.name"], None).is_ok();
    let mut args: Vec<&str> = if has_name {
        vec!["-c", "commit.gpgsign=false"]
    } else {
        ident.to_vec()
    };
    args.extend(["commit-tree", &tree, "-m", message]);
    let commit = git_in(root, &args, None)?;
    let refspec = format!("{commit}:refs/heads/{branch}");
    git_in(root, &["push", "--quiet", "origin", &refspec], None)?;
    Ok(())
}
