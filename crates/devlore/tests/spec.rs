//! `contract` tests for issue #10's `devlore spec` commands: each command
//! run in-process against the fake forge (`FakeHub`), with the agent and
//! reviewer identities as separate accounts and `david` as the human.

use std::path::Path;

use devlore::config_cmd::{self, Failure};
use devlore::content::Source;
use devlore::{InputFile, Output, spec_cmd};
use devlore_core::config::{Config, FileInput, Inputs};
use devlore_core::event::{Event, EventKind, Parsed, parse};
use devlore_core::hash::body_hash;
use devlore_core::spec::Spec;
use devlore_core::spec::approval::approval_line;
use devlore_core::spec::events::request_hash;
use devlore_core::spec::model::spec_type;
use devlore_core::spec::reduce::State;
use devlore_core::spec::render::{original_request_block, render};
use devlore_forge::fake::{FakeForge, FakeHub};
use devlore_forge::{Forge, NewComment, NewIssue, Permission};
use serde_json::{Value, json};

const FIXTURES: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../devlore-core/tests/fixtures/spec"
);

fn fixture(name: &str) -> String {
    std::fs::read_to_string(Path::new(FIXTURES).join(name)).unwrap()
}

const PROJECT: &str = "\
version: 1
extends: base
identities:
  agent: { user: agent }
  reviewer: { user: reviewer }
roles:
  spec-author: { agent: claude }
  spec-reviewer: { agent: codex }
";

fn config_from(yaml: &str) -> Config {
    let inputs = Inputs {
        project: Some(FileInput {
            path: ".devlore/config.yaml".into(),
            id: "project".into(),
            text: yaml.into(),
        }),
        ..Inputs::default()
    };
    config_cmd::resolve_inputs(&inputs, Path::new(FIXTURES), Source::Bundled)
        .unwrap()
        .config
}

/// One fake forge, the agent's and reviewer's handles, and the config.
struct World {
    hub: FakeHub,
    agent: FakeForge,
    reviewer: FakeForge,
    config: Config,
}

fn world() -> World {
    world_with(PROJECT)
}

fn world_with(yaml: &str) -> World {
    let hub = FakeHub::new();
    World {
        agent: hub.login("agent"),
        reviewer: hub.login("reviewer"),
        hub,
        config: config_from(yaml),
    }
}

/// A command's result as the terminal shows it.
#[derive(Debug)]
struct Run {
    code: i32,
    stdout: String,
    stderr: String,
}

fn run(result: Result<Output, Failure>) -> Run {
    match result {
        Ok(out) => Run {
            code: if out.success { 0 } else { 1 },
            stdout: out.stdout,
            stderr: out.stderr,
        },
        Err(Failure::Message(m)) => Run {
            code: 1,
            stdout: String::new(),
            stderr: format!("error: {m}\n"),
        },
        Err(Failure::Rendered(t)) => Run {
            code: 1,
            stdout: String::new(),
            stderr: format!("{t}\n"),
        },
        Err(Failure::Silent) => Run {
            code: 1,
            stdout: String::new(),
            stderr: String::new(),
        },
    }
}

fn ok(result: Result<Output, Failure>) -> Run {
    let r = run(result);
    assert_eq!(r.code, 0, "command failed: {r:?}");
    r
}

fn file(name: &str, value: &Value) -> InputFile {
    InputFile::new(name, value.to_string())
}

fn export_campaign() -> Value {
    serde_json::from_str(&fixture("export-campaign.json")).unwrap()
}

/// Export campaign with its goal reworded: a different body.
fn export_campaign_v2() -> Value {
    let mut v = export_campaign();
    v["sections"]["goal"] = json!(format!(
        "{} File names use the post slug.",
        v["sections"]["goal"].as_str().unwrap()
    ));
    v
}

fn export_campaign_v3() -> Value {
    let mut v = export_campaign_v2();
    v["sections"]["out_of_scope"] = json!("- PDF export (declined in C2).\n- Importing a zip.");
    v
}

impl World {
    fn state(&self, n: u64) -> devlore_core::spec::reduce::SpecState {
        spec_cmd::load(&self.agent, &self.config, n).unwrap().state
    }

    fn body(&self, n: u64) -> String {
        self.agent.issue_get(n).unwrap().body
    }

    fn hash(&self, n: u64) -> String {
        body_hash(&self.body(n))
    }

    fn labels(&self, n: u64) -> Vec<String> {
        self.agent
            .issue_get(n)
            .unwrap()
            .labels
            .into_iter()
            .filter(|l| l.starts_with("devlore/spec:"))
            .collect()
    }

    fn comment_count(&self, n: u64) -> usize {
        self.agent.comments(n).unwrap().len()
    }

    /// The events on issue `n`, with their comment's author, oldest first.
    fn events(&self, n: u64) -> Vec<(String, Event)> {
        self.agent
            .comments(n)
            .unwrap()
            .into_iter()
            .filter_map(|c| match parse(&c.body) {
                Parsed::Event(e) => Some((c.author, e)),
                _ => None,
            })
            .collect()
    }

    fn last_comment(&self, n: u64) -> devlore_forge::Comment {
        self.agent.comments(n).unwrap().pop().unwrap()
    }

    // The steps of the flow, each expected to succeed.

    fn start(&self, title: &str, request: &str) -> u64 {
        ok(spec_cmd::start(
            &self.agent,
            &self.config,
            None,
            Some(title),
            "feature",
            Some(request),
        ));
        self.agent
            .issue_list(&Default::default())
            .unwrap()
            .last()
            .unwrap()
            .number
    }

    fn write(&self, n: u64, spec: &Value) -> String {
        ok(spec_cmd::write(
            &self.agent,
            &self.config,
            n,
            &file("spec.json", spec),
        ));
        self.hash(n)
    }

    fn submit(&self, n: u64, changes: Option<Value>) {
        let changes = changes.map(|c| file("outcomes.json", &c));
        ok(spec_cmd::submit(
            &self.agent,
            &self.config,
            n,
            changes.as_ref(),
        ));
    }

    fn review(&self, n: u64, gaps: Value) {
        ok(spec_cmd::review_submit(
            &self.reviewer,
            &self.config,
            n,
            &self.hash(n),
            &file("gaps.json", &gaps),
        ));
    }

    fn handoff(&self, n: u64) -> Run {
        run(spec_cmd::handoff(&self.agent, &self.config, n))
    }

    fn changes(&self, n: u64, texts: &[&str]) -> Run {
        let crs: Vec<Value> = texts.iter().map(|t| json!({ "text": t })).collect();
        ok(spec_cmd::changes_add(
            &self.agent,
            &self.config,
            n,
            &file("cr.json", &json!(crs)),
        ))
    }

    /// A started spec, written, submitted, passed by the reviewer and
    /// handed off: awaiting approval.
    fn awaiting_approval(&self, title: &str, request: &str, spec: &Value) -> u64 {
        let n = self.start(title, request);
        self.write(n, spec);
        self.submit(n, None);
        self.review(n, json!([]));
        let r = self.handoff(n);
        assert_eq!(r.code, 0, "{r:?}");
        assert_eq!(self.state(n).state, State::AwaitingApproval);
        n
    }
}

fn three_gaps() -> Value {
    json!([
        { "category": "human", "text": "Is PDF export wanted in this issue?" },
        { "category": "answered", "text": "AC3 doesn't say which status code an empty campaign gets." },
        { "category": "author", "text": "Should drafts be exported?" },
    ])
}

// --- Starting a spec --------------------------------------------------------

// [#10-AC1]
#[test]
fn start_creates_the_issue_records_the_request_and_is_draft() {
    let w = world();
    let request = fixture("export-campaign.request.md");
    let r = ok(spec_cmd::start(
        &w.agent,
        &w.config,
        None,
        Some("Export campaign"),
        "feature",
        Some(&request),
    ));
    let issues = w.agent.issue_list(&Default::default()).unwrap();
    assert_eq!(issues.len(), 1);
    let issue = &issues[0];
    assert_eq!(issue.title, "Export campaign");
    assert_eq!(issue.author, "agent");
    assert_eq!(
        r.stdout,
        format!(
            "Created issue #{} and recorded the original request.\nstate draft\n",
            issue.number
        )
    );

    // The body is the header block plus the request in its block.
    let skeleton = Spec {
        spec_type: "feature".into(),
        ..Spec::default()
    };
    let ty = spec_type(&w.config, "feature").unwrap();
    assert_eq!(issue.body, render(&skeleton, ty, Some(&request)));
    assert!(
        issue
            .body
            .starts_with("<!-- devlore:spec v1 {\"type\":\"feature\"")
    );
    assert!(
        issue
            .body
            .ends_with(&format!("{}\n", original_request_block(&request)))
    );

    // One event, from the agent, records the request's hash.
    let events = w.events(issue.number);
    assert_eq!(events.len(), 1);
    let (author, event) = &events[0];
    assert_eq!(author, "agent");
    assert_eq!(event.kind, EventKind::SpecStart);
    assert_eq!(event.fields["request_hash"], json!(request_hash(&request)));

    let state = w.state(issue.number);
    assert_eq!(state.state, State::Draft);
    assert_eq!(state.request_hash, Some(request_hash(&request)));
    assert_eq!(w.labels(issue.number), ["devlore/spec:draft"]);
}

// [#10-AC2]
#[test]
fn start_adopts_a_human_issue_whose_body_becomes_the_request() {
    let w = world();
    let request = fixture("login-bug.request.md");
    let human = w.hub.login("david");
    let n = human
        .issue_create(&NewIssue {
            title: "Lost input after session timeout".into(),
            body: request.clone(),
            ..NewIssue::default()
        })
        .unwrap()
        .number;

    let r = ok(spec_cmd::start(
        &w.agent,
        &w.config,
        Some(n),
        None,
        "bug",
        None,
    ));
    assert_eq!(
        r.stdout,
        format!("Adopted issue #{n} and recorded the original request.\nstate draft\n")
    );
    let skeleton = Spec {
        spec_type: "bug".into(),
        ..Spec::default()
    };
    let ty = spec_type(&w.config, "bug").unwrap();
    let body = w.body(n);
    assert_eq!(body, render(&skeleton, ty, Some(&request)));
    assert!(body.contains(&original_request_block(&request)));
    let state = w.state(n);
    assert_eq!(state.state, State::Draft);
    assert_eq!(state.request_hash, Some(request_hash(&request)));
    assert_eq!(state.request_text.as_deref(), Some(request.trim_end()));
    assert_eq!(w.labels(n), ["devlore/spec:draft"]);

    // Adopting it again is refused.
    let again = run(spec_cmd::start(
        &w.agent,
        &w.config,
        Some(n),
        None,
        "bug",
        None,
    ));
    assert_eq!(again.code, 1);
    assert_eq!(
        again.stderr,
        format!("error: issue #{n} is already a devlore spec\n")
    );
}

// --- Review and hand-off ------------------------------------------------------

// [#10-AC10]
#[test]
fn submit_refuses_a_spec_with_a_validation_error_then_submits_it_fixed() {
    let w = world();
    let request = fixture("export-campaign.request.md");
    let n = w.start("Export campaign", &request);

    // A draft with one error: the diagrams section emptied (as on the forge).
    let mut broken: Spec = serde_json::from_value(export_campaign()).unwrap();
    broken.sections.insert("diagrams".into(), String::new());
    let ty = spec_type(&w.config, "feature").unwrap();
    w.agent
        .issue_edit_body(n, &render(&broken, ty, Some(&request)))
        .unwrap();
    let before = w.comment_count(n);

    let r = run(spec_cmd::submit(&w.agent, &w.config, n, None));
    assert_eq!(r.code, 1, "{r:?}");
    assert_eq!(r.stdout, "");
    assert!(
        r.stderr
            .starts_with("error  diagrams      required section is empty\n"),
        "{}",
        r.stderr
    );
    let errors = r
        .stderr
        .lines()
        .filter(|l| l.starts_with("error  "))
        .count();
    assert_eq!(errors, 1, "{}", r.stderr);
    assert!(r.stderr.contains("\n1 error, "), "{}", r.stderr);
    assert!(
        r.stderr.ends_with(&format!(
            "error: spec #{n} has validation errors; nothing was submitted\n"
        )),
        "{}",
        r.stderr
    );
    assert_eq!(w.comment_count(n), before, "no event was written");
    assert_eq!(w.state(n).state, State::Draft);

    // Fixed, submit records `spec_submit` at the current hash.
    let hash = w.write(n, &export_campaign());
    let r = ok(spec_cmd::submit(&w.agent, &w.config, n, None));
    assert_eq!(
        r.stdout,
        format!(
            "Submitted #{n} for AI review at {}.\nstate ai_review\n",
            &hash[..12]
        )
    );
    let (author, event) = w.events(n).pop().unwrap();
    assert_eq!(author, "agent");
    assert_eq!(event.kind, EventKind::SpecSubmit);
    assert_eq!(event.fields["hash"], json!(hash));
    assert_eq!(w.state(n).state, State::AiReview);
    assert_eq!(w.labels(n), ["devlore/spec:ai-review"]);
}

// [#10-AC11]
#[test]
fn review_gaps_are_listed_under_three_headings_and_a_pass_records_the_hash() {
    let w = world();
    let n = w.start("Export campaign", &fixture("export-campaign.request.md"));
    let hash = w.write(n, &export_campaign());
    w.submit(n, None);
    assert_eq!(w.state(n).state, State::AiReview);

    let r = ok(spec_cmd::review_submit(
        &w.reviewer,
        &w.config,
        n,
        &hash,
        &file("gaps.json", &three_gaps()),
    ));
    assert_eq!(
        r.stdout,
        format!("Recorded AI review round 1 on #{n}: 3 gaps.\nstate draft\n")
    );
    let comment = w.last_comment(n);
    assert_eq!(comment.author, "reviewer");
    let text = comment.body.split_once('\n').unwrap().1;
    assert_eq!(
        text,
        "**reviewer · codex** · AI review round 1: 3 gaps\n\
         \n\
         ### Answered\n\
         \n\
         - AC3 doesn't say which status code an empty campaign gets.\n\
         \n\
         ### Author's call\n\
         \n\
         - Should drafts be exported?\n\
         \n\
         ### Human's\n\
         \n\
         - Is PDF export wanted in this issue?"
    );
    let (_, event) = w.events(n).pop().unwrap();
    assert_eq!(event.kind, EventKind::SpecReview);
    assert_eq!(event.fields["verdict"], json!("gaps"));
    assert_eq!(event.fields["hash"], json!(hash));
    assert_eq!(w.state(n).state, State::Draft);
    assert_eq!(w.labels(n), ["devlore/spec:draft"]);

    // Resubmitted, the reviewer finds no gaps: passed at the current hash.
    w.submit(n, None);
    let r = ok(spec_cmd::review_submit(
        &w.reviewer,
        &w.config,
        n,
        &hash,
        &file("gaps.json", &json!([])),
    ));
    assert_eq!(
        r.stdout,
        format!(
            "Recorded AI review round 2 on #{n}: passed at {}.\nstate ai_review\n",
            &hash[..12]
        )
    );
    let (author, event) = w.events(n).pop().unwrap();
    assert_eq!(author, "reviewer");
    assert_eq!(event.kind, EventKind::SpecReview);
    assert_eq!(event.fields["verdict"], json!("passed"));
    assert_eq!(event.fields["hash"], json!(hash));
    assert_eq!(event.fields["round"], json!(2));
    let state = w.state(n);
    assert!(state.ai_passed);
    assert_eq!(state.ai_pass.unwrap().hash, hash);
}

// [#10-AC12]
#[test]
fn handoff_needs_the_ai_pass_at_the_current_hash() {
    let w = world();
    assert_eq!(
        w.config.spec.as_ref().unwrap().ai_review,
        Some(devlore_core::config::model::AiReview::Required)
    );
    let n = w.start("Export campaign", &fixture("export-campaign.request.md"));
    let h1 = w.write(n, &export_campaign());
    w.submit(n, None);
    w.review(n, json!([]));

    // The body changes to H2 after the pass.
    let h2 = w.write(n, &export_campaign_v2());
    assert_ne!(h1, h2);
    let before = w.comment_count(n);
    let r = w.handoff(n);
    assert_eq!(r.code, 1);
    assert_eq!(
        r.stderr,
        format!(
            "error: AI review passed at {}, but the body is now {}: submit again\n",
            &h1[..8],
            &h2[..8]
        )
    );
    assert_eq!(w.comment_count(n), before);

    // Back at H1 (same JSON, same bytes), hand-off succeeds.
    assert_eq!(w.write(n, &export_campaign()), h1);
    let r = w.handoff(n);
    assert_eq!(r.code, 0, "{r:?}");
    let comment = w.last_comment(n);
    assert_eq!(comment.author, "agent");
    let text = comment.body.split_once('\n').unwrap().1;
    assert_eq!(
        text,
        format!(
            "**agent · claude** · Spec ready for your review\n\
             \n\
             AI review passed at {} (round 1, reviewer: codex).\n\
             \n\
             Approve in chat, or reply with the approval line.\n\
             \n\
             ```\n\
             {}\n\
             ```",
            &h1[..8],
            approval_line(&h1)
        )
    );
    let (_, event) = w.events(n).pop().unwrap();
    assert_eq!(event.kind, EventKind::ReviewRequest);
    assert_eq!(event.fields["hash"], json!(h1));
    assert_eq!(event.fields["round"], json!(1));
    assert_eq!(
        event.fields["acs"]
            .as_object()
            .unwrap()
            .keys()
            .collect::<Vec<_>>(),
        ["1", "2", "3", "4", "5"]
    );
    assert_eq!(w.state(n).state, State::AwaitingApproval);
    assert_eq!(w.labels(n), ["devlore/spec:awaiting-approval"]);
}

// [#10-AC13]
#[test]
fn change_requests_number_across_rounds_and_block_handoff_while_open() {
    let w = world();
    let n = w.awaiting_approval(
        "Export campaign",
        &fixture("export-campaign.request.md"),
        &export_campaign(),
    );

    // Round 1: C1 and C2.
    let r = w.changes(
        n,
        &["Exported file names use the post slug", "Add PDF export"],
    );
    assert_eq!(r.stdout, format!("Recorded C1, C2 on #{n}.\nstate draft\n"));
    assert_eq!(w.labels(n), ["devlore/spec:draft"]);
    let r = w.handoff(n);
    assert_eq!(r.code, 1);
    assert_eq!(
        r.stderr,
        format!(
            "error: spec #{n} has change requests without an outcome; close each with \
             `devlore spec submit {n} --changes <outcomes.json>`:\n\
             \x20 C1  Exported file names use the post slug\n\
             \x20 C2  Add PDF export\n"
        )
    );

    // Closed at submit, reviewed and handed off again.
    w.write(n, &export_campaign_v2());
    w.submit(
        n,
        Some(json!([
            { "id": "C1", "outcome": "done", "note": "Files are named after the slug" },
            { "id": "C2", "outcome": "declined", "note": "out of scope for this issue" },
        ])),
    );
    w.review(n, json!([]));
    assert_eq!(w.handoff(n).code, 0);

    // Round 2: one more change, numbered C3.
    let r = w.changes(n, &["Name the zip after the campaign"]);
    assert_eq!(r.stdout, format!("Recorded C3 on #{n}.\nstate draft\n"));
    let (_, event) = w.events(n).pop().unwrap();
    assert_eq!(event.kind, EventKind::ChangeRequest);
    assert_eq!(
        event.fields["requests"],
        json!([{ "id": "C3", "text": "Name the zip after the campaign" }])
    );
    let r = w.handoff(n);
    assert_eq!(r.code, 1);
    assert!(
        r.stderr
            .contains("\n  C3  Name the zip after the campaign\n")
    );
    assert!(
        !r.stderr.contains("C1") && !r.stderr.contains("C2"),
        "{}",
        r.stderr
    );
}

// --- Approval ---------------------------------------------------------------------

// [#10-AC14]
#[test]
fn approve_writes_a_chat_approval_from_the_agent_at_the_current_hash() {
    let w = world();
    let n = w.awaiting_approval(
        "Export campaign",
        &fixture("export-campaign.request.md"),
        &export_campaign(),
    );
    let h = w.hash(n);
    let r = ok(spec_cmd::approve(&w.agent, &w.config, n, "david", &[]));
    assert_eq!(
        r.stdout,
        format!(
            "Approved #{n} at {} (by david, via chat).\nstate approved\n",
            &h[..12]
        )
    );
    let (author, event) = w.events(n).pop().unwrap();
    assert_eq!(author, "agent");
    assert_eq!(event.kind, EventKind::SpecApproval);
    assert_eq!(event.fields["via"], json!("chat"));
    assert_eq!(event.fields["by"], json!("david"));
    assert_eq!(event.fields["hash"], json!(h));
    let state = w.state(n);
    assert_eq!(state.state, State::Approved);
    assert_eq!(state.approval.unwrap().by, "david");
    assert_eq!(w.labels(n), ["devlore/spec:approved"]);
}

#[test]
fn approve_refuses_an_identity_and_a_spec_not_awaiting_approval() {
    let w = world();
    let n = w.start("Export campaign", &fixture("export-campaign.request.md"));
    w.write(n, &export_campaign());
    let before = w.comment_count(n);
    let r = run(spec_cmd::approve(&w.agent, &w.config, n, "reviewer", &[]));
    assert_eq!(
        r.stderr,
        "error: `reviewer` is a devlore identity; --by names the human who approved\n"
    );
    let r = run(spec_cmd::approve(&w.agent, &w.config, n, "david", &[]));
    assert_eq!(
        r.stderr,
        format!(
            "error: spec #{n} is draft, not awaiting_approval: hand it off first; \
             nothing was approved\n"
        )
    );
    assert_eq!(w.comment_count(n), before);
}

// [#10-AC17]
#[test]
fn approving_a_parent_approves_its_children_each_at_its_own_hash() {
    let w = world();
    let parent = w.awaiting_approval(
        "Campaigns",
        "Campaign tools for editors.",
        &export_campaign(),
    );
    let mut child = export_campaign();
    child["parent"] = json!(parent);
    let first = w.awaiting_approval("Export campaign", "Export a campaign as a zip.", &child);
    let second = w.awaiting_approval(
        "Export campaign, slugs",
        "Name exported files after slugs.",
        &child,
    );
    let hashes: Vec<String> = [parent, first, second].iter().map(|n| w.hash(*n)).collect();
    assert_ne!(hashes[0], hashes[1]);
    assert_ne!(hashes[1], hashes[2]);

    let r = ok(spec_cmd::approve(
        &w.agent,
        &w.config,
        parent,
        "david",
        &[first, second],
    ));
    assert_eq!(
        r.stdout.matches("state approved\n").count(),
        3,
        "{}",
        r.stdout
    );
    for (n, hash) in [parent, first, second].iter().zip(&hashes) {
        let (author, event) = w.events(*n).pop().unwrap();
        assert_eq!(author, "agent");
        assert_eq!(event.kind, EventKind::SpecApproval);
        assert_eq!(event.fields["hash"], json!(hash), "#{n}");
        assert_eq!(event.fields["via"], json!("chat"));
        let state = w.state(*n);
        assert_eq!(state.state, State::Approved, "#{n}");
        assert_eq!(&state.approval.unwrap().hash, hash);
        assert_eq!(w.labels(*n), ["devlore/spec:approved"]);
    }
}

#[test]
fn approve_with_children_writes_nothing_when_one_is_not_ready() {
    let w = world();
    let parent = w.awaiting_approval("Campaigns", "Campaign tools.", &export_campaign());
    let child = w.start("Export campaign", "Export a campaign.");
    let mut spec = export_campaign();
    spec["parent"] = json!(parent);
    w.write(child, &spec);
    let before = (w.comment_count(parent), w.comment_count(child));
    let r = run(spec_cmd::approve(
        &w.agent,
        &w.config,
        parent,
        "david",
        &[child],
    ));
    assert_eq!(r.code, 1);
    assert!(
        r.stderr.contains(&format!("spec #{child} is draft")),
        "{}",
        r.stderr
    );
    assert_eq!((w.comment_count(parent), w.comment_count(child)), before);
    assert_eq!(w.state(parent).state, State::AwaitingApproval);
}

/// The approval line on the forge counts only from a human account with
/// write access; a failed permission lookup doesn't approve.
#[test]
fn approval_line_needs_a_human_with_write_access() {
    let w = world();
    let n = w.awaiting_approval(
        "Export campaign",
        &fixture("export-campaign.request.md"),
        &export_campaign(),
    );
    let line = approval_line(&w.hash(n));
    let david = w.hub.login("david");
    david
        .comment_create(n, &NewComment::plain(format!("Looks good.\n\n{line}\n")))
        .unwrap();

    // No access: ignored and reported.
    let loaded = spec_cmd::load(&w.agent, &w.config, n).unwrap();
    assert_eq!(loaded.state.state, State::AwaitingApproval);
    let ignored = loaded.state.ignored.last().unwrap();
    assert_eq!(ignored.author, "david");
    assert!(
        ignored.reason.contains("no write access"),
        "{}",
        ignored.reason
    );

    // The lookup fails: not trusted, and the command says so.
    w.hub.set_permission("david", Permission::Write);
    w.hub.fail_next_permission(502);
    let r = ok(spec_cmd::validate_issue(&w.agent, &w.config, n));
    assert!(
        r.stderr
            .starts_with("warning: could not look up `david`'s permission on the repository"),
        "{}",
        r.stderr
    );
    w.hub.fail_next_permission(502);
    let loaded = spec_cmd::load(&w.agent, &w.config, n).unwrap();
    assert_eq!(loaded.state.state, State::AwaitingApproval);
    assert!(
        loaded
            .state
            .ignored
            .last()
            .unwrap()
            .reason
            .contains("permission lookup failed"),
        "{:?}",
        loaded.state.ignored
    );

    // Write access: approved.
    let state = w.state(n);
    assert_eq!(state.state, State::Approved);
    let approval = state.approval.unwrap();
    assert_eq!(approval.by, "david");
    assert_eq!(approval.via.as_deref(), Some("forge"));

    // The same line from the reviewer identity is ignored.
    let w2 = world();
    let m = w2.awaiting_approval("Export", "Export a campaign.", &export_campaign());
    w2.hub.set_permission("reviewer", Permission::Admin);
    w2.reviewer
        .comment_create(m, &NewComment::plain(approval_line(&w2.hash(m))))
        .unwrap();
    let state = w2.state(m);
    assert_eq!(state.state, State::AwaitingApproval);
    assert!(
        state
            .ignored
            .last()
            .unwrap()
            .reason
            .contains("identity account")
    );
}

/// The Two review rounds scenario, run from draft to approved.
#[test]
fn two_review_rounds_from_draft_to_approved() {
    let w = world();
    let request = fixture("export-campaign.request.md");
    let n = w.start("Export campaign", &request);
    assert_eq!(w.state(n).state, State::Draft);

    // Round 1: gaps, fixed at H2, passed, handed off.
    let h1 = w.write(n, &export_campaign());
    w.submit(n, None);
    w.review(n, three_gaps());
    assert_eq!(w.state(n).state, State::Draft);
    let h2 = w.write(n, &export_campaign_v2());
    assert_ne!(h1, h2);
    w.submit(n, None);
    w.review(n, json!([]));
    assert!(w.state(n).ai_passed);
    assert_eq!(w.handoff(n).code, 0);
    assert_eq!(w.state(n).state, State::AwaitingApproval);

    // The human asks for C1 and C2; the author closes them at H3.
    w.changes(
        n,
        &["Exported file names use the post slug", "Add PDF export"],
    );
    let h3 = w.write(n, &export_campaign_v3());
    w.submit(
        n,
        Some(json!([
            { "id": "C1", "outcome": "done", "note": "Files are named after the slug (AC2)" },
            { "id": "C2", "outcome": "declined", "note": "out of scope for this issue; listed under Out of scope" },
        ])),
    );
    w.review(n, json!([]));
    let r = w.handoff(n);
    assert_eq!(r.code, 0, "{r:?}");
    let comment = w.last_comment(n);
    let text = comment.body.split_once('\n').unwrap().1;
    assert_eq!(
        text,
        format!(
            "**agent · claude** · Spec ready for your review\n\
             \n\
             AI review passed at {} (round 3, reviewer: codex).\n\
             \n\
             Change requests from your last review:\n\
             \n\
             ```text\n\
             \x20 C1  done      Exported file names use the post slug\n\
             \x20 C2  declined  \"Add PDF export\": out of scope for this issue; listed under Out of scope\n\
             ```\n\
             \n\
             Approve in chat, or reply with the approval line.\n\
             \n\
             ```\n\
             {}\n\
             ```",
            &h3[..8],
            approval_line(&h3)
        )
    );
    let (_, event) = w.events(n).pop().unwrap();
    assert_eq!(event.fields["round"], json!(2));

    ok(spec_cmd::approve(&w.agent, &w.config, n, "david", &[]));
    let state = w.state(n);
    assert_eq!(state.state, State::Approved);
    assert_eq!(state.approval.unwrap().hash, h3);
    assert!(state.ignored.is_empty(), "{:?}", state.ignored);
    assert_eq!(state.handoffs.len(), 2);
    assert_eq!(w.labels(n), ["devlore/spec:approved"]);

    // The kinds, in order, match the scenario's history.
    let kinds: Vec<&str> = w
        .events(n)
        .iter()
        .map(|(_, e)| e.kind.as_str())
        .collect::<Vec<_>>()
        .into_iter()
        .collect();
    assert_eq!(
        kinds,
        [
            "spec_start",
            "spec_submit",
            "spec_review",
            "spec_submit",
            "spec_review",
            "review_request",
            "change_request",
            "spec_submit",
            "spec_review",
            "review_request",
            "spec_approval",
        ]
    );
}

// --- The other commands -------------------------------------------------------

#[test]
fn write_prints_the_summary_and_hash_and_refuses_errors() {
    let w = world();
    let n = w.start("Export campaign", &fixture("export-campaign.request.md"));
    let r = ok(spec_cmd::write(
        &w.agent,
        &w.config,
        n,
        &file("spec.json", &export_campaign()),
    ));
    let hash = w.hash(n);
    assert!(r.stdout.starts_with("Validated: 0 errors"), "{}", r.stdout);
    assert!(
        r.stdout
            .ends_with(&format!("\nWrote issue #{n} body.\nhash {hash}\n")),
        "{}",
        r.stdout
    );
    // The body is the fixture's rendered body.
    assert_eq!(w.body(n), fixture("export-campaign.body.md"));

    let mut bad = export_campaign();
    bad["sections"]["diagrams"] = json!("");
    let r = run(spec_cmd::write(
        &w.agent,
        &w.config,
        n,
        &file("spec.json", &bad),
    ));
    assert_eq!(r.code, 1);
    assert!(
        r.stderr.ends_with("the body was not written\n"),
        "{}",
        r.stderr
    );
    assert_eq!(w.hash(n), hash);
}

#[test]
fn read_validate_render_template_and_hash() {
    let w = world();
    let n = w.start("Export campaign", &fixture("export-campaign.request.md"));
    w.write(n, &export_campaign());

    let r = ok(spec_cmd::read_json(&w.agent, &w.config, n));
    let back: Spec = serde_json::from_str(&r.stdout).unwrap();
    let want: Spec = serde_json::from_value(export_campaign()).unwrap();
    assert_eq!(back, want);

    let r = run(spec_cmd::validate_issue(&w.agent, &w.config, n));
    assert_eq!(r.code, 0, "{r:?}");

    let mut bad = export_campaign();
    bad["acs"][0]["level"] = json!("e2e");
    let r = run(spec_cmd::validate_file(
        None,
        &w.config,
        None,
        &file("spec.json", &bad),
    ));
    assert_eq!(r.code, 1);
    assert!(
        r.stdout.starts_with(
            "error  AC1           level `e2e` is not one of: unit, route, story, qa\n"
        ),
        "{}",
        r.stdout
    );

    let r = ok(spec_cmd::render_file(
        &w.config,
        &file("spec.json", &export_campaign()),
    ));
    assert!(fixture("export-campaign.body.md").starts_with(r.stdout.trim_end()));

    let r = ok(spec_cmd::template(&w.config, "feature"));
    assert!(r.stdout.starts_with("{\n  \"type\": \"feature\""));

    let r = ok(spec_cmd::hash(&w.agent, n));
    assert_eq!(r.stdout, format!("{}\n", w.hash(n)));
}

#[test]
fn submit_refuses_unless_draft_and_keeps_the_approval() {
    let w = world();
    let n = w.awaiting_approval(
        "Export campaign",
        &fixture("export-campaign.request.md"),
        &export_campaign(),
    );
    let before = w.comment_count(n);
    let r = run(spec_cmd::submit(&w.agent, &w.config, n, None));
    assert_eq!(r.code, 1);
    assert_eq!(
        r.stderr,
        format!(
            "error: spec #{n} is awaiting_approval at this hash: only a draft can be \
             submitted; nothing was submitted\n"
        )
    );
    assert_eq!(w.comment_count(n), before);

    ok(spec_cmd::approve(&w.agent, &w.config, n, "david", &[]));
    let before = w.comment_count(n);
    let r = run(spec_cmd::submit(&w.agent, &w.config, n, None));
    assert_eq!(r.code, 1);
    assert!(
        r.stderr.contains("is approved at this hash"),
        "{}",
        r.stderr
    );
    assert_eq!(w.comment_count(n), before);
    let state = w.state(n);
    assert_eq!(state.state, State::Approved);
    assert_eq!(state.approval.unwrap().hash, w.hash(n));
    assert_eq!(w.labels(n), ["devlore/spec:approved"]);

    // Once the body changes, the approval is stale and the draft submits.
    w.write(n, &export_campaign_v2());
    assert_eq!(w.state(n).state, State::Draft);
    w.submit(n, None);
    assert_eq!(w.state(n).state, State::AiReview);
}

#[test]
fn handoff_again_says_it_is_already_awaiting_approval() {
    let w = world();
    let n = w.awaiting_approval(
        "Export campaign",
        &fixture("export-campaign.request.md"),
        &export_campaign(),
    );
    let r = w.handoff(n);
    assert_eq!(r.code, 1);
    assert_eq!(
        r.stderr,
        format!("error: spec #{n} is already awaiting approval at this hash\n")
    );
}

#[test]
fn approve_refuses_children_that_are_not_the_parents() {
    let w = world();
    let parent = w.awaiting_approval("Campaigns", "Campaign tools.", &export_campaign());
    // Awaiting approval itself, but with no `parent` in its header.
    let stray = w.awaiting_approval("Export campaign", "Export a campaign.", &export_campaign());
    let before = (w.comment_count(parent), w.comment_count(stray));
    let r = run(spec_cmd::approve(
        &w.agent,
        &w.config,
        parent,
        "david",
        &[stray],
    ));
    assert_eq!(r.code, 1);
    assert_eq!(
        r.stderr,
        format!(
            "error: #{stray} is not a child of #{parent} (its header has no parent); \
             nothing was approved\n"
        )
    );
    assert_eq!((w.comment_count(parent), w.comment_count(stray)), before);
    assert_eq!(w.state(parent).state, State::AwaitingApproval);
    assert_eq!(w.state(stray).state, State::AwaitingApproval);
}

#[test]
fn start_recovers_a_spec_whose_start_event_is_missing() {
    let w = world();
    let request = fixture("export-campaign.request.md");
    // A devlore body (header and request block) with no spec_start event.
    let skeleton = Spec {
        spec_type: "feature".into(),
        ..Spec::default()
    };
    let ty = spec_type(&w.config, "feature").unwrap();
    let body = render(&skeleton, ty, Some(&request));
    let n = w
        .agent
        .issue_create(&NewIssue {
            title: "Export campaign".into(),
            body: body.clone(),
            ..NewIssue::default()
        })
        .unwrap()
        .number;
    assert!(!w.state(n).started);

    let r = ok(spec_cmd::start(
        &w.agent,
        &w.config,
        Some(n),
        None,
        "feature",
        None,
    ));
    assert_eq!(
        r.stdout,
        format!("Recorded the original request of issue #{n} from its body.\nstate draft\n")
    );
    assert_eq!(w.body(n), body, "the body is left alone");
    let state = w.state(n);
    assert!(state.started);
    assert_eq!(state.request_hash, Some(request_hash(&request)));
    assert_eq!(w.labels(n), ["devlore/spec:draft"]);
    // The spec can carry on: write validates against the recorded request.
    w.write(n, &export_campaign());

    let again = run(spec_cmd::start(
        &w.agent,
        &w.config,
        Some(n),
        None,
        "feature",
        None,
    ));
    assert_eq!(
        again.stderr,
        format!("error: issue #{n} is already a devlore spec\n")
    );
}

#[test]
fn start_refuses_to_recover_when_the_start_event_was_edited() {
    let w = world();
    let n = w.start("Export campaign", &fixture("export-campaign.request.md"));
    let start = w.agent.comments(n).unwrap().remove(0);
    let tampered = start.body.replace("zip", "tarball");
    w.hub.edit_comment("agent", start.id, &tampered).unwrap();
    assert!(!w.state(n).started);
    let (body, count) = (w.body(n), w.comment_count(n));

    let r = run(spec_cmd::start(
        &w.agent,
        &w.config,
        Some(n),
        None,
        "feature",
        None,
    ));
    assert_eq!(r.code, 1);
    assert_eq!(
        r.stderr,
        format!(
            "error: issue #{n} has a spec_start event that devlore ignores (comment {} by \
             `agent`: edited after posting); its original request can't be trusted, so it \
             is not recorded again; a human must check the issue\n",
            start.id
        )
    );
    assert_eq!(
        (w.body(n), w.comment_count(n)),
        (body, count),
        "nothing written"
    );
}

#[test]
fn a_spec_start_marker_from_a_non_identity_does_not_block_adoption() {
    let w = world();
    let request = fixture("login-bug.request.md");
    let david = w.hub.login("david");
    let n = david
        .issue_create(&NewIssue {
            title: "Lost input after session timeout".into(),
            body: request.clone(),
            ..NewIssue::default()
        })
        .unwrap()
        .number;
    let fake = devlore_core::spec::events::SpecStart {
        request_hash: request_hash("something else"),
    };
    use devlore_core::spec::events::Payload;
    david
        .comment_create(
            n,
            &NewComment::plain(fake.to_event("ev_fake", "something else").to_comment()),
        )
        .unwrap();
    assert_eq!(w.state(n).ignored.len(), 1);

    ok(spec_cmd::start(
        &w.agent,
        &w.config,
        Some(n),
        None,
        "bug",
        None,
    ));
    let state = w.state(n);
    assert!(state.started);
    assert_eq!(state.request_hash, Some(request_hash(&request)));
    assert_eq!(state.ignored[0].author, "david", "still reported");
}

#[test]
fn approve_refuses_when_the_body_changed_since_the_handoff() {
    let w = world();
    let n = w.awaiting_approval(
        "Export campaign",
        &fixture("export-campaign.request.md"),
        &export_campaign(),
    );
    let handed_off = w.hash(n);
    // Edited on the forge after the hand-off.
    let edited = format!("{}\nOne more line.\n", w.body(n));
    w.hub.login("david").issue_edit_body(n, &edited).unwrap();
    let now = w.hash(n);
    let before = w.comment_count(n);

    let r = run(spec_cmd::approve(&w.agent, &w.config, n, "david", &[]));
    assert_eq!(r.code, 1);
    assert_eq!(
        r.stderr,
        format!(
            "error: spec #{n} was handed off at {}, but the body is now {}: hand it off \
             again; nothing was approved\n",
            &handed_off[..8],
            &now[..8]
        )
    );
    assert_eq!(w.comment_count(n), before);
    assert_ne!(w.state(n).state, State::Approved);
}

#[test]
fn review_submit_refuses_a_review_of_an_older_body() {
    let w = world();
    let n = w.start("Export campaign", &fixture("export-campaign.request.md"));
    w.write(n, &export_campaign());
    w.submit(n, None);
    // The reviewer reads H1 ...
    let read = ok(spec_cmd::read_json(&w.agent, &w.config, n));
    let h1 = w.hash(n);
    assert_eq!(read.stderr, format!("hash {h1}\n"));
    // ... the author gets a gap from someone, rewrites and submits H2 ...
    w.review(n, three_gaps());
    let h2 = w.write(n, &export_campaign_v2());
    w.submit(n, None);
    // ... and the review of H1 arrives.
    let before = w.comment_count(n);
    let r = run(spec_cmd::review_submit(
        &w.reviewer,
        &w.config,
        n,
        &h1[..12],
        &file("gaps.json", &json!([])),
    ));
    assert_eq!(r.code, 1);
    assert_eq!(
        r.stderr,
        format!(
            "error: you reviewed {}, but spec #{n} is now {} (submitted at {}): read it \
             again with `devlore spec read {n} --json`; nothing was recorded\n",
            &h1[..12],
            &h2[..12],
            &h2[..12]
        )
    );
    assert_eq!(w.comment_count(n), before);
    assert!(!w.state(n).ai_passed);

    // A short or non-hex --hash is refused too.
    let r = run(spec_cmd::review_submit(
        &w.reviewer,
        &w.config,
        n,
        "abc",
        &file("gaps.json", &json!([])),
    ));
    assert!(r.stderr.contains("at least its first 12"), "{}", r.stderr);

    // With H2's prefix it records H2's full hash.
    ok(spec_cmd::review_submit(
        &w.reviewer,
        &w.config,
        n,
        &h2[..12],
        &file("gaps.json", &json!([])),
    ));
    let (_, event) = w.events(n).pop().unwrap();
    assert_eq!(event.fields["hash"], json!(h2));
}

#[test]
fn submit_refuses_while_a_change_request_has_no_outcome() {
    let w = world();
    let n = w.awaiting_approval(
        "Export campaign",
        &fixture("export-campaign.request.md"),
        &export_campaign(),
    );
    w.changes(
        n,
        &["Exported file names use the post slug", "Add PDF export"],
    );
    w.write(n, &export_campaign_v2());
    let before = w.comment_count(n);
    let only_c1 = json!([{ "id": "C1", "outcome": "done", "note": "Slugs" }]);
    for changes in [None, Some(file("outcomes.json", &only_c1))] {
        let r = run(spec_cmd::submit(&w.agent, &w.config, n, changes.as_ref()));
        assert_eq!(r.code, 1);
        let open = if changes.is_some() { "C2" } else { "C1, C2" };
        assert_eq!(
            r.stderr,
            format!(
                "error: change requests without an outcome: {open}; give each one `done` \
                 or `declined` in --changes; nothing was submitted\n"
            )
        );
    }
    assert_eq!(w.comment_count(n), before);
    assert_eq!(w.state(n).state, State::Draft);
}

#[test]
fn approve_with_hash_refuses_a_mismatch_and_accepts_a_match() {
    let w = world();
    let parent = w.awaiting_approval("Campaigns", "Campaign tools.", &export_campaign());
    let mut child_spec = export_campaign();
    child_spec["parent"] = json!(parent);
    let child = w.awaiting_approval("Export campaign", "Export a campaign.", &child_spec);
    let (hp, hc) = (w.hash(parent), w.hash(child));
    let before = (w.comment_count(parent), w.comment_count(child));

    // The child's hash is wrong (the parent's): nothing is approved.
    let hashes = spec_cmd::parse_approve_hashes(
        &format!("{parent}={},{child}={}", &hp[..12], &hp[..12]),
        parent,
        &[child],
    )
    .unwrap();
    let r = run(spec_cmd::approve_pinned(
        &w.agent,
        &w.config,
        parent,
        "david",
        &[child],
        &hashes,
    ));
    assert_eq!(r.code, 1);
    assert_eq!(
        r.stderr,
        format!(
            "error: spec #{child}: the human approved {}, but the body is {} (handed off at \
             {}); nothing was approved\n",
            &hp[..12],
            &hc[..12],
            &hc[..12]
        )
    );
    assert_eq!((w.comment_count(parent), w.comment_count(child)), before);

    // Bad arguments are refused before anything is fetched.
    assert!(spec_cmd::parse_approve_hashes(&hp[..12], parent, &[child]).is_err());
    assert!(spec_cmd::parse_approve_hashes("99=0123456789ab", parent, &[child]).is_err());
    assert!(spec_cmd::parse_approve_hashes("0123", parent, &[]).is_err());

    // The right hashes approve both.
    let hashes = spec_cmd::parse_approve_hashes(
        &format!("{parent}={},{child}={hc}", &hp[..12]),
        parent,
        &[child],
    )
    .unwrap();
    ok(spec_cmd::approve_pinned(
        &w.agent,
        &w.config,
        parent,
        "david",
        &[child],
        &hashes,
    ));
    assert_eq!(w.state(parent).state, State::Approved);
    assert_eq!(w.state(child).state, State::Approved);

    // A single issue takes a bare prefix.
    let one = w.awaiting_approval("Export", "Export a campaign as a zip.", &export_campaign());
    let h = w.hash(one);
    let hashes = spec_cmd::parse_approve_hashes(&h[..12], one, &[]).unwrap();
    ok(spec_cmd::approve_pinned(
        &w.agent,
        &w.config,
        one,
        "david",
        &[],
        &hashes,
    ));
    assert_eq!(w.state(one).state, State::Approved);
}
