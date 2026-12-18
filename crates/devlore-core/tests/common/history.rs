//! Replays a recorded event history (`fixtures/histories/*.json`) through
//! the spec and build reducers, evaluating `next`, the stage and the merge
//! gates after every step.
//!
//! # Fixture format
//!
//! ```text
//! {
//!   "name": "Typical review",
//!   "issue": 42,
//!   "config": { …worktree config, deep-merged over base-config.json… },
//!   "policy": { …target branch config, deep-merged over the result… }?,
//!   "body_hash": "<the issue body's hash at the start>",
//!   "steps": [ <step>, … ]
//! }
//! ```
//!
//! A step is one of:
//!
//! - `{"comment": {"author": "reviewer", "kind": "review", …fields}}`: a
//!   devlore event comment (id `ev_<step>`, comment id `1000 + step`);
//!   `"edited": true` marks it edited; `"text"` adds a plain comment body
//!   instead of an event when `kind` is absent.
//! - `{"forge": {…}}`: a change on the forge: `body_hash`, `head`,
//!   `base`, `mergeable` (`true`, `false` or `null`), `state` (`open`,
//!   `closed`, `merged`), `issue_closed`, `checks` (`{"test": "pending"}`,
//!   merged into the statuses; a new `head` clears them), `milestone_merge`,
//!   `issue_merge`, `native_approval` (`{"author", "head"}`).
//!
//! Any step may carry `"label"` and `"expect"`: a JSON object that must be
//! a subset of `next`'s JSON after the step.
//!
//! The PR exists once a `pr_open` event counted: its number, base and head
//! come from that event, then from `forge` changes.

#![allow(dead_code)]

use std::collections::BTreeMap;

use devlore_core::build::inputs::{
    CheckState, CheckStatus, Context, MergeSettings, PrInfo, PrState,
};
use devlore_core::build::merge::{GateResult, MergeDecision, gates, merge_decision, parse_merger};
use devlore_core::build::reduce::{BuildState, NativeApproval, Permission, Trust, reduce};
use devlore_core::build::stage::{Stage, stage};
use devlore_core::build::{Action, next};
use devlore_core::config::Config;
use devlore_core::event::{Event, EventKind};
use devlore_core::spec::reduce::{Comment, SpecState, reduce as spec_reduce};
use serde_json::{Map, Value};

pub const BASE_CONFIG: &str = include_str!("../fixtures/histories/base-config.json");

/// The issue URL every history uses.
pub const ISSUE_URL: &str = "https://github.com/acme/app/issues/42";

/// Deep-merges `over` onto `base`: maps key by key, anything else replaced
/// (as config layers merge).
pub fn merge_json(base: &mut Value, over: &Value) {
    match (base, over) {
        (Value::Object(b), Value::Object(o)) => {
            for (k, v) in o {
                match b.get_mut(k) {
                    Some(existing) if existing.is_object() && v.is_object() => {
                        merge_json(existing, v)
                    }
                    _ => {
                        b.insert(k.clone(), v.clone());
                    }
                }
            }
        }
        (b, o) => *b = o.clone(),
    }
}

/// The base config with `over` merged on.
pub fn config_with(over: &Value) -> Value {
    let mut base: Value = serde_json::from_str(BASE_CONFIG).unwrap();
    if !over.is_null() {
        merge_json(&mut base, over);
    }
    base
}

/// A history as loaded.
#[derive(Debug, Clone)]
pub struct History {
    pub name: String,
    pub issue: u64,
    pub config: Config,
    pub policy: Config,
    pub body_hash: String,
    pub steps: Vec<Value>,
}

impl History {
    pub fn parse(text: &str) -> History {
        let v: Value = serde_json::from_str(text).expect("history is JSON");
        History::from_value(&v)
    }

    pub fn from_value(v: &Value) -> History {
        let config_json = config_with(v.get("config").unwrap_or(&Value::Null));
        let mut policy_json = config_json.clone();
        if let Some(p) = v.get("policy") {
            merge_json(&mut policy_json, p);
        }
        History {
            name: v["name"].as_str().unwrap_or("history").to_string(),
            issue: v.get("issue").and_then(Value::as_u64).unwrap_or(42),
            config: serde_json::from_value(config_json).expect("config deserializes"),
            policy: serde_json::from_value(policy_json).expect("policy deserializes"),
            body_hash: v["body_hash"].as_str().expect("body_hash").to_string(),
            steps: v["steps"].as_array().expect("steps").clone(),
        }
    }
}

/// The world after some steps.
#[derive(Debug, Clone)]
pub struct World {
    pub issue: u64,
    pub config: Config,
    pub policy: Config,
    pub trust: Trust,
    pub comments: Vec<Comment>,
    pub body_hash: String,
    pub head: Option<String>,
    pub base: Option<String>,
    pub pr_state: PrState,
    pub mergeable: Option<bool>,
    pub issue_closed: bool,
    pub checks: BTreeMap<String, CheckState>,
    pub settings: MergeSettings,
    pub natives: Vec<NativeApproval>,
    pub links: BTreeMap<String, String>,
    steps_applied: usize,
}

/// What was evaluated after one step.
#[derive(Debug, Clone)]
pub struct Outcome {
    pub step: usize,
    pub label: Option<String>,
    pub action: Action,
    pub json: Value,
    pub stage: Stage,
}

impl World {
    pub fn new(h: &History) -> World {
        let trust = Trust::from_config(&h.config).with_permission("david", Permission::Write);
        World {
            issue: h.issue,
            config: h.config.clone(),
            policy: h.policy.clone(),
            trust,
            comments: Vec::new(),
            body_hash: h.body_hash.clone(),
            head: None,
            base: None,
            pr_state: PrState::Open,
            mergeable: Some(true),
            issue_closed: false,
            checks: BTreeMap::new(),
            settings: MergeSettings::default(),
            natives: Vec::new(),
            links: [(
                "R1.1".to_string(),
                "https://github.com/acme/app/pull/57#discussion_r123".to_string(),
            )]
            .into(),
            steps_applied: 0,
        }
    }

    /// Applies one step.
    pub fn apply(&mut self, step: &Value) {
        let n = self.steps_applied;
        self.steps_applied += 1;
        if let Some(c) = step.get("comment") {
            let mut fields: Map<String, Value> = c.as_object().expect("comment object").clone();
            let author = fields
                .remove("author")
                .and_then(|a| a.as_str().map(String::from));
            let author = author.expect("comment author");
            let edited = fields
                .remove("edited")
                .and_then(|e| e.as_bool())
                .unwrap_or(false);
            let body = match fields.remove("kind") {
                Some(Value::String(kind)) => {
                    let kind = EventKind::from_name(&kind).expect("known kind");
                    Event {
                        id: format!("ev_{n}"),
                        kind,
                        fields,
                        body: String::new(),
                    }
                    .to_comment()
                }
                _ => fields["text"].as_str().unwrap_or_default().to_string(),
            };
            self.comments.push(Comment {
                id: 1000 + n as u64,
                author,
                body,
                edited,
            });
        }
        if let Some(f) = step.get("forge") {
            if let Some(h) = f.get("body_hash").and_then(Value::as_str) {
                self.body_hash = h.to_string();
            }
            if let Some(h) = f.get("head").and_then(Value::as_str) {
                self.head = Some(h.to_string());
                self.checks.clear();
            }
            if let Some(b) = f.get("base").and_then(Value::as_str) {
                self.base = Some(b.to_string());
            }
            if let Some(m) = f.get("mergeable") {
                self.mergeable = m.as_bool();
            }
            if let Some(s) = f.get("state").and_then(Value::as_str) {
                self.pr_state = match s {
                    "open" => PrState::Open,
                    "closed" => PrState::Closed,
                    "merged" => PrState::Merged,
                    other => panic!("unknown PR state {other}"),
                };
            }
            if let Some(c) = f.get("issue_closed").and_then(Value::as_bool) {
                self.issue_closed = c;
            }
            if let Some(Value::Object(checks)) = f.get("checks") {
                for (name, state) in checks {
                    let state = match state.as_str().unwrap() {
                        "pending" => CheckState::Pending,
                        "success" => CheckState::Success,
                        "failure" => CheckState::Failure,
                        "error" => CheckState::Error,
                        other => panic!("unknown check state {other}"),
                    };
                    self.checks.insert(name.clone(), state);
                }
            }
            if let Some(m) = f.get("milestone_merge").and_then(Value::as_str) {
                self.settings.milestone = parse_merger(m);
            }
            if let Some(m) = f.get("issue_merge").and_then(Value::as_str) {
                self.settings.issue = parse_merger(m);
            }
            if let Some(a) = f.get("native_approval") {
                self.natives.push(NativeApproval {
                    author: a["author"].as_str().unwrap().into(),
                    head: a["head"].as_str().unwrap().into(),
                });
            }
        }
    }

    pub fn spec(&self) -> SpecState {
        spec_reduce(&self.comments, &self.trust, &self.body_hash)
    }

    pub fn build(&self) -> BuildState {
        reduce(&self.comments, &self.trust).with_native_approvals(&self.natives, &self.trust)
    }

    /// The PR as the forge would report it, once `pr_open` counted.
    pub fn pr(&self, build: &BuildState) -> Option<PrInfo> {
        let rec = build.pr.as_ref()?;
        Some(PrInfo {
            number: rec.pr,
            head: self.head.clone().unwrap_or_else(|| rec.head.clone()),
            base: self.base.clone().unwrap_or_else(|| rec.base.clone()),
            state: self.pr_state,
            mergeable: self.mergeable,
            url: format!("https://github.com/acme/app/pull/{}", rec.pr),
        })
    }

    fn statuses(&self) -> Vec<CheckStatus> {
        self.checks
            .iter()
            .map(|(name, state)| CheckStatus {
                name: name.clone(),
                state: *state,
            })
            .collect()
    }

    /// Runs `f` with the context for the world as it stands.
    pub fn with_context<T>(&self, f: impl FnOnce(&Context<'_>) -> T) -> T {
        let spec = self.spec();
        let build = self.build();
        let pr = self.pr(&build);
        let checks = self.statuses();
        let ctx = Context {
            issue: self.issue,
            issue_url: ISSUE_URL,
            issue_closed: self.issue_closed,
            current_hash: &self.body_hash,
            spec: &spec,
            build: &build,
            config: &self.config,
            policy: &self.policy,
            pr: pr.as_ref(),
            checks: &checks,
            merge_settings: self.settings,
            finding_links: &self.links,
        };
        f(&ctx)
    }

    pub fn next(&self) -> Action {
        self.with_context(next)
    }

    pub fn stage(&self) -> Stage {
        self.with_context(stage)
    }

    /// The gates at the PR head.
    pub fn gates(&self) -> Vec<GateResult> {
        self.with_context(|ctx| gates(ctx, &ctx.pr.expect("a PR").head.clone()))
    }

    pub fn merge_decision(&self) -> MergeDecision {
        self.with_context(|ctx| merge_decision(ctx, &ctx.pr.expect("a PR").head.clone()))
    }
}

/// Whether `expected` is a subset of `actual`: every key of an expected
/// object present and matching; arrays and scalars equal.
pub fn subset(expected: &Value, actual: &Value) -> bool {
    match (expected, actual) {
        (Value::Object(e), Value::Object(a)) => e
            .iter()
            .all(|(k, v)| a.get(k).is_some_and(|av| subset(v, av))),
        (e, a) => e == a,
    }
}

/// Replays every step, checking each step's `expect`, and returns what was
/// evaluated after each step. Panics naming the history and step on a
/// mismatch.
pub fn replay(h: &History) -> (World, Vec<Outcome>) {
    let mut world = World::new(h);
    let mut out = Vec::new();
    for (i, step) in h.steps.iter().enumerate() {
        world.apply(step);
        let action = world.next();
        let json = action.to_json();
        let label = step.get("label").and_then(Value::as_str).map(String::from);
        if let Some(expected) = step.get("expect") {
            assert!(
                subset(expected, &json),
                "{}: step {i}{}: expected {expected}, got {json}",
                h.name,
                label
                    .as_deref()
                    .map(|l| format!(" ({l})"))
                    .unwrap_or_default()
            );
        }
        // `next` never writes and is deterministic: twice gives the same.
        assert_eq!(
            world.next(),
            action,
            "{}: step {i}: next is not stable",
            h.name
        );
        out.push(Outcome {
            step: i,
            label,
            stage: world.stage(),
            action,
            json,
        });
    }
    (world, out)
}

/// The outcomes of the steps that carry an `expect`, as `(role or action,
/// mode)` pairs, in order.
pub fn expected_sequence(h: &History, outcomes: &[Outcome]) -> Vec<String> {
    outcomes
        .iter()
        .filter(|o| h.steps[o.step].get("expect").is_some())
        .map(|o| describe(&o.json))
        .collect()
}

/// `reviewer full`, `developer respond`, `qa`, `merge`, `ask-human escalation`, …
pub fn describe(json: &Value) -> String {
    let action = json["action"].as_str().unwrap();
    match action {
        "run-role" => {
            let role = json["role"].as_str().unwrap();
            match json.get("mode").and_then(Value::as_str) {
                Some(mode) => format!("{role} {mode}"),
                None => role.to_string(),
            }
        }
        "ask-human" => format!("ask-human {}", json["reason"].as_str().unwrap()),
        "wait" => format!("wait {}", json["on"].as_str().unwrap()),
        "blocked" => format!("blocked {}", json["reason"].as_str().unwrap()),
        other => other.to_string(),
    }
}
