//! The build commands (issue #11): everything between an approved spec and a
//! merged PR.
//!
//! | Who | Command | Writes as |
//! | --- | --- | --- |
//! | developer | [`pr_open`], [`review_respond`] | agent |
//! | drift-check | [`drift_submit`] | agent |
//! | reviewer | [`review_submit`], [`fixcheck_submit`] | reviewer |
//! | tie-breaker | [`ruling_submit`] | reviewer |
//! | qa | [`qa_submit`] | agent |
//! | human, via agent | [`pr_approve`], [`escalation_resolve`] | agent, `"via":"chat"` |
//! | anyone | [`next_cmd`], [`findings`], [`stage_set`], [`pr_merge`] | agent |
//!
//! Every command gathers its inputs from the forge ([`gather`]): the issue's
//! and PR's comments (merged oldest first), the PR head, the CI statuses at
//! it, the milestone's and the spec header's merge settings, and the shared
//! config on the PR's **target branch** (`.devlore/config.yaml` read with
//! [`Forge::file_get`], ADR 0020), which the caller resolves through a
//! [`PolicyFn`]. It then calls the pure functions in
//! `devlore_core::build` and writes.
//!
//! - Events are judged by the target branch's config (the default branch's
//!   before a PR exists): its identities decide which markers count, so a
//!   PR can't add an identity. Writes use the worktree's identities, whose
//!   tokens the command holds. A local preset that config extends is read
//!   from the same branch on the forge, never from disk.
//! - Every submit parses and validates its file against the PR's current
//!   state **before** writing anything; a refusal writes nothing.
//! - Build events live as conversation comments: `pr_open`, `drift` and
//!   `escalation` on the issue, the rest on the PR. A review (and a fix
//!   check that raises findings) is also posted as a native forge review
//!   with one inline comment per finding, so each finding has a thread; the
//!   event in the conversation is what the reducer reads, because forge
//!   reviews carry no timestamp to order them by.
//! - After every write the `devlore/stage:*` labels are brought in line with
//!   the derived stage. They are a projection: nothing reads them, and a
//!   failure to set them is a warning.
//! - `next`, `findings` and a refused `pr merge` never write.

use std::collections::BTreeMap;
use std::io;

use devlore_core::build::events::{
    Drift, DriftVerdict, Finding, FixCheck, MergeApproval, PrOpen, Qa, QaVerdict, Response, Review,
    ReviewVerdict, Rulings, Severity, inline_comment_body, inline_finding_id,
};
use devlore_core::build::inputs::{
    CheckState as CoreCheckState, CheckStatus as CoreCheckStatus, Context, MergeSettings, PrInfo,
    PrState as CorePrState, short,
};
use devlore_core::build::merge::{
    CONFIG_PATH, findings_summary, merge_decision, milestone_merge_setting, parse_merger,
};
use devlore_core::build::next::{Action, next};
use devlore_core::build::reduce::{
    self as build_reduce, BuildState, FindingStatus, NativeApproval,
};
use devlore_core::build::stage::{Stage, check_stage, stage};
use devlore_core::build::validate::{
    ValidationError, parse_findings_file, parse_fix_check_file, parse_response_file,
    parse_rulings_file, validate_fix_check, validate_response, validate_review, validate_rulings,
};
use devlore_core::config::Config;
use devlore_core::config::model::{ForgeKind, Merger};
use devlore_core::hash::body_hash;
use devlore_core::spec::events::VIA_CHAT;
use devlore_core::spec::read::read;
use devlore_core::spec::reduce::{self as spec_reduce, SpecState, Trust};
use devlore_forge::connect::ForgeTarget;
use devlore_forge::{
    ActorHeader, CheckState, Comment, Forge, ForgeError, Issue, IssueState, LabelSpec,
    MilestoneRef, NewComment, NewInlineComment, NewPr, NewReview, Pr, PrState, ReviewState,
};

use crate::spec_cmd::{
    AGENT, REVIEWER, event_comment, fail, forge_err, permission_warning, role_agent, to_reducer,
    trust_permission,
};
use crate::{Failure, InputFile, Output};

/// Resolves the shared config on a PR's target branch: called with the
/// branch and the text of its `.devlore/config.yaml` (`None` when it has
/// none). The binary resolves it as the project layer in place of the
/// worktree's file; tests resolve it from the text alone.
pub type PolicyFn<'a> =
    &'a (dyn Fn(&dyn Forge, &str, Option<&str>) -> Result<Config, Failure> + Sync);

/// The roles, as `roles.<id>` names them.
const DEVELOPER: &str = "developer";
const REVIEWER_ROLE: &str = "reviewer";
const TIE_BREAKER: &str = "tie-breaker";
const QA_ROLE: &str = "qa";
const DRIFT_CHECK: &str = "drift-check";

/// How many characters of a head SHA messages show.
const HEAD: usize = 7;

// ---------------------------------------------------------------------------
// Gathering.

/// Everything one issue's build state is computed from.
pub struct Gathered {
    pub issue: Issue,
    pub issue_url: String,
    /// The issue body's current hash.
    pub hash: String,
    pub spec: SpecState,
    pub build: BuildState,
    /// The issue's PR, as the forge reports it now.
    pub pr: Option<PrInfo>,
    /// CI statuses at the PR head.
    pub checks: Vec<CoreCheckStatus>,
    /// The shared config on the PR's target branch (the default branch's
    /// before a PR exists).
    pub policy: Config,
    /// Who judged the events: identities from [`Gathered::policy`].
    pub trust: Trust,
    /// Set when the target branch has no `.devlore/config.yaml` but the
    /// worktree has a config: gates and the merger fall back to defaults.
    pub policy_warning: Option<String>,
    /// The target branch, when it has no `.devlore/config.yaml` (or doesn't
    /// exist): devlore is bootstrapping there, with no shared merge
    /// policy, and `pr merge` refuses.
    pub bootstrap: Option<String>,
    pub settings: MergeSettings,
    pub links: BTreeMap<String, String>,
    /// Warnings for stderr: permission lookups that failed.
    pub warnings: String,
    /// The branch the issue's PR targets, or would target: its milestone's
    /// branch once the milestone is started, else the default branch.
    pub target: Target,
    /// The issue's conversation comments, oldest first.
    pub issue_comments: Vec<Comment>,
}

/// Where an issue's PR goes (issue #14): the default branch, or, for an
/// issue in a started milestone, the milestone's branch. The branch comes
/// from the milestone's description on the forge, never from an agent: it
/// is trusted only when it is `<merge.milestone_branches.prefix><slug of the
/// milestone's title>` (the prefix read from the default branch's config),
/// not the default branch, and exists on the forge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    /// The forge's default branch.
    pub default_branch: String,
    /// The branch the issue's PR targets.
    pub branch: String,
    /// The milestone whose branch it is.
    pub milestone: Option<MilestoneTarget>,
}

/// The started milestone an issue's PR targets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MilestoneTarget {
    pub number: u64,
    pub title: String,
}

/// The forge's default branch (`repo_info`), not `forge.default_branch`
/// from config: the forge is where PRs go.
pub fn default_branch(forge: &dyn Forge) -> Result<String, Failure> {
    Ok(forge.repo_info().map_err(forge_err)?.default_branch)
}

/// The branch issue `issue`'s PR targets, given the default branch and its
/// shared config (see [`Target`]). A milestone block devlore can't read,
/// or a recorded branch that fails its checks, is an error: nothing
/// targets a branch an edit to the description could have pointed
/// anywhere.
pub fn target_for(
    forge: &dyn Forge,
    issue: &Issue,
    default_branch: &str,
    default_policy: &Config,
) -> Result<Target, Failure> {
    let default = Target {
        default_branch: default_branch.to_string(),
        branch: default_branch.to_string(),
        milestone: None,
    };
    let Some(m) = &issue.milestone else {
        return Ok(default);
    };
    if !devlore_core::milestone::branches_enabled(default_policy) {
        return Ok(default);
    }
    let ms = forge
        .milestone_get(&MilestoneRef::Number(m.number))
        .map_err(forge_err)?;
    let branch = match devlore_core::milestone::read_block(&ms.description) {
        devlore_core::milestone::BlockRead::Absent => return Ok(default),
        devlore_core::milestone::BlockRead::Malformed(why) => {
            return Err(fail(format!(
                "#{}'s milestone `{}` has a devlore block devlore can't read ({why}): its \
                 branch can't be trusted, so nothing targets it until the human fixes the \
                 milestone's description",
                issue.number, ms.title
            )));
        }
        devlore_core::milestone::BlockRead::Valid(b) => match b.branch {
            Some(branch) => branch,
            None => return Ok(default),
        },
    };
    let prefix = devlore_core::milestone::prefix(default_policy);
    devlore_core::milestone::check_branch(&branch, prefix, default_branch, &ms.title).map_err(
        |why| {
            fail(format!(
                "#{}'s milestone `{}`: {why}; nothing targets it until the human fixes the \
                 milestone's description",
                issue.number, ms.title
            ))
        },
    )?;
    if forge.branch_get(&branch).map_err(forge_err)?.is_none() {
        return Err(fail(format!(
            "#{}'s milestone `{}` records branch `{branch}`, which isn't on the forge: run \
             `devlore milestone start {}`",
            issue.number,
            ms.title,
            devlore_core::milestone::slug(&ms.title)
        )));
    }
    Ok(Target {
        default_branch: default_branch.to_string(),
        branch,
        milestone: Some(MilestoneTarget {
            number: ms.number,
            title: ms.title,
        }),
    })
}

impl Gathered {
    /// The context the core functions read.
    pub fn ctx<'a>(&'a self, config: &'a Config) -> Context<'a> {
        Context {
            issue: self.issue.number,
            issue_url: &self.issue_url,
            issue_closed: self.issue.state == IssueState::Closed,
            current_hash: &self.hash,
            spec: &self.spec,
            build: &self.build,
            config,
            policy: &self.policy,
            pr: self.pr.as_ref(),
            checks: &self.checks,
            merge_settings: self.settings,
            finding_links: &self.links,
        }
    }

    /// The warnings, then the policy warning when there is one: for the
    /// commands that compute gates or the merger.
    fn policy_stderr(&self) -> String {
        let mut text = self.warnings.clone();
        if let Some(w) = &self.policy_warning {
            text.push_str(w);
        }
        text
    }

    /// Refuses a `--by` that the judging config names as an identity.
    fn check_by(&self, by: &str) -> Result<(), Failure> {
        if self.trust.is_identity(by) {
            return Err(fail(format!(
                "`{by}` is a devlore identity on the target branch; --by names the human \
                 who decided"
            )));
        }
        Ok(())
    }

    /// The PR, which must be open.
    fn open_pr(&self) -> Result<&PrInfo, Failure> {
        let n = self.issue.number;
        match &self.pr {
            Some(pr) if pr.state == CorePrState::Open => Ok(pr),
            Some(pr) => Err(fail(format!(
                "PR #{} of #{n} is {}; nothing was written",
                pr.number,
                match pr.state {
                    CorePrState::Merged => "merged",
                    _ => "closed",
                }
            ))),
            None => Err(fail(format!(
                "#{n} has no PR yet: run `devlore pr open {n}`; nothing was written"
            ))),
        }
    }
}

/// The repository's web URL, `https://github.com/acme/app`, when the forge
/// is configured.
fn web(config: &Config) -> Option<(ForgeKind, String)> {
    let t = ForgeTarget::from_config(config).ok()?;
    Some((
        t.kind,
        format!("{}/{}/{}", without_userinfo(&t.url), t.owner, t.repo),
    ))
}

/// `url` without any `user:password@` before its host: links devlore
/// prints, logs or hands to Orca never carry credentials a `forge.url`
/// embeds.
pub(crate) fn without_userinfo(url: &str) -> String {
    let Some((scheme, rest)) = url.split_once("://") else {
        return url.to_string();
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    match authority.rfind('@') {
        Some(at) => format!("{scheme}://{}{tail}", &authority[at + 1..]),
        None => url.to_string(),
    }
}

pub(crate) fn issue_url(config: &Config, n: u64) -> String {
    match web(config) {
        Some((_, base)) => format!("{base}/issues/{n}"),
        None => format!("#{n}"),
    }
}

fn pr_url(config: &Config, n: u64) -> String {
    match web(config) {
        Some((ForgeKind::Gitea, base)) => format!("{base}/pulls/{n}"),
        Some((_, base)) => format!("{base}/pull/{n}"),
        None => format!("#{n}"),
    }
}

/// The URL of an inline review comment's thread.
fn thread_url(config: &Config, pr: u64, comment: u64) -> String {
    let url = pr_url(config, pr);
    match web(config) {
        Some((ForgeKind::Gitea, _)) => format!("{url}#issuecomment-{comment}"),
        _ => format!("{url}#discussion_r{comment}"),
    }
}

fn core_pr_state(state: PrState) -> CorePrState {
    match state {
        PrState::Open => CorePrState::Open,
        PrState::Closed => CorePrState::Closed,
        PrState::Merged => CorePrState::Merged,
    }
}

fn core_check_state(state: CheckState) -> CoreCheckState {
    match state {
        CheckState::Pending => CoreCheckState::Pending,
        CheckState::Success => CoreCheckState::Success,
        CheckState::Failure => CoreCheckState::Failure,
        CheckState::Error => CoreCheckState::Error,
    }
}

/// Fetches everything about issue `n` and reduces it. Reads only.
pub fn gather(
    forge: &dyn Forge,
    config: &Config,
    policy: PolicyFn<'_>,
    n: u64,
) -> Result<Gathered, Failure> {
    let issue = forge.issue_get(n).map_err(forge_err)?;
    let issue_comments = forge.comments(n).map_err(forge_err)?;
    let issue_events = to_reducer(&issue_comments);

    // Events are judged by the shared config on the target branch (ADR
    // 0020), never the worktree's: a PR can't add an identity to make an
    // outsider's markers count. Before a PR exists that is the branch the
    // PR would target: the milestone's branch for an issue in a started
    // milestone, else the default branch. Only when the branch has no
    // `.devlore/config.yaml` at all are the identities the worktree's (see
    // `policy_warning`).
    let default_branch = default_branch(forge)?;
    let load_policy = |branch: &str| -> Result<(Config, bool), Failure> {
        let text = forge.file_get(branch, CONFIG_PATH).map_err(forge_err)?;
        let resolved = policy(forge, branch, text.as_deref())?;
        Ok((resolved, text.is_some()))
    };
    let judge_trust = |policy: &Config, has_file: bool| {
        Trust::from_config(if has_file { policy } else { config })
    };
    let (mut policy_config, mut has_file) = load_policy(&default_branch)?;
    let target = target_for(forge, &issue, &default_branch, &policy_config)?;
    if target.branch != default_branch {
        (policy_config, has_file) = load_policy(&target.branch)?;
    }
    let mut base_trust = judge_trust(&policy_config, has_file);
    // `pr_open` lives on the issue: it names the PR whose comments to read.
    let pr_number = build_reduce::reduce(&issue_events, &base_trust)
        .pr
        .map(|p| p.pr);
    let pr = pr_number
        .map(|p| forge.pr_get(p).map_err(forge_err))
        .transpose()?;
    let mut policy_branch = target.branch.clone();
    if let Some(p) = &pr
        && p.base != policy_branch
    {
        (policy_config, has_file) = load_policy(&p.base)?;
        policy_branch = p.base.clone();
        base_trust = judge_trust(&policy_config, has_file);
        let again = build_reduce::reduce(&issue_events, &base_trust)
            .pr
            .map(|p| p.pr);
        if again != pr_number {
            return Err(fail(format!(
                "#{n}'s PR depends on which branch's identities judge it (PR #{} targets \
                 {}): check the issue's `pr_open` events",
                p.number, p.base
            )));
        }
    }
    let no_identities = policy_config
        .identities
        .as_ref()
        .is_none_or(|ids| ids.is_empty());
    let policy_warning = if !has_file && config.identities.is_some() {
        Some(format!(
            "warning: {policy_branch} has no {CONFIG_PATH}: merge rules, required checks and \
             QA fall back to devlore's defaults (every merge needs a human, no required \
             checks), and devlore identities are taken from this worktree's config\n"
        ))
    } else if has_file && no_identities {
        // Without identities on the target branch, no agent event counts.
        Some(format!(
            "warning: {policy_branch}'s {CONFIG_PATH} has no identities: every devlore \
             event from an agent is ignored until it names them (identities.agent, \
             identities.reviewer)\n"
        ))
    } else {
        None
    };
    let bootstrap = (!has_file).then(|| policy_branch.clone());
    let (pr_comments, reviews) = match &pr {
        Some(p) => (
            forge.comments(p.number).map_err(forge_err)?,
            forge.reviews(p.number).map_err(forge_err)?,
        ),
        None => (Vec::new(), Vec::new()),
    };
    let mut all: Vec<Comment> = issue_comments.iter().chain(&pr_comments).cloned().collect();
    all.sort_by_key(|c| (c.created_at, c.id));
    let all = to_reducer(&all);

    // Native approving reviews from non-identity accounts.
    let natives: Vec<NativeApproval> = reviews
        .iter()
        .filter(|r| r.state == ReviewState::Approve && !base_trust.is_identity(&r.author))
        .filter_map(|r| {
            Some(NativeApproval {
                author: r.author.clone(),
                head: r.commit_sha.clone()?,
            })
        })
        .collect();

    // The trust inputs: every author whose human event matters.
    let mut logins = spec_reduce::permission_lookups(&issue_events, &base_trust);
    logins.extend(build_reduce::permission_lookups(&all, &base_trust));
    logins.extend(natives.iter().map(|a| a.author.to_lowercase()));
    let mut trust = base_trust;
    let mut warnings = String::new();
    for login in logins {
        let permission = match forge.permission(&login) {
            Ok(p) => trust_permission(p),
            Err(err) => {
                warnings.push_str(&permission_warning(&login, &err));
                spec_reduce::Permission::Unknown
            }
        };
        trust = trust.with_permission(&login, permission);
    }

    let hash = body_hash(&issue.body);
    let spec = spec_reduce::reduce(&issue_events, &trust, &hash);
    let build = build_reduce::reduce(&all, &trust).with_native_approvals(&natives, &trust);

    let pr_info = pr.as_ref().map(|p| PrInfo {
        number: p.number,
        head: p.head_sha.clone(),
        base: p.base.clone(),
        state: core_pr_state(p.state),
        mergeable: p.mergeable,
        url: pr_url(config, p.number),
    });
    let checks = match &pr {
        Some(p) if p.state == PrState::Open => forge
            .statuses(&p.head_sha)
            .map_err(forge_err)?
            .into_iter()
            .map(|s| CoreCheckStatus {
                name: s.name,
                state: core_check_state(s.state),
            })
            .collect(),
        _ => Vec::new(),
    };
    let policy = policy_config;

    // The milestone's merge setting: a block devlore can't read reads as
    // `human` (it only ever tightens the merger).
    let milestone = match &issue.milestone {
        Some(m) => {
            let ms = forge
                .milestone_get(&MilestoneRef::Number(m.number))
                .map_err(forge_err)?;
            milestone_merge_setting(&ms.description)
        }
        None => None,
    };
    let issue_setting = read(&issue.body, config)
        .ok()
        .and_then(|r| r.spec.merge)
        .and_then(|m| parse_merger(&m));

    let mut links = BTreeMap::new();
    if let Some(p) = &pr {
        for c in reviews.iter().flat_map(|r| &r.comments) {
            if c.id == 0 || !trust.is_identity(&c.author) {
                continue;
            }
            if let Some(id) = inline_finding_id(&c.body) {
                links
                    .entry(id)
                    .or_insert_with(|| thread_url(config, p.number, c.id));
            }
        }
    }

    Ok(Gathered {
        issue_url: issue_url(config, issue.number),
        issue,
        hash,
        spec,
        build,
        pr: pr_info,
        checks,
        policy,
        settings: MergeSettings {
            milestone,
            issue: issue_setting,
        },
        links,
        warnings,
        trust,
        policy_warning,
        bootstrap,
        target,
        issue_comments,
    })
}

/// The issue a devlore PR belongs to: its body's `Closes #<n>` line, which
/// `pr open` writes.
pub fn pr_issue(body: &str) -> Option<u64> {
    body.lines().find_map(|line| {
        let rest = line.trim().strip_prefix("Closes #")?;
        let digits: String = rest.chars().take_while(char::is_ascii_digit).collect();
        digits.parse().ok()
    })
}

/// Gathers the issue PR `pr` belongs to, and checks that the issue's
/// `pr_open` names that PR.
pub fn gather_pr(
    forge: &dyn Forge,
    config: &Config,
    policy: PolicyFn<'_>,
    pr: u64,
) -> Result<Gathered, Failure> {
    let raw: Pr = forge.pr_get(pr).map_err(forge_err)?;
    let n = pr_issue(&raw.body).ok_or_else(|| {
        fail(format!(
            "PR #{pr} doesn't say which issue it builds (no `Closes #<issue>` line): \
             open PRs with `devlore pr open <issue>`"
        ))
    })?;
    let g = gather(forge, config, policy, n)?;
    match &g.build.pr {
        Some(rec) if rec.pr == pr => Ok(g),
        Some(rec) => Err(fail(format!(
            "PR #{pr} is not #{n}'s PR: #{n}'s PR is #{}",
            rec.pr
        ))),
        None => Err(fail(format!(
            "#{n} has no PR recorded (no `pr_open` event): PR #{pr} was not opened with \
             `devlore pr open {n}`"
        ))),
    }
}

/// What to do when the forge refuses a merge that devlore's gates allowed:
/// on a protected branch (`devlore forge protect`) the forge itself needs
/// the human's native approval of the head, which a chat approval can't
/// give.
fn protected_merge_hint(config: &Config, base: &str, pr: u64, url: &str) -> String {
    let human = config
        .human
        .as_ref()
        .and_then(|h| h.user.as_deref())
        .map_or_else(|| "the human".to_string(), |u| format!("`{u}`"));
    // `forge.url` may carry a user name or token: never print them.
    let url = crate::forge_cmd::redact(url);
    format!(
        "If {base} is protected (`devlore forge protect`), the forge only merges once a human \
         approved this head on the forge itself: an approval recorded in chat (`devlore pr \
         approve`) satisfies devlore's gate, not the forge's. Ask {human} to approve PR #{pr} \
         natively at {url} (the forge's own review approval), then run `devlore pr merge {pr}` \
         again.\n"
    )
}

// ---------------------------------------------------------------------------
// Writing.

/// The label spec for a stage: color and description from `labels.<name>`
/// in config when set, else devlore's defaults.
pub fn stage_label_spec(config: &Config, stage: Stage) -> LabelSpec {
    let name = stage.label();
    let color = match stage {
        Stage::Spec => "c5def5",
        Stage::Ready => "bfdadc",
        Stage::Building => "1d76db",
        Stage::Review => "fbca04",
        Stage::Fixing => "e99695",
        Stage::Qa => "d4c5f9",
        Stage::AwaitingMerge => "d93f0b",
        Stage::Done => "0e8a16",
    };
    let description = format!("devlore stage: {}", stage.as_str());
    let configured = config.labels.as_ref().and_then(|l| l.get(&name));
    LabelSpec::new(
        name.clone(),
        configured.and_then(|l| l.color.as_deref()).unwrap_or(color),
        configured
            .and_then(|l| l.description.clone())
            .unwrap_or(description),
    )
}

/// Makes issue `n` carry `stage`'s label and none of the other stage labels.
pub fn sync_stage_labels(
    forge: &dyn Forge,
    config: &Config,
    n: u64,
    stage: Stage,
) -> Result<(), ForgeError> {
    let specs: Vec<LabelSpec> = Stage::ALL
        .iter()
        .map(|s| stage_label_spec(config, *s))
        .collect();
    forge.labels_ensure(&specs)?;
    let labels: Vec<String> = Stage::ALL.iter().map(|s| s.label()).collect();
    let add = stage.label();
    let remove: Vec<&str> = labels
        .iter()
        .map(String::as_str)
        .filter(|l| *l != add)
        .collect();
    forge.issue_labels(n, &[add.as_str()], &remove)
}

/// The stage an issue's labels show (before devlore syncs them).
fn labelled_stage(labels: &[String]) -> Option<Stage> {
    Stage::ALL
        .iter()
        .copied()
        .find(|s| labels.contains(&s.label()))
}

/// Tells presence (fire-and-forget) when issue `g`'s stage moved.
fn stage_changed(config: &Config, g: &Gathered, from: Option<Stage>, to: Stage) {
    if from == Some(to) {
        return;
    }
    crate::presence::notify(crate::presence::Event::Stage {
        issue: g.issue.number,
        from,
        to,
        pr_url: g.pr.as_ref().map(|p| pr_url(config, p.number)),
    });
}

/// After a write: regathers, syncs the stage label (a failure is a
/// warning), tells presence when the stage moved, and returns the lines
/// `stage <x>` and `Next: …`.
fn settle(
    agent: &dyn Forge,
    config: &Config,
    policy: PolicyFn<'_>,
    n: u64,
    stderr: &mut String,
) -> Result<String, Failure> {
    let g = gather(agent, config, policy, n)?;
    let ctx = g.ctx(config);
    let stage = stage(&ctx);
    let before = labelled_stage(&g.issue.labels);
    if let Err(err) = sync_stage_labels(agent, config, n, stage) {
        stderr.push_str(&format!(
            "warning: could not set the stage label on #{n} ({err}); it is only a projection\n"
        ));
    }
    stage_changed(config, &g, before, stage);
    Ok(format!("stage {stage}\nNext: {}\n", next(&ctx).describe()))
}

/// A file refused by the parser or the validator.
fn refused(file: &str, errors: Vec<ValidationError>) -> Failure {
    let mut text = format!("error: {file} was refused; nothing was written:");
    for e in errors {
        text.push_str(&format!("\n  {e}"));
    }
    Failure::Rendered(text)
}

/// At least 7 hex digits, lowercased: a `--head` argument.
fn head_arg(arg: &str) -> Result<String, Failure> {
    let h = arg.trim().to_ascii_lowercase();
    if h.len() < HEAD || !h.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(fail(format!(
            "--head `{}`: give the head SHA `devlore next <issue> --json` printed, or at \
             least its first {HEAD} hex digits",
            arg.trim()
        )));
    }
    Ok(h)
}

/// The PR head, once it matches the `--head` the caller saw: a push since
/// then refuses, so nothing is recorded for a head nobody looked at.
fn pinned_head(g: &Gathered, arg: &str) -> Result<String, Failure> {
    let seen = head_arg(arg)?;
    let pr = g.open_pr()?;
    if !pr.head.starts_with(&seen) {
        return Err(fail(format!(
            "PR #{} is at {}, not {seen}: the head moved since you read it; run \
             `devlore next {} --json` again; nothing was written",
            pr.number,
            short(&pr.head, HEAD),
            g.issue.number
        )));
    }
    Ok(pr.head.clone())
}

/// Refuses a `--by` that is empty or names a devlore identity. (The
/// binary refuses these commands inside a launched agent run before it
/// calls them: [`crate::run_cmd::refuse_in_launched_run`], from `main`.)
fn check_by(config: &Config, by: &str) -> Result<String, Failure> {
    let by = by.trim();
    if by.is_empty() {
        return Err(fail("--by needs the human's forge login"));
    }
    if Trust::from_config(config).is_identity(by) {
        return Err(fail(format!(
            "`{by}` is a devlore identity; --by names the human who decided"
        )));
    }
    Ok(by.to_string())
}

/// Refuses an empty notes file.
fn notes_text(notes: &InputFile) -> Result<String, Failure> {
    let text = notes.text.trim();
    if text.is_empty() {
        return Err(fail(format!(
            "{} is empty; nothing was written",
            notes.name
        )));
    }
    Ok(text.to_string())
}

fn post(forge: &dyn Forge, n: u64, comment: &NewComment) -> Result<(), Failure> {
    forge.comment_create(n, comment).map_err(forge_err)?;
    Ok(())
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

/// `2 findings (1 blocking, 1 nit)`.
fn count_findings(findings: &[Finding]) -> String {
    let blocking = findings
        .iter()
        .filter(|f| f.severity == Severity::Blocking)
        .count();
    let nits = findings.len() - blocking;
    if findings.is_empty() {
        "no findings".into()
    } else {
        format!(
            "{} ({blocking} blocking, {})",
            plural(findings.len(), "finding", "findings"),
            plural(nits, "nit", "nits")
        )
    }
}

fn findings_markdown(findings: &[Finding]) -> String {
    findings
        .iter()
        .map(|f| {
            format!(
                "- **{}** ({}) `{}:{}` {}",
                f.id, f.severity, f.file, f.line, f.summary
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// Posts a native review with one inline comment per finding, as the
/// reviewer. The forge checks each file and line is in the diff; when it
/// refuses, nothing has been recorded.
fn native_review(
    reviewer: &dyn Forge,
    config: &Config,
    pr: u64,
    summary: &str,
    findings: &[Finding],
    state: ReviewState,
) -> Result<(), Failure> {
    let agent = role_agent(config, REVIEWER_ROLE);
    let review = NewReview {
        body: NewComment {
            marker: None,
            header: Some(ActorHeader::new(REVIEWER, agent, summary)),
            body: findings_markdown(findings),
        },
        state,
        comments: findings
            .iter()
            .map(|f| NewInlineComment {
                path: f.file.clone(),
                line: f.line,
                body: inline_comment_body(f),
            })
            .collect(),
    };
    reviewer.review_submit(pr, &review).map_err(|e| {
        fail(format!(
            "the forge refused the review on PR #{pr} ({e}); check each finding's file and \
             line is in the PR's diff; nothing was recorded"
        ))
    })?;
    Ok(())
}

// ---------------------------------------------------------------------------
// developer

/// `devlore pr open <issue>`: opens the PR from `branch` into `base` (the
/// forge's default branch when not given) and records `pr_open` on the
/// issue. Refuses unless the spec is approved at the current hash, drift
/// is settled, and the issue has no open PR.
pub fn pr_open(
    agent: &dyn Forge,
    config: &Config,
    policy: PolicyFn<'_>,
    n: u64,
    branch: &str,
    base: Option<&str>,
    body: Option<&InputFile>,
) -> Result<Output, Failure> {
    let g = gather(agent, config, policy, n)?;
    let ctx = g.ctx(config);
    if let Err(failed) = check_stage(Stage::Building, &ctx) {
        return Err(guard_failure(
            &format!("#{n} can't open a PR"),
            &failed,
            "nothing was opened",
        ));
    }
    if let Some(pr) = g.pr.as_ref().filter(|p| p.state != CorePrState::Closed) {
        return Err(fail(format!(
            "#{n} already has PR #{}; nothing was opened",
            pr.number
        )));
    }
    let branch = branch.trim();
    if branch.is_empty() {
        return Err(fail("no branch to open the PR from: pass --branch"));
    }
    // An issue PR never comes from the default branch or a milestone
    // branch: it would pose as the sync PR or the milestone PR. The prefix
    // is the default branch's, as for targets.
    let default = &g.target.default_branch;
    let text = agent.file_get(default, CONFIG_PATH).map_err(forge_err)?;
    let default_policy = policy(agent, default, text.as_deref())?;
    let prefix = devlore_core::milestone::prefix(&default_policy);
    if branch == default || (!prefix.is_empty() && branch.starts_with(prefix)) {
        return Err(fail(format!(
            "the PR's branch is `{branch}`: an issue PR comes from the issue's task branch, \
             never the default branch or a milestone branch (`{prefix}…`); nothing was opened"
        )));
    }
    // The target is derived from forge state (the issue's milestone and
    // its recorded, checked branch), never chosen by the caller: `--base`
    // may only name it.
    let target = g.target.branch.clone();
    let base = match base.map(str::trim) {
        None => target,
        Some(b) if b == target => target,
        Some(b) => {
            let why = match &g.target.milestone {
                Some(m) => format!(
                    "#{n} is in milestone `{}`, whose PRs target its branch `{target}`",
                    m.title
                ),
                None => format!("#{n}'s PR targets the default branch `{target}`"),
            };
            return Err(fail(format!("--base `{b}`: {why}; nothing was opened")));
        }
    };
    if branch == base {
        return Err(fail(format!(
            "the PR's branch is `{branch}`, its target: build on the issue's task branch"
        )));
    }
    let mut text = format!(
        "Closes #{n}\n\nBuilds the spec approved at {}.",
        short(&g.hash, 12)
    );
    if let Some(body) = body {
        let extra = body.text.trim();
        if !extra.is_empty() {
            text.push_str("\n\n");
            text.push_str(extra);
        }
    }
    let pr = agent
        .pr_create(&NewPr {
            title: g.issue.title.clone(),
            body: text,
            head: branch.to_string(),
            base: base.clone(),
        })
        .map_err(|e| fail(format!("could not open the PR: {e}")))?;
    let developer = role_agent(config, DEVELOPER);
    let payload = PrOpen {
        pr: pr.number,
        branch: branch.to_string(),
        base: base.clone(),
        head: pr.head_sha.clone(),
        agent: developer.map(str::to_string),
    };
    let comment = event_comment(
        &payload,
        AGENT,
        developer,
        format!("Opened PR #{}", pr.number),
        format!(
            "PR #{} from `{branch}` into `{base}` at {}.",
            pr.number,
            short(&pr.head_sha, HEAD)
        ),
    );
    post(agent, n, &comment).map_err(|e| {
        fail(format!(
            "opened PR #{} but could not record it on #{n} ({}): close the PR and run \
             `devlore pr open {n}` again",
            pr.number,
            failure_text(&e)
        ))
    })?;
    let mut stderr = g.warnings.clone();
    let tail = settle(agent, config, policy, n, &mut stderr)?;
    Ok(Output {
        stdout: format!(
            "Opened PR #{} from {branch} into {base} at {}.\n{tail}",
            pr.number,
            short(&pr.head_sha, HEAD)
        ),
        stderr,
        success: true,
    })
}

fn failure_text(f: &Failure) -> String {
    match f {
        Failure::Message(m) | Failure::Rendered(m) => m.clone(),
        Failure::Silent => "failed".into(),
    }
}

/// `devlore review respond <pr> --file r.json`: the developer's response,
/// at the PR head.
pub fn review_respond(
    agent: &dyn Forge,
    config: &Config,
    policy: PolicyFn<'_>,
    pr: u64,
    file: &InputFile,
) -> Result<Output, Failure> {
    let responses = parse_response_file(&file.text).map_err(|e| refused(&file.name, e))?;
    let g = gather_pr(agent, config, policy, pr)?;
    let head = g.open_pr()?.head.clone();
    let developer = role_agent(config, DEVELOPER);
    let response = Response {
        head: head.clone(),
        responses,
        agent: developer.map(str::to_string),
    };
    validate_response(&response, &g.build).map_err(|e| refused(&file.name, e))?;
    let what: Vec<String> = response
        .responses
        .iter()
        .map(|r| format!("{} {}", r.id, r.action.as_str()))
        .collect();
    let body: Vec<String> = response
        .responses
        .iter()
        .map(|r| {
            let note = r.note.trim();
            if note.is_empty() {
                format!("- **{}** {}", r.id, r.action.as_str())
            } else {
                format!("- **{}** {}: {note}", r.id, r.action.as_str())
            }
        })
        .collect();
    let comment = event_comment(
        &response,
        AGENT,
        developer,
        format!("Response at {}", short(&head, HEAD)),
        body.join("\n"),
    );
    post(agent, pr, &comment)?;
    let mut stderr = g.warnings.clone();
    let tail = settle(agent, config, policy, g.issue.number, &mut stderr)?;
    Ok(Output {
        stdout: format!(
            "Recorded the response on PR #{pr} at {}: {}.\n{tail}",
            short(&head, HEAD),
            what.join(", ")
        ),
        stderr,
        success: true,
    })
}

// ---------------------------------------------------------------------------
// drift-check

/// `devlore drift submit <issue> --verdict minor|major --notes notes.md`:
/// the drift check at the approved spec hash.
pub fn drift_submit(
    agent: &dyn Forge,
    config: &Config,
    policy: PolicyFn<'_>,
    n: u64,
    verdict: DriftVerdict,
    notes: &InputFile,
) -> Result<Output, Failure> {
    let text = notes_text(notes)?;
    let g = gather(agent, config, policy, n)?;
    if !g.ctx(config).spec_approved() {
        return Err(fail(format!(
            "spec #{n} is not approved at its current hash {}: a drift check checks an \
             approved spec; nothing was written",
            short(&g.hash, 8)
        )));
    }
    let checker = role_agent(config, DRIFT_CHECK);
    let payload = Drift {
        hash: g.hash.clone(),
        verdict,
        agent: checker.map(str::to_string),
    };
    let comment = event_comment(
        &payload,
        AGENT,
        checker,
        format!("Drift check: {}", verdict.as_str()),
        text,
    );
    post(agent, n, &comment)?;
    let mut stderr = g.warnings.clone();
    let tail = settle(agent, config, policy, n, &mut stderr)?;
    Ok(Output {
        stdout: format!(
            "Recorded drift {} on #{n} at {}.\n{tail}",
            verdict.as_str(),
            short(&g.hash, 8)
        ),
        stderr,
        success: true,
    })
}

// ---------------------------------------------------------------------------
// reviewer

/// `devlore review submit <pr> --head <sha> --findings f.json`: the one
/// full review, at the head the reviewer saw (refused if the PR has moved
/// on), as the reviewer identity (the only account whose reviews count),
/// with an inline comment per finding.
#[allow(clippy::too_many_arguments)]
pub fn review_submit(
    agent: &dyn Forge,
    reviewer: &dyn Forge,
    config: &Config,
    policy: PolicyFn<'_>,
    pr: u64,
    head: &str,
    file: &InputFile,
) -> Result<Output, Failure> {
    let findings = parse_findings_file(&file.text).map_err(|e| refused(&file.name, e))?;
    let g = gather_pr(agent, config, policy, pr)?;
    let head = pinned_head(&g, head)?;
    let who = role_agent(config, REVIEWER_ROLE);
    let review = Review::new(head.clone(), findings, who.map(str::to_string));
    validate_review(&review, &g.build).map_err(|e| refused(&file.name, e))?;
    let verdict = match review.verdict {
        ReviewVerdict::Approved => "approved",
        ReviewVerdict::Changes => "changes requested",
    };
    let summary = format!("Review round 1: {verdict}");
    let state = match review.verdict {
        ReviewVerdict::Approved => ReviewState::Approve,
        ReviewVerdict::Changes => ReviewState::RequestChanges,
    };
    native_review(reviewer, config, pr, &summary, &review.findings, state)?;
    let body = if review.findings.is_empty() {
        format!("No findings: approved at {}.", short(&head, HEAD))
    } else {
        findings_markdown(&review.findings)
    };
    let comment = event_comment(&review, REVIEWER, who, summary, body);
    post(reviewer, pr, &comment)?;
    let mut stderr = g.warnings.clone();
    let tail = settle(agent, config, policy, g.issue.number, &mut stderr)?;
    Ok(Output {
        stdout: format!(
            "Recorded the review of PR #{pr} at {}: {verdict}, {}.\n{tail}",
            short(&head, HEAD),
            count_findings(&review.findings)
        ),
        stderr,
        success: true,
    })
}

/// `devlore fixcheck submit <pr> --head <sha> --file fc.json`: a fix check
/// at the head the reviewer saw (refused if the PR has moved on), in the
/// PR's next round, as the reviewer identity.
#[allow(clippy::too_many_arguments)]
pub fn fixcheck_submit(
    agent: &dyn Forge,
    reviewer: &dyn Forge,
    config: &Config,
    policy: PolicyFn<'_>,
    pr: u64,
    head: &str,
    file: &InputFile,
) -> Result<Output, Failure> {
    let (results, findings) =
        parse_fix_check_file(&file.text).map_err(|e| refused(&file.name, e))?;
    let g = gather_pr(agent, config, policy, pr)?;
    let head = pinned_head(&g, head)?;
    let who = role_agent(config, REVIEWER_ROLE);
    let fc = FixCheck {
        round: g.build.next_round,
        head: head.clone(),
        results,
        findings,
        agent: who.map(str::to_string),
    };
    validate_fix_check(&fc, &g.build).map_err(|e| refused(&file.name, e))?;
    let what: Vec<String> = fc
        .results
        .iter()
        .map(|r| {
            let result = match r.result {
                devlore_core::build::events::FixResult::Verified => "verified",
                devlore_core::build::events::FixResult::NotDone => "not done",
            };
            format!("{} {result}", r.id)
        })
        .collect();
    let summary = format!("Fix check round {} at {}", fc.round, short(&head, HEAD));
    if !fc.findings.is_empty() {
        let state = if fc.findings.iter().any(|f| f.severity == Severity::Blocking) {
            ReviewState::RequestChanges
        } else {
            ReviewState::Comment
        };
        native_review(reviewer, config, pr, &summary, &fc.findings, state)?;
    }
    let mut body: Vec<String> = fc
        .results
        .iter()
        .map(|r| {
            let note = r.note.trim();
            let result = match r.result {
                devlore_core::build::events::FixResult::Verified => "verified",
                devlore_core::build::events::FixResult::NotDone => "not_done",
            };
            if note.is_empty() {
                format!("- **{}** {result}", r.id)
            } else {
                format!("- **{}** {result}: {note}", r.id)
            }
        })
        .collect();
    if !fc.findings.is_empty() {
        body.push(String::new());
        body.push("New findings:".into());
        body.push(findings_markdown(&fc.findings));
    }
    if body.is_empty() {
        body.push(format!("Checked the push at {}.", short(&head, HEAD)));
    }
    let comment = event_comment(&fc, REVIEWER, who, summary, body.join("\n"));
    post(reviewer, pr, &comment)?;
    let mut stderr = g.warnings.clone();
    let tail = settle(agent, config, policy, g.issue.number, &mut stderr)?;
    let mut parts = what;
    if !fc.findings.is_empty() {
        parts.push(format!("new: {}", count_findings(&fc.findings)));
    }
    let parts = if parts.is_empty() {
        "nothing to check, the head is reviewed".to_string()
    } else {
        parts.join(", ")
    };
    Ok(Output {
        stdout: format!(
            "Recorded fix check round {} on PR #{pr} at {}: {parts}.\n{tail}",
            fc.round,
            short(&head, HEAD)
        ),
        stderr,
        success: true,
    })
}

// ---------------------------------------------------------------------------
// tie-breaker

/// `devlore ruling submit <pr> --file rulings.json`: the tie-breaker's
/// rulings on disputed findings, as the reviewer identity.
pub fn ruling_submit(
    agent: &dyn Forge,
    reviewer: &dyn Forge,
    config: &Config,
    policy: PolicyFn<'_>,
    pr: u64,
    file: &InputFile,
) -> Result<Output, Failure> {
    let rulings = parse_rulings_file(&file.text).map_err(|e| refused(&file.name, e))?;
    let g = gather_pr(agent, config, policy, pr)?;
    g.open_pr()?;
    let who = role_agent(config, TIE_BREAKER);
    let payload = Rulings {
        rulings,
        agent: who.map(str::to_string),
    };
    validate_rulings(&payload, &g.build).map_err(|e| refused(&file.name, e))?;
    let what: Vec<String> = payload
        .rulings
        .iter()
        .map(|r| format!("{} {}", r.id, r.ruling.as_str().to_uppercase()))
        .collect();
    let body: Vec<String> = payload
        .rulings
        .iter()
        .map(|r| {
            format!(
                "- **{}** {}: {}",
                r.id,
                r.ruling.as_str().to_uppercase(),
                r.reason.trim()
            )
        })
        .collect();
    let comment = event_comment(
        &payload,
        REVIEWER,
        who,
        format!("Ruling: {}", what.join(", ")),
        body.join("\n"),
    );
    post(reviewer, pr, &comment)?;
    let mut stderr = g.warnings.clone();
    let tail = settle(agent, config, policy, g.issue.number, &mut stderr)?;
    Ok(Output {
        stdout: format!(
            "Recorded the rulings on PR #{pr}: {}.\n{tail}",
            what.join(", ")
        ),
        stderr,
        success: true,
    })
}

// ---------------------------------------------------------------------------
// qa

/// `devlore qa submit <pr> --head <sha> --verdict pass|fail --notes qa.md`:
/// QA at the head QA tested (refused if the PR has moved on), which the
/// reviewer must have approved with no blocking finding unresolved.
pub fn qa_submit(
    agent: &dyn Forge,
    config: &Config,
    policy: PolicyFn<'_>,
    pr: u64,
    head: &str,
    verdict: QaVerdict,
    notes: &InputFile,
) -> Result<Output, Failure> {
    let text = notes_text(notes)?;
    let g = gather_pr(agent, config, policy, pr)?;
    let head = pinned_head(&g, head)?;
    if g.build.review_approved_at() != Some(head.as_str()) {
        return Err(fail(format!(
            "the reviewer hasn't approved PR #{pr} at {}: QA runs at a reviewed head; \
             nothing was written",
            short(&head, HEAD)
        )));
    }
    let blockers: Vec<String> = g
        .build
        .unresolved_blocking()
        .iter()
        .map(|f| format!("{} is {}", f.finding.id, f.status))
        .collect();
    if !blockers.is_empty() {
        return Err(fail(format!(
            "PR #{pr} has unresolved blocking findings ({}): QA runs once they are \
             verified or dropped; nothing was written",
            blockers.join(", ")
        )));
    }
    let who = role_agent(config, QA_ROLE);
    let payload = Qa {
        head: head.clone(),
        verdict,
        agent: who.map(str::to_string),
    };
    let comment = event_comment(
        &payload,
        AGENT,
        who,
        format!("QA at {}: {}", short(&head, HEAD), verdict.as_str()),
        text,
    );
    post(agent, pr, &comment)?;
    let mut stderr = g.warnings.clone();
    let tail = settle(agent, config, policy, g.issue.number, &mut stderr)?;
    Ok(Output {
        stdout: format!(
            "Recorded QA {} on PR #{pr} at {}.\n{tail}",
            verdict.as_str(),
            short(&head, HEAD)
        ),
        stderr,
        success: true,
    })
}

// ---------------------------------------------------------------------------
// human, via agent

/// `devlore pr approve <pr> --head <sha> --by <login>`: the human's merge
/// approval given in chat, pinned to the head the human saw (refused if the
/// PR has moved on), written by the agent identity with `"via":"chat"`.
pub fn pr_approve(
    agent: &dyn Forge,
    config: &Config,
    policy: PolicyFn<'_>,
    pr: u64,
    head: &str,
    by: &str,
) -> Result<Output, Failure> {
    let by = check_by(config, by)?;
    let g = gather_pr(agent, config, policy, pr)?;
    g.check_by(&by)?;
    let head = pinned_head(&g, head)?;
    let payload = MergeApproval {
        head: head.clone(),
        by: by.clone(),
        via: Some(VIA_CHAT.to_string()),
    };
    let comment = event_comment(
        &payload,
        AGENT,
        None,
        format!("Merge approved by {by} in chat at {}", short(&head, HEAD)),
        "",
    );
    post(agent, pr, &comment)?;
    let mut stderr = g.warnings.clone();
    let tail = settle(agent, config, policy, g.issue.number, &mut stderr)?;
    Ok(Output {
        stdout: format!(
            "Recorded {by}'s merge approval of PR #{pr} at {} (via chat).\n{tail}",
            short(&head, HEAD)
        ),
        stderr,
        success: true,
    })
}

/// `devlore escalation resolve <issue> --by <login> --notes n.md`: resolves
/// every open escalation, and major drift at the current spec hash, as the
/// human decided in chat.
pub fn escalation_resolve(
    agent: &dyn Forge,
    config: &Config,
    policy: PolicyFn<'_>,
    n: u64,
    by: &str,
    notes: &InputFile,
) -> Result<Output, Failure> {
    let by = check_by(config, by)?;
    let text = notes_text(notes)?;
    let g = gather(agent, config, policy, n)?;
    g.check_by(&by)?;
    let limit = g.ctx(config).fix_check_limit();
    let resolution = g
        .build
        .resolution(limit, &g.hash, &by, Some(VIA_CHAT))
        .ok_or_else(|| {
            fail(format!(
                "#{n} has no open escalation and no unresolved major drift; nothing was written"
            ))
        })?;
    let what: Vec<String> = g
        .build
        .open_escalations(limit)
        .iter()
        .map(|e| e.summary())
        .chain(
            g.build
                .drift_unresolved(&g.hash)
                .then(|| format!("major drift at {}", short(&g.hash, 8))),
        )
        .collect();
    let comment = event_comment(
        &resolution,
        AGENT,
        None,
        format!("Escalation resolved by {by} in chat"),
        text,
    );
    post(agent, n, &comment)?;
    let mut stderr = g.warnings.clone();
    let tail = settle(agent, config, policy, n, &mut stderr)?;
    Ok(Output {
        stdout: format!(
            "Resolved on #{n} by {by} (via chat): {}.\n{tail}",
            what.join("; ")
        ),
        stderr,
        success: true,
    })
}

// ---------------------------------------------------------------------------
// anyone

/// Writes JSON as `{ "key": value, "key": [a, b] }` on one line, keys in
/// the order the action declares them (#11's Visuals).
struct Spaced;

impl serde_json::ser::Formatter for Spaced {
    fn begin_object<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b"{ ")
    }
    fn end_object<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b" }")
    }
    fn begin_object_key<W: ?Sized + io::Write>(
        &mut self,
        w: &mut W,
        first: bool,
    ) -> io::Result<()> {
        if first { Ok(()) } else { w.write_all(b", ") }
    }
    fn begin_object_value<W: ?Sized + io::Write>(&mut self, w: &mut W) -> io::Result<()> {
        w.write_all(b": ")
    }
    fn begin_array_value<W: ?Sized + io::Write>(
        &mut self,
        w: &mut W,
        first: bool,
    ) -> io::Result<()> {
        if first { Ok(()) } else { w.write_all(b", ") }
    }
}

/// `next --json`'s line for an action.
pub fn action_json(action: &Action) -> String {
    next_json(action, None)
}

/// What `next --json` prints: the action's fields, then `warning` when
/// there is one. Serialized through serde (a `serde_json::Value` would
/// sort the keys, losing the Visual's order: `action` first).
#[derive(serde::Serialize)]
struct NextJson<'a> {
    #[serde(flatten)]
    action: &'a Action,
    #[serde(skip_serializing_if = "Option::is_none")]
    warning: Option<&'a str>,
}

fn next_json(action: &Action, warning: Option<&str>) -> String {
    let mut out = Vec::new();
    let mut ser = serde_json::Serializer::with_formatter(&mut out, Spaced);
    serde::Serialize::serialize(&NextJson { action, warning }, &mut ser)
        .expect("actions serialize");
    String::from_utf8(out).expect("JSON is UTF-8")
}

/// `devlore next <issue> [--json]`: the one next action. Never writes.
pub fn next_cmd(
    agent: &dyn Forge,
    config: &Config,
    policy: PolicyFn<'_>,
    n: u64,
    json: bool,
) -> Result<Output, Failure> {
    let g = gather(agent, config, policy, n)?;
    let ctx = g.ctx(config);
    let action = next(&ctx);
    let bootstrap = g.bootstrap.as_ref().map(|branch| {
        format!(
            "{branch} has no {CONFIG_PATH}: judged with this worktree's identities and \
             devlore's default merge policy; `pr merge` refuses until {branch} has one"
        )
    });
    let stdout = if json {
        format!("{}\n", next_json(&action, bootstrap.as_deref()))
    } else {
        let mut line = format!("#{n} {} · stage {}", g.issue.title, stage(&ctx));
        if let Some(pr) = &g.pr {
            match pr.state {
                CorePrState::Open => line.push_str(&format!(
                    " · PR #{} at {}",
                    pr.number,
                    short(&pr.head, HEAD)
                )),
                CorePrState::Merged => line.push_str(&format!(" · PR #{} merged", pr.number)),
                CorePrState::Closed => line.push_str(&format!(" · PR #{} closed", pr.number)),
            }
        }
        let mut text = format!("{line}\nNext: {}\n", action.describe());
        if let Some(w) = &bootstrap {
            text.push_str(&format!("Warning: {w}\n"));
        }
        text
    };
    Ok(Output {
        stdout,
        stderr: g.policy_stderr(),
        success: true,
    })
}

/// The note shown after a finding in `findings`.
fn finding_note(f: &build_reduce::FindingState) -> Option<String> {
    let first = |s: &str| s.lines().next().unwrap_or("").trim().to_string();
    let note = f.note.as_deref().map(first).filter(|s| !s.is_empty());
    match f.status {
        FindingStatus::Declined => note.map(|n| format!("reason: {n}")),
        FindingStatus::Disputed => note.map(|n| format!("disputed: {n}")),
        FindingStatus::Dropped => f
            .ruling
            .as_ref()
            .map(|(_, reason)| format!("ruling: {}", first(reason))),
        FindingStatus::Open if f.failed_fix_checks > 0 => f
            .fix_check_note
            .as_deref()
            .map(first)
            .filter(|s| !s.is_empty())
            .map(|n| format!("fix check: {n}")),
        _ => None,
    }
}

/// `devlore findings <pr>`: every finding with its state, and the summary
/// line. Never writes.
pub fn findings(
    agent: &dyn Forge,
    config: &Config,
    policy: PolicyFn<'_>,
    pr: u64,
) -> Result<Output, Failure> {
    let g = gather_pr(agent, config, policy, pr)?;
    let build = &g.build;
    let mut stdout = String::new();
    if build.review.is_none() {
        stdout.push_str(&format!("PR #{pr} has no review yet.\n"));
    } else if build.findings.is_empty() {
        stdout.push_str(&format!("PR #{pr} has no findings.\n"));
    } else {
        let rows: Vec<[String; 5]> = build
            .findings
            .iter()
            .map(|f| {
                let mut summary = f.finding.summary.clone();
                if let Some(note) = finding_note(f) {
                    summary.push_str(&format!("  ({note})"));
                }
                [
                    f.finding.id.clone(),
                    f.finding.severity.as_str().to_string(),
                    f.status.as_str().to_string(),
                    format!("{}:{}", f.finding.file, f.finding.line),
                    summary,
                ]
            })
            .collect();
        let header = ["ID", "SEVERITY", "STATE", "WHERE", "SUMMARY"];
        let mins = [7, 10, 11, 27];
        let widths: Vec<usize> = (0..4)
            .map(|i| {
                let longest = rows.iter().map(|r| r[i].chars().count()).max().unwrap_or(0);
                mins[i].max(longest + 2)
            })
            .collect();
        let line = |cells: [&str; 5]| {
            let mut s = String::new();
            for (i, w) in widths.iter().enumerate() {
                s.push_str(&format!("{:<w$}", cells[i]));
            }
            s.push_str(cells[4]);
            s.push('\n');
            s
        };
        stdout.push_str(&line(header));
        for r in &rows {
            stdout.push_str(&line([&r[0], &r[1], &r[2], &r[3], &r[4]]));
        }
    }
    if build.review.is_some() {
        stdout.push_str(&findings_summary(build));
        stdout.push('\n');
    }
    Ok(Output {
        stdout,
        stderr: g.warnings,
        success: true,
    })
}

/// A refusal that lists the guards or gates that failed.
fn guard_failure(
    what: &str,
    failed: &[devlore_core::build::stage::GuardResult],
    tail: &str,
) -> Failure {
    let mut text = format!("error: {what}: ");
    let names: Vec<&str> = failed.iter().map(|g| g.guard.as_str()).collect();
    text.push_str(&format!(
        "{} failed; {tail}",
        plural_names(&names, "guard", "guards")
    ));
    for g in failed {
        text.push_str(&format!("\n  ✗ {}: {}", g.guard, g.detail));
    }
    Failure::Rendered(text)
}

fn plural_names(names: &[&str], one: &str, many: &str) -> String {
    let list = names
        .iter()
        .map(|n| format!("`{n}`"))
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() == 1 {
        format!("{one} {list}")
    } else {
        format!("{many} {list}")
    }
}

/// `devlore stage set <issue> <stage>`: checks the guards on entering the
/// stage and sets its label; refuses naming each guard that failed. The
/// binary refuses it inside a launched agent run, like the human's
/// decisions, before calling it.
pub fn stage_set(
    agent: &dyn Forge,
    config: &Config,
    policy: PolicyFn<'_>,
    n: u64,
    name: &str,
) -> Result<Output, Failure> {
    let target = Stage::from_name(name).ok_or_else(|| {
        let names: Vec<&str> = Stage::ALL.iter().map(|s| s.as_str()).collect();
        fail(format!(
            "no stage named `{name}` (stages: {})",
            names.join(", ")
        ))
    })?;
    let g = gather(agent, config, policy, n)?;
    let ctx = g.ctx(config);
    let current = stage(&ctx);
    let passed = match check_stage(target, &ctx) {
        Ok(passed) => passed,
        Err(failed) => {
            return Err(guard_failure(
                &format!("#{n} can't move from {current} to {target}"),
                &failed,
                "the stage was not changed",
            ));
        }
    };
    sync_stage_labels(agent, config, n, target).map_err(forge_err)?;
    stage_changed(config, &g, labelled_stage(&g.issue.labels), target);
    let mut stdout = format!("#{n} is now in stage {target} (was {current}).\n");
    for g in &passed {
        stdout.push_str(&format!("  ✓ {}: {}\n", g.guard, g.detail));
    }
    Ok(Output {
        stdout,
        stderr: g.policy_stderr(),
        success: true,
    })
}

/// `devlore pr merge <pr> [--head <sha>]`: checks every gate at the head
/// (the PR's, or `head` when the caller pins one), resolves the merger
/// from the target branch's config, and merges through the forge with that
/// head as the expected head. Refuses (exit 1, PR left open) when a gate
/// fails, when a human must approve and hasn't, or when the head moved
/// before the forge merged.
pub fn pr_merge(
    agent: &dyn Forge,
    config: &Config,
    policy: PolicyFn<'_>,
    pr: u64,
    head: Option<&str>,
) -> Result<Output, Failure> {
    let g = gather_pr(agent, config, policy, pr)?;
    let ctx = g.ctx(config);
    let info = g.pr.as_ref().expect("gather_pr found the PR");
    let expected = match head.map(head_arg).transpose()? {
        Some(h) if info.head.starts_with(&h) => info.head.clone(),
        Some(h) => h,
        None => info.head.clone(),
    };
    let decision = merge_decision(&ctx, &expected);
    let mut stdout = format!("Gates for PR #{pr} at {}:\n", short(&expected, HEAD));
    for gate in &decision.gates {
        let mark = if gate.pass { "✓" } else { "✗" };
        stdout.push_str(&format!("  {mark} {}\n", gate.text));
    }
    stdout.push_str(&format!(
        "Merger for {}: {}\n",
        info.base,
        decision.merger.describe(&info.base)
    ));
    if decision.merger.merger == Merger::Human
        && let Some(a) = &decision.human_approval
    {
        let via = a.via.as_deref().unwrap_or("forge");
        stdout.push_str(&format!(
            "Merge approved by {} (via {via}) at {}\n",
            a.by,
            short(&a.head, HEAD)
        ));
    }
    let mut stderr = g.policy_stderr();
    if let Some(branch) = &g.bootstrap {
        stdout.push_str(&format!(
            "Refused: {branch} has no {CONFIG_PATH} (or no such branch), so there is no \
             merge policy to merge by: commit the shared config to {branch} first.\n"
        ));
        return Ok(Output {
            stdout,
            stderr,
            success: false,
        });
    }
    if let Some(refusal) = decision.refusal() {
        stdout.push_str(&refusal.message());
        stdout.push('\n');
        return Ok(Output {
            stdout,
            stderr,
            success: false,
        });
    }
    match agent.merge(pr, decision.method, &decision.expected_head) {
        Ok(_) => {}
        Err(ForgeError::HeadMoved { expected, actual }) => {
            stdout.push_str(&format!(
                "Refused: head moved: the gates were checked at {}, the PR is now at {}; \
                 nothing was merged. Run `devlore next {}`.\n",
                short(&expected, HEAD),
                short(&actual, HEAD),
                g.issue.number
            ));
            return Ok(Output {
                stdout,
                stderr,
                success: false,
            });
        }
        Err(ForgeError::NotMergeable { message } | ForgeError::Forbidden { message }) => {
            stdout.push_str(&format!(
                "Refused: the forge won't merge it: {message}; nothing was merged.\n"
            ));
            stdout.push_str(&protected_merge_hint(config, &info.base, pr, &info.url));
            return Ok(Output {
                stdout,
                stderr,
                success: false,
            });
        }
        Err(e) => return Err(forge_err(e)),
    }
    stdout.push_str(&format!(
        "Merged PR #{pr} at {} ({}).\n",
        short(&expected, HEAD),
        decision.method.as_str()
    ));
    // `Closes #n` only closes issues on merges into the default branch:
    // devlore closes the issue itself after a merge into a milestone
    // branch, with an event linking the PR.
    if info.base != g.target.default_branch {
        match close_issue(
            agent,
            config,
            &g.trust,
            g.issue.number,
            pr,
            &info.base,
            &expected,
        ) {
            Ok(line) => stdout.push_str(&line),
            Err(e) => stderr.push_str(&format!(
                "warning: merged PR #{pr} but could not close #{} ({}); the milestone runner \
                 closes it on its next tick\n",
                g.issue.number,
                failure_text(&e)
            )),
        }
    }
    let tail = settle(agent, config, policy, g.issue.number, &mut stderr)?;
    stdout.push_str(&tail);
    Ok(Output {
        stdout,
        stderr,
        success: true,
    })
}

/// Closes issue `n` after its PR `pr` merged into `base` at `head`: posts
/// `issue_closed` linking the PR (unless a trusted one is there) and
/// closes the issue. Safe to run again: the milestone runner does, for an
/// issue whose PR merged but that is still open.
pub fn close_issue(
    agent: &dyn Forge,
    config: &Config,
    trust: &Trust,
    n: u64,
    pr: u64,
    base: &str,
    head: &str,
) -> Result<String, Failure> {
    let comments = agent.comments(n).map_err(forge_err)?;
    let marks = devlore_core::milestone::marks(&to_reducer(&comments), trust);
    if marks.closed.as_ref().is_none_or(|c| c.pr != pr) {
        let payload = devlore_core::milestone::IssueClosed {
            pr,
            base: base.to_string(),
            head: head.to_string(),
        };
        let comment = event_comment(
            &payload,
            AGENT,
            None,
            format!("Closed: PR #{pr} merged into {base}"),
            format!(
                "PR #{pr} ({}) merged into `{base}` at {}. devlore closes the issue itself: \
                 `Closes #{n}` only closes issues on merges into the default branch.",
                // `forge.url` may carry a user name or token: never post it.
                crate::forge_cmd::redact(&pr_url(config, pr)),
                short(head, HEAD)
            ),
        );
        post(agent, n, &comment)?;
    }
    agent
        .issue_set_state(n, IssueState::Closed)
        .map_err(forge_err)?;
    Ok(format!("Closed #{n}: PR #{pr} merged into {base}.\n"))
}

#[cfg(test)]
mod tests {
    // CodeRabbit review: no credentials in the links presence sends Orca.
    #[test]
    fn links_never_carry_the_credentials_a_forge_url_embeds() {
        use super::without_userinfo;
        assert_eq!(
            without_userinfo("https://bot:s3cret@git.example.com/acme/app"),
            "https://git.example.com/acme/app"
        );
        assert_eq!(
            without_userinfo("https://tok@git.example.com:3000"),
            "https://git.example.com:3000"
        );
        assert_eq!(
            without_userinfo("https://git.example.com/a@b"),
            "https://git.example.com/a@b"
        );
        assert_eq!(without_userinfo("https://github.com"), "https://github.com");
    }

    use super::*;

    #[test]
    fn a_refused_merge_names_the_humans_native_approval_as_the_remedy() {
        let config = Config {
            human: Some(devlore_core::config::model::Human {
                user: Some("david".into()),
                ..Default::default()
            }),
            ..Default::default()
        };
        let hint = protected_merge_hint(&config, "main", 57, "http://h/o/r/pulls/57");
        assert!(
            hint.contains("approval recorded in chat (`devlore pr approve`)"),
            "{hint}"
        );
        assert!(
            hint.contains("Ask `david` to approve PR #57 natively at http://h/o/r/pulls/57"),
            "{hint}"
        );
        assert!(hint.contains("`devlore pr merge 57`"), "{hint}");
        let anyone = protected_merge_hint(&Config::default(), "main", 1, "#1");
        assert!(anyone.contains("natively at #1 "), "{anyone}");
        assert!(anyone.contains("Ask the human to approve"), "{anyone}");
    }

    #[test]
    fn a_refused_merge_hint_never_shows_credentials_from_the_forge_url() {
        let hint = protected_merge_hint(
            &Config::default(),
            "main",
            57,
            "https://david:t0kenS3cret@gitea.test/o/r/pulls/57",
        );
        assert!(!hint.contains("t0kenS3cret"), "{hint}");
        assert!(!hint.contains("david:"), "{hint}");
        assert!(
            hint.contains("natively at https://gitea.test/o/r/pulls/57 "),
            "{hint}"
        );
    }

    #[test]
    fn the_issue_closed_event_never_posts_credentials_from_the_forge_url() {
        use devlore_forge::fake::FakeHub;
        let config = Config {
            forge: Some(devlore_core::config::model::Forge {
                kind: Some(ForgeKind::Gitea),
                url: Some("https://david:t0kenS3cret@gitea.test".into()),
                repo: Some("o/r".into()),
                ..Default::default()
            }),
            identities: None,
            ..Default::default()
        };
        let hub = FakeHub::new();
        let agent = hub.login("agent");
        let n = agent
            .issue_create(&devlore_forge::NewIssue::default())
            .unwrap()
            .number;
        let trust = Trust::new(["agent"], Some("agent"));
        close_issue(&agent, &config, &trust, n, 7, "milestone/v1", "abc1234def").unwrap();
        let body = &agent.comments(n).unwrap()[0].body;
        assert!(
            !body.contains("t0kenS3cret") && !body.contains("david:"),
            "{body}"
        );
        assert!(body.contains("https://gitea.test/o/r/pulls/7"), "{body}");
        assert_eq!(agent.issue_get(n).unwrap().state, IssueState::Closed);
    }

    #[test]
    fn the_issue_is_read_from_the_closes_line() {
        assert_eq!(pr_issue("Closes #42\n\nBuilds the spec."), Some(42));
        assert_eq!(pr_issue("Intro\nCloses #7."), Some(7));
        assert_eq!(pr_issue("Fixes #42"), None);
        assert_eq!(pr_issue("Closes #"), None);
    }
}
