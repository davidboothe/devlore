//! Failure injection in front of any transport, live ones included. The
//! contract suite uses it for AC3 ("accept the comment, then lose the
//! response") against real Gitea and GitHub.

use std::sync::{Arc, Mutex};

use super::{Method, Request, Response, Transport, TransportError};

#[derive(Debug, Clone)]
enum Action {
    /// Forward the request, drop the response, report this error.
    AfterSend(TransportError),
    /// Don't forward; answer with this instead.
    Instead(Result<Response, TransportError>),
}

#[derive(Debug, Clone)]
struct Fault {
    method: Method,
    /// Matches when the URL contains this.
    url_contains: String,
    action: Action,
}

/// Wraps a transport and, once armed, fails the next matching request. Each
/// armed fault fires once, in the order armed.
pub struct FaultTransport {
    inner: Arc<dyn Transport>,
    faults: Mutex<Vec<Fault>>,
}

impl std::fmt::Debug for FaultTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FaultTransport")
            .field("faults", &self.faults)
            .finish_non_exhaustive()
    }
}

impl FaultTransport {
    pub fn new(inner: Arc<dyn Transport>) -> Self {
        FaultTransport {
            inner,
            faults: Mutex::new(Vec::new()),
        }
    }

    /// The next `method` request whose URL contains `url_contains` reaches
    /// the server, which acts on it, but the response is lost: the caller
    /// sees a timeout.
    pub fn accept_then_timeout(&self, method: Method, url_contains: &str) {
        self.arm(
            method,
            url_contains,
            Action::AfterSend(TransportError::timeout(
                "operation timed out (injected after the server accepted the request)",
            )),
        );
    }

    /// The next matching request never reaches the server and gets `status`
    /// instead (e.g. 502).
    pub fn fail_with_status(&self, method: Method, url_contains: &str, status: u16) {
        self.arm(
            method,
            url_contains,
            Action::Instead(Ok(Response {
                status,
                headers: Vec::new(),
                body: b"{\"message\":\"injected failure\"}".to_vec(),
            })),
        );
    }

    /// The next matching request never reaches the server and fails with
    /// `error`.
    pub fn fail_before_send(&self, method: Method, url_contains: &str, error: TransportError) {
        self.arm(method, url_contains, Action::Instead(Err(error)));
    }

    /// Faults armed but not yet fired.
    pub fn armed(&self) -> usize {
        self.lock().len()
    }

    fn arm(&self, method: Method, url_contains: &str, action: Action) {
        self.lock().push(Fault {
            method,
            url_contains: url_contains.to_string(),
            action,
        });
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<Fault>> {
        self.faults.lock().unwrap_or_else(|e| e.into_inner())
    }
}

impl Transport for FaultTransport {
    fn send(&self, request: &Request) -> Result<Response, TransportError> {
        let fault = {
            let mut faults = self.lock();
            faults
                .iter()
                .position(|f| f.method == request.method && request.url.contains(&f.url_contains))
                .map(|i| faults.remove(i))
        };
        match fault.map(|f| f.action) {
            None => self.inner.send(request),
            Some(Action::Instead(result)) => result,
            Some(Action::AfterSend(error)) => {
                let _ = self.inner.send(request);
                Err(error)
            }
        }
    }
}
