//! Repository reads against a scripted local server answering with recorded responses in the
//! shape of GitHub's REST API, and the same cases against an in-memory fake host. The history
//! reads' fixtures, `commit.json`, `commit-merge.json`, `commit-root.json`, `compare.json` and
//! `compare-diverged.json`, are hand-built in the shape GitHub's REST reference documents, not
//! recorded.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::collections::BTreeMap;
use std::future::Future;
use std::time::{Duration, Instant};

use mintswarm_domain::hosting::{CODEOWNERS_PATHS, CodeOwnersFile, RepoReadError, RepoReads};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::setup::ProjectSetup;
use mintswarm_domain::tracker::{IssueType, Login};
use mintswarm_domain::vcs::{BranchName, Entry, EntryKind, Listing, RepoPath};
use mintswarm_github::{
    CommitChange, CommitRange, CompareStatus, EMPTY_TREE, GitHubReads, GitHubRepoReads, Kinds,
    Permissions, RangeCommit, RetryPolicy, Token,
};
use serde_json::{Value, json};
use support::Responder;

const TOKEN: &str = "ghs_r3p0T0kenV4lue";
const REPOSITORY: &str = include_str!("fixtures/repo/repository.json");
const BRANCH: &str = include_str!("fixtures/repo/branch.json");
const CONFIG: &[u8] = include_bytes!("fixtures/repo/config.yaml");
const CONFIG_CONTENTS: &str = include_str!("fixtures/repo/config-contents.json");
const LARGE_CONTENTS: &str = include_str!("fixtures/repo/large-contents.json");
/// The head `branch.json` records.
const HEAD: &str = "4e1d2c3b5a6978877665544332211009f8e7d6c5";
/// The commit the files are read at.
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const CONFIG_PATH: &str = ".mintswarm/config.yaml";
const MISSING_PATH: &str = ".mintswarm/missing.yaml";
const REPO_PATH: &str = "/repos/acme/widgets";
const NOT_FOUND: &str = r#"{"message":"Not Found","status":"404"}"#;
const LIMITED: &str = r#"{"message":"You have exceeded a secondary rate limit"}"#;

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

fn path(text: &str) -> RepoPath {
    RepoPath(text.as_bytes().to_vec())
}

/// The work branch the head reads ask for: not the fixtures' default branch, `master`.
const WORK: &str = "develop";

fn work() -> BranchName {
    BranchName(WORK.to_owned())
}

fn commit() -> RevId {
    RevId(COMMIT.to_owned())
}

fn contents_path(file: &str) -> String {
    format!("{REPO_PATH}/contents/{file}?ref={COMMIT}")
}

/// One behaviour every host's repository reads must show.
#[derive(Clone, Copy, Debug)]
enum Case {
    /// The work branch's head is the recorded commit.
    Head,
    /// The config file reads as its exact bytes.
    ConfigBytes,
    /// A path with no file reads as absent, not as an error.
    MissingPath,
    /// A rate limit with a one-second `retry-after` surfaces as a rate limit with that delay.
    RateLimited,
}

const CASES: [Case; 4] = [
    Case::Head,
    Case::ConfigBytes,
    Case::MissingPath,
    Case::RateLimited,
];

async fn check(host: &impl RepoReads, case: Case) {
    match case {
        Case::Head => {
            assert_eq!(
                host.branch_head(&work()).await.unwrap(),
                RevId(HEAD.to_owned())
            );
        }
        Case::ConfigBytes => {
            let bytes = host.read_file(&commit(), &path(CONFIG_PATH)).await.unwrap();
            assert_eq!(bytes.as_deref(), Some(CONFIG));
        }
        Case::MissingPath => {
            let bytes = host
                .read_file(&commit(), &path(MISSING_PATH))
                .await
                .unwrap();
            assert_eq!(bytes, None);
        }
        Case::RateLimited => {
            let error = host
                .read_file(&commit(), &path(CONFIG_PATH))
                .await
                .unwrap_err();
            assert!(error.is_rate_limited(), "{error:?}");
            assert_eq!(error.retry_after(), Some(Duration::from_secs(1)));
        }
    }
}

#[tokio::test]
async fn reads_keep_no_more_replies_than_their_limit() {
    for (reads_kept, revalidated) in [(1, None), (2, Some("\"v1\""))] {
        let responder = Responder::start().await;
        responder.reply_with(200, &[("etag", "\"v1\"")], CONFIG_CONTENTS);
        responder.reply_with(200, &[("etag", "\"v2\"")], CONFIG_CONTENTS);
        responder.reply(200, CONFIG_CONTENTS);
        let reads = client(&responder).with_cached_replies(reads_kept);
        let token = token();
        let host = reads.repo_reads(&token);
        for file in [CONFIG_PATH, MISSING_PATH, CONFIG_PATH] {
            host.read_file(&commit(), &path(file)).await.unwrap();
        }
        let requests = responder.requests();
        assert_eq!(requests.len(), 3);
        assert_eq!(requests[0].path, requests[2].path);
        assert_eq!(
            requests[2].header("if-none-match"),
            revalidated,
            "{reads_kept} kept"
        );
    }
}

#[tokio::test]
async fn github_passes_the_shared_cases() {
    for case in CASES {
        let responder = Responder::start().await;
        match case {
            Case::Head => responder.reply(200, BRANCH),
            Case::ConfigBytes => responder.reply(200, CONFIG_CONTENTS),
            Case::MissingPath => responder.reply(404, NOT_FOUND),
            Case::RateLimited => responder.reply_with(403, &[("retry-after", "1")], LIMITED),
        }
        let reads = client(&responder);
        let token = token();
        check(&reads.repo_reads(&token), case).await;
    }
}

/// An in-memory host: heads by branch, a default branch, files by commit and path, and an
/// optional rate limit that refuses every read.
#[derive(Default)]
struct FakeHost {
    heads: BTreeMap<String, RevId>,
    default: Option<BranchName>,
    files: BTreeMap<(RevId, RepoPath), Vec<u8>>,
    rate_limit: Option<Duration>,
}

impl FakeHost {
    fn limited(&self) -> Result<(), RepoReadError> {
        match self.rate_limit {
            Some(delay) => Err(RepoReadError::RateLimited {
                retry_after: Some(delay),
            }),
            None => Ok(()),
        }
    }
}

impl RepoReads for FakeHost {
    fn branch_head(
        &self,
        branch: &BranchName,
    ) -> impl Future<Output = Result<RevId, RepoReadError>> + Send {
        let head = self.limited().and_then(|()| {
            if !BranchName::is_valid(&branch.0) {
                return Err(RepoReadError::InvalidBranch);
            }
            self.heads
                .get(&branch.0)
                .cloned()
                .ok_or(RepoReadError::Inaccessible)
        });
        async move { head }
    }

    fn default_branch(&self) -> impl Future<Output = Result<BranchName, RepoReadError>> + Send {
        let name = self
            .limited()
            .and_then(|()| self.default.clone().ok_or(RepoReadError::Inaccessible));
        async move { name }
    }

    fn read_file(
        &self,
        rev: &RevId,
        path: &RepoPath,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, RepoReadError>> + Send {
        let bytes = self
            .limited()
            .map(|()| self.files.get(&(rev.clone(), path.clone())).cloned());
        async move { bytes }
    }
}

#[tokio::test]
async fn fake_passes_the_shared_cases() {
    for case in CASES {
        let mut host = FakeHost {
            default: Some(BranchName("master".to_owned())),
            ..FakeHost::default()
        };
        host.heads.insert(WORK.to_owned(), RevId(HEAD.to_owned()));
        host.files
            .insert((commit(), path(CONFIG_PATH)), CONFIG.to_vec());
        if matches!(case, Case::RateLimited) {
            host.rate_limit = Some(Duration::from_secs(1));
        }
        check(&host, case).await;
    }
}

#[tokio::test]
async fn the_recorded_contents_decode_to_the_file() {
    let responder = Responder::start().await;
    responder.reply(200, CONFIG_CONTENTS);
    let reads = client(&responder);
    let token = token();
    let bytes = reads
        .repo_reads(&token)
        .read_file(&commit(), &path(CONFIG_PATH))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(bytes, CONFIG);
    assert!(
        !std::str::from_utf8(CONFIG).unwrap().is_ascii(),
        "the fixture has a non-ASCII character"
    );
}

#[tokio::test]
async fn the_head_reads_only_the_named_branch() {
    let responder = Responder::start().await;
    responder.reply(200, BRANCH);
    responder.reply(200, CONFIG_CONTENTS);
    let reads = client(&responder);
    let token = token();
    let repo = reads.repo_reads(&token);
    let head = repo.branch_head(&work()).await.unwrap();
    let bytes = repo.read_file(&head, &path(CONFIG_PATH)).await.unwrap();
    assert_eq!(bytes.as_deref(), Some(CONFIG));
    let requests = responder.requests();
    let paths: Vec<_> = requests.iter().map(|r| r.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            format!("{REPO_PATH}/branches/{WORK}"),
            format!("{REPO_PATH}/contents/{CONFIG_PATH}?ref={HEAD}"),
        ]
    );
    assert!(requests.iter().all(|r| r.method == "GET"));
}

#[tokio::test]
async fn a_slashed_branch_is_encoded_per_segment() {
    let responder = Responder::start().await;
    responder.reply(200, BRANCH);
    let reads = client(&responder);
    let token = token();
    reads
        .repo_reads(&token)
        .branch_head(&BranchName("release/2026+q4".to_owned()))
        .await
        .unwrap();
    assert_eq!(
        responder.requests()[0].path,
        format!("{REPO_PATH}/branches/release/2026%2Bq4")
    );
}

#[tokio::test]
async fn an_invalid_branch_is_refused_before_any_request() {
    let responder = Responder::start().await;
    let reads = client(&responder);
    let token = token();
    let repo = reads.repo_reads(&token);
    for bad in ["", "a..b", "a b", "-x", "HEAD", "/a"] {
        let error = repo
            .branch_head(&BranchName(bad.to_owned()))
            .await
            .unwrap_err();
        assert!(
            matches!(error, RepoReadError::InvalidBranch),
            "{bad:?}: {error:?}"
        );
    }
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn the_default_branch_is_the_repository_s() {
    let responder = Responder::start().await;
    responder.reply(200, REPOSITORY);
    let reads = client(&responder);
    let token = token();
    let name = reads.repo_reads(&token).default_branch().await.unwrap();
    assert_eq!(name, BranchName("master".to_owned()));
    assert_eq!(responder.requests()[0].path, REPO_PATH);
}

#[tokio::test]
async fn setup_defaults_the_work_branch_to_the_default_branch() {
    let responder = Responder::start().await;
    responder.reply(200, r#"{"name":"widgets","default_branch":"develop"}"#);
    let reads = client(&responder);
    let token = token();
    let setup = ProjectSetup::from_default_branch(&reads.repo_reads(&token))
        .await
        .unwrap();
    assert_eq!(setup.work_branch, work());
}

#[tokio::test]
async fn an_empty_or_invalid_default_branch_is_unexpected() {
    for body in [
        r#"{"name":"widgets","default_branch":""}"#,
        r#"{"name":"widgets","default_branch":"a b"}"#,
        r#"{"name":"widgets","default_branch":7}"#,
        r#"{"name":"widgets"}"#,
    ] {
        let responder = Responder::start().await;
        responder.reply(200, body);
        let reads = client(&responder);
        let token = token();
        let error = reads.repo_reads(&token).default_branch().await.unwrap_err();
        assert!(
            matches!(error, RepoReadError::Unexpected),
            "{body}: {error:?}"
        );
    }
}

#[tokio::test]
async fn a_missing_repository_or_branch_is_inaccessible() {
    for head in [false, true] {
        let responder = Responder::start().await;
        responder.reply(404, NOT_FOUND);
        let reads = client(&responder);
        let token = token();
        let repo = reads.repo_reads(&token);
        let error = if head {
            repo.branch_head(&work()).await.unwrap_err()
        } else {
            repo.default_branch().await.unwrap_err()
        };
        assert!(matches!(error, RepoReadError::Inaccessible), "{error:?}");
    }
}

#[tokio::test]
async fn a_head_that_is_not_a_commit_id_is_unexpected() {
    let responder = Responder::start().await;
    responder.reply(200, r#"{"name":"develop","commit":{"sha":"ABC"}}"#);
    let reads = client(&responder);
    let token = token();
    let error = reads
        .repo_reads(&token)
        .branch_head(&work())
        .await
        .unwrap_err();
    assert!(matches!(error, RepoReadError::Unexpected), "{error:?}");
}

#[tokio::test]
async fn a_file_is_read_at_the_commit_by_encoded_segments() {
    let responder = Responder::start().await;
    responder.reply(200, CONFIG_CONTENTS);
    responder.reply(404, NOT_FOUND);
    let reads = client(&responder);
    let token = token();
    let repo = reads.repo_reads(&token);
    repo.read_file(&commit(), &path(CONFIG_PATH)).await.unwrap();
    repo.read_file(&commit(), &path("docs/stage defs/plan+.md"))
        .await
        .unwrap();
    let paths: Vec<_> = responder.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(
        paths,
        [
            contents_path(CONFIG_PATH),
            contents_path("docs/stage%20defs/plan%2B.md"),
        ]
    );
}

#[tokio::test]
async fn a_directory_a_symlink_and_a_submodule_read_as_absent() {
    let bodies = [
        r#"[{"type":"file","name":"config.yaml","path":".mintswarm/config.yaml"}]"#,
        r#"{"type":"symlink","target":"../elsewhere","size":12,"name":"link","path":"link"}"#,
        r#"{"type":"submodule","submodule_git_url":"git://example.invalid/sub.git","size":0,"name":"sub","path":"sub"}"#,
    ];
    for body in bodies {
        let responder = Responder::start().await;
        responder.reply(200, body);
        let reads = client(&responder);
        let token = token();
        let bytes = reads
            .repo_reads(&token)
            .read_file(&commit(), &path(".mintswarm"))
            .await
            .unwrap();
        assert_eq!(bytes, None, "{body}");
    }
}

#[tokio::test]
async fn a_file_over_the_inline_limit_is_too_large() {
    let responder = Responder::start().await;
    responder.reply(200, LARGE_CONTENTS);
    let reads = client(&responder);
    let token = token();
    let error = reads
        .repo_reads(&token)
        .read_file(&commit(), &path("assets/big.bin"))
        .await
        .unwrap_err();
    assert!(matches!(error, RepoReadError::TooLarge), "{error:?}");
}

#[tokio::test]
async fn contents_of_another_size_or_encoding_are_unexpected() {
    let bodies = [
        r#"{"type":"file","encoding":"base64","size":5,"content":"YWJj\n"}"#,
        r#"{"type":"file","encoding":"utf-8","size":3,"content":"abc"}"#,
        r#"{"type":"file","encoding":"base64","size":3,"content":"!!!!"}"#,
    ];
    for body in bodies {
        let responder = Responder::start().await;
        responder.reply(200, body);
        let reads = client(&responder);
        let token = token();
        let error = reads
            .repo_reads(&token)
            .read_file(&commit(), &path("a.txt"))
            .await
            .unwrap_err();
        assert!(
            matches!(error, RepoReadError::Unexpected),
            "{body}: {error:?}"
        );
    }
}

#[tokio::test]
async fn an_unnameable_path_is_refused_before_any_request() {
    let responder = Responder::start().await;
    let reads = client(&responder);
    let token = token();
    let repo = reads.repo_reads(&token);
    for bad in [
        &b""[..],
        b"/.mintswarm/config.yaml",
        b".mintswarm/",
        b".mintswarm//config.yaml",
        b"./config.yaml",
        b".mintswarm/../config.yaml",
        b"\xff\xfe",
    ] {
        let error = repo
            .read_file(&commit(), &RepoPath(bad.to_vec()))
            .await
            .unwrap_err();
        assert!(
            matches!(error, RepoReadError::InvalidPath),
            "{bad:?}: {error:?}"
        );
    }
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn a_rev_that_is_not_a_full_commit_id_is_refused_before_any_request() {
    let responder = Responder::start().await;
    let reads = client(&responder);
    let token = token();
    let repo = reads.repo_reads(&token);
    for bad in [
        "",
        "master",
        "v1.0",
        &COMMIT[..7],
        COMMIT.to_uppercase().as_str(),
        format!("{COMMIT}0").as_str(),
    ] {
        let error = repo
            .read_file(&RevId(bad.to_owned()), &path(CONFIG_PATH))
            .await
            .unwrap_err();
        assert!(
            matches!(error, RepoReadError::InvalidRev),
            "{bad:?}: {error:?}"
        );
    }
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn a_refused_credential_or_permission_is_inaccessible() {
    let refusals = [
        (401, r#"{"message":"Bad credentials","status":"401"}"#),
        (
            403,
            r#"{"message":"Resource not accessible by integration","status":"403"}"#,
        ),
    ];
    for (status, body) in refusals {
        for head in [false, true] {
            let responder = Responder::start().await;
            responder.reply(status, body);
            let reads = client(&responder);
            let token = token();
            let repo = reads.repo_reads(&token);
            let error = if head {
                repo.branch_head(&work()).await.unwrap_err()
            } else {
                repo.read_file(&commit(), &path(CONFIG_PATH))
                    .await
                    .unwrap_err()
            };
            assert!(
                matches!(error, RepoReadError::Inaccessible),
                "{status}, head {head}: {error:?}"
            );
            assert!(!error.is_rate_limited());
        }
    }
}

#[tokio::test]
async fn a_server_error_left_after_the_retries_is_transport() {
    let responder = Responder::start().await;
    responder.reply(502, "<html>Bad Gateway</html>");
    let reads = client(&responder);
    let token = token();
    let error = reads
        .repo_reads(&token)
        .read_file(&commit(), &path(CONFIG_PATH))
        .await
        .unwrap_err();
    assert!(matches!(error, RepoReadError::Transport(_)), "{error:?}");
    assert!(!error.to_string().contains(TOKEN));
    assert_eq!(responder.requests().len(), 1);

    // With more attempts, a server error followed by the file reads the file.
    let responder = Responder::start().await;
    responder.reply(500, "");
    responder.reply(200, CONFIG_CONTENTS);
    let reads = client(&responder).with_retry(RetryPolicy {
        base_delay: Duration::from_millis(1),
        max_delay: Duration::from_millis(1),
        ..RetryPolicy::default()
    });
    let bytes = reads
        .repo_reads(&token)
        .read_file(&commit(), &path(CONFIG_PATH))
        .await
        .unwrap();
    assert_eq!(bytes.as_deref(), Some(CONFIG));
    assert_eq!(responder.requests().len(), 2);
}

#[tokio::test]
async fn a_rate_limit_pauses_the_next_read() {
    let responder = Responder::start().await;
    responder.reply_with(403, &[("retry-after", "1")], LIMITED);
    responder.reply(200, CONFIG_CONTENTS);
    let reads = client(&responder);
    let token = token();
    let repo = reads.repo_reads(&token);
    let started = Instant::now();
    let error = repo
        .read_file(&commit(), &path(CONFIG_PATH))
        .await
        .unwrap_err();
    assert!(
        matches!(
            error,
            RepoReadError::RateLimited {
                retry_after: Some(delay)
            } if delay == Duration::from_secs(1)
        ),
        "{error:?}"
    );
    assert_eq!(responder.requests().len(), 1);
    let bytes = repo.read_file(&commit(), &path(CONFIG_PATH)).await.unwrap();
    assert_eq!(bytes.as_deref(), Some(CONFIG));
    // The pause starts at the first reply, after `started`, so the second read can only have
    // reached the responder once a second has passed since `started`.
    assert!(
        started.elapsed() >= Duration::from_secs(1),
        "{:?}",
        started.elapsed()
    );
    assert_eq!(responder.requests().len(), 2);
}

#[test]
fn the_repository_reads_ask_for_contents_and_metadata_only() {
    assert_eq!(
        GitHubRepoReads::permissions(),
        Permissions::read(["contents", "metadata"])
    );
}

/// A contents answer for a file holding `bytes`, in the shape `config-contents.json` records.
fn contents_json(name: &str, bytes: &[u8]) -> String {
    serde_json::json!({
        "type": "file",
        "encoding": "base64",
        "size": bytes.len(),
        "name": name.rsplit('/').next(),
        "path": name,
        "content": base64(bytes),
        "sha": "3f1c2a9e8b7d6c5f4e3a2b1c0d9e8f7a6b5c4d3e",
    })
    .to_string()
}

/// `bytes` in standard base64 with padding.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let word = chunk.iter().enumerate().fold(0u32, |word, (i, byte)| {
            word | (u32::from(*byte) << (16 - 8 * i))
        });
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[((word >> (18 - 6 * i)) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

const CODEOWNERS: &str = "* @acme/maintainers\n/crates/github/ @acme/github-owners\n";

#[tokio::test]
async fn read_text_returns_text_at_a_commit() {
    let responder = Responder::start().await;
    responder.reply(200, CONFIG_CONTENTS);
    let reads = client(&responder);
    let token = token();
    let text = reads
        .repo_reads(&token)
        .read_text(&commit(), &path(CONFIG_PATH))
        .await
        .unwrap();
    assert_eq!(text.as_deref().map(str::as_bytes), Some(CONFIG));
    assert_eq!(
        responder.requests()[0].path,
        contents_path(".mintswarm/config.yaml")
    );
}

#[tokio::test]
async fn a_missing_text_file_is_none() {
    let responder = Responder::start().await;
    responder.reply(404, NOT_FOUND);
    let reads = client(&responder);
    let token = token();
    let text = reads
        .repo_reads(&token)
        .read_text(&commit(), &path(MISSING_PATH))
        .await
        .unwrap();
    assert_eq!(text, None);
}

#[tokio::test]
async fn non_utf8_is_not_text() {
    let responder = Responder::start().await;
    responder.reply(200, contents_json("assets/logo.bin", b"\x89PNG\xff\xfe"));
    let reads = client(&responder);
    let token = token();
    let error = reads
        .repo_reads(&token)
        .read_text(&commit(), &path("assets/logo.bin"))
        .await
        .unwrap_err();
    assert!(matches!(error, RepoReadError::NotText), "{error:?}");
}

#[tokio::test]
async fn codeowners_is_the_first_of_three_paths() {
    let responder = Responder::start().await;
    responder.reply(404, NOT_FOUND);
    responder.reply(200, contents_json("CODEOWNERS", CODEOWNERS.as_bytes()));
    let reads = client(&responder);
    let token = token();
    let found = reads
        .repo_reads(&token)
        .codeowners(&commit())
        .await
        .unwrap();
    assert_eq!(
        found,
        Some(CodeOwnersFile {
            path: path("CODEOWNERS"),
            text: CODEOWNERS.to_owned(),
        })
    );
    // `docs/CODEOWNERS` is never asked for.
    let paths: Vec<_> = responder.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(
        paths,
        [
            contents_path(".github/CODEOWNERS"),
            contents_path("CODEOWNERS")
        ]
    );
}

#[tokio::test]
async fn no_codeowners_file_is_none() {
    let responder = Responder::start().await;
    for _ in CODEOWNERS_PATHS {
        responder.reply(404, NOT_FOUND);
    }
    let reads = client(&responder);
    let token = token();
    let found = reads
        .repo_reads(&token)
        .codeowners(&commit())
        .await
        .unwrap();
    assert_eq!(found, None);
    let paths: Vec<_> = responder.requests().into_iter().map(|r| r.path).collect();
    let expected: Vec<_> = CODEOWNERS_PATHS.iter().map(|p| contents_path(p)).collect();
    assert_eq!(paths, expected);
}

#[tokio::test]
async fn codeowners_at_a_moving_ref_is_refused_before_any_request() {
    let responder = Responder::start().await;
    let reads = client(&responder);
    let token = token();
    let error = reads
        .repo_reads(&token)
        .codeowners(&RevId("master".into()))
        .await
        .unwrap_err();
    assert!(matches!(error, RepoReadError::InvalidRev), "{error:?}");
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn a_known_commit_exists() {
    let responder = Responder::start().await;
    responder.reply(200, format!(r#"{{"sha":"{COMMIT}"}}"#));
    let reads = client(&responder);
    let token = token();
    assert!(
        reads
            .repo_reads(&token)
            .has_commit(&commit())
            .await
            .unwrap()
    );
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "GET");
    assert_eq!(requests[0].path, format!("{REPO_PATH}/commits/{COMMIT}"));
}

#[tokio::test]
async fn an_unknown_commit_does_not_exist() {
    for (status, body) in [
        (404, NOT_FOUND),
        (422, r#"{"message":"No commit found for SHA"}"#),
    ] {
        let responder = Responder::start().await;
        responder.reply(status, body);
        let reads = client(&responder);
        let token = token();
        let found = reads.repo_reads(&token).has_commit(&commit()).await;
        assert_eq!(found, Ok(false), "{status}");
    }
}

#[tokio::test]
async fn a_commit_check_at_a_moving_ref_is_refused_before_any_request() {
    let responder = Responder::start().await;
    let reads = client(&responder);
    let token = token();
    for rev in ["master", "", &COMMIT[..12]] {
        let error = reads
            .repo_reads(&token)
            .has_commit(&RevId(rev.to_owned()))
            .await
            .unwrap_err();
        assert!(matches!(error, RepoReadError::InvalidRev), "{error:?}");
    }
    assert!(responder.requests().is_empty());
}

/// The sha of the tree of `a` in the listing tests.
const TREE_A: &str = "1111111111111111111111111111111111111111";
/// The sha of the tree of `a/b` in the listing tests.
const TREE_B: &str = "2222222222222222222222222222222222222222";
/// The sha of the tree of a directory at the second level of the truncated listing tests.
const TREE_C: &str = "3333333333333333333333333333333333333333";
/// The sha of another tree of the first level of the truncated listing tests.
const TREE_D: &str = "4444444444444444444444444444444444444444";

/// A trees answer holding `entries`, truncated or not.
fn tree_answer(entries: &[Value], truncated: bool) -> String {
    json!({ "sha": COMMIT, "tree": entries, "truncated": truncated }).to_string()
}

/// A tree entry of `kind` at `path`, with `mode` and `sha`.
fn entry(path: &str, mode: &str, kind: &str, sha: &str) -> Value {
    json!({ "path": path, "mode": mode, "type": kind, "sha": sha })
}

/// A listed entry of `kind` at `path`.
fn listed(path: &str, kind: EntryKind) -> Entry {
    Entry {
        path: RepoPath(path.as_bytes().to_vec()),
        kind,
    }
}

/// The files of `listing`, which found the directory `dir` and nothing else below it.
fn files_of(listing: &Listing, dir: &str) -> Vec<String> {
    assert_eq!(listing.found, Some(listed(dir, EntryKind::Directory)));
    assert!(listing.others.is_empty(), "{:?}", listing.others);
    file_names(listing)
}

/// The files of `listing`.
fn file_names(listing: &Listing) -> Vec<String> {
    let text = |path: &RepoPath| String::from_utf8(path.0.clone()).unwrap();
    listing.files.iter().map(text).collect()
}

fn trees_path(sha: &str) -> String {
    format!("{REPO_PATH}/git/trees/{sha}")
}

fn recursive_path(sha: &str) -> String {
    format!("{REPO_PATH}/git/trees/{sha}?recursive=1")
}

#[tokio::test]
async fn a_nested_location_lists_only_its_own_subtree() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        tree_answer(
            &[
                entry("README.md", "100644", "blob", HEAD),
                entry("a", "040000", "tree", TREE_A),
            ],
            false,
        ),
    );
    responder.reply(
        200,
        tree_answer(&[entry("b", "040000", "tree", TREE_B)], false),
    );
    responder.reply(
        200,
        tree_answer(
            &[
                entry("pipelines", "040000", "tree", HEAD),
                entry("pipelines/z.yaml", "100644", "blob", HEAD),
                entry("pipelines/a.yaml", "100755", "blob", HEAD),
                entry("definitions.yaml", "100644", "blob", HEAD),
            ],
            false,
        ),
    );
    let reads = client(&responder);
    let token = token();
    let listing = reads
        .repo_reads(&token)
        .list_files(&commit(), "a/b")
        .await
        .unwrap();
    assert_eq!(
        files_of(&listing, "a/b"),
        [
            "a/b/definitions.yaml",
            "a/b/pipelines/a.yaml",
            "a/b/pipelines/z.yaml"
        ]
    );
    let requests = responder.requests();
    let paths: Vec<_> = requests.iter().map(|r| r.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            trees_path(COMMIT),
            trees_path(TREE_A),
            recursive_path(TREE_B)
        ]
    );
    assert!(requests.iter().all(|r| r.method == "GET"));
}

#[tokio::test]
async fn the_root_lists_every_file_of_the_commit() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        tree_answer(
            &[
                entry("a", "040000", "tree", TREE_A),
                entry("a/x.yaml", "100644", "blob", HEAD),
                entry("README.md", "100644", "blob", HEAD),
            ],
            false,
        ),
    );
    let reads = client(&responder);
    let token = token();
    let listing = reads
        .repo_reads(&token)
        .list_files(&commit(), "")
        .await
        .unwrap();
    assert_eq!(files_of(&listing, ""), ["README.md", "a/x.yaml"]);
    let paths: Vec<_> = responder.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(paths, [recursive_path(COMMIT)]);
}

#[tokio::test]
async fn links_and_submodules_are_listed_with_their_kinds() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        tree_answer(
            &[
                entry("dir", "040000", "tree", TREE_A),
                entry("dir/file.yaml", "100644", "blob", HEAD),
                entry("link.yaml", "120000", "blob", HEAD),
                entry("vendored", "160000", "commit", HEAD),
            ],
            false,
        ),
    );
    let reads = client(&responder);
    let token = token();
    let listing = reads
        .repo_reads(&token)
        .list_files(&commit(), "")
        .await
        .unwrap();
    assert_eq!(file_names(&listing), ["dir/file.yaml"]);
    assert_eq!(
        listing.others,
        [
            listed("link.yaml", EntryKind::Link),
            listed("vendored", EntryKind::Submodule)
        ]
    );
}

#[tokio::test]
async fn a_missing_location_finds_nothing_and_a_file_is_found() {
    // No entry of that name.
    let responder = Responder::start().await;
    responder.reply(
        200,
        tree_answer(&[entry("other", "040000", "tree", TREE_A)], false),
    );
    let reads = client(&responder);
    let token = token();
    let listing = reads
        .repo_reads(&token)
        .list_files(&commit(), ".mintswarm")
        .await
        .unwrap();
    assert_eq!(listing, Listing::default());
    assert_eq!(responder.requests().len(), 1);

    // An entry of that name that is a file.
    let responder = Responder::start().await;
    responder.reply(
        200,
        tree_answer(&[entry(".mintswarm", "100644", "blob", HEAD)], false),
    );
    let reads = client(&responder);
    let listing = reads
        .repo_reads(&token)
        .list_files(&commit(), ".mintswarm")
        .await
        .unwrap();
    assert_eq!(listing.found, Some(listed(".mintswarm", EntryKind::File)));
    assert!(listing.files.is_empty() && listing.others.is_empty());
    assert_eq!(responder.requests().len(), 1);
}

/// Scripts the walk to `permissions`, whose tree is [`TREE_A`], and its recursive answer, which
/// is truncated.
fn script_truncated(responder: &Responder) {
    responder.reply(
        200,
        tree_answer(&[entry("permissions", "040000", "tree", TREE_A)], false),
    );
    responder.reply(
        200,
        tree_answer(&[entry("a.yaml", "100644", "blob", HEAD)], true),
    );
}

#[tokio::test]
async fn a_truncated_subtree_is_walked_three_levels() {
    let responder = Responder::start().await;
    script_truncated(&responder);
    // The directory's own tree, level one.
    responder.reply(
        200,
        tree_answer(
            &[
                entry("a.yaml", "100644", "blob", HEAD),
                entry("implement", "040000", "tree", TREE_B),
                entry("link", "120000", "blob", HEAD),
                entry("review", "040000", "tree", TREE_D),
                entry("vendored", "160000", "commit", HEAD),
            ],
            false,
        ),
    );
    // `implement`, then its `shell`, then `review`.
    responder.reply(
        200,
        tree_answer(
            &[
                entry("notes.yaml", "100644", "blob", HEAD),
                entry("shell", "040000", "tree", TREE_C),
            ],
            false,
        ),
    );
    responder.reply(
        200,
        tree_answer(
            &[
                entry("build.yaml", "100755", "blob", HEAD),
                entry("link.yaml", "120000", "blob", HEAD),
                entry("vendored", "160000", "commit", HEAD),
            ],
            false,
        ),
    );
    responder.reply(
        200,
        tree_answer(&[entry("z.yaml", "100644", "blob", HEAD)], false),
    );
    let reads = client(&responder);
    let token = token();
    let listing = reads
        .repo_reads(&token)
        .list_files(&commit(), "permissions")
        .await
        .unwrap();
    assert_eq!(
        file_names(&listing),
        [
            "permissions/a.yaml",
            "permissions/implement/notes.yaml",
            "permissions/implement/shell/build.yaml",
            "permissions/review/z.yaml"
        ]
    );
    // The walk keeps what the recursive answer would have listed.
    assert_eq!(
        listing.others,
        [
            listed("permissions/implement/shell/link.yaml", EntryKind::Link),
            listed("permissions/implement/shell/vendored", EntryKind::Submodule),
            listed("permissions/link", EntryKind::Link),
            listed("permissions/vendored", EntryKind::Submodule)
        ]
    );
    let paths: Vec<_> = responder.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(
        paths,
        [
            trees_path(COMMIT),
            recursive_path(TREE_A),
            trees_path(TREE_A),
            trees_path(TREE_B),
            trees_path(TREE_C),
            trees_path(TREE_D)
        ]
    );
}

#[tokio::test]
async fn a_truncated_walk_is_too_large() {
    // A directory at the third level, before the rest of the walk.
    let responder = Responder::start().await;
    script_truncated(&responder);
    responder.reply(
        200,
        tree_answer(
            &[
                entry("implement", "040000", "tree", TREE_B),
                entry("review", "040000", "tree", TREE_D),
            ],
            false,
        ),
    );
    responder.reply(
        200,
        tree_answer(&[entry("shell", "040000", "tree", TREE_C)], false),
    );
    responder.reply(
        200,
        tree_answer(&[entry("deeper", "040000", "tree", HEAD)], false),
    );
    let reads = client(&responder);
    let token = token();
    let error = reads
        .repo_reads(&token)
        .list_files(&commit(), "permissions")
        .await
        .unwrap_err();
    assert!(matches!(error, RepoReadError::TooLarge), "{error:?}");
    assert_eq!(responder.requests().len(), 5);

    // A truncated answer in the walk itself.
    let responder = Responder::start().await;
    script_truncated(&responder);
    responder.reply(
        200,
        tree_answer(&[entry("implement", "040000", "tree", TREE_B)], true),
    );
    let reads = client(&responder);
    let error = reads
        .repo_reads(&token)
        .list_files(&commit(), "permissions")
        .await
        .unwrap_err();
    assert!(matches!(error, RepoReadError::TooLarge), "{error:?}");
    assert_eq!(responder.requests().len(), 3);
}

#[tokio::test]
async fn a_link_or_submodule_at_the_path_or_on_the_way_is_found() {
    // The listed path is a link or a submodule, then one on the way to it is.
    for path in ["permissions", "permissions/implement"] {
        for (mode, kind, found) in [
            ("120000", "blob", EntryKind::Link),
            ("160000", "commit", EntryKind::Submodule),
        ] {
            let responder = Responder::start().await;
            responder.reply(
                200,
                tree_answer(&[entry("permissions", mode, kind, HEAD)], false),
            );
            let reads = client(&responder);
            let token = token();
            let listing = reads
                .repo_reads(&token)
                .list_files(&commit(), path)
                .await
                .unwrap();
            assert_eq!(listing.refused(), [listed("permissions", found)], "{path}");
            assert_eq!(responder.requests().len(), 1, "{path}");
        }
    }
}

#[tokio::test]
async fn a_ceiling_that_is_no_plain_file_is_found_by_its_kind() {
    for (mode, kind, found) in [
        ("120000", "blob", EntryKind::Link),
        ("160000", "commit", EntryKind::Submodule),
        ("040000", "tree", EntryKind::Directory),
        ("100644", "blob", EntryKind::File),
    ] {
        let responder = Responder::start().await;
        responder.reply(
            200,
            tree_answer(&[entry(".mintswarm", "040000", "tree", TREE_A)], false),
        );
        responder.reply(
            200,
            tree_answer(&[entry("ceiling.yaml", mode, kind, TREE_B)], false),
        );
        responder.reply(200, tree_answer(&[], false));
        let reads = client(&responder);
        let token = token();
        let listing = reads
            .repo_reads(&token)
            .list_files(&commit(), ".mintswarm/ceiling.yaml")
            .await
            .unwrap();
        assert_eq!(
            listing.found,
            Some(listed(".mintswarm/ceiling.yaml", found))
        );
    }
}

#[tokio::test]
async fn a_truncated_subtree_is_too_large() {
    let token = token();
    // A truncated walk answer that lacks the segment cannot tell a missing location.
    let responder = Responder::start().await;
    responder.reply(
        200,
        tree_answer(&[entry("other", "040000", "tree", TREE_B)], true),
    );
    let reads = client(&responder);
    let error = reads
        .repo_reads(&token)
        .list_files(&commit(), ".mintswarm")
        .await
        .unwrap_err();
    assert!(matches!(error, RepoReadError::TooLarge), "{error:?}");
}

#[tokio::test]
async fn a_truncated_root_does_not_stop_the_subtree_listing() {
    let responder = Responder::start().await;
    responder.reply(
        200,
        tree_answer(
            &[
                entry("src", "040000", "tree", TREE_B),
                entry(".mintswarm", "040000", "tree", TREE_A),
            ],
            true,
        ),
    );
    responder.reply(
        200,
        tree_answer(
            &[
                entry("definitions.yaml", "100644", "blob", HEAD),
                entry("pipelines/main.yaml", "100644", "blob", HEAD),
            ],
            false,
        ),
    );
    let reads = client(&responder);
    let token = token();
    let listing = reads
        .repo_reads(&token)
        .list_files(&commit(), ".mintswarm")
        .await
        .unwrap();
    assert_eq!(
        files_of(&listing, ".mintswarm"),
        [
            ".mintswarm/definitions.yaml",
            ".mintswarm/pipelines/main.yaml"
        ]
    );
    let paths: Vec<_> = responder.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(paths, [trees_path(COMMIT), recursive_path(TREE_A)]);
    assert!(!paths.contains(&recursive_path(COMMIT)));
}

#[tokio::test]
async fn an_invalid_listing_is_refused_before_any_request() {
    let responder = Responder::start().await;
    let reads = client(&responder);
    let token = token();
    let repo = reads.repo_reads(&token);
    let error = repo
        .list_files(&RevId("main".to_owned()), ".mintswarm")
        .await
        .unwrap_err();
    assert!(matches!(error, RepoReadError::InvalidRev), "{error:?}");
    for bad in ["/a", "a/", "a//b", "a/../b", "."] {
        let error = repo.list_files(&commit(), bad).await.unwrap_err();
        assert!(
            matches!(error, RepoReadError::InvalidPath),
            "{bad:?}: {error:?}"
        );
    }
    assert!(responder.requests().is_empty());
}

#[tokio::test]
async fn a_missing_tree_is_inaccessible_and_a_malformed_one_unexpected() {
    let responder = Responder::start().await;
    responder.reply(404, NOT_FOUND);
    let reads = client(&responder);
    let token = token();
    let error = reads
        .repo_reads(&token)
        .list_files(&commit(), ".mintswarm")
        .await
        .unwrap_err();
    assert!(matches!(error, RepoReadError::Inaccessible), "{error:?}");

    for body in [
        r#"{"sha":"x","truncated":false}"#.to_owned(),
        r#"{"sha":"x","tree":[]}"#.to_owned(),
        tree_answer(&[json!({ "mode": "100644", "type": "blob" })], false),
        // Without its mode, a blob may be a link.
        tree_answer(
            &[json!({ "path": "a", "type": "blob", "sha": HEAD })],
            false,
        ),
    ] {
        let responder = Responder::start().await;
        responder.reply(200, body.clone());
        let reads = client(&responder);
        let error = reads
            .repo_reads(&token)
            .list_files(&commit(), "")
            .await
            .unwrap_err();
        assert!(
            matches!(error, RepoReadError::Unexpected),
            "{body}: {error:?}"
        );
    }
}

// The history reads.

const COMMIT_JSON: &str = include_str!("fixtures/repo/commit.json");
const COMMIT_MERGE: &str = include_str!("fixtures/repo/commit-merge.json");
const COMMIT_ROOT: &str = include_str!("fixtures/repo/commit-root.json");
const COMPARE: &str = include_str!("fixtures/repo/compare.json");
const COMPARE_DIVERGED: &str = include_str!("fixtures/repo/compare-diverged.json");
/// The commit `commit.json` describes, and its parent.
const CHANGED: &str = "5a4b3c2d1e0f5a4b3c2d1e0f5a4b3c2d1e0f5a4b";
const CHANGED_PARENT: &str = "6b5c4d3e2f106b5c4d3e2f106b5c4d3e2f106b5c";
/// The second parent of the merge commit `commit-merge.json` describes.
const MERGED_SIDE: &str = "7c6d5e4f30217c6d5e4f30217c6d5e4f30217c6d";
const MERGE: &str = "8d7e6f5041328d7e6f5041328d7e6f5041328d7e";
const ROOT: &str = "9e8f706152439e8f706152439e8f706152439e8f";
const CHANGED_TREE: &str = "0f1e2d3c4b5a69788796a5b4c3d2e1f0a9b8c7d6";
/// The base, head, middle commit and other parent of the comparisons.
const RANGE_BASE: &str = "1a2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d";
const RANGE_HEAD: &str = "2b3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e";
const RANGE_MID: &str = "3c4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6f";
const RANGE_OTHER: &str = "4d5e6f708192a3b4c5d6e7f8091a2b3c4d5e6f70";

fn rev(sha: &str) -> RevId {
    RevId(sha.to_owned())
}

fn compare_path(query: &str) -> String {
    format!("{REPO_PATH}/compare/{RANGE_BASE}...{RANGE_HEAD}?{query}")
}

#[tokio::test]
async fn a_branch_head_is_found_and_a_404_is_a_missing_branch() {
    let responder = Responder::start().await;
    responder.reply(200, BRANCH);
    responder.reply(404, NOT_FOUND);
    let reads = client(&responder);
    let token = token();
    let host = reads.repo_reads(&token);
    assert_eq!(host.find_branch_head(&work()).await, Ok(Some(rev(HEAD))));
    assert_eq!(host.find_branch_head(&work()).await, Ok(None));
    let paths: Vec<_> = responder.requests().into_iter().map(|r| r.path).collect();
    let branch = format!("{REPO_PATH}/branches/{WORK}");
    assert_eq!(paths, [branch.clone(), branch]);
}

#[tokio::test]
async fn a_refused_branch_read_is_inaccessible_not_missing() {
    let responder = Responder::start().await;
    responder.reply(
        403,
        r#"{"message":"Resource not accessible by integration"}"#,
    );
    let reads = client(&responder);
    let token = token();
    let found = reads.repo_reads(&token).find_branch_head(&work()).await;
    assert_eq!(found, Err(RepoReadError::Inaccessible));
}

#[tokio::test]
async fn a_commit_gives_its_parents_tree_and_paged_paths_with_a_rename() {
    let responder = Responder::start().await;
    let next = format!(
        "<{}{REPO_PATH}/commits/{CHANGED}?per_page=100&page=2>; rel=\"next\"",
        responder.base
    );
    responder.reply_with(200, &[("link", next.as_str())], COMMIT_JSON);
    let mut second: Value = serde_json::from_str(COMMIT_JSON).unwrap();
    second["files"] = json!([{ "filename": "CODEOWNERS", "status": "added" }]);
    let prev = format!(
        "<{}{REPO_PATH}/commits/{CHANGED}?per_page=100&page=1>; rel=\"prev\"",
        responder.base
    );
    responder.reply_with(200, &[("link", prev.as_str())], second.to_string());
    let reads = client(&responder);
    let token = token();
    let host = reads.repo_reads(&token);
    let change = host.commit_change(&rev(CHANGED)).await.unwrap();
    assert_eq!(
        change,
        CommitChange {
            commit: rev(CHANGED),
            parents: vec![rev(CHANGED_PARENT)],
            tree: rev(CHANGED_TREE),
            paths: vec![
                "src/widgets.rs".to_owned(),
                "docs/guide.md".to_owned(),
                "docs/old-guide.md".to_owned(),
                "CODEOWNERS".to_owned(),
            ],
            complete: true,
        }
    );
    let paths: Vec<_> = responder.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(
        paths,
        [
            format!("{REPO_PATH}/commits/{CHANGED}?per_page=100&page=1"),
            format!("{REPO_PATH}/commits/{CHANGED}?per_page=100&page=2"),
        ]
    );
    // The listed paths hold CODEOWNERS, so the commit changes it, with no further read.
    assert_eq!(host.codeowners_changed(&change).await, Ok(true));
    assert_eq!(responder.requests().len(), 2);
}

#[tokio::test]
async fn a_root_commit_on_the_empty_tree_has_no_parent() {
    let responder = Responder::start().await;
    responder.reply(200, COMMIT_ROOT);
    let reads = client(&responder);
    let token = token();
    let host = reads.repo_reads(&token);
    let change = host.commit_change(&rev(ROOT)).await.unwrap();
    assert_eq!(change.parents, Vec::<RevId>::new());
    assert_eq!(change.tree, rev(EMPTY_TREE));
    assert!(change.paths.is_empty() && change.complete);
    assert_eq!(host.codeowners_changed(&change).await, Ok(false));
}

#[tokio::test]
async fn a_plain_commit_without_codeowners_paths_does_not_change_it() {
    let responder = Responder::start().await;
    responder.reply(200, COMMIT_JSON);
    let reads = client(&responder);
    let token = token();
    let host = reads.repo_reads(&token);
    let change = host.commit_change(&rev(CHANGED)).await.unwrap();
    assert_eq!(host.codeowners_changed(&change).await, Ok(false));
}

/// The files of a commit listing, `count` of them from `from` on.
fn commit_page(from: usize, count: usize) -> String {
    let mut body: Value = serde_json::from_str(COMMIT_JSON).unwrap();
    body["files"] = (from..from + count)
        .map(|n| json!({ "filename": format!("src/f{n}.rs"), "status": "added" }))
        .collect::<Vec<_>>()
        .into();
    body.to_string()
}

#[tokio::test]
async fn a_listing_of_three_thousand_files_is_not_complete_and_counts_as_a_codeowners_change() {
    let responder = Responder::start().await;
    for page in 1..=30 {
        let link = if page < 30 {
            format!("<{}/x?page={}>; rel=\"next\"", responder.base, page + 1)
        } else {
            format!("<{}/x?page=1>; rel=\"first\"", responder.base)
        };
        responder.reply_with(
            200,
            &[("link", link.as_str())],
            commit_page(page * 100, 100),
        );
    }
    let reads = client(&responder);
    let token = token();
    let host = reads.repo_reads(&token);
    let change = host.commit_change(&rev(CHANGED)).await.unwrap();
    assert_eq!(change.paths.len(), 3000);
    assert!(!change.complete);
    assert_eq!(host.codeowners_changed(&change).await, Ok(true));
}

#[tokio::test]
async fn a_listing_that_runs_past_the_pages_is_not_complete() {
    let responder = Responder::start().await;
    // Full pages without a `Link` header never end, so the read stops at its page bound and reads
    // the commit's first page alone.
    for page in 1..=30 {
        responder.reply(200, commit_page(page * 100, 100));
    }
    responder.reply(200, commit_page(0, 100));
    let reads = client(&responder);
    let token = token();
    let change = reads
        .repo_reads(&token)
        .commit_change(&rev(CHANGED))
        .await
        .unwrap();
    assert_eq!(change.parents, vec![rev(CHANGED_PARENT)]);
    assert!(!change.complete);
    let requests = responder.requests();
    assert_eq!(requests.len(), 31);
    assert_eq!(
        requests[30].path,
        format!("{REPO_PATH}/commits/{CHANGED}?per_page=100")
    );
}

#[tokio::test]
async fn a_merge_commit_changes_codeowners_only_when_its_text_differs_from_its_first_parent() {
    for (at_parent, changed) in [("* @alice\n", true), ("* @bob\n", false)] {
        let responder = Responder::start().await;
        responder.reply(200, COMMIT_MERGE);
        // `.github/CODEOWNERS` at the merge, then at its first parent.
        responder.reply(200, contents_json(".github/CODEOWNERS", b"* @bob\n"));
        responder.reply(
            200,
            contents_json(".github/CODEOWNERS", at_parent.as_bytes()),
        );
        for _ in 1..CODEOWNERS_PATHS.len() {
            responder.reply(404, NOT_FOUND);
            responder.reply(404, NOT_FOUND);
        }
        let reads = client(&responder);
        let token = token();
        let host = reads.repo_reads(&token);
        let change = host.commit_change(&rev(MERGE)).await.unwrap();
        assert_eq!(change.parents, vec![rev(CHANGED_PARENT), rev(MERGED_SIDE)]);
        assert_eq!(
            host.codeowners_changed(&change).await,
            Ok(changed),
            "{at_parent:?}"
        );
        let paths: Vec<_> = responder.requests().into_iter().map(|r| r.path).collect();
        assert_eq!(
            paths[1..3],
            [
                format!("{REPO_PATH}/contents/.github/CODEOWNERS?ref={MERGE}"),
                format!("{REPO_PATH}/contents/.github/CODEOWNERS?ref={CHANGED_PARENT}"),
            ]
        );
        let expected = if changed {
            3
        } else {
            1 + 2 * CODEOWNERS_PATHS.len()
        };
        assert_eq!(paths.len(), expected);
    }
}

#[tokio::test]
async fn an_ahead_range_gives_its_total_and_merge_base_and_lists_its_commits_with_parents() {
    let responder = Responder::start().await;
    responder.reply(200, COMPARE);
    responder.reply(200, COMPARE);
    let reads = client(&responder);
    let token = token();
    let host = reads.repo_reads(&token);
    let range = host
        .compare_range(&rev(RANGE_BASE), &rev(RANGE_HEAD))
        .await
        .unwrap();
    assert_eq!(
        range,
        Some(CommitRange {
            status: CompareStatus::Ahead,
            total_commits: 2,
            merge_base: rev(RANGE_BASE),
        })
    );
    let commits = host
        .range_commits(&rev(RANGE_BASE), &rev(RANGE_HEAD))
        .await
        .unwrap();
    assert_eq!(
        commits,
        [
            RangeCommit {
                commit: rev(RANGE_MID),
                parents: vec![rev(RANGE_BASE)],
            },
            RangeCommit {
                commit: rev(RANGE_HEAD),
                parents: vec![rev(RANGE_MID), rev(RANGE_OTHER)],
            },
        ]
    );
    let paths: Vec<_> = responder.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(
        paths,
        [
            compare_path("per_page=1"),
            compare_path("per_page=100&page=1")
        ]
    );
}

#[tokio::test]
async fn a_diverged_range_names_its_merge_base() {
    let responder = Responder::start().await;
    responder.reply(200, COMPARE_DIVERGED);
    let reads = client(&responder);
    let token = token();
    let range = reads
        .repo_reads(&token)
        .compare_range(&rev(RANGE_BASE), &rev(RANGE_HEAD))
        .await
        .unwrap();
    assert_eq!(
        range,
        Some(CommitRange {
            status: CompareStatus::Diverged,
            total_commits: 1,
            merge_base: rev(RANGE_OTHER),
        })
    );
}

#[tokio::test]
async fn a_404_range_is_none() {
    let responder = Responder::start().await;
    responder.reply(404, NOT_FOUND);
    let reads = client(&responder);
    let token = token();
    let range = reads
        .repo_reads(&token)
        .compare_range(&rev(RANGE_BASE), &rev(RANGE_HEAD))
        .await;
    assert_eq!(range, Ok(None));
}

#[tokio::test]
async fn a_422_range_is_none_for_an_unknown_base_and_unexpected_for_a_known_one() {
    for (check, expected) in [
        (
            (422, r#"{"message":"No commit found for SHA"}"#.to_owned()),
            Ok(None),
        ),
        (
            (200, format!(r#"{{"sha":"{RANGE_BASE}"}}"#)),
            Err(RepoReadError::Unexpected),
        ),
    ] {
        let responder = Responder::start().await;
        responder.reply(422, r#"{"message":"Unprocessable Entity"}"#);
        responder.reply(check.0, check.1.clone());
        let reads = client(&responder);
        let token = token();
        let range = reads
            .repo_reads(&token)
            .compare_range(&rev(RANGE_BASE), &rev(RANGE_HEAD))
            .await;
        assert_eq!(range, expected, "{check:?}");
        let paths: Vec<_> = responder.requests().into_iter().map(|r| r.path).collect();
        assert_eq!(
            paths,
            [
                compare_path("per_page=1"),
                format!("{REPO_PATH}/commits/{RANGE_BASE}")
            ]
        );
    }
}

#[tokio::test]
async fn a_refused_range_is_inaccessible() {
    let responder = Responder::start().await;
    responder.reply(
        403,
        r#"{"message":"Resource not accessible by integration"}"#,
    );
    let reads = client(&responder);
    let token = token();
    let range = reads
        .repo_reads(&token)
        .compare_range(&rev(RANGE_BASE), &rev(RANGE_HEAD))
        .await;
    assert_eq!(range, Err(RepoReadError::Inaccessible));
}

#[tokio::test]
async fn a_range_of_an_undocumented_status_is_unexpected() {
    let responder = Responder::start().await;
    let mut body: Value = serde_json::from_str(COMPARE).unwrap();
    body["status"] = json!("sideways");
    responder.reply(200, body.to_string());
    let reads = client(&responder);
    let token = token();
    let range = reads
        .repo_reads(&token)
        .compare_range(&rev(RANGE_BASE), &rev(RANGE_HEAD))
        .await;
    assert_eq!(range, Err(RepoReadError::Unexpected));
}

/// A compare page listing commits `from..to`, each a child of the one before, of a range of
/// `total` commits.
fn range_page(from: usize, to: usize, total: usize) -> String {
    let sha = |n: usize| format!("{n:040x}");
    let mut body: Value = serde_json::from_str(COMPARE).unwrap();
    body["total_commits"] = json!(total);
    body["commits"] = (from..to)
        .map(|n| json!({ "sha": sha(n + 1), "parents": [{ "sha": sha(n) }] }))
        .collect::<Vec<_>>()
        .into();
    body.to_string()
}

#[tokio::test]
async fn a_paged_ahead_range_lists_every_commit() {
    let responder = Responder::start().await;
    let next = format!(
        "<{}{}>; rel=\"next\"",
        responder.base,
        compare_path("per_page=100&page=2")
    );
    responder.reply_with(200, &[("link", next.as_str())], range_page(0, 100, 120));
    responder.reply(200, range_page(100, 120, 120));
    let reads = client(&responder);
    let token = token();
    let commits = reads
        .repo_reads(&token)
        .range_commits(&rev(RANGE_BASE), &rev(RANGE_HEAD))
        .await
        .unwrap();
    assert_eq!(commits.len(), 120);
    for (n, listed) in commits.iter().enumerate() {
        assert_eq!(listed.commit, RevId(format!("{:040x}", n + 1)));
        assert_eq!(listed.parents, vec![RevId(format!("{n:040x}"))]);
    }
    let paths: Vec<_> = responder.requests().into_iter().map(|r| r.path).collect();
    assert_eq!(
        paths,
        [
            compare_path("per_page=100&page=1"),
            compare_path("per_page=100&page=2")
        ]
    );
}

#[tokio::test]
async fn a_listed_count_other_than_the_total_is_unexpected() {
    let responder = Responder::start().await;
    responder.reply(200, range_page(0, 2, 3));
    let reads = client(&responder);
    let token = token();
    let commits = reads
        .repo_reads(&token)
        .range_commits(&rev(RANGE_BASE), &rev(RANGE_HEAD))
        .await;
    assert_eq!(commits, Err(RepoReadError::Unexpected));
}

#[tokio::test]
async fn a_range_listing_that_answers_404_or_422_is_unexpected() {
    for status in [404, 422] {
        let responder = Responder::start().await;
        responder.reply(status, NOT_FOUND);
        let reads = client(&responder);
        let token = token();
        let commits = reads
            .repo_reads(&token)
            .range_commits(&rev(RANGE_BASE), &rev(RANGE_HEAD))
            .await;
        assert_eq!(commits, Err(RepoReadError::Unexpected), "{status}");
    }
}

#[tokio::test]
async fn the_history_reads_refuse_an_invalid_commit_or_branch_before_a_request() {
    let responder = Responder::start().await;
    let reads = client(&responder);
    let token = token();
    let host = reads.repo_reads(&token);
    let moving = rev("master");
    assert_eq!(
        host.commit_change(&moving).await,
        Err(RepoReadError::InvalidRev)
    );
    assert_eq!(
        host.compare_range(&moving, &rev(RANGE_HEAD)).await,
        Err(RepoReadError::InvalidRev)
    );
    assert_eq!(
        host.range_commits(&rev(RANGE_BASE), &moving).await,
        Err(RepoReadError::InvalidRev)
    );
    assert_eq!(
        host.find_branch_head(&BranchName("a..b".to_owned())).await,
        Err(RepoReadError::InvalidBranch)
    );
    assert!(responder.requests().is_empty());
}
