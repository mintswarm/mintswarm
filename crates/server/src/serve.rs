//! `mintswarm-server serve`: the control plane's process.
//!
//! It loads the webhook secret, binds both sockets and serves [`routes`], the health routes and the webhook receiver, on the
//! listen address, with the HTTP edge's `/auth/` routes ([`crate::auth_edge`]) beside them,
//! which answer `503` until the API services resolve. It then spawns the host task, which opens the watch log, ingests the
//! receiver's deliveries into it, prunes it, follows its head and serves the API listener
//! ([`ApiListener`]): the watch service and, once a pool of its own opens on the job queue, the
//! Control API's `ObserveService`, `ControlService`, `IntakeService` and `AttentionService`
//! and the `mintswarm.auth.v1.AuthService`, all over gRPC, and the Control API, the watch's `Subscribe`
//! and the `AuthService`'s annotated routes over HTTP JSON too, through `mintswarm_transcode`.
//! Only after that does it start the plane under its leader lock. So every instance, standby or
//! leader, receives from its start, and ingests and serves the API once the stores open;
//! Postgres coordinates them.
//!
//! The projects of the settings give the [`ProjectRoutes`], built on every instance before
//! anything binds: a repository two projects name stops `serve`. Ingest classes a delivery's
//! sender by the project its repository routes to, and drops and reports a delivery from a
//! repository no project names.
//!
//! Before anything connects or binds, `serve` refuses settings it cannot serve: a project with
//! a code repository ([`needs_keeper`]) when the settings give no `apps.keeper`
//! ([`ServeError::Keeper`]), and a github login provider when they give no
//! `apps.sign-in.client_id` ([`ServeError::GitHubLogin`]). It also builds the plane source
//! repository's reader, which resolves the pending migrations' code-floor headers, and stops when
//! it cannot ([`ServeError::SourceRepository`]).
//!
//! Right after it loads the webhook secret, still before anything connects or binds, `serve`
//! opens the SecretStore from the settings' `secret_store` with [`PgSecretStore::open`]. A key
//! that cannot be read, or is not the base64 of 32 bytes, stops it ([`ServeError::SecretStore`]).
//! The shared webhook secret's variable may be unset only when every role with an `apps` entry
//! has a `webhook_secret` ([`shared_secret_needed`]). Right after the App keys, `serve` reads the
//! entry each set `apps.<role>.webhook_secret` names ([`webhook_secrets`]), waiting while the
//! database cannot be reached; an entry with no version, an empty one or one that cannot be read
//! stops it ([`ServeError::WebhookSecret`]). Each role path is verified against its App's own
//! secret, or else the shared one ([`Secrets`]). It never reads `apps.sign-in.private_key`.
//!
//! When a github or an oidc provider is configured, it logs
//! [`InstallationSettings::insecure_origin_warning`](mintswarm_config::InstallationSettings::insecure_origin_warning)
//! at start, beside the webhook warning ([`web_sign_in_warning`]). Once the API services resolve,
//! [`oidc_login`] reads each oidc provider's `client_secret` from the store of secrets; a
//! provider whose entry is missing, empty or unreadable is not served, with one warning line,
//! and one with no `client_secret` is served as a public client. Once the API services resolve, it reads
//! `apps.sign-in.client_secret` from the SecretStore for the edge's redirect flow; without one,
//! or when the read fails, with one warning line, the edge uses the web device fallback. With a
//! github provider served, the `AuthService` also serves the GitHub link
//! ([`GitHubLinks`](mintswarm_core::auth_service::GitHubLinks)) over the SecretStore, with
//! `apps.sign-in.id` as the links' App id and that client to revoke grants with. With
//! `apps.sign-in` set, the host's ingest also awaits the revocation hook
//! ([`GitHubLinks::revocations`](mintswarm_core::auth_service::GitHubLinks::revocations)), on a
//! pool of its own, for each stored `github_app_authorization` `revoked` delivery to the envoy's
//! path: it revokes the sender's link and deletes its entry. With `apps.sign-in` set, it also
//! awaits the membership hook
//! ([`MembershipChanges::hook`](mintswarm_core::auth_service::MembershipChanges::hook)) over every
//! project's code repositories, on a pool of its own, for each stored `member`, `membership`,
//! `organization` or `team` delivery to the envoy's path: a removal ends the sessions its
//! organisation admitted, and every change drops the RepoRole entries it names and appends
//! `availability.role_changed`. The drain ingests each delivery as one of the App its path
//! names, so neither hook runs for the bee's or the keeper's path. With `apps.sign-in` set, its
//! ingest also awaits the echo linking hook
//! ([`EchoLinks::hook`](mintswarm_core::echo_links::EchoLinks::hook)), on a pool of its own,
//! with `apps.sign-in.id`, for each routed delivery on every App path before its append: it
//! links the delivery to the user action record of the write it echoes, or flags a created
//! comment via the sign-in App that no record matched.
//!
//! Before anything binds, `serve` then reads the App keys with [`read_app_keys`]: the entry
//! `apps.keeper.private_key` names when there are projects and [`needs_keeper`] holds or
//! `apps.keeper` is set ([`app_key_roles`]), and the one `apps.bee.private_key` names when the
//! settings hold `development_runner`, in one transaction
//! on a pool of its own. While the database cannot be reached it waits, with a `watch_log`
//! `waiting_to_open` line whenever the failure's class changes, and a stop during the wait ends
//! it with nothing bound. With neither entry to read it neither connects nor waits.
//! [`load_keeper`] builds the keeper from its entry: the key, checked by signing an App JWT and
//! then held in the process's memory only, mints as the App id `apps.keeper.id`. When the
//! keeper's entry has no version, cannot be read or does not hold a key that signs, `serve` does
//! not start when a project needs the keeper ([`ServeError::Keeper`]); with no project that
//! needs it, it starts without the keeper ([`build_keeper`]). No App key is read from a key store, and no App role config is read. The one keeper
//! token client serves everything the plane reads and writes as the keeper, the tickets `IntakeService` files in each project's tracked repository
//! included. Right after the keeper, [`github_login`] builds what the github login providers read
//! GitHub with: the sign-in App's user-token client on `github.web` and `github.api`, and the
//! RepoRole cache's reader, the keeper's token client over every project's code repositories, so
//! that role reads mint within the plane permission set, metadata read only. [`spawn_trust`] starts one trust loop per project, which reads the
//! project's trusted authors and trust permission at its settings location's head through the
//! keeper App, and again on each new commit a settings push or the periodic head check finds;
//! until a project's read succeeds, its senders are SELF-only. With the keeper, the senders read
//! permissions on each project's tracking trackers through the collaborator permission cache,
//! on a pool of its own, minting from each tracker's installation with the keeper's token
//! client; without it every permission is unknown. [`spawn_probes`] starts one probe loop per
//! project beside its trust loop, on every instance, reading through a [`GitHubProbeHost`] as the
//! keeper and, when the bee's key was read and its client builds, the bee: the project is held,
//! its admission lookup not loaded, until a run passes, and the probe reruns on a push to one of
//! its location refs ([`location_pushes`]), on an installation event for one of its installations
//! ([`installation_reruns`]), and after a run whose failures are all transient. Each run's
//! failures, warnings and per-tracker serves reports become report lines when they change
//! ([`probe_reports`]), and a verdict line every run. With the keeper, [`AvailabilitySetup::on`]
//! starts one accepted-state loop per project, woken by a push to its default branch or its
//! settings ref ([`AvailabilitySetup::accepted_pushes`]). [`spawn_executor`] waits for
//! the job queue and then runs the instance's plane executor, on standbys and the leader alike,
//! which prunes the attempt log, folds the job log's old attempts into summaries, polls GitHub's
//! status page, runs `reconcile` jobs and completes `replan` jobs, and the instance's assigner
//! loop, which assigns runner jobs to runners, and its job-log follower, which appends a
//! `plane.job_changed` event for each job-log row that names a plane job.
//!
//! State-sync runs from the same process ([`crate::state_sync`]): each project is announced
//! once its settings load and a probe run has passed ([`LoadedOnce`]), and the executor's task, once the queue
//! opens, builds the project's evaluators, plans its start sweep and runs its `evaluate`,
//! `effect`, `sweep` and `sweep_commit` jobs. The host hands every delivery it stores for a project to
//! the [`DeliveryRelay`], off the ingest path, and a delivery reported lost marks every loaded
//! project for a sweep. Approvals and the keeper run there too: the evaluators judge approval
//! commands, and evaluate and merge each factory pull request against its project's work
//! branch, from the comments created at or after `approvals.since`.
//!
//! When the settings hold `development_runner`, [`run`] also serves the relaxed development
//! `RunnerService` of [`mintswarm_core::runner_service`] for its project, on its own listener,
//! on every instance once the App keys' read is done. It is refused at start, before anything
//! connects or binds, when its project has no code repository ([`ServeError::RunnerProject`]).
//! The bee's token client is built once, from the entry `apps.bee.private_key` names, as the App
//! id `apps.bee.id`; when it cannot be, [`Report::RunnerTokensUnavailable`] says why and every
//! credential request is refused with `UNAVAILABLE`.
//!
//! With [`ServeSettings::log`], each delivery the receiver accepts also goes to the delivery log
//! file, on a queue of its own that a writer task drains, as `webhooks` writes it; a delivery is
//! accepted only when both queues take it. A writer that ends while `serve` runs stops it with
//! [`ServeError::LogWriter`].
//!
//! A stop shuts the health and webhook server down within [`Limits::stop_deadline`], closes
//! the receiver's queue, and gives the host task, and the log writer, one more
//! [`Limits::stop_deadline`], plus [`STOP_MARGIN`], to drain the queue into the store and the
//! log, report what is left and stop the API listener.

use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::error::Error;
use std::future::{Future, IntoFuture};
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use axum::Router;
use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use mintswarm_config::AppSettings;
use mintswarm_config::{
    GithubStatusSettings, PlaneConfig, ProviderKind, ProviderSettings, ProxySettings,
    QueueSettings, Trust,
};
use mintswarm_core::accepted_states::{
    AcceptedMarks, AcceptedReport, DefaultNames, KeeperOwnershipReads, Placement, PlacementFiles,
    PlacementReads, PlacementRules, StoredAcceptedStates, accepted_loop, pushes as accepted_pushes,
};
use mintswarm_core::admin_window;
use mintswarm_core::app_keys::{AppKeyError, app_token_client, bot_login, read_app_keys};
use mintswarm_core::assigner::{ASSIGN_TICK, Assigner, AssignerReport, DirectiveEvents};
use mintswarm_core::attention::AttentionService;
use mintswarm_core::auth_service::proxy;
use mintswarm_core::auth_service::repo_roles::{
    KeeperRoleReader, RoleRead, RoleReadError, RoleReader,
};
use mintswarm_core::auth_service::web::{CSRF_HEADER, CookieNames};
use mintswarm_core::auth_service::{
    AcceptedReads, AcceptedStates, AuthServiceImpl, GitHubLinks, GitHubLogin, IssuerHttp,
    MembershipChanges, OidcLogin, Pool, SecretUnusable, SettingsProviders, read_client_secret,
    system_clock,
};
use mintswarm_core::availability::grants::{self, AppGrants, InstallationReads};
use mintswarm_core::availability::load::{Availability, AvailabilityParts, AvailabilityRest};
use mintswarm_core::availability::ownership::{
    AcceptedStateSource, CodeOwnersAt, KeeperCodeOwners,
};
use mintswarm_core::blob::PgBlobs;
use mintswarm_core::control::{self, CLIENT_HEADER, ControlService};
use mintswarm_core::echo_links::EchoLinks;
use mintswarm_core::executor::facts::{DagItems, FailureFacts};
use mintswarm_core::executor::github_status::GithubStatusPoll;
use mintswarm_core::executor::pin::PinHandler;
use mintswarm_core::executor::priority_read::{PriorityReadHandler, PriorityReads};
use mintswarm_core::executor::prune::{PruneAttempts, PruneJobLog, PruneRunners};
use mintswarm_core::executor::reconcile::github::GitHubReconcileReads;
use mintswarm_core::executor::reconcile::pull::{PullReads, ReconcilePull};
use mintswarm_core::executor::reconcile::pull_facts::PullFactWriter;
use mintswarm_core::executor::reconcile::{Reconcile, ReconcileReads};
use mintswarm_core::executor::replan::Replan;
use mintswarm_core::executor::{ExecutorReport, Handlers, PlaneExecutor, RepeatingJob, Timings};
use mintswarm_core::ext::SecretEntry;
use mintswarm_core::ext::{OpenError, PgSecretStore, PgTx, SecretStore as _, SecretStoreError};
use mintswarm_core::facts::plane::plane_origin;
use mintswarm_core::facts::{FactsServiceImpl, PgFacts};
use mintswarm_core::field_maps::{PgFieldMaps, TracingWarnings};
use mintswarm_core::github_status::PgGithubStatus;
use mintswarm_core::intake::{IntakeService, KeeperFilers};
use mintswarm_core::item_dag::PgItemDag;
use mintswarm_core::item_dag::sources::ProjectSources;
use mintswarm_core::job_log::PgJobLog;
use mintswarm_core::keeper::shape::PgHeadShapes;
use mintswarm_core::migrations::{self, ApplyError, CodeFloors};
use mintswarm_core::mint::MintError;
use mintswarm_core::observe::ObserveService;
use mintswarm_core::pins::github::GitHubPinHost;
use mintswarm_core::pins::{PgPins, PinHost};
use mintswarm_core::plane::{self, DatabaseConfigError, Intervals, Leader, Readiness, StartError};
use mintswarm_core::plane_source;
use mintswarm_core::priority::PgPriority;
use mintswarm_core::probe::github::GitHubProbeHost;
use mintswarm_core::probe::{ProbeReruns, ProbeRun, ProjectProbeHost, probe_loop};
use mintswarm_core::projects::{ProjectRoutes, SharedRepository};
use mintswarm_core::queue::{LockReport, LockWait, PgJobQueue};
use mintswarm_core::registry::PgRegistry;
use mintswarm_core::runner_service::{self, BeeTokens, DevelopmentRunnerService};
use mintswarm_core::state_sync::Served;
use mintswarm_core::state_sync::queue::Sink;
use mintswarm_core::telemetry_sink::PgTelemetrySink;
use mintswarm_core::totals::{
    FLUSH_INTERVAL, PgTotals, Polls, Totals, TotalsObserver, flush_periodically,
};
use mintswarm_core::tracker::github::InstallationTokens;
use mintswarm_core::tracker::sources::{
    RecordSources, RepositoryParents, TokenParents, resolve, token_sources_of,
};
use mintswarm_core::trust_permissions::{InstallationPermissionReader, TrustPermissionCache};
use mintswarm_core::watch::{
    AuthorisationRevoked, EchoLinks as EchoLinksHook, HandOff, Ingest, IngestError,
    InstallationChanges, JOB_LOG_TICK, JobLogFollower, JobLogReport, LocationTrustSource,
    MembershipChanged, Normalised, PgWatchLog, ProjectAdmission, ProjectSenders, Retention,
    SESSION_RECHECK_INTERVAL, Senders, SettingsMarks, TrustReport, TrustSource, WatchLog,
    WatchService, appender, follow_head, prune_periodically, settings_push, trust_loop,
};
use mintswarm_domain::auth::{AcceptancePolicy, SecretRef};
use mintswarm_domain::hosting::{GitHost, Host, MergeReads};
use mintswarm_domain::ids::{GitHubUserId, ProjectId, ProviderId};
use mintswarm_domain::project::{AppRole, ProjectRecord};
use mintswarm_domain::setup::ProjectSetup;
use mintswarm_domain::time::format_rfc3339_utc;
use mintswarm_domain::tracker::Login;
use mintswarm_github::Sources;
use mintswarm_github::observe;
use mintswarm_github::status_page::StatusPageClient;
use mintswarm_github::{
    ClientError, Clock, KeyStoreEnv, RetryPolicy, TokenClient, Tools, UserInstallationReads,
    UserTokenClient, plane_installation_permissions,
};
use mintswarm_proto::auth::v1::auth_service_server::AuthServiceServer;
use mintswarm_proto::control::v1::attention_service_server::AttentionServiceServer;
use mintswarm_proto::control::v1::control_service_server::ControlServiceServer;
use mintswarm_proto::control::v1::intake_service_server::IntakeServiceServer;
use mintswarm_proto::control::v1::observe_service_server::ObserveServiceServer;
use mintswarm_proto::facts::v1::facts_service_server::FactsServiceServer;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{AffinityGraces, AssignSettings, RetrySettings};
use mintswarm_proto::job::v1::JobKind;
use mintswarm_proto::otlp::Origin;
use mintswarm_proto::watch::v1::watch_service_server::WatchServiceServer;
use mintswarm_transcode::{AllowedOrigin, ProxySubject, Transcoder};
use serde::Serialize;
use tokio::net::TcpListener;
use tokio::sync::{Notify, mpsc, oneshot, watch};
use tokio::task::{JoinError, JoinHandle, JoinSet};
use tokio::time::Instant;
use tonic::service::Routes;

use crate::auth_edge::{self, Edge};
use crate::control_api;
use crate::state_sync::{
    DeliveryRelay, GitHubBuilder, LoadSetup, LoadedOnce, PrioritySetup, RELAY_CAPACITY, RelayDrain,
    ResolvedProjectSources, Tables, Tracked, load_projects_after,
};
use crate::webhooks::{
    self, App, Deliveries, Delivery, DeliveryLog, Limits, Receiver, Secret, SecretSource, Secrets,
    Writer,
};

/// How often the host reads the store's head, to see what other instances ingested.
const HEAD_POLL: Duration = Duration::from_secs(1);

/// How often the host tries to open the watch log until its tables exist.
const OPEN_INTERVAL: Duration = Duration::from_secs(1);

/// How long the host gives the API listener to stop once the queue is drained, past the
/// drain deadline when the drain ran up to it.
const LISTENER_STOP: Duration = Duration::from_secs(1);

/// How long [`finish`] waits for the host task past the drain deadline, so the host's reports
/// and the API listener's stop, bounded by [`LISTENER_STOP`], always run.
const STOP_MARGIN: Duration = Duration::from_secs(2);

/// Why `serve` could not run or stopped with an error.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// The development runner's project is not among the projects, or has no code repository
    /// to tell a runner.
    #[error("the development runner's project {} has no code repository", .0.0)]
    RunnerProject(ProjectId),
    /// The database settings do not give a connection.
    #[error(transparent)]
    Database(#[from] DatabaseConfigError),
    /// Two projects of the settings name one repository.
    #[error("the projects of mintswarm.yaml cannot be served: {0}")]
    Projects(SharedRepository),
    /// A project of the settings has a code repository, so the plane needs the keeper App, and
    /// the keeper cannot be built: `apps.keeper` is absent, or the entry its `private_key` names
    /// has no version, cannot be read or does not hold a key that signs an App JWT.
    #[error(
        "a project of mintswarm.yaml has a code repository, so serve needs the keeper App, which \
         cannot be used: {}",
        chain(.0)
    )]
    Keeper(AppKeyError),
    /// A github login provider cannot be served: the sign-in App has no
    /// `apps.sign-in.client_id`, or a GitHub client cannot be built.
    #[error(transparent)]
    GitHubLogin(GitHubLoginError),
    /// The availability loader's GitHub clients, the envoy's user-token installation reads and
    /// the keeper's CODEOWNERS reads, cannot be built.
    #[error("cannot build the availability loader's GitHub clients")]
    Availability(#[source] ClientError),
    /// The webhook secret could not be loaded.
    #[error(transparent)]
    Secret(webhooks::SecretError),
    /// An App's own webhook secret, the entry `apps.<role>.webhook_secret` names, could not be
    /// read.
    #[error(transparent)]
    WebhookSecret(WebhookSecretError),
    /// The SecretStore could not be opened: its key cannot be read, or is not the base64 of 32
    /// bytes.
    #[error("the SecretStore cannot be opened from secret_store.key: {}", chain(.0))]
    SecretStore(OpenError),
    /// The delivery log could not be opened.
    #[error(transparent)]
    DeliveryLog(webhooks::LogError),
    /// The delivery log's writer ended while `serve` ran, or did not drain its queue in time on
    /// a stop; deliveries answered `202` may be missing from the log.
    #[error(transparent)]
    LogWriter(webhooks::ServeError),
    /// The client of GitHub's status page could not be built.
    #[error("cannot build the GitHub status page client")]
    StatusPage(#[source] ClientError),
    /// The plane source repository's reader, which resolves the migrations' code-floor
    /// headers, could not be built.
    #[error("cannot build the plane source repository's reader")]
    SourceRepository(#[source] ClientError),
    /// An address could not be bound.
    #[error(transparent)]
    Listen(webhooks::ServeError),
    /// The plane could not start once it held the leader lock.
    #[error(transparent)]
    Start(#[from] StartError),
    /// The HTTP server stopped with an error.
    #[error("the HTTP server stopped: {reason}")]
    Serve {
        /// Why, in our words.
        reason: &'static str,
        /// The underlying error, when there is one.
        source: Option<io::Error>,
    },
    /// The leader lock's session ended or stopped answering, so another instance may lead.
    #[error("the leader lock was lost; another instance may lead now")]
    LeaderLost,
    /// The watch log was recreated under this instance; a restart reads the new epoch.
    #[error("the watch log store was recreated; restart serve to use it")]
    StoreRecreated,
    /// The API listener or the host task failed.
    #[error("the watch failed: {reason}")]
    Watch {
        /// Why, in our words.
        reason: &'static str,
        /// The underlying error, when there is one.
        source: Option<Box<dyn Error + Send + Sync>>,
    },
}

/// What `serve` gives the watch: where the API listener listens and the origins it allows, the
/// retention, and the receiver's secret, bounds and the plane's own logins.
#[derive(Debug, Clone)]
pub struct ServeSettings {
    /// The API listener's address.
    pub api_listen: SocketAddr,
    /// The origins whose pages may call the API listener, beside its own.
    pub api_origins: Vec<AllowedOrigin>,
    /// The watch log's retention.
    pub retention: Retention,
    /// Where the webhook secret is read from.
    pub secret: SecretSource,
    /// The receiver's bounds.
    pub limits: Limits,
    /// The plane's own logins, classed SELF.
    pub self_logins: Vec<Login>,
    /// The delivery log file each accepted delivery is also appended to, if any.
    pub log: Option<PathBuf>,
    /// Whether a pending migration whose code-floor header does not resolve refuses the start,
    /// `--strict-code-floors`.
    pub strict_code_floors: bool,
}

/// Why a delivery answered `202` was not stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Lost {
    /// The append failed, for this reason.
    Failed(String),
    /// The stop's drain deadline passed first.
    Undrained,
}

/// What `serve` reports on stderr, one JSON line each.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Report {
    /// A delivery answered `202` that was not stored.
    Lost {
        /// When it was received.
        received_at: SystemTime,
        /// The App role of its path.
        app: App,
        /// Its `X-GitHub-Delivery`.
        delivery: Option<String>,
        /// Its `X-GitHub-Event`.
        event: Option<String>,
        /// Why.
        why: Lost,
    },
    /// A delivery answered `202` was dropped, since no project names its repository.
    Dropped {
        /// When it was received.
        received_at: SystemTime,
        /// The App role of its path.
        app: App,
        /// Its `X-GitHub-Delivery`.
        delivery: Option<String>,
        /// Its `X-GitHub-Event`.
        event: Option<String>,
        /// Its repository, as its payload gives it.
        repository: String,
    },
    /// A prune failed, for this reason; the next one is due in ten minutes.
    PruneFailed(String),
    /// A flush of the running totals failed, for this reason; the next tick tries again.
    TotalsFlushFailed(String),
    /// Reading the store's head started failing, for this reason.
    HeadFailing(String),
    /// Reading the store's head works again.
    HeadRecovered,
    /// The App keys' read at start, or the watch log, could not reach the database, for this
    /// reason, and is tried again every second.
    StoreWaiting(String),
    /// A project's trust read failed with a class other than its previous try's.
    TrustFailing {
        /// The project's id.
        project: String,
        /// The error's class.
        class: &'static str,
        /// The error.
        error: String,
    },
    /// A project's trust loaded, naming this many trusted authors.
    TrustLoaded {
        /// The project's id.
        project: String,
        /// How many trusted authors it names.
        authors: usize,
    },
    /// The job queue did not open, for this reason, and is tried again every second.
    QueueWaiting(String),
    /// A locked transaction of the job queue or the work-item DAG waited this long for
    /// `JOB_QUEUE_LOCK_KEY`, and was granted it or not. `serve` reports only a wait of
    /// one second or more, or one that was not granted.
    LockWait {
        /// The time from asking for the lock to its answer.
        waited: Duration,
        /// Whether the lock was granted; false when the wait ran out.
        granted: bool,
    },
    /// The plane executor reported an event.
    Executor {
        /// What happened: `queue_failed`, `listen_failed`, `timed_out`, `revoked`, `overdue`,
        /// `panicked`, `stale`, `failed`, `exhausted` or `graced`. A `queue_failed` of the
        /// expiry tick's database probe or of its lease grace carries the step `probe` or
        /// `grace`.
        event: &'static str,
        /// The executor's step, for `queue_failed` and `timed_out`.
        step: Option<&'static str>,
        /// The job, when the event is about one.
        job: Option<String>,
        /// The error, a failed job's outcome and retry decision, or the count of leases a grace
        /// moved.
        detail: Option<String>,
    },
    /// The assigner loop reported an event.
    Assigner {
        /// What happened: `queue_failed`, `listen_failed`, `assigned` or
        /// `directive_event_failed`.
        event: &'static str,
        /// The error, prefixed with the failed event's delivery key when there is one, or what a
        /// pass changed.
        detail: String,
    },
    /// The job-log follower reported an event.
    JobLogFollower {
        /// What happened: `pass_failed` or `listen_failed`.
        event: &'static str,
        /// The error, with its sources.
        error: String,
    },
    /// The development runner has no bee token client, for this reason, so it refuses every
    /// credential request with `UNAVAILABLE`.
    RunnerTokensUnavailable(String),
    /// The delivery log's writer had not drained its queue when the stop's bound passed.
    LogWriterTimeout,
    /// A project's probe run failed a check.
    ProbeFailure {
        /// The project's id.
        project: String,
        /// The check, such as `missing_ref`.
        check: &'static str,
        /// What the failure names.
        subject: String,
    },
    /// A project's probe run reported a warning.
    ProbeWarning {
        /// The project's id.
        project: String,
        /// The check, such as `unresolved_role`.
        check: &'static str,
        /// What the warning names.
        subject: String,
    },
    /// What one tracker of a project can serve, as its probe run found.
    ProbeServes {
        /// The project's id.
        project: String,
        /// The tracker's key.
        tracker: String,
        /// The roles it can serve, `tracking` before `source`.
        serves: Vec<&'static str>,
        /// Each capability it misses, as `<role>: <capability>`.
        missing: Vec<String>,
    },
    /// A project's probe run ended: passed, or held.
    ProbeVerdict {
        /// The project's id.
        project: String,
        /// Whether the run found no failure.
        passed: bool,
        /// How many failures the run found.
        failures: usize,
        /// How many warnings the run found.
        warnings: usize,
        /// The wait before a timed rerun, for a run whose failures are all transient.
        rerun_in: Option<Duration>,
    },
    /// A project gets no probe, for this reason, and stays held.
    ProbeOff {
        /// The project's id.
        project: String,
        /// Why.
        error: String,
    },
    /// A project's state-sync reported an event.
    StateSync {
        /// The project's id.
        project: String,
        /// What happened: `loaded`, `off` (no evaluator), `skipped_poster_off` (no `apps.bee`,
        /// so the keeper's skipped poster posts nothing), `handle_off` (a tracker other than the
        /// decision tracker has no handle, its key and error in `error`), `hand_off_failed` (a delivery
        /// could not be planned, so the project is marked for a sweep) or `sweep_failed` (a sweep
        /// could not be planned, and is tried again).
        event: &'static str,
        /// Why, for every event but `loaded`.
        error: Option<String>,
    },
    /// A project's accepted-state recompute changed nothing, for this reason, and runs again on
    /// the next push.
    AcceptedFailing {
        /// The project's id.
        project: String,
        /// The ownership read that is unavailable, such as `branch_head`, or `store` when the
        /// store failed or kept changing.
        read: &'static str,
        /// The error.
        error: String,
    },
}

impl Report {
    /// The serve report of the executor's `report`.
    pub fn executor(report: &ExecutorReport<'_>) -> Self {
        let event =
            |event, step, job: Option<&mintswarm_domain::ids::JobId>, detail| Self::Executor {
                event,
                step,
                job: job.map(|job| job.0.clone()),
                detail,
            };
        match report {
            ExecutorReport::QueueFailed { step, error } => event(
                "queue_failed",
                Some(step.as_str()),
                None,
                Some(chain(*error)),
            ),
            ExecutorReport::ListenFailed(error) => {
                event("listen_failed", None, None, Some(chain(*error)))
            }
            ExecutorReport::TimedOut(step) => event("timed_out", Some(step.as_str()), None, None),
            ExecutorReport::Aborted { job, revoked } => event(
                if *revoked { "revoked" } else { "overdue" },
                None,
                Some(job),
                None,
            ),
            ExecutorReport::Panicked(job) => event("panicked", None, Some(job), None),
            ExecutorReport::Stale(job) => event("stale", None, Some(job), None),
            ExecutorReport::Failed {
                job,
                outcome,
                decision,
            } => event(
                "failed",
                None,
                Some(job),
                Some(format!("{outcome}: {decision:?}")),
            ),
            ExecutorReport::Exhausted(job) => event("exhausted", None, Some(job), None),
            ExecutorReport::Graced(moved) => event("graced", None, None, Some(moved.to_string())),
            ExecutorReport::FactsRefused { job, refused } => event(
                "facts_refused",
                None,
                Some(job),
                Some(refused.len().to_string()),
            ),
        }
    }

    /// The serve report of the assigner's `report`.
    pub fn assigner(report: &AssignerReport<'_>) -> Self {
        match report {
            AssignerReport::QueueFailed(error) => Self::Assigner {
                event: "queue_failed",
                detail: chain(*error),
            },
            AssignerReport::ListenFailed(error) => Self::Assigner {
                event: "listen_failed",
                detail: chain(*error),
            },
            AssignerReport::Assigned(assigned) => Self::Assigner {
                event: "assigned",
                detail: format!(
                    "{} assigned, {} moved, {} capacity raised, {} capacity deleted, \
                     {} homes away, {} homes back",
                    assigned
                        .assigned
                        .iter()
                        .filter(|job| job.moved.is_none())
                        .count(),
                    assigned
                        .assigned
                        .iter()
                        .filter(|job| job.moved.is_some())
                        .count(),
                    assigned.capacity_raised.len(),
                    assigned.capacity_deleted.len(),
                    assigned.home_stamped.len(),
                    assigned.home_unstamped.len(),
                ),
            },
            AssignerReport::DirectiveEventFailed { delivery, error } => Self::Assigner {
                event: "directive_event_failed",
                detail: match delivery {
                    Some(delivery) => format!("{delivery}: {error}"),
                    None => (*error).to_owned(),
                },
            },
        }
    }

    /// The serve report of the job-log follower's `report`.
    pub fn job_log_follower(report: &JobLogReport<'_>) -> Self {
        let (event, error) = match report {
            JobLogReport::PassFailed(error) => ("pass_failed", chain(*error)),
            JobLogReport::ListenFailed(error) => ("listen_failed", chain(*error)),
        };
        Self::JobLogFollower { event, error }
    }
}

/// The watch log `receiver` is given, once it is; it never resolves when the sender is gone
/// without one, as the open it stands for would not.
async fn opened(mut receiver: tokio::sync::watch::Receiver<Option<PgWatchLog>>) -> PgWatchLog {
    let log = receiver
        .wait_for(Option::is_some)
        .await
        .ok()
        .and_then(|log| log.clone());
    match log {
        Some(log) => log,
        None => std::future::pending().await,
    }
}

/// A lost delivery's line.
#[derive(Serialize)]
struct LostLine<'a> {
    received_at: String,
    error: &'a str,
    app: App,
    delivery: Option<&'a str>,
    event: Option<&'a str>,
}

/// A dropped delivery's line.
#[derive(Serialize)]
struct DroppedLine<'a> {
    received_at: String,
    dropped: &'static str,
    repository: &'a str,
    app: App,
    delivery: Option<&'a str>,
    event: Option<&'a str>,
}

/// A watch log line.
#[derive(Serialize)]
struct StoreLine<'a> {
    at: String,
    watch_log: &'static str,
    error: Option<&'a str>,
}

/// An executor line.
#[derive(Serialize)]
struct ExecutorLine<'a> {
    at: String,
    executor: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    step: Option<&'static str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    job: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<&'a str>,
}

/// An assigner line.
#[derive(Serialize)]
struct AssignerLine<'a> {
    at: String,
    assigner: &'static str,
    detail: &'a str,
}

/// A job-log follower line.
#[derive(Serialize)]
struct JobLogFollowerLine<'a> {
    at: String,
    job_log_follower: &'static str,
    error: &'a str,
}

/// A running totals line.
#[derive(Serialize)]
struct TotalsLine<'a> {
    at: String,
    totals: &'static str,
    error: &'a str,
}

/// A development runner line.
#[derive(Serialize)]
struct RunnerLine<'a> {
    at: String,
    development_runner: &'static str,
    error: &'a str,
}

/// A delivery log line.
#[derive(Serialize)]
struct DeliveryLogLine {
    at: String,
    delivery_log: &'static str,
}

/// A job queue line.
#[derive(Serialize)]
struct QueueLine<'a> {
    at: String,
    job_queue: &'static str,
    error: &'a str,
}

/// A lock wait line.
#[derive(Serialize)]
struct LockWaitLine {
    at: String,
    job_queue: &'static str,
    wait_ms: u64,
}

/// An accepted-states line: `accepted_states` is `unavailable` or `failed`.
#[derive(Serialize)]
struct AcceptedLine<'a> {
    at: String,
    project: &'a str,
    accepted_states: &'static str,
    read: &'a str,
    error: &'a str,
}

/// A state-sync line.
#[derive(Serialize)]
struct StateSyncLine<'a> {
    at: String,
    project: &'a str,
    state_sync: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
}

/// A probe line: `probe` is `failure`, `warning`, `serves`, `passed`, `held` or `off`.
#[derive(Serialize)]
struct ProbeLine<'a> {
    at: String,
    project: &'a str,
    probe: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    check: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    subject: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tracker: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    serves: Option<&'a [&'static str]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    missing: Option<&'a [String]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    failures: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    warnings: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    rerun_in_s: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
}

impl<'a> ProbeLine<'a> {
    /// The line of `project`'s `probe` event, every other key unset.
    fn of(project: &'a str, probe: &'static str) -> Self {
        Self {
            at: format_rfc3339_utc(SystemTime::now()),
            project,
            probe,
            check: None,
            subject: None,
            tracker: None,
            serves: None,
            missing: None,
            failures: None,
            warnings: None,
            rerun_in_s: None,
            error: None,
        }
    }
}

/// A trust line.
#[derive(Serialize)]
struct TrustLine<'a> {
    at: String,
    project: Option<&'a str>,
    trust: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    class: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    authors: Option<usize>,
}

impl Report {
    /// The report as one compact JSON line, without a newline.
    pub fn line(&self) -> String {
        let store = |watch_log, error| StoreLine {
            at: format_rfc3339_utc(SystemTime::now()),
            watch_log,
            error,
        };
        let line = match self {
            Self::Lost {
                received_at,
                app,
                delivery,
                event,
                why,
            } => serde_json::to_string(&LostLine {
                received_at: format_rfc3339_utc(*received_at),
                error: match why {
                    Lost::Failed(error) => error,
                    Lost::Undrained => "the stop deadline passed before it was stored",
                },
                app: *app,
                delivery: delivery.as_deref(),
                event: event.as_deref(),
            }),
            Self::Dropped {
                received_at,
                app,
                delivery,
                event,
                repository,
            } => serde_json::to_string(&DroppedLine {
                received_at: format_rfc3339_utc(*received_at),
                dropped: "unknown_repository",
                repository,
                app: *app,
                delivery: delivery.as_deref(),
                event: event.as_deref(),
            }),
            Self::PruneFailed(error) => serde_json::to_string(&store("prune_failed", Some(error))),
            Self::TotalsFlushFailed(error) => serde_json::to_string(&TotalsLine {
                at: format_rfc3339_utc(SystemTime::now()),
                totals: "flush_failed",
                error,
            }),
            Self::HeadFailing(error) => serde_json::to_string(&store("head_failing", Some(error))),
            Self::HeadRecovered => serde_json::to_string(&store("head_recovered", None)),
            Self::StoreWaiting(error) => {
                serde_json::to_string(&store("waiting_to_open", Some(error)))
            }
            Self::TrustFailing {
                project,
                class,
                error,
            } => serde_json::to_string(&TrustLine {
                at: format_rfc3339_utc(SystemTime::now()),
                project: Some(project),
                trust: "failing",
                class: Some(class),
                error: Some(error),
                authors: None,
            }),
            Self::TrustLoaded { project, authors } => serde_json::to_string(&TrustLine {
                at: format_rfc3339_utc(SystemTime::now()),
                project: Some(project),
                trust: "loaded",
                class: None,
                error: None,
                authors: Some(*authors),
            }),
            Self::QueueWaiting(error) => serde_json::to_string(&QueueLine {
                at: format_rfc3339_utc(SystemTime::now()),
                job_queue: "waiting_to_open",
                error,
            }),
            Self::LockWait { waited, granted } => serde_json::to_string(&LockWaitLine {
                at: format_rfc3339_utc(SystemTime::now()),
                job_queue: if *granted {
                    "lock_wait"
                } else {
                    "lock_not_granted"
                },
                // Rounded up, as the stores round their lock bounds, so the line never shows
                // less than the measured wait.
                wait_ms: u64::try_from(waited.as_nanos().div_ceil(1_000_000)).unwrap_or(u64::MAX),
            }),
            Self::Executor {
                event,
                step,
                job,
                detail,
            } => serde_json::to_string(&ExecutorLine {
                at: format_rfc3339_utc(SystemTime::now()),
                executor: event,
                step: *step,
                job: job.as_deref(),
                detail: detail.as_deref(),
            }),
            Self::Assigner { event, detail } => serde_json::to_string(&AssignerLine {
                at: format_rfc3339_utc(SystemTime::now()),
                assigner: event,
                detail,
            }),
            Self::JobLogFollower { event, error } => serde_json::to_string(&JobLogFollowerLine {
                at: format_rfc3339_utc(SystemTime::now()),
                job_log_follower: event,
                error,
            }),
            Self::RunnerTokensUnavailable(error) => serde_json::to_string(&RunnerLine {
                at: format_rfc3339_utc(SystemTime::now()),
                development_runner: "tokens_unavailable",
                error,
            }),
            Self::LogWriterTimeout => serde_json::to_string(&DeliveryLogLine {
                at: format_rfc3339_utc(SystemTime::now()),
                delivery_log: "writer_timeout",
            }),
            Self::ProbeFailure {
                project,
                check,
                subject,
            } => serde_json::to_string(&ProbeLine {
                check: Some(check),
                subject: Some(subject),
                ..ProbeLine::of(project, "failure")
            }),
            Self::ProbeWarning {
                project,
                check,
                subject,
            } => serde_json::to_string(&ProbeLine {
                check: Some(check),
                subject: Some(subject),
                ..ProbeLine::of(project, "warning")
            }),
            Self::ProbeServes {
                project,
                tracker,
                serves,
                missing,
            } => serde_json::to_string(&ProbeLine {
                tracker: Some(tracker),
                serves: Some(serves),
                missing: Some(missing),
                ..ProbeLine::of(project, "serves")
            }),
            Self::ProbeVerdict {
                project,
                passed,
                failures,
                warnings,
                rerun_in,
            } => serde_json::to_string(&ProbeLine {
                failures: Some(*failures),
                warnings: Some(*warnings),
                rerun_in_s: rerun_in.map(|wait| wait.as_secs()),
                ..ProbeLine::of(project, if *passed { "passed" } else { "held" })
            }),
            Self::ProbeOff { project, error } => serde_json::to_string(&ProbeLine {
                error: Some(error),
                ..ProbeLine::of(project, "off")
            }),
            Self::StateSync {
                project,
                event,
                error,
            } => serde_json::to_string(&StateSyncLine {
                at: format_rfc3339_utc(SystemTime::now()),
                project,
                state_sync: event,
                error: error.as_deref(),
            }),
            Self::AcceptedFailing {
                project,
                read,
                error,
            } => serde_json::to_string(&AcceptedLine {
                at: format_rfc3339_utc(SystemTime::now()),
                project,
                accepted_states: if *read == "store" {
                    "failed"
                } else {
                    "unavailable"
                },
                read,
                error,
            }),
        };
        line.expect("a struct of strings always serialises")
    }
}

/// Writes `report` to stderr.
fn write_report(report: &Report) {
    eprintln!("{}", report.line());
}

/// The shortest granted lock wait that gets a line: a tenth of the queue's default lock wait.
const LOCK_WAIT_REPORTED: Duration = Duration::from_secs(1);

/// Whether `wait` gets a line: the lock was not granted, or was after [`LOCK_WAIT_REPORTED`] or
/// longer. An ordinary wait gets none, so the plane's transactions never fill its log.
fn is_reported(wait: LockWait) -> bool {
    !wait.granted || wait.waited >= LOCK_WAIT_REPORTED
}

/// A lock report that hands each wait [`is_reported`] accepts to a writer task, and that task,
/// which writes one [`Report::LockWait`] line per wait it is handed; the report drops every other
/// wait. It only sends on an unbounded channel, which never blocks, since it runs under the lock;
/// a wait sent after the writer ended is dropped.
fn lock_wait_writer() -> (LockReport, JoinSet<()>) {
    let (waits, mut received) = mpsc::unbounded_channel::<LockWait>();
    let mut writer = JoinSet::new();
    writer.spawn(async move {
        while let Some(wait) = received.recv().await {
            write_report(&Report::LockWait {
                waited: wait.waited,
                granted: wait.granted,
            });
        }
    });
    let report = LockReport::new(move |wait| {
        if is_reported(wait) {
            // The writer ended: the plane is stopping, and the line is dropped.
            let _ = waits.send(wait);
        }
    });
    (report, writer)
}

/// `error` and its sources, joined by `: `.
pub(crate) fn chain(error: &dyn Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(next) = source {
        text.push_str(": ");
        text.push_str(&next.to_string());
        source = next.source();
    }
    text
}

/// The report of `delivery`, lost for `why`.
fn lost(delivery: &Delivery, why: Lost) -> Report {
    Report::Lost {
        received_at: delivery.received_at,
        app: delivery.app,
        delivery: delivery.delivery.clone(),
        event: delivery.event.clone(),
        why,
    }
}

/// The health routes: `GET /healthz` answers `200` while the process runs, and `GET /readyz`
/// answers `200` when `readiness` is ready, and `503` otherwise, with a body naming the failing
/// checks. Other routes may be merged into it.
pub fn router(readiness: watch::Receiver<Readiness>) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .route("/readyz", get(readyz))
        .with_state(readiness)
}

/// What `serve` serves on its listen address: the health routes of [`router`] and the webhook
/// receiver's routes.
pub fn routes(readiness: watch::Receiver<Readiness>, receiver: Receiver) -> Router {
    router(readiness).merge(webhooks::router(receiver))
}

async fn healthz() -> &'static str {
    "ok\n"
}

async fn readyz(State(readiness): State<watch::Receiver<Readiness>>) -> (StatusCode, String) {
    let state = *readiness.borrow();
    if state.is_ready() {
        (StatusCode::OK, "ready\n".to_owned())
    } else {
        (
            StatusCode::SERVICE_UNAVAILABLE,
            format!("not ready: {}\n", state.failing().join(", ")),
        )
    }
}

/// The address of the development `RunnerService`: `development_runner.listen` when the
/// setting is present, `None` when it is absent and no `RunnerService` is served. [`run`] decides
/// here alone whether to serve it.
pub fn development_listen(config: &PlaneConfig) -> Option<SocketAddr> {
    config
        .development_runner
        .as_ref()
        .map(|runner| runner.listen)
}

/// The development runner's project, or `None` when the setting is absent.
fn development_project(config: &PlaneConfig) -> Option<Result<&ProjectRecord, ServeError>> {
    let runner = config.development_runner.as_ref()?;
    Some(
        config
            .projects
            .iter()
            .find(|project| project.id() == &runner.project_id)
            .filter(|project| !project.repositories().is_empty())
            .ok_or_else(|| ServeError::RunnerProject(runner.project_id.clone())),
    )
}

/// Refuses a development runner setting whose project is not among the projects or has no code
/// repository. An absent setting passes.
pub fn check_development_runner(config: &PlaneConfig) -> Result<(), ServeError> {
    development_project(config).transpose()?;
    Ok(())
}

/// How long [`run`] gives the development `RunnerService` to stop once its stop signal fires,
/// after the rest of the plane has stopped; it is aborted then.
const RUNNER_STOP: Duration = Duration::from_secs(2);

/// The development `RunnerService`'s task and its stop signal. [`DevelopmentTask::stop`] ends it
/// in time; dropping it without that aborts the task.
struct DevelopmentTask {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl DevelopmentTask {
    /// Fires the stop signal, which ends every open `Connect` stream with `UNAVAILABLE` and
    /// stops the server once its connections close, and waits for that within [`RUNNER_STOP`],
    /// aborting whatever still runs then.
    async fn stop(mut self) {
        self.stop.send_replace(true);
        if tokio::time::timeout(RUNNER_STOP, &mut self.task)
            .await
            .is_err()
        {
            self.task.abort();
        }
    }
}

impl Drop for DevelopmentTask {
    fn drop(&mut self) {
        self.stop.send_replace(true);
        self.task.abort();
    }
}

/// How long [`run`] gives the running totals' task to make its stop flush once its stop signal
/// fires, after the development `RunnerService` has stopped; it is aborted then.
const TOTALS_STOP: Duration = Duration::from_secs(5);

/// The running totals' flush task and its stop signal. [`TotalsTask::stop`] ends it with its stop
/// flush in time; dropping it without that aborts the task.
struct TotalsTask {
    stop: watch::Sender<bool>,
    task: JoinHandle<()>,
}

impl TotalsTask {
    /// Fires the stop signal, which makes the task's stop flush, and waits for that within
    /// [`TOTALS_STOP`], aborting the task if it still runs then.
    async fn stop(mut self) {
        self.stop.send_replace(true);
        if tokio::time::timeout(TOTALS_STOP, &mut self.task)
            .await
            .is_err()
        {
            self.task.abort();
        }
    }
}

impl Drop for TotalsTask {
    fn drop(&mut self) {
        self.stop.send_replace(true);
        self.task.abort();
    }
}

/// Flushes `totals` on the queue `open_queue` opens, with [`flush_periodically`] every
/// [`FLUSH_INTERVAL`] and once on stop, each failed flush reported as
/// [`Report::TotalsFlushFailed`]. A stop before the queue opens ends the task with no flush.
fn spawn_totals(
    totals: Arc<Totals>,
    open_queue: impl Future<Output = PgJobQueue> + Send + 'static,
) -> TotalsTask {
    let (stop, stop_rx) = watch::channel(false);
    let task = tokio::spawn(async move {
        let mut stopped = stop_rx.clone();
        let queue = tokio::select! {
            queue = open_queue => queue,
            _ = stopped.wait_for(|stopped| *stopped) => return,
        };
        flush_periodically(
            PgTotals::new(queue.pool().clone()),
            totals,
            FLUSH_INTERVAL,
            stop_rx,
            |error| write_report(&Report::TotalsFlushFailed(chain(&error))),
        )
        .await;
    });
    TotalsTask { stop, task }
}

/// What the host hands its ingest beyond the deliveries: the relay, whose hand-off gets each
/// stored delivery of a project and which marks every loaded project for a sweep on a lost one,
/// the installation hook, awaited for each stored delivery of an installation's permission
/// or repository change (R14), where `serve` drops the envoy's cached grants, and the revocation
/// hook, awaited for each stored `github_app_authorization` `revoked` delivery to the envoy's
/// path, where `serve` revokes the sender's GitHub link, and the membership hook, awaited for
/// each stored membership or collaborator delivery to the envoy's path, where `serve` ends the
/// sessions of a removal and drops RepoRole entries, and the settings-push hook, given each stored
/// `push` delivery of a project, where `serve` marks the project's trust loop for a re-read when
/// the push moved its settings location ([`settings_pushes`]), and the echo linking hook,
/// awaited for each routed delivery before its append, where `serve` links the delivery to the
/// user action record of the write it echoes ([`EchoLinks::hook`]).
#[derive(Default)]
pub struct IngestHooks {
    /// The delivery relay.
    pub relay: Option<DeliveryRelay>,
    /// The installation hook.
    pub installation_changes: Option<InstallationChanges>,
    /// The revocation hook.
    pub authorisation_revoked: Option<AuthorisationRevoked>,
    /// The membership hook.
    pub membership_changes: Option<MembershipChanged>,
    /// The settings-push hook.
    pub settings_pushes: Option<HandOff>,
    /// The echo linking hook.
    pub echo_links: Option<EchoLinksHook>,
}

/// The host task over a store still opening: it races `open` against the queue's close. When
/// the store opens first it runs [`host`] with `hooks`; when the queue closes first it reports
/// every queued delivery as undrained, marking every loaded project on the relay for a sweep, and
/// ends, since nothing waits on a store.
pub async fn host_when_open<S: WatchLog + 'static>(
    open: impl Future<Output = S>,
    senders: ProjectSenders,
    mut deliveries: Deliveries,
    api: ApiListener,
    retention: Retention,
    hooks: IngestHooks,
    report: impl Fn(&Report) + Send + Sync + 'static,
) -> Result<(), ServeError> {
    let store = tokio::select! {
        store = open => store,
        _ = deliveries.closing() => {
            let report = marking(report, hooks.relay);
            while let Some(delivery) = deliveries.recv().await {
                report(&lost(&delivery, Lost::Undrained));
            }
            return Ok(());
        }
    };
    host_hooked(
        Arc::new(store),
        senders,
        deliveries,
        api,
        retention,
        hooks,
        report,
    )
    .await
}

/// `report`, which also marks every loaded project on `relay` for a sweep when it reports a
/// lost delivery.
fn marking(
    report: impl Fn(&Report) + Send + Sync + 'static,
    relay: Option<DeliveryRelay>,
) -> impl Fn(&Report) + Send + Sync + 'static {
    move |line: &Report| {
        if let (Some(relay), Report::Lost { .. }) = (&relay, line) {
            relay.mark_loaded();
        }
        report(line);
    }
}

/// Runs the watch over `store`: ingest of `deliveries` until the queue is closed and drained,
/// pruning to `retention`, the head follower, and the API listener `api` ([`serve_api`]).
///
/// With `relay`, each delivery stored or found a duplicate for a project goes to the relay's
/// hand-off, and each delivery reported lost marks every loaded project for a sweep.
///
/// Each delivery not stored is reported, and once the drain deadline has passed every one left
/// is reported as undrained. It then stops the follower and the pruning, which ends the open
/// `Subscribe` streams with UNAVAILABLE, and gives the API listener [`LISTENER_STOP`] past
/// the deadline, or past the drain when that ended later, to stop; whatever it still serves
/// then is aborted. It fails with [`ServeError::StoreRecreated`] when the store was recreated,
/// and with [`ServeError::Watch`] when the API listener ends or cannot be served; either way it
/// first closes the queue and reports every delivery left as undrained.
pub async fn host<S: WatchLog + 'static>(
    store: Arc<S>,
    senders: ProjectSenders,
    deliveries: Deliveries,
    api: ApiListener,
    retention: Retention,
    relay: Option<DeliveryRelay>,
    report: impl Fn(&Report) + Send + Sync + 'static,
) -> Result<(), ServeError> {
    let hooks = IngestHooks {
        relay,
        installation_changes: None,
        authorisation_revoked: None,
        membership_changes: None,
        settings_pushes: None,
        echo_links: None,
    };
    host_hooked(store, senders, deliveries, api, retention, hooks, report).await
}

/// [`host`] with `hooks`: the relay, the installation, revocation, membership and echo linking
/// hooks its ingest awaits, and the settings-push hook.
async fn host_hooked<S: WatchLog + 'static>(
    store: Arc<S>,
    senders: ProjectSenders,
    mut deliveries: Deliveries,
    api: ApiListener,
    retention: Retention,
    hooks: IngestHooks,
    report: impl Fn(&Report) + Send + Sync + 'static,
) -> Result<(), ServeError> {
    let IngestHooks {
        relay,
        installation_changes,
        authorisation_revoked,
        membership_changes,
        settings_pushes,
        echo_links,
    } = hooks;
    let hand_off = relay.as_ref().map(DeliveryRelay::hand_off);
    let report = Arc::new(marking(report, relay));
    let (head, watched) = watch::channel(None);
    let head = Arc::new(head);
    let service = WatchService::new(Arc::clone(&store), retention.clone(), watched);
    let (api_stop, api_stopped) = oneshot::channel::<()>();
    let mut served = tokio::spawn(serve_api(api, service, async {
        let _ = api_stopped.await;
    }));
    let pruning = tokio::spawn(prune_periodically(Arc::clone(&store), retention, {
        let report = Arc::clone(&report);
        move |error: &S::Error| report(&Report::PruneFailed(chain(error)))
    }));
    let mut following = tokio::spawn(follow_head(
        Arc::clone(&store),
        Arc::clone(&head),
        HEAD_POLL,
        {
            let report = Arc::clone(&report);
            move |error: Option<&S::Error>| {
                report(&match error {
                    Some(error) => Report::HeadFailing(chain(error)),
                    None => Report::HeadRecovered,
                });
            }
        },
    ));
    let mut ingest = Ingest::new(store, head, senders).with_stop(deliveries.stop_mark());
    if let Some(hand_off) = hand_off {
        ingest = ingest.with_hand_off(hand_off);
    }
    if let Some(hook) = installation_changes {
        ingest = ingest.with_installation_changes(hook);
    }
    if let Some(hook) = authorisation_revoked {
        ingest = ingest.with_authorisation_revoked(hook);
    }
    if let Some(hook) = membership_changes {
        ingest = ingest.with_membership_changes(hook);
    }
    if let Some(hook) = settings_pushes {
        ingest = ingest.with_settings_pushes(hook);
    }
    if let Some(hook) = echo_links {
        ingest = ingest.with_echo_links(hook);
    }
    let result = drain(
        &ingest,
        &mut deliveries,
        &mut following,
        &mut served,
        &*report,
    )
    .await;
    if result.is_err() {
        deliveries.close_queue();
        while let Some(delivery) = deliveries.recv().await {
            report(&lost(&delivery, Lost::Undrained));
        }
    }
    // The head's senders go with the ingest and the follower, which ends idle streams.
    drop(ingest);
    pruning.abort();
    if !following.is_finished() {
        following.abort();
        let _ = (&mut following).await;
    }
    let _ = api_stop.send(());
    if !served.is_finished() {
        let deadline = deliveries.deadline().unwrap_or_else(Instant::now);
        let bound = deadline.max(Instant::now()) + LISTENER_STOP;
        if tokio::time::timeout_at(bound, &mut served).await.is_err() {
            served.abort();
        }
    }
    result
}

/// The Control API's reads over the plane's Postgres stores, as the API listener serves them.
pub type PgObserve = ObserveService<PgItemDag, PgJobQueue>;

/// The `ObserveService` over `queue`'s pool: the work-item DAG's reads and the queue's, with
/// job readiness judged under the executor's default retry settings, components from
/// `admission`, URLs on `git` and a runner live within the window the assigner is given, the
/// default timings' lease.
pub fn observe_service(queue: PgJobQueue, admission: ProjectAdmission, git: GitHost) -> PgObserve {
    ObserveService::new(
        queue.item_dag(),
        queue,
        RetrySettings::default(),
        admission,
        git,
    )
    .with_liveness(Timings::default().lease)
}

/// The Control API's services, the `mintswarm.auth.v1.AuthService` and the fact feed's
/// `mintswarm.facts.v1.FactsService` the API listener serves beside the watch.
#[derive(Debug, Clone)]
pub struct ApiServices {
    /// The reads.
    pub observe: PgObserve,
    /// The directive writes.
    pub control: ControlService,
    /// The ticket drafts, the ticket search and the ticket submits, filed through the keeper's
    /// filers.
    pub intake: IntakeService,
    /// The login providers, the login RPCs and the session RPCs, each guarded RPC behind the
    /// session check.
    pub auth: AuthServiceImpl,
    /// The attention reads over the open interaction jobs.
    pub attention: AttentionService,
    /// The fact feed over the facts table, and its totals snapshot over the totals table and the
    /// telemetry sink.
    pub facts: FactsServiceImpl,
}

/// Why `serve` cannot serve its github login providers.
#[derive(Debug, thiserror::Error)]
pub enum GitHubLoginError {
    /// A provider is of kind github, and the sign-in App has no client id to start its device
    /// flow with.
    #[error(
        "a github login provider needs apps.sign-in.client_id, the sign-in App's client id, which \
         mintswarm.yaml does not set"
    )]
    NoClientId,
    /// The user-token client or the role reads cannot be built.
    #[error("cannot build the github login provider's GitHub clients")]
    Client(#[source] ClientError),
}

/// What the github login providers read GitHub with, built before anything binds: the
/// sign-in App's user-token client and the RepoRole cache's reader with its served
/// repositories. [`GitHubLoginSetup::on`] puts the cache on the API listener's pool.
#[derive(Clone)]
pub struct GitHubLoginSetup {
    users: Arc<UserTokenClient>,
    reader: Arc<dyn RoleReader>,
    served: Vec<String>,
}

impl std::fmt::Debug for GitHubLoginSetup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHubLoginSetup")
            .field("users", &self.users)
            .field("served", &self.served)
            .finish_non_exhaustive()
    }
}

impl GitHubLoginSetup {
    /// The sign-in App's user-token client.
    pub fn users(&self) -> &UserTokenClient {
        &self.users
    }

    /// The served repositories the role rule reads, in ASCII lower case; none without the
    /// keeper.
    pub fn served(&self) -> &[String] {
        &self.served
    }

    /// The github login over `queue`'s pool, on the system clock.
    pub fn on(self, queue: &PgJobQueue) -> GitHubLogin {
        GitHubLogin::new(
            self.users,
            self.reader,
            self.served,
            queue.pool().clone(),
            system_clock(),
        )
    }
}

/// The role reader of a plane without the keeper: it serves no repository, so the role rule
/// admits no one.
struct NoRoles;

impl RoleReader for NoRoles {
    fn read_role<'a>(
        &'a self,
        _repository: &'a str,
        _login: &'a Login,
        _user: &'a GitHubUserId,
    ) -> RoleRead<'a> {
        Box::pin(async { Err(RoleReadError::NotServed) })
    }
}

/// The proxy providers of `providers`, by id, with the header and the trusted proxy addresses
/// each reads: what the edge and the API listener pass on from a trusted proxy.
#[must_use]
pub fn proxy_providers(
    providers: &BTreeMap<ProviderId, ProviderSettings>,
) -> Vec<(ProviderId, ProxySettings)> {
    providers
        .iter()
        .filter_map(|(id, provider)| match &provider.kind {
            ProviderKind::Proxy(settings) => Some((id.clone(), settings.clone())),
            _ => None,
        })
        .collect()
}

/// The sign-in App's `client_id` the github login providers of `config` start their device flow
/// with, or `None` when no provider is of kind github. `serve` checks it before anything
/// connects, and [`github_login`] again.
///
/// # Errors
///
/// [`ServeError::GitHubLogin`] with [`GitHubLoginError::NoClientId`] when a provider is of kind
/// github and the settings give no `apps.sign-in.client_id`.
pub fn check_github_login(config: &PlaneConfig) -> Result<Option<&str>, ServeError> {
    let serves_github = config
        .providers
        .values()
        .any(|provider| matches!(provider.kind, ProviderKind::GitHub(_)));
    if !serves_github {
        return Ok(None);
    }
    config
        .apps
        .get(&AppRole::SignIn)
        .and_then(|app| app.client_id.as_deref())
        .map(Some)
        .ok_or(ServeError::GitHubLogin(GitHubLoginError::NoClientId))
}

/// What the github login providers of `config` read GitHub with, or `None` when no provider is
/// of kind github: a [`UserTokenClient`] of `apps.sign-in.client_id` on `config.github.web` and
/// `config.github.api`, and a [`KeeperRoleReader`] over `keeper_tokens`, the keeper's limited
/// token client, for every project's code repositories. Without the keeper it serves no
/// repository, so the role rule admits no one. It sends no request.
///
/// # Errors
///
/// [`ServeError::GitHubLogin`] when a provider is of kind github and the sign-in App has no
/// `client_id`, or a client cannot be built.
pub fn github_login(
    config: &PlaneConfig,
    keeper_tokens: Option<&Arc<TokenClient>>,
) -> Result<Option<GitHubLoginSetup>, ServeError> {
    let Some(client_id) = check_github_login(config)? else {
        return Ok(None);
    };
    let failed = |error| ServeError::GitHubLogin(GitHubLoginError::Client(error));
    let users =
        UserTokenClient::new(&config.github.web, &config.github.api, client_id).map_err(failed)?;
    let (reader, served): (Arc<dyn RoleReader>, Vec<String>) = match keeper_tokens {
        Some(tokens) => {
            let repositories = config.projects.iter().flat_map(code_repositories);
            let reader =
                KeeperRoleReader::new(&config.github.api, Arc::clone(tokens), repositories)
                    .map_err(failed)?;
            let served = reader.served();
            (Arc::new(reader), served)
        }
        None => (Arc::new(NoRoles), Vec::new()),
    };
    Ok(Some(GitHubLoginSetup {
        users: Arc::new(users),
        reader,
        served,
    }))
}

/// The start-up warning web sign-in gives on `config`'s public origin:
/// [`InstallationSettings::insecure_origin_warning`](mintswarm_config::InstallationSettings::insecure_origin_warning)
/// when `providers` holds a github, an oidc or a proxy entry, through which browsers sign in,
/// and `None` otherwise.
#[must_use]
pub fn web_sign_in_warning(config: &PlaneConfig) -> Option<String> {
    let signs_in = config.providers.values().any(|provider| {
        matches!(
            provider.kind,
            ProviderKind::GitHub(_) | ProviderKind::Oidc(_) | ProviderKind::Proxy(_)
        )
    });
    if signs_in {
        config.installation.insecure_origin_warning()
    } else {
        None
    }
}

/// What the oidc login providers of `config` reach their issuers with, or `None` when no
/// provider is of kind oidc: one issuer client, and the client secret of each provider whose
/// `client_secret` names an entry that `store` holds, read on `queue`'s pool. A provider whose
/// entry is missing, empty, not UTF-8 or unreadable is left without one, so it is not served,
/// with one warning line naming `providers.<id>.client_secret`; a provider with no
/// `client_secret` is a public client. When the issuer client cannot be built, one warning line
/// says so and no oidc provider is served. It sends no request to an issuer.
pub async fn oidc_login(
    config: &PlaneConfig,
    store: &PgSecretStore,
    queue: &PgJobQueue,
) -> Option<OidcLogin> {
    let oidc: Vec<_> = config
        .providers
        .iter()
        .filter_map(|(id, provider)| match &provider.kind {
            ProviderKind::Oidc(settings) => Some((id, settings)),
            _ => None,
        })
        .collect();
    if oidc.is_empty() {
        return None;
    }
    let http = match IssuerHttp::new() {
        Ok(http) => http,
        Err(error) => {
            tracing::warn!(
                "the oidc issuer client cannot be built, so no oidc provider is served: {}",
                chain(&error)
            );
            return None;
        }
    };
    let mut login = OidcLogin::new(http);
    for (id, settings) in oidc {
        let Some(secret) = &settings.client_secret else {
            continue;
        };
        match read_client_secret(store, queue.pool(), secret).await {
            Ok(value) => login = login.with_secret(id.clone(), value),
            Err(SecretUnusable::Unreadable(error)) => {
                tracing::warn!(
                    "providers.{id}.client_secret cannot be read, so provider {id} is not served: {error}",
                    id = id.0
                );
            }
            Err(why) => {
                tracing::warn!(
                    "providers.{id}.client_secret cannot be used, so provider {id} is not served: {why}",
                    id = id.0
                );
            }
        }
    }
    Some(login)
}

/// The Control API's services over `queue`'s pool: [`observe_service`]; the `ControlService`
/// over the same queue, failing released jobs under the executor's default retry settings,
/// granting and renewing a console session's leases for [`control::session_lease`], and naming
/// URLs on `git`; and the `IntakeService` over the same queue, checking ticket drafts against
/// the settings of `admission`, searching the tickets of the work-item DAG, with URLs on `git`,
/// and filing submitted tickets through `filers`; and the `mintswarm.auth.v1.AuthService` over
/// the same queue's pool, serving the token login providers of `providers`, and its github ones
/// when `github` is given; and the fact feed's `FactsService` over the facts table, the totals
/// table and the telemetry sink, all on the same pool.
pub fn api_services(
    queue: PgJobQueue,
    admission: ProjectAdmission,
    git: GitHost,
    filers: KeeperFilers,
    providers: &BTreeMap<ProviderId, ProviderSettings>,
    github: Option<GitHubLogin>,
) -> ApiServices {
    ApiServices {
        auth: AuthServiceImpl::serving(queue.pool().clone(), providers, github, system_clock()),
        facts: FactsServiceImpl::new(
            PgFacts::new(queue.pool().clone()),
            PgTotals::new(queue.pool().clone()),
            Arc::new(PgTelemetrySink::new(queue.clone())),
        ),
        observe: observe_service(queue.clone(), admission.clone(), git.clone()),
        attention: AttentionService::new(queue.clone(), admission.clone()),
        intake: IntakeService::new(queue.clone(), admission, git.clone(), filers),
        control: ControlService::new(
            queue,
            RetrySettings::default(),
            control::session_lease(),
            git,
        ),
    }
}

/// What the availability of the Control API's item and pull reads is loaded from, built before
/// anything connects: the `act_as_user` switch, the envoy's App id `apps.sign-in.id`, the
/// user-token installation reads on `config.github.api`, each project's CODEOWNERS reads
/// through the keeper, at its first code repository, and the accepted states: each project's
/// placement, the wake of its accepted-state loop, and, with the keeper, the ownership reads of
/// its default repository and its settings location's repository, under
/// `installation.ownership`'s policy. [`AvailabilitySetup::on`] puts it on the API listener's
/// pool and `AuthService`, and starts the accepted-state loops, and
/// [`AvailabilitySetup::accepted_states`] gives `GetAcceptedState` and `AcceptOwners` the same
/// readers, with their branch rules and file reads.
pub struct AvailabilitySetup {
    act_as_user: bool,
    envoy: Option<u64>,
    reads: Arc<UserInstallationReads>,
    codeowners: BTreeMap<ProjectId, Arc<dyn CodeOwnersAt>>,
    git: GitHost,
    placements: Arc<BTreeMap<ProjectId, Placement>>,
    names: DefaultNames,
    marks: AcceptedMarks,
    wakes: BTreeMap<ProjectId, Arc<Notify>>,
    ownership: BTreeMap<ProjectId, PlacementReads>,
    /// Each project's reads for the accepted-state RPCs, over the same readers as `ownership`.
    accepted_reads: BTreeMap<ProjectId, AcceptedReads>,
    policy: Option<AcceptancePolicy>,
}

impl std::fmt::Debug for AvailabilitySetup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AvailabilitySetup")
            .field("act_as_user", &self.act_as_user)
            .field("envoy", &self.envoy)
            .field("codeowners", &self.codeowners.keys().collect::<Vec<_>>())
            .field("ownership", &self.ownership.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl AvailabilitySetup {
    /// The setup of `config`, its CODEOWNERS and ownership reads minting with `keeper_tokens`,
    /// none without the keeper. The ownership reads reach only each project's own repositories:
    /// its first code repository and its settings location's repository, one reader per
    /// distinct repository. It sends no request.
    ///
    /// # Errors
    ///
    /// [`ServeError::Availability`] when a client cannot be built.
    pub fn of(
        config: &PlaneConfig,
        keeper_tokens: Option<&Arc<TokenClient>>,
    ) -> Result<Self, ServeError> {
        let reads =
            UserInstallationReads::new(&config.github.api).map_err(ServeError::Availability)?;
        let mut codeowners: BTreeMap<ProjectId, Arc<dyn CodeOwnersAt>> = BTreeMap::new();
        let mut placements = BTreeMap::new();
        let marks = AcceptedMarks::default();
        let mut wakes = BTreeMap::new();
        let mut ownership = BTreeMap::new();
        let mut accepted_reads = BTreeMap::new();
        let mut readers: BTreeMap<String, Arc<KeeperOwnershipReads>> = BTreeMap::new();
        for project in &config.projects {
            let Some(repository) = code_repositories(project).into_iter().next() else {
                continue;
            };
            let Some(placement) = Placement::of(project) else {
                continue;
            };
            wakes.insert(project.id().clone(), marks.register(project.id()));
            if let Some(tokens) = keeper_tokens {
                let reader =
                    KeeperCodeOwners::new(&config.github.api, Arc::clone(tokens), &repository)
                        .map_err(ServeError::Availability)?;
                codeowners.insert(project.id().clone(), Arc::new(reader));
                let mut reader_of = |repository: &str| -> Result<_, ServeError> {
                    let key = repository.to_ascii_lowercase();
                    if let Some(reader) = readers.get(&key) {
                        return Ok(Arc::clone(reader));
                    }
                    let reader = Arc::new(
                        KeeperOwnershipReads::new(
                            &config.github.api,
                            Arc::clone(tokens),
                            repository,
                        )
                        .map_err(ServeError::Availability)?,
                    );
                    readers.insert(key, Arc::clone(&reader));
                    Ok(reader)
                };
                let default = reader_of(&placement.repository)?;
                let settings = reader_of(&placement.settings.repository)?;
                let reads = PlacementReads {
                    default: default.clone(),
                    settings: settings.clone(),
                };
                accepted_reads.insert(
                    project.id().clone(),
                    AcceptedReads {
                        ownership: reads.clone(),
                        rules: PlacementRules {
                            default: default.clone(),
                            settings: settings.clone(),
                        },
                        files: PlacementFiles { default, settings },
                    },
                );
                ownership.insert(project.id().clone(), reads);
            }
            placements.insert(project.id().clone(), placement);
        }
        Ok(Self {
            act_as_user: config.act_as_user,
            envoy: config.apps.get(&AppRole::SignIn).map(|app| app.id),
            reads: Arc::new(reads),
            codeowners,
            git: config.github.git.clone(),
            placements: Arc::new(placements),
            names: DefaultNames::default(),
            marks,
            wakes,
            ownership,
            accepted_reads,
            policy: config
                .installation
                .ownership
                .map(|ownership| ownership.policy),
        })
    }

    /// `GetAcceptedState` and `AcceptOwners` over `pool`, from `config`, on the default branch
    /// names the accepted-state loops keep, with each project's reads; without the keeper there
    /// are none, so every project's reads fail as unavailable.
    pub fn accepted_states(&self, pool: Pool, config: &PlaneConfig) -> AcceptedStates {
        AcceptedStates::new(
            pool,
            config,
            self.names.clone(),
            self.accepted_reads.clone(),
        )
    }

    /// The ingest hook that wakes a project's accepted-state loop on a push to its default branch
    /// or its settings ref.
    pub fn accepted_pushes(&self) -> HandOff {
        accepted_pushes(
            &self.marks,
            Arc::clone(&self.placements),
            self.names.clone(),
        )
    }

    /// The ingest hook that drops an installation's cached grants, on a pool of its own over
    /// `database` that connects when the hook first runs, awaited with no spawned task; `None`
    /// without `apps.sign-in`, whose grants are never cached.
    ///
    /// # Errors
    ///
    /// [`ServeError::Start`] when the pool settings are not valid.
    pub fn installation_changes(
        &self,
        database: &plane::Config,
    ) -> Result<Option<InstallationChanges>, ServeError> {
        if self.envoy.is_none() {
            return Ok(None);
        }
        let pool = plane::open_pool(database)?;
        let hook: InstallationChanges = Arc::new(move |installation| {
            let pool = pool.clone();
            Box::pin(async move {
                grants::drop_installation(&pool, installation)
                    .await
                    .map_err(|error| chain(&error))
            })
        });
        Ok(Some(hook))
    }

    /// The loader on `queue`'s pool and `auth`, with `auth`'s admin window length: the envoy's
    /// grants cache when `apps.sign-in` is set, the store-backed accepted states, and the admin
    /// window's confirm hook. It starts one accepted-state loop per project with ownership
    /// reads, on the same pool, which writes one [`Report::AcceptedFailing`] line per run that
    /// changed nothing for an unavailable read or a failed store, and runs until the process
    /// ends.
    ///
    /// It also starts the reader of `config`'s installation document's login providers
    /// ([`SettingsProviders`]), filling `auth`'s served set, with its oidc client secrets read
    /// from `secret_store`, woken after every run of the config repository's project's loop.
    /// Without a config repository, or without its project's reads, as without the keeper, one
    /// line says that only the server config's providers are served.
    pub fn on(
        self,
        queue: &PgJobQueue,
        auth: &AuthServiceImpl,
        config: &PlaneConfig,
        secret_store: &PgSecretStore,
    ) -> Availability {
        let pool = queue.pool().clone();
        let accepted = Arc::new(StoredAcceptedStates::new(
            pool.clone(),
            Arc::clone(&self.placements),
            self.names.clone(),
            self.ownership.clone(),
        ));
        let http = match IssuerHttp::new() {
            Ok(http) => Some(http),
            Err(error) => {
                tracing::warn!(
                    "the oidc issuer client cannot be built, so no oidc provider of installation.yaml is served: {}",
                    chain(&error)
                );
                None
            }
        };
        let settings = SettingsProviders::of(
            config,
            auth.login_providers(),
            Arc::clone(&accepted) as Arc<dyn AcceptedStateSource>,
            &self.accepted_reads,
            Some((secret_store.clone(), pool.clone())),
            http,
        );
        let settings_wake = match settings {
            Some(reader) => {
                let wake = Arc::new(Notify::new());
                let project = reader.project().clone();
                reader.spawn(Arc::clone(&wake));
                Some((project, wake))
            }
            None => {
                tracing::info!(
                    "the plane serves only the server config's login providers: installation.yaml is not read without a config repository whose project has the keeper's reads"
                );
                None
            }
        };
        for (project, reads) in &self.ownership {
            let (Some(placement), Some(wake)) =
                (self.placements.get(project), self.wakes.get(project))
            else {
                continue;
            };
            let id = project.0.clone();
            let reread = settings_wake
                .as_ref()
                .filter(|(config_project, _)| config_project == project)
                .map(|(_, wake)| Arc::clone(wake));
            tokio::spawn(accepted_loop(
                pool.clone(),
                reads.clone(),
                placement.clone(),
                self.policy,
                self.names.clone(),
                Arc::clone(wake),
                move |report| {
                    if let Some(reread) = &reread {
                        reread.notify_one();
                    }
                    let (read, error) = match report {
                        AcceptedReport::Moved | AcceptedReport::Unchanged => return,
                        AcceptedReport::Unavailable(unavailable) => {
                            (unavailable.read, unavailable.error)
                        }
                        AcceptedReport::Failed(error) => ("store", error),
                    };
                    write_report(&Report::AcceptedFailing {
                        project: id.clone(),
                        read,
                        error,
                    });
                },
            ));
        }
        let grants = self.envoy.map(|app_id| {
            let reads: Arc<dyn InstallationReads> = self.reads;
            AppGrants::new(pool.clone(), reads, app_id, system_clock())
        });
        Availability::new(AvailabilityParts::of(
            pool,
            auth,
            AvailabilityRest {
                grants,
                act_as_user: self.act_as_user,
                accepted,
                codeowners: self.codeowners,
                confirm: admin_window::confirm_hook(),
                git: self.git,
            },
        ))
    }
}

/// The ingest hook that revokes the GitHub link of a revoked grant's sender, on a pool of its
/// own over `database` that connects when the hook first runs, with the links of
/// `apps.sign-in.id` over `secret_store`; `None` without `apps.sign-in`, which issues no links.
///
/// # Errors
///
/// [`ServeError::Start`] when the pool settings are not valid.
fn authorisation_revoked(
    config: &PlaneConfig,
    secret_store: &PgSecretStore,
    database: &plane::Config,
) -> Result<Option<AuthorisationRevoked>, ServeError> {
    let Some(app) = config.apps.get(&AppRole::SignIn) else {
        return Ok(None);
    };
    let pool = plane::open_pool(database)?;
    Ok(Some(
        GitHubLinks::new(secret_store.clone(), app.id, None).revocations(pool),
    ))
}

/// The ingest hook that ends the sessions of an organisation removal and drops RepoRole entries,
/// over every project's code repositories on GitHub, on a pool of its own over `database` that
/// connects when the hook first runs; `None` without `apps.sign-in`, whose path is the only one
/// it runs for.
///
/// # Errors
///
/// [`ServeError::Start`] when the pool settings are not valid.
fn membership_changes(
    config: &PlaneConfig,
    database: &plane::Config,
) -> Result<Option<MembershipChanged>, ServeError> {
    if !config.apps.contains_key(&AppRole::SignIn) {
        return Ok(None);
    }
    let pool = plane::open_pool(database)?;
    let served = config.projects.iter().flat_map(code_repositories);
    Ok(Some(MembershipChanges::new(served).hook(pool)))
}

/// The ingest hook that links each routed delivery to the user action record of the write it
/// echoes, with `apps.sign-in.id`, on a pool of its own over `database` that connects when the
/// hook first runs; `None` without `apps.sign-in`, through which the plane makes no writes as a
/// person.
///
/// # Errors
///
/// [`ServeError::Start`] when the pool settings are not valid.
fn echo_links(
    config: &PlaneConfig,
    database: &plane::Config,
) -> Result<Option<EchoLinksHook>, ServeError> {
    let Some(app) = config.apps.get(&AppRole::SignIn) else {
        return Ok(None);
    };
    let pool = plane::open_pool(database)?;
    Ok(Some(EchoLinks::new(pool, app.id).hook()))
}

/// Where the sign-in App's client secret is kept, and the client it completes: what the edge's
/// redirect flow exchanges its codes with.
struct SignInSecret {
    web: String,
    api: String,
    client_id: Option<String>,
    secret: Option<mintswarm_domain::auth::SecretRef>,
    /// `apps.sign-in.id`, the App id of the links it issues.
    app_id: Option<u64>,
}

impl SignInSecret {
    /// The sign-in App's settings in `config`.
    fn of(config: &PlaneConfig) -> Self {
        let app = config.apps.get(&AppRole::SignIn);
        Self {
            web: config.github.web.clone(),
            api: config.github.api.clone(),
            client_id: app.and_then(|app| app.client_id.clone()),
            secret: app.and_then(|app| app.client_secret.clone()),
            app_id: app.map(|app| app.id),
        }
    }

    /// The sign-in App's user-token client with its client secret, read from `store` on
    /// `queue`'s pool, or `None`, so the edge falls back to the device flow, when no
    /// `apps.sign-in.client_secret` is set or its entry is empty; a read that fails also logs one
    /// warning line.
    async fn code_client(
        &self,
        store: &PgSecretStore,
        queue: &PgJobQueue,
    ) -> Option<Arc<UserTokenClient>> {
        let (Some(client_id), Some(secret)) = (&self.client_id, &self.secret) else {
            return None;
        };
        let read = match PgTx::begin(queue.pool()).await {
            Ok(tx) => {
                let read = store.read(&tx, secret).await.map_err(|error| chain(&error));
                // Read only: a failed rollback closes the connection, and nothing is lost.
                let _ = tx.rollback().await;
                read
            }
            Err(error) => Err(chain(&error)),
        };
        let value = match read {
            Ok(Some(entry)) if !entry.value.is_empty() => entry.value,
            Ok(_) => return None,
            Err(error) => {
                tracing::warn!(
                    "apps.sign-in.client_secret cannot be read, so web sign-in uses the device flow: {error}"
                );
                return None;
            }
        };
        match UserTokenClient::new(&self.web, &self.api, client_id) {
            Ok(client) => Some(Arc::new(client.with_client_secret(value))),
            Err(error) => {
                tracing::warn!(
                    "the sign-in App's client cannot be built, so web sign-in uses the device flow: {}",
                    chain(&error)
                );
                None
            }
        }
    }
}

/// The API listener: the bound socket that answers `mintswarm.watch.v1` over gRPC and its
/// `Subscribe` over HTTP JSON at its annotated route and, with the Control API's services, its
/// `ObserveService`, `ControlService` and `IntakeService` and the fact feed's `FactsService`,
/// its totals snapshot included, over gRPC and over HTTP JSON at their annotated routes, through `mintswarm_transcode`, which
/// forwards the `x-mintswarm-client` and `authorization` headers as metadata and answers only web
/// pages of the listener's own origin and of the allowed ones. With
/// [`ApiListener::with_proxy_headers`], each proxy provider's header is also passed on, as the
/// metadata `x-mintswarm-proxy-<header>`, only from the connection's peer when it is a trusted
/// proxy address and the value meets the provider's value rule, and a request that sends an
/// `x-mintswarm-proxy-<header>` name itself is refused with `403` (`PERMISSION_DENIED` over
/// gRPC) before any service runs. With them it also answers
/// `AuthService` over gRPC: `ListProviders` and the login RPCs answer without a session and the
/// others need one, and its nine annotated RPCs, `ListProviders`, `GetSession`, `ListSessions`,
/// `RevokeSession`, `Unlink`, `GetLink`, `BeginHostConfirm`, `GetAcceptedState` and
/// `AcceptOwners`, also answer over HTTP JSON. While at least one login provider is served,
/// every watch RPC and every `FactsService` RPC need a session too, and an open `Subscribe`
/// stream checks its session again at most every [`SESSION_RECHECK_INTERVAL`]. With
/// [`ApiListener::with_session_cookie`], an HTTP JSON request that carries the session cookie and
/// no `authorization` gets the cookie's token as its `authorization`, and a state-changing one
/// needs the CSRF header. The watch alone, and a plane serving no provider, answer the watch
/// without a session.
pub struct ApiListener {
    listener: TcpListener,
    origins: Vec<AllowedOrigin>,
    session_cookie: Option<&'static str>,
    proxies: Vec<ProxySettings>,
    services: Option<Pin<Box<dyn Future<Output = ApiServices> + Send>>>,
}

impl std::fmt::Debug for ApiListener {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ApiListener")
            .field("listener", &self.listener)
            .field("origins", &self.origins)
            .field("session_cookie", &self.session_cookie)
            .field("proxies", &self.proxies.len())
            .field("services", &self.services.is_some())
            .finish()
    }
}

impl ApiListener {
    /// `listener` serving the watch alone, once the watch log opens.
    pub fn watch_only(listener: TcpListener) -> Self {
        Self {
            listener,
            origins: Vec::new(),
            session_cookie: None,
            proxies: Vec::new(),
            services: None,
        }
    }

    /// `listener` serving the watch and the Control API's services `services` resolves to, once
    /// the watch log has opened and `services` has resolved; calls wait in the listener's
    /// backlog until then.
    pub fn with_api(
        listener: TcpListener,
        services: impl Future<Output = ApiServices> + Send + 'static,
    ) -> Self {
        Self {
            listener,
            origins: Vec::new(),
            session_cookie: None,
            proxies: Vec::new(),
            services: Some(Box::pin(services)),
        }
    }

    /// Lets the web pages of `origins` call the listener, beside those of its own origin, which
    /// are the only ones otherwise.
    #[must_use]
    pub fn with_origins(mut self, origins: Vec<AllowedOrigin>) -> Self {
        self.origins = origins;
        self
    }

    /// Turns the session cookie `name` of an HTTP JSON request into its `authorization`, with
    /// the CSRF header [`CSRF_HEADER`] required on a state-changing request that carries it.
    #[must_use]
    pub fn with_session_cookie(mut self, name: &'static str) -> Self {
        self.session_cookie = Some(name);
        self
    }

    /// Passes each of `proxies`' header on as `x-mintswarm-proxy-<header>` metadata, from a
    /// trusted proxy address only, by the provider's value rule
    /// ([`ProxySettings::subject`]), and refuses a request that sends that name itself.
    #[must_use]
    pub fn with_proxy_headers(mut self, proxies: Vec<ProxySettings>) -> Self {
        self.proxies = proxies;
        self
    }
}

/// Serves `api` with `watch` until `stop` resolves: it waits for the Control API's services, if
/// any, while racing `stop`, always gives the watch and the fact feed the auth service's session
/// check, which they call while at least one login provider is served at the time of the call,
/// a sessionless `Subscribe` stream ending when one is first served, then builds the routes once
/// and serves them through the transcoder, with the Control API's descriptors and identity, forwarding the
/// `x-mintswarm-client` and `authorization` headers, passing each proxy provider's header on as
/// `x-mintswarm-proxy-<header>` from trusted proxy addresses and refusing a client-sent one,
/// allowing the listener's origins and reading its session cookie, if any. Fails with [`ServeError::Watch`] when the transcoder cannot be
/// built or the listener fails.
async fn serve_api<S: WatchLog + 'static>(
    api: ApiListener,
    watch: WatchService<S>,
    stop: impl Future<Output = ()> + Send,
) -> Result<(), ServeError> {
    let api_failed = |reason, source: Box<dyn Error + Send + Sync>| ServeError::Watch {
        reason,
        source: Some(source),
    };
    tokio::pin!(stop);
    let routes = if let Some(services) = api.services {
        let services = tokio::select! {
            services = services => services,
            () = &mut stop => return Ok(()),
        };
        let check = services.auth.session_check();
        let watch = watch.with_sessions(check.clone(), SESSION_RECHECK_INTERVAL);
        let facts = services.facts.with_sessions(check.clone());
        Routes::new(WatchServiceServer::new(watch))
            .add_service(FactsServiceServer::new(facts))
            .add_service(ObserveServiceServer::new(services.observe))
            .add_service(ControlServiceServer::new(services.control))
            .add_service(IntakeServiceServer::new(services.intake))
            .add_service(AttentionServiceServer::new(services.attention))
            .add_service(AuthServiceServer::new(services.auth))
    } else {
        Routes::new(WatchServiceServer::new(watch))
    };
    let pool = mintswarm_proto::descriptor_pool()
        .map_err(|error| api_failed("the API listener's descriptors are unusable", error.into()))?
        .clone();
    let transcoder = Transcoder::new(pool, control_api::info())
        .forwarded_headers([CLIENT_HEADER, "authorization"])
        .allowed_origins(api.origins);
    let transcoder = match api.session_cookie {
        Some(name) => transcoder.session_cookie(name, CSRF_HEADER),
        None => transcoder,
    };
    let transcoder = api
        .proxies
        .into_iter()
        .fold(transcoder, |transcoder, settings| {
            let header = settings.header.clone();
            let subject: ProxySubject =
                Arc::new(move |peer, values| settings.subject(peer, values));
            transcoder.proxy_header(header.clone(), proxy::metadata_name(&header), subject)
        });
    let service = transcoder.service(routes).map_err(|error| {
        api_failed("the API listener's transcoder does not build", error.into())
    })?;
    service
        .serve(api.listener, stop)
        .await
        .map_err(|error| api_failed("the API listener failed", error.into()))
}

/// Ingests `deliveries` until the queue is closed and drained, or the follower or the API
/// listener ends, or the store was recreated. An ingest still running when the queue closes,
/// such as one retrying its append, ends at the drain deadline as undrained.
async fn drain<S: WatchLog>(
    ingest: &Ingest<S>,
    deliveries: &mut Deliveries,
    following: &mut JoinHandle<Result<Infallible, S::Error>>,
    served: &mut JoinHandle<Result<(), ServeError>>,
    report: &(dyn Fn(&Report) + Send + Sync),
) -> Result<(), ServeError> {
    let watch_failed = |reason, source| ServeError::Watch { reason, source };
    let ended = async {
        tokio::select! {
            followed = following => match followed {
                Ok(Err(_)) => ServeError::StoreRecreated,
                Ok(Ok(never)) => match never {},
                Err(_) => watch_failed("the head follower failed", None),
            },
            ended = served => match ended {
                Ok(Ok(())) => watch_failed("the API listener ended without being stopped", None),
                Ok(Err(error)) => error,
                Err(_) => watch_failed("the API listener's task failed", None),
            },
        }
    };
    tokio::pin!(ended);
    loop {
        let next = tokio::select! {
            next = deliveries.recv() => next,
            error = &mut ended => return Err(error),
        };
        let Some(mut delivery) = next else {
            return Ok(());
        };
        let deadline = deliveries.deadline();
        if deadline.is_some_and(|deadline| deadline <= Instant::now()) {
            report(&lost(&delivery, Lost::Undrained));
            continue;
        }
        let body = Vec::from(std::mem::take(&mut delivery.body));
        let ingested = ingest.ingest_from(
            delivery.app.role(),
            delivery.delivery.as_deref().unwrap_or_default(),
            delivery.event.as_deref().unwrap_or_default(),
            body,
            delivery.received_at,
            deadline,
        );
        let past_deadline = async {
            let deadline = deliveries.closing().await;
            tokio::time::sleep_until(deadline).await;
        };
        let outcome = tokio::select! {
            outcome = ingested => outcome,
            () = past_deadline => Err(IngestError::Undrained),
            error = &mut ended => {
                report(&lost(&delivery, Lost::Undrained));
                return Err(error);
            }
        };
        match outcome {
            Ok(_) => {}
            Err(IngestError::Recreated(_)) => {
                report(&lost(&delivery, Lost::Undrained));
                return Err(ServeError::StoreRecreated);
            }
            Err(IngestError::Undrained) => report(&lost(&delivery, Lost::Undrained)),
            Err(IngestError::Unrouted { repository }) => report(&Report::Dropped {
                received_at: delivery.received_at,
                app: delivery.app,
                delivery: delivery.delivery.clone(),
                event: delivery.event.clone(),
                repository,
            }),
            Err(error) => report(&lost(&delivery, Lost::Failed(chain(&error)))),
        }
    }
}

/// Starts one trust loop per record of `projects`, each reading the project's admission settings
/// at the head of its settings location, and its component names at the head of its definitions
/// location, on the API at `api_base` as the keeper App, whose installation tokens `tokens` mints
/// and whose bot login is `bot`. One [`GitHubPinHost`] serves every loop: it mints a token that
/// reads contents and metadata only for each location's own repository. The settings are read
/// with `apps`, the plane's slug-to-role pairs, and with the keeper and `bees`, the bee's bot
/// logins, trusted to set a trusted label. Each project is registered in `marks`, whose wake
/// re-reads it, and its loop sets its entries in `senders` and `admission` and offers the
/// project on `loaded` once both halves load ([`trust_task`]), which announces it once its probe
/// has passed too. Each loop counts its head checks on `polls`. The loops run until the returned
/// set is dropped.
///
/// With no project it does nothing. Each loop's reports become [`Report::TrustFailing`] and
/// [`Report::TrustLoaded`]; a project with no code repository gets one [`Report::TrustFailing`]
/// of class `no_repository` ([`no_repository`]) and no loop.
#[expect(
    clippy::too_many_arguments,
    reason = "each is one input or table of the trust loops"
)]
pub fn spawn_trust<T: InstallationTokens + 'static>(
    api_base: &str,
    projects: &[ProjectRecord],
    apps: &[(String, AppRole)],
    senders: &ProjectSenders,
    admission: &ProjectAdmission,
    marks: &SettingsMarks,
    loaded: &LoadedOnce,
    polls: &Polls,
    tokens: &Arc<T>,
    bot: &Login,
    bees: &[Login],
    report: impl Fn(&Report) + Clone + Send + Sync + 'static,
) -> JoinSet<()> {
    let mut loops = JoinSet::new();
    let host = Arc::new(GitHubPinHost::new(
        api_base,
        Arc::clone(tokens),
        bot.clone(),
    ));
    for project in projects {
        if project.repositories().is_empty() {
            report(&no_repository(project));
            continue;
        }
        let wake = marks.register(project);
        let source = LocationTrustSource::new(
            Arc::clone(&host),
            project.clone(),
            apps.to_vec(),
            bot.clone(),
            bees,
        );
        loops.spawn(trust_task(
            source,
            project.id().clone(),
            wake,
            senders.clone(),
            admission.clone(),
            loaded.clone(),
            polls.clone(),
            report.clone(),
        ));
    }
    loops
}

/// The plane's slug-to-role pairs: each App of `apps` with its slug and its role, which the
/// settings-only read maps the App slugs of a transitional `config.yaml` through.
pub fn app_pairs(apps: &BTreeMap<AppRole, AppSettings>) -> Vec<(String, AppRole)> {
    apps.iter()
        .map(|(role, app)| (app.slug.clone(), *role))
        .collect()
}

/// The settings-push hook over `marks`: a stored `push` of a project marks its trust loop for a
/// re-read when it moved the project's settings location's repository and ref
/// ([`settings_push`], [`SettingsMarks::pushed`]). Only this instance's loops are marked; the
/// others see the new head at their next head check.
pub fn settings_pushes(marks: &SettingsMarks) -> HandOff {
    let marks = marks.clone();
    Arc::new(move |project: &ProjectId, normalised: &Normalised| {
        if let Some((repository, branch)) = settings_push(normalised) {
            marks.pushed(project, &repository, &branch);
        }
    })
}

/// Both hooks, `first` and then `second`, as one.
fn both(first: HandOff, second: HandOff) -> HandOff {
    Arc::new(move |project: &ProjectId, normalised: &Normalised| {
        first(project, normalised);
        second(project, normalised);
    })
}

/// The settings-push hook over `marks` and `reruns`: [`settings_pushes`], and then
/// [`ProbeReruns::delivered`], which reruns the project's probe when the push moved one of its
/// location refs. Only this instance's loops are signalled.
pub fn location_pushes(marks: &SettingsMarks, reruns: &ProbeReruns) -> HandOff {
    let settings = settings_pushes(marks);
    let reruns = reruns.clone();
    Arc::new(move |project: &ProjectId, normalised: &Normalised| {
        settings(project, normalised);
        reruns.delivered(project, normalised);
    })
}

/// The installation hook over `hook` and `reruns`: `hook`, the availability hook when there is
/// one, and then [`ProbeReruns::installation`], which reruns the probe of each project with the
/// installation. The hook's error is kept; the signal cannot fail.
pub fn installation_reruns(
    hook: Option<InstallationChanges>,
    reruns: &ProbeReruns,
) -> InstallationChanges {
    let reruns = reruns.clone();
    Arc::new(move |installation: u64| {
        let changed = hook.as_ref().map(|hook| hook(installation));
        let reruns = reruns.clone();
        Box::pin(async move {
            let result = match changed {
                Some(changed) => changed.await,
                None => Ok(()),
            };
            reruns.installation(installation);
            result
        })
    })
}

/// The serve reports of `project`'s probe `run`: when the run changed, one
/// [`Report::ProbeFailure`] per failure, one [`Report::ProbeWarning`] per warning and one
/// [`Report::ProbeServes`] per tracker; and every run one [`Report::ProbeVerdict`].
pub fn probe_reports(project: &ProjectId, run: &ProbeRun) -> Vec<Report> {
    let id = &project.0;
    let found = &run.report;
    let mut reports = Vec::new();
    if run.changed {
        reports.extend(found.failures.iter().map(|failure| Report::ProbeFailure {
            project: id.clone(),
            check: failure.check(),
            subject: failure.subject(),
        }));
        reports.extend(found.warnings.iter().map(|warning| Report::ProbeWarning {
            project: id.clone(),
            check: warning.check(),
            subject: warning.subject(),
        }));
        reports.extend(found.serves.iter().map(|serves| {
            Report::ProbeServes {
                project: id.clone(),
                tracker: serves.tracker.to_string(),
                serves: serves.serves.iter().map(|role| role.as_str()).collect(),
                missing: serves
                    .missing
                    .iter()
                    .map(|missing| format!("{}: {}", missing.role, missing.capability.name()))
                    .collect(),
            }
        }));
    }
    reports.push(Report::ProbeVerdict {
        project: id.clone(),
        passed: found.passed(),
        failures: found.failures.len(),
        warnings: found.warnings.len(),
        rerun_in: run.rerun_in,
    });
    reports
}

/// Starts one probe loop per record of `projects` over `host`, with the slug-to-role pairs
/// `apps` ([`probe_loop`]), each recording its verdicts in `admission` and waiting on its signal
/// in `reruns`. Each run's [`probe_reports`] go to `report`, and after each run that passes the
/// project is offered on `loaded`, which announces it once its trust has loaded too. Each run is
/// counted on `polls`. One project's failure holds back no other. The loops run until the
/// returned set is dropped.
#[expect(
    clippy::too_many_arguments,
    reason = "each is one input or table of the probe loops"
)]
pub fn spawn_probes<H: ProjectProbeHost + Send + Sync + 'static>(
    projects: &[ProjectRecord],
    host: &Arc<H>,
    apps: &[(String, AppRole)],
    admission: &ProjectAdmission,
    reruns: &ProbeReruns,
    loaded: &LoadedOnce,
    polls: &Polls,
    report: impl Fn(&Report) + Clone + Send + Sync + 'static,
) -> JoinSet<()> {
    let mut loops = JoinSet::new();
    for project in projects {
        let record = project.clone();
        let host = Arc::clone(host);
        let apps = apps.to_vec();
        let verdicts = admission.verdicts();
        let signal = reruns
            .signal(project.id())
            .unwrap_or_else(|| Arc::new(Notify::new()));
        let loaded = loaded.clone();
        let polls = polls.clone();
        let report = report.clone();
        loops.spawn(async move {
            let id = record.id().clone();
            probe_loop(
                &record,
                host.as_ref(),
                &apps,
                &verdicts,
                &signal,
                &polls,
                |run| {
                    for line in probe_reports(&id, &run) {
                        report(&line);
                    }
                    if run.report.passed() {
                        loaded.offer(&id);
                    }
                },
            )
            .await;
        });
    }
    loops
}

/// The [`Report::ProbeOff`] of `project`, which `serve` probes only through the keeper App and
/// holds without it.
pub fn probe_off(project: &ProjectRecord) -> Report {
    Report::ProbeOff {
        project: project.id().0.clone(),
        error: "the project is probed through the keeper App, which serve does not hold".to_owned(),
    }
}

/// The [`Report::TrustFailing`] of class `no_repository` for `project`, which has no code
/// repository to read its trust from and so gets no trust loop.
pub fn no_repository(project: &ProjectRecord) -> Report {
    Report::TrustFailing {
        project: project.id().0.clone(),
        class: "no_repository",
        error: "the project has no code repository to read its trust from".to_owned(),
    }
}

/// One project's trust task: [`trust_loop`] over `source`, woken by `wake`, which runs until the
/// task is aborted. Its reports become [`Report::TrustFailing`] and [`Report::TrustLoaded`], one
/// for each new settings commit, and at [`TrustReport::Ready`], once both halves of the
/// project's settings have loaded, the project is offered on `loaded`, which announces it for
/// state-sync to build from the settings `admission` then holds once its probe has passed too.
/// Each head check is counted on `polls`.
#[expect(
    clippy::too_many_arguments,
    reason = "each is one input or table of the trust loop"
)]
pub async fn trust_task(
    source: impl TrustSource,
    project: ProjectId,
    wake: Arc<Notify>,
    senders: ProjectSenders,
    admission: ProjectAdmission,
    loaded: LoadedOnce,
    polls: Polls,
    report: impl Fn(&Report),
) {
    let id = project.0.clone();
    trust_loop(
        source,
        &project,
        &senders,
        &admission,
        &wake,
        &polls,
        |trust| {
            let line = match trust {
                TrustReport::Failing { class, error } => Report::TrustFailing {
                    project: id.clone(),
                    class,
                    error,
                },
                TrustReport::Loaded { authors } => Report::TrustLoaded {
                    project: id.clone(),
                    authors,
                },
                TrustReport::Ready => {
                    loaded.offer(&project);
                    return;
                }
            };
            report(&line);
        },
    )
    .await;
}

/// The keeper App as `serve` holds it: its installation-token client, which mints from the
/// private key held in the process's memory only, its App id and bot login, and the bee's bot
/// logins, which the pipeline pull request rule and intake trust read.
#[derive(Debug, Clone)]
pub struct Keeper {
    /// The keeper's installation-token client.
    pub tokens: Arc<TokenClient>,
    /// The keeper's App id, which its check run writes are made as.
    pub app_id: u64,
    /// The keeper's bot login, `<slug>[bot]`.
    pub bot: Login,
    /// The bee's bot login, `apps.bee.slug` and `[bot]`, when the settings give `apps.bee`,
    /// whatever its key; empty otherwise, and the keeper's skipped poster is then off and no
    /// issue whose trusted label the bee set is eligible.
    pub bees: Vec<Login>,
}

/// Builds the keeper App for the API at `api_base` from `read`, the entry `apps.keeper.private_key`
/// names as [`read_app_keys`] read it: [`app_token_client`] checks that its key signs an App JWT
/// and builds the token client that mints from that key held in memory, as the App id
/// `apps.keeper.id`, limited with [`TokenClient::with_limit`] to
/// [`plane_installation_permissions`], so that a mint outside the plane permission set is refused
/// before any request. The keeper's bot login is `apps.keeper.slug` and `[bot]`, and the bees' are
/// [`Keeper::bees`]. The client carries `sources`, the token sources of the project records it
/// serves, so a token for a source tracker's repository beyond issues and metadata read is
/// refused before any request. It sends no request. A key rotated in the SecretStore, or a slug
/// changed, is used from the next start.
///
/// # Errors
///
/// [`AppKeyError::Absent`] without `apps.keeper`, `read`'s own error, and the client's errors.
pub fn load_keeper(
    api_base: &str,
    apps: &BTreeMap<AppRole, AppSettings>,
    read: Result<SecretEntry, AppKeyError>,
    sources: Sources,
) -> Result<Keeper, AppKeyError> {
    let app = apps.get(&AppRole::Keeper).ok_or(AppKeyError::Absent {
        role: AppRole::Keeper,
    })?;
    let entry = read?;
    let tokens = app_token_client(
        api_base,
        AppRole::Keeper,
        app,
        &entry,
        Clock::system(),
        sources,
    )?
    .with_limit(plane_installation_permissions());
    let bees = apps.get(&AppRole::Bee).map(bot_login).into_iter().collect();
    Ok(Keeper {
        tokens: Arc::new(tokens),
        app_id: app.id,
        bot: bot_login(app),
        bees,
    })
}

/// The App roles whose SecretStore entries `serve` reads at start for `config`: the keeper's
/// when there are projects and either one needs the keeper ([`needs_keeper`]) or `apps.keeper`
/// is set, and the bee's when `development_runner` is set. With none, `serve` neither connects
/// nor waits for the App keys.
pub fn app_key_roles(config: &PlaneConfig) -> Vec<AppRole> {
    let keeper = !config.projects.is_empty()
        && (needs_keeper(&config.projects) || config.apps.contains_key(&AppRole::Keeper));
    [
        (keeper, AppRole::Keeper),
        (config.development_runner.is_some(), AppRole::Bee),
    ]
    .into_iter()
    .filter_map(|(wanted, role)| wanted.then_some(role))
    .collect()
}

/// Whether `serve` needs the shared webhook secret, from `--secret-env` or `--key-store`, for
/// `config`: whether some role with an `apps` entry has no `webhook_secret`. When it is not
/// needed its variable may be unset, and a role path with no secret of either kind answers `401`
/// to every delivery.
pub fn shared_secret_needed(config: &PlaneConfig) -> bool {
    config.apps.values().any(|app| app.webhook_secret.is_none())
}

/// Why an App's own webhook secret could not be read. It names the role's `apps` key and the
/// entry, and never carries the secret.
#[derive(Debug, thiserror::Error)]
pub enum WebhookSecretError {
    /// The entry has no version.
    #[error("the secret entry `{}` that apps.{role}.webhook_secret names has no version", .entry.0)]
    NoVersion {
        /// The App's role.
        role: AppRole,
        /// The entry.
        entry: SecretRef,
    },
    /// The entry's newest version is empty, or only a newline.
    #[error("the secret entry `{}` that apps.{role}.webhook_secret names is empty", .entry.0)]
    Empty {
        /// The App's role.
        role: AppRole,
        /// The entry.
        entry: SecretRef,
    },
    /// The entry could not be read.
    #[error("the secret entry `{}` that apps.{role}.webhook_secret names cannot be read", .entry.0)]
    Read {
        /// The App's role.
        role: AppRole,
        /// The entry.
        entry: SecretRef,
        /// Why.
        source: SecretStoreError,
    },
}

/// The secrets the receiver verifies deliveries against for `config`: `shared`, when given, and
/// each App's own, the entry every set `apps.<role>.webhook_secret` names, read with `store` in
/// `tx`. It never reads `apps.sign-in.private_key`.
///
/// # Errors
///
/// [`WebhookSecretError`] naming the first entry that has no version, is empty or cannot be read.
pub async fn webhook_secrets(
    config: &PlaneConfig,
    store: &PgSecretStore,
    tx: &PgTx,
    shared: Option<Secret>,
) -> Result<Secrets, WebhookSecretError> {
    let mut secrets = Secrets::new(shared);
    for app in App::ALL {
        let role = app.role();
        let Some(entry) = config
            .apps
            .get(&role)
            .and_then(|settings| settings.webhook_secret.as_ref())
        else {
            continue;
        };
        let read = store
            .read(tx, entry)
            .await
            .map_err(|source| WebhookSecretError::Read {
                role,
                entry: entry.clone(),
                source,
            })?;
        let Some(read) = read else {
            return Err(WebhookSecretError::NoVersion {
                role,
                entry: entry.clone(),
            });
        };
        let secret =
            Secret::new(read.value.expose().to_vec()).ok_or_else(|| WebhookSecretError::Empty {
                role,
                entry: entry.clone(),
            })?;
        secrets = secrets.with_app(app, secret);
    }
    Ok(secrets)
}

/// [`webhook_secrets`] in a transaction of its own on `pool`, rolled back. While the transaction
/// cannot begin it calls `report` once, waits `interval` and tries again; it never gives up on
/// its own, so its caller races it against its stop. Without an App's own webhook secret it
/// neither connects nor waits.
async fn read_webhook_secrets(
    config: &PlaneConfig,
    database: &plane::Config,
    store: &PgSecretStore,
    shared: Option<Secret>,
    interval: Duration,
) -> Result<Secrets, ServeError> {
    if !reads_webhook_secrets(config) {
        return Ok(Secrets::new(shared));
    }
    let pool = plane::open_pool(database)?;
    let mut reported = false;
    let tx = loop {
        match PgTx::begin(&pool).await {
            Ok(tx) => break tx,
            Err(error) => {
                if !reported {
                    reported = true;
                    write_report(&Report::StoreWaiting(chain(&error)));
                }
                tokio::time::sleep(interval).await;
            }
        }
    };
    let secrets = webhook_secrets(config, store, &tx, shared).await;
    // Nothing was written: a failed rollback closes the connection, and the server rolls back.
    let _ = tx.rollback().await;
    secrets.map_err(ServeError::WebhookSecret)
}

/// The keeper `serve` holds for `config`, from `read`, the keeper's entry as [`read_app_keys`]
/// read it, or `None` when it was not read. When [`needs_keeper`] holds, a keeper that cannot be
/// built with [`load_keeper`] is refused; otherwise `serve` starts without it, as no project
/// needs it, though a project's tracked repository, pins and state-sync use it when it builds.
/// Its client carries the token sources of `config.projects`.
///
/// # Errors
///
/// [`ServeError::Keeper`] when a project needs the keeper and it cannot be built.
pub fn build_keeper(
    config: &PlaneConfig,
    read: Option<Result<SecretEntry, AppKeyError>>,
) -> Result<Option<Keeper>, ServeError> {
    let Some(read) = read else {
        return Ok(None);
    };
    match load_keeper(
        &config.github.api,
        &config.apps,
        read,
        token_sources_of(&config.projects),
    ) {
        Ok(keeper) => Ok(Some(keeper)),
        Err(error) if needs_keeper(&config.projects) => Err(ServeError::Keeper(error)),
        // No project has a code repository, so nothing needs the keeper.
        Err(_) => Ok(None),
    }
}

/// Whether serving `projects` needs the keeper App: whether any of them has a code repository,
/// whose settings, trust and tracker are read and written only through the keeper.
pub fn needs_keeper(projects: &[ProjectRecord]) -> bool {
    projects
        .iter()
        .any(|project| !project.repositories().is_empty())
}

/// The GitHub repository whose issues `project` tracks: the locator of its decision tracker,
/// a tracker with the tracking role, when that tracker is on GitHub.
pub(crate) fn tracked_repository(project: &ProjectRecord) -> Option<String> {
    project
        .trackers()
        .iter()
        .find(|tracker| &tracker.tracker_key == project.decision_tracker())
        .filter(|tracker| tracker.kind == Host::Github)
        .map(|tracker| tracker.locator.clone())
}

/// The setup `project`'s factory pull requests in `repository` are judged by, with the branch
/// they merge into and the CI checks they must pass: the setup of its code repository
/// `repository`, or of its first code repository when none is that one; `None` for a project
/// with no code repository.
pub(crate) fn repository_setup(project: &ProjectRecord, repository: &str) -> Option<ProjectSetup> {
    let repositories = project.repositories();
    repositories
        .iter()
        .find(|code| code.repository.eq_ignore_ascii_case(repository))
        .or_else(|| repositories.first())
        .map(|code| code.setup.clone())
}

/// What the state sync keeps of `project`, which tracks `repository`: the repository, the work
/// branch and required CI checks of [`repository_setup`], its code repositories, and its
/// decision tracker's key and trackers, which its handle registry is built from; `None` for
/// a project with no code repository.
pub(crate) fn tracked(project: &ProjectRecord, repository: String) -> Option<Tracked> {
    let setup = repository_setup(project, &repository)?;
    Some(Tracked {
        required_ci: setup.required_ci(),
        work_branch: setup.work_branch,
        repository,
        code_repositories: code_repositories(project),
        decision_tracker: project.decision_tracker().clone(),
        trackers: project.trackers().to_vec(),
    })
}

/// The sources of each of `projects`, as its record names them, resolved through `parents`: the
/// resolved sources, or why they could not be resolved.
pub(crate) async fn project_sources(
    projects: &[ProjectRecord],
    parents: &impl RepositoryParents,
) -> ResolvedProjectSources {
    let mut sources = ResolvedProjectSources::new();
    for project in projects {
        let resolved = resolve(&RecordSources::of_record(project), parents)
            .await
            .map_err(|error| chain(&error));
        sources.insert(project.id().clone(), resolved);
    }
    sources
}

/// `project`'s code repositories hosted on GitHub, the `repository` of each of
/// [`ProjectRecord::repositories`] on [`Host::Github`], `owner/name`, in the order given.
pub(crate) fn code_repositories(project: &ProjectRecord) -> Vec<String> {
    project
        .repositories()
        .iter()
        .filter(|code| code.host == Host::Github)
        .map(|code| code.repository.clone())
        .collect()
}

/// What the plane executor's `reconcile` and `reconcile_pull` handlers need beside the job
/// queue: each project's loaded admission settings and senders, each project's tracked
/// repository, its source trackers, and their tracker reads.
#[derive(Debug)]
pub struct ReconcileSetup<R> {
    /// Each project's loaded admission settings.
    pub admission: ProjectAdmission,
    /// Each project's senders, which class an issue's author.
    pub senders: ProjectSenders,
    /// The repository whose issues each project tracks, `owner/name`.
    pub projects: HashMap<ProjectId, String>,
    /// Each project's source trackers, whose items its full rows may name.
    pub sources: HashMap<ProjectId, ProjectSources>,
    /// The tracker reads; `None` without the keeper App, which `serve` holds whenever it serves
    /// a project with a code repository.
    pub reads: Option<Arc<R>>,
    /// The bot logins of the bee and the keeper, whose pull requests `reconcile_pull`'s facts
    /// name as the factory's ([`factory_logins`]).
    pub factory: Vec<Login>,
}

/// The bot logins of the Apps whose pull requests the factory authored: the bee's and the
/// keeper's, when configured. The envoy, the sign-in App, opens none as itself.
fn factory_logins(apps: &BTreeMap<AppRole, AppSettings>) -> Vec<Login> {
    [AppRole::Bee, AppRole::Keeper]
        .iter()
        .filter_map(|role| apps.get(role).map(bot_login))
        .collect()
}

/// What the plane executor's `pin` handler needs beside the job queue: the host it reads
/// through, the project records it pins items of and the App slug-to-role pairs it loads their
/// settings with.
#[derive(Debug)]
pub struct PinSetup<H> {
    /// The hosting reads; `None` without the keeper App, which `serve` holds whenever it serves
    /// a project with a code repository.
    pub host: Option<Arc<H>>,
    /// The projects the plane serves.
    pub projects: Vec<ProjectRecord>,
    /// The plane's App slug-to-role pairs ([`app_pairs`]).
    pub apps: Vec<(String, AppRole)>,
}

/// The open of the watch log the plane's own events are appended to: the keeper's merge
/// refusals, the assigner's directive events and the job-log follower's job events.
pub struct OpenWatchLog(pub Pin<Box<dyn Future<Output = PgWatchLog> + Send>>);

impl std::fmt::Debug for OpenWatchLog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OpenWatchLog")
    }
}

/// What the plane executor's state-sync handlers and loader need beside the job queue: the
/// tables they share with the relay, the relay and its drain, the loaded-project channel, each
/// project's settings and tracked repository, the keeper, and the tracker reads the sweep lists
/// pull requests with.
#[derive(Debug)]
pub struct StateSyncSetup {
    /// The tables the handlers read and the loader fills.
    pub tables: Tables<KeeperTracker, PgBlobs, mintswarm_core::state_sync::store::PgCheckpoints>,
    /// The relay the host hands deliveries to.
    pub relay: DeliveryRelay,
    /// The relay's drain.
    pub drain: RelayDrain,
    /// The id of each project whose trust has loaded and whose probe has passed.
    pub loaded: mpsc::UnboundedReceiver<ProjectId>,
    /// The announcement of each project on `loaded`, released by the loader for a project it
    /// finds not loaded.
    pub announced: LoadedOnce,
    /// Each project's loaded admission settings.
    pub admission: ProjectAdmission,
    /// The repository each project tracks and its work branch.
    pub repositories: HashMap<ProjectId, Tracked>,
    /// Each project's sources, resolved at start with the keeper's token client.
    pub sources: ResolvedProjectSources,
    /// `approvals.since` of the plane's settings.
    pub commands_since: Option<String>,
    /// The keeper; `None` when `serve` serves no project with a code repository and could not
    /// load it, and then no project loads.
    pub keeper: Option<Keeper>,
    /// The plane's own logins.
    pub self_logins: Vec<Login>,
    /// The API the keeper's trackers call.
    pub api_base: String,
    /// The reads the sweep lists the code repositories' pull requests with, the same as
    /// [`ReconcileSetup::reads`]; `None` without the keeper App.
    pub reads: Option<Arc<GitHubReconcileReads<TokenClient>>>,
    /// The plane process as the writer of the facts state-sync's evaluators build: the
    /// instance's running totals' `service.instance.id` and the machine's host name.
    pub origin: Origin,
}

/// What the plane executor's handlers need beside the job queue and its settings: the status
/// page client of `github_status_poll`, the setup of `reconcile`, the setup of `pin`, the
/// setup of state-sync and the watch log the plane's own events go to.
#[derive(Debug)]
pub struct HandlerSetup<R, H> {
    /// The client `github_status_poll` reads GitHub's status page with.
    pub status_page: StatusPageClient,
    /// The setup of the `reconcile` and `reconcile_pull` handlers.
    pub reconcile: ReconcileSetup<R>,
    /// The setup of the `pin` handler.
    pub pins: PinSetup<H>,
    /// The setup of state-sync.
    pub state_sync: StateSyncSetup,
    /// The open of the watch log the keeper's posted merge refusals and the assigner's
    /// `plane.directive_pending` events are appended to as plane events, and the job-log
    /// follower's `plane.job_changed` events too; state-sync's loader waits for it before it
    /// loads a project. `None` appends none and starts no follower.
    pub plane_events: Option<OpenWatchLog>,
    /// The instance's poll counts, which `github_status_poll` counts each poll on.
    pub polls: Polls,
}

/// Spawns the task that waits for `open`, the job queue, and then runs the instance's
/// [`PlaneExecutor`] with the `prune_attempts` handler, the `prune_job_log` handler, which folds
/// the job log's old attempts in the queue's database, the `prune_runners` handler, which removes
/// the runners offline for more than 14 days, the `github_status_poll` handler, which reads the
/// status page with `handlers.status_page` into the queue's database every
/// `github_status.interval`, the `replan` stub handler, when `handlers.reconcile.reads` is set, the
/// `reconcile` handler and, sharing its reads, the `reconcile_pull` handler over the queue's
/// database, and, when `handlers.pins.host` is set, the `pin`
/// handler, which reads through that host and keeps its pins, blobs and job-log events in the
/// queue's database, and the `priority_read` handler, reading through the same host, whose
/// projects the loader fills; with it, `reconcile` marks each number it reconciles on its
/// project's `priority_read`. It runs the relay's drain, and, with the keeper, registers the `evaluate`,
/// `effect`, `sweep` and `sweep_commit` handlers over `handlers.state_sync`'s tables and runs the loader
/// that builds each project's state-sync with a [`GitHubBuilder`] as its trust loads, each
/// evaluation line going to stderr. It plans the four repeating jobs, and uses the default retry
/// settings and the default timings, listening on `database`. Its registry reads remotes on the
/// git host `git`. Without reads neither `reconcile` nor `reconcile_pull` is registered, without a host `pin` is not, and
/// without the keeper the state-sync handlers are not, so their jobs wait untaken and burn no
/// attempt. Beside it, it runs
/// the instance's [`Assigner`] every [`ASSIGN_TICK`] and on each notification, with
/// `queue.assignment_timeout`, the default timings' lease as the liveness window and the default
/// retry settings; the assigner appends `plane.directive_pending` through `handlers.plane_events`
/// once it opens, with issue addresses on `git`. With `handlers.plane_events` it also runs the
/// instance's [`JobLogFollower`] every [`JOB_LOG_TICK`] and on each job-log notification, which
/// appends `plane.job_changed` to the same log. The executor writes its failure facts, the
/// `error`, `retry` and `rate_limited` of an issue's failed attempt, as `origin`, naming each
/// issue's item from the queue's work-item DAG with `handlers.reconcile`'s admission settings and
/// project repositories ([`DagItems`]). Dropping the returned set aborts the task and, with it,
/// the executor, the assigner and the follower.
#[expect(
    clippy::too_many_arguments,
    reason = "the queue, its database, the settings, the git host, the facts' writer and the \
              handlers are each given"
)]
pub fn spawn_executor<R: ReconcileReads + PullReads + 'static, H: PinHost + 'static>(
    open: impl Future<Output = PgJobQueue> + Send + 'static,
    database: plane::Config,
    github_status: GithubStatusSettings,
    queue_settings: QueueSettings,
    git: GitHost,
    origin: Origin,
    handlers: HandlerSetup<R, H>,
    report: impl Fn(&Report) + Send + Sync + 'static,
) -> JoinSet<()> {
    let HandlerSetup {
        status_page,
        reconcile,
        pins,
        state_sync,
        plane_events,
        polls,
    } = handlers;
    let report = Arc::new(report);
    let mut task = JoinSet::new();
    let (state_sync_log, directive_events, follower_log) = match plane_events {
        Some(OpenWatchLog(open)) => {
            let (sender, receiver) = tokio::sync::watch::channel(None);
            task.spawn(async move {
                let log = open.await;
                // The receivers outlive this task, so the value stays readable.
                let _ = sender.send(Some(log));
            });
            let state_sync_log: Pin<Box<dyn Future<Output = PgWatchLog> + Send>> =
                Box::pin(opened(receiver.clone()));
            let follower_log = opened(receiver.clone());
            let directive_events = DirectiveEvents {
                open: Box::pin(async move { appender(Arc::new(opened(receiver).await)) }),
                git: git.clone(),
            };
            (
                Some(state_sync_log),
                Some(directive_events),
                Some(follower_log),
            )
        }
        None => (None, None, None),
    };
    task.spawn(async move {
        let queue = open.await;
        let _assigner = Assigner::start(
            queue.clone(),
            database.clone(),
            AssignSettings {
                assignment_timeout: queue_settings.assignment_timeout,
                liveness: Timings::default().lease,
                retries: RetrySettings::default(),
                // Every project's `pipeline.affinity_grace` is the default until the plane loads
                // project settings (#802).
                affinity_grace: AffinityGraces::default(),
            },
            ASSIGN_TICK,
            directive_events,
            {
                let report = Arc::clone(&report);
                move |event: &AssignerReport<'_>| report(&Report::assigner(event))
            },
        );
        let _follower = follower_log.map(|log| {
            JobLogFollower::start(log, database.clone(), git.clone(), JOB_LOG_TICK, {
                let report = Arc::clone(&report);
                move |event: &JobLogReport<'_>| report(&Report::job_log_follower(event))
            })
        });
        let pull_facts = PullFactWriter {
            origin: origin.clone(),
            factory: reconcile.factory,
        };
        let failure_facts = FailureFacts {
            origin,
            items: Arc::new(DagItems::new(
                queue.item_dag(),
                reconcile.admission.clone(),
                reconcile.projects.clone(),
            )),
            counts: polls.operational(),
        };
        let mut handlers = Handlers::new();
        handlers.insert(Kind::Job(JobKind::Replan), Arc::new(Replan));
        let priority = pins
            .host
            .as_ref()
            .map(|host| start_priority(host, &pins.projects, &queue, &mut handlers));
        let priority_reads = priority.is_some();
        let _state_sync = start_state_sync(
            state_sync,
            state_sync_log,
            priority,
            reconcile.senders.clone(),
            &queue,
            &mut handlers,
            &report,
        );
        if let Some(reads) = reconcile.reads {
            handlers.insert(
                Kind::Job(JobKind::ReconcilePull),
                Arc::new(
                    ReconcilePull::new(
                        queue.clone(),
                        Arc::clone(&reads),
                        reconcile.admission.clone(),
                        reconcile.projects.clone(),
                    )
                    .with_facts(pull_facts),
                ),
            );
            let handler = Reconcile::new(
                queue.clone(),
                queue.item_dag(),
                reads,
                reconcile.admission,
                reconcile.senders,
                reconcile.projects,
            )
            .with_sources(reconcile.sources);
            let handler = if priority_reads {
                handler.with_priority_reads()
            } else {
                handler
            };
            handlers.insert(Kind::Job(JobKind::Reconcile), Arc::new(handler));
        }
        if let Some(host) = pins.host {
            handlers.insert(
                Kind::Job(JobKind::Pin),
                Arc::new(PinHandler::new(
                    host,
                    PgPins::new(queue.clone()),
                    Arc::new(PgBlobs::new(queue.pool().clone())),
                    PgJobLog::new(queue.pool().clone()),
                    pins.projects,
                    pins.apps,
                )),
            );
        }
        handlers.insert(
            Kind::Job(JobKind::PruneAttempts),
            Arc::new(PruneAttempts::new(queue.clone())),
        );
        handlers.insert(
            Kind::Job(JobKind::PruneJobLog),
            Arc::new(PruneJobLog::new(
                queue.clone(),
                PgJobLog::new(queue.pool().clone()),
            )),
        );
        handlers.insert(
            Kind::Job(JobKind::PruneRunners),
            Arc::new(PruneRunners::new(
                PgRegistry::new(queue.pool().clone()).with_git_host(git),
            )),
        );
        handlers.insert(
            Kind::Job(JobKind::GithubStatusPoll),
            Arc::new(GithubStatusPoll::new(
                status_page,
                PgGithubStatus::new(queue.pool().clone()),
                github_status.interval,
                polls,
            )),
        );
        let _executor = PlaneExecutor::start_with_facts(
            queue,
            database,
            handlers,
            vec![
                RepeatingJob::prune_attempts(),
                RepeatingJob::prune_job_log(),
                RepeatingJob::prune_runners(),
                RepeatingJob::github_status_poll(github_status.interval),
            ],
            RetrySettings::default(),
            Timings::default(),
            move |event: &ExecutorReport<'_>| report(&Report::executor(event)),
            failure_facts,
        );
        std::future::pending::<()>().await;
    });
    task
}

/// The plane instance as the writer of its facts: [`plane_origin`] with the `service.instance.id`
/// its running `totals` draw, so facts and totals name one instance, and the machine's `uname`
/// node name.
fn plane_writer(totals: &Totals) -> Origin {
    plane_origin(
        totals.id().to_string(),
        rustix::system::uname()
            .nodename()
            .to_string_lossy()
            .into_owned(),
    )
}

/// The keeper's tracker, whose field client the priority reads share with state-sync.
type KeeperTracker = mintswarm_core::tracker::github::GitHubTracker<Arc<TokenClient>>;

/// Registers the `priority_read` handler in `handlers`, reading through `host` and keeping its
/// levels, field maps, blobs and events in `queue`'s database, warning of drift on `tracing`,
/// and gives what the loader fills for it from `projects`.
fn start_priority<H: PinHost + 'static>(
    host: &Arc<H>,
    projects: &[ProjectRecord],
    queue: &PgJobQueue,
    handlers: &mut Handlers,
) -> PrioritySetup<KeeperTracker> {
    let pool = queue.pool();
    let reads = PriorityReads::new(
        PgPriority::new(queue.clone(), PgJobLog::new(pool.clone())),
        PgFieldMaps::new(pool.clone()),
        PgPins::new(queue.clone()),
        Arc::clone(host),
        Arc::new(PgBlobs::new(pool.clone())),
        Arc::new(TracingWarnings),
    );
    let served = Served::default();
    handlers.insert(
        Kind::Job(JobKind::PriorityRead),
        Arc::new(PriorityReadHandler::shared(reads, served.clone())),
    );
    PrioritySetup {
        records: projects
            .iter()
            .map(|record| (record.id().clone(), record.clone()))
            .collect(),
        projects: served,
    }
}

/// Registers state-sync's handlers in `handlers`, the sweep's over the work-item DAG in the
/// queue's database and the tracker reads, with `senders` classing issues' authors as
/// `reconcile`'s do, and starts the relay's drain and, with the keeper and
/// the reads, the loader, on `queue`, which fills `priority` when given; dropping the returned
/// set stops them. The loader first waits for `watch_log`, when given, and sets the tables'
/// plane-event appender over it.
fn start_state_sync(
    setup: StateSyncSetup,
    watch_log: Option<Pin<Box<dyn Future<Output = PgWatchLog> + Send>>>,
    priority: Option<PrioritySetup<KeeperTracker>>,
    senders: ProjectSenders,
    queue: &PgJobQueue,
    handlers: &mut Handlers,
    report: &Arc<impl Fn(&Report) + Send + Sync + 'static>,
) -> JoinSet<()> {
    let mut tasks = JoinSet::new();
    tasks.spawn({
        let queue = queue.clone();
        let report = Arc::clone(report);
        async move {
            setup
                .drain
                .run(queue, move |line: &Report| report(line))
                .await
        }
    });
    if let (Some(keeper), Some(reads)) = (setup.keeper, setup.reads) {
        let sink: Sink = Arc::new(|line: &str| eprintln!("{line}"));
        setup.tables.register(
            handlers,
            queue,
            queue.item_dag(),
            reads,
            setup.admission.clone(),
            senders.clone(),
            Arc::clone(&sink),
        );
        let builder = GitHubBuilder::new(
            &setup.api_base,
            keeper.tokens,
            keeper.app_id,
            keeper.bot,
            keeper.bees,
            &setup.self_logins,
            queue,
        );
        let load = LoadSetup {
            builder,
            queue: queue.clone(),
            admission: setup.admission,
            announced: setup.announced,
            senders,
            repositories: setup.repositories,
            sources: setup.sources,
            commands_since: setup.commands_since,
            tables: setup.tables,
            relay: setup.relay,
            sink,
            origin: setup.origin,
            priority,
        };
        let report = Arc::clone(report);
        let watch_log = watch_log.map(|open| async move { Arc::new(open.await) });
        tasks.spawn(async move {
            load_projects_after(watch_log, setup.loaded, load, move |line: &Report| {
                report(line);
            })
            .await;
        });
    }
    tasks
}

/// Runs the plane of `config` with the watch of `settings` until `stop` resolves.
///
/// In order, it checks the development runner setting with [`check_development_runner`] before
/// anything connects, builds the [`ProjectRoutes`] of `config.projects`, refusing a repository
/// two projects name, refuses to start with [`ServeError::Keeper`] when [`needs_keeper`] holds
/// and `config.apps` has no keeper, and with [`ServeError::GitHubLogin`] when a github provider
/// has no `apps.sign-in.client_id` ([`check_github_login`]), builds the client of GitHub's status
/// page from `config.github_status`, loads the webhook secret, and opens the SecretStore from
/// `config.secret_store`, failing with [`ServeError::SecretStore`] when its key cannot be read.
/// It then reads the App keys [`app_key_roles`] names with [`read_app_keys`], the keeper's when
/// there are projects and one needs the keeper or `apps.keeper` is set, the bee's when the
/// development runner is set, waiting while the database cannot be reached, builds the keeper
/// with [`build_keeper`], refusing to start with [`ServeError::Keeper`] when it cannot and a
/// project needs it, and the
/// bee's token client, reported unavailable when it cannot be built. It then builds the github
/// login providers' clients with [`github_login`], opens the delivery log when one is set, binds the listen address
/// and the API listener's and, when [`development_listen`] gives one, the development runner's,
/// printing one line on stderr for each address bound, serves the development `RunnerService`
/// there, serves [`routes`] on the listen address, spawns the host task, which waits for the
/// watch log and then runs [`host`], its API listener serving the Control API's services too once
/// a pool of its own, opened with [`plane::open_job_queue`], finds the queue's schema, and only
/// then starts the plane as [`plane::start`] does: while it waits for the leader lock it is a
/// standby, whose `/readyz` answers `503`, but it receives and serves the API all the same.
///
/// Once the settings refusals have passed, it starts the descent gate's first check, with
/// [`migrations::descend`] on floors built [`with_gate`](CodeFloors::with_gate) and the
/// binary's [`build_commit`](fn@crate::build_commit). The check waits while the database
/// cannot be reached or its migration ledger read, trying every second, with the `watch_log`
/// `waiting_to_open` line whenever the failure's class changes. Binding does not wait for it,
/// but every use of the database does: the App keys' read and the read of the Apps' own webhook
/// secrets, and the opens of the watch logs and of every job queue pool, so nothing reads or
/// writes the database before it passes, [`plane::start`] included, which then checks again
/// under the migration lock before it applies and once more after, answering from the same
/// floors' memo. A refusal of any of them stops `serve` with that error, as a failed start does.
///
/// Beside the host task it starts the trust loops with [`spawn_trust`], as the keeper App on
/// `config.github.api` ([`GITHUB_API`](mintswarm_github::GITHUB_API) by default), with the one
/// keeper token client that `reconcile`, `pin` and state-sync use too, the probe loops with
/// [`spawn_probes`], reading as the keeper and, when its key was read and its client builds, the
/// bee, each project held until a probe run passes and given one [`Report::ProbeOff`] line and
/// no loop without the keeper, and the plane
/// executor with [`spawn_executor`] once the job queue opens, which prunes the attempt log, folds
/// the job log's old attempts, polls GitHub's status page and runs `reconcile`,
/// `reconcile_pull`, `replan` and `pin` jobs, beside the assigner loop under `config.queue` and the job-log follower, and holds them until it returns.
/// The development `RunnerService` mints on `config.github.api` too, and derives the remotes it
/// tells runners on `config.github.git`, the host the registry reads runners' remotes on.
///
/// A delivery log that cannot be opened fails it with [`ServeError::DeliveryLog`]; once bound,
/// it says on stderr that it appends to the log.
///
/// Once it has bound, it makes the instance's running [`Totals`], which draw its
/// `service.instance.id`, and flushes them on a queue pool of their own every
/// [`FLUSH_INTERVAL`] and once on stop, each failure a [`Report::TotalsFlushFailed`] line.
///
/// A stop at any point returns `Ok` once the servers, the host task and the log writer have
/// stopped, within twice [`Limits::stop_deadline`] plus [`STOP_MARGIN`], and then the development
/// `RunnerService`, whose open `Connect` streams end with `UNAVAILABLE`, within [`RUNNER_STOP`]
/// more, and the running totals' task, which makes its stop flush, within [`TOTALS_STOP`]
/// more. An error from the start, the server, the host task or the log writer, or a lost lock
/// once leader, stops them the same way and returns the error.
pub async fn run(
    config: PlaneConfig,
    settings: ServeSettings,
    stop: impl Future<Output = ()> + Send,
) -> Result<(), ServeError> {
    let path = settings.log.clone();
    let open_log = move || path.as_deref().map(DeliveryLog::open).transpose();
    run_with_log(config, settings, open_log, stop).await
}

/// [`run`] with the delivery log `open_log` gives, `None` for none; `settings.log` is not read.
async fn run_with_log(
    config: PlaneConfig,
    settings: ServeSettings,
    open_log: impl FnOnce() -> Result<Option<DeliveryLog>, webhooks::LogError>,
    stop: impl Future<Output = ()> + Send,
) -> Result<(), ServeError> {
    let mut development = None;
    let mut totals = None;
    let result = serve_plane(
        config,
        settings,
        open_log,
        stop,
        &mut development,
        &mut totals,
    )
    .await;
    if let Some(development) = development {
        development.stop().await;
    }
    if let Some(totals) = totals {
        totals.stop().await;
    }
    result
}

/// [`run`] up to the development `RunnerService`'s stop: the service it starts, if any, is left
/// in `development`, and the running totals' task in `totals`, for [`run`] to stop.
async fn serve_plane(
    config: PlaneConfig,
    settings: ServeSettings,
    open_log: impl FnOnce() -> Result<Option<DeliveryLog>, webhooks::LogError>,
    stop: impl Future<Output = ()> + Send,
    development: &mut Option<DevelopmentTask>,
    totals_task: &mut Option<TotalsTask>,
) -> Result<(), ServeError> {
    check_development_runner(&config)?;
    let project_routes = ProjectRoutes::new(&config.projects).map_err(ServeError::Projects)?;
    let keeper_needed = needs_keeper(&config.projects);
    // The settings refusals, before anything connects.
    if keeper_needed && !config.apps.contains_key(&AppRole::Keeper) {
        return Err(ServeError::Keeper(AppKeyError::Absent {
            role: AppRole::Keeper,
        }));
    }
    check_github_login(&config)?;
    let status_page = StatusPageClient::new(config.github_status.endpoint.clone())
        .map_err(ServeError::StatusPage)?;
    let database = plane::database_config(&config.database)?;
    let floors = Arc::new(
        plane_source::code_floors(&config, settings.strict_code_floors)
            .map_err(ServeError::SourceRepository)?
            .with_gate(crate::build_commit()),
    );
    // The shared secret may be unset only when every role with an `apps` entry has its own.
    let shared = match webhooks::load_secret(&settings.secret, |var| std::env::var_os(var)).await {
        Ok(secret) => Some(secret),
        Err(webhooks::SecretError::Unset { .. }) if !shared_secret_needed(&config) => None,
        Err(error) => return Err(ServeError::Secret(error)),
    };
    // The App keys' read below and, once the API services resolve, the edge's read of the
    // sign-in App's client secret use it.
    let secret_store = PgSecretStore::open(
        &config.secret_store,
        &Tools::default(),
        KeyStoreEnv::from_process(),
    )
    .await
    .map_err(ServeError::SecretStore)?;
    // Pinned once: the App keys' read, the start and the wait below all race it.
    tokio::pin!(stop);
    // The descent gate's first check, which every use of the database below waits for; held
    // until `serve_plane` returns, which aborts it.
    let (passed_tx, passed) = watch::channel(false);
    let mut gate = JoinSet::new();
    gate.spawn(gate_task(database.clone(), Arc::clone(&floors), passed_tx));
    let roles = app_key_roles(&config);
    let mut keys = if roles.is_empty() {
        BTreeMap::new()
    } else {
        let pool = plane::open_pool(&database)?;
        let reading = gated(
            passed.clone(),
            read_app_keys(
                &pool,
                &secret_store,
                &config.apps,
                &roles,
                OPEN_INTERVAL,
                |error| write_report(&Report::StoreWaiting(chain(error))),
            ),
        );
        tokio::select! {
            keys = reading => keys,
            refused = gate_refused(&mut gate) => return Err(refused),
            // Nothing is bound yet, so there is nothing to stop.
            () = &mut stop => return Ok(()),
        }
    };
    // Only a role's own webhook secret is read from the database, so only then does the read
    // wait for the gate, and binding with it.
    let reading = read_webhook_secrets(&config, &database, &secret_store, shared, OPEN_INTERVAL);
    let reading = async {
        if reads_webhook_secrets(&config) {
            gated(passed.clone(), reading).await
        } else {
            reading.await
        }
    };
    let secrets = tokio::select! {
        secrets = reading => secrets?,
        refused = gate_refused(&mut gate) => return Err(refused),
        // Nothing is bound yet, so there is nothing to stop.
        () = &mut stop => return Ok(()),
    };
    let keeper = build_keeper(&config, keys.remove(&AppRole::Keeper))?;
    // Every bee client carries the token sources of the projects the plane serves, as the
    // keeper's does.
    let sources = token_sources_of(&config.projects);
    let bee_read = keys.remove(&AppRole::Bee);
    // The probe reads a bee installation with the bee's key when that key was read and its client
    // builds.
    let probe_bee = bee_read.as_ref().and_then(|read| {
        let entry = read.as_ref().ok()?;
        let app = config.apps.get(&AppRole::Bee)?;
        app_token_client(
            &config.github.api,
            AppRole::Bee,
            app,
            entry,
            Clock::system(),
            sources.clone(),
        )
        .ok()
        .map(|client| Arc::new(client.with_limit(plane_installation_permissions())))
    });
    let bee = bee_read.map(|read| {
        let built = read.and_then(|entry| {
            let app = config
                .apps
                .get(&AppRole::Bee)
                .ok_or(AppKeyError::Absent { role: AppRole::Bee })?;
            app_token_client(
                &config.github.api,
                AppRole::Bee,
                app,
                &entry,
                Clock::system(),
                sources,
            )
        });
        BeeTokens::from(built.map_err(MintError::AppKey))
    });
    let github = github_login(&config, keeper.as_ref().map(|keeper| &keeper.tokens))?;
    let availability =
        AvailabilitySetup::of(&config, keeper.as_ref().map(|keeper| &keeper.tokens))?;
    // Wakes each project's accepted-state loop, which `availability.on` starts.
    let accepted_hook = availability.accepted_pushes();
    // Each project's probe rerun signal, given by its location pushes and installation events.
    let reruns = ProbeReruns::new(&config.projects);
    let installation_changes = Some(installation_reruns(
        availability.installation_changes(&database)?,
        &reruns,
    ));
    let authorisation_revoked = authorisation_revoked(&config, &secret_store, &database)?;
    let membership_changes = membership_changes(&config, &database)?;
    let echo_links = echo_links(&config, &database)?;
    let log = open_log().map_err(ServeError::DeliveryLog)?;
    let open = gated(
        passed.clone(),
        plane::open_watch_log(&database, OPEN_INTERVAL, |error| {
            write_report(&Report::StoreWaiting(chain(error)));
        })?,
    );
    // The plane events' own watch log: the host's open reports the wait already.
    let open_plane_events = gated(
        passed.clone(),
        plane::open_watch_log(&database, OPEN_INTERVAL, |_| {})?,
    );
    // Every locked transaction of the plane's queues and DAGs reports its lock wait here, under
    // the lock, so the report only sends it on; this task writes the lines outside the lock.
    // Held until `serve_plane` returns.
    let (lock_report, _lock_writer) = lock_wait_writer();
    let open_queue = gated(
        passed.clone(),
        plane::open_job_queue(&database, OPEN_INTERVAL, |error| {
            write_report(&Report::QueueWaiting(chain(error)));
        })?,
    );
    // Each project's priority scores, knee and guard order its runner takes and assigner passes.
    let priority = config.priority.clone();
    let queue_report = lock_report.clone();
    let open_queue = async move {
        open_queue
            .await
            .with_priority(priority)
            .with_lock_report(queue_report)
    };
    // The API listener's pool, under the same priority settings, so a session's take charges
    // and its directive read ranks as a runner take does: the executor's queue reports the wait
    // already.
    let open_reads = gated(
        passed.clone(),
        plane::open_job_queue(&database, OPEN_INTERVAL, |_| {})?,
    );
    let api_priority = config.priority.clone();
    let reads_report = lock_report.clone();
    let open_reads = async move {
        open_reads
            .await
            .with_priority(api_priority)
            .with_lock_report(reads_report)
    };
    let listener = webhooks::bind(config.listen)
        .await
        .map_err(ServeError::Listen)?;
    let api_listener = webhooks::bind(settings.api_listen)
        .await
        .map_err(ServeError::Listen)?;
    let development_listener = match development_listen(&config) {
        Some(addr) => Some(webhooks::bind(addr).await.map_err(ServeError::Listen)?),
        None => None,
    };
    let addr = listener.local_addr().unwrap_or(config.listen);
    let api_addr = api_listener.local_addr().unwrap_or(settings.api_listen);
    eprintln!("mintswarm-server serve: listening on http://{addr}");
    eprintln!("mintswarm-server serve: serving the API on http://{api_addr}");
    if let Some(warning) = config.installation.webhook_warning() {
        tracing::warn!("{warning}");
    }
    if let Some(warning) = web_sign_in_warning(&config) {
        tracing::warn!("{warning}");
    }
    if let Some(log) = &log {
        eprintln!(
            "mintswarm-server serve: appending deliveries to {}",
            log.path().display()
        );
    }
    // Stopped by `run` once the rest of the plane has stopped, on every exit below.
    *development = match (development_listener, development_project(&config)) {
        (Some(listener), Some(project)) => Some(spawn_development_runner(
            project?.clone(),
            bee.unwrap_or_else(|| {
                BeeTokens::Unavailable(MintError::AppKey(AppKeyError::Absent {
                    role: AppRole::Bee,
                }))
            }),
            &config.github.git,
            listener,
            // The head shapes' own queue: the executor's queue reports the wait already.
            {
                let open = gated(
                    passed.clone(),
                    plane::open_job_queue(&database, OPEN_INTERVAL, |_| {})?,
                );
                async move { open.await.with_lock_report(lock_report) }
            },
        )),
        _ => None,
    };
    // This instance's running totals, under the `service.instance.id` they draw, flushed on
    // their own queue's pool from now on and once more when `run` stops the task.
    let totals = Arc::new(Totals::new());
    // Every GitHub request this process makes from here on is timed into them, and every poll
    // of the status poll, the probe loops and the trust loops is counted in them. Only `serve`
    // installs an observer, so the runner's and the other subcommands' requests are not timed.
    observe::install(Arc::new(TotalsObserver::new(Arc::clone(&totals))));
    let polls = Polls::new(Arc::clone(&totals));
    *totals_task = Some(spawn_totals(
        Arc::clone(&totals),
        gated(
            passed.clone(),
            plane::open_job_queue(&database, OPEN_INTERVAL, |_| {})?,
        ),
    ));

    let (receiver, deliveries, mut writer) = match log {
        Some(log) => {
            let (receiver, deliveries, writer) = Receiver::logged(secrets, settings.limits, log);
            (receiver, deliveries, Some(writer))
        }
        None => {
            let (receiver, deliveries) = Receiver::channel(secrets, settings.limits);
            (receiver, deliveries, None)
        }
    };
    let (readiness_tx, readiness) = watch::channel(Readiness::default());
    let (shutdown, shutdown_rx) = oneshot::channel::<()>();
    let names = CookieNames::of(&config.installation);
    let proxies = proxy_providers(&config.providers);
    let edge = Edge::pending(
        &config.installation.public_origin,
        &settings.api_origins,
        names,
    )
    .with_proxies(proxies.clone());
    let mut server = tokio::spawn(
        axum::serve(
            listener,
            routes(readiness, receiver.clone())
                .merge(auth_edge::router(edge.clone()))
                // The proxy routes read the connection's peer address.
                .into_make_service_with_connect_info::<SocketAddr>(),
        )
        .with_graceful_shutdown(async move {
            let _ = shutdown_rx.await;
        })
        .into_future(),
    );
    let self_logins = settings.self_logins.clone();
    let senders = ProjectSenders::new(
        Senders::new(&Trust::default(), settings.self_logins),
        project_routes,
    );
    // With the keeper, permissions on the tracking trackers are read through the collaborator
    // permission cache; without it every permission is unknown, which trusts no one.
    let senders = match &keeper {
        Some(keeper) => {
            let reader =
                InstallationPermissionReader::new(&config.github.api, Arc::clone(&keeper.tokens))
                    .with_retry(RetryPolicy::default());
            let cache = TrustPermissionCache::new(
                plane::open_pool(&database)?,
                Arc::new(reader),
                system_clock(),
            );
            senders.with_permissions(Arc::new(cache), &config.projects)
        }
        None => senders,
    };
    // Held until `run` returns, which aborts the loops still retrying.
    let admission = ProjectAdmission::default();
    // Each project's settings location and the wake of its trust loop, marked by settings pushes.
    let marks = SettingsMarks::default();
    // Made before the trust and probe loops, so an id sent before the job queue opens waits here.
    let (loaded_sender, loaded_ids) = mpsc::unbounded_channel();
    let loaded = LoadedOnce::new(loaded_sender, admission.clone());
    let tables = Tables::default();
    let (relay, drain) = DeliveryRelay::new(
        tables.hand_offs.clone(),
        tables.swept.clone(),
        RELAY_CAPACITY,
    );
    let _trust = match &keeper {
        Some(keeper) => spawn_trust(
            &config.github.api,
            &config.projects,
            &app_pairs(&config.apps),
            &senders,
            &admission,
            &marks,
            &loaded,
            &polls,
            &keeper.tokens,
            &keeper.bot,
            &keeper.bees,
            write_report,
        ),
        // Without the keeper no project has a code repository to read its trust from.
        None => {
            for project in &config.projects {
                write_report(&no_repository(project));
            }
            JoinSet::new()
        }
    };
    // Held until `run` returns, which aborts the probe loops: one per project, beside its trust
    // loop, on every instance.
    let _probes = match &keeper {
        Some(keeper) => {
            let mut apps = vec![(AppRole::Keeper, Arc::clone(&keeper.tokens))];
            if let Some(bee) = probe_bee {
                apps.push((AppRole::Bee, bee));
            }
            let host = Arc::new(GitHubProbeHost::new(
                GitHubPinHost::new(
                    &config.github.api,
                    Arc::clone(&keeper.tokens),
                    keeper.bot.clone(),
                ),
                apps,
            ));
            spawn_probes(
                &config.projects,
                &host,
                &app_pairs(&config.apps),
                &admission,
                &reruns,
                &loaded,
                &polls,
                write_report,
            )
        }
        None => {
            for project in &config.projects {
                write_report(&probe_off(project));
            }
            JoinSet::new()
        }
    };
    let reads = keeper.as_ref().map(|keeper| {
        Arc::new(GitHubReconcileReads::new(
            &config.github.api,
            Arc::clone(&keeper.tokens),
            keeper.bot.clone(),
        ))
    });
    let repositories: HashMap<ProjectId, String> = config
        .projects
        .iter()
        .filter_map(|project| {
            tracked_repository(project).map(|repository| (project.id().clone(), repository))
        })
        .collect();
    // Each project's sources, resolved once at start with the keeper's token client: parents are
    // read only for a project that names a source tracker, and a project whose read fails is
    // left off until serve starts again.
    let sources = match &keeper {
        Some(keeper) => {
            let parents = TokenParents::new(
                Arc::clone(&keeper.tokens),
                &config.github.api,
                RetryPolicy::default(),
                keeper.bot.clone(),
            );
            project_sources(&config.projects, &parents).await
        }
        None => ResolvedProjectSources::new(),
    };
    // The keeper files submitted tickets in each project's tracked repository; without the
    // keeper every filer is none, and a submit is `TRACKER_FAILED`, as it is for a project whose
    // sources could not be resolved.
    let filers = KeeperFilers::new(
        &config.github.api,
        RetryPolicy::default(),
        repositories
            .iter()
            .map(|(project, repository)| (project.clone(), repository.clone()))
            .collect::<BTreeMap<_, _>>(),
    );
    let filers = match &keeper {
        Some(keeper) => filers.with_keeper(
            Arc::clone(&keeper.tokens),
            keeper.app_id,
            keeper.bot.clone(),
            keeper.bees.clone(),
            sources
                .iter()
                .filter_map(|(project, resolved)| {
                    Some((project.clone(), resolved.as_ref().ok()?.clone()))
                })
                .collect(),
        ),
        None => filers,
    };
    let tracked = config
        .projects
        .iter()
        .filter_map(|project| {
            let repository = repositories.get(project.id())?.clone();
            Some((project.id().clone(), tracked(project, repository)?))
        })
        .collect();
    let state_sync = StateSyncSetup {
        tables,
        relay: relay.clone(),
        drain,
        loaded: loaded_ids,
        announced: loaded.clone(),
        admission: admission.clone(),
        repositories: tracked,
        sources,
        commands_since: config.approvals.since.clone(),
        keeper: keeper.clone(),
        self_logins,
        api_base: config.github.api.clone(),
        reads: reads.clone(),
        origin: plane_writer(&totals),
    };
    let pins = PinSetup {
        host: keeper.map(|keeper| {
            Arc::new(GitHubPinHost::new(
                &config.github.api,
                keeper.tokens,
                keeper.bot,
            ))
        }),
        projects: config.projects.clone(),
        apps: app_pairs(&config.apps),
    };
    let team_reads = reads.clone();
    let reconcile = ReconcileSetup {
        admission: admission.clone(),
        senders: senders.clone(),
        projects: repositories,
        sources: config
            .projects
            .iter()
            .map(|project| (project.id().clone(), ProjectSources::of(project)))
            .collect(),
        reads,
        factory: factory_logins(&config.apps),
    };
    // Held until `run` returns, which aborts the executor and its running jobs.
    let _executor = spawn_executor(
        open_queue,
        database.clone(),
        config.github_status.clone(),
        config.queue.clone(),
        config.github.git.clone(),
        plane_writer(&totals),
        HandlerSetup {
            status_page,
            reconcile,
            pins,
            state_sync,
            plane_events: Some(OpenWatchLog(Box::pin(open_plane_events))),
            polls,
        },
        write_report,
    );
    let services = {
        let admission = admission.clone();
        let git = config.github.git.clone();
        let providers = config.providers.clone();
        let installation = config.installation.clone();
        let sign_in = SignInSecret::of(&config);
        let oidc_config = config.clone();
        async move {
            let queue = open_reads.await;
            let code_client = match &github {
                Some(_) => sign_in.code_client(&secret_store, &queue).await,
                None => None,
            };
            let links = match (&github, sign_in.app_id) {
                (Some(_), Some(app_id)) => Some(GitHubLinks::new(
                    secret_store.clone(),
                    app_id,
                    code_client.clone(),
                )),
                _ => None,
            };
            let oidc = oidc_login(&oidc_config, &secret_store, &queue).await;
            let github = github.map(|github| github.on(&queue));
            let reads_queue = queue.clone();
            let mut services =
                api_services(queue, admission, git, filers, &providers, github.clone());
            if let Some(oidc) = oidc {
                services.auth = AuthServiceImpl::serving_oidc(
                    reads_queue.pool().clone(),
                    &providers,
                    github,
                    oidc,
                    system_clock(),
                );
            }
            if let Some(links) = links {
                services.auth = services.auth.with_links(links);
            }
            services.auth = services.auth.with_admin_window(installation.admin_window);
            services.auth = services.auth.with_accepted_states(
                availability.accepted_states(reads_queue.pool().clone(), &oidc_config),
            );
            let availability = Arc::new(availability.on(
                &reads_queue,
                &services.auth,
                &oidc_config,
                &secret_store,
            ));
            services.observe = services
                .observe
                .with_availability(Arc::clone(&availability));
            services.attention = services.attention.with_caller(availability);
            if let Some(team_reads) = team_reads {
                services.attention = services.attention.with_teams(team_reads);
            }
            edge.serve(services.auth.web_sign_in(installation, code_client));
            services
        }
    };
    let mut host = tokio::spawn(host_when_open(
        open,
        senders,
        deliveries,
        ApiListener::with_api(api_listener, services)
            .with_origins(settings.api_origins)
            .with_session_cookie(names.session)
            .with_proxy_headers(proxies.into_iter().map(|(_, proxy)| proxy).collect()),
        settings.retention,
        IngestHooks {
            relay: Some(relay),
            installation_changes,
            authorisation_revoked,
            membership_changes,
            settings_pushes: Some(both(location_pushes(&marks, &reruns), accepted_hook)),
            echo_links,
        },
        write_report,
    ));

    // The leader lock's connection and the migrations wait for the gate's first check too.
    let start = gated(
        passed.clone(),
        plane::start(
            &database,
            &config.projects,
            &readiness_tx,
            Intervals::default(),
            &*floors,
        ),
    );
    let started = tokio::select! {
        started = start => Ok(started),
        refused = gate_refused(&mut gate) => Err(Early::Gate(refused)),
        () = &mut stop => Err(Early::Stop),
        served = &mut server => Err(Early::Server(served)),
        hosted = &mut host => Err(Early::Host(hosted)),
        ended = log_ended(&mut writer) => Err(Early::Log(ended)),
    };
    let mut leader = match started {
        Ok(Ok(leader)) => leader,
        Ok(Err(error)) => {
            let result = Err(ServeError::from(error));
            return finish(
                Task::Running(server),
                shutdown,
                &receiver,
                Task::Running(host),
                Log::of(writer, None),
                None,
                result,
            )
            .await;
        }
        Err(early) => {
            let (server, host, ended, result) = early.split(server, host);
            let log = Log::of(writer, ended);
            return finish(server, shutdown, &receiver, host, log, None, result).await;
        }
    };
    let ended = tokio::select! {
        () = &mut stop => Early::Stop,
        () = leader.lost() => Early::LeaderLost,
        refused = gate_refused(&mut gate) => Early::Gate(refused),
        served = &mut server => Early::Server(served),
        hosted = &mut host => Early::Host(hosted),
        ended = log_ended(&mut writer) => Early::Log(ended),
    };
    let (server, host, ended, result) = ended.split(server, host);
    finish(
        server,
        shutdown,
        &receiver,
        host,
        Log::of(writer, ended),
        Some(leader),
        result,
    )
    .await
}

/// What ended `serve`'s wait before [`finish`]: the stop, a lost lock, the descent gate's
/// refusal, or a task that ended.
enum Early {
    Stop,
    LeaderLost,
    Gate(ServeError),
    Server(Result<io::Result<()>, JoinError>),
    Host(Result<Result<(), ServeError>, JoinError>),
    Log(webhooks::ServeError),
}

/// The server and host tasks, the log writer's end and the result [`finish`] gets.
type Split = (
    Task<io::Result<()>>,
    Task<Result<(), ServeError>>,
    Option<webhooks::ServeError>,
    Result<(), ServeError>,
);

impl Early {
    /// What [`finish`] gets after this end, with the `server` and `host` tasks: the one that
    /// ended as finished, the log writer's end, and `Err(LeaderLost)` for a lost lock.
    fn split(
        self,
        server: JoinHandle<io::Result<()>>,
        host: JoinHandle<Result<(), ServeError>>,
    ) -> Split {
        let (server, host) = (Task::Running(server), Task::Running(host));
        match self {
            Self::Stop => (server, host, None, Ok(())),
            Self::LeaderLost => (server, host, None, Err(ServeError::LeaderLost)),
            Self::Gate(refused) => (server, host, None, Err(refused)),
            Self::Server(served) => (Task::Finished(served), host, None, Ok(())),
            Self::Host(hosted) => (server, Task::Finished(hosted), None, Ok(())),
            Self::Log(ended) => (server, host, Some(ended), Ok(())),
        }
    }
}

/// Runs the descent gate of `floors` on the database of `database` for `serve`, and sends `true`
/// on `passed` once it passes, then pends for good, holding `passed`; it returns only with the
/// gate's refusal.
///
/// While the database cannot be connected or its migration ledger read, or a statement gets no
/// answer, it tries again every [`OPEN_INTERVAL`], and from its second failed try on writes a
/// [`Report::StoreWaiting`] line whenever the failure's class changes. It reads nothing of the
/// source repository until the ledger has been read, so the wait spends no read.
async fn gate_task<M: MergeReads + 'static>(
    database: plane::Config,
    floors: Arc<CodeFloors<M>>,
    passed: watch::Sender<bool>,
) -> ApplyError {
    let mut failed = false;
    let mut reported = None;
    loop {
        match migrations::descend(&database, &floors).await {
            Ok(()) => {
                let _ = passed.send(true);
                return std::future::pending().await;
            }
            Err(
                error @ (ApplyError::Connect { .. }
                | ApplyError::Lock { .. }
                | ApplyError::Ledger { .. }
                | ApplyError::Unanswered { .. }),
            ) => {
                let class = std::mem::discriminant(&error);
                if failed && reported != Some(class) {
                    reported = Some(class);
                    write_report(&Report::StoreWaiting(chain(&error)));
                }
                failed = true;
            }
            Err(refused) => return refused,
        }
        tokio::time::sleep(OPEN_INTERVAL).await;
    }
}

/// Resolves once the descent gate's task has ended, with its refusal as `serve`'s error.
async fn gate_refused(gate: &mut JoinSet<ApplyError>) -> ServeError {
    match gate.join_next().await {
        Some(Ok(refused)) => ServeError::Start(StartError::Migrate(refused)),
        Some(Err(_)) | None => ServeError::Watch {
            reason: "the descent gate's task failed",
            source: None,
        },
    }
}

/// `open` once the descent gate has passed, as `passed` says; never when it refused.
async fn gated<F: Future>(mut passed: watch::Receiver<bool>, open: F) -> F::Output {
    if passed.wait_for(|passed| *passed).await.is_err() {
        // The gate's task ended without passing, which `serve` reads as its refusal.
        std::future::pending::<()>().await;
    }
    open.await
}

/// Whether `serve` reads an App's own webhook secret, the one start read that, beside the App
/// keys, waits for the database before binding.
fn reads_webhook_secrets(config: &PlaneConfig) -> bool {
    config.apps.values().any(|app| app.webhook_secret.is_some())
}

/// Resolves once the log writer has ended, with why; never without a log.
async fn log_ended(writer: &mut Option<Writer>) -> webhooks::ServeError {
    match writer {
        Some(writer) => writer.ended().await,
        None => std::future::pending().await,
    }
}

/// The delivery log's writer as [`finish`] gets it.
enum Log {
    /// `serve` runs without a delivery log.
    Off,
    /// The writer still runs.
    Running(Writer),
    /// The writer ended while `serve` ran, for this reason.
    Ended(webhooks::ServeError),
}

impl Log {
    /// The log of `writer`, which has ended when `ended` gives why.
    fn of(writer: Option<Writer>, ended: Option<webhooks::ServeError>) -> Self {
        match (ended, writer) {
            (Some(ended), _) => Self::Ended(ended),
            (None, Some(writer)) => Self::Running(writer),
            (None, None) => Self::Off,
        }
    }
}

/// Serves the development `RunnerService` of `project`, whose remotes are on the git host `git`,
/// on `listener`, after printing its address, minting with `tokens`, the bee's token client built
/// once from its SecretStore entry or why there is none, recording the pushed heads runners report in the
/// project's [`PgHeadShapes`] and storing the runners' `Telemetry` samples in a
/// [`PgTelemetrySink`], both on the queue `open_queue` opens; it serves once that queue is open.
/// A server that stops with an error says so on stderr.
fn spawn_development_runner(
    project: ProjectRecord,
    tokens: BeeTokens,
    git: &GitHost,
    listener: TcpListener,
    open_queue: impl Future<Output = PgJobQueue> + Send + 'static,
) -> DevelopmentTask {
    if let Ok(addr) = listener.local_addr() {
        eprintln!("mintswarm-server serve: serving the development RunnerService on http://{addr}");
    }
    if let BeeTokens::Unavailable(error) = &tokens {
        write_report(&Report::RunnerTokensUnavailable(chain(error)));
    }
    let (stop, stop_rx) = watch::channel(false);
    let git = git.clone();
    let task = tokio::spawn(async move {
        let queue = tokio::select! {
            queue = open_queue => queue,
            () = runner_service::stopped(stop_rx.clone()) => return,
        };
        let telemetry = Arc::new(PgTelemetrySink::new(queue.clone()));
        let head_shapes = Arc::new(PgHeadShapes::new(queue, project.id().clone()));
        let service = DevelopmentRunnerService::new(
            project,
            &git,
            tokens,
            head_shapes,
            telemetry,
            stop_rx.clone(),
        );
        let served =
            runner_service::serve_grpc(listener, service, runner_service::stopped(stop_rx)).await;
        if let Err(error) = served {
            eprintln!(
                "mintswarm-server serve: the development RunnerService stopped: {}",
                chain(&error)
            );
        }
    });
    DevelopmentTask { stop, task }
}

/// A spawned task, still running or already joined; a joined one is never awaited again.
enum Task<T> {
    Running(JoinHandle<T>),
    Finished(Result<T, JoinError>),
}

/// The one exit of [`run`]. It sends `shutdown`, waits for a running server within
/// [`Limits::stop_deadline`], closes the queue, and waits for a running host task, and for a
/// running log writer after sending it its stop item, within one more plus [`STOP_MARGIN`]. A
/// host task still running then is aborted; a log writer still running is reported as
/// [`Report::LogWriterTimeout`] and fails the stop with [`ServeError::LogWriter`]. It then drops
/// `leader`, and gives `result`, else the log writer's error, else the server's, else the host's.
/// A task that had already finished ended early, which is an error.
async fn finish(
    server: Task<io::Result<()>>,
    shutdown: oneshot::Sender<()>,
    receiver: &Receiver,
    host: Task<Result<(), ServeError>>,
    log: Log,
    leader: Option<Leader>,
    result: Result<(), ServeError>,
) -> Result<(), ServeError> {
    let deadline = receiver.limits().stop_deadline();
    let _ = shutdown.send(());
    let served = match server {
        Task::Running(handle) => match tokio::time::timeout(deadline, handle).await {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(served) => Err(server_error(served)),
            // Requests still open at the deadline are left; the process is stopping.
            Err(_) => Ok(()),
        },
        Task::Finished(served) => Err(server_error(served)),
    };
    receiver.close_queue();
    let bound = Instant::now() + deadline + STOP_MARGIN;
    let hosted = async {
        match host {
            Task::Running(mut handle) => match tokio::time::timeout_at(bound, &mut handle).await {
                Ok(hosted) => host_result(hosted),
                Err(_) => {
                    handle.abort();
                    Ok(())
                }
            },
            Task::Finished(Ok(Ok(()))) => Err(ServeError::Watch {
                reason: "the host task ended early",
                source: None,
            }),
            Task::Finished(hosted) => host_result(hosted),
        }
    };
    let logged = async {
        match log {
            Log::Off => Ok(()),
            Log::Ended(error) => Err(ServeError::LogWriter(error)),
            Log::Running(writer) => {
                let drained = tokio::time::timeout_at(bound, async {
                    receiver.stop_log().await;
                    writer.finished().await
                })
                .await;
                match drained {
                    Ok(finished) => finished.map_err(ServeError::LogWriter),
                    Err(_) => {
                        write_report(&Report::LogWriterTimeout);
                        Err(ServeError::LogWriter(webhooks::ServeError::Writer {
                            reason: "it did not drain its queue in time",
                        }))
                    }
                }
            }
        }
    };
    let (hosted, logged) = tokio::join!(hosted, logged);
    drop(leader);
    result.and(logged).and(served).and(hosted)
}

/// The result of a host task that was joined.
fn host_result(hosted: Result<Result<(), ServeError>, JoinError>) -> Result<(), ServeError> {
    hosted.unwrap_or_else(|_| {
        Err(ServeError::Watch {
            reason: "the host task failed",
            source: None,
        })
    })
}

/// The error of a server task that ended.
fn server_error(served: Result<io::Result<()>, JoinError>) -> ServeError {
    match served {
        Ok(Ok(())) => ServeError::Serve {
            reason: "it ended without being stopped",
            source: None,
        },
        Ok(Err(source)) => ServeError::Serve {
            reason: "an I/O error",
            source: Some(source),
        },
        Err(_) => ServeError::Serve {
            reason: "its task failed",
            source: None,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::{Arc, Mutex, PoisonError};
    use std::time::{Duration, SystemTime};

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use hmac::{Hmac, KeyInit, Mac};
    use mintswarm_core::projects::ProjectRoutes;
    use mintswarm_core::watch::{
        AppendOutcome, Cursor, Filter, MemoryWatchLog, Page, ProjectSenders, Pruned, Retention,
        Senders, StoreFailure, WatchError, WatchLog,
    };
    use mintswarm_proto::watch::v1::WatchEvent;
    use sha2::Sha256;
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;
    use tokio::task::JoinHandle;
    use tokio::time::Instant;
    use tower::ServiceExt;
    use uuid::Uuid;

    use super::{
        ApiListener, IngestHooks, Log, Lost, Report, STOP_MARGIN, ServeError, ServeSettings, Task,
        code_repositories, finish, host, host_when_open, run_with_log, tracked,
    };
    use crate::webhooks::{self, DeliveryLog, Limits, Receiver, Secret, SecretSource};

    /// A minimal `mintswarm.yaml` with `extra` appended.
    fn plane_config(extra: &str) -> mintswarm_config::PlaneConfig {
        mintswarm_config::load_plane_config(
            &format!("listen: 127.0.0.1:8080\ndatabase:\n  url: postgres://db/m\nsecret_store:\n  key:\n    store: file\n    service: mintswarm-secret-store\n    account: plane\n{extra}"),
            |_| None,
        )
        .expect("the config loads")
    }

    #[test]
    fn the_factory_logins_are_the_bee_s_and_the_keeper_s_not_the_envoy_s() {
        use super::factory_logins;
        use mintswarm_domain::tracker::Login;
        let apps = "apps:\n  bee: { slug: acme-bee, id: 1, private_key: bee-key }\n  keeper: { slug: acme-keeper, id: 2, private_key: keeper-key }\n  sign-in: { slug: acme, id: 3, client_id: Iv1, webhook_secret: acme-webhook-secret }\n";
        assert_eq!(
            factory_logins(&plane_config(apps).apps),
            vec![
                Login("acme-bee[bot]".to_owned()),
                Login("acme-keeper[bot]".to_owned()),
            ]
        );
        assert!(factory_logins(&plane_config("").apps).is_empty());
    }

    #[test]
    fn the_shared_secret_is_needed_only_for_a_role_without_its_own() {
        use super::shared_secret_needed;
        assert!(!shared_secret_needed(&plane_config("")), "no apps");
        let sign_in = "  sign-in: { slug: acme, id: 3, client_id: Iv1, webhook_secret: acme-webhook-secret }\n";
        assert!(
            !shared_secret_needed(&plane_config(&format!("apps:\n{sign_in}"))),
            "sign-in alone with an entry"
        );
        let bare = "  bee: { slug: acme-bee, id: 1, private_key: bee-key }\n  keeper: { slug: acme-keeper, id: 2, private_key: keeper-key }\n";
        assert!(
            shared_secret_needed(&plane_config(&format!("apps:\n{bare}{sign_in}"))),
            "bee and keeper without entries"
        );
        let all = "  bee: { slug: acme-bee, id: 1, private_key: bee-key, webhook_secret: bee-hook }\n  keeper: { slug: acme-keeper, id: 2, private_key: keeper-key, webhook_secret: keeper-hook }\n";
        assert!(
            !shared_secret_needed(&plane_config(&format!("apps:\n{all}{sign_in}"))),
            "all roles with entries"
        );
    }

    #[test]
    fn code_repositories_are_the_github_ones_in_order() {
        let config = plane_config(
            "installation:
  config_repository: acme/widgets
projects:
  - project_id: widgets
    repositories:
      - repo_key: acme--widgets
        repo: acme/widgets
        work_branch: main
      - repo_key: acme--gadgets
        repo: Acme/Gadgets
        work_branch: trunk
    trackers:
      - tracker_key: acme--widgets
        repo: acme/widgets
        mapping: default
    locations:
      definitions:
        repo: acme/widgets
        ref: main
        path: .mintswarm
      settings:
        repo: acme/settings
        ref: mintswarm-settings
        path: ''
    decision_tracker: acme--widgets
",
        );
        assert_eq!(
            code_repositories(&config.projects[0]),
            ["acme/widgets", "Acme/Gadgets"]
        );
    }

    /// A project entry `id` of one repository `repo`, with `required_ci` appended to it.
    fn one_repository_project(id: &str, repo: &str, required_ci: &str) -> String {
        let key = repo.replace('/', "--");
        format!(
            "  - project_id: {id}
    repositories:
      - repo_key: {key}
        repo: {repo}
        work_branch: main
{required_ci}    trackers:
      - tracker_key: {key}
        repo: {repo}
        mapping: default
    locations:
      definitions:
        repo: {repo}
        ref: main
        path: .mintswarm
      settings:
        repo: acme/settings
        ref: mintswarm-settings
        path: ''
    decision_tracker: {key}
"
        )
    }

    #[test]
    fn tracked_takes_the_required_ci_of_the_setup_or_its_default() {
        let config = plane_config(&format!(
            "installation:\n  config_repository: acme/widgets\nprojects:\n{}{}",
            one_repository_project("widgets", "acme/widgets", "        required_ci: [ci]\n"),
            one_repository_project("gadgets", "acme/gadgets", ""),
        ));
        let listed =
            tracked(&config.projects[0], "acme/widgets".to_owned()).expect("a code repository");
        assert_eq!(listed.required_ci, ["ci"]);
        assert_eq!(listed.work_branch.0, "main");
        let defaulted =
            tracked(&config.projects[1], "acme/gadgets".to_owned()).expect("a code repository");
        assert_eq!(defaulted.required_ci, ["gates"]);
    }

    const LIMITS: Limits = Limits {
        in_flight: 4,
        queued: 4,
        read_timeout: Duration::from_secs(2),
    };

    /// A server task that ends once shut down, and a receiver told when it has.
    fn server() -> (
        JoinHandle<io::Result<()>>,
        oneshot::Sender<()>,
        oneshot::Receiver<()>,
    ) {
        let (shutdown, shut) = oneshot::channel::<()>();
        let (ended, ended_rx) = oneshot::channel();
        let task = tokio::spawn(async move {
            let _ = shut.await;
            let _ = ended.send(());
            Ok(())
        });
        (task, shutdown, ended_rx)
    }

    /// A receiver, and a host task waiting for a store that never opens, with a receiver told
    /// when the task has ended.
    async fn waiting_host() -> (
        Receiver,
        JoinHandle<Result<(), ServeError>>,
        oneshot::Receiver<()>,
    ) {
        let secret = Secret::new(b"secret".to_vec()).expect("a secret");
        let (receiver, deliveries) = Receiver::channel(secret, LIMITS);
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let retention = Retention::new(Duration::from_secs(60), 10).expect("valid");
        let (ended, ended_rx) = oneshot::channel();
        let host = tokio::spawn(async move {
            let hosted = host_when_open(
                std::future::pending::<MemoryWatchLog>(),
                ProjectSenders::new(Senders::default(), ProjectRoutes::default()),
                deliveries,
                ApiListener::watch_only(listener),
                retention,
                IngestHooks::default(),
                |_| {},
            )
            .await;
            let _ = ended.send(());
            hosted
        });
        (receiver, host, ended_rx)
    }

    #[tokio::test(start_paused = true)]
    async fn a_failed_start_ends_a_host_waiting_for_the_store_in_time() {
        let (receiver, host, mut host_ended) = waiting_host().await;
        let (server, shutdown, _) = server();
        let started = Instant::now();
        let result = finish(
            Task::Running(server),
            shutdown,
            &receiver,
            Task::Running(host),
            Log::Off,
            None,
            Err(ServeError::LeaderLost),
        )
        .await;
        assert!(matches!(result, Err(ServeError::LeaderLost)), "{result:?}");
        assert!(started.elapsed() <= LIMITS.stop_deadline() * 2 + STOP_MARGIN);
        assert!(host_ended.try_recv().is_ok(), "the host task ended");
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_that_ended_early_gives_its_error_and_the_host_ends() {
        let (receiver, host, mut host_ended) = waiting_host().await;
        let (shutdown, _shut) = oneshot::channel();
        let result = finish(
            Task::Finished(Ok(Err(io::Error::other("a test error")))),
            shutdown,
            &receiver,
            Task::Running(host),
            Log::Off,
            None,
            Ok(()),
        )
        .await;
        assert!(
            matches!(
                result,
                Err(ServeError::Serve {
                    source: Some(_),
                    ..
                })
            ),
            "{result:?}"
        );
        assert!(host_ended.try_recv().is_ok(), "the host task ended");
    }

    #[tokio::test(start_paused = true)]
    async fn a_host_that_ended_early_gives_its_error_and_the_server_stops() {
        let secret = Secret::new(b"secret".to_vec()).expect("a secret");
        let (receiver, _deliveries) = Receiver::channel(secret, LIMITS);
        let (server, shutdown, mut server_ended) = server();
        let result = finish(
            Task::Running(server),
            shutdown,
            &receiver,
            Task::Finished(Ok(Err(ServeError::StoreRecreated))),
            Log::Off,
            None,
            Ok(()),
        )
        .await;
        assert!(
            matches!(result, Err(ServeError::StoreRecreated)),
            "{result:?}"
        );
        assert!(server_ended.try_recv().is_ok(), "the server was shut down");
    }

    /// A store error classed as one to retry.
    #[derive(Debug, thiserror::Error)]
    #[error("a transient store error")]
    struct Transient;

    /// A [`MemoryWatchLog`] whose appends always fail with [`Transient`].
    #[derive(Default)]
    struct Retrying(MemoryWatchLog);

    fn transient<T>(result: Result<T, WatchError>) -> Result<T, Transient> {
        result.map_err(|_| Transient)
    }

    impl WatchLog for Retrying {
        type Error = Transient;

        fn failure(_: &Transient) -> StoreFailure {
            StoreFailure::Retry
        }

        async fn append(
            &self,
            _: WatchEvent,
            _: Vec<u8>,
            _: Option<String>,
            _: SystemTime,
        ) -> Result<AppendOutcome, Transient> {
            Err(Transient)
        }

        fn epoch(&self) -> Uuid {
            self.0.epoch()
        }

        async fn read_after(
            &self,
            after: Option<Cursor>,
            filter: &Filter,
            limit: usize,
            include_payload: bool,
        ) -> Result<Page, Transient> {
            transient(
                self.0
                    .read_after(after, filter, limit, include_payload)
                    .await,
            )
        }

        async fn head(&self) -> Result<Option<Cursor>, Transient> {
            transient(self.0.head().await)
        }

        async fn oldest(&self) -> Result<Option<Cursor>, Transient> {
            transient(self.0.oldest().await)
        }

        async fn prune(&self, retention: &Retention, now: SystemTime) -> Result<Pruned, Transient> {
            transient(self.0.prune(retention, now).await)
        }
    }

    /// A signed `issues` delivery `delivery` to the keeper's path.
    fn signed(delivery: &str) -> Request<Body> {
        let body = br#"{"action":"opened","sender":{"login":"someone","type":"User"}}"#;
        let mut mac = Hmac::<Sha256>::new_from_slice(b"secret").expect("any key length");
        mac.update(body);
        let hex: String = mac
            .finalize()
            .into_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        Request::post("/github/webhook/keeper")
            .header("x-github-event", "issues")
            .header("x-github-delivery", delivery)
            .header("x-hub-signature-256", format!("sha256={hex}"))
            .body(Body::from(body.to_vec()))
            .expect("a request")
    }

    #[tokio::test(start_paused = true)]
    async fn a_retrying_append_is_reported_undrained_at_the_deadline_with_the_rest() {
        let secret = Secret::new(b"secret".to_vec()).expect("a secret");
        let (receiver, deliveries) = Receiver::channel(secret, LIMITS);
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a port");
        let retention = Retention::new(Duration::from_secs(60), 10).expect("valid");
        let reports = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&reports);
        let hosting = tokio::spawn(host(
            Arc::new(Retrying::default()),
            ProjectSenders::new(Senders::default(), ProjectRoutes::default()),
            deliveries,
            ApiListener::watch_only(listener),
            retention,
            None,
            move |report: &Report| {
                seen.lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(report.clone());
            },
        ));
        for delivery in ["d-1", "d-2"] {
            let response = crate::webhooks::router(receiver.clone())
                .oneshot(signed(delivery))
                .await
                .expect("the router answers");
            assert_eq!(response.status(), StatusCode::ACCEPTED);
        }
        // The first append is retrying; the second delivery waits behind it.
        tokio::time::sleep(Duration::from_secs(3)).await;

        let (server, shutdown, _) = server();
        let result = finish(
            Task::Running(server),
            shutdown,
            &receiver,
            Task::Running(hosting),
            Log::Off,
            None,
            Ok(()),
        )
        .await;
        assert!(result.is_ok(), "{result:?}");
        let undrained: Vec<Option<String>> = reports
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .iter()
            .filter_map(|report| match report {
                Report::Lost {
                    delivery,
                    why: Lost::Undrained,
                    ..
                } => Some(delivery.clone()),
                _ => None,
            })
            .collect();
        assert_eq!(undrained, [Some("d-1".to_owned()), Some("d-2".to_owned())]);
    }

    /// A writer that panics on its first write.
    struct Panicking;

    impl io::Write for Panicking {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            panic!("the test's log writer panics");
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// Posts `body` as a `ping`, signed with `secret`, to `addr` over plain HTTP/1.1, retrying the
    /// connection until the server listens. The answer is read but not checked: the server may
    /// end before it gives one.
    async fn post_raw(addr: std::net::SocketAddr, secret: &[u8], body: &[u8]) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let mut mac = Hmac::<Sha256>::new_from_slice(secret).expect("any key length");
        mac.update(body);
        let hex: String = mac
            .finalize()
            .into_bytes()
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let mut stream = loop {
            match tokio::net::TcpStream::connect(addr).await {
                Ok(stream) => break stream,
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        };
        let head = format!(
            "POST /github/webhook/keeper HTTP/1.1\r\nhost: test\r\nx-github-event: ping\r\n\
             x-github-delivery: d-1\r\nx-hub-signature-256: sha256={hex}\r\n\
             content-length: {}\r\nconnection: close\r\n\r\n",
            body.len()
        );
        if stream.write_all(head.as_bytes()).await.is_ok() && stream.write_all(body).await.is_ok() {
            let mut answer = Vec::new();
            let _ = stream.read_to_end(&mut answer).await;
        }
    }

    #[tokio::test]
    async fn a_log_writer_that_ends_stops_serve_without_a_stop_signal() {
        // A variable every test process has, so the secret needs no variable of its own.
        let secret = std::env::var_os("PATH").expect("PATH is set");
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .and_then(|listener| listener.local_addr())
            .expect("a free port")
            .port();
        let config = mintswarm_config::load_plane_config(
            &format!("listen: 127.0.0.1:{port}\ndatabase:\n  url: postgres://127.0.0.1:1/m\nsecret_store:\n  key:\n    store: file\n    service: mintswarm-secret-store\n    account: plane\n"),
            // The SecretStore's key, the base64 of 32 bytes, so serve opens its store without
            // reading the process's own home.
            |var| {
                (var == mintswarm_config::SECRET_STORE_KEY_ENV)
                    .then(|| "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=".into())
            },
        )
        .expect("the config loads");
        let settings = ServeSettings {
            api_listen: "127.0.0.1:0".parse().expect("an address"),
            api_origins: Vec::new(),
            retention: Retention::new(Duration::from_secs(60), 10).expect("valid"),
            secret: SecretSource::Env {
                var: "PATH".to_owned(),
            },
            limits: Limits {
                read_timeout: Duration::from_secs(1),
                ..Limits::default()
            },
            self_logins: Vec::new(),
            log: None,
            strict_code_floors: false,
        };
        let log = DeliveryLog::with_writer("panics.jsonl".into(), Panicking);
        let running = tokio::spawn(run_with_log(
            config,
            settings,
            move || Ok(Some(log)),
            std::future::pending(),
        ));
        // The delivery makes the writer panic, and serve may end before its answer arrives, so
        // only serve's own end is checked: an error other than LogWriter, such as a port taken
        // before serve bound it, or no end within the bound, fails the test.
        let posting = tokio::spawn(async move {
            post_raw(
                ([127, 0, 0, 1], port).into(),
                secret.as_encoded_bytes(),
                br#"{"zen":"ok"}"#,
            )
            .await;
        });
        let result = tokio::time::timeout(Duration::from_secs(20), running)
            .await
            .expect("serve stops on its own within 20 seconds")
            .expect("the task does not panic");
        posting.abort();
        assert!(
            matches!(
                result,
                Err(ServeError::LogWriter(webhooks::ServeError::Writer { .. }))
            ),
            "{result:?}"
        );
    }

    #[test]
    fn each_trust_report_is_one_json_line_with_its_keys() {
        let cases = [
            (
                Report::TrustFailing {
                    project: "widgets".to_owned(),
                    class: "settings_missing",
                    error: "missing".to_owned(),
                },
                serde_json::json!({
                    "project": "widgets",
                    "trust": "failing",
                    "class": "settings_missing",
                    "error": "missing",
                }),
            ),
            (
                Report::TrustLoaded {
                    project: "widgets".to_owned(),
                    authors: 2,
                },
                serde_json::json!({ "project": "widgets", "trust": "loaded", "authors": 2 }),
            ),
        ];
        for (report, expected) in cases {
            let line = report.line();
            assert!(!line.contains('\n'), "{line}");
            let mut value: serde_json::Value = serde_json::from_str(&line).expect("JSON");
            let at = value
                .as_object_mut()
                .and_then(|object| object.remove("at"))
                .expect("an at key");
            assert!(at.is_string(), "{line}");
            assert_eq!(value, expected, "{line}");
        }
    }

    #[test]
    fn each_state_sync_report_is_one_json_line_with_its_keys() {
        let report = |event, error: Option<&str>| Report::StateSync {
            project: "widgets".to_owned(),
            event,
            error: error.map(str::to_owned),
        };
        let cases = [
            (
                report("loaded", None),
                serde_json::json!({ "project": "widgets", "state_sync": "loaded" }),
            ),
            (
                report("off", Some("tracker.state is absent")),
                serde_json::json!({
                    "project": "widgets",
                    "state_sync": "off",
                    "error": "tracker.state is absent",
                }),
            ),
            (
                report("hand_off_failed", Some("the queue failed")),
                serde_json::json!({
                    "project": "widgets",
                    "state_sync": "hand_off_failed",
                    "error": "the queue failed",
                }),
            ),
            (
                report("sweep_failed", Some("the queue failed")),
                serde_json::json!({
                    "project": "widgets",
                    "state_sync": "sweep_failed",
                    "error": "the queue failed",
                }),
            ),
        ];
        for (report, expected) in cases {
            let line = report.line();
            assert!(!line.contains('\n'), "{line}");
            let mut value: serde_json::Value = serde_json::from_str(&line).expect("JSON");
            let at = value
                .as_object_mut()
                .and_then(|object| object.remove("at"))
                .expect("an at key");
            assert!(at.is_string(), "{line}");
            assert_eq!(value, expected, "{line}");
        }
    }

    #[test]
    fn each_accepted_states_report_is_one_json_line_with_its_keys() {
        let report = |read, error: &str| Report::AcceptedFailing {
            project: "widgets".to_owned(),
            read,
            error: error.to_owned(),
        };
        let cases = [
            (
                report("branch_head", "the default branch has no head"),
                serde_json::json!({
                    "project": "widgets",
                    "accepted_states": "unavailable",
                    "read": "branch_head",
                    "error": "the default branch has no head",
                }),
            ),
            (
                report("store", "the accepted states could not be read or written"),
                serde_json::json!({
                    "project": "widgets",
                    "accepted_states": "failed",
                    "read": "store",
                    "error": "the accepted states could not be read or written",
                }),
            ),
        ];
        for (report, expected) in cases {
            let line = report.line();
            assert!(!line.contains('\n'), "{line}");
            let mut value: serde_json::Value = serde_json::from_str(&line).expect("JSON");
            let at = value
                .as_object_mut()
                .and_then(|object| object.remove("at"))
                .expect("an at key");
            assert!(at.is_string(), "{line}");
            assert_eq!(value, expected, "{line}");
        }
    }

    #[test]
    fn the_totals_report_is_one_json_line_with_its_keys() {
        let line = Report::TotalsFlushFailed("the totals database failed".to_owned()).line();
        assert!(!line.contains('\n'), "{line}");
        let mut value: serde_json::Value = serde_json::from_str(&line).expect("JSON");
        let at = value
            .as_object_mut()
            .and_then(|object| object.remove("at"))
            .expect("an at key");
        assert!(at.is_string(), "{line}");
        assert_eq!(
            value,
            serde_json::json!({
                "totals": "flush_failed",
                "error": "the totals database failed",
            }),
            "{line}"
        );
    }

    #[test]
    fn only_a_long_or_ungranted_lock_wait_is_reported() {
        let reported = |waited_ms, granted| {
            super::is_reported(mintswarm_core::queue::LockWait {
                waited: Duration::from_millis(waited_ms),
                granted,
            })
        };
        assert!(!reported(999, true));
        assert!(reported(1_000, true));
        assert!(reported(3, false));
    }

    #[test]
    fn each_executor_assigner_and_queue_report_is_one_json_line_with_its_keys() {
        use mintswarm_core::assigner::AssignerReport;
        use mintswarm_core::executor::{ExecutorReport, Step};
        use mintswarm_core::facts::Refusal;
        use mintswarm_core::watch::{JobLogReport, PgWatchLogError, WatchError};
        use mintswarm_domain::ids::{JobId, RunnerId};
        use mintswarm_domain::queue::RetryDecision;
        use mintswarm_proto::job::queue::{Assigned, AssignedJob, MoveReason};
        use mintswarm_proto::runner::v1::AttemptOutcomeKind;

        let job = JobId("7".to_owned());
        let refused = [0, 1].map(|record| Refusal {
            request: 0,
            record,
            error: mintswarm_proto::otlp::Error::Fact("not a fact".to_owned()),
        });
        let cases = [
            (
                Report::QueueWaiting("not migrated".to_owned()),
                serde_json::json!({ "job_queue": "waiting_to_open", "error": "not migrated" }),
            ),
            (
                Report::LockWait {
                    waited: Duration::from_millis(2),
                    granted: true,
                },
                serde_json::json!({ "job_queue": "lock_wait", "wait_ms": 2 }),
            ),
            (
                Report::LockWait {
                    waited: Duration::from_micros(300_400),
                    granted: true,
                },
                serde_json::json!({ "job_queue": "lock_wait", "wait_ms": 301 }),
            ),
            (
                Report::LockWait {
                    waited: Duration::from_millis(10_000),
                    granted: false,
                },
                serde_json::json!({ "job_queue": "lock_not_granted", "wait_ms": 10_000 }),
            ),
            (
                Report::executor(&ExecutorReport::Aborted {
                    job: &job,
                    revoked: true,
                }),
                serde_json::json!({ "executor": "revoked", "job": "7" }),
            ),
            (
                Report::executor(&ExecutorReport::TimedOut(Step::Renew)),
                serde_json::json!({ "executor": "timed_out", "step": "renew" }),
            ),
            (
                Report::executor(&ExecutorReport::Exhausted(&job)),
                serde_json::json!({ "executor": "exhausted", "job": "7" }),
            ),
            (
                Report::executor(&ExecutorReport::Graced(3)),
                serde_json::json!({ "executor": "graced", "detail": "3" }),
            ),
            (
                Report::executor(&ExecutorReport::FactsRefused {
                    job: &job,
                    refused: &refused,
                }),
                serde_json::json!({ "executor": "facts_refused", "job": "7", "detail": "2" }),
            ),
            (
                Report::executor(&ExecutorReport::Failed {
                    job: &job,
                    outcome: AttemptOutcomeKind::Failed,
                    decision: RetryDecision::Escalate,
                }),
                serde_json::json!({
                    "executor": "failed",
                    "job": "7",
                    "detail": "ATTEMPT_OUTCOME_KIND_FAILED: Escalate",
                }),
            ),
            (
                Report::assigner(&AssignerReport::Assigned(&Assigned {
                    assigned: vec![
                        AssignedJob {
                            job: job.clone(),
                            runner: RunnerId("a".to_owned()),
                            moved: None,
                        },
                        AssignedJob {
                            job: JobId("8".to_owned()),
                            runner: RunnerId("b".to_owned()),
                            moved: Some((RunnerId("a".to_owned()), MoveReason::Timeout)),
                        },
                    ],
                    capacity_raised: vec![JobId("9".to_owned())],
                    capacity_deleted: vec![],
                    home_stamped: vec![JobId("10".to_owned())],
                    home_unstamped: vec![],
                })),
                serde_json::json!({
                    "assigner": "assigned",
                    "detail": "1 assigned, 1 moved, 1 capacity raised, 0 capacity deleted, \
                               1 homes away, 0 homes back",
                }),
            ),
            (
                Report::assigner(&AssignerReport::DirectiveEventFailed {
                    delivery: None,
                    error: "the read failed",
                }),
                serde_json::json!({
                    "assigner": "directive_event_failed",
                    "detail": "the read failed",
                }),
            ),
            (
                Report::assigner(&AssignerReport::DirectiveEventFailed {
                    delivery: Some("plane.directive_pending:9:10"),
                    error: "the append failed",
                }),
                serde_json::json!({
                    "assigner": "directive_event_failed",
                    "detail": "plane.directive_pending:9:10: the append failed",
                }),
            ),
            (
                Report::job_log_follower(&JobLogReport::PassFailed(&PgWatchLogError::Watch(
                    WatchError::Id("no id follows".to_owned()),
                ))),
                serde_json::json!({
                    "job_log_follower": "pass_failed",
                    "error": "cannot make an id: no id follows",
                }),
            ),
            (
                Report::JobLogFollower {
                    event: "listen_failed",
                    error: "the connection closed".to_owned(),
                },
                serde_json::json!({
                    "job_log_follower": "listen_failed",
                    "error": "the connection closed",
                }),
            ),
        ];
        for (report, expected) in cases {
            let line = report.line();
            assert!(!line.contains('\n'), "{line}");
            let mut value: serde_json::Value = serde_json::from_str(&line).expect("JSON");
            let at = value
                .as_object_mut()
                .and_then(|object| object.remove("at"))
                .expect("an at key");
            assert!(at.is_string(), "{line}");
            assert_eq!(value, expected, "{line}");
        }
    }

    #[cfg(feature = "pg-tests")]
    #[tokio::test]
    async fn without_the_keeper_no_state_sync_handler_is_registered() {
        let (db, _) =
            mintswarm_core::testing::pg::migrated_database(mintswarm_core::migrations::embedded())
                .await
                .expect("the test database is migrated");
        let queue =
            mintswarm_core::plane::open_job_queue(db.config(), Duration::from_millis(50), |_| {})
                .expect("the pool settings are valid")
                .await;
        let tables = super::Tables::default();
        let (relay, drain) =
            super::DeliveryRelay::new(tables.hand_offs.clone(), tables.swept.clone(), 4);
        let setup = super::StateSyncSetup {
            tables,
            relay,
            drain,
            loaded: tokio::sync::mpsc::unbounded_channel().1,
            announced: crate::state_sync::LoadedOnce::new(
                tokio::sync::mpsc::unbounded_channel().0,
                mintswarm_core::watch::ProjectAdmission::default(),
            ),
            admission: mintswarm_core::watch::ProjectAdmission::default(),
            repositories: std::collections::HashMap::new(),
            sources: std::collections::HashMap::new(),
            commands_since: None,
            keeper: None,
            self_logins: Vec::new(),
            api_base: "https://api.invalid".to_owned(),
            reads: None,
            origin: mintswarm_core::facts::plane::plane_origin("i", "h"),
        };
        let mut handlers = super::Handlers::new();
        let report = Arc::new(|_: &Report| {});
        let tasks = super::start_state_sync(
            setup,
            None,
            None,
            mintswarm_core::watch::ProjectSenders::default(),
            &queue,
            &mut handlers,
            &report,
        );
        assert!(
            handlers.is_empty(),
            "{:?}",
            handlers.keys().collect::<Vec<_>>()
        );
        drop(tasks);
    }
}
