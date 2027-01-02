//! `mintswarm-runner tool job-agent`, run as the built binary against a scripted
//! `JobToolsService` on a Unix socket in a temporary runner directory, with a temporary directory
//! built inline: binding writes the per-job agent after one `BindStage`, in any directory,
//! rebinding keeps an identical file, a refused name makes no call and writes nothing, and
//! `--remove` ends the job and deletes only its own agents, even when `EndJob` fails. In a git
//! work tree, the main checkout, a linked worktree or a subdirectory, the agent is listed once in
//! the exclude file git reads, so `git status` and `tool commit` leave it out, and `--remove`
//! drops the lines of the agents it deleted. Git runs with no global or system config.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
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
use tonic::{Request, Response, Status};

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// The pin the scripted service answers `BindStage` with.
const PIN: &str = "0123456789abcdef0123456789abcdef01234567";

/// The stage the main checkout holds.
const PLAN: &str = "---\n\
                    name: plan\n\
                    description: The plan stage.\n\
                    capabilities: [read, shell]\n\
                    tier: strong\n\
                    ---\n\
                    # Plan\n";

/// The calls the scripted service received, as `BindStage <job> <step>` and `EndJob <job>`.
type Calls = Arc<Mutex<Vec<String>>>;

/// A scripted job tools service: it records its calls, and answers them with OK or with the
/// failure it is given.
#[derive(Clone)]
struct Scripted {
    calls: Calls,
    failure: Option<Status>,
}

impl Scripted {
    fn record(&self, call: String) -> Result<(), Status> {
        self.calls
            .lock()
            .expect("the call log is not poisoned")
            .push(call);
        match &self.failure {
            Some(status) => Err(status.clone()),
            None => Ok(()),
        }
    }
}

#[tonic::async_trait]
impl JobToolsService for Scripted {
    async fn save_memory(
        &self,
        _request: Request<SaveMemoryRequest>,
    ) -> Result<Response<SaveMemoryResponse>, Status> {
        Err(Status::unimplemented("not scripted"))
    }

    async fn recall(
        &self,
        _request: Request<RecallRequest>,
    ) -> Result<Response<RecallResponse>, Status> {
        Err(Status::unimplemented("not scripted"))
    }

    async fn bind_stage(
        &self,
        request: Request<BindStageRequest>,
    ) -> Result<Response<BindStageResponse>, Status> {
        let request = request.into_inner();
        self.record(format!("BindStage {} {}", request.job_id, request.step))?;
        Ok(Response::new(BindStageResponse {
            pin: PIN.to_owned(),
        }))
    }

    async fn end_job(
        &self,
        request: Request<EndJobRequest>,
    ) -> Result<Response<EndJobResponse>, Status> {
        self.record(format!("EndJob {}", request.into_inner().job_id))?;
        Ok(Response::new(EndJobResponse {}))
    }

    async fn project_facts(
        &self,
        _request: Request<ProjectFactsRequest>,
    ) -> Result<Response<ProjectFactsResponse>, Status> {
        Err(Status::unimplemented("not scripted"))
    }

    async fn status(
        &self,
        _request: Request<StatusRequest>,
    ) -> Result<Response<StatusResponse>, Status> {
        Err(Status::unimplemented("not scripted"))
    }

    async fn report_push(
        &self,
        _request: Request<ReportPushRequest>,
    ) -> Result<Response<ReportPushResponse>, Status> {
        Err(Status::unimplemented("not scripted"))
    }

    async fn decide_permission(
        &self,
        _request: Request<DecidePermissionRequest>,
    ) -> Result<Response<DecidePermissionResponse>, Status> {
        Err(Status::unimplemented("not scripted"))
    }

    async fn request_permission(
        &self,
        _request: Request<RequestPermissionRequest>,
    ) -> Result<Response<RequestPermissionResponse>, Status> {
        Err(Status::unimplemented("not scripted"))
    }
    async fn assess_memory(
        &self,
        _request: Request<AssessMemoryRequest>,
    ) -> Result<Response<AssessMemoryResponse>, Status> {
        Err(Status::unimplemented("not scripted"))
    }
}

/// A main checkout and a runner directory serving the scripted service on its tools socket.
struct Fixture {
    main: TempDir,
    runner: TempDir,
    calls: Calls,
    _runtime: tokio::runtime::Runtime,
}

impl Fixture {
    /// A fixture whose service answers every call OK.
    fn new() -> Fixture {
        Fixture::with(None)
    }

    /// A fixture whose service answers every call with `failure`, when given.
    fn with(failure: Option<Status>) -> Fixture {
        let main = TempDir::new().expect("the fixture is set up");
        write(main.path(), ".mintswarm/pipelines/agents/plan.md", PLAN);
        write(main.path(), ".claude/agents/msw-plan.md", "committed\n");
        // macOS temporary directories are long, and a socket path holds at most 103 bytes.
        let runner = tempfile::Builder::new()
            .prefix("ja")
            .tempdir_in("/tmp")
            .expect("the fixture is set up");
        fs::create_dir(runner.path().join("run")).expect("the fixture is set up");
        let socket = runner.path().join("run/tools.sock");
        let calls = Calls::default();
        let service = Scripted {
            calls: calls.clone(),
            failure,
        };
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .expect("the fixture is set up");
        let listener = runtime
            .block_on(async { UnixListener::bind(&socket) })
            .expect("the fixture is set up");
        runtime.spawn(
            tonic::transport::Server::builder()
                .add_service(JobToolsServiceServer::new(service))
                .serve_with_incoming(UnixListenerStream::new(listener)),
        );
        Fixture {
            main,
            runner,
            calls,
            _runtime: runtime,
        }
    }

    fn socket(&self) -> PathBuf {
        self.runner.path().join("run/tools.sock")
    }

    fn calls(&self) -> Vec<String> {
        self.calls
            .lock()
            .expect("the call log is not poisoned")
            .clone()
    }

    fn agent(&self, name: &str) -> PathBuf {
        self.main.path().join(".claude/agents").join(name)
    }

    /// `tool job-agent --worktree <the fixture's directory>` with `args`, with the runner directory as the
    /// work directory.
    fn run(&self, args: &[&str]) -> Output {
        self.run_in(self.main.path(), args)
    }

    fn run_in(&self, worktree: &Path, args: &[&str]) -> Output {
        hermetic(&mut Command::new(BIN))
            .arg("--work-dir")
            .arg(self.runner.path())
            .args(["tool", "job-agent", "--worktree"])
            .arg(worktree)
            .args(args)
            .output()
            .expect("mintswarm-runner runs")
    }

    /// Makes the main checkout a git repository on `main` whose first commit holds its files.
    fn init_git(&self) {
        let main = self.main.path();
        git(main, &["init", "-q", "-b", "main"]);
        git(main, &["add", "."]);
        git(main, &["commit", "-q", "-m", "base"]);
    }
}

/// The variables that name a repository, which no git command of these tests inherits.
const GIT_LOCATION_VARIABLES: [&str; 6] = [
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_COMMON_DIR",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_PREFIX",
];

/// `command` without [`GIT_LOCATION_VARIABLES`], with no global or system git config and the
/// fixture's author and committer.
fn hermetic(command: &mut Command) -> &mut Command {
    for name in GIT_LOCATION_VARIABLES {
        command.env_remove(name);
    }
    command
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_AUTHOR_NAME", "Fixture Author")
        .env("GIT_AUTHOR_EMAIL", "author@example.invalid")
        .env("GIT_COMMITTER_NAME", "Fixture Committer")
        .env("GIT_COMMITTER_EMAIL", "committer@example.invalid")
}

/// `git ARGS` in `dir`, which must succeed; its stdout.
fn git(dir: &Path, args: &[&str]) -> String {
    let output = hermetic(&mut Command::new("git"))
        .current_dir(dir)
        .args(args)
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).expect("git's stdout is UTF-8")
}

/// The exclude file git reads for the work tree `dir` is in.
fn exclude_file(dir: &Path) -> PathBuf {
    let path = git(dir, &["rev-parse", "--git-path", "info/exclude"]);
    dir.join(path.trim_end_matches('\n'))
}

/// How many lines of `text` are `line`.
fn count(text: &str, line: &str) -> usize {
    text.lines().filter(|candidate| *candidate == line).count()
}

/// The exclude line of the plan agent of job `j` at the top of the work tree.
const PLAN_LINE: &str = "/.claude/agents/msw-job-j--plan.md";

fn write(root: &Path, path: &str, text: &str) {
    let path = root.join(path);
    fs::create_dir_all(path.parent().expect("the fixture is set up"))
        .expect("the fixture is set up");
    fs::write(path, text).expect("the fixture is set up");
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("stderr is UTF-8")
}

/// Exit 2 with one `job-agent: ` line on stderr.
fn assert_refused(output: &Output) {
    assert_eq!(output.status.code(), Some(2), "{}", stderr(output));
    let stderr = stderr(output);
    assert_eq!(stderr.lines().count(), 1, "{stderr}");
    assert!(stderr.starts_with("job-agent: "), "{stderr}");
}

#[test]
fn binding_writes_the_per_job_agent_after_one_bind_stage() {
    let fixture = Fixture::new();
    let output = fixture.run(&["--job", "j", "--stage", "plan"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        format!("pin {PIN}\nwrote .claude/agents/msw-job-j--plan.md\n")
    );
    assert_eq!(fixture.calls(), ["BindStage j plan"]);
    let text = fs::read_to_string(fixture.agent("msw-job-j--plan.md")).unwrap();
    let bundle = fixture.main.path().join("build/mcp/job-mcp/index.mjs");
    let expected = format!(
        "---\n\
         # Generated from .mintswarm/pipelines/agents/plan.md by mintswarm-runner tool job-agent; do not \
         edit.\n\
         name: msw-job-j--plan\n\
         description: \"The plan stage.\"\n\
         tools: Read, Bash, mcp__mintswarm-job__save_memory, mcp__mintswarm-job__recall\n\
         model: opus\n\
         mcpServers:\n\
         \x20 - mintswarm-job:\n\
         \x20     type: stdio\n\
         \x20     command: \"node\"\n\
         \x20     args: [\"{}\", \"--job\", \"j\", \"--step\", \"plan\", \"--socket\", \"{}\"]\n\
         ---\n\
         # Plan\n",
        bundle.display(),
        fixture.socket().display(),
    );
    assert_eq!(text, expected);
    assert_eq!(
        fs::read_to_string(fixture.agent("msw-plan.md")).unwrap(),
        "committed\n"
    );
}

#[test]
fn rebinding_keeps_an_identical_file_and_refuses_a_different_one() {
    let fixture = Fixture::new();
    assert_eq!(
        fixture
            .run(&["--job", "j", "--stage", "plan"])
            .status
            .code(),
        Some(0)
    );
    let output = fixture.run(&["--job", "j", "--stage", "plan"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        format!("pin {PIN}\nkept .claude/agents/msw-job-j--plan.md\n")
    );
    fs::write(fixture.agent("msw-job-j--plan.md"), "edited\n").unwrap();
    let output = fixture.run(&["--job", "j", "--stage", "plan"]);
    assert_refused(&output);
    assert_eq!(
        stderr(&output),
        "job-agent: .claude/agents/msw-job-j--plan.md exists and differs from the rendered \
         agent; delete .claude/agents/msw-job-j--plan.md and bind again, which keeps the job and \
         its pin\n"
    );
    assert_eq!(fixture.calls(), ["BindStage j plan", "BindStage j plan"]);
    assert_eq!(
        fs::read_to_string(fixture.agent("msw-job-j--plan.md")).unwrap(),
        "edited\n"
    );
}

#[test]
fn a_failed_bind_writes_nothing() {
    let fixture = Fixture::with(Some(Status::internal("scripted")));
    let output = fixture.run(&["--job", "j", "--stage", "plan"]);
    assert_refused(&output);
    assert_eq!(fixture.calls(), ["BindStage j plan"]);
    assert!(!fixture.agent("msw-job-j--plan.md").exists());
}

#[test]
fn names_outside_the_pattern_and_unknown_stages_are_refused_before_any_call() {
    let fixture = Fixture::new();
    for args in [
        &["--job", "J-", "--stage", "plan"][..],
        &["--job", "j-", "--stage", "plan"],
        &["--job", "a--b", "--stage", "plan"],
        &["--job", "j", "--stage", "Plan"],
        &["--job", "j", "--stage", "review"],
        &["--job", "j_x", "--remove"],
    ] {
        let output = fixture.run(args);
        assert_refused(&output);
        assert_eq!(stdout(&output), "", "{args:?}");
    }
    assert!(fixture.calls().is_empty());
    let agents: Vec<_> = fs::read_dir(fixture.main.path().join(".claude/agents"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(agents, ["msw-plan.md"]);
}

#[test]
fn in_any_directory_it_binds_and_writes() {
    let fixture = Fixture::new();
    type Shape = fn(&Path);
    let cases: [(&str, Shape); 3] = [
        ("a linked worktree's .git file", |dir| {
            fs::write(dir.join(".git"), "gitdir: /elsewhere\n").unwrap();
        }),
        ("a .git symbolic link", |dir| {
            let target = dir.join("real-git");
            fs::create_dir(&target).unwrap();
            std::os::unix::fs::symlink(&target, dir.join(".git")).unwrap();
        }),
        ("no .git and no setup file", |_| {}),
    ];
    for (name, shape) in cases {
        let dir = TempDir::new().unwrap();
        write(dir.path(), ".mintswarm/pipelines/agents/plan.md", PLAN);
        shape(dir.path());
        let output = fixture.run_in(dir.path(), &["--job", "j", "--stage", "plan"]);
        assert_eq!(output.status.code(), Some(0), "{name}: {}", stderr(&output));
        assert_eq!(
            stdout(&output),
            format!("pin {PIN}\nwrote .claude/agents/msw-job-j--plan.md\n"),
            "{name}"
        );
        assert!(
            dir.path()
                .join(".claude/agents/msw-job-j--plan.md")
                .is_file(),
            "{name}"
        );
        assert!(!dir.path().join("real-git/info").exists(), "{name}");
        assert!(!dir.path().join(".git/info").exists(), "{name}");
    }
    assert_eq!(fixture.calls(), ["BindStage j plan"; 3]);
}

#[test]
fn remove_ends_the_job_and_deletes_only_its_agents() {
    for (failure, code) in [(None, 0), (Some(Status::internal("scripted")), 2)] {
        let fixture = Fixture::with(failure);
        for name in [
            "msw-job-j--plan.md",
            "msw-job-j--review.md",
            "msw-job-j-x--plan.md",
            "msw-job-j---plan.md",
        ] {
            fs::write(fixture.agent(name), "agent\n").unwrap();
        }
        let output = fixture.run(&["--job", "j", "--remove"]);
        assert_eq!(output.status.code(), Some(code), "{}", stderr(&output));
        assert_eq!(
            stdout(&output),
            "removed .claude/agents/msw-job-j--plan.md\n\
             removed .claude/agents/msw-job-j--review.md\n"
        );
        assert_eq!(fixture.calls(), ["EndJob j"]);
        assert!(!fixture.agent("msw-job-j--plan.md").exists());
        assert!(!fixture.agent("msw-job-j--review.md").exists());
        for kept in ["msw-job-j-x--plan.md", "msw-job-j---plan.md", "msw-plan.md"] {
            assert!(fixture.agent(kept).exists(), "{kept}");
        }
        if code == 2 {
            assert_refused(&output);
        }
    }
}

#[test]
fn an_absent_socket_says_the_runner_is_not_running() {
    let fixture = Fixture::new();
    fs::remove_file(fixture.socket()).unwrap();
    let output = fixture.run(&["--job", "j", "--stage", "plan"]);
    assert_refused(&output);
    assert!(
        stderr(&output).starts_with("job-agent: the runner is not running: "),
        "{}",
        stderr(&output)
    );
    assert!(!fixture.agent("msw-job-j--plan.md").exists());
}

#[test]
fn in_a_git_work_tree_the_agent_is_excluded_and_git_status_is_clean() {
    let fixture = Fixture::new();
    let main = fixture.main.path();
    write(main, "sub/.mintswarm/pipelines/agents/plan.md", PLAN);
    fixture.init_git();
    let status = |dir: &Path| git(dir, &["status", "--porcelain", "--untracked-files=all"]);

    let output = fixture.run(&["--job", "j", "--stage", "plan"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        format!("pin {PIN}\nwrote .claude/agents/msw-job-j--plan.md\n")
    );
    assert!(fixture.agent("msw-job-j--plan.md").is_file());
    assert_eq!(status(main), "");
    let exclude = exclude_file(main);
    assert_eq!(count(&fs::read_to_string(&exclude).unwrap(), PLAN_LINE), 1);

    // a linked worktree: the common directory's exclude file
    let linked_parent = TempDir::new().unwrap();
    let linked = linked_parent.path().join("linked");
    git(main, &["worktree", "add", "-q", linked.to_str().unwrap()]);
    let output = fixture.run_in(&linked, &["--job", "k", "--stage", "plan"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(linked.join(".claude/agents/msw-job-k--plan.md").is_file());
    assert_eq!(status(&linked), "");
    assert_eq!(
        exclude_file(&linked).canonicalize().unwrap(),
        exclude.canonicalize().unwrap()
    );
    let text = fs::read_to_string(&exclude).unwrap();
    assert_eq!(count(&text, PLAN_LINE), 1, "{text}");
    assert_eq!(
        count(&text, "/.claude/agents/msw-job-k--plan.md"),
        1,
        "{text}"
    );

    // a subdirectory: the line is anchored under its prefix
    let sub = main.join("sub");
    let output = fixture.run_in(&sub, &["--job", "j", "--stage", "plan"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(sub.join(".claude/agents/msw-job-j--plan.md").is_file());
    assert_eq!(status(main), "");
    let text = fs::read_to_string(&exclude).unwrap();
    assert_eq!(
        count(&text, "/sub/.claude/agents/msw-job-j--plan.md"),
        1,
        "{text}"
    );
}

#[test]
fn a_commit_by_tool_commit_after_binding_holds_no_per_job_agent() {
    let fixture = Fixture::new();
    let main = fixture.main.path();
    fixture.init_git();
    let output = fixture.run(&["--job", "j", "--stage", "plan"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    write(main, "change.txt", "change\n");

    let bee = TempDir::new().unwrap();
    fs::create_dir(bee.path().join("home")).unwrap();
    fs::write(
        bee.path().join("bee-app.json"),
        r#"{"app_id": 1, "slug": "test-bee", "client_id": "Iv1test",
            "keychain_service": "test-bee", "key_store": "file", "bot_user_id": 42}"#,
    )
    .unwrap();
    let output = hermetic(
        Command::new(BIN)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", bee.path().join("home"))
            .env("MSW_APP_CONFIG", bee.path().join("bee-app.json")),
    )
    .current_dir(main)
    .args([
        "tool",
        "commit",
        "--worktree",
        ".",
        "-m",
        "change",
        "--",
        ".",
    ])
    .output()
    .expect("the tool runs");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));

    assert_eq!(
        git(main, &["show", "--name-only", "--format=", "HEAD"]),
        "change.txt\n"
    );
    let files = git(main, &["ls-files"]);
    assert!(!files.contains("msw-job-"), "{files}");
    assert!(fixture.agent("msw-job-j--plan.md").is_file());
}

#[test]
fn binding_twice_lists_the_path_once_and_keeps_other_lines() {
    let fixture = Fixture::new();
    let main = fixture.main.path();
    fixture.init_git();
    let exclude = exclude_file(main);
    fs::create_dir_all(exclude.parent().unwrap()).unwrap();
    fs::write(&exclude, "# mine\n*.log").unwrap();
    for done in ["wrote", "kept"] {
        let output = fixture.run(&["--job", "j", "--stage", "plan"]);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        assert_eq!(
            stdout(&output),
            format!("pin {PIN}\n{done} .claude/agents/msw-job-j--plan.md\n")
        );
    }
    assert_eq!(
        fs::read_to_string(&exclude).unwrap(),
        format!("# mine\n*.log\n{PLAN_LINE}\n")
    );
}

#[test]
fn remove_drops_the_lines_of_the_agents_it_deletes() {
    for (failure, code) in [(None, 0), (Some(Status::internal("scripted")), 2)] {
        let fixture = Fixture::with(failure);
        let main = fixture.main.path();
        fixture.init_git();
        let exclude = exclude_file(main);
        fs::create_dir_all(exclude.parent().unwrap()).unwrap();
        fs::write(&exclude, format!("# mine\n{PLAN_LINE}\n*.log\n")).unwrap();
        fs::write(fixture.agent("msw-job-j--plan.md"), "agent\n").unwrap();
        fs::set_permissions(&exclude, fs::Permissions::from_mode(0o640)).unwrap();
        let output = fixture.run(&["--job", "j", "--remove"]);
        assert_eq!(output.status.code(), Some(code), "{}", stderr(&output));
        assert_eq!(
            stdout(&output),
            "removed .claude/agents/msw-job-j--plan.md\n"
        );
        assert!(!fixture.agent("msw-job-j--plan.md").exists());
        assert_eq!(fs::read_to_string(&exclude).unwrap(), "# mine\n*.log\n");
        let mode = fs::metadata(&exclude).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o640, "the exclude file keeps its mode");
    }

    let fixture = Fixture::new();
    let main = fixture.main.path();
    fixture.init_git();
    let output = fixture.run(&["--job", "j", "--stage", "plan"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let output = fixture.run(&["--job", "j", "--remove"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let text = fs::read_to_string(exclude_file(main)).unwrap();
    assert_eq!(count(&text, PLAN_LINE), 0, "{text}");
}

#[test]
fn a_failed_deletion_still_drops_the_lines_of_the_agents_deleted_before_it() {
    let fixture = Fixture::new();
    let main = fixture.main.path();
    fixture.init_git();
    let review_line = "/.claude/agents/msw-job-j--review.md";
    let exclude = exclude_file(main);
    fs::create_dir_all(exclude.parent().unwrap()).unwrap();
    fs::write(&exclude, format!("{PLAN_LINE}\n{review_line}\n")).unwrap();
    fs::write(fixture.agent("msw-job-j--plan.md"), "agent\n").unwrap();
    // a non-empty directory that cannot be deleted as a file
    write(main, ".claude/agents/msw-job-j--review.md/keep", "keep\n");

    let output = fixture.run(&["--job", "j", "--remove"]);
    assert_refused(&output);
    assert!(
        stderr(&output)
            .starts_with("job-agent: cannot remove .claude/agents/msw-job-j--review.md: "),
        "{}",
        stderr(&output)
    );
    assert_eq!(
        stdout(&output),
        "removed .claude/agents/msw-job-j--plan.md\n"
    );
    assert!(!fixture.agent("msw-job-j--plan.md").exists());
    assert_eq!(
        fs::read_to_string(&exclude).unwrap(),
        format!("{review_line}\n")
    );
}
