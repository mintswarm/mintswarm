//! The auth.v1 name checks: a known name, an unknown name and the unspecified name of each enum.

use mintswarm_proto::auth::v1::{ActionKind, ClientKind, LinkState};

use super::AuthStoreError;
use super::names::{ACTION_KIND, CLIENT_KIND, LINK_STATE, action_kind, client_kind, link_state};

/// Asserts that `result` is [`AuthStoreError::UnknownName`] for `column` and `name`.
fn assert_unknown<T: std::fmt::Debug>(result: Result<T, AuthStoreError>, column: &str, name: &str) {
    match result {
        Err(AuthStoreError::UnknownName {
            column: got_column,
            name: got_name,
        }) => {
            assert_eq!(got_column, column);
            assert_eq!(got_name, name);
        }
        other => panic!("expected UnknownName for {name:?}, got {other:?}"),
    }
}

#[test]
fn a_client_kind_name_parses_and_others_are_unknown() {
    assert_eq!(client_kind("CLIENT_KIND_CLI").unwrap(), ClientKind::Cli);
    assert_unknown(
        client_kind("CLIENT_KIND_PHONE"),
        CLIENT_KIND,
        "CLIENT_KIND_PHONE",
    );
    assert_unknown(
        client_kind("CLIENT_KIND_UNSPECIFIED"),
        CLIENT_KIND,
        "CLIENT_KIND_UNSPECIFIED",
    );
}

#[test]
fn a_link_state_name_parses_and_others_are_unknown() {
    assert_eq!(
        link_state("LINK_STATE_REVOKED").unwrap(),
        LinkState::Revoked
    );
    assert_unknown(
        link_state("link_state_active"),
        LINK_STATE,
        "link_state_active",
    );
    assert_unknown(
        link_state("LINK_STATE_UNSPECIFIED"),
        LINK_STATE,
        "LINK_STATE_UNSPECIFIED",
    );
}

#[test]
fn an_action_kind_name_parses_and_others_are_unknown() {
    assert_eq!(action_kind("ACTION_KIND_MERGE").unwrap(), ActionKind::Merge);
    assert_unknown(action_kind(""), ACTION_KIND, "");
    assert_unknown(
        action_kind("ACTION_KIND_UNSPECIFIED"),
        ACTION_KIND,
        "ACTION_KIND_UNSPECIFIED",
    );
}
