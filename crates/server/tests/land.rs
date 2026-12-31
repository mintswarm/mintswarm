//! `mintswarm-server tool land` against a scripted GitHub and a temporary git repository whose
//! commits hold `.mintswarm/config.yaml`: a landing on work branch `develop` of `acme/widgets`
//! sends one squash `PUT` authorised by the keeper's merge token, a dry run sends no `PUT` and
//! no mutation, a refusal prints one `refused:` line per refusal, and every usage and config
//! refusal exits 2 with nothing sent. No token or key reaches the output. The merge row read at
//! `--base` reaches the check guard: a keeper run outside its `required_checks` passes. The
//! setup file's `required_ci` names the CI checks the guard requires, `gates` when absent. After a
//! merge the head branch is read with a read-only repository token and printed as `deleted`,
//! `kept at SHA` or `unknown (...)`, a refused read never counting as a deletion. Right before
//! the `PUT`, after the merge token's mint, a pipeline pull request's head gets
//! `mintswarm/landing` at `success` with a check-run token, unless the keeper's run is already
//! `success`; a refused merge sets it back, and a refused post sends no `PUT`. Before the merge
//! token's mint the pull request's commits are read, and the `PUT` sends their rebuilt list as
//! `commit_message` beside `commit_title`.
//!
//! These carry the token and config cases of the retired Python landing script's selftest: the bee's file or
//! slug as the keeper's config, a slug not in merge.apps at `--base`, a malformed slug, no
//! keeper config, no bee config, a config with no merge.apps, a `--base` naming no revision,
//! no `--base`, a bad or short sha, PR 0, no `--sha`, no `--issue` outside `--glossary`, an
//! empty or malformed repository (now `--repo`), the renamed keeper of "an App rename is a slug
//! edit", the kill switch, the token in no output, and TMPDIR left empty.
//!
//! With `--judged N` it approves and lands in the maintainer's place: the record and the pull
//! request are read and checked first, and only then the review (minted with `pull_requests`
//! write and `metadata` read), the approval steer and the merge are sent, in that order; a dry
//! run and a refusal send no write, and a config at `--base` that gives no judged landing
//! policy is refused before GitHub.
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
use mintswarm_server::comment;
use mintswarm_server::land::{self, FAILED, REFUSED};
use mintswarm_server::records::RecordArgs;
use support::{
    BEE_SLUG, Home, KEEPER_APP_ID, KEEPER_SLUG, assert_no_leak, binary, pem_body, private_key,
    script_mint, temp_dir, windows,
};

const REPO: &str = "acme/widgets";
const PR: u64 = 7;
const SHA: &str = "0123456789abcdef0123456789abcdef01234567";
const READ_TOKEN: &str = "ghs_ReadT0kenForTheKeeper0123456789";
const ISSUES_TOKEN: &str = "ghs_IssuesT0kenForTheKeeper012345678";
const MERGE_TOKEN: &str = "ghs_MergeT0kenForTheKeeper0123456789";
const THREAD_TOKEN: &str = "ghs_ThreadT0kenForTheKeeper012345678";
const REPO_TOKEN: &str = "ghs_RepoT0kenForTheKeeper01234567890";
const CHECKS_TOKEN: &str = "ghs_ChecksT0kenForTheKeeper012345678";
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
    setup_file_named(home, "project-setup.yaml", "")
}

/// The setup file with `extra` appended to the repository entry, as `, key: value`, written to
/// `name` in the home.
fn setup_file_named(home: &Home, name: &str, extra: &str) -> PathBuf {
    let path = home.path().join(name);
    std::fs::write(
        &path,
        format!(
            "project: widgets\n\
             repositories:\n  - {{ repo_key: widgets, repo: {REPO}, work_branch: develop{extra} }}\n\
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
    let setup = setup_file(home);
    land::Request {
        pr: PR,
        repo: REPO.to_owned(),
        records: RecordArgs {
            config: None,
            project_setup: Some(setup.clone()),
        },
        setup,
        base: repository.first.clone(),
        sha: SHA.to_owned(),
        issue: Some(PR),
        address: Vec::new(),
        review: Vec::new(),
        glossary: false,
        judged: None,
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
        REPO_TOKEN.to_owned(),
        CHECKS_TOKEN.to_owned(),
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
/// pull request conversation's mint when `mint`, the comments, inline comments and reviews.
fn script_checks(server: &Responder, mint: bool, approved: &str) {
    script_checks_with(server, mint, approved, runs());
}

/// [`script_checks`] with the check runs `runs`.
fn script_checks_with(server: &Responder, mint: bool, approved: &str, runs: String) {
    server.reply(200, runs);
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

/// The permission set the pull request conversation's read mints: issues, pull requests and
/// metadata read.
fn conversation_set() -> serde_json::Value {
    serde_json::json!({"issues": "read", "metadata": "read", "pull_requests": "read"})
}

fn mint_requests() -> Vec<String> {
    vec![
        format!("GET /repos/{REPO}/installation"),
        "POST /app/installations/4242/access_tokens".to_owned(),
    ]
}

/// The head branch read after a merge.
fn head_branch_read() -> String {
    format!("GET /repos/{REPO}/branches/mintswarm/{PR}-land")
}

/// The base branch read that confirms a missing head branch.
fn base_branch_read() -> String {
    format!("GET /repos/{REPO}/branches/develop")
}

/// A branch as GitHub answers its read, at `sha`.
fn branch(name: &str, sha: &str) -> String {
    serde_json::json!({"name": name, "commit": {"sha": sha}}).to_string()
}

/// Scripts the head branch reads of a merge whose branch GitHub deleted: the repository-read
/// mint, the head read finding nothing, the base read, and the confirming head read.
fn script_deleted(server: &Responder) {
    script_mint(server, REPO_TOKEN);
    server.reply(404, r#"{"message": "Branch not found"}"#);
    server.reply(200, branch("develop", MERGE_COMMIT));
    server.reply(404, r#"{"message": "Branch not found"}"#);
}

/// The requests of [`script_deleted`].
fn deleted_reads() -> Vec<String> {
    let mut reads = mint_requests();
    reads.extend([head_branch_read(), base_branch_read(), head_branch_read()]);
    reads
}

/// The merged lines `tool land` prints before `head_branch:`.
fn merged_lines() -> String {
    format!(
        "merged #{PR} at {SHA}\nmerge_commit_sha: {MERGE_COMMIT}\nmerged_by: {}\n\
         merged_at: 2026-12-02T10:00:00Z\ncloses: #{PR}\n",
        keeper_login()
    )
}

/// The keeper's own `mintswarm/landing` run `id` on the head, completed with `conclusion`, as
/// GitHub lists it.
fn landing_run(id: u64, conclusion: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id, "name": "mintswarm/landing", "status": "completed", "conclusion": conclusion,
        "app": {"slug": KEEPER_SLUG}, "check_suite": {"id": 80},
        "output": {"title": "Action required", "summary": "Waiting.", "annotations_count": 0},
    })
}

/// The keeper's lookup of its own `mintswarm/landing` run on the head, before a write.
fn landing_lookup() -> String {
    format!(
        "GET /repos/{REPO}/commits/{SHA}/check-runs?check_name=mintswarm%2Flanding&app_id=\
         {KEEPER_APP_ID}&filter=latest"
    )
}

/// Scripts the success post: the check-run token's mint, the lookup, listing the keeper's run
/// `existing` at `action_required` or none, and the create or the update.
fn script_success_post(server: &Responder, existing: Option<u64>) {
    script_mint(server, CHECKS_TOKEN);
    let written = serde_json::json!({
        "id": existing.unwrap_or(31), "status": "completed", "conclusion": "success",
        "output": {"title": "Passed", "summary": "Approved.", "annotations_count": 0},
    })
    .to_string();
    match existing {
        Some(id) => {
            server.reply(
                200,
                serde_json::json!({"total_count": 1, "check_runs": [landing_run(id, "action_required")]})
                    .to_string(),
            );
            server.reply(200, written);
        }
        None => {
            server.reply(200, r#"{"total_count": 0, "check_runs": []}"#);
            server.reply(201, written);
        }
    }
}

/// The requests of [`script_success_post`].
fn success_post_requests(existing: Option<u64>) -> Vec<String> {
    let mut requests = mint_requests();
    requests.push(landing_lookup());
    requests.push(match existing {
        Some(id) => format!("PATCH /repos/{REPO}/check-runs/{id}"),
        None => format!("POST /repos/{REPO}/check-runs"),
    });
    requests
}

/// Scripts the rollback after a refused merge call: the lookup listing the posted run, as the
/// keeper's success post left it, external id included, and its update.
fn script_restore(server: &Responder) {
    server.reply_from(200, |requests| {
        let post = requests
            .iter()
            .rfind(|request| request.method == "POST" && request.path.ends_with("/check-runs"))
            .unwrap();
        let post: serde_json::Value = serde_json::from_str(&post.body).unwrap();
        let mut posted = landing_run(31, "success");
        posted["external_id"] = post["external_id"].clone();
        posted["output"]["title"] = post["output"]["title"].clone();
        posted["output"]["summary"] = post["output"]["summary"].clone();
        serde_json::json!({"total_count": 1, "check_runs": [posted]}).to_string()
    });
    server.reply(
        200,
        serde_json::json!({
            "id": 31, "status": "completed", "conclusion": "action_required",
            "output": {"title": "Action required", "summary": "Set back.", "annotations_count": 0},
        })
        .to_string(),
    );
}

/// The permissions of the check-run token.
fn checks_write_set() -> serde_json::Value {
    serde_json::json!({"checks": "write", "metadata": "read"})
}

/// One commit of pull request 7 as GitHub lists it, by `name` with `message`.
fn pull_commit(sha: char, name: &str, message: &str) -> serde_json::Value {
    let identity = serde_json::json!({
        "name": name, "email": format!("{}@example.com", name.to_lowercase()),
        "date": "2026-12-01T09:00:00Z",
    });
    serde_json::json!({
        "sha": sha.to_string().repeat(40),
        "commit": {
            "author": identity, "committer": identity, "message": message,
            "verification": {"verified": false},
        },
        "author": null, "committer": null,
    })
}

/// The squash message the commits of [`script_commits`] give.
const SQUASH_MESSAGE: &str = "* feat(core): land seven\n\n* fix(core): land it right\n\n\
    ---------\n\nCo-authored-by: Ann <ann@example.com>\nCo-authored-by: Bob <bob@example.com>";

/// Scripts the read of the pull request's commits before the merge token's mint: the list of
/// two commits, then the pull request's own count, with the read token already held.
fn script_commits(server: &Responder) {
    server.reply(
        200,
        serde_json::json!([
            pull_commit('a', "Ann", "feat(core): land seven"),
            pull_commit('b', "Bob", "fix(core): land it right"),
        ])
        .to_string(),
    );
    let mut counted: serde_json::Value = serde_json::from_str(&pull(false)).unwrap();
    counted["commits"] = 2.into();
    server.reply(200, counted.to_string());
}

/// The requests of [`script_commits`].
fn commits_reads() -> Vec<String> {
    vec![
        format!("GET /repos/{REPO}/pulls/{PR}/commits?per_page=100&page=1"),
        format!("GET /repos/{REPO}/pulls/{PR}"),
    ]
}

/// Scripts a plain landing up to the merge's read-back, the head branch reads left to the caller.
fn script_merge(server: &Responder) {
    script_passing(server, SHA);
    server.reply(200, pull(false));
    script_checks(server, false, SHA);
    script_commits(server);
    script_mint(server, MERGE_TOKEN);
    script_success_post(server, None);
    server.reply(
        200,
        format!(r#"{{"sha": "{MERGE_COMMIT}", "merged": true, "message": "m"}}"#),
    );
    server.reply(200, pull(true));
}

/// The permissions each token minted after the merge's asked for.
fn post_merge_mints(outcome: &Outcome) -> Vec<serde_json::Value> {
    let merge = outcome
        .requests
        .iter()
        .position(|request| request.method == "PUT")
        .unwrap();
    outcome.requests[merge..]
        .iter()
        .filter(|request| request.path.ends_with("/access_tokens"))
        .map(|request| {
            serde_json::from_str::<serde_json::Value>(&request.body).unwrap()["permissions"].clone()
        })
        .collect()
}

fn repo_read_set() -> serde_json::Value {
    serde_json::json!({"contents": "read", "metadata": "read"})
}

#[tokio::test]
async fn a_head_branch_gone_after_the_merge_prints_deleted() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let server = Responder::start().await;
    script_merge(&server);
    script_deleted(&server);
    let outcome = run(&home, &server, &request(&home, &repository)).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!("{}head_branch: deleted\n", merged_lines())
    );
    let summary = outcome.summary();
    assert_eq!(summary[summary.len() - 5..], deleted_reads()[..]);
    assert_eq!(post_merge_mints(&outcome), vec![repo_read_set()]);
}

#[tokio::test]
async fn a_head_branch_still_there_prints_kept_at_its_sha() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let server = Responder::start().await;
    script_merge(&server);
    script_mint(&server, REPO_TOKEN);
    for _ in 0..6 {
        server.reply(200, branch(&format!("mintswarm/{PR}-land"), SHA));
    }
    let outcome = run(&home, &server, &request(&home, &repository)).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!("{}head_branch: kept at {SHA}\n", merged_lines())
    );
    let reads = outcome
        .summary()
        .iter()
        .filter(|line| **line == head_branch_read())
        .count();
    assert_eq!(reads, 6);
    assert!(!outcome.summary().contains(&base_branch_read()));
    assert_eq!(post_merge_mints(&outcome), vec![repo_read_set()]);
}

#[tokio::test]
async fn a_gone_head_branch_with_a_refused_base_read_prints_unknown() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let server = Responder::start().await;
    script_merge(&server);
    script_mint(&server, REPO_TOKEN);
    server.reply(404, r#"{"message": "Branch not found"}"#);
    server.reply(
        403,
        r#"{"message": "Resource not accessible by integration"}"#,
    );
    let outcome = run(&home, &server, &request(&home, &repository)).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    let last = outcome.stdout.lines().last().unwrap();
    assert!(last.starts_with("head_branch: unknown ("), "{last}");
    assert!(outcome.stdout.starts_with(&merged_lines()));
    let summary = outcome.summary();
    assert_eq!(
        summary[summary.len() - 2..],
        [head_branch_read(), base_branch_read()]
    );
    assert_eq!(post_merge_mints(&outcome), vec![repo_read_set()]);
}

#[tokio::test]
async fn a_refused_repository_read_mint_prints_unknown_never_deleted() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let server = Responder::start().await;
    script_merge(&server);
    // Every repository-read mint is refused: the head read and the base read alike.
    for _ in 0..2 {
        server.reply(200, r#"{"id": 4242}"#);
        server.reply(
            422,
            r#"{"message": "The permissions requested are not granted to this installation."}"#,
        );
    }
    let outcome = run(&home, &server, &request(&home, &repository)).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    let last = outcome.stdout.lines().last().unwrap();
    assert!(last.starts_with("head_branch: unknown ("), "{last}");
    assert!(!outcome.summary().contains(&head_branch_read()));
    assert!(!outcome.summary().contains(&base_branch_read()));
    assert_eq!(
        post_merge_mints(&outcome),
        vec![repo_read_set(), repo_read_set()]
    );
}

#[tokio::test]
async fn a_refused_first_mint_then_a_granted_one_reads_the_head_with_the_granted_token() {
    // The head read's mint is refused, the base read's is granted, and the confirming head read
    // reuses that token: the branch, still there, is kept, never taken for deleted.
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let server = Responder::start().await;
    script_merge(&server);
    server.reply(200, r#"{"id": 4242}"#);
    server.reply(
        422,
        r#"{"message": "The permissions requested are not granted to this installation."}"#,
    );
    script_mint(&server, REPO_TOKEN);
    server.reply(200, branch("develop", MERGE_COMMIT));
    server.reply(200, branch(&format!("mintswarm/{PR}-land"), SHA));
    let outcome = run(&home, &server, &request(&home, &repository)).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!("{}head_branch: kept at {SHA}\n", merged_lines())
    );
    let summary = outcome.summary();
    assert_eq!(
        summary[summary.len() - 2..],
        [base_branch_read(), head_branch_read()]
    );
    // One refused mint and one granted: the confirming read minted nothing.
    assert_eq!(
        post_merge_mints(&outcome),
        vec![repo_read_set(), repo_read_set()]
    );
    let branch_reads: Vec<&Request> = outcome
        .requests
        .iter()
        .filter(|request| request.path.contains("/branches/"))
        .collect();
    assert_eq!(branch_reads.len(), 2);
    for read in branch_reads {
        assert_eq!(
            read.header("authorization"),
            Some(format!("Bearer {REPO_TOKEN}").as_str())
        );
    }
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
    script_commits(&server);
    script_mint(&server, MERGE_TOKEN);
    script_success_post(&server, None);
    server.reply(
        200,
        r#"{"sha": "6dcb09b5b57875f334f61aebed695e2e4193db5e", "merged": true, "message": "m"}"#,
    );
    server.reply(200, pull(true));
    script_deleted(&server);
    let outcome = run(&home, &server, &request(&home, &repository)).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stderr, "");
    assert_eq!(
        outcome.stdout,
        format!("{}head_branch: deleted\n", merged_lines())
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
    expected.extend(commits_reads());
    expected.extend(mint_requests());
    expected.extend(success_post_requests(None));
    expected.push(format!("PUT /repos/{REPO}/pulls/{PR}/merge"));
    expected.push(pull_read);
    expected.extend(deleted_reads());
    assert_eq!(outcome.summary(), expected);
    let puts = outcome.puts();
    assert_eq!(puts.len(), 1);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&puts[0].body).unwrap(),
        serde_json::json!({
            "merge_method": "squash", "sha": SHA, "commit_title": format!("feat(core): land seven (#{PR})"),
            "commit_message": SQUASH_MESSAGE,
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
    // The success post asks for the check-run write set, then the head branch is read with a
    // read-only repository token.
    assert_eq!(mint_bodies[3]["permissions"], checks_write_set());
    assert_eq!(mint_bodies[4]["permissions"], repo_read_set());
    // The pull request's conversation is read with its own set.
    assert_eq!(mint_bodies[1]["permissions"], conversation_set());
    // A plain landing never asks for the review token's permission set.
    let review_set = serde_json::json!({"pull_requests": "write", "metadata": "read"});
    assert!(
        mint_bodies
            .iter()
            .all(|mint| mint["permissions"] != review_set),
        "{mint_bodies:?}"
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
    script_commits(&server);
    script_mint(&server, MERGE_TOKEN);
    script_success_post(&server, None);
    server.reply(405, r#"{"message": "Pull Request is not mergeable"}"#);
    script_restore(&server);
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

/// A setup file in which [`REPO`] is the code repository and the locator of the source tracker
/// `upstream`, whose target is the tracking decision tracker `home` on `acme/home`.
fn source_setup_file(home: &Home) -> PathBuf {
    let path = home.path().join("source-project-setup.yaml");
    std::fs::write(
        &path,
        format!(
            "project: widgets\n\
             repositories:\n  - {{ repo_key: widgets, repo: {REPO}, work_branch: develop }}\n\
             trackers:\n  - {{ tracker_key: home, repo: acme/home, mapping: default }}\n  \
             - {{ tracker_key: upstream, repo: {REPO}, role: source, mapping: default, target: home }}\n\
             locations:\n  definitions: {{ repo: {REPO}, ref: develop, path: \".mintswarm\" }}\n  \
             settings: {{ repo: {REPO}, ref: develop, path: \".mintswarm\" }}\n\
             memories: {{ backend: github-branch, repo: {REPO}, branch: mem }}\n\
             decision_tracker: home\n"
        ),
    )
    .unwrap();
    path
}

#[tokio::test]
async fn a_source_trackers_repository_is_refused_before_anything_is_minted() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let setup = source_setup_file(&home);
    for request in [
        land::Request {
            setup: setup.clone(),
            ..request(&home, &repository)
        },
        land::Request {
            setup: setup.clone(),
            ..judged_request(&home, &repository)
        },
        land::Request {
            setup: setup.clone(),
            repo: REPO.to_uppercase(),
            ..request(&home, &repository)
        },
    ] {
        let server = Responder::start().await;
        let outcome = run(&home, &server, &request).await;
        assert_refused_early(&outcome);
        assert!(
            outcome.stderr.contains("`upstream`"),
            "stderr {:?}",
            outcome.stderr
        );
    }
}

#[tokio::test]
async fn a_glossary_landing_on_a_source_trackers_repository_is_not_refused_by_its_role() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let server = Responder::start().await;
    // The setup names REPO both as the source tracker `upstream` and as a code repository, and
    // is the records too, as the dogfood callers pass it.
    let setup = source_setup_file(&home);
    // The sources' resolution: a metadata token, then REPO's parent, no fork.
    script_mint(&server, READ_TOKEN);
    server.reply(
        200,
        serde_json::json!({"full_name": REPO, "fork": false}).to_string(),
    );
    let request = land::Request {
        records: RecordArgs {
            config: None,
            project_setup: Some(setup.clone()),
        },
        setup,
        issue: None,
        glossary: true,
        dry_run: true,
        ..request(&home, &repository)
    };
    let outcome = run(&home, &server, &request).await;
    assert!(
        !outcome.stderr.contains("source tracker"),
        "stderr {:?}",
        outcome.stderr
    );
    // It got past the records, the setup and the config: the parent was read, and the landing's
    // own reads followed.
    let summary = outcome.summary();
    assert!(
        outcome
            .requests
            .iter()
            .any(|request| request.method == "GET" && request.path == format!("/repos/{REPO}")),
        "{summary:?}"
    );
    assert!(outcome.requests.len() > 3, "{summary:?}");
}

#[tokio::test]
async fn a_source_trackers_repository_is_refused_by_the_records_outside_a_glossary_landing() {
    let home = Home::new();
    home.put_keeper();
    let setup = source_setup_file(&home);
    let body = home.path().join("body.md");
    std::fs::write(&body, "A comment.\n").unwrap();
    let server = Responder::start().await;
    let request = comment::Request {
        repo: REPO.to_owned(),
        issue: 7,
        body_file: body,
        marker: None,
        key: None,
        external: false,
        records: RecordArgs {
            config: None,
            project_setup: Some(setup),
        },
    };
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let code = comment::run(
        &request,
        &source(&home, &server),
        |_: &str| None::<OsString>,
        home.key_env(),
        &mut stdout,
        &mut stderr,
    )
    .await;
    let stderr = String::from_utf8(stderr).unwrap();
    assert_eq!(code, comment::REFUSED, "stderr {stderr:?}");
    assert!(stdout.is_empty());
    assert!(stderr.contains("`upstream`"), "stderr {stderr:?}");
    assert!(server.requests().is_empty(), "{:?}", server.requests());
}

/// Glossary PR 7 citing the comment `cited` (`issues/7` or `pull/7`) of [`REPO`] as its source.
fn glossary_pull(cited: &str) -> String {
    serde_json::json!({
        "number": PR, "html_url": format!("https://github.com/{REPO}/pull/{PR}"),
        "title": "docs(agents): glossary: add a term", "state": "open",
        "draft": false,
        "body": format!(
            "<!-- mintswarm: glossary -->\nGlossary changes.\n\n\
             Source: https://github.com/{REPO}/{cited}#issuecomment-900\n"
        ),
        "user": {"login": format!("{BEE_SLUG}[bot]"), "type": "Bot"},
        "created_at": "2026-12-01T09:00:00Z",
        "base": {"ref": "develop"},
        "head": {"ref": format!("mintswarm-glossary/{PR}"), "sha": SHA, "repo": {"full_name": REPO}},
        "labels": [{"name": "mintswarm"}],
        "mergeable": true, "mergeable_state": "clean", "merged": false,
        "merge_commit_sha": "fedcba9876543210fedcba9876543210fedcba98",
        "changed_files": 1,
        "merged_at": serde_json::Value::Null, "merged_by": serde_json::Value::Null,
    })
    .to_string()
}

/// Scripts a glossary dry run's reads up to its source: the read mint, the pull request citing
/// `cited`, the checks, the PR's steers and its changed files.
fn script_glossary(server: &Responder, cited: &str) {
    script_mint(server, READ_TOKEN);
    server.reply(200, glossary_pull(cited));
    script_checks(server, true, SHA);
    server.reply(
        200,
        r#"[{"filename": ".mintswarm/glossary.yaml", "status": "modified"}]"#,
    );
}

#[tokio::test]
async fn a_glossary_source_on_a_source_trackers_issue_is_refused_and_nothing_merged() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let setup = source_setup_file(&home);
    let glossary = |dry_run: bool| land::Request {
        setup: setup.clone(),
        issue: None,
        glossary: true,
        dry_run,
        ..request(&home, &repository)
    };
    let comment_read = format!("GET /repos/{REPO}/issues/comments/900");
    for dry_run in [true, false] {
        let server = Responder::start().await;
        script_glossary(&server, &format!("issues/{PR}"));
        let outcome = run(&home, &server, &glossary(dry_run)).await;
        assert_eq!(outcome.code, FAILED, "stderr {:?}", outcome.stderr);
        assert!(
            outcome.stderr.contains(
                "cites an issue's comment of this repository, which is a source tracker's"
            ),
            "stderr {:?}",
            outcome.stderr
        );
        assert!(outcome.puts().is_empty(), "{:?}", outcome.summary());
        assert!(
            !outcome.summary().contains(&comment_read),
            "{:?}",
            outcome.summary()
        );
    }
    // A source on a pull request's comment is read as before.
    let server = Responder::start().await;
    script_glossary(&server, &format!("pull/{PR}"));
    // The comment read asks for the issues-read set, which the conversation's read did not mint.
    script_mint(&server, ISSUES_TOKEN);
    let outcome = run(&home, &server, &glossary(true)).await;
    assert!(
        !outcome.stderr.contains("source tracker"),
        "stderr {:?}",
        outcome.stderr
    );
    assert!(
        outcome.summary().contains(&comment_read),
        "{:?}",
        outcome.summary()
    );
}

#[tokio::test]
async fn a_source_tracker_elsewhere_does_not_stop_a_landing() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let server = Responder::start().await;
    script_passing(&server, SHA);
    let setup = setup_file(&home);
    let text = std::fs::read_to_string(&setup).unwrap().replace(
        "mapping: default }\n",
        "mapping: default }\n  \
         - { tracker_key: upstream, repo: up/widgets, role: source, mapping: default, target: issues }\n",
    );
    let path = home.path().join("elsewhere-project-setup.yaml");
    std::fs::write(&path, text).unwrap();
    let request = land::Request {
        setup: path,
        dry_run: true,
        ..request(&home, &repository)
    };
    let outcome = run(&home, &server, &request).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!("#{PR} at {SHA} passes every check; nothing merged (--dry-run)\n")
    );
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
    script_checks(&server, true, SHA);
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
    assert_eq!(mints.len(), 3);
    for mint in &mints {
        assert_ne!(mint["permissions"]["issues"], "write", "{mint}");
    }
    assert_eq!(
        mints[1]["permissions"],
        serde_json::json!({"issues": "read", "metadata": "read"})
    );
    assert_eq!(mints[2]["permissions"], conversation_set());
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

/// A request whose setup file requires the CI check `ci` alone.
fn ci_request(home: &Home, repository: &Repository) -> land::Request {
    land::Request {
        setup: setup_file_named(home, "ci-project-setup.yaml", ", required_ci: [ci]"),
        ..request(home, repository)
    }
}

/// The one refused line and the not-merged line of a refusal for a missing `ci` run.
fn assert_ci_missing(outcome: &Outcome) {
    assert_eq!(outcome.code, FAILED, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    let lines: Vec<&str> = outcome.stderr.lines().collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(
        lines[0].starts_with(&format!("{PREFIX}refused: ")) && lines[0].contains("no ci check run"),
        "{lines:?}"
    );
    assert_eq!(lines[1], format!("{PREFIX}#{PR} was not merged"));
    assert!(outcome.puts().is_empty());
}

#[tokio::test]
async fn a_setup_requiring_ci_refuses_a_gates_only_head() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let server = Responder::start().await;
    script_passing(&server, SHA);
    let outcome = run(&home, &server, &ci_request(&home, &repository)).await;
    assert_ci_missing(&outcome);
}

#[tokio::test]
async fn a_setup_requiring_ci_lands_on_a_passing_ci_run_without_gates() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let runs = serde_json::json!({"total_count": 1, "check_runs": [
        {"id": 1, "name": "ci", "status": "completed", "conclusion": "success",
         "app": {"slug": "github-actions"}, "check_suite": {"id": 70}},
    ]})
    .to_string();
    let suites = serde_json::json!({"total_count": 1, "check_suites": [
        {"id": 70, "app": {"slug": "github-actions"}, "status": "completed",
         "conclusion": "success", "latest_check_runs_count": 1},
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
        dry_run: true,
        ..ci_request(&home, &repository)
    };
    let outcome = run(&home, &server, &request).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!("#{PR} at {SHA} passes every check; nothing merged (--dry-run)\n")
    );
    assert!(outcome.puts().is_empty());
}

// --- judged ---------------------------------------------------------------------------------

const RECORD: u64 = 9;
const REVIEW_TOKEN: &str = "ghs_ReviewT0kenForTheKeeper012345678";
const STEER_TOKEN: &str = "ghs_SteerT0kenForTheKeeper0123456789";
const REVIEW_URL: &str = "https://github.com/acme/widgets/pull/7#pullrequestreview-88";
const STEER_URL: &str = "https://github.com/acme/widgets/pull/7#issuecomment-600";
const REVIEWED_AT: &str = "2026-12-02T09:30:00Z";

fn record_url() -> String {
    format!("https://github.com/{REPO}/issues/{PR}/artifacts/{RECORD}")
}

/// A landing decision record of PR 7 at [`SHA`]: the floor's rules with `hits` hit, the
/// judgement's `confidence` and `triggers`.
fn landing_record(hits: &[&str], confidence: u32, triggers: &[&str]) -> String {
    let base = "b".repeat(40);
    let agent = serde_json::json!({
        "harness": "claude", "model": "opus", "effort": "high", "configured_model": "opus",
        "model_given": false, "model_differs": false,
    });
    let mut rules: Vec<serde_json::Value> = ["footprint", "size", "steers"]
        .iter()
        .map(|name| serde_json::json!({"rule": name, "result": "clean", "reasons": []}))
        .collect();
    for rule in &mut rules {
        if hits.contains(&rule["rule"].as_str().unwrap()) {
            rule["result"] = "hit".into();
        }
    }
    serde_json::json!({
        "tool": "mintswarm-landing-decision", "version": 5, "approval": "landing",
        "subject": {
            "pr": PR, "issue": PR, "components": ["core"],
            "plan": {"path": "plan.md", "sha256": "c".repeat(64)},
            "base": {"ref": base, "commit": base}, "head": {"ref": SHA, "commit": SHA},
            "config": {"path": ".mintswarm/config.yaml", "commit": base},
        },
        "mode": "shadow", "min_confidence": 95,
        "layers": {
            "floor": {
                "status": "usable", "problems": [], "path": "f.json", "sha256": "d".repeat(64),
                "verdict": "clean", "rules": rules, "not_evaluated": [], "evidence": [],
            },
            "judgement": {
                "status": "usable", "problems": [], "stage": "landing", "path": "l.md",
                "sha256": "e".repeat(64), "confidence": confidence, "band": "likely-safe",
                "hard_triggers": triggers, "doubts": [], "reasons": ["fine"],
                "safety_verdicts": triggers.iter().map(|trigger| serde_json::json!({
                    "subjects": [trigger], "result": "safe", "reason": "no token is logged",
                })).collect::<Vec<_>>(),
            },
        },
        "would_be": "human", "effective": "human", "reasons": [], "acts": false,
        "inputs": {
            "facts": {"path": "facts.json", "sha256": "f".repeat(64)},
            "approval": {"approver": "m", "approved_at": "2026-01-01T00:00:00Z",
                         "approval_ref": null, "kickoff_records": []},
        },
        "agents": {"implement": agent, "review": agent, "landing": agent},
    })
    .to_string()
}

fn judged_request(home: &Home, repository: &Repository) -> land::Request {
    land::Request {
        judged: Some(RECORD),
        ..request(home, repository)
    }
}

/// Scripts the read of the issue's comments, which a judged check pass makes last.
fn script_issue_comments(server: &Responder) {
    server.reply(200, issue());
    server.reply(200, "[]");
}

/// Scripts the judged checks: the record read with the issues-read mint, the changed files with
/// the read mint, and the check pass: the pull request, the resolution's thread read and the
/// checks, the pull request conversation's mint, with no approval steer, and the issue's
/// comments.
fn script_judged_checks(server: &Responder, record: &str) {
    script_judged_checks_with(server, record, "[]");
}

/// [`script_judged_checks`] with the pull request's comments `conversation`.
fn script_judged_checks_with(server: &Responder, record: &str, conversation: &str) {
    script_mint(server, ISSUES_TOKEN);
    server.reply(
        200,
        serde_json::json!({"artifact": {"name": "Decision 7 r1", "body": record}}).to_string(),
    );
    script_mint(server, READ_TOKEN);
    server.reply(
        200,
        r#"[{"filename": "crates/runner/src/lib.rs", "status": "modified"}]"#,
    );
    server.reply(200, pull(false));
    server.reply(200, NO_THREADS);
    server.reply(200, runs());
    server.reply(200, suites());
    server.reply(200, STATUSES);
    server.reply(200, NO_THREADS);
    script_mint(server, ISSUES_TOKEN);
    server.reply(200, issue());
    server.reply(200, conversation);
    server.reply(200, "[]");
    server.reply(200, "[]");
    script_issue_comments(server);
}

fn judged_check_requests() -> Vec<String> {
    let mut expected = mint_requests();
    expected.push(format!("GET /repos/{REPO}/issues/{PR}/artifacts/{RECORD}"));
    expected.extend(mint_requests());
    expected.push(format!(
        "GET /repos/{REPO}/pulls/{PR}/files?per_page=100&page=1"
    ));
    expected.push(format!("GET /repos/{REPO}/pulls/{PR}"));
    expected.push("POST /graphql".to_owned());
    expected.extend(check_reads());
    expected.extend(mint_requests());
    expected.extend(steer_reads());
    expected.extend(steer_reads().into_iter().take(2));
    expected
}

fn policy() -> mintswarm_core::keeper::judged::Policy {
    let config = mintswarm_config::load_repo_config(REPO_CONFIG).unwrap();
    mintswarm_core::keeper::judged::Policy::from_config(&config).unwrap()
}

fn writes(outcome: &Outcome) -> Vec<String> {
    outcome
        .requests
        .iter()
        .filter(|request| {
            request.method == "PUT"
                || (request.method == "POST"
                    && !request.path.ends_with("/access_tokens")
                    && (request.path != "/graphql" || request.body.contains("mutation")))
        })
        .map(|request| format!("{} {}", request.method, request.path))
        .collect()
}

#[tokio::test]
async fn judged_mints_the_review_token_within_the_keeper_grant() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let server = Responder::start().await;
    // A person asked for something after the plan's approval, and the judge found it followed.
    let asked = serde_json::json!({
        "id": 550, "user": {"login": "maintainer", "type": "User"}, "body": "Log it once.",
        "created_at": "2026-12-01T12:00:00Z", "updated_at": "2026-12-01T12:00:00Z",
        "html_url": format!("https://github.com/{REPO}/pull/{PR}#issuecomment-550"),
    });
    let mut record: serde_json::Value =
        serde_json::from_str(&landing_record(&["steers"], 85, &["credentials"])).unwrap();
    for rule in record["layers"]["floor"]["rules"].as_array_mut().unwrap() {
        if rule["rule"] == "steers" {
            rule["reasons"] = serde_json::json!([asked["html_url"]]);
        }
    }
    record["inputs"]["steers"] = serde_json::json!([{
        "url": asked["html_url"], "author": "maintainer", "time": asked["created_at"],
        "edited_at": null, "trusted": true,
        "sha256": mintswarm_rules::binding::digest(b"Log it once."),
    }]);
    record["layers"]["judgement"]["steer_verdicts"] = serde_json::json!([{
        "steer": asked["html_url"], "result": "followed", "evidence": "lib.rs:3 logs it once",
    }]);
    script_judged_checks_with(
        &server,
        &record.to_string(),
        &serde_json::json!([asked]).to_string(),
    );
    // The resolution after the checks: no answered thread.
    server.reply(200, NO_THREADS);
    script_mint(&server, REVIEW_TOKEN);
    server.reply(
        200,
        serde_json::json!({
            "id": 88, "user": {"login": keeper_login(), "type": "Bot"}, "state": "APPROVED",
            "body": "x", "commit_id": SHA, "submitted_at": REVIEWED_AT, "html_url": REVIEW_URL,
        })
        .to_string(),
    );
    let steer = serde_json::json!({
        "id": 600, "user": {"login": keeper_login(), "type": "Bot"},
        "body": mintswarm_core::keeper::judged::steer_body(
            &mintswarm_domain::ids::RevId(SHA.to_owned()),
            &policy(),
            false,
            &record_url(),
        ),
        "created_at": "2026-12-02T09:31:00Z", "updated_at": "2026-12-02T09:31:00Z",
        "html_url": STEER_URL,
    });
    script_mint(&server, STEER_TOKEN);
    server.reply(201, steer.to_string());
    // The land operation: its check pass on the approval steer, the re-read and the merge.
    for pass in 0..2 {
        server.reply(200, pull(false));
        if pass == 0 {
            server.reply(200, NO_THREADS);
        }
        server.reply(200, runs());
        server.reply(200, suites());
        server.reply(200, STATUSES);
        server.reply(200, NO_THREADS);
        server.reply(200, issue());
        server.reply(200, serde_json::json!([asked, steer]).to_string());
        server.reply(200, "[]");
        server.reply(200, "[]");
        script_issue_comments(&server);
    }
    script_commits(&server);
    script_mint(&server, MERGE_TOKEN);
    script_success_post(&server, None);
    server.reply(
        200,
        format!(r#"{{"sha": "{MERGE_COMMIT}", "merged": true, "message": "m"}}"#),
    );
    server.reply(200, pull(true));
    script_deleted(&server);
    let outcome = run(&home, &server, &judged_request(&home, &repository)).await;
    assert_eq!(
        outcome.code,
        0,
        "stderr {:?} {:#?}",
        outcome.stderr,
        outcome.summary()
    );
    assert_eq!(
        outcome.stdout,
        format!(
            "approved: {REVIEW_URL}\napproved_at: {REVIEWED_AT}\napproved_by: {}\n\
             steer: {STEER_URL}\nmerged #{PR} at {SHA}\nmerge_commit_sha: {MERGE_COMMIT}\n\
             merged_by: {}\nmerged_at: 2026-12-02T10:00:00Z\ncloses: #{PR}\n\
             head_branch: deleted\n",
            keeper_login(),
            keeper_login()
        )
    );
    assert_eq!(
        writes(&outcome),
        [
            format!("POST /repos/{REPO}/pulls/{PR}/reviews"),
            format!("POST /repos/{REPO}/issues/{PR}/comments"),
            format!("POST /repos/{REPO}/check-runs"),
            format!("PUT /repos/{REPO}/pulls/{PR}/merge"),
        ]
    );
    let review = outcome
        .requests
        .iter()
        .find(|request| request.path.ends_with("/reviews") && request.method == "POST")
        .unwrap();
    let body: serde_json::Value = serde_json::from_str(&review.body).unwrap();
    assert_eq!(body["event"], "APPROVE");
    assert_eq!(body["commit_id"], SHA);
    assert!(
        body["body"].as_str().unwrap().contains(&record_url()),
        "{body}"
    );
    assert_eq!(
        review.header("authorization"),
        Some(format!("Bearer {REVIEW_TOKEN}").as_str())
    );
    // The review token asks for the reviews permission set only, within the keeper's grant.
    let mint_bodies: Vec<serde_json::Value> = outcome
        .requests
        .iter()
        .filter(|request| request.path.ends_with("/access_tokens"))
        .map(|request| serde_json::from_str(&request.body).unwrap())
        .collect();
    let permissions: Vec<&serde_json::Value> = mint_bodies
        .iter()
        .map(|mint| &mint["permissions"])
        .collect();
    assert_eq!(
        permissions,
        [
            &serde_json::json!({"issues": "read", "metadata": "read"}),
            &serde_json::json!({
                "checks": "read", "contents": "read", "issues": "read", "metadata": "read",
                "pull_requests": "read", "statuses": "read",
            }),
            &conversation_set(),
            &serde_json::json!({"pull_requests": "write", "metadata": "read"}),
            // The steer comment, a decision write, with the tracker's write set.
            &serde_json::json!({
                "checks": "read", "issues": "write", "metadata": "read",
                "pull_requests": "write", "statuses": "read",
            }),
            &serde_json::json!({"contents": "write", "pull_requests": "write", "metadata": "read"}),
            &checks_write_set(),
            &repo_read_set(),
        ]
    );
    let mut expected = judged_check_requests();
    expected.push("POST /graphql".to_owned());
    expected.extend(mint_requests());
    expected.push(format!("POST /repos/{REPO}/pulls/{PR}/reviews"));
    expected.extend(mint_requests());
    expected.push(format!("POST /repos/{REPO}/issues/{PR}/comments"));
    assert_eq!(outcome.summary()[..expected.len()], expected[..]);
}

#[tokio::test]
async fn judged_dry_run_sends_no_write() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let server = Responder::start().await;
    script_judged_checks(&server, &landing_record(&[], 92, &[]));
    let request = land::Request {
        dry_run: true,
        ..judged_request(&home, &repository)
    };
    let outcome = run(&home, &server, &request).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(
        outcome.stdout,
        format!("#{PR} at {SHA} passes every check; nothing merged (--dry-run)\n")
    );
    assert_eq!(writes(&outcome), Vec::<String>::new());
    assert_eq!(outcome.summary(), judged_check_requests());
    assert_eq!(outcome.mints(), 3);
}

#[tokio::test]
async fn a_judged_refusal_prints_its_refusals_and_writes_nothing() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let server = Responder::start().await;
    script_judged_checks(
        &server,
        &landing_record(&["steers"], 79, &["weakens-safeguard"]),
    );
    let outcome = run(&home, &server, &judged_request(&home, &repository)).await;
    assert_eq!(outcome.code, FAILED, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    let lines: Vec<&str> = outcome.stderr.lines().collect();
    // the hit, the steer it stands for, the confidence and the trigger
    assert_eq!(lines.len(), 5, "{lines:?}");
    for line in &lines[..4] {
        assert!(line.starts_with(&format!("{PREFIX}refused: ")), "{lines:?}");
    }
    assert_eq!(lines[4], format!("{PREFIX}#{PR} was not merged"));
    assert_eq!(writes(&outcome), Vec::<String>::new());
    assert_eq!(outcome.summary(), judged_check_requests());
}

#[tokio::test]
async fn judged_reads_the_policy_at_base_only() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    // The base holds threshold 80 and waives no trigger; a later commit and the worktree loosen it
    // to threshold 0, waiving the trigger. A record that only the loosened policy
    // passes is refused with nothing written, and passes once the base itself loosens it.
    let strict = commit(
        repository.dir.path(),
        &REPO_CONFIG.replace(
            "waived_hard_triggers: [credentials]",
            "waived_hard_triggers: []",
        ),
    );
    let loose_config = REPO_CONFIG.replace("    threshold: 80\n", "    threshold: 0\n");
    let loose = commit(repository.dir.path(), &loose_config);
    std::fs::write(
        repository.dir.path().join(".mintswarm").join("config.yaml"),
        &loose_config,
    )
    .unwrap();
    let record = landing_record(&[], 70, &["credentials"]);
    for (base, code) in [(strict, FAILED), (loose, 0)] {
        let server = Responder::start().await;
        script_judged_checks(&server, &record);
        let request = land::Request {
            base,
            dry_run: true,
            ..judged_request(&home, &repository)
        };
        let outcome = run(&home, &server, &request).await;
        assert_eq!(outcome.code, code, "stderr {:?}", outcome.stderr);
        assert_eq!(writes(&outcome), Vec::<String>::new());
        if code == FAILED {
            assert_eq!(
                outcome.stderr.matches("refused: ").count(),
                2,
                "{}",
                outcome.stderr
            );
        }
    }
    // A config at the base that gives no judged policy is refused before GitHub, whatever the
    // worktree holds.
    // A commit whose landing knob is in shadow mode, one with no knob, and one with no protected
    // path: each refused before GitHub, though the worktree holds the judged config.
    let shadow = commit(
        repository.dir.path(),
        &REPO_CONFIG.replace("    mode: judged\n", "    mode: shadow\n"),
    );
    let none = commit(
        repository.dir.path(),
        &REPO_CONFIG.replace("  landing:\n    mode: judged\n    threshold: 80\n", ""),
    );
    let mut lines: Vec<&str> = REPO_CONFIG.lines().collect();
    let start = lines
        .iter()
        .position(|line| line.trim_start().starts_with("protected_paths:"))
        .unwrap();
    let end = start
        + 1
        + lines[start + 1..]
            .iter()
            .take_while(|line| line.trim_start().starts_with("- "))
            .count();
    lines.drain(start..end);
    let unprotected = commit(repository.dir.path(), &(lines.join("\n") + "\n"));
    std::fs::write(
        repository.dir.path().join(".mintswarm").join("config.yaml"),
        REPO_CONFIG,
    )
    .unwrap();
    for base in [shadow, none, unprotected] {
        let server = Responder::start().await;
        let request = land::Request {
            base,
            ..judged_request(&home, &repository)
        };
        let outcome = run(&home, &server, &request).await;
        assert_refused_early(&outcome);
        assert!(
            outcome.stderr.contains("judged landing policy"),
            "{}",
            outcome.stderr
        );
    }
}

#[tokio::test]
async fn judged_reads_the_experimental_folders_at_base_only() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    // The scripted PR changes crates/runner/src/lib.rs only. Its record needs the exemption, and
    // the folder is listed by a later commit and the worktree, not by the first base.
    let listed_config = REPO_CONFIG.replacen(
        "  non_production:",
        "  experimental_folders: [crates/runner/src]\n  non_production:",
        1,
    );
    let listed = commit(repository.dir.path(), &listed_config);
    let mut rules = landing_record(&[], 10, &["weakens-safeguard"]);
    for rule in ["checks", "review", "review-requests"] {
        rules = rules.replacen(
            "\"rules\":[",
            &format!("\"rules\":[{{\"rule\":\"{rule}\",\"result\":\"clean\",\"reasons\":[]}},"),
            1,
        );
    }
    for (base, code) in [(repository.first.clone(), FAILED), (listed, 0)] {
        let server = Responder::start().await;
        script_judged_checks(&server, &rules);
        let request = land::Request {
            base,
            dry_run: true,
            ..judged_request(&home, &repository)
        };
        let outcome = run(&home, &server, &request).await;
        assert_eq!(outcome.code, code, "stderr {:?}", outcome.stderr);
        assert_eq!(writes(&outcome), Vec::<String>::new());
        let refused = outcome.stderr.matches("refused: ").count();
        assert_eq!(refused, if code == FAILED { 2 } else { 0 });
    }
}

#[tokio::test]
async fn judged_argument_refusals_exit_2_with_nothing_minted() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    for request in [
        land::Request {
            judged: Some(0),
            ..judged_request(&home, &repository)
        },
        land::Request {
            issue: None,
            glossary: true,
            ..judged_request(&home, &repository)
        },
    ] {
        let server = Responder::start().await;
        assert_refused_early(&run(&home, &server, &request).await);
    }
}

#[test]
fn the_binary_refuses_judged_without_issue_or_with_glossary() {
    let home = Home::new();
    let tmp = temp_dir();
    let tmp_path = tmp.path().as_os_str().to_owned();
    let home_path = home.path().as_os_str().to_owned();
    let setup = setup_file(&home);
    let setup = setup.to_str().unwrap();
    let vars = [("TMPDIR", &tmp_path), ("HOME", &home_path)];
    let base = [
        "tool", "land", "7", "--repo", REPO, "--setup", setup, "--base", "HEAD", "--sha", SHA,
    ];
    for extra in [
        vec!["--judged", "9"],
        vec!["--judged", "9", "--glossary"],
        vec!["--judged", "9", "--issue", "7", "--glossary"],
        vec!["--judged", "0", "--issue", "7"],
    ] {
        let args: Vec<&str> = base.iter().copied().chain(extra).collect();
        let output = binary(&args, &vars);
        assert_eq!(output.status.code(), Some(2), "{args:?}: {output:?}");
        assert!(output.stdout.is_empty(), "{args:?}");
    }
    assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn a_judged_landing_requiring_ci_refuses_a_gates_only_head_and_writes_nothing() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let server = Responder::start().await;
    script_judged_checks(&server, &landing_record(&[], 92, &[]));
    let request = land::Request {
        judged: Some(RECORD),
        ..ci_request(&home, &repository)
    };
    let outcome = run(&home, &server, &request).await;
    assert_ci_missing(&outcome);
    assert_eq!(writes(&outcome), Vec::<String>::new());
    assert_eq!(outcome.summary(), judged_check_requests());
}

#[tokio::test]
async fn a_landing_posts_mintswarm_landing_success_as_the_keeper_before_the_merge_put() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let server = Responder::start().await;
    script_merge(&server);
    script_deleted(&server);
    let outcome = run(&home, &server, &request(&home, &repository)).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    let summary = outcome.summary();
    let put = summary
        .iter()
        .position(|line| line.starts_with("PUT "))
        .unwrap();
    // The merge-token mint, then the check-run token's mint, the lookup and the create, then the
    // PUT.
    let mut expected = mint_requests();
    expected.extend(success_post_requests(None));
    assert_eq!(summary[put - expected.len()..put], expected[..]);
    let post = outcome
        .requests
        .iter()
        .find(|request| request.method == "POST" && request.path.ends_with("/check-runs"))
        .unwrap();
    let body: serde_json::Value = serde_json::from_str(&post.body).unwrap();
    assert_eq!(body["name"], "mintswarm/landing");
    assert_eq!(body["head_sha"], SHA);
    assert_eq!(body["status"], "completed");
    assert_eq!(body["conclusion"], "success");
    assert_eq!(
        post.header("authorization"),
        Some(format!("Bearer {CHECKS_TOKEN}").as_str())
    );
    let mints: Vec<serde_json::Value> = outcome
        .requests
        .iter()
        .filter(|request| request.path.ends_with("/access_tokens"))
        .map(|request| serde_json::from_str::<serde_json::Value>(&request.body).unwrap())
        .collect();
    assert_eq!(mints[3]["permissions"], checks_write_set());
}

#[tokio::test]
async fn a_landing_on_a_head_with_a_keeper_run_updates_it_to_success() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let server = Responder::start().await;
    script_passing(&server, SHA);
    server.reply(200, pull(false));
    script_checks(&server, false, SHA);
    script_commits(&server);
    script_mint(&server, MERGE_TOKEN);
    script_success_post(&server, Some(44));
    server.reply(
        200,
        format!(r#"{{"sha": "{MERGE_COMMIT}", "merged": true, "message": "m"}}"#),
    );
    server.reply(200, pull(true));
    script_deleted(&server);
    let outcome = run(&home, &server, &request(&home, &repository)).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    let patch = outcome
        .requests
        .iter()
        .find(|request| request.method == "PATCH")
        .unwrap();
    assert_eq!(patch.path, format!("/repos/{REPO}/check-runs/44"));
    let body: serde_json::Value = serde_json::from_str(&patch.body).unwrap();
    assert_eq!(body["conclusion"], "success");
}

#[tokio::test]
async fn a_landing_whose_head_has_keeper_success_sends_no_check_run_write() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let with_success = || {
        serde_json::json!({"total_count": 3, "check_runs": [
            {"id": 1, "name": "gates", "status": "completed", "conclusion": "success",
             "app": {"slug": "github-actions"}, "check_suite": {"id": 70}},
            {"id": 2, "name": "rust-lint", "status": "completed", "conclusion": "success",
             "app": {"slug": "github-actions"}, "check_suite": {"id": 70}},
            landing_run(44, "success"),
        ]})
        .to_string()
    };
    let server = Responder::start().await;
    script_mint(&server, READ_TOKEN);
    server.reply(200, pull(false));
    server.reply(200, NO_THREADS);
    script_checks_with(&server, true, SHA, with_success());
    server.reply(200, pull(false));
    script_checks_with(&server, false, SHA, with_success());
    script_commits(&server);
    script_mint(&server, MERGE_TOKEN);
    server.reply(
        200,
        format!(r#"{{"sha": "{MERGE_COMMIT}", "merged": true, "message": "m"}}"#),
    );
    server.reply(200, pull(true));
    script_deleted(&server);
    let outcome = run(&home, &server, &request(&home, &repository)).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.puts().len(), 1);
    assert!(
        outcome
            .requests
            .iter()
            .all(|request| !request.path.contains("check-runs")
                || (request.method == "GET" && !request.path.contains("check_name="))),
        "{:?}",
        outcome.summary()
    );
    assert!(!outcome.summary().contains(&landing_lookup()));
}

#[tokio::test]
async fn a_refused_merge_call_sets_mintswarm_landing_back_to_action_required() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let server = Responder::start().await;
    script_passing(&server, SHA);
    server.reply(200, pull(false));
    script_checks(&server, false, SHA);
    script_commits(&server);
    script_mint(&server, MERGE_TOKEN);
    script_success_post(&server, None);
    server.reply(405, r#"{"message": "Pull Request is not mergeable"}"#);
    script_restore(&server);
    let outcome = run(&home, &server, &request(&home, &repository)).await;
    assert_eq!(outcome.code, FAILED, "stderr {:?}", outcome.stderr);
    let summary = outcome.summary();
    let put = summary
        .iter()
        .position(|line| line.starts_with("PUT "))
        .unwrap();
    assert_eq!(
        summary[put + 1..],
        [
            landing_lookup(),
            format!("PATCH /repos/{REPO}/check-runs/31")
        ]
    );
    let patch = outcome.requests.last().unwrap();
    let body: serde_json::Value = serde_json::from_str(&patch.body).unwrap();
    assert_eq!(body["status"], "completed");
    assert_eq!(body["conclusion"], "action_required");
    assert_eq!(
        patch.header("authorization"),
        Some(format!("Bearer {CHECKS_TOKEN}").as_str())
    );
}

#[tokio::test]
async fn a_wait_before_mintswarm_landing_is_set_back_is_one_line_on_stderr() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let server = Responder::start().await;
    script_passing(&server, SHA);
    server.reply(200, pull(false));
    script_checks(&server, false, SHA);
    script_commits(&server);
    script_mint(&server, MERGE_TOKEN);
    script_success_post(&server, None);
    server.reply(405, r#"{"message": "Pull Request is not mergeable"}"#);
    server.reply_with(429, &[("retry-after", "1")], "{}");
    // The second try waits that pause out itself, and meets the limit again.
    server.reply_with(429, &[("retry-after", "1")], "{}");
    script_restore(&server);
    let outcome = run(&home, &server, &request(&home, &repository)).await;
    assert_eq!(outcome.code, FAILED, "stderr {:?}", outcome.stderr);
    let lines: Vec<&str> = outcome.stderr.lines().collect();
    assert!(
        lines[0].starts_with(&format!("{PREFIX}waiting 1 s ")),
        "{lines:?}"
    );
    assert!(lines[0].contains(SHA), "{lines:?}");
    assert!(lines[1].starts_with(&format!("{PREFIX}refused: ")));
    let last = outcome.requests.last().unwrap();
    assert_eq!(last.path, format!("/repos/{REPO}/check-runs/31"));
    let body: serde_json::Value = serde_json::from_str(&last.body).unwrap();
    assert_eq!(body["conclusion"], "action_required");
}

#[tokio::test]
async fn a_refused_check_run_post_exits_1_and_sends_no_put() {
    let home = Home::new();
    home.put_keeper();
    let repository = repository();
    let server = Responder::start().await;
    script_passing(&server, SHA);
    server.reply(200, pull(false));
    script_checks(&server, false, SHA);
    script_commits(&server);
    script_mint(&server, MERGE_TOKEN);
    script_mint(&server, CHECKS_TOKEN);
    server.reply(200, r#"{"total_count": 0, "check_runs": []}"#);
    server.reply(
        403,
        r#"{"message": "Resource not accessible by integration"}"#,
    );
    let outcome = run(&home, &server, &request(&home, &repository)).await;
    assert_eq!(outcome.code, FAILED, "stderr {:?}", outcome.stderr);
    assert!(outcome.puts().is_empty(), "{:?}", outcome.summary());
    assert!(
        outcome.stderr.starts_with(&format!("{PREFIX}refused: ")),
        "{}",
        outcome.stderr
    );
    assert!(
        outcome
            .stderr
            .ends_with(&format!("{PREFIX}#{PR} was not merged\n"))
    );
}
