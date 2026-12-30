//! Creating issue fields and adding options against a scripted local server: the requests' paths
//! and bodies, a 422 read again by the status and a second listing alone, never GitHub's error
//! text, refusals per field and option, and the token in its header only.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::time::Duration;

use mintswarm_github::{
    FieldCreated, IssueField, IssueFieldWriteError, IssueFieldWrites, RetryPolicy, Token, Written,
};
use serde_json::{Value, json};
use support::{Request, Responder};

const TOKEN: &str = "ghp_0peRat0rT0kenV4lue";
const FIELDS: &str = "/orgs/acme/issue-fields";
const FIELDS_PAGE: &str = "/orgs/acme/issue-fields?per_page=100&page=1";

fn one_attempt() -> RetryPolicy {
    RetryPolicy {
        attempts: 1,
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(1),
        ..RetryPolicy::default()
    }
}

fn client(responder: &Responder) -> IssueFieldWrites {
    IssueFieldWrites::new(&responder.base, "acme", Token::new(TOKEN.to_owned(), 0))
        .unwrap()
        .with_retry(one_attempt())
}

fn names(list: &[&str]) -> Vec<String> {
    list.iter().map(|name| (*name).to_owned()).collect()
}

fn body(request: &Request) -> Value {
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
    }
}

/// An error body whose text no test may depend on.
const REFUSAL: &str = r#"{"message":"Validation Failed","errors":[{"code":"already_exists"}]}"#;

#[tokio::test]
async fn a_single_select_field_is_created_with_its_options() {
    let server = Responder::start().await;
    server.reply(201, r#"{"id": 9, "name": "Priority"}"#);
    let options = names(&["Urgent", "High", "Medium", "Low"]);
    let created = client(&server)
        .create_field("Priority", Some(&options))
        .await
        .unwrap();
    assert_eq!(
        created,
        FieldCreated {
            field: Written::Created,
            options: options
                .iter()
                .map(|name| (name.clone(), Written::Created))
                .collect(),
        }
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, FIELDS);
    assert_eq!(
        body(&requests[0]),
        json!({
            "name": "Priority",
            "data_type": "single_select",
            "options": [
                { "name": "Urgent" }, { "name": "High" }, { "name": "Medium" }, { "name": "Low" },
            ],
        })
    );
    assert_token_only_in_authorization(&requests);
}

#[tokio::test]
async fn a_text_field_is_created_with_no_options() {
    let server = Responder::start().await;
    server.reply(201, r#"{"id": 10, "name": "msw-short-title"}"#);
    let created = client(&server)
        .create_field("msw-short-title", None)
        .await
        .unwrap();
    assert_eq!(created.field, Written::Created);
    assert!(created.options.is_empty());
    assert_eq!(
        body(&server.requests()[0]),
        json!({ "name": "msw-short-title", "data_type": "text" })
    );
}

#[tokio::test]
async fn a_refused_create_whose_field_is_now_there_is_present_by_the_second_listing() {
    let server = Responder::start().await;
    server.reply(422, REFUSAL);
    server.reply(
        200,
        r#"[{"id": 3, "name": "Other"}, {"id": 9, "name": "Priority"}]"#,
    );
    server.reply(
        200,
        r#"{"id": 9, "name": "Priority", "options": [{"id": 1, "name": "High"}]}"#,
    );
    let created = client(&server)
        .create_field("Priority", Some(&names(&["High", "Low"])))
        .await
        .unwrap();
    assert_eq!(created.field, Written::Present);
    assert_eq!(
        created.options,
        vec![
            ("High".to_owned(), Written::Present),
            ("Low".to_owned(), Written::Refused(422)),
        ]
    );
    let paths: Vec<(String, String)> = server
        .requests()
        .iter()
        .map(|request| (request.method.clone(), request.path.clone()))
        .collect();
    assert_eq!(
        paths,
        vec![
            ("POST".to_owned(), FIELDS.to_owned()),
            ("GET".to_owned(), FIELDS_PAGE.to_owned()),
            ("GET".to_owned(), format!("{FIELDS}/9")),
        ]
    );
}

#[tokio::test]
async fn a_refused_create_whose_field_is_not_there_is_refused_with_its_options() {
    let server = Responder::start().await;
    server.reply(422, REFUSAL);
    server.reply(200, "[]");
    let created = client(&server)
        .create_field("Priority", Some(&names(&["High"])))
        .await
        .unwrap();
    assert_eq!(
        created,
        FieldCreated {
            field: Written::Refused(422),
            options: vec![("High".to_owned(), Written::Refused(422))],
        }
    );
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test]
async fn a_forbidden_create_is_refused_with_no_second_read() {
    for status in [403, 404] {
        let server = Responder::start().await;
        server.reply(status, REFUSAL);
        let created = client(&server)
            .create_field("Priority", Some(&names(&["High"])))
            .await
            .unwrap();
        assert_eq!(created.field, Written::Refused(status));
        assert_eq!(
            created.options,
            vec![("High".to_owned(), Written::Refused(status))]
        );
        assert_eq!(server.requests().len(), 1, "{status}");
    }
}

#[tokio::test]
async fn options_are_added_keeping_every_held_option_by_id() {
    let server = Responder::start().await;
    server.reply(200, r#"{"id": 7, "name": "Effort"}"#);
    let held = vec![
        (1, "Low".to_owned()),
        (2, "Medium".to_owned()),
        (3, "High".to_owned()),
    ];
    let added = client(&server)
        .add_options(7, &held, &names(&["XS", "S"]))
        .await
        .unwrap();
    assert_eq!(
        added,
        vec![
            ("XS".to_owned(), Written::Created),
            ("S".to_owned(), Written::Created),
        ]
    );
    let requests = server.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "PATCH");
    assert_eq!(requests[0].path, format!("{FIELDS}/7"));
    assert_eq!(
        body(&requests[0]),
        json!({
            "options": [
                { "id": 1, "name": "Low" }, { "id": 2, "name": "Medium" },
                { "id": 3, "name": "High" }, { "name": "XS" }, { "name": "S" },
            ],
        })
    );
    assert_token_only_in_authorization(&requests);
}

#[tokio::test]
async fn a_refused_add_is_read_again_per_option() {
    let server = Responder::start().await;
    server.reply(422, REFUSAL);
    server.reply(
        200,
        r#"{"id": 7, "name": "Effort", "options": [{"id": 1, "name": "Low"}, {"id": 4, "name": "XS"}]}"#,
    );
    let added = client(&server)
        .add_options(7, &[(1, "Low".to_owned())], &names(&["XS", "S"]))
        .await
        .unwrap();
    assert_eq!(
        added,
        vec![
            ("XS".to_owned(), Written::Present),
            ("S".to_owned(), Written::Refused(422)),
        ]
    );
    let requests = server.requests();
    assert_eq!(requests[1].method, "GET");
    assert_eq!(requests[1].path, format!("{FIELDS}/7"));
}

#[tokio::test]
async fn a_server_error_is_an_error_naming_the_endpoint_and_status() {
    let server = Responder::start().await;
    server.reply(400, REFUSAL);
    let error = client(&server)
        .add_options(7, &[], &names(&["XS"]))
        .await
        .unwrap_err();
    assert!(
        matches!(&error, IssueFieldWriteError::Status { status: 400, endpoint } if endpoint.starts_with("PATCH ")),
        "{error:?}"
    );
}

#[tokio::test]
async fn the_fields_and_a_field_are_read_by_id_and_name() {
    let server = Responder::start().await;
    server.reply(
        200,
        r#"[{"id": 7, "name": "Effort", "data_type": "single_select"}]"#,
    );
    server.reply(
        200,
        r#"{"id": 7, "name": "Effort", "options": [{"id": 1, "name": "Low"}]}"#,
    );
    server.reply(404, r#"{"message":"Not Found"}"#);
    let writes = client(&server);
    assert_eq!(
        writes.fields().await.unwrap(),
        vec![IssueField {
            id: 7,
            name: "Effort".to_owned(),
            options: Vec::new(),
        }]
    );
    assert_eq!(
        writes.field(7).await.unwrap(),
        Some(IssueField {
            id: 7,
            name: "Effort".to_owned(),
            options: vec![(1, "Low".to_owned())],
        })
    );
    assert_eq!(writes.field(8).await.unwrap(), None);
    assert_eq!(server.requests()[0].path, FIELDS_PAGE);
}

#[test]
fn an_organisation_name_github_refuses_is_refused_before_any_request() {
    assert!(
        IssueFieldWrites::new("http://127.0.0.1:1", "a/b", Token::new(String::new(), 0)).is_err()
    );
}
