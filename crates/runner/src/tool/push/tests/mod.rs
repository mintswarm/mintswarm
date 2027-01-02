//! `tool push`, called in-process through `run_with` on temporary repositories: a job checkout,
//! a bare `file://` remote standing for GitHub, a bee config and `HOME` of their own, and a
//! runner directory whose tools socket a recording `JobToolsService` serves when a test asks for
//! one, with an environment map in place of the process environment. Failures are checked by exit class,
//! the tool's own wording and the remote's refs, never by git's text.

use std::collections::HashMap;
use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use std::sync::{Arc, Mutex};

use mintswarm_proto::runner::local::v1::job_tools_service_server::{
    JobToolsService, JobToolsServiceServer,
};
use mintswarm_proto::runner::local::v1::{
    AssessMemoryRequest, AssessMemoryResponse, BindStageRequest, BindStageResponse,
    DecidePermissionRequest, DecidePermissionResponse, EndJobRequest, EndJobResponse,
    ProjectFactsRequest, ProjectFactsResponse, RecallRequest, RecallResponse, ReportPushRequest,
    ReportPushResponse, RequestPermissionRequest, RequestPermissionResponse, SaveMemoryRequest,
    SaveMemoryResponse, StatusRequest, StatusResponse,
};
use tempfile::TempDir;
use tokio::net::UnixListener;
use tokio_stream::wrappers::UnixListenerStream;
use tonic::transport::Server;
use tonic::{Request, Response, Status};

use super::{escape, run_with};
use crate::exec::git::tests::fixture_command;

/// The bee's slug and bot user id in the fixtures.
const SLUG: &str = "msw-bee";
const BOT_ID: u64 = 4242;
/// The token in the fixtures' environment.
const TOKEN: &str = "ghs_fixtureTokenNeverShown0123";
/// A full id that names no commit.
const MISSING: &str = "0123456789abcdef0123456789abcdef01234567";
/// The branch most tests push.
const BRANCH: &str = "mintswarm/1-job";

/// Someone who writes commits.
#[derive(Clone, Copy)]
struct Who {
    name: &'static str,
    email: &'static str,
}

const ADA: Who = Who {
    name: "Ada Lovelace",
    email: "ada@example.com",
};
const BOT: Who = Who {
    name: "msw-bee[bot]",
    email: "4242+msw-bee[bot]@users.noreply.github.com",
};

/// What a run gave.
struct Ran {
    code: u8,
    stdout: String,
    stderr: String,
}

/// A job checkout on `master`, its remote-tracking `origin/master` at one commit Ada made, and
/// [`BRANCH`] checked out with one bot commit on it; a bare remote, a redirect target and a
/// bee config.
struct Job {
    dir: TempDir,
    /// The runner directory; under `/tmp`, as a socket path holds at most 103 bytes on macOS.
    runner: TempDir,
    env: HashMap<String, OsString>,
}

impl Job {
    fn new() -> Job {
        Job::with_work("master")
    }

    /// A job whose work branch is `work`.
    fn with_work(work: &str) -> Job {
        let dir = TempDir::new().expect("a temporary directory");
        let runner = tempfile::Builder::new()
            .prefix("push")
            .tempdir_in("/tmp")
            .expect("a runner directory");
        let mut job = Job {
            env: HashMap::new(),
            dir,
            runner,
        };
        for bare in ["remote.git", "redirect.git"] {
            run(
                job.dir.path(),
                &["init", "--quiet", "--bare", bare],
                ADA,
                ADA,
            );
        }
        std::fs::create_dir_all(job.home()).expect("HOME");
        job.write_bee_config(&format!(
            r#"{{"app_id": 1, "slug": "{SLUG}", "client_id": "Iv1.fixture", "keychain_service": "mintswarm-bee", "bot_user_id": {BOT_ID}}}"#
        ));
        job.env.insert("MSW_TOKEN".into(), TOKEN.into());
        job.env.insert("HOME".into(), job.home().into());
        job.env
            .insert("MSW_APP_CONFIG".into(), job.bee_config().into());
        run(
            job.dir.path(),
            &["init", "--quiet", "-b", work, "work"],
            ADA,
            ADA,
        );
        job.commit(&[("README", Some("hello\n"))], ADA, ADA);
        job.git(&["update-ref", &format!("refs/remotes/origin/{work}"), "HEAD"]);
        let remote = job.remote_url();
        job.git(&[
            "push",
            "--quiet",
            &remote,
            &format!("HEAD:refs/heads/{work}"),
        ]);
        job.git(&["checkout", "--quiet", "-b", BRANCH]);
        job.commit(&[("src.txt", Some("work\n"))], BOT, BOT);
        job
    }

    fn work(&self) -> PathBuf {
        self.dir.path().join("work")
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn bee_config(&self) -> PathBuf {
        self.home().join("bee-app.json")
    }

    fn write_bee_config(&self, text: &str) {
        std::fs::write(self.bee_config(), text).expect("the bee config");
    }

    fn remote(&self) -> PathBuf {
        self.dir.path().join("remote.git")
    }

    fn remote_url(&self) -> String {
        format!("file://{}", self.remote().display())
    }

    fn redirect(&self) -> PathBuf {
        self.dir.path().join("redirect.git")
    }

    /// Fixture git in the checkout, as Ada; its standard output.
    fn git(&self, args: &[&str]) -> String {
        run(&self.work(), args, ADA, ADA)
    }

    /// Write or delete `files` in the checkout, stage them and commit as `author` and
    /// `committer`; the new commit's id.
    fn commit(&self, files: &[(&str, Option<&str>)], author: Who, committer: Who) -> String {
        commit_in(&self.work(), files, author, committer)
    }

    /// Run the tool in `dir` with `args`.
    fn run_in(&self, dir: &Path, args: &[&str]) -> Ran {
        let argv: Vec<OsString> = args.iter().map(OsString::from).collect();
        let lookup = |name: &str| self.env.get(name).cloned();
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let outcome = run_with(
            &argv,
            dir,
            self.runner.path(),
            &lookup,
            Some(&self.remote_url()),
            &mut stdout,
            &mut stderr,
        );
        Ran {
            code: mintswarm_rules::exit::code(&outcome),
            stdout: String::from_utf8(stdout).expect("UTF-8"),
            stderr: String::from_utf8(stderr).expect("UTF-8"),
        }
    }

    /// Run the tool in the checkout, pushing `branch` with work branch `master` and `extra`.
    fn push(&self, branch: &str, extra: &[&str]) -> Ran {
        self.push_into(branch, "master", extra)
    }

    fn push_into(&self, branch: &str, work: &str, extra: &[&str]) -> Ran {
        let mut args = vec![branch, "--repo", "acme/widgets", "--work-branch", work];
        args.extend_from_slice(extra);
        self.run_in(&self.work(), &args)
    }

    /// Where `branch` is on the remote, if anywhere.
    fn remote_at(&self, branch: &str) -> Option<String> {
        ref_at(&self.remote(), &format!("refs/heads/{branch}"))
    }

    /// Where the checkout's `branch` is.
    fn local_at(&self, branch: &str) -> String {
        self.git(&["rev-parse", &format!("refs/heads/{branch}")])
    }
}

/// Fixture git in `dir` with `author` and `committer`; its standard output, trimmed. It must
/// succeed.
fn run(dir: &Path, args: &[&str], author: Who, committer: Who) -> String {
    let output = command(dir, author, committer)
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "fixture git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout)
        .expect("UTF-8")
        .trim()
        .to_owned()
}

fn command(dir: &Path, author: Who, committer: Who) -> Command {
    let mut command = fixture_command(None);
    command
        .current_dir(dir)
        .env("GIT_AUTHOR_NAME", author.name)
        .env("GIT_AUTHOR_EMAIL", author.email)
        .env("GIT_COMMITTER_NAME", committer.name)
        .env("GIT_COMMITTER_EMAIL", committer.email);
    command
}

/// [`Job::commit`] in the working tree `dir`.
fn commit_in(dir: &Path, files: &[(&str, Option<&str>)], author: Who, committer: Who) -> String {
    for (path, content) in files {
        let file = dir.join(path);
        match content {
            Some(text) => {
                std::fs::create_dir_all(file.parent().expect("a parent")).expect("the parent");
                std::fs::write(&file, text).expect("the file");
                run(dir, &["add", "--", path], ADA, ADA);
            }
            None => {
                run(dir, &["rm", "--quiet", "--", path], ADA, ADA);
            }
        }
    }
    run(
        dir,
        &["commit", "--quiet", "--allow-empty", "-m", "change"],
        author,
        committer,
    );
    run(dir, &["rev-parse", "HEAD"], ADA, ADA)
}

/// Where `refname` is in the repository at `git_dir`, if anywhere.
fn ref_at(git_dir: &Path, refname: &str) -> Option<String> {
    let output = fixture_command(Some(git_dir))
        .args(["rev-parse", "--verify", "--quiet", refname])
        .output()
        .expect("git runs");
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Every ref of the repository at `git_dir`.
fn refs(git_dir: &Path) -> String {
    let output = fixture_command(Some(git_dir))
        .args(["for-each-ref"])
        .output()
        .expect("git runs");
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// Write an executable script.
fn script(path: &Path, body: &str) {
    std::fs::create_dir_all(path.parent().expect("a parent")).expect("the parent");
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).expect("the script");
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755)).expect("its mode");
}

/// Assert `ran` exited `code`, showing its output otherwise.
fn assert_exit(ran: &Ran, code: u8) {
    assert_eq!(
        ran.code, code,
        "stdout:\n{}\nstderr:\n{}",
        ran.stdout, ran.stderr
    );
}

#[test]
fn pushes_bot_commits_to_a_new_branch() {
    let job = Job::new();
    let ran = job.push(BRANCH, &[]);
    assert_exit(&ran, 0);
    let local = job.local_at(BRANCH);
    assert_eq!(job.remote_at(BRANCH).as_deref(), Some(local.as_str()));
    assert_eq!(ran.stdout, format!("pushed {BRANCH} at {local}\n"));
}

#[test]
fn refuses_the_work_branch() {
    let job = Job::new();
    let before = refs(&job.remote());
    let ran = job.push("master", &[]);
    assert_exit(&ran, 1);
    assert!(
        ran.stderr.contains("refusing to push master"),
        "{}",
        ran.stderr
    );
    assert_eq!(refs(&job.remote()), before);
}

#[test]
fn refuses_a_branch_outside_mintswarm() {
    let job = Job::new();
    job.git(&["branch", "feature/x"]);
    for branch in ["feature/x", "mintswarm/", "mintswarm/a..b"] {
        let ran = job.push(branch, &[]);
        assert_exit(&ran, 1);
        assert!(ran.stderr.contains("mintswarm/*"), "{}", ran.stderr);
    }
    assert_eq!(job.remote_at("feature/x"), None);
}

#[test]
fn refuses_a_missing_branch() {
    let job = Job::new();
    let ran = job.push("mintswarm/absent", &[]);
    assert_exit(&ran, 1);
    assert!(ran.stderr.contains("no local branch"), "{}", ran.stderr);
}

#[test]
fn refuses_without_the_work_branch_remote_ref() {
    let job = Job::new();
    job.git(&["update-ref", "-d", "refs/remotes/origin/master"]);
    let ran = job.push(BRANCH, &[]);
    assert_exit(&ran, 1);
    assert!(ran.stderr.contains("fetch first"), "{}", ran.stderr);
    assert_eq!(job.remote_at(BRANCH), None);
}

#[test]
fn refuses_an_empty_range() {
    let job = Job::new();
    job.git(&["branch", "mintswarm/empty", "refs/remotes/origin/master"]);
    let ran = job.push("mintswarm/empty", &[]);
    assert_exit(&ran, 1);
    assert!(ran.stderr.contains("nothing to push"), "{}", ran.stderr);
    assert_eq!(job.remote_at("mintswarm/empty"), None);
}

#[test]
fn refuses_a_commit_another_author_wrote() {
    let job = Job::new();
    let theirs = job.commit(&[("other.txt", Some("x\n"))], ADA, BOT);
    job.commit(&[("more.txt", Some("y\n"))], BOT, BOT);
    let ran = job.push(BRANCH, &[]);
    assert_exit(&ran, 1);
    assert!(
        ran.stderr.contains(&format!("not the bot: {theirs} ")),
        "{}",
        ran.stderr
    );
    assert_eq!(ran.stderr.matches("not the bot: ").count(), 1);
    assert_eq!(job.remote_at(BRANCH), None);
}

#[test]
fn refuses_a_commit_another_committer_made() {
    let job = Job::new();
    let theirs = job.commit(&[("other.txt", Some("x\n"))], BOT, ADA);
    let ran = job.push(BRANCH, &[]);
    assert_exit(&ran, 1);
    assert!(
        ran.stderr.contains(&format!("not the bot: {theirs} ")),
        "{}",
        ran.stderr
    );
    assert_eq!(job.remote_at(BRANCH), None);
}

#[test]
fn refuses_when_the_bee_config_names_another_app() {
    let job = Job::new();
    job.write_bee_config(
        r#"{"app_id": 2, "slug": "other-bee", "client_id": "Iv1.other", "keychain_service": "other", "bot_user_id": 99}"#,
    );
    let ran = job.push(BRANCH, &[]);
    assert_exit(&ran, 1);
    assert!(ran.stderr.contains("other-bee[bot]"), "{}", ran.stderr);
    assert_eq!(job.remote_at(BRANCH), None);
}

#[test]
fn bee_config_problems_exit_2() {
    let job = Job::new();
    let configs = [
        None,
        Some(r#"{"app_id": 1, "slug": "msw-bee", "client_id": "Iv1.x", "keychain_service": "s"}"#),
        Some(
            r#"{"app_id": 1, "slug": "msw.bee", "client_id": "Iv1.x", "keychain_service": "s", "bot_user_id": 4242}"#,
        ),
    ];
    for config in configs {
        match config {
            Some(text) => job.write_bee_config(text),
            None => std::fs::remove_file(job.bee_config()).expect("removed"),
        }
        let ran = job.push(BRANCH, &[]);
        assert_exit(&ran, 2);
        assert!(ran.stderr.contains("App config"), "{}", ran.stderr);
        assert_eq!(job.remote_at(BRANCH), None);
    }
}

#[test]
fn no_home_without_a_bee_config_variable_exits_2() {
    let mut job = Job::new();
    job.env.remove("HOME");
    job.env.remove("MSW_APP_CONFIG");
    let ran = job.push(BRANCH, &[]);
    assert_exit(&ran, 2);
    assert!(ran.stderr.contains("HOME"), "{}", ran.stderr);
    assert_eq!(job.remote_at(BRANCH), None);
}

#[test]
fn missing_or_non_installation_token_exits_2_before_reading_anything() {
    let mut job = Job::new();
    job.env.insert(
        "MSW_APP_CONFIG".into(),
        job.dir.path().join("no-such-config.json").into(),
    );
    for token in [None, Some(""), Some("ghp_personalToken")] {
        match token {
            Some(token) => job.env.insert("MSW_TOKEN".into(), token.into()),
            None => job.env.remove("MSW_TOKEN"),
        };
        let ran = job.push(BRANCH, &[]);
        assert_exit(&ran, 2);
        assert!(ran.stderr.contains("MSW_TOKEN"), "{}", ran.stderr);
        assert!(!ran.stderr.contains("App config"), "{}", ran.stderr);
        assert_eq!(job.remote_at(BRANCH), None);
    }
}

#[test]
fn usage_errors_exit_2() {
    let job = Job::new();
    let cases: [&[&str]; 8] = [
        &[
            BRANCH,
            "--repo",
            "acme/widgets",
            "--work-branch",
            "master",
            "--force",
        ],
        &[
            BRANCH,
            "--repo",
            "acme/widgets",
            "--work-branch",
            "master",
            "-f",
        ],
        &[
            BRANCH,
            "--repo",
            "acme/widgets",
            "--work-branch",
            "master",
            "--force-with-lease",
        ],
        &[
            BRANCH,
            "extra",
            "--repo",
            "acme/widgets",
            "--work-branch",
            "master",
        ],
        &[BRANCH, "--repo", "acme", "--work-branch", "master"],
        &[BRANCH, "--repo", "acme/wid/gets", "--work-branch", "master"],
        &[BRANCH, "--work-branch", "master"],
        &[BRANCH, "--repo", "acme/widgets", "--work-branch", "a..b"],
    ];
    for args in cases {
        let ran = job.run_in(&job.work(), args);
        assert_exit(&ran, 2);
        assert!(ran.stderr.starts_with("push: usage: "), "{}", ran.stderr);
        assert_eq!(job.remote_at(BRANCH), None);
    }
}

#[test]
fn a_short_lease_names_the_lease() {
    let job = Job::new();
    let ran = job.push(BRANCH, &["--force-with-lease=abc123"]);
    assert_exit(&ran, 2);
    assert!(ran.stderr.contains("--force-with-lease"), "{}", ran.stderr);
    assert_eq!(job.remote_at(BRANCH), None);
}

#[test]
fn refuses_risky_repository_config() {
    let job = Job::new();
    let github = "https://github.com/acme/widgets.git";
    let redirect = format!("file://{}", job.redirect().display());
    let remote = job.remote_url();
    let settings = [
        (format!("url.{redirect}.insteadOf"), remote.clone()),
        ("credential.helper".to_owned(), "store".to_owned()),
        (
            "http.https://github.com/.extraheader".to_owned(),
            "AUTHORIZATION: basic x".to_owned(),
        ),
        ("http.proxy".to_owned(), "http://proxy.invalid".to_owned()),
        ("http.sslVerify".to_owned(), "false".to_owned()),
        (
            "http.https://github.com/.sslCAInfo".to_owned(),
            "/tmp/ca.pem".to_owned(),
        ),
        (format!("remote.{remote}.pushurl"), redirect.clone()),
        (format!("remote.{remote}.url"), redirect.clone()),
        (
            format!("remote.{github}.pushurl"),
            "ssh://git@github.com/acme/widgets.git".to_owned(),
        ),
    ];
    for (key, value) in &settings {
        job.git(&["config", key, value]);
        let ran = job.push(BRANCH, &[]);
        assert_exit(&ran, 1);
        assert!(
            ran.stderr.contains("repository config sets"),
            "{key}: {}",
            ran.stderr
        );
        job.git(&["config", "--unset", key]);
        assert_eq!(job.remote_at(BRANCH), None, "{key}");
        assert_eq!(refs(&job.redirect()), "", "{key}");
    }
}

#[test]
fn refuses_risky_config_from_an_include_and_worktree_config() {
    let job = Job::new();
    let included = job.dir.path().join("included.config");
    std::fs::write(&included, "[http]\n\tproxy = http://proxy.invalid\n").expect("written");
    job.git(&["config", "include.path", included.to_str().expect("UTF-8")]);
    let ran = job.push(BRANCH, &[]);
    assert_exit(&ran, 1);
    assert!(ran.stderr.contains("http.proxy"), "{}", ran.stderr);
    job.git(&["config", "--unset", "include.path"]);

    job.git(&["config", "extensions.worktreeConfig", "true"]);
    job.git(&[
        "config",
        "--worktree",
        "url.https://elsewhere.invalid/.insteadOf",
        "https://github.com/",
    ]);
    let ran = job.push(BRANCH, &[]);
    assert_exit(&ran, 1);
    assert!(ran.stderr.contains("insteadof"), "{}", ran.stderr);
    assert_eq!(job.remote_at(BRANCH), None);
}

#[test]
fn a_non_fast_forward_push_without_a_lease_is_refused() {
    let job = Job::new();
    assert_exit(&job.push(BRANCH, &[]), 0);
    let old = job.local_at(BRANCH);
    job.git(&["reset", "--quiet", "--hard", "refs/remotes/origin/master"]);
    job.commit(&[("src.txt", Some("redone\n"))], BOT, BOT);
    let ran = job.push(BRANCH, &[]);
    assert_exit(&ran, 1);
    assert!(ran.stderr.contains("not a fast-forward"), "{}", ran.stderr);
    assert_eq!(job.remote_at(BRANCH).as_deref(), Some(old.as_str()));
}

#[test]
fn a_stale_lease_is_refused_and_the_right_lease_pushes() {
    let job = Job::new();
    assert_exit(&job.push(BRANCH, &[]), 0);
    let old = job.local_at(BRANCH);
    let base = job.git(&["rev-parse", "refs/remotes/origin/master"]);
    job.git(&["reset", "--quiet", "--hard", &base]);
    let new = job.commit(&[("src.txt", Some("redone\n"))], BOT, BOT);
    let ran = job.push(BRANCH, &[&format!("--force-with-lease={base}")]);
    assert_exit(&ran, 1);
    assert!(
        ran.stderr.contains("not at the force-with-lease commit"),
        "{}",
        ran.stderr
    );
    assert_eq!(job.remote_at(BRANCH).as_deref(), Some(old.as_str()));
    let ran = job.push(BRANCH, &[&format!("--force-with-lease={old}")]);
    assert_exit(&ran, 0);
    assert_eq!(job.remote_at(BRANCH).as_deref(), Some(new.as_str()));
}

#[test]
fn a_missing_lease_commit_exits_2() {
    let job = Job::new();
    let ran = job.push(BRANCH, &[&format!("--force-with-lease={MISSING}")]);
    assert_exit(&ran, 2);
    assert!(
        ran.stderr.contains("fetch the branch's old tip first"),
        "{}",
        ran.stderr
    );
    assert_eq!(job.remote_at(BRANCH), None);
}

#[test]
fn a_push_github_refuses_reports_the_refusal() {
    let job = Job::new();
    script(&job.remote().join("hooks/pre-receive"), "exit 1");
    let ran = job.push(BRANCH, &[]);
    assert_exit(&ran, 1);
    assert!(
        ran.stderr.contains("GitHub refused the update"),
        "{}",
        ran.stderr
    );
    assert!(ran.stderr.contains("git's reason: "), "{}", ran.stderr);
    assert_eq!(job.remote_at(BRANCH), None);
}

/// A job whose work branch already has `.github/workflows/ci.yml`.
fn job_with_a_workflow() -> Job {
    let job = Job::new();
    job.git(&["checkout", "--quiet", "master"]);
    job.commit(
        &[(".github/workflows/ci.yml", Some("on: push\n"))],
        ADA,
        ADA,
    );
    job.git(&["update-ref", "refs/remotes/origin/master", "HEAD"]);
    job.git(&["branch", "--force", "mintswarm/2-flow", "HEAD"]);
    job.git(&["checkout", "--quiet", "mintswarm/2-flow"]);
    job
}

#[test]
fn a_workflow_change_needs_workflows_write() {
    let cases: [(&str, Option<&str>); 3] = [
        (".github/workflows/new.yml", Some("on: pull_request\n")),
        (".github/workflows/ci.yml", Some("on: [push]\n")),
        (".github/workflows/ci.yml", None),
    ];
    for (path, content) in cases {
        let job = job_with_a_workflow();
        job.commit(&[(path, content)], BOT, BOT);
        let ran = job.push("mintswarm/2-flow", &[]);
        assert_exit(&ran, 2);
        assert!(ran.stderr.contains("workflows: write"), "{}", ran.stderr);
        assert_eq!(job.remote_at("mintswarm/2-flow"), None);
        let ran = job.push("mintswarm/2-flow", &["--workflows-write"]);
        assert_exit(&ran, 0);
        assert_eq!(
            job.remote_at("mintswarm/2-flow"),
            Some(job.local_at("mintswarm/2-flow"))
        );
    }
}

#[test]
fn a_rebase_onto_a_workflow_change_needs_workflows_write_with_a_lease() {
    let job = Job::new();
    assert_exit(&job.push(BRANCH, &[]), 0);
    let old = job.local_at(BRANCH);
    job.git(&["checkout", "--quiet", "master"]);
    job.commit(
        &[(".github/workflows/ci.yml", Some("on: push\n"))],
        ADA,
        ADA,
    );
    job.git(&["update-ref", "refs/remotes/origin/master", "HEAD"]);
    job.git(&["checkout", "--quiet", "-B", BRANCH, "HEAD"]);
    job.commit(&[("src.txt", Some("work\n"))], BOT, BOT);
    let lease = format!("--force-with-lease={old}");
    let ran = job.push(BRANCH, &[&lease]);
    assert_exit(&ran, 2);
    assert!(ran.stderr.contains("workflows: write"), "{}", ran.stderr);
    assert_eq!(job.remote_at(BRANCH).as_deref(), Some(old.as_str()));
    let ran = job.push(BRANCH, &[&lease, "--workflows-write"]);
    assert_exit(&ran, 0);
    assert_eq!(job.remote_at(BRANCH), Some(job.local_at(BRANCH)));
}

#[test]
fn workflow_commits_on_the_work_branch_alone_need_nothing() {
    let job = job_with_a_workflow();
    job.commit(&[("src.txt", Some("work\n"))], BOT, BOT);
    let ran = job.push("mintswarm/2-flow", &[]);
    assert_exit(&ran, 0);
}

#[test]
fn pushes_from_a_linked_worktree() {
    let job = Job::new();
    let linked = job.dir.path().join("linked");
    job.git(&[
        "worktree",
        "add",
        "--quiet",
        "-b",
        "mintswarm/3-linked",
        linked.to_str().expect("UTF-8"),
        "refs/remotes/origin/master",
    ]);
    let tip = commit_in(&linked, &[("linked.txt", Some("l\n"))], BOT, BOT);
    let ran = job.run_in(
        &linked,
        &[
            "mintswarm/3-linked",
            "--repo",
            "acme/widgets",
            "--work-branch",
            "master",
        ],
    );
    assert_exit(&ran, 0);
    assert_eq!(job.remote_at("mintswarm/3-linked"), Some(tip));
}

#[test]
fn another_work_branch_is_honoured() {
    let job = Job::with_work("develop");
    let ran = job.push_into("develop", "develop", &[]);
    assert_exit(&ran, 1);
    assert!(
        ran.stderr.contains("refusing to push develop"),
        "{}",
        ran.stderr
    );
    let ran = job.push_into(BRANCH, "master", &[]);
    assert_exit(&ran, 1);
    assert!(
        ran.stderr.contains("origin/master: fetch first"),
        "{}",
        ran.stderr
    );
    let ran = job.push_into(BRANCH, "develop", &[]);
    assert_exit(&ran, 0);
    assert_eq!(job.remote_at(BRANCH), Some(job.local_at(BRANCH)));
}

#[test]
fn hooks_never_run() {
    let job = Job::new();
    let marker = job.dir.path().join("hook-ran");
    let body = format!("touch '{}'", marker.display());
    script(&job.work().join(".git/hooks/pre-push"), &body);
    let hooks = job.dir.path().join("hooks");
    script(&hooks.join("pre-push"), &body);
    script(&hooks.join("reference-transaction"), &body);
    job.git(&["config", "core.hooksPath", hooks.to_str().expect("UTF-8")]);
    let ran = job.push(BRANCH, &[]);
    assert_exit(&ran, 0);
    assert!(!marker.exists(), "a hook ran");
}

/// Whether any file under `dir` holds `needle`.
fn holds(dir: &Path, needle: &[u8]) -> bool {
    std::fs::read_dir(dir).expect("readable").any(|entry| {
        let path = entry.expect("an entry").path();
        let meta = std::fs::symlink_metadata(&path).expect("metadata");
        if meta.is_dir() {
            holds(&path, needle)
        } else {
            std::fs::read(&path)
                .is_ok_and(|bytes| bytes.windows(needle.len()).any(|window| window == needle))
        }
    })
}

#[test]
fn leaves_git_config_unchanged_and_the_token_nowhere() {
    let job = Job::new();
    let config = job.work().join(".git/config");
    let before = std::fs::read(&config).expect("the config");
    let ran = job.push(BRANCH, &[]);
    assert_exit(&ran, 0);
    assert_eq!(std::fs::read(&config).expect("the config"), before);
    assert!(!ran.stdout.contains(TOKEN) && !ran.stderr.contains(TOKEN));
    for dir in [job.work().join(".git"), job.remote(), job.home()] {
        assert!(!holds(&dir, TOKEN.as_bytes()), "{}", dir.display());
    }
}

#[test]
fn escapes_control_characters_in_a_refusal_reason() {
    assert_eq!(
        escape("plain text (hook declined)"),
        "plain text (hook declined)"
    );
    assert_eq!(
        escape("a\nb\rc\td\x1b[31me\u{9b}"),
        "a\\nb\\rc\\td\\u{1b}[31me\\u{9b}"
    );
}

/// The `ReportPush` calls a [`Tools`] service received.
type Reports = Arc<Mutex<Vec<ReportPushRequest>>>;

/// A job tools service that records each `ReportPush` and answers it OK; it serves nothing else.
#[derive(Clone, Default)]
struct Recording {
    reports: Reports,
}

#[tonic::async_trait]
impl JobToolsService for Recording {
    async fn save_memory(
        &self,
        _request: Request<SaveMemoryRequest>,
    ) -> Result<Response<SaveMemoryResponse>, Status> {
        Err(Status::unimplemented("not served"))
    }

    async fn recall(
        &self,
        _request: Request<RecallRequest>,
    ) -> Result<Response<RecallResponse>, Status> {
        Err(Status::unimplemented("not served"))
    }

    async fn bind_stage(
        &self,
        _request: Request<BindStageRequest>,
    ) -> Result<Response<BindStageResponse>, Status> {
        Err(Status::unimplemented("not served"))
    }

    async fn end_job(
        &self,
        _request: Request<EndJobRequest>,
    ) -> Result<Response<EndJobResponse>, Status> {
        Err(Status::unimplemented("not served"))
    }

    async fn project_facts(
        &self,
        _request: Request<ProjectFactsRequest>,
    ) -> Result<Response<ProjectFactsResponse>, Status> {
        Err(Status::unimplemented("not served"))
    }

    async fn status(
        &self,
        _request: Request<StatusRequest>,
    ) -> Result<Response<StatusResponse>, Status> {
        Err(Status::unimplemented("not served"))
    }

    async fn report_push(
        &self,
        request: Request<ReportPushRequest>,
    ) -> Result<Response<ReportPushResponse>, Status> {
        self.reports
            .lock()
            .expect("the report log is not poisoned")
            .push(request.into_inner());
        Ok(Response::new(ReportPushResponse {}))
    }

    async fn decide_permission(
        &self,
        _request: Request<DecidePermissionRequest>,
    ) -> Result<Response<DecidePermissionResponse>, Status> {
        Err(Status::unimplemented("not served"))
    }

    async fn request_permission(
        &self,
        _request: Request<RequestPermissionRequest>,
    ) -> Result<Response<RequestPermissionResponse>, Status> {
        Err(Status::unimplemented("not served"))
    }
    async fn assess_memory(
        &self,
        _request: Request<AssessMemoryRequest>,
    ) -> Result<Response<AssessMemoryResponse>, Status> {
        Err(Status::unimplemented("not served"))
    }
}

/// A [`Recording`] service on a runner directory's tools socket, served on its own runtime.
struct Tools {
    reports: Reports,
    _runtime: tokio::runtime::Runtime,
}

impl Tools {
    /// Serves a recording service on `runner`'s `run/tools.sock`.
    fn serve(runner: &Path) -> Tools {
        std::fs::create_dir_all(runner.join("run")).expect("the run directory");
        let socket = runner.join(crate::runner_dir::TOOLS_SOCKET);
        let service = Recording::default();
        let reports = Arc::clone(&service.reports);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("a runtime");
        let listener = runtime
            .block_on(async { UnixListener::bind(&socket) })
            .expect("the socket binds");
        runtime.spawn(
            Server::builder()
                .add_service(JobToolsServiceServer::new(service))
                .serve_with_incoming(UnixListenerStream::new(listener)),
        );
        Tools {
            reports,
            _runtime: runtime,
        }
    }

    fn reports(&self) -> Vec<ReportPushRequest> {
        self.reports
            .lock()
            .expect("the report log is not poisoned")
            .clone()
    }
}

#[test]
fn a_lease_push_of_a_clean_rebase_reports_the_shape_kept() {
    let job = Job::new();
    let tools = Tools::serve(job.runner.path());
    let ran = job.push(BRANCH, &[]);
    assert_exit(&ran, 0);
    assert!(tools.reports().is_empty(), "a first push reports nothing");
    let old = job.local_at(BRANCH);

    job.git(&["checkout", "--quiet", "master"]);
    job.commit(&[("README", Some("hello again\n"))], ADA, ADA);
    job.git(&["update-ref", "refs/remotes/origin/master", "HEAD"]);
    job.git(&["checkout", "--quiet", BRANCH]);
    run(&job.work(), &["rebase", "--quiet", "master"], BOT, BOT);
    let new = job.local_at(BRANCH);
    assert_ne!(old, new);

    let ran = job.push(BRANCH, &[&format!("--force-with-lease={old}")]);
    assert_exit(&ran, 0);
    assert_eq!(ran.stderr, "");
    assert_eq!(
        tools.reports(),
        [ReportPushRequest {
            owner_name: "acme/widgets".to_owned(),
            branch: BRANCH.to_owned(),
            previous_head: old,
            head: new,
            shape_kept: true,
        }]
    );
}

#[test]
fn a_fast_forward_push_of_a_new_commit_reports_the_shape_changed() {
    let job = Job::new();
    let tools = Tools::serve(job.runner.path());
    assert_exit(&job.push(BRANCH, &[]), 0);
    let old = job.local_at(BRANCH);
    let new = job.commit(&[("more.txt", Some("more\n"))], BOT, BOT);
    let ran = job.push(BRANCH, &[]);
    assert_exit(&ran, 0);
    assert_eq!(
        tools.reports(),
        [ReportPushRequest {
            owner_name: "acme/widgets".to_owned(),
            branch: BRANCH.to_owned(),
            previous_head: old,
            head: new,
            shape_kept: false,
        }]
    );
}

#[test]
fn pushing_the_same_head_again_reports_nothing_more() {
    let job = Job::new();
    let tools = Tools::serve(job.runner.path());
    assert_exit(&job.push(BRANCH, &[]), 0);
    let old = job.local_at(BRANCH);
    let new = job.commit(&[("more.txt", Some("more\n"))], BOT, BOT);
    assert_exit(&job.push(BRANCH, &[]), 0);
    let again = job.push(BRANCH, &[]);
    assert_exit(&again, 0);
    assert_eq!(again.stdout, format!("pushed {BRANCH} at {new}\n"));
    assert_eq!(again.stderr, "");
    assert_eq!(
        tools.reports(),
        [ReportPushRequest {
            owner_name: "acme/widgets".to_owned(),
            branch: BRANCH.to_owned(),
            previous_head: old,
            head: new,
            shape_kept: false,
        }]
    );
}

#[test]
fn a_first_push_reports_nothing() {
    let job = Job::new();
    let tools = Tools::serve(job.runner.path());
    let ran = job.push(BRANCH, &[]);
    assert_exit(&ran, 0);
    assert_eq!(ran.stderr, "");
    assert!(tools.reports().is_empty());
}

#[test]
fn without_the_daemon_the_push_still_succeeds_and_says_the_shape_was_not_reported() {
    let job = Job::new();
    assert_exit(&job.push(BRANCH, &[]), 0);
    let new = job.commit(&[("more.txt", Some("more\n"))], BOT, BOT);
    let ran = job.push(BRANCH, &[]);
    assert_exit(&ran, 0);
    assert_eq!(ran.stdout, format!("pushed {BRANCH} at {new}\n"));
    assert_eq!(job.remote_at(BRANCH).as_deref(), Some(new.as_str()));
    assert!(
        ran.stderr.starts_with("push: shape not reported: "),
        "{}",
        ran.stderr
    );
    assert_eq!(ran.stderr.lines().count(), 1, "{}", ran.stderr);
}
