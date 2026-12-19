//! `contract` tests for issue #15's `orca` presence (AC4, AC5) and the
//! backend `doctor` reports when Orca doesn't answer (AC2): commands run
//! in-process against the fake forge, with presence hooked up as the
//! binary does it (`presence::with_hook` and a `Notifier`) and a fake
//! `orca` CLI (`support/fake_orca.rs`).

#![cfg(unix)]

#[path = "support/fake_orca.rs"]
mod fake_orca;

use std::path::Path;
use std::rc::Rc;

use devlore::build_cmd::{self, PolicyFn};
use devlore::config_cmd::{self, Failure};
use devlore::content::Source;
use devlore::doctor_cmd::{self, DoctorInput};
use devlore::presence::{self, Hook, Notifier};
use devlore::{InputFile, Output, spec_cmd};
use devlore_core::config::{Config, FileInput, Inputs};
use devlore_core::event::{Event, EventKind};
use devlore_core::hash::body_hash;
use devlore_forge::comment::new_event_id;
use devlore_forge::fake::{FakeForge, FakeHub};
use devlore_forge::{Forge, NewComment, NewIssue, Permission};
use fake_orca::FakeOrca;
use serde_json::{Map, Value, json};

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../devlore-core/tests/fixtures/spec"
);
const CONFIG: &str = ".devlore/config.yaml";
const BRANCH: &str = "task/42-export";

/// The worktree's config: Orca presence with a column per stage.
const PROJECT: &str = "\
version: 1
extends: base
forge: { kind: github, repo: acme/app }
identities:
  agent: { user: agent }
  reviewer: { user: reviewer }
workflow: { qa: false, drift_check: false }
roles:
  spec-author: { agent: claude }
  spec-reviewer: { agent: codex }
  developer: { agent: claude, via: launcher }
  reviewer: { agent: codex, via: launcher }
presence: orca
orca:
  repo: acme/app
  columns:
    spec: col-spec
    review: col-review
    fixing: col-fixing
    awaiting-merge: col-merge
";

const MAIN: &str = "\
version: 1
extends: base
identities:
  agent: { user: agent }
  reviewer: { user: reviewer }
workflow: { qa: false, drift_check: false }
";

fn config() -> Config {
    let inputs = Inputs {
        project: Some(FileInput {
            path: CONFIG.into(),
            id: CONFIG.into(),
            text: PROJECT.into(),
        }),
        ..Inputs::default()
    };
    match config_cmd::resolve_inputs(&inputs, Path::new(FIXTURES), Source::Bundled) {
        Ok(r) => r.config,
        Err(Failure::Rendered(t) | Failure::Message(t)) => panic!("config: {t}"),
        Err(Failure::Silent) => panic!("config failed"),
    }
}

fn policy(forge: &dyn Forge, branch: &str, text: Option<&str>) -> Result<Config, Failure> {
    Ok(config_cmd::resolve_for_branch_with(
        Inputs::default(),
        Path::new(FIXTURES),
        Source::Bundled,
        forge,
        branch,
        text,
    )?
    .config)
}
const POLICY: PolicyFn<'static> = &policy;

fn ok(result: Result<Output, Failure>) -> Output {
    match result {
        Ok(out) if out.success => out,
        Ok(out) => panic!("command failed: {out:?}"),
        Err(Failure::Message(m) | Failure::Rendered(m)) => panic!("command failed: {m}"),
        Err(Failure::Silent) => panic!("command failed"),
    }
}

fn post_event(forge: &FakeForge, n: u64, kind: EventKind, fields: Value) {
    let Value::Object(mut fields) = fields else {
        panic!("fields")
    };
    let fields: &mut Map<String, Value> = &mut fields;
    fields.insert("actor".into(), json!(forge.login()));
    forge
        .comment_create(
            n,
            &NewComment {
                marker: Some(Event {
                    id: new_event_id(),
                    kind,
                    fields: fields.clone(),
                    body: String::new(),
                }),
                header: None,
                body: String::new(),
            },
        )
        .unwrap();
}

/// Runs `f` with presence hooked up as `devlore`'s binary does, logging to
/// `cache`; returns its result and the notifier's warnings.
fn with_presence<R>(
    config: &Config,
    orca: &FakeOrca,
    cache: &Path,
    f: impl FnOnce() -> R,
) -> (R, Vec<String>) {
    let notifier = Rc::new(
        Notifier::new(config, Some(orca.program()), Some(cache.to_path_buf()))
            .with_action_timeout(std::time::Duration::from_secs(1)),
    );
    let hook: Rc<dyn Hook> = notifier.clone();
    let out = presence::with_hook(hook, f);
    (out, notifier.take_warnings())
}

/// `doctor`'s Launcher and Presence lines (and what follows them).
fn doctor(config: &Config, orca: &FakeOrca, cache: Option<&Path>) -> String {
    let dir = tempfile::tempdir().unwrap();
    let on_path = |_: &str| false;
    let content = Source::Bundled;
    let out = doctor_cmd::doctor(DoctorInput {
        version: "0.0.1",
        root: dir.path(),
        content: &content,
        config: Ok(config.clone()),
        tokens: Vec::new(),
        policy: POLICY,
        on_path: &on_path,
        orca: devlore_launch::orca::probe(Some(&orca.program())),
        presence_failure: cache.and_then(presence::last_failure),
    })
    .unwrap();
    out.stdout
}

// [#15-AC4]
#[test]
fn review_to_awaiting_merge_moves_the_card_opens_the_pr_tab_and_marks_it_unread() {
    let tmp = tempfile::tempdir().unwrap();
    let orca = FakeOrca::new(&tmp.path().join("bin"));
    let config = config();
    let hub = FakeHub::new();
    hub.put_file("main", CONFIG, MAIN).unwrap();
    hub.set_permission("david", Permission::Write);
    let (agent, reviewer, david) = (
        hub.login("agent"),
        hub.login("reviewer"),
        hub.login("david"),
    );
    let body = "The spec of Export campaign.";
    let n = agent
        .issue_create(&NewIssue {
            title: "Export campaign".into(),
            body: body.into(),
            ..NewIssue::default()
        })
        .unwrap()
        .number;
    let hash = body_hash(body);
    post_event(
        &agent,
        n,
        EventKind::ReviewRequest,
        json!({"hash": hash, "round": 1}),
    );
    post_event(
        &david,
        n,
        EventKind::SpecApproval,
        json!({"hash": hash, "by": "david"}),
    );
    hub.branch_with_commit(BRANCH, "main", "app/export.ts", 100)
        .unwrap();
    let cache = tmp.path().join("cache");
    // The PR opens: the issue is in review.
    let (out, warnings) = with_presence(&config, &orca, &cache, || {
        build_cmd::pr_open(&agent, &config, POLICY, n, BRANCH, None, None)
    });
    ok(out);
    assert!(warnings.is_empty(), "{warnings:?}");
    assert!(
        orca.calls_to("card", "move")
            .iter()
            .any(|c| c.contains(&"--column=col-review".to_string())),
        "{:?}",
        orca.calls()
    );
    let pr = build_cmd::gather(&agent, &config, POLICY, n)
        .unwrap()
        .build
        .pr
        .unwrap()
        .pr;
    orca.clear();

    // A review with no findings: review → awaiting-merge.
    let head = agent.pr_get(pr).unwrap().head_sha;
    let findings = InputFile::new("f.json", json!({ "findings": [] }).to_string());
    let (out, warnings) = with_presence(&config, &orca, &cache, || {
        build_cmd::review_submit(&agent, &reviewer, &config, POLICY, pr, &head, &findings)
    });
    let out = ok(out);
    assert!(
        out.stdout.contains("stage awaiting-merge"),
        "{}",
        out.stdout
    );
    assert!(warnings.is_empty(), "{warnings:?}");
    let calls: Vec<Vec<String>> = orca
        .calls()
        .into_iter()
        .filter(|c| c[0] != "status")
        .collect();
    let n_arg = format!("--issue={n}");
    assert_eq!(
        calls,
        [
            vec![
                "card".to_string(),
                "move".into(),
                "--json".into(),
                "--repo=acme/app".into(),
                n_arg.clone(),
                "--column=col-merge".into()
            ],
            vec![
                "tab".to_string(),
                "open".into(),
                "--json".into(),
                "--repo=acme/app".into(),
                format!("--url=https://github.com/acme/app/pull/{pr}")
            ],
            vec![
                "card".to_string(),
                "unread".into(),
                "--json".into(),
                "--repo=acme/app".into(),
                n_arg
            ],
        ]
    );
}

fn export_campaign() -> Value {
    serde_json::from_str(
        &std::fs::read_to_string(Path::new(FIXTURES).join("export-campaign.json")).unwrap(),
    )
    .unwrap()
}

// [#15-AC5]
#[test]
fn a_failing_presence_never_fails_the_handoff_and_shows_in_the_log_and_doctor() {
    let tmp = tempfile::tempdir().unwrap();
    let orca = FakeOrca::new(&tmp.path().join("bin"));
    let config = config();
    let hub = FakeHub::new();
    let (agent, reviewer) = (hub.login("agent"), hub.login("reviewer"));
    let file = |name: &str, v: &Value| InputFile::new(name, v.to_string());
    ok(spec_cmd::start(
        &agent,
        &config,
        None,
        Some("Export campaign"),
        "feature",
        Some("Export a campaign as a zip."),
    ));
    let n = agent.issue_list(&Default::default()).unwrap()[0].number;
    ok(spec_cmd::write(
        &agent,
        &config,
        n,
        &file("spec.json", &export_campaign()),
    ));
    ok(spec_cmd::submit(&agent, &config, n, None));
    let hash = body_hash(&agent.issue_get(n).unwrap().body);
    ok(spec_cmd::review_submit(
        &reviewer,
        &config,
        n,
        &hash,
        &file("gaps.json", &json!([])),
    ));

    // The app answers `status`, then fails every presence call.
    let cache = tmp.path().join("cache");
    orca.set_mode("failing-calls");
    let (out, warnings) = with_presence(&config, &orca, &cache, || {
        spec_cmd::handoff(&agent, &config, n)
    });
    let out = ok(out);
    assert!(
        out.stdout.starts_with(&format!("Handed off #{n}")),
        "{}",
        out.stdout
    );
    assert!(!warnings.is_empty(), "the failure is reported on stderr");
    // The hand-off happened on the forge.
    let state = spec_cmd::load(&agent, &config, n).unwrap().state.state;
    assert_eq!(state.to_string(), "awaiting_approval");

    // In the log…
    let log = std::fs::read_to_string(presence::log_path(&cache)).unwrap();
    assert!(log.contains("presence failed"), "{log}");
    assert!(log.contains("the app refused the call"), "{log}");
    // …and in doctor.
    let text = doctor(&config, &orca, Some(&cache));
    assert!(text.contains("! last presence call failed:"), "{text}");
}

// [#15-AC2]
#[test]
fn doctor_says_local_and_none_when_the_orca_app_does_not_answer() {
    let tmp = tempfile::tempdir().unwrap();
    let orca = FakeOrca::new(&tmp.path().join("bin"));
    orca.set_mode("silent");
    let mut config = config();
    config.presence = None;
    let started = std::time::Instant::now();
    let text = doctor(&config, &orca, None);
    assert!(started.elapsed() < std::time::Duration::from_secs(10));
    assert!(
        text.contains("Launcher    local  (orca app not running)\n"),
        "{text}"
    );
    assert!(
        text.contains("Presence    none   (orca app not running)\n"),
        "{text}"
    );
}

#[test]
fn presence_gives_up_after_one_unanswered_call_and_a_later_success_clears_doctors_warning() {
    let tmp = tempfile::tempdir().unwrap();
    let orca = FakeOrca::new(&tmp.path().join("bin"));
    let config = config();
    let cache = tmp.path().join("cache");
    let handoff = devlore::presence::Event::Handoff {
        issue: 7,
        issue_url: "https://github.com/acme/app/issues/7".into(),
    };
    // Orca answers `status`, then never answers a presence call: one
    // timeout, and no more calls in this command.
    orca.set_mode("silent-calls");
    let started = std::time::Instant::now();
    let ((), warnings) = with_presence(&config, &orca, &cache, || {
        presence::notify(handoff.clone());
        presence::notify(handoff.clone());
    });
    assert!(started.elapsed() < std::time::Duration::from_secs(5));
    let calls: Vec<_> = orca
        .calls()
        .into_iter()
        .filter(|c| c[0] != "status")
        .collect();
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        presence::last_failure(&cache)
            .unwrap()
            .contains("orca did not answer")
    );
    // A later command whose calls all work clears what doctor shows.
    orca.set_mode("answering");
    let ((), warnings) = with_presence(&config, &orca, &cache, || presence::notify(handoff));
    assert!(warnings.is_empty(), "{warnings:?}");
    assert_eq!(presence::last_failure(&cache), None);
    assert!(!doctor(&config, &orca, Some(&cache)).contains("last presence call failed"));
}
