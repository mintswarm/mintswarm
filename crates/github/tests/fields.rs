//! Field and label reads and writes, and the field catalogue, against a scripted local server
//! answering with hand-written fixtures in the shape of GitHub's issue-fields API and of its
//! GraphQL `repository.issueFields`.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::time::Duration;

use mintswarm_config::{RepoConfig, load_repo_config, parse_yaml};
use mintswarm_domain::field::{
    FieldCatalogue, FieldError, FieldFinding, FieldRead, FieldRef, FieldSource, FieldValue,
};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_github::{
    Exhausted, Failure, FieldClient, GitHubFieldCatalogue, Permissions, RetryPolicy, Token,
};
use support::{Request, Responder};

const TOKEN: &str = "ghs_f13ldT0kenV4lue";
const VALUES: &str = include_str!("fixtures/fields/issue-field-values.json");
const RECREATED: &str = include_str!("fixtures/fields/field-recreated.json");
const OPTION_MISSING: &str = include_str!("fixtures/fields/option-missing.json");
const LABELS_CONFLICT: &str = include_str!("fixtures/fields/issue-labels-conflict.json");
const ORG_FIELD: &str = include_str!("fixtures/fields/org-field.json");
const VALUES_PATH: &str = "/repos/acme/widgets/issues/7/issue-field-values";
const ISSUE: IssueNumber = IssueNumber(7);
/// The ids the caller resolved for the Effort and Priority fields by name.
const EFFORT_ID: Option<u64> = Some(101);
const PRIORITY_ID: Option<u64> = Some(202);
/// The organisation's issue fields, as the catalogue lists them to resolve an id by name.
const ORG_FIELDS: &str = r#"[{"id":202,"name":"Priority"},{"id":101,"name":"Effort"}]"#;
/// The repository's issue fields as GraphQL `repository.issueFields` gives them, built from
/// GitHub's GraphQL schema as introspected on 2026-12-30 (`Repository.issueFields`,
/// `IssueFieldsConnection`, `IssueFieldSingleSelect`, `IssueFieldText`,
/// `IssueFieldSingleSelectOption`): a connection with `pageInfo` and `nodes` over the
/// `IssueFields` union, each field's id in `fullDatabaseId` as a BigInt string, each option's in
/// `databaseId`, and a node of an unasked type with its `__typename` alone.
const REPO_FIELDS: &str = include_str!("fixtures/fields/repo-fields-graphql.json");
/// The repository read refused, in the shape of the same schema's error reply.
const REPO_REFUSED: &str = include_str!("fixtures/fields/repo-fields-forbidden.json");
const GRAPHQL_PATH: &str = "/graphql";

fn token() -> Token {
    Token::new(TOKEN.to_owned(), 0)
}

#[test]
fn a_pass_token_asks_for_issues_write_and_metadata_read() {
    assert_eq!(
        FieldClient::permissions(),
        Permissions::write(["issues"]).and(Permissions::read(["metadata"]))
    );
    assert_ne!(
        FieldClient::permissions(),
        Permissions::read(["issues", "metadata"])
    );
}

fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

fn size() -> FieldRef {
    FieldRef {
        source: FieldSource::Field {
            name: "Effort".into(),
        },
        options: names(&["XS", "S", "M", "L"]),
    }
}

fn priority() -> FieldRef {
    FieldRef {
        source: FieldSource::Field {
            name: "Priority".into(),
        },
        options: names(&["P0", "P1", "P2"]),
    }
}

fn effort_labels() -> FieldRef {
    FieldRef {
        source: FieldSource::Labels {
            label: "effort:{option}".into(),
        },
        options: names(&["S", "M", "L"]),
    }
}

/// A single attempt per request, so each request takes one scripted reply.
fn single_attempt() -> RetryPolicy {
    RetryPolicy {
        attempts: 1,
        ..RetryPolicy::default()
    }
}

fn client(responder: &Responder) -> FieldClient {
    FieldClient::new(&responder.base, "acme", "widgets")
        .unwrap()
        .with_retry(single_attempt())
}

fn catalogue(responder: &Responder) -> GitHubFieldCatalogue {
    GitHubFieldCatalogue::new(&responder.base, "acme", "widgets", token())
        .unwrap()
        .with_retry(single_attempt())
}

fn value(field_id: Option<u64>, option_id: Option<u64>, name: &str) -> FieldValue {
    FieldValue {
        field_id,
        option_id,
        name: name.into(),
    }
}

fn body(request: &Request) -> serde_json::Value {
    serde_json::from_str(&request.body).unwrap()
}

/// No request shows the token outside its `authorization` header.
fn assert_token_only_in_authorization(requests: &[Request]) {
    for request in requests {
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {TOKEN}").as_str())
        );
        assert!(!request.path.contains(TOKEN));
        assert!(!request.body.contains(TOKEN));
        for (name, value) in &request.headers {
            assert!(name == "authorization" || !value.contains(TOKEN), "{name}");
        }
    }
}

#[tokio::test]
async fn reads_an_effort_value() {
    let responder = Responder::start().await;
    responder.reply(200, VALUES);
    let client = client(&responder);
    let read = client
        .pass(&token())
        .read_field(ISSUE, &size(), EFFORT_ID)
        .await;
    assert_eq!(
        read,
        Ok(FieldRead::Value(value(Some(101), Some(1003), "M")))
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, VALUES_PATH);
    assert_eq!(
        requests[0].header("accept"),
        Some("application/vnd.github+json")
    );
    assert_token_only_in_authorization(&requests);
}

#[tokio::test]
async fn a_same_named_field_with_another_id_is_recreated() {
    let responder = Responder::start().await;
    responder.reply(200, RECREATED);
    let client = client(&responder);
    let error = client
        .pass(&token())
        .read_field(ISSUE, &size(), EFFORT_ID)
        .await
        .unwrap_err();
    assert_eq!(error, FieldError::Field(FieldFinding::FieldRecreated));
    assert!(error.should_resolve_again());
}

#[tokio::test]
async fn an_effort_value_the_map_does_not_list_is_unmapped() {
    let responder = Responder::start().await;
    responder.reply(200, VALUES);
    let mut field = size();
    field.options = names(&["Low", "High"]);
    let read = client(&responder)
        .pass(&token())
        .read_field(ISSUE, &field, EFFORT_ID)
        .await;
    assert_eq!(read, Err(FieldError::Field(FieldFinding::OptionUnmapped)));
}

#[tokio::test]
async fn an_issue_without_the_field_is_unset() {
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    let read = client(&responder)
        .pass(&token())
        .read_field(ISSUE, &size(), EFFORT_ID)
        .await;
    assert_eq!(read, Ok(FieldRead::Unset));
}

#[tokio::test]
async fn size_and_priority_share_one_request() {
    let responder = Responder::start().await;
    responder.reply(200, VALUES);
    let client = client(&responder);
    let pass = client.pass(&token());
    assert_eq!(
        pass.read_field(ISSUE, &size(), EFFORT_ID).await,
        Ok(FieldRead::Value(value(Some(101), Some(1003), "M")))
    );
    assert_eq!(
        pass.read_field(ISSUE, &priority(), PRIORITY_ID).await,
        Ok(FieldRead::Value(value(Some(202), Some(2002), "P1")))
    );
    assert_eq!(responder.requests().len(), 1);
}

#[tokio::test]
async fn an_issue_shows_the_ids_of_its_fields() {
    let responder = Responder::start().await;
    responder.reply(200, VALUES);
    let client = client(&responder);
    let pass = client.pass(&token());
    assert_eq!(pass.issue_field_id(ISSUE, "Effort").await, Ok(Some(101)));
    assert_eq!(pass.issue_field_id(ISSUE, "Priority").await, Ok(Some(202)));
    assert_eq!(pass.issue_field_id(ISSUE, "Severity").await, Ok(None));
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, VALUES_PATH);
}

#[tokio::test]
async fn an_issue_without_values_shows_no_field_id() {
    let responder = Responder::start().await;
    responder.reply(200, "[]");
    let id = client(&responder)
        .pass(&token())
        .issue_field_id(ISSUE, "Effort")
        .await;
    assert_eq!(id, Ok(None));
}

#[tokio::test]
async fn a_recreated_field_shows_its_new_id() {
    let responder = Responder::start().await;
    responder.reply(200, RECREATED);
    let id = client(&responder)
        .pass(&token())
        .issue_field_id(ISSUE, "Effort")
        .await;
    assert_eq!(id, Ok(Some(909)));
}

#[tokio::test]
async fn values_that_are_not_a_list_show_no_field_id() {
    let responder = Responder::start().await;
    responder.reply(200, r#"{"message":"not a list"}"#);
    let error = client(&responder)
        .pass(&token())
        .issue_field_id(ISSUE, "Effort")
        .await
        .unwrap_err();
    assert!(matches!(error, FieldError::Transport(_)), "{error:?}");
}

#[tokio::test]
async fn learning_the_id_and_reading_the_value_share_one_request() {
    let responder = Responder::start().await;
    responder.reply(200, VALUES);
    let client = client(&responder);
    let pass = client.pass(&token());
    let id = pass.issue_field_id(ISSUE, "Effort").await.unwrap();
    assert_eq!(id, EFFORT_ID);
    assert_eq!(
        pass.read_field(ISSUE, &size(), id).await,
        Ok(FieldRead::Value(value(Some(101), Some(1003), "M")))
    );
    assert_eq!(responder.requests().len(), 1);
}

#[tokio::test]
async fn a_second_pass_revalidates_with_the_etag() {
    let responder = Responder::start().await;
    responder.reply_with(200, &[("ETag", "\"v1\"")], VALUES);
    responder.reply_with(304, &[("ETag", "\"v1\"")], "");
    let client = client(&responder);
    client
        .pass(&token())
        .read_field(ISSUE, &size(), EFFORT_ID)
        .await
        .unwrap();
    let read = client
        .pass(&token())
        .read_field(ISSUE, &priority(), PRIORITY_ID)
        .await;
    assert_eq!(
        read,
        Ok(FieldRead::Value(value(Some(202), Some(2002), "P1")))
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].header("if-none-match"), None);
    assert_eq!(requests[1].header("if-none-match"), Some("\"v1\""));
}

#[tokio::test]
async fn writes_an_option_by_name() {
    let responder = Responder::start().await;
    responder.reply(200, VALUES);
    let client = client(&responder);
    client
        .pass(&token())
        .set_field(ISSUE, &size(), EFFORT_ID, Some("M"))
        .await
        .unwrap();
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, VALUES_PATH);
    assert_eq!(
        body(&requests[0]),
        serde_json::json!({"issue_field_values": [{"field_id": 101, "value": "M"}]})
    );
    assert_token_only_in_authorization(&requests);
}

#[tokio::test]
async fn a_write_answered_with_another_value_is_rejected() {
    let responder = Responder::start().await;
    responder.reply(200, VALUES);
    let error = client(&responder)
        .pass(&token())
        .set_field(ISSUE, &size(), EFFORT_ID, Some("L"))
        .await
        .unwrap_err();
    assert_eq!(error, FieldError::Field(FieldFinding::WriteRejected));
    assert!(error.should_resolve_again());
}

#[tokio::test]
async fn a_write_answered_with_an_unmapped_value_is_rejected() {
    let responder = Responder::start().await;
    responder.reply(200, VALUES);
    let mut field = size();
    field.options = names(&["L"]);
    let error = client(&responder)
        .pass(&token())
        .set_field(ISSUE, &field, EFFORT_ID, Some("L"))
        .await
        .unwrap_err();
    assert_eq!(error, FieldError::Field(FieldFinding::WriteRejected));
    assert!(error.should_resolve_again());
}

#[tokio::test]
async fn a_write_answered_under_another_field_id_is_recreated() {
    let responder = Responder::start().await;
    responder.reply(200, RECREATED);
    let error = client(&responder)
        .pass(&token())
        .set_field(ISSUE, &size(), EFFORT_ID, Some("M"))
        .await
        .unwrap_err();
    assert_eq!(error, FieldError::Field(FieldFinding::FieldRecreated));
    assert!(error.should_resolve_again());
}

#[tokio::test]
async fn an_unmapped_option_is_refused_before_any_request() {
    let responder = Responder::start().await;
    let error = client(&responder)
        .pass(&token())
        .set_field(ISSUE, &size(), EFFORT_ID, Some("XXL"))
        .await
        .unwrap_err();
    assert_eq!(error, FieldError::Field(FieldFinding::OptionUnmapped));
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn an_unknown_option_on_write_is_option_missing() {
    let responder = Responder::start().await;
    responder.reply(422, OPTION_MISSING);
    let error = client(&responder)
        .pass(&token())
        .set_field(ISSUE, &size(), EFFORT_ID, Some("L"))
        .await
        .unwrap_err();
    assert_eq!(error, FieldError::Field(FieldFinding::OptionMissing));
    assert!(!error.to_string().contains(TOKEN));
}

#[tokio::test]
async fn a_forbidden_write_without_rate_limit_headers_is_rejected() {
    let responder = Responder::start().await;
    responder.reply(
        403,
        r#"{"message":"Resource not accessible by integration"}"#,
    );
    let error = client(&responder)
        .pass(&token())
        .set_field(ISSUE, &size(), EFFORT_ID, Some("M"))
        .await
        .unwrap_err();
    assert_eq!(error, FieldError::Field(FieldFinding::WriteRejected));
    assert!(error.should_resolve_again());
}

#[tokio::test]
async fn bad_gateway_and_rate_limits_are_exhausted() {
    let responder = Responder::start().await;
    responder.reply(502, "<html>Bad Gateway</html>");
    responder.reply_with(
        403,
        &[("x-ratelimit-remaining", "0")],
        r#"{"message":"API rate limit exceeded"}"#,
    );
    responder.reply_with(429, &[("retry-after", "60")], "{}");
    responder.reply(502, "");
    let client = client(&responder);
    for _ in 0..3 {
        let error = client
            .pass(&token())
            .set_field(ISSUE, &size(), EFFORT_ID, Some("M"))
            .await
            .unwrap_err();
        assert!(
            matches!(error, FieldError::Exhausted(Exhausted { attempts: 1, .. })),
            "{error}"
        );
        assert!(!error.should_resolve_again());
        assert!(!error.to_string().contains(TOKEN));
    }
    // A fresh client, which the last rate limit's pause does not hold back.
    let error = self::client(&responder)
        .pass(&token())
        .read_field(ISSUE, &size(), EFFORT_ID)
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            FieldError::Exhausted(Exhausted {
                attempts: 1,
                last: Failure::Status(502),
                ..
            })
        ),
        "{error}"
    );
}

/// Whether `error` is a rate limit that ended its call before anything was sent.
fn unsent(error: &FieldError) -> bool {
    matches!(
        error,
        FieldError::Exhausted(Exhausted {
            attempts: 0,
            last: Failure::RateLimited { wait: Some(_) },
            ..
        })
    )
}

#[tokio::test]
async fn a_rate_limit_pauses_the_next_field_read() {
    let responder = Responder::start().await;
    responder.reply_with(429, &[("retry-after", "600")], "{}");
    responder.reply(200, VALUES);
    let client = client(&responder);
    for attempts in [1, 0] {
        let error = client
            .pass(&token())
            .read_field(ISSUE, &size(), EFFORT_ID)
            .await
            .unwrap_err();
        assert_eq!(unsent(&error), attempts == 0, "{error}");
    }
    assert_eq!(responder.requests().len(), 1);
}

#[tokio::test]
async fn a_limited_field_read_pauses_the_organisation_s_id_lookup() {
    let responder = Responder::start().await;
    responder.reply_with(429, &[("retry-after", "600")], "{}");
    responder.reply(200, ORG_FIELDS);
    let client = client(&responder);
    let token = token();
    let pass = client.pass(&token);
    let limited = pass.read_field(ISSUE, &size(), EFFORT_ID).await;
    assert!(limited.is_err(), "{limited:?}");
    let error = pass.field_id("Effort").await.unwrap_err();
    assert!(unsent(&error), "{error}");
    assert_eq!(responder.requests().len(), 1);
}

#[tokio::test]
async fn a_pass_finds_the_organisation_s_field_id_by_name() {
    let responder = Responder::start().await;
    responder.reply(200, REPO_REFUSED);
    responder.reply(200, ORG_FIELDS);
    responder.reply(200, REPO_REFUSED);
    responder.reply(200, ORG_FIELDS);
    let client = client(&responder);
    let token = token();
    let pass = client.pass(&token);
    assert_eq!(pass.field_id("Effort").await, Ok(101));
    assert_eq!(
        pass.field_id("Missing").await,
        Err(FieldError::Field(FieldFinding::FieldMissing))
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, GRAPHQL_PATH);
    assert_eq!(
        requests[1].path,
        "/orgs/acme/issue-fields?per_page=100&page=1"
    );
}

#[tokio::test]
async fn a_pass_resolves_a_field_id_through_the_repository() {
    let responder = Responder::start().await;
    responder.reply(200, REPO_FIELDS);
    let client = client(&responder);
    let token = token();
    assert_eq!(client.pass(&token).field_id("Effort").await, Ok(101));
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, GRAPHQL_PATH);
    let sent = body(&requests[0]);
    assert_eq!(sent["variables"]["owner"], "acme");
    assert_eq!(sent["variables"]["repo"], "widgets");
    let query = sent["query"].as_str().unwrap();
    assert!(query.contains("issueFields"), "{query}");
    for fragment in ["IssueFieldSingleSelect", "IssueFieldText"] {
        let start = query.find(&format!("... on {fragment}")).unwrap();
        let fields = &query[start..];
        // The field's own selections, before its options' or the fragment's end.
        let end = [fields.find("options"), fields.find('}')]
            .into_iter()
            .flatten()
            .min()
            .unwrap();
        let fields = &fields[..end];
        assert!(fields.contains("fullDatabaseId"), "{fields}");
        assert!(!fields.contains(" databaseId"), "{fields}");
    }
    assert!(!requests.iter().any(|r| r.path.starts_with("/orgs/")));
}

/// A repository reply with one `Effort` node whose `fullDatabaseId` is `id`.
fn repo_effort(id: &serde_json::Value) -> String {
    serde_json::json!({"data": {"repository": {"issueFields": {
        "pageInfo": {"hasNextPage": false, "endCursor": null},
        "nodes": [{"__typename": "IssueFieldSingleSelect", "fullDatabaseId": id, "name": "Effort",
                   "options": []}],
    }}}})
    .to_string()
}

#[tokio::test]
async fn a_numeric_full_database_id_is_read_too() {
    let responder = Responder::start().await;
    responder.reply(200, repo_effort(&serde_json::json!(101)));
    let client = client(&responder);
    let token = token();
    assert_eq!(client.pass(&token).field_id("Effort").await, Ok(101));
    assert_eq!(responder.requests().len(), 1);
}

#[tokio::test]
async fn an_unparsable_full_database_id_falls_back_to_the_organisation() {
    let responder = Responder::start().await;
    responder.reply(200, repo_effort(&serde_json::json!("x1")));
    responder.reply(200, ORG_FIELDS);
    let client = client(&responder);
    let token = token();
    assert_eq!(client.pass(&token).field_id("Effort").await, Ok(101));
    let requests = responder.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests[1].path.starts_with("/orgs/acme/issue-fields"));
}

#[tokio::test]
async fn a_refused_repository_read_falls_back_to_the_organisation() {
    let responder = Responder::start().await;
    responder.reply(200, REPO_REFUSED);
    responder.reply(200, ORG_FIELDS);
    let client = client(&responder);
    let token = token();
    assert_eq!(client.pass(&token).field_id("Effort").await, Ok(101));
    let requests = responder.requests();
    assert_eq!(requests[0].path, GRAPHQL_PATH);
    assert_eq!(
        requests[1].path,
        "/orgs/acme/issue-fields?per_page=100&page=1"
    );
}

#[tokio::test]
async fn the_repository_s_second_page_is_read() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        serde_json::json!({"data": {"repository": {"issueFields": {
            "pageInfo": {"hasNextPage": true, "endCursor": "Y3Vyc29yOjE="},
            "nodes": [{"__typename": "IssueFieldSingleSelect", "fullDatabaseId": "202",
                       "name": "Priority", "options": []}],
        }}}})
        .to_string(),
    );
    responder.reply(200, REPO_FIELDS);
    let client = client(&responder);
    let token = token();
    assert_eq!(client.pass(&token).field_id("Effort").await, Ok(101));
    let requests = responder.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(
        body(&requests[0])["variables"]["after"],
        serde_json::Value::Null
    );
    assert_eq!(body(&requests[1])["variables"]["after"], "Y3Vyc29yOjE=");
}

#[tokio::test]
async fn a_user_account_with_neither_source_gives_field_missing() {
    let responder = Responder::start().await;
    responder.reply(200, REPO_REFUSED);
    responder.reply(404, r#"{"message":"Not Found"}"#);
    let client = client(&responder);
    let token = token();
    let error = client.pass(&token).field_id("Effort").await.unwrap_err();
    assert_eq!(error, FieldError::Field(FieldFinding::FieldMissing));
    assert!(error.should_resolve_again());
}

#[tokio::test]
async fn a_failed_repository_read_stops_resolution() {
    let responder = Responder::start().await;
    responder.reply(502, "");
    responder.reply(200, ORG_FIELDS);
    let client = client(&responder);
    let token = token();
    let error = client.pass(&token).field_id("Effort").await.unwrap_err();
    assert!(matches!(error, FieldError::Exhausted(_)), "{error}");
    assert_eq!(responder.requests().len(), 1);
}

#[tokio::test]
async fn a_rate_limit_pauses_the_catalogue_s_next_lookup() {
    let responder = Responder::start().await;
    responder.reply_with(429, &[("retry-after", "600")], "{}");
    responder.reply(200, ORG_FIELDS);
    let catalogue = catalogue(&responder);
    let limited = catalogue.field_id("Effort").await;
    assert!(limited.is_err(), "{limited:?}");
    let error = catalogue.field_id("Effort").await.unwrap_err();
    assert!(unsent(&error), "{error}");
    assert_eq!(responder.requests().len(), 1);
}

#[tokio::test]
async fn an_unrelated_not_found_is_refused() {
    let responder = Responder::start().await;
    responder.reply(404, r#"{"message":"Not Found"}"#);
    let error = client(&responder)
        .pass(&token())
        .read_field(ISSUE, &size(), EFFORT_ID)
        .await
        .unwrap_err();
    assert_eq!(
        error,
        FieldError::Refused(format!("GET {VALUES_PATH}: 404 Not Found"))
    );
}

#[tokio::test]
async fn a_clear_deletes_the_field_value() {
    let responder = Responder::start().await;
    responder.reply(204, "");
    client(&responder)
        .pass(&token())
        .set_field(ISSUE, &size(), EFFORT_ID, None)
        .await
        .unwrap();
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "DELETE");
    assert_eq!(requests[0].path, format!("{VALUES_PATH}/101"));
}

#[tokio::test]
async fn a_cleared_value_already_gone_after_a_retry_is_done() {
    let fast = RetryPolicy {
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(1),
        ..RetryPolicy::default()
    };
    // The first DELETE may have cleared it before its answer was lost.
    let responder = Responder::start().await;
    responder.reply(502, "");
    responder.reply(404, r#"{"message":"Not Found"}"#);
    client(&responder)
        .with_retry(fast)
        .pass(&token())
        .set_field(ISSUE, &size(), EFFORT_ID, None)
        .await
        .unwrap();
    let requests = responder.requests();
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|request| request.method == "DELETE"));

    // Without an earlier attempt, the 404 is GitHub's own and still an error.
    let responder = Responder::start().await;
    responder.reply(404, r#"{"message":"Not Found"}"#);
    let error = client(&responder)
        .with_retry(fast)
        .pass(&token())
        .set_field(ISSUE, &size(), EFFORT_ID, None)
        .await
        .unwrap_err();
    assert!(matches!(error, FieldError::Refused(_)), "{error}");
}

#[tokio::test]
async fn a_write_makes_the_next_read_fetch_again() {
    let responder = Responder::start().await;
    responder.reply_with(200, &[("ETag", "\"v1\"")], VALUES);
    responder.reply(204, "");
    responder.reply(200, "[]");
    let client = client(&responder);
    let pass = client.pass(&token());
    pass.read_field(ISSUE, &size(), EFFORT_ID).await.unwrap();
    pass.set_field(ISSUE, &size(), EFFORT_ID, None)
        .await
        .unwrap();
    assert_eq!(
        pass.read_field(ISSUE, &size(), EFFORT_ID).await,
        Ok(FieldRead::Unset)
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[2].header("if-none-match"), None);
}

#[tokio::test]
async fn two_effort_labels_conflict() {
    let responder = Responder::start().await;
    responder.reply(200, LABELS_CONFLICT);
    let read = client(&responder)
        .pass(&token())
        .read_field(ISSUE, &effort_labels(), None)
        .await;
    assert_eq!(
        read,
        Ok(FieldRead::Conflict(vec![
            value(None, None, "S"),
            value(None, None, "L"),
        ]))
    );
    let requests = responder.requests();
    assert_eq!(requests[0].path, "/repos/acme/widgets/issues/7");
}

#[tokio::test]
async fn one_effort_label_reads_as_its_option() {
    let responder = Responder::start().await;
    responder.reply(200, r#"{"labels":[{"name":"Effort:m"},{"name":"bug"}]}"#);
    responder.reply(200, r#"{"labels":[{"name":"effort:XXL"}]}"#);
    let client = client(&responder);
    let read = client
        .pass(&token())
        .read_field(ISSUE, &effort_labels(), None)
        .await;
    assert_eq!(read, Ok(FieldRead::Value(value(None, None, "M"))));
    let read = client
        .pass(&token())
        .read_field(ISSUE, &effort_labels(), None)
        .await;
    assert_eq!(read, Err(FieldError::Field(FieldFinding::OptionUnmapped)));
}

/// The method and path of each request after the first, which reads the issue.
fn writes(responder: &Responder) -> Vec<(String, String)> {
    responder
        .requests()
        .into_iter()
        .skip(1)
        .map(|request| (request.method, request.path))
        .collect()
}

fn write(method: &str, path: &str) -> (String, String) {
    (
        method.to_owned(),
        format!("/repos/acme/widgets/issues/7/labels{path}"),
    )
}

#[tokio::test]
async fn a_label_swap_adds_the_option_and_removes_only_the_roles_labels() {
    let responder = Responder::start().await;
    responder.reply(200, LABELS_CONFLICT);
    responder.reply(200, "[]");
    responder.reply(204, "");
    responder.reply(204, "");
    client(&responder)
        .pass(&token())
        .set_field(ISSUE, &effort_labels(), None, Some("M"))
        .await
        .unwrap();
    assert_eq!(
        writes(&responder),
        [
            write("POST", ""),
            write("DELETE", "/effort%3AS"),
            write("DELETE", "/effort%3AL"),
        ]
    );
    let requests = responder.requests();
    assert_eq!(
        body(&requests[1]),
        serde_json::json!({"labels": ["effort:M"]})
    );
    assert_token_only_in_authorization(&requests);
}

#[tokio::test]
async fn a_label_already_there_is_kept_and_the_others_removed() {
    let responder = Responder::start().await;
    responder.reply(200, LABELS_CONFLICT);
    responder.reply(204, "");
    client(&responder)
        .pass(&token())
        .set_field(ISSUE, &effort_labels(), None, Some("L"))
        .await
        .unwrap();
    assert_eq!(writes(&responder), [write("DELETE", "/effort%3AS")]);
}

#[tokio::test]
async fn a_label_value_set_already_sends_nothing() {
    let responder = Responder::start().await;
    responder.reply(200, r#"{"labels":[{"name":"Effort:m"},{"name":"bug"}]}"#);
    client(&responder)
        .pass(&token())
        .set_field(ISSUE, &effort_labels(), None, Some("M"))
        .await
        .unwrap();
    assert!(writes(&responder).is_empty());
}

#[tokio::test]
async fn a_label_clear_removes_the_roles_labels_already_gone_or_not() {
    let responder = Responder::start().await;
    responder.reply(200, LABELS_CONFLICT);
    responder.reply(404, r#"{"message":"Label does not exist"}"#);
    responder.reply(200, "[]");
    client(&responder)
        .pass(&token())
        .set_field(ISSUE, &effort_labels(), None, None)
        .await
        .unwrap();
    assert_eq!(
        writes(&responder),
        [
            write("DELETE", "/effort%3AS"),
            write("DELETE", "/effort%3AL")
        ]
    );
}

#[tokio::test]
async fn a_refused_label_add_removes_nothing() {
    let responder = Responder::start().await;
    responder.reply(200, LABELS_CONFLICT);
    responder.reply(
        403,
        r#"{"message":"Resource not accessible by integration"}"#,
    );
    let error = client(&responder)
        .pass(&token())
        .set_field(ISSUE, &effort_labels(), None, Some("M"))
        .await
        .unwrap_err();
    assert_eq!(error, FieldError::Field(FieldFinding::WriteRejected));
    assert_eq!(writes(&responder), [write("POST", "")]);
}

#[tokio::test]
async fn a_label_removal_on_a_missing_issue_is_refused() {
    let responder = Responder::start().await;
    responder.reply(200, LABELS_CONFLICT);
    responder.reply(404, r#"{"message":"Not Found"}"#);
    let error = client(&responder)
        .pass(&token())
        .set_field(ISSUE, &effort_labels(), None, None)
        .await
        .unwrap_err();
    assert!(matches!(error, FieldError::Refused(_)), "{error}");
    assert_eq!(writes(&responder), [write("DELETE", "/effort%3AS")]);
}

#[tokio::test]
async fn catalogue_sends_its_token_and_lists_every_option() {
    let responder = Responder::start().await;
    responder.reply(200, REPO_REFUSED);
    responder.reply(200, ORG_FIELDS);
    responder.reply(200, REPO_REFUSED);
    responder.reply(200, ORG_FIELD);
    let catalogue = catalogue(&responder);
    let options = catalogue.options(&size()).await.unwrap();
    assert_eq!(
        options,
        vec![
            value(Some(101), Some(1001), "XS"),
            value(Some(101), Some(1002), "S"),
            value(Some(101), Some(1003), "M"),
            value(Some(101), Some(1004), "L"),
            value(Some(101), Some(1005), "Huge"),
        ]
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 4);
    let methods: Vec<&str> = requests.iter().map(|r| r.method.as_str()).collect();
    assert_eq!(methods, ["POST", "GET", "POST", "GET"]);
    assert_eq!(requests[0].path, GRAPHQL_PATH);
    assert_eq!(
        requests[1].path,
        "/orgs/acme/issue-fields?per_page=100&page=1"
    );
    assert_eq!(requests[2].path, GRAPHQL_PATH);
    assert_eq!(requests[3].path, "/orgs/acme/issue-fields/101");
    assert_token_only_in_authorization(&requests);
}

#[tokio::test]
async fn the_catalogue_lists_options_through_the_repository() {
    let responder = Responder::start().await;
    responder.reply(200, REPO_FIELDS);
    responder.reply(200, REPO_FIELDS);
    let catalogue = catalogue(&responder);
    let options = catalogue.options(&size()).await.unwrap();
    assert_eq!(
        options,
        vec![
            value(Some(101), Some(1001), "XS"),
            value(Some(101), Some(1002), "S"),
            value(Some(101), Some(1003), "M"),
            value(Some(101), Some(1004), "L"),
            value(Some(101), Some(1005), "Huge"),
        ]
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 2);
    assert!(
        requests
            .iter()
            .all(|r| r.method == "POST" && r.path == GRAPHQL_PATH)
    );
    assert_token_only_in_authorization(&requests);
}

#[tokio::test]
async fn catalogue_lists_matching_labels_page_by_page() {
    let responder = Responder::start().await;
    // A full first page, its last label an effort label, then a short second page.
    let first: Vec<serde_json::Value> = (0..99)
        .map(|n| serde_json::json!({"name": format!("other-{n}")}))
        .chain([serde_json::json!({"name": "effort:S"})])
        .collect();
    responder.reply(200, serde_json::Value::from(first).to_string());
    responder.reply(200, r#"[{"name":"Effort:XL"},{"name":"bug"}]"#);
    let catalogue = catalogue(&responder);
    let options = catalogue.options(&effort_labels()).await.unwrap();
    assert_eq!(
        options,
        vec![value(None, None, "S"), value(None, None, "XL")]
    );
    let paths: Vec<String> = responder.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(
        paths,
        [
            "/repos/acme/widgets/labels?per_page=100&page=1",
            "/repos/acme/widgets/labels?per_page=100&page=2",
        ]
    );
}

#[tokio::test]
async fn invalid_repository_names_are_refused() {
    assert!(FieldClient::new("http://127.0.0.1:1", "acme", "../x").is_err());
    assert!(GitHubFieldCatalogue::new("http://127.0.0.1:1", "", "widgets", token()).is_err());
}

#[tokio::test]
async fn catalogue_reads_a_missing_field_as_field_missing() {
    let responder = Responder::start().await;
    responder.reply(200, REPO_REFUSED);
    responder.reply(404, r#"{"message":"Not Found"}"#);
    responder.reply(200, REPO_REFUSED);
    responder.reply(502, "");
    let catalogue = catalogue(&responder);
    let error = catalogue.field_options(101).await.unwrap_err();
    assert_eq!(error, FieldError::Field(FieldFinding::FieldMissing));
    assert!(error.should_resolve_again());
    let error = catalogue.field_options(101).await.unwrap_err();
    assert!(matches!(error, FieldError::Exhausted(_)), "{error}");
}

#[tokio::test]
async fn catalogue_resolves_a_field_id_by_name() {
    let responder = Responder::start().await;
    responder.reply(200, REPO_REFUSED);
    responder.reply(200, ORG_FIELDS);
    responder.reply(200, REPO_REFUSED);
    responder.reply(200, ORG_FIELDS);
    responder.reply(502, "");
    let catalogue = catalogue(&responder);
    assert_eq!(catalogue.field_id("Effort").await, Ok(101));
    let error = catalogue.field_id("Size").await.unwrap_err();
    assert_eq!(error, FieldError::Field(FieldFinding::FieldMissing));
    assert!(error.should_resolve_again());
    let error = catalogue.field_id("Effort").await.unwrap_err();
    assert!(matches!(error, FieldError::Exhausted(_)), "{error}");
    let requests = responder.requests();
    assert_eq!(requests.len(), 5);
    assert_eq!(requests[4].path, GRAPHQL_PATH);
    assert_token_only_in_authorization(&requests);
}

#[tokio::test]
async fn a_field_source_without_a_resolved_id_is_missing_before_any_request() {
    let responder = Responder::start().await;
    let client = client(&responder);
    let pass = client.pass(&token());
    let missing = FieldError::Field(FieldFinding::FieldMissing);
    assert_eq!(
        pass.read_field(ISSUE, &size(), None).await,
        Err(missing.clone())
    );
    assert_eq!(
        pass.set_field(ISSUE, &size(), None, Some("M")).await,
        Err(missing)
    );
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn a_label_pattern_without_its_option_is_refused_before_any_request() {
    let responder = Responder::start().await;
    let field = FieldRef {
        source: FieldSource::Labels {
            label: "effort".into(),
        },
        options: names(&["S", "M", "L"]),
    };
    let missing = FieldError::Field(FieldFinding::FieldMissing);
    let client = client(&responder);
    let pass = client.pass(&token());
    assert_eq!(
        pass.read_field(ISSUE, &field, None).await,
        Err(missing.clone())
    );
    assert_eq!(
        pass.set_field(ISSUE, &field, None, Some("M")).await,
        Err(missing.clone())
    );
    assert_eq!(
        pass.set_field(ISSUE, &field, None, None).await,
        Err(missing.clone())
    );
    let catalogue = catalogue(&responder);
    assert_eq!(catalogue.options(&field).await, Err(missing));
    assert!(responder.requests().is_empty());
}

/// The repository config snapshot the config crate exports.
const REPO_CONFIG: &str = mintswarm_config::test_fixtures::REPO_CONFIG;
/// The id the caller resolved for the msw-state field by name.
const STATE_ID: Option<u64> = Some(303);

/// `tracker.state.field_ref()` of the config snapshot, with `tracker.state.source` set to `source`.
fn state_ref(source: &str) -> FieldRef {
    let config = if source == "field" {
        load_repo_config(REPO_CONFIG).unwrap()
    } else {
        let mut value = parse_yaml(REPO_CONFIG).unwrap();
        value["tracker"]["state"]["source"] = serde_json::json!(source);
        RepoConfig::from_value(value).unwrap()
    };
    config.state().unwrap().field_ref()
}

fn state_values(name: &str) -> String {
    serde_json::json!([{
        "issue_field_id": 303,
        "issue_field_name": "msw-state",
        "data_type": "single_select",
        "value": name,
        "single_select_option": { "id": 3007, "name": name, "color": "gray" }
    }])
    .to_string()
}

#[tokio::test]
async fn the_state_field_ref_reads_and_writes_the_msw_state_field() {
    let field = state_ref("field");
    assert_eq!(
        field.source,
        FieldSource::Field {
            name: "msw-state".into()
        }
    );
    let responder = Responder::start().await;
    responder.reply(200, state_values("awaiting approval"));
    responder.reply(200, state_values("plan approved"));
    let client = client(&responder);
    let read = client
        .pass(&token())
        .read_field(ISSUE, &field, STATE_ID)
        .await;
    assert_eq!(
        read,
        Ok(FieldRead::Value(value(
            Some(303),
            Some(3007),
            "awaiting approval"
        )))
    );
    client
        .pass(&token())
        .set_field(ISSUE, &field, STATE_ID, Some("plan approved"))
        .await
        .unwrap();
    let requests = responder.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[1].method, "POST");
    assert_eq!(
        body(&requests[1]),
        serde_json::json!({"issue_field_values": [{"field_id": 303, "value": "plan approved"}]})
    );
}

#[tokio::test]
async fn the_state_field_ref_reads_and_writes_msw_state_labels() {
    let field = state_ref("labels");
    assert_eq!(
        field.source,
        FieldSource::Labels {
            label: "msw-state:{option}".into()
        }
    );
    let responder = Responder::start().await;
    responder.reply(200, r#"{"labels":[{"name":"bug"}]}"#);
    responder.reply(200, "[]");
    responder.reply(
        200,
        r#"{"labels":[{"name":"bug"},{"name":"msw-state:awaiting approval"}]}"#,
    );
    let client = client(&responder);
    client
        .pass(&token())
        .set_field(ISSUE, &field, None, Some("awaiting approval"))
        .await
        .unwrap();
    let requests = responder.requests();
    assert_eq!(requests[1].method, "POST");
    assert_eq!(
        body(&requests[1]),
        serde_json::json!({"labels": ["msw-state:awaiting approval"]})
    );
    let read = client.pass(&token()).read_field(ISSUE, &field, None).await;
    assert_eq!(
        read,
        Ok(FieldRead::Value(value(None, None, "awaiting approval")))
    );
}

#[tokio::test]
async fn the_state_field_ref_refuses_an_unlisted_value() {
    let responder = Responder::start().await;
    let error = client(&responder)
        .pass(&token())
        .set_field(ISSUE, &state_ref("field"), STATE_ID, Some("parked"))
        .await
        .unwrap_err();
    assert_eq!(error, FieldError::Field(FieldFinding::OptionUnmapped));
    assert!(responder.requests().is_empty());
}

/// Issue field values with a single-select `msw-state`, a text `Notes` and an empty `Owner`.
const NAMED_VALUES: &str = r#"[
  {"issue_field_id": 301, "issue_field_name": "msw-state", "data_type": "single_select",
   "value": "ready", "single_select_option": {"id": 3001, "name": "ready", "color": "green"}},
  {"issue_field_id": 302, "issue_field_name": "Notes", "data_type": "text",
   "value": "waiting on the board"},
  {"issue_field_id": 303, "issue_field_name": "Owner", "data_type": "text", "value": ""}
]"#;

#[tokio::test]
async fn read_named_returns_a_single_select_option_s_name() {
    let responder = Responder::start().await;
    responder.reply(200, NAMED_VALUES);
    let client = client(&responder);
    let read = client.pass(&token()).read_named(ISSUE, "msw-state").await;
    assert_eq!(read, Ok(Some(String::from("ready"))));
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, VALUES_PATH);
}

#[tokio::test]
async fn read_named_returns_a_text_value() {
    let responder = Responder::start().await;
    responder.reply(200, NAMED_VALUES);
    let client = client(&responder);
    let read = client.pass(&token()).read_named(ISSUE, "Notes").await;
    assert_eq!(read, Ok(Some(String::from("waiting on the board"))));
}

#[tokio::test]
async fn read_named_without_that_field_is_none() {
    let responder = Responder::start().await;
    responder.reply(200, NAMED_VALUES);
    let client = client(&responder);
    let read = client.pass(&token()).read_named(ISSUE, "Priority").await;
    assert_eq!(read, Ok(None));
}

#[tokio::test]
async fn read_named_of_an_empty_value_is_none() {
    let responder = Responder::start().await;
    responder.reply(200, NAMED_VALUES);
    let client = client(&responder);
    let read = client.pass(&token()).read_named(ISSUE, "Owner").await;
    assert_eq!(read, Ok(None));
}

#[tokio::test]
async fn read_named_of_values_that_are_not_a_list_is_transport() {
    let responder = Responder::start().await;
    responder.reply(200, r#"{"message": "not a list"}"#);
    let client = client(&responder);
    let read = client.pass(&token()).read_named(ISSUE, "msw-state").await;
    assert!(matches!(read, Err(FieldError::Transport(_))), "{read:?}");
}

#[tokio::test]
async fn named_reads_and_the_field_id_share_one_request_in_a_pass() {
    let responder = Responder::start().await;
    responder.reply(200, NAMED_VALUES);
    let client = client(&responder);
    let pass = client.pass(&token());
    assert_eq!(
        pass.read_named(ISSUE, "msw-state").await,
        Ok(Some(String::from("ready")))
    );
    assert_eq!(
        pass.read_named(ISSUE, "Notes").await,
        Ok(Some(String::from("waiting on the board")))
    );
    assert_eq!(pass.issue_field_id(ISSUE, "msw-state").await, Ok(Some(301)));
    assert_eq!(responder.requests().len(), 1);
}

#[tokio::test]
async fn a_second_pass_of_named_reads_revalidates_with_the_etag() {
    let responder = Responder::start().await;
    responder.reply_with(200, &[("ETag", "\"n1\"")], NAMED_VALUES);
    responder.reply_with(304, &[("ETag", "\"n1\"")], "");
    let client = client(&responder);
    assert_eq!(
        client.pass(&token()).read_named(ISSUE, "msw-state").await,
        Ok(Some(String::from("ready")))
    );
    assert_eq!(
        client.pass(&token()).read_named(ISSUE, "Notes").await,
        Ok(Some(String::from("waiting on the board")))
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].header("if-none-match"), None);
    assert_eq!(requests[1].header("if-none-match"), Some("\"n1\""));
}
