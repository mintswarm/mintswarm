//! [`GitHubReconcileReads`], the `reconcile` and `reconcile_pull` handlers' tracker reads on
//! GitHub.
//!
//! It keeps one [`GitHubReads`] per repository, built from the project's loaded settings: issue
//! types resolve through their [`Kinds`](mintswarm_github::Kinds), and their trusted authors are
//! the client's. Beside it sits one [`FieldClient`] for the repository's organisation issue
//! fields, whose ETag cache revalidates each read with `If-None-Match`. Both are kept until the
//! settings' commit changes, so the rate-limit pause and the cache hold across runs. Each read
//! asks the App for a read-only installation token for the repository, and the issue is read
//! without its comments. The pull reads use the same clients, one per code repository, and so
//! does the sweep's [`PullListing`], which lists a code repository's open or closed pull
//! requests. The reads of an open `approve_pr` call's reviewers use them too: the changed files and
//! each reviewer's role with the read-only token, the head of the base branch with the repository
//! reads' token, and the CODEOWNERS file with one that may also read the repository's contents.
//! The members of a team of the repository's owner, which end a team's review request, are read
//! with a token for [`GitHubReads::team_permissions`], the organisation's members and the
//! repository's metadata; a team GitHub does not find stays [`ReadError::NotFound`].

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use mintswarm_domain::field::FieldError;
use mintswarm_domain::hosting::{CodeOwnersFile, RepoReadError, RepoReads};
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::tracker::{
    ChangedFile, Dependency, Direction, Issue, LabelSetters, Login, ParentIssue, PullDetail,
    RepoRole, RequestedReviewers, Review,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{
    FieldClient, GitHubReads, GitHubRepoReads, PullState, PullSummary, ReadError, Token, TokenError,
};

use super::ReconcileReads;
use super::pull::PullReads;
use crate::item_dag::sweep::PullListing;
use crate::tracker::github::{GitHubTrackerError, InstallationTokens};
use crate::watch::AdmissionSettings;

/// The `reconcile` reads on the API at one base URL, with installation tokens from `T`.
pub struct GitHubReconcileReads<T> {
    tokens: Arc<T>,
    api_base: String,
    bot: Login,
    /// Each repository's clients, with the settings' commit they were built from.
    clients: Mutex<HashMap<String, Clients>>,
}

/// One repository's clients, built from the settings at `commit`.
struct Clients {
    commit: RevId,
    reads: Arc<GitHubReads>,
    fields: Arc<FieldClient>,
}

impl<T> std::fmt::Debug for GitHubReconcileReads<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHubReconcileReads")
            .field("api_base", &self.api_base)
            .field("bot", &self.bot)
            .finish_non_exhaustive()
    }
}

impl<T: InstallationTokens> GitHubReconcileReads<T> {
    /// The reads on the API at `api_base`, with tokens from `tokens`, as the App whose bot login
    /// is `bot`.
    pub fn new(api_base: &str, tokens: Arc<T>, bot: Login) -> Self {
        Self {
            tokens,
            api_base: api_base.to_owned(),
            bot,
            clients: Mutex::default(),
        }
    }

    /// The clients of `repository` (`owner/name`) for `settings`, built again when the
    /// settings commit changed; a client that cannot be built is a transport error.
    fn clients(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
    ) -> Result<(Arc<GitHubReads>, Arc<FieldClient>), String> {
        let (owner, repo) = split(repository);
        // A writer only replaces one entry, so a poisoned table is still consistent.
        let mut clients = self.clients.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(kept) = clients.get(repository)
            && kept.commit == settings.settings_commit
        {
            return Ok((Arc::clone(&kept.reads), Arc::clone(&kept.fields)));
        }
        let reads = GitHubReads::new(
            &self.api_base,
            owner,
            repo,
            settings.kinds.clone(),
            settings.trust.authors.clone(),
            self.bot.clone(),
        )
        .map_err(|error| error.to_string())?;
        let fields = FieldClient::new(&self.api_base, owner, repo).map_err(|e| e.to_string())?;
        let kept = Clients {
            commit: settings.settings_commit.clone(),
            reads: Arc::new(reads),
            fields: Arc::new(fields),
        };
        let pair = (Arc::clone(&kept.reads), Arc::clone(&kept.fields));
        clients.insert(repository.to_owned(), kept);
        Ok(pair)
    }

    /// A read-only installation token for `repository`.
    async fn read_token(&self, repository: &str) -> Result<Token, TokenError> {
        let (owner, repo) = split(repository);
        self.tokens
            .token(owner, repo, &GitHubReads::permissions())
            .await
    }

    /// The reads client of `repository` for `settings`, and a read-only token for it.
    async fn client(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
    ) -> Result<(Arc<GitHubReads>, Token), GitHubTrackerError> {
        let (reads, _) = self
            .clients(repository, settings)
            .map_err(ReadError::Transport)?;
        let token = self.read_token(repository).await?;
        Ok((reads, token))
    }
}

/// `owner/name` split at its slash.
fn split(repository: &str) -> (&str, &str) {
    repository.split_once('/').unwrap_or((repository, ""))
}

impl<T: InstallationTokens> ReconcileReads for GitHubReconcileReads<T> {
    type Error = GitHubTrackerError;

    async fn read_issue(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        issue: IssueNumber,
    ) -> Result<Issue, GitHubTrackerError> {
        let (client, token) = self.client(repository, settings).await?;
        Ok(client.read_issue_alone(&token, issue).await?)
    }

    async fn read_blockers(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        issue: IssueNumber,
    ) -> Result<Vec<Dependency>, GitHubTrackerError> {
        let (client, token) = self.client(repository, settings).await?;
        Ok(client
            .read_dependencies(&token, issue, Direction::BlockedBy)
            .await?)
    }

    async fn read_label_setters(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        issue: IssueNumber,
        labels: &[String],
    ) -> Result<LabelSetters, GitHubTrackerError> {
        let (client, token) = self.client(repository, settings).await?;
        Ok(client.read_label_setters(&token, issue, labels).await?)
    }

    async fn read_parent(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        issue: IssueNumber,
    ) -> Result<Option<ParentIssue>, GitHubTrackerError> {
        let (client, token) = self.client(repository, settings).await?;
        Ok(client.read_parent(&token, issue).await?)
    }

    /// One pass of the repository's [`FieldClient`] with a read-only token: the issue's
    /// `issue-field-values` are fetched once, revalidated against the client's ETag cache.
    async fn read_named_fields(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        issue: IssueNumber,
        names: &[String],
    ) -> Result<Vec<Option<String>>, FieldError> {
        let (_, fields) = self
            .clients(repository, settings)
            .map_err(FieldError::Transport)?;
        let token = self
            .read_token(repository)
            .await
            .map_err(|error| match error {
                TokenError::Exhausted(exhausted) => FieldError::Exhausted(exhausted),
                other => FieldError::Transport(other.to_string()),
            })?;
        let pass = fields.pass(&token);
        let mut values = Vec::with_capacity(names.len());
        for name in names {
            values.push(pass.read_named(issue.clone(), name).await?);
        }
        Ok(values)
    }
}

impl<T: InstallationTokens> PullReads for GitHubReconcileReads<T> {
    type Error = GitHubTrackerError;

    async fn read_pull(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        pr: PrNumber,
    ) -> Result<PullDetail, GitHubTrackerError> {
        let (client, token) = self.client(repository, settings).await?;
        Ok(client.read_pull(&token, pr).await?)
    }

    async fn read_reviews(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        pr: PrNumber,
    ) -> Result<Vec<Review>, GitHubTrackerError> {
        let (client, token) = self.client(repository, settings).await?;
        Ok(client.read_reviews(&token, pr).await?)
    }

    async fn read_requested_reviewers(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        pr: PrNumber,
    ) -> Result<RequestedReviewers, GitHubTrackerError> {
        let (client, token) = self.client(repository, settings).await?;
        Ok(client.read_requested_reviewers(&token, pr).await?)
    }

    /// An invalid branch name is refused as [`RepoReadError::InvalidBranch`] before a token is
    /// minted.
    async fn read_branch_head(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        branch: BranchName,
    ) -> Result<RevId, GitHubTrackerError> {
        if !BranchName::is_valid(&branch.0) {
            return Err(RepoReadError::InvalidBranch.into());
        }
        let (client, _) = self
            .clients(repository, settings)
            .map_err(ReadError::Transport)?;
        let (owner, repo) = split(repository);
        let token = self
            .tokens
            .token(owner, repo, &GitHubRepoReads::permissions())
            .await?;
        Ok(client.repo_reads(&token).branch_head(&branch).await?)
    }

    async fn read_codeowners(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        rev: RevId,
    ) -> Result<Option<CodeOwnersFile>, GitHubTrackerError> {
        let (client, _) = self
            .clients(repository, settings)
            .map_err(ReadError::Transport)?;
        let (owner, repo) = split(repository);
        let permissions = GitHubReads::permissions().and(GitHubRepoReads::permissions());
        let token = self.tokens.token(owner, repo, &permissions).await?;
        Ok(client.repo_reads(&token).codeowners(&rev).await?)
    }

    async fn read_changed_files(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        pr: PrNumber,
    ) -> Result<Vec<ChangedFile>, GitHubTrackerError> {
        let (client, token) = self.client(repository, settings).await?;
        Ok(client.read_changed_files(&token, pr).await?)
    }

    async fn read_permission(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        login: Login,
    ) -> Result<RepoRole, GitHubTrackerError> {
        let (client, token) = self.client(repository, settings).await?;
        Ok(client.read_permission(&token, &login).await?)
    }

    async fn read_team_members(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        slug: &str,
    ) -> Result<Vec<Login>, GitHubTrackerError> {
        let (client, _) = self
            .clients(repository, settings)
            .map_err(ReadError::Transport)?;
        let (owner, repo) = split(repository);
        let token = self
            .tokens
            .token(owner, repo, &GitHubReads::team_permissions())
            .await?;
        Ok(client.read_team_members(&token, slug).await?)
    }
}

impl<T: InstallationTokens> PullListing for GitHubReconcileReads<T> {
    type Error = GitHubTrackerError;

    async fn list_pulls(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        state: PullState,
        max_pages: u32,
    ) -> Result<Vec<PullSummary>, GitHubTrackerError> {
        let (client, token) = self.client(repository, settings).await?;
        Ok(client.list_pulls(&token, state, max_pages).await?)
    }
}
