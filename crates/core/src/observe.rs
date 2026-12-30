//! The Control API's `ObserveService` (design #578, §6 and §11): its project, item and pull
//! reads, served from the work-item DAG's lock-free reads, its job, stage-run, budget and
//! directive reads, served from the job queue's ([`JobReads`]), the open warnings
//! ([`WarningReads`]), served from the field maps and the GitHub status tables, and the review
//! log ([`ReviewLogReads`]), served from the pipeline engine's run revisions and the blob store.
//!
//! [`ObserveService`] holds a DAG store, a job store, the [`RetrySettings`] the executor runs
//! under, the projects' loaded [`ProjectAdmission`] settings, the [`GitHost`] its URLs name and
//! the window a runner counts as live within.
//! Each handler is one store read, so each answer is one snapshot of the DAG and its project
//! tables, of the queue, its attempt log and its runners, of the tables the open warnings
//! come from, or of the run revisions. The one exception is the review log's `FULL` view, which
//! opens each entry's stored documents after its snapshot, one at a time; a stored blob never
//! changes, so they agree with it:
//!
//! - `ListProjects` pages the projects by id;
//! - `ListItems` pages a project's full rows in its tracker repository, newest
//!   `tracker_updated_at` first, under the request's filters (AND across filters, OR within
//!   one), `BASIC` by default;
//! - `GetItem` reads one row, `FULL` by default, with its linked pulls;
//! - `ListPulls` and `GetPull` read the project's pull rows;
//! - `ListJobs` reads the project's whole live queue and serves it newest id first, under the
//!   request's filters, applied to the jobs as served: their class, place and readiness come
//!   from the queue's own rules, `Job::ready` judged with the executor's retry settings on the
//!   snapshot's Postgres clock;
//! - `GetJob` reads one live job, of any project or plane-wide;
//! - `ListStageRuns` pages the leased stage jobs and the attempt log's attempts of stage kinds,
//!   newest start first;
//! - `GetBudget` reads what the project's connected runners last reported of their harness
//!   accounts and groups it by account nickname, under the rules `budget.rs` holds;
//! - `ListDirectives` reads the project's directives (design #577, §5) from one snapshot of the
//!   queue: the runner jobs the offer rule (`job::offer::offered_unless_homed`) accepts, so no
//!   bound job of a run whose home runner stands, ranked in the project's claim order with
//!   `claim_order::ranked` under its stride schedule, observed with the offered entries as a
//!   take observes them, and numbered 1 to n; then the runner jobs the
//!   request's console session leases, by ascending id. A held directive carries its lease's
//!   attempt id, epoch and grant time. A listing serves `continued` false for every directive:
//!   it is true only in the answer of the release that grants the job (#1799), which builds the
//!   directive with `continued` set. The session is matched in its canonical text, the lower-case
//!   hyphenated UUID; a session that is not a UUID is `FILTER_INVALID`. A page after a pending
//!   directive resumes after that directive's job in the new snapshot's ranking, or from its
//!   rank once the job is no longer pending, so one directive taken between two pages skips
//!   none; more changes ahead of the cursor in the same gap may make a page skip or repeat one;
//! - `ListWarnings` reads the warnings open for the project and the plane, field drift and GitHub
//!   outages, and serves them newest opening first (`observe/warnings.rs`);
//! - `ListReviewLog` pages the project's review rounds, gate rounds and cap decisions from the
//!   run revisions, newest first, counts by default and findings and gates in the `FULL` view,
//!   whose pages end before 2 MiB (`observe/review_log.rs`).
//!
//! A job's place follows §6: a work item's job names the tracker repository and its issue; a
//! `reconcile` or `replan` job its payload's repository and its number; an `evaluate` job the
//! tracker repository and its number; a `reconcile_pull` job no number, only its `pull`; and
//! `sweep`, `sweep_commit` and plane-wide jobs nothing. A repository and a number are served
//! together or not at all, so a payload naming no repository serves neither.
//!
//! Paging: `page_size` 0 reads as [`PAGE_SIZE_DEFAULT`], a larger size is capped at
//! [`PAGE_SIZE_MAX`], and a negative one is `INVALID_ARGUMENT`. `page_token` is the keyset
//! cursor `page_token.rs` encodes, bound to its read, project and filters, so a page never
//! repeats a row inserted while a client pages. A row updated meanwhile moves to the front of
//! the order and can be missed on that pass. `IntakeService`'s `SearchTickets` pages with the
//! same tokens and under the same rules.
//!
//! Errors are `google.rpc.Status` with an `ErrorInfo` in [`ERROR_DOMAIN`]: `NOT_FOUND` with
//! `PROJECT_NOT_FOUND`, `ITEM_NOT_FOUND` (a stub too), `PULL_NOT_FOUND` or `JOB_NOT_FOUND` (a
//! finished job too, or an id that is not the decimal of a `bigint`), `INVALID_ARGUMENT`
//! with `PAGE_TOKEN_INVALID`, `PAGE_SIZE_INVALID` or `FILTER_INVALID`, `UNAVAILABLE` with
//! `DATABASE_UNAVAILABLE` when no connection could be had, it closed or the database did not
//! answer in time, and `INTERNAL` with `DATABASE_FAILED` for any other store error. Numbers and times are checked against what the
//! store holds (a `bigint`, a `timestamptz`) before it is read, so both stores answer alike: a
//! number above a `bigint` is no item or pull, and a filter or cursor beyond either is
//! invalid.
//!
//! An item's lifecycle state is its `msw-state` as read, source `TRACKER`, and its components
//! come from its labels under the project's `tracker.components` pattern, none while the
//! project's settings have not loaded.
//!
//! With [`ObserveService::with_availability`], `GetItem`, `ListItems`, `GetPull` and `ListPulls`
//! run the session check when the request carries `authorization`, and fill each item's and
//! pull's `availability` for that caller from [`crate::availability`], loading the facts once
//! per repository of the answer. Without the header, with a session the check refuses, or when
//! an input cannot be read, the read is served all the same with the lists empty, which the
//! contract reads as not evaluated. The session check here only fills availability: every read
//! is served with or without a session. The service implements the generated `ObserveService`
//! trait by forwarding each RPC to its handler; `serve` hosts it.

mod budget;
pub(crate) mod page_token;
mod review_log;
mod warnings;

pub use page_token::{TIMESTAMPTZ_MAX_MICROS, TIMESTAMPTZ_MIN_MICROS};

use std::collections::{BTreeMap, HashMap};
use std::fmt::Display;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use mintswarm_config::ActionTable;
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{ConsoleSessionId, IssueNumber, PrNumber, ProjectId};
use mintswarm_domain::item_dag::pull::{PullKey, PullPhase, PullState, reconcile_pull_target};
use mintswarm_domain::item_dag::{Depth, ItemState, NodeKind, reconcile_target};
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::job::assignment::Requirements;
use mintswarm_proto::job::claim_order::{self, ClaimCandidate, classify, level_of};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::offer::offered_unless_homed;
use mintswarm_proto::job::planner::executor_of;
use mintswarm_proto::job::queue::{Holder, JobScope, RetrySettings};
use mintswarm_proto::job::v1::{Executor, JobKind, JobStatus};
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_rules::approver::IssueOwner;
use tonic::metadata::MetadataMap;
use tonic::{Code, Request, Response, Status};
use tonic_types::{ErrorDetails, StatusExt};

use crate::auth_service::Caller;
use crate::availability::load::Availability;
use crate::availability::{Facts, ITEM_ACTIONS, PULL_ACTIONS, Target, decide_all};
use crate::executor::Timings;
use crate::item_dag::{
    ItemCursor, ItemDag, ItemFilter, ItemQuery, ItemSelect, ListedItem, ListedPull, NodeRef,
    ProjectQuery, ProjectView, PullCursor, PullFilter, PullQuery, TrackedItemsError, micros,
};
use crate::queue::{
    DirectiveQuery, DirectiveRow, JobReads, JobSelect, ListedDirectives, ListedJob,
    PgJobQueueError, RunCursor, RunQuery, RunRow,
};
use crate::runs::ReviewLogReads;
use crate::warnings::WarningReads;
use crate::watch::{AdmissionLookup, AdmissionSettings, ProjectAdmission, untrusted};
use page_token::{After, DirectiveCursor, Rpc};
use warnings::WarningFilter;

/// The page size of a request that gives none.
pub const PAGE_SIZE_DEFAULT: usize = 50;

/// The largest page size; a larger request is capped to it.
pub const PAGE_SIZE_MAX: usize = 200;

/// The `ErrorInfo` domain of every error the service gives.
pub const ERROR_DOMAIN: &str = "mintswarm.dev";

/// The Control API's reads over a DAG store `D` and a job store `Q`.
#[derive(Debug, Clone)]
pub struct ObserveService<D, Q> {
    dag: D,
    jobs: Q,
    retries: RetrySettings,
    admission: ProjectAdmission,
    git: GitHost,
    liveness: Duration,
    availability: Option<Arc<Availability>>,
}

/// A `ListJobs` request's filters, checked: AND across fields, OR within one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct JobFilter {
    /// Only jobs whose repository is this, in ASCII lower case.
    pub(crate) repository: Option<String>,
    /// Only jobs whose issue number is this.
    pub(crate) number: Option<u64>,
    /// Only jobs that read this pull request, its repository in ASCII lower case; set only when
    /// the request sets both parts.
    pub(crate) pull: Option<(String, u64)>,
    /// Only jobs in one of these statuses.
    pub(crate) statuses: Vec<JobStatus>,
    /// Only jobs taken by one of these executors.
    pub(crate) executors: Vec<Executor>,
    /// Only jobs of this class; `None` for every class, never `JOB_CLASS_UNSPECIFIED`.
    pub(crate) class: Option<pb::JobClass>,
    /// Only ready jobs, or only jobs that are not ready.
    pub(crate) ready: Option<bool>,
}

impl JobFilter {
    /// Whether the served `job`, of class `class`, passes every filter.
    fn passes(&self, class: pb::JobClass, job: &pb::Job) -> bool {
        self.class.is_none_or(|wanted| wanted == class)
            && self
                .repository
                .as_ref()
                .is_none_or(|repository| job.repository == *repository)
            && self.number.is_none_or(|number| job.number == number)
            && self.pull.as_ref().is_none_or(|(repository, number)| {
                job.pull
                    .as_ref()
                    .is_some_and(|pull| pull.repository == *repository && pull.number == *number)
            })
            && (self.statuses.is_empty()
                || self
                    .statuses
                    .iter()
                    .any(|status| *status as i32 == job.status))
            && (self.executors.is_empty()
                || self
                    .executors
                    .iter()
                    .any(|executor| *executor as i32 == job.executor))
            && self.ready.is_none_or(|ready| job.ready == ready)
    }
}

/// A `ListStageRuns` request's filters, checked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct RunFilter {
    /// Only runs of this issue number.
    pub(crate) item: Option<IssueNumber>,
    /// Only runs of these stage kinds, sorted and each once; all of [`JobKind::STAGES`] when
    /// the request names none.
    pub(crate) kinds: Vec<JobKind>,
    /// Only running runs, or only ended ones.
    pub(crate) running: Option<bool>,
    /// Only runs that ended after this time.
    pub(crate) ended_after: Option<SystemTime>,
}

/// A `ListDirectives` request's filters, checked.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DirectiveFilter {
    /// The console session whose held directives are listed, in its canonical text, the
    /// lower-case hyphenated UUID; `None` for none.
    pub(crate) session: Option<String>,
    /// Only directives in one of these states, sorted and each once; every state when empty.
    pub(crate) states: Vec<pb::DirectiveState>,
}

impl DirectiveFilter {
    /// Whether the filter passes directives in `state`.
    fn wants(&self, state: pb::DirectiveState) -> bool {
        self.states.is_empty() || self.states.contains(&state)
    }
}

/// A `google.rpc.Status` of `code` with an `ErrorInfo` of `reason` and `metadata`.
pub(crate) fn error(
    code: Code,
    reason: &str,
    message: &str,
    metadata: &[(&str, String)],
) -> Status {
    let metadata: HashMap<String, String> = metadata
        .iter()
        .map(|(key, value)| ((*key).to_owned(), value.clone()))
        .collect();
    Status::with_error_details(
        code,
        message,
        ErrorDetails::with_error_info(reason, ERROR_DOMAIN, metadata),
    )
}

pub(crate) fn project_not_found(project: &ProjectId) -> Status {
    error(
        Code::NotFound,
        "PROJECT_NOT_FOUND",
        "no such project",
        &[("project", project.0.clone())],
    )
}

pub(crate) fn invalid_token() -> Status {
    error(
        Code::InvalidArgument,
        "PAGE_TOKEN_INVALID",
        "the page token is malformed or belongs to another read",
        &[],
    )
}

pub(crate) fn invalid_filter(field: &str) -> Status {
    error(
        Code::InvalidArgument,
        "FILTER_INVALID",
        "a filter value is not valid",
        &[("field", field.to_owned())],
    )
}

/// A store error: `UNAVAILABLE` when no connection could be had, the connection closed or the
/// database did not answer in time, `INTERNAL` for any other, a refused statement or a column that
/// does not convert included.
fn store_error(failure: TrackedItemsError) -> Status {
    let unreachable = match &failure {
        TrackedItemsError::Pool(_) | TrackedItemsError::Unanswered(_) => true,
        TrackedItemsError::Postgres(error) => error.is_closed(),
        _ => false,
    };
    read_failed(unreachable, &failure)
}

/// A job store error, a missing answer included, mapped as [`store_error`] maps a DAG store's.
pub(crate) fn jobs_error(failure: PgJobQueueError) -> Status {
    let unreachable = match &failure {
        PgJobQueueError::Pool(_) | PgJobQueueError::Unanswered(_) => true,
        PgJobQueueError::Postgres(error) => error.is_closed(),
        _ => false,
    };
    read_failed(unreachable, &failure)
}

/// `UNAVAILABLE` for a store that is `unreachable`, `INTERNAL` otherwise, logging `failure`.
fn read_failed(unreachable: bool, failure: &dyn Display) -> Status {
    tracing::warn!(error = %failure, "a Control API read failed");
    if unreachable {
        error(
            Code::Unavailable,
            "DATABASE_UNAVAILABLE",
            "the database is unreachable",
            &[],
        )
    } else {
        error(Code::Internal, "DATABASE_FAILED", "the read failed", &[])
    }
}

/// The page size `size` asks for.
pub(crate) fn page_size(size: i32) -> Result<usize, Status> {
    match usize::try_from(size) {
        Ok(0) => Ok(PAGE_SIZE_DEFAULT),
        Ok(size) => Ok(size.min(PAGE_SIZE_MAX)),
        Err(_) => Err(error(
            Code::InvalidArgument,
            "PAGE_SIZE_INVALID",
            "the page size is negative",
            &[],
        )),
    }
}

/// The cursor `token` holds for `rpc` over `project` under `form`; `None` for an empty token.
pub(crate) fn after(
    token: &str,
    rpc: Rpc,
    project: &str,
    form: &serde_json::Value,
) -> Result<Option<After>, Status> {
    if token.is_empty() {
        return Ok(None);
    }
    page_token::decode(token, rpc, project, form)
        .map(Some)
        .map_err(|_| invalid_token())
}

pub(crate) fn timestamp(at: SystemTime) -> Timestamp {
    Timestamp::from(at)
}

/// The largest number the store holds: a `bigint`.
const NUMBER_MAX: u64 = i64::MAX as u64;

/// A request's time bound, `None` when unset; one a `timestamptz` cannot hold is
/// `FILTER_INVALID`.
fn time_bound(at: Option<&Timestamp>, field: &str) -> Result<Option<SystemTime>, Status> {
    at.map(|at| {
        SystemTime::try_from(*at)
            .ok()
            .filter(|at| page_token::timestamptz_holds(micros(*at)))
            .ok_or_else(|| invalid_filter(field))
    })
    .transpose()
}

/// A request's issue number filter, `None` when 0; one above a `bigint` is `FILTER_INVALID`.
fn number_filter(number: u64, field: &str) -> Result<Option<IssueNumber>, Status> {
    match number {
        0 => Ok(None),
        number if number > NUMBER_MAX => Err(invalid_filter(field)),
        number => Ok(Some(IssueNumber(number))),
    }
}

pub(crate) fn item_state(state: ItemState) -> pb::ItemState {
    match state {
        ItemState::Open => pb::ItemState::Open,
        ItemState::Closed => pb::ItemState::Closed,
        ItemState::Gone => pb::ItemState::Gone,
        ItemState::Unknown => pb::ItemState::Unknown,
    }
}

pub(crate) fn item_kind(kind: NodeKind) -> pb::ItemKind {
    match kind {
        NodeKind::Design => pb::ItemKind::Design,
        NodeKind::Plan => pb::ItemKind::Plan,
        NodeKind::Implementation => pb::ItemKind::Implementation,
        NodeKind::Goal => pb::ItemKind::Goal,
        NodeKind::Idea => pb::ItemKind::Idea,
    }
}

/// The node kind a request's kind value names; `None` for an unset or unknown value.
pub(crate) fn node_kind(value: i32) -> Option<NodeKind> {
    match pb::ItemKind::try_from(value).ok()? {
        pb::ItemKind::Unspecified => None,
        pb::ItemKind::Design => Some(NodeKind::Design),
        pb::ItemKind::Plan => Some(NodeKind::Plan),
        pb::ItemKind::Implementation => Some(NodeKind::Implementation),
        pb::ItemKind::Goal => Some(NodeKind::Goal),
        pb::ItemKind::Idea => Some(NodeKind::Idea),
    }
}

pub(crate) fn pull_phase(phase: PullPhase) -> pb::PullPhase {
    match phase {
        PullPhase::Merged => pb::PullPhase::Merged,
        PullPhase::Closed => pb::PullPhase::Closed,
        PullPhase::Draft => pb::PullPhase::Draft,
        PullPhase::AwaitingApproval => pb::PullPhase::AwaitingApproval,
        PullPhase::ChangesRequested => pb::PullPhase::ChangesRequested,
        PullPhase::Approved => pb::PullPhase::Approved,
        PullPhase::Ready => pb::PullPhase::Ready,
    }
}

/// The phase a request's phase value names; `None` for an unset or unknown value.
fn phase_of(value: i32) -> Option<PullPhase> {
    match pb::PullPhase::try_from(value).ok()? {
        pb::PullPhase::Unspecified => None,
        pb::PullPhase::Draft => Some(PullPhase::Draft),
        pb::PullPhase::Ready => Some(PullPhase::Ready),
        pb::PullPhase::AwaitingApproval => Some(PullPhase::AwaitingApproval),
        pb::PullPhase::ChangesRequested => Some(PullPhase::ChangesRequested),
        pb::PullPhase::Approved => Some(PullPhase::Approved),
        pb::PullPhase::Merged => Some(PullPhase::Merged),
        pb::PullPhase::Closed => Some(PullPhase::Closed),
    }
}

fn pull_state(state: PullState) -> pb::PullState {
    match state {
        PullState::Open => pb::PullState::Open,
        PullState::Closed => pb::PullState::Closed,
        PullState::Merged => pb::PullState::Merged,
    }
}

fn item_ref(node: &NodeRef) -> pb::ItemRef {
    pb::ItemRef {
        repository: node.key.repository().to_owned(),
        number: node.key.issue().0,
        open_state: item_state(node.state) as i32,
        stub: node.depth == Depth::Stub,
    }
}

fn project_proto(view: &ProjectView) -> pb::Project {
    pb::Project {
        project: view.project.0.clone(),
        tracker_repository: view.tracker_repository(),
        repositories: view
            .repositories
            .iter()
            .map(|(_, repository)| repository.to_ascii_lowercase())
            .collect(),
    }
}

/// Whether a request's view asks for the children and the rows an item blocks; `full` when it
/// leaves the view unset.
fn full_view(view: i32, full: bool) -> bool {
    match pb::ItemView::try_from(view) {
        Ok(pb::ItemView::Full) => true,
        Ok(pb::ItemView::Basic) => false,
        Ok(pb::ItemView::Unspecified) | Err(_) => full,
    }
}

/// The class a job of `kind` belongs to: interaction for an interaction kind, stage for a
/// stage kind, service for the kinds that may lack a work item and for `interpret`, and step for
/// every other kind, the landing steps, waits, pins and the engine's agent, command and built-in
/// calls included.
fn job_class(kind: Kind) -> pb::JobClass {
    match kind {
        Kind::Interaction(_) => pb::JobClass::Interaction,
        Kind::Job(job) if job.is_stage() => pb::JobClass::Stage,
        Kind::Job(JobKind::Interpret) => pb::JobClass::Service,
        kind if kind.may_lack_work_item() => pb::JobClass::Service,
        Kind::Job(_) => pb::JobClass::Step,
    }
}

fn kind_ref(kind: Kind) -> pb::JobKindRef {
    pb::JobKindRef {
        kind: Some(match kind {
            Kind::Job(kind) => pb::job_kind_ref::Kind::JobKind(kind as i32),
            Kind::Interaction(kind) => pb::job_kind_ref::Kind::InteractionKind(kind as i32),
        }),
    }
}

/// A repository and number served together: both, or neither when either is missing.
fn place(repository: &str, number: Option<&IssueNumber>) -> (String, u64) {
    match number {
        Some(number) if !repository.is_empty() => (repository.to_owned(), number.0),
        _ => (String::new(), 0),
    }
}

/// The repository, number and pull `listed` serves (§6).
fn job_place(listed: &ListedJob) -> (String, u64, Option<pb::PullRef>) {
    let job = &listed.job;
    let issue = listed.issue.as_ref();
    let (repository, number) = match (&job.scope, job.kind) {
        (JobScope::Item(_), _)
        | (JobScope::Service(_), Kind::Job(JobKind::Evaluate | JobKind::Effect)) => {
            place(&listed.tracker_repository, issue)
        }
        (JobScope::Service(scope), Kind::Job(JobKind::Reconcile | JobKind::Replan)) => issue
            .and_then(|issue| reconcile_target(&scope.project, issue, &job.payload))
            .map_or_else(
                || (String::new(), 0),
                |key| place(key.repository(), Some(key.issue())),
            ),
        (JobScope::Service(scope), Kind::Job(JobKind::ReconcilePull)) => {
            let pull = issue
                .and_then(|issue| reconcile_pull_target(&scope.project, issue, &job.payload))
                .map(|key| pb::PullRef {
                    repository: key.repository().to_owned(),
                    number: key.number().0,
                    phase: listed
                        .pull_phase
                        .map_or(pb::PullPhase::Unspecified, pull_phase)
                        as i32,
                });
            return (String::new(), 0, pull);
        }
        (JobScope::Service(_) | JobScope::Plane, _) => (String::new(), 0),
    };
    (repository, number, None)
}

/// `listed` as the Control API serves it, its readiness judged under `retries` at `now`.
fn job_proto(listed: &ListedJob, retries: &RetrySettings, now: SystemTime) -> pb::Job {
    let job = &listed.job;
    let (repository, number, pull) = job_place(listed);
    let ready = job.ready(
        !listed.blocked_by.is_empty(),
        listed.paused,
        retries.for_kind(job.kind),
        now,
    );
    pb::Job {
        job: job.id.0.clone(),
        project: listed
            .project
            .as_ref()
            .map(|project| project.0.clone())
            .unwrap_or_default(),
        repository,
        number,
        pull,
        kind: Some(kind_ref(job.kind)),
        executor: job.executor as i32,
        status: job.status as i32,
        ready,
        blocked_by: listed.blocked_by.iter().map(|id| id.0.clone()).collect(),
        attempts: job.attempts,
        assigned_runner: job
            .assigned_runner
            .as_ref()
            .map(|runner| runner.0.clone())
            .unwrap_or_default(),
        lease_holder: job
            .lease
            .as_ref()
            .map(|lease| lease.holder.to_string())
            .unwrap_or_default(),
        lease_expires_at: job.lease.as_ref().map(|lease| timestamp(lease.expires_at)),
        not_before: (job.not_before > now).then(|| timestamp(job.not_before)),
        open_since: Some(timestamp(job.open_since)),
        created_at: Some(timestamp(job.created_at)),
    }
}

/// The directive of `row` in `state`, of `rank` (0 for a held one), with the `model` its
/// requirements name: its job as `GetJob` serves it, judged under `retries` at `now`, and its
/// item's URL on `git`. Only a held directive carries its lease's attempt, epoch and grant time.
/// `continued` says whether the directive is served in the answer that granted it as a continued
/// grant; every other answer passes false.
#[expect(
    clippy::too_many_arguments,
    reason = "each is one field or setting the directive is built from"
)]
pub(crate) fn directive_resource(
    row: &DirectiveRow,
    state: pb::DirectiveState,
    rank: u32,
    model: Option<String>,
    continued: bool,
    retries: &RetrySettings,
    git: &GitHost,
    now: SystemTime,
) -> pb::Directive {
    let job = job_proto(&row.listed, retries, now);
    let url = if job.repository.is_empty() || job.number == 0 {
        String::new()
    } else {
        format!("https://{git}/{}/issues/{}", job.repository, job.number)
    };
    let held = state == pb::DirectiveState::Held;
    let lease = row.listed.job.lease.as_ref().filter(|_| held);
    pb::Directive {
        job: Some(job),
        state: state as i32,
        rank,
        url,
        model: model.unwrap_or_default(),
        attempt: lease
            .map(|lease| lease.attempt.0.clone())
            .unwrap_or_default(),
        lease_epoch: if held {
            row.listed.job.lease_epoch.0
        } else {
            0
        },
        granted_at: row.granted_at.filter(|_| held).map(timestamp),
        continued,
    }
}

fn stage_run_proto(run: &RunRow) -> pb::StageRun {
    pb::StageRun {
        attempt: run.attempt.0.clone(),
        job: run.job.0.clone(),
        project: run.project.0.clone(),
        item: run.item.as_ref().map_or(0, |item| item.0),
        kind: run.kind as i32,
        executor: executor_of(Kind::Job(run.kind)) as i32,
        runner: match &run.holder {
            Holder::Runner(runner) => runner.0.clone(),
            Holder::Plane(_) | Holder::Session(_) => String::new(),
        },
        started_at: Some(timestamp(run.started_at)),
        ended_at: run.ended.map(|(at, _)| timestamp(at)),
        outcome: run.ended.map_or(0, |(_, outcome)| outcome as i32),
    }
}

/// The pending directives among `listed`, in the project's claim order, each with its offered
/// requirements: the rows the offer rule accepts under `retries`, ranked with
/// [`claim_order::ranked`] under the read's stride schedule, observed with the offered entries,
/// its phase-2 guard and its clock.
fn pending_directives<'a>(
    listed: &'a ListedDirectives,
    retries: &RetrySettings,
) -> Vec<(&'a DirectiveRow, Requirements)> {
    let mut offers: HashMap<&str, (&DirectiveRow, Requirements)> = HashMap::new();
    let mut claims = Vec::new();
    for row in &listed.rows {
        let job = &row.listed.job;
        let capacity_only = row.capacity.is_some() && row.other_edges == 0;
        let Some(requirements) = offered_unless_homed(
            job,
            row.listed.paused,
            capacity_only,
            row.home_runner.is_some(),
            retries.for_kind(job.kind),
            listed.now,
        ) else {
            continue;
        };
        claims.push(ClaimCandidate {
            job: job.id.clone(),
            project: row.listed.project.clone(),
            class: classify(job.kind, row.item_started),
            level: level_of(job.priority),
            open_since: job.open_since,
            phase2_ready_at: row.phase2_ready_at,
        });
        offers.insert(job.id.0.as_str(), (row, requirements));
    }
    let mut share = listed.share.clone();
    claim_order::observe_entries(&mut share, &claims);
    claim_order::ranked(&claims, &share, listed.guard, listed.now)
        .into_iter()
        .filter_map(|claim| offers.remove(claim.job.0.as_str()))
        .collect()
}

/// The pending directives a page serves, from `pending` in rank order, each with its rank, after
/// the cursor `after`: those ranked after the cursor's job in this ranking, or, when that job
/// is no longer pending, those from the cursor's rank on, the place its successor moved up to.
/// A first page serves them all; the caller asks for none after a held directive's cursor.
fn resume_pending(
    pending: Vec<((&DirectiveRow, Requirements), u32)>,
    after: Option<DirectiveCursor>,
) -> Vec<((&DirectiveRow, Requirements), u32)> {
    let Some(cursor) = after.filter(|cursor| cursor.rank > 0) else {
        return pending;
    };
    let start = pending
        .iter()
        .position(|((row, _), _)| job_key(&row.listed.job.id.0) == Some(cursor.job))
        .map_or_else(
            || {
                pending
                    .iter()
                    .position(|(_, rank)| *rank >= cursor.rank)
                    .unwrap_or(pending.len())
            },
            |at| at + 1,
        );
    pending.into_iter().skip(start).collect()
}

/// The canonical text of a request's console session, the lower-case hyphenated UUID; `None`
/// for an empty one, and `FILTER_INVALID` for one that is not a UUID.
fn session_filter(session: &str) -> Result<Option<String>, Status> {
    if session.is_empty() {
        return Ok(None);
    }
    uuid::Uuid::parse_str(session)
        .map(|id| Some(id.hyphenated().to_string()))
        .map_err(|_| invalid_filter("session"))
}

/// The `bigint` a job id names: its canonical decimal, digits only and no leading zero;
/// `None` for any other text.
pub(crate) fn job_key(id: &str) -> Option<i64> {
    let canonical = !id.is_empty()
        && id.bytes().all(|byte| byte.is_ascii_digit())
        && (id == "0" || !id.starts_with('0'));
    canonical.then(|| id.parse().ok()).flatten()
}

/// The values of the repeated enum filter `field`, each a value of `E` other than
/// `unspecified`; any other is `FILTER_INVALID`.
fn enum_filter<E: TryFrom<i32> + PartialEq + Copy>(
    values: &[i32],
    unspecified: E,
    field: &str,
) -> Result<Vec<E>, Status> {
    values
        .iter()
        .map(|value| {
            E::try_from(*value)
                .ok()
                .filter(|value| *value != unspecified)
                .ok_or_else(|| invalid_filter(field))
        })
        .collect()
}

impl<D: ItemDag, Q: JobReads> ObserveService<D, Q> {
    /// The service over `dag` and `jobs`, judging job readiness under `retries`, the settings
    /// the executor runs under, with components from `admission` and URLs on `git`
    /// (`GitHost::default()`, `github.com`, when none is configured).
    pub fn new(
        dag: D,
        jobs: Q,
        retries: RetrySettings,
        admission: ProjectAdmission,
        git: GitHost,
    ) -> Self {
        Self {
            dag,
            jobs,
            retries,
            admission,
            git,
            liveness: Timings::default().lease,
            availability: None,
        }
    }

    /// The service filling the availability of the items and pulls it serves to a caller with a
    /// session, from `availability`.
    #[must_use]
    pub fn with_availability(mut self, availability: Arc<Availability>) -> Self {
        self.availability = Some(availability);
        self
    }

    /// The caller of a request with `metadata`, when the service fills availability and the
    /// session check admits it.
    async fn availability_caller(&self, metadata: &MetadataMap) -> Option<(&Availability, Caller)> {
        let availability = self.availability.as_deref()?;
        let caller = availability.caller(metadata).await?;
        Some((availability, caller))
    }

    /// The project's `tracker.actions` for `repository`, when its settings have loaded.
    fn trust(&self, project: &ProjectId, repository: &str) -> Option<ActionTable> {
        match self.admission.get(project) {
            AdmissionLookup::Loaded(settings) => {
                Some(settings.actions.for_repository(repository).clone())
            }
            AdmissionLookup::NotLoaded => None,
        }
    }

    /// Fills the availability of `items`, served from `listed` in the same order, for the
    /// caller of `metadata`.
    async fn fill_items(
        &self,
        metadata: &MetadataMap,
        project: &ProjectId,
        listed: &[&ListedItem],
        items: &mut [pb::Item],
    ) {
        let Some((availability, caller)) = self.availability_caller(metadata).await else {
            return;
        };
        let mut loaded: BTreeMap<String, Option<Facts>> = BTreeMap::new();
        for (listed, item) in listed.iter().zip(items.iter_mut()) {
            let key = item.repository.to_ascii_lowercase();
            if !loaded.contains_key(&key) {
                let facts = availability
                    .facts(
                        &caller,
                        project,
                        &item.repository,
                        &ITEM_ACTIONS,
                        self.trust(project, &item.repository),
                    )
                    .await;
                loaded.insert(key.clone(), facts);
            }
            let Some(Some(facts)) = loaded.get(&key) else {
                continue;
            };
            let owner = listed
                .stored
                .item
                .row
                .provenance
                .as_ref()
                .map(|provenance| match &provenance.owner {
                    Some(owner) => IssueOwner::Person(owner.clone()),
                    None => IssueOwner::Unowned,
                });
            let target = Target::Item {
                repository: item.repository.clone(),
                number: item.number,
                owner,
            };
            item.availability = decide_all(facts, &ITEM_ACTIONS, &target).unwrap_or_default();
        }
    }

    /// Fills the availability of `pulls` for the caller of `metadata`.
    async fn fill_pulls(
        &self,
        metadata: &MetadataMap,
        project: &ProjectId,
        pulls: &mut [pb::Pull],
    ) {
        let Some((availability, caller)) = self.availability_caller(metadata).await else {
            return;
        };
        let mut loaded: BTreeMap<String, Option<Facts>> = BTreeMap::new();
        for pull in pulls.iter_mut() {
            let key = pull.repository.to_ascii_lowercase();
            if !loaded.contains_key(&key) {
                let facts = availability
                    .facts(
                        &caller,
                        project,
                        &pull.repository,
                        &PULL_ACTIONS,
                        self.trust(project, &pull.repository),
                    )
                    .await;
                loaded.insert(key.clone(), facts);
            }
            let Some(Some(facts)) = loaded.get(&key) else {
                continue;
            };
            let target = Target::Pull {
                repository: pull.repository.clone(),
                number: pull.number,
            };
            pull.availability = decide_all(facts, &PULL_ACTIONS, &target).unwrap_or_default();
        }
    }

    /// The service counting a runner as live while it was seen within `liveness`, the window the
    /// assigner is given; the default timings' lease unless set.
    #[must_use]
    pub fn with_liveness(mut self, liveness: Duration) -> Self {
        self.liveness = liveness;
        self
    }

    /// The project's admission settings, which name items' components, when they have loaded.
    fn components(&self, project: &ProjectId) -> Option<Arc<AdmissionSettings>> {
        match self.admission.get(project) {
            AdmissionLookup::Loaded(settings) => Some(settings),
            AdmissionLookup::NotLoaded => None,
        }
    }

    fn item_proto(
        &self,
        listed: &ListedItem,
        full: bool,
        components: Option<&AdmissionSettings>,
    ) -> pb::Item {
        let stored = &listed.stored;
        let row = &stored.item.row;
        let tracker = row.tracker.as_ref();
        let repository = row.key.repository();
        let number = row.key.issue().0;
        let assignees = tracker
            .map(|tracker| tracker.assignees.as_slice())
            .unwrap_or_default();
        pb::Item {
            project: row.key.project().0.clone(),
            repository: repository.to_owned(),
            number,
            url: format!("https://{}/{repository}/issues/{number}", self.git),
            kind: row.kind.map_or(pb::ItemKind::Unspecified, item_kind) as i32,
            title: tracker.map(|tracker| untrusted(&tracker.title)),
            short_title: tracker
                .and_then(|tracker| tracker.short_title.clone())
                .unwrap_or_default(),
            open_state: item_state(row.state) as i32,
            labels: row.labels.clone(),
            components: components
                .map(|settings| settings.components_of(&row.labels))
                .unwrap_or_default(),
            state: Some(pb::LifecycleState {
                value: tracker
                    .and_then(|tracker| tracker.msw_state.clone())
                    .unwrap_or_default(),
                source: pb::StateSource::Tracker as i32,
                since: stored.msw_state_since.map(timestamp),
            }),
            assignees: assignees
                .iter()
                .map(|assignee| pb::Person {
                    login: assignee.login.0.clone(),
                    bot: assignee.bot,
                })
                .collect(),
            waiting_on: assignees
                .iter()
                .filter(|assignee| !assignee.bot)
                .map(|assignee| assignee.login.0.clone())
                .collect(),
            waiting_since: stored.waiting_since.map(timestamp),
            admissible: row.admissible,
            admitted: row.admitted,
            owner: row
                .provenance
                .as_ref()
                .and_then(|provenance| provenance.owner.as_ref())
                .map(|owner| owner.0.clone())
                .unwrap_or_default(),
            parent: listed.parent.as_ref().map(item_ref),
            blockers: stored
                .item
                .blockers
                .iter()
                .map(|blocker| {
                    item_ref(&NodeRef {
                        key: blocker.key.clone(),
                        state: blocker.state,
                        depth: blocker.depth,
                    })
                })
                .collect(),
            unread_blockers: row.unread_blockers,
            children: if full {
                listed.children.iter().map(item_ref).collect()
            } else {
                Vec::new()
            },
            blocking: if full {
                listed.blocking.iter().map(item_ref).collect()
            } else {
                Vec::new()
            },
            pulls: listed
                .pulls
                .iter()
                .map(|pull| pb::PullRef {
                    repository: pull.row.key.repository().to_owned(),
                    number: pull.row.key.number().0,
                    phase: pull_phase(pull.row.phase) as i32,
                })
                .collect(),
            updated_at: tracker
                .and_then(|tracker| tracker.updated_at)
                .map(timestamp),
            closed_at: tracker.and_then(|tracker| tracker.closed_at).map(timestamp),
            reconciled_at: Some(timestamp(stored.reconciled_at)),
            issue_type: row.issue_type.clone().unwrap_or_default(),
            // Filled for a caller with a session by `fill_items`.
            availability: Vec::new(),
        }
    }

    fn pull_proto(&self, listed: &ListedPull) -> pb::Pull {
        let stored = &listed.stored;
        let row = &stored.row;
        let facts = &row.facts;
        let repository = row.key.repository();
        let number = row.key.number().0;
        let logins = |logins: &[mintswarm_domain::tracker::Login]| {
            logins.iter().map(|login| login.0.clone()).collect()
        };
        pb::Pull {
            project: row.key.project().0.clone(),
            repository: repository.to_owned(),
            number,
            url: format!("https://{}/{repository}/pull/{number}", self.git),
            title: Some(untrusted(&facts.title)),
            item: listed.item.as_ref().map(item_ref),
            head_item: row.head_item.as_ref().map_or(0, |issue| issue.0),
            head_branch: facts.head_branch.clone(),
            head_sha: facts.head_sha.clone(),
            state: pull_state(facts.state) as i32,
            draft: facts.draft,
            phase: pull_phase(row.phase) as i32,
            requested_reviewers: facts
                .requested_reviewers
                .iter()
                .map(|reviewer| pb::Person {
                    login: reviewer.login.0.clone(),
                    bot: reviewer.bot,
                })
                .collect(),
            requested_teams: facts.requested_teams.clone(),
            approved_by: logins(&facts.approved_by),
            changes_requested_by: logins(&facts.changes_requested_by),
            phase_since: Some(timestamp(stored.phase_since)),
            ready_at: stored.ready_at.map(timestamp),
            created_at: facts.created_at.map(timestamp),
            updated_at: facts.updated_at.map(timestamp),
            merged_at: facts.merged_at.map(timestamp),
            closed_at: facts.closed_at.map(timestamp),
            reconciled_at: Some(timestamp(stored.reconciled_at)),
            // Filled for a caller with a session by `fill_pulls`.
            availability: Vec::new(),
        }
    }

    /// The directive of `row` in `state`, of `rank` (0 for a held one), with the `model` its
    /// requirements name, judged at `now`.
    fn directive_proto(
        &self,
        row: &DirectiveRow,
        state: pb::DirectiveState,
        rank: u32,
        model: Option<String>,
        now: SystemTime,
    ) -> pb::Directive {
        directive_resource(
            row,
            state,
            rank,
            model,
            false,
            &self.retries,
            &self.git,
            now,
        )
    }

    /// `ListProjects`: a page of the projects, by id.
    pub async fn list_projects(
        &self,
        request: Request<pb::ListProjectsRequest>,
    ) -> Result<Response<pb::ListProjectsResponse>, Status> {
        let request = request.into_inner();
        let limit = page_size(request.page_size)?;
        let form = serde_json::Value::Object(serde_json::Map::new());
        let after = match after(&request.page_token, Rpc::Projects, "", &form)? {
            Some(After::Project(project)) => Some(project),
            Some(_) => return Err(invalid_token()),
            None => None,
        };
        let listed = self
            .dag
            .projects(&ProjectQuery { after, limit })
            .await
            .map_err(store_error)?;
        let next_page_token = match listed.rows.last() {
            Some(last) if listed.more => page_token::encode(
                Rpc::Projects,
                "",
                &form,
                &After::Project(last.project.clone()),
            ),
            _ => String::new(),
        };
        Ok(Response::new(pb::ListProjectsResponse {
            projects: listed.rows.iter().map(project_proto).collect(),
            next_page_token,
        }))
    }

    /// `ListItems`: a page of the project's items, newest `tracker_updated_at` first.
    pub async fn list_items(
        &self,
        request: Request<pb::ListItemsRequest>,
    ) -> Result<Response<pb::ListItemsResponse>, Status> {
        let (metadata, _, request) = request.into_parts();
        let limit = page_size(request.page_size)?;
        let kinds = request
            .kinds
            .iter()
            .map(|kind| node_kind(*kind).ok_or_else(|| invalid_filter("kinds")))
            .collect::<Result<Vec<_>, _>>()?;
        let filter = ItemFilter {
            states: request.states.clone(),
            open: request.open,
            kinds,
            waiting_on: (!request.waiting_on.is_empty())
                .then(|| request.waiting_on.to_ascii_lowercase()),
            waiting: request.waiting,
            admitted: request.admitted,
            parent: number_filter(request.parent, "parent")?,
            updated_after: time_bound(request.updated_after.as_ref(), "updated_after")?,
        };
        let form = page_token::item_filter_form(&filter);
        let after = match after(&request.page_token, Rpc::Items, &request.project, &form)? {
            Some(After::Item(cursor)) => Some(cursor),
            Some(_) => return Err(invalid_token()),
            None => None,
        };
        let project = ProjectId(request.project.clone());
        let full = full_view(request.view, false);
        let listed = self
            .dag
            .list(&ItemQuery {
                project: project.clone(),
                select: ItemSelect::Page {
                    filter,
                    after,
                    limit,
                },
                incoming: full,
            })
            .await
            .map_err(store_error)?;
        if listed.project.is_none() {
            return Err(project_not_found(&project));
        }
        let components = self.components(&project);
        let next_page_token = match listed.rows.last() {
            Some(last) if listed.more => page_token::encode(
                Rpc::Items,
                &request.project,
                &form,
                &After::Item(ItemCursor::of(&last.stored)),
            ),
            _ => String::new(),
        };
        let mut items: Vec<pb::Item> = listed
            .rows
            .iter()
            .map(|item| self.item_proto(item, full, components.as_deref()))
            .collect();
        let rows: Vec<&ListedItem> = listed.rows.iter().collect();
        self.fill_items(&metadata, &project, &rows, &mut items)
            .await;
        Ok(Response::new(pb::ListItemsResponse {
            items,
            next_page_token,
        }))
    }

    /// `GetItem`: one item with its linked pulls, `FULL` by default; a stub is not an item.
    pub async fn get_item(
        &self,
        request: Request<pb::GetItemRequest>,
    ) -> Result<Response<pb::Item>, Status> {
        let (metadata, _, request) = request.into_parts();
        let project = ProjectId(request.project.clone());
        let not_found = || {
            error(
                Code::NotFound,
                "ITEM_NOT_FOUND",
                "no such item",
                &[
                    ("project", project.0.clone()),
                    ("number", request.number.to_string()),
                ],
            )
        };
        // No row holds a number above a `bigint`.
        if request.number > NUMBER_MAX {
            return Err(not_found());
        }
        let full = full_view(request.view, true);
        let listed = self
            .dag
            .list(&ItemQuery {
                project: project.clone(),
                select: ItemSelect::One(IssueNumber(request.number)),
                incoming: full,
            })
            .await
            .map_err(store_error)?;
        if listed.project.is_none() {
            return Err(project_not_found(&project));
        }
        let item = listed
            .rows
            .first()
            .filter(|item| item.stored.item.row.depth == Depth::Full)
            .ok_or_else(not_found)?;
        let components = self.components(&project);
        let mut items = [self.item_proto(item, full, components.as_deref())];
        self.fill_items(&metadata, &project, &[item], &mut items)
            .await;
        let [item] = items;
        Ok(Response::new(item))
    }

    /// `ListPulls`: a page of the project's pull requests, newest `updated_at` first.
    pub async fn list_pulls(
        &self,
        request: Request<pb::ListPullsRequest>,
    ) -> Result<Response<pb::ListPullsResponse>, Status> {
        let (metadata, _, request) = request.into_parts();
        let limit = page_size(request.page_size)?;
        let phases = request
            .phases
            .iter()
            .map(|phase| phase_of(*phase).ok_or_else(|| invalid_filter("phases")))
            .collect::<Result<Vec<_>, _>>()?;
        let filter = PullFilter {
            repositories: request
                .repositories
                .iter()
                .map(|repository| repository.to_ascii_lowercase())
                .collect(),
            phases,
            item: number_filter(request.item, "item")?,
            linked: request.linked,
            open: request.open,
            updated_after: time_bound(request.updated_after.as_ref(), "updated_after")?,
        };
        let form = page_token::pull_filter_form(&filter);
        let after = match after(&request.page_token, Rpc::Pulls, &request.project, &form)? {
            Some(After::Pull(cursor)) => Some(cursor),
            Some(_) => return Err(invalid_token()),
            None => None,
        };
        let project = ProjectId(request.project.clone());
        let listed = self
            .dag
            .pulls(&PullQuery {
                project: project.clone(),
                filter,
                after,
                limit,
            })
            .await
            .map_err(store_error)?;
        if listed.project.is_none() {
            return Err(project_not_found(&project));
        }
        let next_page_token = match listed.rows.last() {
            Some(last) if listed.more => page_token::encode(
                Rpc::Pulls,
                &request.project,
                &form,
                &After::Pull(PullCursor::of(&last.stored)),
            ),
            _ => String::new(),
        };
        let mut pulls: Vec<pb::Pull> = listed
            .rows
            .iter()
            .map(|pull| self.pull_proto(pull))
            .collect();
        self.fill_pulls(&metadata, &project, &mut pulls).await;
        Ok(Response::new(pb::ListPullsResponse {
            pulls,
            next_page_token,
        }))
    }

    /// `GetPull`: one pull request, its `owner/repo` compared in ASCII lower case.
    pub async fn get_pull(
        &self,
        request: Request<pb::GetPullRequest>,
    ) -> Result<Response<pb::Pull>, Status> {
        let (metadata, _, request) = request.into_parts();
        let project = ProjectId(request.project.clone());
        let key = PullKey::new(
            project.clone(),
            format!("{}/{}", request.owner, request.repo),
            PrNumber(request.number),
        );
        let not_found = || {
            error(
                Code::NotFound,
                "PULL_NOT_FOUND",
                "no such pull request",
                &[
                    ("project", project.0.clone()),
                    ("repository", key.repository().to_owned()),
                    ("number", request.number.to_string()),
                ],
            )
        };
        // No row holds a number above a `bigint`.
        if request.number > NUMBER_MAX {
            return Err(not_found());
        }
        let listed = self.dag.pull(&key).await.map_err(store_error)?;
        if listed.project.is_none() {
            return Err(project_not_found(&project));
        }
        let pull = listed.rows.first().ok_or_else(not_found)?;
        let mut pulls = [self.pull_proto(pull)];
        self.fill_pulls(&metadata, &project, &mut pulls).await;
        let [pull] = pulls;
        Ok(Response::new(pull))
    }

    /// `ListJobs`: a page of the project's live jobs, newest id first.
    pub async fn list_jobs(
        &self,
        request: Request<pb::ListJobsRequest>,
    ) -> Result<Response<pb::ListJobsResponse>, Status> {
        let request = request.into_inner();
        let limit = page_size(request.page_size)?;
        let class = match pb::JobClass::try_from(request.class) {
            Ok(pb::JobClass::Unspecified) => None,
            Ok(class) => Some(class),
            Err(_) => return Err(invalid_filter("class")),
        };
        let pull_number = number_filter(request.pull_number, "pull_number")?;
        let filter = JobFilter {
            repository: (!request.repository.is_empty())
                .then(|| request.repository.to_ascii_lowercase()),
            number: number_filter(request.number, "number")?.map(|number| number.0),
            pull: match pull_number {
                Some(number) if !request.pull_repository.is_empty() => {
                    Some((request.pull_repository.to_ascii_lowercase(), number.0))
                }
                _ => None,
            },
            statuses: enum_filter(&request.statuses, JobStatus::Unspecified, "statuses")?,
            executors: enum_filter(&request.executors, Executor::Unspecified, "executors")?,
            class,
            ready: request.ready,
        };
        let form = page_token::job_filter_form(&filter);
        let after = match after(&request.page_token, Rpc::Jobs, &request.project, &form)? {
            Some(After::Job(id)) => Some(id),
            Some(_) => return Err(invalid_token()),
            None => None,
        };
        let project = ProjectId(request.project.clone());
        let listed = self
            .jobs
            .jobs(&JobSelect::Project(project.clone()))
            .await
            .map_err(jobs_error)?;
        if !listed.known {
            return Err(project_not_found(&project));
        }
        let mut jobs: Vec<(i64, pb::Job)> = listed
            .rows
            .iter()
            .filter_map(|row| {
                let id = job_key(&row.job.id.0)?;
                let job = job_proto(row, &self.retries, listed.now);
                filter
                    .passes(job_class(row.job.kind), &job)
                    .then_some((id, job))
            })
            .filter(|(id, _)| after.is_none_or(|after| *id < after))
            .collect();
        jobs.sort_unstable_by_key(|(id, _)| std::cmp::Reverse(*id));
        let more = jobs.len() > limit;
        jobs.truncate(limit);
        let next_page_token = match jobs.last() {
            Some((last, _)) if more => {
                page_token::encode(Rpc::Jobs, &request.project, &form, &After::Job(*last))
            }
            _ => String::new(),
        };
        Ok(Response::new(pb::ListJobsResponse {
            jobs: jobs.into_iter().map(|(_, job)| job).collect(),
            next_page_token,
        }))
    }

    /// `GetJob`: one live job, of any project or plane-wide.
    pub async fn get_job(
        &self,
        request: Request<pb::GetJobRequest>,
    ) -> Result<Response<pb::Job>, Status> {
        let request = request.into_inner();
        let not_found = || {
            error(
                Code::NotFound,
                "JOB_NOT_FOUND",
                "no such job",
                &[("job", request.job.clone())],
            )
        };
        // No row has an id that is not the decimal of a `bigint`.
        let id = job_key(&request.job).ok_or_else(not_found)?;
        let listed = self
            .jobs
            .jobs(&JobSelect::One(id))
            .await
            .map_err(jobs_error)?;
        let job = listed.rows.first().ok_or_else(not_found)?;
        Ok(Response::new(job_proto(job, &self.retries, listed.now)))
    }

    /// `ListStageRuns`: a page of the project's stage runs, newest start first.
    pub async fn list_stage_runs(
        &self,
        request: Request<pb::ListStageRunsRequest>,
    ) -> Result<Response<pb::ListStageRunsResponse>, Status> {
        let request = request.into_inner();
        let limit = page_size(request.page_size)?;
        let mut kinds = request
            .kinds
            .iter()
            .map(|kind| {
                JobKind::try_from(*kind)
                    .ok()
                    .filter(|kind| kind.is_stage())
                    .ok_or_else(|| invalid_filter("kinds"))
            })
            .collect::<Result<Vec<_>, _>>()?;
        if kinds.is_empty() {
            kinds = JobKind::STAGES.to_vec();
        }
        kinds.sort_unstable();
        kinds.dedup();
        let filter = RunFilter {
            item: number_filter(request.item, "item")?,
            kinds,
            running: request.running,
            ended_after: time_bound(request.ended_after.as_ref(), "ended_after")?,
        };
        let form = page_token::run_filter_form(&filter);
        let after = match after(&request.page_token, Rpc::StageRuns, &request.project, &form)? {
            Some(After::Run(cursor)) => Some(cursor),
            Some(_) => return Err(invalid_token()),
            None => None,
        };
        let project = ProjectId(request.project.clone());
        let listed = self
            .jobs
            .stage_runs(&RunQuery {
                project: project.clone(),
                item: filter.item.clone(),
                kinds: filter.kinds.clone(),
                running: filter.running,
                ended_after: filter.ended_after,
                after,
                limit,
            })
            .await
            .map_err(jobs_error)?;
        if !listed.known {
            return Err(project_not_found(&project));
        }
        let next_page_token = match listed.rows.last() {
            Some(last) if listed.more => page_token::encode(
                Rpc::StageRuns,
                &request.project,
                &form,
                &After::Run(RunCursor {
                    started_at: micros(last.started_at),
                    attempt: last.attempt.0.clone(),
                }),
            ),
            _ => String::new(),
        };
        Ok(Response::new(pb::ListStageRunsResponse {
            stage_runs: listed.rows.iter().map(stage_run_proto).collect(),
            next_page_token,
        }))
    }

    /// `ListDirectives`: a page of the project's directives, the pending ones in rank order and
    /// then those the request's session holds, by ascending job id.
    pub async fn list_directives(
        &self,
        request: Request<pb::ListDirectivesRequest>,
    ) -> Result<Response<pb::ListDirectivesResponse>, Status> {
        let request = request.into_inner();
        let limit = page_size(request.page_size)?;
        let mut states = enum_filter(&request.states, pb::DirectiveState::Unspecified, "states")?;
        states.sort_unstable();
        states.dedup();
        let filter = DirectiveFilter {
            session: session_filter(&request.session)?,
            states,
        };
        let form = page_token::directive_filter_form(&filter);
        let after = match after(
            &request.page_token,
            Rpc::Directives,
            &request.project,
            &form,
        )? {
            Some(After::Directive(cursor)) => Some(cursor),
            Some(_) => return Err(invalid_token()),
            None => None,
        };
        let project = ProjectId(request.project.clone());
        let session = filter
            .session
            .clone()
            .map(|session| Holder::Session(ConsoleSessionId(session)));
        let listed = self
            .jobs
            .directives(&DirectiveQuery {
                project: project.clone(),
                holder: session.clone(),
            })
            .await
            .map_err(jobs_error)?;
        if !listed.known {
            return Err(project_not_found(&project));
        }
        let mut page: Vec<(DirectiveCursor, pb::Directive)> = Vec::new();
        let held_only = after.is_some_and(|cursor| cursor.rank == 0);
        if filter.wants(pb::DirectiveState::Pending) && !held_only {
            let pending: Vec<((&DirectiveRow, Requirements), u32)> =
                pending_directives(&listed, &self.retries)
                    .into_iter()
                    .zip(1u32..)
                    .collect();
            for ((row, requirements), rank) in resume_pending(pending, after) {
                let Some(job) = job_key(&row.listed.job.id.0) else {
                    continue;
                };
                page.push((
                    DirectiveCursor { rank, job },
                    self.directive_proto(
                        row,
                        pb::DirectiveState::Pending,
                        rank,
                        requirements.model,
                        listed.now,
                    ),
                ));
            }
        }
        if filter.wants(pb::DirectiveState::Held)
            && let Some(session) = &session
        {
            let mut held: Vec<(i64, &DirectiveRow)> = listed
                .rows
                .iter()
                .filter(|row| {
                    row.listed.job.status == JobStatus::Leased
                        && row
                            .listed
                            .job
                            .lease
                            .as_ref()
                            .is_some_and(|lease| lease.holder == *session)
                })
                .filter_map(|row| Some((job_key(&row.listed.job.id.0)?, row)))
                .filter(|(job, _)| !held_only || after.is_none_or(|cursor| *job > cursor.job))
                .collect();
            held.sort_unstable_by_key(|(job, _)| *job);
            for (job, row) in held {
                let model = Requirements::read(&row.listed.job.requirements)
                    .and_then(|requirements| requirements.model);
                page.push((
                    DirectiveCursor { rank: 0, job },
                    self.directive_proto(row, pb::DirectiveState::Held, 0, model, listed.now),
                ));
            }
        }
        let more = page.len() > limit;
        page.truncate(limit);
        let next_page_token = match page.last() {
            Some((cursor, _)) if more => page_token::encode(
                Rpc::Directives,
                &request.project,
                &form,
                &After::Directive(*cursor),
            ),
            _ => String::new(),
        };
        Ok(Response::new(pb::ListDirectivesResponse {
            directives: page.into_iter().map(|(_, directive)| directive).collect(),
            next_page_token,
        }))
    }
}

#[tonic::async_trait]
impl<D, Q> pb::observe_service_server::ObserveService for ObserveService<D, Q>
where
    D: ItemDag + 'static,
    Q: JobReads + WarningReads + ReviewLogReads + 'static,
{
    async fn list_projects(
        &self,
        request: Request<pb::ListProjectsRequest>,
    ) -> Result<Response<pb::ListProjectsResponse>, Status> {
        Self::list_projects(self, request).await
    }

    async fn list_items(
        &self,
        request: Request<pb::ListItemsRequest>,
    ) -> Result<Response<pb::ListItemsResponse>, Status> {
        Self::list_items(self, request).await
    }

    async fn get_item(
        &self,
        request: Request<pb::GetItemRequest>,
    ) -> Result<Response<pb::Item>, Status> {
        Self::get_item(self, request).await
    }

    async fn list_pulls(
        &self,
        request: Request<pb::ListPullsRequest>,
    ) -> Result<Response<pb::ListPullsResponse>, Status> {
        Self::list_pulls(self, request).await
    }

    async fn get_pull(
        &self,
        request: Request<pb::GetPullRequest>,
    ) -> Result<Response<pb::Pull>, Status> {
        Self::get_pull(self, request).await
    }

    async fn list_jobs(
        &self,
        request: Request<pb::ListJobsRequest>,
    ) -> Result<Response<pb::ListJobsResponse>, Status> {
        Self::list_jobs(self, request).await
    }

    async fn get_job(
        &self,
        request: Request<pb::GetJobRequest>,
    ) -> Result<Response<pb::Job>, Status> {
        Self::get_job(self, request).await
    }

    async fn get_budget(
        &self,
        request: Request<pb::GetBudgetRequest>,
    ) -> Result<Response<pb::Budget>, Status> {
        Self::get_budget(self, request).await
    }

    async fn list_stage_runs(
        &self,
        request: Request<pb::ListStageRunsRequest>,
    ) -> Result<Response<pb::ListStageRunsResponse>, Status> {
        Self::list_stage_runs(self, request).await
    }

    async fn list_directives(
        &self,
        request: Request<pb::ListDirectivesRequest>,
    ) -> Result<Response<pb::ListDirectivesResponse>, Status> {
        Self::list_directives(self, request).await
    }

    async fn list_warnings(
        &self,
        request: Request<pb::ListWarningsRequest>,
    ) -> Result<Response<pb::ListWarningsResponse>, Status> {
        Self::list_warnings(self, request).await
    }

    async fn list_review_log(
        &self,
        request: Request<pb::ListReviewLogRequest>,
    ) -> Result<Response<pb::ListReviewLogResponse>, Status> {
        Self::list_review_log(self, request).await
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use mintswarm_domain::hosting::GitHost;
    use mintswarm_domain::ids::{
        AttemptId, ConsoleSessionId, IssueNumber, JobId, LeaseEpoch, ProjectId, WorkItemId,
    };
    use mintswarm_proto::control::v1 as pb;
    use mintswarm_proto::job::kind::Kind;
    use mintswarm_proto::job::queue::{Holder, Job, JobScope, Lease, RetrySettings};
    use mintswarm_proto::job::v1::{Executor, JobKind, JobStatus};
    use serde_json::json;
    use tonic::Code;
    use tonic_types::StatusExt;

    use super::{directive_resource, job_class, jobs_error, store_error};
    use crate::item_dag::TrackedItemsError;
    use crate::queue::{DirectiveRow, ListedJob, PgJobQueueError, Unanswered};

    /// Every interaction kind is of the interaction class, the ones that may lack a work item
    /// included: an escalation on a pull request, a review request and a notice.
    #[test]
    fn every_interaction_is_of_the_interaction_class() {
        use mintswarm_proto::job::specified;
        use mintswarm_proto::job::v1::InteractionKind;
        for kind in specified::<InteractionKind>() {
            assert_eq!(
                job_class(Kind::Interaction(kind)),
                pb::JobClass::Interaction,
                "{kind:?}"
            );
        }
        assert!(Kind::Interaction(InteractionKind::Escalation).may_lack_work_item());
    }

    #[test]
    fn a_read_with_no_answer_is_unavailable() {
        let missing = || Unanswered::Statement(Duration::from_secs(30));
        for status in [
            store_error(TrackedItemsError::Unanswered(missing())),
            jobs_error(PgJobQueueError::Unanswered(missing())),
        ] {
            assert_eq!(status.code(), Code::Unavailable);
            let reason = status.get_details_error_info().map(|info| info.reason);
            assert_eq!(reason.as_deref(), Some("DATABASE_UNAVAILABLE"));
        }
    }

    /// A plan job of issue 7 that console session `s` holds under `attempt-1`, epoch 2.
    fn held_row(now: SystemTime) -> DirectiveRow {
        let at = now - Duration::from_secs(60);
        DirectiveRow {
            listed: ListedJob {
                job: Job {
                    id: JobId("11".to_owned()),
                    scope: JobScope::Item(WorkItemId("3".to_owned())),
                    kind: Kind::Job(JobKind::Plan),
                    executor: Executor::Runner,
                    status: JobStatus::Leased,
                    requirements: json!({}),
                    payload: json!({}),
                    priority: 0,
                    not_before: at,
                    open_since: at,
                    created_at: at,
                    attempts: 0,
                    gate_rounds: 0,
                    coalesce_key: None,
                    rerun: false,
                    assigned_runner: None,
                    assigned_at: None,
                    last_executor: None,
                    lease: Some(Lease {
                        holder: Holder::Session(ConsoleSessionId("s".to_owned())),
                        attempt: AttemptId("attempt-1".to_owned()),
                        expires_at: now + Duration::from_secs(60),
                    }),
                    lease_epoch: LeaseEpoch(2),
                    refused_at: None,
                },
                project: Some(ProjectId("p".to_owned())),
                issue: Some(IssueNumber(7)),
                paused: false,
                blocked_by: Vec::new(),
                tracker_repository: "o/r".to_owned(),
                pull_phase: None,
            },
            capacity: None,
            other_edges: 0,
            phase2_ready_at: None,
            item_started: false,
            home_runner: None,
            granted_at: Some(at),
        }
    }

    #[test]
    fn a_continued_grant_is_served_held_with_continued_and_its_lease() {
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000);
        let row = held_row(now);
        let retries = RetrySettings::default();
        let git = GitHost::default();
        let held = pb::DirectiveState::Held;
        let continued = directive_resource(&row, held, 0, None, true, &retries, &git, now);
        assert!(continued.continued);
        assert_eq!(continued.state(), held);
        assert_eq!(continued.attempt, "attempt-1");
        assert_eq!(continued.lease_epoch, 2);
        assert!(continued.granted_at.is_some());
        let listed = directive_resource(&row, held, 0, None, false, &retries, &git, now);
        assert!(!listed.continued);
    }
}
