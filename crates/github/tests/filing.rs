//! Keyed filing against a scripted local server answering with hand-written replies in the shape
//! of GitHub's issues and issue-fields API, holding only the fields the filing reads.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::issue_key::{IssueKey, with_key};
use mintswarm_domain::tracker::Login;
use mintswarm_github::{
    Closed, ContentLimiter, FieldClient, FieldIds, FieldPass, Filed, Filing, FilingError,
    IssueFiling, IssueWrites, Outcome, ResolveFuture, RetryPolicy, Token,
};
use support::{Request, Responder};

const BEE: &str = "mintswarm-dev-bee[bot]";
const TITLE: &str = "Idea: file issues through the runner";
const BODY: &str = "## Problem\n\nIssues are filed by hand.\n";
const KEY: &str = "qa/790:q1";
const ISSUES: &str = "/repos/mintswarm/mintswarm/issues";
const LISTING: &str = "/repos/mintswarm/mintswarm/issues?creator=mintswarm-dev-bee%5Bbot%5D&state=all&sort=created&direction=desc&since=1970-01-01T00%3A00%3A00Z&per_page=100&page=1";
const VALUES_601: &str = "/repos/mintswarm/mintswarm/issues/601/issue-field-values";
const ISSUE_601: &str = "/repos/mintswarm/mintswarm/issues/601";

fn token() -> Token {
    Token::new("ghs_f1l1ngT0kenV4lue".to_owned(), 0)
}

fn key() -> IssueKey {
    IssueKey::parse(KEY).unwrap()
}

fn marked() -> String {
    with_key(BODY, &key())
}

fn fast_retries() -> RetryPolicy {
    RetryPolicy {
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(1),
        ..RetryPolicy::default()
    }
}

/// A filing on the responder, whose creates probe once, with no listing waits.
fn filing_on(responder: &Responder) -> IssueFiling {
    let limiter = Arc::new(ContentLimiter::new(mintswarm_github::Clock::system()));
    let writes = IssueWrites::new(&responder.base, "mintswarm", "mintswarm", limiter)
        .unwrap()
        .with_retry(fast_retries());
    let fields = FieldClient::new(&responder.base, "mintswarm", "mintswarm")
        .unwrap()
        .with_retry(fast_retries());
    IssueFiling::new(writes, fields).with_listing_waits(Vec::new())
}

/// Field ids from a fixed table of `(name, id)` rows, in order: a resolve gives the first row's id
/// for the name other than the one skipped, and every call is recorded.
struct StubIds {
    table: Vec<(String, u64)>,
    calls: Mutex<Vec<(u64, String, Option<u64>)>>,
}

impl StubIds {
    fn new(table: &[(&str, u64)]) -> Self {
        Self {
            table: table
                .iter()
                .map(|(name, id)| ((*name).to_owned(), *id))
                .collect(),
            calls: Mutex::new(Vec::new()),
        }
    }
}

impl FieldIds for StubIds {
    fn resolve<'a>(
        &'a self,
        _pass: &'a FieldPass<'_>,
        issue: IssueNumber,
        name: &'a str,
        skip: Option<u64>,
    ) -> ResolveFuture<'a> {
        self.calls
            .lock()
            .unwrap()
            .push((issue.0, name.to_owned(), skip));
        let id = self
            .table
            .iter()
            .find(|(row, id)| row == name && Some(*id) != skip)
            .map(|(_, id)| *id);
        Box::pin(async move { Ok(id) })
    }
}

fn labels() -> Vec<String> {
    vec!["mintswarm".to_owned(), "component:runner".to_owned()]
}

fn fields() -> Vec<(String, String)> {
    vec![
        ("Effort".to_owned(), "S".to_owned()),
        ("msw-short-title".to_owned(), "Issue filing tool".to_owned()),
    ]
}

/// The filing every test files, with `fields` and `closed`.
async fn file(
    filing: &IssueFiling,
    ids: &StubIds,
    fields: &[(String, String)],
    closed: Option<Closed>,
) -> Result<Filed, FilingError> {
    let key = key();
    let labels = labels();
    let request = Filing {
        key: &key,
        title: TITLE,
        body: BODY,
        type_name: Some("Idea"),
        labels: &labels,
        milestone: Some(32),
        fields,
        closed,
    };
    filing
        .file(&token(), &request, ids, &Login(BEE.to_owned()), UNIX_EPOCH)
        .await
}

/// An issue as GitHub answers a create or a read: the type `Idea`, the test's labels and
/// milestone 32.
fn issue_reply(number: u64) -> serde_json::Value {
    serde_json::json!({
        "id": number * 10, "number": number, "title": TITLE, "body": marked(),
        "html_url": format!("https://github.com/mintswarm/mintswarm/issues/{number}"),
        "state": "open",
        "type": {"id": 3, "name": "Idea"},
        "labels": [{"id": 1, "name": "mintswarm"}, {"id": 2, "name": "Component:Runner"}],
        "milestone": {"id": 14_000_032, "number": 32},
    })
}

/// A listing entry by the bee, created in 2026, with `body`, `state` and `reason`.
fn listed(number: u64, body: &str, state: &str, reason: Option<&str>) -> serde_json::Value {
    serde_json::json!({
        "id": number * 10, "number": number, "title": TITLE, "body": body,
        "html_url": format!("https://github.com/mintswarm/mintswarm/issues/{number}"),
        "state": state, "state_reason": reason,
        "user": {"login": BEE},
        "created_at": "2026-12-01T10:00:00Z",
    })
}

fn listing(entries: &[serde_json::Value]) -> String {
    serde_json::Value::Array(entries.to_vec()).to_string()
}

/// The field values GitHub answers a write of `value` to the field `name` with id `id`.
fn values(id: u64, name: &str, value: &str) -> String {
    serde_json::json!([{"issue_field_id": id, "issue_field_name": name, "value": value}])
        .to_string()
}

fn closed_reply(reason: &str) -> String {
    serde_json::json!({"state": "closed", "state_reason": reason}).to_string()
}

fn body(request: &Request) -> serde_json::Value {
    serde_json::from_str(&request.body).unwrap()
}

fn methods(requests: &[Request]) -> Vec<&str> {
    requests.iter().map(|r| r.method.as_str()).collect()
}

fn creates(requests: &[Request]) -> usize {
    requests
        .iter()
        .filter(|r| r.method == "POST" && r.path == ISSUES)
        .count()
}

fn filed(number: u64, outcome: Outcome) -> Filed {
    Filed {
        number: IssueNumber(number),
        url: format!("https://github.com/mintswarm/mintswarm/issues/{number}"),
        outcome,
    }
}

#[tokio::test]
async fn a_key_on_an_existing_bee_issue_is_found_and_nothing_is_created() {
    let responder = Responder::start().await;
    let other = listed(602, "Another filing.", "open", None);
    responder.reply(200, listing(&[other, listed(601, &marked(), "open", None)]));
    let ids = StubIds::new(&[("Effort", 11)]);
    let filing = filing_on(&responder);
    assert_eq!(
        file(&filing, &ids, &[], None).await.unwrap(),
        filed(601, Outcome::Found)
    );
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["GET"]);
    assert_eq!(requests[0].path, LISTING);
    assert_eq!(creates(&requests), 0);
}

#[tokio::test]
async fn two_issues_carrying_the_key_fail_with_no_create() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        listing(&[
            listed(603, &marked(), "open", None),
            listed(601, &marked(), "closed", Some("completed")),
        ]),
    );
    let ids = StubIds::new(&[("Effort", 11)]);
    let error = file(&filing_on(&responder), &ids, &[], None)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, FilingError::SeveralCarriers { issues, .. }
            if issues == &[IssueNumber(603), IssueNumber(601)]),
        "{error:?}"
    );
    assert_eq!(creates(&responder.requests()), 0);
}

#[tokio::test]
async fn a_listing_that_cannot_be_read_fails_the_lookup_with_no_create() {
    let responder = Responder::start().await;
    responder.reply(200, r#"{"not": "a page"}"#);
    let ids = StubIds::new(&[("Effort", 11)]);
    let error = file(&filing_on(&responder), &ids, &[], None)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, FilingError::Lookup { key: found, .. } if found == &key()),
        "{error:?}"
    );
    assert_eq!(creates(&responder.requests()), 0);
}

#[tokio::test]
async fn a_body_holding_a_key_marker_is_refused_before_any_request() {
    let responder = Responder::start().await;
    let key = key();
    let body = marked();
    let request = Filing {
        key: &key,
        title: TITLE,
        body: &body,
        type_name: None,
        labels: &[],
        milestone: None,
        fields: &[],
        closed: None,
    };
    let ids = StubIds::new(&[]);
    let error = filing_on(&responder)
        .file(&token(), &request, &ids, &Login(BEE.to_owned()), UNIX_EPOCH)
        .await
        .unwrap_err();
    assert!(matches!(error, FilingError::MarkerInBody), "{error:?}");
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn a_lost_create_the_lookup_finds_is_filed_after_one_read() {
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.drop_connection();
    // The create's own probe reads once and cannot tell.
    responder.reply(200, "[]");
    responder.reply(200, listing(&[listed(601, &marked(), "open", None)]));
    responder.reply(200, issue_reply(601).to_string());
    let ids = StubIds::new(&[("Effort", 11)]);
    assert_eq!(
        file(&filing_on(&responder), &ids, &[], None).await.unwrap(),
        filed(601, Outcome::Filed)
    );
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["GET", "POST", "GET", "GET", "GET"]);
    assert_eq!(creates(&requests), 1);
    assert_eq!(requests[3].path, LISTING);
    assert_eq!(requests[4].path, ISSUE_601);
}

#[tokio::test]
async fn a_lost_create_the_lookup_reads_back_is_checked() {
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.drop_connection();
    responder.reply(200, "[]");
    responder.reply(200, listing(&[listed(601, &marked(), "open", None)]));
    let mut reply = issue_reply(601);
    reply["type"] = serde_json::Value::Null;
    responder.reply(200, reply.to_string());
    let ids = StubIds::new(&[("Effort", 11)]);
    let error = file(&filing_on(&responder), &ids, &[], None)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, FilingError::NotKept { issue, .. } if issue == &IssueNumber(601)),
        "{error:?}"
    );
    assert_eq!(creates(&responder.requests()), 1);
}

#[tokio::test]
async fn a_lost_create_the_lookup_does_not_find_is_sent_once_more() {
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.drop_connection();
    responder.reply(200, "[]");
    responder.reply(200, "[]");
    responder.reply(201, issue_reply(601).to_string());
    let ids = StubIds::new(&[("Effort", 11)]);
    assert_eq!(
        file(&filing_on(&responder), &ids, &[], None).await.unwrap(),
        filed(601, Outcome::Filed)
    );
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["GET", "POST", "GET", "GET", "POST"]);
    assert_eq!(creates(&requests), 2);
    assert_eq!(requests[3].path, LISTING);
    assert_eq!(body(&requests[1]), body(&requests[4]));
}

#[tokio::test]
async fn two_lost_creates_with_empty_lookups_fail_after_two_creates() {
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    for _ in 0..2 {
        responder.drop_connection();
        responder.reply(200, "[]");
        responder.reply(200, "[]");
    }
    let ids = StubIds::new(&[("Effort", 11)]);
    let error = file(&filing_on(&responder), &ids, &[], None)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, FilingError::Unknown { key: found } if found == &key()),
        "{error:?}"
    );
    let requests = responder.requests();
    assert_eq!(
        methods(&requests),
        ["GET", "POST", "GET", "GET", "POST", "GET", "GET"]
    );
    assert_eq!(creates(&requests), 2);
}

#[tokio::test]
async fn a_create_applies_the_type_labels_milestone_fields_and_close() {
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(201, issue_reply(601).to_string());
    responder.reply(200, "[]");
    responder.reply(200, values(11, "Effort", "S"));
    responder.reply(200, "[]");
    responder.reply(200, values(21, "msw-short-title", "Issue filing tool"));
    responder.reply(200, closed_reply("not_planned"));
    let ids = StubIds::new(&[("Effort", 11), ("msw-short-title", 21)]);
    assert_eq!(
        file(
            &filing_on(&responder),
            &ids,
            &fields(),
            Some(Closed::NotPlanned)
        )
        .await
        .unwrap(),
        filed(601, Outcome::Filed)
    );
    let requests = responder.requests();
    assert_eq!(
        methods(&requests),
        ["GET", "POST", "GET", "POST", "GET", "POST", "PATCH"]
    );
    assert_eq!(requests[1].path, ISSUES);
    assert_eq!(
        body(&requests[1]),
        serde_json::json!({
            "title": TITLE, "body": marked(),
            "labels": ["mintswarm", "component:runner"],
            "type": "Idea", "milestone": 32,
        })
    );
    assert_eq!(requests[2].path, VALUES_601);
    assert_eq!(requests[3].path, VALUES_601);
    assert_eq!(
        body(&requests[3]),
        serde_json::json!({"issue_field_values": [{"field_id": 11, "value": "S"}]})
    );
    assert_eq!(
        body(&requests[5]),
        serde_json::json!({
            "issue_field_values": [{"field_id": 21, "value": "Issue filing tool"}]
        })
    );
    assert_eq!(requests[6].path, ISSUE_601);
    assert_eq!(
        body(&requests[6]),
        serde_json::json!({"state": "closed", "state_reason": "not_planned"})
    );
}

#[tokio::test]
async fn a_label_the_answer_drops_fails_naming_the_issue() {
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    let mut reply = issue_reply(601);
    reply["labels"] = serde_json::json!([{"id": 1, "name": "mintswarm"}]);
    responder.reply(201, reply.to_string());
    let ids = StubIds::new(&[("Effort", 11)]);
    let error = file(&filing_on(&responder), &ids, &[], None)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, FilingError::NotKept { issue, .. } if issue == &IssueNumber(601)),
        "{error:?}"
    );
    assert!(error.to_string().starts_with("#601: "), "{error}");
}

#[tokio::test]
async fn a_field_answered_with_another_value_twice_fails_naming_the_issue() {
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(201, issue_reply(601).to_string());
    responder.reply(200, "[]");
    responder.reply(200, values(11, "Effort", "M"));
    responder.reply(200, "[]");
    responder.reply(200, values(12, "Effort", "M"));
    let ids = StubIds::new(&[("Effort", 11), ("Effort", 12)]);
    let effort = vec![("Effort".to_owned(), "S".to_owned())];
    let error = file(&filing_on(&responder), &ids, &effort, None)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, FilingError::FieldRejected { issue, field, .. }
            if issue == &IssueNumber(601) && field == "Effort"),
        "{error:?}"
    );
    let requests = responder.requests();
    assert_eq!(
        methods(&requests),
        ["GET", "POST", "GET", "POST", "GET", "POST"]
    );
    assert_eq!(
        *ids.calls.lock().unwrap(),
        [
            (601, "Effort".to_owned(), None),
            (601, "Effort".to_owned(), Some(11))
        ]
    );
}

#[tokio::test]
async fn a_field_rejected_once_is_retried_with_the_other_id() {
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(201, issue_reply(601).to_string());
    responder.reply(200, "[]");
    responder.reply(
        403,
        r#"{"message":"Resource not accessible by integration"}"#,
    );
    responder.reply(200, "[]");
    responder.reply(200, values(12, "Effort", "S"));
    let ids = StubIds::new(&[("Effort", 11), ("Effort", 12)]);
    let effort = vec![("Effort".to_owned(), "S".to_owned())];
    assert_eq!(
        file(&filing_on(&responder), &ids, &effort, None)
            .await
            .unwrap(),
        filed(601, Outcome::Filed)
    );
    let requests = responder.requests();
    assert_eq!(
        body(&requests[5]),
        serde_json::json!({"issue_field_values": [{"field_id": 12, "value": "S"}]})
    );
}

#[tokio::test]
async fn a_field_with_no_id_fails_naming_the_field_and_the_issue() {
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(201, issue_reply(601).to_string());
    responder.reply(200, "[]");
    let ids = StubIds::new(&[]);
    let effort = vec![("Effort".to_owned(), "S".to_owned())];
    let error = file(&filing_on(&responder), &ids, &effort, None)
        .await
        .unwrap_err();
    assert!(
        matches!(&error, FilingError::NoFieldId { issue, field }
            if issue == &IssueNumber(601) && field == "Effort"),
        "{error:?}"
    );
}

#[tokio::test]
async fn a_close_answered_with_another_reason_fails_naming_the_issue() {
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(201, issue_reply(601).to_string());
    responder.reply(200, closed_reply("completed"));
    responder.reply(200, closed_reply("completed"));
    let ids = StubIds::new(&[("Effort", 11)]);
    let error = file(&filing_on(&responder), &ids, &[], Some(Closed::NotPlanned))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, FilingError::NotKept { issue, .. } if issue == &IssueNumber(601)),
        "{error:?}"
    );
    assert_eq!(
        methods(&responder.requests()),
        ["GET", "POST", "PATCH", "PATCH"]
    );
}

#[tokio::test]
async fn a_duplicate_close_reads_the_target_for_its_id() {
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    responder.reply(201, issue_reply(601).to_string());
    responder.reply(200, issue_reply(500).to_string());
    responder.reply(200, closed_reply("duplicate"));
    let ids = StubIds::new(&[("Effort", 11)]);
    let duplicate = Closed::Duplicate {
        of: IssueNumber(500),
    };
    assert_eq!(
        file(&filing_on(&responder), &ids, &[], Some(duplicate))
            .await
            .unwrap(),
        filed(601, Outcome::Filed)
    );
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["GET", "POST", "GET", "PATCH"]);
    assert_eq!(requests[2].path, "/repos/mintswarm/mintswarm/issues/500");
    assert_eq!(
        body(&requests[3]),
        serde_json::json!({
            "state": "closed", "state_reason": "duplicate", "duplicate_issue_id": 5000,
        })
    );
}

#[tokio::test]
async fn a_found_open_issue_without_field_values_gets_its_fields_and_close() {
    let responder = Responder::start().await;
    responder.reply(200, listing(&[listed(601, &marked(), "open", None)]));
    responder.reply(200, "[]");
    responder.reply(200, values(11, "Effort", "S"));
    responder.reply(200, closed_reply("completed"));
    let ids = StubIds::new(&[("Effort", 11)]);
    let effort = vec![("Effort".to_owned(), "S".to_owned())];
    assert_eq!(
        file(
            &filing_on(&responder),
            &ids,
            &effort,
            Some(Closed::Completed)
        )
        .await
        .unwrap(),
        filed(601, Outcome::Found)
    );
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["GET", "GET", "POST", "PATCH"]);
    assert_eq!(creates(&requests), 0);
    assert_eq!(requests[2].path, VALUES_601);
    assert_eq!(requests[3].path, ISSUE_601);
}

#[tokio::test]
async fn a_found_closed_issue_keeps_its_reason_and_its_field_value() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        listing(&[listed(601, &marked(), "closed", Some("completed"))]),
    );
    responder.reply(200, values(11, "Effort", "L"));
    let ids = StubIds::new(&[("Effort", 11)]);
    let effort = vec![("Effort".to_owned(), "S".to_owned())];
    assert_eq!(
        file(
            &filing_on(&responder),
            &ids,
            &effort,
            Some(Closed::NotPlanned)
        )
        .await
        .unwrap(),
        filed(601, Outcome::Found)
    );
    let requests = responder.requests();
    assert_eq!(methods(&requests), ["GET", "GET"]);
    assert!(
        requests
            .iter()
            .all(|r| r.method != "PATCH" && !(r.method == "POST" && r.path == VALUES_601))
    );
    assert!(ids.calls.lock().unwrap().is_empty());
}

#[test]
fn a_filing_token_asks_for_issues_write_and_metadata_read() {
    assert_eq!(
        IssueFiling::permissions(),
        FieldClient::permissions(),
        "a filing writes issues and their field values, and reads metadata"
    );
}
