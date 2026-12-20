//! Who set an issue's labels, read against a scripted local server answering with GraphQL
//! replies: the shapes of a bot and a person, paging back, events that name no actor or no
//! label, the second read of a timeline that lags, errors inside and outside one event, and the
//! page limit.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::time::Duration;

use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::{LabelSetter, LabelSetters, Login, SetBy};
use mintswarm_github::{GitHubReads, Kinds, MAX_PAGES, ReadError, RetryPolicy, Token};
use serde_json::{Value, json};
use support::Responder;

async fn read(responder: &Responder, labels: &[&str]) -> Result<LabelSetters, ReadError> {
    let labels: Vec<String> = labels.iter().map(|&label| label.to_owned()).collect();
    GitHubReads::new(
        &responder.base,
        "acme",
        "widgets",
        Kinds::issue_types([]),
        Vec::new(),
        Login("bee[bot]".to_owned()),
    )
    .unwrap()
    .with_retry(RetryPolicy {
        attempts: 1,
        base_delay: Duration::from_millis(1),
        ..RetryPolicy::default()
    })
    .read_label_setters(
        &Token::new("ghs_s3ttersT0kenV4lue".to_owned(), 0),
        IssueNumber(2083),
        &labels,
    )
    .await
}

/// The setter of `mintswarm` a read gives.
async fn setter(responder: &Responder) -> SetBy {
    let setters = read(responder, &["mintswarm"]).await.unwrap();
    setters.get("mintswarm").unwrap().clone()
}

fn known(login: &str, bot: bool) -> SetBy {
    SetBy::Known(LabelSetter {
        login: Login(login.to_owned()),
        bot,
    })
}

fn event(kind: &str, label: &str, actor: &Value) -> Value {
    json!({ "__typename": kind, "label": { "name": label }, "actor": actor })
}

fn set(label: &str, login: &str) -> Value {
    event("LabeledEvent", label, &person(login))
}

fn removed(label: &str, login: &str) -> Value {
    event("UnlabeledEvent", label, &person(login))
}

fn person(login: &str) -> Value {
    json!({ "__typename": "User", "login": login })
}

/// One page of `events`, oldest first, with a page before it at `before` when given.
fn page(events: &Value, before: Option<&str>) -> Value {
    json!({ "data": { "repository": { "issue": { "timelineItems": {
        "pageInfo": { "hasPreviousPage": before.is_some(), "startCursor": before },
        "nodes": events,
    } } } } })
}

async fn one(events: Value) -> Responder {
    let responder = Responder::start().await;
    responder.reply(200, page(&events, None).to_string());
    responder
}

#[tokio::test]
async fn a_bots_slug_gets_its_suffix_and_a_persons_login_does_not() {
    // The events of #2083, which the bee created with its labels.
    let bee = json!({ "__typename": "Bot", "login": "mintswarm-dev-bee" });
    let responder = one(json!([
        event("LabeledEvent", "mintswarm", &bee),
        event("LabeledEvent", "component:core", &bee),
    ]))
    .await;
    assert_eq!(
        setter(&responder).await,
        known("mintswarm-dev-bee[bot]", true)
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        (requests[0].method.as_str(), requests[0].path.as_str()),
        ("POST", "/graphql")
    );
    let body: Value = serde_json::from_str(&requests[0].body).unwrap();
    assert_eq!(
        body["variables"],
        json!({ "owner": "acme", "repo": "widgets", "number": 2083, "before": null })
    );
    let query = body["query"].as_str().unwrap();
    assert!(
        query.contains("last: 100, before: $before, itemTypes: [LABELED_EVENT, UNLABELED_EVENT]"),
        "{query}"
    );

    let responder = one(json!([set("MintSwarm", "mintswarm-dev-bee")])).await;
    assert_eq!(setter(&responder).await, known("mintswarm-dev-bee", false));
}

#[tokio::test]
async fn the_read_pages_back_until_every_label_is_decided() {
    let responder = Responder::start().await;
    for (events, before) in [
        (json!([set("other", "ann")]), Some("c1")),
        (json!([set("mintswarm", "zmij")]), Some("c2")),
        (
            json!([set("second", "bob"), set("mintswarm", "bob")]),
            Some("c3"),
        ),
    ] {
        responder.reply(200, page(&events, before).to_string());
    }
    let setters = read(&responder, &["mintswarm", "Second"]).await.unwrap();
    assert_eq!(setters.get("mintswarm"), Some(&known("zmij", false)));
    assert_eq!(setters.get("second"), Some(&known("bob", false)));
    let cursors: Vec<Value> = responder
        .requests()
        .iter()
        .map(|request| {
            let body: Value = serde_json::from_str(&request.body).unwrap();
            body["variables"]["before"].clone()
        })
        .collect();
    assert_eq!(cursors, [Value::Null, "c1".into(), "c2".into()]);
}

#[tokio::test]
async fn no_label_sends_nothing() {
    let responder = Responder::start().await;
    assert_eq!(read(&responder, &[]).await, Ok(LabelSetters::default()));
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn an_event_without_an_actor_or_with_an_unnamed_label_gives_no_setter() {
    for (case, newest) in [
        ("no actor", event("LabeledEvent", "mintswarm", &Value::Null)),
        ("no event", Value::Null),
        (
            "no label",
            json!({ "__typename": "LabeledEvent", "label": null, "actor": person("ann") }),
        ),
    ] {
        let responder = one(json!([set("mintswarm", "zmij"), newest])).await;
        assert_eq!(setter(&responder).await, SetBy::Unknown, "{case}");
        assert_eq!(responder.requests().len(), 1, "{case}");
    }
    // An unnamed label older than the deciding event hides nothing.
    let responder = one(json!([null, set("mintswarm", "zmij")])).await;
    assert_eq!(setter(&responder).await, known("zmij", false));
}

#[tokio::test]
async fn a_missing_event_and_a_removal_are_read_once_more() {
    for lagging in [
        json!([]),
        json!([set("mintswarm", "ann"), removed("mintswarm", "zmij")]),
    ] {
        let responder = Responder::start().await;
        responder.reply(200, page(&lagging, None).to_string());
        let caught_up = json!([set("mintswarm", "zmij")]);
        responder.reply(200, page(&caught_up, None).to_string());
        assert_eq!(setter(&responder).await, known("zmij", false));

        let responder = Responder::start().await;
        responder.reply(200, page(&lagging, None).to_string());
        responder.reply(200, page(&lagging, None).to_string());
        assert_eq!(setter(&responder).await, SetBy::Unknown);
        assert_eq!(responder.requests().len(), 2);
    }
}

fn with_error(mut page: Value, kind: &str, path: Option<Value>) -> String {
    let mut error = json!({ "type": kind, "message": "no" });
    if let Some(path) = path {
        error["path"] = path;
    }
    page["errors"] = json!([error]);
    page.to_string()
}

#[tokio::test]
async fn an_error_inside_one_event_makes_its_label_unnamed() {
    let events = json!([set("mintswarm", "zmij"), set("other", "ann")]);
    for (index, expected) in [(0, SetBy::Unknown), (1, SetBy::Unknown)] {
        let path = json!([
            "repository",
            "issue",
            "timelineItems",
            "nodes",
            index,
            "actor"
        ]);
        let responder = Responder::start().await;
        responder.reply(
            200,
            with_error(page(&events, None), "FORBIDDEN", Some(path)),
        );
        assert_eq!(setter(&responder).await, expected, "{index}");
    }
}

#[tokio::test]
async fn any_other_error_fails_the_read() {
    for path in [
        None,
        Some(json!(["repository", "issue", "timelineItems"])),
        Some(json!(["repository", "issue", "timelineItems", "nodes"])),
        Some(json!([
            "repository",
            "issue",
            "timelineItems",
            "pageInfo",
            0
        ])),
    ] {
        let responder = Responder::start().await;
        let events = json!([set("mintswarm", "zmij")]);
        responder.reply(
            200,
            with_error(page(&events, None), "FORBIDDEN", path.clone()),
        );
        let error = read(&responder, &["mintswarm"]).await.unwrap_err();
        assert!(
            matches!(&error, ReadError::GraphQl { types, .. } if types == &["FORBIDDEN"]),
            "{path:?}: {error:?}"
        );
    }
    let responder = Responder::start().await;
    let missing = json!({ "data": { "repository": { "issue": null } } });
    let path = json!(["repository", "issue"]);
    responder.reply(200, with_error(missing, "NOT_FOUND", Some(path)));
    let error = read(&responder, &["mintswarm"]).await.unwrap_err();
    assert!(matches!(error, ReadError::NotFound { .. }), "{error:?}");
}

#[tokio::test]
async fn a_history_past_the_page_limit_is_refused() {
    let responder = Responder::start().await;
    for _ in 0..MAX_PAGES {
        let events = json!([set("other", "ann")]);
        responder.reply(200, page(&events, Some("more")).to_string());
    }
    let error = read(&responder, &["mintswarm"]).await.unwrap_err();
    assert!(matches!(error, ReadError::TooManyPages { .. }), "{error:?}");
}
