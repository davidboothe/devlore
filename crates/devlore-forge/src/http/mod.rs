//! The blocking HTTP layer every backend uses.
//!
//! - [`Transport`] sends one request and returns one response. The real one
//!   is [`ReqwestTransport`]; tests use [`ScriptedTransport`] (recorded or
//!   scripted HTTP) and [`FaultTransport`] (injects a failure in front of
//!   any transport, including a live one).
//! - [`HttpClient`] sits on top: base URL, token, default headers, retries
//!   with backoff, rate limits, error mapping, pagination and request
//!   logging with the `Authorization` header redacted.
//!
//! Tokens are [`Token`]s, which print as `***`, and the client scrubs the
//! token out of any error message taken from a response body.

mod fault;
mod reqwest_transport;
mod scripted;

use std::fmt;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::{Digest, Sha256};

pub use crate::error::NetworkErrorKind;
use crate::error::{ForgeError, Result};
pub use fault::FaultTransport;
pub use reqwest_transport::ReqwestTransport;
pub use scripted::{Reply, ScriptedTransport};

/// A secret token. `Debug` and `Display` print `***`; the only way to the
/// value is [`Token::expose`], which transports call to set the header.
#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

impl Token {
    /// Wraps a token, trimming surrounding whitespace (token files and
    /// `gh auth token` end in a newline).
    pub fn new(value: impl Into<String>) -> Self {
        Token(value.into().trim().to_string())
    }

    /// The token itself. Call this only to put it on the wire or in the
    /// keychain.
    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Whether the token is empty.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Hex SHA-256 of the token: a cache key (the GitHub ETag cache) that
    /// doesn't reveal it.
    pub fn sha256_hex(&self) -> String {
        hex(&Sha256::digest(self.0.as_bytes()))
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token(***)")
    }
}

impl fmt::Display for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("***")
    }
}

/// Lowercase hex of `bytes`.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// An HTTP method.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Method {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Patch => "PATCH",
            Method::Delete => "DELETE",
        }
    }

    /// GET, PUT, PATCH and DELETE are safe to repeat; POST is not.
    pub fn is_idempotent(self) -> bool {
        !matches!(self, Method::Post)
    }
}

impl fmt::Display for Method {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// How a request carries its token: `Authorization: <scheme> <token>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Auth {
    /// `Bearer` (GitHub, and accepted by Gitea) or `token` (Gitea).
    pub scheme: String,
    pub token: Token,
}

/// One HTTP request.
#[derive(Clone, PartialEq, Eq)]
pub struct Request {
    pub method: Method,
    /// The absolute URL.
    pub url: String,
    /// Headers other than `Authorization`, names as given.
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    /// Set by [`HttpClient::send`] from its token; transports turn it into
    /// the `Authorization` header.
    pub auth: Option<Auth>,
    /// Whether the client may resend the request after an ambiguous failure
    /// (timeout, connection error, 5xx). Defaults to
    /// [`Method::is_idempotent`]. Rate limits (429) are retried either way,
    /// because the forge didn't act on the request.
    pub retry_ambiguous: bool,
}

impl Request {
    /// A request with no headers and no body.
    pub fn new(method: Method, url: impl Into<String>) -> Self {
        Request {
            method,
            url: url.into(),
            headers: Vec::new(),
            body: None,
            auth: None,
            retry_ambiguous: method.is_idempotent(),
        }
    }

    /// Adds a header.
    pub fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// Sets a JSON body and `Content-Type: application/json`.
    pub fn json(mut self, body: &impl Serialize) -> Result<Self> {
        let bytes = serde_json::to_vec(body).map_err(ForgeError::decode)?;
        self.body = Some(bytes);
        Ok(self.header("Content-Type", "application/json"))
    }

    /// Marks a POST that is safe to repeat (adding a label, adding a
    /// dependency), so ambiguous failures are retried.
    pub fn idempotent(mut self) -> Self {
        self.retry_ambiguous = true;
        self
    }

    /// The first header named `name`, case-insensitively.
    pub fn header_value(&self, name: &str) -> Option<&str> {
        find_header(&self.headers, name)
    }

    /// The method, URL and headers for logs, with `Authorization` and any
    /// other credential header shown as `***`.
    pub fn describe(&self) -> String {
        let mut text = format!("{} {}", self.method, self.url);
        if let Some(auth) = &self.auth {
            text.push_str(&format!("\n  authorization: {} ***", auth.scheme));
        }
        for (name, value) in &self.headers {
            let value = if is_secret_header(name) {
                "***"
            } else {
                value.as_str()
            };
            text.push_str(&format!("\n  {}: {value}", name.to_ascii_lowercase()));
        }
        text
    }
}

impl fmt::Debug for Request {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.describe())
    }
}

/// Header names whose values are credentials.
fn is_secret_header(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    name == "authorization"
        || name == "proxy-authorization"
        || name == "cookie"
        || name.contains("token")
}

fn find_header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(n, _)| n.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

/// One HTTP response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    /// Header names lowercased.
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Response {
    /// The first header named `name`, case-insensitively.
    pub fn header(&self, name: &str) -> Option<&str> {
        find_header(&self.headers, name)
    }

    /// The body as text (lossy).
    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// The body parsed as JSON. The error quotes the start of the body: for
    /// a response to an authenticated request use [`HttpClient::json`],
    /// which scrubs the token out of it.
    pub fn json<T: DeserializeOwned>(&self) -> Result<T> {
        self.json_scrubbed(|text| text.to_string())
    }

    /// [`Response::json`], passing the error message through `scrub`: the
    /// body before it is cut short (so a token straddling the cut can't
    /// survive), then the whole message (serde quotes values it rejects).
    fn json_scrubbed<T: DeserializeOwned>(&self, scrub: impl Fn(&str) -> String) -> Result<T> {
        serde_json::from_slice(&self.body).map_err(|e| {
            let body = truncate(&scrub(&self.text()));
            ForgeError::decode(scrub(&format!("{e} in response body {body}")))
        })
    }

    /// The URL of the `rel="next"` page in the `Link` header.
    pub fn next_link(&self) -> Option<String> {
        next_link(self.header("link")?)
    }
}

/// The `rel="next"` URL in a `Link` header value
/// (`<https://…?page=2>; rel="next", <https://…?page=5>; rel="last"`).
pub fn next_link(link: &str) -> Option<String> {
    link.split(',').find_map(|part| {
        let mut pieces = part.split(';');
        let url = pieces.next()?.trim();
        let url = url.strip_prefix('<')?.strip_suffix('>')?;
        let is_next = pieces.any(|p| {
            let p = p.trim();
            p == "rel=\"next\"" || p == "rel=next"
        });
        is_next.then(|| url.to_string())
    })
}

/// A network failure: the request got no response.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransportError {
    pub kind: NetworkErrorKind,
    pub message: String,
}

impl TransportError {
    pub fn timeout(message: impl Into<String>) -> Self {
        TransportError {
            kind: NetworkErrorKind::Timeout,
            message: message.into(),
        }
    }

    pub fn connection(message: impl Into<String>) -> Self {
        TransportError {
            kind: NetworkErrorKind::Connection,
            message: message.into(),
        }
    }

    pub fn other(message: impl Into<String>) -> Self {
        TransportError {
            kind: NetworkErrorKind::Other,
            message: message.into(),
        }
    }
}

impl From<TransportError> for ForgeError {
    fn from(e: TransportError) -> Self {
        ForgeError::Network {
            kind: e.kind,
            message: e.message,
        }
    }
}

/// Sends one request and returns one response, whatever its status. No
/// retries, no error mapping: [`HttpClient`] does those.
pub trait Transport: Send + Sync {
    fn send(&self, request: &Request) -> std::result::Result<Response, TransportError>;
}

/// Sleeps between retries. Injectable so tests don't wait.
pub type Sleeper = Arc<dyn Fn(Duration) + Send + Sync>;

/// Receives request log lines (`--verbose`). Lines never hold a token.
pub type Logger = Arc<dyn Fn(&str) + Send + Sync>;

/// When and how long to wait before retrying.
#[derive(Clone)]
pub struct RetryPolicy {
    /// Retries after the first attempt.
    pub max_retries: u32,
    /// The first backoff; each retry doubles it.
    pub base_delay: Duration,
    /// The longest rate-limit wait devlore sits out. A longer
    /// `Retry-After` fails at once with `RateLimited`.
    pub max_wait: Duration,
    pub sleeper: Sleeper,
}

impl Default for RetryPolicy {
    /// Up to 3 retries, backing off 1s, 2s, 4s; rate limits up to 60s.
    fn default() -> Self {
        RetryPolicy {
            max_retries: 3,
            base_delay: Duration::from_secs(1),
            max_wait: Duration::from_secs(60),
            sleeper: Arc::new(std::thread::sleep),
        }
    }
}

impl fmt::Debug for RetryPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RetryPolicy")
            .field("max_retries", &self.max_retries)
            .field("base_delay", &self.base_delay)
            .field("max_wait", &self.max_wait)
            .finish_non_exhaustive()
    }
}

/// The waits a [`RetryPolicy::recording`] policy was asked to sleep.
pub type SleepLog = Arc<Mutex<Vec<Duration>>>;

impl RetryPolicy {
    /// The default policy without the sleeping: for tests.
    pub fn instant() -> Self {
        RetryPolicy {
            sleeper: Arc::new(|_| {}),
            ..RetryPolicy::default()
        }
    }

    /// Like [`RetryPolicy::instant`], and records every wait.
    pub fn recording() -> (Self, SleepLog) {
        let log: SleepLog = Arc::default();
        let sink = log.clone();
        let policy = RetryPolicy {
            sleeper: Arc::new(move |d| sink.lock().expect("sleep log").push(d)),
            ..RetryPolicy::default()
        };
        (policy, log)
    }

    /// The backoff before retry number `attempt + 1`: `base_delay * 2^attempt`.
    pub fn backoff(&self, attempt: u32) -> Duration {
        self.base_delay
            .saturating_mul(2u32.saturating_pow(attempt.min(16)))
    }

    /// Sleeps for `wait` through the sleeper.
    pub fn sleep(&self, wait: Duration) {
        (self.sleeper)(wait)
    }
}

/// A blocking client for one forge API, acting with one token.
#[derive(Clone)]
pub struct HttpClient {
    transport: Arc<dyn Transport>,
    base_url: String,
    auth: Option<Auth>,
    headers: Vec<(String, String)>,
    policy: RetryPolicy,
    logger: Option<Logger>,
    /// The wait for a secondary rate limit that names none
    /// ([`HttpClient::with_secondary_rate_limit`]); `None` when this forge
    /// has no such limit.
    secondary_limit_wait: Option<Duration>,
}

impl fmt::Debug for HttpClient {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpClient")
            .field("base_url", &self.base_url)
            .field("auth", &self.auth)
            .field("policy", &self.policy)
            .finish_non_exhaustive()
    }
}

/// The most pages [`HttpClient::get_all`] follows: a guard against a
/// `Link` loop.
const MAX_PAGES: usize = 1000;

impl HttpClient {
    /// A client for the API at `base_url` (e.g. `http://host:3000/api/v1` or
    /// `https://api.github.com`), with the default retry policy, no token
    /// and no logger.
    pub fn new(transport: Arc<dyn Transport>, base_url: impl Into<String>) -> Self {
        HttpClient {
            transport,
            base_url: base_url.into().trim_end_matches('/').to_string(),
            auth: None,
            headers: Vec::new(),
            policy: RetryPolicy::default(),
            logger: None,
            secondary_limit_wait: None,
        }
    }

    /// Sends `Authorization: <scheme> <token>` on every request.
    pub fn with_token(mut self, scheme: &str, token: Token) -> Self {
        self.auth = Some(Auth {
            scheme: scheme.to_string(),
            token,
        });
        self
    }

    /// Sends this header on every request (`Accept`, `User-Agent`,
    /// `X-GitHub-Api-Version`, ...).
    pub fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    /// Recognizes GitHub's secondary rate limit: a 403 or 429 whose message
    /// says "secondary rate limit". With a `Retry-After` it is waited out
    /// like any limit; without one, `wait` is (GitHub's docs ask for at
    /// least a minute). It is retried in [`HttpClient::send`]'s one loop,
    /// so it shares the retry budget with timeouts and other limits.
    pub fn with_secondary_rate_limit(mut self, wait: Duration) -> Self {
        self.secondary_limit_wait = Some(wait);
        self
    }

    pub fn with_policy(mut self, policy: RetryPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Logs every request (redacted) and response status.
    pub fn with_logger(mut self, logger: Logger) -> Self {
        self.logger = Some(logger);
        self
    }

    pub fn policy(&self) -> &RetryPolicy {
        &self.policy
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// The token, if any: for cache keys ([`Token::sha256_hex`]).
    pub fn token(&self) -> Option<&Token> {
        self.auth.as_ref().map(|a| &a.token)
    }

    /// `path` under the base URL. An absolute URL (a `Link` next page) is
    /// returned as is.
    pub fn url(&self, path: &str) -> String {
        if path.starts_with("http://") || path.starts_with("https://") {
            path.to_string()
        } else if path.starts_with('/') {
            format!("{}{path}", self.base_url)
        } else {
            format!("{}/{path}", self.base_url)
        }
    }

    /// The URL of the next page, from a `Link: rel="next"` value, resolved
    /// as [`HttpClient::url`] does. A next page on another origin (scheme,
    /// host and port) than the base URL is refused: following it would send
    /// this client's token to a host it wasn't meant for.
    pub fn next_page_url(&self, next: &str) -> Result<String> {
        let url = self.url(next);
        let base = origin(&self.base_url);
        let target = origin(&url);
        if base.is_some() && base == target {
            Ok(url)
        } else {
            Err(ForgeError::decode(format!(
                "refusing to follow a next-page link to {}, which is not the API's origin {}",
                target.as_deref().unwrap_or("an unparsable URL"),
                base.as_deref().unwrap_or("(unparsable base URL)")
            )))
        }
    }

    /// A request for `path` (see [`HttpClient::url`]).
    pub fn request(&self, method: Method, path: &str) -> Request {
        Request::new(method, self.url(path))
    }

    /// Sends a request with the client's token and headers, retrying per
    /// the policy:
    ///
    /// - 429, and 403 with `Retry-After` or `x-ratelimit-remaining: 0`
    ///   (GitHub's primary and secondary limits): wait `Retry-After` (or
    ///   until `x-ratelimit-reset`, or the backoff) and retry, whatever the
    ///   method, unless the wait exceeds `max_wait`.
    /// - With [`HttpClient::with_secondary_rate_limit`], a 403 or 429 that
    ///   says "secondary rate limit" without `Retry-After`: wait the
    ///   configured time, or until `x-ratelimit-reset` when
    ///   `x-ratelimit-remaining` is 0 and the reset is later, and retry,
    ///   the same way.
    ///
    /// - Timeouts, connection errors and 5xx: back off and retry only when
    ///   [`Request::retry_ambiguous`] is set.
    /// - Any other 4xx: never retried.
    ///
    /// Every retry, whatever its cause, counts against the one
    /// `max_retries` budget.
    ///
    /// Returns the response for 2xx and 304; maps every other status to a
    /// [`ForgeError`].
    pub fn send(&self, mut request: Request) -> Result<Response> {
        if request.auth.is_none() {
            request.auth = self.auth.clone();
        }
        let mut headers = self.headers.clone();
        headers.append(&mut request.headers);
        request.headers = headers;

        let mut attempt: u32 = 0;
        loop {
            self.log(&format!("{} (attempt {})", request.describe(), attempt + 1));
            let outcome = self.transport.send(&request);
            let error = match outcome {
                Ok(response) => {
                    self.log(&format!(
                        "<- {} {} {}",
                        response.status, request.method, request.url
                    ));
                    match self.check(response) {
                        Ok(response) => return Ok(response),
                        Err(e) => e,
                    }
                }
                Err(e) => {
                    self.log(&format!(
                        "<- {} {}: {}",
                        request.method,
                        request.url,
                        self.scrub(&e.message)
                    ));
                    ForgeError::Network {
                        kind: e.kind,
                        message: self.scrub(&e.message),
                    }
                }
            };
            if attempt >= self.policy.max_retries {
                return Err(error);
            }
            let wait = match &error {
                ForgeError::RateLimited { retry_after } => {
                    let wait = retry_after.unwrap_or_else(|| self.policy.backoff(attempt));
                    if wait > self.policy.max_wait {
                        return Err(error);
                    }
                    wait
                }
                e if e.is_ambiguous() && request.retry_ambiguous => self.policy.backoff(attempt),
                _ => return Err(error),
            };
            self.log(&format!("retrying in {}ms", wait.as_millis()));
            self.policy.sleep(wait);
            attempt += 1;
        }
    }

    /// Parses `response`'s JSON body. A decode error quotes the body with
    /// this client's token scrubbed out: use this, not [`Response::json`],
    /// for every response this client fetched.
    pub fn json<T: DeserializeOwned>(&self, response: &Response) -> Result<T> {
        response.json_scrubbed(|text| self.scrub(text))
    }

    /// GETs `path` and parses the JSON body.
    pub fn get_json<T: DeserializeOwned>(&self, path: &str) -> Result<T> {
        self.json(&self.send(self.request(Method::Get, path))?)
    }

    /// Sends `body` as JSON and parses the JSON response.
    pub fn send_json<T: DeserializeOwned>(
        &self,
        method: Method,
        path: &str,
        body: &impl Serialize,
    ) -> Result<T> {
        self.json(&self.send(self.request(method, path).json(body)?)?)
    }

    /// GETs `path` and every following page, and concatenates the JSON
    /// arrays. Put the page size in `path` (`?per_page=100`, `?limit=50`).
    ///
    /// The next page is the `Link: rel="next"` one. Without a `Link`, a
    /// response with an `X-Total-Count` (Gitea 28.4.0 paginates labels,
    /// milestones and reviews this way, with no `Link`) is followed by the
    /// same URL with `page` one higher, until the count is reached or:
    /// - with the page size in `path`, through every page the count implies
    ///   (`ceil(total / size)`), empty ones included: Gitea filters some
    ///   lists after paging them (other accounts' pending reviews), so an
    ///   empty page can come before a full one; then on while pages are
    ///   non-empty (a server that caps the page size lower);
    /// - without it, until a page comes back empty.
    ///
    /// Running into the page limit is an error, never a short list. A
    /// server that ignores `page` would answer page 1 again and again: a
    /// non-empty page whose body repeats the last non-empty page's fails
    /// with a decode error instead of returning duplicates.
    pub fn get_all<T: DeserializeOwned>(&self, path: &str) -> Result<Vec<T>> {
        let mut items = Vec::new();
        let mut url = self.url(path);
        let page_size = page_size(&url);
        // Pages read by number so far, and the last non-empty one's body.
        let mut pages_by_number = 0usize;
        let mut previous: Option<Vec<u8>> = None;
        for _ in 0..MAX_PAGES {
            let response = self.send(Request::new(Method::Get, url.clone()))?;
            let mut page: Vec<T> = self.json(&response)?;
            let page_len = page.len();
            if page_len > 0 && previous.as_deref() == Some(&response.body[..]) {
                return Err(ForgeError::decode(format!(
                    "the server ignored pagination at {path}: page repeated"
                )));
            }
            items.append(&mut page);
            if let Some(next) = response.next_link() {
                url = self.next_page_url(&next)?;
                previous = None;
                pages_by_number = 0;
                continue;
            }
            let total = response
                .header("x-total-count")
                .and_then(|v| v.trim().parse::<usize>().ok());
            pages_by_number += 1;
            if page_len > 0 {
                previous = Some(response.body.to_vec());
            }
            let more = match (total, page_size) {
                (Some(total), _) if items.len() >= total => false,
                (Some(total), Some(size)) => pages_by_number < total.div_ceil(size) || page_len > 0,
                (Some(_), None) => page_len > 0,
                (None, _) => false,
            };
            if !more {
                return Ok(items);
            }
            url = next_page_number(&url)?;
        }
        Err(ForgeError::decode(format!(
            "more than {MAX_PAGES} pages at {path}"
        )))
    }

    fn log(&self, line: &str) {
        if let Some(logger) = &self.logger {
            logger(&self.scrub(line));
        }
    }

    /// `text` with the token replaced by `***`.
    fn scrub(&self, text: &str) -> String {
        match &self.auth {
            Some(auth) if !auth.token.is_empty() => text.replace(auth.token.expose(), "***"),
            _ => text.to_string(),
        }
    }

    /// Maps a non-success response to an error.
    fn check(&self, response: Response) -> Result<Response> {
        let status = response.status;
        if (200..300).contains(&status) || status == 304 {
            return Ok(response);
        }
        if let Some(retry_after) = rate_limit(&response, self.secondary_limit_wait) {
            return Err(ForgeError::RateLimited { retry_after });
        }
        // Scrub before shortening, so a token cut in half by the shortening
        // can't survive in part.
        let message = truncate(&self.scrub(&error_message(&response)));
        Err(match status {
            401 => ForgeError::Unauthorized { message },
            403 => ForgeError::Forbidden { message },
            404 => ForgeError::NotFound { what: message },
            500..=599 => ForgeError::Server { status, message },
            _ => ForgeError::Rejected { status, message },
        })
    }
}

/// `Some(wait)` when the response is a rate limit: 429, or a 403 carrying
/// `Retry-After` or `x-ratelimit-remaining: 0`, or (when `secondary_wait`
/// is set) a 403 that is GitHub's secondary limit. The wait is
/// `Retry-After` when given; for a secondary limit otherwise the longer of
/// `secondary_wait` and the time to `x-ratelimit-reset` (when
/// `x-ratelimit-remaining` is 0); else the time to the reset. It is `None`
/// when the forge didn't say how long.
fn rate_limit(response: &Response, secondary_wait: Option<Duration>) -> Option<Option<Duration>> {
    let retry_after = response
        .header("retry-after")
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(Duration::from_secs);
    let exhausted = response.header("x-ratelimit-remaining").map(str::trim) == Some("0");
    let secondary = secondary_wait
        .filter(|_| matches!(response.status, 403 | 429) && is_secondary_limit(response));
    let limited = response.status == 429
        || (response.status == 403
            && (response.header("retry-after").is_some() || exhausted || secondary.is_some()));
    if !limited {
        return None;
    }
    if retry_after.is_some() {
        return Some(retry_after);
    }
    let until_reset = exhausted
        .then(|| response.header("x-ratelimit-reset"))
        .flatten()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .map(|reset| {
            let now = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            Duration::from_secs(reset.saturating_sub(now))
        });
    // A secondary limit without `Retry-After` waits its fallback, or until
    // the primary reset when the primary limit is spent too and resets
    // later.
    if let Some(fallback) = secondary {
        return Some(Some(until_reset.map_or(fallback, |r| r.max(fallback))));
    }
    Some(until_reset)
}

/// The page size `url` asks for (its `limit` or `per_page` parameter).
fn page_size(url: &str) -> Option<usize> {
    url::Url::parse(url)
        .ok()?
        .query_pairs()
        .find(|(name, _)| name == "limit" || name == "per_page")
        .and_then(|(_, value)| value.parse().ok())
        .filter(|&size: &usize| size > 0)
}

/// `url` with its `page` query parameter one higher (a missing `page` is
/// page 1), every other parameter kept.
fn next_page_number(url: &str) -> Result<String> {
    let mut parsed = url::Url::parse(url)
        .map_err(|e| ForgeError::decode(format!("can't page through {url}: {e}")))?;
    let mut page: u64 = 1;
    let mut pairs: Vec<(String, String)> = Vec::new();
    for (name, value) in parsed.query_pairs() {
        if name == "page" {
            page = value.parse().unwrap_or(1);
        } else {
            pairs.push((name.into_owned(), value.into_owned()));
        }
    }
    pairs.push(("page".to_string(), (page + 1).to_string()));
    parsed.query_pairs_mut().clear().extend_pairs(pairs);
    Ok(parsed.into())
}

/// Whether `response` is GitHub's secondary rate limit: its message says
/// so ("You have exceeded a secondary rate limit").
fn is_secondary_limit(response: &Response) -> bool {
    error_message(response)
        .to_ascii_lowercase()
        .contains("secondary rate limit")
}

/// `scheme://host:port` of `url` (with the scheme's default port filled
/// in), or `None` when it doesn't parse or has no host.
fn origin(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    let origin = parsed.origin();
    origin.is_tuple().then(|| origin.ascii_serialization())
}

/// The `message` field of a JSON error body, or the body's text, whole:
/// the caller scrubs it, then shortens it.
fn error_message(response: &Response) -> String {
    if let Ok(serde_json::Value::Object(map)) =
        serde_json::from_slice::<serde_json::Value>(&response.body)
        && let Some(serde_json::Value::String(message)) = map.get("message")
    {
        return message.clone();
    }
    response.text().trim().to_string()
}

fn truncate(text: &str) -> String {
    const MAX: usize = 300;
    if text.chars().count() <= MAX {
        text.to_string()
    } else {
        let cut: String = text.chars().take(MAX).collect();
        format!("{cut}…")
    }
}

#[cfg(test)]
mod tests;
