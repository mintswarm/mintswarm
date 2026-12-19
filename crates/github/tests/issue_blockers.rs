//! The batched blockers and label setters read against a scripted local server answering with a cut of a recorded
//! GraphQL reply: paging, duplicates, what GitHub does not show, and which errors fail the read.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::{Dependency, LabelSetter, LabelSetters, Login, SetBy};
use mintswarm_github::{
    BLOCKERS_PER_ISSUE, GitHubReads, IssueBlockers, IssueFilter, Kinds, LABEL_EVENTS_PER_ISSUE,
    MAX_PAGES, OpenIssues, ReadError, RetryPolicy, Token,
};
use serde_json::{Value, json};
use support::Responder;

const BLOCKERS: &str = include_str!("fixtures/reads/issue-blockers.json");
const REPO: &str = "acme/widgets";

fn token() -> Token {
    Token::new("ghs_bl0ckersT0kenV4lue".to_owned(), 0)
}

fn label() -> IssueFilter {
    IssueFilter::Label("mintswarm".to_owned())
}

/// The blockers the read gives.
async fn read(responder: &Responder, filter: &IssueFilter) -> Result<IssueBlockers, ReadError> {
    Ok(read_all(responder, filter).await?.blockers)
}

async fn read_all(responder: &Responder, filter: &IssueFilter) -> Result<OpenIssues, ReadError> {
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
        ..RetryPolicy::default()
    })
    .list_issue_blockers(&token(), filter)
    .await
}

fn dependency(repository: &str, number: u64, open: bool) -> Dependency {
    Dependency {
        repository: repository.to_owned(),
        number: IssueNumber(number),
        open,
    }
}

/// A blocker as GraphQL shows it.
fn blocker(repository: &str, number: u64, state: &str) -> Value {
    json!({ "number": number, "state": state, "repository": { "nameWithOwner": repository } })
}

fn issue(number: u64, blockers: Value) -> Value {
    json!({ "number": number, "blockedBy": { "nodes": blockers } })
}

/// One page of `nodes`, with a page after it at `next` when given.
fn page(nodes: Value, next: Option<&str>) -> Value {
    json!({ "data": { "repository": { "issues": {
        "pageInfo": { "hasNextPage": next.is_some(), "endCursor": next },
        "nodes": nodes,
    } } } })
}

/// `page` with one error of type `kind` at `path`.
fn with_error(mut page: Value, kind: &str, path: Option<Value>) -> String {
    let mut error = json!({ "type": kind, "message": "no" });
    if let Some(path) = path {
        error["path"] = path;
    }
    page["errors"] = json!([error]);
    page.to_string()
}

#[tokio::test]
async fn two_pages_are_read_and_an_issue_on_both_is_kept_once() {
    let responder = Responder::start().await;
    responder.reply(200, BLOCKERS);
    // #16 again, as an issue that moved between the pages, and a blocker in another repository.
    let last = json!([
        issue(16, json!([])),
        issue(30, json!([blocker("acme/other", 7, "OPEN")])),
    ]);
    responder.reply(200, page(last, None).to_string());
    let blockers = read(&responder, &label()).await.unwrap();
    let own = "mintswarm/mintswarm";
    assert_eq!(
        blockers,
        [
            (IssueNumber(3), Vec::new()),
            (
                IssueNumber(16),
                vec![dependency(own, 329, true), dependency(own, 10, false)]
            ),
            (IssueNumber(25), Vec::new()),
            (IssueNumber(30), vec![dependency("acme/other", 7, true)]),
        ]
        .into()
    );

    let requests = responder.requests();
    assert_eq!(requests.len(), 2);
    let bodies: Vec<Value> = requests
        .iter()
        .map(|request| {
            assert_eq!(
                (request.method.as_str(), request.path.as_str()),
                ("POST", "/graphql")
            );
            serde_json::from_str(&request.body).unwrap()
        })
        .collect();
    let query = bodies[0]["query"].as_str().unwrap();
    assert!(query.contains("states: OPEN, labels: $filter"), "{query}");
    assert_eq!(
        bodies[0]["variables"],
        json!({ "owner": "acme", "repo": "widgets", "filter": ["mintswarm"], "after": null })
    );
    assert_eq!(
        bodies[1]["variables"]["after"],
        "Y3Vyc29yOnYyOpK0MjAyNi0xMS0yNFQxMzozMjowNlrPAAAAAYhfnQI="
    );
}

#[tokio::test]
async fn an_author_is_asked_for_by_the_creator_filter() {
    let responder = Responder::start().await;
    responder.reply(200, page(json!([]), None).to_string());
    let creator = IssueFilter::Creator(Login("zmij".to_owned()));
    assert!(read(&responder, &creator).await.unwrap().is_empty());
    let body: Value = serde_json::from_str(&responder.requests()[0].body).unwrap();
    let query = body["query"].as_str().unwrap();
    assert!(
        query.contains("filterBy: { createdBy: $filter }"),
        "{query}"
    );
    assert_eq!(body["variables"]["filter"], "zmij");
}

#[tokio::test]
async fn a_list_longer_than_its_page_gives_its_first_page() {
    let responder = Responder::start().await;
    let shown: Vec<Value> = (0..u64::try_from(BLOCKERS_PER_ISSUE).unwrap())
        .map(|number| blocker(REPO, 1000 + number, "CLOSED"))
        .collect();
    responder.reply(200, page(json!([issue(1, shown.into())]), None).to_string());
    let blockers = read(&responder, &label()).await.unwrap();
    assert_eq!(blockers[&IssueNumber(1)].len(), BLOCKERS_PER_ISSUE);
    let body: Value = serde_json::from_str(&responder.requests()[0].body).unwrap();
    let asked = format!("blockedBy(first: {BLOCKERS_PER_ISSUE})");
    assert!(body["query"].as_str().unwrap().contains(&asked));
}

#[tokio::test]
async fn what_github_does_not_show_is_left_out_with_and_without_an_error() {
    let nodes = json!([
        issue(
            1,
            json!([
                null,
                blocker(REPO, 5, "OPEN"),
                { "number": 6, "state": "OPEN", "repository": null },
            ])
        ),
        null,
        { "number": 2, "blockedBy": null },
        { "number": 3, "blockedBy": { "nodes": null } },
        issue(4, json!([])),
    ]);
    let refused = json!(["repository", "issues", "nodes", 0, "blockedBy", "nodes", 0]);
    for reply in [
        page(nodes.clone(), None).to_string(),
        with_error(page(nodes.clone(), None), "FORBIDDEN", Some(refused)),
    ] {
        let responder = Responder::start().await;
        responder.reply(200, reply);
        assert_eq!(
            read(&responder, &label()).await.unwrap(),
            [
                (IssueNumber(1), vec![dependency(REPO, 5, true)]),
                (IssueNumber(4), Vec::new()),
            ]
            .into()
        );
    }
}

#[tokio::test]
async fn a_page_whose_every_blockers_are_refused_gives_no_issue_and_does_not_fail() {
    let responder = Responder::start().await;
    let nodes = json!([
        { "number": 1, "blockedBy": null },
        { "number": 2, "blockedBy": null },
    ]);
    let mut reply = page(nodes, None);
    reply["errors"] = json!([
        { "type": "FORBIDDEN", "path": ["repository", "issues", "nodes", 0, "blockedBy"] },
        { "type": "FORBIDDEN", "path": ["repository", "issues", "nodes", 1, "blockedBy"] },
    ]);
    responder.reply(200, reply.to_string());
    assert!(read(&responder, &label()).await.unwrap().is_empty());
}

#[tokio::test]
async fn an_error_outside_an_issue_fails_the_read() {
    for path in [
        None,
        Some(json!(["repository"])),
        Some(json!(["repository", "issues", "nodes"])),
        Some(json!(["repository", "issues", "pageInfo", "endCursor"])),
    ] {
        let responder = Responder::start().await;
        responder.reply(
            200,
            with_error(page(json!([]), None), "FORBIDDEN", path.clone()),
        );
        let error = read(&responder, &label()).await.unwrap_err();
        assert!(
            matches!(&error, ReadError::GraphQl { types, .. } if types == &["FORBIDDEN"]),
            "{path:?}: {error:?}"
        );
    }
}

#[tokio::test]
async fn a_refused_status_fails_the_read() {
    let responder = Responder::start().await;
    responder.reply(401, "{}");
    assert!(matches!(
        read(&responder, &label()).await,
        Err(ReadError::Status { status: 401, .. })
    ));
}

#[tokio::test]
async fn the_read_stops_at_the_page_limit_with_what_it_has() {
    let responder = Responder::start().await;
    for number in 0..MAX_PAGES + 1 {
        let nodes = json!([issue(u64::from(number) + 1, json!([]))]);
        responder.reply(200, page(nodes, Some("more")).to_string());
    }
    let blockers = read(&responder, &label()).await.unwrap();
    let pages = usize::try_from(MAX_PAGES).unwrap();
    assert_eq!(blockers.len(), pages);
    assert_eq!(responder.requests().len(), pages);
}

fn set(label: &str, login: &str) -> Value {
    json!({
        "__typename": "LabeledEvent",
        "label": { "name": label },
        "actor": { "__typename": "User", "login": login },
    })
}

/// Issue `number` with no blockers and these label events, the window's start at `earlier`'s
/// answer to whether older ones exist.
fn labelled(number: u64, events: &Value, earlier: bool) -> Value {
    json!({
        "number": number,
        "blockedBy": { "nodes": [] },
        "timelineItems": {
            "pageInfo": { "hasPreviousPage": earlier, "startCursor": "c" },
            "nodes": events,
        },
    })
}

fn known(login: &str) -> SetBy {
    SetBy::Known(LabelSetter {
        login: Login(login.to_owned()),
        bot: login.ends_with("[bot]"),
    })
}

/// The setter of `mintswarm` found for issue `number`; `None` when it was not read.
fn setter(open: &OpenIssues, number: u64) -> Option<&SetBy> {
    open.setters.get(&IssueNumber(number))?.get("mintswarm")
}

#[tokio::test]
async fn the_listed_labels_setter_comes_from_the_latest_events() {
    let responder = Responder::start().await;
    let bee = json!({
        "__typename": "LabeledEvent",
        "label": { "name": "mintswarm" },
        "actor": { "__typename": "Bot", "login": "mintswarm-dev-bee" },
    });
    let nodes = json!([
        labelled(
            1,
            &json!([set("mintswarm", "ann"), set("Mintswarm", "zmij")]),
            true
        ),
        labelled(2, &json!([bee, set("other", "ann")]), false),
        // Its label was set before the window.
        labelled(3, &json!([set("other", "ann")]), true),
        // The window holds its whole history, and no event for the label.
        labelled(4, &json!([set("other", "ann")]), false),
        // An unnamed label newer than the deciding event, and one older.
        labelled(5, &json!([set("mintswarm", "zmij"), null]), false),
        labelled(6, &json!([null, set("mintswarm", "zmij")]), false),
    ]);
    responder.reply(200, page(nodes, None).to_string());
    let open = read_all(&responder, &label()).await.unwrap();
    assert_eq!(setter(&open, 1), Some(&known("zmij")));
    assert_eq!(setter(&open, 2), Some(&known("mintswarm-dev-bee[bot]")));
    assert_eq!(setter(&open, 3), None);
    assert_eq!(setter(&open, 4), Some(&SetBy::Unknown));
    assert_eq!(setter(&open, 5), Some(&SetBy::Unknown));
    assert_eq!(setter(&open, 6), Some(&known("zmij")));
    assert_eq!(open.blockers.len(), 6);
    let body: Value = serde_json::from_str(&responder.requests()[0].body).unwrap();
    let asked = format!("timelineItems(last: {LABEL_EVENTS_PER_ISSUE}, itemTypes:");
    assert!(body["query"].as_str().unwrap().contains(&asked));
}

#[tokio::test]
async fn refused_label_events_leave_the_setter_unread_and_one_refused_event_unnamed() {
    let nodes = json!([
        { "number": 1, "blockedBy": { "nodes": [] }, "timelineItems": null },
        labelled(2, &Value::Null, false),
        labelled(3, &json!([set("mintswarm", "zmij"), null]), false),
        labelled(4, &json!([set("mintswarm", "zmij")]), false),
    ]);
    let mut reply = page(nodes, None);
    let at = |issue: u64, rest: Value| {
        let mut path = vec![
            json!("repository"),
            json!("issues"),
            json!("nodes"),
            json!(issue),
            json!("timelineItems"),
        ];
        path.extend(rest.as_array().unwrap().iter().cloned());
        json!({ "type": "FORBIDDEN", "path": path })
    };
    reply["errors"] = json!([
        at(0, json!([])),
        at(1, json!(["nodes"])),
        at(2, json!(["nodes", 1, "label"])),
    ]);
    let responder = Responder::start().await;
    responder.reply(200, reply.to_string());
    let open = read_all(&responder, &label()).await.unwrap();
    assert_eq!(setter(&open, 1), None);
    assert_eq!(setter(&open, 2), None);
    assert_eq!(setter(&open, 3), Some(&SetBy::Unknown));
    assert_eq!(setter(&open, 4), Some(&known("zmij")));
    assert_eq!(open.blockers.len(), 4);
}

#[test]
fn two_queries_setters_merge_per_issue_and_per_label() {
    let of = |label: &str, set_by: SetBy| {
        let mut setters = LabelSetters::default();
        setters.insert(label, set_by);
        OpenIssues {
            setters: [(IssueNumber(1), setters)].into(),
            ..OpenIssues::default()
        }
    };
    let mut open = of("mintswarm", known("zmij"));
    open.merge(of("second", SetBy::Unknown));
    assert_eq!(setter(&open, 1), Some(&known("zmij")));
    assert_eq!(
        open.setters[&IssueNumber(1)].get("second"),
        Some(&SetBy::Unknown)
    );
}
