//! The fallback URLs, design #634 §9 and §12: the GitHub page where a person performs an action
//! themselves when the plane does not perform it for them.
//!
//! - reviews: the pull request's files view;
//! - replies, edits of a comment and reactions on a comment: the comment's anchor;
//! - labels, fields, approvals, artefact updates and comments: the issue, or the pull request
//!   for a pull request target ("the issue or PR", §12);
//! - merge: the pull request;
//! - branch protection, rulesets and repository settings: the repository's settings pages;
//! - issue types and issue fields: the organisation's settings page;
//! - a settings-branch write: the repository's branches, where its settings branch is;
//! - the plane administration actions of §10.1: the repository's page. `decide` never reaches
//!   this arm, because it stops at an action without an endpoint row.

use mintswarm_domain::hosting::GitHost;
use mintswarm_proto::auth::v1::ActionKind;

use super::Target;

/// The fallback URL of `action` on `target`, on the git host `git`.
pub fn fallback_url(git: &GitHost, action: ActionKind, target: &Target) -> String {
    let repository = target.repository();
    let number = target.number();
    let base = format!("https://{git}/{repository}");
    match action {
        ActionKind::Review => format!("{base}/pull/{number}/files"),
        ActionKind::Merge => format!("{base}/pull/{number}"),
        ActionKind::BranchProtection => format!("{base}/settings/branches"),
        ActionKind::Rulesets => format!("{base}/settings/rules"),
        ActionKind::RepositorySettings => format!("{base}/settings"),
        ActionKind::IssueTypes | ActionKind::IssueFields => {
            let organisation = repository
                .split_once('/')
                .map_or(repository, |(owner, _)| owner);
            format!("https://{git}/organizations/{organisation}/settings")
        }
        ActionKind::SettingsWrite => format!("{base}/branches"),
        ActionKind::AcceptOwners
        | ActionKind::RunnerRegistrationToken
        | ActionKind::LoginToken
        | ActionKind::RevokeAnySession
        | ActionKind::PlaneSettings => base,
        ActionKind::Unspecified
        | ActionKind::Comment
        | ActionKind::EditComment
        | ActionKind::React
        | ActionKind::UpdateArtefact
        | ActionKind::AddLabel
        | ActionKind::RemoveLabel
        | ActionKind::SetField
        | ActionKind::ApproveDesign
        | ActionKind::ApprovePlan
        | ActionKind::ApproveDecomposition => match target {
            Target::Item { .. } => format!("{base}/issues/{number}"),
            Target::Pull { .. } => format!("{base}/pull/{number}"),
            Target::Comment { comment, .. } => {
                format!("{base}/issues/{number}#issuecomment-{comment}")
            }
        },
    }
}
