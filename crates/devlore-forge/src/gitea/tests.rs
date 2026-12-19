//! `GiteaForge` against recorded and scripted HTTP. Recordings live in
//! `tests/fixtures/gitea/` (real Gitea 28.4.0 responses, host and repo
//! renamed to `gitea.test` and `o/r`).

use std::sync::Arc;

use serde_json::{Value, json};

use super::*;
use crate::comment::ActorHeader;
use crate::http::{Reply, RetryPolicy, ScriptedTransport, Token};
use crate::types::NewInlineComment;
use crate::types::{Allow, BranchProtection, BranchStart};
use devlore_core::event::{Event, EventKind};

const API: &str = "http://gitea.test/api/v1";
const SHA: &str = "08d948377aab94681d6623d74ca1ae502175f4af";

fn forge(script: &Arc<ScriptedTransport>) -> GiteaForge {
    let http = HttpClient::new(script.clone(), API)
        .with_token(GiteaForge::TOKEN_SCHEME, Token::new("t0ken"))
        .with_policy(RetryPolicy::instant());
    GiteaForge::new(http, "o", "r")
}

fn recording(name: &str) -> Arc<ScriptedTransport> {
    let path = format!(
        "{}/tests/fixtures/gitea/{name}.json",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    Arc::new(ScriptedTransport::from_recording(&text).unwrap())
}

fn user(login: &str) -> Value {
    json!({ "id": 2, "login": login, "username": login })
}

fn issue(n: u64, body: &str) -> Value {
    json!({
        "id": n, "number": n, "title": format!("issue {n}"), "body": body,
        "state": "open", "labels": [], "milestone": null, "user": user("agent"),
        "pull_request": null,
    })
}

fn pr(n: u64, head: &str, mergeable: bool) -> Value {
    json!({
        "id": 100 + n, "number": n, "title": "a PR", "body": "PR body", "state": "open",
        "merged": false, "mergeable": mergeable, "user": user("agent"),
        "head": { "ref": "feature", "sha": head }, "base": { "ref": "main", "sha": "base" },
        "merge_commit_sha": null,
    })
}

/// An issue as Gitea 28 returns it, with its body's `content_version`.
fn versioned(n: u64, body: &str) -> Value {
    let mut v = issue(n, body);
    v["content_version"] = json!(1);
    v
}

fn sent_json(script: &ScriptedTransport, i: usize) -> Value {
    let request = &script.requests()[i];
    serde_json::from_slice(request.body.as_ref().expect("a body")).unwrap()
}

/// A review event comment, as devlore posts them.
fn event_comment() -> NewComment {
    NewComment::event(
        Event {
            id: "ev_01JAAAAAAAAAAAAAAAAAAAAAAA".into(),
            kind: EventKind::Review,
            fields: serde_json::Map::new(),
            body: "Findings.".into(),
        },
        ActorHeader::new("reviewer", Some("codex"), "Review round 1"),
    )
}

#[test]
fn api_url_appends_api_v1_once() {
    assert_eq!(
        GiteaForge::api_url("http://h:3000/"),
        "http://h:3000/api/v1"
    );
    assert_eq!(
        GiteaForge::api_url("http://h:3000/api/v1"),
        "http://h:3000/api/v1"
    );
}

#[test]
fn whoami_reads_user_with_token_scheme() {
    let script = Arc::new(ScriptedTransport::new());
    script.expect(Method::Get, "/api/v1/user", Reply::json(200, user("agent")));
    let f = forge(&script);
    assert_eq!(f.whoami().unwrap().login, "agent");
    let auth = script.requests()[0].auth.clone().unwrap();
    assert_eq!(auth.scheme, "token");
    script.assert_done();
}

#[test]
fn capabilities_are_native_reviews_and_task_list_children() {
    let f = forge(&Arc::new(ScriptedTransport::new()));
    assert_eq!(
        f.capabilities(),
        Capabilities {
            native_review_state: true,
            native_sub_issues: false,
        }
    );
}

#[test]
fn issue_get_maps_a_recorded_issue() {
    let script = recording("issue_get");
    let issue = forge(&script).issue_get(12).unwrap();
    assert_eq!(issue.number, 12);
    assert_eq!(issue.title, "Parent spec");
    assert_eq!(issue.state, IssueState::Open);
    assert_eq!(issue.labels, ["devlore/stage:spec"]);
    assert_eq!(
        issue.milestone,
        Some(MilestoneInfo {
            number: 1,
            title: "M1".into()
        })
    );
    assert_eq!(issue.author, "agent");
    script.assert_done();
}

#[test]
fn issue_get_on_a_pr_is_not_found() {
    let script = Arc::new(ScriptedTransport::new());
    let mut body = issue(3, "");
    body["pull_request"] = json!({ "merged": false });
    script.expect(
        Method::Get,
        "/api/v1/repos/o/r/issues/3",
        Reply::json(200, body),
    );
    let err = forge(&script).issue_get(3).unwrap_err();
    assert!(matches!(err, ForgeError::NotFound { .. }), "{err:?}");
}

#[test]
fn issue_create_sends_label_ids_and_milestone() {
    let script = Arc::new(ScriptedTransport::new());
    let mut created = issue(7, "b");
    created["labels"] = json!([{ "id": 5, "name": "bug", "color": "d73a4a" }]);
    created["milestone"] = json!({ "id": 2, "title": "M", "state": "open" });
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/labels",
            Reply::json(
                200,
                json!([{ "id": 4, "name": "x", "color": "000000" }, { "id": 5, "name": "bug", "color": "d73a4a" }]),
            ),
        )
        .expect(Method::Post, "/api/v1/repos/o/r/issues", Reply::json(201, created));
    let issue = forge(&script)
        .issue_create(&NewIssue {
            title: "t".into(),
            body: "b".into(),
            labels: vec!["bug".into()],
            milestone: Some(2),
        })
        .unwrap();
    assert_eq!(issue.labels, ["bug"]);
    let sent = sent_json(&script, 1);
    assert_eq!(sent["labels"], json!([5]));
    assert_eq!(sent["milestone"], json!(2));
    script.assert_done();
}

#[test]
fn issue_labels_adds_with_post_and_removes_one_by_one() {
    let script = Arc::new(ScriptedTransport::new());
    let mut current = issue(7, "");
    current["labels"] = json!([{ "id": 4, "name": "a" }, { "id": 5, "name": "b" }]);
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/issues/7",
            Reply::json(200, current),
        )
        // The repo has more labels than one page holds: Gitea pages labels
        // with `X-Total-Count` and no `Link`.
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/labels?limit=50",
            Reply::json(
                200,
                json!([{ "id": 4, "name": "a" }, { "id": 5, "name": "b" }]),
            )
            .with_header("x-total-count", "3"),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/labels?limit=50&page=2",
            Reply::json(200, json!([{ "id": 6, "name": "c" }])).with_header("x-total-count", "3"),
        )
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/issues/7/labels",
            Reply::json(200, json!([])),
        )
        .expect(
            Method::Delete,
            "/api/v1/repos/o/r/issues/7/labels/4",
            Reply::status(204),
        );
    // `b` is already there: not sent again.
    forge(&script).issue_labels(7, &["c", "b"], &["a"]).unwrap();
    // Only the label to add: the set others may have changed is not sent.
    assert_eq!(sent_json(&script, 3), json!({ "labels": [6] }));
    assert!(
        script.requests()[3].retry_ambiguous,
        "adding is safe to retry"
    );
    script.assert_done();
}

#[test]
fn issue_labels_that_change_nothing_write_nothing() {
    let script = Arc::new(ScriptedTransport::new());
    let mut current = issue(7, "");
    current["labels"] = json!([{ "id": 4, "name": "a" }]);
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/issues/7",
            Reply::json(200, current),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/labels",
            Reply::json(
                200,
                json!([{ "id": 4, "name": "a" }, { "id": 5, "name": "b" }]),
            ),
        );
    forge(&script).issue_labels(7, &["a"], &["b"]).unwrap();
    script.assert_done();
}

#[test]
fn issue_list_by_milestone_id_filters_locally_not_by_title() {
    // Milestone 5 is titled "M"; another milestone (id 9) is titled "5".
    // Gitea's `milestones=5` would pick the one titled "5": not sent.
    let mut in_5 = issue(1, "");
    in_5["milestone"] = json!({ "id": 5, "title": "M", "state": "open" });
    let mut in_9 = issue(2, "");
    in_9["milestone"] = json!({ "id": 9, "title": "5", "state": "open" });
    let script = Arc::new(ScriptedTransport::new());
    script.expect(
        Method::Get,
        "/api/v1/repos/o/r/issues?type=issues&state=open&limit=50",
        Reply::json(200, json!([in_5, in_9, issue(3, "")])),
    );
    let got = forge(&script)
        .issue_list(&IssueQuery {
            state: Some(IssueState::Open),
            milestone: Some(5),
            ..IssueQuery::default()
        })
        .unwrap();
    assert_eq!(got.iter().map(|i| i.number).collect::<Vec<_>>(), [1]);
    script.assert_done();
}

#[test]
fn issue_labels_rejects_an_unknown_label_before_writing() {
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/issues/7",
            Reply::json(200, issue(7, "")),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/labels",
            Reply::json(200, json!([])),
        );
    let err = forge(&script).labels_add(7, &["nope"]).unwrap_err();
    assert!(matches!(err, ForgeError::NotFound { .. }), "{err:?}");
    script.assert_done();
}

#[test]
fn comments_follow_link_pages_of_fifty() {
    let script = Arc::new(ScriptedTransport::new());
    let comment = |id: u64, login: &str, updated: &str| {
        json!({
            "id": id, "user": user(login), "body": format!("c{id}"),
            "created_at": "2026-12-17T06:00:00Z", "updated_at": updated,
        })
    };
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/issues/5/comments?limit=50",
            Reply::json(200, json!([comment(1, "agent", "2026-12-17T06:00:00Z")])).with_header(
                "link",
                "<http://gitea.test/api/v1/repos/o/r/issues/5/comments?limit=50&page=2>; rel=\"next\"",
            ),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/issues/5/comments?limit=50&page=2",
            Reply::json(200, json!([comment(2, "reviewer", "2026-12-17T06:00:02Z")])),
        );
    let got = forge(&script).comments(5).unwrap();
    assert_eq!(got.iter().map(|c| c.id).collect::<Vec<_>>(), [1, 2]);
    assert_eq!(got[1].author, "reviewer");
    assert!(!got[0].is_edited());
    assert!(got[1].is_edited());
    script.assert_done();
}

// [#9-AC3]
#[test]
fn comment_create_after_lost_response_returns_the_stored_comment() {
    let script = Arc::new(ScriptedTransport::new());
    let comment = event_comment();
    script
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/issues/5/comments",
            Reply::timeout(),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/issues/5/comments",
            Reply::json(
                200,
                json!([{
                    "id": 9, "user": user("agent"), "body": comment.render(),
                    "created_at": "2026-12-17T06:00:00Z", "updated_at": "2026-12-17T06:00:00Z",
                }]),
            ),
        );
    let got = forge(&script).comment_create(5, &comment).unwrap();
    assert_eq!(got.id, 9);
    assert_eq!(sent_json(&script, 0), json!({ "body": comment.render() }));
    script.assert_done();
}

// [#9-AC6]
#[test]
fn blockers_use_dependencies_with_owner_repo_and_index() {
    let script = recording("blockers_round_trip");
    let f = forge(&script);
    f.add_blocker(42, 41).unwrap();
    assert_eq!(f.blockers(42).unwrap(), [41]);
    f.remove_blocker(42, 41).unwrap();
    assert_eq!(f.blockers(42).unwrap(), Vec::<u64>::new());
    script.assert_done();
    let requests = script.requests();
    let payload = json!({ "owner": "o", "repo": "r", "index": 41 });
    assert_eq!(requests[1].method, Method::Post);
    assert_eq!(sent_json(&script, 1), payload);
    assert_eq!(requests[4].method, Method::Delete);
    assert_eq!(sent_json(&script, 4), payload);
}

// [#9-AC6]
#[test]
fn adding_an_existing_blocker_or_removing_a_missing_one_writes_nothing() {
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/issues/42/dependencies",
            Reply::json(200, json!([issue(41, "")])),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/issues/42/dependencies",
            Reply::json(200, json!([])),
        );
    let f = forge(&script);
    f.add_blocker(42, 41).unwrap();
    f.remove_blocker(42, 41).unwrap();
    script.assert_done();
}

// [#9-AC7]
#[test]
fn add_child_appends_a_task_list_line_to_the_parent_body() {
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/issues/12",
            Reply::json(200, versioned(12, "Parent spec.\n")),
        )
        .expect(
            Method::Patch,
            "/api/v1/repos/o/r/issues/12",
            Reply::json(201, versioned(12, "Parent spec.\n\n- [ ] #13")),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/issues/12",
            Reply::json(200, versioned(12, "Parent spec.\n\n- [ ] #13")),
        )
        .expect(
            Method::Patch,
            "/api/v1/repos/o/r/issues/12",
            Reply::json(201, versioned(12, "Parent spec.\n\n- [ ] #13\n- [ ] #14")),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/issues/12",
            Reply::json(200, versioned(12, "Parent spec.\n\n- [ ] #13\n- [ ] #14")),
        );
    let f = forge(&script);
    f.add_child(12, 13).unwrap();
    f.add_child(12, 14).unwrap();
    assert_eq!(f.children(12).unwrap(), [13, 14]);
    assert_eq!(
        sent_json(&script, 1),
        json!({ "body": "Parent spec.\n\n- [ ] #13", "content_version": 1 })
    );
    assert_eq!(
        sent_json(&script, 3),
        json!({ "body": "Parent spec.\n\n- [ ] #13\n- [ ] #14", "content_version": 1 })
    );
    script.assert_done();
}

// [#9-AC7]
#[test]
fn add_child_without_a_content_version_fails_without_writing() {
    let script = Arc::new(ScriptedTransport::new());
    script.expect(
        Method::Get,
        "/api/v1/repos/o/r/issues/12",
        Reply::json(200, issue(12, "Parent.\n")),
    );
    let err = forge(&script).add_child(12, 13).unwrap_err();
    match &err {
        ForgeError::Unsupported { what } => assert!(what.contains("content_version"), "{what}"),
        other => panic!("expected Unsupported, got {other:?}"),
    }
    assert!(
        script.requests().iter().all(|r| r.method != Method::Patch),
        "no PATCH is sent"
    );
    script.assert_done();
}

// [#9-AC7]
#[test]
fn add_child_sends_the_content_version_and_retries_on_a_concurrent_edit() {
    let with_version = |body: &str, version: u64| {
        let mut v = issue(12, body);
        v["content_version"] = json!(version);
        v
    };
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/issues/12",
            Reply::json(200, with_version("Parent.\n\n- [ ] #13", 3)),
        )
        // Someone else added #14 meanwhile: version 3 is stale.
        .expect(
            Method::Patch,
            "/api/v1/repos/o/r/issues/12",
            Reply::json(409, json!({ "message": "the issue is already changed" })),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/issues/12",
            Reply::json(200, with_version("Parent.\n\n- [ ] #13\n- [ ] #14", 4)),
        )
        .expect(
            Method::Patch,
            "/api/v1/repos/o/r/issues/12",
            Reply::json(
                201,
                with_version("Parent.\n\n- [ ] #13\n- [ ] #14\n- [ ] #15", 5),
            ),
        );
    forge(&script).add_child(12, 15).unwrap();
    assert_eq!(
        sent_json(&script, 1),
        json!({ "body": "Parent.\n\n- [ ] #13\n- [ ] #15", "content_version": 3 })
    );
    // The other writer's #14 is kept.
    assert_eq!(
        sent_json(&script, 3),
        json!({ "body": "Parent.\n\n- [ ] #13\n- [ ] #14\n- [ ] #15", "content_version": 4 })
    );
    script.assert_done();
}

// [#9-AC7]
#[test]
fn add_child_whose_patch_landed_before_a_lost_answer_is_done() {
    let mut before = issue(12, "");
    before["content_version"] = json!(1);
    let mut after = issue(12, "- [ ] #13");
    after["content_version"] = json!(2);
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/issues/12",
            Reply::json(200, before),
        )
        .expect(
            Method::Patch,
            "/api/v1/repos/o/r/issues/12",
            Reply::timeout(),
        )
        // The client's retry: the first PATCH had landed.
        .expect(
            Method::Patch,
            "/api/v1/repos/o/r/issues/12",
            Reply::json(409, json!({ "message": "the issue is already changed" })),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/issues/12",
            Reply::json(200, after),
        );
    forge(&script).add_child(12, 13).unwrap();
    script.assert_done();
}

// [#9-AC7]
#[test]
fn add_child_that_is_listed_already_writes_nothing() {
    let script = Arc::new(ScriptedTransport::new());
    script.expect(
        Method::Get,
        "/api/v1/repos/o/r/issues/12",
        Reply::json(200, issue(12, "- [x] #13 done")),
    );
    forge(&script).add_child(12, 13).unwrap();
    script.assert_done();
}

// [#9-AC7]
#[test]
fn children_reads_the_recorded_parent_task_list() {
    // The recorded body lists `- [ ] #13`, `- [x] #14`, a cross-repo entry
    // and a plain mention; only the first two are children.
    let script = recording("issue_get");
    assert_eq!(forge(&script).children(12).unwrap(), [13, 14]);
}

#[test]
fn task_list_parsing_and_appending() {
    assert_eq!(
        task_list_children("- [ ] #1\n  * [X] #2 title\n- [ ] #10x\n- [] #3\n- [ ] #1\n#4"),
        [1, 2]
    );
    assert_eq!(append_task_list_child("", 5), "- [ ] #5");
    assert_eq!(append_task_list_child("Body", 5), "Body\n\n- [ ] #5");
    assert_eq!(
        append_task_list_child("- [ ] #4\n\n", 5),
        "- [ ] #4\n- [ ] #5"
    );
}

// [#9-AC7]
#[test]
fn task_list_lines_in_fenced_code_blocks_are_not_children() {
    let body = "- [ ] #1\n```md\n- [ ] #2\n```\n~~~~\n- [ ] #3\n~~~\n- [ ] #4\n~~~~\n- [ ] #5";
    // `~~~` does not close a `~~~~` fence.
    assert_eq!(task_list_children(body), [1, 5]);
    // A child listed only inside a code block is appended for real.
    assert_eq!(
        append_task_list_child("```\n- [ ] #2\n```", 2),
        "```\n- [ ] #2\n```\n\n- [ ] #2"
    );
    // A code block left open at the end is closed first.
    let open = append_task_list_child("Notes\n```\n- [ ] #2", 3);
    assert_eq!(open, "Notes\n```\n- [ ] #2\n```\n\n- [ ] #3");
    assert_eq!(task_list_children(&open), [3]);
    // Not fences: a backtick run with a backtick after it (inline code),
    // and a line indented 4 spaces (an indented code line).
    assert_eq!(
        task_list_children("```a``` text\n- [ ] #6\n    ```\n- [ ] #7"),
        [6, 7]
    );
    // A tilde fence's info string may hold a backtick.
    assert_eq!(task_list_children("~~~ a`b\n- [ ] #8\n~~~\n- [ ] #9"), [9]);
}

// [#9-AC7]
#[test]
fn add_child_does_not_count_a_child_listed_in_a_code_block() {
    let mut parent = issue(12, "Example:\n```\n- [ ] #13\n```");
    parent["content_version"] = json!(1);
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/issues/12",
            Reply::json(200, parent),
        )
        .expect(
            Method::Patch,
            "/api/v1/repos/o/r/issues/12",
            Reply::json(201, issue(12, "")),
        );
    forge(&script).add_child(12, 13).unwrap();
    assert_eq!(
        sent_json(&script, 1)["body"],
        json!("Example:\n```\n- [ ] #13\n```\n\n- [ ] #13")
    );
    script.assert_done();
}

// [#9-AC7]
#[test]
fn add_child_after_the_last_conflict_reads_the_parent_once_more() {
    let conflict = || Reply::json(409, json!({ "message": "the issue is already changed" }));
    for (last_body, added) in [("- [ ] #13", true), ("- [ ] #14", false)] {
        let script = Arc::new(ScriptedTransport::new());
        for _ in 0..BODY_EDIT_ATTEMPTS {
            script
                .expect(
                    Method::Get,
                    "/api/v1/repos/o/r/issues/12",
                    Reply::json(200, versioned(12, "")),
                )
                .expect(Method::Patch, "/api/v1/repos/o/r/issues/12", conflict());
        }
        script.expect(
            Method::Get,
            "/api/v1/repos/o/r/issues/12",
            Reply::json(200, versioned(12, last_body)),
        );
        let result = forge(&script).add_child(12, 13);
        if added {
            result.unwrap();
        } else {
            assert!(
                matches!(result, Err(ForgeError::Rejected { status: 409, .. })),
                "{result:?}"
            );
        }
        let patches = script
            .requests()
            .iter()
            .filter(|r| r.method == Method::Patch)
            .count();
        assert_eq!(
            patches, BODY_EDIT_ATTEMPTS as usize,
            "no PATCH after the re-read"
        );
        script.assert_done();
    }
}

#[test]
fn labels_ensure_creates_updates_and_then_changes_nothing() {
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/labels",
            Reply::json(
                200,
                json!([{ "id": 1, "name": "b", "color": "FFFFFF", "description": "old" }]),
            ),
        )
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/labels",
            Reply::json(201, json!({})),
        )
        .expect(
            Method::Patch,
            "/api/v1/repos/o/r/labels/1",
            Reply::json(200, json!({})),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/labels",
            Reply::json(
                200,
                json!([
                    { "id": 1, "name": "b", "color": "ffffff", "description": "new" },
                    { "id": 2, "name": "a", "color": "0e8a16", "description": "A" },
                ]),
            ),
        );
    let f = forge(&script);
    let specs = [
        LabelSpec::new("a", "#0E8A16", "A"),
        LabelSpec::new("b", "ffffff", "new"),
    ];
    let first = f.labels_ensure(&specs).unwrap();
    assert_eq!(first.created, ["a"]);
    assert_eq!(first.updated, ["b"]);
    assert_eq!(
        sent_json(&script, 1),
        json!({ "name": "a", "color": "#0e8a16", "description": "A" })
    );
    assert!(f.labels_ensure(&specs).unwrap().is_unchanged());
    script.assert_done();
}

#[test]
fn pr_get_maps_head_base_body_and_waits_for_mergeable() {
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, pr(3, SHA, false)),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, pr(3, SHA, true)),
        );
    let got = forge(&script).pr_get(3).unwrap();
    assert_eq!(got.head_sha, SHA);
    assert_eq!(got.head_ref, "feature");
    assert_eq!(got.base, "main");
    assert_eq!(got.body, "PR body");
    assert_eq!(got.state, PrState::Open);
    assert_eq!(got.mergeable, Some(true));
    script.assert_done();
}

#[test]
fn merge_with_a_stale_head_fails_without_merging() {
    let script = Arc::new(ScriptedTransport::new());
    script.expect(
        Method::Get,
        "/api/v1/repos/o/r/pulls/3",
        Reply::json(200, pr(3, "abc", true)),
    );
    let err = forge(&script)
        .merge(3, MergeMethod::Squash, "def")
        .unwrap_err();
    assert_eq!(
        err,
        ForgeError::HeadMoved {
            expected: "def".into(),
            actual: "abc".into()
        }
    );
    script.assert_done();
}

#[test]
fn merge_passes_the_expected_head_to_gitea() {
    let script = Arc::new(ScriptedTransport::new());
    let mut merged = pr(3, "abc", false);
    merged["merged"] = json!(true);
    merged["state"] = json!("closed");
    merged["merge_commit_sha"] = json!("fff");
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, pr(3, "abc", true)),
        )
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/pulls/3/merge",
            Reply::status(200),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, merged),
        );
    let result = forge(&script).merge(3, MergeMethod::Squash, "abc").unwrap();
    assert_eq!(result.sha.as_deref(), Some("fff"));
    assert_eq!(
        sent_json(&script, 1),
        json!({ "Do": "squash", "head_commit_id": "abc", "delete_branch_after_merge": false })
    );
    script.assert_done();
}

#[test]
fn merge_refused_after_a_push_is_head_moved() {
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, pr(3, "abc", true)),
        )
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/pulls/3/merge",
            Reply::json(409, json!({ "message": "head out of date" })),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, pr(3, "new", true)),
        );
    let err = forge(&script)
        .merge(3, MergeMethod::Merge, "abc")
        .unwrap_err();
    assert!(
        matches!(err, ForgeError::HeadMoved { ref actual, .. } if actual == "new"),
        "{err:?}"
    );
}

#[test]
fn merge_with_a_lost_answer_counts_only_a_merge_of_the_expected_head() {
    let merged_pr = |head: &str| {
        let mut merged = pr(3, head, false);
        merged["merged"] = json!(true);
        merged["state"] = json!("closed");
        merged["merge_commit_sha"] = json!("fff");
        merged
    };
    // Merged, at the head we checked: ours.
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, pr(3, "abc", true)),
        )
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/pulls/3/merge",
            Reply::timeout(),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, merged_pr("abc")),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, merged_pr("abc")),
        );
    let result = forge(&script).merge(3, MergeMethod::Merge, "abc").unwrap();
    assert_eq!(result.sha.as_deref(), Some("fff"));
    script.assert_done();

    // Merged, but at another head (pushed and merged by someone else): not
    // ours.
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, pr(3, "abc", true)),
        )
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/pulls/3/merge",
            Reply::reset(),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, merged_pr("new")),
        );
    let err = forge(&script)
        .merge(3, MergeMethod::Merge, "abc")
        .unwrap_err();
    assert_eq!(
        err,
        ForgeError::HeadMoved {
            expected: "abc".into(),
            actual: "new".into()
        }
    );
    script.assert_done();

    // Not merged: the original error.
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, pr(3, "abc", true)),
        )
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/pulls/3/merge",
            Reply::timeout(),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, pr(3, "abc", true)),
        );
    let err = forge(&script)
        .merge(3, MergeMethod::Merge, "abc")
        .unwrap_err();
    assert!(err.is_ambiguous(), "{err:?}");
    script.assert_done();
}

fn review_json(id: u64, state: &str, body: &str, count: u64) -> Value {
    json!({
        "id": id, "user": user("reviewer"), "state": state, "body": body,
        "commit_id": SHA, "comments_count": count,
    })
}

fn review_comment_json(id: u64, line: u64, body: &str) -> Value {
    json!({
        "id": id, "user": user("reviewer"), "path": "src/a.rs", "body": body,
        "position": line, "original_position": 0, "pull_request_review_id": 1,
    })
}

#[test]
fn review_submit_sends_native_state_and_new_positions() {
    let script = Arc::new(ScriptedTransport::new());
    let body = event_comment();
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, pr(3, SHA, true)),
        )
        // The event id is looked up before posting: not there.
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::json(200, json!([])),
        )
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::json(200, review_json(1, "REQUEST_CHANGES", &body.render(), 2)),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews/1/comments",
            // Gitea lists a review's comments newest first.
            Reply::json(
                200,
                json!([
                    review_comment_json(9, 2, "two"),
                    review_comment_json(8, 1, "one")
                ]),
            ),
        );
    let review = forge(&script)
        .review_submit(
            3,
            &NewReview {
                body: body.clone(),
                state: ReviewState::RequestChanges,
                comments: vec![
                    NewInlineComment {
                        path: "src/a.rs".into(),
                        line: 1,
                        body: "one".into(),
                    },
                    NewInlineComment {
                        path: "src/a.rs".into(),
                        line: 2,
                        body: "two".into(),
                    },
                ],
            },
        )
        .unwrap();
    assert_eq!(review.state, ReviewState::RequestChanges);
    assert_eq!(review.commit_sha.as_deref(), Some(SHA));
    assert_eq!(
        review
            .comments
            .iter()
            .map(|c| (c.line, c.body.as_str()))
            .collect::<Vec<_>>(),
        [(1, "one"), (2, "two")]
    );
    assert_eq!(
        sent_json(&script, 2),
        json!({
            "body": body.render(),
            "event": "REQUEST_CHANGES",
            "commit_id": SHA,
            "comments": [
                { "path": "src/a.rs", "body": "one", "new_position": 1 },
                { "path": "src/a.rs", "body": "two", "new_position": 2 },
            ],
        })
    );
    script.assert_done();
}
#[test]
fn a_posted_review_whose_comments_cannot_be_read_back_is_still_posted() {
    let script = Arc::new(ScriptedTransport::new());
    let body = event_comment();
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, pr(3, SHA, true)),
        )
        // The event id is looked up before posting: not there.
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::json(200, json!([])),
        )
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::json(200, review_json(1, "COMMENT", &body.render(), 1)),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews/1/comments",
            Reply::json(404, json!({ "message": "not found" })),
        );
    let review = forge(&script)
        .review_submit(
            3,
            &NewReview {
                body: body.clone(),
                state: ReviewState::Comment,
                comments: vec![NewInlineComment {
                    path: "src/a.rs".into(),
                    line: 4,
                    body: "one".into(),
                }],
            },
        )
        .unwrap();
    assert_eq!(review.id, 1);
    // The comments as sent, with id 0: not known until `reviews` reads them.
    assert_eq!(
        review.comments,
        [ReviewComment {
            id: 0,
            author: "reviewer".into(),
            path: "src/a.rs".into(),
            line: 4,
            body: "one".into(),
        }]
    );
    // Posted once, and not looked for or re-posted.
    script.assert_done();
}
/// A review to submit: an event body and one inline comment.
fn one_comment_review() -> NewReview {
    NewReview {
        body: event_comment(),
        state: ReviewState::Comment,
        comments: vec![NewInlineComment {
            path: "src/a.rs".into(),
            line: 1,
            body: "one".into(),
        }],
    }
}

// [#9-AC10]
#[test]
fn a_review_that_is_already_posted_is_found_without_posting() {
    let review = one_comment_review();
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, pr(3, SHA, true)),
        )
        // An earlier call posted it, but its answer was lost.
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::json(
                200,
                json!([review_json(6, "COMMENT", &review.body.render(), 1)]),
            ),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews/6/comments",
            Reply::json(200, json!([review_comment_json(9, 1, "one")])),
        );
    let got = forge(&script).review_submit(3, &review).unwrap();
    assert_eq!(got.id, 6);
    assert!(
        script.requests().iter().all(|r| r.method != Method::Post),
        "nothing is posted"
    );
    script.assert_done();
}

/// A review POST answered with 504, then the event-id lookup answered with
/// `after`.
fn review_after_a_504(after: Value) -> Arc<ScriptedTransport> {
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, pr(3, SHA, true)),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::json(200, json!([])),
        )
        // The gateway gave up; Gitea may still be working on it.
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::status(504),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::json(200, after),
        );
    script
}

// [#9-AC10]
#[test]
fn a_review_post_answered_504_and_not_found_is_not_reposted() {
    let mut ours = review_json(5, "PENDING", "", 1);
    ours["user"] = user("reviewer");
    let script = review_after_a_504(json!([ours]));
    let err = forge(&script)
        .review_submit(3, &one_comment_review())
        .unwrap_err();
    assert!(
        matches!(err, ForgeError::Server { status: 504, .. }),
        "{err:?}"
    );
    let count = |m: Method| script.requests().iter().filter(|r| r.method == m).count();
    assert_eq!(count(Method::Post), 1, "not re-posted");
    assert_eq!(count(Method::Delete), 0, "the pending review is left alone");
    script.assert_done();
}

// [#9-AC10]
#[test]
fn a_review_post_answered_504_that_landed_is_returned() {
    let review = one_comment_review();
    let script = review_after_a_504(json!([review_json(6, "COMMENT", &review.body.render(), 1)]));
    script.expect(
        Method::Get,
        "/api/v1/repos/o/r/pulls/3/reviews/6/comments",
        Reply::json(200, json!([review_comment_json(9, 1, "one")])),
    );
    let got = forge(&script).review_submit(3, &review).unwrap();
    assert_eq!(got.id, 6);
    script.assert_done();
}

// [#9-AC10]
#[test]
fn a_review_post_that_timed_out_and_is_not_found_is_not_reposted() {
    // Ours, still pending: the POST may still be running on the server.
    let mut ours = review_json(5, "PENDING", "", 1);
    ours["user"] = user("reviewer");
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, pr(3, SHA, true)),
        )
        // The event id is looked up before posting: not there.
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::json(200, json!([])),
        )
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::timeout(),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::json(200, json!([ours])),
        );
    let err = forge(&script)
        .review_submit(3, &one_comment_review())
        .unwrap_err();
    assert!(
        matches!(err, ForgeError::Network { .. }) && err.is_ambiguous(),
        "{err:?}"
    );
    let count = |m: Method| script.requests().iter().filter(|r| r.method == m).count();
    assert_eq!(count(Method::Post), 1, "not re-posted");
    assert_eq!(count(Method::Delete), 0, "the pending review is left alone");
    script.assert_done();
}

// [#9-AC10]
#[test]
fn a_review_post_that_timed_out_but_landed_is_returned() {
    let review = one_comment_review();
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, pr(3, SHA, true)),
        )
        // The event id is looked up before posting: not there.
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::json(200, json!([])),
        )
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::timeout(),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::json(
                200,
                json!([review_json(6, "COMMENT", &review.body.render(), 1)]),
            ),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews/6/comments",
            Reply::json(200, json!([review_comment_json(9, 1, "one")])),
        );
    let got = forge(&script).review_submit(3, &review).unwrap();
    assert_eq!(got.id, 6);
    assert_eq!(got.comments.len(), 1);
    script.assert_done();
}
/// A script for submitting `one_comment_review` on PR 3 where the lookup
/// before posting finds the account's pending review 7 holding `comment`.
fn draft_script(comment: Value) -> Arc<ScriptedTransport> {
    let mut draft = review_json(7, "PENDING", "", 1);
    draft["user"] = user("reviewer");
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, pr(3, SHA, true)),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::json(200, json!([draft])),
        )
        .expect(
            Method::Get,
            "/api/v1/user",
            Reply::json(200, user("reviewer")),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews/7/comments",
            Reply::json(200, json!([comment])),
        );
    script
}

/// The `Conflict` message of submitting `one_comment_review` with
/// `script`, which must post and delete nothing.
fn conflict_without_writes(script: &Arc<ScriptedTransport>) -> String {
    let err = forge(script)
        .review_submit(3, &one_comment_review())
        .unwrap_err();
    assert!(!err.is_ambiguous());
    let count = |m: Method| script.requests().iter().filter(|r| r.method == m).count();
    assert_eq!(count(Method::Post), 0, "nothing is posted");
    assert_eq!(count(Method::Delete), 0, "the draft is left alone");
    script.assert_done();
    match err {
        ForgeError::Conflict { message } => message,
        other => panic!("expected Conflict, got {other:?}"),
    }
}

// [#9-AC10]
#[test]
fn an_unrelated_pending_review_of_ours_blocks_the_review_without_posting() {
    // A draft of the account's own (a person in the web UI): Gitea would
    // submit it along with our review.
    let script = draft_script(review_comment_json(21, 3, "a draft"));
    let message = conflict_without_writes(&script);
    assert!(
        message.contains("unrelated pending review #7") && message.contains("reviewer"),
        "{message}"
    );
}

// [#9-AC10]
#[test]
fn a_pending_review_after_an_empty_page_still_blocks_the_review() {
    // Gitea pages the review list before hiding other accounts' pending
    // reviews, while X-Total-Count counts them: page 1 comes back empty,
    // and our draft is on page 2.
    let mut draft = review_json(77, "PENDING", "", 1);
    draft["user"] = user("reviewer");
    let page = |items: Value| Reply::json(200, items).with_header("x-total-count", "60");
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, pr(3, SHA, true)),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews",
            page(json!([])),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews",
            page(json!([draft])),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews",
            page(json!([])),
        )
        .expect(
            Method::Get,
            "/api/v1/user",
            Reply::json(200, user("reviewer")),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews/77/comments",
            Reply::json(200, json!([review_comment_json(21, 3, "a draft")])),
        );
    let err = forge(&script)
        .review_submit(3, &one_comment_review())
        .unwrap_err();
    match &err {
        ForgeError::Conflict { message } => assert!(message.contains("#77"), "{message}"),
        other => panic!("expected Conflict, got {other:?}"),
    }
    let urls: Vec<String> = script
        .requests()
        .iter()
        .filter(|r| r.url.contains("/pulls/3/reviews?"))
        .map(|r| r.url.clone())
        .collect();
    assert!(
        urls[1].ends_with("page=2") && urls[2].ends_with("page=3"),
        "{urls:?}"
    );
    assert!(script.requests().iter().all(|r| r.method != Method::Post));
    script.assert_done();
}

// [#9-AC10]
#[test]
fn a_pending_review_holding_our_comments_blocks_a_later_call_without_posting() {
    // Left by an earlier call whose POST went unanswered: it may still be
    // running, so a later call neither deletes it nor posts.
    let script = draft_script(review_comment_json(20, 1, "one"));
    let message = conflict_without_writes(&script);
    assert!(
        message.contains("pending review #7") && message.contains("earlier failed attempt"),
        "{message}"
    );
}
/// A review submit on PR 3 whose first POST fails with 500, after which the
/// lookup lists `after` (as the account `reviewer` sees it).
fn review_after_a_500(after: Value) -> Arc<ScriptedTransport> {
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, pr(3, SHA, true)),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::json(200, json!([])),
        )
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::status(500),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::json(200, after),
        );
    script
}

// [#9-AC10]
#[test]
fn a_review_post_that_failed_with_500_refuses_over_any_pending_review_of_ours() {
    // One holding our comments (maybe what the POST left, maybe a person's
    // draft with the same text elsewhere) and an unrelated one, in either
    // order: never deleted, never re-posted over.
    let mut matching = review_json(5, "PENDING", "", 1);
    matching["user"] = user("reviewer");
    let mut draft = review_json(7, "PENDING", "", 1);
    draft["user"] = user("reviewer");
    let comments = |id: &str| match id {
        "5" => json!([review_comment_json(20, 1, "one")]),
        _ => json!([review_comment_json(21, 3, "a draft")]),
    };
    for (listed, order) in [
        (json!([matching.clone()]), vec!["5"]),
        (json!([draft.clone()]), vec!["7"]),
        (json!([matching.clone(), draft.clone()]), vec!["5", "7"]),
        (json!([draft.clone(), matching.clone()]), vec!["7", "5"]),
    ] {
        let script = review_after_a_500(listed);
        script.expect(
            Method::Get,
            "/api/v1/user",
            Reply::json(200, user("reviewer")),
        );
        for id in &order {
            script.expect(
                Method::Get,
                &format!("/api/v1/repos/o/r/pulls/3/reviews/{id}/comments"),
                Reply::json(200, comments(id)),
            );
        }
        let err = forge(&script)
            .review_submit(3, &one_comment_review())
            .unwrap_err();
        match &err {
            ForgeError::Conflict { message } => {
                assert!(message.contains("failed with 500"), "{message}");
                assert!(message.contains("delete or submit it"), "{message}");
            }
            other => panic!("{order:?}: expected Conflict, got {other:?}"),
        }
        assert!(!err.is_ambiguous());
        let count = |m: Method| script.requests().iter().filter(|r| r.method == m).count();
        assert_eq!(count(Method::Post), 1, "{order:?}: not re-posted");
        assert_eq!(count(Method::Delete), 0, "{order:?}: nothing deleted");
        script.assert_done();
    }
}

// [#9-AC10]
#[test]
fn a_review_post_that_failed_with_500_is_posted_again_without_a_pending_review_of_ours() {
    // Another account's draft (an admin sees it) doesn't count.
    let mut theirs = review_json(4, "PENDING", "", 1);
    theirs["user"] = user("someone");
    let review = one_comment_review();
    let script = review_after_a_500(json!([theirs]));
    script
        .expect(
            Method::Get,
            "/api/v1/user",
            Reply::json(200, user("reviewer")),
        )
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::json(200, review_json(6, "COMMENT", &review.body.render(), 1)),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews/6/comments",
            Reply::json(200, json!([review_comment_json(9, 1, "one")])),
        );
    let got = forge(&script).review_submit(3, &review).unwrap();
    assert_eq!((got.id, got.comments.len()), (6, 1));
    assert!(script.requests().iter().all(|r| r.method != Method::Delete));
    script.assert_done();
}

// [#9-AC10]
#[test]
fn another_accounts_pending_review_does_not_block_the_review() {
    // An admin token sees other accounts' drafts; Gitea won't absorb them.
    let mut theirs = review_json(4, "PENDING", "", 1);
    theirs["user"] = user("someone");
    let review = one_comment_review();
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, pr(3, SHA, true)),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::json(200, json!([theirs])),
        )
        .expect(
            Method::Get,
            "/api/v1/user",
            Reply::json(200, user("reviewer")),
        )
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::json(200, review_json(6, "COMMENT", &review.body.render(), 1)),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews/6/comments",
            Reply::json(200, json!([review_comment_json(9, 1, "one")])),
        );
    let got = forge(&script).review_submit(3, &review).unwrap();
    assert_eq!(got.id, 6);
    assert!(script.requests().iter().all(|r| r.method != Method::Delete));
    script.assert_done();
}

// [#9-AC10]
#[test]
fn a_review_found_after_a_timeout_whose_comments_cannot_be_read_is_still_returned() {
    let review = one_comment_review();
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, pr(3, SHA, true)),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::json(200, json!([])),
        )
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::timeout(),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::json(
                200,
                json!([review_json(6, "COMMENT", &review.body.render(), 1)]),
            ),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews/6/comments",
            Reply::json(404, json!({ "message": "not found" })),
        );
    let got = forge(&script).review_submit(3, &review).unwrap();
    assert_eq!(got.id, 6);
    assert_eq!(
        got.comments,
        [ReviewComment {
            id: 0,
            author: "reviewer".into(),
            path: "src/a.rs".into(),
            line: 1,
            body: "one".into(),
        }]
    );
    script.assert_done();
}

/// A script that finds review comment 8 (`parent`) in review 1 on PR 3,
/// then looks the reply's event id up in review 1 (`thread`).
fn reply_script(parent: Value, thread: Value) -> Arc<ScriptedTransport> {
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::json(200, json!([review_json(1, "COMMENT", "note", 1)])),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews/1/comments",
            Reply::json(200, json!([parent])),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews/1/comments",
            Reply::json(200, thread),
        );
    script
}

const REPLIES: &str = "/api/v1/repos/o/r/pulls/3/comments/8/replies";

// [#9-AC10]
#[test]
fn review_reply_uses_the_native_endpoint_whatever_line_the_parent_is_on() {
    // The parent is on the old side now (its line shifted out of the new
    // file): Gitea's reply endpoint takes no position and keeps the
    // parent's own.
    let reply = event_comment();
    let rendered = reply.render();
    let mut parent = review_comment_json(8, 0, "x");
    parent["original_position"] = json!(20);
    let mut created = review_comment_json(9, 0, &rendered);
    created["original_position"] = json!(20);
    created["user"] = user("agent");
    let script = reply_script(parent.clone(), json!([parent]));
    script.expect(Method::Post, REPLIES, Reply::json(201, created));
    let got = forge(&script).review_reply(3, 8, &reply).unwrap();
    assert_eq!((got.id, got.line, got.author.as_str()), (9, 20, "agent"));
    assert_eq!(sent_json(&script, 3), json!({ "body": rendered }));
    script.assert_done();
}

// [#9-AC3] [#9-AC10]
#[test]
fn review_reply_already_posted_is_found_without_posting() {
    let reply = event_comment();
    let parent = review_comment_json(8, 4, "x");
    let script = reply_script(
        parent.clone(),
        json!([parent, review_comment_json(9, 4, &reply.render())]),
    );
    let got = forge(&script).review_reply(3, 8, &reply).unwrap();
    assert_eq!(got.id, 9);
    assert!(script.requests().iter().all(|r| r.method != Method::Post));
    script.assert_done();
}

// [#9-AC3] [#9-AC10]
#[test]
fn review_reply_after_a_timeout_returns_the_stored_reply() {
    let reply = event_comment();
    let parent = review_comment_json(8, 4, "x");
    let script = reply_script(parent.clone(), json!([parent.clone()]));
    script
        .expect(Method::Post, REPLIES, Reply::timeout())
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews/1/comments",
            Reply::json(
                200,
                json!([parent, review_comment_json(9, 4, &reply.render())]),
            ),
        );
    let got = forge(&script).review_reply(3, 8, &reply).unwrap();
    assert_eq!(got.id, 9);
    script.assert_done();
}

// [#9-AC10]
#[test]
fn review_reply_after_a_503_that_is_not_found_is_not_reposted() {
    let reply = event_comment();
    let parent = review_comment_json(8, 4, "x");
    let script = reply_script(parent.clone(), json!([parent.clone()]));
    script
        .expect(Method::Post, REPLIES, Reply::status(503))
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews/1/comments",
            Reply::json(200, json!([parent])),
        );
    let err = forge(&script).review_reply(3, 8, &reply).unwrap_err();
    assert!(
        matches!(err, ForgeError::Server { status: 503, .. }),
        "{err:?}"
    );
    let posts = script
        .requests()
        .iter()
        .filter(|r| r.method == Method::Post)
        .count();
    assert_eq!(posts, 1, "not re-posted");
    script.assert_done();
}

// [#9-AC10]
#[test]
fn review_reply_after_a_500_is_posted_again() {
    let reply = event_comment();
    let parent = review_comment_json(8, 4, "x");
    let script = reply_script(parent.clone(), json!([parent.clone()]));
    script
        .expect(Method::Post, REPLIES, Reply::status(500))
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews/1/comments",
            Reply::json(200, json!([parent])),
        )
        .expect(
            Method::Post,
            REPLIES,
            Reply::json(201, review_comment_json(9, 4, &reply.render())),
        );
    let got = forge(&script).review_reply(3, 8, &reply).unwrap();
    assert_eq!(got.id, 9);
    script.assert_done();
}
#[test]
fn reviews_skip_pending_and_review_requests() {
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews",
            Reply::json(
                200,
                json!([
                    review_json(2, "APPROVED", "ok", 0),
                    review_json(3, "PENDING", "draft", 0),
                    review_json(4, "REQUEST_REVIEW", "", 0),
                    review_json(1, "COMMENT", "note", 1),
                ]),
            ),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews/1/comments",
            Reply::json(200, json!([review_comment_json(8, 4, "x")])),
        );
    let reviews = forge(&script).reviews(3).unwrap();
    assert_eq!(
        reviews.iter().map(|r| (r.id, r.state)).collect::<Vec<_>>(),
        [(1, ReviewState::Comment), (2, ReviewState::Approve)]
    );
    assert_eq!(reviews[0].comments[0].line, 4);
    script.assert_done();
}

#[test]
fn statuses_keep_the_newest_per_context() {
    let script = Arc::new(ScriptedTransport::new());
    script.expect(
        Method::Get,
        &format!("/api/v1/repos/o/r/commits/{SHA}/statuses"),
        Reply::json(
            200,
            json!([
                { "id": 3, "context": "ci/test", "status": "failure" },
                { "id": 2, "context": "ci/lint", "status": "success" },
                { "id": 1, "context": "ci/test", "status": "pending" },
            ]),
        ),
    );
    let got = forge(&script).statuses(SHA).unwrap();
    assert_eq!(
        got,
        [
            CheckStatus {
                name: "ci/lint".into(),
                state: CheckState::Success
            },
            CheckStatus {
                name: "ci/test".into(),
                state: CheckState::Failure
            },
        ]
    );
}

// [#9-AC11]
#[test]
fn an_unknown_status_state_reads_as_error() {
    let script = Arc::new(ScriptedTransport::new());
    script.expect(
        Method::Get,
        &format!("/api/v1/repos/o/r/commits/{SHA}/statuses"),
        Reply::json(
            200,
            json!([
                { "id": 2, "context": "ci/new", "status": "some_future_state" },
                { "id": 1, "context": "ci/test", "status": "success" },
            ]),
        ),
    );
    let got = forge(&script).statuses(SHA).unwrap();
    assert_eq!(
        got,
        [
            CheckStatus {
                name: "ci/new".into(),
                state: CheckState::Error
            },
            CheckStatus {
                name: "ci/test".into(),
                state: CheckState::Success
            },
        ]
    );
}

#[test]
fn labels_ensure_compares_and_sends_normalized_colors() {
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/labels",
            Reply::json(
                200,
                json!([{ "id": 1, "name": "bug", "color": "d93f0b", "description": "B" }]),
            ),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/labels",
            Reply::json(200, json!([])),
        )
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/labels",
            Reply::json(201, json!({})),
        );
    let f = forge(&script);
    // Built by hand, not through `LabelSpec::new`: the color is raw.
    let spec = LabelSpec {
        name: "bug".into(),
        color: "#D93F0B".into(),
        description: "B".into(),
    };
    assert!(
        f.labels_ensure(std::slice::from_ref(&spec))
            .unwrap()
            .is_unchanged()
    );
    assert_eq!(f.labels_ensure(&[spec]).unwrap().created, ["bug"]);
    assert_eq!(
        sent_json(&script, 2),
        json!({ "name": "bug", "color": "#d93f0b", "description": "B" })
    );
    script.assert_done();
}

#[test]
fn milestone_by_title_and_edit() {
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/milestones",
            Reply::json(
                200,
                json!([
                    { "id": 1, "title": "M0", "description": "", "state": "closed" },
                    { "id": 2, "title": "M1", "description": "settings", "state": "open" },
                ]),
            ),
        )
        .expect(
            Method::Patch,
            "/api/v1/repos/o/r/milestones/2",
            Reply::json(200, json!({})),
        );
    let f = forge(&script);
    let m = f.milestone_get(&MilestoneRef::Title("M1".into())).unwrap();
    assert_eq!(
        m,
        Milestone {
            number: 2,
            title: "M1".into(),
            description: "settings".into(),
            state: IssueState::Open
        }
    );
    f.milestone_edit(&MilestoneRef::Number(2), "new").unwrap();
    assert_eq!(sent_json(&script, 1), json!({ "description": "new" }));
    script.assert_done();
}

#[test]
fn unauthorized_token_maps_to_unauthorized() {
    let script = Arc::new(ScriptedTransport::new());
    script.expect(
        Method::Get,
        "/api/v1/user",
        Reply::json(401, json!({ "message": "token is required" })),
    );
    let err = forge(&script).whoami().unwrap_err();
    assert!(matches!(err, ForgeError::Unauthorized { .. }), "{err:?}");
}

/// `GET /collaborators/{login}/permission` as Gitea 28 answers it.
fn permission_json(login: &str, permission: &str) -> Value {
    json!({ "permission": permission, "role_name": permission, "user": user(login) })
}

const PERMISSION: &str = "/api/v1/repos/o/r/collaborators/agent/permission";

#[test]
fn permission_reads_each_level_and_owner_as_admin() {
    for (text, want) in [
        ("none", Permission::None),
        ("read", Permission::Read),
        ("write", Permission::Write),
        ("admin", Permission::Admin),
        ("owner", Permission::Admin),
    ] {
        let script = Arc::new(ScriptedTransport::new());
        script.expect(
            Method::Get,
            PERMISSION,
            Reply::json(200, permission_json("agent", text)),
        );
        assert_eq!(forge(&script).permission("agent").unwrap(), want, "{text}");
        script.assert_done();
    }
}

#[test]
fn permission_of_an_unknown_account_is_none() {
    let script = Arc::new(ScriptedTransport::new());
    script.expect(
        Method::Get,
        "/api/v1/repos/o/r/collaborators/nobody/permission",
        Reply::json(
            404,
            json!({ "message": "user does not exist [name: nobody]" }),
        ),
    );
    assert_eq!(
        forge(&script).permission("nobody").unwrap(),
        Permission::None
    );
    script.assert_done();
}

#[test]
fn permission_encodes_the_login() {
    let script = Arc::new(ScriptedTransport::new());
    script.expect(
        Method::Get,
        "/api/v1/repos/o/r/collaborators/a%2Fb/permission",
        Reply::json(200, permission_json("a/b", "read")),
    );
    assert_eq!(forge(&script).permission("a/b").unwrap(), Permission::Read);
    script.assert_done();
}

#[test]
fn permission_a_handle_may_not_ask_for_is_forbidden_not_none() {
    let script = Arc::new(ScriptedTransport::new());
    script.expect(
        Method::Get,
        PERMISSION,
        Reply::json(
            403,
            json!({ "message": "Only admins can query all permissions, repo admins can query all repo permissions, collaborators can query only their own" }),
        ),
    );
    let err = forge(&script).permission("agent").unwrap_err();
    assert!(matches!(err, ForgeError::Forbidden { .. }), "{err:?}");
    script.assert_done();
}

#[test]
fn permission_after_server_errors_is_an_error_not_a_guess() {
    let script = Arc::new(ScriptedTransport::new());
    // The first attempt and three retries.
    for _ in 0..4 {
        script.expect(Method::Get, PERMISSION, Reply::status(500));
    }
    let err = forge(&script).permission("agent").unwrap_err();
    assert!(
        matches!(err, ForgeError::Server { status: 500, .. }),
        "{err:?}"
    );
    script.assert_done();
}

#[test]
fn an_unknown_permission_is_a_decode_error() {
    let script = Arc::new(ScriptedTransport::new());
    script.expect(
        Method::Get,
        PERMISSION,
        Reply::json(200, permission_json("agent", "superuser")),
    );
    let err = forge(&script).permission("agent").unwrap_err();
    assert!(matches!(err, ForgeError::Decode { .. }), "{err:?}");
}

// Files

#[test]
fn file_get_reads_the_recorded_target_branch_config() {
    let script = recording("file_get");
    let gitea = forge(&script);
    assert_eq!(
        gitea
            .file_get("main", ".devlore/config.yaml")
            .unwrap()
            .as_deref(),
        Some("merge:\n  rules:\n    - branch: main\n      merger: human\n")
    );
    // The branch is one query value: `milestone/v1` is encoded, and its 404
    // is `None`.
    assert_eq!(
        gitea
            .file_get("milestone/v1", ".devlore/config.yaml")
            .unwrap(),
        None
    );
    script.assert_done();
}

#[test]
fn file_get_on_a_directory_or_a_symlink_is_invalid() {
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/contents/docs?ref=main",
            Reply::json(200, json!([{ "type": "file", "name": "a.md" }])),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/contents/link?ref=main",
            Reply::json(200, json!({ "type": "symlink", "target": "docs/a.md" })),
        );
    let gitea = forge(&script);
    for path in ["docs", "link"] {
        assert!(matches!(
            gitea.file_get("main", path),
            Err(ForgeError::Invalid { .. })
        ));
    }
    assert!(matches!(
        gitea.file_get("main", "/abs"),
        Err(ForgeError::Invalid { .. })
    ));
    script.assert_done();
}

// Issue #13: repository settings, branches, file writes and protection.

#[test]
fn repo_info_reads_the_dependency_setting() {
    let script = Arc::new(ScriptedTransport::new());
    script.expect(
        Method::Get,
        "/api/v1/repos/o/r",
        Reply::json(
            200,
            json!({ "default_branch": "main", "has_issues": true,
                    "internal_tracker": { "enable_issue_dependencies": false } }),
        ),
    );
    let info = forge(&script).repo_info().unwrap();
    assert_eq!(info.default_branch, "main");
    assert_eq!(info.issue_dependencies, Some(false));
    script.assert_done();
}

#[test]
fn branch_get_of_a_missing_branch_is_none_and_create_posts_from_the_base() {
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/branches/milestone%2Fv1",
            Reply::json(404, json!({ "message": "not found" })),
        )
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/branches",
            Reply::json(
                201,
                json!({ "name": "milestone/v1", "commit": { "id": SHA } }),
            ),
        );
    let f = forge(&script);
    assert_eq!(f.branch_get("milestone/v1").unwrap(), None);
    let made = f
        .branch_create("milestone/v1", &BranchStart::From("main".into()))
        .unwrap();
    assert_eq!(made.sha, SHA);
    let sent = sent_json(&script, 1);
    assert_eq!(
        sent,
        json!({ "new_branch_name": "milestone/v1", "old_ref_name": "main" })
    );
    script.assert_done();
}

#[test]
fn an_orphan_branch_is_unsupported_without_a_request() {
    let script = Arc::new(ScriptedTransport::new());
    let err = forge(&script)
        .branch_create(
            "devlore-assets",
            &BranchStart::Orphan {
                files: vec![("README.md".into(), b"x".to_vec())],
                message: "m".into(),
            },
        )
        .unwrap_err();
    assert!(matches!(err, ForgeError::Unsupported { .. }), "{err:?}");
    assert!(script.requests().is_empty());
}

#[test]
fn file_put_creates_with_post_and_replaces_with_put_and_the_blob_sha() {
    let script = Arc::new(ScriptedTransport::new());
    let written = json!({ "content": { "sha": "b2" }, "commit": { "sha": SHA } });
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/contents/issues/4/a.png?ref=devlore-assets",
            Reply::json(404, json!({ "message": "not found" })),
        )
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/contents/issues/4/a.png",
            Reply::json(201, written.clone()),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/contents/issues/4/a.png?ref=devlore-assets",
            Reply::json(200, json!({ "type": "file", "sha": "b1" })),
        )
        .expect(
            Method::Put,
            "/api/v1/repos/o/r/contents/issues/4/a.png",
            Reply::json(200, written),
        );
    let f = forge(&script);
    let url = f
        .file_put("devlore-assets", "issues/4/a.png", b"png", "add")
        .unwrap();
    assert_eq!(
        url.url,
        "http://gitea.test/o/r/raw/branch/devlore-assets/issues/4/a.png"
    );
    assert_eq!(url.commit, SHA);
    let sent = sent_json(&script, 1);
    assert_eq!(sent["branch"], "devlore-assets");
    assert_eq!(sent["content"], "cG5n");
    assert!(sent.get("sha").is_none());
    f.file_put("devlore-assets", "issues/4/a.png", b"png", "again")
        .unwrap();
    assert_eq!(sent_json(&script, 3)["sha"], "b1");
    script.assert_done();
}

/// A protection rule as Gitea 28.4.0 returns it (recorded live).
fn protection_json() -> Value {
    json!({
        "branch_name": "", "rule_name": "main", "priority": 1,
        "enable_push": false, "enable_push_whitelist": false, "push_whitelist_usernames": [],
        "push_whitelist_teams": [], "enable_force_push": false,
        "enable_merge_whitelist": true, "merge_whitelist_usernames": ["david", "agent"],
        "merge_whitelist_teams": [], "enable_bypass_allowlist": false,
        "bypass_allowlist_usernames": [], "bypass_allowlist_teams": [],
        "required_approvals": 0, "enable_approvals_whitelist": false,
        "approvals_whitelist_username": [], "approvals_whitelist_teams": [],
        "block_on_rejected_reviews": false, "dismiss_stale_approvals": false,
        "status_check_contexts": null
    })
}

#[test]
fn protection_get_maps_whitelists_and_a_missing_rule_is_none() {
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/branch_protections/main",
            Reply::json(200, protection_json()),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/branch_protections/milestone%2F%2A",
            Reply::json(404, json!({ "message": "not found" })),
        );
    let f = forge(&script);
    let p = f.protection_get("main").unwrap().unwrap();
    assert_eq!(p.push, Allow::no_one());
    assert_eq!(p.merge, Allow::only(["david", "agent"]));
    assert_eq!(p.approvers, Allow::Anyone);
    assert!(!p.allow_force_push && !p.allow_deletion);
    assert_eq!(f.protection_get("milestone/*").unwrap(), None);
    script.assert_done();
}

#[test]
fn protection_apply_creates_a_missing_rule_and_patches_an_existing_one() {
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/branch_protections?limit=50",
            Reply::json(200, json!([])),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/branch_protections/main",
            Reply::json(404, json!({ "message": "not found" })),
        )
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/branch_protections",
            Reply::json(201, protection_json()),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/branch_protections?limit=50",
            Reply::json(
                200,
                json!([{ "rule_name": "main" }, { "rule_name": "milestone/*" }]),
            ),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/branch_protections/milestone%2F%2A",
            Reply::json(200, protection_json()),
        )
        .expect(
            Method::Patch,
            "/api/v1/repos/o/r/branch_protections/milestone%2F%2A",
            Reply::json(200, protection_json()),
        );
    let mut main = BranchProtection::none("main");
    main.push = Allow::no_one();
    main.merge = Allow::only(["david"]);
    main.approvers = Allow::only(["david"]);
    main.required_approvals = 1;
    main.allow_force_push = false;
    let mut milestone = BranchProtection::none("milestone/*");
    milestone.push = Allow::only(["agent", "david"]);
    milestone.merge = Allow::only(["agent", "david"]);
    forge(&script).protection_apply(&[main, milestone]).unwrap();
    let created = sent_json(&script, 2);
    assert_eq!(created["rule_name"], "main");
    assert_eq!(created["enable_push"], false);
    assert_eq!(created["enable_merge_whitelist"], true);
    assert_eq!(created["merge_whitelist_usernames"], json!(["david"]));
    assert_eq!(created["enable_approvals_whitelist"], true);
    assert_eq!(created["required_approvals"], 1);
    let patched = sent_json(&script, 5);
    assert!(patched.get("rule_name").is_none());
    assert_eq!(patched["enable_push_whitelist"], true);
    assert_eq!(
        patched["push_whitelist_usernames"],
        json!(["agent", "david"])
    );
    assert_eq!(patched["enable_approvals_whitelist"], false);
    script.assert_done();
}

#[test]
fn protection_apply_refuses_when_another_rule_matches_the_same_branches() {
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/branch_protections?limit=50",
            Reply::json(
                200,
                json!([{ "rule_name": "ma*" }, { "rule_name": "release" }]),
            ),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/branch_protections?limit=50",
            Reply::json(200, json!([{ "rule_name": "ma*" }])),
        );
    let f = forge(&script);
    assert_eq!(f.protection_overlaps("main").unwrap(), ["ma*"]);
    let err = f
        .protection_apply(&[BranchProtection::none("main")])
        .unwrap_err();
    assert!(matches!(err, ForgeError::Conflict { .. }), "{err:?}");
    // Nothing was written.
    assert!(script.requests().iter().all(|r| r.method == Method::Get));
    script.assert_done();
}

// Milestones, PR lists, comparisons and branch merges (issue #14)

#[test]
fn milestone_list_reads_every_state_in_id_order() {
    let script = Arc::new(ScriptedTransport::new());
    script.expect(
        Method::Get,
        "/api/v1/repos/o/r/milestones?state=all&limit=50",
        Reply::json(
            200,
            json!([
                { "id": 4, "title": "v2", "description": "", "state": "open" },
                { "id": 2, "title": "v1 editor", "description": null, "state": "closed" }
            ]),
        ),
    );
    let all = forge(&script).milestone_list().unwrap();
    assert_eq!(
        all.iter()
            .map(|m| (m.number, m.title.as_str()))
            .collect::<Vec<_>>(),
        [(2, "v1 editor"), (4, "v2")]
    );
    script.assert_done();
}

fn pr_on(n: u64, head: &str, base: &str, sha: &str, state: &str) -> Value {
    let mut v = pr(n, sha, true);
    v["head"]["ref"] = json!(head);
    v["head"]["repo"] = json!({ "id": 1, "full_name": "o/r" });
    v["base"]["ref"] = json!(base);
    v["base"]["repo"] = json!({ "id": 1, "full_name": "o/r" });
    v["state"] = json!(state);
    v
}

/// [`pr_on`], from a fork's branch.
fn fork_pr_on(n: u64, head: &str, base: &str, sha: &str) -> Value {
    let mut v = pr_on(n, head, base, sha, "open");
    v["head"]["repo"] = json!({ "id": 9, "full_name": "mallory/r" });
    v
}

#[test]
fn pr_list_matches_head_and_base_itself() {
    let script = Arc::new(ScriptedTransport::new());
    script.expect(
        Method::Get,
        "/api/v1/repos/o/r/pulls?state=all&limit=50",
        Reply::json(
            200,
            json!([
                pr_on(7, "milestone/v1", "main", "abc", "open"),
                pr_on(5, "milestone/v1", "main", "abc", "closed"),
                pr_on(6, "task/1-x", "main", "abc", "open"),
                // A fork's branch of the same name is never the milestone PR.
                fork_pr_on(8, "milestone/v1", "main", "evil"),
            ]),
        ),
    );
    let got = forge(&script)
        .pr_list(&PrQuery {
            head: Some("milestone/v1".into()),
            base: Some("main".into()),
            open_only: false,
        })
        .unwrap();
    assert_eq!(got.iter().map(|p| p.number).collect::<Vec<_>>(), [5, 7]);
    script.assert_done();
}

#[test]
fn pr_files_lists_each_file_once_sorted() {
    let script = Arc::new(ScriptedTransport::new());
    script.expect(
        Method::Get,
        "/api/v1/repos/o/r/pulls/3/files?limit=50",
        Reply::json(
            200,
            json!([{ "filename": "b.ts", "status": "modified" }, { "filename": "a.ts" }]),
        ),
    );
    assert_eq!(forge(&script).pr_files(3).unwrap(), ["a.ts", "b.ts"]);
    script.assert_done();
}

fn compare_json(commits: Value) -> Value {
    let total = commits.as_array().map_or(0, Vec::len);
    json!({ "total_commits": total, "commits": commits })
}

#[test]
fn compare_counts_commits_and_collects_their_files() {
    let script = Arc::new(ScriptedTransport::new());
    script.expect(
        Method::Get,
        "/api/v1/repos/o/r/compare/milestone/v1...main",
        Reply::json(
            200,
            compare_json(json!([
                { "sha": "a", "files": [{ "filename": "README.md" }] },
                { "sha": "b", "files": [{ "filename": "app/export.ts" }, { "filename": "README.md" }] },
                { "sha": "c", "files": null },
            ])),
        ),
    );
    let cmp = forge(&script).compare("milestone/v1", "main").unwrap();
    assert_eq!(cmp.ahead_by, 3);
    assert_eq!(cmp.files, ["README.md", "app/export.ts"]);
    // Commit c came without its files: the list may be short.
    assert!(cmp.truncated);
    script.assert_done();
}

#[test]
fn compare_is_truncated_when_gitea_lists_fewer_commits_than_it_counts() {
    let script = Arc::new(ScriptedTransport::new());
    let complete = json!({
        "total_commits": 1,
        "commits": [{ "sha": "a", "files": [{ "filename": "README.md" }] }],
    });
    let short = json!({
        "total_commits": 2,
        "commits": [{ "sha": "a", "files": [{ "filename": "README.md" }] }],
    });
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/compare/milestone/v1...main",
            Reply::json(200, complete),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/compare/milestone/v1...main",
            Reply::json(200, short),
        );
    let f = forge(&script);
    assert!(!f.compare("milestone/v1", "main").unwrap().truncated);
    let cmp = f.compare("milestone/v1", "main").unwrap();
    assert!(cmp.truncated);
    assert_eq!(cmp.files, ["README.md"]);
    script.assert_done();
}

#[test]
fn pr_list_keeps_this_repos_prs_after_a_rename() {
    let script = Arc::new(ScriptedTransport::new());
    // The handle still says `o/r`; the forge now calls it `o/renamed`.
    let mut renamed = pr_on(7, "milestone/v1", "main", "abc", "open");
    renamed["head"]["repo"] = json!({ "id": 1, "full_name": "o/renamed" });
    renamed["base"]["repo"] = json!({ "id": 1, "full_name": "o/renamed" });
    script.expect(
        Method::Get,
        "/api/v1/repos/o/r/pulls?state=open&limit=50",
        Reply::json(
            200,
            json!([renamed, fork_pr_on(8, "milestone/v1", "main", "evil")]),
        ),
    );
    let got = forge(&script)
        .pr_list(&PrQuery {
            head: Some("milestone/v1".into()),
            base: Some("main".into()),
            open_only: true,
        })
        .unwrap();
    assert_eq!(got.iter().map(|p| p.number).collect::<Vec<_>>(), [7]);
    script.assert_done();
}

#[test]
fn branch_merge_with_nothing_to_merge_writes_nothing() {
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/branches/main",
            Reply::json(200, json!({ "name": "main", "commit": { "id": "abc" } })),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/compare/milestone/v1...abc",
            Reply::json(200, compare_json(json!([]))),
        );
    assert_eq!(
        forge(&script)
            .branch_merge("milestone/v1", "main", "abc", "Merge main")
            .unwrap(),
        BranchMerge::UpToDate
    );
    script.assert_done();
}

#[test]
fn branch_merge_opens_a_sync_pr_and_merges_it_at_the_expected_head() {
    let script = Arc::new(ScriptedTransport::new());
    let mut merged = pr_on(9, "main", "milestone/v1", "abc", "closed");
    merged["merged"] = json!(true);
    merged["merge_commit_sha"] = json!("fff");
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/branches/main",
            Reply::json(200, json!({ "name": "main", "commit": { "id": "abc" } })),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/compare/milestone/v1...abc",
            Reply::json(200, compare_json(json!([{ "sha": "abc", "files": [] }]))),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls?state=open&limit=50",
            Reply::json(
                200,
                json!([pr_on(6, "task/1-x", "milestone/v1", "x", "open")]),
            ),
        )
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/pulls",
            Reply::json(201, pr_on(9, "main", "milestone/v1", "abc", "open")),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/9",
            Reply::json(200, pr_on(9, "main", "milestone/v1", "abc", "open")),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/9",
            Reply::json(200, pr_on(9, "main", "milestone/v1", "abc", "open")),
        )
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/pulls/9/merge",
            Reply::status(200),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/9",
            Reply::json(200, merged),
        );
    let result = forge(&script)
        .branch_merge(
            "milestone/v1",
            "main",
            "abc",
            "Merge main into milestone/v1",
        )
        .unwrap();
    assert_eq!(result, BranchMerge::Merged { sha: "fff".into() });
    assert_eq!(
        sent_json(&script, 3),
        json!({
            "title": "Merge main into milestone/v1", "body": "Merge main into milestone/v1",
            "head": "main", "base": "milestone/v1",
        })
    );
    assert_eq!(
        sent_json(&script, 6),
        json!({ "Do": "merge", "head_commit_id": "abc", "delete_branch_after_merge": false })
    );
    script.assert_done();
}

#[test]
fn branch_merge_reuses_an_open_sync_pr_and_reports_its_conflict() {
    let script = Arc::new(ScriptedTransport::new());
    let mut conflicted = pr_on(9, "main", "milestone/v1", "abc", "open");
    conflicted["mergeable"] = json!(false);
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/branches/main",
            Reply::json(200, json!({ "name": "main", "commit": { "id": "abc" } })),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/compare/milestone/v1...abc",
            Reply::json(200, compare_json(json!([{ "sha": "abc" }]))),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls?state=open&limit=50",
            Reply::json(
                200,
                json!([pr_on(9, "main", "milestone/v1", "abc", "open")]),
            ),
        );
    // `pr_get` polls a PR that reads unmergeable, then gives up.
    for _ in 0..6 {
        script.expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/9",
            Reply::json(200, conflicted.clone()),
        );
    }
    assert_eq!(
        forge(&script)
            .branch_merge("milestone/v1", "main", "abc", "Merge main")
            .unwrap(),
        BranchMerge::Conflict
    );
    // Nothing was created or merged: the sync PR stays open.
    assert!(script.requests().iter().all(|r| r.method == Method::Get));
    script.assert_done();
}

#[test]
fn branch_merge_whose_head_moved_merges_nothing() {
    let script = Arc::new(ScriptedTransport::new());
    script.expect(
        Method::Get,
        "/api/v1/repos/o/r/branches/main",
        Reply::json(200, json!({ "name": "main", "commit": { "id": "new" } })),
    );
    let err = forge(&script)
        .branch_merge("milestone/v1", "main", "abc", "Merge main")
        .unwrap_err();
    assert_eq!(
        err,
        ForgeError::HeadMoved {
            expected: "abc".into(),
            actual: "new".into()
        }
    );
    script.assert_done();
}

#[test]
fn branch_merge_whose_sync_pr_head_moved_merges_nothing() {
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/branches/main",
            Reply::json(200, json!({ "name": "main", "commit": { "id": "abc" } })),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/compare/milestone/v1...abc",
            Reply::json(200, compare_json(json!([{ "sha": "abc" }]))),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls?state=open&limit=50",
            Reply::json(
                200,
                json!([pr_on(9, "main", "milestone/v1", "new", "open")]),
            ),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/9",
            Reply::json(200, pr_on(9, "main", "milestone/v1", "new", "open")),
        );
    let err = forge(&script)
        .branch_merge("milestone/v1", "main", "abc", "Merge main")
        .unwrap_err();
    assert!(matches!(err, ForgeError::HeadMoved { .. }), "{err:?}");
    script.assert_done();
}

#[test]
fn a_fork_pr_from_a_branch_named_main_is_never_the_sync_pr() {
    let script = Arc::new(ScriptedTransport::new());
    let mut merged = pr_on(10, "main", "milestone/v1", "abc", "closed");
    merged["merged"] = json!(true);
    merged["merge_commit_sha"] = json!("fff");
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/branches/main",
            Reply::json(200, json!({ "name": "main", "commit": { "id": "abc" } })),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/compare/milestone/v1...abc",
            Reply::json(200, compare_json(json!([{ "sha": "abc" }]))),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls?state=open&limit=50",
            Reply::json(200, json!([fork_pr_on(9, "main", "milestone/v1", "evil")])),
        )
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/pulls",
            Reply::json(201, pr_on(10, "main", "milestone/v1", "abc", "open")),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/10",
            Reply::json(200, pr_on(10, "main", "milestone/v1", "abc", "open")),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/10",
            Reply::json(200, pr_on(10, "main", "milestone/v1", "abc", "open")),
        )
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/pulls/10/merge",
            Reply::status(200),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/10",
            Reply::json(200, merged),
        );
    assert_eq!(
        forge(&script)
            .branch_merge("milestone/v1", "main", "abc", "Merge main")
            .unwrap(),
        BranchMerge::Merged { sha: "fff".into() }
    );
    script.assert_done();
}

// [#15-AC6]
#[test]
fn file_create_posts_only_and_a_taken_path_is_none_with_an_encoded_link() {
    let script = Arc::new(ScriptedTransport::new());
    let written = json!({ "content": { "sha": "b2" }, "commit": { "sha": SHA } });
    script
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/contents/issues/4/qa/a%20b.png",
            Reply::json(201, written),
        )
        .expect(
            Method::Post,
            "/api/v1/repos/o/r/contents/issues/4/qa/a%20b.png",
            Reply::json(422, json!({ "message": "repository file already exists" })),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/contents/issues/4/qa/a%20b.png?ref=devlore-assets",
            Reply::json(200, json!({ "type": "file", "sha": "b2" })),
        );
    let f = forge(&script);
    let url = f
        .file_create("devlore-assets", "issues/4/qa/a b.png", &[0xff, 0], "add")
        .unwrap()
        .unwrap();
    assert_eq!(
        url.url,
        "http://gitea.test/o/r/raw/branch/devlore-assets/issues/4/qa/a%20b.png"
    );
    assert_eq!(sent_json(&script, 0)["content"], "/wA=");
    // Someone else's file there: never replaced (no PUT).
    assert_eq!(
        f.file_create("devlore-assets", "issues/4/qa/a b.png", b"x", "again")
            .unwrap(),
        None
    );
    script.assert_done();
}

#[test]
fn file_bytes_reads_the_raw_endpoint() {
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/raw/issues/4/qa/a.png?ref=devlore-assets",
            Reply::text(200, "\u{1}png"),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/raw/issues/4/qa/b.png?ref=devlore-assets",
            Reply::json(404, json!({ "message": "not found" })),
        );
    let f = forge(&script);
    assert_eq!(
        f.file_bytes("devlore-assets", "issues/4/qa/a.png").unwrap(),
        Some(b"\x01png".to_vec())
    );
    assert_eq!(
        f.file_bytes("devlore-assets", "issues/4/qa/b.png").unwrap(),
        None
    );
    script.assert_done();
}
