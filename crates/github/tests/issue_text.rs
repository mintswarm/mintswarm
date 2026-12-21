//! An issue's text with its history, read against a scripted local server answering with GraphQL
//! replies: the recorded history of an issue, an issue never edited, paging of either list and of
//! both, each cause that makes the read happen once more, pages that disagree, errors and the page
//! limit. Every case has a responder of its own and checks how many requests it got.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::time::Duration;

use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::issue_text::{BodyEdit, IssueText, TextChange, TextEvent};
use mintswarm_domain::tracker::{LabelChange, LabelSetter, Login};
use mintswarm_github::{GitHubReads, Kinds, MAX_PAGES, ReadError, RetryPolicy, Token};
use serde_json::{Value, json};
use support::Responder;

const RECORDED: &str = include_str!("fixtures/reads/issue-text.json");

async fn read(responder: &Responder) -> Result<IssueText, ReadError> {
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
    .read_issue_text(
        &Token::new("ghs_t3xtT0kenV4lue".to_owned(), 0),
        IssueNumber(128),
    )
    .await
}

/// The read of `pages`, one reply each, which must ask for exactly all of them.
async fn read_pages(pages: &[Value]) -> IssueText {
    let responder = Responder::start().await;
    for page in pages {
        responder.reply(200, page.to_string());
    }
    let text = read(&responder).await.unwrap();
    assert_eq!(responder.requests().len(), pages.len());
    text
}

/// The two cursors of each request, the edits' and the events'.
fn cursors(responder: &Responder) -> Vec<[Value; 2]> {
    responder
        .requests()
        .iter()
        .map(|request| {
            let body: Value = serde_json::from_str(&request.body).unwrap();
            let variable = |name: &str| body["variables"][name].clone();
            [variable("after"), variable("before")]
        })
        .collect()
}

fn recorded() -> Value {
    serde_json::from_str(RECORDED).unwrap()
}

fn issue(page: &mut Value) -> &mut Value {
    page.pointer_mut("/data/repository/issue").unwrap()
}

/// `page` with `change` made to its issue.
fn with(mut page: Value, change: impl FnOnce(&mut Value)) -> Value {
    change(issue(&mut page));
    page
}

fn person(login: &str) -> Value {
    json!({ "__typename": "User", "login": login })
}

fn set(time: &str, label: &str) -> Value {
    json!({
        "__typename": "LabeledEvent", "createdAt": time, "label": { "name": label },
        "actor": person("zmij"),
    })
}

fn renamed(time: &str, title: &str) -> Value {
    json!({
        "__typename": "RenamedTitleEvent", "createdAt": time, "currentTitle": title,
        "actor": person("ann"),
    })
}

fn edit(time: &str, login: &str) -> Value {
    json!({ "editedAt": time, "editor": person(login) })
}

const CREATED: &str = "2026-12-18T08:00:00Z";
const LABELLED: &str = "2026-12-18T09:00:00Z";
const LATER: &str = "2026-12-18T10:00:00Z";
const LATEST: &str = "2026-12-18T11:00:00Z";

/// An issue `ann` wrote, labelled once and never edited, whose history accounts for its text.
fn plain() -> Value {
    json!({ "data": { "repository": { "issue": {
        "title": "An issue",
        "body": "Its body",
        "createdAt": CREATED,
        "updatedAt": LABELLED,
        "lastEditedAt": null,
        "includesCreatedEdit": false,
        "author": person("ann"),
        "labels": { "nodes": [{ "name": "mintswarm" }] },
        "userContentEdits": {
            "totalCount": 0,
            "pageInfo": { "hasNextPage": false, "endCursor": null },
            "nodes": [],
        },
        "timelineItems": {
            "pageInfo": { "hasPreviousPage": false, "startCursor": null },
            "nodes": [set(LABELLED, "mintswarm")],
        },
    } } } })
}

/// Puts `edits`, newest first, in an issue with their count and the newest one's time.
fn put_edits(issue: &mut Value, edits: &[Value]) {
    issue["userContentEdits"]["nodes"] = json!(edits);
    issue["userContentEdits"]["totalCount"] = json!(edits.len());
    issue["lastEditedAt"] = edits.first().map_or(Value::Null, |e| e["editedAt"].clone());
}

fn put_events(issue: &mut Value, events: &[Value]) {
    issue["timelineItems"]["nodes"] = json!(events);
}

fn actor(login: &str, bot: bool) -> LabelSetter {
    LabelSetter {
        login: Login(login.to_owned()),
        bot,
    }
}

fn label_event(time: &str, label: &str, actor: &LabelSetter) -> TextEvent {
    TextEvent {
        at: Some(time.to_owned()),
        change: TextChange::Label(LabelChange {
            label: Some(label.to_owned()),
            added: true,
            actor: Some(actor.clone()),
        }),
    }
}

fn body_edit(time: &str, login: &str) -> BodyEdit {
    BodyEdit {
        editor: Some(Login(login.to_owned())),
        at: time.to_owned(),
    }
}

#[tokio::test]
async fn the_recorded_history_is_read_without_the_text_at_creation() {
    let responder = Responder::start().await;
    responder.reply(200, RECORDED);
    let text = read(&responder).await.unwrap();
    let bee = actor("mintswarm-dev-bee[bot]", true);
    let (created, changed) = ("2026-11-23T12:13:57Z", "2026-11-23T17:31:47Z");
    assert_eq!(
        text,
        IssueText {
            number: IssueNumber(128),
            title: "docs(docs): describe the runner and its job loop as built".to_owned(),
            body: "Describe the runner and its job loop as built.\n".to_owned(),
            labels: ["mintswarm", "component:runner", "component:docs"]
                .map(str::to_owned)
                .to_vec(),
            author: Some(bee.login.clone()),
            created_at: "2026-11-23T12:13:56Z".to_owned(),
            events: vec![
                TextEvent {
                    at: Some(changed.to_owned()),
                    change: TextChange::Title(Some(bee.clone())),
                },
                label_event(changed, "component:docs", &bee),
                label_event(created, "component:runner", &bee),
                label_event(created, "mintswarm", &bee),
            ],
            edits: vec![
                body_edit("2026-11-23T19:32:18Z", "mintswarm-dev-bee[bot]"),
                body_edit(changed, "mintswarm-dev-bee[bot]"),
            ],
            last_edited_at: Some("2026-11-23T19:32:18Z".to_owned()),
            title_accounted: true,
            body_accounted: true,
        }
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
        json!({ "owner": "acme", "repo": "widgets", "number": 128, "after": null, "before": null })
    );
    let query = body["query"].as_str().unwrap();
    assert!(query.starts_with("query("), "{query}");
    for part in [
        "userContentEdits(first: 100, after: $after)",
        "timelineItems(last: 100, before: $before, \
         itemTypes: [LABELED_EVENT, UNLABELED_EVENT, RENAMED_TITLE_EVENT])",
    ] {
        assert!(query.contains(part), "{query}");
    }
}

#[tokio::test]
async fn an_issue_never_edited_has_no_edits_and_a_null_body_is_empty() {
    let text = read_pages(&[plain()]).await;
    assert_eq!(
        (text.title.as_str(), text.body.as_str()),
        ("An issue", "Its body")
    );
    assert_eq!(text.author, Some(Login("ann".to_owned())));
    assert!(text.edits.is_empty());
    assert_eq!(text.last_edited_at, None);
    assert!(text.title_accounted && text.body_accounted);

    let text = read_pages(&[with(plain(), |issue| {
        issue["body"] = Value::Null;
        issue["author"] = Value::Null;
        issue["userContentEdits"] = Value::Null;
    })])
    .await;
    assert_eq!((text.body.as_str(), text.author), ("", None));
    assert!(text.edits.is_empty() && text.body_accounted);

    // The only node listed may be the text at creation.
    let text = read_pages(&[with(plain(), |issue| {
        put_edits(issue, &[edit(CREATED, "ann")]);
        issue["lastEditedAt"] = Value::Null;
        issue["includesCreatedEdit"] = json!(true);
    })])
    .await;
    assert!(text.edits.is_empty() && text.body_accounted);
}

#[tokio::test]
async fn an_event_without_an_actor_or_not_shown_is_kept() {
    let events = [
        set(LABELLED, "mintswarm"),
        Value::Null,
        json!({ "__typename": "RenamedTitleEvent", "createdAt": LATER, "actor": null,
            "currentTitle": "An issue" }),
    ];
    let page = with(plain(), |issue| {
        put_events(issue, &events);
        put_edits(issue, &[json!({ "editedAt": LATER, "editor": null })]);
    });
    let text = read_pages(std::slice::from_ref(&page)).await;
    let nameless = TextEvent {
        at: Some(LATER.to_owned()),
        change: TextChange::Title(None),
    };
    assert_eq!(text.events[..2], [nameless.clone(), TextEvent::unnamed()]);
    assert_eq!(text.edits[0].editor, None);

    // An error inside one event hides that event alone.
    let mut refused = page;
    refused["errors"] = json!([{ "type": "FORBIDDEN", "message": "no",
        "path": ["repository", "issue", "timelineItems", "nodes", 0, "actor"] }]);
    let text = read_pages(&[refused]).await;
    assert_eq!(
        text.events,
        [nameless, TextEvent::unnamed(), TextEvent::unnamed()]
    );
}

/// `page` with another page of the edits after `after`, and of the events before `before`.
fn more(page: Value, after: Option<&str>, before: Option<&str>) -> Value {
    with(page, |issue| {
        issue["userContentEdits"]["pageInfo"] =
            json!({ "hasNextPage": after.is_some(), "endCursor": after });
        issue["timelineItems"]["pageInfo"] =
            json!({ "hasPreviousPage": before.is_some(), "startCursor": before });
    })
}

/// A page of an issue edited three times, holding `edits` and `events`.
fn part(edits: &[Value], events: &[Value]) -> Value {
    with(plain(), |issue| {
        put_edits(issue, edits);
        issue["userContentEdits"]["totalCount"] = json!(3);
        issue["lastEditedAt"] = json!(LATEST);
        issue["updatedAt"] = json!(LATEST);
        put_events(issue, events);
    })
}

#[tokio::test]
async fn each_list_is_paged_to_its_end_and_read_once() {
    let edits = [
        edit(LATEST, "zmij"),
        edit(LATER, "ann"),
        edit(LABELLED, "bob"),
    ];
    let title = renamed(LATER, "An issue");
    let label = set(LABELLED, "mintswarm");
    let whole = read_pages(&[part(&edits, &[label.clone(), title.clone()])]).await;
    assert_eq!((whole.edits.len(), whole.events.len()), (3, 2));
    assert!(whole.title_accounted && whole.body_accounted);

    let (both, newest, oldest) = (
        [label.clone(), title.clone()],
        std::slice::from_ref(&title),
        std::slice::from_ref(&label),
    );
    let null = || Value::Null;
    // A list read to its end keeps its cursor, and what its page repeats is not read again.
    for (case, pages, asked) in [
        (
            "the edits alone",
            vec![
                more(part(&edits[..1], &both), Some("e1"), None),
                more(part(&edits[1..2], &both), Some("e2"), None),
                part(&edits[2..], &both),
            ],
            vec![
                [null(), null()],
                ["e1".into(), null()],
                ["e2".into(), null()],
            ],
        ),
        (
            "the events alone",
            vec![
                more(part(&edits, newest), None, Some("t1")),
                part(&edits, oldest),
            ],
            vec![[null(), null()], [null(), "t1".into()]],
        ),
        (
            "both",
            vec![
                more(part(&edits[..1], newest), Some("e1"), Some("t1")),
                more(part(&edits[1..2], oldest), Some("e2"), None),
                part(&edits[2..], oldest),
            ],
            vec![
                [null(), null()],
                ["e1".into(), "t1".into()],
                ["e2".into(), "t1".into()],
            ],
        ),
    ] {
        let responder = Responder::start().await;
        for page in &pages {
            responder.reply(200, page.to_string());
        }
        assert_eq!(read(&responder).await.unwrap(), whole, "{case}");
        assert_eq!(cursors(&responder), asked, "{case}");
    }
}

#[tokio::test]
async fn a_history_past_the_page_limit_is_refused() {
    let edits = [edit(LATEST, "zmij")];
    let label = [set(LABELLED, "mintswarm")];
    for (after, before) in [(Some("e"), None), (None, Some("t"))] {
        let responder = Responder::start().await;
        for _ in 0..MAX_PAGES {
            responder.reply(200, more(part(&edits, &label), after, before).to_string());
        }
        let error = read(&responder).await.unwrap_err();
        assert!(matches!(error, ReadError::TooManyPages { .. }), "{error:?}");
        assert_eq!(responder.requests().len(), MAX_PAGES as usize);
    }
}

#[tokio::test]
async fn a_history_that_trails_the_text_is_read_once_more() {
    let caught_up = || {
        with(plain(), |issue| {
            issue["updatedAt"] = json!(LATEST);
            put_edits(issue, &[edit(LATER, "ann")]);
            put_events(
                issue,
                &[set(LABELLED, "mintswarm"), renamed(LATER, "An issue")],
            );
        })
    };
    let whole = read_pages(&[caught_up()]).await;
    let removal = json!({ "__typename": "UnlabeledEvent", "createdAt": LATER,
        "label": { "name": "MintSwarm" }, "actor": person("zmij") });
    // Each cause, and what a second read that still trails leaves of the title and the body.
    for (case, trailing, [title, body]) in [
        (
            "an edit later than any listed",
            with(caught_up(), |issue| issue["lastEditedAt"] = json!(LATEST)),
            [true, false],
        ),
        (
            "a last edit and none listed",
            with(caught_up(), |issue| {
                put_edits(issue, &[]);
                issue["lastEditedAt"] = json!(LATER);
            }),
            [true, false],
        ),
        (
            "more edits counted than listed",
            with(caught_up(), |issue| {
                issue["userContentEdits"]["totalCount"] = json!(2);
            }),
            [true, false],
        ),
        (
            "a title no change listed gave",
            with(caught_up(), |issue| issue["title"] = json!("Another title")),
            [false, true],
        ),
        (
            "a label without an event",
            with(caught_up(), |issue| {
                put_events(issue, &[renamed(LATER, "An issue")]);
            }),
            [true, true],
        ),
        (
            "a label whose newest event is a removal",
            with(caught_up(), |issue| {
                put_events(
                    issue,
                    &[
                        set(LABELLED, "mintswarm"),
                        renamed(LATER, "An issue"),
                        removal,
                    ],
                );
            }),
            [true, true],
        ),
        (
            "an update later than the history, and no title change",
            with(caught_up(), |issue| {
                put_events(issue, &[set(LABELLED, "mintswarm")]);
            }),
            [true, true],
        ),
    ] {
        let text = read_pages(&[trailing.clone(), caught_up()]).await;
        assert_eq!(text, whole, "{case}: caught up");
        // The second answer stands, without a third read.
        let text = read_pages(&[trailing.clone(), trailing]).await;
        assert_eq!(
            [text.title_accounted, text.body_accounted],
            [title, body],
            "{case}: not caught up"
        );
    }

    // Whitespace around the title is no difference.
    let padded = with(caught_up(), |issue| issue["title"] = json!(" An issue "));
    assert!(read_pages(&[padded]).await.title_accounted);
}

#[tokio::test]
async fn pages_that_disagree_are_read_once_more_and_then_account_for_nothing() {
    let edits = [
        edit(LATEST, "zmij"),
        edit(LATER, "ann"),
        edit(LABELLED, "bob"),
    ];
    let events = [set(LABELLED, "mintswarm"), renamed(LATER, "An issue")];
    let first = || more(part(&edits[..1], &events), Some("e1"), None);
    let second = || part(&edits[1..], &events);
    let whole = read_pages(&[first(), second()]).await;
    for (field, value) in [
        ("/title", json!("Another title")),
        ("/body", json!("Another body")),
        ("/lastEditedAt", json!("2026-12-18T12:00:00Z")),
        ("/userContentEdits/totalCount", json!(4)),
    ] {
        let odd = || {
            with(second(), |issue| {
                *issue.pointer_mut(field).unwrap() = value.clone()
            })
        };
        let text = read_pages(&[first(), odd(), first(), second()]).await;
        assert_eq!(text, whole, "{field}");
        let text = read_pages(&[first(), odd(), first(), odd()]).await;
        assert!(!text.title_accounted && !text.body_accounted, "{field}");
    }

    // A comment updates an issue between two pages, which makes them no less one answer.
    let commented = |page| {
        with(page, |issue| {
            issue["updatedAt"] = json!("2026-12-18T12:00:00Z")
        })
    };
    assert_eq!(read_pages(&[first(), commented(second())]).await, whole);
    // With no title change listed, the later of the two times asks for the second read.
    let untitled = |page| {
        with(page, |issue| {
            put_events(issue, &[set(LABELLED, "mintswarm")]);
        })
    };
    let pages = [untitled(first()), commented(untitled(second()))];
    let text = read_pages(&[pages.clone(), pages].concat()).await;
    assert_eq!(text.events.len(), 1);
    assert!(text.title_accounted && text.body_accounted);
}

#[tokio::test]
async fn any_other_error_and_an_issue_not_shown_fail_the_read() {
    for path in [
        Value::Null,
        json!(["repository", "issue", "userContentEdits", "nodes", 0]),
        json!(["repository", "issue", "timelineItems"]),
    ] {
        let responder = Responder::start().await;
        let mut page = recorded();
        page["errors"] = json!([{ "type": "FORBIDDEN", "message": "no", "path": path }]);
        responder.reply(200, page.to_string());
        let error = read(&responder).await.unwrap_err();
        assert!(
            matches!(&error, ReadError::GraphQl { types, .. } if types == &["FORBIDDEN"]),
            "{path}: {error:?}"
        );
    }
    for errors in [
        Value::Null,
        json!([{ "type": "NOT_FOUND", "message": "no", "path": ["repository", "issue"] }]),
    ] {
        let responder = Responder::start().await;
        let missing = json!({ "data": { "repository": { "issue": null } }, "errors": errors });
        responder.reply(200, missing.to_string());
        let error = read(&responder).await.unwrap_err();
        assert!(matches!(error, ReadError::NotFound { .. }), "{error:?}");
    }
    let responder = Responder::start().await;
    let untimed = with(recorded(), |issue| {
        issue["timelineItems"]["nodes"][0]["createdAt"] = json!("yesterday");
    });
    responder.reply(200, untimed.to_string());
    let error = read(&responder).await.unwrap_err();
    assert!(matches!(error, ReadError::Unexpected { .. }), "{error:?}");
}
