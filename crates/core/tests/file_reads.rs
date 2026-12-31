//! The keeper's file reads of the pending change over a scripted GitHub: a text file, a missing
//! file, a file that is not UTF-8 text, a file too large to return inline, a failing read with
//! the plane's own error words and none of GitHub's, and the listing of a directory, whole or too
//! large. No real GitHub is used.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::{Arc, OnceLock};

use mintswarm_core::accepted_states::{
    FileList, FileReads, FileText, KeeperOwnershipReads, Unavailable,
};
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::RevId;
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_github::{
    Clock, RetryPolicy, SecretBytes, Sources, TokenClient, plane_installation_permissions,
};

const KEEPER_APP: u64 = 2;
const KEEPER_INSTALLATION: i64 = 4343;
const KEEPER_SECRET: &str = "ghs_K33perSecret0123456789abcdefNeverLogged";
const EXPIRES_AT: &str = "2099-01-15T09:00:00Z";
/// A message GitHub might send with a refusal, which no error may carry.
const GITHUB_MESSAGE: &str = "Resource not accessible by integration";
/// The commit every read is at.
const COMMIT: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const TREE: &str = "1111111111111111111111111111111111111111";
const BLOB: &str = "2222222222222222222222222222222222222222";

fn commit() -> RevId {
    RevId(COMMIT.to_owned())
}

/// A throwaway 2048-bit RSA private key in PEM, generated with `openssl` once per test binary.
fn private_key() -> &'static [u8] {
    static KEY: OnceLock<Vec<u8>> = OnceLock::new();
    KEY.get_or_init(|| {
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
            .join("file-reads")
            .join(std::process::id().to_string());
        std::fs::create_dir_all(&dir).unwrap();
        let private = dir.join("private.pem");
        let status = Command::new("openssl")
            .args(["genrsa", "-out", private.to_str().unwrap(), "2048"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("openssl is needed on PATH to generate the test key");
        assert!(status.success(), "openssl genrsa");
        let key = std::fs::read(&private).unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        key
    })
}

/// The keeper's token client on the GitHub at `base`, with one attempt and the plane's limit.
fn keeper_tokens(base: &str) -> Arc<TokenClient> {
    Arc::new(
        TokenClient::with_app_key(
            base.to_owned(),
            KEEPER_APP,
            SecretBytes::new(private_key().to_vec()),
            Clock::system(),
            Sources::from_records([]),
        )
        .unwrap()
        .with_retry(RetryPolicy {
            attempts: 1,
            ..RetryPolicy::default()
        })
        .with_limit(plane_installation_permissions()),
    )
}

/// A GitHub that answers the keeper's installation lookup and its token's mint, then `replies`
/// in order, and the keeper's reads of `acme/widgets` on it.
async fn github(replies: &[(u16, String)]) -> (Responder, KeeperOwnershipReads) {
    let github = Responder::start().await;
    github.reply(200, format!(r#"{{"id": {KEEPER_INSTALLATION}}}"#));
    github.reply(
        201,
        format!(
            r#"{{"token": "{KEEPER_SECRET}", "expires_at": "{EXPIRES_AT}",
                "repositories": [{{"full_name": "acme/widgets"}}],
                "permissions": {{"contents": "read", "metadata": "read", "issues": "read",
                                 "pull_requests": "read"}}}}"#
        ),
    );
    for (status, body) in replies {
        github.reply(*status, body.clone());
    }
    let reads =
        KeeperOwnershipReads::new(&github.base, keeper_tokens(&github.base), "acme/widgets")
            .unwrap();
    (github, reads)
}

/// A contents answer for a file of `size` bytes, its `content` base64 in `encoding`.
fn contents(encoding: &str, size: usize, content: &str) -> (u16, String) {
    (
        200,
        serde_json::json!({
            "type": "file", "encoding": encoding, "size": size, "content": content,
            "path": ".github/CODEOWNERS", "sha": BLOB,
        })
        .to_string(),
    )
}

/// A trees answer holding `entries`, each a path, a mode and a type, and whether it is truncated.
fn tree(entries: &[(&str, &str, &str)], truncated: bool) -> (u16, String) {
    let entries: Vec<serde_json::Value> = entries
        .iter()
        .map(|(path, mode, kind)| {
            let sha = if *kind == "tree" { TREE } else { BLOB };
            serde_json::json!({ "path": path, "mode": mode, "type": kind, "sha": sha })
        })
        .collect();
    (
        200,
        serde_json::json!({ "tree": entries, "truncated": truncated }).to_string(),
    )
}

/// The paths of the requests sent after the token's mint.
fn reads_sent(github: &Responder) -> Vec<String> {
    github
        .requests()
        .iter()
        .skip(2)
        .map(|request| format!("{} {}", request.method, request.path))
        .collect()
}

#[tokio::test]
async fn a_text_file_is_read_at_the_commit() {
    // "* @alice\n" in base64.
    let (github, reads) = github(&[contents("base64", 9, "KiBAYWxpY2UK")]).await;
    let text = reads
        .text_at(&commit(), ".github/CODEOWNERS")
        .await
        .expect("the read succeeds");
    assert_eq!(text, Some(FileText::Text("* @alice\n".to_owned())));
    let sent = reads_sent(&github);
    assert_eq!(
        sent,
        [format!(
            "GET /repos/acme/widgets/contents/.github/CODEOWNERS?ref={COMMIT}"
        )]
    );
    let authorisation = github.requests()[2]
        .header("authorization")
        .unwrap_or_default()
        .to_owned();
    assert!(
        authorisation.contains(KEEPER_SECRET),
        "the read carries the minted token"
    );
}

#[tokio::test]
async fn a_missing_file_is_none() {
    let (_github, reads) = github(&[(404, r#"{"message": "Not Found"}"#.to_owned())]).await;
    let text = reads
        .text_at(&commit(), "CODEOWNERS")
        .await
        .expect("a missing file is no failure");
    assert_eq!(text, None);
}

#[tokio::test]
async fn a_file_that_is_not_utf8_is_not_text() {
    // The bytes ff fe 00 in base64.
    let (_github, reads) = github(&[contents("base64", 3, "//4A")]).await;
    let text = reads
        .text_at(&commit(), ".mintswarm/logo.png")
        .await
        .expect("a file that is not text is no failure");
    assert_eq!(text, Some(FileText::NotText));
}

#[tokio::test]
async fn a_file_too_large_to_return_inline_is_too_large() {
    let (_github, reads) = github(&[contents("none", 2_000_000, "")]).await;
    let text = reads
        .text_at(&commit(), ".mintswarm/big.yaml")
        .await
        .expect("a file too large to read is no failure");
    assert_eq!(text, Some(FileText::TooLarge));
}

#[tokio::test]
async fn a_failing_read_is_unavailable_in_the_planes_own_words() {
    let refusal = format!(r#"{{"message": "{GITHUB_MESSAGE}", "status": "403"}}"#);
    let (_github, reads) = github(&[(403, refusal.clone())]).await;
    let Err(Unavailable { read, error }) = reads.text_at(&commit(), "CODEOWNERS").await else {
        panic!("a refused read is unavailable");
    };
    assert_eq!(read, "file_text");
    assert_eq!(error, RepoReadError::Inaccessible.to_string());
    assert!(!error.contains(GITHUB_MESSAGE), "{error}");

    let (_github, reads) = github(&[(403, refusal)]).await;
    let Err(Unavailable { read, error }) = reads.files_under(&commit(), ".mintswarm").await else {
        panic!("a refused listing is unavailable");
    };
    assert_eq!(read, "file_list");
    assert!(!error.contains(GITHUB_MESSAGE), "{error}");
}

#[tokio::test]
async fn a_directory_lists_its_regular_files_from_the_root() {
    let (github, reads) = github(&[
        tree(
            &[(".mintswarm", "040000", "tree"), ("src", "040000", "tree")],
            false,
        ),
        tree(
            &[
                ("stages", "040000", "tree"),
                ("stages/plan.md", "100644", "blob"),
                ("installation.yaml", "100644", "blob"),
            ],
            false,
        ),
    ])
    .await;
    let listed = reads
        .files_under(&commit(), ".mintswarm")
        .await
        .expect("the listing succeeds");
    assert_eq!(
        listed,
        FileList::Files(vec![
            ".mintswarm/installation.yaml".to_owned(),
            ".mintswarm/stages/plan.md".to_owned(),
        ])
    );
    let sent = reads_sent(&github);
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(
        sent[0].starts_with(&format!("GET /repos/acme/widgets/git/trees/{COMMIT}")),
        "{sent:?}"
    );
    assert!(
        sent[1].starts_with(&format!("GET /repos/acme/widgets/git/trees/{TREE}")),
        "{sent:?}"
    );
}

#[tokio::test]
async fn a_listing_too_large_to_read_is_too_large() {
    // A truncated root without the directory cannot tell whether it is there.
    let (_github, reads) = github(&[tree(&[("src", "040000", "tree")], true)]).await;
    let listed = reads
        .files_under(&commit(), ".mintswarm")
        .await
        .expect("a listing too large to read is no failure");
    assert_eq!(listed, FileList::TooLarge);
}
