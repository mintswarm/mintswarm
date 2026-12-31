//! The retry layer gives each attempt it sends to the request observer.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use reqwest::StatusCode;
use serde_json::json;

use mintswarm_domain::retry::{Failure, RetryPolicy};

use super::{Attempt, Request, Retrying, Transport, sealed};
use crate::observe::{self, Observed, Operation, Outcome, RateResource, RequestObserver};
use crate::rest::{GRAPHQL_PATH, Reply};
use crate::secret::Token;

/// A transport answering from a script: each entry is how long the attempt takes and its answer.
#[derive(Debug, Default)]
struct Timed(Mutex<VecDeque<(Duration, Attempt)>>);

impl sealed::Sealed for Timed {}

impl Transport for Timed {
    async fn send(&self, _request: &Request<'_>) -> Attempt {
        let (took, answer) = self
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .expect("the script ran out");
        tokio::time::sleep(took).await;
        answer
    }
}

/// An observer that keeps what it is given.
#[derive(Default)]
struct Recording(Mutex<Vec<Observed>>);

impl RequestObserver for Recording {
    fn observe(&self, observed: &Observed) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(*observed);
    }
}

impl Recording {
    fn seen(&self) -> Vec<Observed> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

fn reply(status: u16) -> Reply {
    Reply {
        endpoint: String::from("GET /x"),
        status: StatusCode::from_u16(status).expect("a status"),
        etag: None,
        rate_limited: status == 429,
        retry_after: (status == 429).then(|| Duration::from_secs(1)),
        reset_wait: None,
        resource: RateResource::Core,
        next_page: None,
        date: None,
        body: Vec::new(),
        after_ambiguous: false,
    }
}

fn layer(
    script: impl IntoIterator<Item = (Duration, Attempt)>,
    policy: RetryPolicy,
) -> Retrying<Timed> {
    Retrying::wrap(
        Timed(Mutex::new(script.into_iter().collect())),
        policy,
        false,
    )
    .with_jitter(|| 0.0)
}

fn token() -> Token {
    Token::new(String::from("ghs_t0ken"), 0)
}

fn secs(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn observed(
    operation: Operation,
    outcome: Outcome,
    elapsed: Duration,
    resource: Option<RateResource>,
) -> Observed {
    Observed {
        operation,
        outcome,
        elapsed,
        resource,
    }
}

#[tokio::test(start_paused = true)]
async fn each_attempt_is_observed_with_its_outcome_and_time() {
    let layer = layer(
        [
            (secs(2), Ok(reply(502))),
            (secs(3), Ok(reply(429))),
            (secs(1), Ok(reply(200))),
        ],
        RetryPolicy::default(),
    );
    let recording = Arc::new(Recording::default());
    let got = observe::scope(recording.clone(), layer.get("/x", &token(), None))
        .await
        .expect("a reply");
    assert_eq!(got.status, StatusCode::OK);
    assert_eq!(
        recording.seen(),
        [
            observed(Operation::Rest, Outcome::ServerError, secs(2), None),
            observed(
                Operation::Rest,
                Outcome::RateLimited,
                secs(3),
                Some(RateResource::Core)
            ),
            observed(Operation::Rest, Outcome::Success, secs(1), None),
        ]
    );
}

#[tokio::test(start_paused = true)]
async fn a_graphql_request_is_observed_as_graphql() {
    let layer = layer([(secs(1), Ok(reply(200)))], RetryPolicy::default());
    let recording = Arc::new(Recording::default());
    observe::scope(
        recording.clone(),
        layer.post_idempotent(GRAPHQL_PATH, &token(), &json!({"query": "{}"})),
    )
    .await
    .expect("a reply");
    assert_eq!(
        recording.seen(),
        [observed(
            Operation::Graphql,
            Outcome::Success,
            secs(1),
            None
        )]
    );
}

#[tokio::test(start_paused = true)]
async fn an_attempt_cut_off_at_the_total_is_a_transport_error() {
    let policy = RetryPolicy {
        attempts: 1,
        total: secs(5),
        ..RetryPolicy::default()
    };
    let layer = layer([(secs(30), Ok(reply(200)))], policy);
    let recording = Arc::new(Recording::default());
    let error = observe::scope(recording.clone(), layer.get("/x", &token(), None))
        .await
        .unwrap_err();
    assert_eq!(error.last, Failure::Timeout);
    assert_eq!(
        recording.seen(),
        [observed(
            Operation::Rest,
            Outcome::TransportError,
            secs(5),
            None
        )]
    );
}

#[tokio::test(start_paused = true)]
async fn a_not_found_is_a_client_error() {
    let layer = layer([(secs(1), Ok(reply(404)))], RetryPolicy::default());
    let recording = Arc::new(Recording::default());
    let got = observe::scope(recording.clone(), layer.get("/x", &token(), None))
        .await
        .expect("a reply");
    assert_eq!(got.status, StatusCode::NOT_FOUND);
    assert_eq!(
        recording.seen(),
        [observed(
            Operation::Rest,
            Outcome::ClientError,
            secs(1),
            None
        )]
    );
}

#[tokio::test(start_paused = true)]
async fn a_request_that_could_not_be_built_is_not_observed() {
    let layer = layer(
        [(Duration::ZERO, Err(Failure::Request))],
        RetryPolicy::default(),
    );
    let recording = Arc::new(Recording::default());
    let error = observe::scope(recording.clone(), layer.get("/x", &token(), None))
        .await
        .unwrap_err();
    assert_eq!(error.last, Failure::Request);
    assert_eq!(recording.seen(), []);
}

#[tokio::test(start_paused = true)]
async fn transport_failures_are_transport_errors() {
    let layer = layer(
        [
            (secs(1), Err(Failure::Connect)),
            (secs(1), Err(Failure::Reset)),
            (secs(1), Err(Failure::Body)),
            (secs(1), Ok(reply(304))),
        ],
        RetryPolicy::default(),
    );
    let recording = Arc::new(Recording::default());
    observe::scope(recording.clone(), layer.get("/x", &token(), None))
        .await
        .expect("a reply");
    let outcomes: Vec<Outcome> = recording.seen().iter().map(|seen| seen.outcome).collect();
    assert_eq!(
        outcomes,
        [
            Outcome::TransportError,
            Outcome::TransportError,
            Outcome::TransportError,
            Outcome::Success,
        ]
    );
}
