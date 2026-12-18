//! The forge error type.
//!
//! No variant ever holds a token. Messages that came from a forge's response
//! body are scrubbed of the request's token by [`crate::http::HttpClient`]
//! before they get here, and [`Token`](crate::http::Token) itself prints as
//! `***`.

use std::fmt;
use std::time::Duration;

/// What kind of network failure a request hit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NetworkErrorKind {
    /// The request or the response timed out. The server may have acted on it.
    Timeout,
    /// The connection failed or was reset. The server may have acted on it.
    Connection,
    /// Anything else the HTTP stack reported (bad URL, TLS setup, ...).
    Other,
}

impl NetworkErrorKind {
    fn as_str(self) -> &'static str {
        match self {
            NetworkErrorKind::Timeout => "timeout",
            NetworkErrorKind::Connection => "connection error",
            NetworkErrorKind::Other => "network error",
        }
    }
}

/// Everything a [`Forge`](crate::Forge) call can fail with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ForgeError {
    /// The token was missing or rejected (HTTP 401).
    Unauthorized { message: String },
    /// The token is valid but not allowed to do this (HTTP 403 that is not a
    /// rate limit).
    Forbidden { message: String },
    /// The issue, PR, comment, label, ... doesn't exist (HTTP 404).
    NotFound { what: String },
    /// `merge` was called with a head that is no longer the PR's head.
    ///
    /// `actual` is the head the forge reported. When the forge refused the
    /// merge because the head did not match but the head read afterwards is
    /// `expected` again (it moved away and back), the head it saw is not
    /// known and `actual` is [`ForgeError::HEAD_MOVED_BACK`].
    HeadMoved { expected: String, actual: String },
    /// The forge refused to merge (conflicts, failing protection, closed PR).
    NotMergeable { message: String },
    /// The forge rejected the request (any other 4xx: 409, 422, ...).
    Rejected { status: u16, message: String },
    /// The forge failed (5xx). The server may have acted on the request.
    Server { status: u16, message: String },
    /// A rate limit that outlasted the retries, or one too long to wait for.
    RateLimited { retry_after: Option<Duration> },
    /// The request never got a response.
    Network {
        kind: NetworkErrorKind,
        message: String,
    },
    /// The response didn't have the expected shape.
    Decode { message: String },
    /// This backend can't do this.
    Unsupported { what: String },
    /// A caller mistake caught before any request (bad input, bad config).
    Invalid { message: String },
    /// The forge holds state that this write would clash with, and that a
    /// person has to resolve first (say, an unrelated pending review that
    /// Gitea would merge into the new one). Nothing more was posted (an
    /// earlier attempt in the same call may have) and nothing was deleted;
    /// the call can be retried once the state is resolved.
    Conflict { message: String },
}

/// Shorthand for `Result<T, ForgeError>`.
pub type Result<T, E = ForgeError> = std::result::Result<T, E>;

impl ForgeError {
    /// The `actual` of a [`ForgeError::HeadMoved`] whose head the forge saw
    /// is not known: the forge refused the merge for a head mismatch, but
    /// the head read afterwards matched the expected one again.
    pub const HEAD_MOVED_BACK: &'static str = "unknown (head changed and moved back)";

    /// Whether the server may have acted on the request even though it
    /// failed: a timeout, a connection error or a 5xx. A non-idempotent write
    /// that fails this way must be checked for before it's retried
    /// ([`crate::idempotent`]).
    pub fn is_ambiguous(&self) -> bool {
        matches!(
            self,
            ForgeError::Server { .. }
                | ForgeError::Network {
                    kind: NetworkErrorKind::Timeout | NetworkErrorKind::Connection,
                    ..
                }
        )
    }

    /// A `NotFound` for `what`.
    pub fn not_found(what: impl Into<String>) -> Self {
        ForgeError::NotFound { what: what.into() }
    }

    /// An `Invalid` with `message`.
    pub fn invalid(message: impl Into<String>) -> Self {
        ForgeError::Invalid {
            message: message.into(),
        }
    }

    /// A `Decode` with `message`.
    pub fn decode(message: impl fmt::Display) -> Self {
        ForgeError::Decode {
            message: message.to_string(),
        }
    }
}

impl fmt::Display for ForgeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ForgeError::Unauthorized { message } => {
                write!(f, "401 Unauthorized: {}", or(message, "token rejected"))
            }
            ForgeError::Forbidden { message } => {
                write!(f, "403 Forbidden: {}", or(message, "not allowed"))
            }
            ForgeError::NotFound { what } => write!(f, "not found: {what}"),
            ForgeError::HeadMoved { expected, actual } => write!(
                f,
                "the PR head moved: expected {expected}, but the head is {actual}"
            ),
            ForgeError::NotMergeable { message } => write!(f, "not mergeable: {message}"),
            ForgeError::Rejected { status, message } => {
                write!(f, "rejected by the forge ({status}): {message}")
            }
            ForgeError::Server { status, message } => {
                write!(f, "forge server error ({status}): {message}")
            }
            ForgeError::RateLimited { retry_after } => match retry_after {
                Some(wait) => write!(f, "rate limited; retry after {}s", wait.as_secs()),
                None => write!(f, "rate limited"),
            },
            ForgeError::Network { kind, message } => write!(f, "{}: {message}", kind.as_str()),
            ForgeError::Decode { message } => write!(f, "unexpected response: {message}"),
            ForgeError::Unsupported { what } => write!(f, "not supported by this forge: {what}"),
            ForgeError::Invalid { message } => f.write_str(message),
            ForgeError::Conflict { message } => write!(f, "conflict: {message}"),
        }
    }
}

fn or<'a>(message: &'a str, fallback: &'a str) -> &'a str {
    if message.is_empty() {
        fallback
    } else {
        message
    }
}

impl std::error::Error for ForgeError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ambiguous_failures_are_timeouts_connection_errors_and_5xx() {
        let timeout = ForgeError::Network {
            kind: NetworkErrorKind::Timeout,
            message: String::new(),
        };
        let reset = ForgeError::Network {
            kind: NetworkErrorKind::Connection,
            message: String::new(),
        };
        let other = ForgeError::Network {
            kind: NetworkErrorKind::Other,
            message: String::new(),
        };
        let server = ForgeError::Server {
            status: 502,
            message: String::new(),
        };
        let rejected = ForgeError::Rejected {
            status: 422,
            message: String::new(),
        };
        assert!(timeout.is_ambiguous());
        assert!(reset.is_ambiguous());
        assert!(server.is_ambiguous());
        assert!(!other.is_ambiguous());
        assert!(!rejected.is_ambiguous());
        assert!(!ForgeError::RateLimited { retry_after: None }.is_ambiguous());
    }

    #[test]
    fn head_moved_names_both_shas() {
        let e = ForgeError::HeadMoved {
            expected: "def".into(),
            actual: "abc".into(),
        };
        assert_eq!(
            e.to_string(),
            "the PR head moved: expected def, but the head is abc"
        );
    }

    #[test]
    fn unauthorized_matches_auth_check_status_column() {
        let e = ForgeError::Unauthorized {
            message: String::new(),
        };
        assert_eq!(e.to_string(), "401 Unauthorized: token rejected");
    }
}
