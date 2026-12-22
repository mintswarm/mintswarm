//! The check in `mintswarm_proto::link` that a granted credential carries
//! its token and its expiry: a full credential passes unchanged, and one
//! without either is refused with the missing field.

#![cfg(test)]

use mintswarm_proto::check::Rule;
use mintswarm_proto::link::{FromWireError, granted};
use mintswarm_proto::runner::v1 as wire;

fn wire_credential() -> wire::Credential {
    wire::Credential {
        token: Some(mintswarm_proto::common::v1::Secret {
            value: "fake-credential-1".into(),
        }),
        expires_at: Some(mintswarm_proto::prost_types::Timestamp {
            seconds: 1_796_000_000,
            nanos: 0,
        }),
        permissions: vec!["contents: write".into()],
    }
}

#[test]
fn a_full_credential_is_granted_unchanged() {
    assert_eq!(granted(wire_credential()), Ok(wire_credential()));
}

#[test]
fn a_credential_without_its_token_is_refused() {
    let mut message = wire_credential();
    message.token = None;
    let refused = granted(message).expect_err("refused");
    assert_eq!(
        refused,
        FromWireError {
            field: "token".into(),
            rule: Rule::Missing,
        }
    );
    assert!(refused.to_string().starts_with("token: "), "{refused}");
}

#[test]
fn a_credential_without_its_expiry_is_refused() {
    let mut message = wire_credential();
    message.expires_at = None;
    assert_eq!(
        granted(message),
        Err(FromWireError {
            field: "expires_at".into(),
            rule: Rule::Missing,
        })
    );
}
