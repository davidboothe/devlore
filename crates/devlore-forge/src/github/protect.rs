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

/// Whether exclude entry `entry` can exclude a ref `pattern` names:
/// `refs/heads/<pattern>` itself, a glob over it, or one of GitHub's
/// special values (`~ALL`, `~DEFAULT_BRANCH`). Conservative: unknown
/// entries count.
fn excludes_own(pattern: &str, entry: &Value) -> bool {
    match entry.as_str() {
        Some(e) if e.starts_with('~') => true,
        // GitHub's ref globs may let `*` cross `/`: read every `*` as `**`
        // (broader, so more excludes go).
        Some(e) => {
            let wide = |g: &str| g.replace("**", "*").replace('*', "**");
            devlore_core::protect::globs_may_overlap(
                &wide(&format!("refs/heads/{pattern}")),
                &wide(e),
            )
        }
        None => true,
    }
}

/// Whether `pattern` has glob syntax, so it names a set of branches.
fn is_glob(pattern: &str) -> bool {
    pattern.contains(['*', '?', '[', ']', '{', '}', '\\'])
}

/// Whether include entry `entry` covers every ref `pattern` names:
/// `refs/heads/<pattern>` itself, `~ALL`, `~DEFAULT_BRANCH` when the
/// pattern is the default branch, or, for a literal pattern only, a glob
/// that matches it (with `*` kept within one path segment: stricter than
/// GitHub may be).
fn includes_own(pattern: &str, default_branch: Option<&str>, entry: &Value) -> bool {
    let own = format!("refs/heads/{pattern}");
    match entry.as_str() {
        Some("~ALL") => true,
        Some("~DEFAULT_BRANCH") => default_branch == Some(pattern),
        Some(e) if e == own => true,
        // A wildcard pattern names a set of branches: a glob that matches
        // its literal text (`release/?` matches `release/*`) may still miss
        // most of them, so only the exact entry counts for it.
        Some(_) if is_glob(pattern) => false,
        Some(e) => devlore_core::protect::gitea_rule_matches(e, &own) == Some(true),
        None => false,
    }
}

/// The protection a full ruleset (`GET /rulesets/{id}`) gives `pattern`:
/// `Ok(None)` when it isn't enforced (its rules aren't in effect).
///
/// An active ruleset whose `include` doesn't cover `refs/heads/<pattern>`,
/// or whose `exclude` takes it out, still protects its other refs: its
/// restrictions are returned with [`BranchProtection::covers_pattern`]
/// false, so tightening keeps every one of them while it adds the
/// pattern back.
///
/// A ruleset named `devlore: <pattern>` that targets tags or pushes is an
/// `Err`: rewriting it into a branch ruleset would drop what it protects,
/// so a human has to rename or remove it.
pub(crate) fn from_ruleset(
    pattern: &str,
    default_branch: Option<&str>,
    ruleset: &Value,
) -> Result<Option<BranchProtection>, String> {
    if ruleset["enforcement"].as_str() != Some("active") {
        return Ok(None);
    }
    let target = ruleset["target"].as_str().unwrap_or("branch");
    if target != "branch" {
        return Err(format!(
            "the ruleset `{}` targets {target}s, not branches: devlore won't rewrite it; \
             rename or remove it by hand",
            ruleset_name(pattern)
        ));
    }
    let included = ruleset["conditions"]["ref_name"]["include"]
        .as_array()
        .is_some_and(|inc| inc.iter().any(|r| includes_own(pattern, default_branch, r)));
    let excluded = ruleset["conditions"]["ref_name"]["exclude"]
        .as_array()
        .is_some_and(|ex| ex.iter().any(|r| excludes_own(pattern, r)));
    let mut p = BranchProtection::none(pattern);
    p.covers_pattern = included && !excluded;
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
        p.require_code_owner_review = params["require_code_owner_review"]
            .as_bool()
            .unwrap_or(false);
    }
    p.allow_force_push = rule(ruleset, "non_fast_forward").is_none();
    p.allow_deletion = rule(ruleset, "deletion").is_none();
    p.bypass = ruleset["bypass_actors"]
        .as_array()
        .map(|list| list.iter().map(actor).collect())
        .unwrap_or_default();
    Ok(Some(p))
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
        // Start from the parameters the ruleset has (keeping any devlore
        // doesn't model, e.g. `required_reviewers`), and set only the
        // modelled ones, which `p` already holds tightened.
        let mut params = existing
            .and_then(|e| rule(e, "pull_request"))
            .and_then(|r| r["parameters"].as_object().cloned())
            .unwrap_or_default();
        let keep = |params: &serde_json::Map<String, Value>, key: &str| {
            params.get(key).and_then(Value::as_bool).unwrap_or(false)
        };
        let thread_resolution = keep(&params, "required_review_thread_resolution");
        params.insert(
            "required_approving_review_count".into(),
            json!(p.required_approvals),
        );
        params.insert(
            "dismiss_stale_reviews_on_push".into(),
            json!(p.dismiss_stale_approvals),
        );
        params.insert(
            "require_code_owner_review".into(),
            json!(p.require_code_owner_review),
        );
        params.insert(
            "require_last_push_approval".into(),
            json!(p.require_last_push_approval),
        );
        params.insert(
            "required_review_thread_resolution".into(),
            json!(thread_resolution),
        );
        rules.push(json!({ "type": "pull_request", "parameters": params }));
    }
    let bypass: Vec<Value> = p.bypass.iter().filter_map(|b| parse_actor(b)).collect();
    // The refs it targets: devlore's pattern, plus whatever a human added.
    let refs = |key: &str| -> Vec<Value> {
        existing
            .and_then(|e| e["conditions"]["ref_name"][key].as_array())
            .cloned()
            .unwrap_or_default()
    };
    let mut include = refs("include");
    let own = json!(format!("refs/heads/{}", p.pattern));
    if !include.contains(&own) {
        include.insert(0, own);
    }
    let mut body = match existing {
        Some(Value::Object(e)) => {
            let mut b = serde_json::Map::new();
            // Keep fields devlore doesn't set (e.g. other conditions).
            if let Some(Value::Object(c)) = e.get("conditions") {
                b.insert("conditions".into(), Value::Object(c.clone()));
            }
            Value::Object(b)
        }
        _ => json!({}),
    };
    body["name"] = json!(ruleset_name(&p.pattern));
    body["target"] = json!("branch");
    body["enforcement"] = json!("active");
    // Excludes that would take the pattern's own refs out go (tightening),
    // so the ruleset really covers them.
    let exclude: Vec<Value> = refs("exclude")
        .into_iter()
        .filter(|e| !excludes_own(&p.pattern, e))
        .collect();
    body["conditions"]["ref_name"] = json!({ "include": include, "exclude": exclude });
    body["rules"] = json!(rules);
    body["bypass_actors"] = json!(bypass);
    body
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
            require_code_owner_review: false,
            allow_force_push: false,
            allow_deletion: false,
            bypass: BTreeSet::new(),
            covers_pattern: true,
        }
    }

    /// The ruleset devlore would write for `want`, given the stored one:
    /// what `GitHubForge::protection_apply` sends after `tighten`.
    fn apply(want: &BranchProtection, existing: &Value) -> Value {
        let pattern = want.pattern.clone();
        let have = from_ruleset(&pattern, Some("main"), existing).unwrap();
        let t = devlore_core::protect::tighten(have.as_ref(), want, &Default::default());
        assert!(
            !t.unchanged(have.as_ref()),
            "an uncovered pattern must be written"
        );
        ruleset_body(&t.result, Some(existing))
    }

    fn reread(pattern: &str, body: &Value) -> BranchProtection {
        from_ruleset(pattern, Some("main"), body).unwrap().unwrap()
    }

    #[test]
    fn a_ruleset_round_trips() {
        let body = ruleset_body(&main_rule(), None);
        assert_eq!(body["name"], "devlore: main");
        assert_eq!(
            body["conditions"]["ref_name"]["include"][0],
            "refs/heads/main"
        );
        assert_eq!(
            from_ruleset("main", Some("main"), &body),
            Ok(Some(main_rule()))
        );
    }

    #[test]
    fn unmodelled_rules_and_bypass_actors_are_kept() {
        let existing = json!({
            "enforcement": "active",
            "target": "branch",
            "conditions": { "ref_name": { "include": ["~DEFAULT_BRANCH"], "exclude": [] } },
            "rules": [
                { "type": "required_signatures" },
                { "type": "pull_request", "parameters": { "required_approving_review_count": 2,
                  "require_code_owner_review": true, "allowed_merge_methods": ["squash"] } }
            ],
            "bypass_actors": [{ "actor_type": "RepositoryRole", "actor_id": 5, "bypass_mode": "pull_request" }]
        });
        let mut p = reread("main", &existing);
        assert!(p.covers_pattern);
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
    fn an_exclude_of_the_own_ref_is_dropped_and_a_rerun_changes_nothing() {
        for exclude in ["refs/heads/main", "refs/heads/ma*", "~DEFAULT_BRANCH"] {
            let existing = json!({
                "enforcement": "active",
                "target": "branch",
                "conditions": { "ref_name": {
                    "include": ["refs/heads/main"],
                    "exclude": [exclude, "refs/heads/dev"] } },
                "rules": [], "bypass_actors": []
            });
            // Read with what it holds, but not covering main.
            assert!(!reread("main", &existing).covers_pattern, "{exclude}");
            let body = apply(&main_rule(), &existing);
            assert_eq!(
                body["conditions"]["ref_name"]["exclude"],
                json!(["refs/heads/dev"]),
                "{exclude}"
            );
            // What was written reads back as written: a rerun is a no-op.
            let read = reread("main", &body);
            assert_eq!(read, main_rule(), "{exclude}");
            assert_eq!(ruleset_body(&read, Some(&body)), body);
        }
    }

    // CodeRabbit 4982694656: repairing an exclude must not loosen the
    // ruleset's other refs.
    #[test]
    fn repairing_an_exclude_keeps_the_rulesets_stricter_rules() {
        let existing = json!({
            "enforcement": "active",
            "target": "branch",
            "conditions": { "ref_name": {
                "include": ["refs/heads/release/*"],
                "exclude": ["refs/heads/release/sandbox"] } },
            "rules": [
                { "type": "deletion" },
                { "type": "non_fast_forward" },
                { "type": "pull_request", "parameters": {
                    "required_approving_review_count": 2,
                    "dismiss_stale_reviews_on_push": true } }
            ],
            "bypass_actors": []
        });
        let have = reread("release/*", &existing);
        assert!(!have.covers_pattern);
        assert_eq!(have.required_approvals, 2);
        let mut want = main_rule();
        want.pattern = "release/*".into();
        want.require_last_push_approval = false;
        let body = apply(&want, &existing);
        assert_eq!(body["conditions"]["ref_name"]["exclude"], json!([]));
        let read = reread("release/*", &body);
        assert!(read.covers_pattern);
        assert_eq!(read.required_approvals, 2, "{body}");
        assert!(!read.allow_force_push && !read.allow_deletion);
        // A rerun changes nothing.
        let again = devlore_core::protect::tighten(Some(&read), &want, &Default::default());
        assert!(again.unchanged(Some(&read)));
    }

    // CodeRabbit 4982694665: a ruleset whose include was narrowed to other
    // refs gets the pattern back and keeps its rules.
    #[test]
    fn a_narrowed_include_gets_the_pattern_back_and_keeps_its_rules() {
        let existing = json!({
            "enforcement": "active",
            "target": "branch",
            "conditions": { "ref_name": { "include": ["refs/heads/release"], "exclude": [] } },
            "rules": [
                { "type": "required_signatures" },
                { "type": "pull_request", "parameters": {
                    "required_approving_review_count": 2,
                    "require_code_owner_review": true } }
            ],
            "bypass_actors": []
        });
        assert!(!reread("main", &existing).covers_pattern);
        let mut want = main_rule();
        want.require_last_push_approval = false;
        let body = apply(&want, &existing);
        assert_eq!(
            body["conditions"]["ref_name"]["include"],
            json!(["refs/heads/main", "refs/heads/release"])
        );
        assert!(
            body["rules"]
                .as_array()
                .unwrap()
                .iter()
                .any(|r| r["type"] == "required_signatures")
        );
        let read = reread("main", &body);
        assert!(read.covers_pattern);
        assert_eq!(read.required_approvals, 2);
        assert!(read.require_code_owner_review);
    }

    #[test]
    fn an_uncovered_agent_rule_keeps_its_pull_request_requirement() {
        // `milestone/*` is an agent rule: GitHub can't name who pushes, so
        // devlore asks for no PR rule; one a human set stays.
        let existing = json!({
            "enforcement": "active",
            "target": "branch",
            "conditions": { "ref_name": { "include": ["refs/heads/milestone/v1"], "exclude": [] } },
            "rules": [{ "type": "pull_request", "parameters": {
                "required_approving_review_count": 1 } }],
            "bypass_actors": []
        });
        let mut want = BranchProtection::none("milestone/*");
        want.allow_force_push = false;
        want.allow_deletion = false;
        let body = apply(&want, &existing);
        let read = reread("milestone/*", &body);
        assert!(read.covers_pattern);
        assert_eq!(read.push, Allow::no_one(), "{body}");
        assert_eq!(read.required_approvals, 1);
    }

    #[test]
    fn excludes_that_may_cover_the_own_refs_count() {
        let own = |p: &str, e: &str| excludes_own(p, &json!(e));
        assert!(own("milestone/*", "refs/heads/*"));
        assert!(own("milestone/*", "refs/heads/milestone/v1"));
        assert!(own("main", "refs/heads/m*"));
        assert!(!own("main", "refs/heads/dev"));
        assert!(!own("milestone/*", "refs/heads/release/*"));
    }

    #[test]
    fn a_ruleset_covers_only_branches_its_includes_name() {
        let with = |target: &str, include: Value| {
            let mut body = ruleset_body(&main_rule(), None);
            body["target"] = json!(target);
            body["conditions"]["ref_name"]["include"] = include;
            body
        };
        let covers = |default: Option<&str>, body: &Value| {
            from_ruleset("main", default, body)
                .unwrap()
                .unwrap()
                .covers_pattern
        };
        for covering in [
            json!(["refs/heads/main"]),
            json!(["~ALL"]),
            json!(["refs/heads/ma*"]),
            json!(["refs/heads/**"]),
            json!(["refs/heads/dev", "~DEFAULT_BRANCH"]),
        ] {
            assert!(
                covers(Some("main"), &with("branch", covering.clone())),
                "{covering}"
            );
        }
        for not_covering in [
            json!([]),
            json!(["refs/heads/dev"]),
            json!(["refs/tags/main"]),
            json!(["refs/heads/release/*"]),
        ] {
            assert!(
                !covers(Some("main"), &with("branch", not_covering.clone())),
                "{not_covering}"
            );
        }
        // ~DEFAULT_BRANCH covers main only when main is the default branch.
        assert!(!covers(
            Some("trunk"),
            &with("branch", json!(["~DEFAULT_BRANCH"]))
        ));
        // A tag or push ruleset named for the pattern is refused, never
        // rewritten into a branch ruleset.
        for target in ["tag", "push"] {
            let err =
                from_ruleset("main", Some("main"), &with(target, json!(["~ALL"]))).unwrap_err();
            assert!(err.contains("won't rewrite it"), "{err}");
        }
    }

    #[test]
    fn a_wildcard_pattern_is_covered_only_by_its_exact_include_or_all() {
        let rule = BranchProtection {
            pattern: "release/*".into(),
            ..main_rule()
        };
        let with = |include: Value| {
            let mut body = ruleset_body(&rule, None);
            body["name"] = json!(ruleset_name("release/*"));
            body["conditions"]["ref_name"]["include"] = include;
            body
        };
        let read = |body: &Value| {
            from_ruleset("release/*", Some("main"), body)
                .unwrap()
                .unwrap()
        };
        for covering in [json!(["refs/heads/release/*"]), json!(["~ALL"])] {
            assert!(read(&with(covering.clone())).covers_pattern, "{covering}");
        }
        // `?` matches the `*` character, but not `release/v1`; a glob that
        // matches the pattern's text proves nothing about its branches.
        for not_covering in [
            json!(["refs/heads/release/?"]),
            json!(["refs/heads/release/[*]"]),
            json!(["refs/heads/release/**"]),
            json!(["~DEFAULT_BRANCH"]),
        ] {
            assert!(
                !read(&with(not_covering.clone())).covers_pattern,
                "{not_covering}"
            );
        }
        // The repair adds the exact include and keeps the other one; a rerun
        // reads it as covered and writes the same body.
        let existing = with(json!(["refs/heads/release/?"]));
        let mut repaired = read(&existing);
        repaired.covers_pattern = true;
        let body = ruleset_body(&repaired, Some(&existing));
        let include = body["conditions"]["ref_name"]["include"]
            .as_array()
            .unwrap();
        assert!(include.contains(&json!("refs/heads/release/*")), "{body}");
        assert!(include.contains(&json!("refs/heads/release/?")), "{body}");
        let again = read(&body);
        assert!(again.covers_pattern);
        assert_eq!(ruleset_body(&again, Some(&body)), body);
    }

    #[test]
    fn a_disabled_ruleset_is_no_protection() {
        assert_eq!(
            from_ruleset("main", Some("main"), &json!({ "enforcement": "disabled" })),
            Ok(None)
        );
    }
}
