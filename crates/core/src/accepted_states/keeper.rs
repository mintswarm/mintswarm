//! The keeper's ownership reads of one repository, over `GitHubReads` and its repository reads,
//! with a `RulesetClient` for the branch rules read, and the file reads of the pending change,
//! each with a keeper installation token for that repository.

use std::fmt;
use std::sync::Arc;

use mintswarm_domain::auth::MergedChange;
use mintswarm_domain::hosting::{CodeOwnersFile, RepoReadError, RepoReads};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::tracker::{Kinds, Login, RepoRole};
use mintswarm_domain::vcs::{BranchName, RepoPath};
use mintswarm_github::{
    BranchRule, ClientError, Clock, CommitRange, ContentLimiter, EMPTY_TREE, GitHubReads,
    GitHubRepoReads, Permissions, RangeCommit, RulesetClient, Token, TokenClient,
};

use super::rules::BranchRulesReads;
use super::{
    CommitFacts, FileList, FileReads, FileText, OwnershipRead, OwnershipReads, Unavailable,
};

/// The keeper's [`OwnershipReads`], [`BranchRulesReads`] and [`FileReads`] of one repository:
/// each read mints
/// a keeper token for that repository alone with [`KeeperOwnershipReads::permissions`], through
/// the plane's limited token client, except the branch rules read, whose token asks only for
/// [`RulesetClient::read_permissions`], metadata read. An error reaches its caller as
/// [`Unavailable`] with the read's name and the plane's own error text; no GitHub text passes
/// through.
pub struct KeeperOwnershipReads {
    tokens: Arc<TokenClient>,
    owner: String,
    name: String,
    reads: GitHubReads,
    /// The branch rules read's client; its limiter budgets creates only, which it never sends.
    rulesets: RulesetClient,
}

impl fmt::Debug for KeeperOwnershipReads {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeeperOwnershipReads")
            .field("repository", &format!("{}/{}", self.owner, self.name))
            .finish_non_exhaustive()
    }
}

impl KeeperOwnershipReads {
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
        let rulesets = RulesetClient::new(
            api_base,
            owner,
            name,
            Arc::new(ContentLimiter::new(Clock::system())),
        )?;
        Ok(Self {
            tokens,
            owner: owner.to_owned(),
            name: name.to_owned(),
            reads,
            rulesets,
        })
    }

    /// The permissions a read's token asks for: contents and metadata read for the branch,
    /// commit, comparison and CODEOWNERS reads ([`GitHubRepoReads::permissions`]), and issues
    /// and pull requests read for a commit's pull request, its merger and its review timeline.
    pub fn permissions() -> Permissions {
        GitHubRepoReads::permissions().and(Permissions::read(["issues", "pull_requests"]))
    }

    /// A keeper token for the repository, its failure as the unavailable `read`.
    async fn token(&self, read: &'static str) -> Result<Token, Unavailable> {
        self.token_with(read, &Self::permissions()).await
    }

    /// A keeper token for the repository with `permissions`, its failure as the unavailable
    /// `read`.
    async fn token_with(
        &self,
        read: &'static str,
        permissions: &Permissions,
    ) -> Result<Token, Unavailable> {
        self.tokens
            .token(&self.owner, &self.name, permissions)
            .await
            .map_err(|error| unavailable(read, &error))
    }
}

/// `error` of `read` as [`Unavailable`].
fn unavailable(read: &'static str, error: &dyn fmt::Display) -> Unavailable {
    Unavailable {
        read,
        error: error.to_string(),
    }
}

impl OwnershipReads for KeeperOwnershipReads {
    fn default_name(&self) -> OwnershipRead<'_, BranchName> {
        Box::pin(async move {
            const READ: &str = "default_name";
            let token = self.token(READ).await?;
            self.reads
                .repo_reads(&token)
                .default_branch()
                .await
                .map_err(|error| unavailable(READ, &error))
        })
    }

    fn branch_head<'a>(&'a self, branch: &'a BranchName) -> OwnershipRead<'a, Option<RevId>> {
        Box::pin(async move {
            const READ: &str = "branch_head";
            let token = self.token(READ).await?;
            self.reads
                .repo_reads(&token)
                .find_branch_head(branch)
                .await
                .map_err(|error| unavailable(READ, &error))
        })
    }

    fn commit<'a>(&'a self, commit: &'a RevId) -> OwnershipRead<'a, CommitFacts> {
        Box::pin(async move {
            const READ: &str = "commit";
            let token = self.token(READ).await?;
            let reads = self.reads.repo_reads(&token);
            let change = reads
                .commit_change(commit)
                .await
                .map_err(|error| unavailable(READ, &error))?;
            let codeowners_change = reads
                .codeowners_changed(&change)
                .await
                .map_err(|error| unavailable(READ, &error))?;
            Ok(CommitFacts {
                first_parent: change.parents.first().cloned(),
                empty_tree: change.tree.0 == EMPTY_TREE,
                codeowners_change,
            })
        })
    }

    fn compare<'a>(
        &'a self,
        base: &'a RevId,
        head: &'a RevId,
    ) -> OwnershipRead<'a, Option<CommitRange>> {
        Box::pin(async move {
            const READ: &str = "compare";
            let token = self.token(READ).await?;
            self.reads
                .repo_reads(&token)
                .compare_range(base, head)
                .await
                .map_err(|error| unavailable(READ, &error))
        })
    }

    fn range_commits<'a>(
        &'a self,
        base: &'a RevId,
        head: &'a RevId,
    ) -> OwnershipRead<'a, Vec<RangeCommit>> {
        Box::pin(async move {
            const READ: &str = "range_commits";
            let token = self.token(READ).await?;
            self.reads
                .repo_reads(&token)
                .range_commits(base, head)
                .await
                .map_err(|error| unavailable(READ, &error))
        })
    }

    fn merged_change<'a>(&'a self, commit: &'a RevId) -> OwnershipRead<'a, Option<MergedChange>> {
        Box::pin(async move {
            const READ: &str = "merged_change";
            let token = self.token(READ).await?;
            self.reads
                .read_merged_change(&token, commit)
                .await
                .map_err(|error| unavailable(READ, &error))
        })
    }

    fn codeowners_at<'a>(&'a self, commit: &'a RevId) -> OwnershipRead<'a, Option<CodeOwnersFile>> {
        Box::pin(async move {
            const READ: &str = "codeowners";
            let token = self.token(READ).await?;
            self.reads
                .repo_reads(&token)
                .codeowners(commit)
                .await
                .map_err(|error| unavailable(READ, &error))
        })
    }

    fn role<'a>(&'a self, login: &'a Login) -> OwnershipRead<'a, RepoRole> {
        Box::pin(async move {
            const READ: &str = "role";
            let token = self.token(READ).await?;
            self.reads
                .read_permission(&token, login)
                .await
                .map_err(|error| unavailable(READ, &error))
        })
    }
}

impl BranchRulesReads for KeeperOwnershipReads {
    fn branch_rules<'a>(&'a self, branch: &'a BranchName) -> OwnershipRead<'a, Vec<BranchRule>> {
        Box::pin(async move {
            const READ: &str = "branch_rules";
            let token = self
                .token_with(READ, &RulesetClient::read_permissions())
                .await?;
            self.rulesets
                .branch_rules(&token, branch)
                .await
                .map_err(|error| unavailable(READ, &error))
        })
    }
}

impl FileReads for KeeperOwnershipReads {
    fn text_at<'a>(
        &'a self,
        commit: &'a RevId,
        path: &'a str,
    ) -> OwnershipRead<'a, Option<FileText>> {
        Box::pin(async move {
            const READ: &str = "file_text";
            let token = self.token(READ).await?;
            match self
                .reads
                .repo_reads(&token)
                .read_text(commit, &RepoPath(path.as_bytes().to_vec()))
                .await
            {
                Ok(text) => Ok(text.map(FileText::Text)),
                Err(RepoReadError::NotText) => Ok(Some(FileText::NotText)),
                Err(RepoReadError::TooLarge) => Ok(Some(FileText::TooLarge)),
                Err(error) => Err(unavailable(READ, &error)),
            }
        })
    }

    fn files_under<'a>(&'a self, commit: &'a RevId, dir: &'a str) -> OwnershipRead<'a, FileList> {
        Box::pin(async move {
            const READ: &str = "file_list";
            let token = self.token(READ).await?;
            let listing = match self.reads.repo_reads(&token).list_files(commit, dir).await {
                Ok(listing) => listing,
                Err(RepoReadError::TooLarge) => return Ok(FileList::TooLarge),
                Err(error) => return Err(unavailable(READ, &error)),
            };
            listing
                .files
                .into_iter()
                .map(|path| {
                    String::from_utf8(path.0).map_err(|_| Unavailable {
                        read: READ,
                        error: "a listed path is not UTF-8".to_owned(),
                    })
                })
                .collect::<Result<_, _>>()
                .map(FileList::Files)
        })
    }
}
