//! Merge policy (forge.md, "Merge policy"; ADRs 0008, 0020): the gates a PR
//! must pass, and who may merge it.
//!
//! Both read the shared config on the PR's **target branch**
//! ([`Context::policy`]), never the worktree's, so a PR can't loosen its
//! own rule.

use super::events::Severity;
use super::inputs::{CheckState, Context, short};
use super::reduce::MergeApprovalRecord;
use crate::config::Config;
use crate::config::model::{MergeLevel, MergeMethod, MergeRule, Merger};

// ---------------------------------------------------------------------------
// Merger resolution.

/// Whether a branch name matches a rule's `target` glob: `*` matches any run
/// of characters (`/` included), `?` any one character; everything else
/// matches itself.
pub fn glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((sp, st)) = star {
            pi = sp + 1;
            ti = st + 1;
            star = Some((sp, st + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|&c| c == '*')
}

/// `agent` or `human`, as the spec header's `merge` writes it.
pub fn parse_merger(text: &str) -> Option<Merger> {
    match text.trim() {
        "agent" => Some(Merger::Agent),
        "human" => Some(Merger::Human),
        _ => None,
    }
}

/// The `merge` setting in a milestone description's
/// `<!-- devlore:milestone v1 {"merge":"agent",…} -->` block, if any. A
/// block devlore can't read (an edit that broke it, an unknown value, two
/// blocks) fails closed: it reads as `human`, so it can only tighten the
/// merger ([`crate::milestone::read_block`]).
pub fn milestone_merge_setting(description: &str) -> Option<Merger> {
    crate::milestone::read_block(description).merge_setting()
}

/// The branch rule that matched.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleMatch {
    /// Its index in `merge.rules`.
    pub index: usize,
    /// Its `target` glob.
    pub target: String,
    pub merger: Merger,
    pub allow_agent_when: Vec<MergeLevel>,
}

/// What a milestone or issue setting did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StepOutcome {
    /// It tightened the merger to `human`, or was allowed to loosen it.
    Applied,
    /// It matched the merger already in force.
    Unchanged,
    /// It would loosen the merger and the rule doesn't list its level in
    /// `allow_agent_when` (AC17).
    Ignored,
}

/// One level's setting and what it did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LevelStep {
    pub level: MergeLevel,
    pub setting: Merger,
    pub outcome: StepOutcome,
}

/// The resolved merger and how it was reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergerResolution {
    pub merger: Merger,
    /// The first rule matching the target branch; `None` when no rule
    /// matches, and the merger is then `human`.
    pub rule: Option<RuleMatch>,
    /// The milestone's step, then the issue's, for the levels that have a
    /// setting.
    pub steps: Vec<LevelStep>,
}

/// The config file merge rules are read from.
pub const CONFIG_PATH: &str = ".devlore/config.yaml";

impl MergerResolution {
    /// The source, for `pr merge`: ``rule `main` in .devlore/config.yaml
    /// on main``, then what the milestone and issue did.
    pub fn source(&self, target_branch: &str) -> String {
        let mut text = match &self.rule {
            Some(r) => format!("rule `{}` in {CONFIG_PATH} on {target_branch}", r.target),
            None => format!("no rule in {CONFIG_PATH} on {target_branch} matches"),
        };
        for step in &self.steps {
            let level = step.level.as_str();
            let setting = step.setting.as_str();
            match step.outcome {
                StepOutcome::Applied => text.push_str(&format!("; {level} sets {setting}")),
                StepOutcome::Unchanged => {}
                StepOutcome::Ignored => text.push_str(&format!(
                    "; {level} setting {setting} ignored: the rule doesn't allow it"
                )),
            }
        }
        text
    }

    /// `human (rule `main` in .devlore/config.yaml on main)`.
    pub fn describe(&self, target_branch: &str) -> String {
        format!("{} ({})", self.merger.as_str(), self.source(target_branch))
    }
}

/// Resolves who may merge into `target_branch` (forge.md, "Merger"): the
/// first rule in the target branch's `merge.rules` whose `target` matches
/// is the ceiling; the milestone's setting, then the issue's, may tighten
/// it to `human`, and may loosen it to `agent` only when the rule lists
/// that level in `allow_agent_when` and no earlier level said `human` (a
/// milestone's `human` caps its issues).
pub fn resolve_merger(
    policy: &Config,
    target_branch: &str,
    milestone: Option<Merger>,
    issue: Option<Merger>,
) -> MergerResolution {
    let rules: &[MergeRule] = policy
        .merge
        .as_ref()
        .and_then(|m| m.rules.as_deref())
        .unwrap_or_default();
    let rule = rules.iter().enumerate().find_map(|(index, r)| {
        let target = r.target.as_deref()?;
        glob_match(target, target_branch).then(|| RuleMatch {
            index,
            target: target.to_string(),
            merger: r.merger.unwrap_or(Merger::Human),
            allow_agent_when: r.allow_agent_when.clone().unwrap_or_default(),
        })
    });
    let mut merger = rule.as_ref().map_or(Merger::Human, |r| r.merger);
    let allowed = rule
        .as_ref()
        .map(|r| r.allow_agent_when.clone())
        .unwrap_or_default();
    let mut steps = Vec::new();
    // Once a level says `human`, a later level can only keep it: tighten
    // only, whatever `allow_agent_when` lists.
    let mut capped = false;
    for (level, setting) in [
        (MergeLevel::Milestone, milestone),
        (MergeLevel::Issue, issue),
    ] {
        let Some(setting) = setting else { continue };
        if setting == Merger::Human {
            capped = true;
        }
        let outcome = if setting == merger {
            StepOutcome::Unchanged
        } else if setting == Merger::Human || (allowed.contains(&level) && !capped) {
            merger = setting;
            StepOutcome::Applied
        } else {
            StepOutcome::Ignored
        };
        steps.push(LevelStep {
            level,
            setting,
            outcome,
        });
    }
    MergerResolution {
        merger,
        rule,
        steps,
    }
}

/// `merge.method` on the target branch; `squash` when unset.
pub fn merge_method(policy: &Config) -> MergeMethod {
    policy
        .merge
        .as_ref()
        .and_then(|m| m.method)
        .unwrap_or(MergeMethod::Squash)
}

// ---------------------------------------------------------------------------
// Gates.

/// The gates of forge.md § Gates, in its order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Gate {
    /// The spec is approved at the issue body's current hash.
    SpecApproved,
    /// The reviewer approved at the current PR head.
    ReviewApproved,
    /// Every blocking finding is `verified` or `dropped`.
    BlockingFindings,
    /// QA passed at the current head, if QA is enabled.
    Qa,
    /// The required CI checks pass at the head.
    RequiredChecks,
    /// There's no open escalation.
    NoOpenEscalation,
    /// The forge reports the PR as mergeable, and the head equals the head
    /// the gates were checked at.
    Mergeable,
}

impl Gate {
    pub const ALL: [Gate; 7] = [
        Gate::SpecApproved,
        Gate::ReviewApproved,
        Gate::BlockingFindings,
        Gate::Qa,
        Gate::RequiredChecks,
        Gate::NoOpenEscalation,
        Gate::Mergeable,
    ];

    /// A stable name, for JSON output.
    pub fn as_str(self) -> &'static str {
        match self {
            Gate::SpecApproved => "spec_approved",
            Gate::ReviewApproved => "review_approved",
            Gate::BlockingFindings => "blocking_findings",
            Gate::Qa => "qa",
            Gate::RequiredChecks => "required_checks",
            Gate::NoOpenEscalation => "no_open_escalation",
            Gate::Mergeable => "mergeable",
        }
    }
}

/// One gate's result. `pr merge` prints `✓ <text>` or `✗ <text>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GateResult {
    pub gate: Gate,
    pub pass: bool,
    pub text: String,
}

/// The required checks at the head, sorted into what's still missing or
/// pending, what failed, and what passed. Names keep config order.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequiredChecks {
    pub required: Vec<String>,
    /// Pending, or no status yet.
    pub pending: Vec<String>,
    /// `failure` or `error`.
    pub failing: Vec<String>,
}

impl RequiredChecks {
    pub fn passing(&self) -> bool {
        self.pending.is_empty() && self.failing.is_empty()
    }
}

/// Sorts `merge.required_checks` by their statuses at the head.
pub fn required_checks(ctx: &Context<'_>) -> RequiredChecks {
    let required = ctx.required_checks();
    let mut out = RequiredChecks {
        required: required.clone(),
        ..RequiredChecks::default()
    };
    for name in required {
        match ctx.checks.iter().find(|c| c.name == name).map(|c| c.state) {
            Some(CheckState::Success) => {}
            Some(CheckState::Failure | CheckState::Error) => out.failing.push(name),
            Some(CheckState::Pending) | None => out.pending.push(name),
        }
    }
    out
}

/// Checks every gate at `expected_head` (the head `pr merge` will pass to
/// the forge). Every gate is listed, passed or not.
pub fn gates(ctx: &Context<'_>, expected_head: &str) -> Vec<GateResult> {
    let head = short(expected_head, 7);
    let build = ctx.build;
    let mut out = Vec::new();
    let mut push = |gate, pass, text: String| out.push(GateResult { gate, pass, text });

    // Spec.
    let approved = ctx.spec.approval.as_ref().map(|a| a.hash.as_str());
    let hash8 = short(ctx.current_hash, 8);
    if ctx.spec_approved() && ctx.drift_check() && build.drift_at(ctx.current_hash).is_none() {
        // The drift check is part of building an approved spec.
        push(
            Gate::SpecApproved,
            false,
            format!(
                "spec #{} approved at {hash8}, but no drift check at {hash8}",
                ctx.issue
            ),
        );
    } else if ctx.spec_approved() {
        let at = short(approved.unwrap_or(ctx.current_hash), 8);
        push(
            Gate::SpecApproved,
            true,
            format!("spec #{} approved at {at} (current)", ctx.issue),
        );
    } else {
        let current = short(ctx.current_hash, 8);
        let text = match approved {
            Some(a) => format!(
                "spec #{} approved at {}, but the body is now {current}",
                ctx.issue,
                short(a, 8)
            ),
            None => format!("spec #{} not approved (body at {current})", ctx.issue),
        };
        push(Gate::SpecApproved, false, text);
    }

    // Review.
    match build.review_approved_at() {
        Some(at) if at == expected_head => push(
            Gate::ReviewApproved,
            true,
            format!("review approved at {head}"),
        ),
        Some(at) => push(
            Gate::ReviewApproved,
            false,
            format!("review approved at {}, not at {head}", short(at, 7)),
        ),
        None if build.review.is_none() => push(Gate::ReviewApproved, false, "no review yet".into()),
        None => push(
            Gate::ReviewApproved,
            false,
            format!("review not approved at {head}"),
        ),
    }

    // Blocking findings.
    let unresolved = build.unresolved_blocking();
    if unresolved.is_empty() {
        let blocking = build
            .findings
            .iter()
            .filter(|f| f.finding.severity == Severity::Blocking)
            .count();
        let text = if blocking == 0 {
            "blocking findings: none".to_string()
        } else {
            format!("blocking findings: all {blocking} verified or dropped")
        };
        push(Gate::BlockingFindings, true, text);
    } else {
        let list: Vec<String> = unresolved
            .iter()
            .map(|f| format!("{} is {}", f.finding.id, f.status))
            .collect();
        push(
            Gate::BlockingFindings,
            false,
            format!("blocking findings: {}", list.join(", ")),
        );
    }

    // QA.
    if !ctx.qa_enabled() {
        push(Gate::Qa, true, "QA off".into());
    } else {
        match build.qa_at(expected_head) {
            Some(super::events::QaVerdict::Pass) => {
                push(Gate::Qa, true, format!("QA passed at {head}"))
            }
            Some(super::events::QaVerdict::Fail) => {
                push(Gate::Qa, false, format!("QA failed at {head}"))
            }
            None => push(Gate::Qa, false, format!("no QA at {head}")),
        }
    }

    // Required checks.
    let checks = required_checks(ctx);
    if checks.required.is_empty() {
        push(Gate::RequiredChecks, true, "required checks: none".into());
    } else if checks.passing() {
        push(
            Gate::RequiredChecks,
            true,
            format!("required checks: {}", checks.required.join(", ")),
        );
    } else {
        let mut parts: Vec<String> = checks
            .failing
            .iter()
            .map(|c| format!("{c} failing"))
            .collect();
        parts.extend(checks.pending.iter().map(|c| format!("{c} pending")));
        push(
            Gate::RequiredChecks,
            false,
            format!("required checks: {}", parts.join(", ")),
        );
    }

    // Escalations, and major drift no human resolved (it asks the human
    // the same way).
    let open = build.open_escalations(ctx.fix_check_limit());
    let drift = build.drift_unresolved(ctx.current_hash);
    if open.is_empty() && !drift {
        push(Gate::NoOpenEscalation, true, "no open escalation".into());
    } else {
        let mut list: Vec<String> = open.iter().map(|e| e.summary()).collect();
        if drift {
            list.push(format!("major drift at {hash8} unresolved"));
        }
        push(
            Gate::NoOpenEscalation,
            false,
            format!("open escalation: {}", list.join("; ")),
        );
    }

    // Mergeable.
    match ctx.pr {
        None => push(Gate::Mergeable, false, "no PR".into()),
        Some(pr) if pr.state != super::inputs::PrState::Open => {
            push(Gate::Mergeable, false, "the PR is not open".into())
        }
        Some(pr) if pr.head != expected_head => push(
            Gate::Mergeable,
            false,
            format!(
                "head moved: gates checked at {head}, PR is at {}",
                short(&pr.head, 7)
            ),
        ),
        Some(pr) => match pr.mergeable {
            Some(true) => push(Gate::Mergeable, true, "mergeable".into()),
            Some(false) => push(Gate::Mergeable, false, "not mergeable (conflicts)".into()),
            None => push(Gate::Mergeable, false, "mergeability not known yet".into()),
        },
    }
    out
}

/// Why `pr merge` refuses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// This many gates failed.
    GatesFailed(usize),
    /// The merger is `human` and no human approved the merge at the head.
    NeedsHumanApproval,
}

impl Refusal {
    /// `Refused: 1 gate failed.`
    pub fn message(&self) -> String {
        match self {
            Refusal::GatesFailed(1) => "Refused: 1 gate failed.".into(),
            Refusal::GatesFailed(n) => format!("Refused: {n} gates failed."),
            Refusal::NeedsHumanApproval => {
                "Refused: the merger is human and no human approved the merge at this head.".into()
            }
        }
    }
}

/// Everything `pr merge` decides, before it calls the forge with
/// `expected_head`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergeDecision {
    /// The head the gates were checked at: pass it to the forge's merge.
    pub expected_head: String,
    pub gates: Vec<GateResult>,
    pub merger: MergerResolution,
    pub method: MergeMethod,
    /// The human approval at the head, when there is one.
    pub human_approval: Option<MergeApprovalRecord>,
}

impl MergeDecision {
    /// `None` when the merge may go ahead.
    pub fn refusal(&self) -> Option<Refusal> {
        let failed = self.gates.iter().filter(|g| !g.pass).count();
        if failed > 0 {
            Some(Refusal::GatesFailed(failed))
        } else if self.merger.merger == Merger::Human && self.human_approval.is_none() {
            Some(Refusal::NeedsHumanApproval)
        } else {
            None
        }
    }
}

/// Decides a merge at `expected_head` (the PR head, unless the caller pins
/// another): every gate, the merger for the PR's target branch, and the
/// human approval when the merger is `human`.
pub fn merge_decision(ctx: &Context<'_>, expected_head: &str) -> MergeDecision {
    let base = ctx.pr.map(|p| p.base.as_str()).unwrap_or_default();
    MergeDecision {
        expected_head: expected_head.to_string(),
        gates: gates(ctx, expected_head),
        merger: resolve_merger(
            ctx.policy,
            base,
            ctx.merge_settings.milestone,
            ctx.merge_settings.issue,
        ),
        method: merge_method(ctx.policy),
        human_approval: ctx.build.merge_approval_at(expected_head).cloned(),
    }
}

/// The findings line `devlore findings` ends with:
/// `2 of 3 blocking findings resolved · merge blocked by R1.2`.
pub fn findings_summary(build: &super::reduce::BuildState) -> String {
    let blocking: Vec<_> = build
        .findings
        .iter()
        .filter(|f| f.finding.severity == Severity::Blocking)
        .collect();
    let resolved = blocking
        .iter()
        .filter(|f| f.status.is_resolved_blocking())
        .count();
    let mut text = format!(
        "{resolved} of {} blocking findings resolved",
        blocking.len()
    );
    let blocked: Vec<&str> = blocking
        .iter()
        .filter(|f| !f.status.is_resolved_blocking())
        .map(|f| f.finding.id.as_str())
        .collect();
    if !blocked.is_empty() {
        text.push_str(&format!(" · merge blocked by {}", blocked.join(", ")));
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn globs() {
        assert!(glob_match("milestone/*", "milestone/v1-editor"));
        assert!(!glob_match("milestone/*", "main"));
        assert!(glob_match("*", "anything/at/all"));
        assert!(glob_match("main", "main"));
        assert!(!glob_match("main", "main2"));
        assert!(glob_match("rel-?", "rel-1"));
        assert!(glob_match("a*b*c", "axxbyyc"));
        assert!(!glob_match("a*b*c", "axxbyy"));
    }

    #[test]
    fn milestone_marker() {
        let desc = "Editor work.\n<!-- devlore:milestone v1 {\"merge\":\"agent\",\"branch\":\"milestone/v1-editor\"} -->\n";
        assert_eq!(milestone_merge_setting(desc), Some(Merger::Agent));
        assert_eq!(milestone_merge_setting("no marker"), None);
        // Fails closed.
        assert_eq!(
            milestone_merge_setting("<!-- devlore:milestone v1 {\"merge\":\"agnt\"} -->"),
            Some(Merger::Human)
        );
    }
}
