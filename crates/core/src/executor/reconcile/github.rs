//! [`GitHubReconcileReads`], the `reconcile` handler's tracker reads on GitHub.
//!
//! It keeps one [`GitHubReads`] per repository, built from the project's loaded settings: issue
//! types resolve through their [`Kinds`](mintswarm_github::Kinds), and their trusted authors are
//! the client's. The client is kept until the settings' commit changes, so its rate-limit pause
//! holds across runs. Each read asks the App for a read-only installation token for the
//! repository.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};

use mintswarm_domain::ids::{IssueNumber, RevId};
use mintswarm_domain::tracker::{Dependency, Direction, Issue, Login, ParentIssue};
use mintswarm_github::{GitHubReads, ReadError, Token};

use super::ReconcileReads;
use crate::tracker::github::{GitHubTrackerError, InstallationTokens};
use crate::watch::AdmissionSettings;

/// The `reconcile` reads on the API at one base URL, with installation tokens from `T`.
pub struct GitHubReconcileReads<T> {
    tokens: Arc<T>,
    api_base: String,
    bot: Login,
    /// Each repository's client, with the settings' commit it was built from.
    clients: Mutex<HashMap<String, (RevId, Arc<GitHubReads>)>>,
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

    /// The client of `repository` (`owner/name`) for `settings`, built again when the settings'
    /// commit changed, and a read-only token for it.
    async fn client(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
    ) -> Result<(Arc<GitHubReads>, Token), GitHubTrackerError> {
        let (owner, repo) = repository.split_once('/').unwrap_or((repository, ""));
        let client = {
            // A writer only replaces one entry, so a poisoned table is still consistent.
            let mut clients = self.clients.lock().unwrap_or_else(PoisonError::into_inner);
            match clients.get(repository) {
                Some((commit, client)) if *commit == settings.commit => Arc::clone(client),
                _ => {
                    let client = GitHubReads::new(
                        &self.api_base,
                        owner,
                        repo,
                        settings.kinds.clone(),
                        settings.trust.authors.clone(),
                        self.bot.clone(),
                    )
                    .map_err(|error| ReadError::Transport(error.to_string()))?;
                    let client = Arc::new(client);
                    clients.insert(
                        repository.to_owned(),
                        (settings.commit.clone(), Arc::clone(&client)),
                    );
                    client
                }
            }
        };
        let token = self
            .tokens
            .token(owner, repo, &GitHubReads::permissions())
            .await?;
        Ok((client, token))
    }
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
        Ok(client.read_issue(&token, issue, None).await?.issue)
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

    async fn read_parent(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        issue: IssueNumber,
    ) -> Result<Option<ParentIssue>, GitHubTrackerError> {
        let (client, token) = self.client(repository, settings).await?;
        Ok(client.read_parent(&token, issue).await?)
    }
}
