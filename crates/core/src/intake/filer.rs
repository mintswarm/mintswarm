//! The seam a submitted ticket is filed through: [`TicketFiler`] files an issue with no parent
//! and adds labels to one, on top of the issue, link and listing capabilities a resumed filing
//! reads with, names the login it files as, tells a create refused outright from one that may
//! have landed, and tells a failure for good from one that may pass. [`TicketFilers`] gives a
//! project's filer.
//!
//! [`KeeperFilers`] files as the keeper, in each project's tracked repository, through a
//! [`KeeperClient`] the registry builds on the keeper's shared token client with the project's
//! resolved sources, kept between submits, so a rate limit's pause holds for the next one; the
//! fake tracker is the other filer, for tests.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::{Arc, Mutex, PoisonError};

use mintswarm_domain::ids::{IssueNumber, ProjectId};
use mintswarm_domain::tracker::{Issue, Issues, Links, Login, SubItem, TrackerBase};
use mintswarm_github::{Kinds, ReadError, RetryPolicy, TokenClient, TokenError, WriteError};

use crate::keeper_client::{KeeperClient, KeeperError};
use crate::mint::MintError;
use crate::tracker::Listing;
use crate::tracker::github::GitHubTrackerError;
use crate::tracker::handles;
use crate::tracker::sources::ResolvedSources;

/// A tracker a submitted ticket is filed in.
pub trait TicketFiler: Issues + Links + Listing<Error = <Self as TrackerBase>::Error> {
    /// Files `item` with its kind's type and its labels and no parent, checks the tracker's
    /// answer holds them, and answers the issue with its new number.
    fn create_item(
        &self,
        item: SubItem,
    ) -> impl Future<Output = Result<Issue, <Self as TrackerBase>::Error>> + Send;

    /// Adds `labels` to the existing `issue`, which keeps its other labels, and answers the
    /// labels it then carries.
    fn add_labels(
        &self,
        issue: IssueNumber,
        labels: &[String],
    ) -> impl Future<Output = Result<Vec<String>, <Self as TrackerBase>::Error>> + Send;

    /// Whether a write that failed with `error` was refused outright: the tracker answered it
    /// and nothing was written, so no later attempt of it can have landed. A rate limit, a
    /// transport failure and a write whose fate is unknown are not.
    fn refused_outright(error: &<Self as TrackerBase>::Error) -> bool;

    /// The login the filer files issues as: the creator a lookup of its own issues lists by.
    fn filer_login(&self) -> Login;

    /// Whether a call that failed with `error` failed for good, so sending it again does not
    /// help until the cause is fixed: a refusal, a token mint that is refused, or an answer the
    /// plane cannot accept, such as a type or labels not set. A rate limit, retries that ran
    /// out, a transport failure and a write whose fate is unknown are not.
    fn fails_for_good(error: &<Self as TrackerBase>::Error) -> bool;

    /// Whether a write to an issue that failed with `error` found the issue gone: the tracker
    /// answered that it was deleted, or that it is not in the repository, as an issue moved to
    /// another one is not.
    fn gone(error: &<Self as TrackerBase>::Error) -> bool;
}

/// The filers of the projects the plane knows.
pub trait TicketFilers: Send + Sync {
    /// The filer each project's tickets are filed through.
    type Filer: TicketFiler;

    /// The filer of `project`'s tracked repository, mapping issue kinds by `kinds`; `None` when
    /// there is no keeper, or the project has no tracked repository.
    fn filer(
        &self,
        project: &ProjectId,
        kinds: Kinds,
    ) -> Result<Option<Arc<Self::Filer>>, <Self::Filer as TrackerBase>::Error>;
}

/// The keeper's filers: one [`KeeperClient`] per project, on the keeper's shared token client, for
/// the project's tracked repository. A project's client is kept for as long as its issue kinds
/// stay the same, and the clones of these filers share it: its pause after a rate limit and its
/// count of content requests hold across submits.
#[derive(Debug, Clone)]
pub struct KeeperFilers {
    keeper: Option<Keeper>,
    api_base: String,
    retry: RetryPolicy,
    /// Each project's tracked repository, `owner/name`.
    repositories: BTreeMap<ProjectId, String>,
    /// The client built last for each project.
    kept: Arc<Mutex<BTreeMap<ProjectId, Kept>>>,
}

/// A project's client, and the kinds it was built with.
#[derive(Debug)]
struct Kept {
    kinds: Kinds,
    client: Arc<KeeperClient>,
}

/// The keeper's shared token client and identity.
#[derive(Debug, Clone)]
struct Keeper {
    tokens: Arc<TokenClient>,
    app_id: u64,
    /// The keeper's bot login.
    bot: Login,
    /// The keeper's bot login, then the bees'.
    own_logins: Vec<Login>,
    /// Each project's resolved sources; a project without an entry has no filer.
    sources: BTreeMap<ProjectId, ResolvedSources>,
}

impl KeeperFilers {
    /// Filers on the API at `api_base`, retrying with `retry`, for the projects `repositories`
    /// names, each with its tracked repository as `owner/name`. They have no keeper until
    /// [`with_keeper`](Self::with_keeper) gives one, so every filer is `None`.
    pub fn new(
        api_base: impl Into<String>,
        retry: RetryPolicy,
        repositories: BTreeMap<ProjectId, String>,
    ) -> Self {
        Self {
            keeper: None,
            api_base: api_base.into(),
            retry,
            repositories,
            kept: Arc::default(),
        }
    }

    /// The filers filing as the keeper App `app_id`, minting with `tokens`, whose bot login is
    /// `bot`; the bot and then `bees` are the own logins a release removes. Each project's
    /// filer neutralises what it files with its entry of `sources`; a project without one,
    /// such as one whose sources could not be resolved, has no filer, so a submit is refused
    /// as without a keeper.
    #[must_use]
    pub fn with_keeper(
        mut self,
        tokens: Arc<TokenClient>,
        app_id: u64,
        bot: Login,
        bees: Vec<Login>,
        sources: BTreeMap<ProjectId, ResolvedSources>,
    ) -> Self {
        let own_logins = std::iter::once(bot.clone()).chain(bees).collect();
        self.keeper = Some(Keeper {
            tokens,
            app_id,
            bot,
            own_logins,
            sources,
        });
        // A client kept so far files as another keeper, if any.
        self.kept = Arc::default();
        self
    }
}

impl TicketFilers for KeeperFilers {
    type Filer = KeeperClient;

    /// The project's kept client while `kinds` are the ones it was built with, and otherwise a new
    /// one, kept in its place. The repository is split at its first `/`; one with no `/` is refused
    /// by the name check as [`KeeperError::Client`], and nothing is kept.
    fn filer(
        &self,
        project: &ProjectId,
        kinds: Kinds,
    ) -> Result<Option<Arc<KeeperClient>>, KeeperError> {
        let (Some(keeper), Some(repository)) = (&self.keeper, self.repositories.get(project))
        else {
            return Ok(None);
        };
        let Some(sources) = keeper.sources.get(project) else {
            return Ok(None);
        };
        // A writer only replaces one entry, so a poisoned table is still consistent.
        let mut kept = self.kept.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(kept) = kept.get(project)
            && kept.kinds == kinds
        {
            return Ok(Some(Arc::clone(&kept.client)));
        }
        let (owner, repo) = repository.split_once('/').unwrap_or((repository, ""));
        let client = handles::keeper_client(
            owner,
            repo,
            &self.api_base,
            self.retry,
            Arc::clone(&keeper.tokens),
            keeper.app_id,
            keeper.bot.clone(),
            keeper.own_logins.clone(),
            sources,
        )?
        .with_kinds(kinds.clone())?;
        let client = Arc::new(client);
        kept.insert(
            project.clone(),
            Kept {
                kinds,
                client: Arc::clone(&client),
            },
        );
        Ok(Some(client))
    }
}

impl TicketFiler for KeeperClient {
    async fn create_item(&self, item: SubItem) -> Result<Issue, KeeperError> {
        KeeperClient::create_item(self, item).await
    }

    async fn add_labels(
        &self,
        issue: IssueNumber,
        labels: &[String],
    ) -> Result<Vec<String>, KeeperError> {
        KeeperClient::add_labels(self, issue, labels).await
    }

    /// True for a write GitHub refused with a 403 that is not a rate limit, a 404, or another
    /// 4xx status but 429.
    fn refused_outright(error: &KeeperError) -> bool {
        let write = match error {
            KeeperError::Tracker(GitHubTrackerError::Write(write)) | KeeperError::Labels(write) => {
                write
            }
            _ => return false,
        };
        match write {
            WriteError::Refused { .. } | WriteError::NotFound { .. } => true,
            WriteError::Status { status, .. } => (400..500).contains(status) && *status != 429,
            _ => false,
        }
    }

    /// The keeper's bot login.
    fn filer_login(&self) -> Login {
        self.bot().clone()
    }

    /// True for a refusal outright; a token mint GitHub answered with a 4xx status but 429, or
    /// one that failed before any request; a client that could not be built; a read GitHub
    /// refused with a 4xx status but 429, or that needs more than `MAX_PAGES` pages; an answer
    /// not of the expected shape; and a type, labels or kind the tracker did not take or the
    /// kinds cannot map.
    fn fails_for_good(error: &KeeperError) -> bool {
        let refused = |status: u16| (400..500).contains(&status) && status != 429;
        if Self::refused_outright(error) {
            return true;
        }
        match error {
            KeeperError::Mint(MintError::Token(TokenError::Status { status, .. })) => {
                refused(status.as_u16())
            }
            KeeperError::Mint(mint) => mint.before_request(),
            KeeperError::Client(_)
            | KeeperError::Unexpected { .. }
            | KeeperError::Labels(WriteError::Unexpected { .. }) => true,
            KeeperError::Tracker(tracker) => match tracker {
                GitHubTrackerError::Read(read) => match read {
                    ReadError::Status { status, .. } => refused(*status),
                    ReadError::NotFound { .. }
                    | ReadError::TooManyPages { .. }
                    | ReadError::Unexpected { .. }
                    | ReadError::GraphQl { .. }
                    | ReadError::CommaInLabel { .. } => true,
                    _ => false,
                },
                GitHubTrackerError::Write(WriteError::Unexpected { .. })
                | GitHubTrackerError::TypeNotSet { .. }
                | GitHubTrackerError::LabelsNotSet { .. }
                | GitHubTrackerError::KindNotMapped { .. }
                | GitHubTrackerError::KindLabels
                | GitHubTrackerError::Unsupported { .. } => true,
                _ => false,
            },
            _ => false,
        }
    }

    /// True for a write GitHub answered with a 410, a deleted issue, or a 404, an issue moved
    /// out of the repository or deleted before the filer could see it. A 404 cannot tell an
    /// issue gone from a repository the keeper lost, but a submit writes to an issue only after
    /// the repository answered its create or lookup.
    fn gone(error: &KeeperError) -> bool {
        matches!(
            error,
            KeeperError::Tracker(GitHubTrackerError::Write(
                WriteError::NotFound { .. } | WriteError::Status { status: 410, .. }
            ))
        )
    }
}
