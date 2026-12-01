//! The board's webhook route against a scripted GitHub: signed deliveries are answered `202` at
//! once and re-read in the refresh they ask for; anything else changes nothing. Also the
//! configuration's secrets, which never reach the logs or the binary's output.
#![cfg(test)]

mod support;

use std::process::Command;

use axum::http::StatusCode;
use serde_json::{Value, json};

use support::{
    Board, Capture, Issue, NOW, Pull, World, comment_delivery, dependency_delivery,
    issues_delivery, item, kinds_of, private_key, pull_delivery, review_delivery, sign,
    sub_issues_delivery, time,
};

const SECRET: &str = "MARKER-webhook-s3cret";

#[tokio::test]
async fn signed_delivery_updates_view_and_appends_event() {
    let mut world = World::with(vec![Issue::new(1).state("queued")], Vec::new());
    let board = Board::ready(&world, Some(SECRET)).await;
    world.issue(1).state = Some("planning".into());
    board.github.set_world(&world);
    board.clock.set(NOW + 30);

    let (status, body) = board.deliver("issues", &issues_delivery("edited", 1)).await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert!(body.is_empty());
    board.running.handle.settled().await;

    let view = board.view().await;
    assert_eq!(item(&view, 1)["state"], "planning");
    assert_eq!(
        view["events"],
        json!([{"id": format!("{NOW}-1"), "at": time(NOW + 30), "item": 1,
                "kind": "state_changed", "from": "queued", "to": "planning"}])
    );
}

#[tokio::test]
async fn bad_or_missing_signature_is_401_and_changes_nothing() {
    let mut world = World::with(vec![Issue::new(1).state("queued")], Vec::new());
    let board = Board::ready(&world, Some(SECRET)).await;
    let before = board.get("/api/board").await.2;
    let sent = board.github.requests().len();
    world.issue(1).state = Some("planning".into());
    board.github.set_world(&world);

    let body = issues_delivery("edited", 1).to_string().into_bytes();
    let wrong = sign("another secret", &body);
    for signature in [None, Some(wrong.as_str()), Some("sha256=zz")] {
        let (status, reply) = board.post_webhook("issues", signature, body.clone()).await;
        assert_eq!(status, StatusCode::UNAUTHORIZED);
        assert!(reply.is_empty());
    }
    board.running.handle.settled().await;
    assert_eq!(board.github.requests().len(), sent);
    assert_eq!(board.get("/api/board").await.2, before);
}

#[tokio::test]
async fn review_delivery_adds_a_round() {
    let mut world = World::with(
        vec![Issue::new(1).state("in review")],
        vec![Pull::new(10, "mintswarm/1-x").reviews(&["COMMENTED", "CHANGES_REQUESTED"])],
    );
    let board = Board::ready(&world, Some(SECRET)).await;
    assert_eq!(item(&board.view().await, 1)["pr"]["review_rounds"], 2);

    world.pull(10).reviews.push("APPROVED".into());
    board.github.set_world(&world);
    let status = board
        .deliver_settled("pull_request_review", &review_delivery(10))
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);

    let view = board.view().await;
    assert_eq!(item(&view, 1)["pr"]["review_rounds"], 3);
    let events = view["events"].as_array().unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["kind"], "review_round");
    assert_eq!(events[0]["round"], 3);
    assert_eq!(events[0]["outcome"], "approved");
}

#[tokio::test]
async fn closing_a_blocker_alone_updates_blocked_by() {
    let mut blocked = Issue::new(1).state("blocked");
    blocked.blockers = vec![2];
    let mut world = World::with(vec![blocked, Issue::new(2).unlabelled()], Vec::new());
    let board = Board::ready(&world, Some(SECRET)).await;
    assert_eq!(item(&board.view().await, 1)["blocked_by"], json!([2]));

    *world.issue(2) = Issue::new(2).unlabelled().closed(NOW + 5);
    board.github.set_world(&world);
    board.clock.set(NOW + 10);
    let sent = board.github.requests().len();
    board
        .deliver_settled("issues", &issues_delivery("closed", 2))
        .await;

    let view = board.view().await;
    assert_eq!(item(&view, 1)["blocked_by"], json!([]));
    assert_eq!(kinds_of(&view), [("unblocked".to_owned(), 1)]);
    let after = board.github.requests_since(sent);
    assert!(!after.is_empty());
    assert!(
        after
            .iter()
            .all(|request| !request.path.starts_with("/repos/octo/board/issues/1/")),
        "{after:?}"
    );
}

#[tokio::test]
async fn sub_issues_delivery_changes_parent() {
    let mut world = World::with(vec![Issue::new(1), Issue::new(3)], Vec::new());
    let board = Board::ready(&world, Some(SECRET)).await;
    assert_eq!(item(&board.view().await, 1)["parent"], Value::Null);

    world.issue(1).parent = Some(3);
    board.github.set_world(&world);
    board
        .deliver_settled("sub_issues", &sub_issues_delivery(3, 1))
        .await;
    assert_eq!(item(&board.view().await, 1)["parent"], 3);
}

#[tokio::test]
async fn each_delivery_kind_rereads_what_it_names() {
    let world = World::with(
        vec![Issue::new(1), Issue::new(2), Issue::new(4), Issue::new(5)],
        vec![Pull::new(10, "feat/4-x"), Pull::new(11, "feat/5-y")],
    );
    let board = Board::ready(&world, Some(SECRET)).await;
    let cases: [(&str, Value, &[&str]); 6] = [
        (
            "issues",
            issues_delivery("edited", 1),
            &["/repos/octo/board/issues/1/issue-field-values"],
        ),
        (
            "issue_comment",
            comment_delivery(2),
            &["/repos/octo/board/issues/2/issue-field-values"],
        ),
        (
            "pull_request",
            pull_delivery("synchronize", 10),
            &["/repos/octo/board/pulls/10/reviews"],
        ),
        (
            "pull_request_review",
            review_delivery(11),
            &["/repos/octo/board/pulls/11/reviews"],
        ),
        (
            "sub_issues",
            sub_issues_delivery(4, 5),
            &[
                "/repos/octo/board/issues/1/parent",
                "/repos/octo/board/issues/2/parent",
                "/repos/octo/board/issues/4/parent",
                "/repos/octo/board/issues/5/parent",
            ],
        ),
        (
            "issue_dependencies",
            dependency_delivery(5, 4),
            &[
                "/repos/octo/board/issues/5/issue-field-values",
                "/repos/octo/board/issues/4/issue-field-values",
            ],
        ),
    ];
    for (event, body, paths) in cases {
        let sent = board.github.requests().len();
        let (status, _) = board.deliver(event, &body).await;
        assert_eq!(status, StatusCode::ACCEPTED, "{event}");
        board.running.handle.settled().await;
        let after = board.github.requests_since(sent);
        for path in paths {
            assert!(
                after.iter().any(|request| request.path == *path),
                "{event}: no {path} in {after:?}"
            );
        }
    }
}

#[tokio::test]
async fn webhook_route_404_without_secret_and_202_with() {
    let world = World::with(vec![Issue::new(1)], Vec::new());
    let without = Board::ready(&world, None).await;
    let body = issues_delivery("edited", 1).to_string().into_bytes();
    let signature = sign(SECRET, &body);
    let (status, _) = without
        .post_webhook("issues", Some(&signature), body.clone())
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);

    let with = Board::ready(&world, Some(SECRET)).await;
    let status = with
        .deliver_settled("issues", &issues_delivery("edited", 1))
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    let sent = with.github.requests().len();
    let (status, reply) = with
        .deliver("push", &json!({"ref": "refs/heads/master"}))
        .await;
    assert_eq!(status, StatusCode::ACCEPTED);
    assert!(reply.is_empty());
    with.running.handle.settled().await;
    assert!(with.github.requests_since(sent).is_empty());
}

#[tokio::test]
async fn no_secret_in_logs() {
    let capture = Capture::default();
    let _guard = tracing::subscriber::set_default(capture.clone());
    let world = World::with(vec![Issue::new(1)], Vec::new());
    let github = support::GitHub::start(&world).await;
    github.set_route(
        "POST /app/installations/77/access_tokens",
        403,
        json!({"message": "refused"}),
    );
    let clock = support::TestClock::new(NOW);
    let running =
        mintswarm_board::start(support::config(Some(SECRET)), &github.base, clock.clock())
            .expect("the board starts");
    let board = Board {
        github,
        clock,
        running,
        secret: Some(SECRET.into()),
    };
    board.running.handle.settled().await;
    assert_eq!(
        board.get("/healthz").await.0,
        StatusCode::SERVICE_UNAVAILABLE
    );
    let (status, _) = board
        .post_webhook("issues", Some("sha256=00"), b"{}".to_vec())
        .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED);

    let lines = capture.lines();
    assert!(
        lines
            .iter()
            .any(|line| line.contains("class=\"token\"") || line.contains("class=token")),
        "{lines:#?}"
    );
    let pem = String::from_utf8(private_key().to_vec()).unwrap();
    let key_lines = pem
        .lines()
        .filter(|line| !line.starts_with("-----"))
        .collect::<Vec<_>>();
    for line in &lines {
        assert!(!line.contains(SECRET), "{line}");
        assert!(!line.contains("PRIVATE KEY"), "{line}");
        assert!(!line.contains("ghs_"), "{line}");
        for key_line in &key_lines {
            assert!(!line.contains(key_line), "{line}");
        }
    }
}

#[test]
fn binary_keeps_secrets_out_of_output() {
    let output = Command::new(env!("CARGO_BIN_EXE_mintswarm-board"))
        .env_clear()
        .env("BOARD_REPO", "octo/board")
        .env("BOARD_APP_ID", "1")
        .env("BOARD_APP_KEY", "MARKER-app-key")
        .env("BOARD_WEBHOOK_SECRET", SECRET)
        .env("BOARD_POLL_SECS", "MARKER-poll")
        .output()
        .expect("the binary runs");
    assert_eq!(output.status.code(), Some(2));
    let text = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(text.contains("mintswarm-board: BOARD_POLL_SECS"), "{text}");
    assert!(!text.contains("MARKER"), "{text}");

    let output = Command::new(env!("CARGO_BIN_EXE_mintswarm-board"))
        .env_clear()
        .arg("--key=MARKER")
        .output()
        .expect("the binary runs");
    assert_eq!(output.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("MARKER"));
}
