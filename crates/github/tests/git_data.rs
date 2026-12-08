//! Reading a branch's ref and creating an orphan branch against a scripted local server: an
//! absent branch as `None`, the commit on the empty tree with no parents and its ref, an
//! ambiguous ref create answered by reading the ref back, refusals as error classes, names
//! checked before any request, and the token's permissions.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::sync::Arc;
use std::time::Duration;

use mintswarm_domain::ids::RevId;
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{
    Clock, ContentLimiter, EMPTY_TREE, GitDataError, GitDataWrites, Permissions, PullWriteError,
    ReadError, RetryPolicy, Token,
};
use serde_json::Value;
use support::{Request, Responder};

const TOKEN: &str = "ghs_g1tD4taT0kenV4lue";
const COMMIT: &str = "5555555555555555555555555555555555555555";
const OTHER: &str = "6666666666666666666666666666666666666666";
const BRANCH: &str = "mintswarm-memories";
const NOT_FOUND: &str = r#"{"message":"Not Found","status":"404"}"#;
const REF_EXISTS: &str = r#"{"message":"Reference already exists","status":"422"}"#;
const REFUSED: &str = include_str!("fixtures/writes/refused.json");

fn token() -> Token {
    Token::new(TOKEN.to_owned(), 0)
}

fn client(responder: &Responder) -> GitDataWrites {
    let limiter = Arc::new(ContentLimiter::new(Clock::system()));
    GitDataWrites::new(&responder.base, "acme", "widgets", limiter)
        .unwrap()
        .with_retry(RetryPolicy {
            attempts: 2,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
            ..RetryPolicy::default()
        })
}

fn branch(name: &str) -> BranchName {
    BranchName(name.to_owned())
}

/// GitHub's reply to a ref read or create, pointing `name` at `sha`.
fn ref_reply(name: &str, sha: &str) -> String {
    serde_json::json!({
        "ref": format!("refs/heads/{name}"),
        "node_id": "REF_kwDOAAAB9bFyZWZzL2hlYWRz",
        "url": format!("https://api.github.com/repos/acme/widgets/git/refs/heads/{name}"),
        "object": {
            "type": "commit",
            "sha": sha,
            "url": format!("https://api.github.com/repos/acme/widgets/git/commits/{sha}"),
        },
    })
    .to_string()
}

/// GitHub's reply to a commit create: a root commit on the empty tree.
fn commit_reply() -> String {
    serde_json::json!({
        "sha": COMMIT,
        "node_id": "C_kwDOAAAB9doAKDU1NTU",
        "url": format!("https://api.github.com/repos/acme/widgets/git/commits/{COMMIT}"),
        "author": { "name": "bee", "email": "bee@example.com", "date": "2026-12-08T10:00:00Z" },
        "committer": { "name": "bee", "email": "bee@example.com", "date": "2026-12-08T10:00:00Z" },
        "message": "Start the memory store",
        "tree": {
            "url": format!("https://api.github.com/repos/acme/widgets/git/trees/{EMPTY_TREE}"),
            "sha": EMPTY_TREE,
        },
        "parents": [],
        "verification": { "verified": false, "reason": "unsigned", "signature": null, "payload": null },
    })
    .to_string()
}

fn body(request: &Request) -> Value {
    serde_json::from_str(&request.body).unwrap()
}

fn count(requests: &[Request], method: &str) -> usize {
    requests.iter().filter(|r| r.method == method).count()
}

#[test]
fn git_data_permissions_are_writing_contents() {
    assert_eq!(
        GitDataWrites::permissions(),
        Permissions::write(["contents"]).and(Permissions::read(["metadata"]))
    );
}

#[tokio::test]
async fn reads_a_missing_branch_as_absent_and_an_existing_one_as_its_sha() {
    let responder = Responder::start().await;
    responder.reply(404, NOT_FOUND);
    responder.reply(200, ref_reply("master", COMMIT));
    let reads = client(&responder);
    let missing = reads.read_branch(&token(), &branch(BRANCH)).await;
    assert_eq!(missing, Ok(None));
    let present = reads.read_branch(&token(), &branch("master")).await;
    assert_eq!(present, Ok(Some(RevId(COMMIT.to_owned()))));
    let requests = responder.requests();
    assert_eq!(requests[0].method, "GET");
    assert_eq!(
        requests[0].path,
        "/repos/acme/widgets/git/ref/heads/mintswarm-memories"
    );
    assert_eq!(requests[1].path, "/repos/acme/widgets/git/ref/heads/master");
}

#[tokio::test]
async fn a_slash_in_a_branch_name_stays_in_the_path() {
    let responder = Responder::start().await;
    responder.reply(200, ref_reply("mintswarm-memory-change/x", COMMIT));
    let read = client(&responder)
        .read_branch(&token(), &branch("mintswarm-memory-change/x"))
        .await;
    assert_eq!(read, Ok(Some(RevId(COMMIT.to_owned()))));
    assert_eq!(
        responder.requests()[0].path,
        "/repos/acme/widgets/git/ref/heads/mintswarm-memory-change/x"
    );
}

#[tokio::test]
async fn a_ref_that_is_not_a_commit_or_another_status_is_an_error() {
    let responder = Responder::start().await;
    let tag = serde_json::json!({
        "ref": "refs/heads/odd",
        "object": { "type": "tag", "sha": COMMIT },
    });
    responder.reply(200, tag.to_string());
    responder.reply(
        409,
        r#"{"message":"Git Repository is empty.","status":"409"}"#,
    );
    let reads = client(&responder);
    let odd = reads.read_branch(&token(), &branch("odd")).await;
    assert!(
        matches!(odd, Err(GitDataError::Read(ReadError::Unexpected { .. }))),
        "{odd:?}"
    );
    let empty = reads.read_branch(&token(), &branch(BRANCH)).await;
    assert!(
        matches!(
            empty,
            Err(GitDataError::Read(ReadError::Status { status: 409, .. }))
        ),
        "{empty:?}"
    );
}

#[tokio::test]
async fn creates_an_orphan_branch_on_the_empty_tree() {
    let responder = Responder::start().await;
    responder.reply(201, commit_reply());
    responder.reply(201, ref_reply(BRANCH, COMMIT));
    let created = client(&responder)
        .create_orphan_branch(&token(), &branch(BRANCH), "Start the memory store")
        .await;
    assert_eq!(created, Ok(RevId(COMMIT.to_owned())));
    let requests = responder.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].method, "POST");
    assert_eq!(requests[0].path, "/repos/acme/widgets/git/commits");
    let commit = body(&requests[0]);
    assert_eq!(commit["parents"], serde_json::json!([]));
    assert_eq!(commit["tree"], EMPTY_TREE);
    assert_eq!(commit["message"], "Start the memory store");
    assert_eq!(requests[1].method, "POST");
    assert_eq!(requests[1].path, "/repos/acme/widgets/git/refs");
    let new_ref = body(&requests[1]);
    assert_eq!(new_ref["ref"], "refs/heads/mintswarm-memories");
    assert_eq!(new_ref["sha"], COMMIT);
}

#[tokio::test]
async fn an_ambiguous_ref_create_is_found_by_reading_the_ref_back() {
    let responder = Responder::start().await;
    responder.reply(201, commit_reply());
    responder.drop_connection();
    responder.reply(200, ref_reply(BRANCH, COMMIT));
    let created = client(&responder)
        .create_orphan_branch(&token(), &branch(BRANCH), "Start the memory store")
        .await;
    assert_eq!(created, Ok(RevId(COMMIT.to_owned())));
    let requests = responder.requests();
    assert_eq!(count(&requests, "POST"), 2);
    assert_eq!(requests[2].method, "GET");
    assert_eq!(
        requests[2].path,
        "/repos/acme/widgets/git/ref/heads/mintswarm-memories"
    );
}

#[tokio::test]
async fn a_ref_on_another_commit_is_not_taken_for_the_create() {
    let responder = Responder::start().await;
    responder.reply(201, commit_reply());
    responder.drop_connection();
    responder.reply(200, ref_reply(BRANCH, OTHER));
    responder.reply(422, REF_EXISTS);
    let created = client(&responder)
        .create_orphan_branch(&token(), &branch(BRANCH), "Start the memory store")
        .await;
    assert!(
        matches!(
            created,
            Err(GitDataError::Write(PullWriteError::Unprocessable { .. }))
        ),
        "{created:?}"
    );
    assert_eq!(count(&responder.requests(), "POST"), 3);
}

#[tokio::test]
async fn a_refused_ref_create_is_an_error_class() {
    let responder = Responder::start().await;
    responder.reply(201, commit_reply());
    responder.reply(422, REF_EXISTS);
    let created = client(&responder)
        .create_orphan_branch(&token(), &branch(BRANCH), "Start the memory store")
        .await;
    assert!(
        matches!(
            created,
            Err(GitDataError::Write(PullWriteError::Unprocessable { .. }))
        ),
        "{created:?}"
    );
    let responder = Responder::start().await;
    responder.reply(403, REFUSED);
    let refused = client(&responder)
        .create_orphan_branch(&token(), &branch(BRANCH), "Start the memory store")
        .await;
    assert!(
        matches!(
            refused,
            Err(GitDataError::Write(PullWriteError::Refused { .. }))
        ),
        "{refused:?}"
    );
}

#[tokio::test]
async fn an_invalid_branch_sends_nothing() {
    let responder = Responder::start().await;
    let calls = client(&responder);
    let read = calls.read_branch(&token(), &branch("bad..name")).await;
    assert_eq!(read, Err(GitDataError::InvalidBranch));
    let created = calls
        .create_orphan_branch(&token(), &branch("-leading"), "message")
        .await;
    assert_eq!(created, Err(GitDataError::InvalidBranch));
    assert!(responder.requests().is_empty());
}
