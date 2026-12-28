//! What a membership or collaborator delivery changes (R15): [`membership_change`] reads a
//! `member`, `membership`, `organization` or `team` delivery as a [`MembershipChange`], from its
//! `action`, `organization.login`, `repository.full_name`, `member.id` and `membership.user.id`
//! and nothing else.
//!
//! - **`organization`:** `member_removed` is an [`MembershipChange::OrganisationRemoval`], and
//!   `member_added` an [`MembershipChange::OrganisationMember`], of `membership.user.id`.
//! - **`membership`:** `added` and `removed`, a team membership, are an
//!   [`MembershipChange::OrganisationMember`] of `member.id`.
//! - **`member`:** `added`, `edited` and `removed` are a [`MembershipChange::Collaborator`] of
//!   `member.id` on `repository.full_name`.
//! - **`team`:** `added_to_repository`, `removed_from_repository`, and `edited` with a
//!   `repository`, are a [`MembershipChange::Repository`] of that repository; `deleted`, and
//!   `edited` without a `repository`, an [`MembershipChange::Organisation`].
//!
//! Every other event or action, and a payload without the field a change needs, gives `None`.

use serde_json::Value;

/// What one membership or collaborator delivery changes, by the narrowest key its payload names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MembershipChange {
    /// A person left the organisation: an `organization` `member_removed` delivery.
    OrganisationRemoval {
        /// The organisation's login, as the delivery spells it.
        organisation: String,
        /// The person's GitHub user id.
        user: u64,
    },
    /// A person joined the organisation, or one of its teams, or left a team.
    OrganisationMember {
        /// The organisation's login, as the delivery spells it.
        organisation: String,
        /// The person's GitHub user id.
        user: u64,
    },
    /// A repository's collaborator was added, changed or removed: a `member` delivery.
    Collaborator {
        /// The repository, `owner/name`, as the delivery spells it.
        repository: String,
        /// The collaborator's GitHub user id.
        user: u64,
    },
    /// A team's access to one repository changed, for members the payload does not name.
    Repository {
        /// The repository, `owner/name`, as the delivery spells it.
        repository: String,
    },
    /// A team changed across the organisation, for repositories and members the payload does
    /// not name.
    Organisation {
        /// The organisation's login, as the delivery spells it.
        organisation: String,
    },
}

/// The change a delivery of `event` with `payload` makes, as the module doc lists; `None` for
/// any other event or action, and for a payload without the field the change needs.
pub fn membership_change(event: &str, payload: &Value) -> Option<MembershipChange> {
    let action = payload.get("action")?.as_str()?;
    match (event, action) {
        ("organization", "member_removed") => Some(MembershipChange::OrganisationRemoval {
            organisation: organisation(payload)?,
            user: payload
                .get("membership")?
                .get("user")?
                .get("id")?
                .as_u64()?,
        }),
        ("organization", "member_added") => Some(MembershipChange::OrganisationMember {
            organisation: organisation(payload)?,
            user: payload
                .get("membership")?
                .get("user")?
                .get("id")?
                .as_u64()?,
        }),
        ("membership", "added" | "removed") => Some(MembershipChange::OrganisationMember {
            organisation: organisation(payload)?,
            user: member(payload)?,
        }),
        ("member", "added" | "edited" | "removed") => Some(MembershipChange::Collaborator {
            repository: repository(payload)?,
            user: member(payload)?,
        }),
        ("team", "added_to_repository" | "removed_from_repository") => {
            Some(MembershipChange::Repository {
                repository: repository(payload)?,
            })
        }
        ("team", "edited") => match repository(payload) {
            Some(repository) => Some(MembershipChange::Repository { repository }),
            None => Some(MembershipChange::Organisation {
                organisation: organisation(payload)?,
            }),
        },
        ("team", "deleted") => Some(MembershipChange::Organisation {
            organisation: organisation(payload)?,
        }),
        _ => None,
    }
}

/// `organization.login`, when it is a non-empty string.
fn organisation(payload: &Value) -> Option<String> {
    text(payload.get("organization")?.get("login")?)
}

/// `repository.full_name`, when it is a non-empty string.
fn repository(payload: &Value) -> Option<String> {
    text(payload.get("repository")?.get("full_name")?)
}

/// `member.id`.
fn member(payload: &Value) -> Option<u64> {
    payload.get("member")?.get("id")?.as_u64()
}

/// `value` as an owned string, when it is a non-empty one.
fn text(value: &Value) -> Option<String> {
    value
        .as_str()
        .filter(|text| !text.is_empty())
        .map(str::to_owned)
}
