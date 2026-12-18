//! `devlore milestone ...` (issue #14; ADRs 0009, 0030): a milestone builds
//! on its own branch, unattended.
//!
//! | Command | Does | Who |
//! | --- | --- | --- |
//! | [`start`] | Creates `milestone/<slug>` from the default branch and records it in the milestone's devlore block | the human |
//! | [`configure`] | Sets the milestone's merge setting (it can only tighten the branch rule) | the human |
//! | [`status`] | Issues, stages, blockers and live runs, the milestone PR, the runner | anyone |
//! | [`deps_submit`] | Records the sequencer's blocker edges, refusing a cycle | the sequencer |
//! | [`review_submit`] | Records the integration review of the milestone PR | the integration reviewer |
//! | [`run`] | The runner: a tick every `milestone.tick_minutes` | anyone |
//!
//! `start` and `configure` are the human's decisions: the binary refuses
//! them inside a launched agent run.
//!
//! **The runner** is a plain process, not an LLM loop. Each tick reads the
//! milestone's state from the forge and the launcher's run records
//! ([`gather_state`]), asks the pure [`devlore_core::milestone::tick`] what
//! to do, and does it: merges the default branch into the milestone branch
//! at the head it read, closes issues whose PR merged, merges what `pr
//! merge` allows (gates and merger from the target branch's config, at the
//! head it read), starts runs in their own worktrees (at most
//! `milestone.max_parallel_issues` live), and opens the one milestone PR
//! with its integration review. It never merges the milestone PR: that
//! follows the default branch's rule, and a human merges it.
//!
//! Nothing lives in the runner: killing it loses nothing, and a new runner
//! re-derives every decision. One runner per milestone holds
//! `<paths.worktrees>/<repo>/.milestone-<slug>.lock`, so two never act at
//! once; the milestone PR is found on the forge before one is opened.

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, Write};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use devlore_core::build::events::QaVerdict;
use devlore_core::build::inputs::{PrState as CorePrState, short};
use devlore_core::build::merge::{CONFIG_PATH, resolve_merger};
use devlore_core::build::next::Role;
use devlore_core::build::stage::stage;
use devlore_core::config::Config;
use devlore_core::config::model::Merger;
use devlore_core::milestone::{
    self as core_ms, Block, BlockRead, IntegrationReview, IntegrationVerdict, IssueInput, IssuePr,
    IssueStatus, MilestonePr, PrBodyRow, PrStatus, RunRequest, Sequence, SequencerStatus, Start,
    StatusHeader, SyncStatus, TickAction, TickInput, TickPlan,
};
use devlore_core::run::{task_branch, task_prefix};
use devlore_core::spec::reduce::Trust;
use devlore_forge::{
    BranchMerge, BranchStart, Forge, ForgeError, IssueQuery, IssueState, Milestone, MilestoneRef,
    NewPr, Pr, PrQuery, PrState,
};
use fs4::FileExt;

use crate::build_cmd::{self, Gathered, PolicyFn};
use crate::run_cmd::{self, Launch, RunEnv};
use crate::spec_cmd::{AGENT, REVIEWER, event_comment, fail, forge_err, role_agent, to_reducer};
use crate::{Failure, InputFile, Output};

const HEAD: usize = 7;

// ---------------------------------------------------------------------------
// Finding the milestone.

/// The milestone `arg` names: its slug (`v1-editor`), title or number.
pub fn find(forge: &dyn Forge, arg: &str) -> Result<Milestone, Failure> {
    let all = forge.milestone_list().map_err(forge_err)?;
    let mut found: Vec<Milestone> = all
        .into_iter()
        .filter(|m| core_ms::names(arg, &m.title, m.number))
        .collect();
    match found.len() {
        0 => Err(fail(format!(
            "no milestone named `{arg}` (by slug, title or number)"
        ))),
        1 => Ok(found.remove(0)),
        _ => {
            let list: Vec<String> = found
                .iter()
                .map(|m| format!("{} (`{}`)", m.number, m.title))
                .collect();
            Err(fail(format!(
                "`{arg}` names more than one milestone: {}; name it by number",
                list.join(", ")
            )))
        }
    }
}

/// The default branch and its shared config.
struct Base {
    default_branch: String,
    policy: Config,
}

fn base(forge: &dyn Forge, policy: PolicyFn<'_>) -> Result<Base, Failure> {
    let default_branch = build_cmd::default_branch(forge)?;
    let text = forge
        .file_get(&default_branch, CONFIG_PATH)
        .map_err(forge_err)?;
    Ok(Base {
        policy: policy(forge, &default_branch, text.as_deref())?,
        default_branch,
    })
}

/// The config on `branch`, as merge policy is read (ADR 0020).
fn branch_policy(forge: &dyn Forge, policy: PolicyFn<'_>, branch: &str) -> Result<Config, Failure> {
    let text = forge.file_get(branch, CONFIG_PATH).map_err(forge_err)?;
    policy(forge, branch, text.as_deref())
}

/// The milestone's started branch, checked: recorded in a readable block,
/// `<prefix><slug>`, not the default branch, and on the forge.
fn started_branch(forge: &dyn Forge, ms: &Milestone, base: &Base) -> Result<String, Failure> {
    let slug = core_ms::slug(&ms.title);
    let branch = match core_ms::read_block(&ms.description) {
        BlockRead::Valid(Block {
            branch: Some(b), ..
        }) => b,
        BlockRead::Malformed(why) => {
            return Err(fail(format!(
                "milestone `{}`'s devlore block can't be read ({why}): nothing runs until the \
                 human fixes its description",
                ms.title
            )));
        }
        _ => {
            return Err(fail(format!(
                "milestone `{}` isn't started: run `devlore milestone start {slug}`",
                ms.title
            )));
        }
    };
    core_ms::check_branch(
        &branch,
        core_ms::prefix(&base.policy),
        &base.default_branch,
        &ms.title,
    )
    .map_err(|why| fail(format!("milestone `{}`: {why}", ms.title)))?;
    if forge.branch_get(&branch).map_err(forge_err)?.is_none() {
        return Err(fail(format!(
            "milestone `{}` records branch `{branch}`, which isn't on the forge: run `devlore \
             milestone start {slug}`",
            ms.title
        )));
    }
    Ok(branch)
}

// ---------------------------------------------------------------------------
// start, configure

/// `devlore milestone start <m>`: creates `<prefix><slug>` from the default
/// branch's head (or adopts it when it exists) and records it in the
/// milestone's devlore block. Issue PRs in the milestone target it from
/// then on. A human decision: refused in a launched run (by the binary).
pub fn start(agent: &dyn Forge, policy: PolicyFn<'_>, arg: &str) -> Result<Output, Failure> {
    let base = base(agent, policy)?;
    let ms = find(agent, arg)?;
    let slug = core_ms::slug(&ms.title);
    if slug.is_empty() {
        return Err(fail(format!(
            "milestone `{}`'s title has no letters or digits to name its branch after",
            ms.title
        )));
    }
    if !core_ms::branches_enabled(&base.policy) {
        return Err(fail(format!(
            "merge.milestone_branches.enabled is false on {}: milestones don't get a branch",
            base.default_branch
        )));
    }
    let mut block = match core_ms::read_block(&ms.description) {
        BlockRead::Absent => Block::default(),
        BlockRead::Valid(b) => b,
        BlockRead::Malformed(why) => {
            return Err(fail(format!(
                "milestone `{}`'s devlore block can't be read ({why}): remove it from the \
                 milestone's description, then run `devlore milestone start {slug}` again",
                ms.title
            )));
        }
    };
    let prefix = core_ms::prefix(&base.policy);
    let branch = core_ms::branch_name(prefix, &ms.title);
    core_ms::check_branch(&branch, prefix, &base.default_branch, &ms.title).map_err(fail)?;
    if let Some(recorded) = &block.branch
        && *recorded != branch
    {
        return Err(fail(format!(
            "milestone `{}` already records branch `{recorded}`, not `{branch}`: fix its \
             description by hand",
            ms.title
        )));
    }
    // Two milestones never share a branch (two titles with one slug): the
    // other's issues would merge into this one's.
    let owners: Vec<String> = agent
        .milestone_list()
        .map_err(forge_err)?
        .into_iter()
        .filter(|m| m.number != ms.number)
        .filter(|m| core_ms::read_block(&m.description).branch() == Some(branch.as_str()))
        .map(|m| format!("`{}` (#{})", m.title, m.number))
        .collect();
    if !owners.is_empty() {
        return Err(fail(format!(
            "branch `{branch}` is already milestone {}'s: rename milestone `{}` so its slug \
             differs; nothing was changed",
            owners.join(", "),
            ms.title
        )));
    }
    let (sha, how) = match agent.branch_get(&branch).map_err(forge_err)? {
        // Recorded already: `start` ran before.
        Some(b) if block.branch.is_some() => (b.sha, "already existed".to_string()),
        // A branch of that name nobody recorded: adopt it only when it has
        // nothing the default branch lacks, so the milestone starts at the
        // default branch's work and no one else's.
        Some(b) => {
            let extra = agent
                .compare(&base.default_branch, &b.sha)
                .map_err(forge_err)?
                .ahead_by;
            if extra > 0 {
                return Err(fail(format!(
                    "branch `{branch}` already exists with {extra} commit{} {} lacks: \
                     milestone `{}` doesn't start on it. Remove or rename the branch, then run \
                     `devlore milestone start {slug}` again",
                    if extra == 1 { "" } else { "s" },
                    base.default_branch,
                    ms.title
                )));
            }
            (b.sha, "already existed".to_string())
        }
        None => {
            let made = agent
                .branch_create(&branch, &BranchStart::From(base.default_branch.clone()))
                .map_err(forge_err)?;
            (made.sha, format!("from {}", base.default_branch))
        }
    };
    if block.branch.as_deref() != Some(branch.as_str()) {
        block.branch = Some(branch.clone());
        agent
            .milestone_edit(
                &MilestoneRef::Number(ms.number),
                &core_ms::write_block(&ms.description, &block),
            )
            .map_err(forge_err)?;
    }
    Ok(Output::ok(format!(
        "Started milestone {slug}: branch {branch} at {} ({how}).\nIssue PRs in milestone \
         `{}` now target {branch}.\nRun it with: devlore milestone run {slug}\n",
        short(&sha, HEAD),
        ms.title
    )))
}

/// `devlore milestone configure <m> --merge agent|human`: records the
/// milestone's merge setting. It can only tighten the milestone branch's
/// rule, unless the rule lists `milestone` in `allow_agent_when` (ADR
/// 0008): the output says what it resolves to. A human decision: refused
/// in a launched run (by the binary).
pub fn configure(
    agent: &dyn Forge,
    policy: PolicyFn<'_>,
    arg: &str,
    merger: Merger,
) -> Result<Output, Failure> {
    let base = base(agent, policy)?;
    let ms = find(agent, arg)?;
    let slug = core_ms::slug(&ms.title);
    let mut block = match core_ms::read_block(&ms.description) {
        BlockRead::Absent => Block::default(),
        BlockRead::Valid(b) => b,
        BlockRead::Malformed(why) => {
            return Err(fail(format!(
                "milestone `{}`'s devlore block can't be read ({why}): remove it from the \
                 milestone's description, then configure it again",
                ms.title
            )));
        }
    };
    block.merge = Some(merger);
    agent
        .milestone_edit(
            &MilestoneRef::Number(ms.number),
            &core_ms::write_block(&ms.description, &block),
        )
        .map_err(forge_err)?;
    // The recorded branch only when it passes the checks every target
    // does; otherwise the branch `start` would make.
    let prefix = core_ms::prefix(&base.policy);
    let mut note = String::new();
    let branch = match &block.branch {
        Some(b) => match core_ms::check_branch(b, prefix, &base.default_branch, &ms.title) {
            Ok(()) => b.clone(),
            Err(why) => {
                let made = core_ms::branch_name(prefix, &ms.title);
                note = format!(
                    "Note: {why}; its rules are read for `{made}` instead, and nothing targets \
                     `{b}` until the description is fixed by hand.\n"
                );
                made
            }
        },
        None => core_ms::branch_name(prefix, &ms.title),
    };
    let rules = match agent.branch_get(&branch).map_err(forge_err)? {
        Some(_) => branch_policy(agent, policy, &branch)?,
        None => base.policy.clone(),
    };
    let resolved = resolve_merger(&rules, &branch, Some(merger), None);
    Ok(Output::ok(format!(
        "Milestone {slug}: merge: {}\nIssue PRs into {branch} merge as: {}\n{note}",
        merger.as_str(),
        resolved.describe(&branch)
    )))
}

// ---------------------------------------------------------------------------
// deps submit, review submit

/// `devlore milestone deps submit <m> --file deps.json`: the sequencer's
/// blocker edges, `{"edges": [{"issue": 45, "blocked_by": [43, 44]}]}`.
/// Edges may only join the milestone's issues; existing and proposed edges
/// together must not make a cycle. A refusal adds nothing. Then a
/// `sequence` event on each open issue of the milestone records that the
/// sequencer has ordered it (an empty list orders them as independent).
pub fn deps_submit(
    agent: &dyn Forge,
    config: &Config,
    arg: &str,
    file: &InputFile,
) -> Result<Output, Failure> {
    let refused = |why: String| {
        Failure::Rendered(format!(
            "error: {} was refused; nothing was added:\n  {why}",
            file.name
        ))
    };
    let proposed = core_ms::parse_deps(&file.text).map_err(refused)?;
    let ms = find(agent, arg)?;
    let issues = agent
        .issue_list(&IssueQuery {
            milestone: Some(ms.number),
            ..IssueQuery::default()
        })
        .map_err(forge_err)?;
    let members: BTreeSet<u64> = issues.iter().map(|i| i.number).collect();
    let mut existing = Vec::new();
    for n in &members {
        for b in agent.blockers(*n).map_err(forge_err)? {
            if members.contains(&b) {
                existing.push(core_ms::Edge {
                    issue: *n,
                    blocked_by: b,
                });
            }
        }
    }
    let new =
        core_ms::check_deps(&members, &existing, &proposed).map_err(|r| refused(r.message()))?;
    for e in &new {
        agent
            .add_blocker(e.issue, e.blocked_by)
            .map_err(forge_err)?;
    }
    let open: Vec<u64> = issues
        .iter()
        .filter(|i| i.state == IssueState::Open)
        .map(|i| i.number)
        .collect();
    let payload = Sequence {
        milestone: ms.number,
        issues: open.clone(),
        edges: proposed.iter().map(|e| [e.issue, e.blocked_by]).collect(),
    };
    let described: Vec<String> = proposed
        .iter()
        .map(|e| format!("#{} blocked by #{}", e.issue, e.blocked_by))
        .collect();
    let body = if described.is_empty() {
        "No blocker edges: the issues build in any order.".to_string()
    } else {
        described
            .iter()
            .map(|d| format!("- {d}"))
            .collect::<Vec<_>>()
            .join("\n")
    };
    let sequencer = role_agent(config, Role::Sequencer.as_str());
    for n in &open {
        let comment = event_comment(
            &payload,
            AGENT,
            sequencer,
            format!("Sequenced milestone {}", core_ms::slug(&ms.title)),
            body.clone(),
        );
        agent.comment_create(*n, &comment).map_err(forge_err)?;
    }
    let list: Vec<String> = open.iter().map(|n| format!("#{n}")).collect();
    Ok(Output::ok(format!(
        "Recorded {} for milestone {}{}\nSequenced: {}\n",
        match new.len() {
            1 => "1 new edge".to_string(),
            n => format!("{n} new edges"),
        },
        core_ms::slug(&ms.title),
        if described.is_empty() {
            String::new()
        } else {
            format!(": {}", described.join(", "))
        },
        if list.is_empty() {
            "no open issues".to_string()
        } else {
            list.join(", ")
        }
    )))
}

/// The open milestone PR: from the milestone branch into the default
/// branch, the newest when there are several.
fn open_milestone_pr(
    forge: &dyn Forge,
    branch: &str,
    default: &str,
) -> Result<Option<Pr>, Failure> {
    let prs = forge
        .pr_list(&PrQuery {
            head: Some(branch.to_string()),
            base: Some(default.to_string()),
            open_only: true,
        })
        .map_err(forge_err)?;
    Ok(prs.into_iter().max_by_key(|p| p.number))
}

/// `devlore milestone review submit <m> --head <sha> --verdict
/// passed|changes --notes notes.md`: the integration review of the open
/// milestone PR at the head the reviewer saw, as the reviewer identity.
#[allow(clippy::too_many_arguments)]
pub fn review_submit(
    agent: &dyn Forge,
    reviewer: &dyn Forge,
    config: &Config,
    policy: PolicyFn<'_>,
    arg: &str,
    head: &str,
    verdict: IntegrationVerdict,
    notes: &InputFile,
) -> Result<Output, Failure> {
    let text = notes.text.trim().to_string();
    if text.is_empty() {
        return Err(fail(format!(
            "{} is empty; nothing was written",
            notes.name
        )));
    }
    let seen = head.trim().to_ascii_lowercase();
    if seen.len() < HEAD || !seen.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(fail(format!(
            "--head `{}`: give the milestone PR's head, at least its first {HEAD} hex digits",
            head.trim()
        )));
    }
    let base = base(agent, policy)?;
    let ms = find(agent, arg)?;
    let branch = started_branch(agent, &ms, &base)?;
    let pr = open_milestone_pr(agent, &branch, &base.default_branch)?.ok_or_else(|| {
        fail(format!(
            "milestone {} has no open milestone PR; nothing was written",
            core_ms::slug(&ms.title)
        ))
    })?;
    if !pr.head_sha.starts_with(&seen) {
        return Err(fail(format!(
            "milestone PR #{} is at {}, not {seen}: the head moved since you read it; \
             nothing was written",
            pr.number,
            short(&pr.head_sha, HEAD)
        )));
    }
    let who = role_agent(config, Role::IntegrationReviewer.as_str());
    let payload = IntegrationReview {
        head: pr.head_sha.clone(),
        verdict,
        agent: who.map(str::to_string),
    };
    let said = match verdict {
        IntegrationVerdict::Passed => "passed",
        IntegrationVerdict::Changes => "changes requested",
    };
    let at = short(&pr.head_sha, HEAD).to_string();
    let comment = event_comment(
        &payload,
        REVIEWER,
        who,
        format!("Integration review at {at}: {said}"),
        text,
    );
    reviewer
        .comment_create(pr.number, &comment)
        .map_err(forge_err)?;
    let mut stderr = String::new();
    let body = core_ms::replace_integration_line(
        &pr.body,
        &core_ms::integration_line(who, &format!("{said} at {at}")),
    );
    if let Err(e) = agent.pr_edit_body(pr.number, &body) {
        stderr.push_str(&format!(
            "warning: could not update PR #{}'s integration review line ({e}); the event is \
             recorded\n",
            pr.number
        ));
    }
    Ok(Output {
        stdout: format!(
            "Recorded the integration review of milestone PR #{} at {at}: {said}.\n",
            pr.number
        ),
        stderr,
        success: true,
    })
}

// ---------------------------------------------------------------------------
// Gathering a milestone's state.

/// What a runner or `status` acts on.
pub struct Ctx<'a> {
    /// The agent identity's handle.
    pub agent: &'a dyn Forge,
    pub config: &'a Config,
    pub policy: PolicyFn<'a>,
    pub env: &'a RunEnv,
    /// The milestone, as the command named it.
    pub milestone: &'a str,
}

/// The milestone's state this tick.
pub struct State {
    pub number: u64,
    pub title: String,
    pub slug: String,
    pub branch: String,
    pub default_branch: String,
    /// Who merges issue PRs into the milestone branch, as resolved.
    pub merger: Merger,
    pub input: TickInput,
    /// Every issue's build state.
    pub gathered: BTreeMap<u64, Gathered>,
    /// Issues whose state couldn't be read: (issue, title, why).
    pub unreadable: Vec<(u64, String, String)>,
    /// Why live runs couldn't be read, if they couldn't (no
    /// `paths.worktrees`, say).
    pub runs_note: Option<String>,
}

/// How many issues are gathered at once.
const GATHER_THREADS: usize = 8;

/// Reads the milestone's state from the forge and the launcher's run
/// records. Every per-issue read happens in threads; nothing is written.
pub fn gather_state(ctx: &Ctx<'_>) -> Result<State, Failure> {
    let forge = ctx.agent;
    let base = base(forge, ctx.policy)?;
    let ms = find(forge, ctx.milestone)?;
    let slug = core_ms::slug(&ms.title);
    let branch = started_branch(forge, &ms, &base)?;
    let main_head = forge
        .branch_get(&base.default_branch)
        .map_err(forge_err)?
        .ok_or_else(|| {
            fail(format!(
                "the default branch `{}` is gone",
                base.default_branch
            ))
        })?
        .sha;
    // Pinned to the head just read: the sync merges exactly it.
    let upstream = forge.compare(&branch, &main_head).map_err(forge_err)?;
    let ahead = forge
        .compare(&base.default_branch, &branch)
        .map_err(forge_err)?
        .ahead_by;
    let rules = branch_policy(forge, ctx.policy, &branch)?;
    let merger = resolve_merger(
        &rules,
        &branch,
        core_ms::read_block(&ms.description).merge_setting(),
        None,
    )
    .merger;

    let issues = forge
        .issue_list(&IssueQuery {
            milestone: Some(ms.number),
            ..IssueQuery::default()
        })
        .map_err(forge_err)?;
    let members: BTreeSet<u64> = issues.iter().map(|i| i.number).collect();

    // Each issue's build state and blockers, in threads.
    type Read = (Result<Gathered, Failure>, Result<Vec<u64>, Failure>);
    let mut read: Vec<(u64, String, Read)> = Vec::new();
    for chunk in issues.chunks(GATHER_THREADS) {
        let results: Vec<(u64, String, Read)> = std::thread::scope(|scope| {
            let handles: Vec<_> = chunk
                .iter()
                .map(|issue| {
                    let n = issue.number;
                    scope.spawn(move || {
                        let g = build_cmd::gather(forge, ctx.config, ctx.policy, n);
                        let b = forge.blockers(n).map_err(forge_err);
                        (g, b)
                    })
                })
                .collect();
            chunk
                .iter()
                .zip(handles)
                .map(|(issue, h)| {
                    (
                        issue.number,
                        issue.title.clone(),
                        h.join().expect("a gather thread panicked"),
                    )
                })
                .collect()
        });
        read.extend(results);
    }

    let mut gathered = BTreeMap::new();
    let mut blockers: BTreeMap<u64, Vec<u64>> = BTreeMap::new();
    let mut unreadable = Vec::new();
    for (n, title, (g, b)) in read {
        match (g, b) {
            (Ok(g), Ok(b)) => {
                gathered.insert(n, g);
                blockers.insert(n, b);
            }
            (Err(e), _) | (_, Err(e)) => unreadable.push((n, title, failure_text(&e))),
        }
    }
    let blocking: BTreeSet<u64> = blockers.values().flatten().copied().collect();

    let mut outside = BTreeMap::new();
    for b in blockers.values().flatten() {
        if !members.contains(b) && !outside.contains_key(b) {
            let closed = forge
                .issue_get(*b)
                .map(|i| i.state == IssueState::Closed)
                .unwrap_or(false);
            outside.insert(*b, closed);
        }
    }

    // Every member's worktree, open or closed, readable or not, counts
    // against the cap; a worktree whose run can't be checked stops starts.
    let mut runs_note = None;
    let mut live = |n: u64| match run_cmd::live_run(ctx.config, ctx.env, n) {
        Ok(run) => run,
        Err(e) => {
            runs_note.get_or_insert_with(|| failure_text(&e));
            None
        }
    };
    let mut other_live = 0;
    for (n, _, _) in &unreadable {
        if live(*n).is_some() {
            other_live += 1;
        }
    }

    let upstream_files: BTreeSet<&str> = upstream.files.iter().map(String::as_str).collect();
    let mut inputs = Vec::new();
    for (n, g) in &gathered {
        let ctx_b = g.ctx(ctx.config);
        let next = devlore_core::build::next(&ctx_b);
        let marks = core_ms::marks(&to_reducer(&g.issue_comments), &g.trust);
        let open = g.issue.state == IssueState::Open;
        let pr = match &g.pr {
            None => None,
            Some(p) => {
                let (head_ref, files, has_upstream) = if p.state == CorePrState::Open {
                    let raw = forge.pr_get(p.number).map_err(forge_err)?;
                    let files = if upstream.ahead_by > 0 && p.base == branch {
                        forge.pr_files(p.number).map_err(forge_err)?
                    } else {
                        Vec::new()
                    };
                    let touches = (upstream.truncated && upstream.ahead_by > 0)
                        || files.iter().any(|f| upstream_files.contains(f.as_str()));
                    let has_upstream = touches
                        && forge
                            .compare(&p.head, &main_head)
                            .map_err(forge_err)?
                            .ahead_by
                            == 0;
                    (raw.head_ref, files, has_upstream)
                } else {
                    (String::new(), Vec::new(), false)
                };
                Some(IssuePr {
                    number: p.number,
                    head: p.head.clone(),
                    head_ref,
                    base: p.base.clone(),
                    state: p.state,
                    files,
                    has_upstream,
                })
            }
        };
        let own = blockers.get(n).cloned().unwrap_or_default();
        inputs.push(IssueInput {
            number: *n,
            title: g.issue.title.clone(),
            open,
            spec_approved: ctx_b.spec_approved(),
            spec_hash: g.hash.clone(),
            sequenced: marks.sequenced_in(ms.number) || !own.is_empty() || blocking.contains(n),
            blockers: own,
            next,
            stage: stage(&ctx_b),
            pr,
            live: live(*n),
            requests: marks.requests,
            task_branch: task_branch(task_prefix(ctx.config), *n, &g.issue.title),
        });
    }

    // The milestone PR.
    let prs = forge
        .pr_list(&PrQuery {
            head: Some(branch.clone()),
            base: Some(base.default_branch.clone()),
            open_only: false,
        })
        .map_err(forge_err)?;
    let merged_pr = prs
        .iter()
        .filter(|p| p.state == PrState::Merged)
        .map(|p| p.number)
        .max();
    let milestone_pr = match prs
        .iter()
        .filter(|p| p.state == PrState::Open)
        .max_by_key(|p| p.number)
    {
        None => None,
        Some(p) => {
            let comments = forge.comments(p.number).map_err(forge_err)?;
            let marks = core_ms::marks(&to_reducer(&comments), &Trust::from_config(&base.policy));
            Some(MilestonePr {
                number: p.number,
                head: p.head_sha.clone(),
                review: marks.review_at(&p.head_sha),
                live: live(p.number),
                requests: marks.requests,
            })
        }
    };

    let input = TickInput {
        milestone: slug.clone(),
        branch: branch.clone(),
        default_branch: base.default_branch.clone(),
        max_parallel: core_ms::max_parallel(&rules),
        behind: upstream.ahead_by,
        ahead,
        upstream_head: main_head,
        upstream_files_truncated: upstream.truncated,
        upstream_files: upstream.files,
        sync_by_agent: merger == Merger::Agent,
        issues: inputs,
        outside_blockers: outside,
        other_live,
        runs_unknown: runs_note.is_some(),
        milestone_pr,
        merged_pr,
    };
    Ok(State {
        number: ms.number,
        title: ms.title,
        slug,
        branch,
        default_branch: base.default_branch,
        merger,
        input,
        gathered,
        unreadable,
        runs_note,
    })
}

fn failure_text(f: &Failure) -> String {
    match f {
        Failure::Message(m) | Failure::Rendered(m) => m.clone(),
        Failure::Silent => "failed".into(),
    }
}

/// The tick's plan, with issues devlore couldn't read held back: they
/// keep the milestone PR from opening, and show as waiting on the human.
fn plan(state: &State) -> TickPlan {
    let mut plan = core_ms::tick(&state.input);
    if !state.unreadable.is_empty() {
        plan.actions
            .retain(|a| !matches!(a, TickAction::OpenMilestonePr { .. }));
        if plan.milestone_pr == PrStatus::Opening || plan.milestone_pr == PrStatus::Empty {
            plan.milestone_pr = PrStatus::NotYet;
        }
        for (n, title, why) in &state.unreadable {
            plan.rows.push(core_ms::Row {
                number: *n,
                title: title.clone(),
                stage: "awaiting-human".into(),
                blocked_by: Vec::new(),
                status: IssueStatus::Human(format!("can't read it: {why}")),
            });
        }
        plan.rows.sort_by_key(|r| r.number);
    }
    plan
}

// ---------------------------------------------------------------------------
// status

/// `devlore milestone status <m>`: issues, stages, blockers and live runs
/// with their logs, the milestone PR, and the runner. Never writes.
pub fn status(ctx: &Ctx<'_>) -> Result<Output, Failure> {
    let state = gather_state(ctx)?;
    let plan = plan(&state);
    let header = StatusHeader {
        milestone: state.slug.clone(),
        branch: state.branch.clone(),
        default_branch: state.default_branch.clone(),
        behind: state.input.behind,
        merger: state.merger.as_str().to_string(),
        runner: runner_line(ctx, &state.slug),
    };
    let mut stdout = core_ms::render_status(&header, &plan);
    if let Some(note) = &state.runs_note {
        stdout.push_str(&format!("Runs unknown: {note}\n"));
    }
    Ok(Output::ok(stdout))
}

/// `Next tick in 4m`, or how to start a runner.
fn runner_line(ctx: &Ctx<'_>, slug: &str) -> String {
    let start = format!("No runner: start one with `devlore milestone run {slug}`");
    let Ok(path) = run_cmd::runner_lock_path(ctx.config, ctx.env, slug, false) else {
        return start;
    };
    let Ok(file) = File::open(&path) else {
        return start;
    };
    // A shared lock, for an instant: a runner holds the exclusive one. A
    // runner starting meanwhile waits that instant out (see
    // `RunnerLock::acquire`), so status never makes it refuse.
    match FileExt::try_lock_shared(&file) {
        Err(fs4::TryLockError::WouldBlock) => {}
        _ => return start,
    }
    let mut text = String::new();
    let _ = (&file).read_to_string(&mut text);
    let info: Option<RunnerInfo> = serde_json::from_str(&text).ok();
    match info.and_then(|i| i.next_tick) {
        Some(at) => match devlore_launch::process::seconds_since(&at) {
            Some(s) if s < 0 => format!("Next tick in {}", age(-s)),
            _ => "A tick is running".to_string(),
        },
        None => "A tick is running".to_string(),
    }
}

fn age(seconds: i64) -> String {
    devlore_core::run::ago_short(seconds)
        .trim_end_matches(" ago")
        .to_string()
}

// ---------------------------------------------------------------------------
// The runner.

/// What the runner's lock file holds, for `status`.
#[derive(serde::Serialize, serde::Deserialize)]
struct RunnerInfo {
    pid: u32,
    #[serde(default)]
    next_tick: Option<String>,
}

/// How many times (100 ms apart) a runner tries the lock before deciding
/// another runner holds it.
const LOCK_TRIES: u32 = 10;

/// The one runner of a milestone: an exclusive lock on its lock file, held
/// while it runs and freed by the OS however it ends.
pub struct RunnerLock {
    file: File,
}

impl RunnerLock {
    /// Takes the lock, or refuses when another runner holds it.
    pub fn acquire(ctx: &Ctx<'_>, slug: &str) -> Result<RunnerLock, Failure> {
        let path = run_cmd::runner_lock_path(ctx.config, ctx.env, slug, true)?;
        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&path)
            .map_err(|e| fail(format!("could not open {}: {e}", path.display())))?;
        // A `status` probing the lock holds a shared lock for an instant:
        // try for a moment before deciding another runner holds it.
        let mut tries = 0;
        let locked = loop {
            match FileExt::try_lock(&file) {
                Err(fs4::TryLockError::WouldBlock) if tries < LOCK_TRIES => {
                    tries += 1;
                    std::thread::sleep(Duration::from_millis(100));
                }
                other => break other,
            }
        };
        match locked {
            Ok(()) => {}
            Err(fs4::TryLockError::WouldBlock) => {
                let mut text = String::new();
                let _ = (&file).read_to_string(&mut text);
                let pid = serde_json::from_str::<RunnerInfo>(&text)
                    .map(|i| format!(" (pid {})", i.pid))
                    .unwrap_or_default();
                return Err(fail(format!(
                    "refused: another runner is running milestone {slug}{pid}: one runner per \
                     milestone"
                )));
            }
            Err(fs4::TryLockError::Error(e)) => {
                return Err(fail(format!("could not lock {}: {e}", path.display())));
            }
        }
        let lock = RunnerLock { file };
        lock.write(None);
        Ok(lock)
    }

    /// Records the pid and when the next tick is, for `status`.
    fn write(&self, next_tick: Option<String>) {
        let info = RunnerInfo {
            pid: std::process::id(),
            next_tick,
        };
        let text = serde_json::to_string(&info).unwrap_or_default();
        let mut f = &self.file;
        let _ = f.set_len(0);
        let _ = f.rewind();
        let _ = f.write_all(text.as_bytes());
    }
}

/// What one tick did: its plan and its log lines.
pub struct TickReport {
    pub plan: TickPlan,
    pub lines: Vec<String>,
}

/// One tick, holding the milestone's runner lock for it (refused while a
/// runner holds it).
pub fn tick(ctx: &Ctx<'_>) -> Result<TickReport, Failure> {
    let slug = core_ms::slug(&find(ctx.agent, ctx.milestone)?.title);
    let _lock = RunnerLock::acquire(ctx, &slug)?;
    tick_locked(ctx)
}

/// `HH:MM` now, in UTC.
fn clock() -> String {
    let now = devlore_launch::process::now().rfc3339;
    now.get(11..16).unwrap_or("--:--").to_string()
}

/// The test hook for a runner killed mid-tick (AC13): with
/// `DEVLORE_TEST_RUNNER_ABORT_AFTER_START` set, starts happen one at a time
/// and the process aborts right after the first one, as a `kill -9` would
/// end it. Debug builds with `test-fake-forge` only.
#[cfg(all(feature = "test-fake-forge", debug_assertions))]
fn abort_after_start() -> bool {
    std::env::var_os("DEVLORE_TEST_RUNNER_ABORT_AFTER_START").is_some()
}

#[cfg(not(all(feature = "test-fake-forge", debug_assertions)))]
fn abort_after_start() -> bool {
    false
}

/// One tick: gather, plan, act. The caller holds the runner lock.
fn tick_locked(ctx: &Ctx<'_>) -> Result<TickReport, Failure> {
    let state = gather_state(ctx)?;
    let plan = plan(&state);
    let mut lines: Vec<String> = Vec::new();
    let mut log = |text: String| lines.push(format!("{}  {text}", clock()));
    let agent = ctx.agent;

    // Sync, closes and merges, in the plan's order.
    let mut starts: Vec<Start> = Vec::new();
    let mut open_pr: Option<bool> = None;
    let mut done: BTreeSet<u64> = BTreeSet::new();
    // Whether this tick's sync of the default branch failed (moved, a
    // conflict, an error): then no issue PR merges this tick, since the
    // plan assumed the milestone branch had the default branch's head.
    let mut sync_failed = false;
    for action in &plan.actions {
        match action {
            TickAction::SyncUpstream { head } => {
                let message = format!(
                    "Merge {} into {} (devlore milestone runner)",
                    state.default_branch, state.branch
                );
                let merged =
                    agent.branch_merge(&state.branch, &state.default_branch, head, &message);
                sync_failed = !matches!(
                    merged,
                    Ok(BranchMerge::Merged { .. } | BranchMerge::UpToDate)
                );
                let line = match merged {
                    Ok(BranchMerge::Merged { sha }) => format!(
                        "tick: merged {} into {} (at {}){}",
                        state.default_branch,
                        state.branch,
                        short(head, HEAD),
                        if sha.is_empty() {
                            String::new()
                        } else {
                            format!(", now {}", short(&sha, HEAD))
                        }
                    ),
                    Ok(BranchMerge::UpToDate) => {
                        format!(
                            "tick: {} is up to date with {}",
                            state.branch, state.default_branch
                        )
                    }
                    Ok(BranchMerge::Conflict) => format!(
                        "tick: {} conflicts with work already merged into {}: no open PR touches \
                         it, so a human resolves it; {} is unchanged",
                        state.default_branch, state.branch, state.branch
                    ),
                    Err(ForgeError::HeadMoved { .. }) => format!(
                        "tick: {} moved since it was read: it merges on the next tick",
                        state.default_branch
                    ),
                    Err(e) => format!(
                        "tick: could not merge {} into {}: {e}",
                        state.default_branch, state.branch
                    ),
                };
                log(line);
            }
            TickAction::Close { issue, pr } => {
                done.insert(*issue);
                let line = match state.gathered.get(issue) {
                    Some(g) => {
                        let (base, head) =
                            g.pr.as_ref()
                                .map(|p| (p.base.clone(), p.head.clone()))
                                .unwrap_or_default();
                        match build_cmd::close_issue(
                            agent, ctx.config, &g.trust, *issue, *pr, &base, &head,
                        ) {
                            Ok(_) => format!("#{issue} PR #{pr} merged → closed #{issue}"),
                            Err(e) => format!(
                                "#{issue} PR #{pr} merged → could not close #{issue}: {}",
                                failure_text(&e)
                            ),
                        }
                    }
                    None => format!("#{issue}: not read this tick"),
                };
                log(line);
            }
            TickAction::Merge { issue, pr, head } => {
                done.insert(*issue);
                if sync_failed {
                    log(format!(
                        "#{issue} next: merge → held: merging {} into {} didn't go through \
                         this tick; PR #{pr} merges on a later tick",
                        state.default_branch, state.branch
                    ));
                    continue;
                }
                let out = build_cmd::pr_merge(agent, ctx.config, ctx.policy, *pr, Some(head));
                let line = match out {
                    Ok(o) if o.success => format!(
                        "#{issue} next: merge → merged PR #{pr} into {}, closed #{issue}",
                        state.branch
                    ),
                    Ok(o) => format!(
                        "#{issue} next: merge → {}",
                        o.stdout
                            .lines()
                            .rev()
                            .find(|l| l.starts_with("Refused"))
                            .unwrap_or("refused")
                    ),
                    Err(e) => format!("#{issue} next: merge → {}", failure_text(&e)),
                };
                log(line);
            }
            TickAction::Start(s) => starts.push((**s).clone()),
            TickAction::OpenMilestonePr { review } => open_pr = Some(*review),
        }
    }

    // Starts: each in its own worktree, in threads; git runs one at a time.
    let git = Mutex::new(());
    let launches: Vec<(Start, Result<run_cmd::Launched, Failure>)> = if abort_after_start() {
        let mut out = Vec::new();
        for s in starts {
            let r = launch(ctx, &s, &git);
            if r.is_ok() {
                std::process::abort();
            }
            out.push((s, r));
        }
        out
    } else {
        std::thread::scope(|scope| {
            let handles: Vec<_> = starts
                .iter()
                .map(|s| {
                    let git = &git;
                    scope.spawn(move || launch(ctx, s, git))
                })
                .collect();
            starts
                .iter()
                .cloned()
                .zip(handles)
                .map(|(s, h)| (s, h.join().expect("a start thread panicked")))
                .collect()
        })
    };
    for (s, result) in launches {
        log(start_line(&s, &result));
        if result.is_ok() {
            record_request(agent, &s);
        }
        done.insert(s.worktree);
    }

    // The milestone PR.
    if let Some(review) = open_pr {
        match open_the_milestone_pr(ctx, &state) {
            Ok(pr) => {
                log(format!(
                    "opened milestone PR #{} into {}",
                    pr.number, state.default_branch
                ));
                if review {
                    let mut action = devlore_core::build::next::RunRole {
                        role: Role::IntegrationReviewer,
                        mode: None,
                        agent: None,
                        via: None,
                        issue: pr.number,
                        pr: Some(pr.number),
                        head: Some(pr.head_sha.clone()),
                        last_reviewed_head: None,
                        findings: Vec::new(),
                        checks: Vec::new(),
                        upstream: None,
                        milestone: None,
                    };
                    action.milestone = Some(state.slug.clone());
                    let s = Start {
                        worktree: pr.number,
                        branch: state.branch.clone(),
                        base: state.default_branch.clone(),
                        key: format!("integration-reviewer:{}", pr.head_sha),
                        action,
                    };
                    let result = launch(ctx, &s, &git);
                    log(start_line(&s, &result));
                    if result.is_ok() {
                        record_request(agent, &s);
                    }
                }
            }
            Err(e) => log(format!(
                "could not open the milestone PR: {}",
                failure_text(&e)
            )),
        }
    }

    // Everything else, as status says it.
    if let SyncStatus::Held { prs, .. } = &plan.sync {
        let list: Vec<String> = prs
            .iter()
            .map(|(n, pr)| format!("PR #{pr} (#{n})"))
            .collect();
        log(format!(
            "tick: merging {} into {} held: {} touch files {} changed",
            state.default_branch,
            state.branch,
            list.join(", "),
            state.default_branch
        ));
    }
    if let SyncStatus::NeedsHuman { .. } = &plan.sync {
        log(format!(
            "tick: merging {} into {} needs a human: the merger for {} is human",
            state.default_branch, state.branch, state.branch
        ));
    }
    match &plan.sequencer {
        SequencerStatus::Running { issues, host } => log(format!(
            "#{host} sequencer for {} still live",
            hashes(issues)
        )),
        SequencerStatus::Stuck { issues, .. } => log(format!(
            "sequencer for {} ran twice without recording edges: waiting on human",
            hashes(issues)
        )),
        _ => {}
    }
    for row in &plan.rows {
        if done.contains(&row.number) {
            continue;
        }
        let n = row.number;
        let line = match &row.status {
            IssueStatus::Live(run) => format!("tick: #{n} run still live ({})", run.who()),
            IssueStatus::Blocked(by) => format!("#{n} blocked by {}", hashes(by)),
            IssueStatus::Human(why) => format!("#{n} waiting on human: {why}"),
            IssueStatus::Queued(a) => format!(
                "#{n} next: {} → queued (milestone.max_parallel_issues: {})",
                who_of(a),
                state.input.max_parallel
            ),
            IssueStatus::Waiting(on) => format!("#{n} waiting on {on}"),
            IssueStatus::Unsequenced => format!("#{n} waiting on the sequencer"),
            IssueStatus::Spec => format!("#{n} waiting on spec approval"),
            _ => continue,
        };
        log(line);
    }
    if open_pr.is_none()
        && let Some(line) = core_ms::pr_line(&plan.milestone_pr, &state.default_branch)
        && !matches!(plan.milestone_pr, PrStatus::StartingReview { .. })
    {
        log(line);
    }
    Ok(TickReport { plan, lines })
}

fn hashes(list: &[u64]) -> String {
    list.iter()
        .map(|n| format!("#{n}"))
        .collect::<Vec<_>>()
        .join(", ")
}

fn who_of(a: &devlore_core::build::next::RunRole) -> String {
    match a.mode {
        Some(m) => format!("{} {}", a.role.as_str(), m.as_str()),
        None => a.role.as_str().to_string(),
    }
}

fn launch(ctx: &Ctx<'_>, s: &Start, git: &Mutex<()>) -> Result<run_cmd::Launched, Failure> {
    run_cmd::launch(
        ctx.config,
        ctx.env,
        &Launch {
            worktree: s.worktree,
            branch: s.branch.clone(),
            base: s.base.clone(),
            action: s.action.clone(),
            // The integration review checks the milestone PR's head itself,
            // never whatever an older run left in its worktree.
            checkout: match s.action.role {
                Role::IntegrationReviewer => s.action.head.clone(),
                _ => None,
            },
        },
        git,
    )
}

/// `#42 next: reviewer fix-check → started (codex, pid 48211)`.
fn start_line(s: &Start, result: &Result<run_cmd::Launched, Failure>) -> String {
    let what = match s.action.role {
        Role::Sequencer => format!("#{} sequencer", s.worktree),
        Role::IntegrationReviewer => format!("milestone PR #{}: integration-reviewer", s.worktree),
        _ => format!("#{} next: {}", s.worktree, who_of(&s.action)),
    };
    match result {
        Ok(l) => {
            let pid = l
                .record
                .pid
                .map(|p| format!(", pid {p}"))
                .unwrap_or_default();
            format!("{what} → started ({}{pid})", l.record.agent)
        }
        Err(e) => format!(
            "{what} → not started: {}",
            failure_text(e).lines().next().unwrap_or_default()
        ),
    }
}

/// Records on the issue (or PR) that the runner started a role for `key`,
/// so a role that keeps ending without a result is started at most
/// [`core_ms::MAX_ATTEMPTS`] times. A failure here only means one more
/// attempt later.
fn record_request(agent: &dyn Forge, s: &Start) {
    let payload = RunRequest {
        role: s.action.role.as_str().to_string(),
        mode: s.action.mode.map(|m| m.as_str().to_string()),
        key: s.key.clone(),
    };
    let comment = event_comment(
        &payload,
        AGENT,
        None,
        format!("Milestone runner started {}", who_of(&s.action)),
        "",
    );
    let _ = agent.comment_create(s.worktree, &comment);
}

/// Opens the milestone PR, unless one is open already (found on the
/// forge first, so two ticks never open two).
fn open_the_milestone_pr(ctx: &Ctx<'_>, state: &State) -> Result<Pr, Failure> {
    let agent = ctx.agent;
    if let Some(pr) = open_milestone_pr(agent, &state.branch, &state.default_branch)? {
        return Ok(pr);
    }
    let rows: Vec<PrBodyRow> = state
        .gathered
        .values()
        .map(|g| {
            let qa = match &g.pr {
                Some(p) if g.ctx(ctx.config).qa_enabled() => match g.build.qa_at(&p.head) {
                    Some(QaVerdict::Pass) => "passed",
                    Some(QaVerdict::Fail) => "failed",
                    None => "-",
                },
                Some(_) => "off",
                None => "-",
            };
            PrBodyRow {
                issue: g.issue.number,
                spec_hash: g
                    .spec
                    .approval
                    .as_ref()
                    .map(|a| a.hash.clone())
                    .unwrap_or_else(|| g.hash.clone()),
                pr: g.pr.as_ref().map(|p| p.number),
                qa: qa.to_string(),
            }
        })
        .collect();
    let reviewer = role_agent(ctx.config, Role::IntegrationReviewer.as_str());
    // What the milestone changes in `.devlore/` (merge rules, identities):
    // flagged at the top, so the human sees it before approving.
    let changed = agent
        .compare(&state.default_branch, &state.branch)
        .map_err(forge_err)?;
    let body = core_ms::milestone_pr_body(
        &state.slug,
        &state.default_branch,
        &rows,
        &core_ms::integration_line(reviewer, "pending"),
        &core_ms::PolicyChange::of(&changed.files, changed.truncated),
    );
    agent
        .pr_create(&NewPr {
            title: format!("Milestone {} into {}", state.slug, state.default_branch),
            body,
            head: state.branch.clone(),
            base: state.default_branch.clone(),
        })
        .map_err(forge_err)
}

/// How `run` runs.
pub struct RunOptions<'a> {
    /// One tick, then stop.
    pub once: bool,
    /// The time between ticks; `milestone.tick_minutes` when `None`.
    pub interval: Option<Duration>,
    /// Set (by Ctrl-C) to stop after the current tick.
    pub stop: &'a AtomicBool,
}

/// `devlore milestone run <m>`: ticks until stopped, printing each tick's
/// log through `log`. One runner per milestone: refused while another
/// holds the milestone's lock. Ctrl-C (`stop`) ends it after the current
/// tick. A tick that fails is logged and the next one tries again.
pub fn run(
    ctx: &Ctx<'_>,
    opts: &RunOptions<'_>,
    log: &mut dyn FnMut(&str),
) -> Result<Output, Failure> {
    let ms = find(ctx.agent, ctx.milestone)?;
    let slug = core_ms::slug(&ms.title);
    let lock = RunnerLock::acquire(ctx, &slug)?;
    let interval = match opts.interval {
        Some(d) => d,
        // `milestone.*` is read from the milestone branch, as the tick
        // reads `max_parallel_issues` (config.md).
        None => {
            let base = base(ctx.agent, ctx.policy)?;
            let branch = started_branch(ctx.agent, &ms, &base)?;
            let rules = branch_policy(ctx.agent, ctx.policy, &branch)?;
            Duration::from_secs(60 * core_ms::tick_minutes(&rules))
        }
    };
    let mut ticks = 0u64;
    loop {
        match tick_locked(ctx) {
            Ok(report) => {
                for line in &report.lines {
                    log(line);
                }
            }
            Err(e) if opts.once => return Err(e),
            Err(e) => log(&format!(
                "{}  tick failed: {}",
                clock(),
                failure_text(&e).lines().next().unwrap_or_default()
            )),
        }
        ticks += 1;
        if opts.once || opts.stop.load(Ordering::SeqCst) {
            break;
        }
        lock.write(Some(devlore_launch::process::rfc3339_in(
            i64::try_from(interval.as_secs()).unwrap_or(i64::MAX),
        )));
        let until = Instant::now() + interval;
        while Instant::now() < until && !opts.stop.load(Ordering::SeqCst) {
            std::thread::sleep(Duration::from_millis(100).min(until - Instant::now()));
        }
        if opts.stop.load(Ordering::SeqCst) {
            break;
        }
        lock.write(None);
    }
    Ok(Output::ok(format!(
        "Stopped the runner of milestone {slug} after {ticks} tick{}.\n",
        if ticks == 1 { "" } else { "s" }
    )))
}
