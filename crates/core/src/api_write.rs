//! The rules the Control API's writes share, in `ControlService` (`control.rs`) and
//! `IntakeService` (`intake.rs`).
//!
//! - [`locked`] runs a write in one locked transaction of the job queue, which its [`End`]
//!   commits with its action record, or rolls back: a replay, a repeat and a refusal write
//!   nothing.
//! - [`uuid_field`] reads a session or a `request_id` in its canonical text, [`client_of`] the
//!   client the call names, and [`decode`] a stored answer.
//! - [`invalid_request`] is the refusal of a malformed field, [`error_with_detail`] a refusal
//!   that carries a `ValidateTicketResponse` beside its `ErrorInfo`, and [`write_error`] and
//!   [`failed`] answer a store error.

use std::collections::HashMap;

use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::prost_types::Any;
use prost::{Message, Name};
use tonic::metadata::MetadataMap;
use tonic::{Code, Status};

use crate::observe::{ERROR_DOMAIN, error};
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

/// The type URL prefix of a `google.protobuf.Any` detail.
const TYPE_URL_PREFIX: &str = "type.googleapis.com/";

/// A `google.rpc.Status` of `code` with an `ErrorInfo` of `reason` and `metadata`, and `detail`
/// as a second detail of the type `mintswarm.control.v1.ValidateTicketResponse`.
pub(crate) fn error_with_detail(
    code: Code,
    reason: &str,
    message: &str,
    metadata: &[(&str, String)],
    detail: &pb::ValidateTicketResponse,
) -> Status {
    let info = tonic_types::pb::ErrorInfo {
        reason: reason.to_owned(),
        domain: ERROR_DOMAIN.to_owned(),
        metadata: metadata
            .iter()
            .map(|(key, value)| ((*key).to_owned(), value.clone()))
            .collect::<HashMap<_, _>>(),
    };
    let status = tonic_types::pb::Status {
        code: code.into(),
        message: message.to_owned(),
        details: vec![
            Any {
                type_url: format!("{TYPE_URL_PREFIX}google.rpc.ErrorInfo"),
                value: info.encode_to_vec(),
            },
            Any {
                type_url: format!(
                    "{TYPE_URL_PREFIX}{}",
                    pb::ValidateTicketResponse::full_name()
                ),
                value: detail.encode_to_vec(),
            },
        ],
    };
    Status::with_details(code, message, status.encode_to_vec().into())
}

/// A store error: `UNAVAILABLE` when no connection could be had, the connection closed, the lock
/// wait ran out or the database did not answer, so the call may be retried as it is; `INTERNAL`
/// for any other. With no answer to the commit the write may have been made, and the message says
/// so: the same `request_id` then gets the stored answer.
pub(crate) fn write_error(failure: PgJobQueueError) -> Status {
    let uncertain =
        matches!(&failure, PgJobQueueError::Unanswered(missing) if missing.may_have_committed());
    let retryable = failure.is_retryable()
        || match &failure {
            PgJobQueueError::Pool(_) | PgJobQueueError::Unanswered(_) => true,
            PgJobQueueError::Postgres(error) => error.is_closed(),
            _ => false,
        };
    tracing::warn!(error = %failure, "a Control API write failed");
    if retryable {
        error(
            Code::Unavailable,
            "DATABASE_UNAVAILABLE",
            if uncertain {
                "the database did not answer, and the write may have been made: send it again \
                 with the same request_id"
            } else {
                "the database is unreachable"
            },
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
/// the effect and its action record, or rolled back. A store error rolls back, except that a
/// commit with no answer may have happened.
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
    use std::time::Duration;

    use mintswarm_proto::control::v1 as pb;
    use prost::Message;
    use tonic::Code;
    use tonic::metadata::MetadataMap;
    use tonic_types::StatusExt;

    use super::{CLIENT_HEADER, client_of, error_with_detail, uuid_field, write_error};
    use crate::intake::{DETAIL_MAX_BYTES, budgeted};
    use crate::observe::ERROR_DOMAIN;
    use crate::queue::{PgJobQueueError, Unanswered};

    fn reason(status: &tonic::Status) -> String {
        status
            .get_details_error_info()
            .map(|info| info.reason)
            .unwrap_or_default()
    }

    #[test]
    fn a_write_with_no_answer_is_unavailable_and_says_whether_it_may_have_been_made() {
        for (missing, uncertain) in [
            (Unanswered::Statement(Duration::from_secs(30)), false),
            (Unanswered::Commit(None), true),
        ] {
            let failure = PgJobQueueError::Unanswered(missing);
            assert!(!failure.is_retryable(), "only a lock wait is");
            let status = write_error(failure);
            assert_eq!(status.code(), Code::Unavailable);
            assert_eq!(reason(&status), "DATABASE_UNAVAILABLE");
            let message = status.message();
            assert_eq!(
                message.contains("may have been made"),
                uncertain,
                "{message}"
            );
            assert_eq!(message.contains("same request_id"), uncertain, "{message}");
        }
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

    #[test]
    fn a_status_with_a_detail_carries_its_error_info_and_the_findings() {
        let detail = pb::ValidateTicketResponse {
            findings: ["title", "labels"]
                .into_iter()
                .map(|field| pb::TicketFinding {
                    field: field.to_owned(),
                    reason: "FIELD_MISSING".to_owned(),
                    message: format!("the {field} is wrong"),
                })
                .collect(),
            draft: None,
        };
        let status = error_with_detail(
            Code::FailedPrecondition,
            "TICKET_INVALID",
            "the draft has findings",
            &[("name", "projects/p/ticketDrafts/d".to_owned())],
            &detail,
        );
        assert_eq!(status.code(), Code::FailedPrecondition);
        assert_eq!(status.message(), "the draft has findings");
        let info = status.get_details_error_info().expect("an ErrorInfo");
        assert_eq!(info.reason, "TICKET_INVALID");
        assert_eq!(info.domain, ERROR_DOMAIN);
        assert_eq!(
            info.metadata.get("name").map(String::as_str),
            Some("projects/p/ticketDrafts/d")
        );
        let decoded = tonic_types::pb::Status::decode(status.details()).expect("a Status");
        assert_eq!(decoded.code, i32::from(Code::FailedPrecondition));
        assert_eq!(decoded.message, "the draft has findings");
        let carried: Vec<_> = decoded
            .details
            .iter()
            .filter(|any| {
                any.type_url == "type.googleapis.com/mintswarm.control.v1.ValidateTicketResponse"
            })
            .collect();
        assert_eq!(carried.len(), 1, "one ValidateTicketResponse detail");
        let findings =
            pb::ValidateTicketResponse::decode(&carried[0].value[..]).expect("the detail");
        assert_eq!(findings, detail);
        assert!(findings.draft.is_none());
    }

    /// A detail at its budget leaves the whole status a little over [`DETAIL_MAX_BYTES`]: the
    /// `ErrorInfo`, the message and the type URLs add a few hundred bytes at most, so the
    /// `grpc-status-details-bin` trailer, in base64, stays under 16 KiB, a common client limit on
    /// a response's headers.
    #[test]
    fn a_status_beside_a_full_detail_stays_near_the_budget() {
        let findings = budgeted(
            (0..500)
                .map(|at| pb::TicketFinding {
                    field: "labels".to_owned(),
                    reason: "LABEL_RESERVED".to_owned(),
                    message: format!("{at:03}{}", "m".repeat(197)),
                })
                .collect(),
        );
        let detail = pb::ValidateTicketResponse {
            findings,
            draft: None,
        };
        assert!(detail.encoded_len() <= DETAIL_MAX_BYTES);
        assert!(
            detail.encoded_len() > DETAIL_MAX_BYTES - 300,
            "a full detail"
        );
        let status = error_with_detail(
            Code::FailedPrecondition,
            "TICKET_INVALID",
            "the draft has findings",
            &[(
                "name",
                format!("projects/{}/ticketDrafts/d", "p".repeat(100)),
            )],
            &detail,
        );
        let encoded = status.details().len();
        assert!(encoded > detail.encoded_len(), "{encoded}");
        assert!(encoded <= DETAIL_MAX_BYTES + 512, "{encoded}");
        let base64 = encoded.div_ceil(3) * 4;
        assert!(base64 < 16 * 1024, "{base64}");
    }
}
