//! `mintswarm-server tool land` against a scripted GitHub and a temporary git repository whose
//! commits hold `.mintswarm/config.yaml`: a landing on work branch `develop` of `acme/widgets`
//! sends one squash `PUT` authorised by the keeper's merge token, a dry run sends no `PUT` and
//! no mutation, a refusal prints one `refused:` line per refusal, and every usage and config
//! refusal exits 2 with nothing sent. No token or key reaches the output. The merge row read at
//! `--base` reaches the check guard: a keeper run outside its `required_checks` passes.
//!
//! These carry the token and config cases of the retired Python landing script's selftest: the bee's file or
//! slug as the keeper's config, a slug not in merge.apps at `--base`, a malformed slug, no
//! keeper config, no bee config, a config with no merge.apps, a `--base` naming no revision,
//! no `--base`, a bad or short sha, PR 0, no `--sha`, no `--issue` outside `--glossary`, an
//! empty or malformed repository (now `--repo`), the renamed keeper of "an App rename is a slug
//! edit", the kill switch, the token in no output, and TMPDIR left empty.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use mintswarm_config::test_fixtures::REPO_CONFIG;
use mintswarm_core::mint::MintSource;
use mintswarm_github::RetryPolicy;
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_server::land::{self, FAILED, REFUSED};
use support::{
    BEE_SLUG, Home, KEEPER_SLUG, assert_no_leak, binary, pem_body, private_key, script_mint,
    temp_dir, windows,
};

const REPO: &str = "acme/widgets";
const PR: u64 = 7;
const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const READ_TOKEN: &str = "ghs_ReadT0kenForTheKeeper0123456789";
const ISSUES_TOKEN: &str = "ghs_IssuesT0kenForTheKeeper012345678";
const MERGE_TOKEN: &str = "ghs_MergeT0kenForTheKeeper0123456789";
const THREAD_TOKEN: &str = "ghs_ThreadT0kenForTheKeeper012345678";
const MERGE_COMMIT: &str = "6dcb09b5b57875f334f61aebed695e2e4193db5e";
const PREFIX: &str = "mintswarm-server tool land: ";

fn keeper_login() -> String {
    format!("{KEEPER_SLUG}[bot]")
}

/// A git repository with two commits: `first` names the keeper in merge.apps, `renamed` names
/// `acme-keeper` instead, and `bare` has a config without merge.apps.
struct Repository {
    dir: tempfile::TempDir,
    first: String,
    renamed: String,
    bare: String,
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git runs");
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout).unwrap().trim().to_owned()
}

fn commit(dir: &Path, config: &str) -> String {
    std::fs::write(dir.join(".mintswarm").join("config.yaml"), config).unwrap();
    git(dir, &["add", ".mintswarm/config.yaml"]);
    git(dir, &["commit", "-q", "-m", "config"]);
    git(dir, &["rev-parse", "HEAD"])
}

fn repository() -> Repository {
    let dir = temp_dir();
    git(dir.path(), &["init", "-q"]);
    std::fs::create_dir_all(dir.path().join(".mintswarm")).unwrap();
    let first = commit(dir.path(), REPO_CONFIG);
    let renamed = commit(
        dir.path(),
        &REPO_CONFIG.replace("apps: [mintswarm-dev-keeper]", "apps: [acme-keeper]"),
    );
    let bare = commit(
        dir.path(),
        &REPO_CONFIG.replace("apps: [mintswarm-dev-keeper]", "apps: []"),
    );
    Repository {
        dir,
        first,
        renamed,
        bare,
    }
}

fn setup_file(home: &Home) -> PathBuf {
    let path = home.path().join("project-setup.yaml");
    std::fs::write(
        &path,
        format!(
            "project: widgets\n\
             repositories:\n  - {{ repo_key: widgets, repo: {REPO}, work_branch: develop }}\n\
             trackers:\n  - {{ tracker_key: issues, repo: {REPO}, mapping: default }}\n\
             locations:\n  definitions: {{ repo: {REPO}, ref: develop, path: \".mintswarm\" }}\n  \
             settings: {{ repo: {REPO}, ref: develop, path: \".mintswarm\" }}\n\
             memories: {{ backend: github-branch, repo: {REPO}, branch: mem }}\n\
             decision_tracker: issues\n"
        ),
    )
    .unwrap();
    path
}

fn request(home: &Home, repository: &Repository) -> land::Request {
    land::Request {
        pr: PR,
        repo: REPO.to_owned(),
        setup: setup_file(home),
        base: repository.first.clone(),
        sha: SHA.to_owned(),
        issue: Some(PR),
        address: Vec::new(),
        review: Vec::new(),
        glossary: false,
        dry_run: false,
        retry_delay: 0.0,
        work_dir: repository.dir.path().to_owned(),
    }
}

fn source(home: &Home, server: &Responder) -> MintSource {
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

/// One run: its exit code, stdout, stderr and the requests GitHub saw.
struct Outcome {
    code: u8,
    stdout: String,
    stderr: String,
    requests: Vec<Request>,
}

impl Outcome {
    fn summary(&self) -> Vec<String> {
        self.requests
            .iter()
            .map(|request| format!("{} {}", request.method, request.path))
            .collect()
    }

    fn mints(&self) -> usize {
        self.requests
            .iter()
            .filter(|request| request.path.ends_with("/access_tokens"))
            .count()
    }

    fn puts(&self) -> Vec<&Request> {
        self.requests
            .iter()
            .filter(|request| request.method == "PUT")
            .collect()
    }

    fn mutations(&self) -> usize {
        self.requests
            .iter()
            .filter(|request| request.path == "/graphql" && request.body.contains("mutation"))
            .count()
    }
}

async fn run(home: &Home, server: &Responder, request: &land::Request) -> Outcome {
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let code = land::run(
        request,
        &source(home, server),
        |_: &str| None::<OsString>,
        home.key_env(),
        &mut stdout,
        &mut stderr,
    )
    .await;
    let outcome = Outcome {
        code,
        stdout: String::from_utf8(stdout).unwrap(),
        stderr: String::from_utf8(stderr).unwrap(),
        requests: server.requests(),
    };
    let pem = String::from_utf8_lossy(private_key()).into_owned();
    let mut needles = vec![
        READ_TOKEN.to_owned(),
        ISSUES_TOKEN.to_owned(),
        MERGE_TOKEN.to_owned(),
        THREAD_TOKEN.to_owned(),
        pem.clone(),
    ];
    needles.extend(windows(&pem_body(private_key())));
    for (what, text) in [("stdout", &outcome.stdout), ("stderr", &outcome.stderr)] {
        assert_no_leak(what, text, &needles);
    }
    outcome
}

/// Pull request 7 as GitHub answers a read, merged or not.
fn pull(merged: bool) -> String {
    serde_json::json!({
        "number": PR, "html_url": format!("https://github.com/{REPO}/pull/{PR}"),
        "title": "feat(core): land seven", "state": if merged { "closed" } else { "open" },
        "draft": false, "body": format!("Lands it.\n\nCloses #{PR}\n"),
        "user": {"login": format!("{BEE_SLUG}[bot]"), "type": "Bot"},
        "created_at": "2026-12-01T09:00:00Z",
        "base": {"ref": "develop"},
        "head": {"ref": format!("mintswarm/{PR}-land"), "sha": SHA, "repo": {"full_name": REPO}},
        "labels": [{"name": "mintswarm"}],
        "mergeable": if merged { serde_json::Value::Null } else { true.into() },
        "mergeable_state": "clean", "merged": merged,
        "merge_commit_sha": if merged { MERGE_COMMIT } else { "fedcba9876543210fedcba9876543210fedcba98" },
        "changed_files": 2,
        "merged_at": if merged { "2026-12-02T10:00:00Z".into() } else { serde_json::Value::Null },
        "merged_by": if merged { serde_json::json!({"login": keeper_login(), "type": "Bot"}) } else { serde_json::Value::Null },
    })
    .to_string()
}

fn runs() -> String {
    serde_json::json!({"total_count": 2, "check_runs": [
        {"id": 1, "name": "gates", "status": "completed", "conclusion": "success",
         "app": {"slug": "github-actions"}, "check_suite": {"id": 70}},
        {"id": 2, "name": "rust-lint", "status": "completed", "conclusion": "success",
         "app": {"slug": "github-actions"}, "check_suite": {"id": 70}},
    ]})
    .to_string()
}

fn suites() -> String {
    serde_json::json!({"total_count": 1, "check_suites": [
        {"id": 70, "app": {"slug": "github-actions"}, "status": "completed",
         "conclusion": "success", "latest_check_runs_count": 2},
    ]})
    .to_string()
}

const STATUSES: &str = r#"{"state": "success", "total_count": 0, "statuses": []}"#;

const NO_THREADS: &str = r#"{"data": {"repository": {"pullRequest": {"reviewThreads":
    {"nodes": [], "pageInfo": {"hasNextPage": false, "endCursor": null}}}}}}"#;

fn issue() -> String {
    serde_json::json!({
        "number": PR, "title": "feat(core): land seven", "body": "", "state": "open",
        "html_url": format!("https://github.com/{REPO}/pull/{PR}"),
        "user": {"login": format!("{BEE_SLUG}[bot]"), "type": "Bot"}, "labels": [],
        "created_at": "2026-12-01T09:00:00Z",
    })
    .to_string()
}

fn comments(approved: &str) -> String {
    let body = format!(
        "<!-- mintswarm: steer -->\n<!-- mintswarm: steer approval -->\nApproved head: {approved}\n"
    );
    serde_json::json!([{
        "id": 500, "user": {"login": keeper_login(), "type": "Bot"}, "body": body,
        "created_at": "2026-12-02T09:00:00Z", "updated_at": "2026-12-02T09:00:00Z",
        "html_url": format!("https://github.com/{REPO}/pull/{PR}#issuecomment-500"),
    }])
    .to_string()
}

/// Scripts the checks after the pull request read: threads, checks, statuses, threads, the
/// issues-read mint when `mint`, the comments, inline comments and reviews.
fn script_checks(server: &Responder, mint: bool, approved: &str) {
    server.reply(200, runs());
    server.reply(200, suites());
    server.reply(200, STATUSES);
    server.reply(200, NO_THREADS);
    if mint {
        script_mint(server, ISSUES_TOKEN);
    }
    server.reply(200, issue());
    server.reply(200, comments(approved));
    server.reply(200, "[]");
    server.reply(200, "[]");
}

/// Scripts the reads up to a passing check: the read mint, the pull request, the resolution's
/// thread read, and the checks.
fn script_passing(server: &Responder, approved: &str) {
    script_mint(server, READ_TOKEN);
    server.reply(200, pull(false));
    server.reply(200, NO_THREADS);
    script_checks(server, true, approved);
}

fn check_reads() -> Vec<String> {
    let commit = format!("/repos/{REPO}/commits/{SHA}");
    vec![
        format!("GET {commit}/check-runs?filter=latest&per_page=100&page=1"),
        format!("GET {commit}/check-suites?per_page=100&page=1"),
        format!("GET {commit}/status?per_page=100&page=1"),
        "POST /graphql".to_owned(),
    ]
}

fn steer_reads() -> Vec<String> {
    vec![
        format!("GET /repos/{REPO}/issues/{PR}"),
        format!("GET /repos/{REPO}/issues/{PR}/comments?per_page=100&page=1"),
        format!("GET /repos/{REPO}/pulls/{PR}/comments?per_page=100&page=1"),
        format!("GET /repos/{REPO}/pulls/{PR}/reviews?per_page=100&page=1"),
    ]
}

fn mint_requests() -> Vec<String> {
    vec![
        format!("GET /repos/{REPO}/installation"),
        "POST /app/installations/4242/access_tokens".to_owned(),
    ]
}

#[tokio::test]
async fn a_landing_on_develop_sends_one_squash_put_with_the_keepers_merge_token() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let server = Responder::start().await;
    script_passing(&server, SHA);
    server.reply(200, pull(false));
    script_checks(&server, false, SHA);
    script_mint(&server, MERGE_TOKEN);
    server.reply(
        200,
        r#"{"sha": "6dcb09b5b57875f334f61aebed695e2e4193db5e", "merged": true, "message": "m"}"#,
    );
    server.reply(200, pull(true));
    let outcome = run(&home, &server, &request(&home, &repository)).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stderr, "");
    assert_eq!(
        outcome.stdout,
        format!(
            "merged #{PR} at {SHA}\nmerge_commit_sha: {MERGE_COMMIT}\nmerged_by: {}\n\
             merged_at: 2026-12-02T10:00:00Z\ncloses: #{PR}\n",
            keeper_login()
        )
    );
    let pull_read = format!("GET /repos/{REPO}/pulls/{PR}");
    let mut expected = mint_requests();
    expected.push(pull_read.clone());
    expected.push("POST /graphql".to_owned());
    expected.extend(check_reads());
    expected.extend(mint_requests());
    expected.extend(steer_reads());
    expected.push(pull_read.clone());
    expected.extend(check_reads());
    expected.extend(steer_reads());
    expected.extend(mint_requests());
    expected.push(format!("PUT /repos/{REPO}/pulls/{PR}/merge"));
    expected.push(pull_read);
    assert_eq!(outcome.summary(), expected);
    let puts = outcome.puts();
    assert_eq!(puts.len(), 1);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&puts[0].body).unwrap(),
        serde_json::json!({
            "merge_method": "squash", "sha": SHA, "commit_title": format!("feat(core): land seven (#{PR})"),
        })
    );
    assert_eq!(
        puts[0].header("authorization"),
        Some(format!("Bearer {MERGE_TOKEN}").as_str())
    );
    // The merge token asks for the merge's permissions only.
    let mint_bodies: Vec<serde_json::Value> = outcome
        .requests
        .iter()
        .filter(|request| request.path.ends_with("/access_tokens"))
        .map(|request| serde_json::from_str(&request.body).unwrap())
        .collect();
    assert_eq!(
        mint_bodies[2]["permissions"],
        serde_json::json!({"contents": "write", "pull_requests": "write", "metadata": "read"})
    );
    assert_eq!(
        mint_bodies[1]["permissions"],
        serde_json::json!({"issues": "read", "metadata": "read"})
    );
}

#[tokio::test]
async fn a_dry_run_sends_no_put_and_no_mutation() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let server = Responder::start().await;
    script_passing(&server, SHA);
    let request = land::Request {
        dry_run: true,
        ..request(&home, &repository)
    };
    let outcome = run(&home, &server, &request).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!("#{PR} at {SHA} passes every check; nothing merged (--dry-run)\n")
    );
    assert!(outcome.puts().is_empty());
    assert_eq!(outcome.mutations(), 0);
    assert_eq!(outcome.mints(), 2);
}

#[tokio::test]
async fn a_refusal_prints_one_refused_line_each_and_exits_1() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let server = Responder::start().await;
    script_passing(&server, "c".repeat(40).as_str());
    let outcome = run(&home, &server, &request(&home, &repository)).await;
    assert_eq!(outcome.code, FAILED);
    assert_eq!(outcome.stdout, "");
    let lines: Vec<&str> = outcome.stderr.lines().collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(
        lines[0].starts_with(&format!("{PREFIX}refused: ")),
        "{lines:?}"
    );
    assert_eq!(lines[1], format!("{PREFIX}#{PR} was not merged"));
    assert!(outcome.puts().is_empty());
}

#[tokio::test]
async fn a_refused_merge_call_exits_1_saying_nothing_was_merged() {
    // The kill switch: the keeper off the bypass list, GitHub refuses the merge with a 405.
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let server = Responder::start().await;
    script_passing(&server, SHA);
    server.reply(200, pull(false));
    script_checks(&server, false, SHA);
    script_mint(&server, MERGE_TOKEN);
    server.reply(405, r#"{"message": "Pull Request is not mergeable"}"#);
    let outcome = run(&home, &server, &request(&home, &repository)).await;
    assert_eq!(outcome.code, FAILED, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.puts().len(), 1);
    assert!(
        outcome.stderr.contains("nothing was merged"),
        "{}",
        outcome.stderr
    );
    assert!(
        outcome
            .stderr
            .ends_with(&format!("{PREFIX}#{PR} was not merged\n"))
    );
}

#[tokio::test]
async fn a_renamed_keeper_passes_at_the_commit_that_renames_it_in_merge_apps() {
    let home = Home::new();
    home.put_key("acme-keeper", "Iv23liAcmeKeeper", private_key());
    home.put_config("keeper-app.json", 9, "acme-keeper", "Iv23liAcmeKeeper");
    let repository = repository();
    // At the commit that still names the old slug: refused before GitHub.
    let server = Responder::start().await;
    let outcome = run(&home, &server, &request(&home, &repository)).await;
    assert_eq!(outcome.code, REFUSED, "stderr {:?}", outcome.stderr);
    assert!(outcome.requests.is_empty());
    assert!(outcome.stderr.contains("acme-keeper"), "{}", outcome.stderr);
    // At the commit that renames it: the dry run goes on to GitHub and passes, its steer read
    // by the renamed keeper's login.
    let server = Responder::start().await;
    script_mint(&server, READ_TOKEN);
    server.reply(200, pull(false));
    server.reply(200, NO_THREADS);
    server.reply(200, runs());
    server.reply(200, suites());
    server.reply(200, STATUSES);
    server.reply(200, NO_THREADS);
    script_mint(&server, ISSUES_TOKEN);
    server.reply(200, issue());
    server.reply(
        200,
        comments(SHA).replace(&keeper_login(), "acme-keeper[bot]"),
    );
    server.reply(200, "[]");
    server.reply(200, "[]");
    let request = land::Request {
        base: repository.renamed.clone(),
        dry_run: true,
        ..request(&home, &repository)
    };
    let outcome = run(&home, &server, &request).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
}

/// Asserts a refusal before GitHub: exit 2, nothing on stdout, one line on stderr, and no
/// request sent, so nothing minted.
fn assert_refused_early(outcome: &Outcome) {
    assert_eq!(outcome.code, REFUSED, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    assert!(
        outcome.stderr.starts_with(PREFIX) && outcome.stderr.matches('\n').count() == 1,
        "stderr {:?}",
        outcome.stderr
    );
    assert!(outcome.requests.is_empty(), "{:?}", outcome.summary());
}

#[tokio::test]
async fn every_usage_error_exits_2_with_nothing_minted() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let base = || request(&home, &repository);
    let cases = [
        land::Request {
            sha: SHA.to_uppercase(),
            ..base()
        },
        land::Request {
            sha: "abc1234".to_owned(),
            ..base()
        },
        land::Request { pr: 0, ..base() },
        land::Request {
            base: String::new(),
            ..base()
        },
        land::Request {
            base: "--all".to_owned(),
            ..base()
        },
        land::Request {
            issue: None,
            ..base()
        },
        land::Request {
            repo: String::new(),
            ..base()
        },
        land::Request {
            repo: "widgets".to_owned(),
            ..base()
        },
        land::Request {
            retry_delay: -1.0,
            ..base()
        },
    ];
    for request in cases {
        let server = Responder::start().await;
        assert_refused_early(&run(&home, &server, &request).await);
    }
}

#[tokio::test]
async fn every_config_refusal_exits_2_with_nothing_minted() {
    let repository = repository();
    // The keeper config is the bee's file.
    let home = Home::new();
    let server = Responder::start().await;
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let bee = home.config("bee-app.json");
    let code = land::run(
        &request(&home, &repository),
        &source(&home, &server),
        |name: &str| (name == "MSW_KEEPER_CONFIG").then(|| bee.clone().into_os_string()),
        home.key_env(),
        &mut stdout,
        &mut stderr,
    )
    .await;
    assert_eq!(code, REFUSED);
    assert!(server.requests().is_empty());
    // The keeper config names the bee's slug, a malformed slug, or is missing.
    for slug in [Some(BEE_SLUG), Some("bad slug!"), None] {
        let home = Home::new();
        if let Some(slug) = slug {
            home.put_config("keeper-app.json", 2, slug, "Iv23liKeeperTokenTest");
        }
        let server = Responder::start().await;
        assert_refused_early(&run(&home, &server, &request(&home, &repository)).await);
    }
    // No bee config loads.
    let home = Home::new();
    home.put_keeper();
    std::fs::remove_file(home.config("bee-app.json")).unwrap();
    let server = Responder::start().await;
    let outcome = run(&home, &server, &request(&home, &repository)).await;
    assert_refused_early(&outcome);
    assert!(outcome.stderr.contains("bee"), "{}", outcome.stderr);
    // A keeper config with no keychain_service, and a bee config with a malformed slug.
    let home = Home::new();
    home.put_keeper();
    let keeper = home.config("keeper-app.json");
    let mut config: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&keeper).unwrap()).unwrap();
    config.as_object_mut().unwrap().remove("keychain_service");
    std::fs::write(&keeper, config.to_string()).unwrap();
    let server = Responder::start().await;
    assert_refused_early(&run(&home, &server, &request(&home, &repository)).await);
    let home = Home::new();
    home.put_keeper();
    home.put_config("bee-app.json", 1, "acme bee", "Iv23liBeeTokenTest");
    let server = Responder::start().await;
    assert_refused_early(&run(&home, &server, &request(&home, &repository)).await);
    // A bee config MSW_APP_CONFIG names that does not load, though the default one would.
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let missing = home.path().join("no-bee.json");
    let code = land::run(
        &request(&home, &repository),
        &source(&home, &server),
        |name: &str| (name == "MSW_APP_CONFIG").then(|| missing.clone().into_os_string()),
        home.key_env(),
        &mut stdout,
        &mut stderr,
    )
    .await;
    assert_eq!(code, REFUSED);
    assert!(stdout.is_empty());
    assert!(
        String::from_utf8(stderr)
            .unwrap()
            .contains("bee App config")
    );
    assert!(server.requests().is_empty());
    // A config with no merge.apps, and a --base naming no revision.
    let home = Home::new();
    home.put_keeper();
    for base in [repository.bare.clone(), "nowhere".to_owned()] {
        let server = Responder::start().await;
        let request = land::Request {
            base,
            ..request(&home, &repository)
        };
        assert_refused_early(&run(&home, &server, &request).await);
    }
    // A setup file that does not name the repository.
    let server = Responder::start().await;
    let request = land::Request {
        repo: "acme/gadgets".to_owned(),
        ..request(&home, &repository)
    };
    assert_refused_early(&run(&home, &server, &request).await);
}

#[test]
fn the_binary_refuses_bad_usage_with_exit_2_and_leaves_tmpdir_empty() {
    let home = Home::new();
    let tmp = temp_dir();
    let tmp_path = tmp.path().as_os_str().to_owned();
    let home_path = home.path().as_os_str().to_owned();
    let setup = setup_file(&home);
    let setup = setup.to_str().unwrap();
    let vars = [("TMPDIR", &tmp_path), ("HOME", &home_path)];
    for args in [
        // No --base.
        vec![
            "tool", "land", "7", "--repo", REPO, "--setup", setup, "--sha", SHA, "--issue", "7",
        ],
        // No --sha.
        vec![
            "tool", "land", "7", "--repo", REPO, "--setup", setup, "--base", "HEAD", "--issue", "7",
        ],
        // PR 0.
        vec![
            "tool", "land", "0", "--repo", REPO, "--setup", setup, "--base", "HEAD", "--sha", SHA,
            "--issue", "7",
        ],
        // No --issue outside --glossary.
        vec![
            "tool", "land", "7", "--repo", REPO, "--setup", setup, "--base", "HEAD", "--sha", SHA,
        ],
        // No keeper config: refused before GitHub.
        vec![
            "tool", "land", "7", "--repo", REPO, "--setup", setup, "--base", "HEAD", "--sha", SHA,
            "--issue", "7",
        ],
    ] {
        let output = binary(&args, &vars);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn a_landing_with_artefacts_mints_no_issues_write_token() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let server = Responder::start().await;
    let address = "---\nstatus: complete\nartefact: address\nquestions: []\nreason: ''\n\
        responses:\n  - { finding: F1, response: fixed, commit: abc1234, detail: Fixed. }\n\
        ---\n# Address round 1: land\n";
    script_mint(&server, READ_TOKEN);
    server.reply(200, pull(false));
    script_mint(&server, ISSUES_TOKEN);
    server.reply(
        200,
        serde_json::json!({"artifact": {"name": "address 1", "body": address}}).to_string(),
    );
    server.reply(200, NO_THREADS);
    script_checks(&server, false, SHA);
    let request = land::Request {
        address: vec![3],
        dry_run: true,
        ..request(&home, &repository)
    };
    let outcome = run(&home, &server, &request).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert!(
        outcome
            .summary()
            .contains(&format!("GET /repos/{REPO}/issues/{PR}/artifacts/3")),
        "{:?}",
        outcome.summary()
    );
    let mints: Vec<serde_json::Value> = outcome
        .requests
        .iter()
        .filter(|request| request.path.ends_with("/access_tokens"))
        .map(|request| serde_json::from_str(&request.body).unwrap())
        .collect();
    assert_eq!(mints.len(), 2);
    for mint in &mints {
        assert_ne!(mint["permissions"]["issues"], "write", "{mint}");
    }
    assert_eq!(
        mints[1]["permissions"],
        serde_json::json!({"issues": "read", "metadata": "read"})
    );
}

#[tokio::test]
async fn a_thread_write_refused_forbidden_exits_1_merging_nothing() {
    // The keeper resolves the bee's thread of a fixed finding with the merge's permission set;
    // GitHub refusing it FORBIDDEN stops the landing before any check or merge.
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let server = Responder::start().await;
    let address = "---\nstatus: complete\nartefact: address\nquestions: []\nreason: ''\n\
        responses:\n  - { finding: F1, response: fixed, commit: abc1234, detail: Fixed. }\n\
        ---\n# Address round 1: land\n";
    let threads = serde_json::json!({"data": {"repository": {"pullRequest": {"reviewThreads": {
        "nodes": [{"id": "PRRT_1", "isResolved": false, "comments": {"nodes": [
            {"body": "🟠 **F1 · major** (round 1): It breaks.", "author": {"login": BEE_SLUG}},
        ]}}],
        "pageInfo": {"hasNextPage": false, "endCursor": null},
    }}}}});
    script_mint(&server, READ_TOKEN);
    server.reply(200, pull(false));
    script_mint(&server, ISSUES_TOKEN);
    server.reply(
        200,
        serde_json::json!({"artifact": {"name": "address 1", "body": address}}).to_string(),
    );
    server.reply(200, threads.to_string());
    script_mint(&server, THREAD_TOKEN);
    server.reply(
        200,
        r#"{"data": {"node": {"isResolved": false, "comments": {"nodes": [{"body": "**F1 · major**"}]}}}}"#,
    );
    server.reply(
        200,
        r#"{"data": null, "errors": [{"type": "FORBIDDEN", "message": "Resource not accessible by integration"}]}"#,
    );
    let request = land::Request {
        address: vec![3],
        ..request(&home, &repository)
    };
    let outcome = run(&home, &server, &request).await;
    assert_eq!(outcome.code, FAILED, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    assert!(outcome.puts().is_empty());
    assert_eq!(outcome.mutations(), 1);
    let last = outcome.requests.last().unwrap();
    assert!(
        last.body.contains("resolveReviewThread"),
        "the landing went on after the refused write: {:?}",
        outcome.summary()
    );
    let mints: Vec<serde_json::Value> = outcome
        .requests
        .iter()
        .filter(|request| request.path.ends_with("/access_tokens"))
        .map(|request| serde_json::from_str(&request.body).unwrap())
        .collect();
    assert_eq!(mints.len(), 3);
    assert_eq!(
        mints[2]["permissions"],
        serde_json::json!({"pull_requests": "write", "contents": "write", "metadata": "read"})
    );
}

#[tokio::test]
async fn a_landing_skips_keeper_runs_outside_required_checks_at_base() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let merge_row = format!("apps: [{KEEPER_SLUG}] }}");
    assert!(REPO_CONFIG.contains(&merge_row));
    let required = commit(
        repository.dir.path(),
        &REPO_CONFIG.replace(
            &merge_row,
            &format!("apps: [{KEEPER_SLUG}], required_checks: [mintswarm/cla] }}"),
        ),
    );
    // A keeper run still in progress, outside the list, in a keeper suite still running.
    let runs = serde_json::json!({"total_count": 3, "check_runs": [
        {"id": 1, "name": "gates", "status": "completed", "conclusion": "success",
         "app": {"slug": "github-actions"}, "check_suite": {"id": 70}},
        {"id": 2, "name": "rust-lint", "status": "completed", "conclusion": "success",
         "app": {"slug": "github-actions"}, "check_suite": {"id": 70}},
        {"id": 3, "name": "mintswarm/review", "status": "in_progress", "conclusion": null,
         "app": {"slug": KEEPER_SLUG}, "check_suite": {"id": 80}},
    ]})
    .to_string();
    let suites = serde_json::json!({"total_count": 2, "check_suites": [
        {"id": 70, "app": {"slug": "github-actions"}, "status": "completed",
         "conclusion": "success", "latest_check_runs_count": 2},
        {"id": 80, "app": {"slug": KEEPER_SLUG}, "status": "in_progress",
         "conclusion": null, "latest_check_runs_count": 1},
    ]})
    .to_string();
    let server = Responder::start().await;
    script_mint(&server, READ_TOKEN);
    server.reply(200, pull(false));
    server.reply(200, NO_THREADS);
    server.reply(200, runs);
    server.reply(200, suites);
    server.reply(200, STATUSES);
    server.reply(200, NO_THREADS);
    script_mint(&server, ISSUES_TOKEN);
    server.reply(200, issue());
    server.reply(200, comments(SHA));
    server.reply(200, "[]");
    server.reply(200, "[]");
    let request = land::Request {
        base: required,
        dry_run: true,
        ..request(&home, &repository)
    };
    let outcome = run(&home, &server, &request).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert!(outcome.puts().is_empty());
}
