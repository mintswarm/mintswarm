//! Setting a check run by name and head commit against a scripted local server answering with
//! recorded-shape replies: created the first time and updated in place on a second call, an
//! equal call writing nothing, an ambiguous create answered by the lookup, refusals as error
//! classes, checks before any request, and the token's permissions.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use mintswarm_domain::ids::RevId;
use mintswarm_github::{
    CheckRunError, CheckRunOutcome, CheckRunState, CheckRunWrite, CheckRunWrites, Clock,
    ContentLimiter, MAX_SUMMARY_CHARS, Permissions, PullWriteError, RetryPolicy, Token,
};
use serde_json::Value;
use support::{Request, Responder};

const TOKEN: &str = "ghs_ch3cksT0kenV4lue";
const NONE: &str = include_str!("fixtures/cla/check-runs-none.json");
const OWN: &str = include_str!("fixtures/cla/check-runs-own.json");
const CREATED: &str = include_str!("fixtures/cla/check-run-created.json");
const UPDATED: &str = include_str!("fixtures/cla/check-run-updated.json");
const REFUSED: &str = include_str!("fixtures/writes/refused.json");
const HEAD: &str = "3333333333333333333333333333333333333333";
const NAME: &str = "mintswarm/cla";
const APP_ID: u64 = 4001;
const LOOKUP_PATH: &str = "/repos/acme/widgets/commits/3333333333333333333333333333333333333333/\
                           check-runs?check_name=mintswarm%2Fcla&app_id=4001&filter=latest";
const RUNS_PATH: &str = "/repos/acme/widgets/check-runs";
const PENDING_TITLE: &str = "Waiting for signatures";
const PENDING_SUMMARY: &str = "@ada has not signed the CLA yet.";
const DONE_TITLE: &str = "Every author has signed";
const DONE_SUMMARY: &str = "Every author has signed the CLA.";

fn token() -> Token {
    Token::new(TOKEN.to_owned(), 0)
}

fn client(responder: &Responder) -> CheckRunWrites {
    let limiter = Arc::new(ContentLimiter::new(Clock::system()));
    CheckRunWrites::new(&responder.base, "acme", "widgets", APP_ID, limiter)
        .unwrap()
        .with_retry(RetryPolicy {
            attempts: 2,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
            ..RetryPolicy::default()
        })
}

fn head() -> RevId {
    RevId(HEAD.to_owned())
}

/// The JSON body of a request.
fn body(request: &Request) -> Value {
    serde_json::from_str(&request.body).unwrap()
}

fn count(requests: &[Request], method: &str) -> usize {
    requests.iter().filter(|r| r.method == method).count()
}

async fn set_pending(writes: &CheckRunWrites) -> Result<CheckRunWrite, CheckRunError> {
    writes
        .set(
            &token(),
            NAME,
            &head(),
            CheckRunState::InProgress,
            PENDING_TITLE,
            PENDING_SUMMARY,
        )
        .await
}

async fn set_done(writes: &CheckRunWrites) -> Result<CheckRunWrite, CheckRunError> {
    writes
        .set(
            &token(),
            NAME,
            &head(),
            CheckRunState::Success,
            DONE_TITLE,
            DONE_SUMMARY,
        )
        .await
}

#[test]
fn check_run_permissions_are_writing_checks() {
    assert_eq!(
        CheckRunWrites::permissions(),
        Permissions::write(["checks"]).and(Permissions::read(["metadata"]))
    );
}

#[tokio::test]
async fn creates_then_updates_the_same_run() {
    let responder = Responder::start().await;
    let writes = client(&responder);
    responder.reply(200, NONE);
    responder.reply(201, CREATED);
    let created = set_pending(&writes).await;
    assert_eq!(
        created,
        Ok(CheckRunWrite {
            id: 5001,
            outcome: CheckRunOutcome::Created,
        })
    );
    responder.reply(200, OWN);
    responder.reply(200, UPDATED);
    let updated = set_done(&writes).await;
    assert_eq!(
        updated,
        Ok(CheckRunWrite {
            id: 5001,
            outcome: CheckRunOutcome::Updated,
        })
    );

    let requests = responder.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(count(&requests, "POST"), 1);
    assert_eq!(count(&requests, "PATCH"), 1);
    assert_eq!(
        (requests[0].method.as_str(), requests[0].path.as_str()),
        ("GET", LOOKUP_PATH)
    );
    assert_eq!(
        (requests[1].method.as_str(), requests[1].path.as_str()),
        ("POST", RUNS_PATH)
    );
    let create = body(&requests[1]);
    assert_eq!(create["name"], NAME);
    assert_eq!(create["head_sha"], HEAD);
    assert_eq!(create["status"], "in_progress");
    assert!(create.get("conclusion").is_none());
    assert_eq!(create["output"]["title"], PENDING_TITLE);
    assert_eq!(create["output"]["summary"], PENDING_SUMMARY);
    assert_eq!(requests[2].path, LOOKUP_PATH);
    assert_eq!(requests[3].path, format!("{RUNS_PATH}/5001"));
    let update = body(&requests[3]);
    assert_eq!(update["status"], "completed");
    assert_eq!(update["conclusion"], "success");
    assert_eq!(update["output"]["title"], DONE_TITLE);
    assert_eq!(update["output"]["summary"], DONE_SUMMARY);
    for request in &requests {
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {TOKEN}").as_str())
        );
    }
}

#[tokio::test]
async fn equal_call_writes_nothing() {
    let responder = Responder::start().await;
    responder.reply(200, OWN);
    let set = set_pending(&client(&responder)).await;
    assert_eq!(
        set,
        Ok(CheckRunWrite {
            id: 5001,
            outcome: CheckRunOutcome::Unchanged,
        })
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
}

#[tokio::test]
async fn a_changed_summary_alone_is_updated() {
    let responder = Responder::start().await;
    responder.reply(200, OWN);
    responder.reply(200, CREATED);
    let set = client(&responder)
        .set(
            &token(),
            NAME,
            &head(),
            CheckRunState::InProgress,
            PENDING_TITLE,
            "@ada and @charles have not signed the CLA yet.",
        )
        .await;
    assert_eq!(set.map(|write| write.outcome), Ok(CheckRunOutcome::Updated));
    assert_eq!(count(&responder.requests(), "PATCH"), 1);
}

#[tokio::test]
async fn ambiguous_create_found_by_probe() {
    let responder = Responder::start().await;
    responder.reply(200, NONE);
    responder.drop_connection();
    responder.reply(200, OWN);
    let set = set_pending(&client(&responder)).await;
    assert_eq!(
        set,
        Ok(CheckRunWrite {
            id: 5001,
            outcome: CheckRunOutcome::Created,
        })
    );
    let requests = responder.requests();
    assert_eq!(count(&requests, "POST"), 1);
    assert_eq!(requests[2].method, "GET");
    assert_eq!(requests[2].path, LOOKUP_PATH);
}

#[tokio::test]
async fn a_probe_that_finds_nothing_creates_again() {
    let responder = Responder::start().await;
    responder.reply(200, NONE);
    responder.drop_connection();
    responder.reply(200, NONE);
    responder.reply(201, CREATED);
    let set = set_pending(&client(&responder)).await;
    assert_eq!(set.map(|write| write.outcome), Ok(CheckRunOutcome::Created));
    assert_eq!(count(&responder.requests(), "POST"), 2);
}

#[tokio::test]
async fn a_refused_write_is_refused() {
    let responder = Responder::start().await;
    responder.reply(200, NONE);
    responder.reply(403, REFUSED);
    let set = set_pending(&client(&responder)).await;
    assert!(
        matches!(
            set,
            Err(CheckRunError::Write(PullWriteError::Refused { .. }))
        ),
        "{set:?}"
    );
}

#[tokio::test]
async fn bad_head_or_long_summary_sends_nothing() {
    let responder = Responder::start().await;
    let writes = client(&responder);
    let short_head = writes
        .set(
            &token(),
            NAME,
            &RevId("3333333".to_owned()),
            CheckRunState::Neutral,
            PENDING_TITLE,
            PENDING_SUMMARY,
        )
        .await;
    assert_eq!(
        short_head,
        Err(CheckRunError::Write(PullWriteError::InvalidRev))
    );
    let long = "é".repeat(MAX_SUMMARY_CHARS + 1);
    let too_long = writes
        .set(
            &token(),
            NAME,
            &head(),
            CheckRunState::Failure,
            PENDING_TITLE,
            &long,
        )
        .await;
    assert_eq!(
        too_long,
        Err(CheckRunError::SummaryTooLong {
            chars: MAX_SUMMARY_CHARS + 1
        })
    );
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn each_state_sends_its_status_and_conclusion() {
    for (state, conclusion) in [
        (CheckRunState::Failure, "failure"),
        (CheckRunState::ActionRequired, "action_required"),
        (CheckRunState::Neutral, "neutral"),
        (CheckRunState::Skipped, "skipped"),
    ] {
        let responder = Responder::start().await;
        responder.reply(200, NONE);
        responder.reply(201, CREATED);
        let set = client(&responder)
            .set(&token(), NAME, &head(), state, DONE_TITLE, DONE_SUMMARY)
            .await;
        assert!(set.is_ok(), "{set:?}");
        let create = body(&responder.requests()[1]);
        assert_eq!(create["status"], "completed");
        assert_eq!(create["conclusion"], conclusion);
    }
}
