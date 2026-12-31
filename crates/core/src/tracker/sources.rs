//! A project's sources as the neutraliser reads them (design #900, §9.2 layer 3): each source
//! tracker's repository with the project's code repositories that are forks of it.
//!
//! - [`RecordSources`] is what a project record names: its GitHub source trackers and its GitHub
//!   code repositories, with any trackers a store holds for it.
//! - [`resolve`] reads the GitHub `parent` of each code repository through
//!   [`RepositoryParents`], only when there is a source, and gives each source exactly the code
//!   repositories whose parent is that source, compared ASCII case-insensitively. A failed read is
//!   an error: the forks are then unknown, and nothing is written with them.
//! - [`TokenParents`] reads the parents with an installation token of
//!   [`GitHubReads::fork_parent_permissions`], `metadata: read`, minted for each code repository.
//! - [`ResolvedSources`] is the result, built only by [`resolve`] and, for tests, by
//!   [`ResolvedSources::fixture`] behind `test-fixtures`; the registry's builders
//!   ([`handles`](super::handles)) and the runner link
//!   ([`RunnerLink`](crate::runner_link::RunnerLink)) are the only takers.
//! - [`ResolvedProjectSources`] is each project's resolution, as serve keeps it.
//! - [`LandingRefs`] is a write-capable client's own repository with the resolved sources: every
//!   text the client writes goes through [`LandingRefs::text`], [`neutralise`] for its surface.
//!
//! The result is recomputed: serve resolves once per project at start, and each keeper command
//! once per run. Nothing is kept in local files.

use std::collections::HashMap;
use std::future::Future;
use std::sync::Arc;

use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::ProjectId;
use mintswarm_domain::project::{
    CodeRepository, ProjectDraft, ProjectRecord, Tracker, TrackerRole,
};
use mintswarm_domain::source_ref::{
    LocatorError, Neutralised, RepoLocator, SourceRefs, SourceRepo, Surface, neutralise,
};
use mintswarm_domain::tracker::Login;
use mintswarm_github::{
    ClientError, GitHubReads, Kinds, ReadError, RetryPolicy, SourceRepository, Sources, TokenError,
};

use crate::tracker::github::InstallationTokens;

/// What a project record names for its sources: the repositories of its GitHub source trackers
/// and its GitHub code repositories, each `owner/name` as given.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RecordSources {
    sources: Vec<String>,
    code: Vec<String>,
}

impl RecordSources {
    /// The `sources`, the locators of source trackers on GitHub, and the `code` repositories on
    /// GitHub, as given.
    pub fn new(sources: Vec<String>, code: Vec<String>) -> Self {
        Self { sources, code }
    }

    /// What `record` names: the locator of each tracker on GitHub whose role is
    /// [`TrackerRole::Source`], and the repository of each code repository on GitHub, in the
    /// record's order.
    pub fn of_record(record: &ProjectRecord) -> Self {
        Self::of_parts(record.trackers(), record.repositories())
    }

    /// What a project draft names, as [`RecordSources::of_record`] reads a record: for a setup
    /// step, whose project may have no settings location yet.
    pub fn of_draft(draft: &ProjectDraft) -> Self {
        Self::of_parts(draft.trackers(), draft.repositories())
    }

    /// The GitHub source trackers among `trackers` and the GitHub code repositories among
    /// `repositories`, in their order.
    fn of_parts(trackers: &[Tracker], repositories: &[CodeRepository]) -> Self {
        Self::new(
            trackers
                .iter()
                .filter(|tracker| {
                    tracker.kind == Host::Github && tracker.role == TrackerRole::Source
                })
                .map(|tracker| tracker.locator.clone())
                .collect(),
            repositories
                .iter()
                .filter(|code| code.host == Host::Github)
                .map(|code| code.repository.clone())
                .collect(),
        )
    }

    /// These sources with `more` source locators added, such as the trackers the store holds as
    /// sources; one already named, in any case, is not added again.
    #[must_use]
    pub fn with_sources(mut self, more: impl IntoIterator<Item = String>) -> Self {
        for locator in more {
            if !self
                .sources
                .iter()
                .any(|held| held.eq_ignore_ascii_case(&locator))
            {
                self.sources.push(locator);
            }
        }
        self
    }

    /// The source locators.
    pub fn sources(&self) -> &[String] {
        &self.sources
    }

    /// The code repositories.
    pub fn code(&self) -> &[String] {
        &self.code
    }

    /// Each source locator as a token source, marked `also_code` when these records also name it
    /// as a code repository, compared ASCII case-insensitively.
    pub fn source_repositories(&self) -> Vec<SourceRepository> {
        self.sources
            .iter()
            .map(|source| SourceRepository {
                repository: source.clone(),
                also_code: self
                    .code
                    .iter()
                    .any(|code| code.eq_ignore_ascii_case(source)),
            })
            .collect()
    }

    /// The token sources of these records, for a [`TokenClient`](mintswarm_github::TokenClient)
    /// that serves them: a token for a source may ask only for `issues: read` and
    /// `metadata: read`, or anything but `issues: write` on a source that is also a code
    /// repository.
    pub fn token_sources(&self) -> Sources {
        Sources::from_records(self.source_repositories())
    }
}

/// The token sources of every record in `records`, for a client that serves them all: the union
/// of their [`RecordSources::source_repositories`], a repository kept as a code repository only
/// when every record naming it as a source also names it as code.
pub fn token_sources_of(records: &[ProjectRecord]) -> Sources {
    Sources::from_records(
        records
            .iter()
            .flat_map(|record| RecordSources::of_record(record).source_repositories()),
    )
}

/// Why a project's sources could not be resolved. Nothing was written with them.
#[derive(Debug, thiserror::Error)]
pub enum SourcesError {
    /// A source or code repository locator is not `owner/name`.
    #[error("the repository locator {text:?} is not owner/name")]
    Locator {
        /// The locator, as given.
        text: String,
        /// Why.
        #[source]
        source: LocatorError,
    },
    /// No token could be had to read a code repository's parent.
    #[error("no token to read the parent of {repository}")]
    Token {
        /// The code repository.
        repository: String,
        /// Why.
        #[source]
        source: TokenError,
    },
    /// The reads client for a code repository could not be built.
    #[error("cannot read the parent of {repository}")]
    Client {
        /// The code repository.
        repository: String,
        /// Why.
        #[source]
        source: ClientError,
    },
    /// A code repository's parent could not be read.
    #[error("the parent of {repository} could not be read")]
    Read {
        /// The code repository.
        repository: String,
        /// Why.
        #[source]
        source: ReadError,
    },
}

/// Where the resolver reads a repository's GitHub parent.
pub trait RepositoryParents: Send + Sync {
    /// The repository `repository` is a fork of, `owner/name` as the host names it, or `None`
    /// when it is not a fork.
    fn parent(
        &self,
        repository: &RepoLocator,
    ) -> impl Future<Output = Result<Option<String>, SourcesError>> + Send;
}

/// The parents read on GitHub's API at `api_base`, with a token of
/// [`GitHubReads::fork_parent_permissions`] from `tokens` for each repository, retrying with
/// `retry`.
#[derive(Debug)]
pub struct TokenParents<T> {
    tokens: T,
    api_base: String,
    retry: RetryPolicy,
    bot: Login,
}

impl<T: InstallationTokens> TokenParents<T> {
    /// The parents read on the API at `api_base` with tokens from `tokens`, as `bot`, retrying
    /// with `retry`.
    pub fn new(tokens: T, api_base: &str, retry: RetryPolicy, bot: Login) -> Self {
        Self {
            tokens,
            api_base: api_base.to_owned(),
            retry,
            bot,
        }
    }
}

impl<T: InstallationTokens> RepositoryParents for TokenParents<T> {
    async fn parent(&self, repository: &RepoLocator) -> Result<Option<String>, SourcesError> {
        let (owner, name) = (repository.owner(), repository.name());
        let token = self
            .tokens
            .token(owner, name, &GitHubReads::fork_parent_permissions())
            .await
            .map_err(|source| SourcesError::Token {
                repository: repository.to_string(),
                source,
            })?;
        let reads = GitHubReads::new(
            &self.api_base,
            owner,
            name,
            Kinds::issue_types([]),
            Vec::new(),
            self.bot.clone(),
        )
        .map_err(|source| SourcesError::Client {
            repository: repository.to_string(),
            source,
        })?
        .with_retry(self.retry);
        reads
            .read_fork_parent(&token)
            .await
            .map_err(|source| SourcesError::Read {
                repository: repository.to_string(),
                source,
            })
    }
}

/// A project's resolved sources, each with its forks among the project's code repositories.
/// Only [`resolve`] builds one, and [`ResolvedSources::fixture`] for tests.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedSources {
    refs: Arc<SourceRefs>,
}

impl ResolvedSources {
    /// The resolved sources as the neutraliser takes them.
    pub fn refs(&self) -> &SourceRefs {
        &self.refs
    }

    /// The resolved sources, shared.
    pub fn shared(&self) -> Arc<SourceRefs> {
        Arc::clone(&self.refs)
    }

    /// `refs` as resolved sources, for tests.
    #[cfg(any(test, feature = "test-fixtures"))]
    pub fn fixture(refs: SourceRefs) -> Self {
        Self {
            refs: Arc::new(refs),
        }
    }
}

/// Each project's sources, as `serve` resolved them at start: the resolved sources, or why they
/// could not be resolved.
pub type ResolvedProjectSources = HashMap<ProjectId, Result<ResolvedSources, String>>;

/// The sources `record` names, each with the code repositories whose GitHub parent, read through
/// `parents`, is that source, compared ASCII case-insensitively; a code repository forked from
/// another repository, or not a fork, is no source's fork. With no source nothing is read, and the
/// result is empty.
///
/// # Errors
///
/// [`SourcesError`] when a locator is not `owner/name` or a parent cannot be read.
pub async fn resolve(
    record: &RecordSources,
    parents: &impl RepositoryParents,
) -> Result<ResolvedSources, SourcesError> {
    let locator = |text: &String| {
        RepoLocator::parse(text).map_err(|source| SourcesError::Locator {
            text: text.clone(),
            source,
        })
    };
    let mut sources: Vec<SourceRepo> = Vec::new();
    for text in record.sources() {
        let parsed = locator(text)?;
        if !sources.iter().any(|source| source.locator == parsed) {
            sources.push(SourceRepo {
                locator: parsed,
                forks: Vec::new(),
            });
        }
    }
    if sources.is_empty() {
        return Ok(ResolvedSources::default());
    }
    for text in record.code() {
        let code = locator(text)?;
        let Some(parent) = parents.parent(&code).await? else {
            continue;
        };
        let Ok(parent) = RepoLocator::parse(&parent) else {
            continue;
        };
        if let Some(source) = sources.iter_mut().find(|source| source.locator == parent)
            && !source.forks.contains(&code)
        {
            source.forks.push(code);
        }
    }
    Ok(ResolvedSources {
        refs: Arc::new(SourceRefs::new(sources)),
    })
}

/// A write-capable client's own repository, where its texts land, with the project's resolved
/// sources: [`LandingRefs::text`] is every text it writes.
#[derive(Clone, Debug)]
pub struct LandingRefs {
    landing: RepoLocator,
    refs: Arc<SourceRefs>,
}

impl LandingRefs {
    /// The landing repository `owner/repo` with `sources`. A name that is not `owner/name` is
    /// [`ClientError::InvalidName`], as a client refuses it.
    pub(crate) fn new(
        owner: &str,
        repo: &str,
        sources: &ResolvedSources,
    ) -> Result<Self, ClientError> {
        let text = format!("{owner}/{repo}");
        let landing = RepoLocator::parse(&text).map_err(|_| ClientError::InvalidName {
            what: "repository",
            value: text.clone(),
        })?;
        Ok(Self {
            landing,
            refs: sources.shared(),
        })
    }

    /// `text` as it is written on `surface` of the landing repository: [`neutralise`] of it,
    /// so a text with no source reference comes back byte-identical.
    pub fn text(&self, text: &str, surface: Surface) -> String {
        if self.refs.sources().is_empty() {
            return text.to_owned();
        }
        neutralise(text, surface, &self.landing, &self.refs).into_string()
    }

    /// `text` as it is written on `surface` of the landing repository, as a [`Neutralised`]
    /// for a write that takes only that, such as a squash merge's title and message.
    pub fn neutralised(&self, text: &str, surface: Surface) -> Neutralised {
        neutralise(text, surface, &self.landing, &self.refs)
    }

    /// The landing repository.
    pub fn landing(&self) -> &RepoLocator {
        &self.landing
    }
}
