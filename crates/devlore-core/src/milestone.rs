//! Milestones (issue #14; ADRs 0008, 0009, 0030): the pure parts of
//! `devlore milestone`.
//!
//! - [`read_block`] / [`write_block`]: the devlore block in a milestone's
//!   description, `<!-- devlore:milestone v1 {"merge":"agent","branch":…} -->`.
//!   A block devlore can't read **fails closed**: its merge setting reads
//!   as `human`, the strictest, and its branch is never trusted.
//! - [`check_branch`]: the only branch a milestone's issue PRs may target,
//!   `<prefix><slug of the title>`, never the default branch.
//! - [`parse_deps`] / [`check_deps`]: the sequencer's blocker edges,
//!   refused whole on a cycle (`42 → 43 → 42`).
//! - [`readiness`]: an issue is ready when its spec is approved and every
//!   blocker is closed or merged into the milestone branch.
//! - [`tick`]: one tick of the milestone runner. Given the milestone's
//!   state as values, it returns the actions to take; the runner in the
//!   CLI only gathers the state and executes them. It never merges the
//!   milestone PR: that PR follows the default branch's rule, and a human
//!   merges it.
//! - [`render_status`] and [`milestone_pr_body`]: what `milestone status`
//!   prints and the milestone PR's body.
//!
//! Nothing here touches the network, the filesystem or the clock.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::build::inputs::{PrState, short};
use crate::build::next::{Action, AskReason, BlockReason, Mode, Role, RunRole, WaitOn};
use crate::build::stage::Stage;
use crate::config::Config;
use crate::config::model::Merger;
use crate::event::{EventKind, Parsed, parse};
use crate::spec::events::Payload;
use crate::spec::reduce::{Comment, Trust};

// ---------------------------------------------------------------------------
// The devlore block in a milestone description.

/// The start of the block's marker line.
pub const MARKER: &str = "<!-- devlore:milestone v1 ";
/// What any version's marker line starts with.
const ANY_MARKER: &str = "<!-- devlore:milestone";

/// A milestone's devlore settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Block {
    /// `milestone configure --merge`: who merges the milestone's issue PRs,
    /// as far as the branch rule allows (it can only tighten it).
    pub merge: Option<Merger>,
    /// `milestone start`: the milestone branch.
    pub branch: Option<String>,
}

/// What a description's block says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BlockRead {
    /// No block: the milestone isn't configured or started.
    Absent,
    Valid(Block),
    /// A block devlore can't read (bad JSON, an unknown merge value, more
    /// than one block, another version): it fails closed.
    Malformed(String),
}

impl BlockRead {
    /// The milestone's merge setting: a malformed block reads as `human`,
    /// so an edit nobody can read only ever tightens the merger.
    pub fn merge_setting(&self) -> Option<Merger> {
        match self {
            BlockRead::Absent => None,
            BlockRead::Valid(b) => b.merge,
            BlockRead::Malformed(_) => Some(Merger::Human),
        }
    }

    /// The recorded branch, from a block devlore can read.
    pub fn branch(&self) -> Option<&str> {
        match self {
            BlockRead::Valid(b) => b.branch.as_deref(),
            _ => None,
        }
    }
}

#[derive(Serialize)]
struct BlockJson<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    merge: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    branch: Option<&'a str>,
}

/// Reads the block in a milestone description.
pub fn read_block(description: &str) -> BlockRead {
    let markers: Vec<&str> = description
        .lines()
        .map(str::trim)
        .filter(|l| l.starts_with(ANY_MARKER))
        .collect();
    let line = match markers.as_slice() {
        [] => return BlockRead::Absent,
        [one] => *one,
        _ => return BlockRead::Malformed("more than one devlore:milestone block".into()),
    };
    let Some(json) = line
        .strip_prefix(MARKER)
        .and_then(|rest| rest.strip_suffix("-->"))
    else {
        return BlockRead::Malformed(format!("not a v1 block: {line}"));
    };
    let value: Value = match serde_json::from_str(json.trim()) {
        Ok(Value::Object(map)) => Value::Object(map),
        Ok(_) => return BlockRead::Malformed("the block is not a JSON object".into()),
        Err(e) => return BlockRead::Malformed(format!("the block's JSON doesn't parse: {e}")),
    };
    let merge = match value.get("merge") {
        None => None,
        Some(Value::String(s)) if s == "agent" => Some(Merger::Agent),
        Some(Value::String(s)) if s == "human" => Some(Merger::Human),
        Some(other) => return BlockRead::Malformed(format!("`merge` is {other}")),
    };
    let branch = match value.get("branch") {
        None => None,
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(other) => return BlockRead::Malformed(format!("`branch` is {other}")),
    };
    BlockRead::Valid(Block { merge, branch })
}

/// The block's marker line.
pub fn block_line(block: &Block) -> String {
    let json = serde_json::to_string(&BlockJson {
        merge: block.merge.map(Merger::as_str),
        branch: block.branch.as_deref(),
    })
    .expect("the block serializes");
    format!("{MARKER}{json} -->")
}

/// `description` with its block (any block, readable or not) replaced by
/// `block`'s, as the last line.
pub fn write_block(description: &str, block: &Block) -> String {
    let kept: Vec<&str> = description
        .lines()
        .filter(|l| !l.trim().starts_with(ANY_MARKER))
        .collect();
    let text = kept.join("\n");
    let text = text.trim_end();
    if text.is_empty() {
        format!("{}\n", block_line(block))
    } else {
        format!("{text}\n\n{}\n", block_line(block))
    }
}

// ---------------------------------------------------------------------------
// Names, branches and settings.

/// The milestone's slug, as commands name it: `v1 editor` → `v1-editor`.
pub fn slug(title: &str) -> String {
    crate::run::slug(title)
}

/// Whether the command argument `arg` names the milestone: its slug, its
/// title or its number.
pub fn names(arg: &str, title: &str, number: u64) -> bool {
    let arg = arg.trim();
    !arg.is_empty() && (arg == slug(title) || arg == title || arg == number.to_string())
}

/// `merge.milestone_branches.prefix` when it isn't set.
pub const DEFAULT_PREFIX: &str = "milestone/";

/// `merge.milestone_branches.prefix`, or [`DEFAULT_PREFIX`].
pub fn prefix(config: &Config) -> &str {
    config
        .merge
        .as_ref()
        .and_then(|m| m.milestone_branches.as_ref())
        .and_then(|b| b.prefix.as_deref())
        .unwrap_or(DEFAULT_PREFIX)
}

/// `merge.milestone_branches.enabled` (on unless set to `false`).
pub fn branches_enabled(config: &Config) -> bool {
    config
        .merge
        .as_ref()
        .and_then(|m| m.milestone_branches.as_ref())
        .and_then(|b| b.enabled)
        .unwrap_or(true)
}

/// `milestone.max_parallel_issues` when it isn't set.
pub const DEFAULT_MAX_PARALLEL: usize = 2;
/// `milestone.tick_minutes` when it isn't set.
pub const DEFAULT_TICK_MINUTES: u64 = 5;

/// `milestone.max_parallel_issues` (a negative value reads as 0).
pub fn max_parallel(config: &Config) -> usize {
    config
        .milestone
        .as_ref()
        .and_then(|m| m.max_parallel_issues)
        .map_or(DEFAULT_MAX_PARALLEL, |n| usize::try_from(n).unwrap_or(0))
}

/// `milestone.tick_minutes`, at least 1.
pub fn tick_minutes(config: &Config) -> u64 {
    config
        .milestone
        .as_ref()
        .and_then(|m| m.tick_minutes)
        .map_or(DEFAULT_TICK_MINUTES, |n| u64::try_from(n).unwrap_or(1))
        .max(1)
}

/// The milestone branch for a title: `<prefix><slug>`.
pub fn branch_name(prefix: &str, title: &str) -> String {
    format!("{prefix}{}", slug(title))
}

/// Checks a milestone's recorded branch before anything targets it. Its
/// description is editable on the forge, so the branch it names is
/// trusted only when it is exactly `<prefix><slug of the title>`: never the
/// default branch, never another milestone's or an arbitrary branch.
pub fn check_branch(
    recorded: &str,
    prefix: &str,
    default_branch: &str,
    title: &str,
) -> Result<(), String> {
    if prefix.is_empty() {
        return Err("merge.milestone_branches.prefix is empty".into());
    }
    if recorded == default_branch {
        return Err(format!(
            "the milestone's recorded branch is the default branch `{default_branch}`"
        ));
    }
    if !recorded.starts_with(prefix) {
        return Err(format!(
            "the milestone's recorded branch `{recorded}` doesn't start with `{prefix}` \
             (merge.milestone_branches.prefix)"
        ));
    }
    let expected = branch_name(prefix, title);
    if recorded != expected {
        return Err(format!(
            "the milestone's recorded branch `{recorded}` isn't `{expected}`, the branch \
             `milestone start` makes for it"
        ));
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Events.

/// `issue_closed`: devlore closed the issue after its PR merged into a
/// branch other than the default one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IssueClosed {
    pub pr: u64,
    /// The branch the PR merged into.
    pub base: String,
    /// The head that merged.
    pub head: String,
}

impl Payload for IssueClosed {
    const KIND: EventKind = EventKind::IssueClosed;
}

/// `sequence`: the sequencer's edges were recorded for these issues.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sequence {
    /// The milestone's number.
    pub milestone: u64,
    /// The milestone's open issues the edges were proposed for.
    pub issues: Vec<u64>,
    /// `[issue, blocked_by]` pairs added.
    pub edges: Vec<[u64; 2]>,
}

impl Payload for Sequence {
    const KIND: EventKind = EventKind::Sequence;
}

/// `run_request`: the runner started a role here. Two with one `key` and
/// no result since mean the role ran twice without one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunRequest {
    pub role: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mode: Option<String>,
    pub key: String,
}

impl Payload for RunRequest {
    const KIND: EventKind = EventKind::RunRequest;
}

/// An integration review's verdict.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationVerdict {
    /// The merged changes fit together: the PR waits for a human.
    Passed,
    /// They don't: the notes say what to fix.
    Changes,
}

impl IntegrationVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            IntegrationVerdict::Passed => "passed",
            IntegrationVerdict::Changes => "changes",
        }
    }
}

/// `integration_review`: the integration reviewer's verdict on the
/// milestone PR at a head.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IntegrationReview {
    pub head: String,
    pub verdict: IntegrationVerdict,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<String>,
}

impl Payload for IntegrationReview {
    const KIND: EventKind = EventKind::IntegrationReview;
}

/// What the milestone events on one issue or PR say, trusted ones only:
/// `issue_closed`, `sequence` and `run_request` from the agent identity,
/// `integration_review` from the reviewer identity, none edited.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Marks {
    /// The milestones whose `sequence` event is here: the sequencer's
    /// edges were recorded for the issue in each ([`Marks::sequenced_in`]).
    pub sequenced: Vec<u64>,
    /// The `run_request` keys, oldest first.
    pub requests: Vec<String>,
    /// The latest `issue_closed`.
    pub closed: Option<IssueClosed>,
    /// Every integration review, oldest first.
    pub reviews: Vec<IntegrationReview>,
}

impl Marks {
    /// Whether the sequencer ordered the issue in milestone `number`: an
    /// issue moved to another milestone is sequenced there afresh.
    pub fn sequenced_in(&self, number: u64) -> bool {
        self.sequenced.contains(&number)
    }

    /// The latest integration review at `head`.
    pub fn review_at(&self, head: &str) -> Option<IntegrationVerdict> {
        self.reviews
            .iter()
            .rev()
            .find(|r| r.head == head)
            .map(|r| r.verdict)
    }
}

/// Folds the milestone events in `comments` (oldest first).
pub fn marks(comments: &[Comment], trust: &Trust) -> Marks {
    let mut m = Marks::default();
    for c in comments {
        let Parsed::Event(event) = parse(&c.body) else {
            continue;
        };
        if c.edited {
            continue;
        }
        match event.kind {
            EventKind::IssueClosed if trust.is_agent(&c.author) => {
                if let Ok(e) = IssueClosed::from_event(&event) {
                    m.closed = Some(e);
                }
            }
            EventKind::Sequence if trust.is_agent(&c.author) => {
                if let Ok(e) = Sequence::from_event(&event) {
                    m.sequenced.push(e.milestone);
                }
            }
            EventKind::RunRequest if trust.is_agent(&c.author) => {
                if let Ok(e) = RunRequest::from_event(&event) {
                    m.requests.push(e.key);
                }
            }
            EventKind::IntegrationReview if trust.is_reviewer(&c.author) => {
                if let Ok(e) = IntegrationReview::from_event(&event) {
                    m.reviews.push(e);
                }
            }
            _ => {}
        }
    }
    m
}

// ---------------------------------------------------------------------------
// Blocker edges.

/// "`issue` is blocked by `blocked_by`".
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Edge {
    pub issue: u64,
    pub blocked_by: u64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DepsFile {
    edges: Vec<DepsEntry>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DepsEntry {
    issue: u64,
    blocked_by: Vec<u64>,
}

/// Parses `milestone deps submit`'s file:
/// `{"edges": [{"issue": 45, "blocked_by": [43, 44]}]}`. An empty list
/// says the issues need no order.
pub fn parse_deps(text: &str) -> Result<Vec<Edge>, String> {
    let file: DepsFile = serde_json::from_str(text).map_err(|e| e.to_string())?;
    let mut edges = BTreeSet::new();
    for entry in file.edges {
        for b in entry.blocked_by {
            edges.insert(Edge {
                issue: entry.issue,
                blocked_by: b,
            });
        }
    }
    Ok(edges.into_iter().collect())
}

/// Why `deps submit` refuses: nothing is added.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DepsRefusal {
    /// Edges may only join issues of the milestone.
    NotInMilestone(Vec<u64>),
    /// An issue can't block itself.
    SelfEdge(u64),
    /// The edges would make a cycle: the path, its first issue repeated
    /// at the end.
    Cycle(Vec<u64>),
}

impl DepsRefusal {
    pub fn message(&self) -> String {
        match self {
            DepsRefusal::NotInMilestone(list) => {
                let list: Vec<String> = list.iter().map(|n| format!("#{n}")).collect();
                format!(
                    "{} {} not in the milestone: edges only join the milestone's issues",
                    list.join(", "),
                    if list.len() == 1 { "is" } else { "are" }
                )
            }
            DepsRefusal::SelfEdge(n) => format!("#{n} can't block itself"),
            DepsRefusal::Cycle(path) => format!("the edges make a cycle: {}", cycle_text(path)),
        }
    }
}

/// `42 → 43 → 42`: each issue blocked by the next.
pub fn cycle_text(path: &[u64]) -> String {
    path.iter()
        .map(u64::to_string)
        .collect::<Vec<_>>()
        .join(" → ")
}

/// A cycle among `edges`, searched from `starts` first and then from every
/// issue: each issue in the path is blocked by the next, and the first is
/// repeated at the end.
pub fn find_cycle(edges: &[Edge], starts: &[u64]) -> Option<Vec<u64>> {
    let mut graph: BTreeMap<u64, BTreeSet<u64>> = BTreeMap::new();
    for e in edges {
        graph.entry(e.issue).or_default().insert(e.blocked_by);
    }
    let mut order: Vec<u64> = starts.to_vec();
    order.extend(graph.keys().copied());
    let mut done: BTreeSet<u64> = BTreeSet::new();
    for start in order {
        if done.contains(&start) {
            continue;
        }
        let mut path = vec![start];
        if let Some(cycle) = dfs(&graph, &mut path, &mut done) {
            return Some(cycle);
        }
    }
    None
}

fn dfs(
    graph: &BTreeMap<u64, BTreeSet<u64>>,
    path: &mut Vec<u64>,
    done: &mut BTreeSet<u64>,
) -> Option<Vec<u64>> {
    let at = *path.last().expect("the path is never empty");
    for &next in graph.get(&at).into_iter().flatten() {
        if let Some(i) = path.iter().position(|&n| n == next) {
            let mut cycle = path[i..].to_vec();
            cycle.push(next);
            return Some(cycle);
        }
        if done.contains(&next) {
            continue;
        }
        path.push(next);
        if let Some(c) = dfs(graph, path, done) {
            return Some(c);
        }
        path.pop();
    }
    done.insert(at);
    None
}

/// Checks the sequencer's `proposed` edges against the milestone's
/// `members` and its `existing` edges. Returns the edges to add (the
/// proposed ones not already there); refuses the whole set when an edge
/// leaves the milestone, an issue blocks itself, or existing and proposed
/// edges together make a cycle.
pub fn check_deps(
    members: &BTreeSet<u64>,
    existing: &[Edge],
    proposed: &[Edge],
) -> Result<Vec<Edge>, DepsRefusal> {
    let outside: BTreeSet<u64> = proposed
        .iter()
        .flat_map(|e| [e.issue, e.blocked_by])
        .filter(|n| !members.contains(n))
        .collect();
    if !outside.is_empty() {
        return Err(DepsRefusal::NotInMilestone(outside.into_iter().collect()));
    }
    if let Some(e) = proposed.iter().find(|e| e.issue == e.blocked_by) {
        return Err(DepsRefusal::SelfEdge(e.issue));
    }
    let mut all: Vec<Edge> = existing.to_vec();
    all.extend_from_slice(proposed);
    let starts: Vec<u64> = proposed.iter().map(|e| e.issue).collect();
    if let Some(cycle) = find_cycle(&all, &starts) {
        return Err(DepsRefusal::Cycle(cycle));
    }
    let have: BTreeSet<&Edge> = existing.iter().collect();
    Ok(proposed
        .iter()
        .filter(|e| !have.contains(e))
        .copied()
        .collect())
}

// ---------------------------------------------------------------------------
// Readiness.

/// Whether an issue may start (forge.md, "Milestone branches").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Readiness {
    Ready,
    /// The spec isn't approved at its current hash.
    SpecNotApproved,
    /// No blocker edge and no sequencer result yet: the sequencer decides
    /// its order first.
    Unsequenced,
    /// These blockers are neither closed nor merged into the milestone
    /// branch.
    BlockedBy(Vec<u64>),
}

/// An issue's readiness: its spec approved, sequenced, and every blocker
/// done (`(blocker, done)`, done meaning closed or merged into the
/// milestone branch).
pub fn readiness(spec_approved: bool, sequenced: bool, blockers: &[(u64, bool)]) -> Readiness {
    if !spec_approved {
        return Readiness::SpecNotApproved;
    }
    if !sequenced {
        return Readiness::Unsequenced;
    }
    let open: Vec<u64> = blockers
        .iter()
        .filter(|(_, done)| !done)
        .map(|(n, _)| *n)
        .collect();
    if open.is_empty() {
        Readiness::Ready
    } else {
        Readiness::BlockedBy(open)
    }
}

// ---------------------------------------------------------------------------
// One tick.

/// How many times the runner starts a role for one situation (one `key`)
/// before it reports the role stuck: the first run and one retry, as the
/// build skill does.
pub const MAX_ATTEMPTS: usize = 2;

/// A run that is live in a worktree, as its record says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveRun {
    pub role: String,
    pub mode: Option<String>,
    pub agent: String,
    /// Seconds since it started, when known.
    pub seconds: Option<i64>,
    /// Its log, as status shows it.
    pub log: String,
    /// Why it only counts as live (devlore can't tell), if so.
    pub unknown: Option<String>,
}

impl LiveRun {
    /// `reviewer · fix-check`.
    pub fn who(&self) -> String {
        match &self.mode {
            Some(mode) => format!("{} · {mode}", self.role),
            None => self.role.clone(),
        }
    }
}

/// An issue's PR as the runner needs it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssuePr {
    pub number: u64,
    pub head: String,
    /// The head branch.
    pub head_ref: String,
    /// The target branch.
    pub base: String,
    pub state: PrState,
    /// The files it changes; read only when the default branch moved.
    pub files: Vec<String>,
    /// Its head already has the default branch's head (a developer merged
    /// it in `update` mode).
    pub has_upstream: bool,
}

/// One issue of the milestone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IssueInput {
    pub number: u64,
    pub title: String,
    pub open: bool,
    pub spec_approved: bool,
    /// The body's current hash.
    pub spec_hash: String,
    /// A blocker edge touches it, or the sequencer's result covers it.
    pub sequenced: bool,
    /// The issues blocking it.
    pub blockers: Vec<u64>,
    /// `next` for it, judged by its target branch's config.
    pub next: Action,
    pub stage: Stage,
    pub pr: Option<IssuePr>,
    /// The run live in its worktree (also for a closed issue: a run can
    /// outlive its issue, and still counts against the cap).
    pub live: Option<LiveRun>,
    /// Its `run_request` keys.
    pub requests: Vec<String>,
    /// The task branch its worktree is made on before a PR exists.
    pub task_branch: String,
}

/// The milestone PR, when one is open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MilestonePr {
    pub number: u64,
    pub head: String,
    /// The integration review at the head, if any.
    pub review: Option<IntegrationVerdict>,
    /// The run live in its worktree.
    pub live: Option<LiveRun>,
    pub requests: Vec<String>,
}

/// Everything one tick reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TickInput {
    /// The milestone's slug.
    pub milestone: String,
    pub branch: String,
    pub default_branch: String,
    pub max_parallel: usize,
    /// Commits on the default branch the milestone branch doesn't have.
    pub behind: u64,
    /// Commits on the milestone branch the default branch doesn't have.
    pub ahead: u64,
    /// The default branch's head, read this tick: the sync merges exactly
    /// it.
    pub upstream_head: String,
    /// The files the default branch changed since the merge base.
    pub upstream_files: Vec<String>,
    /// The forge cut `upstream_files` short: every open PR counts as
    /// touching them (fail closed: hold the sync).
    pub upstream_files_truncated: bool,
    /// The merger for the milestone branch, as its rule, the milestone's
    /// setting and `allow_agent_when` resolve it, is `agent`: the runner
    /// may merge the default branch into it. Otherwise a human does.
    pub sync_by_agent: bool,
    pub issues: Vec<IssueInput>,
    /// Blockers outside the milestone: whether each is closed.
    pub outside_blockers: BTreeMap<u64, bool>,
    /// Live runs in the worktrees of milestone issues not in `issues`
    /// (issues whose state couldn't be read): they count against the cap.
    pub other_live: usize,
    /// Whether some milestone worktree's run couldn't be checked: then no
    /// run starts this tick (fail closed on the cap).
    pub runs_unknown: bool,
    /// The open milestone PR.
    pub milestone_pr: Option<MilestonePr>,
    /// A milestone PR that already merged into the default branch.
    pub merged_pr: Option<u64>,
}

/// A run to start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Start {
    /// The worktree: `<worktrees>/<repo>/<worktree>`, an issue's or the
    /// milestone PR's number.
    pub worktree: u64,
    /// The branch to check out there.
    pub branch: String,
    /// The branch to create it from when it doesn't exist.
    pub base: String,
    /// What the agent reads, last, as JSON.
    pub action: RunRole,
    /// The `run_request` key recorded once it starts.
    pub key: String,
}

/// What the runner does this tick, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TickAction {
    /// Merge the default branch, at `head`, into the milestone branch.
    SyncUpstream {
        head: String,
    },
    /// Post `issue_closed` linking the PR (unless there is one) and close
    /// the issue: its PR merged.
    Close {
        issue: u64,
        pr: u64,
    },
    /// `pr merge` at `head` (policy and gates decide, at that head).
    Merge {
        issue: u64,
        pr: u64,
        head: String,
    },
    Start(Box<Start>),
    /// Open the milestone PR into the default branch, then start its
    /// integration review when `review` (a run slot is free).
    OpenMilestonePr {
        review: bool,
    },
}

/// Where an issue stands this tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IssueStatus {
    Done,
    /// Its PR merged: devlore closes it this tick.
    Closing {
        pr: u64,
    },
    Live(LiveRun),
    /// A run starts this tick.
    Starting(RunRole),
    /// It would start, but `max_parallel_issues` runs are live.
    Queued(RunRole),
    /// `pr merge` runs this tick.
    Merging {
        pr: u64,
    },
    /// Waiting on blockers.
    Blocked(Vec<u64>),
    /// Waiting on the sequencer.
    Unsequenced,
    /// The spec isn't approved: the human's turn.
    Spec,
    /// The human's turn, and why.
    Human(String),
    /// Waiting on the forge or CI.
    Waiting(String),
}

impl IssueStatus {
    fn bucket(&self) -> Bucket {
        match self {
            IssueStatus::Done | IssueStatus::Closing { .. } => Bucket::Done,
            IssueStatus::Live(_)
            | IssueStatus::Starting(_)
            | IssueStatus::Merging { .. }
            | IssueStatus::Waiting(_) => Bucket::InProgress,
            IssueStatus::Queued(_) => Bucket::Queued,
            IssueStatus::Blocked(_) | IssueStatus::Unsequenced => Bucket::Blockers,
            IssueStatus::Spec | IssueStatus::Human(_) => Bucket::You,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Bucket {
    Done,
    InProgress,
    Queued,
    Blockers,
    You,
}

/// One issue's row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub number: u64,
    pub title: String,
    /// The stage `milestone status` shows: the build stage, `ready` for an
    /// issue not started yet, `awaiting-human` when it's the human's turn.
    pub stage: String,
    pub blocked_by: Vec<u64>,
    pub status: IssueStatus,
}

/// Keeping up with the default branch this tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SyncStatus {
    UpToDate,
    /// It merges this tick.
    Merge {
        behind: u64,
    },
    /// Held: these open PRs (issue, PR) touch files the default branch
    /// changed. Their developers merge it in (`update` mode) first.
    Held {
        behind: u64,
        prs: Vec<(u64, u64)>,
    },
    /// The milestone branch's merger is `human`: the runner doesn't merge
    /// into it, a human does.
    NeedsHuman {
        behind: u64,
    },
}

/// The milestone PR this tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrStatus {
    /// Issues remain.
    NotYet,
    /// Every issue is closed, but the branch has nothing the default branch
    /// lacks.
    Empty,
    /// It opens this tick.
    Opening,
    /// Open, but the milestone has no issues at all: nothing builds and
    /// no review starts until a human looks.
    NoIssues {
        pr: u64,
    },
    /// Open while issues remain (fix issues the integration review asked
    /// for): its review runs again once every issue is closed.
    WaitingOnIssues {
        pr: u64,
    },
    /// Its integration review is running.
    Reviewing {
        pr: u64,
        run: LiveRun,
    },
    /// Its integration review starts this tick.
    StartingReview {
        pr: u64,
    },
    /// Its integration review waits for a free run slot.
    QueuedReview {
        pr: u64,
    },
    /// The integration reviewer ran twice without a verdict.
    ReviewStuck {
        pr: u64,
    },
    /// Reviewed and passed: a human merges it (the runner never does).
    WaitingOnHuman {
        pr: u64,
        head: String,
    },
    /// The integration review asked for changes.
    Changes {
        pr: u64,
        head: String,
    },
    Merged {
        pr: u64,
    },
}

/// The sequencer this tick.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SequencerStatus {
    /// Every open issue is sequenced.
    Idle,
    /// It starts this tick, or is queued, for these issues.
    Needed { issues: Vec<u64>, host: u64 },
    /// It is running in `host`'s worktree.
    Running { issues: Vec<u64>, host: u64 },
    /// It ran twice for these issues without recording edges.
    Stuck { issues: Vec<u64>, host: u64 },
}

/// What one tick decided.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TickPlan {
    pub actions: Vec<TickAction>,
    pub rows: Vec<Row>,
    pub sync: SyncStatus,
    pub milestone_pr: PrStatus,
    pub sequencer: SequencerStatus,
    /// Runs live now.
    pub live: usize,
}

/// The `run_request` key of a run: the situation it was started for.
/// `extra` tells apart two runs `next` would describe alike (the default
/// branch's head an `update` merges).
pub fn run_key(action: &RunRole, extra: &str) -> String {
    format!(
        "{}:{}:{}:{}:{}:{}",
        action.role.as_str(),
        action.mode.map(Mode::as_str).unwrap_or("-"),
        action.head.as_deref().unwrap_or("-"),
        action.findings.join(","),
        action.checks.join(","),
        extra
    )
}

fn exhausted(requests: &[String], key: &str) -> bool {
    requests.iter().filter(|k| *k == key).count() >= MAX_ATTEMPTS
}

fn role_action(role: Role, mode: Option<Mode>, issue: u64) -> RunRole {
    RunRole {
        role,
        mode,
        agent: None,
        via: None,
        issue,
        pr: None,
        head: None,
        last_reviewed_head: None,
        findings: Vec::new(),
        checks: Vec::new(),
        upstream: None,
        milestone: None,
    }
}

/// Why `next` asks the human, for status and the log.
fn human_reason(issue: &IssueInput, ask: &crate::build::next::AskHuman) -> String {
    let on = match &issue.pr {
        Some(pr) => format!("PR #{}", pr.number),
        None => format!("#{}", issue.number),
    };
    match ask.reason {
        AskReason::Escalation => format!("escalation on {on}"),
        AskReason::Drift => format!("major drift on #{}", issue.number),
        AskReason::MergeApproval => format!("merge approval on {on}"),
    }
}

/// One tick: what to do, given the milestone's state.
pub fn tick(input: &TickInput) -> TickPlan {
    let by_number: BTreeMap<u64, &IssueInput> =
        input.issues.iter().map(|i| (i.number, i)).collect();
    let merged_here = |i: &IssueInput| {
        i.pr.as_ref()
            .is_some_and(|p| p.state == PrState::Merged && p.base == input.branch)
    };
    let blocker_done = |n: u64| match by_number.get(&n) {
        Some(i) => !i.open || merged_here(i),
        None => input.outside_blockers.get(&n).copied().unwrap_or(false),
    };
    // Every live run in the milestone's worktrees counts against the cap:
    // open issues', closed issues' (a run can outlive its issue) and those
    // of issues whose state couldn't be read (`other_live`).
    let live = input.issues.iter().filter(|i| i.live.is_some()).count()
        + input.other_live
        + usize::from(
            input
                .milestone_pr
                .as_ref()
                .is_some_and(|p| p.live.is_some()),
        );

    // Keeping up with the default branch. An open PR that touches a file
    // the default branch changed since the merge base, and doesn't have
    // its head yet, holds the sync: its developer merges it in first, so
    // the milestone branch never takes a conflict an open PR then hits.
    let upstream_files: BTreeSet<&str> = input.upstream_files.iter().map(String::as_str).collect();
    let mut held: Vec<(u64, u64)> = Vec::new();
    if input.behind > 0 {
        for i in input.issues.iter().filter(|i| i.open) {
            if let Some(pr) = &i.pr
                && pr.state == PrState::Open
                && pr.base == input.branch
                && !pr.has_upstream
                && (input.upstream_files_truncated
                    || pr.files.iter().any(|f| upstream_files.contains(f.as_str())))
            {
                held.push((i.number, pr.number));
            }
        }
    }
    let mut actions = Vec::new();
    let sync = if input.behind == 0 {
        SyncStatus::UpToDate
    } else if held.is_empty() && !input.sync_by_agent {
        SyncStatus::NeedsHuman {
            behind: input.behind,
        }
    } else if held.is_empty() {
        actions.push(TickAction::SyncUpstream {
            head: input.upstream_head.clone(),
        });
        SyncStatus::Merge {
            behind: input.behind,
        }
    } else {
        SyncStatus::Held {
            behind: input.behind,
            prs: held.clone(),
        }
    };

    // Starts, by priority: the sequencer, then updates, then issue runs
    // by number, then the integration review.
    let mut starts: Vec<(u8, u64, Start)> = Vec::new();
    let worktree_of = |i: &IssueInput| match &i.pr {
        Some(pr) => (pr.head_ref.clone(), pr.base.clone()),
        None => (i.task_branch.clone(), input.branch.clone()),
    };

    // The sequencer: issues with no edge and no sequencer result, and no
    // PR yet, wait for it.
    let unsequenced: Vec<u64> = input
        .issues
        .iter()
        .filter(|i| i.open && !i.sequenced && i.pr.is_none())
        .map(|i| i.number)
        .collect();
    let mut stuck_rows: BTreeMap<u64, String> = BTreeMap::new();
    let sequencer = match unsequenced.first() {
        None => SequencerStatus::Idle,
        Some(&host) => {
            let issue = by_number[&host];
            let list: Vec<String> = unsequenced.iter().map(u64::to_string).collect();
            let key = format!("sequencer:{}", list.join(","));
            match &issue.live {
                Some(_) => SequencerStatus::Running {
                    issues: unsequenced.clone(),
                    host,
                },
                None if exhausted(&issue.requests, &key) => {
                    stuck_rows.insert(
                        host,
                        format!(
                            "the sequencer ran twice without recording edges: see \
                             `devlore run log {host}`, or record them with `devlore \
                             milestone deps submit {}`",
                            input.milestone
                        ),
                    );
                    SequencerStatus::Stuck {
                        issues: unsequenced.clone(),
                        host,
                    }
                }
                None => {
                    let (branch, base) = worktree_of(issue);
                    let mut action = role_action(Role::Sequencer, None, host);
                    action.milestone = Some(input.milestone.clone());
                    starts.push((
                        0,
                        host,
                        Start {
                            worktree: host,
                            branch,
                            base,
                            action,
                            key,
                        },
                    ));
                    SequencerStatus::Needed {
                        issues: unsequenced.clone(),
                        host,
                    }
                }
            }
        }
    };

    // Each issue.
    let mut rows: Vec<Row> = Vec::new();
    let mut issues: Vec<&IssueInput> = input.issues.iter().collect();
    issues.sort_by_key(|i| i.number);
    for i in issues {
        let mut blocked_by: Vec<u64> = i
            .blockers
            .iter()
            .copied()
            .filter(|b| !blocker_done(*b))
            .collect();
        blocked_by.sort_unstable();
        let mut start =
            |priority: u8, mut action: RunRole, extra: &str, status: &mut IssueStatus| {
                let key = run_key(&action, extra);
                if exhausted(&i.requests, &key) {
                    *status = IssueStatus::Human(format!(
                        "{} ran twice without a result: see `devlore run log {}`",
                        match action.mode {
                            Some(m) => format!("{} {}", action.role.as_str(), m.as_str()),
                            None => action.role.as_str().to_string(),
                        },
                        i.number
                    ));
                    return;
                }
                let (branch, base) = worktree_of(i);
                action
                    .milestone
                    .get_or_insert_with(|| input.milestone.clone());
                *status = IssueStatus::Starting(action.clone());
                starts.push((
                    priority,
                    i.number,
                    Start {
                        worktree: i.number,
                        branch,
                        base,
                        action,
                        key,
                    },
                ));
            };
        let mut status = IssueStatus::Done;
        if !i.open {
            if let Some(pr) = i.pr.as_ref().filter(|p| p.state == PrState::Open) {
                status = IssueStatus::Human(format!(
                    "the issue is closed but PR #{} is still open",
                    pr.number
                ));
            }
        } else if let Some(pr) = i.pr.as_ref().filter(|p| p.state == PrState::Merged) {
            // The runner closes only what merged into the milestone branch:
            // anything else isn't the milestone's work.
            if pr.base == input.branch {
                actions.push(TickAction::Close {
                    issue: i.number,
                    pr: pr.number,
                });
                status = IssueStatus::Closing { pr: pr.number };
            } else {
                status = IssueStatus::Human(format!(
                    "PR #{} merged into `{}`, not the milestone branch: the runner leaves #{} \
                     open",
                    pr.number, pr.base, i.number
                ));
            }
        } else if let Some(run) = &i.live {
            status = IssueStatus::Live(run.clone());
        } else if let Some(why) = stuck_rows.get(&i.number) {
            status = IssueStatus::Human(why.clone());
        } else if !i.sequenced && i.pr.is_none() {
            status = IssueStatus::Unsequenced;
        } else if i.pr.is_none() && !i.spec_approved {
            status = IssueStatus::Spec;
        } else if i.pr.is_none() && !blocked_by.is_empty() {
            status = IssueStatus::Blocked(blocked_by.clone());
        } else if held.iter().any(|(n, _)| *n == i.number) {
            let pr = i.pr.as_ref().expect("held issues have a PR");
            let mut action = role_action(Role::Developer, Some(Mode::Update), i.number);
            action.pr = Some(pr.number);
            action.head = Some(pr.head.clone());
            action.upstream = Some(input.default_branch.clone());
            start(1, action, &input.upstream_head, &mut status);
        } else {
            match &i.next {
                // Before a PR (no head), attempts count per approved spec
                // hash: a newly approved spec gets a fresh budget.
                Action::RunRole(r) => {
                    let extra = if r.head.is_none() {
                        format!("spec@{}", i.spec_hash)
                    } else {
                        String::new()
                    };
                    start(2, r.clone(), &extra, &mut status)
                }
                // The runner merges only into the milestone branch; a PR
                // that targets another branch follows that branch's rule,
                // by hand.
                Action::Merge(m) => match i.pr.as_ref().map(|p| p.base.as_str()) {
                    Some(base) if base == input.branch => {
                        actions.push(TickAction::Merge {
                            issue: i.number,
                            pr: m.pr,
                            head: m.head.clone(),
                        });
                        status = IssueStatus::Merging { pr: m.pr };
                    }
                    other => {
                        status = IssueStatus::Human(format!(
                            "PR #{} targets `{}`, not the milestone branch: the runner doesn't \
                             merge it",
                            m.pr,
                            other.unwrap_or("?")
                        ))
                    }
                },
                Action::AskHuman(a) => status = IssueStatus::Human(human_reason(i, a)),
                Action::Wait(w) => {
                    status = IssueStatus::Waiting(match w.on {
                        WaitOn::Ci => format!("CI: {}", w.checks.join(", ")),
                        WaitOn::Mergeable => "the forge to say whether the PR can merge".into(),
                    })
                }
                Action::Blocked(b) => match b.reason {
                    BlockReason::SpecNotApproved => status = IssueStatus::Spec,
                    BlockReason::PrClosed => {
                        status = IssueStatus::Human(format!(
                            "PR #{} was closed without merging",
                            b.pr.unwrap_or_default()
                        ))
                    }
                    BlockReason::IssueClosedPrOpen => {
                        status = IssueStatus::Human(format!(
                            "the issue is closed but PR #{} is still open",
                            b.pr.unwrap_or_default()
                        ))
                    }
                    BlockReason::NotMergeable => {
                        // The PR conflicts with its target: its developer
                        // merges the target in.
                        let pr = i.pr.as_ref();
                        let mut action = role_action(Role::Developer, Some(Mode::Update), i.number);
                        action.pr = pr.map(|p| p.number);
                        action.head = pr.map(|p| p.head.clone());
                        action.upstream = Some(
                            pr.map(|p| p.base.clone())
                                .unwrap_or_else(|| input.branch.clone()),
                        );
                        start(1, action, "target", &mut status);
                    }
                },
                Action::Done(_) => status = IssueStatus::Done,
            }
        }
        let stage = match &status {
            IssueStatus::Done | IssueStatus::Closing { .. } => "done".to_string(),
            IssueStatus::Human(_) => "awaiting-human".to_string(),
            IssueStatus::Spec => "spec".to_string(),
            IssueStatus::Blocked(_) | IssueStatus::Unsequenced => "ready".to_string(),
            IssueStatus::Starting(_) | IssueStatus::Queued(_)
                if i.pr.is_none() && i.stage == Stage::Building =>
            {
                "ready".to_string()
            }
            _ => i.stage.as_str().to_string(),
        };
        rows.push(Row {
            number: i.number,
            title: i.title.clone(),
            stage,
            blocked_by,
            status,
        });
    }

    // The milestone PR: opened once every issue is closed with no PR left
    // open, then always reviewed, then left to a human. The runner never
    // merges it.
    let all_closed = !input.issues.is_empty()
        && input
            .issues
            .iter()
            .all(|i| !i.open && i.pr.as_ref().is_none_or(|p| p.state != PrState::Open));
    let mut open_pr = false;
    let milestone_pr = match (&input.milestone_pr, input.merged_pr) {
        (Some(pr), _) => match pr.review {
            Some(IntegrationVerdict::Passed) => PrStatus::WaitingOnHuman {
                pr: pr.number,
                head: pr.head.clone(),
            },
            Some(IntegrationVerdict::Changes) => PrStatus::Changes {
                pr: pr.number,
                head: pr.head.clone(),
            },
            None if input.issues.is_empty() => PrStatus::NoIssues { pr: pr.number },
            None if !all_closed => PrStatus::WaitingOnIssues { pr: pr.number },
            None => match &pr.live {
                Some(run) => PrStatus::Reviewing {
                    pr: pr.number,
                    run: run.clone(),
                },
                None => {
                    let key = format!("integration-reviewer:{}", pr.head);
                    if exhausted(&pr.requests, &key) {
                        PrStatus::ReviewStuck { pr: pr.number }
                    } else {
                        let mut action = role_action(Role::IntegrationReviewer, None, pr.number);
                        action.pr = Some(pr.number);
                        action.head = Some(pr.head.clone());
                        action.milestone = Some(input.milestone.clone());
                        starts.push((
                            3,
                            pr.number,
                            Start {
                                worktree: pr.number,
                                branch: input.branch.clone(),
                                base: input.default_branch.clone(),
                                action,
                                key,
                            },
                        ));
                        PrStatus::StartingReview { pr: pr.number }
                    }
                }
            },
        },
        (None, Some(n)) => PrStatus::Merged { pr: n },
        (None, None) if all_closed && input.ahead > 0 => {
            open_pr = true;
            PrStatus::Opening
        }
        (None, None) if all_closed => PrStatus::Empty,
        (None, None) => PrStatus::NotYet,
    };

    // At most `max_parallel_issues` runs live at once.
    starts.sort_by_key(|(priority, n, _)| (*priority, *n));
    // When some worktree's run couldn't be checked, nothing starts: the
    // cap can't be known to hold.
    let mut slots = if input.runs_unknown {
        0
    } else {
        input.max_parallel.saturating_sub(live)
    };
    let mut milestone_pr = milestone_pr;
    for (_, _, s) in starts {
        let queued = slots == 0;
        if !queued {
            slots -= 1;
        }
        match s.action.role {
            Role::IntegrationReviewer if queued => {
                milestone_pr = PrStatus::QueuedReview { pr: s.worktree };
                continue;
            }
            // The sequencer stays `Needed`: it starts when a slot frees up.
            Role::Sequencer if queued => continue,
            _ => {}
        }
        if queued {
            if let Some(row) = rows.iter_mut().find(|r| r.number == s.worktree)
                && let IssueStatus::Starting(a) = &row.status
            {
                row.status = IssueStatus::Queued(a.clone());
            }
            continue;
        }
        actions.push(TickAction::Start(Box::new(s)));
    }
    if open_pr {
        actions.push(TickAction::OpenMilestonePr { review: slots > 0 });
    }

    // Actions in order: sync, closes, merges, starts, the milestone PR.
    actions.sort_by_key(|a| match a {
        TickAction::SyncUpstream { .. } => 0,
        TickAction::Close { .. } => 1,
        TickAction::Merge { .. } => 2,
        TickAction::Start(_) => 3,
        TickAction::OpenMilestonePr { .. } => 4,
    });
    TickPlan {
        actions,
        rows,
        sync,
        milestone_pr,
        sequencer,
        live,
    }
}

// ---------------------------------------------------------------------------
// What `milestone status` prints.

/// The header's facts and the runner's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StatusHeader {
    pub milestone: String,
    pub branch: String,
    pub default_branch: String,
    pub behind: u64,
    /// The merger for the milestone's issue PRs, as resolved.
    pub merger: String,
    /// `Next tick in 4m`, or how to start a runner.
    pub runner: String,
}

/// `2 commits behind main`, `up to date with main`.
fn behind_text(behind: u64, default_branch: &str) -> String {
    match behind {
        0 => format!("up to date with {default_branch}"),
        1 => format!("1 commit behind {default_branch}"),
        n => format!("{n} commits behind {default_branch}"),
    }
}

/// `3m`, `12s`, `2h`.
fn age(seconds: i64) -> String {
    crate::run::ago_short(seconds)
        .trim_end_matches(" ago")
        .to_string()
}

/// The RUN cell of a row.
fn run_cell(status: &IssueStatus) -> String {
    match status {
        IssueStatus::Live(run) => {
            let mut cell = format!("{} · live", run.who());
            if let Some(s) = run.seconds {
                cell.push_str(&format!(" {}", age(s)));
            }
            if !run.log.is_empty() {
                cell.push_str(&format!("  {}", run.log));
            }
            cell
        }
        IssueStatus::Starting(a) => format!("{} · starting", who_of(a)),
        IssueStatus::Queued(a) => format!("-   (queued: {})", who_of(a)),
        IssueStatus::Merging { pr } => format!("-   (merging PR #{pr})"),
        IssueStatus::Closing { pr } => format!("-   (PR #{pr} merged; closing)"),
        IssueStatus::Human(why) => format!("-   ({why})"),
        IssueStatus::Waiting(on) => format!("-   (waiting on {on})"),
        IssueStatus::Unsequenced => "-   (waiting on the sequencer)".to_string(),
        IssueStatus::Spec => "-   (spec not approved)".to_string(),
        IssueStatus::Done | IssueStatus::Blocked(_) => "-".to_string(),
    }
}

fn who_of(a: &RunRole) -> String {
    match a.mode {
        Some(m) => format!("{} {}", a.role.as_str(), m.as_str()),
        None => a.role.as_str().to_string(),
    }
}

/// The milestone PR's line, if any.
pub fn pr_line(status: &PrStatus, default_branch: &str) -> Option<String> {
    Some(match status {
        PrStatus::NotYet => return None,
        PrStatus::Empty => format!(
            "Every issue is closed, and the milestone branch has nothing {default_branch} lacks: \
             no milestone PR to open"
        ),
        PrStatus::Opening => format!("Milestone PR into {default_branch}: opens this tick"),
        PrStatus::Reviewing { pr, run } => format!(
            "Milestone PR #{pr} into {default_branch}: integration review running ({} · live{})",
            run.who(),
            run.seconds
                .map(|s| format!(" {}", age(s)))
                .unwrap_or_default()
        ),
        PrStatus::StartingReview { pr } => format!(
            "Milestone PR #{pr} into {default_branch}: the integration review starts this tick"
        ),
        PrStatus::QueuedReview { pr } => {
            format!("Milestone PR #{pr} into {default_branch}: the integration review is queued")
        }
        PrStatus::ReviewStuck { pr } => format!(
            "Milestone PR #{pr} into {default_branch}: the integration reviewer ran twice \
             without a verdict: see `devlore run log {pr}` · waiting on you"
        ),
        PrStatus::WaitingOnHuman { pr, head } => format!(
            "Milestone PR #{pr} into {default_branch}: integration review passed at {} · \
             waiting on a human to merge it",
            short(head, 7)
        ),
        PrStatus::Changes { pr, head } => format!(
            "Milestone PR #{pr} into {default_branch}: the integration review at {} asked \
             for changes: file the fix issues it proposes into the milestone · waiting on you",
            short(head, 7)
        ),
        PrStatus::Merged { pr } => format!("Milestone PR #{pr} merged into {default_branch}"),
        PrStatus::NoIssues { pr } => format!(
            "Milestone PR #{pr} into {default_branch} is open, but the milestone has no issues: \
             check the milestone and its PR · waiting on you"
        ),
        PrStatus::WaitingOnIssues { pr } => format!(
            "Milestone PR #{pr} into {default_branch}: its integration review runs again once \
             every issue is closed"
        ),
    })
}

/// The summary line: `1 done · 1 in progress · 1 waiting on blockers · 1
/// waiting on you`.
pub fn summary(rows: &[Row]) -> String {
    let mut counts: BTreeMap<Bucket, usize> = BTreeMap::new();
    for r in rows {
        *counts.entry(r.status.bucket()).or_default() += 1;
    }
    let parts: Vec<String> = counts
        .iter()
        .map(|(bucket, n)| match bucket {
            Bucket::Done => format!("{n} done"),
            Bucket::InProgress => format!("{n} in progress"),
            Bucket::Queued => format!("{n} queued"),
            Bucket::Blockers => format!("{n} waiting on blockers"),
            Bucket::You => format!("{n} waiting on you"),
        })
        .collect();
    if parts.is_empty() {
        "no issues in the milestone".to_string()
    } else {
        parts.join(" · ")
    }
}

/// `milestone status`'s text: the header, one row per issue, the sync and
/// sequencer when they matter, the milestone PR, the summary and the
/// runner.
pub fn render_status(header: &StatusHeader, plan: &TickPlan) -> String {
    let mut out = format!(
        "Milestone {} · branch {} ({}) · merge: {}\n",
        header.milestone,
        header.branch,
        behind_text(header.behind, &header.default_branch),
        header.merger
    );
    let head = ["ISSUE", "TITLE", "STAGE", "BLOCKED BY", "RUN"];
    let cells: Vec<[String; 5]> = plan
        .rows
        .iter()
        .map(|r| {
            [
                r.number.to_string(),
                r.title.clone(),
                r.stage.clone(),
                if r.blocked_by.is_empty() {
                    "-".to_string()
                } else {
                    r.blocked_by
                        .iter()
                        .map(u64::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                },
                run_cell(&r.status),
            ]
        })
        .collect();
    let mut widths = head.map(|h| h.chars().count());
    for row in &cells {
        for (w, c) in widths.iter_mut().zip(row) {
            *w = (*w).max(c.chars().count());
        }
    }
    let line = |row: [&str; 5]| {
        let mut s = String::new();
        for (i, c) in row.iter().enumerate() {
            s.push_str(c);
            if i < row.len() - 1 {
                s.push_str(&" ".repeat(widths[i] + 2 - c.chars().count()));
            }
        }
        s.trim_end().to_string() + "\n"
    };
    out.push_str(&line(head));
    for row in &cells {
        out.push_str(&line(row.each_ref().map(String::as_str)));
    }
    if let SyncStatus::Held { prs, .. } = &plan.sync {
        let list: Vec<String> = prs
            .iter()
            .map(|(n, pr)| format!("PR #{pr} (#{n})"))
            .collect();
        out.push_str(&format!(
            "Merging {} into {} is held: {} touch{} files {} changed; {} developer merges it first\n",
            header.default_branch,
            header.branch,
            list.join(", "),
            if prs.len() == 1 { "es" } else { "" },
            header.default_branch,
            if prs.len() == 1 { "its" } else { "each" },
        ));
    }
    if let SyncStatus::NeedsHuman { .. } = &plan.sync {
        out.push_str(&format!(
            "Merging {} into {} needs a human: the merger for {} is human · waiting on you\n",
            header.default_branch, header.branch, header.branch
        ));
    }
    match &plan.sequencer {
        SequencerStatus::Idle => {}
        SequencerStatus::Needed { issues, .. } => out.push_str(&format!(
            "The sequencer orders {} before they start\n",
            hashes(issues)
        )),
        SequencerStatus::Running { issues, host } => out.push_str(&format!(
            "The sequencer is ordering {} (in #{host}'s worktree)\n",
            hashes(issues)
        )),
        SequencerStatus::Stuck { issues, .. } => out.push_str(&format!(
            "The sequencer ran twice without recording edges for {} · waiting on you\n",
            hashes(issues)
        )),
    }
    if let Some(l) = pr_line(&plan.milestone_pr, &header.default_branch) {
        out.push_str(&l);
        out.push('\n');
    }
    out.push_str(&summary(&plan.rows));
    out.push('\n');
    if !header.runner.is_empty() {
        out.push_str(&header.runner);
        out.push('\n');
    }
    out
}

fn hashes(list: &[u64]) -> String {
    list.iter()
        .map(|n| format!("#{n}"))
        .collect::<Vec<_>>()
        .join(", ")
}

// ---------------------------------------------------------------------------
// The milestone PR's body.

/// One issue in the milestone PR's table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrBodyRow {
    pub issue: u64,
    /// The approved spec hash (full; the table shows 8 digits).
    pub spec_hash: String,
    pub pr: Option<u64>,
    /// `passed`, `failed`, `off`, `-`.
    pub qa: String,
}

/// The line the integration review's state is on.
pub const INTEGRATION_PREFIX: &str = "Integration review: ";

/// `Integration review: integration-reviewer · codex · pending`.
pub fn integration_line(agent: Option<&str>, state: &str) -> String {
    match agent {
        Some(a) => format!("{INTEGRATION_PREFIX}integration-reviewer · {a} · {state}"),
        None => format!("{INTEGRATION_PREFIX}integration-reviewer · {state}"),
    }
}

/// What the milestone branch changes in devlore's own files
/// (`.devlore/`: the merge rules, identities, role overrides), compared
/// with the default branch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PolicyChange {
    None,
    /// These `.devlore/` files changed.
    Changed(Vec<String>),
    /// The forge's file list was cut short: they may have.
    Unknown,
}

impl PolicyChange {
    /// From the files the milestone branch changed since the merge base
    /// with the default branch.
    pub fn of(files: &[String], truncated: bool) -> PolicyChange {
        let changed: Vec<String> = files
            .iter()
            .filter(|f| f.starts_with(".devlore/"))
            .cloned()
            .collect();
        if !changed.is_empty() {
            PolicyChange::Changed(changed)
        } else if truncated {
            PolicyChange::Unknown
        } else {
            PolicyChange::None
        }
    }
}

/// The policy warning in the milestone PR's body, if any.
fn policy_warning(change: &PolicyChange, default_branch: &str) -> Option<String> {
    match change {
        PolicyChange::None => None,
        PolicyChange::Changed(files) => {
            let list: Vec<String> = files.iter().map(|f| format!("`{f}`")).collect();
            Some(format!(
                "**Policy change:** this milestone changes {}. Merging it changes devlore's \
                 rules on {default_branch} (merge rules, identities, checks): review that diff \
                 before approving.",
                list.join(", ")
            ))
        }
        PolicyChange::Unknown => Some(format!(
            "**Policy change unknown:** the forge listed too many files to tell whether this \
             milestone changes `.devlore/`: check `.devlore/config.yaml` against \
             {default_branch} before approving."
        )),
    }
}

/// The milestone PR's body: a policy warning when the milestone changes
/// `.devlore/`, a table of each issue, its approved spec hash, its PR and
/// its QA, then the integration review's line.
pub fn milestone_pr_body(
    milestone: &str,
    default_branch: &str,
    rows: &[PrBodyRow],
    integration: &str,
    policy: &PolicyChange,
) -> String {
    let mut out = format!("Milestone {milestone} into {default_branch}\n\n");
    if let Some(w) = policy_warning(policy, default_branch) {
        out.push_str(&w);
        out.push_str("\n\n");
    }
    out.push_str("| Issue | Spec hash | PR | QA |\n| --- | --- | --- | --- |\n");
    for r in rows {
        out.push_str(&format!(
            "| #{} | {} | {} | {} |\n",
            r.issue,
            short(&r.spec_hash, 8),
            r.pr.map_or_else(|| "-".to_string(), |p| format!("#{p}")),
            r.qa
        ));
    }
    out.push('\n');
    out.push_str(integration);
    out.push('\n');
    out
}

/// `body` with its integration line replaced by `line` (appended when it
/// has none).
pub fn replace_integration_line(body: &str, line: &str) -> String {
    let mut found = false;
    let mut lines: Vec<String> = body
        .lines()
        .map(|l| {
            if !found && l.starts_with(INTEGRATION_PREFIX) {
                found = true;
                line.to_string()
            } else {
                l.to_string()
            }
        })
        .collect();
    if !found {
        lines.push(String::new());
        lines.push(line.to_string());
    }
    let mut out = lines.join("\n");
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_round_trip_and_replace_any_old_block() {
        let block = Block {
            merge: Some(Merger::Agent),
            branch: Some("milestone/v1-editor".into()),
        };
        let line = block_line(&block);
        assert_eq!(
            line,
            "<!-- devlore:milestone v1 {\"merge\":\"agent\",\"branch\":\"milestone/v1-editor\"} -->"
        );
        let desc = write_block("Editor work.\n<!-- devlore:milestone v1 {bad -->\n", &block);
        assert_eq!(desc, format!("Editor work.\n\n{line}\n"));
        assert_eq!(read_block(&desc), BlockRead::Valid(block.clone()));
        assert_eq!(write_block("", &block), format!("{line}\n"));
        assert_eq!(read_block("no block"), BlockRead::Absent);
    }

    #[test]
    fn a_block_devlore_cant_read_fails_closed() {
        for desc in [
            "<!-- devlore:milestone v1 {\"merge\":\"anyone\"} -->",
            "<!-- devlore:milestone v1 {\"merge\":true} -->",
            "<!-- devlore:milestone v1 {merge: agent} -->",
            "<!-- devlore:milestone v1 [\"agent\"] -->",
            "<!-- devlore:milestone v2 {\"merge\":\"agent\"} -->",
            "<!-- devlore:milestone v1 {\"merge\":\"agent\"} -->\n<!-- devlore:milestone v1 {\"merge\":\"agent\"} -->",
            "<!-- devlore:milestone v1 {\"branch\":\"\"} -->",
        ] {
            let read = read_block(desc);
            assert!(matches!(read, BlockRead::Malformed(_)), "{desc}: {read:?}");
            assert_eq!(read.merge_setting(), Some(Merger::Human), "{desc}");
            assert_eq!(read.branch(), None, "{desc}");
        }
        assert_eq!(BlockRead::Absent.merge_setting(), None);
    }

    #[test]
    fn only_the_titles_own_branch_under_the_prefix_is_trusted() {
        let ok = |b: &str| check_branch(b, "milestone/", "main", "v1 editor");
        assert!(ok("milestone/v1-editor").is_ok());
        assert!(ok("main").unwrap_err().contains("default branch"));
        assert!(
            ok("release/v1-editor")
                .unwrap_err()
                .contains("doesn't start with")
        );
        assert!(
            ok("milestone/other")
                .unwrap_err()
                .contains("isn't `milestone/v1-editor`")
        );
        assert!(check_branch("x", "", "main", "t").is_err());
        assert_eq!(
            branch_name("milestone/", "v1 editor"),
            "milestone/v1-editor"
        );
        assert!(names("v1-editor", "v1 editor", 3));
        assert!(names("v1 editor", "v1 editor", 3));
        assert!(names("3", "v1 editor", 3));
        assert!(!names("v1", "v1 editor", 3));
        assert!(!names("", "", 3));
    }

    #[test]
    fn deps_files_parse_strictly() {
        assert_eq!(
            parse_deps("{\"edges\":[{\"issue\":45,\"blocked_by\":[44,43,43]}]}").unwrap(),
            [
                Edge {
                    issue: 45,
                    blocked_by: 43
                },
                Edge {
                    issue: 45,
                    blocked_by: 44
                }
            ]
        );
        assert_eq!(parse_deps("{\"edges\":[]}").unwrap(), []);
        assert!(parse_deps("{\"edges\":[{\"issue\":1,\"blocked_by\":[2],\"x\":1}]}").is_err());
        assert!(parse_deps("[]").is_err());
    }

    #[test]
    fn edges_must_stay_in_the_milestone_and_never_loop_on_one_issue() {
        let members: BTreeSet<u64> = [42, 43].into();
        let e = |issue, blocked_by| Edge { issue, blocked_by };
        assert_eq!(
            check_deps(&members, &[], &[e(43, 99)]),
            Err(DepsRefusal::NotInMilestone(vec![99]))
        );
        assert_eq!(
            check_deps(&members, &[], &[e(42, 42)]),
            Err(DepsRefusal::SelfEdge(42))
        );
        // Existing edges are not added again.
        assert_eq!(check_deps(&members, &[e(43, 42)], &[e(43, 42)]), Ok(vec![]));
    }
}
