//! The real transport: `reqwest::blocking` with rustls.

use std::time::Duration;

use reqwest::blocking::Client;
use reqwest::header::{AUTHORIZATION, HeaderName, HeaderValue};

use super::{Method, Request, Response, Transport, TransportError};

/// Sends requests over the network with `reqwest::blocking`.
#[derive(Debug, Clone)]
pub struct ReqwestTransport {
    client: Client,
}

impl ReqwestTransport {
    /// A transport with a 10s connect timeout and a 30s overall timeout.
    pub fn new() -> Result<Self, TransportError> {
        Self::with_timeouts(Duration::from_secs(10), Duration::from_secs(30))
    }

    pub fn with_timeouts(connect: Duration, total: Duration) -> Result<Self, TransportError> {
        let client = Client::builder()
            .connect_timeout(connect)
            .timeout(total)
            .user_agent(concat!("devlore/", env!("CARGO_PKG_VERSION")))
            .build()
            .map_err(|e| TransportError::other(format!("building the HTTP client: {e}")))?;
        Ok(ReqwestTransport { client })
    }
}

impl Transport for ReqwestTransport {
    fn send(&self, request: &Request) -> Result<Response, TransportError> {
        let method = match request.method {
            Method::Get => reqwest::Method::GET,
            Method::Post => reqwest::Method::POST,
            Method::Put => reqwest::Method::PUT,
            Method::Patch => reqwest::Method::PATCH,
            Method::Delete => reqwest::Method::DELETE,
        };
        let mut builder = self.client.request(method, &request.url);
        for (name, value) in &request.headers {
            let name = HeaderName::from_bytes(name.as_bytes())
                .map_err(|e| TransportError::other(format!("bad header name `{name}`: {e}")))?;
            let value = HeaderValue::from_str(value)
                .map_err(|e| TransportError::other(format!("bad value for header {name}: {e}")))?;
            builder = builder.header(name, value);
        }
        if let Some(auth) = &request.auth {
            let mut value =
                HeaderValue::from_str(&format!("{} {}", auth.scheme, auth.token.expose()))
                    .map_err(|_| {
                        TransportError::other("the token holds characters a header can't")
                    })?;
            value.set_sensitive(true);
            builder = builder.header(AUTHORIZATION, value);
        }
        if let Some(body) = &request.body {
            builder = builder.body(body.clone());
        }
        let response = builder.send().map_err(map_error)?;
        let status = response.status().as_u16();
        let headers = response
            .headers()
            .iter()
            .map(|(name, value)| {
                (
                    name.as_str().to_ascii_lowercase(),
                    String::from_utf8_lossy(value.as_bytes()).into_owned(),
                )
            })
            .collect();
        let body = response.bytes().map_err(map_error)?.to_vec();
        Ok(Response {
            status,
            headers,
            body,
        })
    }
}

/// Classifies a reqwest error. Its message names the URL, never a header.
fn map_error(e: reqwest::Error) -> TransportError {
    let message = e.to_string();
    if e.is_timeout() {
        TransportError::timeout(message)
    } else if e.is_connect() || e.is_request() || e.is_body() {
        TransportError::connection(message)
    } else {
        TransportError::other(message)
    }
}
