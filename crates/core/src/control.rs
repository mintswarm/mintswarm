//! The Control API's `ControlService` (design #577, §6): a console session's directive writes,
//! acknowledge, renew and release, over the job queue's locked writes and the `actions` table.
//!
//! [`ControlService`] holds a [`PgJobQueue`], the [`RetrySettings`] the executor runs under, the
//! lease a session's take grants and a renewal extends ([`session_lease`], 60 s, in `serve`) and
//! the [`GitHost`] its URLs name. The caller's identity is its holder, `session:<uuid>`, and its
//! client the `x-mintswarm-client` metadata, NULL when absent.
//!
//! - `AcknowledgeDirective` runs, in one locked transaction, the replay lookup, the take of the
//!   offered job ([`PgJobQueue::take_offered_in`]) and, on a grant, the action record of the
//!   held directive it answers. A repeat by the holder answers the held directive and writes
//!   nothing; a refusal is `DIRECTIVE_TAKEN`, `DIRECTIVE_NOT_READY` or `DIRECTIVE_NOT_FOUND`.
//! - `RenewDirectives` renews, without the lock, the fences the session holds
//!   ([`JobQueue::renew_held`]), answers every other fence revoked, a fence whose job is not a
//!   job id included, and asks for the next renewal after a third of the lease. It records
//!   nothing.
//! - `ReleaseDirective` with `abandoned` or `timed_out` runs, in one locked transaction, the
//!   replay lookup, the fenced failure of the job ([`PgJobQueue::fail_in`]) as
//!   `ATTEMPT_OUTCOME_KIND_FAILED` or `ATTEMPT_OUTCOME_KIND_TIMED_OUT` under its kind's retries,
//!   checked against the job and the session, and the action record of its answer: the job as
//!   it stands after the release, in no directive state, and no granted directive. A release of
//!   a job that is gone is `DIRECTIVE_NOT_FOUND`, and any other mismatch
//!   `DIRECTIVE_FENCE_STALE`. A `published` release is `UNIMPLEMENTED` with
//!   `PUBLISHED_UNIMPLEMENTED` until its results are read (#1799), answered before anything is
//!   read, so the lease stays held.
//!
//! A `request_id` the same identity sends again for the same RPC and job within 24 hours of a
//! committed acknowledgement or release gets the stored answer, the encoded protobuf message,
//! and changes nothing. A replay, a repeat and a refusal roll back, so they record no row, send
//! no notification and store no answer: a refused call sent again with the same `request_id`
//! runs again. A session or `request_id` that is not a UUID, read in its canonical text, a job
//! that is not a job id and a release with no `result` are `INVALID_ARGUMENT` with
//! `REQUEST_INVALID`, the field in its metadata. A store that cannot be reached, or a lock wait
//! that ran out, is `UNAVAILABLE` with `DATABASE_UNAVAILABLE`, and the client retries with the
//! same `request_id`; any other store error is `INTERNAL` with `DATABASE_FAILED`.

use std::time::{Duration, SystemTime};

use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{AttemptId, ConsoleSessionId, JobId, LeaseEpoch};
use mintswarm_domain::plane::Fence;
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::job::assignment::Requirements;
use mintswarm_proto::job::queue::{
    AttemptFailure, Fenced, Holder, JobFence, JobQueue, OfferRefusal, OfferTake, RetrySettings,
};
use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use prost::Message;
use tonic::metadata::MetadataMap;
use tonic::{Code, Request, Response, Status};

use crate::executor::Timings;
use crate::observe::{directive_resource, error, job_key, timestamp};
use crate::queue::{ActionKey, DirectiveRow, LockedTx, PgJobQueue, PgJobQueueError};

/// The full method name of `AcknowledgeDirective`, as an action record's `rpc`.
pub const ACKNOWLEDGE_RPC: &str = "/mintswarm.control.v1.ControlService/AcknowledgeDirective";

/// The full method name of `ReleaseDirective`, as an action record's `rpc`.
pub const RELEASE_RPC: &str = "/mintswarm.control.v1.ControlService/ReleaseDirective";

/// The metadata key a client names itself by, recorded as an action record's `client`.
pub const CLIENT_HEADER: &str = "x-mintswarm-client";

/// The lease a console session's take grants and a renewal extends: the plane executor's lease,
/// [`Timings::default`]'s 60 s, the one source `serve` gives the service.
pub fn session_lease() -> Duration {
    Timings::default().lease
}

/// How long a session waits before it renews a lease of `lease` again: a third of it, in whole
/// seconds.
pub fn renew_after(lease: Duration) -> u32 {
    u32::try_from(lease.as_secs() / 3).unwrap_or(u32::MAX)
}

/// The Control API's directive writes over the Postgres job queue.
#[derive(Debug, Clone)]
pub struct ControlService {
    queue: PgJobQueue,
    retries: RetrySettings,
    lease: Duration,
    git: GitHost,
}

/// How a write's transaction ends, with its answer.
enum End<T> {
    /// Committed: the write and its action record.
    Commit(T),
    /// Rolled back: a replay, a repeat or a refusal, which writes nothing.
    Rollback(T),
}

/// `INVALID_ARGUMENT` with `REQUEST_INVALID`, naming `field`.
fn invalid_request(field: &str) -> Status {
    error(
        Code::InvalidArgument,
        "REQUEST_INVALID",
        "a request field is not valid",
        &[("field", field.to_owned())],
    )
}

/// The refusal of an acknowledgement of `job`.
fn refused(refusal: OfferRefusal, job: &str) -> Status {
    let (code, reason, message) = match refusal {
        OfferRefusal::Taken => (
            Code::FailedPrecondition,
            "DIRECTIVE_TAKEN",
            "another holder leases the job",
        ),
        OfferRefusal::NotReady => (
            Code::FailedPrecondition,
            "DIRECTIVE_NOT_READY",
            "the job is in backoff, paused, exhausted or refused",
        ),
        OfferRefusal::NotFound => (
            Code::NotFound,
            "DIRECTIVE_NOT_FOUND",
            "the job is gone or not offered",
        ),
    };
    error(code, reason, message, &[("job", job.to_owned())])
}

/// A store error: `UNAVAILABLE` when no connection could be had, the connection closed or the
/// lock wait ran out, so the call may be retried as it is; `INTERNAL` for any other.
fn write_error(failure: PgJobQueueError) -> Status {
    let retryable = failure.is_retryable()
        || match &failure {
            PgJobQueueError::Pool(_) => true,
            PgJobQueueError::Postgres(error) => error.is_closed(),
            _ => false,
        };
    tracing::warn!(error = %failure, "a control write failed");
    if retryable {
        error(
            Code::Unavailable,
            "DATABASE_UNAVAILABLE",
            "the database is unreachable",
            &[],
        )
    } else {
        failed()
    }
}

/// `INTERNAL` with `DATABASE_FAILED`.
fn failed() -> Status {
    error(Code::Internal, "DATABASE_FAILED", "the write failed", &[])
}

/// A stored answer decoded as `M`; a row that does not decode is `INTERNAL`.
fn decode<M: Message + Default>(stored: &[u8]) -> Result<M, Status> {
    M::decode(stored).map_err(|failure| {
        tracing::warn!(error = %failure, "a stored answer does not decode");
        failed()
    })
}

/// A UUID field's canonical text, the lower-case hyphenated UUID; any other text is
/// `REQUEST_INVALID` naming `field`.
fn uuid_field(text: &str, field: &str) -> Result<String, Status> {
    uuid::Uuid::parse_str(text)
        .map(|id| id.hyphenated().to_string())
        .map_err(|_| invalid_request(field))
}

/// The job a request names and its key: the canonical decimal of a `bigint`; any other text is
/// `REQUEST_INVALID` naming `job`.
fn job_field(text: &str) -> Result<(JobId, i64), Status> {
    job_key(text)
        .map(|key| (JobId(text.to_owned()), key))
        .ok_or_else(|| invalid_request("job"))
}

/// The client the call names in [`CLIENT_HEADER`]; `None` when it names none.
fn client_of(metadata: &MetadataMap) -> Option<String> {
    metadata
        .get(CLIENT_HEADER)
        .and_then(|value| value.to_str().ok())
        .filter(|client| !client.is_empty())
        .map(str::to_owned)
}

/// The `model` the job of `row` requires; `None` when it names none.
fn model_of(row: &DirectiveRow) -> Option<String> {
    Requirements::read(&row.listed.job.requirements).and_then(|requirements| requirements.model)
}

impl ControlService {
    /// The service over `queue`, failing released jobs under `retries`, the settings the
    /// executor runs under, granting and renewing leases of `lease`, with URLs on `git`.
    pub fn new(queue: PgJobQueue, retries: RetrySettings, lease: Duration, git: GitHost) -> Self {
        Self {
            queue,
            retries,
            lease,
            git,
        }
    }

    /// The directive of `row` in `state`, judged at `now`, rank 0.
    fn directive(
        &self,
        row: &DirectiveRow,
        state: pb::DirectiveState,
        now: SystemTime,
    ) -> pb::Directive {
        directive_resource(
            row,
            state,
            0,
            model_of(row),
            false,
            &self.retries,
            &self.git,
            now,
        )
    }

    /// Runs `body` in one locked transaction and ends it as the body says: committed with the
    /// effect and its action record, or rolled back. A store error rolls back.
    async fn locked<T>(
        &self,
        body: impl AsyncFnOnce(&LockedTx) -> Result<End<Result<T, Status>>, PgJobQueueError>,
    ) -> Result<T, Status> {
        let tx = self.queue.begin_locked().await.map_err(write_error)?;
        match body(&tx).await {
            Ok(End::Commit(answer)) => {
                tx.finish(Ok::<(), PgJobQueueError>(()))
                    .await
                    .map_err(write_error)?;
                answer
            }
            Ok(End::Rollback(answer)) => {
                tx.rollback()
                    .await
                    .map_err(|failure| write_error(failure.into()))?;
                answer
            }
            Err(failure) => {
                let ended: Result<(), PgJobQueueError> = tx.finish(Err(failure)).await;
                Err(ended.map_or_else(write_error, |()| failed()))
            }
        }
    }

    /// `AcknowledgeDirective`: takes the offered job for the session and answers the held
    /// directive, or replays a stored answer.
    pub async fn acknowledge_directive(
        &self,
        request: Request<pb::AcknowledgeDirectiveRequest>,
    ) -> Result<Response<pb::Directive>, Status> {
        let client = client_of(request.metadata());
        let request = request.into_inner();
        let (job, _) = job_field(&request.job)?;
        let session = uuid_field(&request.session, "session")?;
        let request_id = uuid_field(&request.request_id, "request_id")?;
        let holder = Holder::Session(ConsoleSessionId(session));
        let identity = holder.to_string();
        let key = ActionKey {
            identity: &identity,
            rpc: ACKNOWLEDGE_RPC,
            target: &job.0,
            request_id: &request_id,
        };
        let directive = self
            .locked(async |tx| {
                if let Some(stored) = PgJobQueue::replay_in(tx, &key).await? {
                    return Ok(End::Rollback(decode::<pb::Directive>(&stored)));
                }
                let taken = self
                    .queue
                    .take_offered_in(tx, &job, &holder, self.lease, &self.retries)
                    .await?;
                let held = taken
                    .row
                    .as_ref()
                    .map(|row| self.directive(row, pb::DirectiveState::Held, taken.now));
                match (taken.take, held) {
                    (OfferTake::Granted(_), Some(directive)) => {
                        PgJobQueue::record_action_in(
                            tx,
                            &key,
                            client.as_deref(),
                            &directive.encode_to_vec(),
                        )
                        .await?;
                        Ok(End::Commit(Ok(directive)))
                    }
                    (OfferTake::Held(_), Some(directive)) => Ok(End::Rollback(Ok(directive))),
                    (OfferTake::Refused(refusal), _) => {
                        Ok(End::Rollback(Err(refused(refusal, &job.0))))
                    }
                    (OfferTake::Granted(_) | OfferTake::Held(_), None) => Err(
                        PgJobQueueError::OutOfRange("a taken job has no directive row".to_owned()),
                    ),
                }
            })
            .await?;
        Ok(Response::new(directive))
    }

    /// `RenewDirectives`: renews the fences the session holds, answers the others revoked, and
    /// lists the session's leases.
    pub async fn renew_directives(
        &self,
        request: Request<pb::RenewDirectivesRequest>,
    ) -> Result<Response<pb::RenewDirectivesResponse>, Status> {
        let request = request.into_inner();
        let session = uuid_field(&request.session, "session")?;
        let holder = Holder::Session(ConsoleSessionId(session));
        let mut fences = Vec::with_capacity(request.fences.len());
        let sent: Vec<Option<usize>> = request
            .fences
            .iter()
            .map(|fence| {
                job_key(&fence.job)?;
                fences.push(JobFence {
                    job: JobId(fence.job.clone()),
                    fence: Fence {
                        attempt: AttemptId(fence.attempt.clone()),
                        lease_epoch: LeaseEpoch(fence.lease_epoch),
                    },
                });
                Some(fences.len() - 1)
            })
            .collect();
        let renewal = self
            .queue
            .renew_held(holder, fences, self.lease)
            .await
            .map_err(write_error)?;
        let leases = request
            .fences
            .iter()
            .zip(sent)
            .map(|(fence, at)| {
                let expires = at.and_then(|at| renewal.leases.get(at).copied().flatten());
                pb::LeaseState {
                    fence: Some(fence.clone()),
                    state: Some(match expires {
                        Some(expires_at) => pb::lease_state::State::Renewed(pb::Renewed {
                            expires_at: Some(timestamp(expires_at)),
                        }),
                        None => pb::lease_state::State::Revoked(pb::Revoked {}),
                    }),
                }
            })
            .collect();
        Ok(Response::new(pb::RenewDirectivesResponse {
            leases,
            held: renewal
                .held
                .iter()
                .map(|held| pb::DirectiveFence {
                    job: held.job.0.clone(),
                    attempt: held.fence.attempt.0.clone(),
                    lease_epoch: held.fence.lease_epoch.0,
                })
                .collect(),
            plane_time: Some(timestamp(renewal.plane_time)),
            renew_after_seconds: renew_after(self.lease),
        }))
    }

    /// `ReleaseDirective`: fails the session's held job as abandoned or timed out and answers the
    /// job after the release, or replays a stored answer. A `published` release is
    /// `UNIMPLEMENTED` until #1799.
    pub async fn release_directive(
        &self,
        request: Request<pb::ReleaseDirectiveRequest>,
    ) -> Result<Response<pb::ReleaseDirectiveResponse>, Status> {
        let client = client_of(request.metadata());
        let request = request.into_inner();
        let (job, job_key) = job_field(&request.job)?;
        let session = uuid_field(&request.session, "session")?;
        let request_id = uuid_field(&request.request_id, "request_id")?;
        let outcome = match request.result {
            None => return Err(invalid_request("result")),
            Some(pb::release_directive_request::Result::Published(_)) => {
                return Err(error(
                    Code::Unimplemented,
                    "PUBLISHED_UNIMPLEMENTED",
                    "a published release is not served yet",
                    &[("job", job.0.clone())],
                ));
            }
            Some(pb::release_directive_request::Result::Abandoned(_)) => AttemptOutcomeKind::Failed,
            Some(pb::release_directive_request::Result::TimedOut(_)) => {
                AttemptOutcomeKind::TimedOut
            }
        };
        let holder = Holder::Session(ConsoleSessionId(session));
        let identity = holder.to_string();
        let key = ActionKey {
            identity: &identity,
            rpc: RELEASE_RPC,
            target: &job.0,
            request_id: &request_id,
        };
        let fence = Fence {
            attempt: AttemptId(request.attempt),
            lease_epoch: LeaseEpoch(request.lease_epoch),
        };
        let response = self
            .locked(async |tx| {
                if let Some(stored) = PgJobQueue::replay_in(tx, &key).await? {
                    return Ok(End::Rollback(decode::<pb::ReleaseDirectiveResponse>(
                        &stored,
                    )));
                }
                let failed = PgJobQueue::fail_in(
                    tx,
                    &fence,
                    AttemptFailure::from(outcome),
                    &serde_json::Value::Null,
                    |kind| self.retries.for_kind(kind),
                    Some((job_key, &holder)),
                )
                .await?;
                if failed == Fenced::Stale {
                    let status = if PgJobQueue::job_exists_in(tx, job_key).await? {
                        error(
                            Code::Aborted,
                            "DIRECTIVE_FENCE_STALE",
                            "the fence or the holder does not match the job's lease",
                            &[("job", job.0.clone())],
                        )
                    } else {
                        refused(OfferRefusal::NotFound, &job.0)
                    };
                    return Ok(End::Rollback(Err(status)));
                }
                let now = PgJobQueue::clock_in(tx).await?;
                let directive = PgJobQueue::directive_in(tx, job_key)
                    .await?
                    .map(|row| self.directive(&row, pb::DirectiveState::Unspecified, now));
                let response = pb::ReleaseDirectiveResponse {
                    directive,
                    granted: Vec::new(),
                };
                PgJobQueue::record_action_in(
                    tx,
                    &key,
                    client.as_deref(),
                    &response.encode_to_vec(),
                )
                .await?;
                Ok(End::Commit(Ok(response)))
            })
            .await?;
        Ok(Response::new(response))
    }
}

#[tonic::async_trait]
impl pb::control_service_server::ControlService for ControlService {
    async fn acknowledge_directive(
        &self,
        request: Request<pb::AcknowledgeDirectiveRequest>,
    ) -> Result<Response<pb::Directive>, Status> {
        Self::acknowledge_directive(self, request).await
    }

    async fn renew_directives(
        &self,
        request: Request<pb::RenewDirectivesRequest>,
    ) -> Result<Response<pb::RenewDirectivesResponse>, Status> {
        Self::renew_directives(self, request).await
    }

    async fn release_directive(
        &self,
        request: Request<pb::ReleaseDirectiveRequest>,
    ) -> Result<Response<pb::ReleaseDirectiveResponse>, Status> {
        Self::release_directive(self, request).await
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use tonic::Code;
    use tonic::metadata::MetadataMap;
    use tonic_types::StatusExt;

    use super::{CLIENT_HEADER, client_of, job_field, renew_after, session_lease, uuid_field};

    fn reason(status: &tonic::Status) -> String {
        status
            .get_details_error_info()
            .map(|info| info.reason)
            .unwrap_or_default()
    }

    #[test]
    fn a_session_and_a_request_id_are_read_as_canonical_uuids() {
        assert_eq!(
            uuid_field("0193B6F0-7C3E-7A52-9C1D-2F4E8A6B5C3D", "session").ok(),
            Some("0193b6f0-7c3e-7a52-9c1d-2f4e8a6b5c3d".to_owned())
        );
        for text in ["", "not-a-uuid", "0193b6f0"] {
            let status = uuid_field(text, "request_id").expect_err("not a UUID");
            assert_eq!(status.code(), Code::InvalidArgument);
            assert_eq!(reason(&status), "REQUEST_INVALID");
            let field = status
                .get_details_error_info()
                .and_then(|info| info.metadata.get("field").cloned());
            assert_eq!(field.as_deref(), Some("request_id"));
        }
    }

    #[test]
    fn a_job_is_its_canonical_decimal() {
        assert_eq!(job_field("42").ok().map(|(_, key)| key), Some(42));
        for text in ["", "042", "-1", "x", "99999999999999999999"] {
            let status = job_field(text).expect_err("not a job id");
            assert_eq!(reason(&status), "REQUEST_INVALID", "{text}");
        }
    }

    #[test]
    fn the_client_is_the_header_or_none() {
        let mut metadata = MetadataMap::new();
        assert_eq!(client_of(&metadata), None);
        metadata.insert(CLIENT_HEADER, "console-mcp".parse().expect("a value"));
        assert_eq!(client_of(&metadata).as_deref(), Some("console-mcp"));
    }

    #[test]
    fn a_session_renews_after_a_third_of_its_60_s_lease() {
        assert_eq!(session_lease(), Duration::from_secs(60));
        assert_eq!(renew_after(session_lease()), 20);
        assert_eq!(renew_after(Duration::from_secs(1)), 0);
    }
}
