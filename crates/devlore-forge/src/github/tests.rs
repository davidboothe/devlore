//! Recorded-HTTP unit tests for the GitHub backend: the ETag cache (AC14),
//! global id lookup and caching (AC6, AC7), `COMMENT` reviews (AC10),
//! merge head checks (AC9), rate limits and the request shapes the live
//! suite can't see. Recordings are in `tests/fixtures/github/`.

use std::sync::Arc;
use std::time::Duration;

use devlore_core::event::{Event, EventKind};
use serde_json::{Value, json};

use super::*;
use crate::comment::ActorHeader;
use crate::http::{Reply, RetryPolicy, ScriptedTransport, SleepLog, Token};
use crate::types::{BranchProtection, BranchStart};
use crate::types::{CheckState, NewInlineComment, ReviewState};

const TOKEN: &str = "ghp_RecordedTestTokenDoNotLeak0123456789";
const OTHER_TOKEN: &str = "ghp_AnotherAccountsTokenAbcdefghij0123";
const REPO: &str = "/repos/octo/devlore-scratch";

fn fixture(name: &str) -> Arc<ScriptedTransport> {
    let path = format!(
        "{}/tests/fixtures/github/{name}",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    Arc::new(ScriptedTransport::from_recording(&text).unwrap())
}

fn forge_with(script: &Arc<ScriptedTransport>, token: &str) -> (GitHubForge, SleepLog) {
    let (policy, sleeps) = RetryPolicy::recording();
    let http = HttpClient::new(script.clone(), API_URL)
        .with_token("Bearer", Token::new(token))
        .with_policy(policy);
    (GitHubForge::new(http, "octo", "devlore-scratch"), sleeps)
}

fn forge(script: &Arc<ScriptedTransport>) -> (GitHubForge, SleepLog) {
    forge_with(script, TOKEN)
}

fn scripted() -> Arc<ScriptedTransport> {
    Arc::new(ScriptedTransport::new())
}

fn body_json(request: &Request) -> Value {
    serde_json::from_slice(request.body.as_deref().expect("a body")).expect("a JSON body")
}

fn issue_json(id: u64, number: u64) -> Value {
    json!({
        "id": id, "number": number, "title": format!("Issue {number}"), "body": "",
        "state": "open", "labels": [], "milestone": null, "user": {"login": "devlore-bot"},
        "repository_url": "https://api.github.com/repos/octo/devlore-scratch"
    })
}

fn waits(log: &SleepLog) -> Vec<Duration> {
    log.lock().unwrap().clone()
}

fn review_event() -> NewComment {
    NewComment::event(
        Event {
            id: crate::comment::new_event_id(),
            kind: EventKind::Review,
            fields: serde_json::Map::new(),
            body: "Two findings.".into(),
        },
        ActorHeader::new(
            "reviewer",
            Some("codex"),
            "Review round 1: changes requested",
        ),
    )
}

// Headers

#[test]
fn requests_carry_bearer_token_accept_and_api_version() {
    let script = fixture("whoami_etag.json");
    let (gh, _) = forge(&script);
    assert_eq!(gh.whoami().unwrap().login, "devlore-bot");
    let sent = &script.requests()[0];
    assert_eq!(sent.url, "https://api.github.com/user");
    let auth = sent.auth.as_ref().unwrap();
    assert_eq!(auth.scheme, "Bearer");
    assert_eq!(auth.token.expose(), TOKEN);
    assert_eq!(sent.header_value("Accept"), Some(ACCEPT));
    assert_eq!(sent.header_value("X-GitHub-Api-Version"), Some(API_VERSION));
    assert_eq!(sent.header_value("If-None-Match"), None);
    assert!(!format!("{gh:?}").contains(TOKEN));
}

#[test]
fn capabilities_are_comment_reviews_and_native_sub_issues() {
    let (gh, _) = forge(&scripted());
    assert_eq!(
        gh.capabilities(),
        Capabilities {
            native_review_state: false,
            native_sub_issues: true,
        }
    );
}

// ETags (AC14)

// [#9-AC14]
#[test]
fn etag_304_returns_the_cached_body_and_sends_if_none_match() {
    let script = fixture("etag_issue_then_304.json");
    let (gh, _) = forge(&script);
    let first = gh.issue_get(7).unwrap();
    let second = gh.issue_get(7).unwrap();
    assert_eq!(first.body, "The body GitHub sent with the ETag.");
    assert_eq!(second, first);
    assert_eq!(second.labels, ["devlore/stage:spec"]);
    assert_eq!(second.milestone.as_ref().unwrap().number, 3);
    script.assert_done();
    let sent = script.requests();
    assert_eq!(sent.len(), 2);
    assert_eq!(sent[0].header_value("If-None-Match"), None);
    assert_eq!(
        sent[1].header_value("If-None-Match"),
        Some("W/\"6f1c0e5a2b9d4c7e8f0a1b2c3d4e5f60\"")
    );
}

// [#9-AC14]
#[test]
fn etag_cache_on_disk_survives_a_new_process() {
    let dir = tempfile::tempdir().unwrap();
    let cache = dir.path().join("github-etags");

    let first = fixture("whoami_etag.json");
    let (gh, _) = forge(&first);
    let gh = gh.with_etag_cache_dir(cache.clone());
    assert_eq!(gh.whoami().unwrap().login, "devlore-bot");
    first.assert_done();
    drop(gh);

    // A new process: a fresh handle with an empty memory cache.
    let second = fixture("whoami_304.json");
    let (gh, _) = forge(&second);
    let gh = gh.with_etag_cache_dir(cache);
    assert_eq!(gh.whoami().unwrap().login, "devlore-bot");
    second.assert_done();
    assert_eq!(
        second.requests()[0].header_value("If-None-Match"),
        Some("\"a1b2c3d4e5f6\"")
    );
}

// [#9-AC14]
#[test]
fn etag_cache_files_never_hold_the_token() {
    let dir = tempfile::tempdir().unwrap();
    let script = fixture("whoami_etag.json");
    let (gh, _) = forge(&script);
    let gh = gh.with_etag_cache_dir(dir.path().to_path_buf());
    gh.whoami().unwrap();

    let files: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    assert_eq!(files.len(), 1, "{files:?}");
    let name = files[0].file_name().unwrap().to_string_lossy().into_owned();
    let contents = std::fs::read_to_string(&files[0]).unwrap();
    let hash = Token::new(TOKEN).sha256_hex();
    for text in [&name, &contents] {
        assert!(!text.contains(TOKEN), "token in {text}");
        assert!(!text.contains(&TOKEN[4..20]), "part of the token in {text}");
        assert!(!text.contains(&hash), "token hash in {text}");
    }
    assert!(contents.contains("a1b2c3d4e5f6"), "{contents}");
    assert!(name.ends_with(".json") && name.len() == 64 + 5, "{name}");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&files[0]).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "cache file readable by others: {mode:o}");
    }
}

// [#9-AC14]
#[test]
fn etag_cache_is_per_token() {
    let dir = tempfile::tempdir().unwrap();
    let first = fixture("whoami_etag.json");
    let (gh, _) = forge(&first);
    gh.with_etag_cache_dir(dir.path().to_path_buf())
        .whoami()
        .unwrap();

    let second = scripted();
    second.expect(
        Method::Get,
        "/user",
        Reply::json(200, json!({"login": "reviewer-bot"})),
    );
    let (gh, _) = forge_with(&second, OTHER_TOKEN);
    let gh = gh.with_etag_cache_dir(dir.path().to_path_buf());
    assert_eq!(gh.whoami().unwrap().login, "reviewer-bot");
    assert_eq!(second.requests()[0].header_value("If-None-Match"), None);
}

// [#9-AC14]
#[test]
fn a_changed_resource_replaces_the_cached_entry() {
    let script = scripted();
    let path = format!("{REPO}/issues/7");
    let mut v1 = issue_json(2000007, 7);
    v1["body"] = json!("old");
    let mut v2 = issue_json(2000007, 7);
    v2["body"] = json!("new");
    script
        .expect(
            Method::Get,
            &path,
            Reply::json(200, v1).with_header("etag", "\"v1\""),
        )
        .expect(
            Method::Patch,
            &path,
            Reply::json(200, issue_json(2000007, 7)),
        )
        .expect(
            Method::Get,
            &path,
            Reply::json(200, v2).with_header("etag", "\"v2\""),
        )
        .expect(Method::Get, &path, Reply::status(304));
    let (gh, _) = forge(&script);
    assert_eq!(gh.issue_get(7).unwrap().body, "old");
    gh.issue_edit_body(7, "new").unwrap();
    assert_eq!(gh.issue_get(7).unwrap().body, "new");
    assert_eq!(gh.issue_get(7).unwrap().body, "new");
    let sent = script.requests();
    assert_eq!(sent[2].header_value("If-None-Match"), Some("\"v1\""));
    assert_eq!(sent[3].header_value("If-None-Match"), Some("\"v2\""));
    script.assert_done();
}

#[test]
fn paginated_lists_cache_each_page_with_its_link() {
    let script = scripted();
    let page1 = format!("{REPO}/issues/9/comments?per_page=100");
    let page2 = format!("{REPO}/issues/9/comments?per_page=100&page=2");
    let link = format!(
        "<https://api.github.com{page2}>; rel=\"next\", <https://api.github.com{page2}>; rel=\"last\""
    );
    let comment = |id: u64| {
        json!({"id": id, "body": format!("c{id}"), "user": {"login": "devlore-bot"},
               "created_at": "2026-01-02T03:04:05Z", "updated_at": "2026-01-02T03:04:05Z"})
    };
    let page1_comments: Vec<Value> = (1..=100).map(comment).collect();
    script
        .expect(
            Method::Get,
            &page1,
            Reply::json(200, Value::Array(page1_comments))
                .with_header("etag", "\"p1\"")
                .with_header("link", &link),
        )
        .expect(
            Method::Get,
            &page2,
            Reply::json(200, json!([comment(101)])).with_header("etag", "\"p2\""),
        )
        .expect(Method::Get, &page1, Reply::status(304))
        .expect(Method::Get, &page2, Reply::status(304));
    let (gh, _) = forge(&script);
    let first = gh.comments(9).unwrap();
    let second = gh.comments(9).unwrap();
    assert_eq!(first.len(), 101);
    assert_eq!(first.last().unwrap().body, "c101");
    assert_eq!(second, first);
    script.assert_done();
}

#[test]
fn a_next_link_off_the_api_origin_is_not_followed() {
    // A `Link: rel="next"` pointing at another host: the token must not
    // follow it. The list fails instead.
    let script = scripted();
    let page1 = format!("{REPO}/issues/9/comments?per_page=100");
    let comment = json!({"id": 1, "body": "c1", "user": {"login": "devlore-bot"},
        "created_at": "2026-01-02T03:04:05Z", "updated_at": "2026-01-02T03:04:05Z"});
    script.expect(
        Method::Get,
        &page1,
        Reply::json(200, json!([comment])).with_header(
            "link",
            &format!("<https://evil.example.test{REPO}/issues/9/comments?page=2>; rel=\"next\""),
        ),
    );
    let (gh, _) = forge(&script);
    let err = gh.comments(9).unwrap_err();
    assert!(matches!(err, ForgeError::Decode { .. }), "{err:?}");
    assert!(err.to_string().contains("refusing to follow"), "{err}");
    let seen = script.requests();
    assert_eq!(seen.len(), 1, "{seen:?}");
    for request in &seen {
        assert!(
            request.url.starts_with("https://api.github.com/"),
            "a request went to {}",
            request.url
        );
    }
    script.assert_done();
}

// Rate limits

#[test]
fn secondary_rate_limit_with_retry_after_is_retried() {
    let script = scripted();
    script
        .expect(
            Method::Post,
            &format!("{REPO}/issues/3/comments"),
            Reply::json(
                403,
                json!({"message": "You have exceeded a secondary rate limit. Please wait a few minutes before you try again."}),
            )
            .with_header("retry-after", "7"),
        )
        .expect(
            Method::Post,
            &format!("{REPO}/issues/3/comments"),
            Reply::json(
                201,
                json!({"id": 1, "body": "hi", "user": {"login": "devlore-bot"},
                       "created_at": "2026-01-02T03:04:05Z", "updated_at": "2026-01-02T03:04:05Z"}),
            ),
        );
    let (gh, sleeps) = forge(&script);
    let c = gh.comment_create(3, &NewComment::plain("hi")).unwrap();
    assert_eq!(c.id, 1);
    assert_eq!(waits(&sleeps), [Duration::from_secs(7)]);
    script.assert_done();
}

#[test]
fn secondary_rate_limit_without_retry_after_waits_a_minute() {
    let script = scripted();
    script
        .expect(
            Method::Get,
            "/user",
            Reply::json(
                403,
                json!({"message": "You have exceeded a secondary rate limit and have been temporarily blocked from content creation."}),
            ),
        )
        .expect(Method::Get, "/user", Reply::json(200, json!({"login": "devlore-bot"})));
    let (gh, sleeps) = forge(&script);
    assert_eq!(gh.whoami().unwrap().login, "devlore-bot");
    assert_eq!(waits(&sleeps), [Duration::from_secs(60)]);
    script.assert_done();
}

#[test]
fn secondary_rate_limit_that_persists_is_rate_limited() {
    let script = scripted();
    for _ in 0..4 {
        script.expect(
            Method::Get,
            "/user",
            Reply::json(
                403,
                json!({"message": "You have exceeded a secondary rate limit."}),
            ),
        );
    }
    let (gh, sleeps) = forge(&script);
    assert_eq!(
        gh.whoami().unwrap_err(),
        ForgeError::RateLimited {
            retry_after: Some(Duration::from_secs(60))
        }
    );
    assert_eq!(waits(&sleeps).len(), 3);
    script.assert_done();
}

#[test]
fn secondary_limits_and_timeouts_share_one_retry_budget() {
    let script = scripted();
    let secondary = || {
        Reply::json(
            403,
            json!({"message": "You have exceeded a secondary rate limit."}),
        )
    };
    script
        .expect(Method::Get, "/user", Reply::timeout())
        .expect(Method::Get, "/user", secondary())
        .expect(Method::Get, "/user", Reply::timeout())
        .expect(Method::Get, "/user", secondary());
    let (gh, sleeps) = forge(&script);
    assert_eq!(
        gh.whoami().unwrap_err(),
        ForgeError::RateLimited {
            retry_after: Some(Duration::from_secs(60))
        }
    );
    // One attempt plus the policy's 3 retries, whatever failed: not a fresh
    // budget after each secondary limit.
    assert_eq!(script.requests().len(), 4);
    assert_eq!(
        waits(&sleeps),
        [
            Duration::from_secs(1),
            Duration::from_secs(60),
            Duration::from_secs(4)
        ]
    );
    script.assert_done();
}

#[test]
fn a_secondary_limit_429_without_retry_after_waits_a_minute() {
    let script = scripted();
    script
        .expect(
            Method::Get,
            "/user",
            Reply::json(
                429,
                json!({"message": "You have exceeded a secondary rate limit."}),
            ),
        )
        .expect(
            Method::Get,
            "/user",
            Reply::json(200, json!({"login": "devlore-bot"})),
        );
    let (gh, sleeps) = forge(&script);
    assert_eq!(gh.whoami().unwrap().login, "devlore-bot");
    assert_eq!(waits(&sleeps), [Duration::from_secs(60)]);
    script.assert_done();
}

#[test]
fn a_plain_403_is_forbidden_and_not_retried() {
    let script = scripted();
    script.expect(
        Method::Get,
        "/user",
        Reply::json(
            403,
            json!({"message": "Resource not accessible by personal access token"}),
        ),
    );
    let (gh, sleeps) = forge(&script);
    assert!(matches!(
        gh.whoami().unwrap_err(),
        ForgeError::Forbidden { .. }
    ));
    assert!(waits(&sleeps).is_empty());
}

// Issues

#[test]
fn a_pr_number_is_not_an_issue() {
    let script = scripted();
    let mut pr = issue_json(5000005, 5);
    pr["pull_request"] =
        json!({"url": "https://api.github.com/repos/octo/devlore-scratch/pulls/5"});
    script.expect(
        Method::Get,
        &format!("{REPO}/issues/5"),
        Reply::json(200, pr),
    );
    let (gh, _) = forge(&script);
    assert!(matches!(
        gh.issue_get(5).unwrap_err(),
        ForgeError::NotFound { .. }
    ));
}

#[test]
fn issue_create_sends_labels_and_milestone() {
    let script = scripted();
    let mut created = issue_json(2000010, 10);
    created["labels"] = json!([{"name": "b"}, {"name": "a"}]);
    script.expect(
        Method::Post,
        &format!("{REPO}/issues"),
        Reply::json(201, created),
    );
    let (gh, _) = forge(&script);
    let issue = gh
        .issue_create(&NewIssue {
            title: "T".into(),
            body: "B".into(),
            labels: vec!["a".into(), "b".into()],
            milestone: Some(3),
        })
        .unwrap();
    assert_eq!(issue.labels, ["a", "b"]);
    assert_eq!(
        body_json(&script.requests()[0]),
        json!({"title": "T", "body": "B", "labels": ["a", "b"], "milestone": 3})
    );
}

#[test]
fn labels_are_checked_added_and_removed_with_encoded_names() {
    let script = scripted();
    script
        .expect(
            Method::Get,
            &format!("{REPO}/labels/devlore%2Fstage%3Areview"),
            Reply::json(
                200,
                json!({"name": "devlore/stage:review", "color": "fbca04"}),
            ),
        )
        .expect(
            Method::Post,
            &format!("{REPO}/issues/4/labels"),
            Reply::json(200, json!([])),
        )
        .expect(
            Method::Delete,
            &format!("{REPO}/issues/4/labels/devlore%2Fstage%3Aspec"),
            Reply::json(404, json!({"message": "Label does not exist"})),
        );
    let (gh, _) = forge(&script);
    gh.issue_labels(4, &["devlore/stage:review"], &["devlore/stage:spec"])
        .unwrap();
    assert_eq!(
        body_json(&script.requests()[1]),
        json!({"labels": ["devlore/stage:review"]})
    );
    script.assert_done();
}

#[test]
fn adding_a_missing_label_fails_instead_of_creating_it() {
    let script = scripted();
    script.expect(
        Method::Get,
        &format!("{REPO}/labels/nope"),
        Reply::json(404, json!({"message": "Not Found"})),
    );
    let (gh, _) = forge(&script);
    let err = gh.labels_add(4, &["nope"]).unwrap_err();
    assert_eq!(err, ForgeError::not_found("label `nope`"));
    script.assert_done();
}

#[test]
fn labels_ensure_creates_updates_and_then_changes_nothing() {
    let script = scripted();
    let list = format!("{REPO}/labels?per_page=100");
    script
        .expect(
            Method::Get,
            &list,
            Reply::json(
                200,
                json!([
                    {"name": "keep", "color": "0e8a16", "description": "same"},
                    {"name": "Recolor", "color": "ffffff", "description": null}
                ]),
            ),
        )
        .expect(
            Method::Patch,
            &format!("{REPO}/labels/Recolor"),
            Reply::json(200, json!({"name": "recolor", "color": "1d76db"})),
        )
        .expect(
            Method::Post,
            &format!("{REPO}/labels"),
            Reply::json(201, json!({"name": "new", "color": "d93f0b"})),
        )
        .expect(
            Method::Get,
            &list,
            Reply::json(
                200,
                json!([
                    {"name": "keep", "color": "0e8a16", "description": "same"},
                    {"name": "recolor", "color": "1D76DB", "description": ""},
                    {"name": "new", "color": "d93f0b", "description": "fresh"}
                ]),
            ),
        );
    let (gh, _) = forge(&script);
    let specs = [
        LabelSpec::new("keep", "#0E8A16", "same"),
        LabelSpec::new("recolor", "#1d76db", ""),
        LabelSpec::new("new", "d93f0b", "fresh"),
    ];
    let first = gh.labels_ensure(&specs).unwrap();
    assert_eq!(first.created, ["new"]);
    assert_eq!(first.updated, ["recolor"]);
    assert_eq!(
        body_json(&script.requests()[1]),
        json!({"new_name": "recolor", "color": "1d76db", "description": ""})
    );
    assert_eq!(
        body_json(&script.requests()[2]),
        json!({"name": "new", "color": "d93f0b", "description": "fresh"})
    );
    assert!(gh.labels_ensure(&specs).unwrap().is_unchanged());
    script.assert_done();
}

#[test]
fn issue_list_filters_and_skips_prs() {
    let script = scripted();
    let mut pr = issue_json(5000005, 5);
    pr["pull_request"] = json!({});
    script.expect(
        Method::Get,
        &format!(
            "{REPO}/issues?state=open&sort=created&direction=asc&labels=a%2Cb%20c&milestone=2&per_page=100"
        ),
        Reply::json(200, json!([issue_json(2000004, 4), pr, issue_json(2000006, 6)])),
    );
    let (gh, _) = forge(&script);
    let list = gh
        .issue_list(&IssueQuery {
            state: Some(IssueState::Open),
            labels: vec!["a".into(), "b c".into()],
            milestone: Some(2),
        })
        .unwrap();
    assert_eq!(list.iter().map(|i| i.number).collect::<Vec<_>>(), [4, 6]);
    // Listing filled the id cache: no lookup before the POST.
    script.expect(
        Method::Post,
        &format!("{REPO}/issues/6/dependencies/blocked_by"),
        Reply::json(201, issue_json(2000006, 6)),
    );
    gh.add_blocker(6, 4).unwrap();
    assert_eq!(
        body_json(&script.requests()[1]),
        json!({"issue_id": 2000004})
    );
    script.assert_done();
}

// [#9-AC3]
#[test]
fn comment_create_after_a_lost_response_returns_the_posted_comment() {
    let event = review_event();
    let rendered = event.render();
    let script = scripted();
    script
        .expect(
            Method::Post,
            &format!("{REPO}/issues/3/comments"),
            Reply::timeout(),
        )
        .expect(
            Method::Get,
            &format!("{REPO}/issues/3/comments?per_page=100"),
            Reply::json(
                200,
                json!([
                    {"id": 1, "body": "other", "user": {"login": "x"},
                     "created_at": "2026-01-02T03:04:05Z", "updated_at": "2026-01-02T03:04:05Z"},
                    {"id": 2, "body": rendered, "user": {"login": "devlore-bot"},
                     "created_at": "2026-01-02T03:04:06Z", "updated_at": "2026-01-02T03:04:06Z"}
                ]),
            ),
        );
    let (gh, _) = forge(&script);
    let got = gh.comment_create(3, &event).unwrap();
    assert_eq!(got.id, 2);
    assert_eq!(body_json(&script.requests()[0]), json!({"body": rendered}));
    script.assert_done();
}

// Relationships (AC6, AC7)

// [#9-AC6]
#[test]
fn blocked_by_posts_the_global_id_and_looks_it_up_once() {
    let script = fixture("blocked_by.json");
    let (gh, _) = forge(&script);
    gh.add_blocker(42, 41).unwrap();
    assert_eq!(gh.blockers(42).unwrap(), [41]);
    gh.remove_blocker(42, 41).unwrap();
    assert_eq!(gh.blockers(42).unwrap(), Vec::<u64>::new());
    script.assert_done();

    let sent = script.requests();
    assert_eq!(body_json(&sent[1]), json!({"issue_id": 2000123}));
    let lookups = sent
        .iter()
        .filter(|r| r.method == Method::Get && r.url.ends_with("/issues/41"))
        .count();
    assert_eq!(lookups, 1, "the global id is cached");
    assert!(sent[3].url.ends_with("/dependencies/blocked_by/2000123"));
}

// [#9-AC6]
#[test]
fn adding_an_existing_blocker_is_not_an_error() {
    let script = scripted();
    script
        .expect(
            Method::Get,
            &format!("{REPO}/issues/41"),
            Reply::json(200, issue_json(2000123, 41)),
        )
        .expect(
            Method::Post,
            &format!("{REPO}/issues/42/dependencies/blocked_by"),
            Reply::json(422, json!({"message": "Validation Failed"})),
        )
        .expect(
            Method::Get,
            &format!("{REPO}/issues/42/dependencies/blocked_by"),
            Reply::json(200, json!([issue_json(2000123, 41)])),
        );
    let (gh, _) = forge(&script);
    gh.add_blocker(42, 41).unwrap();
    script.assert_done();
}

// [#9-AC6]
#[test]
fn removing_a_missing_blocker_is_not_an_error() {
    let script = scripted();
    script
        .expect(
            Method::Get,
            &format!("{REPO}/issues/41"),
            Reply::json(200, issue_json(2000123, 41)),
        )
        .expect(
            Method::Delete,
            &format!("{REPO}/issues/42/dependencies/blocked_by/2000123"),
            Reply::json(404, json!({"message": "Not Found"})),
        )
        .expect(
            Method::Get,
            &format!("{REPO}/issues/42"),
            Reply::json(200, issue_json(2000124, 42)),
        );
    let (gh, _) = forge(&script);
    gh.remove_blocker(42, 41).unwrap();
    script.assert_done();
    assert!(gh.add_blocker(42, 42).is_err());
}

#[test]
fn blockers_from_other_repos_are_left_out() {
    let script = scripted();
    let mut foreign = issue_json(9000001, 1);
    foreign["repository_url"] = json!("https://api.github.com/repos/octo/elsewhere");
    script.expect(
        Method::Get,
        &format!("{REPO}/issues/42/dependencies/blocked_by"),
        Reply::json(
            200,
            json!([issue_json(2000043, 43), foreign, issue_json(2000041, 41)]),
        ),
    );
    let (gh, _) = forge(&script);
    assert_eq!(gh.blockers(42).unwrap(), [41, 43]);
}

#[test]
fn a_foreign_issue_with_the_same_number_does_not_poison_the_id_cache() {
    // Issue 41 in another repo is listed as a blocker and as a child; its
    // id must not become the id of this repo's #41.
    let script = scripted();
    let mut foreign = issue_json(9000041, 41);
    foreign["repository_url"] = json!("https://api.github.com/repos/octo/elsewhere");
    script
        .expect(
            Method::Get,
            &format!("{REPO}/issues/42/dependencies/blocked_by"),
            Reply::json(200, json!([foreign.clone()])),
        )
        .expect(
            Method::Get,
            &format!("{REPO}/issues/12/sub_issues"),
            Reply::json(200, json!([foreign])),
        )
        .expect(
            Method::Get,
            &format!("{REPO}/issues/41"),
            Reply::json(200, issue_json(2000041, 41)),
        );
    let (gh, _) = forge(&script);
    assert_eq!(gh.blockers(42).unwrap(), Vec::<u64>::new());
    assert_eq!(gh.children(12).unwrap(), Vec::<u64>::new());
    assert_eq!(gh.global_id(41).unwrap(), 2000041);
    script.assert_done();
}

// [#9-AC7]
#[test]
fn children_are_native_sub_issues_by_global_id() {
    let script = fixture("sub_issues.json");
    let (gh, _) = forge(&script);
    gh.add_child(12, 13).unwrap();
    // A created issue's id is cached: no lookup before its POST.
    let created = gh
        .issue_create(&NewIssue {
            title: "Child two".into(),
            ..NewIssue::default()
        })
        .unwrap();
    assert_eq!(created.number, 14);
    gh.add_child(12, 14).unwrap();
    assert_eq!(gh.children(12).unwrap(), [13, 14]);
    script.assert_done();

    let sent = script.requests();
    assert_eq!(body_json(&sent[1]), json!({"sub_issue_id": 3000013}));
    assert_eq!(body_json(&sent[3]), json!({"sub_issue_id": 3000014}));
    assert!(gh.add_child(12, 12).is_err());
}

// [#9-AC7]
#[test]
fn adding_an_existing_child_is_not_an_error() {
    let script = scripted();
    script
        .expect(
            Method::Get,
            &format!("{REPO}/issues/13"),
            Reply::json(200, issue_json(3000013, 13)),
        )
        .expect(
            Method::Post,
            &format!("{REPO}/issues/12/sub_issues"),
            Reply::json(422, json!({"message": "Validation Failed"})),
        )
        .expect(
            Method::Get,
            &format!("{REPO}/issues/12/sub_issues"),
            Reply::json(200, json!([issue_json(3000013, 13)])),
        );
    let (gh, _) = forge(&script);
    gh.add_child(12, 13).unwrap();
    script.assert_done();
}

// Pull requests (AC8, AC9, AC10)

fn pull_json(head: &str, mergeable: Value) -> Value {
    json!({
        "number": 5, "title": "Feature", "body": "PR body", "state": "open",
        "merged": false, "merged_at": null, "mergeable": mergeable,
        "head": {"ref": "feature", "sha": head},
        "base": {"ref": "main", "sha": "0000000000000000000000000000000000000001"},
        "user": {"login": "devlore-bot"}
    })
}

// [#9-AC8]
#[test]
fn pr_get_polls_until_mergeable_is_computed() {
    let script = scripted();
    let path = format!("{REPO}/pulls/5");
    script
        .expect(
            Method::Get,
            &path,
            Reply::json(200, pull_json("abc", Value::Null)),
        )
        .expect(
            Method::Get,
            &path,
            Reply::json(200, pull_json("abc", Value::Null)),
        )
        .expect(
            Method::Get,
            &path,
            Reply::json(200, pull_json("abc", json!(true))),
        );
    let (gh, sleeps) = forge(&script);
    let pr = gh.pr_get(5).unwrap();
    assert_eq!(pr.mergeable, Some(true));
    assert_eq!(pr.head_sha, "abc");
    assert_eq!(pr.head_ref, "feature");
    assert_eq!(pr.base, "main");
    assert_eq!(pr.body, "PR body");
    assert_eq!(pr.state, PrState::Open);
    assert_eq!(
        waits(&sleeps),
        [Duration::from_secs(1), Duration::from_secs(2)]
    );
    script.assert_done();
}

// [#9-AC8]
#[test]
fn pr_get_gives_up_on_mergeable_after_a_few_polls() {
    let script = scripted();
    for _ in 0..=MERGEABLE_POLLS {
        script.expect(
            Method::Get,
            &format!("{REPO}/pulls/5"),
            Reply::json(200, pull_json("abc", Value::Null)),
        );
    }
    let (gh, sleeps) = forge(&script);
    assert_eq!(gh.pr_get(5).unwrap().mergeable, None);
    assert_eq!(waits(&sleeps).len(), MERGEABLE_POLLS as usize);
    script.assert_done();
}

#[test]
fn a_merged_pr_reads_merged() {
    let script = scripted();
    let mut merged = pull_json("abc", Value::Null);
    merged["state"] = json!("closed");
    merged["merged"] = json!(true);
    script.expect(
        Method::Get,
        &format!("{REPO}/pulls/5"),
        Reply::json(200, merged),
    );
    let (gh, sleeps) = forge(&script);
    assert_eq!(gh.pr_get(5).unwrap().state, PrState::Merged);
    assert!(waits(&sleeps).is_empty(), "no polling for a closed PR");
}

// [#9-AC9]
#[test]
fn merge_checks_the_head_and_passes_it_as_sha() {
    let script = fixture("merge_head_moved.json");
    let (gh, _) = forge(&script);
    let abc = "abc0000000000000000000000000000000000000";
    let fed = "fed0000000000000000000000000000000000000";

    // A stale expected head fails before any merge request.
    let err = gh.merge(5, MergeMethod::Squash, "def").unwrap_err();
    assert_eq!(
        err,
        ForgeError::HeadMoved {
            expected: "def".into(),
            actual: abc.into(),
        }
    );
    assert!(script.requests().iter().all(|r| r.method != Method::Put));

    // A push between the check and the merge: GitHub answers 409.
    let err = gh.merge(5, MergeMethod::Squash, abc).unwrap_err();
    assert_eq!(
        err,
        ForgeError::HeadMoved {
            expected: abc.into(),
            actual: fed.into(),
        }
    );

    let merged = gh.merge(5, MergeMethod::Squash, fed).unwrap();
    assert_eq!(
        merged.sha.as_deref(),
        Some("merge00000000000000000000000000000000000")
    );
    script.assert_done();
    let puts: Vec<Value> = script
        .requests()
        .iter()
        .filter(|r| r.method == Method::Put)
        .map(body_json)
        .collect();
    assert_eq!(
        puts,
        [
            json!({"merge_method": "squash", "sha": abc}),
            json!({"merge_method": "squash", "sha": fed}),
        ]
    );
}

// [#9-AC9]
#[test]
fn merging_a_closed_or_unmergeable_pr_is_not_mergeable() {
    let script = scripted();
    let path = format!("{REPO}/pulls/5");
    let mut closed = pull_json("abc", json!(false));
    closed["state"] = json!("closed");
    script
        .expect(Method::Get, &path, Reply::json(200, closed))
        .expect(
            Method::Get,
            &path,
            Reply::json(200, pull_json("abc", json!(false))),
        )
        .expect(
            Method::Put,
            &format!("{path}/merge"),
            Reply::json(405, json!({"message": "Pull Request is not mergeable"})),
        )
        // The 405 is checked against the PR: still open, so not mergeable.
        .expect(
            Method::Get,
            &path,
            Reply::json(200, pull_json("abc", json!(false))),
        );
    let (gh, _) = forge(&script);
    for method in [MergeMethod::Merge, MergeMethod::Rebase] {
        assert!(matches!(
            gh.merge(5, method, "abc").unwrap_err(),
            ForgeError::NotMergeable { .. }
        ));
    }
    assert_eq!(
        body_json(&script.requests()[2]),
        json!({"merge_method": "rebase", "sha": "abc"})
    );
    script.assert_done();
}

// [#9-AC9]
#[test]
fn merge_whose_response_was_lost_is_merged_not_not_mergeable() {
    // The PUT merged but its response timed out; the client's retry got
    // 405 because the PR was merged by then. Re-reading the PR shows it
    // merged at the expected head, so the merge succeeded.
    let script = fixture("merge_response_lost.json");
    let (gh, _) = forge(&script);
    let abc = "abc0000000000000000000000000000000000000";
    let merged = gh.merge(5, MergeMethod::Squash, abc).unwrap();
    assert_eq!(
        merged.sha.as_deref(),
        Some("merge00000000000000000000000000000000000")
    );
    script.assert_done();
}

// [#9-AC9]
#[test]
fn merge_that_never_answers_and_did_not_merge_keeps_the_error() {
    let script = scripted();
    let path = format!("{REPO}/pulls/5");
    script.expect(
        Method::Get,
        &path,
        Reply::json(200, pull_json("abc", json!(true))),
    );
    for _ in 0..4 {
        script.expect(Method::Put, &format!("{path}/merge"), Reply::timeout());
    }
    script.expect(
        Method::Get,
        &path,
        Reply::json(200, pull_json("abc", json!(true))),
    );
    let (gh, _) = forge(&script);
    let err = gh.merge(5, MergeMethod::Squash, "abc").unwrap_err();
    assert!(err.is_ambiguous(), "{err:?}");
    script.assert_done();
}

// [#9-AC9]
#[test]
fn merge_refused_for_a_head_that_moved_back_is_head_moved() {
    // The head moved A -> B, GitHub refused the merge with 409, and the
    // head moved back to A before the PR was re-read.
    let script = scripted();
    let path = format!("{REPO}/pulls/5");
    script
        .expect(
            Method::Get,
            &path,
            Reply::json(200, pull_json("abc", json!(true))),
        )
        .expect(
            Method::Put,
            &format!("{path}/merge"),
            Reply::json(409, json!({"message": "Head branch was modified"})),
        )
        .expect(
            Method::Get,
            &path,
            Reply::json(200, pull_json("abc", json!(true))),
        );
    let (gh, _) = forge(&script);
    let err = gh.merge(5, MergeMethod::Squash, "abc").unwrap_err();
    assert_eq!(
        err,
        ForgeError::HeadMoved {
            expected: "abc".into(),
            actual: ForgeError::HEAD_MOVED_BACK.into(),
        }
    );
    script.assert_done();
}

fn posted_review(id: u64, body: &str) -> Value {
    json!({"id": id, "user": {"login": "devlore-bot"}, "body": body,
           "state": "COMMENTED", "commit_id": "abc"})
}

#[test]
fn a_review_without_inline_comments_is_not_read_back() {
    let script = scripted();
    let body = review_event();
    script.expect(
        Method::Post,
        &format!("{REPO}/pulls/5/reviews"),
        Reply::json(200, posted_review(81, &body.render())),
    );
    let (gh, _) = forge(&script);
    let review = gh
        .review_submit(
            5,
            &NewReview {
                body,
                state: ReviewState::Comment,
                comments: Vec::new(),
            },
        )
        .unwrap();
    assert_eq!(review.id, 81);
    assert!(review.comments.is_empty());
    script.assert_done();
}

#[test]
fn a_failed_read_back_after_a_posted_review_still_returns_the_review() {
    let script = scripted();
    let body = review_event();
    script.expect(
        Method::Post,
        &format!("{REPO}/pulls/5/reviews"),
        Reply::json(200, posted_review(82, &body.render())),
    );
    // Reading the inline comments fails, retries included.
    for _ in 0..4 {
        script.expect(
            Method::Get,
            &format!("{REPO}/pulls/5/reviews/82/comments"),
            Reply::status(502),
        );
    }
    let (gh, _) = forge(&script);
    let review = gh
        .review_submit(
            5,
            &NewReview {
                body,
                state: ReviewState::Comment,
                comments: vec![NewInlineComment {
                    path: "src/lib.rs".into(),
                    line: 3,
                    body: "R1.1".into(),
                }],
            },
        )
        .unwrap();
    assert_eq!(review.id, 82);
    assert_eq!(
        review
            .comments
            .iter()
            .map(|c| (
                c.id,
                c.author.as_str(),
                c.path.as_str(),
                c.line,
                c.body.as_str()
            ))
            .collect::<Vec<_>>(),
        [(0, "devlore-bot", "src/lib.rs", 3, "R1.1")]
    );
    let posts = script
        .requests()
        .iter()
        .filter(|r| r.method == Method::Post)
        .count();
    assert_eq!(posts, 1, "a posted review is never re-posted");
    script.assert_done();
}

// [#9-AC10]
#[test]
fn reviews_are_comment_events_with_inline_comments_on_the_right_side() {
    let script = fixture("review_comment_event.json");
    let (gh, _) = forge(&script);
    let body = review_event();
    let submitted = gh
        .review_submit(
            5,
            &NewReview {
                body: body.clone(),
                state: ReviewState::RequestChanges,
                comments: vec![
                    NewInlineComment {
                        path: "src/lib.rs".into(),
                        line: 1,
                        body: "R1.1 first line".into(),
                    },
                    NewInlineComment {
                        path: "src/lib.rs".into(),
                        line: 2,
                        body: "R1.2 second line".into(),
                    },
                ],
            },
        )
        .unwrap();
    assert_eq!(
        body_json(&script.requests()[0]),
        json!({
            "body": body.render(),
            "event": "COMMENT",
            "comments": [
                {"path": "src/lib.rs", "line": 1, "side": "RIGHT", "body": "R1.1 first line"},
                {"path": "src/lib.rs", "line": 2, "side": "RIGHT", "body": "R1.2 second line"},
            ],
        })
    );
    assert_eq!(submitted.id, 80);
    assert_eq!(submitted.state, ReviewState::Comment);
    assert_eq!(submitted.comments.len(), 2);
    assert_eq!(submitted.comments[1].line, 2);

    // `reviews` skips drafts and attaches inline comments by review id; an
    // outdated comment keeps its original line.
    let reviews = gh.reviews(5).unwrap();
    assert_eq!(reviews.len(), 1);
    let review = &reviews[0];
    assert_eq!(review.id, 80);
    assert_eq!(review.author, "devlore-bot");
    assert_eq!(review.state, ReviewState::Comment);
    assert_eq!(
        review.commit_sha.as_deref(),
        Some("abc0000000000000000000000000000000000000")
    );
    let inline: Vec<(&str, u64, &str)> = review
        .comments
        .iter()
        .map(|c| (c.path.as_str(), c.line, c.body.as_str()))
        .collect();
    assert_eq!(
        inline,
        [
            ("src/lib.rs", 1, "R1.1 first line"),
            ("src/lib.rs", 2, "R1.2 second line"),
        ]
    );
    script.assert_done();
}

#[test]
fn review_reply_posts_to_the_replies_endpoint() {
    let script = scripted();
    script.expect(
        Method::Post,
        &format!("{REPO}/pulls/5/comments/801/replies"),
        Reply::json(
            201,
            json!({"id": 900, "pull_request_review_id": 81, "user": {"login": "devlore-bot"},
                   "path": "src/lib.rs", "line": 1, "body": "fixed"}),
        ),
    );
    let (gh, _) = forge(&script);
    let reply = gh
        .review_reply(5, 801, &NewComment::plain("fixed"))
        .unwrap();
    assert_eq!(
        (reply.id, reply.line, reply.path.as_str()),
        (900, 1, "src/lib.rs")
    );
    assert_eq!(body_json(&script.requests()[0]), json!({"body": "fixed"}));
}

// CI (AC11)

// [#9-AC11]
#[test]
fn statuses_combine_commit_statuses_and_check_runs() {
    let script = scripted();
    script
        .expect(
            Method::Get,
            &format!("{REPO}/commits/abc/status?per_page=100"),
            Reply::json(
                200,
                json!({"state": "failure", "sha": "abc", "statuses": [
                    {"context": "contract/pass", "state": "success"},
                    {"context": "contract/fail", "state": "failure"}
                ]}),
            ),
        )
        .expect(
            Method::Get,
            &format!("{REPO}/commits/abc/check-runs?per_page=100"),
            Reply::json(
                200,
                json!({"total_count": 3, "check_runs": [
                    {"name": "test", "status": "completed", "conclusion": "success"},
                    {"name": "lint", "status": "in_progress", "conclusion": null},
                    {"name": "build", "status": "completed", "conclusion": "timed_out"}
                ]}),
            ),
        );
    let (gh, _) = forge(&script);
    let got: Vec<(String, CheckState)> = gh
        .statuses("abc")
        .unwrap()
        .into_iter()
        .map(|s| (s.name, s.state))
        .collect();
    assert_eq!(
        got,
        [
            ("build".to_string(), CheckState::Failure),
            ("contract/fail".to_string(), CheckState::Failure),
            ("contract/pass".to_string(), CheckState::Success),
            ("lint".to_string(), CheckState::Pending),
            ("test".to_string(), CheckState::Success),
        ]
    );
    script.assert_done();
}

#[test]
fn a_status_and_a_check_run_with_one_name_keep_the_worse_state() {
    let script = scripted();
    script
        .expect(
            Method::Get,
            &format!("{REPO}/commits/abc/status?per_page=100"),
            Reply::json(
                200,
                json!({"state": "success", "sha": "abc", "statuses": [
                    {"context": "test", "state": "success"},
                    {"context": "lint", "state": "failure"},
                    {"context": "build", "state": "pending"}
                ]}),
            ),
        )
        .expect(
            Method::Get,
            &format!("{REPO}/commits/abc/check-runs?per_page=100"),
            Reply::json(
                200,
                json!({"total_count": 3, "check_runs": [
                    {"name": "test", "status": "completed", "conclusion": "failure"},
                    {"name": "lint", "status": "completed", "conclusion": "success"},
                    {"name": "build", "status": "completed", "conclusion": "success"}
                ]}),
            ),
        );
    let (gh, _) = forge(&script);
    let got: Vec<(String, CheckState)> = gh
        .statuses("abc")
        .unwrap()
        .into_iter()
        .map(|s| (s.name, s.state))
        .collect();
    assert_eq!(
        got,
        [
            ("build".to_string(), CheckState::Pending),
            ("lint".to_string(), CheckState::Failure),
            ("test".to_string(), CheckState::Failure),
        ]
    );
    script.assert_done();
}

// [#9-AC11]
#[test]
fn statuses_without_check_runs_access_still_return_commit_statuses() {
    for denied in [403, 404] {
        let script = scripted();
        script
            .expect(
                Method::Get,
                &format!("{REPO}/commits/abc/status?per_page=100"),
                Reply::json(
                    200,
                    json!({"state": "success", "sha": "abc", "statuses": [
                        {"context": "ci/test", "state": "success"}
                    ]}),
                ),
            )
            .expect(
                Method::Get,
                &format!("{REPO}/commits/abc/check-runs?per_page=100"),
                Reply::json(
                    denied,
                    json!({"message": "Resource not accessible by personal access token"}),
                ),
            );
        let (gh, _) = forge(&script);
        let got = gh.statuses("abc").unwrap();
        assert_eq!(
            got,
            [CheckStatus {
                name: "ci/test".into(),
                state: CheckState::Success,
            }],
            "check-runs answered {denied}"
        );
        script.assert_done();
    }
}

// [#9-AC11]
#[test]
fn an_unknown_status_state_reads_as_error() {
    let script = scripted();
    script
        .expect(
            Method::Get,
            &format!("{REPO}/commits/abc/status?per_page=100"),
            Reply::json(
                200,
                json!({"state": "pending", "sha": "abc", "statuses": [
                    {"context": "ci/new", "state": "some_future_state"},
                    {"context": "ci/test", "state": "success"}
                ]}),
            ),
        )
        .expect(
            Method::Get,
            &format!("{REPO}/commits/abc/check-runs?per_page=100"),
            Reply::json(200, json!({"total_count": 0, "check_runs": []})),
        );
    let (gh, _) = forge(&script);
    let got: Vec<(String, CheckState)> = gh
        .statuses("abc")
        .unwrap()
        .into_iter()
        .map(|s| (s.name, s.state))
        .collect();
    assert_eq!(
        got,
        [
            ("ci/new".to_string(), CheckState::Error),
            ("ci/test".to_string(), CheckState::Success),
        ]
    );
}

// Milestones

#[test]
fn milestones_by_number_and_title() {
    let script = scripted();
    let ms = json!({"number": 3, "title": "v1", "description": null, "state": "open"});
    script
        .expect(
            Method::Get,
            &format!("{REPO}/milestones/3"),
            Reply::json(200, ms.clone()),
        )
        .expect(
            Method::Get,
            &format!("{REPO}/milestones?state=all&per_page=100"),
            Reply::json(200, json!([ms])),
        )
        .expect(
            Method::Patch,
            &format!("{REPO}/milestones/3"),
            Reply::json(200, json!({})),
        );
    let (gh, _) = forge(&script);
    let by_number = gh.milestone_get(&MilestoneRef::Number(3)).unwrap();
    assert_eq!(by_number.description, "");
    assert_eq!(by_number.state, IssueState::Open);
    gh.milestone_edit(&MilestoneRef::Title("v1".into()), "settings")
        .unwrap();
    assert_eq!(
        body_json(&script.requests()[2]),
        json!({"description": "settings"})
    );
    script.assert_done();
}

#[test]
fn path_segments_are_percent_encoded() {
    assert_eq!(segment("devlore/stage:review"), "devlore%2Fstage%3Areview");
    assert_eq!(segment("a b,c"), "a%20b%2Cc");
    assert_eq!(segment("plain-name_1.0~"), "plain-name_1.0~");
    assert_eq!(segment("é"), "%C3%A9");
}

// Permissions

/// `GET /collaborators/{username}/permission` as GitHub answers it.
fn permission_json(permission: &str, role_name: &str) -> Value {
    json!({
        "permission": permission,
        "role_name": role_name,
        "user": {"login": "reviewer", "permissions": {}}
    })
}

#[test]
fn permission_reads_the_legacy_level_whatever_the_role() {
    let path = format!("{REPO}/collaborators/reviewer/permission");
    for (permission, role, want) in [
        ("admin", "admin", Permission::Admin),
        ("write", "maintain", Permission::Write),
        ("write", "write", Permission::Write),
        ("read", "triage", Permission::Read),
        ("read", "read", Permission::Read),
        ("none", "none", Permission::None),
        ("write", "custom-release-manager", Permission::Write),
    ] {
        let script = scripted();
        script.expect(
            Method::Get,
            &path,
            Reply::json(200, permission_json(permission, role)),
        );
        let (gh, _) = forge(&script);
        assert_eq!(gh.permission("reviewer").unwrap(), want, "{role}");
        script.assert_done();
    }
}

#[test]
fn permission_of_a_non_collaborator_or_unknown_account_is_none() {
    let script = scripted();
    script.expect(
        Method::Get,
        &format!("{REPO}/collaborators/nobody/permission"),
        Reply::json(404, json!({"message": "Not Found"})),
    );
    let (gh, _) = forge(&script);
    assert_eq!(gh.permission("nobody").unwrap(), Permission::None);
    script.assert_done();
}

#[test]
fn permission_after_server_errors_is_an_error_not_a_guess() {
    let script = scripted();
    let path = format!("{REPO}/collaborators/reviewer/permission");
    // The first attempt and three retries.
    for _ in 0..4 {
        script.expect(Method::Get, &path, Reply::status(500));
    }
    let (gh, _) = forge(&script);
    let err = gh.permission("reviewer").unwrap_err();
    assert!(
        matches!(err, ForgeError::Server { status: 500, .. }),
        "{err:?}"
    );
    script.assert_done();
}

#[test]
fn permission_a_token_may_not_read_is_forbidden_not_none() {
    let script = scripted();
    script.expect(
        Method::Get,
        &format!("{REPO}/collaborators/reviewer/permission"),
        Reply::json(
            403,
            json!({"message": "Resource not accessible by personal access token"}),
        ),
    );
    let (gh, _) = forge(&script);
    let err = gh.permission("reviewer").unwrap_err();
    assert!(matches!(err, ForgeError::Forbidden { .. }), "{err:?}");
}

#[test]
fn an_unknown_permission_is_a_decode_error() {
    let script = scripted();
    script.expect(
        Method::Get,
        &format!("{REPO}/collaborators/reviewer/permission"),
        Reply::json(200, permission_json("superuser", "superuser")),
    );
    let (gh, _) = forge(&script);
    let err = gh.permission("reviewer").unwrap_err();
    assert!(matches!(err, ForgeError::Decode { .. }), "{err:?}");
}

// Files

#[test]
fn file_get_decodes_base64_and_rereads_through_the_etag_cache() {
    let script = fixture("file_get_etag.json");
    let (gh, _) = forge(&script);
    let want = "merge:\n  rules:\n    - branch: main\n      merger: human\n";
    assert_eq!(
        gh.file_get("main", ".devlore/config.yaml")
            .unwrap()
            .as_deref(),
        Some(want)
    );
    // The second read is a 304 answered from the cache.
    assert_eq!(
        gh.file_get("main", ".devlore/config.yaml")
            .unwrap()
            .as_deref(),
        Some(want)
    );
    // A branch without the file is a 404: `None`, not an error.
    assert_eq!(
        gh.file_get("milestone/v1", ".devlore/config.yaml").unwrap(),
        None
    );
    script.assert_done();
    let sent = script.requests();
    assert_eq!(sent[0].header_value("If-None-Match"), None);
    assert_eq!(
        sent[1].header_value("If-None-Match"),
        Some("W/\"7c9e2b0f4a1d\"")
    );
}

#[test]
fn file_get_refuses_a_directory_and_a_bad_path_without_guessing() {
    let script = scripted();
    script.expect(
        Method::Get,
        &format!("{REPO}/contents/.devlore?ref=main"),
        Reply::json(200, json!([{ "type": "file", "name": "config.yaml" }])),
    );
    let (gh, _) = forge(&script);
    assert!(matches!(
        gh.file_get("main", ".devlore"),
        Err(ForgeError::Invalid { .. })
    ));
    // Refused before any request.
    assert!(matches!(
        gh.file_get("main", "../secrets"),
        Err(ForgeError::Invalid { .. })
    ));
    script.assert_done();
}

#[test]
fn file_get_passes_other_errors_through() {
    let script = scripted();
    script.expect(
        Method::Get,
        &format!("{REPO}/contents/a.txt?ref=main"),
        Reply::json(
            403,
            json!({ "message": "Resource not accessible by integration" }),
        ),
    );
    let (gh, _) = forge(&script);
    assert!(matches!(
        gh.file_get("main", "a.txt"),
        Err(ForgeError::Forbidden { .. })
    ));
}

// Issue #13: branches, file writes and protection rulesets.

#[test]
fn an_orphan_branch_is_a_parentless_commit_and_a_ref() {
    let script = scripted();
    script
        .expect(
            Method::Post,
            &format!("{REPO}/git/blobs"),
            Reply::json(201, json!({ "sha": "blob1" })),
        )
        .expect(
            Method::Post,
            &format!("{REPO}/git/trees"),
            Reply::json(201, json!({ "sha": "tree1" })),
        )
        .expect(
            Method::Post,
            &format!("{REPO}/git/commits"),
            Reply::json(201, json!({ "sha": "commit1" })),
        )
        .expect(
            Method::Post,
            &format!("{REPO}/git/refs"),
            Reply::json(201, json!({ "ref": "refs/heads/devlore-assets" })),
        );
    let (f, _) = forge(&script);
    let made = f
        .branch_create(
            "devlore-assets",
            &BranchStart::Orphan {
                files: vec![("README.md".into(), b"assets\n".to_vec())],
                message: "Start the assets branch".into(),
            },
        )
        .unwrap();
    assert_eq!(made.sha, "commit1");
    let requests = script.requests();
    assert_eq!(body_json(&requests[0])["encoding"], "base64");
    assert_eq!(body_json(&requests[1])["tree"][0]["path"], "README.md");
    assert!(body_json(&requests[1]).get("base_tree").is_none());
    assert_eq!(body_json(&requests[2])["parents"], json!([]));
    assert_eq!(body_json(&requests[2])["tree"], "tree1");
    assert_eq!(
        body_json(&requests[3]),
        json!({ "ref": "refs/heads/devlore-assets", "sha": "commit1" })
    );
    script.assert_done();
}

#[test]
fn file_put_sends_the_existing_blob_sha() {
    let script = scripted();
    script
        .expect(
            Method::Get,
            &format!("{REPO}/contents/a.md?ref=devlore-assets"),
            Reply::json(200, json!({ "type": "file", "sha": "old" })),
        )
        .expect(
            Method::Put,
            &format!("{REPO}/contents/a.md"),
            Reply::json(200, json!({ "commit": { "sha": "c2" } })),
        );
    let (f, _) = forge(&script);
    let put = f.file_put("devlore-assets", "a.md", b"x", "m").unwrap();
    assert_eq!(put.commit, "c2");
    assert_eq!(
        put.url,
        "https://github.com/octo/devlore-scratch/blob/devlore-assets/a.md?raw=true"
    );
    assert_eq!(body_json(&script.requests()[1])["sha"], "old");
    script.assert_done();
}

// [#13-AC10]
#[test]
fn protection_apply_creates_a_ruleset_then_updates_it_in_place() {
    let script = scripted();
    let mut rule = BranchProtection::none("main");
    rule.push = crate::types::Allow::no_one();
    rule.required_approvals = 1;
    rule.dismiss_stale_approvals = true;
    // What devlore asks for on a `human` rule: no last-push approval (it
    // would deadlock: agents push with the human's credentials).
    rule.require_last_push_approval = false;
    rule.allow_force_push = false;
    rule.allow_deletion = false;
    let full = protect::ruleset_body(&rule, None);
    assert_eq!(
        full["rules"][2]["parameters"]["require_last_push_approval"],
        false
    );
    assert_eq!(
        full["rules"][2]["parameters"]["required_approving_review_count"],
        1
    );
    let mut stored = full.clone();
    stored["id"] = json!(42);
    script
        .expect(
            Method::Get,
            &format!("{REPO}/rulesets?includes_parents=false&per_page=100"),
            Reply::json(200, json!([])),
        )
        .expect(
            Method::Post,
            &format!("{REPO}/rulesets"),
            Reply::json(201, stored.clone()),
        )
        .expect(
            Method::Get,
            &format!("{REPO}/rulesets?includes_parents=false&per_page=100"),
            Reply::json(200, json!([{ "id": 42, "name": "devlore: main" }])),
        )
        .expect(
            Method::Get,
            &format!("{REPO}/rulesets/42"),
            Reply::json(200, stored.clone()),
        )
        .expect(
            Method::Get,
            REPO,
            Reply::json(200, json!({ "default_branch": "main" })),
        )
        .expect(
            Method::Get,
            &format!("{REPO}/rulesets?includes_parents=false&per_page=100"),
            Reply::json(200, json!([{ "id": 42, "name": "devlore: main" }])),
        )
        .expect(
            Method::Get,
            &format!("{REPO}/rulesets/42"),
            Reply::json(200, stored),
        )
        .expect(
            Method::Put,
            &format!("{REPO}/rulesets/42"),
            Reply::json(200, json!({})),
        );
    let (f, _) = forge(&script);
    f.protection_apply(std::slice::from_ref(&rule)).unwrap();
    assert_eq!(body_json(&script.requests()[1]), full);
    assert_eq!(f.protection_get("main").unwrap(), Some(rule.clone()));
    f.protection_apply(std::slice::from_ref(&rule)).unwrap();
    assert_eq!(body_json(&script.requests()[7]), full);
    script.assert_done();
}

#[test]
fn a_ruleset_update_keeps_parameters_rules_and_refs_devlore_does_not_model() {
    let script = scripted();
    // As GitHub returns a ruleset a human extended by hand.
    let stored = json!({
        "id": 7, "name": "devlore: main", "target": "branch", "enforcement": "active",
        "conditions": { "ref_name": {
            "include": ["refs/heads/main", "refs/heads/release"],
            "exclude": ["refs/heads/main-old"] } },
        "rules": [
            { "type": "required_signatures" },
            { "type": "pull_request", "parameters": {
                "required_approving_review_count": 2,
                "dismiss_stale_reviews_on_push": true,
                "require_code_owner_review": true,
                "require_last_push_approval": false,
                "required_review_thread_resolution": true,
                "required_reviewers": [{ "minimum_approvals": 1, "file_patterns": ["*"],
                    "reviewer": { "id": 4, "type": "Team" } }],
                "allowed_merge_methods": ["squash"] } }
        ],
        "bypass_actors": []
    });
    let list = json!([{ "id": 7, "name": "devlore: main" }]);
    let rulesets = format!("{REPO}/rulesets?includes_parents=false&per_page=100");
    script
        .expect(Method::Get, &rulesets, Reply::json(200, list.clone()))
        .expect(
            Method::Get,
            &format!("{REPO}/rulesets/7"),
            Reply::json(200, stored.clone()),
        )
        .expect(
            Method::Get,
            REPO,
            Reply::json(200, json!({ "default_branch": "main" })),
        )
        .expect(Method::Get, &rulesets, Reply::json(200, list))
        .expect(
            Method::Get,
            &format!("{REPO}/rulesets/7"),
            Reply::json(200, stored),
        )
        .expect(
            Method::Put,
            &format!("{REPO}/rulesets/7"),
            Reply::json(200, json!({})),
        );
    let (f, _) = forge(&script);
    let have = f.protection_get("main").unwrap().unwrap();
    assert_eq!(have.required_approvals, 2);
    assert!(have.require_code_owner_review);
    // devlore tightens what it models: the desired `human` rule, fitted to
    // GitHub, merged with what the ruleset has.
    let mut want = BranchProtection::none("main");
    want.push = crate::types::Allow::no_one();
    want.required_approvals = 1;
    want.dismiss_stale_approvals = true;
    want.allow_force_push = false;
    want.allow_deletion = false;
    let rule = devlore_core::protect::tighten(Some(&have), &want, &Default::default()).result;
    assert!(!rule.require_last_push_approval);
    f.protection_apply(std::slice::from_ref(&rule)).unwrap();
    let sent = body_json(&script.requests()[5]);
    assert_eq!(
        sent["conditions"]["ref_name"],
        json!({ "include": ["refs/heads/main", "refs/heads/release"],
                "exclude": ["refs/heads/main-old"] })
    );
    let rules = sent["rules"].as_array().unwrap();
    assert!(rules.iter().any(|r| r["type"] == "required_signatures"));
    assert!(rules.iter().any(|r| r["type"] == "non_fast_forward"));
    let pr = rules.iter().find(|r| r["type"] == "pull_request").unwrap();
    let params = &pr["parameters"];
    assert_eq!(params["required_approving_review_count"], 2);
    assert_eq!(params["require_code_owner_review"], true);
    assert_eq!(params["require_last_push_approval"], false);
    assert_eq!(params["required_review_thread_resolution"], true);
    assert_eq!(params["required_reviewers"][0]["reviewer"]["id"], 4);
    assert_eq!(params["allowed_merge_methods"], json!(["squash"]));
    script.assert_done();
}

// Milestones, PR lists, comparisons and branch merges (issue #14)

#[test]
fn milestone_list_reads_every_state_in_number_order() {
    let script = scripted();
    script.expect(
        Method::Get,
        &format!("{REPO}/milestones?state=all&per_page=100"),
        Reply::json(
            200,
            json!([
                {"number": 3, "title": "v2", "description": null, "state": "open"},
                {"number": 1, "title": "v1 editor", "description": "d", "state": "closed"}
            ]),
        ),
    );
    let (gh, _) = forge(&script);
    let all = gh.milestone_list().unwrap();
    assert_eq!(
        all.iter()
            .map(|m| (m.number, m.title.as_str()))
            .collect::<Vec<_>>(),
        [(1, "v1 editor"), (3, "v2")]
    );
    assert_eq!(all[0].state, IssueState::Closed);
    script.assert_done();
}

#[test]
fn pr_list_filters_by_owner_head_and_base() {
    let script = scripted();
    let mut other = pull_json("abc", json!(true));
    other["number"] = json!(9);
    other["head"]["ref"] = json!("elsewhere");
    other["head"]["repo"] = json!({"id": 1, "full_name": "octo/devlore-scratch"});
    other["base"]["repo"] = json!({"id": 1, "full_name": "octo/devlore-scratch"});
    // A fork's branch of the same name is never the milestone PR.
    let mut fork = pull_json("evil", json!(true));
    fork["number"] = json!(11);
    fork["head"]["ref"] = json!("milestone/v1");
    fork["head"]["repo"] = json!({"id": 2, "full_name": "mallory/devlore-scratch"});
    fork["base"]["repo"] = json!({"id": 1, "full_name": "octo/devlore-scratch"});
    script.expect(
        Method::Get,
        &format!("{REPO}/pulls?state=open&head=octo%3Amilestone%2Fv1&base=main&per_page=100"),
        Reply::json(200, {
            let mut mine = pull_json("abc", json!(true));
            mine["head"]["ref"] = json!("milestone/v1");
            // Renamed on the forge since: the ids still match.
            mine["head"]["repo"] = json!({"id": 1, "full_name": "octo/renamed"});
            mine["base"]["repo"] = json!({"id": 1, "full_name": "octo/renamed"});
            json!([mine, other, fork])
        }),
    );
    let (gh, _) = forge(&script);
    let found = gh
        .pr_list(&PrQuery {
            head: Some("milestone/v1".into()),
            base: Some("main".into()),
            open_only: true,
        })
        .unwrap();
    // A PR the forge returned for another head is dropped.
    assert_eq!(found.iter().map(|p| p.number).collect::<Vec<_>>(), [5]);
    script.assert_done();
}

#[test]
fn pr_files_lists_each_file_once_sorted() {
    let script = scripted();
    script.expect(
        Method::Get,
        &format!("{REPO}/pulls/5/files?per_page=100"),
        Reply::json(
            200,
            json!([{"filename": "app/zip.ts"}, {"filename": "app/export.ts"}]),
        ),
    );
    let (gh, _) = forge(&script);
    assert_eq!(gh.pr_files(5).unwrap(), ["app/export.ts", "app/zip.ts"]);
    script.assert_done();
}

#[test]
fn compare_reads_ahead_by_and_the_files() {
    let script = scripted();
    script.expect(
        Method::Get,
        &format!("{REPO}/compare/milestone/v1...main"),
        Reply::json(
            200,
            json!({
                "status": "diverged", "ahead_by": 2, "behind_by": 5,
                "files": [{"filename": "README.md"}, {"filename": "app/export.ts"}]
            }),
        ),
    );
    let (gh, _) = forge(&script);
    let cmp = gh.compare("milestone/v1", "main").unwrap();
    assert_eq!(cmp.ahead_by, 2);
    assert_eq!(cmp.files, ["README.md", "app/export.ts"]);
    assert!(!cmp.truncated);
    script.assert_done();
}

fn branch_json(sha: &str) -> Value {
    json!({"name": "main", "commit": {"sha": sha}})
}

#[test]
fn branch_merge_posts_the_expected_head_sha_to_merges() {
    let head = "abc0000000000000000000000000000000000000";
    let script = scripted();
    script
        .expect(
            Method::Get,
            &format!("{REPO}/branches/main"),
            Reply::json(200, branch_json(head)),
        )
        .expect(
            Method::Post,
            &format!("{REPO}/merges"),
            Reply::json(
                201,
                json!({"sha": "merge00000000000000000000000000000000000"}),
            ),
        )
        .expect(
            Method::Get,
            &format!("{REPO}/branches/main"),
            Reply::json(200, branch_json(head)),
        )
        .expect(Method::Post, &format!("{REPO}/merges"), Reply::status(204))
        .expect(
            Method::Get,
            &format!("{REPO}/branches/main"),
            Reply::json(200, branch_json(head)),
        )
        .expect(
            Method::Post,
            &format!("{REPO}/merges"),
            Reply::json(409, json!({"message": "Merge conflict"})),
        );
    let (gh, _) = forge(&script);
    assert_eq!(
        gh.branch_merge("milestone/v1", "main", head, "Merge main")
            .unwrap(),
        BranchMerge::Merged {
            sha: "merge00000000000000000000000000000000000".into()
        }
    );
    assert_eq!(
        body_json(&script.requests()[1]),
        json!({"base": "milestone/v1", "head": head, "commit_message": "Merge main"})
    );
    assert_eq!(
        gh.branch_merge("milestone/v1", "main", head, "Merge main")
            .unwrap(),
        BranchMerge::UpToDate
    );
    assert_eq!(
        gh.branch_merge("milestone/v1", "main", head, "Merge main")
            .unwrap(),
        BranchMerge::Conflict
    );
    script.assert_done();
}

#[test]
fn branch_merge_with_a_moved_head_merges_nothing() {
    let script = scripted();
    script.expect(
        Method::Get,
        &format!("{REPO}/branches/main"),
        Reply::json(200, branch_json("fed")),
    );
    let (gh, _) = forge(&script);
    assert_eq!(
        gh.branch_merge("milestone/v1", "main", "abc", "Merge main")
            .unwrap_err(),
        ForgeError::HeadMoved {
            expected: "abc".into(),
            actual: "fed".into()
        }
    );
    assert!(script.requests().iter().all(|r| r.method != Method::Post));
    script.assert_done();
}

#[test]
fn a_compare_at_githubs_300_file_cap_is_truncated() {
    let script = scripted();
    let files: Vec<Value> = (0..300)
        .map(|i| json!({"filename": format!("f{i:03}.ts")}))
        .collect();
    script.expect(
        Method::Get,
        &format!("{REPO}/compare/milestone/v1...main"),
        Reply::json(200, json!({"ahead_by": 900, "files": files})),
    );
    let (gh, _) = forge(&script);
    let cmp = gh.compare("milestone/v1", "main").unwrap();
    assert!(cmp.truncated);
    assert_eq!(cmp.files.len(), 300);
}

// [#15-AC6]
#[test]
fn file_create_puts_without_a_sha_only_when_the_path_is_free() {
    let script = scripted();
    script
        .expect(
            Method::Get,
            &format!("{REPO}/contents/issues/4/qa/a%20b.png?ref=devlore-assets"),
            Reply::json(404, json!({ "message": "Not Found" })),
        )
        .expect(
            Method::Put,
            &format!("{REPO}/contents/issues/4/qa/a%20b.png"),
            Reply::json(201, json!({ "commit": { "sha": "c1" } })),
        )
        .expect(
            Method::Get,
            &format!("{REPO}/contents/issues/4/qa/a%20b.png?ref=devlore-assets"),
            Reply::json(200, json!({ "type": "file", "sha": "x" })),
        )
        .expect(
            Method::Get,
            &format!("{REPO}/contents/issues/4?ref=devlore-assets"),
            Reply::json(200, json!([{ "type": "dir", "name": "qa" }])),
        );
    let (f, _) = forge(&script);
    let put = f
        .file_create("devlore-assets", "issues/4/qa/a b.png", b"x", "m")
        .unwrap()
        .unwrap();
    assert_eq!(
        put.url,
        "https://github.com/octo/devlore-scratch/blob/devlore-assets/issues/4/qa/a%20b.png?raw=true"
    );
    assert!(body_json(&script.requests()[1]).get("sha").is_none());
    // Taken: nothing written.
    assert_eq!(
        f.file_create("devlore-assets", "issues/4/qa/a b.png", b"y", "m")
            .unwrap(),
        None
    );
    // A directory: refused before any PUT.
    assert!(matches!(
        f.file_create("devlore-assets", "issues/4", b"y", "m"),
        Err(ForgeError::Invalid { .. })
    ));
    script.assert_done();
}
