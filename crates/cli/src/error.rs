//! The CLI's error classes and exit codes.
//!
//! Every failure ends the command with one line on stderr,
//! `mintswarm: CLASS: message`, and the exit code of its class:
//!
//! | Class | Exit |
//! | --- | --- |
//! | `USAGE`, `CONFIG` | 2 |
//! | `UNREACHABLE` | 3 |
//! | the gRPC code, then the `ErrorInfo` reason when there is one | 1 |
//! | `UNAUTHENTICATED`, then the reason, for a stored session that has ended | 1 |
//! | `INTERNAL` | 1 |
//!
//! A write the plane refuses for its availability, `PERMISSION_DENIED` with the `ErrorInfo`
//! reason `ACTION_REFUSED` and an `ActionRefusal` with a fallback URL, ends its message with
//! `; reason R, fallback URL U`, `R` the refusal's reason such as `link_broken` and left out
//! when it has none, and for `link_broken` with `; run mintswarm link to link GitHub again`.
//!
//! A failed write, `tickets draft` or `tickets submit`, ends its line with the ids it sent,
//! ` [session S request_id R]`, so that a retry can send them again. It does so on every
//! failure after the command line and config are read, and never on `USAGE` or `CONFIG`.

use mintswarm_proto::auth::v1::{ActionRefusal, AvailabilityReason};
use prost::{Message as _, Name as _};
use tonic::Code;
use tonic_types::StatusExt as _;

use crate::availability::{LINK_AGAIN, reason_name};

/// The `ErrorInfo` reason of a write refused for its availability.
const ACTION_REFUSED: &str = "ACTION_REFUSED";

/// The `ErrorInfo` metadata key of a refusal's availability state.
const STATE_KEY: &str = "state";

/// The availability state of a refusal that the admin window clears.
const CONFIRM: &str = "confirm";

/// Why a command failed.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    /// The command line asks for something the CLI cannot do, such as a command that needs a
    /// project with none given.
    #[error("{0}")]
    Usage(String),
    /// The config file is missing, malformed or holds an unusable value.
    #[error("{0}")]
    Config(String),
    /// Nothing answered at the plane's address.
    #[error("no plane answers at {address}: {reason}")]
    Unreachable {
        /// The address the CLI connected to.
        address: String,
        /// The connect failure, with its sources.
        reason: String,
    },
    /// The plane answered the call with an error.
    #[error("{}", rpc_message(.0))]
    Rpc(tonic::Status),
    /// The plane refused the session stored for `origin`: it expired, was revoked or is no
    /// longer admitted.
    #[error(
        "the session stored for {origin} has ended (expired, revoked or no longer admitted): \
         run mintswarm login to sign in again"
    )]
    SessionEnded {
        /// The plane's origin, which keys the stored session.
        origin: String,
        /// The plane's `UNAUTHENTICATED` answer.
        status: tonic::Status,
    },
    /// The CLI could not write the plane's answer, or the plane's answer is unusable.
    #[error("{0}")]
    Internal(String),
    /// A write failed with `error`, after sending `session` and `request_id`.
    #[error("{error} [session {session} request_id {request_id}]")]
    Sent {
        /// The session the write sent.
        session: String,
        /// The request id the write sent.
        request_id: String,
        /// Why the write failed.
        error: Box<Error>,
    },
}

impl Error {
    /// The process exit code of the error's class.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Usage(_) | Self::Config(_) => 2,
            Self::Unreachable { .. } => 3,
            Self::Rpc(_) | Self::SessionEnded { .. } | Self::Internal(_) => 1,
            Self::Sent { error, .. } => error.exit_code(),
        }
    }

    /// The error's class: a fixed upper-case name, or for an RPC error the gRPC code's name
    /// followed by the `ErrorInfo` reason when the status carries one.
    pub fn class(&self) -> String {
        match self {
            Self::Usage(_) => "USAGE".to_owned(),
            Self::Config(_) => "CONFIG".to_owned(),
            Self::Unreachable { .. } => "UNREACHABLE".to_owned(),
            Self::Internal(_) => "INTERNAL".to_owned(),
            Self::Sent { error, .. } => error.class(),
            Self::Rpc(status) | Self::SessionEnded { status, .. } => rpc_class(status),
        }
    }
}

/// The class of an RPC error: the gRPC code's name, then the `ErrorInfo` reason when the
/// status carries one.
fn rpc_class(status: &tonic::Status) -> String {
    let code = code_name(status.code());
    match status.get_details_error_info() {
        Some(info) if !info.reason.is_empty() => format!("{code} {}", info.reason),
        _ => code.to_owned(),
    }
}

/// The message of an RPC error: the plane's, and for a refused write with a fallback URL its
/// reason, the URL and, for `link_broken`, the prompt to link again.
fn rpc_message(status: &tonic::Status) -> String {
    let mut message = status.message().to_owned();
    if let Some(refusal) = refusal(status) {
        match reason_name(refusal.reason) {
            Some(reason) => {
                message.push_str(&format!("; reason {reason}, fallback URL {}", refusal.url));
            }
            None => message.push_str(&format!("; fallback URL {}", refusal.url)),
        }
        if refusal.reason == AvailabilityReason::LinkBroken as i32 {
            message.push_str("; ");
            message.push_str(LINK_AGAIN);
        }
    }
    message
}

/// Whether `error` is the plane's `confirm` refusal of a plane administration action:
/// `PERMISSION_DENIED` with the `ErrorInfo` reason `ACTION_REFUSED` and the metadata `state`
/// `confirm`, which asks the caller to open the admin window and try again.
pub(crate) fn needs_confirm(error: &Error) -> bool {
    let Error::Rpc(status) = error else {
        return false;
    };
    status.code() == Code::PermissionDenied
        && status.get_details_error_info().is_some_and(|info| {
            info.reason == ACTION_REFUSED
                && info.metadata.get(STATE_KEY).map(String::as_str) == Some(CONFIRM)
        })
}

/// The `ActionRefusal` of a `PERMISSION_DENIED` with the `ErrorInfo` reason `ACTION_REFUSED`,
/// when it names a fallback URL.
fn refusal(status: &tonic::Status) -> Option<ActionRefusal> {
    if status.code() != Code::PermissionDenied
        || status
            .get_details_error_info()
            .is_none_or(|info| info.reason != ACTION_REFUSED)
    {
        return None;
    }
    let details = tonic_types::pb::Status::decode(status.details()).ok()?;
    let name = ActionRefusal::full_name();
    details
        .details
        .iter()
        .filter(|any| any.type_url.ends_with(&name))
        .find_map(|any| ActionRefusal::decode(any.value.as_slice()).ok())
        .filter(|refusal| !refusal.url.is_empty())
}

/// The canonical upper-snake name of a gRPC code.
fn code_name(code: Code) -> &'static str {
    match code {
        Code::Ok => "OK",
        Code::Cancelled => "CANCELLED",
        Code::Unknown => "UNKNOWN",
        Code::InvalidArgument => "INVALID_ARGUMENT",
        Code::DeadlineExceeded => "DEADLINE_EXCEEDED",
        Code::NotFound => "NOT_FOUND",
        Code::AlreadyExists => "ALREADY_EXISTS",
        Code::PermissionDenied => "PERMISSION_DENIED",
        Code::ResourceExhausted => "RESOURCE_EXHAUSTED",
        Code::FailedPrecondition => "FAILED_PRECONDITION",
        Code::Aborted => "ABORTED",
        Code::OutOfRange => "OUT_OF_RANGE",
        Code::Unimplemented => "UNIMPLEMENTED",
        Code::Internal => "INTERNAL",
        Code::Unavailable => "UNAVAILABLE",
        Code::DataLoss => "DATA_LOSS",
        Code::Unauthenticated => "UNAUTHENTICATED",
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use mintswarm_proto::auth::v1::ActionKind;
    use tonic::Status;
    use tonic_types::ErrorDetails;

    use super::*;

    /// The fallback URL of the refusals built here.
    const URL: &str = "https://github.com/acme/widgets/pull/7/files";

    /// A refused write under `code`, with an `ErrorInfo` of `info` and an `ActionRefusal` of
    /// `reason` and `url`, as the plane's `user_writes::refusal` builds it.
    fn refused(code: Code, info: &str, reason: AvailabilityReason, url: &str) -> Status {
        let message = "the write is refused; perform it on GitHub";
        let info = tonic_types::pb::ErrorInfo {
            reason: info.to_owned(),
            domain: "mintswarm.dev".to_owned(),
            metadata: HashMap::new(),
        };
        let detail = ActionRefusal {
            action: ActionKind::Review as i32,
            reason: reason as i32,
            url: url.to_owned(),
        };
        let status = tonic_types::pb::Status {
            code: code.into(),
            message: message.to_owned(),
            details: vec![
                mintswarm_proto::prost_types::Any {
                    type_url: "type.googleapis.com/google.rpc.ErrorInfo".to_owned(),
                    value: info.encode_to_vec(),
                },
                mintswarm_proto::prost_types::Any {
                    type_url: format!("type.googleapis.com/{}", ActionRefusal::full_name()),
                    value: detail.encode_to_vec(),
                },
            ],
        };
        Status::with_details(code, message, status.encode_to_vec().into())
    }

    #[test]
    fn a_refused_write_names_its_reason_and_fallback_url() {
        let error = Error::Rpc(refused(
            Code::PermissionDenied,
            ACTION_REFUSED,
            AvailabilityReason::InsufficientRole,
            URL,
        ));
        assert_eq!(
            (error.class(), error.exit_code()),
            ("PERMISSION_DENIED ACTION_REFUSED".to_owned(), 1)
        );
        let text = error.to_string();
        assert!(
            text.ends_with(&format!("; reason insufficient_role, fallback URL {URL}")),
            "{text}"
        );
        assert!(!text.contains(LINK_AGAIN), "{text}");
    }

    #[test]
    fn a_link_broken_refusal_prompts_to_link_again() {
        let error = Error::Sent {
            session: "s".to_owned(),
            request_id: "r".to_owned(),
            error: Box::new(Error::Rpc(refused(
                Code::PermissionDenied,
                ACTION_REFUSED,
                AvailabilityReason::LinkBroken,
                URL,
            ))),
        };
        assert_eq!(
            (error.class(), error.exit_code()),
            ("PERMISSION_DENIED ACTION_REFUSED".to_owned(), 1)
        );
        let text = error.to_string();
        assert!(
            text.ends_with(&format!(
                "; reason link_broken, fallback URL {URL}; {LINK_AGAIN} [session s request_id r]"
            )),
            "{text}"
        );
    }

    #[test]
    fn a_refusal_without_a_reason_names_its_url() {
        let error = Error::Rpc(refused(
            Code::PermissionDenied,
            ACTION_REFUSED,
            AvailabilityReason::Unspecified,
            URL,
        ));
        assert!(
            error
                .to_string()
                .ends_with(&format!("GitHub; fallback URL {URL}"))
        );
    }

    #[test]
    fn other_refusals_keep_their_message() {
        let plain = |status: Status| {
            let message = status.message().to_owned();
            (Error::Rpc(status).to_string(), message)
        };
        let (text, message) = plain(refused(
            Code::PermissionDenied,
            ACTION_REFUSED,
            AvailabilityReason::LinkBroken,
            "",
        ));
        assert_eq!(text, message, "a refusal without a URL");
        let (text, message) = plain(refused(
            Code::FailedPrecondition,
            ACTION_REFUSED,
            AvailabilityReason::LinkBroken,
            URL,
        ));
        assert_eq!(text, message, "ACTION_REFUSED under another code");
        let (text, message) = plain(refused(
            Code::PermissionDenied,
            "NOT_TRUSTED",
            AvailabilityReason::LinkBroken,
            URL,
        ));
        assert_eq!(text, message, "another ErrorInfo reason");
        let (text, message) = plain(Status::permission_denied("denied"));
        assert_eq!(text, message, "a plain PERMISSION_DENIED");
    }

    /// A `refused` status of `code` and `info` whose `ErrorInfo` metadata is `metadata`.
    fn refused_with(code: Code, info: &str, metadata: &[(&str, &str)]) -> Status {
        let metadata: HashMap<String, String> = metadata
            .iter()
            .map(|&(key, value)| (key.to_owned(), value.to_owned()))
            .collect();
        Status::with_error_details(
            code,
            "accepting owners needs an open admin window",
            ErrorDetails::with_error_info(info, "mintswarm.dev", metadata),
        )
    }

    #[test]
    fn the_confirm_refusal_is_recognised() {
        let confirm = Error::Rpc(refused_with(
            Code::PermissionDenied,
            ACTION_REFUSED,
            &[("state", "confirm")],
        ));
        assert!(needs_confirm(&confirm));
        assert_eq!(confirm.class(), "PERMISSION_DENIED ACTION_REFUSED");
    }

    #[test]
    fn other_refusals_are_not_confirm() {
        let without_state = Error::Rpc(refused_with(Code::PermissionDenied, ACTION_REFUSED, &[]));
        assert!(
            !needs_confirm(&without_state),
            "ACTION_REFUSED without state"
        );
        let other_state = Error::Rpc(refused_with(
            Code::PermissionDenied,
            ACTION_REFUSED,
            &[("state", "hidden")],
        ));
        assert!(!needs_confirm(&other_state), "another state");
        let other_code = Error::Rpc(refused_with(
            Code::FailedPrecondition,
            ACTION_REFUSED,
            &[("state", "confirm")],
        ));
        assert!(!needs_confirm(&other_code), "another code");
        let other_reason = Error::Rpc(refused_with(
            Code::PermissionDenied,
            "NOT_TRUSTED",
            &[("state", "confirm")],
        ));
        assert!(!needs_confirm(&other_reason), "another ErrorInfo reason");
        assert!(
            !needs_confirm(&Error::Usage(String::new())),
            "a non-RPC error"
        );
        let ended = Error::SessionEnded {
            origin: String::new(),
            status: refused_with(
                Code::PermissionDenied,
                ACTION_REFUSED,
                &[("state", "confirm")],
            ),
        };
        assert!(!needs_confirm(&ended), "an ended session");
    }

    #[test]
    fn rpc_class_carries_the_reason() {
        let status = Status::with_error_details(
            Code::NotFound,
            "missing",
            ErrorDetails::with_error_info("ITEM_NOT_FOUND", "mintswarm.dev", HashMap::new()),
        );
        let error = Error::Rpc(status);
        assert_eq!(error.class(), "NOT_FOUND ITEM_NOT_FOUND");
        assert_eq!(error.exit_code(), 1);
    }

    #[test]
    fn rpc_class_without_details_is_the_code() {
        let error = Error::Rpc(Status::invalid_argument("bad"));
        assert_eq!(error.class(), "INVALID_ARGUMENT");
    }

    #[test]
    fn sent_keeps_the_class_and_code() {
        let sent = |error: Error| Error::Sent {
            session: "s".to_owned(),
            request_id: "r".to_owned(),
            error: Box::new(error),
        };
        let stale = sent(Error::Rpc(Status::with_error_details(
            Code::Aborted,
            "stale",
            ErrorDetails::with_error_info("ETAG_STALE", "mintswarm.dev", HashMap::new()),
        )));
        assert_eq!(
            (stale.class(), stale.exit_code()),
            ("ABORTED ETAG_STALE".to_owned(), 1)
        );
        assert!(stale.to_string().ends_with(" [session s request_id r]"));
        let unreachable = sent(Error::Unreachable {
            address: String::new(),
            reason: String::new(),
        });
        assert_eq!(
            (unreachable.class(), unreachable.exit_code()),
            ("UNREACHABLE".to_owned(), 3)
        );
        assert!(
            unreachable
                .to_string()
                .ends_with(" [session s request_id r]")
        );
    }

    #[test]
    fn an_ended_session_says_to_log_in_again() {
        let ended = Error::SessionEnded {
            origin: "http://127.0.0.1:8788".to_owned(),
            status: Status::with_error_details(
                Code::Unauthenticated,
                "expired",
                ErrorDetails::with_error_info("SESSION_EXPIRED", "mintswarm.dev", HashMap::new()),
            ),
        };
        assert_eq!(
            (ended.class(), ended.exit_code()),
            ("UNAUTHENTICATED SESSION_EXPIRED".to_owned(), 1)
        );
        assert!(ended.to_string().contains("mintswarm login"));
        let bare = Error::SessionEnded {
            origin: String::new(),
            status: Status::unauthenticated("no session"),
        };
        assert_eq!(bare.class(), "UNAUTHENTICATED");
    }

    #[test]
    fn fixed_classes_and_codes() {
        let unreachable = Error::Unreachable {
            address: String::new(),
            reason: String::new(),
        };
        assert_eq!(
            (unreachable.class(), unreachable.exit_code()),
            ("UNREACHABLE".to_owned(), 3)
        );
        let usage = Error::Usage(String::new());
        assert_eq!((usage.class(), usage.exit_code()), ("USAGE".to_owned(), 2));
        let config = Error::Config(String::new());
        assert_eq!(
            (config.class(), config.exit_code()),
            ("CONFIG".to_owned(), 2)
        );
        let internal = Error::Internal(String::new());
        assert_eq!(
            (internal.class(), internal.exit_code()),
            ("INTERNAL".to_owned(), 1)
        );
    }
}
