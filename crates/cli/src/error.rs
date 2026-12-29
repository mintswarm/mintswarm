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
//! A failed write, `tickets draft` or `tickets submit`, ends its line with the ids it sent,
//! ` [session S request_id R]`, so that a retry can send them again. It does so on every
//! failure after the command line and config are read, and never on `USAGE` or `CONFIG`.

use tonic::Code;
use tonic_types::StatusExt as _;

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
    #[error("{}", .0.message())]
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

    use tonic::Status;
    use tonic_types::ErrorDetails;

    use super::*;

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
