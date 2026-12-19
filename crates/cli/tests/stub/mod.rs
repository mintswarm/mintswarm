//! A stub `ObserveService` and `IntakeService` on loopback, which log every request with its
//! `x-mintswarm-client` value and answer fixed responses, and a temporary home to run the
//! built `mintswarm` binary in.
//!
//! `GetItem` for [`MISSING_ITEM`] answers `NOT_FOUND` with the `ErrorInfo` reason
//! `ITEM_NOT_FOUND`, and `GetJob` for [`BAD_JOB`] answers `INVALID_ARGUMENT` with no details.
//!
//! `DraftTicket` answers a draft built from its request, and refuses a name ending in
//! [`STALE_DRAFT`] with `ABORTED` and `ETAG_STALE`. `ValidateTicket` answers one fixed finding
//! and the draft, and refuses a name ending in [`MISSING_DRAFT`] with `NOT_FOUND` and
//! `DRAFT_NOT_FOUND`. `SearchTickets` answers one fixed ticket. `SubmitTicket` answers the draft
//! submitted, with an issue number kept per `(session, request_id)`: a new pair gets the next
//! number from 100 up, and a pair seen before gets its own number again.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::Output;
use std::sync::{Arc, Mutex};

use mintswarm_proto::control::v1::intake_service_server::{IntakeService, IntakeServiceServer};
use mintswarm_proto::control::v1::observe_service_server::{ObserveService, ObserveServiceServer};
use mintswarm_proto::control::v1::{
    Budget, DraftTicketRequest, GetBudgetRequest, GetItemRequest, GetJobRequest, GetPullRequest,
    Item, ItemKind, Job, ListDirectivesRequest, ListDirectivesResponse, ListItemsRequest,
    ListItemsResponse, ListJobsRequest, ListJobsResponse, ListProjectsRequest,
    ListProjectsResponse, ListPullsRequest, ListPullsResponse, ListReviewLogRequest,
    ListReviewLogResponse, ListStageRunsRequest, ListStageRunsResponse, ListWarningsRequest,
    ListWarningsResponse, Project, Pull, SearchTicketsRequest, SearchTicketsResponse, StageRun,
    SubmitTicketRequest, Ticket, TicketDraft, TicketDraftState, TicketFinding,
    ValidateTicketRequest, ValidateTicketResponse,
};
use mintswarm_proto::watch::v1::UntrustedText;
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

/// The name suffix `DraftTicket` refuses with `ABORTED` and `ETAG_STALE`.
pub const STALE_DRAFT: &str = "/stale";

/// The name suffix `ValidateTicket` refuses with `NOT_FOUND` and `DRAFT_NOT_FOUND`.
pub const MISSING_DRAFT: &str = "/missing";

/// The first issue number `SubmitTicket` answers.
const FIRST_ISSUE: u64 = 100;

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
    DraftTicket(DraftTicketRequest),
    ValidateTicket(ValidateTicketRequest),
    SearchTickets(SearchTicketsRequest),
    SubmitTicket(SubmitTicketRequest),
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
            Self::DraftTicket(request) => ("DraftTicket", request.encode_to_vec()),
            Self::ValidateTicket(request) => ("ValidateTicket", request.encode_to_vec()),
            Self::SearchTickets(request) => ("SearchTickets", request.encode_to_vec()),
            Self::SubmitTicket(request) => ("SubmitTicket", request.encode_to_vec()),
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

/// Every request the stub received, in order, each with its `x-mintswarm-client` value.
type Log = Arc<Mutex<Vec<(Logged, Option<String>)>>>;

/// The text as an untruncated `UntrustedText`.
fn untrusted(text: &str) -> UntrustedText {
    UntrustedText {
        text: text.to_owned(),
        truncated: false,
        original_length: u32::try_from(text.len()).expect("a short text"),
    }
}

/// The stub's draft of `name`, in `state`, with `issue`.
fn draft_of(name: &str, state: TicketDraftState, issue: u64) -> TicketDraft {
    TicketDraft {
        name: name.to_owned(),
        etag: "e2".to_owned(),
        kind: "implementation".to_owned(),
        title: Some(untrusted("the ticket")),
        state: state as i32,
        issue,
        ..TicketDraft::default()
    }
}

/// The stub's `DraftTicket` answer to `request`: the draft it names, or `{parent}/ticketDrafts/d1`
/// on a create, with the request's content; `issue` stays 0.
pub fn drafted(request: &DraftTicketRequest) -> TicketDraft {
    let name = if request.name.is_empty() {
        format!("{}/ticketDrafts/d1", request.parent)
    } else {
        request.name.clone()
    };
    TicketDraft {
        name,
        etag: "e2".to_owned(),
        kind: request.kind.clone(),
        title: Some(untrusted(&request.title)),
        problem: Some(untrusted(&request.problem)),
        suggested_approach: Some(untrusted(&request.suggested_approach)),
        non_goals: Some(untrusted(&request.non_goals)),
        acceptance_criteria: request
            .acceptance_criteria
            .iter()
            .map(|text| untrusted(text))
            .collect(),
        components: request.components.clone(),
        parent: request.parent_issue,
        blocked_by: request.blocked_by.clone(),
        labels: request.labels.clone(),
        mintswarm_label: request.mintswarm_label,
        state: TicketDraftState::Draft as i32,
        ..TicketDraft::default()
    }
}

/// The stub's `ValidateTicket` answer for `name`: one finding and the draft.
pub fn validated(name: &str) -> ValidateTicketResponse {
    ValidateTicketResponse {
        findings: vec![TicketFinding {
            field: "problem".to_owned(),
            reason: "FIELD_EMPTY".to_owned(),
            message: "the problem is empty".to_owned(),
        }],
        draft: Some(draft_of(name, TicketDraftState::Draft, 0)),
    }
}

/// The stub's `SearchTickets` answer; `next_page_token` stays empty.
pub fn tickets() -> SearchTicketsResponse {
    SearchTicketsResponse {
        tickets: vec![Ticket {
            number: 12,
            kind: ItemKind::Plan as i32,
            title: Some(untrusted("a ticket")),
            short_title: "a ticket".to_owned(),
            url: "https://github.com/acme/widgets/issues/12".to_owned(),
            ..Ticket::default()
        }],
        next_page_token: String::new(),
    }
}

/// The stub's `SubmitTicket` answer for `name`: the draft submitted, filed as `issue`.
pub fn submitted(name: &str, issue: u64) -> TicketDraft {
    draft_of(name, TicketDraftState::Submitted, issue)
}

/// A refusal with `code`, `message` and the `ErrorInfo` reason `reason`.
fn refusal(code: Code, message: &str, reason: &str) -> Status {
    Status::with_error_details(
        code,
        message,
        ErrorDetails::with_error_info(reason, "mintswarm.dev", HashMap::new()),
    )
}

/// The service: logs the request with its `x-mintswarm-client` value, then answers.
#[derive(Clone)]
struct Service {
    log: Log,
    issues: Arc<Mutex<HashMap<(String, String), u64>>>,
}

impl Service {
    /// Logs `request` as `wrap` makes it, with its client value, and returns its message.
    fn record<M: Clone>(&self, request: Request<M>, wrap: impl FnOnce(M) -> Logged) -> M {
        let client = request
            .metadata()
            .get("x-mintswarm-client")
            .map(|value| value.to_str().expect("an ASCII client value").to_owned());
        let message = request.into_inner();
        self.log
            .lock()
            .expect("the log is not poisoned")
            .push((wrap(message.clone()), client));
        message
    }
}

#[tonic::async_trait]
impl ObserveService for Service {
    async fn list_projects(
        &self,
        request: Request<ListProjectsRequest>,
    ) -> Result<Response<ListProjectsResponse>, Status> {
        self.record(request, Logged::ListProjects);
        Ok(Response::new(projects()))
    }

    async fn list_items(
        &self,
        request: Request<ListItemsRequest>,
    ) -> Result<Response<ListItemsResponse>, Status> {
        self.record(request, Logged::ListItems);
        Ok(Response::new(items()))
    }

    async fn get_item(&self, request: Request<GetItemRequest>) -> Result<Response<Item>, Status> {
        let request = self.record(request, Logged::GetItem);
        if request.number == MISSING_ITEM {
            return Err(refusal(Code::NotFound, "no such item", "ITEM_NOT_FOUND"));
        }
        Ok(Response::new(item()))
    }

    async fn list_pulls(
        &self,
        request: Request<ListPullsRequest>,
    ) -> Result<Response<ListPullsResponse>, Status> {
        self.record(request, Logged::ListPulls);
        Ok(Response::new(pulls()))
    }

    async fn get_pull(&self, request: Request<GetPullRequest>) -> Result<Response<Pull>, Status> {
        self.record(request, Logged::GetPull);
        Ok(Response::new(pull()))
    }

    async fn list_jobs(
        &self,
        request: Request<ListJobsRequest>,
    ) -> Result<Response<ListJobsResponse>, Status> {
        self.record(request, Logged::ListJobs);
        Ok(Response::new(jobs()))
    }

    async fn get_job(&self, request: Request<GetJobRequest>) -> Result<Response<Job>, Status> {
        let request = self.record(request, Logged::GetJob);
        if request.job == BAD_JOB {
            return Err(Status::invalid_argument("bad job id"));
        }
        Ok(Response::new(job()))
    }

    async fn list_stage_runs(
        &self,
        request: Request<ListStageRunsRequest>,
    ) -> Result<Response<ListStageRunsResponse>, Status> {
        self.record(request, Logged::ListStageRuns);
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

#[tonic::async_trait]
impl IntakeService for Service {
    async fn draft_ticket(
        &self,
        request: Request<DraftTicketRequest>,
    ) -> Result<Response<TicketDraft>, Status> {
        let request = self.record(request, Logged::DraftTicket);
        if request.name.ends_with(STALE_DRAFT) {
            return Err(refusal(Code::Aborted, "the etag is stale", "ETAG_STALE"));
        }
        Ok(Response::new(drafted(&request)))
    }

    async fn validate_ticket(
        &self,
        request: Request<ValidateTicketRequest>,
    ) -> Result<Response<ValidateTicketResponse>, Status> {
        let request = self.record(request, Logged::ValidateTicket);
        if request.name.ends_with(MISSING_DRAFT) {
            return Err(refusal(Code::NotFound, "no such draft", "DRAFT_NOT_FOUND"));
        }
        Ok(Response::new(validated(&request.name)))
    }

    async fn search_tickets(
        &self,
        request: Request<SearchTicketsRequest>,
    ) -> Result<Response<SearchTicketsResponse>, Status> {
        self.record(request, Logged::SearchTickets);
        Ok(Response::new(tickets()))
    }

    async fn submit_ticket(
        &self,
        request: Request<SubmitTicketRequest>,
    ) -> Result<Response<TicketDraft>, Status> {
        let request = self.record(request, Logged::SubmitTicket);
        let issue = {
            let mut issues = self.issues.lock().expect("the issues are not poisoned");
            let next = FIRST_ISSUE + u64::try_from(issues.len()).expect("a few issues");
            *issues
                .entry((request.session.clone(), request.request_id.clone()))
                .or_insert(next)
        };
        Ok(Response::new(submitted(&request.name, issue)))
    }
}

/// A served stub; stops when dropped.
pub struct Stub {
    addr: SocketAddr,
    log: Log,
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
            issues: Arc::new(Mutex::new(HashMap::new())),
        };
        let (stop, stopped) = oneshot::channel::<()>();
        tokio::spawn(
            Server::builder()
                .add_service(ObserveServiceServer::new(service.clone()))
                .add_service(IntakeServiceServer::new(service))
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

    /// Every request of `rpc` the stub received, in order, each with its
    /// `x-mintswarm-client` value.
    pub fn requests<M: Message + Default>(&self, rpc: &str) -> Vec<(M, Option<String>)> {
        let log = self.log.lock().expect("the log is not poisoned");
        log.iter()
            .filter_map(|(logged, client)| {
                let (name, bytes) = logged.parts();
                (name == rpc).then(|| {
                    let message =
                        M::decode(bytes.as_slice()).expect("the request decodes as its own type");
                    (message, client.clone())
                })
            })
            .collect()
    }

    /// The one request the stub received, which must be of `rpc`, with its
    /// `x-mintswarm-client` value.
    pub fn single_with_client<M: Message + Default>(&self, rpc: &str) -> (M, Option<String>) {
        let total = self.log.lock().expect("the log is not poisoned").len();
        let mut requests = self.requests(rpc);
        assert_eq!(total, 1, "exactly one request");
        assert_eq!(requests.len(), 1, "the request's RPC is {rpc}");
        requests.remove(0)
    }

    /// The one request the stub received, which must be of `rpc`.
    pub fn single<M: Message + Default>(&self, rpc: &str) -> M {
        self.single_with_client(rpc).0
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
