//! The plane's `RunnerService`: the record-to-wire mapping of a project's repositories, memory
//! store and definitions and settings locations, the credential handler, and the relaxed development service that `serve` hosts
//! behind its `development_runner` setting.
//!
//! # The development service
//!
//! [`DevelopmentRunnerService`] serves one project and writes only the pushed heads runners
//! report, to its [`HeadShapes`](crate::keeper::shape::HeadShapes) store, and the `Telemetry`
//! samples they send, to its [`TelemetrySink`](crate::telemetry_sink::TelemetrySink). It relaxes
//! runner authentication as the plane's development flag does, so a runner sends its
//! authentication messages and the plane ignores them:
//!
//! - `Register` skips its receive check and answers, whatever the request, with a fresh
//!   unrecorded `dev-` runner id, the project's id, the audience [`DEVELOPMENT_AUDIENCE`], no
//!   default tags, and the project's repositories, memory store, and definitions and settings
//!   locations;
//! - `Authenticate` skips its receive check and answers a default `AuthenticateResponse`;
//! - `Connect` reads no `authorization` header. Every message still goes through its receive
//!   check, and one that fails it, or a first message that is not `Hello`, ends the stream with
//!   `FAILED_PRECONDITION`. `HelloAccepted` carries the repositories, the memory store and the
//!   definitions and settings locations, a heartbeat is acknowledged with no lease states, a
//!   `Claim` gets `NoWork`, a `Reauthenticate` gets a far expiry, `Goodbye` ends the stream, and
//!   events, capabilities and claim cancels are ignored. A `Telemetry` is stored, from its own
//!   task and unanswered, as one sample of a `dev-` runner id minted for the stream when its
//!   `Hello` is accepted, since a development stream carries no runner id; a failed write is
//!   only logged, and a stop drops it. A `HeadPushed` has its repo key resolved to the repository's
//!   `owner/name` in the project record and is written as a row of the head shapes store, then
//!   answered `HeadRecorded` with `recorded: true`, or with `recorded: false` and a detail for a
//!   repo key the record does not name or a write that fails. A `MemoryAssessed` is answered
//!   `MemoryAssessmentRecorded` with `recorded: false`, no record id and the detail
//!   [`development::MEMORY_ASSESSMENT_UNRECORDED`], and nothing is written;
//! - `StatBlobs`, `PutBlob` and `GetBlob` answer `UNIMPLEMENTED`.
//!
//! When its stop signal fires, every open `Connect` stream ends with `UNAVAILABLE`, and the
//! credential mints still running are dropped unanswered.
//!
//! # The credential handler
//!
//! [`credential::answer`] is permanent: a later authenticated server calls it unchanged. It
//! resolves the target in the project record, then the target's installation, which must have
//! the bee role, and mints a token from that installation for the target's repository only,
//! narrowed to the intention's permissions; see its doc for the order of its refusals. A fenced
//! push to a code repository or a location first goes through its [`PushCheck`]:
//! [`BundleBinding`] binds it to the changes bundle its attempt put and finds whether it changes
//! `.github/workflows/`, which alone grants `workflows: write`. The development service's
//! [`Unchecked`](development::Unchecked) reads no bundle, so there such a push is minted as an
//! unfenced push is, `contents: write` and never `workflows`.

use std::future::Future;

use mintswarm_domain::hosting::{GitHost, Host};
use mintswarm_domain::project::{Location, ProjectRecord};
use mintswarm_proto::runner::v1::runner_service_server::{RunnerService, RunnerServiceServer};
use mintswarm_proto::runner::v1::{MemoryStoreLocation, ProjectLocation, ProjectRepository};
use tokio::net::TcpListener;
use tonic::transport::Server;
use tonic::transport::server::TcpIncoming;

use crate::watch::GRPC_KEEPALIVE;

pub mod bundle_binding;
pub mod credential;
pub mod development;

pub use bundle_binding::{BundleBinding, BundleRecords, MemoryBundleRecords, PgBundleRecords};
pub use credential::{BeeTokens, PushCheck, answer};
pub use development::{DEVELOPMENT_AUDIENCE, DevelopmentRunnerService, stopped};

/// The remote of the repository `repository` (`owner/name`) on `host`, as the runner clones it:
/// `https://<git>/<owner/name>.git` on GitHub, with `git` the configured git host,
/// `github.com` by default.
pub fn remote(host: Host, git: &GitHost, repository: &str) -> String {
    match host {
        Host::Github => format!("https://{git}/{repository}.git"),
    }
}

/// The project's code repositories as the runner is told them: one entry per repository, with
/// its repo key, its remote on the git host `git` and its work branch, in the record's order.
pub fn project_repositories(record: &ProjectRecord, git: &GitHost) -> Vec<ProjectRepository> {
    record
        .repositories()
        .iter()
        .map(|repository| ProjectRepository {
            repo_key: repository.repo_key.as_str().to_owned(),
            remote: remote(repository.host, git, &repository.repository),
            work_branch: repository.setup.work_branch.0.clone(),
        })
        .collect()
}

/// The project's memory store as the runner is told it: its remote on the git host `git` and its
/// branch.
pub fn memory_store_location(record: &ProjectRecord, git: &GitHost) -> MemoryStoreLocation {
    let store = record.memories();
    MemoryStoreLocation {
        remote: remote(store.host, git, &store.repository),
        branch: store.branch.0.clone(),
    }
}

/// The project location `location` of `record` as the runner is told it: its ref, its path, and
/// a remote on the git host `git`. A location in one of the project's code repositories, on any
/// ref, has that repository's remote, so one repository never gets two remotes; any other has
/// the remote of its own repository.
pub fn project_location(
    record: &ProjectRecord,
    location: &Location,
    git: &GitHost,
) -> ProjectLocation {
    let remote = match record.code_repository_of(location) {
        Some(repository) => remote(repository.host, git, &repository.repository),
        None => remote(location.host, git, &location.repository),
    };
    ProjectLocation {
        remote,
        git_ref: location.git_ref.0.clone(),
        path: location.path.clone(),
    }
}

/// Serves `service` as gRPC over h2c on `listener`, with an HTTP/2 keepalive of
/// [`GRPC_KEEPALIVE`], until `shutdown` resolves, and then until the open calls have ended.
pub async fn serve_grpc<S: RunnerService>(
    listener: TcpListener,
    service: S,
    shutdown: impl Future<Output = ()> + Send,
) -> Result<(), tonic::transport::Error> {
    Server::builder()
        .http2_keepalive_interval(Some(GRPC_KEEPALIVE))
        .http2_keepalive_timeout(Some(GRPC_KEEPALIVE))
        .add_service(RunnerServiceServer::new(service))
        .serve_with_incoming_shutdown(TcpIncoming::from(listener), shutdown)
        .await
}
