//! The tracker corpus reads against a scripted local server answering with hand-written fixtures
//! in the shape of GitHub's REST API.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use mintswarm_domain::corpus::{AuthorAssociation, Evidence, is_trusted};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::{Cursor, IssueType, Login};
use mintswarm_github::{
    CorpusComment, CorpusItem, CorpusPull, GitHubReads, Kinds, ReadError, RetryPolicy, Token,
    corpus_comments_of,
};
use support::{Request, Responder};

const TOKEN: &str = "ghs_c0rpusT0kenV4lue";
const ITEMS: &str = include_str!("fixtures/reads/corpus-items.json");
const COMMENTS: &str = include_str!("fixtures/reads/corpus-comments.json");
const ITEMS_PATH: &str = "/repos/acme/widgets/issues";
const COMMENTS_PATH: &str = "/repos/acme/widgets/issues/comments";
const SINCE: &str = "2026-11-26T09:00:00Z";
const SINCE_QUERY: &str = "since=2026-11-26T09%3A00%3A00Z";
const FIRST_DATE: &str = "Thu, 26 Nov 2026 10:00:00 GMT";
const SECOND_DATE: &str = "Thu, 26 Nov 2026 10:00:02 GMT";

fn token() -> Token {
    Token::new(TOKEN.to_owned(), 0)
}

fn kinds() -> Kinds {
    Kinds::issue_types([
        (IssueType::Design, "Design".to_owned()),
        (IssueType::Plan, "Plan".to_owned()),
        (IssueType::Implementation, "Task".to_owned()),
    ])
}

fn client(responder: &Responder) -> GitHubReads {
    GitHubReads::new(
        &responder.base,
        "acme",
        "widgets",
        kinds(),
        vec![Login("maintainer".into())],
        Login("mintswarm-dev-bee[bot]".into()),
    )
    .unwrap()
    .with_retry(RetryPolicy {
        attempts: 1,
        ..RetryPolicy::default()
    })
}

/// A `Link` header for page `page` of the list at `url`, naming the next page when `next`.
fn page_link(url: &str, page: u64, next: bool) -> String {
    let mut link = format!("<{url}&page=1>; rel=\"first\"");
    if next {
        link.push_str(&format!(", <{url}&page={}>; rel=\"next\"", page + 1));
    }
    link
}

fn paths(requests: &[Request]) -> Vec<String> {
    requests
        .iter()
        .map(|request| request.path.clone())
        .collect()
}

/// An issue in GitHub's listing shape, with no association, milestone or pull request.
fn item_json(number: u64) -> serde_json::Value {
    serde_json::json!({
        "id": 3_000_000 + number,
        "number": number,
        "title": "Another issue",
        "body": "",
        "state": "open",
        "html_url": format!("https://github.com/acme/widgets/issues/{number}"),
        "user": { "login": "maintainer", "id": 1, "type": "User" },
        "author_association": "MEMBER",
        "labels": [],
        "created_at": "2026-11-25T09:00:00Z",
        "updated_at": "2026-11-26T09:50:00Z",
    })
}

/// A comment in GitHub's shape on `issue`.
fn comment_json(id: u64, issue: u64, updated_at: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "html_url": format!("https://github.com/acme/widgets/issues/{issue}#issuecomment-{id}"),
        "issue_url": format!("https://api.github.com/repos/acme/widgets/issues/{issue}"),
        "user": { "login": "someone", "id": 7, "type": "User" },
        "author_association": "CONTRIBUTOR",
        "body": "text",
        "created_at": "2026-11-26T09:00:00Z",
        "updated_at": updated_at,
    })
}

fn items_fixture() -> Vec<serde_json::Value> {
    serde_json::from_str(ITEMS).unwrap()
}

/// Whether `association` is trusted on a source tracker without an installation.
fn trusted(association: &AuthorAssociation) -> bool {
    is_trusted(&Evidence::SourceWithoutInstallation { association })
}

#[tokio::test]
async fn the_corpus_listing_keeps_pull_requests_and_follows_pages() {
    let responder = Responder::start().await;
    let url = "https://api.github.com/repositories/1/issues?state=all&per_page=100";
    let (first, second) = (page_link(url, 1, true), page_link(url, 2, false));
    responder.reply_with(
        200,
        &[("link", first.as_str()), ("date", FIRST_DATE)],
        ITEMS,
    );
    responder.reply_with(
        200,
        &[("link", second.as_str()), ("date", SECOND_DATE)],
        serde_json::json!([item_json(191)]).to_string(),
    );
    let list = client(&responder)
        .list_corpus_items(&token(), Some(SINCE))
        .await
        .unwrap();
    let numbers: Vec<u64> = list.items.iter().map(|item| item.number.0).collect();
    assert_eq!(numbers, vec![180, 185, 186, 170, 191]);
    let pulls: Vec<Option<CorpusPull>> = list
        .items
        .iter()
        .map(|item| item.pull_request.clone())
        .collect();
    assert_eq!(
        pulls,
        vec![
            None,
            Some(CorpusPull {
                merged_at: Some("2026-11-26T09:40:00Z".into())
            }),
            Some(CorpusPull { merged_at: None }),
            None,
            None,
        ]
    );
    assert_eq!(list.items[0].issue_type, Some(IssueType::Implementation));
    assert_eq!(list.items[0].type_name.as_deref(), Some("Task"));
    assert_eq!(list.items[0].sub_issues, 2);
    assert_eq!(list.items[0].blocked_by, 1);
    assert!(list.items[0].open);
    assert!(!list.items[1].open);
    assert_eq!(list.items[2].body, "");

    let requests = responder.requests();
    assert_eq!(
        paths(&requests),
        vec![
            format!("{ITEMS_PATH}?state=all&{SINCE_QUERY}&per_page=100&page=1"),
            format!("{ITEMS_PATH}?state=all&{SINCE_QUERY}&per_page=100&page=2"),
        ]
    );
    for request in &requests {
        assert_eq!(
            request.header("authorization"),
            Some(format!("Bearer {TOKEN}").as_str())
        );
    }
}

#[tokio::test]
async fn the_corpus_listing_reads_past_thirty_pages() {
    let responder = Responder::start().await;
    let url = "https://api.github.com/repositories/1/issues?state=all&per_page=100";
    for page in 1..=31 {
        let link = page_link(url, page, page < 31);
        responder.reply_with(
            200,
            &[("link", link.as_str()), ("date", FIRST_DATE)],
            serde_json::json!([item_json(page)]).to_string(),
        );
    }
    let list = client(&responder)
        .list_corpus_items(&token(), None)
        .await
        .unwrap();
    let numbers: Vec<u64> = list.items.iter().map(|item| item.number.0).collect();
    assert_eq!(numbers, (1..=31).collect::<Vec<_>>());
    let requests = responder.requests();
    assert_eq!(requests.len(), 31);
    assert_eq!(
        requests[30].path,
        format!("{ITEMS_PATH}?state=all&per_page=100&page=31")
    );
}

#[tokio::test]
async fn a_corpus_page_says_whether_more_follow() {
    let responder = Responder::start().await;
    let url = "https://api.github.com/repositories/1/issues?state=all&per_page=100";
    let (next, last) = (page_link(url, 3, true), page_link(url, 3, false));
    let one = serde_json::json!([item_json(1)]).to_string();
    let full = serde_json::Value::from((1..=100).map(item_json).collect::<Vec<_>>()).to_string();
    responder.reply_with(200, &[("link", next.as_str()), ("date", FIRST_DATE)], &*one);
    responder.reply_with(200, &[("link", last.as_str()), ("date", FIRST_DATE)], &*one);
    responder.reply_with(200, &[("date", FIRST_DATE)], full);
    responder.reply_with(200, &[("date", FIRST_DATE)], &*one);
    let reads = client(&responder);
    let mut more = Vec::new();
    for _ in 0..4 {
        let page = reads
            .read_corpus_items_page(&token(), Some(SINCE), 3)
            .await
            .unwrap();
        assert_eq!(page.date, "2026-11-26T10:00:00Z");
        more.push(page.more);
    }
    assert_eq!(more, vec![true, false, true, false]);
    assert_eq!(
        responder.requests()[0].path,
        format!("{ITEMS_PATH}?state=all&{SINCE_QUERY}&per_page=100&page=3")
    );
}

#[tokio::test]
async fn the_corpus_listing_returns_the_first_reply_date() {
    let responder = Responder::start().await;
    let url = "https://api.github.com/repositories/1/issues?state=all&per_page=100";
    let (first, second) = (page_link(url, 1, true), page_link(url, 2, false));
    responder.reply_with(
        200,
        &[("link", first.as_str()), ("date", FIRST_DATE)],
        ITEMS,
    );
    responder.reply_with(
        200,
        &[("link", second.as_str()), ("date", SECOND_DATE)],
        "[]",
    );
    let list = client(&responder)
        .list_corpus_items(&token(), Some(SINCE))
        .await
        .unwrap();
    assert_eq!(list.date, "2026-11-26T10:00:00Z");
}

#[tokio::test]
async fn a_corpus_listing_without_a_date_is_unexpected() {
    let responder = Responder::start().await;
    responder.reply(200, ITEMS);
    let error = client(&responder)
        .list_corpus_items(&token(), None)
        .await
        .unwrap_err();
    assert!(matches!(error, ReadError::Unexpected { .. }), "{error:?}");

    let responder = Responder::start().await;
    responder.reply_with(200, &[("date", "not a date")], COMMENTS);
    let error = client(&responder)
        .list_corpus_comments(&token(), None)
        .await
        .unwrap_err();
    assert!(matches!(error, ReadError::Unexpected { .. }), "{error:?}");
}

#[tokio::test]
async fn a_refused_corpus_page_keeps_its_status_class() {
    let responder = Responder::start().await;
    responder.reply(404, "{}");
    responder.reply(422, "{}");
    let reads = client(&responder);
    let error = reads
        .read_corpus_items_page(&token(), None, 1)
        .await
        .unwrap_err();
    assert!(matches!(error, ReadError::NotFound { .. }), "{error:?}");
    let error = reads
        .read_corpus_comments_page(&token(), None, 2)
        .await
        .unwrap_err();
    assert!(
        matches!(error, ReadError::Status { status: 422, .. }),
        "{error:?}"
    );
}

#[tokio::test]
async fn the_corpus_listings_bypass_the_etag_cache() {
    let responder = Responder::start().await;
    for _ in 0..2 {
        responder.reply_with(200, &[("etag", "\"v1\""), ("date", FIRST_DATE)], ITEMS);
    }
    let reads = client(&responder);
    for _ in 0..2 {
        let list = reads.list_corpus_items(&token(), None).await.unwrap();
        assert_eq!(list.items.len(), 4);
    }
    for request in responder.requests() {
        assert_eq!(request.header("if-none-match"), None);
    }
}

#[tokio::test]
async fn the_comments_listing_returns_every_comment_of_every_page() {
    let responder = Responder::start().await;
    let url = "https://api.github.com/repositories/1/issues/comments?per_page=100";
    let (first, second) = (page_link(url, 1, true), page_link(url, 2, false));
    responder.reply_with(
        200,
        &[("link", first.as_str()), ("date", FIRST_DATE)],
        COMMENTS,
    );
    responder.reply_with(
        200,
        &[("link", second.as_str()), ("date", SECOND_DATE)],
        serde_json::json!([comment_json(9004, 186, "2026-11-26T09:50:00Z")]).to_string(),
    );
    let list = client(&responder)
        .list_corpus_comments(&token(), Some(SINCE))
        .await
        .unwrap();
    let seen: Vec<(u64, u64, &str, AuthorAssociation, &str)> = list
        .comments
        .iter()
        .map(|comment| {
            (
                comment.id,
                comment.issue.0,
                comment.author.0.as_str(),
                comment.author_association.clone(),
                comment.body.as_str(),
            )
        })
        .collect();
    assert_eq!(
        seen,
        vec![
            (
                9001,
                180,
                "helper",
                AuthorAssociation::Collaborator,
                "The listing should keep pull requests."
            ),
            (
                9002,
                185,
                "newcomer",
                AuthorAssociation::Other("FIRST_TIME_CONTRIBUTOR".into()),
                "Does this close #180?"
            ),
            (
                9003,
                180,
                "passer-by",
                AuthorAssociation::Other("NONE".into()),
                "+1"
            ),
            (
                9004,
                186,
                "someone",
                AuthorAssociation::Other("CONTRIBUTOR".into()),
                "text"
            ),
        ]
    );
    assert_eq!(list.date, "2026-11-26T10:00:00Z");
    assert_eq!(
        paths(&responder.requests()),
        vec![
            format!("{COMMENTS_PATH}?{SINCE_QUERY}&per_page=100&page=1"),
            format!("{COMMENTS_PATH}?{SINCE_QUERY}&per_page=100&page=2"),
        ]
    );
}

#[tokio::test]
async fn a_comments_listing_without_since_sends_only_the_page() {
    let responder = Responder::start().await;
    responder.reply_with(200, &[("date", FIRST_DATE)], "[]");
    let list = client(&responder)
        .list_corpus_comments(&token(), None)
        .await
        .unwrap();
    assert!(list.comments.is_empty());
    assert_eq!(
        paths(&responder.requests()),
        vec![format!("{COMMENTS_PATH}?per_page=100&page=1")]
    );
}

#[tokio::test]
async fn a_comment_with_a_malformed_issue_url_is_unexpected() {
    for issue_url in [
        "https://api.github.com/repos/acme/widgets/issues/",
        "https://api.github.com/repos/acme/widgets/issues/+5",
        "https://api.github.com/repos/acme/widgets/pulls/5",
        "https://api.github.com/repos/acme/widgets/issues/5/x",
    ] {
        let mut comment = comment_json(1, 5, "2026-11-26T09:50:00Z");
        comment["issue_url"] = issue_url.into();
        let responder = Responder::start().await;
        responder.reply_with(
            200,
            &[("date", FIRST_DATE)],
            serde_json::json!([comment]).to_string(),
        );
        let error = client(&responder)
            .list_corpus_comments(&token(), None)
            .await
            .unwrap_err();
        assert!(
            matches!(error, ReadError::Unexpected { .. }),
            "{issue_url}: {error:?}"
        );
    }
}

#[tokio::test]
async fn the_corpus_mapping_reads_association_milestone_and_merged_at() {
    let responder = Responder::start().await;
    let reads = client(&responder);
    let items: Vec<CorpusItem> = items_fixture()
        .iter()
        .map(|item| reads.corpus_item_of(item).unwrap())
        .collect();
    let associations: Vec<&AuthorAssociation> =
        items.iter().map(|item| &item.author_association).collect();
    assert_eq!(
        associations,
        vec![
            &AuthorAssociation::Member,
            &AuthorAssociation::Owner,
            &AuthorAssociation::Other("CONTRIBUTOR".into()),
            &AuthorAssociation::Other("NONE".into()),
        ]
    );
    let milestones: Vec<Option<&str>> =
        items.iter().map(|item| item.milestone.as_deref()).collect();
    assert_eq!(
        milestones,
        vec![Some("[MVP] Tracker corpus"), None, None, None]
    );
    let merged: Vec<Option<&str>> = items
        .iter()
        .map(|item| {
            item.pull_request
                .as_ref()
                .and_then(|pull| pull.merged_at.as_deref())
        })
        .collect();
    assert_eq!(merged, vec![None, Some("2026-11-26T09:40:00Z"), None, None]);
    assert_eq!(items[1].closed_at.as_deref(), Some("2026-11-26T09:40:00Z"));
    assert_eq!(items[0].closed_at, None);

    // A milestone or merged_at left out maps to none, as null does.
    let mut pull = items_fixture()[1].clone();
    let fields = pull.as_object_mut().unwrap();
    fields.remove("milestone");
    fields["pull_request"]
        .as_object_mut()
        .unwrap()
        .remove("merged_at");
    let item = reads.corpus_item_of(&pull).unwrap();
    assert_eq!(item.milestone, None);
    assert_eq!(item.pull_request, Some(CorpusPull { merged_at: None }));
}

#[tokio::test]
async fn a_malformed_corpus_field_is_unexpected() {
    let responder = Responder::start().await;
    let reads = client(&responder);
    let cases: [(&str, serde_json::Value); 4] = [
        ("author_association", serde_json::json!(1)),
        ("milestone", serde_json::json!({ "number": 2 })),
        (
            "pull_request",
            serde_json::json!({ "merged_at": "yesterday" }),
        ),
        ("pull_request", serde_json::json!(true)),
    ];
    for (key, value) in cases {
        let mut item = items_fixture()[0].clone();
        item[key] = value;
        let error = reads.corpus_item_of(&item).unwrap_err();
        assert!(matches!(error, ReadError::Unexpected { .. }), "{key}");
    }
}

#[tokio::test]
async fn read_corpus_item_maps_the_same_fields() {
    let responder = Responder::start().await;
    let pull = items_fixture()[1].to_string();
    responder.reply(200, pull);
    let comments: Vec<serde_json::Value> = serde_json::from_str(COMMENTS).unwrap();
    responder.reply(200, serde_json::json!([comments[1]]).to_string());
    let read = client(&responder)
        .read_corpus_item(&token(), IssueNumber(185), Some(Cursor(SINCE.into())))
        .await
        .unwrap();
    assert_eq!(read.item.number, IssueNumber(185));
    assert_eq!(read.item.author_association, AuthorAssociation::Owner);
    assert_eq!(read.item.milestone, None);
    assert_eq!(
        read.item.pull_request,
        Some(CorpusPull {
            merged_at: Some("2026-11-26T09:40:00Z".into())
        })
    );
    assert_eq!(
        read.comments,
        vec![CorpusComment {
            id: 9002,
            issue: IssueNumber(185),
            author: Login("newcomer".into()),
            author_is_bot: false,
            author_association: AuthorAssociation::Other("FIRST_TIME_CONTRIBUTOR".into()),
            body: "Does this close #180?".into(),
            created_at: "2026-11-26T09:35:00Z".into(),
            updated_at: "2026-11-26T09:35:00Z".into(),
            url: "https://github.com/acme/widgets/pull/185#issuecomment-9002".into(),
        }]
    );
    assert_eq!(read.cursor, Cursor("2026-11-26T09:35:00Z".into()));
    assert_eq!(
        paths(&responder.requests()),
        vec![
            format!("{ITEMS_PATH}/185"),
            format!("{ITEMS_PATH}/185/comments?{SINCE_QUERY}&per_page=100&page=1"),
        ]
    );
}

#[tokio::test]
async fn read_corpus_item_without_comments_keeps_the_cursor_or_starts_at_creation() {
    let responder = Responder::start().await;
    let issue = items_fixture()[0].to_string();
    for _ in 0..2 {
        responder.reply(200, &*issue);
        responder.reply(200, "[]");
    }
    let reads = client(&responder);
    let read = reads
        .read_corpus_item(&token(), IssueNumber(180), Some(Cursor(SINCE.into())))
        .await
        .unwrap();
    assert_eq!(read.cursor, Cursor(SINCE.into()));
    let read = reads
        .read_corpus_item(&token(), IssueNumber(180), None)
        .await
        .unwrap();
    assert_eq!(read.cursor, Cursor("2026-11-20T09:00:00Z".into()));
    assert_eq!(read.item.milestone.as_deref(), Some("[MVP] Tracker corpus"));
}

#[tokio::test]
async fn corpus_comments_of_maps_a_saved_comments_page() {
    let responder = Responder::start().await;
    responder.reply(200, COMMENTS);
    let page = client(&responder)
        .read_comments_page_reply(&token(), IssueNumber(180), 1)
        .await
        .unwrap();
    let comments = corpus_comments_of(&page).unwrap();
    let ids: Vec<(u64, u64)> = comments
        .iter()
        .map(|comment| (comment.id, comment.issue.0))
        .collect();
    assert_eq!(ids, vec![(9001, 180), (9002, 185), (9003, 180)]);
    assert_eq!(
        comments[0].author_association,
        AuthorAssociation::Collaborator
    );
    let error = corpus_comments_of(&serde_json::json!({ "message": "no" })).unwrap_err();
    assert!(matches!(error, ReadError::Unexpected { .. }), "{error:?}");
}

#[tokio::test]
async fn associations_outside_the_three_are_not_trusted() {
    let responder = Responder::start().await;
    let reads = client(&responder);
    let association_of = |value: Option<serde_json::Value>| {
        let mut item = items_fixture()[0].clone();
        match value {
            Some(value) => item["author_association"] = value,
            None => {
                item.as_object_mut().unwrap().remove("author_association");
            }
        }
        reads.corpus_item_of(&item).unwrap().author_association
    };
    for value in ["OWNER", "MEMBER", "COLLABORATOR"] {
        let association = association_of(Some(value.into()));
        assert!(trusted(&association), "{value}");
    }
    let untrusted = [
        Some(serde_json::json!("CONTRIBUTOR")),
        Some(serde_json::json!("FIRST_TIME_CONTRIBUTOR")),
        Some(serde_json::json!("FIRST_TIMER")),
        Some(serde_json::json!("MANNEQUIN")),
        Some(serde_json::json!("NONE")),
        Some(serde_json::json!("owner")),
        Some(serde_json::Value::Null),
        None,
    ];
    for value in untrusted {
        let association = association_of(value.clone());
        assert!(
            matches!(association, AuthorAssociation::Other(_)),
            "{value:?}"
        );
        assert!(!trusted(&association), "{value:?}");
    }
}
