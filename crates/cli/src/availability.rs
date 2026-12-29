//! What the CLI offers of an item's or pull request's actions.
//!
//! The `items` and `pulls` reads leave every `hidden` entry out of `availability` before they
//! print it, and when an entry left has the reason `link_broken` they add one stderr line,
//! `mintswarm: ` and [`READ_PROMPT`]. A refused write's error line ends with [`LINK_AGAIN`] for
//! the same reason (see [`crate::error`]).

use mintswarm_proto::auth::v1::{ActionAvailability, AvailabilityReason, AvailabilityState};

/// What a person runs to link GitHub again.
pub const LINK_AGAIN: &str = "run mintswarm link to link GitHub again";

/// The stderr line of a read with a `link_broken` entry, after `mintswarm: `. It holds no
/// `: `, so it is never read as an error line, `mintswarm: CLASS: message`.
pub const READ_PROMPT: &str = "the GitHub link is broken (refresh failed or revoked), so run \
                               mintswarm link to link GitHub again";

/// Removes every `hidden` entry of `entries`, and answers whether an entry left has the
/// reason `link_broken`.
pub fn offered(entries: &mut Vec<ActionAvailability>) -> bool {
    entries.retain(|entry| entry.state != AvailabilityState::Hidden as i32);
    entries
        .iter()
        .any(|entry| entry.reason == AvailabilityReason::LinkBroken as i32)
}

/// The reason's name in lower case without its prefix, such as `link_broken`; `None` for an
/// unspecified or unknown value.
pub fn reason_name(reason: i32) -> Option<String> {
    let reason = AvailabilityReason::try_from(reason).ok()?;
    if reason == AvailabilityReason::Unspecified {
        return None;
    }
    reason
        .as_str_name()
        .strip_prefix("AVAILABILITY_REASON_")
        .map(str::to_ascii_lowercase)
}

#[cfg(test)]
mod tests {
    use mintswarm_proto::auth::v1::ActionKind;

    use super::*;

    fn entry(
        action: ActionKind,
        state: AvailabilityState,
        reason: AvailabilityReason,
    ) -> ActionAvailability {
        ActionAvailability {
            action: action as i32,
            state: state as i32,
            url: String::new(),
            reason: reason as i32,
        }
    }

    #[test]
    fn hidden_entries_are_removed() {
        let act = entry(
            ActionKind::Comment,
            AvailabilityState::Act,
            AvailabilityReason::Unspecified,
        );
        let open = entry(
            ActionKind::Review,
            AvailabilityState::OpenOnGithub,
            AvailabilityReason::InsufficientRole,
        );
        let hidden = entry(
            ActionKind::Merge,
            AvailabilityState::Hidden,
            AvailabilityReason::NonInteractiveSession,
        );
        let mut entries = vec![act.clone(), hidden, open.clone()];
        assert!(!offered(&mut entries));
        assert_eq!(entries, [act, open]);
    }

    #[test]
    fn an_all_hidden_list_is_left_empty() {
        let hidden = entry(
            ActionKind::Merge,
            AvailabilityState::Hidden,
            AvailabilityReason::LinkBroken,
        );
        let mut entries = vec![hidden.clone(), hidden];
        assert!(
            !offered(&mut entries),
            "a hidden link_broken is not offered"
        );
        assert!(entries.is_empty());
    }

    #[test]
    fn a_link_broken_entry_asks_for_the_prompt() {
        let mut entries = vec![entry(
            ActionKind::Review,
            AvailabilityState::OpenOnGithub,
            AvailabilityReason::LinkBroken,
        )];
        assert!(offered(&mut entries));
        assert_eq!(entries.len(), 1);
        assert!(!offered(&mut Vec::new()));
    }

    #[test]
    fn the_prompt_is_no_error_line() {
        assert!(!READ_PROMPT.contains(": "));
        assert!(READ_PROMPT.ends_with(LINK_AGAIN));
    }

    #[test]
    fn reason_names_drop_the_prefix() {
        assert_eq!(
            reason_name(AvailabilityReason::LinkBroken as i32).as_deref(),
            Some("link_broken")
        );
        assert_eq!(
            reason_name(AvailabilityReason::EndpointRefusesUserToken as i32).as_deref(),
            Some("endpoint_refuses_user_token")
        );
        assert_eq!(reason_name(AvailabilityReason::Unspecified as i32), None);
        assert_eq!(reason_name(9999), None);
    }
}
