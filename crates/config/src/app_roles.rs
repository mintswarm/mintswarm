//! The App roles a project's actions name, resolved per code repository through the project's
//! installations (design #900 §5.2), and the check that every code repository has its
//! repository settings document (design #900 §10.1). Both are pure: they read a
//! [`ProjectRecord`] and a loaded [`ProjectConfig`] and call no host.
//!
//! [`role_installation`] is the one resolution: the installation of a role on a repository's
//! account. [`unresolved_roles`] walks every action row of the project's settings and of each
//! repository settings document and returns each App role that resolves to nothing as an
//! [`UnresolvedRole`]. [`missing_repository_settings`] returns the repo keys of the code
//! repositories with no repository settings document.

use mintswarm_domain::ids::RepoKey;
use mintswarm_domain::project::{AppRole, CodeRepository, Installation, ProjectRecord};

use crate::homes::DocumentKind;
use crate::project_config::{ProjectConfig, ProjectConfigError};
use crate::trust::{Action, RoleActionTable};

/// An App role an action names that resolves to no installation for a code repository: the
/// action trusts no App with that role on the repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnresolvedRole {
    /// The action whose row names the role.
    pub action: Action,
    /// The code repository the role does not resolve for.
    pub repo_key: RepoKey,
    /// The role named.
    pub role: AppRole,
}

/// The installation that serves `role` for `repository`: the one on the repository's host whose
/// account is the owner part of its locator, compared in ASCII lower case as the record compares
/// accounts, and whose role is `role`. `None` when the record holds none; an installation without
/// a role resolves no role.
pub fn role_installation<'a>(
    record: &'a ProjectRecord,
    repository: &CodeRepository,
    role: AppRole,
) -> Option<&'a Installation> {
    let owner = repository
        .repository
        .split_once('/')
        .map_or(repository.repository.as_str(), |(owner, _)| owner);
    record.installations().iter().find(|installation| {
        installation.host == repository.host
            && installation.account.0.eq_ignore_ascii_case(owner)
            && installation.role == Some(role)
    })
}

/// Every App role the project's actions name that [`role_installation`] resolves to nothing,
/// one entry per action, code repository and role: for each code repository in the record's
/// order and each action of [`Action::ALL`], the row comes from `settings.yaml` `actions` for an
/// action whose [`Action::home`] is [`DocumentKind::Settings`], and from the repository's
/// settings document otherwise.
///
/// An [`ProjectConfigError::UnmappedApp`] of either table, from actions split from `config.yaml`
/// without a pair for an App slug they name, is returned, never read as naming no role.
pub fn unresolved_roles(
    record: &ProjectRecord,
    config: &ProjectConfig,
) -> Result<Vec<UnresolvedRole>, ProjectConfigError> {
    let settings = config.actions()?;
    let mut unresolved = Vec::new();
    for repository in record.repositories() {
        let repository_table = config.repository_actions(&repository.repo_key)?;
        for action in Action::ALL {
            let table: Option<&RoleActionTable> = match action.home() {
                DocumentKind::Settings => Some(settings),
                _ => repository_table,
            };
            let Some(table) = table else {
                continue;
            };
            for role in &table.get(action).apps {
                if role_installation(record, repository, *role).is_none() {
                    unresolved.push(UnresolvedRole {
                        action,
                        repo_key: repository.repo_key.clone(),
                        role: *role,
                    });
                }
            }
        }
    }
    Ok(unresolved)
}

/// The repo keys of the code repositories with no repository settings document,
/// `repository-settings/<repo-key>.yaml` at the settings location, in the record's order.
pub fn missing_repository_settings(config: &ProjectConfig) -> Vec<RepoKey> {
    config
        .repository_settings_documents()
        .iter()
        .filter(|(_, optional)| optional.document.is_none())
        .map(|(repo_key, _)| repo_key.clone())
        .collect()
}
