//! GitHub's public status page: [`StatusPageClient`] reads its components document once per
//! call and gives the status of each [`WatchedComponent`], the GitHub components the control
//! plane depends on.
//!
//! The page is not GitHub's API, so this client sends no token and goes through no retry layer:
//! one GET under a short timeout, the next poll being the retry. A failed read is classed as
//! [`StatusPageError::Unreachable`] (no answer, or one that is not a success) or
//! [`StatusPageError::Unreadable`] (a success whose body is not the components document).
//!
//! Each read is given to the [request observer](crate::observe) once, though it goes through no
//! retry layer.

use std::time::Duration;

use reqwest::header::USER_AGENT;
use serde_json::Value;
use tokio::time::Instant;

use crate::observe::{self, Observed, Operation, Outcome};
use crate::rest::ClientError;

/// How long the client waits for a connection to the status page.
pub const STATUS_PAGE_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
/// How long one read of the status page may take in all, far below a job lease.
pub const STATUS_PAGE_TIMEOUT: Duration = Duration::from_secs(10);

/// A GitHub component the control plane depends on, named on the status page as
/// [`WatchedComponent::name`] gives.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WatchedComponent {
    /// GitHub Actions, which runs the gates.
    Actions,
    /// Webhooks, which tell the plane about tracker changes.
    Webhooks,
    /// API requests, which every read and write of the plane makes.
    ApiRequests,
    /// Pull requests, which the plane opens, reviews and lands.
    PullRequests,
}

impl WatchedComponent {
    /// Every watched component, in this order.
    pub const ALL: [Self; 4] = [
        Self::Actions,
        Self::Webhooks,
        Self::ApiRequests,
        Self::PullRequests,
    ];

    /// The component's exact name on the status page.
    pub const fn name(self) -> &'static str {
        match self {
            Self::Actions => "Actions",
            Self::Webhooks => "Webhooks",
            Self::ApiRequests => "API Requests",
            Self::PullRequests => "Pull Requests",
        }
    }
}

/// One watched component's status in a read of the status page.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ComponentReading {
    /// The component.
    pub component: WatchedComponent,
    /// Its status as the page gives it, such as `operational` or `major_outage`; `None` when
    /// the document lacks the component or its status is not a non-empty string.
    pub status: Option<String>,
}

/// Why a read of the status page gave no readings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum StatusPageError {
    /// No answer: the request could not be sent, timed out, or got a status other than a
    /// success.
    #[error("the status page is unreachable")]
    Unreachable,
    /// A success whose body is not JSON or has no `components` array.
    #[error("the status page's body is unreadable")]
    Unreadable,
}

/// A client of the status page's components document at one URL.
#[derive(Debug, Clone)]
pub struct StatusPageClient {
    http: reqwest::Client,
    endpoint: String,
}

impl StatusPageClient {
    /// A client that reads `endpoint`, with [`STATUS_PAGE_CONNECT_TIMEOUT`] and
    /// [`STATUS_PAGE_TIMEOUT`]. The endpoint is checked when the configuration loads.
    pub fn new(endpoint: impl Into<String>) -> Result<Self, ClientError> {
        let http = reqwest::Client::builder()
            .connect_timeout(STATUS_PAGE_CONNECT_TIMEOUT)
            .timeout(STATUS_PAGE_TIMEOUT)
            .build()
            .map_err(|_| ClientError::Client)?;
        Ok(Self {
            http,
            endpoint: endpoint.into(),
        })
    }

    /// The URL this client reads.
    pub fn endpoint(&self) -> &str {
        &self.endpoint
    }

    /// Reads the components document once and gives one reading per watched component, in
    /// [`WatchedComponent::ALL`] order.
    ///
    /// The read is given to the [request observer](crate::observe) once, as a
    /// [`StatusPage`](Operation::StatusPage) request.
    pub async fn read(&self) -> Result<Vec<ComponentReading>, StatusPageError> {
        let started = Instant::now();
        let (outcome, result) = self.fetch().await;
        observe::notify(&Observed {
            operation: Operation::StatusPage,
            outcome,
            elapsed: started.elapsed(),
            resource: None,
        });
        result
    }

    /// One GET of the document and the read of its body, with the outcome the observer is given:
    /// a send or body read that failed is a transport error, a 5xx a server error and any other
    /// status but a success a client error, a 429 included, since the page names no rate limit's
    /// resource; a success is one whatever its body holds.
    async fn fetch(&self) -> (Outcome, Result<Vec<ComponentReading>, StatusPageError>) {
        let sent = self
            .http
            .get(&self.endpoint)
            .header(USER_AGENT, "mintswarm")
            .send()
            .await;
        let Ok(response) = sent else {
            return (Outcome::TransportError, Err(StatusPageError::Unreachable));
        };
        let status = response.status();
        if !status.is_success() {
            let outcome = if status.is_server_error() {
                Outcome::ServerError
            } else {
                Outcome::ClientError
            };
            return (outcome, Err(StatusPageError::Unreachable));
        }
        match response.bytes().await {
            Ok(body) => (Outcome::Success, readings(&body)),
            Err(_) => (Outcome::TransportError, Err(StatusPageError::Unreachable)),
        }
    }
}

/// The watched components' readings in a components document.
fn readings(body: &[u8]) -> Result<Vec<ComponentReading>, StatusPageError> {
    let document: Value = serde_json::from_slice(body).map_err(|_| StatusPageError::Unreadable)?;
    let components = document
        .get("components")
        .and_then(Value::as_array)
        .ok_or(StatusPageError::Unreadable)?;
    Ok(WatchedComponent::ALL
        .iter()
        .map(|&component| ComponentReading {
            component,
            status: components
                .iter()
                .find(|entry| entry.get("name").and_then(Value::as_str) == Some(component.name()))
                .and_then(|entry| entry.get("status"))
                .and_then(Value::as_str)
                .filter(|status| !status.is_empty())
                .map(str::to_owned),
        })
        .collect())
}
