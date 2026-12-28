//! The action endpoint table, design #634 §9 input 6 and §12: for each `ActionKind`, the
//! permissions its GitHub endpoint needs, the least repository role it is offered to, whether
//! that endpoint accepts a user token (R11), and whether a person is ever offered the action
//! (N2).
//!
//! The rows name the `permissions()` functions of the `crates/github` operation families and
//! never spell out a permission, so each permission set has one source. The roles are GitHub's
//! own floors for the endpoints; GitHub still caps every write at the person's rights (B2).

use mintswarm_domain::tracker::RepoRole;
use mintswarm_github::{
    CommentClient, FieldClient, IssueWrites, LabelWrites, MergeClient, OrgAdmin, Permissions,
    RepoAdmin, ReviewWrites, SettingsWrites,
};
use mintswarm_proto::auth::v1::ActionKind;

/// One row of the action endpoint table.
#[derive(Clone, Copy, Debug)]
pub struct Endpoint {
    /// The `permissions()` function of the operation family whose endpoint the action calls.
    pub permissions: fn() -> Permissions,
    /// The least repository role the action is offered to; a lower role is refused as
    /// insufficient.
    pub role: RepoRole,
    /// Whether GitHub accepts a user token on the endpoint (R11).
    pub user_token: bool,
    /// Whether a person is ever offered the action: false only for merge (N2).
    pub offered_to_person: bool,
}

/// A row for an action a person is offered.
const fn offered(permissions: fn() -> Permissions, role: RepoRole, user_token: bool) -> Endpoint {
    Endpoint {
        permissions,
        role,
        user_token,
        offered_to_person: true,
    }
}

/// The row of `kind`, or `None` for `Unspecified`, which is never sent.
///
/// The match has one arm per value and no wildcard, so a new `ActionKind` value does not
/// compile until it has a row.
pub fn endpoint(kind: ActionKind) -> Option<Endpoint> {
    match kind {
        ActionKind::Unspecified => None,
        ActionKind::Comment
        | ActionKind::ApproveDesign
        | ActionKind::ApprovePlan
        | ActionKind::ApproveDecomposition => {
            Some(offered(CommentClient::permissions, RepoRole::Read, true))
        }
        ActionKind::EditComment | ActionKind::React => {
            Some(offered(IssueWrites::permissions, RepoRole::Read, true))
        }
        ActionKind::UpdateArtefact => {
            Some(offered(IssueWrites::permissions, RepoRole::Write, true))
        }
        ActionKind::AddLabel | ActionKind::RemoveLabel => {
            Some(offered(LabelWrites::permissions, RepoRole::Triage, true))
        }
        ActionKind::SetField => Some(offered(FieldClient::permissions, RepoRole::Triage, true)),
        ActionKind::Review => Some(offered(ReviewWrites::permissions, RepoRole::Read, true)),
        ActionKind::SettingsWrite => {
            Some(offered(SettingsWrites::permissions, RepoRole::Write, true))
        }
        ActionKind::BranchProtection | ActionKind::Rulesets | ActionKind::RepositorySettings => {
            Some(offered(RepoAdmin::permissions, RepoRole::Admin, true))
        }
        ActionKind::IssueTypes | ActionKind::IssueFields => {
            Some(offered(OrgAdmin::permissions, RepoRole::Admin, true))
        }
        ActionKind::Merge => Some(Endpoint {
            permissions: MergeClient::permissions,
            role: RepoRole::Write,
            user_token: true,
            offered_to_person: false,
        }),
    }
}
