//! `contract` tests for issue #13: `forge setup`, `forge protect` and
//! `doctor` run in-process against the fake forge (`FakeHub`), with the
//! `agent` and `reviewer` identities as their own accounts and `david` as
//! the human (a repository admin). The default branch's
//! `.devlore/config.yaml` lives on `main` in the fake.

use std::path::Path;

use devlore::build_cmd::PolicyFn;
use devlore::config_cmd::{self, Failure};
use devlore::content::Source;
use devlore::doctor_cmd::{self, DoctorInput, TokenCheck};
use devlore::forge_cmd::{self, Setup};
use devlore::{Output, spec_cmd};
use devlore_core::config::{Config, FileInput, Inputs};
use devlore_core::event::{Event, EventKind};
use devlore_forge::comment::new_event_id;
use devlore_forge::fake::{FakeForge, FakeHub};
use devlore_forge::{
    ActorHeader, Allow, BranchProtection, Forge, LabelSpec, NewComment, NewIssue, Permission,
};
use serde_json::{Map, Value};

const SHARED: &str = "\
version: 1
extends: base
forge: { kind: gitea, url: http://gitea.test, repo: o/r }
identities:
  agent: { user: agent }
  reviewer: { user: reviewer }
";

fn resolve(text: &str) -> Config {
    let inputs = Inputs {
        project: Some(FileInput {
            path: ".devlore/config.yaml".into(),
            id: ".devlore/config.yaml".into(),
            text: text.into(),
        }),
        ..Inputs::default()
    };
    match config_cmd::resolve_inputs(&inputs, Path::new("."), Source::Bundled) {
        Ok(r) => r.config,
        Err(Failure::Rendered(t) | Failure::Message(t)) => panic!("config: {t}"),
        Err(Failure::Silent) => panic!("config failed"),
    }
}

fn policy(forge: &dyn Forge, branch: &str, text: Option<&str>) -> Result<Config, Failure> {
    Ok(config_cmd::resolve_for_branch_with(
        Inputs::default(),
        Path::new("."),
        Source::Bundled,
        forge,
        branch,
        text,
    )?
    .config)
}

const POLICY: PolicyFn<'static> = &policy;

struct World {
    hub: FakeHub,
    agent: FakeForge,
    reviewer: FakeForge,
    david: FakeForge,
    config: Config,
}

fn world() -> World {
    let hub = FakeHub::new();
    hub.put_file("main", ".devlore/config.yaml", SHARED)
        .unwrap();
    hub.set_permission("agent", Permission::Write);
    hub.set_permission("reviewer", Permission::Write);
    hub.set_permission("david", Permission::Admin);
    World {
        agent: hub.login("agent"),
        reviewer: hub.login("reviewer"),
        david: hub.login("david"),
        hub,
        config: resolve(&format!("{SHARED}human: {{ user: david }}\n")),
    }
}

fn no_git(_: &str, _: &[(String, Vec<u8>)], _: &str) -> Result<(), String> {
    Err("the fake forge makes orphan branches itself".into())
}

impl World {
    fn setup(&self, protect: bool) -> Output {
        let setup = Setup {
            agent: &self.agent,
            identities: vec![
                (
                    "agent".into(),
                    Ok(Box::new(self.agent.clone()) as Box<dyn Forge>),
                ),
                (
                    "reviewer".into(),
                    Ok(Box::new(self.reviewer.clone()) as Box<dyn Forge>),
                ),
            ],
            human: protect.then(|| Ok(Box::new(self.david.clone()) as Box<dyn Forge>)),
            humans: Vec::new(),
            orphan: &no_git,
        };
        forge_cmd::setup(&setup, &self.config, POLICY, protect).expect("setup runs")
    }

    fn labels(&self) -> Vec<LabelSpec> {
        let mut l = self.agent.labels().unwrap();
        l.sort_by(|a, b| a.name.cmp(&b.name));
        l
    }
}

// [#13-AC7]
#[test]
fn setup_creates_every_label_fixes_a_wrong_colour_and_then_changes_nothing() {
    let w = world();
    // One label exists with the wrong colour.
    w.agent
        .labels_ensure(&[LabelSpec::new(
            "devlore/stage:review",
            "#000000",
            "devlore stage: review",
        )])
        .unwrap();
    let first = w.setup(false);
    assert!(first.success, "{}", first.stdout);
    assert!(
        first
            .stdout
            .contains("Labels      ✓ labels: 11 created, 1 updated (devlore/stage:review)\n"),
        "{}",
        first.stdout
    );
    let want: Vec<LabelSpec> = {
        let mut l = forge_cmd::devlore_labels(&w.config);
        l.sort_by(|a, b| a.name.cmp(&b.name));
        l
    };
    assert_eq!(w.labels(), want);
    let review = want
        .iter()
        .find(|l| l.name == "devlore/stage:review")
        .unwrap();
    assert_eq!(review.color, "fbca04");

    let second = w.setup(false);
    assert!(second.success, "{}", second.stdout);
    assert!(
        second
            .stdout
            .contains("Labels      ✓ 12 labels up to date\n"),
        "{}",
        second.stdout
    );
    assert!(second.stdout.contains("✓ assets branch devlore-assets\n"));
    assert_eq!(w.labels(), want);
}

// [#13-AC7]
#[test]
fn setup_uses_the_configured_label_colours() {
    let w = world();
    w.hub
        .put_file(
            "main",
            ".devlore/config.yaml",
            &format!(
                "{SHARED}labels:\n  devlore/stage:review: {{ color: \"#123456\", description: Ours }}\n"
            ),
        )
        .unwrap();
    assert!(w.setup(false).success);
    let review = w
        .labels()
        .into_iter()
        .find(|l| l.name == "devlore/stage:review")
        .unwrap();
    assert_eq!(
        (review.color.as_str(), review.description.as_str()),
        ("123456", "Ours")
    );
}

// [#13-AC8]
#[test]
fn setup_creates_the_assets_branch_with_no_history_shared_with_main() {
    let w = world();
    assert_eq!(w.agent.branch_get("devlore-assets").unwrap(), None);
    let out = w.setup(false);
    assert!(out.success, "{}", out.stdout);
    assert!(
        out.stdout
            .contains("Assets      ✓ assets branch devlore-assets created\n"),
        "{}",
        out.stdout
    );
    assert!(w.agent.branch_get("devlore-assets").unwrap().is_some());
    assert!(!w.hub.shares_history("devlore-assets", "main"));
    assert!(
        w.agent
            .file_get("devlore-assets", "README.md")
            .unwrap()
            .unwrap()
            .starts_with("# devlore assets\n")
    );
    // The code isn't there.
    assert_eq!(
        w.agent
            .file_get("devlore-assets", ".devlore/config.yaml")
            .unwrap(),
        None
    );
    // Run again: it is left alone.
    let sha = w.agent.branch_get("devlore-assets").unwrap().unwrap().sha;
    assert!(w.setup(false).success);
    assert_eq!(
        w.agent.branch_get("devlore-assets").unwrap().unwrap().sha,
        sha
    );
}

#[test]
fn setup_reports_disabled_dependencies_and_fails() {
    let w = world();
    w.hub.set_issue_dependencies(false);
    let out = w.setup(false);
    assert!(!out.success);
    assert!(
        out.stdout.contains(
            "✗ issue dependencies are disabled: Settings › Repository › Enable issue dependencies"
        ),
        "{}",
        out.stdout
    );
    assert!(out.stdout.ends_with("1 failed\n"), "{}", out.stdout);
}

#[test]
fn setup_checks_identity_permissions() {
    let w = world();
    w.hub.set_permission("reviewer", Permission::Read);
    w.hub.set_permission("agent", Permission::Admin);
    let out = w.setup(false);
    assert!(!out.success);
    assert!(
        out.stdout.contains("! agent (agent) is a repository admin"),
        "{}",
        out.stdout
    );
    assert!(
        out.stdout
            .contains("✗ reviewer (reviewer) has read access: it needs write"),
        "{}",
        out.stdout
    );
}

fn main_rule(merge: Allow) -> BranchProtection {
    let mut p = BranchProtection::none("main");
    p.merge = merge;
    p
}

#[test]
fn protect_writes_the_merge_rules_and_running_again_changes_nothing() {
    let w = world();
    let out = w.setup(true);
    assert!(out.success, "{}", out.stdout);
    let main = w.david.protection_get("main").unwrap().unwrap();
    // The agent merges through devlore (ADR 0008); only the human's
    // approval counts, and the reviewer identity can't merge.
    assert_eq!(main.merge, Allow::only(["agent", "david"]));
    assert!(!main.merge.allows("reviewer"));
    assert_eq!(main.push, Allow::no_one());
    assert_eq!(main.approvers, Allow::only(["david"]));
    assert_eq!(main.required_approvals, 1);
    assert!(main.dismiss_stale_approvals && main.block_on_rejected_reviews);
    assert!(!main.allow_force_push);
    let milestone = w.david.protection_get("milestone/*").unwrap().unwrap();
    assert_eq!(milestone.merge, Allow::only(["agent", "david"]));
    assert!(!milestone.merge.allows("reviewer"));
    // `*` would match task branches: never protected.
    assert_eq!(w.david.protection_get("*").unwrap(), None);
    assert!(out.stdout.contains("- *: not protected"), "{}", out.stdout);

    let again = forge_cmd::protect_cmd(&w.david, &w.config, POLICY, &[]).unwrap();
    assert!(again.success, "{}", again.stdout);
    assert!(
        again.stdout.contains("✓ main: up to date"),
        "{}",
        again.stdout
    );
    assert!(
        again.stdout.contains("✓ milestone/*: up to date"),
        "{}",
        again.stdout
    );
    assert_eq!(w.david.protection_get("main").unwrap().unwrap(), main);
}

#[test]
fn protect_never_loosens_and_says_what_it_kept() {
    let w = world();
    // An admin set main stricter than devlore would: two approvals, and
    // merges by alice (and the agent) only, plus the reviewer identity,
    // which devlore takes away.
    let mut strict = main_rule(Allow::only(["alice", "agent", "reviewer"]));
    strict.required_approvals = 2;
    strict.allow_force_push = false;
    w.hub.set_protection(strict);
    let out = forge_cmd::protect_cmd(&w.david, &w.config, POLICY, &[]).unwrap();
    let main = w.david.protection_get("main").unwrap().unwrap();
    assert_eq!(
        main.merge,
        Allow::only(["agent", "alice"]),
        "{}",
        out.stdout
    );
    assert_eq!(main.required_approvals, 2);
    assert!(out.stdout.contains("! main: "), "{}", out.stdout);
    assert!(
        out.stdout.contains("main: merge: not adding david"),
        "{}",
        out.stdout
    );
    assert!(
        out.stdout.contains("main: kept required approvals: 2"),
        "{}",
        out.stdout
    );
}

#[test]
fn protect_as_an_identity_is_refused_by_the_forge() {
    let w = world();
    let out = forge_cmd::protect_cmd(&w.agent, &w.config, POLICY, &[]).unwrap();
    assert!(!out.success);
    assert!(
        out.stdout
            .contains("protection needs repository admin rights"),
        "{}",
        out.stdout
    );
    assert_eq!(w.david.protection_get("main").unwrap(), None);
}

fn spec_approval(by: &str) -> NewComment {
    let mut fields = Map::new();
    fields.insert("hash".into(), Value::from("0".repeat(64)));
    fields.insert("by".into(), Value::from(by));
    NewComment::event(
        Event {
            id: new_event_id(),
            kind: EventKind::SpecApproval,
            fields,
            body: "Approved.".into(),
        },
        ActorHeader::new("human", None, "Spec approved"),
    )
}

fn doctor(w: &World, tokens: Vec<TokenCheck<'static>>) -> Output {
    let content = Source::Bundled;
    let dir = tempfile::tempdir().unwrap();
    let on_path = |_: &str| false;
    doctor_cmd::doctor(DoctorInput {
        version: "0.0.1",
        root: dir.path(),
        content: &content,
        config: Ok(w.config.clone()),
        tokens,
        policy: POLICY,
        on_path: &on_path,
        orca: devlore_core::run::OrcaState::NotOnPath,
        presence_failure: None,
    })
    .unwrap()
}

fn token(name: &str, forge: &FakeForge) -> TokenCheck<'static> {
    TokenCheck {
        name: name.into(),
        source: Some("keychain".into()),
        forge: Ok(Box::new(forge.clone())),
    }
}

// [#13-AC12]
#[test]
fn doctor_lists_a_reviewer_approval_and_an_edited_event_with_issue_comment_and_reason() {
    let w = world();
    let n = w
        .agent
        .issue_create(&NewIssue {
            title: "Export".into(),
            body: "spec".into(),
            ..NewIssue::default()
        })
        .unwrap()
        .number;
    // A spec approval marker posted by the reviewer identity.
    let approval = w
        .reviewer
        .comment_create(n, &spec_approval("reviewer"))
        .unwrap();
    // A devlore event edited after posting.
    let mut fields = Map::new();
    fields.insert("request_hash".into(), Value::from("1".repeat(64)));
    let start = w
        .agent
        .comment_create(
            n,
            &NewComment::event(
                Event {
                    id: new_event_id(),
                    kind: EventKind::SpecStart,
                    fields,
                    body: "The request.".into(),
                },
                ActorHeader::new("spec-author", None, "Spec started"),
            ),
        )
        .unwrap();
    w.hub
        .edit_comment("agent", start.id, &format!("{}\nedited", start.body))
        .unwrap();

    let out = doctor(
        &w,
        vec![
            token("agent", &w.agent),
            token("reviewer", &w.reviewer),
            token("human", &w.david),
        ],
    );
    let events: Vec<&str> = out
        .stdout
        .lines()
        .skip_while(|l| !l.starts_with("Events"))
        .take_while(|l| l.starts_with("Events") || l.starts_with(' '))
        .collect();
    assert_eq!(
        events,
        [
            format!(
                "Events      ! #{n}: comment {} (spec_approval) from reviewer: human event from \
                 identity account `reviewer`; ignored",
                approval.id
            ),
            format!(
                "            ! #{n}: comment {} (spec_start) from agent: edited after posting; \
                 ignored",
                start.id
            ),
        ],
        "{}",
        out.stdout
    );
}

#[test]
fn doctor_on_a_set_up_forge_passes_with_warnings_only() {
    let w = world();
    assert!(w.setup(true).success);
    let out = doctor(
        &w,
        vec![
            token("agent", &w.agent),
            token("reviewer", &w.reviewer),
            token("human", &w.david),
        ],
    );
    // No stubs in the empty root: a warning, not a failure.
    assert!(out.success, "{}", out.stdout);
    assert!(
        out.stdout.contains("Protection  ✓ milestone/*   ✓ main\n"),
        "{}",
        out.stdout
    );
    assert!(
        out.stdout
            .contains("Events      ✓ no ignored events on 0 open issues\n")
    );
}

#[test]
fn doctor_reports_loosened_protection_and_a_target_config_without_identities() {
    let w = world();
    assert!(w.setup(true).success);
    w.hub.set_protection(main_rule(Allow::Anyone));
    let out = doctor(&w, vec![token("agent", &w.agent), token("human", &w.david)]);
    assert!(
        out.stdout.contains(
            "! main: forge lets agents merge without a human's approval, config says human; \
             merges allowed for anyone with write access; direct pushes allowed for anyone \
             with write access"
        ),
        "{}",
        out.stdout
    );
    assert!(out.success, "only warnings: {}", out.stdout);
    w.hub
        .put_file(
            "main",
            ".devlore/config.yaml",
            "version: 1\nextends: base\n",
        )
        .unwrap();
    let out = doctor(&w, vec![token("agent", &w.agent), token("human", &w.david)]);
    assert!(
        out.stdout.contains(
            "main's .devlore/config.yaml has no identities: every agent event is ignored"
        ),
        "{}",
        out.stdout
    );
    let _ = spec_cmd::AGENT;
}

/// Picked up from #11's deferred list: a target config without
/// identities makes every agent event silently not count, so commands
/// that judge events say so.
#[test]
fn next_warns_when_the_target_config_has_no_identities() {
    let w = world();
    w.hub
        .put_file(
            "main",
            ".devlore/config.yaml",
            "version: 1\nextends: base\n",
        )
        .unwrap();
    let n = w
        .agent
        .issue_create(&NewIssue {
            title: "t".into(),
            ..NewIssue::default()
        })
        .unwrap()
        .number;
    let out = devlore::build_cmd::next_cmd(&w.agent, &w.config, POLICY, n, true).unwrap();
    assert!(
        out.stderr
            .contains("main's .devlore/config.yaml has no identities: every devlore event"),
        "{}",
        out.stderr
    );
}

#[test]
fn protect_refuses_a_pattern_another_rule_already_covers() {
    let w = world();
    // A glob rule that already protects main more strictly.
    let mut glob = BranchProtection::none("ma*");
    glob.required_approvals = 2;
    w.hub.set_protection(glob.clone());
    let out = forge_cmd::protect_cmd(&w.david, &w.config, POLICY, &[]).unwrap();
    assert!(!out.success, "{}", out.stdout);
    assert!(
        out.stdout
            .contains("✗ main: not changed: protection rule(s) ma* also match it"),
        "{}",
        out.stdout
    );
    assert_eq!(w.david.protection_get("main").unwrap(), None);
    assert_eq!(w.david.protection_get("ma*").unwrap(), Some(glob));
    // milestone/* doesn't overlap it, and is protected.
    assert!(w.david.protection_get("milestone/*").unwrap().is_some());
    let doctor_out = doctor(&w, vec![token("agent", &w.agent), token("human", &w.david)]);
    assert!(
        doctor_out
            .stdout
            .contains("! main: protection rule(s) ma* also match it"),
        "{}",
        doctor_out.stdout
    );
}

#[test]
fn doctor_on_github_warns_that_merges_are_not_restricted_without_code_owner_review() {
    let hub = FakeHub::with_capabilities(devlore_forge::Capabilities {
        native_review_state: false,
        native_sub_issues: true,
    });
    hub.put_file("main", ".devlore/config.yaml", SHARED)
        .unwrap();
    hub.set_permission("agent", Permission::Write);
    hub.set_permission("reviewer", Permission::Write);
    hub.set_permission("david", Permission::Admin);
    let w = World {
        agent: hub.login("agent"),
        reviewer: hub.login("reviewer"),
        david: hub.login("david"),
        hub,
        config: resolve(&format!("{SHARED}human: {{ user: david }}\n")),
    };
    let out = forge_cmd::protect_cmd(&w.david, &w.config, POLICY, &[]).unwrap();
    assert!(out.success, "{}", out.stdout);
    let main = w.david.protection_get("main").unwrap().unwrap();
    assert_eq!(main.push, Allow::no_one());
    assert_eq!(main.merge, Allow::Anyone);
    // Never turned on: it would deadlock (the human pushes for agents).
    assert!(!main.require_last_push_approval);
    let tokens = vec![token("agent", &w.agent), token("human", &w.david)];
    let text = doctor(&w, tokens).stdout;
    assert!(
        text.contains("! main: the forge can't limit who merges: the machine account could"),
        "{text}"
    );
    // With code-owner review required (by hand), the warning goes.
    let mut owned = main;
    owned.require_code_owner_review = true;
    w.hub.set_protection(owned);
    let tokens = vec![token("agent", &w.agent), token("human", &w.david)];
    let text = doctor(&w, tokens).stdout;
    assert!(!text.contains("can't limit who merges"), "{text}");
    assert!(text.contains("✓ main"), "{text}");
}

#[test]
fn the_git_orphan_push_refuses_an_origin_with_several_push_urls() {
    let dir = tempfile::tempdir().unwrap();
    let git = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .arg("-C")
            .arg(dir.path())
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "git {args:?}");
    };
    git(&["init", "-q"]);
    git(&["remote", "add", "origin", "http://gitea.test/o/r.git"]);
    git(&[
        "remote",
        "set-url",
        "--add",
        "--push",
        "origin",
        "http://gitea.test/o/r.git",
    ]);
    git(&[
        "remote",
        "set-url",
        "--add",
        "--push",
        "origin",
        "http://mirror.test/o/r.git",
    ]);
    let files = vec![("README.md".to_string(), b"x\n".to_vec())];
    let err = forge_cmd::git_orphan(
        dir.path(),
        "http://gitea.test",
        "o/r",
        "devlore-assets",
        &files,
        "m",
    )
    .unwrap_err();
    assert!(err.contains("pushes to 2 URLs"), "{err}");
    // One push URL on another host: refused too, token not shown.
    git(&["remote", "remove", "origin"]);
    git(&[
        "remote",
        "add",
        "origin",
        "http://u:s3cr3t@mirror.test/o/r.git",
    ]);
    let err = forge_cmd::git_orphan(
        dir.path(),
        "http://gitea.test",
        "o/r",
        "devlore-assets",
        &files,
        "m",
    )
    .unwrap_err();
    assert!(err.contains("not o/r on http://gitea.test"), "{err}");
    assert!(!err.contains("s3cr3t"), "{err}");
}

#[test]
fn doctor_reports_a_rule_that_does_not_cover_its_branch_and_protect_repairs_it() {
    let hub = FakeHub::with_capabilities(devlore_forge::Capabilities {
        native_review_state: false,
        native_sub_issues: true,
    });
    hub.put_file("main", ".devlore/config.yaml", SHARED)
        .unwrap();
    hub.set_permission("agent", Permission::Write);
    hub.set_permission("david", Permission::Admin);
    let w = World {
        agent: hub.login("agent"),
        reviewer: hub.login("reviewer"),
        david: hub.login("david"),
        hub,
        config: resolve(&format!("{SHARED}human: {{ user: david }}\n")),
    };
    assert!(
        forge_cmd::protect_cmd(&w.david, &w.config, POLICY, &[])
            .unwrap()
            .success
    );
    // A human narrowed the ruleset so it no longer covers main, and made it
    // stricter for the refs it still covers.
    let mut narrowed = w.david.protection_get("main").unwrap().unwrap();
    narrowed.covers_pattern = false;
    narrowed.required_approvals = 2;
    narrowed.require_code_owner_review = true;
    w.hub.set_protection(narrowed);
    let text = doctor(&w, vec![token("agent", &w.agent), token("human", &w.david)]).stdout;
    assert!(
        text.contains("! main: devlore's rule for main doesn't cover it"),
        "{text}"
    );
    let out = forge_cmd::protect_cmd(&w.david, &w.config, POLICY, &[]).unwrap();
    assert!(out.success, "{}", out.stdout);
    let main = w.david.protection_get("main").unwrap().unwrap();
    assert!(main.covers_pattern);
    assert_eq!(main.required_approvals, 2);
    assert!(main.require_code_owner_review);
}

#[test]
fn the_git_orphan_push_never_shows_a_token_in_the_forge_url() {
    let dir = tempfile::tempdir().unwrap();
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(dir.path())
        .args(["init", "-q"])
        .output()
        .unwrap();
    assert!(out.status.success());
    std::process::Command::new("git")
        .arg("-C")
        .arg(dir.path())
        .args(["remote", "add", "origin", "http://mirror.test/o/r.git"])
        .output()
        .unwrap();
    let files = vec![("README.md".to_string(), b"x\n".to_vec())];
    let err = forge_cmd::git_orphan(
        dir.path(),
        "https://david:t0kenS3cret@gitea.test",
        "o/r",
        "devlore-assets",
        &files,
        "m",
    )
    .unwrap_err();
    assert!(err.contains("not o/r on https://gitea.test/"), "{err}");
    assert!(
        !err.contains("t0kenS3cret") && !err.contains("david:"),
        "{err}"
    );
}
