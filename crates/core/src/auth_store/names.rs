//! The auth.v1 names the auth records hold: each parsed with the generated `from_str_name`, the
//! same check on write and on read. A name that is not one of its enum's, or its
//! `*_UNSPECIFIED` name, is [`AuthStoreError::UnknownName`].

use mintswarm_proto::auth::v1::{ActionKind, ClientKind, LinkState};

use super::AuthStoreError;

/// The column of a session's client kind.
pub(super) const CLIENT_KIND: &str = "sessions.client_kind";

/// The column of a GitHub link's state.
pub(super) const LINK_STATE: &str = "github_links.state";

/// The column of a user action record's action kind.
pub(super) const ACTION_KIND: &str = "user_actions.action_kind";

/// `name` parsed by `parse` for `column`, refusing `unspecified`.
fn parse<T: PartialEq>(
    name: &str,
    column: &'static str,
    parse: fn(&str) -> Option<T>,
    unspecified: &T,
) -> Result<T, AuthStoreError> {
    parse(name)
        .filter(|value| value != unspecified)
        .ok_or_else(|| AuthStoreError::UnknownName {
            column,
            name: name.to_owned(),
        })
}

/// The client kind `name` names.
pub(super) fn client_kind(name: &str) -> Result<ClientKind, AuthStoreError> {
    parse(
        name,
        CLIENT_KIND,
        ClientKind::from_str_name,
        &ClientKind::Unspecified,
    )
}

/// The link state `name` names.
pub(super) fn link_state(name: &str) -> Result<LinkState, AuthStoreError> {
    parse(
        name,
        LINK_STATE,
        LinkState::from_str_name,
        &LinkState::Unspecified,
    )
}

/// The action kind `name` names.
pub(super) fn action_kind(name: &str) -> Result<ActionKind, AuthStoreError> {
    parse(
        name,
        ACTION_KIND,
        ActionKind::from_str_name,
        &ActionKind::Unspecified,
    )
}
