//! Recorded or scripted HTTP for backend unit tests.
//!
//! A [`ScriptedTransport`] holds an ordered list of expected requests and
//! the reply to each. Every request must match the next step (method and
//! path); a request out of script fails with a network error of kind
//! `Other`, which the client never retries, so the test fails with a clear
//! message. Every request is recorded, headers included, so tests can
//! assert on `If-None-Match`, bodies, or that `Authorization` was sent.
//!
//! ```
//! use std::sync::Arc;
//! use devlore_forge::http::{HttpClient, Method, Reply, RetryPolicy, ScriptedTransport};
//!
//! let script = Arc::new(ScriptedTransport::new());
//! script
//!     .expect(Method::Get, "/api/v1/user", Reply::status(502))
//!     .expect(Method::Get, "/api/v1/user", Reply::json(200, serde_json::json!({"login": "agent"})));
//! let client = HttpClient::new(script.clone(), "http://gitea.test/api/v1")
//!     .with_policy(RetryPolicy::instant());
//! let user: serde_json::Value = client.get_json("/user").unwrap();
//! assert_eq!(user["login"], "agent");
//! script.assert_done();
//! ```

use std::collections::VecDeque;
use std::sync::Mutex;

use serde::Deserialize;

use super::{Method, Request, Response, Transport, TransportError};

/// What a scripted step answers with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reply {
    /// A response with any status.
    Response(Response),
    /// No response: a timeout, connection error, ...
    Fail(TransportError),
}

impl Reply {
    /// An empty response with `status`.
    pub fn status(status: u16) -> Self {
        Reply::Response(Response {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        })
    }

    /// A JSON response.
    pub fn json(status: u16, body: serde_json::Value) -> Self {
        Reply::Response(Response {
            status,
            headers: vec![("content-type".into(), "application/json".into())],
            body: serde_json::to_vec(&body).expect("JSON serializes"),
        })
    }

    /// A text response.
    pub fn text(status: u16, body: &str) -> Self {
        Reply::Response(Response {
            status,
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
        })
    }

    /// A timeout: the request may have reached the server.
    pub fn timeout() -> Self {
        Reply::Fail(TransportError::timeout("operation timed out (scripted)"))
    }

    /// A connection reset.
    pub fn reset() -> Self {
        Reply::Fail(TransportError::connection(
            "connection reset by peer (scripted)",
        ))
    }

    /// Adds a response header (name lowercased). No effect on a failure.
    pub fn with_header(mut self, name: &str, value: &str) -> Self {
        if let Reply::Response(response) = &mut self {
            response
                .headers
                .push((name.to_ascii_lowercase(), value.to_string()));
        }
        self
    }
}

#[derive(Debug, Clone)]
struct Step {
    method: Method,
    path: String,
    reply: Reply,
}

#[derive(Debug, Default)]
struct State {
    steps: VecDeque<Step>,
    seen: Vec<Request>,
}

/// A transport that answers from a script. See the module docs.
#[derive(Debug, Default)]
pub struct ScriptedTransport {
    state: Mutex<State>,
}

/// One step of a recording file: see [`ScriptedTransport::from_recording`].
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RecordedStep {
    method: String,
    path: String,
    #[serde(default)]
    status: Option<u16>,
    #[serde(default)]
    headers: std::collections::BTreeMap<String, String>,
    /// A JSON body.
    #[serde(default)]
    body: Option<serde_json::Value>,
    /// A text body, instead of `body`.
    #[serde(default)]
    text: Option<String>,
    /// `timeout` or `reset` instead of a response.
    #[serde(default)]
    error: Option<String>,
}

impl ScriptedTransport {
    pub fn new() -> Self {
        Self::default()
    }

    /// Loads a recording: a JSON array of steps, each
    /// `{"method": "GET", "path": "/repos/o/r/issues/1", "status": 200,
    /// "headers": {"etag": "\"x\""}, "body": {…}}`, or `"text": "…"` for a
    /// non-JSON body, or `"error": "timeout" | "reset"` for no response.
    pub fn from_recording(json: &str) -> Result<Self, String> {
        let steps: Vec<RecordedStep> =
            serde_json::from_str(json).map_err(|e| format!("bad recording: {e}"))?;
        let script = ScriptedTransport::new();
        for step in steps {
            let method = match step.method.to_ascii_uppercase().as_str() {
                "GET" => Method::Get,
                "POST" => Method::Post,
                "PUT" => Method::Put,
                "PATCH" => Method::Patch,
                "DELETE" => Method::Delete,
                other => return Err(format!("bad method `{other}` in recording")),
            };
            let mut reply = match (step.error.as_deref(), step.status) {
                (Some("timeout"), _) => Reply::timeout(),
                (Some("reset"), _) => Reply::reset(),
                (Some(other), _) => return Err(format!("bad error `{other}` in recording")),
                (None, None) => return Err(format!("step {} has no status", step.path)),
                (None, Some(status)) => match (step.body, step.text) {
                    (Some(body), _) => Reply::json(status, body),
                    (None, Some(text)) => Reply::text(status, &text),
                    (None, None) => Reply::status(status),
                },
            };
            for (name, value) in &step.headers {
                reply = reply.with_header(name, value);
            }
            script.expect(method, &step.path, reply);
        }
        Ok(script)
    }

    /// Appends a step: the next request must be `method` on `path`, and gets
    /// `reply`. `path` is the URL's path, with the query when it has a `?`
    /// (otherwise the query is not compared), or a whole URL when it starts
    /// with `http`.
    pub fn expect(&self, method: Method, path: &str, reply: Reply) -> &Self {
        self.lock().steps.push_back(Step {
            method,
            path: path.to_string(),
            reply,
        });
        self
    }

    /// Every request received so far, in order.
    pub fn requests(&self) -> Vec<Request> {
        self.lock().seen.clone()
    }

    /// Steps not yet used.
    pub fn remaining(&self) -> usize {
        self.lock().steps.len()
    }

    /// Panics unless every step was used.
    pub fn assert_done(&self) {
        let state = self.lock();
        assert!(
            state.steps.is_empty(),
            "{} scripted request(s) never came, next: {} {}",
            state.steps.len(),
            state.steps[0].method,
            state.steps[0].path
        );
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// Whether `url` matches a step's `path` (see [`ScriptedTransport::expect`]).
fn matches(expected: &str, url: &str) -> bool {
    if expected.starts_with("http://") || expected.starts_with("https://") {
        return expected == url;
    }
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    if expected.contains('?') {
        let actual = match parsed.query() {
            Some(q) => format!("{}?{q}", parsed.path()),
            None => parsed.path().to_string(),
        };
        actual == expected
    } else {
        parsed.path() == expected
    }
}

impl Transport for ScriptedTransport {
    fn send(&self, request: &Request) -> Result<Response, TransportError> {
        let mut state = self.lock();
        state.seen.push(request.clone());
        let Some(step) = state.steps.front() else {
            return Err(TransportError::other(format!(
                "scripted transport: unexpected request {} {} (the script is used up)",
                request.method, request.url
            )));
        };
        if step.method != request.method || !matches(&step.path, &request.url) {
            return Err(TransportError::other(format!(
                "scripted transport: expected {} {}, got {} {}",
                step.method, step.path, request.method, request.url
            )));
        }
        let step = state.steps.pop_front().expect("checked above");
        match step.reply {
            Reply::Response(response) => Ok(response),
            Reply::Fail(error) => Err(error),
        }
    }
}
