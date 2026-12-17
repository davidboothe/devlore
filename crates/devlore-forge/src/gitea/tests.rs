//! `GiteaForge` against recorded and scripted HTTP. Recordings live in
//! `tests/fixtures/gitea/` (real Gitea 28.4.0 responses, host and repo
//! renamed to `gitea.test` and `o/r`).

use std::sync::Arc;

use serde_json::{Value, json};

use super::*;
use crate::comment::ActorHeader;
use crate::http::{Reply, RetryPolicy, ScriptedTransport, Token};
use crate::types::NewInlineComment;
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
fn issue_labels_replaces_the_set_by_id() {
    let script = Arc::new(ScriptedTransport::new());
    let mut current = issue(7, "");
    current["labels"] = json!([{ "id": 4, "name": "a" }, { "id": 5, "name": "b" }]);
    script
        .expect(Method::Get, "/api/v1/repos/o/r/issues/7", Reply::json(200, current))
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/labels",
            Reply::json(200, json!([{ "id": 4, "name": "a" }, { "id": 5, "name": "b" }, { "id": 6, "name": "c" }])),
        )
        .expect(Method::Put, "/api/v1/repos/o/r/issues/7/labels", Reply::json(200, json!([])));
    forge(&script).issue_labels(7, &["c"], &["a"]).unwrap();
    assert_eq!(sent_json(&script, 2), json!({ "labels": [5, 6] }));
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
            Reply::json(200, issue(12, "Parent spec.\n")),
        )
        .expect(
            Method::Patch,
            "/api/v1/repos/o/r/issues/12",
            Reply::json(201, issue(12, "Parent spec.\n\n- [ ] #13")),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/issues/12",
            Reply::json(200, issue(12, "Parent spec.\n\n- [ ] #13")),
        )
        .expect(
            Method::Patch,
            "/api/v1/repos/o/r/issues/12",
            Reply::json(201, issue(12, "Parent spec.\n\n- [ ] #13\n- [ ] #14")),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/issues/12",
            Reply::json(200, issue(12, "Parent spec.\n\n- [ ] #13\n- [ ] #14")),
        );
    let f = forge(&script);
    f.add_child(12, 13).unwrap();
    f.add_child(12, 14).unwrap();
    assert_eq!(f.children(12).unwrap(), [13, 14]);
    assert_eq!(
        sent_json(&script, 1),
        json!({ "body": "Parent spec.\n\n- [ ] #13" })
    );
    assert_eq!(
        sent_json(&script, 3),
        json!({ "body": "Parent spec.\n\n- [ ] #13\n- [ ] #14" })
    );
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
        sent_json(&script, 1),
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

// [#9-AC3]
#[test]
fn review_reply_after_lost_response_returns_the_stored_reply() {
    let reply = event_comment();
    let rendered = reply.render();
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
            Reply::json(200, json!([review_comment_json(8, 4, "x")])),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3",
            Reply::json(200, pr(3, SHA, true)),
        )
        // Gitea stores the reply review, but the response is lost.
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
                json!([
                    review_json(1, "COMMENT", "note", 1),
                    review_json(2, "COMMENT", "", 1),
                ]),
            ),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews/1/comments",
            Reply::json(200, json!([review_comment_json(8, 4, "x")])),
        )
        .expect(
            Method::Get,
            "/api/v1/repos/o/r/pulls/3/reviews/2/comments",
            Reply::json(200, json!([review_comment_json(9, 4, &rendered)])),
        );
    let got = forge(&script).review_reply(3, 8, &reply).unwrap();
    assert_eq!(got.id, 9);
    assert_eq!(got.body, rendered);
    script.assert_done();
    let posts = script
        .requests()
        .iter()
        .filter(|r| r.method == Method::Post)
        .count();
    assert_eq!(posts, 1, "the reply is not posted twice");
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
