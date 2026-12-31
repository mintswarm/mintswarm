//! GitHub as a changes bundle's object source, against a scripted local server: a commit's tree
//! id from `git/commits`, and a tree's raw bytes rebuilt from `git/trees` entries, checked
//! against a tree `git mktree` builds. The fake GitHub serves the same reads from its bare
//! repository.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::io::Write as _;
use std::path::Path;
use std::process::{Command, Stdio};

use std::collections::BTreeMap;

use mintswarm_domain::bundle::{ObjectId, ObjectSource};
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::tracker::{IssueType, Login};
use mintswarm_github::test_fixtures::fake_github::{FakeApp, FakeGitHub, FakeInstallation};
use mintswarm_github::{
    Clock, GitHubReads, GitHubRepoReads, Kinds, RetryPolicy, Sources, Token, TokenClient,
};
use serde_json::{Value, json};
use support::{Fakes, Home, Responder, key_pair};

const TOKEN: &str = "ghs_0bj3ctT0kenV4lue";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const TREE: &str = "89abcdef0123456789abcdef0123456789abcdef";
const NOT_FOUND: &str = r#"{"message":"Not Found","status":"404"}"#;
const UNPROCESSABLE: &str = r#"{"message":"Validation Failed","status":"422"}"#;

/// The entries of the tree the tests rebuild: mode as GitHub writes it, type, id and name.
const ENTRIES: [(&str, &str, &str, &str); 5] = [
    (
        "100644",
        "blob",
        "1111111111111111111111111111111111111111",
        "README.md",
    ),
    (
        "100755",
        "blob",
        "2222222222222222222222222222222222222222",
        "run.sh",
    ),
    (
        "120000",
        "blob",
        "3333333333333333333333333333333333333333",
        "link",
    ),
    (
        "160000",
        "commit",
        "4444444444444444444444444444444444444444",
        "vendor",
    ),
    (
        "040000",
        "tree",
        "5555555555555555555555555555555555555555",
        "run",
    ),
];

fn token() -> Token {
    Token::new(TOKEN.to_owned(), 0)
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

fn id(hex: &str) -> ObjectId {
    ObjectId::from_hex(hex).unwrap()
}

fn git(dir: &Path, args: &[&str], input: &[u8]) -> Vec<u8> {
    let mut child = Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("HOME", dir)
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.take().unwrap().write_all(input).unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(output.status.success(), "git {args:?}");
    output.stdout
}

/// The tree of [`ENTRIES`], built by `git mktree --missing`: its id and its raw bytes.
fn mktree() -> (ObjectId, Vec<u8>) {
    let dir = support::temp_dir();
    git(dir.path(), &["init", "-q", "--bare"], b"");
    let listing: String = ENTRIES
        .iter()
        .map(|(mode, kind, sha, name)| format!("{mode} {kind} {sha}\t{name}\n"))
        .collect();
    let out = git(dir.path(), &["mktree", "--missing"], listing.as_bytes());
    let hex = String::from_utf8(out).unwrap();
    let hex = hex.trim();
    let raw = git(dir.path(), &["cat-file", "tree", hex], b"");
    (id(hex), raw)
}

/// GitHub's `git/trees/{sha}` answer for `entries`, without recursion.
fn trees_reply(sha: &str, entries: &[(&str, &str, &str, &str)], truncated: bool) -> String {
    let tree: Vec<Value> = entries
        .iter()
        .map(|(mode, kind, sha, name)| {
            json!({
                "path": name,
                "mode": mode,
                "type": kind,
                "sha": sha,
                "url": format!("https://api.github.com/repos/acme/widgets/git/blobs/{sha}"),
            })
        })
        .collect();
    json!({
        "sha": sha,
        "url": format!("https://api.github.com/repos/acme/widgets/git/trees/{sha}"),
        "tree": tree,
        "truncated": truncated,
    })
    .to_string()
}

/// GitHub's `git/commits/{sha}` answer: a commit on [`TREE`].
fn commit_reply() -> String {
    json!({
        "sha": COMMIT,
        "node_id": "C_kwDOAAAB9doAKDU1NTU",
        "url": format!("https://api.github.com/repos/acme/widgets/git/commits/{COMMIT}"),
        "author": { "name": "bee", "email": "bee@example.com", "date": "2026-12-08T10:00:00Z" },
        "committer": { "name": "bee", "email": "bee@example.com", "date": "2026-12-08T10:00:00Z" },
        "message": "Change the workflow",
        "tree": {
            "url": format!("https://api.github.com/repos/acme/widgets/git/trees/{TREE}"),
            "sha": TREE,
        },
        "parents": [],
        "verification": { "verified": false, "reason": "unsigned", "signature": null, "payload": null },
    })
    .to_string()
}

#[tokio::test]
async fn a_commit_gives_its_tree_id() {
    let responder = Responder::start().await;
    responder.reply(200, commit_reply());
    let reads = client(&responder);
    let token = token();
    let source = reads.repo_reads(&token);
    assert_eq!(source.commit_tree(&id(COMMIT)).await, Ok(Some(id(TREE))));
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(
        requests[0].path,
        format!("/repos/acme/widgets/git/commits/{COMMIT}")
    );
    assert_eq!(
        requests[0].header("authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );
}

#[tokio::test]
async fn a_tree_is_rebuilt_from_its_entries() {
    let (tree, raw) = mktree();
    let mut entries = ENTRIES;
    entries.reverse();
    let responder = Responder::start().await;
    responder.reply(200, trees_reply(&tree.to_string(), &entries, false));
    let reads = client(&responder);
    let token = token();
    let source = reads.repo_reads(&token);
    assert_eq!(source.tree(&tree).await, Ok(Some(raw)));
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(
        requests[0].path,
        format!("/repos/acme/widgets/git/trees/{tree}")
    );
    assert_eq!(
        requests[0].header("authorization"),
        Some(format!("Bearer {TOKEN}").as_str())
    );
}

#[tokio::test]
async fn a_rebuilt_tree_must_hash_to_its_id() {
    let (tree, _) = mktree();
    let mut changed_sha = ENTRIES;
    changed_sha[0].2 = "6666666666666666666666666666666666666666";
    let mut changed_mode = ENTRIES;
    changed_mode[0].0 = "100755";
    let cases = [
        (
            trees_reply(&tree.to_string(), &changed_sha, false),
            RepoReadError::Unexpected,
        ),
        (
            trees_reply(&tree.to_string(), &changed_mode, false),
            RepoReadError::Unexpected,
        ),
        (
            trees_reply(&tree.to_string(), &ENTRIES, true),
            RepoReadError::TooLarge,
        ),
    ];
    for (reply, expected) in cases {
        let responder = Responder::start().await;
        responder.reply(200, reply);
        let reads = client(&responder);
        let token = token();
        assert_eq!(reads.repo_reads(&token).tree(&tree).await, Err(expected));
    }
}

#[tokio::test]
async fn a_missing_object_reads_as_none() {
    for (status, body) in [(404, NOT_FOUND), (422, UNPROCESSABLE)] {
        let responder = Responder::start().await;
        responder.reply(status, body);
        responder.reply(status, body);
        let reads = client(&responder);
        let token = token();
        let source = reads.repo_reads(&token);
        assert_eq!(source.commit_tree(&id(COMMIT)).await, Ok(None), "{status}");
        assert_eq!(source.tree(&id(TREE)).await, Ok(None), "{status}");
    }
}

#[tokio::test]
async fn other_failures_are_errors() {
    let responder = Responder::start().await;
    responder.reply(401, r#"{"message":"Bad credentials"}"#);
    responder.reply(200, r#"{"tree":{}}"#);
    let reads = client(&responder);
    let token = token();
    let source = reads.repo_reads(&token);
    assert_eq!(
        source.tree(&id(TREE)).await,
        Err(RepoReadError::Inaccessible)
    );
    assert_eq!(
        source.commit_tree(&id(COMMIT)).await,
        Err(RepoReadError::Unexpected)
    );
}

#[tokio::test]
async fn the_fake_serves_a_commits_tree_and_a_tree_that_hash_to_their_ids() {
    const CLIENT_ID: &str = "Iv23liBundleObjects";
    const SERVICE: &str = "mintswarm-dev-keeper";
    let home = Home::new();
    home.put_file_key(SERVICE, CLIENT_ID, &key_pair().private_pem);
    let config = home.put_app_config(CLIENT_ID, SERVICE);
    let fake_dir = support::temp_dir();
    let permissions: BTreeMap<String, String> = [("contents", "read"), ("metadata", "read")]
        .into_iter()
        .map(|(name, level)| (name.to_owned(), level.to_owned()))
        .collect();
    let fake = FakeGitHub::builder(fake_dir.path(), "acme/widgets")
        .app(FakeApp {
            app_id: 1,
            client_id: CLIENT_ID.to_owned(),
            slug: SERVICE.to_owned(),
            public_key_pem: Some(key_pair().public_pem.clone()),
            installation: Some(FakeInstallation {
                id: 4242,
                permissions,
            }),
        })
        .start()
        .unwrap();

    // A commit with a file and a directory, pushed into the fake's bare repository.
    let work = support::temp_dir();
    git(work.path(), &["init", "-q", "."], b"");
    std::fs::create_dir_all(work.path().join(".github/workflows")).unwrap();
    std::fs::write(work.path().join("README.md"), "readme\n").unwrap();
    std::fs::write(work.path().join(".github/workflows/ci.yml"), "on: push\n").unwrap();
    git(work.path(), &["add", "README.md", ".github"], b"");
    git(
        work.path(),
        &[
            "-c",
            "user.name=test",
            "-c",
            "user.email=test@localhost",
            "commit",
            "-q",
            "-m",
            "first",
        ],
        b"",
    );
    let git_dir = fake.git_dir();
    let target = git_dir.to_str().unwrap();
    git(
        work.path(),
        &["push", "-q", target, "HEAD:refs/heads/main"],
        b"",
    );
    let hex = |args: &[&str]| String::from_utf8(git(work.path(), args, b"")).unwrap();
    let commit = id(hex(&["rev-parse", "HEAD"]).trim());
    let tree = id(hex(&["rev-parse", "HEAD^{tree}"]).trim());
    let raw = git(work.path(), &["cat-file", "tree", &tree.to_string()], b"");

    let fakes = Fakes::new(false);
    let token = TokenClient::new(
        fake.api_base(),
        config,
        fakes.tools.clone(),
        home.env.clone(),
        Clock::system(),
        Sources::from_records([]),
    )
    .unwrap()
    .token("acme", "widgets", &GitHubRepoReads::permissions())
    .await
    .unwrap();
    let reads = GitHubReads::new(
        &fake.api_base(),
        "acme",
        "widgets",
        Kinds::issue_types([]),
        Vec::new(),
        Login(String::new()),
    )
    .unwrap();
    let source = reads.repo_reads(&token);
    assert_eq!(source.commit_tree(&commit).await, Ok(Some(tree)));
    assert_eq!(source.tree(&tree).await, Ok(Some(raw)));
    let unknown = id("0123456789abcdef0123456789abcdef01234567");
    assert_eq!(source.commit_tree(&unknown).await, Ok(None));
    assert_eq!(source.tree(&unknown).await, Ok(None));
    // A commit's id is not a tree's, and a tree's is not a commit's.
    assert_eq!(source.tree(&commit).await, Ok(None));
    assert_eq!(source.commit_tree(&tree).await, Ok(None));
}
