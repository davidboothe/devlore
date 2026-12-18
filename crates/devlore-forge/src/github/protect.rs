//! Branch protection on GitHub as repository rulesets (forge.md, "Native
//! protection as a backstop").
//!
//! devlore manages one ruleset per protected pattern, named
//! `devlore: <pattern>` and targeting `refs/heads/<pattern>`. Rulesets
//! stack on GitHub (every active one applies), so another ruleset or a
//! classic branch protection rule can only add to it; devlore never reads
//! or changes those.
//!
//! | [`BranchProtection`] | Ruleset |
//! | --- | --- |
//! | `push` no one | a `pull_request` rule (no direct pushes) |
//! | `required_approvals`, `dismiss_stale_approvals`, `require_last_push_approval` | the `pull_request` rule's parameters |
//! | `allow_force_push` false | a `non_fast_forward` rule |
//! | `allow_deletion` false | a `deletion` rule |
//! | `bypass` | `bypass_actors`, as `<actor_type> <actor_id> (<bypass_mode>)` |
//!
//! Per-account merge, push and approver lists don't exist in rulesets
//! ([`ProtectionSupport`]). A ruleset that isn't `active` reads as no
//! protection. Rules devlore doesn't model (status checks, signed commits)
//! are kept on every write.

use serde_json::{Value, json};

use crate::types::{Allow, BranchProtection, ProtectionSupport};

/// What GitHub rulesets can express.
pub(crate) const SUPPORT: ProtectionSupport = ProtectionSupport {
    push_lists: false,
    merge_lists: false,
    approver_lists: false,
    last_push_approval: true,
    dismiss_stale: true,
    block_on_rejected: false,
    deletable_protected_branches: true,
};

/// The ruleset name devlore manages for `pattern`.
pub(crate) fn ruleset_name(pattern: &str) -> String {
    format!("devlore: {pattern}")
}

fn rule<'a>(ruleset: &'a Value, kind: &str) -> Option<&'a Value> {
    ruleset["rules"]
        .as_array()?
        .iter()
        .find(|r| r["type"].as_str() == Some(kind))
}

fn actor(a: &Value) -> String {
    let id = match &a["actor_id"] {
        Value::Null => "null".to_string(),
        other => other.to_string(),
    };
    format!(
        "{} {} ({})",
        a["actor_type"].as_str().unwrap_or("?"),
        id,
        a["bypass_mode"].as_str().unwrap_or("always")
    )
}

fn parse_actor(text: &str) -> Option<Value> {
    let (kind, rest) = text.split_once(' ')?;
    let (id, mode) = rest.split_once(" (")?;
    let mode = mode.strip_suffix(')')?;
    let id: Value = serde_json::from_str(id).ok()?;
    Some(json!({ "actor_type": kind, "actor_id": id, "bypass_mode": mode }))
}

/// The protection a full ruleset (`GET /rulesets/{id}`) gives `pattern`;
/// `None` when it isn't enforced.
pub(crate) fn from_ruleset(pattern: &str, ruleset: &Value) -> Option<BranchProtection> {
    if ruleset["enforcement"].as_str() != Some("active") {
        return None;
    }
    let mut p = BranchProtection::none(pattern);
    if let Some(pr) = rule(ruleset, "pull_request") {
        let params = &pr["parameters"];
        p.push = Allow::no_one();
        p.required_approvals = params["required_approving_review_count"]
            .as_u64()
            .unwrap_or(0) as u32;
        p.dismiss_stale_approvals = params["dismiss_stale_reviews_on_push"]
            .as_bool()
            .unwrap_or(false);
        p.require_last_push_approval = params["require_last_push_approval"]
            .as_bool()
            .unwrap_or(false);
    }
    p.allow_force_push = rule(ruleset, "non_fast_forward").is_none();
    p.allow_deletion = rule(ruleset, "deletion").is_none();
    p.bypass = ruleset["bypass_actors"]
        .as_array()
        .map(|list| list.iter().map(actor).collect())
        .unwrap_or_default();
    Some(p)
}

/// The ruleset to write for `p`, keeping whatever `existing` has that
/// devlore doesn't model.
pub(crate) fn ruleset_body(p: &BranchProtection, existing: Option<&Value>) -> Value {
    let mut rules: Vec<Value> = existing
        .and_then(|e| e["rules"].as_array())
        .map(|list| {
            list.iter()
                .filter(|r| {
                    !matches!(
                        r["type"].as_str(),
                        Some("pull_request" | "non_fast_forward" | "deletion")
                    )
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    if !p.allow_deletion {
        rules.push(json!({ "type": "deletion" }));
    }
    if !p.allow_force_push {
        rules.push(json!({ "type": "non_fast_forward" }));
    }
    if p.push == Allow::no_one() {
        let old = existing
            .and_then(|e| rule(e, "pull_request"))
            .map(|r| r["parameters"].clone())
            .unwrap_or(Value::Null);
        let keep = |key: &str| old[key].as_bool().unwrap_or(false);
        let mut params = json!({
            "required_approving_review_count": p.required_approvals,
            "dismiss_stale_reviews_on_push": p.dismiss_stale_approvals,
            "require_code_owner_review": keep("require_code_owner_review"),
            "require_last_push_approval": p.require_last_push_approval,
            "required_review_thread_resolution": keep("required_review_thread_resolution"),
        });
        if let Some(methods) = old.get("allowed_merge_methods") {
            params["allowed_merge_methods"] = methods.clone();
        }
        rules.push(json!({ "type": "pull_request", "parameters": params }));
    }
    let bypass: Vec<Value> = p.bypass.iter().filter_map(|b| parse_actor(b)).collect();
    json!({
        "name": ruleset_name(&p.pattern),
        "target": "branch",
        "enforcement": "active",
        "conditions": { "ref_name": { "include": [format!("refs/heads/{}", p.pattern)], "exclude": [] } },
        "rules": rules,
        "bypass_actors": bypass,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn main_rule() -> BranchProtection {
        BranchProtection {
            pattern: "main".into(),
            push: Allow::no_one(),
            merge: Allow::Anyone,
            required_approvals: 1,
            approvers: Allow::Anyone,
            dismiss_stale_approvals: true,
            block_on_rejected_reviews: false,
            require_last_push_approval: true,
            allow_force_push: false,
            allow_deletion: false,
            bypass: BTreeSet::new(),
        }
    }

    #[test]
    fn a_ruleset_round_trips() {
        let body = ruleset_body(&main_rule(), None);
        assert_eq!(body["name"], "devlore: main");
        assert_eq!(
            body["conditions"]["ref_name"]["include"][0],
            "refs/heads/main"
        );
        assert_eq!(from_ruleset("main", &body), Some(main_rule()));
    }

    #[test]
    fn unmodelled_rules_and_bypass_actors_are_kept() {
        let existing = json!({
            "enforcement": "active",
            "rules": [
                { "type": "required_signatures" },
                { "type": "pull_request", "parameters": { "required_approving_review_count": 2,
                  "require_code_owner_review": true, "allowed_merge_methods": ["squash"] } }
            ],
            "bypass_actors": [{ "actor_type": "RepositoryRole", "actor_id": 5, "bypass_mode": "pull_request" }]
        });
        let mut p = from_ruleset("main", &existing).unwrap();
        assert_eq!(p.required_approvals, 2);
        assert_eq!(
            p.bypass.iter().next().unwrap(),
            "RepositoryRole 5 (pull_request)"
        );
        p.allow_force_push = false;
        let body = ruleset_body(&p, Some(&existing));
        let types: Vec<&str> = body["rules"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["type"].as_str().unwrap())
            .collect();
        assert_eq!(
            types,
            ["required_signatures", "non_fast_forward", "pull_request"]
        );
        let pr = &body["rules"][2]["parameters"];
        assert_eq!(pr["require_code_owner_review"], true);
        assert_eq!(pr["allowed_merge_methods"], json!(["squash"]));
        assert_eq!(body["bypass_actors"][0]["actor_id"], 5);
    }

    #[test]
    fn a_disabled_ruleset_is_no_protection() {
        assert_eq!(
            from_ruleset("main", &json!({ "enforcement": "disabled" })),
            None
        );
    }
}
