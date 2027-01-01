//! The keeper's client for one repository: the one place the factory's tools act as the keeper,
//! the control plane's App, with tokens it mints in process.
//!
//! [`KeeperClient::new`] checks the keeper's App config with
//! [`keeper_config`](crate::watch::keeper_config), which refuses a missing config, one with no
//! usable slug, and the bee's file, slug, App id or client id, before any key is read or request
//! sent. Every token its client mints is minted from that checked config, narrowed to the
//! repository and to the permissions of the call, so an inherited token such as `MSW_TOKEN` is
//! never read.
//!
//! [`KeeperClient::post_comment`] posts a comment once, keyed or not, and checks that the keeper
//! wrote it. [`KeeperClient::read_file_at`] is the shared base-ref reader: a file's text at a
//! commit, read through the tracker and never from a worktree. [`KeeperClient::list_tree_at`]
//! lists the files under a directory at a commit in the same way.
//!
//! [`KeeperLocations`] serves the client's repository to the config loaders as a
//! [`LocationReader`] over [`KeeperClient::read_file_at`] and [`KeeperClient::list_tree_at`], one
//! load at a time, so a tracker's mapping is read at a base commit through the same reader.
//!
//! For a re-classification, [`KeeperClient::read_issue_type`] reads an issue's GitHub type,
//! [`KeeperClient::set_issue_type`] sets it and checks GitHub's answer, and
//! [`KeeperClient::find_marked_comment`] finds a comment holding a marker.
//!
//! The pull request operations, a snapshot, labels, a check run and keyed or external comments,
//! are in [`keeper::pr`](crate::keeper::pr).
//!
//! For the waits on an issue's owner, [`KeeperClient::read_issue`] reads an issue, and the client
//! is a tracker: [`Collaborators`] for the owner walk, [`CodeOwners`] for the root code owners
//! an unowned issue is assigned, and [`Assignments`] for the assignment and its release,
//! through the same GitHub helpers as the plane's tracker. Its CODEOWNERS file is read through
//! [`KeeperClient::read_file_at`], so a commit GitHub does not show is
//! [`KeeperError::UnknownCommit`] rather than a commit without the file.
//!
//! For a pull request's review request, [`KeeperClient::read_pull_author`] reads who opened it,
//! and the client is [`ReviewRequests`], which requests review from the logins it is given and
//! checks GitHub's answer as the plane's tracker does.
//!
//! [`KeeperClient::new`] builds the client's own token client from that config, and
//! [`KeeperClient::with_tokens`] shares one the caller built, such as serve's, reading no key
//! store; the caller then gives the App id, the bot login and the own logins. Both are
//! `pub(crate)` and take a [`RegistryKey`], which only the registry module
//! ([`handles`](crate::tracker::handles)) makes, so its builders are the only way to a keeper
//! client.
//!
//! Every text the client writes passes [`neutralise`](mintswarm_domain::source_ref::neutralise)
//! through its [`LandingRefs`], its repository with the project's resolved sources, before any
//! probe compares it: a comment, a keyed pull request comment and its edit, and a review's body
//! and line comments on the comment surface, and an issue's title and body on the issue surface.
//! Check runs are written as they are.
//!
//! For the keeper's release tag it is the [`ReleaseTagHost`] that
//! [`tag_release`](crate::keeper::release_tag::tag_release) runs on, and so [`CommentReads`] for
//! its record check. Each call mints a token for its own set: the record and the issue are read
//! with the issues-read set, the work branch's head, the ancestry, the manifest and the tag with
//! [`GitHubRepoReads::permissions`], and the tag is created with [`GitDataWrites::permissions`].
//! A comparison GitHub does not answer is settled with [`GitHubRepoReads::has_commit`]: a commit
//! it knows shares no history with the head and does not descend, and only one it does not show
//! is unknown. The note goes through [`KeeperClient::post_comment`].
//!
//! For a submitted ticket, [`KeeperClient::create_item`] files an issue with no parent, checked
//! as a decomposition's child is, and [`KeeperClient::add_labels`] adds labels to an existing
//! issue, keeping its others.
//!
//! For filing a decomposition's children it is the tracker the `file_tickets` built-in runs on:
//! [`Issues`] (an issue read, a child created with its type and labels, read back and linked
//! under its parent, a type set, and an issue closed or reopened), [`Links`] (links,
//! dependencies and sub-issues with their states read, an existing issue linked as a sub-issue,
//! and a blocker added), [`ArtifactReads`] and the sweep's [`Listing`].
//! The issue types come from the kinds [`KeeperClient::with_kinds`] gives; without them an issue
//! read has no type and a create is refused before any request. Every one of these calls mints a
//! token for [`write_permissions`](KeeperClient::write_permissions), which every filing write
//! needs. Its own logins, whose assignments a release removes, are, for a client
//! [`KeeperClient::new`] builds, the keeper's bot login and the bot login of each bee config
//! that loads.

use std::ffi::OsString;
use std::sync::{Arc, Mutex, PoisonError};

use mintswarm_config::LocationReader;
use mintswarm_domain::hosting::{CODEOWNERS_PATHS, CodeOwnersFile, RepoReadError};
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::project::{AppRole, Location};
use mintswarm_domain::release::{ReleaseTag, TaggedCommit};
use mintswarm_domain::source_ref::Surface;
use mintswarm_domain::tracker::{
    Artifact, ArtifactReads, AssignmentReason, Assignments, ChangedFile, CodeOwners, Collaborators,
    Comment, CommentReads, Cursor, Dependency, Direction, Issue, IssueRead, IssueState, IssueType,
    Issues, Link, Links, Login, ParentIssue, RepoRole, ReviewRequests, SubIssue, SubItem,
    TrackerBase,
};
use mintswarm_domain::vcs::{self, BranchName, RepoPath};
use mintswarm_github::{
    CheckRunError, ClientError, Clock, CommentClient, CommentError, CompareStatus, ContentLimiter,
    CreatedIssue, GitDataError, GitDataWrites, GitHubReads, GitHubRepoReads, IssueList, IssueQuery,
    IssueWrites, KeyStoreEnv, KeyStoreError, Kinds, LabelWrites, MAX_PAGES, NewIssue, Permissions,
    PullState, PullSummary, PullWriteError, PullWrites, ReadError, RetryPolicy, ReviewWrites,
    Token, TokenClient, WriteError, is_commit_id, is_readable_path,
};

use crate::keeper::release_tag::{Ancestry, ReleaseTagHost};
use crate::mint::{MintError, MintSource, keeper_token_client};
use crate::tracker::Listing;
use crate::tracker::github::{
    GitHubTracker, GitHubTrackerError, assign_missing, comment_key, issue_type_name, own_assignees,
    release_own, request_and_check, write_issue_type,
};
use crate::tracker::handles::RegistryKey;
use crate::tracker::sources::{LandingRefs, RecordSources, SourcesError, TokenParents, resolve};
use crate::watch::bee_configs;

/// Why the keeper could not post or read. No variant carries a token.
#[derive(Debug, thiserror::Error)]
pub enum KeeperError {
    /// The keeper's App config was refused, or its token could not be minted.
    #[error(transparent)]
    Mint(#[from] MintError),
    /// A client could not be built: a repository name is not valid, or the HTTP client failed.
    #[error(transparent)]
    Client(#[from] ClientError),
    /// The comment could not be posted.
    #[error(transparent)]
    Comment(#[from] CommentError),
    /// The file could not be read.
    #[error(transparent)]
    Read(#[from] RepoReadError),
    /// An issue, parent or role read, or an assignment or its release, failed.
    #[error(transparent)]
    Tracker(#[from] GitHubTrackerError),
    /// The comment was posted, but by another login than the keeper's bot.
    #[error(
        "the comment was posted at {url} by {}, not {}: the keeper App config's slug \
         does not match the App that posted it; fix the config, and do not post the comment again",
        found.0,
        expected.0
    )]
    Author {
        /// The keeper's bot login, from its config's slug.
        expected: Login,
        /// The login GitHub names as the comment's author.
        found: Login,
        /// The posted comment's URL.
        url: String,
    },
    /// GitHub does not show the commit a file was read at, so a missing file cannot be told
    /// from a commit it does not know.
    #[error("GitHub does not show the commit {}", rev.0)]
    UnknownCommit {
        /// The commit.
        rev: RevId,
    },
    /// The commit a check run was asked on is not a commit of the pull request: neither its
    /// head nor a commit the head descends from that its base branch does not contain.
    #[error("{} is not a commit of pull request #{}", rev.0, pr.0)]
    NotPrCommit {
        /// The commit.
        rev: RevId,
        /// The pull request.
        pr: PrNumber,
    },
    /// A check run's given title is blank once decoded and trimmed. Nothing was sent.
    #[error("the check run title is blank")]
    BlankTitle,
    /// The marker guard refused the text: it holds a line opening `<!-- mintswarm:` that is not
    /// the operation's own marker. Nothing was sent.
    #[error("the text holds the marker line '{line}', which is not this post's own marker")]
    MarkerGuard {
        /// The refused line, trimmed.
        line: String,
    },
    /// A check run could not be set; [`CheckRunError::TitleTooLong`],
    /// [`CheckRunError::SummaryTooLong`], [`CheckRunError::TextTooLong`],
    /// [`CheckRunError::InvalidAnnotation`], [`CheckRunError::TooManyActions`],
    /// [`CheckRunError::ActionIdentifierTooLong`], [`CheckRunError::ActionLabelTooLong`] and
    /// [`CheckRunError::ActionDescriptionTooLong`] are refused before any request.
    #[error(transparent)]
    CheckRun(CheckRunError),
    /// A label read, add or removal failed.
    #[error(transparent)]
    Labels(WriteError),
    /// A pull request read failed.
    #[error(transparent)]
    PullRead(ReadError),
    /// A pull request write failed: a close or reopen, a workflow run's listing or approval, or
    /// a review's submission or dismissal.
    #[error(transparent)]
    PullWrite(PullWriteError),
    /// A line text names a finding the review does not hold. Nothing was sent.
    #[error("a line text is for finding {index}, which the review does not hold")]
    NoFinding {
        /// The text's zero-based finding index.
        index: u32,
    },
    /// The findings document is not a review artefact, or the texts document does not parse.
    /// Nothing was sent.
    #[error("{reason}")]
    ReviewInput {
        /// Why the input is unusable.
        reason: String,
    },
    /// The project's sources could not be resolved: a code repository's parent could not be
    /// read, so the forks are unknown. Nothing was sent.
    #[error("the project's sources could not be resolved, so nothing was sent")]
    Sources(#[from] SourcesError),
    /// GitHub's answer is not of the expected shape, such as a comment with an id of zero.
    #[error("{endpoint}: not the expected answer")]
    Unexpected {
        /// The method and path, or the item read.
        endpoint: String,
    },
}

impl KeeperError {
    /// Whether the call failed before any request reached GitHub: a refused mint, a client that
    /// could not be built, a body with nothing to post, a revision or path no read can take, a
    /// text the marker guard refuses, a blank check run title, a check run title, summary or text that is too long, an
    /// annotation with no valid span of lines, too many check run actions or an action whose
    /// identifier, label or description is too long, a line text for no
    /// finding, or an unusable review input.
    /// A failure while reaching GitHub, one GitHub answered, and an attempt that may have
    /// landed are not.
    pub fn before_request(&self) -> bool {
        match self {
            Self::Mint(error) => error.before_request(),
            Self::Client(_)
            | Self::Comment(CommentError::Unmarked | CommentError::Blank)
            | Self::Read(RepoReadError::InvalidRev | RepoReadError::InvalidPath)
            | Self::MarkerGuard { .. }
            | Self::BlankTitle
            | Self::CheckRun(
                CheckRunError::TitleTooLong { .. }
                | CheckRunError::SummaryTooLong { .. }
                | CheckRunError::TextTooLong { .. }
                | CheckRunError::InvalidAnnotation { .. }
                | CheckRunError::TooManyActions { .. }
                | CheckRunError::ActionIdentifierTooLong { .. }
                | CheckRunError::ActionLabelTooLong { .. }
                | CheckRunError::ActionDescriptionTooLong { .. },
            )
            | Self::NoFinding { .. }
            | Self::ReviewInput { .. } => true,
            Self::Comment(_)
            | Self::Read(_)
            | Self::Tracker(_)
            | Self::Author { .. }
            | Self::UnknownCommit { .. }
            | Self::NotPrCommit { .. }
            | Self::CheckRun(_)
            | Self::Labels(_)
            | Self::PullRead(_)
            | Self::PullWrite(_)
            | Self::Sources(_)
            | Self::Unexpected { .. } => false,
        }
    }
}

/// The keeper acting on one repository, with tokens minted from its checked App config.
#[derive(Debug)]
pub struct KeeperClient {
    pub(crate) owner: String,
    pub(crate) repo: String,
    bot: Login,
    tokens: Arc<TokenClient>,
    comments: CommentClient,
    /// Assignee changes and comment edits; it shares the [`ContentLimiter`] of `comments`.
    pub(crate) writes: IssueWrites,
    /// Label reads, adds and removals; it shares the [`ContentLimiter`] of `comments`.
    pub(crate) labels: LabelWrites,
    /// File, issue, parent, role and assignee reads. Its kinds and trusted logins are
    /// placeholders, so an issue read through it has no type and its comments no marks.
    pub(crate) reads: GitHubReads,
    /// The API base the pull request clients are built on.
    pub(crate) api_base: String,
    /// The retry policy every client retries with.
    pub(crate) retry: RetryPolicy,
    /// The limiter every write shares.
    pub(crate) limiter: Arc<ContentLimiter>,
    /// The keeper App's id, from its checked config, whose own check runs are looked up.
    pub(crate) app_id: u64,
    /// The logins whose assignments a release removes: the keeper's bot login, then each bee
    /// config's.
    own_logins: Vec<Login>,
    /// The client's repository with the project's sources, which every text it writes passes.
    pub(crate) landing: LandingRefs,
    /// The App slug-to-role pairs a project config is loaded with: the checked keeper config's
    /// slug as [`AppRole::Keeper`], then each bee config's as [`AppRole::Bee`]; `None` for a
    /// client built by [`with_tokens`](Self::with_tokens), which reads no config.
    pub(crate) apps: Option<Vec<(String, AppRole)>>,
}

impl KeeperClient {
    /// The keeper's client for `owner/repo`, on GitHub at `source`, with a token client of its
    /// own, neutralising every text it writes with the sources `record` names. Only the
    /// registry's [`keeper_client_from_config`](crate::tracker::handles::keeper_client_from_config)
    /// calls it, with the [`RegistryKey`] only that module makes.
    ///
    /// `lookup` reads the environment for the keeper's config path, and `key_env` is the key
    /// store's environment, whose home directory the default config paths are below. The config
    /// is checked once, and refused before any key is read or request sent; its bot login is the
    /// author every comment must have. Only once it passes are the bee configs read, from the
    /// same paths the check compares against, for the logins a release counts as the plane's, and
    /// the keeper config's slug and theirs are the App slug-to-role pairs a project config is
    /// loaded with.
    /// The sources are then resolved with the keeper's token client, reading the code
    /// repositories' parents only when `record` names a source, and a failed read is
    /// [`KeeperError::Sources`] with nothing written. The client is then built as
    /// [`with_tokens`](Self::with_tokens) builds one.
    pub(crate) async fn new(
        key: RegistryKey,
        owner: &str,
        repo: &str,
        source: &MintSource,
        lookup: impl Fn(&str) -> Option<OsString>,
        key_env: Result<KeyStoreEnv, KeyStoreError>,
        record: &RecordSources,
    ) -> Result<Self, KeeperError> {
        let env = key_env.map_err(MintError::from)?;
        let home = env.home.clone();
        let (tokens, config) =
            keeper_token_client(source, &lookup, Ok(env), record.token_sources())?;
        let bot = config.bot_login();
        let bees = bee_configs(&lookup, &home);
        let own_logins: Vec<Login> = std::iter::once(bot.clone())
            .chain(bees.iter().map(mintswarm_github::AppConfig::bot_login))
            .collect();
        let apps: Vec<(String, AppRole)> = std::iter::once((config.slug.clone(), AppRole::Keeper))
            .chain(bees.iter().map(|bee| (bee.slug.clone(), AppRole::Bee)))
            .collect();
        let tokens = Arc::new(tokens);
        let parents = TokenParents::new(
            Arc::clone(&tokens),
            &source.api_base,
            source.retry,
            bot.clone(),
        );
        let sources = resolve(record, &parents).await?;
        let landing = LandingRefs::new(owner, repo, &sources)?;
        let client = Self::with_tokens(
            key,
            owner,
            repo,
            &source.api_base,
            source.retry,
            tokens,
            config.app_id,
            bot,
            own_logins,
            landing,
        )?;
        Ok(Self {
            apps: Some(apps),
            ..client
        })
    }

    /// The keeper's client for `owner/repo` on the API at `api_base`, minting with `tokens`, a
    /// token client the caller shares, such as serve's, as the keeper App `app_id`, whose bot
    /// login is `bot`, writing every text through `landing`. No key store or config is read
    /// here: the caller checked them when it built `tokens`. `own_logins` are the logins whose
    /// assignments a release removes, taken as given. Every client retries with `retry`. Only
    /// the registry module ([`handles`](crate::tracker::handles)) calls it, with its
    /// [`RegistryKey`].
    #[expect(
        clippy::too_many_arguments,
        reason = "the repository, the API, the shared token client, the App's identity and the \
                  landing sources are each given, as no config is read here"
    )]
    pub(crate) fn with_tokens(
        _key: RegistryKey,
        owner: &str,
        repo: &str,
        api_base: &str,
        retry: RetryPolicy,
        tokens: Arc<TokenClient>,
        app_id: u64,
        bot: Login,
        own_logins: Vec<Login>,
        landing: LandingRefs,
    ) -> Result<Self, KeeperError> {
        let clock = Clock::system();
        let limiter = Arc::new(ContentLimiter::new(clock.clone()));
        let comments = CommentClient::new(
            api_base,
            owner,
            repo,
            bot.clone(),
            Arc::clone(&limiter),
            clock,
        )?
        .with_retry(retry);
        let writes =
            IssueWrites::new(api_base, owner, repo, Arc::clone(&limiter))?.with_retry(retry);
        let labels =
            LabelWrites::new(api_base, owner, repo, Arc::clone(&limiter))?.with_retry(retry);
        let reads = GitHubReads::new(
            api_base,
            owner,
            repo,
            Kinds::issue_types([]),
            Vec::new(),
            bot.clone(),
        )?
        .with_retry(retry);
        Ok(Self {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            bot,
            tokens,
            comments,
            writes,
            labels,
            reads,
            api_base: api_base.to_owned(),
            retry,
            limiter,
            app_id,
            own_logins,
            landing,
            apps: None,
        })
    }

    /// The client with its reads mapping issue kinds by `kinds`, as the tracker mapping names
    /// them, so an issue read has its type and a child is created with its kind's type.
    pub fn with_kinds(mut self, kinds: Kinds) -> Result<Self, KeeperError> {
        self.reads = GitHubReads::new(
            &self.api_base,
            &self.owner,
            &self.repo,
            kinds,
            Vec::new(),
            self.bot.clone(),
        )?
        .with_retry(self.retry);
        Ok(self)
    }

    /// The permissions every keeper write mints, the decision-write set
    /// [`Permissions::decision_write`]: `issues` and `pull_requests` write, and `metadata` read.
    pub fn write_permissions() -> Permissions {
        Permissions::decision_write()
    }

    /// The keeper's bot login, `<slug>[bot]` from its checked config.
    pub fn bot(&self) -> &Login {
        &self.bot
    }

    /// Posts `body` on `issue` (an issue or a pull request) as the keeper, once, neutralised on
    /// the comment surface before it is keyed or probed.
    ///
    /// A body with a key line, as the tracker keys its comments, is posted with
    /// [`CommentClient::post_keyed_exact`], and any other with [`CommentClient::post_unkeyed`];
    /// either probe matches the whole body, so a body that quotes another record's marker line
    /// never takes that record for its own. A body that is blank is [`CommentError::Blank`]
    /// before any request. The posted comment's author must be [`bot`](KeeperClient::bot), compared
    /// ASCII case-insensitively, or the call is [`KeeperError::Author`], which carries the
    /// comment's URL: it was posted, and must not be posted again.
    pub async fn post_comment(
        &self,
        issue: IssueNumber,
        body: &str,
    ) -> Result<Comment, KeeperError> {
        if body.trim().is_empty() {
            return Err(CommentError::Blank.into());
        }
        let body = self.landing.text(body, Surface::CommentText);
        let token = self.write_token().await?;
        let comment = match comment_key(&body) {
            Some(key) => {
                self.comments
                    .post_keyed_exact(&token, issue, &key, &body)
                    .await?
            }
            None => self.comments.post_unkeyed(&token, issue, &body).await?,
        };
        if !comment.author.0.eq_ignore_ascii_case(&self.bot.0) {
            return Err(KeeperError::Author {
                expected: self.bot.clone(),
                found: comment.author,
                url: comment.url,
            });
        }
        Ok(comment)
    }

    /// The text of the file at `path` in commit `rev`, read as the keeper through the tracker
    /// with a token for [`GitHubRepoReads::permissions`] only, and never from a worktree.
    ///
    /// `None` means the file is missing at a commit GitHub knows: a missing file is answered by
    /// checking the commit with [`GitHubRepoReads::has_commit`], and a commit GitHub does not
    /// show is [`KeeperError::UnknownCommit`]. A revision that is not a full commit id, or a
    /// path no read can take, is refused before any request.
    pub async fn read_file_at(
        &self,
        rev: &RevId,
        path: &RepoPath,
    ) -> Result<Option<String>, KeeperError> {
        if !is_commit_id(&rev.0) {
            return Err(RepoReadError::InvalidRev.into());
        }
        if !is_readable_path(path) {
            return Err(RepoReadError::InvalidPath.into());
        }
        let token = self.token(&GitHubRepoReads::permissions()).await?;
        let reads = self.reads.repo_reads(&token);
        match reads.read_text(rev, path).await? {
            Some(text) => Ok(Some(text)),
            None if reads.has_commit(rev).await? => Ok(None),
            None => Err(KeeperError::UnknownCommit { rev: rev.clone() }),
        }
    }

    /// What is at `dir` in commit `rev`, and every file and other entry below it, as
    /// [`vcs::Listing`] describes it: the whole commit for an empty `dir`. It is listed by
    /// [`GitHubRepoReads::list_files`], as the keeper through the tracker, with a token for
    /// [`GitHubRepoReads::permissions`] only.
    ///
    /// A listing GitHub answers as inaccessible is followed by a check of the commit with
    /// [`GitHubRepoReads::has_commit`], and a commit GitHub does not show is
    /// [`KeeperError::UnknownCommit`]. A revision that is not a full commit id, or a `dir` that is
    /// neither empty nor a path a read can take, is refused before any request.
    pub async fn list_tree_at(
        &self,
        rev: &RevId,
        dir: &RepoPath,
    ) -> Result<vcs::Listing, KeeperError> {
        if !is_commit_id(&rev.0) {
            return Err(RepoReadError::InvalidRev.into());
        }
        if !dir.0.is_empty() && !is_readable_path(dir) {
            return Err(RepoReadError::InvalidPath.into());
        }
        let dir = std::str::from_utf8(&dir.0).map_err(|_| RepoReadError::InvalidPath)?;
        let token = self.token(&GitHubRepoReads::permissions()).await?;
        let reads = self.reads.repo_reads(&token);
        match reads.list_files(rev, dir).await {
            Ok(listing) => Ok(listing),
            Err(RepoReadError::Inaccessible) if !reads.has_commit(rev).await? => {
                Err(KeeperError::UnknownCommit { rev: rev.clone() })
            }
            Err(error) => Err(error.into()),
        }
    }

    /// `issue` as the keeper reads it, with a token for [`write_permissions`](Self::write_permissions):
    /// the issue itself, its author and whether a bot filed it, read through the tracker.
    pub async fn read_issue(&self, issue: IssueNumber) -> Result<Issue, KeeperError> {
        let token = self.write_token().await?;
        let read = self
            .reads
            .read_issue(&token, issue, None)
            .await
            .map_err(GitHubTrackerError::from)?;
        Ok(read.issue)
    }

    /// The login that opened pull request `pr`, read as the keeper with a token for
    /// [`write_permissions`](Self::write_permissions); `None` when the account was deleted.
    pub async fn read_pull_author(&self, pr: PrNumber) -> Result<Option<Login>, KeeperError> {
        let token = self.write_token().await?;
        let pull = self
            .reads
            .read_pull(&token, pr)
            .await
            .map_err(KeeperError::PullRead)?;
        Ok(pull.author)
    }

    /// The name of `issue`'s GitHub type as GitHub gives it, read as the keeper with a token for
    /// [`write_permissions`](Self::write_permissions); `None` when the issue has no type.
    pub async fn read_issue_type(&self, issue: IssueNumber) -> Result<Option<String>, KeeperError> {
        let token = self.write_token().await?;
        let reply = self
            .reads
            .read_issue_reply(&token, issue)
            .await
            .map_err(GitHubTrackerError::from)?;
        Ok(reply
            .get("type")
            .and_then(|kind| kind.get("name"))
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned))
    }

    /// Sets `issue`'s GitHub type to the type named `name` as the keeper, and checks GitHub's
    /// answer names it: one that names another type, or none, is
    /// [`GitHubTrackerError::TypeNotSet`].
    pub async fn set_issue_type(&self, issue: IssueNumber, name: &str) -> Result<(), KeeperError> {
        let token = self.write_token().await?;
        Ok(write_issue_type(&self.writes, &token, issue, name).await?)
    }

    /// The first of `issue`'s comments, by any author, whose body holds `marker`; `None` when
    /// none does. Every comment is read, as the issue read pages them; a list longer than the
    /// read's page limit is a [`KeeperError::Tracker`].
    pub async fn find_marked_comment(
        &self,
        issue: IssueNumber,
        marker: &str,
    ) -> Result<Option<Comment>, KeeperError> {
        let token = self.write_token().await?;
        let read = self
            .reads
            .read_issue(&token, issue, None)
            .await
            .map_err(GitHubTrackerError::from)?;
        Ok(read
            .comments
            .into_iter()
            .find(|comment| comment.body.contains(marker)))
    }

    /// A keeper token for [`write_permissions`](Self::write_permissions).
    pub(crate) async fn write_token(&self) -> Result<Token, KeeperError> {
        self.token(&Self::write_permissions()).await
    }

    /// A keeper token for the repository with `permissions` only.
    pub(crate) async fn token(&self, permissions: &Permissions) -> Result<Token, KeeperError> {
        self.tokens
            .token(&self.owner, &self.repo, permissions)
            .await
            .map_err(|error| KeeperError::Mint(error.into()))
    }
}

/// The keeper's repository as a [`LocationReader`], built for one load: each read goes through
/// [`KeeperClient::read_file_at`], and each listing through [`KeeperClient::list_tree_at`].
///
/// A location in another repository is [`RepoReadError::OutOfRepository`], and nothing is sent.
/// A [`KeeperError::Read`] is passed through as the read's error. Any other [`KeeperError`], such
/// as a refused mint or a commit GitHub does not show, cannot be told as a read error: the first
/// is kept, the read or listing fails with [`RepoReadError::Unexpected`], and
/// [`into_error`](Self::into_error) gives it after the load.
#[derive(Debug)]
pub struct KeeperLocations<'a> {
    keeper: &'a KeeperClient,
    error: FirstError,
}

impl<'a> KeeperLocations<'a> {
    /// A reader over `keeper`'s repository, holding no error.
    pub fn new(keeper: &'a KeeperClient) -> Self {
        Self {
            keeper,
            error: FirstError::default(),
        }
    }

    /// The first keeper error a read or a listing kept, if any.
    pub fn into_error(self) -> Option<KeeperError> {
        self.error.into_inner()
    }
}

impl LocationReader for KeeperLocations<'_> {
    async fn read(
        &self,
        location: &Location,
        commit: &RevId,
        path: &RepoPath,
    ) -> Result<Option<Vec<u8>>, RepoReadError> {
        if !in_repository(location, &self.keeper.owner, &self.keeper.repo) {
            return Err(RepoReadError::OutOfRepository);
        }
        match self.keeper.read_file_at(commit, path).await {
            Ok(text) => Ok(text.map(String::into_bytes)),
            Err(KeeperError::Read(error)) => Err(error),
            Err(error) => Err(self.error.keep(error)),
        }
    }

    async fn list(
        &self,
        location: &Location,
        commit: &RevId,
        path: &RepoPath,
    ) -> Result<vcs::Listing, RepoReadError> {
        if !in_repository(location, &self.keeper.owner, &self.keeper.repo) {
            return Err(RepoReadError::OutOfRepository);
        }
        match self.keeper.list_tree_at(commit, path).await {
            Ok(listing) => Ok(listing),
            Err(KeeperError::Read(error)) => Err(error),
            Err(error) => Err(self.error.keep(error)),
        }
    }
}

/// Whether `location` is in the repository `owner/repo`, compared ASCII case-insensitively.
fn in_repository(location: &Location, owner: &str, repo: &str) -> bool {
    location
        .repository
        .eq_ignore_ascii_case(&format!("{owner}/{repo}"))
}

/// The first [`KeeperError`] a load's reads kept.
#[derive(Debug, Default)]
struct FirstError(Mutex<Option<KeeperError>>);

impl FirstError {
    /// Keeps `error` unless an earlier one is kept, and gives the read error to fail with,
    /// [`RepoReadError::Unexpected`].
    fn keep(&self, error: KeeperError) -> RepoReadError {
        // The slot holds a plain value, so a panic elsewhere leaves nothing half-written.
        let mut slot = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        slot.get_or_insert(error);
        RepoReadError::Unexpected
    }

    fn into_inner(self) -> Option<KeeperError> {
        self.0.into_inner().unwrap_or_else(PoisonError::into_inner)
    }
}

impl TrackerBase for KeeperClient {
    type Error = KeeperError;
}

impl Collaborators for KeeperClient {
    async fn read_permission(&self, login: Login) -> Result<RepoRole, Self::Error> {
        let token = self.write_token().await?;
        Ok(self
            .reads
            .read_permission(&token, &login)
            .await
            .map_err(GitHubTrackerError::from)?)
    }

    async fn read_parent(&self, issue: IssueNumber) -> Result<Option<ParentIssue>, Self::Error> {
        let token = self.write_token().await?;
        Ok(self
            .reads
            .read_parent(&token, issue)
            .await
            .map_err(GitHubTrackerError::from)?)
    }
}

impl CodeOwners for KeeperClient {
    /// The CODEOWNERS file at `rev`: the first of [`CODEOWNERS_PATHS`] that holds a file, each
    /// read in that order through [`KeeperClient::read_file_at`], the shared base-ref reader,
    /// or `None` when none does. A commit GitHub does not show is
    /// [`KeeperError::UnknownCommit`].
    async fn read_codeowners(&self, rev: RevId) -> Result<Option<CodeOwnersFile>, Self::Error> {
        for candidate in CODEOWNERS_PATHS {
            let path = RepoPath(candidate.as_bytes().to_vec());
            if let Some(text) = self.read_file_at(&rev, &path).await? {
                return Ok(Some(CodeOwnersFile { path, text }));
            }
        }
        Ok(None)
    }

    async fn read_changed_files(&self, pr: PrNumber) -> Result<Vec<ChangedFile>, Self::Error> {
        let token = self.write_token().await?;
        Ok(self
            .reads
            .read_changed_files(&token, pr)
            .await
            .map_err(GitHubTrackerError::from)?)
    }
}

impl Assignments for KeeperClient {
    /// Assigns the logins of `who` that `issue` is not assigned to yet, as the plane's tracker
    /// does; the reason changes nothing.
    async fn assign(
        &self,
        issue: IssueNumber,
        who: Vec<Login>,
        _reason: AssignmentReason,
    ) -> Result<(), Self::Error> {
        let token = self.write_token().await?;
        Ok(assign_missing(&self.reads, &self.writes, &token, issue, who).await?)
    }

    /// Removes the assignments the keeper or a bee made, by login or App, and keeps those a
    /// person made, as the plane's tracker does.
    async fn release(&self, issue: IssueNumber) -> Result<(), Self::Error> {
        let token = self.write_token().await?;
        let own = &self.own_logins;
        Ok(release_own(&self.reads, &self.writes, &token, issue, own, None).await?)
    }

    /// The people whose assignment the keeper or a bee made, as the plane's tracker reads them.
    async fn own_assignees(&self, issue: IssueNumber) -> Result<Vec<Login>, Self::Error> {
        let token = self.write_token().await?;
        Ok(own_assignees(&self.reads, &token, issue, &self.own_logins).await?)
    }

    /// Removes those of the assignments the keeper or a bee made whose person is in `who`, as the
    /// plane's tracker does.
    async fn release_named(&self, issue: IssueNumber, who: Vec<Login>) -> Result<(), Self::Error> {
        let token = self.write_token().await?;
        let own = &self.own_logins;
        Ok(release_own(&self.reads, &self.writes, &token, issue, own, Some(&who)).await?)
    }
}

impl ReviewRequests for KeeperClient {
    /// Requests review from `logins` with a token for [`ReviewWrites::permissions`] only, and
    /// checks GitHub's answer names each of them, as the plane's tracker does; one it does not
    /// name is [`GitHubTrackerError::ReviewersNotRequested`].
    async fn request_reviewers(&self, pr: PrNumber, logins: Vec<Login>) -> Result<(), Self::Error> {
        let pulls = PullWrites::new(
            &self.api_base,
            &self.owner,
            &self.repo,
            Arc::clone(&self.limiter),
        )?
        .with_retry(self.retry);
        let token = self.token(&ReviewWrites::permissions()).await?;
        Ok(request_and_check(&pulls, &token, pr, &logins).await?)
    }
}

impl CommentReads for KeeperClient {
    /// The comment `id` of the repository, read with a token for the issues-read set.
    async fn read_comment(&self, id: u64) -> Result<Option<Comment>, Self::Error> {
        let token = self
            .token(&GitHubTracker::<TokenClient>::issue_read_permissions())
            .await?;
        self.reads
            .read_issue_comment(&token, id)
            .await
            .map_err(tracker)
    }
}

impl ReleaseTagHost for KeeperClient {
    /// Whether `issue` exists, read with a token for the issues-read set: a 404 is `false`.
    async fn has_issue(&self, issue: &IssueNumber) -> Result<bool, Self::Error> {
        let token = self
            .token(&GitHubTracker::<TokenClient>::issue_read_permissions())
            .await?;
        match self.reads.read_issue_reply(&token, issue.clone()).await {
            Ok(_) => Ok(true),
            Err(ReadError::NotFound { .. }) => Ok(false),
            Err(error) => Err(tracker(error)),
        }
    }

    /// The head of `branch`; a branch GitHub does not show is [`RepoReadError::Inaccessible`].
    async fn branch_head(&self, branch: &BranchName) -> Result<RevId, Self::Error> {
        let token = self.token(&GitHubRepoReads::permissions()).await?;
        self.reads
            .repo_reads(&token)
            .find_branch_head(branch)
            .await?
            .ok_or(KeeperError::Read(RepoReadError::Inaccessible))
    }

    /// How `head` stands to `commit`, from `compare/{commit}...{head}`: `identical` or `ahead`
    /// descends. A comparison GitHub does not answer is settled by
    /// [`has_commit`](GitHubRepoReads::has_commit): a commit it shows does not descend, and one
    /// it does not show is unknown.
    async fn ancestry(&self, commit: &RevId, head: &RevId) -> Result<Ancestry, Self::Error> {
        let token = self.token(&GitHubRepoReads::permissions()).await?;
        let reads = self.reads.repo_reads(&token);
        Ok(match reads.compare_range(commit, head).await? {
            Some(range) => match range.status {
                CompareStatus::Identical | CompareStatus::Ahead => Ancestry::Descends,
                CompareStatus::Behind | CompareStatus::Diverged => Ancestry::DoesNotDescend,
            },
            None if reads.has_commit(commit).await? => Ancestry::DoesNotDescend,
            None => Ancestry::UnknownCommit,
        })
    }

    /// The file's text, through [`KeeperClient::read_file_at`].
    async fn read_text_at(
        &self,
        rev: &RevId,
        path: &RepoPath,
    ) -> Result<Option<String>, Self::Error> {
        self.read_file_at(rev, path).await
    }

    /// What `tag` names, read with a token for [`GitHubRepoReads::permissions`].
    async fn read_tag(&self, tag: &ReleaseTag) -> Result<Option<TaggedCommit>, Self::Error> {
        let token = self.token(&GitHubRepoReads::permissions()).await?;
        self.git_data()?
            .read_tag(&token, tag)
            .await
            .map_err(git_data)
    }

    /// Creates the annotated tag with a token for [`GitDataWrites::permissions`].
    async fn create_tag(
        &self,
        tag: &ReleaseTag,
        commit: &RevId,
        message: &str,
    ) -> Result<RevId, Self::Error> {
        let calls = self.git_data()?;
        let token = self.token(&GitDataWrites::permissions()).await?;
        calls
            .create_annotated_tag(&token, tag, commit, message)
            .await
            .map_err(git_data)
    }

    /// Posts the keyed note through [`KeeperClient::post_comment`].
    async fn post_note(&self, issue: &IssueNumber, body: &str) -> Result<Comment, Self::Error> {
        self.post_comment(issue.clone(), body).await
    }
}

impl KeeperClient {
    /// The git data calls on the client's repository, sharing its retry policy and limiter.
    fn git_data(&self) -> Result<GitDataWrites, KeeperError> {
        Ok(GitDataWrites::new(
            &self.api_base,
            &self.owner,
            &self.repo,
            Arc::clone(&self.limiter),
        )?
        .with_retry(self.retry))
    }
}

/// A git data error as a keeper error: a name or commit refused before any request as the read
/// refusal it is, a read as a pull request read's, and a write as a pull request write's.
fn git_data(error: GitDataError) -> KeeperError {
    match error {
        GitDataError::InvalidBranch => KeeperError::Read(RepoReadError::InvalidBranch),
        GitDataError::InvalidCommit => KeeperError::Read(RepoReadError::InvalidRev),
        GitDataError::Read(error) => KeeperError::PullRead(error),
        GitDataError::Write(error) => KeeperError::PullWrite(error),
    }
}

/// A tracker error as a keeper error.
fn tracker(error: impl Into<GitHubTrackerError>) -> KeeperError {
    KeeperError::Tracker(error.into())
}

impl KeeperClient {
    /// The database id of `issue`, from one read of it.
    async fn issue_id(&self, token: &Token, issue: IssueNumber) -> Result<u64, KeeperError> {
        let reply = self
            .reads
            .read_issue_reply(token, issue.clone())
            .await
            .map_err(tracker)?;
        reply
            .get("id")
            .and_then(serde_json::Value::as_u64)
            .ok_or_else(|| KeeperError::Unexpected {
                endpoint: format!("GET /repos/{}/{}/issues/{}", self.owner, self.repo, issue.0),
            })
    }
}

impl KeeperClient {
    /// Creates `item` as the keeper with its kind's type and its labels, probing the keeper's
    /// own listing, and checks GitHub's answer holds the type
    /// ([`GitHubTrackerError::TypeNotSet`]) and every label sent, compared ASCII
    /// case-insensitively ([`GitHubTrackerError::LabelsNotSet`]). A kind the kinds name no type
    /// for, kinds read from labels, and an item without a kind (unsupported as `operation`) are
    /// refused before any request. The title and body are neutralised on the issue surface
    /// before the create and its probe. Answers the token it filed with, the item as filed, the
    /// created issue and its kind.
    async fn create_checked(
        &self,
        item: SubItem,
        operation: &'static str,
    ) -> Result<(Token, SubItem, CreatedIssue, IssueType), KeeperError> {
        let Some(kind) = item.issue_type else {
            return Err(tracker(GitHubTrackerError::Unsupported { operation }));
        };
        let item = SubItem {
            title: self.landing.text(&item.title, Surface::IssueText),
            body: self.landing.text(&item.body, Surface::IssueText),
            ..item
        };
        let name = issue_type_name(self.reads.kinds(), kind).map_err(tracker)?;
        let token = self.write_token().await?;
        let new = NewIssue {
            title: &item.title,
            body: &item.body,
            labels: &item.labels,
            type_name: Some(name),
            milestone: None,
        };
        let created = self
            .writes
            .create_issue(&token, &new, &self.bot)
            .await
            .map_err(tracker)?;
        if created.type_name.as_deref() != Some(name) {
            return Err(tracker(GitHubTrackerError::TypeNotSet {
                expected: name.to_owned(),
                found: created.type_name,
            }));
        }
        let missing: Vec<String> = item
            .labels
            .iter()
            .filter(|label| {
                !created
                    .labels
                    .iter()
                    .any(|held| held.eq_ignore_ascii_case(label))
            })
            .cloned()
            .collect();
        if !missing.is_empty() {
            return Err(tracker(GitHubTrackerError::LabelsNotSet {
                issue: created.number,
                missing,
            }));
        }
        Ok((token, item, created, kind))
    }

    /// The issue the keeper filed as `created` from `item`, of kind `kind`.
    fn filed(&self, item: SubItem, created: CreatedIssue, kind: IssueType) -> Issue {
        Issue {
            number: created.number,
            title: item.title,
            body: item.body,
            state: "open".to_owned(),
            labels: created.labels,
            issue_type: Some(kind),
            type_name: created.type_name,
            author: self.bot.clone(),
            author_is_bot: true,
            url: created.url,
            state_reason: None,
            sub_issues: 0,
            blocked_by: 0,
            assignees: Vec::new(),
            updated_at: None,
            closed_at: None,
        }
    }

    /// Creates `item` as the keeper with no parent, checked as
    /// [`create_sub_item`](Issues::create_sub_item) checks a child, and answers the issue with
    /// its new number. An item without a kind is refused before any request.
    pub async fn create_item(&self, item: SubItem) -> Result<Issue, KeeperError> {
        let (_, item, created, kind) = self
            .create_checked(item, "create_item without an issue type")
            .await?;
        Ok(self.filed(item, created, kind))
    }

    /// Adds `labels` to `issue` as the keeper, with one add and a token for
    /// [`LabelWrites::permissions`], and answers the labels the issue then carries. There is no
    /// re-add rule, as [`add_label`](Self::add_label) has: a label already on the issue stays
    /// there once, whoever added it, and the issue keeps its other labels.
    pub async fn add_labels(
        &self,
        issue: IssueNumber,
        labels: &[String],
    ) -> Result<Vec<String>, KeeperError> {
        let token = self.token(&LabelWrites::permissions()).await?;
        let names: Vec<&str> = labels.iter().map(String::as_str).collect();
        self.labels
            .add(&token, issue, &names)
            .await
            .map_err(KeeperError::Labels)
    }
}

impl Issues for KeeperClient {
    async fn fetch_ready(&self) -> Result<Vec<Issue>, Self::Error> {
        Err(tracker(GitHubTrackerError::Unsupported {
            operation: "fetch_ready",
        }))
    }

    async fn read_issue(
        &self,
        issue: IssueNumber,
        since: Option<Cursor>,
    ) -> Result<IssueRead, Self::Error> {
        let token = self.write_token().await?;
        self.reads
            .read_issue(&token, issue, since)
            .await
            .map_err(tracker)
    }

    /// Creates `item` as the keeper with its kind's type and its labels, probing the keeper's
    /// own listing; checks GitHub's answer holds the type
    /// ([`GitHubTrackerError::TypeNotSet`]) and every label sent
    /// ([`GitHubTrackerError::LabelsNotSet`]), and only then links it under `parent`. A kind the
    /// kinds name no type for, kinds read from labels, and an item without a kind are refused
    /// before any request.
    async fn create_sub_item(
        &self,
        parent: IssueNumber,
        item: SubItem,
    ) -> Result<Issue, Self::Error> {
        let (token, item, created, kind) = self
            .create_checked(item, "create_sub_item without an issue type")
            .await?;
        self.writes
            .add_sub_issue(&token, parent, created.number.clone(), created.id)
            .await
            .map_err(tracker)?;
        Ok(self.filed(item, created, kind))
    }

    async fn set_issue_type(&self, issue: IssueNumber, kind: IssueType) -> Result<(), Self::Error> {
        let name = issue_type_name(self.reads.kinds(), kind).map_err(tracker)?;
        let token = self.write_token().await?;
        write_issue_type(&self.writes, &token, issue, name)
            .await
            .map_err(KeeperError::Tracker)
    }

    /// Closes or reopens `issue` as the keeper, with one PATCH of its state.
    async fn set_issue_state(
        &self,
        issue: IssueNumber,
        state: IssueState,
    ) -> Result<(), Self::Error> {
        let token = self.write_token().await?;
        self.writes
            .set_issue_state(&token, issue, state)
            .await
            .map_err(tracker)
    }
}

impl Links for KeeperClient {
    async fn read_links(&self, issue: IssueNumber) -> Result<Vec<Link>, Self::Error> {
        let token = self.write_token().await?;
        self.reads.read_links(&token, issue).await.map_err(tracker)
    }

    /// Links `child` under `parent` by its database id, never moving a child with another
    /// parent; a link already there succeeds.
    async fn link_sub_item(
        &self,
        parent: IssueNumber,
        child: IssueNumber,
    ) -> Result<(), Self::Error> {
        let token = self.write_token().await?;
        let id = self.issue_id(&token, child.clone()).await?;
        self.writes
            .add_sub_issue(&token, parent, child, id)
            .await
            .map_err(tracker)?;
        Ok(())
    }

    /// Adds `blocker`, by its database id, as a blocker of `issue`; one already there succeeds.
    async fn link_dependency(
        &self,
        issue: IssueNumber,
        blocker: IssueNumber,
    ) -> Result<(), Self::Error> {
        let token = self.write_token().await?;
        let id = self.issue_id(&token, blocker).await?;
        self.writes
            .add_blocked_by(&token, issue, id)
            .await
            .map_err(tracker)?;
        Ok(())
    }

    async fn read_dependencies(
        &self,
        issue: IssueNumber,
        direction: Direction,
    ) -> Result<Vec<Dependency>, Self::Error> {
        let token = self.write_token().await?;
        self.reads
            .read_dependencies(&token, issue, direction)
            .await
            .map_err(tracker)
    }

    async fn read_sub_issues(&self, issue: IssueNumber) -> Result<Vec<SubIssue>, Self::Error> {
        let token = self.write_token().await?;
        self.reads
            .read_sub_issues(&token, issue)
            .await
            .map_err(tracker)
    }
}

impl ArtifactReads for KeeperClient {
    async fn read_artifact(
        &self,
        issue: IssueNumber,
        number: u64,
    ) -> Result<Artifact, Self::Error> {
        let token = self.write_token().await?;
        self.reads
            .read_artifact(&token, issue, number)
            .await
            .map_err(tracker)
    }
}

impl Listing for KeeperClient {
    type Error = KeeperError;

    async fn list_issues(&self, query: &IssueQuery) -> Result<IssueList, Self::Error> {
        let token = self.write_token().await?;
        self.reads.list_issues(&token, query).await.map_err(tracker)
    }

    async fn list_open_pulls(&self) -> Result<Vec<PullSummary>, Self::Error> {
        let token = self
            .token(&Permissions::read(["pull_requests", "metadata"]))
            .await?;
        self.reads
            .list_pulls(&token, PullState::Open, MAX_PAGES)
            .await
            .map_err(tracker)
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use mintswarm_domain::hosting::RepoReadError;
    use mintswarm_domain::ids::{PrNumber, RevId};
    use mintswarm_domain::retry::{Exhausted, Failure};
    use mintswarm_domain::tracker::Login;
    use mintswarm_github::{
        CheckRunError, ClientError, CommentError, Permissions, PullWriteError, ReadError,
        TokenError, WriteError,
    };

    use super::{FirstError, KeeperClient, KeeperError, in_repository};
    use crate::mint::MintError;
    use crate::tracker::github::GitHubTrackerError;
    use crate::watch::KeeperConfigError;

    fn location(repository: &str) -> mintswarm_domain::project::Location {
        mintswarm_domain::project::Location {
            host: mintswarm_domain::hosting::Host::Github,
            repository: repository.to_owned(),
            git_ref: mintswarm_domain::vcs::BranchName("main".to_owned()),
            path: ".mintswarm".to_owned(),
            installation_id: None,
        }
    }

    #[test]
    fn only_the_clients_repository_is_served() {
        assert!(in_repository(&location("octo/widgets"), "octo", "widgets"));
        assert!(in_repository(&location("Octo/Widgets"), "octo", "widgets"));
        assert!(!in_repository(&location("octo/gadgets"), "octo", "widgets"));
        assert!(!in_repository(&location("acme/widgets"), "octo", "widgets"));
    }

    #[test]
    fn the_first_keeper_error_is_kept_and_the_read_fails_as_unexpected() {
        let slot = FirstError::default();
        let first = KeeperError::UnknownCommit {
            rev: RevId("a".repeat(40)),
        };
        let second = KeeperError::Client(ClientError::Client);
        assert_eq!(slot.keep(first), RepoReadError::Unexpected);
        assert_eq!(slot.keep(second), RepoReadError::Unexpected);
        assert!(matches!(
            slot.into_inner(),
            Some(KeeperError::UnknownCommit { .. })
        ));
        assert!(FirstError::default().into_inner().is_none());
    }

    #[test]
    fn writes_mint_issues_and_pull_requests_write_with_metadata_read() {
        assert_eq!(
            KeeperClient::write_permissions(),
            Permissions::write(["issues", "pull_requests"]).and(Permissions::read(["metadata"]))
        );
    }

    #[test]
    fn before_request_holds_only_for_failures_before_github_is_reached() {
        let path = PathBuf::from("/nowhere/keeper-app.json");
        let before = [
            KeeperError::Mint(MintError::Keeper(KeeperConfigError::BeePath { path })),
            KeeperError::Mint(MintError::Token(TokenError::NoPermissions)),
            KeeperError::Client(ClientError::Client),
            KeeperError::Comment(CommentError::Unmarked),
            KeeperError::Comment(CommentError::Blank),
            KeeperError::Read(RepoReadError::InvalidRev),
            KeeperError::Read(RepoReadError::InvalidPath),
            KeeperError::MarkerGuard {
                line: "<!-- mintswarm: steer -->".to_owned(),
            },
            KeeperError::CheckRun(CheckRunError::SummaryTooLong { chars: 70_000 }),
            KeeperError::CheckRun(CheckRunError::TitleTooLong { chars: 70_000 }),
            KeeperError::CheckRun(CheckRunError::TextTooLong { chars: 70_000 }),
            KeeperError::CheckRun(CheckRunError::InvalidAnnotation { index: 2 }),
            KeeperError::CheckRun(CheckRunError::TooManyActions { count: 4 }),
            KeeperError::CheckRun(CheckRunError::ActionIdentifierTooLong {
                index: 0,
                chars: 21,
            }),
            KeeperError::CheckRun(CheckRunError::ActionLabelTooLong {
                index: 1,
                chars: 21,
            }),
            KeeperError::CheckRun(CheckRunError::ActionDescriptionTooLong {
                index: 2,
                chars: 41,
            }),
            KeeperError::BlankTitle,
            KeeperError::NoFinding { index: 3 },
            KeeperError::ReviewInput {
                reason: "the document is not a review".to_owned(),
            },
        ];
        for error in &before {
            assert!(error.before_request(), "{error:?}");
        }
        let endpoint = || "POST /repos/o/n/issues/7/comments".to_owned();
        let after = [
            KeeperError::Mint(MintError::Token(TokenError::Status {
                endpoint: endpoint(),
                status: 404.try_into().expect("a status code"),
            })),
            KeeperError::Comment(CommentError::Exhausted(Exhausted {
                endpoint: endpoint(),
                attempts: 1,
                last: Failure::Connect,
            })),
            KeeperError::Comment(CommentError::Status {
                endpoint: endpoint(),
                status: 403,
            }),
            KeeperError::Read(RepoReadError::Inaccessible),
            KeeperError::Author {
                expected: Login("acme-keeper[bot]".to_owned()),
                found: Login("acme-bee[bot]".to_owned()),
                url: "https://github.com/o/n/issues/7#issuecomment-1".to_owned(),
            },
            KeeperError::UnknownCommit {
                rev: RevId("a".repeat(40)),
            },
            KeeperError::NotPrCommit {
                rev: RevId("a".repeat(40)),
                pr: PrNumber(7),
            },
            KeeperError::Tracker(GitHubTrackerError::AssigneesUnchanged {
                logins: vec![Login("alice".to_owned())],
            }),
            KeeperError::Tracker(GitHubTrackerError::Token(TokenError::NoPermissions)),
            KeeperError::CheckRun(CheckRunError::Write(PullWriteError::InvalidRev)),
            KeeperError::CheckRun(CheckRunError::AnnotationsOutOfStep {
                count: 30,
                annotations: 120,
            }),
            KeeperError::Labels(WriteError::Refused {
                endpoint: endpoint(),
            }),
            KeeperError::PullRead(ReadError::NotFound {
                endpoint: endpoint(),
            }),
            KeeperError::PullWrite(PullWriteError::InvalidRev),
            KeeperError::Unexpected {
                endpoint: endpoint(),
            },
        ];
        for error in &after {
            assert!(!error.before_request(), "{error:?}");
        }
    }

    #[test]
    fn an_author_mismatch_says_the_comment_was_posted_and_the_slug_is_stale() {
        let url = "https://github.com/o/n/issues/7#issuecomment-1";
        let text = KeeperError::Author {
            expected: Login("acme-keeper[bot]".to_owned()),
            found: Login("acme-bee[bot]".to_owned()),
            url: url.to_owned(),
        }
        .to_string();
        assert!(text.contains("posted"), "{text}");
        assert!(text.contains(url), "{text}");
        assert!(text.contains("acme-bee[bot]"), "{text}");
        assert!(text.contains("acme-keeper[bot]"), "{text}");
        assert!(text.contains("slug does not match"), "{text}");
    }
}
