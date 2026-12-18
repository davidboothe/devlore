//! Native branch protection as a backstop for the merge rules (forge.md,
//! "Native protection as a backstop"; ADR 0008; issue #13).
//!
//! devlore never trusts the forge's protection for its own decisions: every
//! merge still goes through `devlore pr merge`. Protection is there so a
//! stray `git push` or API call by an agent identity can't skip devlore.
//!
//! - [`desired`] turns `merge.rules` into one [`BranchProtection`] per
//!   protectable rule: a `human` rule takes direct pushes from everyone,
//!   lets only the humans merge and approve, and needs one approval; an
//!   `agent` rule lets the humans and the agent identity push and merge.
//! - [`BranchProtection::fit`] drops what a forge can't express
//!   ([`ProtectionSupport`]), so a forge is never asked for something it
//!   can't store and then reported as drifted forever.
//! - [`tighten`] merges the desired protection into what the forge has.
//!   It **only ever tightens**: a stricter existing setting is kept, and a
//!   change that would loosen something is not made but reported. Running
//!   it on its own result changes nothing, so `forge protect` is
//!   idempotent.
//!
//! Logins are compared case-insensitively (both forges do), and stored
//! lowercased.

use std::collections::BTreeSet;
use std::fmt;

use crate::build::merge::glob_match;
use crate::config::Config;
use crate::config::model::Merger;

/// Who may do something on a protected branch.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Allow {
    /// Anyone with write access to the repository.
    Anyone,
    /// Only these logins (lowercased). Empty: no one.
    Only(BTreeSet<String>),
}

impl Allow {
    /// Only `logins`, lowercased.
    pub fn only<I, S>(logins: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        Allow::Only(
            logins
                .into_iter()
                .map(|l| l.as_ref().to_lowercase())
                .collect(),
        )
    }

    /// No one.
    pub fn no_one() -> Self {
        Allow::Only(BTreeSet::new())
    }

    /// Whether `login` is allowed.
    pub fn allows(&self, login: &str) -> bool {
        match self {
            Allow::Anyone => true,
            Allow::Only(set) => set.contains(&login.to_lowercase()),
        }
    }
}

impl fmt::Display for Allow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Allow::Anyone => f.write_str("anyone with write access"),
            Allow::Only(set) if set.is_empty() => f.write_str("no one"),
            Allow::Only(set) => f.write_str(&set.iter().cloned().collect::<Vec<_>>().join(", ")),
        }
    }
}

/// One branch pattern's protection, forge-neutral.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct BranchProtection {
    /// A branch name or glob, as in `merge.rules[].target`.
    pub pattern: String,
    /// Who may push to the branch directly.
    pub push: Allow,
    /// Who may merge a PR into it.
    pub merge: Allow,
    /// Approving reviews a PR needs before it can merge.
    pub required_approvals: u32,
    /// Whose approvals count toward [`BranchProtection::required_approvals`].
    pub approvers: Allow,
    /// A push after an approval dismisses it.
    pub dismiss_stale_approvals: bool,
    /// A review requesting changes blocks the merge.
    pub block_on_rejected_reviews: bool,
    /// The last push must be approved by someone other than its pusher
    /// (GitHub).
    pub require_last_push_approval: bool,
    /// A code owner's review is required (`CODEOWNERS`). devlore never
    /// turns it on itself (it would need a `CODEOWNERS` file) but keeps it
    /// once a human has.
    #[serde(default)]
    pub require_code_owner_review: bool,
    /// Force pushes are allowed.
    pub allow_force_push: bool,
    /// The branch may be deleted.
    pub allow_deletion: bool,
    /// Who may bypass the protection: logins (Gitea) or actors (GitHub,
    /// e.g. `RepositoryRole 5`). devlore never adds any.
    pub bypass: BTreeSet<String>,
    /// Whether the protection applies to the pattern's branches at all.
    /// Always true on Gitea (a rule is named after its pattern). On GitHub
    /// a `devlore: <pattern>` ruleset can hold restrictions (which still
    /// protect its other refs) while its `include`/`exclude` leave the
    /// pattern out: then this is false, and [`tighten`] keeps those
    /// restrictions and sets it to true, so the next write covers the
    /// pattern again.
    #[serde(default = "yes")]
    pub covers_pattern: bool,
}

fn yes() -> bool {
    true
}

impl BranchProtection {
    /// No protection at all on `pattern`: what an unprotected branch is.
    pub fn none(pattern: &str) -> Self {
        BranchProtection {
            pattern: pattern.to_string(),
            push: Allow::Anyone,
            merge: Allow::Anyone,
            required_approvals: 0,
            approvers: Allow::Anyone,
            dismiss_stale_approvals: false,
            block_on_rejected_reviews: false,
            require_last_push_approval: false,
            require_code_owner_review: false,
            allow_force_push: true,
            allow_deletion: true,
            bypass: BTreeSet::new(),
            covers_pattern: true,
        }
    }

    /// This protection with what `support` can't express left out: a
    /// per-account list the forge can't hold becomes [`Allow::Anyone`] (or
    /// stays "no one" for pushes, which a required PR expresses), and an
    /// unsupported switch takes the value the forge always has.
    pub fn fit(mut self, support: &ProtectionSupport) -> Self {
        if !support.push_lists {
            self.push = match &self.push {
                Allow::Only(set) if set.is_empty() => Allow::no_one(),
                _ => Allow::Anyone,
            };
        }
        if !support.merge_lists {
            self.merge = Allow::Anyone;
        }
        if !support.approver_lists {
            self.approvers = Allow::Anyone;
        }
        if !support.last_push_approval {
            self.require_last_push_approval = false;
        }
        if !support.dismiss_stale {
            self.dismiss_stale_approvals = false;
        }
        if !support.block_on_rejected {
            self.block_on_rejected_reviews = false;
        }
        if !support.deletable_protected_branches {
            self.allow_deletion = false;
        }
        self
    }
}

/// What a forge's protection can express (see `docs/design/forge.md`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProtectionSupport {
    /// Direct pushes can be limited to named accounts (Gitea's push
    /// whitelist). Without it, only "no one" (a required PR) or "anyone".
    pub push_lists: bool,
    /// Merges can be limited to named accounts (Gitea's merge whitelist).
    pub merge_lists: bool,
    /// Only named accounts' approvals count (Gitea's approvals whitelist).
    pub approver_lists: bool,
    /// The last push needs someone else's approval (GitHub).
    pub last_push_approval: bool,
    /// Stale approvals can be dismissed on push.
    pub dismiss_stale: bool,
    /// A rejecting review can block the merge.
    pub block_on_rejected: bool,
    /// A protected branch can be deleted unless the protection says not
    /// (GitHub). On Gitea a protected branch can never be deleted.
    pub deletable_protected_branches: bool,
}

/// A merge rule devlore does not turn into protection, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Skipped {
    pub pattern: String,
    pub reason: String,
}

/// The protection the merge rules ask for, before it meets the forge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Desired {
    pub rules: Vec<BranchProtection>,
    pub skipped: Vec<Skipped>,
    /// Every identity login, lowercased: accounts protection takes rights
    /// away from when they aren't meant to have them.
    pub identities: BTreeSet<String>,
}

/// Why [`desired`] can't work out protection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DesiredError {
    /// No `identities.agent.user`.
    NoAgent,
    /// No human to allow (`human.user` unset and no `--human`).
    NoHumans,
    /// A login given as a human is an identity.
    HumanIsIdentity(String),
}

impl fmt::Display for DesiredError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DesiredError::NoAgent => f.write_str(
                "no agent identity (identities.agent.user): protection needs to know which \
                 account agents use",
            ),
            DesiredError::NoHumans => f.write_str(
                "no human account to allow: set `human.user` in your user config \
                 (~/.config/devlore/config.yaml) or pass --human <login>",
            ),
            DesiredError::HumanIsIdentity(login) => write!(
                f,
                "`{login}` is a devlore identity: an identity can't be one of the humans \
                 protection allows"
            ),
        }
    }
}

/// Branch names that must stay pushable by agents: a sample task and spec
/// branch for `config`'s prefixes.
fn agent_branches(config: &Config) -> Vec<String> {
    let branches = config.branches.as_ref();
    let task = branches
        .and_then(|b| b.task_prefix.clone())
        .unwrap_or_else(|| "task/".into());
    let spec = branches
        .and_then(|b| b.spec_prefix.clone())
        .unwrap_or_else(|| "spec/".into());
    vec![format!("{task}1-devlore"), format!("{spec}1-devlore")]
}

/// The protection `config`'s merge rules ask for, letting `humans` (the
/// human accounts, never identities) push, merge and approve where a human
/// merges.
///
/// - A rule whose pattern would match agents' task or spec branches (`*`,
///   `task/*`) is skipped: protecting it would stop agents pushing their
///   work.
/// - A `human` rule that lets a milestone or issue opt in to agent merges
///   (`allow_agent_when`) is protected as an `agent` rule: the forge can't
///   tell which merges opted in.
/// - Later rules for a pattern an earlier rule already covers are skipped,
///   as `merge.rules` uses the first match.
pub fn desired(config: &Config, humans: &[String]) -> Result<Desired, DesiredError> {
    let identities: BTreeSet<String> = config
        .identities
        .iter()
        .flat_map(|ids| ids.values())
        .filter_map(|id| id.user.as_deref())
        .map(str::to_lowercase)
        .collect();
    let agent = config
        .identities
        .as_ref()
        .and_then(|ids| ids.get("agent"))
        .and_then(|id| id.user.as_deref())
        .filter(|u| !u.is_empty())
        .map(str::to_lowercase)
        .ok_or(DesiredError::NoAgent)?;
    let humans: BTreeSet<String> = humans
        .iter()
        .map(|h| h.trim().to_lowercase())
        .filter(|h| !h.is_empty())
        .collect();
    if humans.is_empty() {
        return Err(DesiredError::NoHumans);
    }
    if let Some(h) = humans.iter().find(|h| identities.contains(*h)) {
        return Err(DesiredError::HumanIsIdentity(h.clone()));
    }
    let samples = agent_branches(config);
    let mut rules: Vec<BranchProtection> = Vec::new();
    let mut skipped = Vec::new();
    let merge_rules = config
        .merge
        .as_ref()
        .and_then(|m| m.rules.clone())
        .unwrap_or_default();
    for rule in merge_rules {
        let Some(pattern) = rule.target.clone().filter(|t| !t.is_empty()) else {
            continue;
        };
        if let Some(branch) = samples.iter().find(|b| glob_match(&pattern, b)) {
            skipped.push(Skipped {
                reason: format!(
                    "it matches agents' own branches (such as `{branch}`): protecting it would \
                     stop agents pushing their work"
                ),
                pattern,
            });
            continue;
        }
        if rules.iter().any(|r| r.pattern == pattern) {
            skipped.push(Skipped {
                pattern,
                reason: "an earlier rule has the same target".into(),
            });
            continue;
        }
        let agent_merges = match rule.merger {
            Some(Merger::Agent) => true,
            Some(Merger::Human) | None => rule
                .allow_agent_when
                .as_ref()
                .is_some_and(|l| !l.is_empty()),
        };
        let mut people = humans.clone();
        let protection = if agent_merges {
            people.insert(agent.clone());
            BranchProtection {
                pattern,
                push: Allow::Only(people.clone()),
                merge: Allow::Only(people),
                required_approvals: 0,
                approvers: Allow::Anyone,
                dismiss_stale_approvals: false,
                block_on_rejected_reviews: false,
                require_last_push_approval: false,
                require_code_owner_review: false,
                allow_force_push: false,
                allow_deletion: false,
                bypass: BTreeSet::new(),
                covers_pattern: true,
            }
        } else {
            // The agent merges too: `devlore pr merge` is the one merge
            // path (ADR 0008), and it runs as the agent identity. What the
            // forge holds it to is the humans' own approval.
            let mut mergers = people.clone();
            mergers.insert(agent.clone());
            BranchProtection {
                pattern,
                // No direct pushes at all: everything reaches the branch
                // through a PR a human approved, even a push made with a
                // human's own git credentials.
                push: Allow::no_one(),
                merge: Allow::Only(mergers),
                required_approvals: 1,
                approvers: Allow::Only(people),
                dismiss_stale_approvals: true,
                block_on_rejected_reviews: true,
                // Not asked for: agents push with the human's git
                // credentials, so the human is the last pusher and could
                // never approve (and the agent account, the PR's author,
                // can't either). Kept when a human turned it on.
                require_last_push_approval: false,
                require_code_owner_review: false,
                allow_force_push: false,
                allow_deletion: false,
                bypass: BTreeSet::new(),
                covers_pattern: true,
            }
        };
        rules.push(protection);
    }
    Ok(Desired {
        rules,
        skipped,
        identities,
    })
}

/// Whether branch `name` matches a Gitea protection rule name `rule`
/// (Gitea compiles it as a glob with `/` as separator: `*` and `?` stop at
/// `/`, `**` doesn't). `None` when the rule uses glob syntax this doesn't
/// read (`[...]`, `{a,b}`): callers treat that as a possible match.
pub fn gitea_rule_matches(rule: &str, name: &str) -> Option<bool> {
    if rule.contains(['[', ']', '{', '}', '\\']) {
        return None;
    }
    fn go(p: &[u8], s: &[u8]) -> bool {
        match p.first() {
            None => s.is_empty(),
            Some(b'*') if p.get(1) == Some(&b'*') => (0..=s.len()).any(|i| go(&p[2..], &s[i..])),
            Some(b'*') => {
                let stop = s.iter().position(|c| *c == b'/').unwrap_or(s.len());
                (0..=stop).any(|i| go(&p[1..], &s[i..]))
            }
            Some(b'?') => s.first().is_some_and(|c| *c != b'/') && go(&p[1..], &s[1..]),
            Some(c) => s.first() == Some(c) && go(&p[1..], &s[1..]),
        }
    }
    Some(go(rule.as_bytes(), name.as_bytes()))
}

/// Whether two Gitea protection rules can apply to one branch: each is
/// tried against a branch the other names (a glob's wildcards read as
/// `x`). Unknown glob syntax counts as overlapping.
pub fn gitea_rules_overlap(a: &str, b: &str) -> bool {
    a != b && globs_may_overlap(a, b)
}

/// Glob syntax that makes a name match more than itself.
const WILD: [char; 5] = ['*', '?', '[', '{', '\\'];

/// Whether two branch globs (or names) can match one branch name. With
/// wildcards in both it is conservative: they overlap unless their literal
/// prefixes, up to the first wildcard, diverge (neither is a prefix of the
/// other), or (with only `*` and `?`, which stay within a path segment)
/// their depths differ. With wildcards in at most one, the name is matched
/// exactly.
pub fn globs_may_overlap(a: &str, b: &str) -> bool {
    let prefix = |g: &str| g.find(WILD).map(|i| g[..i].to_string());
    match (prefix(a), prefix(b)) {
        (Some(pa), Some(pb)) => {
            // With only `*` and `?` (each within one path segment), a glob
            // matches names with exactly as many `/` as it has.
            let simple = |g: &str| !g.contains("**") && !g.contains(['[', '{', '\\']);
            let same_depth =
                !(simple(a) && simple(b)) || a.matches('/').count() == b.matches('/').count();
            same_depth && (pa.starts_with(&pb) || pb.starts_with(&pa))
        }
        (Some(_), None) => gitea_rule_matches(a, b).unwrap_or(true),
        (None, Some(_)) => gitea_rule_matches(b, a).unwrap_or(true),
        (None, None) => a == b,
    }
}

/// What [`tighten`] made of one rule.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tightened {
    /// The protection to write: never looser than the forge's, in any
    /// field.
    pub result: BranchProtection,
    /// Existing settings stricter than devlore asks for, kept as they are.
    pub kept: Vec<String>,
    /// Changes devlore wanted but didn't make, because they would loosen
    /// the forge's protection.
    pub refused: Vec<String>,
}

impl Tightened {
    /// Whether the forge already had exactly this.
    pub fn unchanged(&self, existing: Option<&BranchProtection>) -> bool {
        existing == Some(&self.result)
    }
}

/// One list merged: identities that `want` doesn't name lose access,
/// anyone else keeps it, and nobody is added to a list that exists.
fn tighten_allow(
    what: &str,
    have: &Allow,
    want: &Allow,
    identities: &BTreeSet<String>,
    out: &mut Tightened,
) -> Allow {
    match (have, want) {
        (_, Allow::Anyone) => {
            if have != &Allow::Anyone {
                out.kept.push(format!("{what}: {have}"));
            }
            have.clone()
        }
        (Allow::Anyone, Allow::Only(_)) => want.clone(),
        (Allow::Only(h), Allow::Only(w)) => {
            let result: BTreeSet<String> = h
                .iter()
                .filter(|login| !identities.contains(*login) || w.contains(*login))
                .cloned()
                .collect();
            let missing: Vec<&String> = w.iter().filter(|l| !result.contains(*l)).collect();
            if !missing.is_empty() {
                let names: Vec<&str> = missing.iter().map(|s| s.as_str()).collect();
                out.refused.push(format!(
                    "{what}: not adding {} (the forge allows only {}; adding would loosen it)",
                    names.join(", "),
                    Allow::Only(h.clone())
                ));
            }
            let teams: Vec<&str> = result
                .iter()
                .filter_map(|l| l.strip_prefix("team:"))
                .collect();
            if !teams.is_empty() {
                out.kept.push(format!(
                    "{what}: team(s) {} (check none of them has an agent's account)",
                    teams.join(", ")
                ));
            }
            let extra: Vec<&String> = result
                .iter()
                .filter(|l| !w.contains(*l) && !l.starts_with("team:"))
                .collect();
            if !extra.is_empty() {
                let names: Vec<&str> = extra.iter().map(|s| s.as_str()).collect();
                out.kept.push(format!("{what}: also {}", names.join(", ")));
            }
            Allow::Only(result)
        }
    }
}

/// Merges `want` into what the forge has (`have`, `None` when the pattern
/// is unprotected). Every field ends at least as strict as `have`'s.
pub fn tighten(
    have: Option<&BranchProtection>,
    want: &BranchProtection,
    identities: &BTreeSet<String>,
) -> Tightened {
    let none = BranchProtection::none(&want.pattern);
    let have = have.unwrap_or(&none);
    let mut out = Tightened {
        result: want.clone(),
        kept: Vec::new(),
        refused: Vec::new(),
    };
    let push = tighten_allow("push", &have.push, &want.push, identities, &mut out);
    let merge = tighten_allow("merge", &have.merge, &want.merge, identities, &mut out);
    let approvers = tighten_allow(
        "approvals that count",
        &have.approvers,
        &want.approvers,
        identities,
        &mut out,
    );
    if have.required_approvals > want.required_approvals {
        out.kept
            .push(format!("required approvals: {}", have.required_approvals));
    }
    let bypass: BTreeSet<String> = have
        .bypass
        .iter()
        .filter(|b| !identities.contains(&b.to_lowercase()))
        .cloned()
        .collect();
    if !bypass.is_empty() {
        out.kept.push(format!(
            "may bypass it: {} (check none of them is an agent's account)",
            bypass.iter().cloned().collect::<Vec<_>>().join(", ")
        ));
    }
    out.result = BranchProtection {
        pattern: want.pattern.clone(),
        push,
        merge,
        required_approvals: have.required_approvals.max(want.required_approvals),
        approvers,
        dismiss_stale_approvals: have.dismiss_stale_approvals || want.dismiss_stale_approvals,
        block_on_rejected_reviews: have.block_on_rejected_reviews || want.block_on_rejected_reviews,
        require_last_push_approval: have.require_last_push_approval
            || want.require_last_push_approval,
        require_code_owner_review: have.require_code_owner_review || want.require_code_owner_review,
        allow_force_push: have.allow_force_push && want.allow_force_push,
        allow_deletion: have.allow_deletion && want.allow_deletion,
        bypass,
        // Written so it covers the pattern, whatever the forge had.
        covers_pattern: true,
    };
    out
}

/// How `have` is looser than `want` asks, one phrase per difference, for
/// `doctor`. Empty when [`tighten`] would change nothing. `agent` names the
/// agent identity's login, for the merge difference doctor shows first.
pub fn drift(
    have: Option<&BranchProtection>,
    want: &BranchProtection,
    identities: &BTreeSet<String>,
    agent: Option<&str>,
) -> Vec<String> {
    let t = tighten(have, want, identities);
    if have == Some(&t.result) {
        return Vec::new();
    }
    let Some(have) = have else {
        return vec!["not protected".into()];
    };
    let r = &t.result;
    let mut out = Vec::new();
    if !have.covers_pattern {
        out.push(format!(
            "devlore's rule for {} doesn't cover it (its include or exclude leaves the branch \
             out)",
            have.pattern
        ));
    }
    // An agent that may merge without a human's approval counting.
    let unapproved = |p: &BranchProtection| {
        agent.is_some_and(|a| {
            p.merge.allows(a)
                && (p.required_approvals == 0 || identities.iter().any(|i| p.approvers.allows(i)))
        })
    };
    if unapproved(have) && !unapproved(r) {
        out.push(
            "forge lets agents merge without a human's approval, config says human".to_string(),
        );
    }
    if have.merge != r.merge {
        out.push(format!("merges allowed for {}", have.merge));
    }
    if have.push != r.push {
        out.push(format!("direct pushes allowed for {}", have.push));
    }
    if have.required_approvals != r.required_approvals {
        out.push(format!(
            "{} required approvals, config needs {}",
            have.required_approvals, r.required_approvals
        ));
    }
    if have.approvers != r.approvers {
        out.push(format!("approvals count from {}", have.approvers));
    }
    let switches = [
        (
            have.dismiss_stale_approvals != r.dismiss_stale_approvals,
            "stale approvals aren't dismissed",
        ),
        (
            have.block_on_rejected_reviews != r.block_on_rejected_reviews,
            "a rejecting review doesn't block the merge",
        ),
        (
            have.require_last_push_approval != r.require_last_push_approval,
            "the last push needn't be approved by someone else",
        ),
        (
            have.require_code_owner_review != r.require_code_owner_review,
            "a code owner's review isn't required",
        ),
        (
            have.allow_force_push != r.allow_force_push,
            "force pushes are allowed",
        ),
        (
            have.allow_deletion != r.allow_deletion,
            "the branch can be deleted",
        ),
        (have.bypass != r.bypass, "an identity may bypass it"),
    ];
    out.extend(
        switches
            .iter()
            .filter(|(d, _)| *d)
            .map(|(_, t)| t.to_string()),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ids() -> BTreeSet<String> {
        ["agent", "reviewer"]
            .iter()
            .map(|s| s.to_string())
            .collect()
    }

    fn main_rule() -> BranchProtection {
        BranchProtection {
            pattern: "main".into(),
            push: Allow::no_one(),
            merge: Allow::only(["agent", "david"]),
            required_approvals: 1,
            approvers: Allow::only(["david"]),
            dismiss_stale_approvals: true,
            block_on_rejected_reviews: true,
            require_last_push_approval: false,
            require_code_owner_review: false,
            allow_force_push: false,
            allow_deletion: false,
            bypass: BTreeSet::new(),
            covers_pattern: true,
        }
    }

    #[test]
    fn gitea_globs_overlap_like_gitea_matches_them() {
        assert_eq!(gitea_rule_matches("ma*", "main"), Some(true));
        assert_eq!(gitea_rule_matches("*", "milestone/x"), Some(false));
        assert_eq!(gitea_rule_matches("**", "milestone/x"), Some(true));
        assert_eq!(gitea_rule_matches("[m]ain", "main"), None);
        assert!(gitea_rules_overlap("main", "ma*"));
        assert!(gitea_rules_overlap("main", "**"));
        assert!(gitea_rules_overlap("milestone/*", "milestone/v1"));
        assert!(gitea_rules_overlap("milestone/*", "**"));
        assert!(!gitea_rules_overlap("milestone/*", "*"));
        assert!(!gitea_rules_overlap("main", "release"));
        assert!(!gitea_rules_overlap("main", "main"));
        assert!(gitea_rules_overlap("main", "{main,dev}"));
        // Glob against glob: one branch (`milestone/v1`) matches both.
        assert!(gitea_rules_overlap("milestone/*", "**/v1"));
        assert!(gitea_rules_overlap("milestone/*", "*/v*"));
        assert!(gitea_rules_overlap("milestone/*", "mile**"));
        assert!(!gitea_rules_overlap("milestone/*", "mile*"));
        assert!(!gitea_rules_overlap("milestone/*", "release/*"));
        assert!(!gitea_rules_overlap("milestone/*", "task/*"));
        assert!(globs_may_overlap("refs/heads/main", "refs/heads/ma*"));
        assert!(!globs_may_overlap("refs/heads/main", "refs/heads/dev"));
    }

    #[test]
    fn unprotected_becomes_the_desired_protection() {
        let t = tighten(None, &main_rule(), &ids());
        assert_eq!(t.result, main_rule());
        assert!(t.refused.is_empty() && t.kept.is_empty());
    }

    #[test]
    fn tightening_twice_changes_nothing() {
        let first = tighten(None, &main_rule(), &ids()).result;
        let second = tighten(Some(&first), &main_rule(), &ids());
        assert!(second.unchanged(Some(&first)));
    }

    #[test]
    fn stricter_settings_are_kept_and_loosening_is_refused() {
        let mut have = main_rule();
        have.merge = Allow::only(["alice", "agent", "reviewer"]);
        have.required_approvals = 2;
        have.allow_force_push = false;
        let t = tighten(Some(&have), &main_rule(), &ids());
        // The reviewer identity loses merge rights; the agent keeps its
        // (main lets it merge); alice keeps hers; david isn't added.
        assert_eq!(t.result.merge, Allow::only(["agent", "alice"]));
        assert_eq!(t.result.required_approvals, 2);
        assert!(
            t.refused.iter().any(|r| r.contains("not adding david")),
            "{t:?}"
        );
        assert!(t.kept.iter().any(|k| k.contains("required approvals: 2")));
    }

    #[test]
    fn kept_team_entries_are_reported() {
        let mut have = main_rule();
        have.merge = Allow::only(["david", "team:bots"]);
        let t = tighten(Some(&have), &main_rule(), &ids());
        assert_eq!(t.result.merge, Allow::only(["david", "team:bots"]));
        assert!(
            t.kept
                .iter()
                .any(|k| k.contains("team(s) bots (check none")),
            "{t:?}"
        );
    }

    #[test]
    fn tightening_keeps_last_push_approval_a_human_turned_on_and_never_turns_it_on() {
        let t = tighten(None, &main_rule(), &ids());
        assert!(!t.result.require_last_push_approval);
        let mut have = main_rule();
        have.require_last_push_approval = true;
        let t = tighten(Some(&have), &main_rule(), &ids());
        assert!(t.result.require_last_push_approval);
    }

    #[test]
    fn an_uncovered_rule_keeps_its_restrictions_is_written_and_drifts() {
        let mut have = main_rule();
        have.required_approvals = 2;
        have.covers_pattern = false;
        let t = tighten(Some(&have), &main_rule(), &ids());
        assert!(t.result.covers_pattern);
        assert_eq!(t.result.required_approvals, 2);
        assert!(!t.unchanged(Some(&have)));
        let d = drift(Some(&have), &main_rule(), &ids(), Some("agent"));
        assert_eq!(
            d,
            [
                "devlore's rule for main doesn't cover it (its include or exclude leaves the \
              branch out)"
            ]
        );
        assert!(drift(Some(&t.result), &main_rule(), &ids(), Some("agent")).is_empty());
    }

    #[test]
    fn drift_names_agent_merges_first() {
        let mut have = main_rule();
        have.required_approvals = 0;
        let d = drift(Some(&have), &main_rule(), &ids(), Some("agent"));
        assert_eq!(
            d,
            [
                "forge lets agents merge without a human's approval, config says human",
                "0 required approvals, config needs 1"
            ]
        );
        // The reviewer identity's approval counting is as loose.
        let mut have = main_rule();
        have.approvers = Allow::only(["david", "reviewer"]);
        let d = drift(Some(&have), &main_rule(), &ids(), Some("agent"));
        assert_eq!(
            d[0],
            "forge lets agents merge without a human's approval, config says human"
        );
        assert!(drift(Some(&main_rule()), &main_rule(), &ids(), Some("agent")).is_empty());
        assert_eq!(drift(None, &main_rule(), &ids(), None), ["not protected"]);
    }

    #[test]
    fn fit_drops_what_the_forge_cannot_hold() {
        let github = ProtectionSupport {
            push_lists: false,
            merge_lists: false,
            approver_lists: false,
            last_push_approval: true,
            dismiss_stale: true,
            block_on_rejected: false,
            deletable_protected_branches: true,
        };
        let fitted = main_rule().fit(&github);
        assert_eq!(fitted.push, Allow::no_one());
        assert_eq!(fitted.merge, Allow::Anyone);
        assert!(!fitted.block_on_rejected_reviews);
        let mut some_push = main_rule();
        some_push.push = Allow::only(["david"]);
        assert_eq!(some_push.fit(&github).push, Allow::Anyone);
    }

    fn config(yaml: &str) -> Config {
        crate::config::resolve(
            &crate::config::Inputs {
                project: Some(crate::config::FileInput {
                    path: "c.yaml".into(),
                    id: "c.yaml".into(),
                    text: yaml.into(),
                }),
                ..Default::default()
            },
            &NoPresets,
        )
        .unwrap()
        .config
    }

    struct NoPresets;
    impl crate::config::PresetLoader for NoPresets {
        fn load(
            &self,
            _from: &str,
            _r: &crate::config::PresetRef,
        ) -> Result<crate::config::PresetFile, String> {
            Err("no presets".into())
        }
    }

    #[test]
    fn desired_follows_the_rules_and_skips_agents_branches() {
        let c = config(
            "version: 1\nidentities:\n  agent: { user: Bot }\n  reviewer: { user: rev }\n\
             merge:\n  rules:\n    - { target: \"milestone/*\", merger: agent }\n\
             \x20   - { target: main, merger: human }\n    - { target: main, merger: agent }\n\
             \x20   - { target: release, merger: human, allow_agent_when: [milestone] }\n\
             \x20   - { target: \"task/*\", merger: human }\n    - { target: \"*\", merger: human }\n",
        );
        let d = desired(&c, &["David".into()]).unwrap();
        let patterns: Vec<&str> = d.rules.iter().map(|r| r.pattern.as_str()).collect();
        assert_eq!(patterns, ["milestone/*", "main", "release"]);
        assert_eq!(d.rules[0].merge, Allow::only(["bot", "david"]));
        assert_eq!(d.rules[1].merge, Allow::only(["bot", "david"]));
        assert_eq!(d.rules[1].approvers, Allow::only(["david"]));
        assert!(!d.rules[1].require_last_push_approval);
        assert_eq!(d.rules[1].push, Allow::no_one());
        assert_eq!(d.rules[1].required_approvals, 1);
        // allow_agent_when: protected as an agent rule.
        assert!(d.rules[2].merge.allows("bot"));
        let skipped: Vec<&str> = d.skipped.iter().map(|s| s.pattern.as_str()).collect();
        assert_eq!(skipped, ["main", "task/*", "*"]);
        assert_eq!(desired(&c, &[]).unwrap_err(), DesiredError::NoHumans);
        assert_eq!(
            desired(&c, &["rev".into()]).unwrap_err(),
            DesiredError::HumanIsIdentity("rev".into())
        );
    }
}
