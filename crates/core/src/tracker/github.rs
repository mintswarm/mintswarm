//! The GitHub tracker: the capability traits the plane uses ([`Issues`], [`Links`], [`Fields`],
//! [`Statuses`], [`Comments`], [`Assignments`], [`Reactions`], [`CommentEdits`],
//! [`ArtifactReads`], [`Collaborators`], [`Reviews`], [`CodeOwners`], [`CommentReads`],
//! [`ThreadWrites`], [`ReviewApprovals`], [`ReviewRequests`], [`ReviewTimeline`], [`FieldHistory`],
//! [`LabelHistory`] and [`Merges`])
//! over the `mintswarm-github` clients, design §9, the sweep's [`Listing`] of issues and [`BlockersListing`], and the
//! keeper's [`CheckRunPosts`] and [`PullConversations`].
//!
//! [`GitHubTracker::new`] is `pub(crate)` and takes a [`RegistryKey`], which only the registry
//! module ([`handles`](crate::tracker::handles)) makes, so its builders are the only way to a
//! write-capable tracker. Every text the tracker writes passes
//! [`neutralise`](mintswarm_domain::source_ref::neutralise) through its [`LandingRefs`], its
//! repository with the project's resolved sources, before anything is keyed or sent: a comment,
//! a comment edit, a review thread's reply and an approving review's body on the comment
//! surface, an artefact update on the artefact surface, and a squash merge's title and message
//! on the squash surfaces, which [`Merges::neutralise`] gives its caller. Check runs are written
//! as they are.
//!
//! A comment is posted as a keyed comment, keyed by its [`comment_key`]: a record's or answer's
//! `<!-- mintswarm: answer <id> -->` line, else its first key marker, so a retry after a lost
//! response finds the first post. Assignments are released by [`releasable`], with the plane's
//! own logins the tracker is given by [`GitHubTracker::with_own_logins`]; without them it
//! releases none.
//!
//! Every issue call asks its [`InstallationTokens`] for one installation token,
//! [`GitHubTracker::permissions`], the union of the permissions of the clients it serves: the
//! decision-write set with the reads its calls make. It opens a fresh pass of the client it uses, so each
//! call reads GitHub again. An issue read, a comment read, an artefact read, a label setters read and a field history
//! read ask instead for an issues-read token, [`GitHubTracker::issue_read_permissions`]; the keeper's
//! read of a pull request's conversation for a token that reads pull requests too,
//! [`GitHubTracker::pull_conversation_permissions`]; and the pull request,
//! review timeline, check, CODEOWNERS and collaborator permission reads for a read-only token,
//! [`GitHubTracker::read_permissions`]. A thread's reply and resolution asks for the merge's
//! permission set, [`GitHubTracker::thread_permissions`], since resolving a conversation needs
//! write access to the repository. An approving review asks for the reviews permission set,
//! [`ReviewWrites::permissions`], minted inside that call only, and is submitted as the comments
//! client's login. A review request asks for the same set, and is checked by
//! [`request_and_check`] against GitHub's answer. A check run post asks for [`CheckRunWrites::permissions`], minted inside that
//! call only, and is written as the App the `checks` client is built with. A merge asks for no
//! token: it uses the one its caller passes in, and the tracker mints none;
//! [`GitHubTracker::merge_token`] mints one for a caller that has none, and refuses it while the
//! merge client's pause after a rate limit runs.
//!
//! A field-mode role is configured by its name only (design §7, "Field ids"). The tracker keeps
//! the ids it learned for the process, keyed by the field's name, and resolves an id it does not
//! hold in this order: from the issue's own `issue-field-values`, when they show the field, then
//! from the repository's issue fields, and then from the organisation's field list. When neither
//! the repository nor the organisation gives the field's id, the call is deferred: it logs the operator's step and returns `field_missing`, and nothing is
//! written. An error for which [`FieldError::should_resolve_again`] holds makes the tracker forget
//! the id it used, so the next call resolves it again.
//!
//! An issue is closed or reopened with one PATCH of its state, under the same token.
//!
//! An issue is typed by [`write_issue_type`]: the kind's issue type, from the reads' [`Kinds`],
//! set with one PATCH and checked against GitHub's answer. A kind the mapping does not name, and
//! kinds read from labels, are refused before any request.
//!
//! Filing sub-issues, linking an existing sub-issue or a dependency, and listing ready issues are
//! not supported: they return [`GitHubTrackerError::Unsupported`] and send nothing. The keeper
//! files a decomposition's children through
//! [`KeeperClient`](crate::keeper_client::KeeperClient) instead.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use mintswarm_domain::cla::PrCommit;
use mintswarm_domain::field::FieldChange;
use mintswarm_domain::field::{FieldError, FieldFinding, FieldRead, FieldRef, FieldSource};
use mintswarm_domain::hosting::{CodeOwnersFile, RepoReadError, RepoReads};
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::retry::{Exhausted, Failure};
use mintswarm_domain::source_ref::{Neutralised, Surface};
use mintswarm_domain::tracker::{
    Artifact, ArtifactReads, AssignmentReason, Assignments, ChangedFile, CheckRun, CheckSuite,
    CodeOwners, Collaborators, CombinedStatus, Comment, CommentEdits, Comments, Cursor, Dependency,
    Direction, Fields, Issue, IssueBodies, IssueRead, IssueState, IssueType, Issues, KindSource,
    Kinds, Link, Links, Login, MergeOutcome, Merges, ParentIssue, PullDetail, Reactions, RepoRole,
    RequestedReviewers, Review, ReviewComment, ReviewThread, Reviews, Statuses, SubIssue, SubItem,
    TrackerBase,
};
use mintswarm_domain::tracker::{
    CommentReads, FieldHistory, LabelHistory, LabelSetters, ReviewApprovals, ReviewRequests,
    ReviewTimeline, ReviewTimelineEvent, ThreadWrites,
};
use mintswarm_domain::vcs::{BranchName, RepoPath};
use mintswarm_github::{
    CheckRunContent, CheckRunError, CheckRunOutcome, CheckRunState, CheckRunWrites, CommentClient,
    CommentError, FieldClient, FieldPass, GitHubReads, GitHubRepoReads, IssueFilter, IssueList,
    IssueQuery, IssueWrites, MAX_PAGES, MergeClient, MergeError, NOTE_MARKER, OpenIssues,
    Permissions, PullState, PullSummary, PullWriteError, PullWrites, ReadError, ReviewEvent,
    ReviewWrites, STEER_MARKER, StatusClient, StatusError, Token, TokenClient, TokenError,
    WriteError, is_commit_id, is_readable_path, releasable,
};
use mintswarm_rules::render::decision::{Marker, answer_of};

use crate::keeper::land::{MergeTokens, TrackerToken};
use crate::tracker::handles::RegistryKey;
use crate::tracker::sources::LandingRefs;
use crate::tracker::{
    BlockersListing, CheckRunPosts, Listing, PullConversations, ReadFailure, ReadFailureKind,
};
use crate::watch::token_read_error;

mod user;
mod user_admin;

pub use user::{InvalidTarget, USER_WRITE_RETRY, UserWrite, UserWriteError, UserWrites};
pub use user_admin::AdminWrite;

/// The operator's step for a field whose id cannot be resolved, as the deferral log names it.
const FIELD_IDS_STEP: &str = "set the field on one issue by hand so its values show the field's \
     id; see .mintswarm/dogfood/github/README.md, \"Field ids\"";

/// Where the tracker gets its installation tokens.
pub trait InstallationTokens: Send + Sync {
    /// A token for `owner/repo` with `permissions` only.
    fn token(
        &self,
        owner: &str,
        repo: &str,
        permissions: &Permissions,
    ) -> impl Future<Output = Result<Token, TokenError>> + Send;
}

impl<T: InstallationTokens> InstallationTokens for Arc<T> {
    fn token(
        &self,
        owner: &str,
        repo: &str,
        permissions: &Permissions,
    ) -> impl Future<Output = Result<Token, TokenError>> + Send {
        T::token(self, owner, repo, permissions)
    }
}

impl<T: InstallationTokens> InstallationTokens for &T {
    fn token(
        &self,
        owner: &str,
        repo: &str,
        permissions: &Permissions,
    ) -> impl Future<Output = Result<Token, TokenError>> + Send {
        T::token(self, owner, repo, permissions)
    }
}

impl InstallationTokens for TokenClient {
    fn token(
        &self,
        owner: &str,
        repo: &str,
        permissions: &Permissions,
    ) -> impl Future<Output = Result<Token, TokenError>> + Send {
        TokenClient::token(self, owner, repo, permissions)
    }
}

/// The `mintswarm-github` clients the tracker calls, each bound to the tracker's repository.
#[derive(Debug)]
pub struct GitHubClients {
    /// Issues, their comments, links and dependencies; pull requests, their reviews and checks;
    /// and the repository's files.
    pub reads: GitHubReads,
    /// Role fields and labels.
    pub fields: FieldClient,
    /// Issue statuses.
    pub statuses: StatusClient,
    /// Keyed comments, notes, decision records and answers among them.
    pub comments: CommentClient,
    /// Reactions, comment edits, artifact updates and assignee changes. It must share the
    /// [`ContentLimiter`](mintswarm_github::ContentLimiter) of `comments`, so both count against
    /// one content budget.
    pub writes: IssueWrites,
    /// Merges, each with the token its caller passes in.
    pub merges: MergeClient,
    /// Review thread replies and resolutions. It must share the
    /// [`ContentLimiter`](mintswarm_github::ContentLimiter) of `comments`.
    pub pulls: PullWrites,
    /// Approving reviews. It must share the
    /// [`ContentLimiter`](mintswarm_github::ContentLimiter) of `comments`.
    pub reviews: ReviewWrites,
    /// Check runs, as the App the tracker's tokens are minted for. It must share the
    /// [`ContentLimiter`](mintswarm_github::ContentLimiter) of `comments`.
    pub checks: CheckRunWrites,
}

/// Why a tracker call failed. Each client's error is kept as it is, so its rate-limit and
/// exhaustion distinctions survive.
#[derive(Debug, thiserror::Error)]
pub enum GitHubTrackerError {
    /// No installation token could be had.
    #[error(transparent)]
    Token(#[from] TokenError),
    /// An issue, link or dependency read failed.
    #[error(transparent)]
    Read(#[from] ReadError),
    /// A status read or write failed.
    #[error(transparent)]
    Status(#[from] StatusError),
    /// A comment could not be posted.
    #[error(transparent)]
    Comment(#[from] CommentError),
    /// A reaction, comment edit or artifact update failed; [`WriteError::Refused`] when the
    /// installation may not change the item.
    #[error(transparent)]
    Write(#[from] WriteError),
    /// An issue body rewrite failed. Kept apart from [`GitHubTrackerError::Write`] so that its
    /// [`WriteError::NotFound`] reads as [`ReadFailureKind::NotFound`] and its rate limit keeps
    /// GitHub's wait, without changing how any other write is classed.
    #[error(transparent)]
    BodyWrite(WriteError),
    /// A CODEOWNERS read failed; [`RepoReadError::InvalidRev`] when the revision is not a full
    /// commit id and nothing was sent.
    #[error(transparent)]
    RepoRead(#[from] RepoReadError),
    /// A review thread's reply or resolution, or an approving review, failed.
    #[error(transparent)]
    PullWrite(#[from] PullWriteError),
    /// A merge failed in a way that is no refusal; see [`Merges::may_have_landed`].
    #[error(transparent)]
    Merge(#[from] MergeError),
    /// A check run post failed; see [`CheckRunPosts::refused_for_good`].
    #[error(transparent)]
    CheckRun(#[from] CheckRunError),
    /// GitHub's answer to an assignee change still shows these logins unchanged: not added, as
    /// GitHub leaves out a login it cannot assign, or not removed.
    #[error("GitHub left the assignees {logins:?} unchanged")]
    AssigneesUnchanged {
        /// The logins GitHub did not add or remove.
        logins: Vec<Login>,
    },
    /// GitHub's answer to a review request does not name these logins as requested.
    #[error("GitHub did not request review from {logins:?}")]
    ReviewersNotRequested {
        /// The logins sent that its answer does not name.
        logins: Vec<Login>,
    },
    /// GitHub's answer to a type change names another type, or none: the type did not take.
    #[error(
        "GitHub did not set the issue's type to {expected}: it reports {}",
        found.as_deref().unwrap_or("none")
    )]
    TypeNotSet {
        /// The type sent.
        expected: String,
        /// The type GitHub's answer names, `None` when it names none.
        found: Option<String>,
    },
    /// GitHub's answer to an issue create lacks labels that were sent: it dropped them.
    #[error("GitHub did not set the labels {missing:?} on #{}", issue.0)]
    LabelsNotSet {
        /// The issue created.
        issue: IssueNumber,
        /// The labels sent that its answer does not hold.
        missing: Vec<String>,
    },
    /// The tracker's kinds name no type for the kind; nothing was sent.
    #[error("the tracker's kinds name no type for the {kind:?} kind")]
    KindNotMapped {
        /// The kind asked for.
        kind: IssueType,
    },
    /// The tracker's kinds are read from labels, and only issue types are written; nothing was
    /// sent.
    #[error("the tracker's kinds are read from labels, and only issue types are written")]
    KindLabels,
    /// The pull request has more commits than GitHub lists
    /// ([`MAX_PR_COMMITS`](mintswarm_github::MAX_PR_COMMITS)), so its commit list cannot be read
    /// in full.
    #[error("#{} has {total} commits, more than GitHub lists", pr.0)]
    CommitsTruncated {
        /// The pull request.
        pr: PrNumber,
        /// Its commit count.
        total: u64,
    },
    /// The tracker does not support the operation yet; nothing was sent.
    #[error("the GitHub tracker does not support {operation}")]
    Unsupported {
        /// The trait method called.
        operation: &'static str,
    },
}

impl ReadFailure for GitHubTrackerError {
    /// [`ReadError::NotFound`], and [`WriteError::NotFound`] of an issue body rewrite, are
    /// `NotFound`; a read or an issue body rewrite whose retries ran out on a rate limit is
    /// `RateLimited` with the wait GitHub named; and anything else is `Other`.
    fn read_failure(&self) -> ReadFailureKind {
        match self {
            Self::Read(ReadError::NotFound { .. })
            | Self::BodyWrite(WriteError::NotFound { .. }) => ReadFailureKind::NotFound,
            Self::Read(ReadError::Exhausted(Exhausted {
                last: Failure::RateLimited { wait },
                ..
            }))
            | Self::BodyWrite(WriteError::Exhausted(Exhausted {
                last: Failure::RateLimited { wait },
                ..
            })) => ReadFailureKind::RateLimited { retry_after: *wait },
            _ => ReadFailureKind::Other,
        }
    }

    /// A call whose retries ran out, a read without a usable answer, a GraphQL error that is no
    /// known refusal and a token that could not be had may clear; every refusal, GitHub's or the
    /// client's own, is lasting, as is anything else.
    fn may_clear(&self) -> bool {
        match self {
            Self::Token(error) => token_may_clear(error),
            Self::RepoRead(error) => error.may_clear(),
            Self::Read(ReadError::Transport(_)) => true,
            Self::Read(ReadError::GraphQl { types, .. })
            | Self::Status(StatusError::GraphQl { types, .. }) => graphql_may_clear(types),
            Self::Read(ReadError::Exhausted(exhausted))
            | Self::Status(StatusError::Exhausted(exhausted))
            | Self::Comment(CommentError::Exhausted(exhausted))
            | Self::Write(WriteError::Exhausted(exhausted))
            | Self::BodyWrite(WriteError::Exhausted(exhausted))
            | Self::PullWrite(PullWriteError::Exhausted(exhausted))
            | Self::Merge(MergeError::Exhausted(exhausted))
            | Self::CheckRun(CheckRunError::Write(PullWriteError::Exhausted(exhausted))) => {
                exhausted.may_clear()
            }
            Self::Read(_)
            | Self::Status(_)
            | Self::Comment(_)
            | Self::Write(_)
            | Self::BodyWrite(_)
            | Self::PullWrite(_)
            | Self::Merge(_)
            | Self::CheckRun(_)
            | Self::AssigneesUnchanged { .. }
            | Self::ReviewersNotRequested { .. }
            | Self::TypeNotSet { .. }
            | Self::LabelsNotSet { .. }
            | Self::KindNotMapped { .. }
            | Self::KindLabels
            | Self::CommitsTruncated { .. }
            | Self::Unsupported { .. } => false,
        }
    }
}

/// Whether a GraphQL reply with errors of `types` may be answered otherwise later: not when each
/// is a refusal. GitHub also answers a passing fault of its own with a success status and an
/// error, which has another type or none, kept as an empty one.
fn graphql_may_clear(types: &[String]) -> bool {
    !types.iter().all(|kind| {
        matches!(
            kind.as_str(),
            "NOT_FOUND" | "FORBIDDEN" | "INSUFFICIENT_SCOPES" | "UNPROCESSABLE"
        )
    })
}

/// Whether a token that could not be had may be had later: not when the client refused to ask
/// for it.
fn token_may_clear(error: &TokenError) -> bool {
    match error {
        TokenError::NoPermissions
        | TokenError::InvalidName { .. }
        | TokenError::OutsideLimit { .. }
        | TokenError::SourceRead { .. }
        | TokenError::ReadOnly { .. } => false,
        TokenError::Exhausted(exhausted) => exhausted.may_clear(),
        _ => true,
    }
}

/// The plane's tracker over one GitHub repository.
#[derive(Debug)]
pub struct GitHubTracker<T: InstallationTokens> {
    owner: String,
    repo: String,
    tokens: T,
    clients: GitHubClients,
    /// The plane's own logins, whose assignments [`Assignments::release`] releases.
    own_logins: Vec<Login>,
    /// The field ids learned so far, by field name, kept for the process.
    field_ids: Mutex<HashMap<String, u64>>,
    /// The tracker's repository with the project's sources, which every text it writes passes.
    landing: LandingRefs,
    /// The repository its issue-read tokens are minted for, as `(owner, repo)`, when not its
    /// own: a public source with no installation of its own is read with a token for its target
    /// tracker's repository.
    issue_read_repository: Option<(String, String)>,
}

impl<T: InstallationTokens> GitHubTracker<T> {
    /// A tracker for `owner/repo`, with tokens from `tokens` and the `clients`, which must be
    /// bound to the same repository, all on one API, writing every text through `landing`. Only
    /// the registry module ([`handles`](crate::tracker::handles)) calls it, with its
    /// [`RegistryKey`].
    pub(crate) fn new(
        _key: RegistryKey,
        owner: &str,
        repo: &str,
        tokens: T,
        clients: GitHubClients,
        landing: LandingRefs,
    ) -> Self {
        Self {
            owner: owner.to_owned(),
            repo: repo.to_owned(),
            tokens,
            clients,
            own_logins: Vec::new(),
            field_ids: Mutex::new(HashMap::new()),
            landing,
            issue_read_repository: None,
        }
    }

    /// The tracker reading a public source's issues, comments and histories with tokens minted
    /// for `owner/repo`, its target tracker's repository, with
    /// [`issue_read_permissions`](Self::issue_read_permissions) only: the source's account has no
    /// installation, and GitHub scopes an installation token only to the installation's own
    /// repositories. The reads still go to the source's own paths.
    #[must_use]
    pub fn with_public_source_reads(mut self, owner: &str, repo: &str) -> Self {
        self.issue_read_repository = Some((owner.to_owned(), repo.to_owned()));
        self
    }

    /// The tracker trusting `logins` as the plane's own: [`Assignments::release`] releases the
    /// assignments one of them, or the App one of them acts as, made. None by default, so a
    /// tracker built without them releases nothing.
    #[must_use]
    pub fn with_own_logins(mut self, logins: Vec<Login>) -> Self {
        self.own_logins = logins;
        self
    }

    /// The permissions of the one token every field and issue call asks for: the union of the
    /// permissions of the clients it serves, [`GitHubReads`], [`IssueWrites`], [`FieldClient`],
    /// [`StatusClient`] and [`CommentClient`]. That is the decision-write set
    /// [`Permissions::decision_write`], writing issues and pull requests and reading the
    /// repository's metadata, with reading checks and statuses. Field reads share it with field
    /// writes.
    pub fn permissions() -> Permissions {
        GitHubReads::permissions()
            .and(IssueWrites::permissions())
            .and(FieldClient::permissions())
            .and(StatusClient::permissions())
            .and(CommentClient::permissions())
    }

    /// The permissions of the token the pull request, review timeline, check and CODEOWNERS reads
    /// ask for: the union of the permissions of the clients it serves, [`GitHubReads`] and
    /// [`GitHubRepoReads`], read only.
    pub fn read_permissions() -> Permissions {
        GitHubReads::permissions().and(GitHubRepoReads::permissions())
    }

    /// The permissions of the token an issue read and a comment read ask for: reading issues
    /// and the repository's metadata.
    pub fn issue_read_permissions() -> Permissions {
        Permissions::read(["issues", "metadata"])
    }

    /// The permissions of the token the read of a pull request's issue and its conversation
    /// comments asks for: the issues-read set with reading pull requests. GitHub refuses a token
    /// that reads issues only on a pull request's number, on a user account's repository among
    /// others, through the issues API too.
    pub fn pull_conversation_permissions() -> Permissions {
        Self::issue_read_permissions().and(Permissions::read(["pull_requests"]))
    }

    /// The permissions of the token a review thread's reply and resolution asks for: writing
    /// pull requests and contents, and reading the repository's metadata, the merge token's set.
    /// GitHub lets only an account with write access to the repository resolve a conversation,
    /// which for an App is `contents` write: a token with `pull_requests` write alone is refused
    /// `FORBIDDEN` by `resolveReviewThread`. The keeper already holds `contents` write to merge,
    /// so the set stays within its grant.
    pub fn thread_permissions() -> Permissions {
        Permissions::write(["pull_requests", "contents"]).and(Permissions::read(["metadata"]))
    }

    /// A token for a merge, with [`Permissions::merge`] only, for a caller that holds none.
    ///
    /// While the pause a rate limit started on the merge client runs, no token is given: the
    /// merge would end unsent, so the caller learns it before it writes anything for that merge.
    /// The error is the one the merge would end in, [`MergeError::Exhausted`] with no attempts
    /// and the wait left. The pause is read after the mint, so it is as fresh as it can be.
    pub async fn merge_token(&self) -> Result<Token, GitHubTrackerError> {
        let token = self
            .tokens
            .token(&self.owner, &self.repo, &Permissions::merge())
            .await?;
        let left = self.clients.merges.pause_remaining();
        if !left.is_zero() {
            return Err(MergeError::Exhausted(Exhausted {
                endpoint: format!("PUT /repos/{}/{}/pulls/{{n}}/merge", self.owner, self.repo),
                attempts: 0,
                last: Failure::RateLimited { wait: Some(left) },
            })
            .into());
        }
        Ok(token)
    }

    async fn token(&self) -> Result<Token, TokenError> {
        self.tokens
            .token(&self.owner, &self.repo, &Self::permissions())
            .await
    }

    /// The token every issue, comment, artefact and history read asks for:
    /// [`issue_read_permissions`](Self::issue_read_permissions) only, for the repository
    /// [`with_public_source_reads`](Self::with_public_source_reads) set, or for the tracker's own.
    async fn issue_read_token(&self) -> Result<Token, TokenError> {
        let (owner, repo) = self.issue_read_repository.as_ref().map_or(
            (self.owner.as_str(), self.repo.as_str()),
            |(owner, repo)| (owner.as_str(), repo.as_str()),
        );
        self.tokens
            .token(owner, repo, &Self::issue_read_permissions())
            .await
    }

    async fn read_token(&self) -> Result<Token, TokenError> {
        self.tokens
            .token(&self.owner, &self.repo, &Self::read_permissions())
            .await
    }

    /// The call's token for a field read or write, its error as a field error.
    async fn field_token(&self) -> Result<Token, FieldError> {
        self.token().await.map_err(|error| match error {
            TokenError::Exhausted(exhausted) => FieldError::Exhausted(exhausted),
            other if token_may_clear(&other) => FieldError::Transport(other.to_string()),
            other => FieldError::Refused(other.to_string()),
        })
    }

    fn ids(&self) -> MutexGuard<'_, HashMap<String, u64>> {
        // The map holds plain ids, so a panic elsewhere leaves nothing half-written.
        self.field_ids
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Stores `id` for `name` unless an id is already stored for it.
    fn learn(&self, name: &str, id: u64) {
        self.ids().entry(name.to_owned()).or_insert(id);
    }

    /// Forgets `name`'s id when `error` calls for resolving it again and the stored id is still
    /// `id`, so an id another call learned meanwhile stays.
    fn forget_on(&self, name: &str, id: u64, error: &FieldError) {
        if !error.should_resolve_again() {
            return;
        }
        let mut ids = self.ids();
        if ids.get(name) == Some(&id) {
            ids.remove(name);
        }
    }

    /// The id of the field named `name`: the stored one, else the one `issue`'s values show,
    /// else the repository's or the organisation's, read through the pass's client, so every field
    /// request shares one pause after a rate limit. When neither gives it, the call is deferred.
    async fn field_id(
        &self,
        pass: &FieldPass<'_>,
        issue: &IssueNumber,
        name: &str,
    ) -> Result<u64, FieldError> {
        if let Some(id) = self.ids().get(name).copied() {
            return Ok(id);
        }
        let id = resolve_field_id(pass, issue, name).await?;
        self.learn(name, id);
        Ok(id)
    }
}

/// The id of the field named `name`, read through `pass`: the one `issue`'s values show, else
/// the repository's issue fields', else the organisation's. When neither the repository nor the
/// organisation gives it, the call is deferred: it logs the operator's step and gives `field_missing`. It holds no id; a caller that keeps them learns the
/// one it gives.
pub(super) async fn resolve_field_id(
    pass: &FieldPass<'_>,
    issue: &IssueNumber,
    name: &str,
) -> Result<u64, FieldError> {
    if let Some(id) = pass.issue_field_id(issue.clone(), name).await? {
        return Ok(id);
    }
    match pass.field_id(name).await {
        Ok(id) => Ok(id),
        Err(error @ FieldError::Field(FieldFinding::FieldMissing)) => {
            tracing::warn!(
                field = name,
                issue = issue.0,
                "the field's id is not known and neither the repository's issue fields nor \
                 the organisation's field list give it, so the issue is deferred and nothing is \
                 written: {FIELD_IDS_STEP}"
            );
            Err(error)
        }
        Err(error) => Err(error),
    }
}

impl<T: InstallationTokens> TrackerBase for GitHubTracker<T> {
    type Error = GitHubTrackerError;
}

impl<T: InstallationTokens> Listing for GitHubTracker<T> {
    type Error = GitHubTrackerError;

    async fn list_issues(&self, query: &IssueQuery) -> Result<IssueList, Self::Error> {
        let token = self.token().await?;
        Ok(self.clients.reads.list_issues(&token, query).await?)
    }

    async fn list_open_pulls(&self) -> Result<Vec<PullSummary>, Self::Error> {
        let token = self.read_token().await?;
        Ok(self
            .clients
            .reads
            .list_pulls(&token, PullState::Open, MAX_PAGES)
            .await?)
    }
}

impl<T: InstallationTokens> BlockersListing for GitHubTracker<T> {
    /// The issue reads' blockers query, under a token of those reads alone.
    async fn list_issue_blockers(&self, filter: &IssueFilter) -> Result<OpenIssues, Self::Error> {
        let token = self
            .tokens
            .token(&self.owner, &self.repo, &GitHubReads::permissions())
            .await?;
        Ok(self
            .clients
            .reads
            .list_issue_blockers(&token, filter)
            .await?)
    }
}

impl<T: InstallationTokens> LabelHistory for GitHubTracker<T> {
    /// The issue's label events, under a token that reads issues.
    async fn read_label_setters(
        &self,
        issue: IssueNumber,
        labels: &[String],
    ) -> Result<LabelSetters, Self::Error> {
        let token = self.issue_read_token().await?;
        Ok(self
            .clients
            .reads
            .read_label_setters(&token, issue, labels)
            .await?)
    }
}

impl<T: InstallationTokens> Issues for GitHubTracker<T> {
    async fn fetch_ready(&self) -> Result<Vec<Issue>, Self::Error> {
        Err(GitHubTrackerError::Unsupported {
            operation: "fetch_ready",
        })
    }

    async fn read_issue(
        &self,
        issue: IssueNumber,
        since: Option<Cursor>,
    ) -> Result<IssueRead, Self::Error> {
        let token = self.issue_read_token().await?;
        Ok(self.clients.reads.read_issue(&token, issue, since).await?)
    }

    async fn create_sub_item(
        &self,
        _parent: IssueNumber,
        _item: SubItem,
    ) -> Result<Issue, Self::Error> {
        Err(GitHubTrackerError::Unsupported {
            operation: "create_sub_item",
        })
    }

    /// Sets `issue`'s type to the one the reads' kinds name for `kind`, and checks GitHub's
    /// answer names it. A kind with no type, or kinds read from labels, send nothing.
    async fn set_issue_type(&self, issue: IssueNumber, kind: IssueType) -> Result<(), Self::Error> {
        let name = issue_type_name(self.clients.reads.kinds(), kind)?;
        let token = self.token().await?;
        write_issue_type(&self.clients.writes, &token, issue, name).await
    }

    /// Closes or reopens `issue` with one PATCH, under the token of
    /// [`GitHubTracker::permissions`], which holds the decision-write set.
    async fn set_issue_state(
        &self,
        issue: IssueNumber,
        state: IssueState,
    ) -> Result<(), Self::Error> {
        let token = self.token().await?;
        Ok(self
            .clients
            .writes
            .set_issue_state(&token, issue, state)
            .await?)
    }
}

impl<T: InstallationTokens> Links for GitHubTracker<T> {
    async fn read_links(&self, issue: IssueNumber) -> Result<Vec<Link>, Self::Error> {
        let token = self.token().await?;
        Ok(self.clients.reads.read_links(&token, issue).await?)
    }

    async fn link_sub_item(
        &self,
        _parent: IssueNumber,
        _child: IssueNumber,
    ) -> Result<(), Self::Error> {
        Err(GitHubTrackerError::Unsupported {
            operation: "link_sub_item",
        })
    }

    async fn link_dependency(
        &self,
        _issue: IssueNumber,
        _blocker: IssueNumber,
    ) -> Result<(), Self::Error> {
        Err(GitHubTrackerError::Unsupported {
            operation: "link_dependency",
        })
    }

    async fn read_dependencies(
        &self,
        issue: IssueNumber,
        direction: Direction,
    ) -> Result<Vec<Dependency>, Self::Error> {
        let token = self.token().await?;
        Ok(self
            .clients
            .reads
            .read_dependencies(&token, issue, direction)
            .await?)
    }

    async fn read_sub_issues(&self, issue: IssueNumber) -> Result<Vec<SubIssue>, Self::Error> {
        let token = self.token().await?;
        Ok(self.clients.reads.read_sub_issues(&token, issue).await?)
    }
}

impl<T: InstallationTokens> Statuses for GitHubTracker<T> {
    async fn read_status(&self, issue: IssueNumber) -> Result<Option<String>, Self::Error> {
        let token = self.token().await?;
        Ok(self
            .clients
            .statuses
            .pass(&token)
            .read_status(issue)
            .await?)
    }

    async fn set_status(&self, issue: IssueNumber, status: String) -> Result<(), Self::Error> {
        let token = self.token().await?;
        Ok(self
            .clients
            .statuses
            .pass(&token)
            .set_status(issue, &status)
            .await?)
    }
}

impl<T: InstallationTokens> Comments for GitHubTracker<T> {
    /// Posts `body` as a keyed comment, whatever its mark, keyed by its [`comment_key`]; a body
    /// without one is [`CommentError::Unmarked`] before any request.
    async fn post_comment(&self, issue: IssueNumber, body: String) -> Result<Comment, Self::Error> {
        let body = self.landing.text(&body, Surface::CommentText);
        let key = comment_key(&body).ok_or(CommentError::Unmarked)?;
        let token = self.token().await?;
        Ok(self
            .clients
            .comments
            .post_keyed(&token, issue, &key, &body)
            .await?)
    }
}

impl<T: InstallationTokens> Assignments for GitHubTracker<T> {
    /// Assigns the logins of `who` that `issue` is not assigned to yet, as [`assign_missing`]
    /// does.
    async fn assign(
        &self,
        issue: IssueNumber,
        who: Vec<Login>,
        _reason: AssignmentReason,
    ) -> Result<(), Self::Error> {
        let token = self.token().await?;
        assign_missing(
            &self.clients.reads,
            &self.clients.writes,
            &token,
            issue,
            who,
        )
        .await
    }

    /// Removes the assignees the plane's own logins made, as [`release_own`] does.
    async fn release(&self, issue: IssueNumber) -> Result<(), Self::Error> {
        let token = self.token().await?;
        release_own(
            &self.clients.reads,
            &self.clients.writes,
            &token,
            issue,
            &self.own_logins,
            None,
        )
        .await
    }

    /// The assignees the plane's own logins made, as [`own_assignees`] reads them.
    async fn own_assignees(&self, issue: IssueNumber) -> Result<Vec<Login>, Self::Error> {
        let token = self.token().await?;
        own_assignees(&self.clients.reads, &token, issue, &self.own_logins).await
    }

    /// Removes those of the assignees the plane's own logins made that are in `who`, as
    /// [`release_own`] does.
    async fn release_named(&self, issue: IssueNumber, who: Vec<Login>) -> Result<(), Self::Error> {
        let token = self.token().await?;
        release_own(
            &self.clients.reads,
            &self.clients.writes,
            &token,
            issue,
            &self.own_logins,
            Some(&who),
        )
        .await
    }
}

/// Assigns the logins of `who` that `issue` is not assigned to yet, compared ASCII
/// case-insensitively, with `token`, and sends nothing when there are none. A login GitHub's
/// answer leaves out is [`GitHubTrackerError::AssigneesUnchanged`].
pub(crate) async fn assign_missing(
    reads: &GitHubReads,
    writes: &IssueWrites,
    token: &Token,
    issue: IssueNumber,
    who: Vec<Login>,
) -> Result<(), GitHubTrackerError> {
    let current = reads.read_assignees(token, issue.clone()).await?;
    let mut todo: Vec<Login> = Vec::new();
    for login in who {
        if !contains(&current, &login) && !contains(&todo, &login) {
            todo.push(login);
        }
    }
    if todo.is_empty() {
        return Ok(());
    }
    let answer = writes.add_assignees(token, issue, &todo).await?;
    let missing: Vec<Login> = todo
        .into_iter()
        .filter(|login| !contains(&answer, login))
        .collect();
    unchanged(missing)
}

/// The issue type `kinds` names for `kind`: [`GitHubTrackerError::KindLabels`] when kinds are
/// read from labels, and [`GitHubTrackerError::KindNotMapped`] when they name none.
pub(crate) fn issue_type_name(kinds: &Kinds, kind: IssueType) -> Result<&str, GitHubTrackerError> {
    if kinds.source() == KindSource::Labels {
        return Err(GitHubTrackerError::KindLabels);
    }
    kinds
        .name_of(kind)
        .ok_or(GitHubTrackerError::KindNotMapped { kind })
}

/// Sets `issue`'s GitHub type to the type named `name`, with `token`, and checks GitHub's
/// answer: one naming another type, or none, byte for byte, is
/// [`GitHubTrackerError::TypeNotSet`].
pub(crate) async fn write_issue_type(
    writes: &IssueWrites,
    token: &Token,
    issue: IssueNumber,
    name: &str,
) -> Result<(), GitHubTrackerError> {
    let found = writes.set_issue_type(token, issue, name).await?;
    if found.as_deref() == Some(name) {
        return Ok(());
    }
    Err(GitHubTrackerError::TypeNotSet {
        expected: name.to_owned(),
        found,
    })
}

/// The assignees [`releasable`] names from `issue`'s assignees and `assigned` events with `own`
/// as the plane's own logins, read with `token`.
pub(crate) async fn own_assignees(
    reads: &GitHubReads,
    token: &Token,
    issue: IssueNumber,
    own: &[Login],
) -> Result<Vec<Login>, GitHubTrackerError> {
    let current = reads.read_assignees(token, issue.clone()).await?;
    let events = reads.read_assigned_events(token, issue).await?;
    Ok(releasable(&current, &events, own))
}

/// Removes the assignees [`own_assignees`] names from `issue`, or, with `who`, only those of them
/// that are in it, compared ASCII case-insensitively, with `token`, and sends nothing when there
/// are none. A login GitHub's answer still shows is [`GitHubTrackerError::AssigneesUnchanged`].
pub(crate) async fn release_own(
    reads: &GitHubReads,
    writes: &IssueWrites,
    token: &Token,
    issue: IssueNumber,
    own: &[Login],
    who: Option<&[Login]>,
) -> Result<(), GitHubTrackerError> {
    let mut mine = own_assignees(reads, token, issue.clone(), own).await?;
    if let Some(who) = who {
        mine.retain(|login| contains(who, login));
    }
    if mine.is_empty() {
        return Ok(());
    }
    let answer = writes.remove_assignees(token, issue, &mine).await?;
    let left: Vec<Login> = mine
        .into_iter()
        .filter(|login| contains(&answer, login))
        .collect();
    unchanged(left)
}

impl<T: InstallationTokens> ArtifactReads for GitHubTracker<T> {
    async fn read_artifact(
        &self,
        issue: IssueNumber,
        number: u64,
    ) -> Result<Artifact, Self::Error> {
        let token = self.issue_read_token().await?;
        Ok(self
            .clients
            .reads
            .read_artifact(&token, issue, number)
            .await?)
    }
}

impl<T: InstallationTokens> Reactions for GitHubTracker<T> {
    async fn react_plus_one(&self, comment_id: u64) -> Result<(), Self::Error> {
        let token = self.token().await?;
        Ok(self
            .clients
            .writes
            .react_plus_one(&token, comment_id)
            .await?)
    }
}

impl<T: InstallationTokens> CommentEdits for GitHubTracker<T> {
    async fn edit_comment(&self, comment_id: u64, body: String) -> Result<Comment, Self::Error> {
        let body = self.landing.text(&body, Surface::CommentText);
        let token = self.token().await?;
        Ok(self
            .clients
            .writes
            .edit_comment(&token, comment_id, &body)
            .await?)
    }

    async fn update_artifact(
        &self,
        issue: IssueNumber,
        number: u64,
        body: String,
    ) -> Result<Artifact, Self::Error> {
        let body = self.landing.text(&body, Surface::Artefact);
        let token = self.token().await?;
        Ok(self
            .clients
            .writes
            .update_artifact(&token, issue, number, &body)
            .await?)
    }
}

impl<T: InstallationTokens> IssueBodies for GitHubTracker<T> {
    /// The body from one GET of the issue, without its comments.
    async fn read_issue_body(&self, issue: IssueNumber) -> Result<String, Self::Error> {
        let token = self.issue_read_token().await?;
        Ok(self
            .clients
            .reads
            .read_issue_alone(&token, issue)
            .await?
            .body)
    }

    /// Writes the body neutralised for [`Surface::IssueText`] with one PATCH that leaves the
    /// title as it is, and gives the body GitHub then holds. A failed PATCH is
    /// [`GitHubTrackerError::BodyWrite`], so a 404 reads as not found and a rate limit keeps
    /// GitHub's wait.
    async fn rewrite_issue_body(
        &self,
        issue: IssueNumber,
        body: String,
    ) -> Result<String, Self::Error> {
        let body = self.landing.text(&body, Surface::IssueText);
        let token = self.token().await?;
        Ok(self
            .clients
            .writes
            .update_issue_text(&token, issue, None, &body)
            .await
            .map_err(GitHubTrackerError::BodyWrite)?
            .body)
    }
}

impl<T: InstallationTokens> Collaborators for GitHubTracker<T> {
    async fn read_permission(&self, login: Login) -> Result<RepoRole, Self::Error> {
        let token = self.read_token().await?;
        Ok(self.clients.reads.read_permission(&token, &login).await?)
    }

    async fn read_parent(&self, issue: IssueNumber) -> Result<Option<ParentIssue>, Self::Error> {
        let token = self.token().await?;
        Ok(self.clients.reads.read_parent(&token, issue).await?)
    }
}

impl<T: InstallationTokens> Reviews for GitHubTracker<T> {
    async fn read_pull(&self, pr: PrNumber) -> Result<PullDetail, Self::Error> {
        let token = self.read_token().await?;
        Ok(self.clients.reads.read_pull(&token, pr).await?)
    }

    async fn read_reviews(&self, pr: PrNumber) -> Result<Vec<Review>, Self::Error> {
        let token = self.read_token().await?;
        Ok(self.clients.reads.read_reviews(&token, pr).await?)
    }

    async fn read_review_comments(&self, pr: PrNumber) -> Result<Vec<ReviewComment>, Self::Error> {
        let token = self.read_token().await?;
        Ok(self.clients.reads.read_review_comments(&token, pr).await?)
    }

    async fn read_review_threads(&self, pr: PrNumber) -> Result<Vec<ReviewThread>, Self::Error> {
        let token = self.read_token().await?;
        Ok(self.clients.reads.read_review_threads(&token, pr).await?)
    }

    async fn read_requested_reviewers(
        &self,
        pr: PrNumber,
    ) -> Result<RequestedReviewers, Self::Error> {
        let token = self.read_token().await?;
        Ok(self
            .clients
            .reads
            .read_requested_reviewers(&token, pr)
            .await?)
    }

    async fn read_check_runs(&self, sha: RevId) -> Result<Vec<CheckRun>, Self::Error> {
        let token = self.read_token().await?;
        Ok(self.clients.reads.read_check_runs(&token, &sha).await?)
    }

    async fn read_check_suites(&self, sha: RevId) -> Result<Vec<CheckSuite>, Self::Error> {
        let token = self.read_token().await?;
        Ok(self.clients.reads.read_check_suites(&token, &sha).await?)
    }

    async fn read_statuses(&self, sha: RevId) -> Result<CombinedStatus, Self::Error> {
        let token = self.read_token().await?;
        Ok(self.clients.reads.read_statuses(&token, &sha).await?)
    }
}

impl<T: InstallationTokens> CodeOwners for GitHubTracker<T> {
    async fn read_codeowners(&self, rev: RevId) -> Result<Option<CodeOwnersFile>, Self::Error> {
        let token = self.read_token().await?;
        Ok(self
            .clients
            .reads
            .repo_reads(&token)
            .codeowners(&rev)
            .await?)
    }

    async fn read_changed_files(&self, pr: PrNumber) -> Result<Vec<ChangedFile>, Self::Error> {
        let token = self.read_token().await?;
        Ok(self.clients.reads.read_changed_files(&token, pr).await?)
    }
}

impl<T: InstallationTokens> GitHubTracker<T> {
    /// The call's token for a repository read, its error classed as
    /// [`token_read_error`] classes it: a transient one is [`RepoReadError::Transport`], retried,
    /// and a permanent one [`RepoReadError::Inaccessible`].
    async fn repo_token(&self) -> Result<Token, RepoReadError> {
        self.tokens
            .token(&self.owner, &self.repo, &GitHubRepoReads::permissions())
            .await
            .map_err(|error| token_read_error(&error))
    }
}

/// The repository reads, each with a token minted for the call with
/// [`GitHubRepoReads::permissions`]. An invalid branch name, a revision that is not a full commit
/// id and a path the host cannot name are refused before a token is minted.
impl<T: InstallationTokens> RepoReads for GitHubTracker<T> {
    /// An invalid branch name is refused as [`RepoReadError::InvalidBranch`] before a token is
    /// minted.
    async fn branch_head(&self, branch: &BranchName) -> Result<RevId, RepoReadError> {
        if !BranchName::is_valid(&branch.0) {
            return Err(RepoReadError::InvalidBranch);
        }
        let token = self.repo_token().await?;
        self.clients
            .reads
            .repo_reads(&token)
            .branch_head(branch)
            .await
    }

    async fn default_branch(&self) -> Result<BranchName, RepoReadError> {
        let token = self.repo_token().await?;
        self.clients.reads.repo_reads(&token).default_branch().await
    }

    async fn read_file(
        &self,
        rev: &RevId,
        path: &RepoPath,
    ) -> Result<Option<Vec<u8>>, RepoReadError> {
        if !is_commit_id(&rev.0) {
            return Err(RepoReadError::InvalidRev);
        }
        if !is_readable_path(path) {
            return Err(RepoReadError::InvalidPath);
        }
        let token = self.repo_token().await?;
        self.clients
            .reads
            .repo_reads(&token)
            .read_file(rev, path)
            .await
    }
}

impl<T: InstallationTokens> CommentReads for GitHubTracker<T> {
    async fn read_comment(&self, id: u64) -> Result<Option<Comment>, Self::Error> {
        let token = self.issue_read_token().await?;
        Ok(self.clients.reads.read_issue_comment(&token, id).await?)
    }
}

impl<T: InstallationTokens> FieldHistory for GitHubTracker<T> {
    /// The label events of the field's pattern in labels mode, and the issue field's events in
    /// field mode, read with an issues-read token.
    async fn read_field_history(
        &self,
        issue: IssueNumber,
        field: &FieldRef,
    ) -> Result<Vec<FieldChange>, Self::Error> {
        let token = self.issue_read_token().await?;
        let reads = &self.clients.reads;
        Ok(match &field.source {
            FieldSource::Labels { label } => reads.read_label_history(&token, issue, label).await?,
            FieldSource::Field { name } => reads.read_field_history(&token, issue, name).await?,
        })
    }
}

impl<T: InstallationTokens> ThreadWrites for GitHubTracker<T> {
    async fn reply_and_resolve(&self, thread_id: String, body: String) -> Result<(), Self::Error> {
        let body = self.landing.text(&body, Surface::CommentText);
        let token = self
            .tokens
            .token(&self.owner, &self.repo, &Self::thread_permissions())
            .await?;
        Ok(self
            .clients
            .pulls
            .reply_and_resolve(&token, &thread_id, &body)
            .await?)
    }
}

impl<T: InstallationTokens> ReviewApprovals for GitHubTracker<T> {
    /// Submits [`ReviewEvent::Approve`] at `sha` as the comments client's login, with a token
    /// of [`ReviewWrites::permissions`] minted for this call only.
    async fn approve(&self, pr: PrNumber, sha: RevId, body: String) -> Result<Review, Self::Error> {
        let body = self.landing.text(&body, Surface::CommentText);
        let token = self
            .tokens
            .token(&self.owner, &self.repo, &ReviewWrites::permissions())
            .await?;
        Ok(self
            .clients
            .reviews
            .submit(
                &token,
                pr,
                &sha,
                ReviewEvent::Approve,
                &body,
                &[],
                self.clients.comments.bot(),
            )
            .await?)
    }
}

impl<T: InstallationTokens> ReviewRequests for GitHubTracker<T> {
    /// Requests review from `logins` with a token of [`ReviewWrites::permissions`] minted for
    /// this call only, and checks the answer with [`request_and_check`].
    async fn request_reviewers(&self, pr: PrNumber, logins: Vec<Login>) -> Result<(), Self::Error> {
        let token = self
            .tokens
            .token(&self.owner, &self.repo, &ReviewWrites::permissions())
            .await?;
        request_and_check(&self.clients.pulls, &token, pr, &logins).await
    }
}

impl<T: InstallationTokens> ReviewTimeline for GitHubTracker<T> {
    async fn read_review_timeline(
        &self,
        pr: PrNumber,
    ) -> Result<Vec<ReviewTimelineEvent>, Self::Error> {
        let token = self.read_token().await?;
        Ok(self.clients.reads.read_review_timeline(&token, pr).await?)
    }
}

/// Requests review of `pr` from `logins` with `token`, and checks that GitHub's answer names
/// every login sent, compared without regard to ASCII case; those it does not name are
/// [`GitHubTrackerError::ReviewersNotRequested`].
pub(crate) async fn request_and_check(
    pulls: &PullWrites,
    token: &Token,
    pr: PrNumber,
    logins: &[Login],
) -> Result<(), GitHubTrackerError> {
    let requested = pulls.request_reviewers(token, pr, logins).await?;
    let missing: Vec<Login> = logins
        .iter()
        .filter(|login| {
            !requested
                .iter()
                .any(|named| named.0.eq_ignore_ascii_case(&login.0))
        })
        .cloned()
        .collect();
    if missing.is_empty() {
        Ok(())
    } else {
        Err(GitHubTrackerError::ReviewersNotRequested { logins: missing })
    }
}

/// The tracker as its own merge token source, for the keeper's evaluation: a token minted for
/// each merge call, as [`TrackerToken`] mints it.
impl<T: InstallationTokens> MergeTokens<GitHubTracker<T>> for GitHubTracker<T> {
    async fn merge_token(&self) -> Result<Token, GitHubTrackerError> {
        MergeTokens::<Self>::merge_token(&TrackerToken(self)).await
    }
}

impl<T: InstallationTokens> Merges for GitHubTracker<T> {
    type MergeToken = Token;

    /// Neutralises through the tracker's [`LandingRefs`], as every other text it writes.
    fn neutralise(&self, text: &str, surface: Surface) -> Neutralised {
        self.landing.neutralised(text, surface)
    }

    /// Reads with a read-only token, [`GitHubTracker::read_permissions`]. A pull request with
    /// more than [`MAX_PR_COMMITS`](mintswarm_github::MAX_PR_COMMITS) commits, which GitHub
    /// does not list in full, is [`GitHubTrackerError::CommitsTruncated`].
    async fn read_pull_commits(&self, pr: PrNumber) -> Result<Vec<PrCommit>, Self::Error> {
        let token = self.read_token().await?;
        let read = self
            .clients
            .reads
            .read_pull_commits(&token, pr.clone())
            .await?;
        if read.truncated {
            return Err(GitHubTrackerError::CommitsTruncated {
                pr,
                total: read.total,
            });
        }
        Ok(read.commits)
    }

    /// Merges with `token`, never asking the tracker's [`InstallationTokens`]. GitHub's 409 is
    /// [`MergeOutcome::HeadMoved`] and its 405 [`MergeOutcome::NotMergeable`]; every other
    /// failure is [`GitHubTrackerError::Merge`].
    async fn merge(
        &self,
        token: &Token,
        pr: PrNumber,
        sha: RevId,
        title: Neutralised,
        message: Neutralised,
    ) -> Result<MergeOutcome, Self::Error> {
        match self
            .clients
            .merges
            .merge(token, pr, &sha, &title, &message)
            .await
        {
            Ok(merged) => Ok(MergeOutcome::Merged(merged)),
            Err(MergeError::HeadMoved { .. }) => Ok(MergeOutcome::HeadMoved),
            Err(MergeError::NotMergeable { .. }) => Ok(MergeOutcome::NotMergeable),
            Err(error) => Err(GitHubTrackerError::Merge(error)),
        }
    }

    fn may_have_landed(error: &GitHubTrackerError) -> bool {
        matches!(error, GitHubTrackerError::Merge(error) if error.may_have_landed())
    }
}

impl<T: InstallationTokens> PullConversations for GitHubTracker<T> {
    /// Reads the pull request's issue and comments through the issues API, with a token of
    /// [`GitHubTracker::pull_conversation_permissions`].
    async fn read_pull_conversation(&self, pr: PrNumber) -> Result<IssueRead, Self::Error> {
        let token = self
            .tokens
            .token(
                &self.owner,
                &self.repo,
                &Self::pull_conversation_permissions(),
            )
            .await?;
        Ok(self
            .clients
            .reads
            .read_issue(&token, IssueNumber(pr.0), None)
            .await?)
    }
}

impl<T: InstallationTokens> CheckRunPosts for GitHubTracker<T> {
    /// Sets the run with [`CheckRunWrites::set`] on `sha` itself, with a token of
    /// [`CheckRunWrites::permissions`] for the tracker's repository minted for this call only.
    /// The commit is not checked against any pull request, so a fork's head takes it as any
    /// other.
    async fn post_check_run(
        &self,
        sha: RevId,
        name: &str,
        state: CheckRunState,
        content: &CheckRunContent,
    ) -> Result<(), Self::Error> {
        let token = self
            .tokens
            .token(&self.owner, &self.repo, &CheckRunWrites::permissions())
            .await?;
        self.clients
            .checks
            .set(&token, name, &sha, state, content)
            .await?;
        Ok(())
    }

    /// With a token as [`post_check_run`](CheckRunPosts::post_check_run)'s, minted for this call
    /// only.
    async fn replace_check_run(
        &self,
        sha: RevId,
        name: &str,
        expected: (CheckRunState, &CheckRunContent),
        state: CheckRunState,
        content: &CheckRunContent,
    ) -> Result<bool, Self::Error> {
        let token = self
            .tokens
            .token(&self.owner, &self.repo, &CheckRunWrites::permissions())
            .await?;
        let write = self
            .clients
            .checks
            .replace(&token, name, &sha, expected, state, content)
            .await?;
        Ok(write.outcome != CheckRunOutcome::Left)
    }

    /// A write GitHub refused (403), did not find (404) or could not process (422); every other
    /// failure, a token that could not be minted among them, may clear.
    fn refused_for_good(error: &GitHubTrackerError) -> bool {
        matches!(
            error,
            GitHubTrackerError::CheckRun(CheckRunError::Write(
                PullWriteError::Refused { .. }
                    | PullWriteError::NotFound { .. }
                    | PullWriteError::Unprocessable { .. }
            ))
        )
    }

    /// The wait of a call whose last failure is a rate limit, its lookup's or its write's.
    fn rate_limit_wait(error: &GitHubTrackerError) -> Option<Duration> {
        match error {
            GitHubTrackerError::CheckRun(CheckRunError::Write(PullWriteError::Exhausted(
                Exhausted {
                    last: Failure::RateLimited { wait },
                    ..
                },
            ))) => *wait,
            _ => None,
        }
    }
}

impl<T: InstallationTokens> Fields for GitHubTracker<T> {
    async fn read_field(
        &self,
        issue: IssueNumber,
        field: &FieldRef,
    ) -> Result<FieldRead, FieldError> {
        let token = self.field_token().await?;
        let pass = self.clients.fields.pass(&token);
        let FieldSource::Field { name } = &field.source else {
            return pass.read_field(issue, field, None).await;
        };
        let id = self.field_id(&pass, &issue, name).await?;
        pass.read_field(issue, field, Some(id))
            .await
            .inspect_err(|error| self.forget_on(name, id, error))
    }

    async fn set_field(
        &self,
        issue: IssueNumber,
        field: &FieldRef,
        option: Option<&str>,
    ) -> Result<(), FieldError> {
        let token = self.field_token().await?;
        let pass = self.clients.fields.pass(&token);
        let FieldSource::Field { name } = &field.source else {
            return pass.set_field(issue, field, None, option).await;
        };
        let id = self.field_id(&pass, &issue, name).await?;
        pass.set_field(issue, field, Some(id), option)
            .await
            .inspect_err(|error| self.forget_on(name, id, error))
    }
}

/// Whether `logins` holds `login`, compared ASCII case-insensitively, as GitHub treats logins.
fn contains(logins: &[Login], login: &Login) -> bool {
    logins
        .iter()
        .any(|candidate| candidate.0.eq_ignore_ascii_case(&login.0))
}

/// Success when GitHub changed every login, else the logins it left unchanged.
fn unchanged(logins: Vec<Login>) -> Result<(), GitHubTrackerError> {
    if logins.is_empty() {
        Ok(())
    } else {
        Err(GitHubTrackerError::AssigneesUnchanged { logins })
    }
}

/// The key a comment is posted under: the `<!-- mintswarm: answer <id> -->` line of a decision
/// record or an answer, as [`answer_of`] reads it, and otherwise its [`note_key`].
pub(crate) fn comment_key(body: &str) -> Option<String> {
    match answer_of(body) {
        Some(id) => Some(Marker::Answer(id).lines().trim_end().to_owned()),
        None => note_key(body).map(str::to_owned),
    }
}

/// The key of a note: its first line, split at LF and trimmed, that is a mintswarm marker
/// (`<!-- mintswarm: … -->`) other than [`NOTE_MARKER`] and [`STEER_MARKER`].
pub(crate) fn note_key(body: &str) -> Option<&str> {
    body.split('\n').map(str::trim).find(|line| {
        line.starts_with("<!-- mintswarm:")
            && line.ends_with("-->")
            && *line != NOTE_MARKER
            && *line != STEER_MARKER
    })
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use mintswarm_domain::hosting::RepoReadError;
    use mintswarm_domain::retry::{Exhausted, Failure};
    use mintswarm_github::{CommentError, ReadError, StatusError, TokenError, WriteError};
    use mintswarm_rules::render::decision::refusal;
    use mintswarm_rules::render::message::{Messages, Reason};

    use mintswarm_domain::tracker::{IssueType, Kinds};

    use super::{
        GitHubTrackerError, NOTE_MARKER, STEER_MARKER, comment_key, issue_type_name, note_key,
    };
    use crate::tracker::{ReadFailure, ReadFailureKind};

    #[test]
    fn a_kind_names_its_issue_type_and_labels_mode_is_refused() {
        let names = || [(IssueType::Plan, "Epic".to_owned())];
        let types = Kinds::issue_types(names());
        assert_eq!(issue_type_name(&types, IssueType::Plan).ok(), Some("Epic"));
        assert!(matches!(
            issue_type_name(&types, IssueType::Design),
            Err(GitHubTrackerError::KindNotMapped {
                kind: IssueType::Design
            })
        ));
        assert!(matches!(
            issue_type_name(&Kinds::labels(names()), IssueType::Plan),
            Err(GitHubTrackerError::KindLabels)
        ));
    }

    fn exhausted(last: Failure) -> GitHubTrackerError {
        GitHubTrackerError::Read(ReadError::Exhausted(Exhausted {
            endpoint: "GET /repos/o/r/issues/1".to_owned(),
            attempts: 3,
            last,
        }))
    }

    #[test]
    fn a_missing_issue_reads_as_not_found() {
        let error = GitHubTrackerError::Read(ReadError::NotFound {
            endpoint: "GET /repos/o/r/issues/1".to_owned(),
        });
        assert_eq!(error.read_failure(), ReadFailureKind::NotFound);
    }

    #[test]
    fn a_read_exhausted_on_a_rate_limit_carries_its_wait() {
        let wait = Some(Duration::from_secs(120));
        assert_eq!(
            exhausted(Failure::RateLimited { wait }).read_failure(),
            ReadFailureKind::RateLimited { retry_after: wait }
        );
        assert_eq!(
            exhausted(Failure::RateLimited { wait: None }).read_failure(),
            ReadFailureKind::RateLimited { retry_after: None }
        );
    }

    #[test]
    fn any_other_failure_is_other() {
        assert_eq!(
            exhausted(Failure::Timeout).read_failure(),
            ReadFailureKind::Other
        );
        let status = GitHubTrackerError::Read(ReadError::Status {
            endpoint: "GET /repos/o/r/issues/1".to_owned(),
            status: 403,
        });
        assert_eq!(status.read_failure(), ReadFailureKind::Other);
        let unsupported = GitHubTrackerError::Unsupported {
            operation: "read_issue",
        };
        assert_eq!(unsupported.read_failure(), ReadFailureKind::Other);
    }

    #[test]
    fn only_a_failure_that_is_no_refusal_may_clear() {
        let endpoint = || "PATCH /repos/o/r/issues/comments/1".to_owned();
        let gave_up = |last| Exhausted {
            endpoint: endpoint(),
            attempts: 3,
            last,
        };
        let types = |types: &[&str]| types.iter().map(|kind| (*kind).to_owned()).collect();
        let read_errors = |kinds: &[&str]| ReadError::GraphQl {
            endpoint: "POST /graphql".to_owned(),
            types: types(kinds),
        };
        let status_errors = |kinds: &[&str]| StatusError::GraphQl {
            endpoint: "POST /graphql".to_owned(),
            types: types(kinds),
        };
        let passing: [GitHubTrackerError; 12] = [
            read_errors(&[""]).into(),
            read_errors(&["INTERNAL"]).into(),
            status_errors(&[""]).into(),
            status_errors(&["NOT_FOUND", ""]).into(),
            exhausted(Failure::RateLimited { wait: None }),
            ReadError::Transport("down".to_owned()).into(),
            WriteError::Exhausted(gave_up(Failure::Status(502))).into(),
            CommentError::Exhausted(gave_up(Failure::Reset)).into(),
            StatusError::Exhausted(gave_up(Failure::Timeout)).into(),
            TokenError::Exhausted(gave_up(Failure::Connect)).into(),
            RepoReadError::Transport("down".to_owned()).into(),
            RepoReadError::RateLimited { retry_after: None }.into(),
        ];
        for error in passing {
            assert!(error.may_clear(), "{error:?}");
        }
        let name = || "issues".to_owned();
        let lasting: [GitHubTrackerError; 20] = [
            read_errors(&["NOT_FOUND"]).into(),
            read_errors(&["INSUFFICIENT_SCOPES"]).into(),
            status_errors(&["FORBIDDEN"]).into(),
            status_errors(&["UNPROCESSABLE", "NOT_FOUND"]).into(),
            ReadError::NotFound {
                endpoint: endpoint(),
            }
            .into(),
            ReadError::Status {
                endpoint: endpoint(),
                status: 403,
            }
            .into(),
            WriteError::NotFound {
                endpoint: endpoint(),
            }
            .into(),
            WriteError::Refused {
                endpoint: endpoint(),
            }
            .into(),
            WriteError::Status {
                endpoint: endpoint(),
                status: 422,
            }
            .into(),
            WriteError::DuplicateName {
                endpoint: endpoint(),
            }
            .into(),
            WriteError::Exhausted(gave_up(Failure::Request)).into(),
            CommentError::NotFound {
                endpoint: endpoint(),
            }
            .into(),
            CommentError::Status {
                endpoint: endpoint(),
                status: 403,
            }
            .into(),
            StatusError::UnknownStatus { name: name() }.into(),
            TokenError::OutsideLimit { name: name() }.into(),
            TokenError::SourceRead {
                repository: "up/widgets".to_owned(),
                name: name(),
            }
            .into(),
            TokenError::ReadOnly {
                name: name(),
                reason: "no records",
            }
            .into(),
            RepoReadError::Inaccessible.into(),
            GitHubTrackerError::AssigneesUnchanged { logins: Vec::new() },
            GitHubTrackerError::Unsupported {
                operation: "read_issue",
            },
        ];
        for error in lasting {
            assert!(!error.may_clear(), "{error:?}");
        }
    }

    #[test]
    fn a_record_or_an_answer_is_keyed_by_its_answer_line() {
        let record = format!(
            "<!-- mintswarm: plan approved -->\n{STEER_MARKER}\n<!-- mintswarm: answer 42 -->\n"
        );
        assert_eq!(
            comment_key(&record).as_deref(),
            Some("<!-- mintswarm: answer 42 -->")
        );
        assert_eq!(
            comment_key(
                &refusal(&Messages::builtin(), 43, &Reason::new("NoPackage"))
                    .expect("the default renders")
                    .text
            )
            .as_deref(),
            Some("<!-- mintswarm: answer 43 -->")
        );
    }

    #[test]
    fn a_note_is_keyed_by_its_note_key() {
        let body = format!("{NOTE_MARKER}\n<!-- mintswarm: plan 12 -->\nText.");
        assert_eq!(
            comment_key(&body).as_deref(),
            Some("<!-- mintswarm: plan 12 -->")
        );
        assert_eq!(comment_key(&format!("{NOTE_MARKER}\nText.")), None);
    }

    #[test]
    fn the_key_is_the_first_marker_that_is_not_a_kind_marker() {
        let body = format!("{NOTE_MARKER}\n<!-- mintswarm: plan 12 -->\n<!-- mintswarm: x -->\n");
        assert_eq!(note_key(&body), Some("<!-- mintswarm: plan 12 -->"));
    }

    #[test]
    fn a_body_with_the_note_marker_only_has_no_key() {
        assert_eq!(note_key(&format!("{NOTE_MARKER}\nSome text.")), None);
    }

    #[test]
    fn a_body_with_the_steer_marker_only_has_no_key() {
        assert_eq!(note_key(&format!("{STEER_MARKER}\nSome text.")), None);
    }

    #[test]
    fn a_key_line_is_trimmed() {
        let body = format!("{NOTE_MARKER}\r\n   <!-- mintswarm: state -->  \r\nText.");
        assert_eq!(note_key(&body), Some("<!-- mintswarm: state -->"));
    }
}
