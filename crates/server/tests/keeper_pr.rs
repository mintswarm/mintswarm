//! The keeper's pull request subcommands against a scripted GitHub: `label add` re-adds a label
//! another sender added last and leaves one the keeper added last, `label remove` of an absent
//! label sends no removal, `check-run` writes nothing on an equal run and refuses a summary with
//! a foreign marker or one too long before any request, and `pr snapshot` prints a PR snapshot
//! whose `pull_request` reads as the `pull_request` shape.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::time::Duration;

use mintswarm_core::mint::MintSource;
use mintswarm_domain::cla::PrSnapshot;
use mintswarm_domain::data_kinds::PullRequestData;
use mintswarm_github::test_fixtures::cla;
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_github::{CheckRunState, MAX_SUMMARY_CHARS, RetryPolicy};
use mintswarm_server::{check_run, label, pr};
use serde_json::json;
use support::{Home, KEEPER_SLUG, script_mint};

const KEEPER_TOKEN: &str = "ghs_KeeperMintedT0ken0123456789abcdef";
const REPO: &str = "acme/widgets";
const LABEL: &str = "cla: signed";
const LABELS_PATH: &str = "/repos/acme/widgets/issues/7/labels";
const HEAD: &str = "3333333333333333333333333333333333333333";

fn keeper_login() -> String {
    format!("{KEEPER_SLUG}[bot]")
}

fn source(server: &Responder, home: &Home) -> MintSource {
    MintSource {
        api_base: server.base.clone(),
        retry: RetryPolicy {
            attempts: 1,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
            ..RetryPolicy::default()
        },
        tools: home.tools.clone(),
    }
}

/// A label list holding `names`.
fn labels(names: &[&str]) -> String {
    let items: Vec<_> = names.iter().map(|name| json!({ "name": name })).collect();
    serde_json::Value::Array(items).to_string()
}

/// A timeline whose one entry is `actor` adding [`LABEL`].
fn labeled_by(actor: &str) -> String {
    json!([{
        "id": 9001,
        "event": "labeled",
        "actor": { "login": actor },
        "performed_via_github_app": null,
        "label": { "name": LABEL },
        "created_at": "2026-12-01T10:00:00Z",
    }])
    .to_string()
}

/// Runs `label add` or `label remove` of [`LABEL`] on item 7: its exit code and stderr.
async fn run_label(home: &Home, server: &Responder, action: label::Action) -> (u8, String) {
    let request = label::Request {
        repo: REPO.to_owned(),
        item: 7,
        label: LABEL.to_owned(),
    };
    let mut stderr = Vec::new();
    let code = label::run(
        action,
        &request,
        &source(server, home),
        |_| None,
        home.key_env(),
        &mut stderr,
    )
    .await;
    (code, String::from_utf8(stderr).unwrap())
}

/// The label writes GitHub saw: POSTs and DELETEs on the item's labels.
fn label_writes(requests: &[Request]) -> Vec<(String, String)> {
    requests
        .iter()
        .filter(|request| {
            (request.method == "POST" || request.method == "DELETE")
                && request.path.starts_with(LABELS_PATH)
        })
        .map(|request| (request.method.clone(), request.path.clone()))
        .collect()
}

#[tokio::test]
async fn a_label_another_sender_added_last_is_removed_and_added_again() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    script_mint(&server, KEEPER_TOKEN);
    server.reply(200, labels(&[LABEL]));
    server.reply(200, labeled_by("ada"));
    server.reply(200, labels(&[]));
    server.reply(200, labels(&[LABEL]));
    let (code, stderr) = run_label(&home, &server, label::Action::Add).await;
    assert_eq!(code, 0, "stderr {stderr:?}");
    assert_eq!(
        label_writes(&server.requests()),
        [
            (
                "DELETE".to_owned(),
                format!("{LABELS_PATH}/cla%3A%20signed")
            ),
            ("POST".to_owned(), LABELS_PATH.to_owned()),
        ]
    );
}

#[tokio::test]
async fn a_label_the_keeper_added_last_writes_nothing() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    script_mint(&server, KEEPER_TOKEN);
    server.reply(200, labels(&[LABEL]));
    server.reply(200, labeled_by(&keeper_login()));
    let (code, stderr) = run_label(&home, &server, label::Action::Add).await;
    assert_eq!(code, 0, "stderr {stderr:?}");
    assert!(label_writes(&server.requests()).is_empty());
}

#[tokio::test]
async fn removing_an_absent_label_writes_nothing() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    script_mint(&server, KEEPER_TOKEN);
    server.reply(200, labels(&["bug"]));
    let (code, stderr) = run_label(&home, &server, label::Action::Remove).await;
    assert_eq!(code, 0, "stderr {stderr:?}");
    assert!(label_writes(&server.requests()).is_empty());
}

/// Runs `check-run` named `cla` on PR 7 with `summary`: its exit code and stderr.
async fn run_check_run(home: &Home, server: &Responder, summary: &str) -> (u8, String) {
    let summary_file = home.path().join("summary.md");
    std::fs::write(&summary_file, summary).unwrap();
    let request = check_run::Request {
        repo: REPO.to_owned(),
        pr: 7,
        name: "cla".to_owned(),
        state: CheckRunState::Success,
        summary_file,
    };
    let mut stderr = Vec::new();
    let code = check_run::run(
        &request,
        &source(server, home),
        |_| None,
        home.key_env(),
        &mut stderr,
    )
    .await;
    (code, String::from_utf8(stderr).unwrap())
}

#[tokio::test]
async fn an_equal_check_run_writes_nothing() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    let summary = "Every signer has signed.\n";
    script_mint(&server, KEEPER_TOKEN);
    server.reply(
        200,
        json!({
            "number": 7, "html_url": "https://github.com/acme/widgets/pull/7",
            "title": "feat(widgets): add the gear", "state": "open",
            "head": { "ref": "gear", "sha": HEAD, "repo": { "full_name": "ada/widgets" } },
            "base": { "ref": "master" },
            "labels": [], "merged": false, "changed_files": 2,
        })
        .to_string(),
    );
    server.reply(
        200,
        json!({ "total_count": 1, "check_runs": [{
            "id": 5001, "head_sha": HEAD, "status": "completed", "conclusion": "success",
            "output": { "title": "Passed", "summary": summary },
        }]})
        .to_string(),
    );
    let (code, stderr) = run_check_run(&home, &server, summary).await;
    assert_eq!(code, 0, "stderr {stderr:?}");
    let requests = server.requests();
    assert!(
        requests
            .iter()
            .filter(|request| request.path.contains("check-runs"))
            .all(|request| request.method == "GET"),
        "{requests:?}"
    );
    assert!(
        requests
            .iter()
            .any(|request| request.path.starts_with(&format!(
                "/repos/acme/widgets/commits/{HEAD}/check-runs?check_name=cla"
            ))),
        "{requests:?}"
    );
}

#[tokio::test]
async fn a_summary_with_a_foreign_marker_or_too_long_is_refused_before_any_request() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    for summary in [
        "Signed.\n  <!-- mintswarm: steer -->\n".to_owned(),
        "x".repeat(MAX_SUMMARY_CHARS + 1),
    ] {
        let (code, stderr) = run_check_run(&home, &server, &summary).await;
        assert_eq!(code, check_run::REFUSED, "stderr {stderr:?}");
        assert!(
            stderr.starts_with("mintswarm-server check-run: ") && stderr.matches('\n').count() == 1,
            "{stderr:?}"
        );
        assert!(server.requests().is_empty(), "{:?}", server.requests());
    }
}

#[tokio::test]
async fn the_snapshot_reads_as_the_pr_snapshot_type() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    script_mint(&server, KEEPER_TOKEN);
    server.reply(
        200,
        json!({
            "number": 7, "html_url": "https://github.com/acme/widgets/pull/7",
            "title": "feat(widgets): add the gear", "state": "open", "body": "The gear.",
            "user": { "login": "ada", "id": 2001, "type": "User" },
            "head": { "ref": "gear", "sha": HEAD, "repo": { "full_name": "ada/widgets" } },
            "base": { "ref": "master", "repo": { "full_name": "acme/widgets" } },
            "labels": [],
        })
        .to_string(),
    );
    server.reply(
        200,
        json!({ "data": { "repository": { "pullRequest": { "lastEditedAt": null } } } })
            .to_string(),
    );
    server.reply(200, cla::PULL_COMMITS);
    server.reply(200, cla::PULL_COMMITS_PULL);
    server.reply(200, cla::PULL_BODY_EDITS_2);
    server.reply(
        200,
        json!([{
            "id": 501, "node_id": "IC_kwDOExample1",
            "html_url": "https://github.com/acme/widgets/pull/7#issuecomment-501",
            "user": { "login": "ada", "id": 2001, "type": "User" },
            "body": "I have read the CLA and I sign it.",
            "created_at": "2026-12-02T09:00:00Z",
        }])
        .to_string(),
    );
    server.reply(200, cla::COMMENT_EDITS);
    server.reply(200, cla::TIMELINE);
    let request = pr::Request {
        repo: REPO.to_owned(),
        pr: 7,
    };
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let code = pr::run(
        &request,
        &source(&server, &home),
        |_| None,
        home.key_env(),
        &mut stdout,
        &mut stderr,
    )
    .await;
    let stderr = String::from_utf8(stderr).unwrap();
    assert_eq!(code, 0, "stderr {stderr:?}");
    let stdout = String::from_utf8(stdout).unwrap();
    assert!(stdout.ends_with('\n'));
    let snapshot: PrSnapshot = serde_json::from_str(&stdout).unwrap();
    assert_eq!(snapshot.commits.len(), 3);
    assert_eq!(snapshot.comments.len(), 1);
    let value: serde_json::Value = serde_json::from_str(&stdout).unwrap();
    let pull: PullRequestData = serde_json::from_value(value["pull_request"].clone()).unwrap();
    assert_eq!(pull.head.sha, HEAD);
    assert_eq!(pull, snapshot.pull_request);
}
