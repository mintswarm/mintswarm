//! CODEOWNERS ownership at accepted states (design #634 §9 input 4, §10.1 and §14): whether the
//! CODEOWNERS file at the accepted commit of a project's default branch names a person for the
//! mintswarm config.
//!
//! The commit comes only from an [`AcceptedStateSource`], never from a request. The plane serves
//! the store-backed
//! [`StoredAcceptedStates`](crate::accepted_states::StoredAcceptedStates), which the
//! accepted-state recompute keeps up to date; [`NoAcceptedState`] gives none, for the tests that
//! need no state. With no commit no file is read and ownership is empty, the §14 case of no
//! config owners. With a commit, the file is read through [`CodeOwnersAt`] and judged with
//! [`named_owners`] on [`CONFIG_PATH`], counting individual logins with write access only, as the
//! approval cover does: teams are not resolved and e-mail owners never count.

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use mintswarm_domain::codeowners::{self, Owner};
use mintswarm_domain::hosting::CodeOwnersFile;
use mintswarm_domain::ids::{ProjectId, RevId};
use mintswarm_domain::tracker::{CodeOwners, Kinds, Login, RepoRole};
use mintswarm_github::{ClientError, GitHubReads, Permissions, TokenClient};

/// The path whose CODEOWNERS rule names the config's owners.
pub const CONFIG_PATH: &str = ".mintswarm/config.yaml";

/// A boxed future of a source or reader, its error as text.
pub type Read<'a, T> = Pin<Box<dyn Future<Output = Result<T, String>> + Send + 'a>>;

/// What gives the accepted commits of a project's default branch and of its settings location.
pub trait AcceptedStateSource: Send + Sync {
    /// The accepted commit of `project`'s default branch, or `None` when it has no accepted
    /// state.
    fn default_branch<'a>(&'a self, project: &'a ProjectId) -> Read<'a, Option<RevId>>;

    /// The accepted commit of `project`'s settings location, or `None` when it has no accepted
    /// state: the default branch's for a settings location on the default branch.
    fn settings_location<'a>(&'a self, project: &'a ProjectId) -> Read<'a, Option<RevId>>;
}

/// The accepted-state source of the tests that need no state: no branch has an accepted state.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoAcceptedState;

impl AcceptedStateSource for NoAcceptedState {
    fn default_branch<'a>(&'a self, _project: &'a ProjectId) -> Read<'a, Option<RevId>> {
        Box::pin(async { Ok(None) })
    }

    fn settings_location<'a>(&'a self, _project: &'a ProjectId) -> Read<'a, Option<RevId>> {
        Box::pin(async { Ok(None) })
    }
}

/// Reads the CODEOWNERS file in force at a commit.
pub trait CodeOwnersAt: Send + Sync {
    /// The CODEOWNERS file at `rev`, or `None` when the commit holds none.
    fn codeowners_at(&self, rev: RevId) -> Read<'_, Option<CodeOwnersFile>>;
}

impl<T> CodeOwnersAt for T
where
    T: CodeOwners + Send + Sync,
    T::Error: std::fmt::Display,
{
    fn codeowners_at(&self, rev: RevId) -> Read<'_, Option<CodeOwnersFile>> {
        Box::pin(async move {
            self.read_codeowners(rev)
                .await
                .map_err(|error| error.to_string())
        })
    }
}

/// The keeper's CODEOWNERS reads of one repository: a token of the keeper's limited client with
/// contents and metadata read, and `GitHubRepoReads::codeowners` at the commit.
pub struct KeeperCodeOwners {
    tokens: Arc<TokenClient>,
    owner: String,
    name: String,
    reads: GitHubReads,
}

impl fmt::Debug for KeeperCodeOwners {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeeperCodeOwners")
            .field("repository", &format!("{}/{}", self.owner, self.name))
            .finish_non_exhaustive()
    }
}

impl KeeperCodeOwners {
    /// The reads of `repository`, `owner/name`, on the API at `api_base`, minting with
    /// `tokens`.
    ///
    /// # Errors
    ///
    /// [`ClientError`] when the repository's name is not one GitHub accepts, or the client
    /// cannot be built.
    pub fn new(
        api_base: &str,
        tokens: Arc<TokenClient>,
        repository: &str,
    ) -> Result<Self, ClientError> {
        let Some((owner, name)) = repository.split_once('/') else {
            return Err(ClientError::InvalidName {
                what: "repository",
                value: repository.to_owned(),
            });
        };
        let reads = GitHubReads::new(
            api_base,
            owner,
            name,
            Kinds::issue_types([]),
            Vec::new(),
            Login(String::new()),
        )?;
        Ok(Self {
            tokens,
            owner: owner.to_owned(),
            name: name.to_owned(),
            reads,
        })
    }

    /// The permissions a read's token asks for: contents and metadata read.
    pub fn permissions() -> Permissions {
        Permissions::read(["contents", "metadata"])
    }
}

impl CodeOwnersAt for KeeperCodeOwners {
    fn codeowners_at(&self, rev: RevId) -> Read<'_, Option<CodeOwnersFile>> {
        Box::pin(async move {
            let token = self
                .tokens
                .token(&self.owner, &self.name, &Self::permissions())
                .await
                .map_err(|error| error.to_string())?;
            self.reads
                .repo_reads(&token)
                .codeowners(&rev)
                .await
                .map_err(|error| error.to_string())
        })
    }
}

/// Whether CODEOWNERS at the accepted commit `source` gives for `project` names `login`, with
/// `role`, for [`CONFIG_PATH`]. False, with nothing read, when the source gives no commit.
///
/// # Errors
///
/// The source's or the reader's error, as text.
pub async fn config_owner(
    source: &dyn AcceptedStateSource,
    reader: &dyn CodeOwnersAt,
    project: &ProjectId,
    login: &Login,
    role: RepoRole,
) -> Result<bool, String> {
    let Some(commit) = source.default_branch(project).await? else {
        return Ok(false);
    };
    let Some(file) = reader.codeowners_at(commit).await? else {
        return Ok(false);
    };
    if !role.can_write() {
        return Ok(false);
    }
    Ok(named_owners(&file.text, CONFIG_PATH)
        .iter()
        .any(|named| named.0.eq_ignore_ascii_case(&login.0)))
}

/// The individual logins that the last rule of the CODEOWNERS `text` matching `path` names, in
/// the rule's order: none when no rule matches. Teams and e-mail owners are left out.
pub fn named_owners(text: &str, path: &str) -> Vec<Login> {
    let parsed = codeowners::parse(text);
    parsed
        .rules
        .matching_rule(path)
        .map(|rule| {
            rule.owners
                .iter()
                .filter_map(|owner| match owner {
                    Owner::User(named) => Some(named.clone()),
                    Owner::Team(_) | Owner::Email(_) => None,
                })
                .collect()
        })
        .unwrap_or_default()
}
