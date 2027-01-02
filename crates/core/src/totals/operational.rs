//! The item-less counts (#2603): the dispatches, errors, retries and rate limits that have no
//! item to write a fact about, counted in [`OPERATIONAL`] by kind, class and source. Every label
//! value is one of a fixed enum's names.
//!
//! - **The scope.** [`itemless`] runs a future inside the item-less scope, a task-local mark
//!   holding its [`OperationalSource`]; [`itemless_source`] reads it. The scope does not follow
//!   tasks spawned inside it. The [`TotalsObserver`](super::TotalsObserver) counts a
//!   rate-limited request only inside it.
//! - **The recorder.** [`Operational`] adds one to the series of each event: a dispatch under
//!   its kind and source only, and an error, a retry or a rate limit under its class too.

use std::future::Future;
use std::sync::Arc;

use mintswarm_github::observe::RateResource;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::v1::JobKind;
use mintswarm_proto::runner::v1::AttemptOutcomeKind;

use super::{Counter, Labels, Totals};

tokio::task_local! {
    static ITEMLESS: OperationalSource;
}

/// The item-less events, labelled `kind` and `source`, and `class` but for a dispatch.
pub static OPERATIONAL: Counter = Counter {
    name: "mintswarm.operational",
};

/// What happened.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OperationalKind {
    /// A plane job was dispatched to its handler.
    Dispatch,
    /// A plane job's attempt failed.
    Error,
    /// A failed attempt or a transient read is tried again.
    Retry,
    /// A GitHub request was rate-limited.
    RateLimited,
}

impl OperationalKind {
    /// Every kind, in this order.
    pub const ALL: [Self; 4] = [Self::Dispatch, Self::Error, Self::Retry, Self::RateLimited];

    /// The kind's label value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dispatch => "dispatch",
            Self::Error => "error",
            Self::Retry => "retry",
            Self::RateLimited => "rate_limited",
        }
    }
}

/// An error's or a retry's class, or a rate limit's resource.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OperationalClass {
    /// The attempt outcome `failed`.
    Failed,
    /// The attempt outcome `timed_out`.
    TimedOut,
    /// The attempt outcome `stalled`.
    Stalled,
    /// The attempt outcome `cancelled`.
    Cancelled,
    /// A throttled attempt.
    RateLimited,
    /// The attempt outcome `invalid_output`.
    InvalidOutput,
    /// The attempt outcome `model_unavailable`.
    ModelUnavailable,
    /// The attempt outcome `lost`.
    Lost,
    /// The attempt outcome `succeeded`.
    Succeeded,
    /// The attempt outcome `unspecified`.
    Unspecified,
    /// A rate-limited read.
    ReadRateLimited,
    /// A read that got no reply.
    ReadTransport,
    /// A token request whose retries ran out.
    TokenExhausted,
    /// A token request answered with a 5xx.
    TokenServerError,
    /// The `core` rate limit.
    Core,
    /// The `search` rate limit.
    Search,
    /// The `graphql` rate limit.
    Graphql,
    /// The `integration_manifest` rate limit.
    IntegrationManifest,
    /// The `source_import` rate limit.
    SourceImport,
    /// The `code_scanning_upload` rate limit.
    CodeScanningUpload,
    /// The `actions_runner_registration` rate limit.
    ActionsRunnerRegistration,
    /// The `scim` rate limit.
    Scim,
    /// The `dependency_snapshots` rate limit.
    DependencySnapshots,
    /// The `audit_log` rate limit.
    AuditLog,
    /// The `audit_log_streaming` rate limit.
    AuditLogStreaming,
    /// The `code_search` rate limit.
    CodeSearch,
    /// A rate limit of any other resource, or a read class not listed here.
    Other,
}

impl OperationalClass {
    /// Every class, in this order.
    pub const ALL: [Self; 27] = [
        Self::Failed,
        Self::TimedOut,
        Self::Stalled,
        Self::Cancelled,
        Self::RateLimited,
        Self::InvalidOutput,
        Self::ModelUnavailable,
        Self::Lost,
        Self::Succeeded,
        Self::Unspecified,
        Self::ReadRateLimited,
        Self::ReadTransport,
        Self::TokenExhausted,
        Self::TokenServerError,
        Self::Core,
        Self::Search,
        Self::Graphql,
        Self::IntegrationManifest,
        Self::SourceImport,
        Self::CodeScanningUpload,
        Self::ActionsRunnerRegistration,
        Self::Scim,
        Self::DependencySnapshots,
        Self::AuditLog,
        Self::AuditLogStreaming,
        Self::CodeSearch,
        Self::Other,
    ];

    /// The class's label value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Failed => "failed",
            Self::TimedOut => "timed_out",
            Self::Stalled => "stalled",
            Self::Cancelled => "cancelled",
            Self::RateLimited => "rate_limited",
            Self::InvalidOutput => "invalid_output",
            Self::ModelUnavailable => "model_unavailable",
            Self::Lost => "lost",
            Self::Succeeded => "succeeded",
            Self::Unspecified => "unspecified",
            Self::ReadRateLimited => "read_rate_limited",
            Self::ReadTransport => "read_transport",
            Self::TokenExhausted => "token_exhausted",
            Self::TokenServerError => "token_server_error",
            Self::Core => "core",
            Self::Search => "search",
            Self::Graphql => "graphql",
            Self::IntegrationManifest => "integration_manifest",
            Self::SourceImport => "source_import",
            Self::CodeScanningUpload => "code_scanning_upload",
            Self::ActionsRunnerRegistration => "actions_runner_registration",
            Self::Scim => "scim",
            Self::DependencySnapshots => "dependency_snapshots",
            Self::AuditLog => "audit_log",
            Self::AuditLogStreaming => "audit_log_streaming",
            Self::CodeSearch => "code_search",
            Self::Other => "other",
        }
    }

    /// The class of a failed attempt's `outcome`, by the rule of
    /// [`error_class`](crate::executor::facts::error_class): `rate_limited` for a throttled one,
    /// and otherwise the outcome's name.
    pub const fn of_outcome(outcome: AttemptOutcomeKind) -> Self {
        match outcome {
            AttemptOutcomeKind::Unspecified => Self::Unspecified,
            AttemptOutcomeKind::Succeeded => Self::Succeeded,
            AttemptOutcomeKind::Failed => Self::Failed,
            AttemptOutcomeKind::TimedOut => Self::TimedOut,
            AttemptOutcomeKind::Stalled => Self::Stalled,
            AttemptOutcomeKind::Cancelled => Self::Cancelled,
            AttemptOutcomeKind::Throttled => Self::RateLimited,
            AttemptOutcomeKind::InvalidOutput => Self::InvalidOutput,
            AttemptOutcomeKind::ModelUnavailable => Self::ModelUnavailable,
            AttemptOutcomeKind::Lost => Self::Lost,
        }
    }

    /// The class of a transient read's error class, such as `read_transport`; [`Other`] for a
    /// class not listed here.
    ///
    /// [`Other`]: Self::Other
    pub fn of_read(class: &str) -> Self {
        match class {
            "read_rate_limited" => Self::ReadRateLimited,
            "read_transport" => Self::ReadTransport,
            "token_exhausted" => Self::TokenExhausted,
            "token_server_error" => Self::TokenServerError,
            _ => Self::Other,
        }
    }

    /// The class of a rate limit on `resource`: its resource's name.
    pub const fn of_resource(resource: RateResource) -> Self {
        match resource {
            RateResource::Core => Self::Core,
            RateResource::Search => Self::Search,
            RateResource::Graphql => Self::Graphql,
            RateResource::IntegrationManifest => Self::IntegrationManifest,
            RateResource::SourceImport => Self::SourceImport,
            RateResource::CodeScanningUpload => Self::CodeScanningUpload,
            RateResource::ActionsRunnerRegistration => Self::ActionsRunnerRegistration,
            RateResource::Scim => Self::Scim,
            RateResource::DependencySnapshots => Self::DependencySnapshots,
            RateResource::AuditLog => Self::AuditLog,
            RateResource::AuditLogStreaming => Self::AuditLogStreaming,
            RateResource::CodeSearch => Self::CodeSearch,
            RateResource::Other => Self::Other,
        }
    }
}

/// What met the event: an item-less plane job by its kind, the project probe or the trust loop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum OperationalSource {
    /// An `evaluate` job.
    Evaluate,
    /// An `effect` job.
    Effect,
    /// A `sweep` job.
    Sweep,
    /// A `sweep_commit` job.
    SweepCommit,
    /// A `reconcile` job.
    Reconcile,
    /// A `replan` job.
    Replan,
    /// The `prune_attempts` job.
    PruneAttempts,
    /// The `github_status_poll` job.
    GithubStatusPoll,
    /// The `prune_job_log` job.
    PruneJobLog,
    /// The `prune_runners` job.
    PruneRunners,
    /// A `reconcile_pull` job.
    ReconcilePull,
    /// A `priority_read` job.
    PriorityRead,
    /// An `interaction_deadline` job.
    InteractionDeadline,
    /// A run of a project's probes.
    ProjectProbe,
    /// A project's trust loop.
    TrustLoop,
}

impl OperationalSource {
    /// Every source, in this order.
    pub const ALL: [Self; 15] = [
        Self::Evaluate,
        Self::Effect,
        Self::Sweep,
        Self::SweepCommit,
        Self::Reconcile,
        Self::Replan,
        Self::PruneAttempts,
        Self::GithubStatusPoll,
        Self::PruneJobLog,
        Self::PruneRunners,
        Self::ReconcilePull,
        Self::PriorityRead,
        Self::InteractionDeadline,
        Self::ProjectProbe,
        Self::TrustLoop,
    ];

    /// The source's label value.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Evaluate => "evaluate",
            Self::Effect => "effect",
            Self::Sweep => "sweep",
            Self::SweepCommit => "sweep_commit",
            Self::Reconcile => "reconcile",
            Self::Replan => "replan",
            Self::PruneAttempts => "prune_attempts",
            Self::GithubStatusPoll => "github_status_poll",
            Self::PruneJobLog => "prune_job_log",
            Self::PruneRunners => "prune_runners",
            Self::ReconcilePull => "reconcile_pull",
            Self::PriorityRead => "priority_read",
            Self::InteractionDeadline => "interaction_deadline",
            Self::ProjectProbe => "project_probe",
            Self::TrustLoop => "trust_loop",
        }
    }

    /// The source of a plane job of `kind`: one of the job kinds for which
    /// [`Kind::may_lack_work_item`] holds, and `None` for any other kind.
    pub const fn of_kind(kind: Kind) -> Option<Self> {
        let Kind::Job(kind) = kind else {
            return None;
        };
        Some(match kind {
            JobKind::Evaluate => Self::Evaluate,
            JobKind::Effect => Self::Effect,
            JobKind::Sweep => Self::Sweep,
            JobKind::SweepCommit => Self::SweepCommit,
            JobKind::Reconcile => Self::Reconcile,
            JobKind::Replan => Self::Replan,
            JobKind::PruneAttempts => Self::PruneAttempts,
            JobKind::GithubStatusPoll => Self::GithubStatusPoll,
            JobKind::PruneJobLog => Self::PruneJobLog,
            JobKind::PruneRunners => Self::PruneRunners,
            JobKind::ReconcilePull => Self::ReconcilePull,
            JobKind::PriorityRead => Self::PriorityRead,
            JobKind::InteractionDeadline => Self::InteractionDeadline,
            _ => return None,
        })
    }
}

/// Runs `work` inside the item-less scope of `source`: a rate-limited request it makes on its own
/// task is counted under `source`. A scope inside another holds its own source.
pub async fn itemless<F: Future>(source: OperationalSource, work: F) -> F::Output {
    ITEMLESS.scope(source, work).await
}

/// The source of the item-less scope the current task runs in, `None` outside every scope.
pub fn itemless_source() -> Option<OperationalSource> {
    ITEMLESS.try_with(|source| *source).ok()
}

/// Counts item-less events into an instance's totals. A clone counts into the same totals.
#[derive(Clone, Debug)]
pub struct Operational(Arc<Totals>);

impl Operational {
    /// A recorder counting into `totals`.
    pub fn new(totals: Arc<Totals>) -> Self {
        Self(totals)
    }

    /// Counts one dispatch of `source`.
    pub fn dispatch(&self, source: OperationalSource) {
        self.0.add(
            &OPERATIONAL,
            Labels::new([
                ("kind", OperationalKind::Dispatch.as_str()),
                ("source", source.as_str()),
            ]),
            1,
        );
    }

    /// Counts one error of `source` of `class`.
    pub fn error(&self, source: OperationalSource, class: OperationalClass) {
        self.classed(OperationalKind::Error, source, class);
    }

    /// Counts one retry of `source` of `class`.
    pub fn retry(&self, source: OperationalSource, class: OperationalClass) {
        self.classed(OperationalKind::Retry, source, class);
    }

    /// Counts one rate limit met by `source` on the resource of `class`.
    pub fn rate_limited(&self, source: OperationalSource, class: OperationalClass) {
        self.classed(OperationalKind::RateLimited, source, class);
    }

    fn classed(&self, kind: OperationalKind, source: OperationalSource, class: OperationalClass) {
        self.0.add(
            &OPERATIONAL,
            Labels::new([
                ("kind", kind.as_str()),
                ("class", class.as_str()),
                ("source", source.as_str()),
            ]),
            1,
        );
    }
}
