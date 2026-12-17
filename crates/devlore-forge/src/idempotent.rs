//! Idempotent writes keyed by event id (forge.md: "Writes are idempotent";
//! issue #9 AC3).
//!
//! A POST that times out may still have created the comment. Re-posting
//! would write the event twice, so after an ambiguous failure (timeout,
//! connection reset, 5xx) [`create_once`] first looks for a comment carrying
//! the event id, returns it if found, and only re-posts if it isn't there.
//! The common path is one POST: the lookup runs only on a retry.
//!
//! Every backend's `comment_create` goes through this, and so does
//! `FakeForge`'s, so the contract suite exercises the same path.
//!
//! The POST itself must not be auto-retried by [`HttpClient::send`]: send it
//! as a plain `Method::Post` request (the default for POST), never marked
//! [`Request::idempotent`](crate::http::Request::idempotent).
//!
//! [`HttpClient::send`]: crate::http::HttpClient::send

use crate::error::Result;
use crate::http::RetryPolicy;
use crate::types::Comment;

/// Runs `post`; on an ambiguous failure, and only when the write carries an
/// `event_id`, waits the policy's backoff, asks `find` for a comment with
/// that id, and returns it if found, otherwise posts again. Up to
/// `policy.max_retries` retries. If the last retry also fails ambiguously,
/// `find` runs once more before the error is returned: that last POST may
/// have landed too. Other failures, and ambiguous failures of a write
/// without an event id, are returned as they are.
///
/// If `find` itself fails, the POST's own ambiguous error is returned, not
/// the lookup's: what the caller needs to know is that the write may or may
/// not have landed, not that a list call failed afterwards.
pub fn create_once<T>(
    policy: &RetryPolicy,
    event_id: Option<&str>,
    mut post: impl FnMut() -> Result<T>,
    mut find: impl FnMut(&str) -> Result<Option<T>>,
) -> Result<T> {
    let mut attempt = 0;
    loop {
        let error = match post() {
            Ok(created) => return Ok(created),
            Err(e) => e,
        };
        let Some(id) = event_id else {
            return Err(error);
        };
        if !error.is_ambiguous() {
            return Err(error);
        }
        if attempt >= policy.max_retries {
            // The last POST may have been stored even though its response
            // was lost: look once more before giving up.
            policy.sleep(policy.backoff(attempt));
            return match find(id) {
                Ok(Some(existing)) => Ok(existing),
                Ok(None) | Err(_) => Err(error),
            };
        }
        policy.sleep(policy.backoff(attempt));
        match find(id) {
            Ok(Some(existing)) => return Ok(existing),
            Ok(None) => {}
            // Can't tell whether the POST landed: re-posting could write
            // the event twice, so stop with the POST's ambiguous error.
            Err(_) => return Err(error),
        }
        attempt += 1;
    }
}

/// The first comment carrying `event_id` in its marker: the `find` most
/// backends pass to [`create_once`] after listing the comments.
pub fn find_by_event_id(comments: Vec<Comment>, event_id: &str) -> Option<Comment> {
    comments
        .into_iter()
        .find(|c| c.event_id().as_deref() == Some(event_id))
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::sync::Arc;

    use serde::Deserialize;
    use serde_json::json;

    use super::*;
    use crate::error::{ForgeError, NetworkErrorKind};
    use crate::http::{HttpClient, Method, Reply, ScriptedTransport};

    const EV: &str = "ev_01JAAAAAAAAAAAAAAAAAAAAAAA";

    fn timeout() -> ForgeError {
        ForgeError::Network {
            kind: NetworkErrorKind::Timeout,
            message: "t".into(),
        }
    }

    #[test]
    fn success_costs_one_post_and_no_lookup() {
        let finds = RefCell::new(0);
        let got = create_once(
            &RetryPolicy::instant(),
            Some(EV),
            || Ok(1),
            |_| {
                *finds.borrow_mut() += 1;
                Ok(None)
            },
        )
        .unwrap();
        assert_eq!(got, 1);
        assert_eq!(*finds.borrow(), 0);
    }

    #[test]
    fn ambiguous_failure_returns_the_existing_write() {
        let posts = RefCell::new(0);
        let got = create_once(
            &RetryPolicy::instant(),
            Some(EV),
            || {
                *posts.borrow_mut() += 1;
                Err::<u32, _>(timeout())
            },
            |id| {
                assert_eq!(id, EV);
                Ok(Some(7))
            },
        )
        .unwrap();
        assert_eq!(got, 7);
        assert_eq!(*posts.borrow(), 1);
    }

    #[test]
    fn not_found_after_failure_posts_again() {
        let posts = RefCell::new(0);
        let got = create_once(
            &RetryPolicy::instant(),
            Some(EV),
            || {
                *posts.borrow_mut() += 1;
                if *posts.borrow() == 1 {
                    Err(ForgeError::Server {
                        status: 502,
                        message: String::new(),
                    })
                } else {
                    Ok(2)
                }
            },
            |_| Ok(None),
        )
        .unwrap();
        assert_eq!(got, 2);
        assert_eq!(*posts.borrow(), 2);
    }

    #[test]
    fn without_event_id_or_on_clear_failures_nothing_is_retried() {
        let posts = RefCell::new(0);
        let post = || {
            *posts.borrow_mut() += 1;
            Err::<u32, _>(timeout())
        };
        assert!(create_once(&RetryPolicy::instant(), None, post, |_| Ok(None)).is_err());
        assert_eq!(*posts.borrow(), 1);

        let posts = RefCell::new(0);
        let err = create_once(
            &RetryPolicy::instant(),
            Some(EV),
            || {
                *posts.borrow_mut() += 1;
                Err::<u32, _>(ForgeError::Rejected {
                    status: 422,
                    message: String::new(),
                })
            },
            |_| Ok(None),
        )
        .unwrap_err();
        assert!(matches!(err, ForgeError::Rejected { .. }));
        assert_eq!(*posts.borrow(), 1);
    }

    #[test]
    fn gives_up_after_max_retries() {
        let posts = RefCell::new(0);
        let finds = RefCell::new(0);
        let err = create_once(
            &RetryPolicy::instant(),
            Some(EV),
            || {
                *posts.borrow_mut() += 1;
                Err::<u32, _>(timeout())
            },
            |_| {
                *finds.borrow_mut() += 1;
                Ok(None)
            },
        )
        .unwrap_err();
        assert!(err.is_ambiguous());
        assert_eq!(*posts.borrow(), 4);
        // One lookup after each failed POST, the last included.
        assert_eq!(*finds.borrow(), 4);
    }

    #[test]
    fn last_retry_that_landed_is_found_not_reported_as_failure() {
        let posts = RefCell::new(0);
        let got = create_once(
            &RetryPolicy::instant(),
            Some(EV),
            || {
                *posts.borrow_mut() += 1;
                Err::<u32, _>(timeout())
            },
            // Only the final POST was stored: found after the last failure.
            |_| Ok((*posts.borrow() == 4).then_some(9)),
        )
        .unwrap();
        assert_eq!(got, 9);
        assert_eq!(*posts.borrow(), 4);
    }

    #[test]
    fn a_failing_lookup_returns_the_posts_ambiguous_error() {
        // The lookup after the first failure errors: no re-post, and the
        // caller sees the POST's timeout, not the lookup's 403.
        let posts = RefCell::new(0);
        let err = create_once(
            &RetryPolicy::instant(),
            Some(EV),
            || {
                *posts.borrow_mut() += 1;
                Err::<u32, _>(timeout())
            },
            |_| {
                Err(ForgeError::Forbidden {
                    message: "lookup".into(),
                })
            },
        )
        .unwrap_err();
        assert_eq!(err, timeout());
        assert_eq!(*posts.borrow(), 1);

        // The same for the final lookup, after the retries are used up.
        let posts = RefCell::new(0);
        let finds = RefCell::new(0);
        let err = create_once(
            &RetryPolicy::instant(),
            Some(EV),
            || {
                *posts.borrow_mut() += 1;
                Err::<u32, _>(timeout())
            },
            |_| {
                *finds.borrow_mut() += 1;
                if *finds.borrow() == 4 {
                    Err(ForgeError::Server {
                        status: 500,
                        message: "lookup".into(),
                    })
                } else {
                    Ok(None)
                }
            },
        )
        .unwrap_err();
        assert_eq!(err, timeout());
        assert_eq!(*posts.borrow(), 4);
    }

    // The "Flaky network" data scenario over recorded HTTP, the way a
    // backend wires it: POST through the client, list comments to find.

    #[derive(Deserialize)]
    struct RawComment {
        id: u64,
        body: String,
    }

    fn post_comment(client: &HttpClient, body: &str) -> Result<RawComment> {
        client.send_json(
            Method::Post,
            "/repos/o/r/issues/5/comments",
            &json!({ "body": body }),
        )
    }

    fn find(client: &HttpClient, id: &str) -> Result<Option<RawComment>> {
        let all: Vec<RawComment> = client.get_all("/repos/o/r/issues/5/comments")?;
        Ok(all
            .into_iter()
            .find(|c| crate::comment::event_id(&c.body).as_deref() == Some(id)))
    }

    fn body() -> String {
        format!("<!-- devlore:v1 {{\"id\":\"{EV}\",\"kind\":\"review\"}} -->\nhello")
    }

    // [#9-AC3]
    #[test]
    fn flaky_network_post_accepted_then_timeout_is_not_reposted() {
        let script = Arc::new(ScriptedTransport::new());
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
                    json!([{"id": 1, "body": "other"}, {"id": 2, "body": body()}]),
                ),
            );
        let client = HttpClient::new(script.clone(), "http://g.test/api/v1")
            .with_policy(RetryPolicy::instant());
        let got = create_once(
            client.policy(),
            Some(EV),
            || post_comment(&client, &body()),
            |id| find(&client, id),
        )
        .unwrap();
        assert_eq!(got.id, 2);
        script.assert_done();
        let posts = script
            .requests()
            .iter()
            .filter(|r| r.method == Method::Post)
            .count();
        assert_eq!(posts, 1);
    }

    // [#9-AC3]
    #[test]
    fn flaky_network_502_then_success_posts_once_more() {
        let script = Arc::new(ScriptedTransport::new());
        script
            .expect(
                Method::Post,
                "/api/v1/repos/o/r/issues/5/comments",
                Reply::status(502),
            )
            .expect(
                Method::Get,
                "/api/v1/repos/o/r/issues/5/comments",
                Reply::json(200, json!([{"id": 1, "body": "other"}])),
            )
            .expect(
                Method::Post,
                "/api/v1/repos/o/r/issues/5/comments",
                Reply::json(201, json!({"id": 3, "body": body()})),
            );
        let client = HttpClient::new(script.clone(), "http://g.test/api/v1")
            .with_policy(RetryPolicy::instant());
        let got = create_once(
            client.policy(),
            Some(EV),
            || post_comment(&client, &body()),
            |id| find(&client, id),
        )
        .unwrap();
        assert_eq!(got.id, 3);
        script.assert_done();
    }
}
