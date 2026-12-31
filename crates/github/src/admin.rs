//! The permissions of the administration families and of the settings-branch write, design #634
//! §4 and R12. No call is made here: the admin clients make the calls, and their `permissions()`
//! return these sets. [`RepoAdmin`] is the set of
//! [`BranchProtectionWrites`](crate::BranchProtectionWrites),
//! [`RulesetClient::create_permissions`](crate::RulesetClient::create_permissions) and
//! [`RepositorySettingsWrites`](crate::RepositorySettingsWrites); [`OrgAdmin`] is the set of
//! [`IssueTypeWrites`](crate::IssueTypeWrites) and [`IssueFieldWrites`](crate::IssueFieldWrites).
//! [`SettingsWrites`]' calls are still the settings-change flow's.

use crate::token::Permissions;

/// Repository administration: branch protection, rulesets and the repository's settings.
pub struct RepoAdmin;

impl RepoAdmin {
    /// The repository admin permissions: writing the repository's administration, and reading
    /// its metadata (R12), as GitHub's branch protection, rulesets and repository endpoints
    /// (<https://docs.github.com/en/rest/branches/branch-protection>,
    /// <https://docs.github.com/en/rest/repos/rules>,
    /// <https://docs.github.com/en/rest/repos/repos#update-a-repository>) ask.
    pub fn permissions() -> Permissions {
        Permissions::write(["administration"]).and(Permissions::read(["metadata"]))
    }
}

/// Organisation administration: the organisation's issue types and issue fields.
pub struct OrgAdmin;

impl OrgAdmin {
    /// The organisation admin permissions: writing the organisation's issue types and issue
    /// fields (R12). `issue_types` is the permission GitHub's issue types endpoints
    /// (<https://docs.github.com/en/rest/orgs/issue-types>) ask for. `issue_fields` is R12's
    /// finding: no GitHub page for it is cited here, and the name is the one the keeper App's
    /// manifest (`.mintswarm/dogfood/github/manifests/mintswarm-dev-keeper.json`) asks for
    /// beside `issue_types`. They are organisation permissions, granted on the App's installation
    /// on the organisation; neither is a repository's `administration`.
    pub fn permissions() -> Permissions {
        Permissions::write(["issue_types", "issue_fields"])
    }
}

/// The keeper's settings-branch write: the settings-change PR on
/// `mintswarm-settings-change/<id>` of #630's settings-change flow
/// (`docs/architecture/permissions.md`, "The settings-change flow").
pub struct SettingsWrites;

impl SettingsWrites {
    /// The settings-branch write permissions: writing contents to push the branch, writing pull
    /// requests to open the settings-change PR, and reading the repository's metadata (R12).
    /// The write path is #630's settings-change flow; the administration plan's child owns any
    /// change to this set.
    pub fn permissions() -> Permissions {
        Permissions::write(["contents", "pull_requests"]).and(Permissions::read(["metadata"]))
    }
}

#[cfg(test)]
mod tests {
    use super::{OrgAdmin, RepoAdmin, SettingsWrites};
    use crate::token::Permissions;

    #[test]
    fn repository_admin_writes_administration_and_reads_metadata() {
        assert_eq!(
            RepoAdmin::permissions(),
            Permissions::write(["administration"]).and(Permissions::read(["metadata"]))
        );
    }

    #[test]
    fn organisation_admin_writes_issue_types_and_issue_fields() {
        assert_eq!(
            OrgAdmin::permissions(),
            Permissions::write(["issue_fields", "issue_types"])
        );
    }

    #[test]
    fn the_settings_write_writes_contents_and_pull_requests_and_reads_metadata() {
        assert_eq!(
            SettingsWrites::permissions(),
            Permissions::write(["contents", "pull_requests"]).and(Permissions::read(["metadata"]))
        );
    }

    #[test]
    fn neither_organisation_admin_nor_the_settings_write_holds_administration() {
        for permissions in [OrgAdmin::permissions(), SettingsWrites::permissions()] {
            assert_eq!(
                Permissions::read(["administration"]).outside(&permissions),
                Some("administration"),
                "{permissions:?}"
            );
        }
    }
}
