//! The pull request reads against a scripted local server answering with replies recorded in
//! the shape of GitHub's REST and GraphQL APIs, from `fixtures/pulls/pr-400.json`, and
//! hand-written comparisons for the diff and compare reads.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use mintswarm_domain::ids::{PrNumber, RevId};
use mintswarm_domain::tracker::{
    ChangedFile, CheckRun, CheckState, CheckSuite, IssueType, Login, RequestedReviewers,
    ReviewThread,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{
    CompareStatus, Comparison, FilePatch, GitHubReads, Kinds, PullState, PullSummary, ReadError,
    RetryPolicy, TimedCheckRun, Token,
};
use serde_json::Value;
use support::{Request, Responder};

const TOKEN: &str = "ghs_pr4ead5T0kenV4lue";
const FIXTURE: &str = include_str!("fixtures/pulls/pr-400.json");
const PR: PrNumber = PrNumber(400);
const PULL_PATH: &str = "/repos/acme/widgets/pulls/400";
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";

fn token() -> Token {
    Token::new(TOKEN.to_owned(), 0)
}

/// The recorded reply under `key`, as JSON text.
fn recorded(key: &str) -> String {
    let fixture: Value = serde_json::from_str(FIXTURE).unwrap();
    fixture
        .get(key)
        .unwrap_or_else(|| panic!("no recorded reply {key}"))
        .to_string()
}

fn client(responder: &Responder) -> GitHubReads {
    GitHubReads::new(
        &responder.base,
        "acme",
        "widgets",
        Kinds::issue_types([(IssueType::Plan, "Plan".to_owned())]),
        Vec::new(),
        Login("mintswarm-dev-bee[bot]".into()),
    )
    .unwrap()
    // A single attempt per read, so each read takes one scripted reply.
    .with_retry(RetryPolicy {
        attempts: 1,
        ..RetryPolicy::default()
    })
}

fn paths(requests: &[Request]) -> Vec<String> {
    requests
        .iter()
        .map(|request| request.path.clone())
        .collect()
}

/// Every request is a GET, and no request shows the token outside its `authorization` header.
fn assert_gets_with_the_token(requests: &[Request]) {
    for request in requests {
        assert_eq!(request.method, "GET");
        assert_token_only_in_authorization(request);
    }
}

fn assert_token_only_in_authorization(request: &Request) {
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

#[tokio::test]
async fn the_pull_carries_its_own_fields() {
    let responder = Responder::start().await;
    responder.reply(200, recorded("pull"));
    let pull = client(&responder).read_pull(&token(), PR).await.unwrap();
    assert_eq!(pull.number, PR);
    assert_eq!(pull.url, "https://github.com/acme/widgets/pull/400");
    assert_eq!(pull.title, "feat(domain): GitHub REST reads");
    assert_eq!(pull.state, "open");
    assert!(!pull.draft);
    assert_eq!(pull.base, BranchName("master".into()));
    assert_eq!(pull.branch, BranchName("mintswarm/180-rest-reads".into()));
    assert_eq!(pull.head, RevId(HEAD.into()));
    assert_eq!(pull.head_repo.as_deref(), Some("acme/widgets"));
    assert_eq!(pull.labels, ["mintswarm", "component:domain"]);
    assert_eq!(pull.mergeable, Some(true));
    assert_eq!(pull.mergeable_state.as_deref(), Some("blocked"));
    assert!(!pull.merged);
    assert_eq!(
        pull.merge_commit,
        Some(RevId("fedcba9876543210fedcba9876543210fedcba98".into()))
    );
    assert_eq!(pull.changed_files, 3);
    assert_eq!(pull.author, Some(Login("mintswarm-dev-bee[bot]".into())));
    assert_eq!(pull.body, "Closes #180.");
    assert_eq!(pull.created_at, "2026-11-24T08:00:00Z");
    assert_eq!(pull.merged_at, None);
    assert_eq!(pull.updated_at.as_deref(), Some("2026-11-25T09:30:00Z"));
    assert_eq!(pull.closed_at, None);
    assert_eq!(pull.merged_by, None);
    let requests = responder.requests();
    assert_eq!(paths(&requests), [PULL_PATH]);
    assert_gets_with_the_token(&requests);
}

#[tokio::test]
async fn reviews_carry_state_commit_and_bot_author() {
    let responder = Responder::start().await;
    responder.reply(200, recorded("reviews"));
    let reviews = client(&responder).read_reviews(&token(), PR).await.unwrap();
    let got: Vec<_> = reviews
        .iter()
        .map(|review| {
            (
                review.id,
                review.author.0.as_str(),
                review.state.as_str(),
                review.commit.as_ref().map(|commit| commit.0.as_str()),
                review.author_is_bot,
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            (77, "maintainer", "APPROVED", Some(HEAD), false),
            (
                78,
                "review-helper",
                "COMMENTED",
                Some("00112233445566778899aabbccddeeff00112233"),
                true,
            ),
            (
                79,
                "mintswarm-dev-bee[bot]",
                "CHANGES_REQUESTED",
                Some(HEAD),
                true
            ),
        ]
    );
    assert_eq!(
        reviews[0].submitted_at.as_deref(),
        Some("2026-11-25T10:00:00Z")
    );
    assert_eq!(reviews[0].body, "Looks right.");
    assert_eq!(
        reviews[0].url,
        "https://github.com/acme/widgets/pull/400#pullrequestreview-77"
    );
    let requests = responder.requests();
    assert_eq!(
        paths(&requests),
        [format!("{PULL_PATH}/reviews?per_page=100&page=1")]
    );
    assert_gets_with_the_token(&requests);
}

#[tokio::test]
async fn a_bot_is_told_by_its_type_or_its_login() {
    let responder = Responder::start().await;
    let review = |id: u64, login: &str, kind: &str| {
        serde_json::json!({
            "id": id,
            "user": {"login": login, "id": id, "type": kind},
            "state": "APPROVED",
            "submitted_at": "2026-11-25T10:00:00Z",
            "commit_id": HEAD,
            "html_url": format!("https://github.com/acme/widgets/pull/400#pullrequestreview-{id}"),
        })
    };
    responder.reply(
        200,
        serde_json::json!([
            review(1, "someone", "User"),
            review(2, "helper", "Bot"),
            // A login ending in `[bot]` is a bot whatever its type says.
            review(3, "helper[bot]", "User"),
        ])
        .to_string(),
    );
    let reviews = client(&responder).read_reviews(&token(), PR).await.unwrap();
    let bots: Vec<_> = reviews.iter().map(|review| review.author_is_bot).collect();
    assert_eq!(bots, [false, true, true]);
}

#[tokio::test]
async fn review_comments_carry_their_author_and_times() {
    let responder = Responder::start().await;
    responder.reply(200, recorded("review_comments"));
    let comments = client(&responder)
        .read_review_comments(&token(), PR)
        .await
        .unwrap();
    assert_eq!(comments.len(), 2);
    assert_eq!(comments[0].id, 901);
    assert_eq!(comments[0].review, Some(78));
    assert_eq!(comments[0].author, Login("review-helper".into()));
    assert!(comments[0].author_is_bot);
    assert_eq!(comments[0].body, "This mapper drops the app.");
    assert_eq!(comments[0].created_at, "2026-11-25T10:05:00Z");
    assert_eq!(comments[0].updated_at, "2026-11-25T10:06:00Z");
    assert_eq!(
        comments[0].url,
        "https://github.com/acme/widgets/pull/400#discussion_r901"
    );
    assert_eq!(comments[1].review, None);
    assert!(!comments[1].author_is_bot);
    // A null body reads as empty.
    assert_eq!(comments[1].body, "");
    let requests = responder.requests();
    assert_eq!(
        paths(&requests),
        [format!("{PULL_PATH}/comments?per_page=100&page=1")]
    );
    assert_gets_with_the_token(&requests);
}

#[tokio::test]
async fn requested_reviewers_are_users_and_teams() {
    let responder = Responder::start().await;
    responder.reply(200, recorded("requested_reviewers"));
    let requested = client(&responder)
        .read_requested_reviewers(&token(), PR)
        .await
        .unwrap();
    assert_eq!(
        requested,
        RequestedReviewers {
            users: vec![Login("maintainer".into())],
            teams: vec!["reviewers".into()],
            bots: Vec::new(),
        }
    );
    assert_eq!(
        paths(&responder.requests()),
        [format!("{PULL_PATH}/requested_reviewers")]
    );
}

#[tokio::test]
async fn requested_bots_are_told_by_their_type() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        serde_json::json!({
            "users": [
                {"login": "maintainer", "id": 1, "type": "User"},
                {"login": "helper", "id": 2, "type": "Bot"},
            ],
            "teams": [],
        })
        .to_string(),
    );
    let requested = client(&responder)
        .read_requested_reviewers(&token(), PR)
        .await
        .unwrap();
    assert_eq!(
        requested.users,
        vec![Login("maintainer".into()), Login("helper".into())]
    );
    assert_eq!(requested.bots, vec![Login("helper".into())]);
}

#[tokio::test]
async fn review_threads_are_read_across_graphql_pages() {
    let responder = Responder::start().await;
    responder.reply(200, recorded("threads_page_1"));
    responder.reply(200, recorded("threads_page_2"));
    let threads = client(&responder)
        .read_review_threads(&token(), PR)
        .await
        .unwrap();
    assert_eq!(
        threads,
        [
            ReviewThread {
                id: "PRRT_kwDOAbCdEs5AAAAB".into(),
                resolved: true,
                first_author: None,
                first_body: None,
                later_authors: Vec::new(),
            },
            ReviewThread {
                id: "PRRT_kwDOAbCdEs5AAAAC".into(),
                resolved: false,
                first_author: None,
                first_body: None,
                later_authors: Vec::new(),
            },
            ReviewThread {
                id: "PRRT_kwDOAbCdEs5AAAAD".into(),
                resolved: true,
                first_author: None,
                first_body: None,
                later_authors: Vec::new(),
            },
        ]
    );
    let requests = responder.requests();
    assert_eq!(paths(&requests), ["/graphql", "/graphql"]);
    let bodies: Vec<Value> = requests
        .iter()
        .map(|request| {
            assert_eq!(request.method, "POST");
            assert_token_only_in_authorization(request);
            serde_json::from_str(&request.body).unwrap()
        })
        .collect();
    for body in &bodies {
        let query = body["query"].as_str().unwrap();
        assert!(query.trim_start().starts_with("query("), "{query}");
        assert!(query.contains("isResolved"), "{query}");
        assert_eq!(body["variables"]["owner"], "acme");
        assert_eq!(body["variables"]["name"], "widgets");
        assert_eq!(body["variables"]["number"], 400);
    }
    assert_eq!(bodies[0]["variables"]["after"], Value::Null);
    assert_eq!(
        bodies[1]["variables"]["after"],
        "Y3Vyc29yOnYyOpK0MjAyNi0xMS0yNVQxMDowNTowMFo"
    );
}

#[tokio::test]
async fn a_thread_carries_its_first_comments_author_and_body() {
    let responder = Responder::start().await;
    let page = serde_json::json!({ "data": { "repository": { "pullRequest": { "reviewThreads": {
        "nodes": [
            { "id": "PRRT_app", "isResolved": false, "comments": { "nodes": [
                { "body": "**F1 · major** (round 2)", "author": { "login": "mintswarm-dev-bee" } },
            ] } },
            { "id": "PRRT_ghost", "isResolved": true, "comments": { "nodes": [
                { "body": "Gone.", "author": null },
            ] } },
            { "id": "PRRT_empty", "isResolved": false, "comments": { "nodes": [] } },
        ],
        "pageInfo": { "hasNextPage": false, "endCursor": null },
    } } } } });
    responder.reply(200, page.to_string());
    let threads = client(&responder)
        .read_review_threads(&token(), PR)
        .await
        .unwrap();
    assert_eq!(
        threads,
        [
            ReviewThread {
                id: "PRRT_app".into(),
                resolved: false,
                // GraphQL gives an App's login without the `[bot]` suffix.
                first_author: Some(Login("mintswarm-dev-bee".into())),
                first_body: Some("**F1 · major** (round 2)".into()),
                later_authors: Vec::new(),
            },
            ReviewThread {
                id: "PRRT_ghost".into(),
                resolved: true,
                first_author: None,
                first_body: Some("Gone.".into()),
                later_authors: Vec::new(),
            },
            ReviewThread {
                id: "PRRT_empty".into(),
                resolved: false,
                first_author: None,
                first_body: None,
                later_authors: Vec::new(),
            },
        ]
    );
    let body: Value = serde_json::from_str(&responder.requests()[0].body).unwrap();
    assert!(
        body["query"]
            .as_str()
            .unwrap()
            .contains("comments(first: 100) { nodes { body author { login } } }")
    );
}

#[tokio::test]
async fn a_thread_carries_the_authors_of_its_later_comments() {
    let responder = Responder::start().await;
    let by = |login: &str| serde_json::json!({ "body": "x", "author": { "login": login } });
    let page = |threads: &[(&str, Vec<Value>)]| {
        let nodes: Vec<Value> = threads
            .iter()
            .map(|(id, comments)| {
                serde_json::json!({ "id": id, "isResolved": false, "comments": { "nodes": comments } })
            })
            .collect();
        serde_json::json!({ "data": { "repository": { "pullRequest": { "reviewThreads": {
            "nodes": nodes, "pageInfo": { "hasNextPage": false, "endCursor": null },
        } } } } })
        .to_string()
    };
    let ghost = serde_json::json!({ "body": "x", "author": null });
    responder.reply(
        200,
        page(&[
            ("T1", vec![by("bee"), by("someone"), ghost]),
            ("T2", vec![by("bee"); 99]),
            ("T3", vec![by("bee"); 100]),
        ]),
    );
    let threads = client(&responder)
        .read_review_threads(&token(), PR)
        .await
        .unwrap();
    assert_eq!(
        threads[0].later_authors,
        [Some(Login("someone".into())), None]
    );
    assert_eq!(threads[1].later_authors.len(), 98);
    assert!(threads[1].later_authors.iter().all(Option::is_some));
    // A full page may hide later comments, so one author is not named.
    assert_eq!(threads[2].later_authors.len(), 100);
    assert_eq!(threads[2].later_authors.last(), Some(&None));
    assert_eq!(responder.requests().len(), 1);
}

#[tokio::test]
async fn a_merged_pull_carries_when_and_by_whom() {
    let responder = Responder::start().await;
    let mut pull: Value = serde_json::from_str(&recorded("pull")).unwrap();
    pull["merged"] = Value::Bool(true);
    pull["merged_at"] = "2026-11-26T09:00:00Z".into();
    pull["closed_at"] = "2026-11-26T09:00:00Z".into();
    pull["merged_by"] = serde_json::json!({ "login": "mintswarm-dev-keeper[bot]", "type": "Bot" });
    pull["user"] = Value::Null;
    pull["body"] = Value::Null;
    responder.reply(200, pull.to_string());
    let pull = client(&responder).read_pull(&token(), PR).await.unwrap();
    assert!(pull.merged);
    assert_eq!(pull.merged_at.as_deref(), Some("2026-11-26T09:00:00Z"));
    assert_eq!(pull.closed_at.as_deref(), Some("2026-11-26T09:00:00Z"));
    assert_eq!(
        pull.merged_by,
        Some(Login("mintswarm-dev-keeper[bot]".into()))
    );
    // A deleted opener has no login, and a null body reads as empty.
    assert_eq!(pull.author, None);
    assert_eq!(pull.body, "");
}

#[tokio::test]
async fn graphql_errors_are_typed() {
    let responder = Responder::start().await;
    responder.reply(200, recorded("threads_errors"));
    let error = client(&responder)
        .read_review_threads(&token(), PR)
        .await
        .unwrap_err();
    match &error {
        ReadError::GraphQl { types, .. } => assert_eq!(types, &["FORBIDDEN"]),
        other => panic!("{other:?}"),
    }
    // Only our own text, never GitHub's message.
    assert!(!error.to_string().contains("Resource not accessible"));

    let responder = Responder::start().await;
    responder.reply(200, recorded("threads_no_pull"));
    let error = client(&responder)
        .read_review_threads(&token(), PR)
        .await
        .unwrap_err();
    assert!(matches!(error, ReadError::NotFound { .. }), "{error:?}");
}

#[tokio::test]
async fn check_runs_suites_and_statuses_for_a_sha() {
    let responder = Responder::start().await;
    responder.reply(200, recorded("check_runs"));
    responder.reply(200, recorded("check_suites"));
    responder.reply(200, recorded("status"));
    let reads = client(&responder);
    let sha = RevId(HEAD.into());
    let runs = reads.read_check_runs(&token(), &sha).await.unwrap();
    let suites = reads.read_check_suites(&token(), &sha).await.unwrap();
    let status = reads.read_statuses(&token(), &sha).await.unwrap();
    assert_eq!(
        runs,
        [
            CheckRun {
                id: 3001,
                name: "rust-test".into(),
                status: "completed".into(),
                conclusion: Some("success".into()),
                app: Some("github-actions".into()),
                suite: Some(2001),
            },
            CheckRun {
                id: 3002,
                name: "rust-lint".into(),
                status: "in_progress".into(),
                conclusion: None,
                app: Some("github-actions".into()),
                suite: Some(2001),
            },
        ]
    );
    assert_eq!(
        suites,
        [
            CheckSuite {
                id: 2001,
                app: Some("github-actions".into()),
                status: Some("in_progress".into()),
                conclusion: None,
                latest_check_runs_count: 2,
            },
            CheckSuite {
                id: 2002,
                app: Some("dependency-checker".into()),
                status: Some("completed".into()),
                conclusion: Some("neutral".into()),
                latest_check_runs_count: 0,
            },
        ]
    );
    assert_eq!(status.state, "failure");
    assert_eq!(status.total_count, 2);
    assert_eq!(
        status.statuses,
        [
            CheckState {
                name: "mintswarm/gates".into(),
                // A pending status has not concluded.
                conclusion: None,
                source: "status".into(),
                app: None,
            },
            CheckState {
                name: "mintswarm/review".into(),
                conclusion: Some("failure".into()),
                source: "status".into(),
                app: None,
            },
        ]
    );
    let commit = format!("/repos/acme/widgets/commits/{HEAD}");
    let requests = responder.requests();
    assert_eq!(
        paths(&requests),
        [
            format!("{commit}/check-runs?filter=latest&per_page=100&page=1"),
            format!("{commit}/check-suites?per_page=100&page=1"),
            format!("{commit}/status?per_page=100&page=1"),
        ]
    );
    assert_gets_with_the_token(&requests);
}

/// The `Link` header of page `page` of the PR's files, with a `next` link when `next` is set.
fn files_link(page: u64, next: bool) -> String {
    let url = "https://api.github.com/repositories/1/pulls/400/files?per_page=100";
    let mut link = format!("<{url}&page=1>; rel=\"first\"");
    if next {
        link.push_str(&format!(", <{url}&page={}>; rel=\"next\"", page + 1));
    } else {
        link.push_str(&format!(", <{url}&page={}>; rel=\"prev\"", page - 1));
    }
    link
}

#[tokio::test]
async fn changed_files_span_pages_and_keep_both_rename_paths() {
    let responder = Responder::start().await;
    responder.reply_with(
        200,
        &[("link", &files_link(1, true))],
        recorded("files_page_1"),
    );
    responder.reply_with(
        200,
        &[("link", &files_link(2, false))],
        recorded("files_page_2"),
    );
    let files = client(&responder)
        .read_changed_files(&token(), PR)
        .await
        .unwrap();
    assert_eq!(
        files,
        [
            ChangedFile {
                path: "crates/github/src/pulls.rs".into(),
                previous_path: None,
                status: "modified".into(),
            },
            ChangedFile {
                path: "crates/github/src/merges.rs".into(),
                previous_path: None,
                status: "added".into(),
            },
            ChangedFile {
                path: "docs/architecture/github.md".into(),
                previous_path: Some("docs/github.md".into()),
                status: "renamed".into(),
            },
        ]
    );
    let every: Vec<&str> = files.iter().flat_map(ChangedFile::paths).collect();
    assert_eq!(
        every,
        [
            "crates/github/src/pulls.rs",
            "crates/github/src/merges.rs",
            "docs/architecture/github.md",
            "docs/github.md",
        ]
    );
    let requests = responder.requests();
    assert_eq!(
        paths(&requests),
        [
            format!("{PULL_PATH}/files?per_page=100&page=1"),
            format!("{PULL_PATH}/files?per_page=100&page=2"),
        ]
    );
    assert_gets_with_the_token(&requests);
}

#[tokio::test]
async fn a_changed_file_list_at_the_3000_cap_is_refused() {
    let responder = Responder::start().await;
    let file = |n: u64| {
        serde_json::json!({
            "sha": "1111111111111111111111111111111111111111",
            "filename": format!("src/file-{n}.rs"),
            "status": "added",
        })
    };
    for page in 1..=30u64 {
        let items: Vec<_> = (0..100).map(|n| file(page * 100 + n)).collect();
        // GitHub stops at 3000 files with no page after the 30th.
        responder.reply_with(
            200,
            &[("link", &files_link(page, page < 30))],
            Value::from(items).to_string(),
        );
    }
    let error = client(&responder)
        .read_changed_files(&token(), PR)
        .await
        .unwrap_err();
    assert!(matches!(error, ReadError::TooManyPages { .. }), "{error:?}");
    assert_eq!(responder.requests().len(), 30);
}

const PULLS_PATH: &str = "/repos/acme/widgets/pulls";

/// One pull request as a pull request listing shows it, open and not a draft, with marker
/// strings in its title, body and logins.
fn listed_pull(number: u64) -> Value {
    serde_json::json!({
        "id": 5_000_000 + number,
        "number": number,
        "title": "TITLE-MARKER",
        "body": "BODY-MARKER",
        "state": "open",
        "draft": false,
        "html_url": format!("https://github.com/acme/widgets/pull/{number}"),
        "user": { "login": "author-login-marker", "id": 1, "type": "User" },
        "assignees": [{ "login": "assignee-login-marker", "id": 2, "type": "User" }],
        "head": { "ref": format!("mintswarm/{number}-branch"), "sha": HEAD },
        "base": { "ref": "master", "sha": HEAD },
        "created_at": "2026-11-25T09:00:00Z",
        "updated_at": "2026-11-26T09:50:00Z",
        "closed_at": null,
        "merged_at": null,
    })
}

/// The summaries of a one-page listing of `state` answering with `pulls`.
async fn pull_summaries(state: PullState, pulls: &[Value]) -> Result<Vec<PullSummary>, ReadError> {
    let responder = Responder::start().await;
    responder.reply(200, Value::from(pulls.to_vec()).to_string());
    client(&responder).list_pulls(&token(), state, 1).await
}

/// The one summary of a listing answering with `pull` alone.
async fn pull_summary(pull: Value) -> PullSummary {
    let mut summaries = pull_summaries(PullState::Open, &[pull]).await.unwrap();
    assert_eq!(summaries.len(), 1);
    summaries.remove(0)
}

#[tokio::test]
async fn a_pull_summary_carries_exactly_its_fields() {
    let mut pull = listed_pull(401);
    pull["state"] = "closed".into();
    pull["merged_at"] = "2026-11-27T10:00:00Z".into();
    pull["closed_at"] = "2026-11-27T10:00:01Z".into();
    assert_eq!(
        pull_summary(pull).await,
        PullSummary {
            number: PrNumber(401),
            head: BranchName("mintswarm/401-branch".to_owned()),
            head_sha: HEAD.to_owned(),
            state: PullState::Closed,
            draft: false,
            merged_at: Some("2026-11-27T10:00:00Z".to_owned()),
            closed_at: Some("2026-11-27T10:00:01Z".to_owned()),
            updated_at: "2026-11-26T09:50:00Z".to_owned(),
        }
    );
}

#[tokio::test]
async fn a_pull_summary_carries_its_number_and_head_branch() {
    let summary = pull_summary(listed_pull(402)).await;
    assert_eq!(summary.number, PrNumber(402));
    assert_eq!(summary.head, BranchName("mintswarm/402-branch".to_owned()));
}

#[tokio::test]
async fn an_open_pull_has_no_close_or_merge_time() {
    let summary = pull_summary(listed_pull(403)).await;
    assert_eq!(summary.state, PullState::Open);
    assert_eq!((summary.merged_at, summary.closed_at), (None, None));
}

#[tokio::test]
async fn a_closed_unmerged_pull_has_a_close_time_only() {
    let mut pull = listed_pull(404);
    pull["state"] = "closed".into();
    pull["closed_at"] = "2026-11-28T12:00:00Z".into();
    let summary = pull_summary(pull).await;
    assert_eq!(summary.state, PullState::Closed);
    assert_eq!(summary.merged_at, None);
    assert_eq!(summary.closed_at.as_deref(), Some("2026-11-28T12:00:00Z"));
}

#[tokio::test]
async fn a_merged_pull_has_its_merge_time() {
    let mut pull = listed_pull(405);
    pull["state"] = "closed".into();
    pull["merged_at"] = "2026-11-28T12:30:00Z".into();
    pull["closed_at"] = "2026-11-28T12:30:00Z".into();
    let summary = pull_summary(pull).await;
    assert_eq!(summary.state, PullState::Closed);
    assert_eq!(summary.merged_at.as_deref(), Some("2026-11-28T12:30:00Z"));
}

#[tokio::test]
async fn a_pull_summary_is_a_draft_only_when_it_says_so() {
    let mut draft = listed_pull(406);
    draft["draft"] = true.into();
    assert!(pull_summary(draft).await.draft);
    assert!(!pull_summary(listed_pull(407)).await.draft);
    let mut missing = listed_pull(408);
    missing.as_object_mut().unwrap().remove("draft");
    assert!(!pull_summary(missing).await.draft);
}

#[tokio::test]
async fn a_pull_summary_carries_its_update_time() {
    let mut pull = listed_pull(409);
    pull["updated_at"] = "2026-11-29T23:59:59Z".into();
    assert_eq!(pull_summary(pull).await.updated_at, "2026-11-29T23:59:59Z");
}

#[tokio::test]
async fn a_pull_summary_with_an_unknown_state_or_time_is_refused() {
    for (key, value) in [
        ("state", Value::from("merged")),
        ("updated_at", Value::from("2026-11-26 09:50:00")),
        ("merged_at", Value::from("soon")),
        ("closed_at", Value::from(42)),
        ("draft", Value::from("yes")),
    ] {
        let mut pull = listed_pull(410);
        pull[key] = value.clone();
        let error = pull_summaries(PullState::Open, &[pull]).await.unwrap_err();
        assert!(
            matches!(error, ReadError::Unexpected { .. }),
            "{key}={value}: {error:?}"
        );
    }
}

#[tokio::test]
async fn the_pull_listing_sends_its_state_and_newest_first_order() {
    for (state, name) in [(PullState::Open, "open"), (PullState::Closed, "closed")] {
        let responder = Responder::start().await;
        responder.reply(200, "[]");
        let summaries = client(&responder)
            .list_pulls(&token(), state, 3)
            .await
            .unwrap();
        assert!(summaries.is_empty());
        let requests = responder.requests();
        assert_eq!(
            paths(&requests),
            vec![format!(
                "{PULLS_PATH}?state={name}&sort=updated&direction=desc&per_page=100&page=1"
            )]
        );
        assert_gets_with_the_token(&requests);
    }
}

#[tokio::test]
async fn open_pulls_from_a_head_are_listed_and_none_for_a_branch_without_one() {
    let responder = Responder::start().await;
    responder.reply(200, Value::from(vec![listed_pull(402)]).to_string());
    responder.reply(200, "[]");
    let reads = client(&responder);
    let found = reads
        .list_open_pulls_from(&token(), &BranchName("mintswarm/402-branch".into()))
        .await
        .unwrap();
    let none = reads
        .list_open_pulls_from(&token(), &BranchName("mintswarm/403-none".into()))
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].number, PrNumber(402));
    assert_eq!(found[0].head, BranchName("mintswarm/402-branch".into()));
    assert!(none.is_empty());
    let requests = responder.requests();
    assert_eq!(
        paths(&requests),
        vec![
            format!(
                "{PULLS_PATH}?state=open&head=acme%3Amintswarm%2F402-branch&per_page=100&page=1"
            ),
            format!("{PULLS_PATH}?state=open&head=acme%3Amintswarm%2F403-none&per_page=100&page=1"),
        ]
    );
    assert_gets_with_the_token(&requests);
}

#[tokio::test]
async fn pulls_into_a_base_are_listed_in_any_state_newest_first_with_the_base_encoded() {
    let responder = Responder::start().await;
    let mut closed = listed_pull(421);
    closed["state"] = "closed".into();
    closed["closed_at"] = "2026-11-28T12:00:00Z".into();
    responder.reply(200, Value::from(vec![listed_pull(420), closed]).to_string());
    let summaries = client(&responder)
        .list_pulls_into(&token(), &BranchName("release/2.0".into()), 3)
        .await
        .unwrap();
    assert_eq!(
        summaries
            .iter()
            .map(|pull| (pull.number.clone(), pull.state))
            .collect::<Vec<_>>(),
        [
            (PrNumber(420), PullState::Open),
            (PrNumber(421), PullState::Closed)
        ]
    );
    let requests = responder.requests();
    assert_eq!(
        paths(&requests),
        vec![format!(
            "{PULLS_PATH}?state=all&base=release%2F2.0&sort=updated&direction=desc&per_page=100&page=1"
        )]
    );
    assert_gets_with_the_token(&requests);
}

#[tokio::test]
async fn a_listing_of_pulls_into_a_base_stops_after_max_pages() {
    let responder = Responder::start().await;
    responder.reply(200, pulls_page(1));
    let summaries = client(&responder)
        .list_pulls_into(&token(), &BranchName("master".into()), 1)
        .await
        .unwrap();
    assert_eq!(summaries.len(), 100);
    assert_eq!(responder.requests().len(), 1);
}

/// A check-run listing holding `runs`.
fn check_run_page(runs: Vec<Value>) -> String {
    serde_json::json!({ "total_count": runs.len(), "check_runs": runs }).to_string()
}

#[tokio::test]
async fn timed_check_runs_carry_their_app_and_completion_time() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        check_run_page(vec![
            serde_json::json!({
                "id": 1, "name": "gates", "status": "completed", "conclusion": "success",
                "completed_at": "2026-12-01T10:00:00Z",
                "app": { "id": 15368, "slug": "github-actions", "name": "GitHub Actions" },
            }),
            serde_json::json!({
                "id": 2, "name": "mintswarm/landing", "status": "in_progress",
                "conclusion": null, "completed_at": null,
                "app": { "id": 42, "slug": "acme-keeper" },
            }),
            serde_json::json!({
                "id": 3, "name": "orphan", "status": "completed", "conclusion": "neutral",
                "completed_at": "2026-12-02T00:00:00Z", "app": null,
            }),
        ]),
    );
    let sha = RevId(HEAD.into());
    let runs = client(&responder)
        .read_timed_check_runs(&token(), &sha)
        .await
        .unwrap();
    assert_eq!(
        runs,
        [
            TimedCheckRun {
                name: "gates".into(),
                app_id: Some(15368),
                app_slug: Some("github-actions".into()),
                completed_at: Some("2026-12-01T10:00:00Z".into()),
            },
            TimedCheckRun {
                name: "mintswarm/landing".into(),
                app_id: Some(42),
                app_slug: Some("acme-keeper".into()),
                completed_at: None,
            },
            TimedCheckRun {
                name: "orphan".into(),
                app_id: None,
                app_slug: None,
                completed_at: Some("2026-12-02T00:00:00Z".into()),
            },
        ]
    );
    let requests = responder.requests();
    assert_eq!(
        paths(&requests),
        [format!(
            "/repos/acme/widgets/commits/{HEAD}/check-runs?filter=all&per_page=100&page=1"
        )]
    );
    assert_gets_with_the_token(&requests);
}

#[tokio::test]
async fn a_timed_check_run_with_a_malformed_completion_time_is_unexpected() {
    for completed_at in [Value::from("2026-12-01 10:00:00"), Value::from(7)] {
        let responder = Responder::start().await;
        responder.reply(
            200,
            check_run_page(vec![serde_json::json!({
                "id": 1, "name": "gates", "completed_at": completed_at,
                "app": { "id": 15368, "slug": "github-actions" },
            })]),
        );
        let error = client(&responder)
            .read_timed_check_runs(&token(), &RevId(HEAD.into()))
            .await
            .unwrap_err();
        assert!(
            matches!(error, ReadError::Unexpected { .. }),
            "{completed_at}: {error:?}"
        );
    }
}

/// A full page of pull requests numbered from `first`.
fn pulls_page(first: u64) -> String {
    Value::from((first..first + 100).map(listed_pull).collect::<Vec<_>>()).to_string()
}

#[tokio::test]
async fn a_pull_listing_stops_after_max_pages_and_returns_what_it_read() {
    let responder = Responder::start().await;
    responder.reply(200, pulls_page(1));
    responder.reply(200, pulls_page(101));
    let summaries = client(&responder)
        .list_pulls(&token(), PullState::Closed, 2)
        .await
        .unwrap();
    assert_eq!(summaries.len(), 200);
    assert_eq!(summaries[199].number, PrNumber(200));
    assert_eq!(
        paths(&responder.requests()),
        vec![
            format!("{PULLS_PATH}?state=closed&sort=updated&direction=desc&per_page=100&page=1"),
            format!("{PULLS_PATH}?state=closed&sort=updated&direction=desc&per_page=100&page=2"),
        ]
    );
}

#[tokio::test]
async fn a_short_page_ends_a_pull_listing_before_max_pages() {
    let responder = Responder::start().await;
    responder.reply(200, Value::from(vec![listed_pull(1)]).to_string());
    let summaries = client(&responder)
        .list_pulls(&token(), PullState::Open, 5)
        .await
        .unwrap();
    assert_eq!(summaries.len(), 1);
    assert_eq!(responder.requests().len(), 1);
}

#[tokio::test]
async fn a_pull_listing_of_zero_pages_sends_nothing() {
    let responder = Responder::start().await;
    let summaries = client(&responder)
        .list_pulls(&token(), PullState::Open, 0)
        .await
        .unwrap();
    assert!(summaries.is_empty());
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn no_pull_summary_holds_a_title_body_or_login() {
    let text = format!("{:?}", pull_summary(listed_pull(411)).await);
    for marker in [
        "TITLE-MARKER",
        "BODY-MARKER",
        "author-login-marker",
        "assignee-login-marker",
    ] {
        assert!(!text.contains(marker), "{text} shows {marker}");
    }
}

#[tokio::test]
async fn a_diff_reads_each_files_patch() {
    let responder = Responder::start().await;
    let patch = "@@ -1,2 +1,3 @@\n fn gear() {\n+    turn();\n }";
    responder.reply(
        200,
        serde_json::json!({
            "status": "ahead",
            "files": [
                { "filename": "src/gear.rs", "status": "modified", "patch": patch },
                { "filename": "assets/gear.png", "status": "added" },
            ],
        })
        .to_string(),
    );
    let files = client(&responder)
        .read_diff(
            &token(),
            &BranchName("feature/gears".into()),
            &RevId(HEAD.into()),
        )
        .await
        .unwrap();
    assert_eq!(
        files,
        [
            FilePatch {
                path: "src/gear.rs".into(),
                patch: Some(patch.into()),
            },
            FilePatch {
                path: "assets/gear.png".into(),
                patch: None,
            },
        ]
    );
    let requests = responder.requests();
    assert_eq!(
        paths(&requests),
        [format!(
            "/repos/acme/widgets/compare/feature%2Fgears...{HEAD}"
        )]
    );
    assert_gets_with_the_token(&requests);
}

const COMMIT: &str = "89abcdef0123456789abcdef0123456789abcdef";

/// The comparison of `base` with [`COMMIT`] when GitHub answers `status` and `body`.
async fn comparison(status: u16, body: Value) -> (Result<Comparison, ReadError>, Vec<Request>) {
    let responder = Responder::start().await;
    responder.reply(status, body.to_string());
    let result = client(&responder)
        .compare(&token(), "feature/gears", &RevId(COMMIT.into()))
        .await;
    (result, responder.requests())
}

#[tokio::test]
async fn a_comparison_carries_each_status_and_its_ahead_by() {
    for (text, status, ahead_by) in [
        ("ahead", CompareStatus::Ahead, 3),
        ("behind", CompareStatus::Behind, 0),
        ("identical", CompareStatus::Identical, 0),
        ("diverged", CompareStatus::Diverged, 2),
    ] {
        let reply = serde_json::json!({
            "status": text,
            "ahead_by": ahead_by,
            "behind_by": 1,
            "commits": [],
            "files": [],
        });
        let (result, requests) = comparison(200, reply).await;
        assert_eq!(result, Ok(Comparison { status, ahead_by }), "{text}");
        assert_eq!(
            paths(&requests),
            [format!(
                "/repos/acme/widgets/compare/feature%2Fgears...{COMMIT}?per_page=1"
            )]
        );
        assert_gets_with_the_token(&requests);
    }
}

#[tokio::test]
async fn a_comparison_with_an_unknown_status_or_no_ahead_by_is_unexpected() {
    for reply in [
        serde_json::json!({ "status": "sideways", "ahead_by": 1 }),
        serde_json::json!({ "status": "ahead" }),
    ] {
        let (result, _) = comparison(200, reply).await;
        assert!(
            matches!(result, Err(ReadError::Unexpected { .. })),
            "{result:?}"
        );
    }
}

#[tokio::test]
async fn a_comparison_of_an_unknown_commit_is_not_found() {
    let (result, _) = comparison(404, serde_json::json!({ "message": "Not Found" })).await;
    assert!(
        matches!(result, Err(ReadError::NotFound { .. })),
        "{result:?}"
    );
}

#[tokio::test]
async fn a_comment_is_read_by_its_id_and_a_missing_one_is_none() {
    let responder = Responder::start().await;
    let comment = serde_json::json!({
        "id": 9001,
        "html_url": "https://github.com/acme/widgets/issues/7#issuecomment-9001",
        "user": { "login": "mintswarm-dev-keeper[bot]", "type": "Bot" },
        "body": "<!-- mintswarm: plan approved -->",
        "created_at": "2026-11-24T07:00:00Z",
        "updated_at": "2026-11-24T07:00:00Z",
    });
    responder.reply(200, comment.to_string());
    responder.reply(404, r#"{"message": "Not Found"}"#);
    let reads = client(&responder);
    let found = reads.read_issue_comment(&token(), 9001).await.unwrap();
    let found = found.expect("the comment");
    assert_eq!(found.id, 9001);
    assert_eq!(found.author, Login("mintswarm-dev-keeper[bot]".into()));
    assert!(found.author_is_bot);
    assert_eq!(found.created_at, "2026-11-24T07:00:00Z");
    assert_eq!(reads.read_issue_comment(&token(), 9002).await, Ok(None));
    let requests = responder.requests();
    assert_eq!(
        paths(&requests),
        [
            "/repos/acme/widgets/issues/comments/9001",
            "/repos/acme/widgets/issues/comments/9002",
        ]
    );
    assert_gets_with_the_token(&requests);
}
