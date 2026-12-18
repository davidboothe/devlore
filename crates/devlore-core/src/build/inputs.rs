//! What `next`, the stage guards and the merge gates read, gathered by the
//! command (core has no network): one [`Context`].

use std::collections::BTreeMap;

use super::reduce::BuildState;
use crate::config::Config;
use crate::config::model::Merger;
use crate::spec::reduce::{SpecState, State};

/// A PR's state on the forge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PrState {
    Open,
    /// Closed without merging.
    Closed,
    Merged,
}

/// The issue's PR as the forge reports it now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrInfo {
    pub number: u64,
    /// The head commit SHA now.
    pub head: String,
    /// The target branch.
    pub base: String,
    pub state: PrState,
    /// `None` while the forge is still computing it.
    pub mergeable: Option<bool>,
    /// The PR's web URL, for `ask-human` links.
    pub url: String,
}

/// A CI status's state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CheckState {
    Pending,
    Success,
    Failure,
    Error,
}

/// One CI result at the PR head: the latest for its name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckStatus {
    /// Matched exactly against `merge.required_checks`.
    pub name: String,
    pub state: CheckState,
}

/// The milestone's and the issue's merge settings, read by the command
/// from the milestone description ([`milestone_merge_setting`]) and the
/// spec header's `merge` ([`parse_merger`]).
///
/// [`milestone_merge_setting`]: super::merge::milestone_merge_setting
/// [`parse_merger`]: super::merge::parse_merger
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MergeSettings {
    pub milestone: Option<Merger>,
    pub issue: Option<Merger>,
}

/// Everything the build logic reads about one issue.
#[derive(Debug, Clone)]
pub struct Context<'a> {
    pub issue: u64,
    /// The issue's web URL, for `ask-human` links.
    pub issue_url: &'a str,
    /// The issue is closed on the forge.
    pub issue_closed: bool,
    /// The issue body's current hash.
    pub current_hash: &'a str,
    /// The spec reducer's state at `current_hash` (stage 3).
    pub spec: &'a SpecState,
    /// The build reducer's state.
    pub build: &'a BuildState,
    /// The worktree's resolved config: roles, `workflow.*`.
    pub config: &'a Config,
    /// The shared config on the PR's target branch (ADR 0020): merge
    /// rules, method and required checks, and `workflow.qa` for the QA
    /// gate. Before a PR exists, pass the worktree's config.
    pub policy: &'a Config,
    /// The issue's PR, when [`BuildState::pr`] names one.
    pub pr: Option<&'a PrInfo>,
    /// CI statuses at the PR head.
    pub checks: &'a [CheckStatus],
    pub merge_settings: MergeSettings,
    /// Finding id to its review thread URL, for escalation links. A
    /// finding missing here links to the PR.
    pub finding_links: &'a BTreeMap<String, String>,
}

/// `workflow.review.fix_check_limit` when config doesn't set it.
pub const DEFAULT_FIX_CHECK_LIMIT: u32 = 2;

impl Context<'_> {
    /// `workflow.review.fix_check_limit`: the lower of the worktree's and
    /// the target branch's, where set, so a PR can't raise its own limit
    /// and put off an escalation.
    pub fn fix_check_limit(&self) -> u32 {
        let limit = |c: &Config| {
            c.workflow
                .as_ref()
                .and_then(|w| w.review.as_ref())
                .and_then(|r| r.fix_check_limit)
                .map(|n| u32::try_from(n.max(0)).unwrap_or(u32::MAX))
        };
        [limit(self.config), limit(self.policy)]
            .into_iter()
            .flatten()
            .min()
            .unwrap_or(DEFAULT_FIX_CHECK_LIMIT)
    }

    /// The drift check runs when either the worktree's or the target
    /// branch's `workflow.drift_check` says so, as for QA: a PR can't turn
    /// off its own drift check.
    pub fn drift_check(&self) -> bool {
        let on = |c: &Config| {
            c.workflow
                .as_ref()
                .and_then(|w| w.drift_check)
                .unwrap_or(false)
        };
        on(self.config) || on(self.policy)
    }

    /// QA runs when either the worktree's or the target branch's
    /// `workflow.qa` says so: a PR can't turn off its own QA gate.
    pub fn qa_enabled(&self) -> bool {
        let qa = |c: &Config| c.workflow.as_ref().and_then(|w| w.qa).unwrap_or(false);
        qa(self.config) || qa(self.policy)
    }

    /// `merge.required_checks` from the target branch.
    pub fn required_checks(&self) -> Vec<String> {
        self.policy
            .merge
            .as_ref()
            .and_then(|m| m.required_checks.clone())
            .unwrap_or_default()
    }

    /// The spec is approved at the current body hash.
    pub fn spec_approved(&self) -> bool {
        self.spec.state == State::Approved
    }

    /// The PR, if open.
    pub fn open_pr(&self) -> Option<&PrInfo> {
        self.pr.filter(|p| p.state == PrState::Open)
    }

    /// The link for a finding's thread, else the PR's, else the issue's.
    pub fn finding_link(&self, id: &str) -> String {
        self.finding_links
            .get(id)
            .cloned()
            .or_else(|| self.pr.map(|p| p.url.clone()))
            .unwrap_or_else(|| self.issue_url.to_string())
    }
}

/// The first `n` characters of a hash or SHA, for messages.
pub fn short(hash: &str, n: usize) -> &str {
    match hash.char_indices().nth(n) {
        Some((i, _)) => &hash[..i],
        None => hash,
    }
}
