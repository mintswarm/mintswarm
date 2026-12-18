//! The rules the Control API's writes share, in `ControlService` (`control.rs`) and
//! `IntakeService` (`intake.rs`).
//!
//! - [`locked`] runs a write in one locked transaction of the job queue, which its [`End`]
//!   commits with its action record, or rolls back: a replay, a repeat and a refusal write
//!   nothing.
//! - [`uuid_field`] reads a session or a `request_id` in its canonical text, [`client_of`] the
//!   client the call names, and [`decode`] a stored answer.
//! - [`invalid_request`] is the refusal of a malformed field, and [`write_error`] and [`failed`]
//!   answer a store error.

use prost::Message;
use tonic::metadata::MetadataMap;
use tonic::{Code, Status};

use crate::observe::error;
use crate::queue::{LockedTx, PgJobQueue, PgJobQueueError};

/// The metadata key a client names itself by, recorded as an action record's `client`.
pub const CLIENT_HEADER: &str = "x-mintswarm-client";

/// How a write's transaction ends, with its answer.
pub(crate) enum End<T> {
    /// Committed: the write and its action record.
    Commit(T),
    /// Rolled back: a replay, a repeat or a refusal, which writes nothing.
    Rollback(T),
}

/// `INVALID_ARGUMENT` with `REQUEST_INVALID`, naming `field`.
pub(crate) fn invalid_request(field: &str) -> Status {
    error(
        Code::InvalidArgument,
        "REQUEST_INVALID",
        "a request field is not valid",
        &[("field", field.to_owned())],
    )
}

/// A store error: `UNAVAILABLE` when no connection could be had, the connection closed or the
/// lock wait ran out, so the call may be retried as it is; `INTERNAL` for any other.
pub(crate) fn write_error(failure: PgJobQueueError) -> Status {
    let retryable = failure.is_retryable()
        || match &failure {
            PgJobQueueError::Pool(_) => true,
            PgJobQueueError::Postgres(error) => error.is_closed(),
            _ => false,
        };
    tracing::warn!(error = %failure, "a Control API write failed");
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
pub(crate) fn failed() -> Status {
    error(Code::Internal, "DATABASE_FAILED", "the write failed", &[])
}

/// A stored answer decoded as `M`; a row that does not decode is `INTERNAL`.
pub(crate) fn decode<M: Message + Default>(stored: &[u8]) -> Result<M, Status> {
    M::decode(stored).map_err(|failure| {
        tracing::warn!(error = %failure, "a stored answer does not decode");
        failed()
    })
}

/// A UUID field's canonical text, the lower-case hyphenated UUID; any other text is
/// `REQUEST_INVALID` naming `field`.
pub(crate) fn uuid_field(text: &str, field: &str) -> Result<String, Status> {
    uuid::Uuid::parse_str(text)
        .map(|id| id.hyphenated().to_string())
        .map_err(|_| invalid_request(field))
}

/// The client the call names in [`CLIENT_HEADER`]; `None` when it names none.
pub(crate) fn client_of(metadata: &MetadataMap) -> Option<String> {
    metadata
        .get(CLIENT_HEADER)
        .and_then(|value| value.to_str().ok())
        .filter(|client| !client.is_empty())
        .map(str::to_owned)
}

/// Runs `body` in one locked transaction of `queue` and ends it as the body says: committed with
/// the effect and its action record, or rolled back. A store error rolls back.
pub(crate) async fn locked<T>(
    queue: &PgJobQueue,
    body: impl AsyncFnOnce(&LockedTx) -> Result<End<Result<T, Status>>, PgJobQueueError>,
) -> Result<T, Status> {
    let tx = queue.begin_locked().await.map_err(write_error)?;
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

#[cfg(test)]
mod tests {
    use tonic::Code;
    use tonic::metadata::MetadataMap;
    use tonic_types::StatusExt;

    use super::{CLIENT_HEADER, client_of, uuid_field};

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
    fn the_client_is_the_header_or_none() {
        let mut metadata = MetadataMap::new();
        assert_eq!(client_of(&metadata), None);
        metadata.insert(CLIENT_HEADER, "console-mcp".parse().expect("a value"));
        assert_eq!(client_of(&metadata).as_deref(), Some("console-mcp"));
    }
}
