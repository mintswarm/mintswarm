//! The fake GitHub: git through its host needs its root and a token it minted, it mints nothing
//! for a JWT an unregistered key signed, a pull request opened through its API is recorded
//! against its base, and a commit naming a tree in a form GitHub does not document is refused.
//! Every test runs in a temporary `HOME`, with its own fake in its own directory.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;

use mintswarm_domain::vcs::BranchName;
use mintswarm_github::test_fixtures::fake_github::{
    FakeApp, FakeGitHub, FakeInstallation, FakePull,
};
use mintswarm_github::{
    Clock, ContentLimiter, EMPTY_TREE, GitDataWrites, Permissions, PullWrites, RetryPolicy,
    SecretBytes, Sources, Token, TokenClient, TokenError,
};
use reqwest::StatusCode;
use support::{Fakes, Home, key_pair, temp_dir};
use tempfile::TempDir;

const OWNER: &str = "acme";
const REPO: &str = "widgets";
const CLIENT_ID: &str = "Iv23liFakeGitHubTest";
const SERVICE: &str = "mintswarm-dev-bee";
/// The App id `Home::put_app_config` writes.
const APP_ID: u64 = 1;
const INSTALLATION: u64 = 4242;

/// One test's world: a temporary home with the bee's config and file-store key, fake backend
/// CLIs, and the fake GitHub in a directory of its own.
struct World {
    home: Home,
    fakes: Fakes,
    config: PathBuf,
    fake: FakeGitHub,
    _fake_dir: TempDir,
}

impl World {
    fn new() -> Self {
        let home = Home::new();
        home.put_file_key(SERVICE, CLIENT_ID, &key_pair().private_pem);
        let config = home.put_app_config(CLIENT_ID, SERVICE);
        let fake_dir = temp_dir();
        let permissions: BTreeMap<String, String> = [
            ("contents", "write"),
            ("metadata", "read"),
            ("pull_requests", "write"),
        ]
        .into_iter()
        .map(|(name, level)| (name.to_owned(), level.to_owned()))
        .collect();
        let fake = FakeGitHub::builder(fake_dir.path(), &format!("{OWNER}/{REPO}"))
            .app(FakeApp {
                app_id: APP_ID,
                client_id: CLIENT_ID.to_owned(),
                slug: SERVICE.to_owned(),
                public_key_pem: Some(key_pair().public_pem.clone()),
                installation: Some(FakeInstallation {
                    id: INSTALLATION,
                    permissions,
                }),
            })
            .start()
            .unwrap();
        Self {
            home,
            fakes: Fakes::new(false),
            config,
            fake,
            _fake_dir: fake_dir,
        }
    }

    /// A token client over the file key store in the test's home.
    fn client(&self) -> TokenClient {
        TokenClient::new(
            self.fake.api_base(),
            self.config.clone(),
            self.fakes.tools.clone(),
            self.home.env.clone(),
            Clock::system(),
            Sources::from_records([]),
        )
        .unwrap()
        .with_retry(one_attempt())
    }

    /// A token for the repository with `permissions`.
    async fn token(&self, permissions: &Permissions) -> Token {
        self.client().token(OWNER, REPO, permissions).await.unwrap()
    }

    /// `git` with no inherited environment but `PATH`, the test's home, no system or global
    /// config and no prompt.
    fn git(&self, dir: &Path) -> Command {
        let mut command = Command::new("git");
        command.env_clear();
        if let Some(path) = std::env::var_os("PATH") {
            command.env("PATH", path);
        }
        command
            .env("HOME", self.home.dir.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_AUTHOR_NAME", "test")
            .env("GIT_AUTHOR_EMAIL", "test@localhost")
            .env("GIT_COMMITTER_NAME", "test")
            .env("GIT_COMMITTER_EMAIL", "test@localhost")
            .current_dir(dir)
            .stdin(Stdio::null());
        command
    }
}

fn one_attempt() -> RetryPolicy {
    RetryPolicy {
        attempts: 1,
        ..RetryPolicy::default()
    }
}

/// The `-c` arguments of a credential helper that answers `token` as the password.
fn helper(token: &Token) -> Vec<String> {
    vec![
        "-c".to_owned(),
        format!(
            "credential.helper=!f() {{ echo username=x-access-token; echo password={}; }}; f",
            token.expose()
        ),
    ]
}

/// The `-c` argument trusting the fake's root.
fn trusting(fake: &FakeGitHub) -> Vec<String> {
    vec![
        "-c".to_owned(),
        format!("http.sslCAInfo={}", fake.root().display()),
    ]
}

fn ok(output: &Output) -> bool {
    output.status.success()
}

#[tokio::test]
async fn fetch_and_push_need_the_root_and_a_minted_token() {
    let world = World::new();
    let token = world
        .token(&Permissions::write(["contents"]).and(Permissions::read(["metadata"])))
        .await;
    let work = temp_dir();
    assert!(ok(&world
        .git(work.path())
        .args(["init", "--quiet", "."])
        .output()
        .unwrap()));
    std::fs::write(work.path().join("file"), "content\n").unwrap();
    assert!(ok(&world
        .git(work.path())
        .args(["add", "file"])
        .output()
        .unwrap()));
    assert!(ok(&world
        .git(work.path())
        .args(["commit", "--quiet", "-m", "first"])
        .output()
        .unwrap()));
    let head = String::from_utf8(
        world
            .git(work.path())
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_owned();
    let url = world.fake.repo_url();

    // The root trusted and the minted token given: the push and the fetch succeed.
    let pushed = world
        .git(work.path())
        .args(trusting(&world.fake))
        .args(helper(&token))
        .args(["push", "--quiet", &url, "HEAD:refs/heads/main"])
        .output()
        .unwrap();
    assert!(ok(&pushed), "{}", String::from_utf8_lossy(&pushed.stderr));
    assert_eq!(world.fake.branch("main").as_deref(), Some(head.as_str()));
    let fetched = world
        .git(work.path())
        .args(trusting(&world.fake))
        .args(helper(&token))
        .args(["fetch", "--quiet", &url, "refs/heads/main"])
        .output()
        .unwrap();
    assert!(ok(&fetched), "{}", String::from_utf8_lossy(&fetched.stderr));

    // The same valid token without the root: the handshake fails before any request.
    let requests = world.fake.git_requests();
    let untrusted = world
        .git(work.path())
        .args(helper(&token))
        .args(["fetch", "--quiet", &url, "refs/heads/main"])
        .output()
        .unwrap();
    assert!(!ok(&untrusted));
    assert_eq!(world.fake.git_requests(), requests);

    // The root without a token: the push is refused and the branch is not created.
    let anonymous = world
        .git(work.path())
        .args(trusting(&world.fake))
        .args(["push", "--quiet", &url, "HEAD:refs/heads/anonymous"])
        .output()
        .unwrap();
    assert!(!ok(&anonymous));
    assert!(world.fake.git_requests() > requests);
    assert_eq!(world.fake.branch("anonymous"), None);
    assert_eq!(world.fake.branch("main").as_deref(), Some(head.as_str()));
}

#[tokio::test]
async fn no_token_for_an_unregistered_key() {
    let world = World::new();
    let dir = temp_dir();
    let other = dir.path().join("other.pem");
    let generated = Command::new("openssl")
        .args(["genrsa", "-out"])
        .arg(&other)
        .arg("2048")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .unwrap();
    assert!(generated.success());
    let client = TokenClient::with_app_key(
        world.fake.api_base(),
        APP_ID,
        SecretBytes::new(std::fs::read(&other).unwrap()),
        Clock::system(),
        Sources::from_records([]),
    )
    .unwrap()
    .with_retry(one_attempt());
    let refused = client
        .token(OWNER, REPO, &Permissions::write(["contents"]))
        .await
        .unwrap_err();
    assert!(
        matches!(
            refused,
            TokenError::Status {
                status: StatusCode::UNAUTHORIZED,
                ..
            }
        ),
        "{refused:?}"
    );
    assert_eq!(world.fake.minted(), 0);

    // The registered key mints.
    world.token(&Permissions::write(["contents"])).await;
    assert_eq!(world.fake.minted(), 1);
}

#[tokio::test]
async fn an_opened_pr_is_recorded_against_its_base() {
    let world = World::new();
    let token = world
        .token(&Permissions::write(["contents", "pull_requests"]))
        .await;
    let limiter = Arc::new(ContentLimiter::new(Clock::system()));
    let api = world.fake.api_base();
    let git = GitDataWrites::new(&api, OWNER, REPO, Arc::clone(&limiter))
        .unwrap()
        .with_retry(one_attempt());
    for branch in ["main", "feature"] {
        git.create_orphan_branch(&token, &BranchName(branch.to_owned()), "start")
            .await
            .unwrap();
    }
    let pulls = PullWrites::new(&api, OWNER, REPO, limiter)
        .unwrap()
        .with_retry(one_attempt());
    let opened = pulls
        .open(
            &token,
            &BranchName("feature".to_owned()),
            &BranchName("main".to_owned()),
            "A feature",
            "",
            false,
        )
        .await
        .unwrap();
    assert_eq!(
        world.fake.pulls(),
        vec![FakePull {
            number: opened.number.0,
            head: "feature".to_owned(),
            base: "main".to_owned(),
            title: "A feature".to_owned(),
            draft: false,
        }]
    );
}

#[tokio::test]
async fn a_commit_with_an_undocumented_tree_is_refused() {
    let world = World::new();
    let token = world.token(&Permissions::write(["contents"])).await;
    let url = format!("{}/repos/{OWNER}/{REPO}/git/commits", world.fake.api_base());
    let http = reqwest::Client::new();
    let post = |body: serde_json::Value| {
        http.post(&url)
            .bearer_auth(token.expose())
            .header("accept", "application/vnd.github+json")
            .header("user-agent", "mintswarm-test")
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
    };
    let unknown = "0123456789abcdef0123456789abcdef01234567";
    for tree in [
        serde_json::json!({ "sha": EMPTY_TREE }),
        serde_json::json!([EMPTY_TREE]),
        serde_json::json!(unknown),
        serde_json::json!("4b825dc"),
    ] {
        let reply = post(serde_json::json!({ "message": "m", "tree": tree, "parents": [] }))
            .await
            .unwrap();
        assert_eq!(reply.status(), StatusCode::UNPROCESSABLE_ENTITY, "{tree}");
    }
    let missing = post(serde_json::json!({ "message": "m", "parents": [] }))
        .await
        .unwrap();
    assert_eq!(missing.status(), StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(world.fake.writes(), 0);
    assert!(refs(&world.fake.git_dir(), world.home.dir.path()).is_empty());

    let created = post(serde_json::json!({ "message": "m", "tree": EMPTY_TREE, "parents": [] }))
        .await
        .unwrap();
    assert_eq!(created.status(), StatusCode::CREATED);
    assert_eq!(world.fake.writes(), 1);
}

/// Every ref in the bare repository at `git_dir`, read with `home` as `HOME`.
fn refs(git_dir: &Path, home: &Path) -> String {
    let output = Command::new("git")
        .env("HOME", home)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .arg("--git-dir")
        .arg(git_dir)
        .arg("for-each-ref")
        .output()
        .unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap()
}
