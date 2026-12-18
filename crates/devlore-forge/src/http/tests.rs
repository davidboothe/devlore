use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::json;

use super::*;

const SECRET: &str = "ghp_supersecretvalue123";

fn make_client(script: &Arc<ScriptedTransport>) -> (HttpClient, SleepLog) {
    let (policy, sleeps) = RetryPolicy::recording();
    let client = HttpClient::new(script.clone(), "https://api.example.test/api/v1/")
        .with_token("Bearer", Token::new(SECRET))
        .with_header("Accept", "application/json")
        .with_policy(policy);
    (client, sleeps)
}

fn secs(list: &SleepLog) -> Vec<u64> {
    list.lock().unwrap().iter().map(Duration::as_secs).collect()
}

#[test]
fn token_never_prints() {
    let token = Token::new(format!("  {SECRET}\n"));
    assert_eq!(token.expose(), SECRET);
    assert_eq!(format!("{token}"), "***");
    assert_eq!(format!("{token:?}"), "Token(***)");
    let script = Arc::new(ScriptedTransport::new());
    let (client, _) = make_client(&script);
    assert!(!format!("{client:?}").contains(SECRET));
    let request = Request::new(Method::Get, "https://x.test/")
        .header("Authorization", format!("token {SECRET}"))
        .header("X-Api-Token", SECRET);
    assert!(!format!("{request:?}").contains(SECRET));
    assert!(!request.describe().contains(SECRET));
}

#[test]
fn token_hash_is_stable_and_not_the_token() {
    let token = Token::new(SECRET);
    assert_eq!(token.sha256_hex().len(), 64);
    assert_eq!(token.sha256_hex(), Token::new(SECRET).sha256_hex());
    assert!(!token.sha256_hex().contains(SECRET));
}

#[test]
fn sends_token_and_default_headers() {
    let script = Arc::new(ScriptedTransport::new());
    script.expect(
        Method::Get,
        "/api/v1/user",
        Reply::json(200, json!({"login": "a"})),
    );
    let (client, _) = make_client(&script);
    let _: serde_json::Value = client.get_json("user").unwrap();
    let sent = &script.requests()[0];
    assert_eq!(sent.url, "https://api.example.test/api/v1/user");
    assert_eq!(sent.auth.as_ref().unwrap().token.expose(), SECRET);
    assert_eq!(sent.auth.as_ref().unwrap().scheme, "Bearer");
    assert_eq!(sent.header_value("accept"), Some("application/json"));
}

#[test]
fn get_retries_5xx_and_timeouts_with_exponential_backoff() {
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(Method::Get, "/api/v1/user", Reply::status(502))
        .expect(Method::Get, "/api/v1/user", Reply::timeout())
        .expect(Method::Get, "/api/v1/user", Reply::reset())
        .expect(Method::Get, "/api/v1/user", Reply::json(200, json!({})));
    let (client, sleeps) = make_client(&script);
    let _: serde_json::Value = client.get_json("/user").unwrap();
    script.assert_done();
    assert_eq!(secs(&sleeps), [1, 2, 4]);
}

#[test]
fn gives_up_after_three_retries() {
    let script = Arc::new(ScriptedTransport::new());
    for _ in 0..4 {
        script.expect(Method::Get, "/api/v1/user", Reply::status(503));
    }
    let (client, sleeps) = make_client(&script);
    let err = client.get_json::<serde_json::Value>("/user").unwrap_err();
    assert!(
        matches!(err, ForgeError::Server { status: 503, .. }),
        "{err:?}"
    );
    script.assert_done();
    assert_eq!(sleeps.lock().unwrap().len(), 3);
}

#[test]
fn other_4xx_are_never_retried() {
    for (status, check) in [
        (400u16, "rejected"),
        (401, "unauthorized"),
        (403, "forbidden"),
        (404, "not found"),
        (409, "rejected"),
        (422, "rejected"),
    ] {
        let script = Arc::new(ScriptedTransport::new());
        script.expect(
            Method::Get,
            "/api/v1/x",
            Reply::json(status, json!({"message": "nope"})),
        );
        let (client, sleeps) = make_client(&script);
        let err = client.get_json::<serde_json::Value>("/x").unwrap_err();
        let kind = match err {
            ForgeError::Rejected { .. } => "rejected",
            ForgeError::Unauthorized { .. } => "unauthorized",
            ForgeError::Forbidden { .. } => "forbidden",
            ForgeError::NotFound { .. } => "not found",
            other => panic!("{status}: {other:?}"),
        };
        assert_eq!(kind, check, "status {status}");
        assert!(sleeps.lock().unwrap().is_empty(), "status {status} slept");
        script.assert_done();
    }
}

#[test]
fn rate_limit_429_honours_retry_after() {
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/x",
            Reply::status(429).with_header("Retry-After", "7"),
        )
        .expect(Method::Get, "/api/v1/x", Reply::json(200, json!([])));
    let (client, sleeps) = make_client(&script);
    let _: serde_json::Value = client.get_json("/x").unwrap();
    assert_eq!(secs(&sleeps), [7]);
}

#[test]
fn github_secondary_limit_is_a_403_with_retry_after() {
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Post,
            "/api/v1/x",
            Reply::json(403, json!({"message": "secondary rate limit"}))
                .with_header("retry-after", "3"),
        )
        .expect(Method::Post, "/api/v1/x", Reply::json(201, json!({})));
    let (client, sleeps) = make_client(&script);
    // A POST is retried on a rate limit: the forge didn't act on it.
    let _: serde_json::Value = client.send_json(Method::Post, "/x", &json!({})).unwrap();
    assert_eq!(secs(&sleeps), [3]);
}

#[test]
fn secondary_limit_without_retry_after_is_recognized_only_when_configured() {
    let body = json!({"message": "You have exceeded a secondary rate limit."});
    // Not configured (Gitea): a bare 403 is Forbidden, not retried.
    let script = Arc::new(ScriptedTransport::new());
    script.expect(Method::Get, "/api/v1/x", Reply::json(403, body.clone()));
    let (client, sleeps) = make_client(&script);
    let err = client.get_json::<serde_json::Value>("/x").unwrap_err();
    assert!(matches!(err, ForgeError::Forbidden { .. }), "{err:?}");
    assert!(secs(&sleeps).is_empty());

    // Configured: waited out with the configured wait, on 403 and 429.
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(Method::Get, "/api/v1/x", Reply::json(403, body.clone()))
        .expect(Method::Get, "/api/v1/x", Reply::json(429, body))
        .expect(Method::Get, "/api/v1/x", Reply::json(200, json!([])));
    let (client, sleeps) = make_client(&script);
    let client = client.with_secondary_rate_limit(Duration::from_secs(60));
    let _: serde_json::Value = client.get_json("/x").unwrap();
    assert_eq!(secs(&sleeps), [60, 60]);
    script.assert_done();
}

#[test]
fn secondary_limit_with_a_spent_primary_limit_waits_until_the_later_reset() {
    let reset = || {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        (now + 120).to_string()
    };
    let limited = || {
        Reply::json(
            403,
            json!({"message": "You have exceeded a secondary rate limit."}),
        )
        .with_header("x-ratelimit-remaining", "0")
        .with_header("x-ratelimit-reset", &reset())
    };
    // Within max_wait: waited out until the reset, not the 60s fallback.
    let script = Arc::new(ScriptedTransport::new());
    script.expect(Method::Get, "/api/v1/x", limited()).expect(
        Method::Get,
        "/api/v1/x",
        Reply::json(200, json!([])),
    );
    let (mut policy, sleeps) = RetryPolicy::recording();
    policy.max_wait = Duration::from_secs(300);
    let client = HttpClient::new(script.clone(), "https://api.example.test/api/v1/")
        .with_policy(policy)
        .with_secondary_rate_limit(Duration::from_secs(60));
    let _: serde_json::Value = client.get_json("/x").unwrap();
    let waited = secs(&sleeps);
    assert_eq!(waited.len(), 1);
    assert!((115..=120).contains(&waited[0]), "{waited:?}");
    script.assert_done();

    // Beyond max_wait (60s): given up, with the reset wait reported.
    let script = Arc::new(ScriptedTransport::new());
    script.expect(Method::Get, "/api/v1/x", limited());
    let (client, sleeps) = make_client(&script);
    let client = client.with_secondary_rate_limit(Duration::from_secs(60));
    match client.get_json::<serde_json::Value>("/x").unwrap_err() {
        ForgeError::RateLimited {
            retry_after: Some(wait),
        } => assert!(wait > Duration::from_secs(60), "{wait:?}"),
        other => panic!("expected RateLimited, got {other:?}"),
    }
    assert!(sleeps.lock().unwrap().is_empty());
}

#[test]
fn primary_limit_waits_until_reset_or_gives_up_when_too_long() {
    let script = Arc::new(ScriptedTransport::new());
    script.expect(
        Method::Get,
        "/api/v1/x",
        Reply::status(403)
            .with_header("x-ratelimit-remaining", "0")
            .with_header("x-ratelimit-reset", "99999999999"),
    );
    let (client, sleeps) = make_client(&script);
    let err = client.get_json::<serde_json::Value>("/x").unwrap_err();
    assert!(
        matches!(
            err,
            ForgeError::RateLimited {
                retry_after: Some(_)
            }
        ),
        "{err:?}"
    );
    assert!(sleeps.lock().unwrap().is_empty());
}

#[test]
fn post_is_not_retried_after_an_ambiguous_failure() {
    let script = Arc::new(ScriptedTransport::new());
    script.expect(Method::Post, "/api/v1/x", Reply::status(502));
    let (client, sleeps) = make_client(&script);
    let err = client
        .send_json::<serde_json::Value>(Method::Post, "/x", &json!({}))
        .unwrap_err();
    assert!(err.is_ambiguous());
    assert!(sleeps.lock().unwrap().is_empty());

    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(Method::Post, "/api/v1/x", Reply::status(502))
        .expect(Method::Post, "/api/v1/x", Reply::status(204));
    let (client, _) = make_client(&script);
    client
        .send(client.request(Method::Post, "/x").idempotent())
        .unwrap();
    script.assert_done();
}

#[test]
fn not_modified_is_returned_to_the_caller() {
    let script = Arc::new(ScriptedTransport::new());
    script.expect(Method::Get, "/api/v1/x", Reply::status(304));
    let (client, _) = make_client(&script);
    let response = client
        .send(
            client
                .request(Method::Get, "/x")
                .header("If-None-Match", "\"e\""),
        )
        .unwrap();
    assert_eq!(response.status, 304);
}

#[test]
fn get_all_follows_link_headers() {
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/items?limit=2",
            Reply::json(200, json!([1, 2])).with_header(
                "Link",
                "<https://api.example.test/api/v1/items?limit=2&page=2>; rel=\"next\", \
                 <https://api.example.test/api/v1/items?limit=2&page=3>; rel=\"last\"",
            ),
        )
        .expect(
            Method::Get,
            "/api/v1/items?limit=2&page=2",
            Reply::json(200, json!([3, 4])).with_header(
                "link",
                "<https://api.example.test/api/v1/items?limit=2&page=3>; rel=\"next\"",
            ),
        )
        .expect(
            Method::Get,
            "/api/v1/items?limit=2&page=3",
            Reply::json(200, json!([5])),
        );
    let (client, _) = make_client(&script);
    let items: Vec<u32> = client.get_all("/items?limit=2").unwrap();
    assert_eq!(items, [1, 2, 3, 4, 5]);
    script.assert_done();
}

#[test]
fn get_all_refuses_a_next_link_on_another_origin() {
    // Another host, another port, another scheme: each is a foreign origin,
    // and no request (so no token) goes there.
    for foreign in [
        "https://evil.example.test/api/v1/items?page=2",
        "https://api.example.test:8443/api/v1/items?page=2",
        "http://api.example.test/api/v1/items?page=2",
    ] {
        let script = Arc::new(ScriptedTransport::new());
        script.expect(
            Method::Get,
            "/api/v1/items",
            Reply::json(200, json!([1])).with_header("Link", &format!("<{foreign}>; rel=\"next\"")),
        );
        let (client, _) = make_client(&script);
        let err = client.get_all::<u32>("/items").unwrap_err();
        assert!(matches!(err, ForgeError::Decode { .. }), "{err:?}");
        assert!(err.to_string().contains("refusing to follow"), "{err}");
        let seen = script.requests();
        assert_eq!(seen.len(), 1, "{foreign}: {seen:?}");
        for request in &seen {
            assert!(
                request.url.starts_with("https://api.example.test/"),
                "{foreign}: a request went to {}",
                request.url
            );
        }
        script.assert_done();
    }
}

#[test]
fn next_page_url_allows_the_same_origin_with_an_explicit_default_port() {
    let script = Arc::new(ScriptedTransport::new());
    let (client, _) = make_client(&script);
    assert_eq!(
        client
            .next_page_url("https://api.example.test:443/api/v1/items?page=2")
            .unwrap(),
        "https://api.example.test:443/api/v1/items?page=2"
    );
    assert!(
        client
            .next_page_url("https://api.example.test.evil/x")
            .is_err()
    );
    assert!(client.next_page_url("https://user@evil.test/x").is_err());
}

#[test]
fn next_link_parsing() {
    assert_eq!(
        next_link("<https://a/x?page=1>; rel=\"prev\", <https://a/x?page=3>; rel=\"next\""),
        Some("https://a/x?page=3".to_string())
    );
    assert_eq!(next_link("<https://a/x?page=1>; rel=\"last\""), None);
    assert_eq!(next_link(""), None);
}

#[test]
fn logs_are_redacted_and_errors_scrubbed() {
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let sink = lines.clone();
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/x",
            Reply::json(401, json!({"message": format!("bad token {SECRET}")})),
        )
        .expect(
            Method::Get,
            "/api/v1/y",
            Reply::Fail(TransportError::timeout(format!("timed out {SECRET}"))),
        );
    let (client, _) = make_client(&script);
    let client = client
        .with_logger(Arc::new(move |l: &str| sink.lock().unwrap().push(l.into())))
        .with_policy(RetryPolicy {
            max_retries: 0,
            ..RetryPolicy::instant()
        });
    let err = client.get_json::<serde_json::Value>("/x").unwrap_err();
    assert_eq!(err.to_string(), "401 Unauthorized: bad token ***");
    let err = client.get_json::<serde_json::Value>("/y").unwrap_err();
    assert!(!err.to_string().contains(SECRET));
    assert!(!format!("{err:?}").contains(SECRET));
    let lines = lines.lock().unwrap();
    assert!(
        lines
            .iter()
            .any(|l| l.contains("authorization: Bearer ***"))
    );
    for line in lines.iter() {
        assert!(!line.contains(SECRET), "leaked in {line}");
    }
}

#[test]
fn error_messages_are_scrubbed_before_they_are_shortened() {
    // A token straddling the 300-character cut of an error message: scrubbed
    // first, so no part of it survives the cut.
    for pad in [280, 290, 295, 299] {
        let message = format!("{}{SECRET} and more", "x".repeat(pad));
        for body in [
            json!({ "message": message }),
            serde_json::Value::String(message.clone()),
        ] {
            let reply = match &body {
                serde_json::Value::String(text) => Reply::text(422, text),
                other => Reply::json(422, other.clone()),
            };
            let script = Arc::new(ScriptedTransport::new());
            script.expect(Method::Get, "/api/v1/x", reply);
            let (client, _) = make_client(&script);
            let err = client.get_json::<serde_json::Value>("/x").unwrap_err();
            let text = format!("{err} {err:?}");
            assert!(
                matches!(err, ForgeError::Rejected { status: 422, .. }),
                "{err:?}"
            );
            for piece in SECRET.as_bytes().windows(4) {
                let piece = std::str::from_utf8(piece).unwrap();
                assert!(
                    !text.contains(piece),
                    "pad {pad}: `{piece}` leaked in {text}"
                );
            }
            script.assert_done();
        }
    }
}

#[test]
fn decode_errors_scrub_the_token_from_the_quoted_body() {
    #[derive(Debug, serde::Deserialize)]
    #[allow(dead_code)]
    struct Shape {
        id: u64,
    }
    // A body echoing the token: at the start, straddling the 300-character
    // cut, and as the value serde rejects (serde quotes it).
    let padded = format!("{}{SECRET}", "x".repeat(280));
    let bodies = [
        json!({"echo": SECRET, "id": "nope"}),
        json!({"pad": padded, "id": "nope"}),
        json!({"id": SECRET}),
        json!([{"id": SECRET}]),
    ];
    for body in bodies {
        let script = Arc::new(ScriptedTransport::new());
        script
            .expect(Method::Get, "/api/v1/a", Reply::json(200, body.clone()))
            .expect(Method::Post, "/api/v1/b", Reply::json(200, body.clone()))
            .expect(Method::Get, "/api/v1/c", Reply::json(200, body.clone()))
            .expect(Method::Get, "/api/v1/d", Reply::json(200, body.clone()));
        let (client, _) = make_client(&script);
        let errors = [
            client.get_json::<Shape>("/a").unwrap_err(),
            client
                .send_json::<Shape>(Method::Post, "/b", &json!({}))
                .unwrap_err(),
            client.get_all::<Shape>("/c").unwrap_err(),
            client
                .json::<Shape>(&client.send(client.request(Method::Get, "/d")).unwrap())
                .unwrap_err(),
        ];
        for err in errors {
            assert!(matches!(err, ForgeError::Decode { .. }), "{err:?}");
            let text = format!("{err} {err:?}");
            assert!(!text.contains(SECRET), "leaked in {text}");
            assert!(!text.contains(&SECRET[..12]), "partly leaked in {text}");
        }
        script.assert_done();
    }
}

#[test]
fn recordings_load() {
    let script = ScriptedTransport::from_recording(
        r#"[
          {"method": "GET", "path": "/api/v1/x", "status": 200, "headers": {"ETag": "\"e1\""}, "body": {"a": 1}},
          {"method": "POST", "path": "/api/v1/y", "error": "timeout"}
        ]"#,
    )
    .unwrap();
    let script = Arc::new(script);
    let (client, _) = make_client(&script);
    let response = client.send(client.request(Method::Get, "/x")).unwrap();
    assert_eq!(response.header("etag"), Some("\"e1\""));
    let err = client.send(client.request(Method::Post, "/y")).unwrap_err();
    assert!(err.is_ambiguous());
    script.assert_done();
}

#[test]
fn out_of_script_requests_fail_without_retry() {
    let script = Arc::new(ScriptedTransport::new());
    script.expect(Method::Get, "/api/v1/x", Reply::status(200));
    let (client, sleeps) = make_client(&script);
    let err = client
        .send(client.request(Method::Get, "/other"))
        .unwrap_err();
    assert!(err.to_string().contains("expected GET /api/v1/x"), "{err}");
    assert!(sleeps.lock().unwrap().is_empty());
}

#[test]
fn fault_transport_accepts_then_loses_the_response() {
    let inner = Arc::new(ScriptedTransport::new());
    inner
        .expect(
            Method::Post,
            "/api/v1/c",
            Reply::json(201, json!({"id": 1})),
        )
        .expect(
            Method::Post,
            "/api/v1/c",
            Reply::json(201, json!({"id": 2})),
        );
    let fault = Arc::new(FaultTransport::new(inner.clone()));
    fault.accept_then_timeout(Method::Post, "/c");
    let client =
        HttpClient::new(fault.clone(), "https://x.test/api/v1").with_policy(RetryPolicy::instant());
    let err = client.send(client.request(Method::Post, "/c")).unwrap_err();
    assert!(err.is_ambiguous());
    assert_eq!(inner.remaining(), 1, "the server got the first POST");
    assert_eq!(fault.armed(), 0);
    let ok = client.send(client.request(Method::Post, "/c")).unwrap();
    assert_eq!(ok.status, 201);

    fault.fail_with_status(Method::Get, "/z", 502);
    let err = client
        .send(Request::new(Method::Get, "https://x.test/api/v1/z").idempotent())
        .err();
    // The GET is retried after the injected 502 and reaches the inner script,
    // which has nothing left: an out-of-script error.
    assert!(matches!(err, Some(ForgeError::Network { .. })), "{err:?}");
}

#[test]
fn get_all_pages_by_total_count_when_there_is_no_link() {
    // Gitea's labels: `X-Total-Count`, no `Link`.
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/labels?state=all&limit=2",
            Reply::json(200, json!([1, 2])).with_header("x-total-count", "5"),
        )
        .expect(
            Method::Get,
            "/api/v1/labels?state=all&limit=2&page=2",
            Reply::json(200, json!([3, 4])).with_header("x-total-count", "5"),
        )
        .expect(
            Method::Get,
            "/api/v1/labels?state=all&limit=2&page=3",
            Reply::json(200, json!([5])).with_header("x-total-count", "5"),
        );
    let (client, _) = make_client(&script);
    let all: Vec<u32> = client.get_all("/labels?state=all&limit=2").unwrap();
    assert_eq!(all, [1, 2, 3, 4, 5]);
    script.assert_done();
}

#[test]
fn get_all_fails_when_the_server_ignores_the_page_number() {
    // Every page is page 1 again: duplicates, never the total.
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/labels?limit=2",
            Reply::json(200, json!([1, 2])).with_header("x-total-count", "5"),
        )
        .expect(
            Method::Get,
            "/api/v1/labels?limit=2&page=2",
            Reply::json(200, json!([1, 2])).with_header("x-total-count", "5"),
        );
    let (client, _) = make_client(&script);
    let err = client.get_all::<u32>("/labels?limit=2").unwrap_err();
    assert!(
        matches!(&err, ForgeError::Decode { message } if message.contains("pagination")),
        "{err:?}"
    );
    script.assert_done();
}

#[test]
fn get_all_stops_at_the_total_or_an_empty_page() {
    // Everything in one page (Gitea's comments ignore `limit`): no more
    // requests.
    let script = Arc::new(ScriptedTransport::new());
    script.expect(
        Method::Get,
        "/api/v1/c?limit=2",
        Reply::json(200, json!([1, 2, 3])).with_header("x-total-count", "3"),
    );
    let (client, _) = make_client(&script);
    let all: Vec<u32> = client.get_all("/c?limit=2").unwrap();
    assert_eq!(all, [1, 2, 3]);
    script.assert_done();

    // A count that overstates (items deleted meanwhile), with no page size
    // in the path: an empty page ends it.
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/c",
            Reply::json(200, json!([1, 2])).with_header("x-total-count", "9"),
        )
        .expect(
            Method::Get,
            "/api/v1/c?page=2",
            Reply::json(200, json!([])).with_header("x-total-count", "9"),
        );
    let (client, _) = make_client(&script);
    let all: Vec<u32> = client.get_all("/c").unwrap();
    assert_eq!(all, [1, 2]);
    script.assert_done();

    // With the page size in the path, every page the count implies is read
    // (ceil(5 / 2) = 3), then an empty page past them ends it.
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/c?limit=2",
            Reply::json(200, json!([1, 2])).with_header("x-total-count", "5"),
        )
        .expect(
            Method::Get,
            "/api/v1/c?limit=2&page=2",
            Reply::json(200, json!([])).with_header("x-total-count", "5"),
        )
        .expect(
            Method::Get,
            "/api/v1/c?limit=2&page=3",
            Reply::json(200, json!([])).with_header("x-total-count", "5"),
        );
    let (client, _) = make_client(&script);
    let all: Vec<u32> = client.get_all("/c?limit=2").unwrap();
    assert_eq!(all, [1, 2]);
    script.assert_done();
}

#[test]
fn get_all_reads_past_an_empty_page_before_the_count_is_reached() {
    // Gitea filters some lists after paging them (other accounts' pending
    // reviews): page 2 is empty, page 3 still holds an item.
    let script = Arc::new(ScriptedTransport::new());
    script
        .expect(
            Method::Get,
            "/api/v1/r?limit=2",
            Reply::json(200, json!([1])).with_header("x-total-count", "6"),
        )
        .expect(
            Method::Get,
            "/api/v1/r?limit=2&page=2",
            Reply::json(200, json!([])).with_header("x-total-count", "6"),
        )
        .expect(
            Method::Get,
            "/api/v1/r?limit=2&page=3",
            Reply::json(200, json!([5])).with_header("x-total-count", "6"),
        )
        // Page 3 was the last the count implies, but it wasn't empty.
        .expect(
            Method::Get,
            "/api/v1/r?limit=2&page=4",
            Reply::json(200, json!([])).with_header("x-total-count", "6"),
        );
    let (client, _) = make_client(&script);
    let all: Vec<u32> = client.get_all("/r?limit=2").unwrap();
    assert_eq!(all, [1, 5]);
    script.assert_done();
}
