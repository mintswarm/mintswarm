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
//! | `INTERNAL` | 1 |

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
    /// The CLI could not write the plane's answer.
    #[error("{0}")]
    Internal(String),
}

impl Error {
    /// The process exit code of the error's class.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Usage(_) | Self::Config(_) => 2,
            Self::Unreachable { .. } => 3,
            Self::Rpc(_) | Self::Internal(_) => 1,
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
            Self::Rpc(status) => {
                let code = code_name(status.code());
                match status.get_details_error_info() {
                    Some(info) if !info.reason.is_empty() => format!("{code} {}", info.reason),
                    _ => code.to_owned(),
                }
            }
        }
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
