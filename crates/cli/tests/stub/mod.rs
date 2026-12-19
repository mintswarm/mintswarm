//! A stub `ObserveService` on loopback, which logs every request and answers fixed responses,
//! and a temporary home to run the built `mintswarm` binary in.
//!
//! `GetItem` for [`MISSING_ITEM`] answers `NOT_FOUND` with the `ErrorInfo` reason
//! `ITEM_NOT_FOUND`, and `GetJob` for [`BAD_JOB`] answers `INVALID_ARGUMENT` with no details.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::{Arc, Mutex};

use mintswarm_proto::control::v1::observe_service_server::{ObserveService, ObserveServiceServer};
use mintswarm_proto::control::v1::{
    Budget, GetBudgetRequest, GetItemRequest, GetJobRequest, GetPullRequest, Item, Job,
    ListDirectivesRequest, ListDirectivesResponse, ListItemsRequest, ListItemsResponse,
    ListJobsRequest, ListJobsResponse, ListProjectsRequest, ListProjectsResponse, ListPullsRequest,
    ListPullsResponse, ListReviewLogRequest, ListReviewLogResponse, ListStageRunsRequest,
    ListStageRunsResponse, ListWarningsRequest, ListWarningsResponse, Project, Pull, StageRun,
};
use prost::Message;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::Server;
use tonic::{Code, Request, Response, Status};
use tonic_types::{ErrorDetails, StatusExt as _};

/// The item number `GetItem` refuses with `NOT_FOUND` and `ITEM_NOT_FOUND`.
pub const MISSING_ITEM: u64 = 404;

/// The job id `GetJob` refuses with `INVALID_ARGUMENT` and no details.
pub const BAD_JOB: &str = "bad";

/// One request the stub received, by its RPC.
#[derive(Debug)]
pub enum Logged {
    ListProjects(ListProjectsRequest),
    ListItems(ListItemsRequest),
    GetItem(GetItemRequest),
    ListPulls(ListPullsRequest),
    GetPull(GetPullRequest),
    ListJobs(ListJobsRequest),
    GetJob(GetJobRequest),
    ListStageRuns(ListStageRunsRequest),
}

impl Logged {
    /// The RPC's name and the request's binary encoding.
    fn parts(&self) -> (&'static str, Vec<u8>) {
        match self {
            Self::ListProjects(request) => ("ListProjects", request.encode_to_vec()),
            Self::ListItems(request) => ("ListItems", request.encode_to_vec()),
            Self::GetItem(request) => ("GetItem", request.encode_to_vec()),
            Self::ListPulls(request) => ("ListPulls", request.encode_to_vec()),
            Self::GetPull(request) => ("GetPull", request.encode_to_vec()),
            Self::ListJobs(request) => ("ListJobs", request.encode_to_vec()),
            Self::GetJob(request) => ("GetJob", request.encode_to_vec()),
            Self::ListStageRuns(request) => ("ListStageRuns", request.encode_to_vec()),
        }
    }
}

/// The stub's `ListProjects` answer; `next_page_token` stays empty.
pub fn projects() -> ListProjectsResponse {
    ListProjectsResponse {
        projects: vec![Project {
            project: "widgets".to_owned(),
            tracker_repository: "acme/widgets".to_owned(),
            ..Project::default()
        }],
        next_page_token: String::new(),
    }
}

/// The stub's `GetItem` answer; `admitted` stays false.
pub fn item() -> Item {
    Item {
        project: "widgets".to_owned(),
        repository: "acme/widgets".to_owned(),
        number: 42,
        short_title: "the item".to_owned(),
        ..Item::default()
    }
}

/// The stub's `ListItems` answer; `next_page_token` stays empty.
pub fn items() -> ListItemsResponse {
    ListItemsResponse {
        items: vec![item()],
        next_page_token: String::new(),
    }
}

/// The stub's `GetPull` answer; `draft` stays false.
pub fn pull() -> Pull {
    Pull {
        project: "widgets".to_owned(),
        repository: "acme/widgets".to_owned(),
        number: 7,
        head_branch: "feat/7-thing".to_owned(),
        ..Pull::default()
    }
}

/// The stub's `ListPulls` answer; `next_page_token` is set.
pub fn pulls() -> ListPullsResponse {
    ListPullsResponse {
        pulls: vec![pull()],
        next_page_token: "next".to_owned(),
    }
}

/// The stub's `GetJob` answer; `ready` stays false.
pub fn job() -> Job {
    Job {
        job: "job-1".to_owned(),
        project: "widgets".to_owned(),
        repository: "acme/widgets".to_owned(),
        ..Job::default()
    }
}

/// The stub's `ListJobs` answer; `next_page_token` stays empty.
pub fn jobs() -> ListJobsResponse {
    ListJobsResponse {
        jobs: vec![job()],
        next_page_token: String::new(),
    }
}

/// The stub's `ListStageRuns` answer; `next_page_token` stays empty.
pub fn runs() -> ListStageRunsResponse {
    ListStageRunsResponse {
        stage_runs: vec![StageRun {
            attempt: "attempt-1".to_owned(),
            job: "job-1".to_owned(),
            project: "widgets".to_owned(),
            ..StageRun::default()
        }],
        next_page_token: String::new(),
    }
}

/// The service: logs the request, then answers.
struct Service {
    log: Arc<Mutex<Vec<Logged>>>,
}

impl Service {
    fn record(&self, logged: Logged) {
        self.log
            .lock()
            .expect("the log is not poisoned")
            .push(logged);
    }
}

#[tonic::async_trait]
impl ObserveService for Service {
    async fn list_projects(
        &self,
        request: Request<ListProjectsRequest>,
    ) -> Result<Response<ListProjectsResponse>, Status> {
        self.record(Logged::ListProjects(request.into_inner()));
        Ok(Response::new(projects()))
    }

    async fn list_items(
        &self,
        request: Request<ListItemsRequest>,
    ) -> Result<Response<ListItemsResponse>, Status> {
        self.record(Logged::ListItems(request.into_inner()));
        Ok(Response::new(items()))
    }

    async fn get_item(&self, request: Request<GetItemRequest>) -> Result<Response<Item>, Status> {
        let request = request.into_inner();
        let number = request.number;
        self.record(Logged::GetItem(request));
        if number == MISSING_ITEM {
            return Err(Status::with_error_details(
                Code::NotFound,
                "no such item",
                ErrorDetails::with_error_info("ITEM_NOT_FOUND", "mintswarm.dev", HashMap::new()),
            ));
        }
        Ok(Response::new(item()))
    }

    async fn list_pulls(
        &self,
        request: Request<ListPullsRequest>,
    ) -> Result<Response<ListPullsResponse>, Status> {
        self.record(Logged::ListPulls(request.into_inner()));
        Ok(Response::new(pulls()))
    }

    async fn get_pull(&self, request: Request<GetPullRequest>) -> Result<Response<Pull>, Status> {
        self.record(Logged::GetPull(request.into_inner()));
        Ok(Response::new(pull()))
    }

    async fn list_jobs(
        &self,
        request: Request<ListJobsRequest>,
    ) -> Result<Response<ListJobsResponse>, Status> {
        self.record(Logged::ListJobs(request.into_inner()));
        Ok(Response::new(jobs()))
    }

    async fn get_job(&self, request: Request<GetJobRequest>) -> Result<Response<Job>, Status> {
        let request = request.into_inner();
        let bad = request.job == BAD_JOB;
        self.record(Logged::GetJob(request));
        if bad {
            return Err(Status::invalid_argument("bad job id"));
        }
        Ok(Response::new(job()))
    }

    async fn list_stage_runs(
        &self,
        request: Request<ListStageRunsRequest>,
    ) -> Result<Response<ListStageRunsResponse>, Status> {
        self.record(Logged::ListStageRuns(request.into_inner()));
        Ok(Response::new(runs()))
    }

    async fn get_budget(
        &self,
        _request: Request<GetBudgetRequest>,
    ) -> Result<Response<Budget>, Status> {
        Err(Status::unimplemented("the CLI has no budget command"))
    }

    async fn list_directives(
        &self,
        _request: Request<ListDirectivesRequest>,
    ) -> Result<Response<ListDirectivesResponse>, Status> {
        Err(Status::unimplemented("the CLI has no directive command"))
    }

    async fn list_warnings(
        &self,
        _request: Request<ListWarningsRequest>,
    ) -> Result<Response<ListWarningsResponse>, Status> {
        Err(Status::unimplemented("the CLI has no warning command"))
    }

    async fn list_review_log(
        &self,
        _request: Request<ListReviewLogRequest>,
    ) -> Result<Response<ListReviewLogResponse>, Status> {
        Err(Status::unimplemented("the CLI has no review log command"))
    }
}

/// A served stub; stops when dropped.
pub struct Stub {
    addr: SocketAddr,
    log: Arc<Mutex<Vec<Logged>>>,
    _stop: oneshot::Sender<()>,
}

impl Stub {
    /// Serves the stub on `127.0.0.1:0`.
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback port is free");
        let addr = listener.local_addr().expect("the listener has an address");
        let log = Arc::new(Mutex::new(Vec::new()));
        let service = Service {
            log: Arc::clone(&log),
        };
        let (stop, stopped) = oneshot::channel::<()>();
        tokio::spawn(
            Server::builder()
                .add_service(ObserveServiceServer::new(service))
                .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                    let _ = stopped.await;
                }),
        );
        Self {
            addr,
            log,
            _stop: stop,
        }
    }

    /// The stub's address as the config's `address`.
    pub fn address(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// The one request the stub received, which must be of `rpc`.
    pub fn single<M: Message + Default>(&self, rpc: &str) -> M {
        let log = self.log.lock().expect("the log is not poisoned");
        assert_eq!(log.len(), 1, "exactly one request: {log:?}");
        let (name, bytes) = log[0].parts();
        assert_eq!(name, rpc, "the request's RPC");
        M::decode(bytes.as_slice()).expect("the request decodes as its own type")
    }
}

/// A temporary `HOME` and `XDG_CONFIG_HOME` for the binary, so a developer's own config is
/// never read.
pub struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    /// A new, empty home.
    pub fn new() -> Self {
        Self {
            dir: tempfile::tempdir().expect("a temporary directory"),
        }
    }

    /// The `HOME` the binary runs with.
    pub fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    /// The `XDG_CONFIG_HOME` the binary runs with.
    fn xdg(&self) -> PathBuf {
        self.dir.path().join("xdg")
    }

    /// Writes `contents` at `path`, creating its directories, and returns `path`.
    pub fn write(&self, path: &Path, contents: &str) -> PathBuf {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("the config directory is created");
        }
        std::fs::write(path, contents).expect("the config file is written");
        path.to_owned()
    }

    /// Writes `contents` as the config at the default path under `XDG_CONFIG_HOME`.
    pub fn write_default(&self, contents: &str) -> PathBuf {
        self.write(&self.xdg().join("mintswarm/cli.toml"), contents)
    }

    /// Runs the binary with `args`, with `HOME` set and `XDG_CONFIG_HOME` set when `xdg`.
    pub async fn run_with(&self, xdg: bool, args: &[&str]) -> Output {
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_mintswarm"));
        command.args(args).env("HOME", self.home());
        if xdg {
            command.env("XDG_CONFIG_HOME", self.xdg());
        } else {
            command.env_remove("XDG_CONFIG_HOME");
        }
        command.output().await.expect("the binary runs")
    }

    /// Runs the binary with `args`, with `HOME` and `XDG_CONFIG_HOME` set.
    pub async fn run(&self, args: &[&str]) -> Output {
        self.run_with(true, args).await
    }
}

/// The class of the error line on `output`'s stderr, `mintswarm: CLASS: message`.
pub fn class(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let rest = stderr
        .strip_prefix("mintswarm: ")
        .expect("stderr starts with the error line");
    rest.split_once(": ")
        .map(|(class, _)| class)
        .unwrap_or(rest)
        .to_owned()
}
