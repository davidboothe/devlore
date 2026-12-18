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
        let body = response.bytes().map_err(map_body_error)?.to_vec();
        Ok(Response {
            status,
            headers,
            body,
        })
    }
}

/// Classifies an error reading the body of a response whose status already
/// arrived: the server has acted on the request, so it is never `Other`
/// (which callers treat as "nothing happened"). A timeout stays a timeout;
/// anything else (reset, truncated body, bad chunking or compression) is a
/// connection error, which is ambiguous like a timeout.
fn map_body_error(e: reqwest::Error) -> TransportError {
    let message = e.to_string();
    if e.is_timeout() {
        TransportError::timeout(message)
    } else {
        TransportError::connection(message)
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

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::TcpListener;

    use super::*;
    use crate::error::NetworkErrorKind;

    /// A server that answers one request with `response`, then closes.
    fn serve_once(response: &'static [u8]) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(response);
            let _ = stream.flush();
        });
        format!("http://{addr}/")
    }

    #[test]
    fn a_body_cut_short_is_a_connection_error_not_other() {
        // The status line arrives, then the connection closes 10 bytes into
        // a 100-byte body: the server did act on the request.
        let url = serve_once(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n0123456789");
        let transport = ReqwestTransport::new().unwrap();
        let err = transport
            .send(&Request::new(Method::Post, url))
            .unwrap_err();
        assert_eq!(err.kind, NetworkErrorKind::Connection, "{err:?}");
    }

    #[test]
    fn a_body_that_stalls_is_a_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let _ = stream.read(&mut buf);
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 100\r\n\r\n0123");
            let _ = stream.flush();
            // Hold the connection open until the client gives up.
            let _ = done_rx.recv();
        });
        let transport = ReqwestTransport::with_timeouts(
            std::time::Duration::from_secs(5),
            std::time::Duration::from_millis(300),
        )
        .unwrap();
        let err = transport
            .send(&Request::new(Method::Get, format!("http://{addr}/")))
            .unwrap_err();
        let _ = done_tx.send(());
        assert_eq!(err.kind, NetworkErrorKind::Timeout, "{err:?}");
    }
}
