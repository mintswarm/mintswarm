//! The keeper's land operation, design §8: it lands one factory pull request at the head the
//! maintainer approved, or a glossary PR on the source it cites, by squash-merging it as the
//! keeper once every guard holds, and re-reading every fact just before the merge.
//!
//! [`land`] reads the facts through the tracker and decides with the shared guards of
//! [`checks`](super::checks), in this order:
//!
//! 1. The pull request is read, again up to [`MERGEABLE_RETRIES`] times while GitHub has not
//!    worked out whether an open one is mergeable, [`Request::retry_delay`] apart.
//! 2. Outside glossary mode, a `mintswarm/*` head that is not `mintswarm/<issue>-…` refuses
//!    [`Reason::ForeignIssue`] at once, before any other read.
//! 3. The pull request guard, shared with [`evaluate`](super::checks::evaluate), with `mintswarm-glossary/*` heads in glossary
//!    mode, and the approved head: a head other than [`Request::sha`] refuses
//!    [`Reason::HeadNotApproved`].
//! 4. Only when those pass, outside glossary mode, the answered bot threads are resolved
//!    ([`resolve_answered`]); a dry run writes nothing and counts them as resolved. After a
//!    write, the pull request is read again as in step 1, and that read is the one checked and
//!    compared before the merge, so a `blocked` turning `clean` refuses nothing. Resolutions
//!    stay when a later guard refuses.
//! 5. The check runs and suites, the statuses and the threads, as
//!    [`evaluate`](super::checks::evaluate) checks them, skipping the keeper Apps' suites and
//!    their runs outside the `required_checks` of [`Request::merge`]; and the approval steer
//!    ([`steers`]) or, in glossary mode, the glossary conditions ([`glossary`]) and no steer.
//! 6. A dry run stops here. Otherwise every fact is read again, and the pull request's state,
//!    draft flag, title, base, head ref, head sha, head repository, labels (sorted),
//!    `mergeable` and `mergeable_state` must not have changed ([`Reason::ChangedDuringChecks`]),
//!    and every guard must still hold, since GitHub does not re-check a bypass actor's merge.
//! 7. The merge, in this order: the keeper's merge token is minted; outside glossary mode, on a
//!    pipeline pull request ([`is_pipeline_pull`] with [`Request::bee`]), `mintswarm/landing` is
//!    set to `success` on the head as the keeper ([`landing_success`]), unless the keeper's own
//!    run among the check runs step 6 read is already `success`, with one retry, and a post that
//!    still fails refuses [`Reason::LandingCheckNotPosted`] with no merge asked for; then the
//!    squash merge, pinned to the sha and titled `TITLE (#PR)`. A head that moved refuses
//!    [`Reason::HeadNotApproved`], and a merge GitHub refuses [`Reason::NotMergeable`]; neither
//!    merged anything. After a post, a merge that lands nothing, those two or an error, sets the
//!    check back to its earlier state, or `action_required` when the head had no keeper run; a
//!    refusal whose restore failed says so in its detail. A failure that may have landed is
//!    answered by reading the pull request back. A merge counts only when the pull request then
//!    reads merged; a read-back that fails or does not show it merged is read again up to
//!    [`READ_BACK_RETRIES`] times, [`Request::retry_delay`] apart.
//! 8. The head branch is read through the repository reads, with the tracker's read-only
//!    repository token, and the merged outcome says what was found ([`HeadBranch`]). A branch still there is read again up to [`HEAD_BRANCH_RETRIES`] times,
//!    [`Request::retry_delay`] apart, while GitHub deletes it after the merge, and is then
//!    [`HeadBranch::Kept`]. A head read that finds nothing counts as deleted only when the pull
//!    request's base branch then reads and the head still does not: a missing branch and a read
//!    the credential cannot make answer alike, so a refused read is never taken for a deletion.
//!    This holds because the confirming head read uses the credential the base read just
//!    succeeded with: the GitHub tracker's repository-read token, which its `TokenClient` caches
//!    once minted and never caches when refused. A tracker whose reads each mint afresh would
//!    lose it. `crates/server/tests/land.rs` pins it:
//!    `a_head_branch_gone_after_the_merge_prints_deleted` checks one mint for the three reads,
//!    and `a_refused_first_mint_then_a_granted_one_reads_the_head_with_the_granted_token` the
//!    refused-then-granted order.
//!    Any other failed read is [`HeadBranch::Unknown`]. The merge stands whatever is found.
//!
//! [`check`] runs steps 1 to 5 as a dry run does, writing nothing, with the judged steer guard in
//! place of the approval steer guard: every steer on the PR, and every one on the issue since the
//! plan's approval, must be one the landing judge read as it stands, and none may withdraw the
//! work ([`steers`]). The keeper's judged approval ([`judged`](super::judged)) runs it before its
//! first write, since the approval steer is the one it then posts. It then lands through
//! `land_judged`, which makes both steer guards in steps 5 and 6, so a steer that arrives or is
//! edited between the first check and the merge still stops it.
//!
//! [`keeper_tracker`] builds the GitHub tracker the operation runs on as the keeper, checking the
//! keeper's App config before anything is minted. [`keeper_issue_tracker`] builds the same
//! tracker without the bee's login, for the keeper's issue operations.

use std::ffi::OsString;
use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use mintswarm_config::ActionTrust;
use mintswarm_domain::hosting::{RepoReadError, RepoReads};
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::source_ref::Surface;
use mintswarm_domain::squash::commit_list;
use mintswarm_domain::tracker::{
    ArtifactReads, ChangedFile, CheckRun, CodeOwners, Collaborators, CommentReads, Issues, Login,
    MergeOutcome, Merges, PullDetail, Reviews, ThreadWrites, TrackerBase,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{
    AppConfig, BEE_CONFIG_VAR, CheckRunWrites, ClientError, Clock, CommentClient, ConfigError,
    ContentLimiter, FieldClient, GitHubReads, IssueWrites, KeyStoreEnv, KeyStoreError, Kinds,
    MergeClient, PullWrites, ReviewWrites, StatusClient, Token, TokenClient, valid_slug,
};

use super::checks::glossary::{self, GLOSSARY_BRANCH_PREFIX, SourceKind};
use super::checks::steers::{self, JudgedSteers, SteerFacts};
use super::checks::{
    BRANCH_PREFIX, Reason, Reasons, Refusal, check_pull, check_runs, check_statuses, check_threads,
};
use super::landing_success::{self, Before, LandingCheck, OnWait, SuccessPost};
use super::pipeline_pull::is_pipeline_pull;
use super::threads::{Answered, Resolution, resolve_answered};
use crate::mint::{MintError, MintSource, keeper_token_client};
use crate::tracker::github::{
    GitHubClients, GitHubTracker, GitHubTrackerError, InstallationTokens,
};
use crate::tracker::handles;
use crate::tracker::sources::{RecordSources, SourcesError, TokenParents, resolve};
use crate::tracker::{CheckRunPosts, PullConversations};
use crate::watch::bee_configs;

/// How many times a pull request whose mergeability GitHub has not worked out is read again.
pub const MERGEABLE_RETRIES: usize = 5;

/// How many times a head branch still there after a fresh merge is read again, while GitHub
/// deletes it.
pub const HEAD_BRANCH_RETRIES: usize = 5;

/// How many times the read-back after a merge is read again while it fails or does not yet show
/// the pull request merged, as GitHub may lag behind its own merge.
pub const READ_BACK_RETRIES: usize = 3;

/// What the head branch's read after a merge found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HeadBranch {
    /// The branch is gone from the remote: its read found nothing, after a read of the base
    /// branch succeeded.
    Deleted,
    /// The branch is still there, at this commit.
    Kept(RevId),
    /// The branch could not be read, for this reason.
    Unknown(RepoReadError),
}

impl HeadBranch {
    /// The fact's name: `deleted`, `kept` or `unknown`.
    pub fn name(&self) -> &'static str {
        match self {
            HeadBranch::Deleted => "deleted",
            HeadBranch::Kept(_) => "kept",
            HeadBranch::Unknown(_) => "unknown",
        }
    }
}

/// A merged pull request, as it reads back, and what became of its head branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Landed {
    /// The pull request, as it reads back.
    pub pull: PullDetail,
    /// What the head branch's read found.
    pub head_branch: HeadBranch,
}

/// What is landed: a factory pull request for an issue, or a glossary PR.
#[derive(Clone, Debug)]
pub enum Mode<'a> {
    /// A factory pull request for `issue`, landing on an approval steer.
    Issue {
        /// The issue the pull request is for.
        issue: IssueNumber,
        /// The issue's address artefacts, by number.
        address: &'a [u64],
        /// The issue's review artefacts, by number.
        review: &'a [u64],
    },
    /// A glossary PR, landing on the source it cites.
    Glossary {
        /// Whether the source may be a comment on an issue: false when the repository is a
        /// source tracker's locator, whose issues are never an approval.
        issue_sources: bool,
    },
}

/// What [`land`] is asked to do.
#[derive(Clone, Debug)]
pub struct Request<'a> {
    /// The repository, as `owner/name`.
    pub repo: &'a str,
    /// The work branch the pull request must target.
    pub base: &'a BranchName,
    /// The repository's required CI check names, which guard 5 requires from `github-actions`.
    pub required_ci: &'a [String],
    /// The pull request.
    pub pr: PrNumber,
    /// The head the maintainer approved.
    pub sha: &'a RevId,
    /// What is landed.
    pub mode: Mode<'a>,
    /// The keeper's bot login.
    pub keeper: &'a Login,
    /// The bee's bot login.
    pub bee: &'a Login,
    /// The `merge` row of `tracker.actions`, read at the base: guard 5 skips the suites of its
    /// `apps`, the keeper Apps, and their runs outside its `required_checks`.
    pub merge: &'a ActionTrust,
    /// Whether to check everything and write nothing.
    pub dry_run: bool,
    /// The wait between reads of a pull request whose mergeability is not known yet.
    pub retry_delay: Duration,
    /// What is told of each wait before `mintswarm/landing` is set back.
    pub on_wait: OnWait<'a>,
}

/// How a landing ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// A guard refused; nothing was merged.
    Refused(Vec<Refusal>),
    /// A dry run passed every guard; nothing was merged.
    Passed,
    /// The pull request was merged, as it reads back, with what became of its head branch.
    Merged(Box<Landed>),
}

/// What [`land`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// How it ended.
    pub outcome: Outcome,
    /// The threads it resolved, or a dry run would have.
    pub resolved: Vec<Answered>,
    /// One line per artefact the thread resolution skipped.
    pub skipped: Vec<String>,
}

/// Why [`land`] could not finish.
#[derive(Debug, thiserror::Error)]
pub enum LandError<E: std::error::Error + 'static> {
    /// A tracker read or write failed.
    #[error(transparent)]
    Tracker(E),
    /// The merge failed in a way that is no refusal and did not land; nothing was merged.
    #[error("the merge failed; nothing was merged: {0}")]
    Merge(#[source] E),
    /// The merge answered, or may have landed, but the pull request does not read merged.
    #[error("the merge call answered, but #{pr} is not merged")]
    NotMerged {
        /// The pull request.
        pr: u64,
    },
}

/// Where the merge's token comes from.
pub trait MergeTokens<T: Merges>: Send + Sync {
    /// A token to merge with. A source that knows the merge would end unsent, as during a rate
    /// limit's pause, fails instead: the token is asked for before anything is written for the
    /// merge, so its failure is the last moment to stop without a trace.
    fn merge_token(&self) -> impl Future<Output = Result<T::MergeToken, T::Error>> + Send;
}

/// A merge token the caller already holds.
#[derive(Clone, Debug)]
pub struct HeldToken(pub Token);

impl<T: Merges<MergeToken = Token>> MergeTokens<T> for HeldToken {
    async fn merge_token(&self) -> Result<Token, T::Error> {
        Ok(self.0.clone())
    }
}

/// The merge token of `tracker`, minted when the merge is made, and refused while the merge
/// client's pause after a rate limit runs ([`GitHubTracker::merge_token`]).
#[derive(Debug)]
pub struct TrackerToken<'a, I: InstallationTokens>(pub &'a GitHubTracker<I>);

impl<I: InstallationTokens> MergeTokens<GitHubTracker<I>> for TrackerToken<'_, I> {
    async fn merge_token(&self) -> Result<Token, GitHubTrackerError> {
        self.0.merge_token().await
    }
}

/// The capabilities [`land`] reads and writes through.
pub trait LandTracker:
    Issues
    + Reviews
    + CommentReads
    + ThreadWrites
    + Collaborators
    + CodeOwners
    + ArtifactReads
    + Merges
    + RepoReads
    + PullConversations
    + TrackerBase
{
}

impl<T> LandTracker for T where
    T: Issues
        + Reviews
        + CommentReads
        + ThreadWrites
        + Collaborators
        + CodeOwners
        + ArtifactReads
        + Merges
        + RepoReads
        + PullConversations
        + TrackerBase
{
}

/// The fields of a pull request that must not change between the checks and the merge.
pub(super) fn snapshot(pull: &PullDetail) -> Vec<(&'static str, String)> {
    let mut labels = pull.labels.clone();
    labels.sort();
    vec![
        ("state", pull.state.clone()),
        ("draft", pull.draft.to_string()),
        ("title", pull.title.clone()),
        ("base", pull.base.0.clone()),
        ("head_ref", pull.branch.0.clone()),
        ("head_sha", pull.head.0.clone()),
        (
            "head_repo",
            pull.head_repo.clone().unwrap_or_else(|| "none".to_owned()),
        ),
        ("labels", format!("{labels:?}")),
        ("mergeable", format!("{:?}", pull.mergeable)),
        ("mergeable_state", format!("{:?}", pull.mergeable_state)),
    ]
}

/// The issue a body closes: a line that, trimmed, is exactly `Closes #<issue>`.
pub fn closes(body: &str, issue: &IssueNumber) -> bool {
    let line = format!("Closes #{}", issue.0);
    body.lines().any(|candidate| candidate.trim() == line)
}

/// The pull request, read again while GitHub has not worked out whether an open one is
/// mergeable, up to [`MERGEABLE_RETRIES`] times, `delay` apart.
pub(super) async fn settled<T: Reviews>(
    tracker: &T,
    pr: &PrNumber,
    delay: Duration,
) -> Result<PullDetail, T::Error> {
    let first = tracker.read_pull(pr.clone()).await?;
    settled_from(tracker, first, pr, delay).await
}

/// The pull request from its read `first`, read again only while GitHub has not worked out
/// whether an open one is mergeable, up to [`MERGEABLE_RETRIES`] times, `delay` apart; `first`
/// itself when its mergeability is known or it is not open.
pub(super) async fn settled_from<T: Reviews>(
    tracker: &T,
    first: PullDetail,
    pr: &PrNumber,
    delay: Duration,
) -> Result<PullDetail, T::Error> {
    let mut pull = first;
    for _ in 0..MERGEABLE_RETRIES {
        if pull.mergeable.is_some() || pull.state != "open" {
            break;
        }
        tokio::time::sleep(delay).await;
        pull = tracker.read_pull(pr.clone()).await?;
    }
    Ok(pull)
}

/// The pull request guard and the approved head.
fn check_head(request: &Request<'_>, pull: &PullDetail, reasons: &mut Reasons) {
    let prefix = match request.mode {
        Mode::Issue { .. } => BRANCH_PREFIX,
        Mode::Glossary { .. } => GLOSSARY_BRANCH_PREFIX,
    };
    check_pull(request.repo, request.base, pull, prefix, reasons);
    if &pull.head != request.sha {
        reasons.refuse(
            Reason::HeadNotApproved,
            format!(
                "the head is {}, not the approved {}: it moved since the approval",
                pull.head.0, request.sha.0
            ),
        );
    }
}

/// Which steer guard runs.
#[derive(Clone, Copy, Debug)]
enum Steer<'a> {
    /// The approval steer guard, as every landing needs.
    Check,
    /// For [`check`] alone, before the keeper approves in the maintainer's place: the live steers
    /// are those the landing judge read.
    Judged(&'a JudgedSteers<'a>),
    /// Once the keeper approved in the maintainer's place: both guards.
    Approved(&'a JudgedSteers<'a>),
}

impl<'a> Steer<'a> {
    /// Whether the approval steer guard runs.
    fn needs_approval(self) -> bool {
        matches!(self, Steer::Check | Steer::Approved(_))
    }

    /// The steers the landing judge read, when the landing is a judged one.
    fn judged(self) -> Option<&'a JudgedSteers<'a>> {
        match self {
            Steer::Check => None,
            Steer::Judged(judged) | Steer::Approved(judged) => Some(judged),
        }
    }
}

/// Guard 5 onwards: the checks, statuses and threads at the approved head, and the steer guards
/// `steer` names, or the glossary conditions. `resolved` names threads a dry run
/// counts as resolved. The check runs it read are returned.
async fn check_rest<T: LandTracker>(
    tracker: &T,
    request: &Request<'_>,
    pull: &PullDetail,
    resolved: &[Answered],
    steer: Steer<'_>,
    reasons: &mut Reasons,
) -> Result<Vec<CheckRun>, T::Error> {
    let glossary = matches!(request.mode, Mode::Glossary { .. });
    let runs = tracker.read_check_runs(request.sha.clone()).await?;
    let suites = tracker.read_check_suites(request.sha.clone()).await?;
    check_runs(
        &runs,
        &suites,
        request.merge,
        request.required_ci,
        glossary,
        reasons,
    );
    check_statuses(&tracker.read_statuses(request.sha.clone()).await?, reasons);
    let mut threads = tracker.read_review_threads(request.pr.clone()).await?;
    for thread in &mut threads {
        if resolved.iter().any(|answer| answer.thread == thread.id) {
            thread.resolved = true;
        }
    }
    check_threads(&threads, reasons);
    let comments = tracker
        .read_pull_conversation(request.pr.clone())
        .await?
        .comments;
    let inline = tracker.read_review_comments(request.pr.clone()).await?;
    let reviews = tracker.read_reviews(request.pr.clone()).await?;
    let facts = SteerFacts {
        comments: &comments,
        inline: &inline,
        reviews: &reviews,
    };
    if glossary {
        let files: Vec<ChangedFile> = tracker.read_changed_files(request.pr.clone()).await?;
        check_glossary(tracker, request, pull, &files, reasons).await?;
        steers::check_no_steer(&facts, request.keeper, reasons);
        return Ok(runs);
    }
    if steer.needs_approval() {
        steers::check_approval(&facts, request.sha, request.keeper, reasons);
    }
    if let (Some(judged), Mode::Issue { issue, .. }) = (steer.judged(), &request.mode) {
        let on_issue = tracker.read_issue(issue.clone(), None).await?.comments;
        steers::check_judged(
            &facts,
            &on_issue,
            judged,
            request.sha,
            request.keeper,
            reasons,
        );
    }
    Ok(runs)
}

/// The glossary workflow's conditions: the opener, files and marker, and the cited source.
async fn check_glossary<T: LandTracker>(
    tracker: &T,
    request: &Request<'_>,
    pull: &PullDetail,
    files: &[ChangedFile],
    reasons: &mut Reasons,
) -> Result<(), T::Error> {
    glossary::check_opening(pull, request.bee, files, reasons);
    let issue_sources = match request.mode {
        Mode::Glossary { issue_sources } => issue_sources,
        Mode::Issue { .. } => true,
    };
    let Some(cited) = glossary::source_id(pull, request.repo, issue_sources, reasons) else {
        return Ok(());
    };
    let id = cited.id;
    let Ok(Some(comment)) = tracker.read_comment(id).await else {
        reasons.refuse(
            Reason::SourceUnreadable,
            format!("the source comment {id} cannot be read"),
        );
        return Ok(());
    };
    if !issue_sources && !glossary::check_on_pull(request.repo, cited, &comment, reasons) {
        return Ok(());
    }
    let kind = glossary::source_kind(&comment, request.keeper);
    let role = match &kind {
        SourceKind::Person(login) => Some(tracker.read_permission(login.clone()).await.ok()),
        _ => None,
    };
    glossary::check_source(id, &comment, &kind, role, pull, request.keeper, reasons);
    Ok(())
}

/// Lands `request.pr` as the module doc describes, merging with a token from `tokens`.
///
/// # Errors
///
/// [`LandError::Tracker`] when a read, a thread write or the merge token fails,
/// [`LandError::Merge`] when the merge fails and cannot have landed, and
/// [`LandError::NotMerged`] when the pull request does not read merged after a merge that
/// answered or may have landed. A guard's refusal is no error: it is [`Outcome::Refused`].
pub async fn land<T, M>(
    tracker: &T,
    tokens: &M,
    request: &Request<'_>,
) -> Result<Report, LandError<T::Error>>
where
    T: LandTracker + CheckRunPosts,
    M: MergeTokens<T>,
{
    land_with(tracker, tokens, request, Steer::Check).await
}

/// [`land`] for a pull request the keeper approved in the maintainer's place: every time it makes
/// the approval steer guard it also holds the live steers against `judged`, right before the merge
/// included.
pub(crate) async fn land_judged<T, M>(
    tracker: &T,
    tokens: &M,
    request: &Request<'_>,
    judged: &JudgedSteers<'_>,
) -> Result<Report, LandError<T::Error>>
where
    T: LandTracker + CheckRunPosts,
    M: MergeTokens<T>,
{
    land_with(tracker, tokens, request, Steer::Approved(judged)).await
}

/// [`land`] with the steer guards `steer` names.
async fn land_with<T, M>(
    tracker: &T,
    tokens: &M,
    request: &Request<'_>,
    steer: Steer<'_>,
) -> Result<Report, LandError<T::Error>>
where
    T: LandTracker + CheckRunPosts,
    M: MergeTokens<T>,
{
    let (mut report, pull) = guard(tracker, request, steer).await?;
    let Some(pull) = pull else {
        return Ok(report);
    };
    if request.dry_run {
        return Ok(report);
    }
    let (reasons, runs) = recheck(tracker, request, &pull, steer)
        .await
        .map_err(LandError::Tracker)?;
    if !reasons.is_empty() {
        report.outcome = Outcome::Refused(reasons.into_refusals());
        return Ok(report);
    }
    let landing = match request.mode {
        Mode::Issue { .. } => is_pipeline_pull(&pull, std::slice::from_ref(request.bee))
            .then(|| landing_success::before(&runs, request.keeper)),
        Mode::Glossary { .. } => None,
    };
    report.outcome = merge(tracker, tokens, request, &pull.title, landing).await?;
    Ok(report)
}

/// Steps 1 to 5 of [`land`] as a dry run makes them, writing nothing, with the judged steer guard
/// in place of the approval steer guard: the live steers on the PR and on the issue are those of
/// `judged`, unedited, and none withdraws the work.
/// [`Outcome::Passed`] when every guard holds, else [`Outcome::Refused`]. The
/// answered threads it counts as resolved are in [`Report::resolved`].
///
/// # Errors
///
/// [`LandError::Tracker`] when a read fails.
pub async fn check<T: LandTracker>(
    tracker: &T,
    request: &Request<'_>,
    judged: &JudgedSteers<'_>,
) -> Result<Report, LandError<T::Error>> {
    let request = Request {
        dry_run: true,
        ..request.clone()
    };
    Ok(guard(tracker, &request, Steer::Judged(judged)).await?.0)
}

/// Steps 1 to 5 of [`land`], with the steer guards `steer` names: the report, and the
/// pull request as last read when nothing refused.
async fn guard<T: LandTracker>(
    tracker: &T,
    request: &Request<'_>,
    steer: Steer<'_>,
) -> Result<(Report, Option<PullDetail>), LandError<T::Error>> {
    let mut report = Report {
        outcome: Outcome::Passed,
        resolved: Vec::new(),
        skipped: Vec::new(),
    };
    let tracker_error = LandError::Tracker;
    let mut pull = settled(tracker, &request.pr, request.retry_delay)
        .await
        .map_err(tracker_error)?;
    if let Mode::Issue { issue, .. } = &request.mode {
        let own = format!("{BRANCH_PREFIX}{}-", issue.0);
        if pull.branch.0.starts_with(BRANCH_PREFIX) && !pull.branch.0.starts_with(&own) {
            report.outcome = Outcome::Refused(vec![Refusal {
                reason: Reason::ForeignIssue,
                detail: format!(
                    "the head branch '{}' is not {own}...: the PR is not for #{}",
                    pull.branch.0, issue.0
                ),
            }]);
            return Ok((report, None));
        }
    }
    let mut reasons = Reasons::default();
    check_head(request, &pull, &mut reasons);
    if let (
        true,
        Mode::Issue {
            issue,
            address,
            review,
        },
    ) = (reasons.is_empty(), &request.mode)
    {
        let resolution = Resolution {
            repo: request.repo,
            issue: issue.clone(),
            pr: request.pr.clone(),
            sha: request.sha,
            bee: request.bee,
            keeper: request.keeper,
            address,
            review,
            dry_run: request.dry_run,
        };
        resolve_answered(
            tracker,
            &resolution,
            &mut report.resolved,
            &mut report.skipped,
        )
        .await
        .map_err(tracker_error)?;
        if !request.dry_run && !report.resolved.is_empty() {
            pull = settled(tracker, &request.pr, request.retry_delay)
                .await
                .map_err(tracker_error)?;
            reasons = Reasons::default();
            check_head(request, &pull, &mut reasons);
        }
    }
    let counted: &[Answered] = if request.dry_run {
        &report.resolved
    } else {
        &[]
    };
    check_rest(tracker, request, &pull, counted, steer, &mut reasons)
        .await
        .map_err(tracker_error)?;
    if !reasons.is_empty() {
        report.outcome = Outcome::Refused(reasons.into_refusals());
        return Ok((report, None));
    }
    Ok((report, Some(pull)))
}

/// Every fact read again right before the merge, with the snapshot of `before` compared: the
/// reasons, and the check runs at the approved head as this last read found them.
async fn recheck<T: LandTracker>(
    tracker: &T,
    request: &Request<'_>,
    before: &PullDetail,
    steer: Steer<'_>,
) -> Result<(Reasons, Vec<CheckRun>), T::Error> {
    let after = tracker.read_pull(request.pr.clone()).await?;
    let mut reasons = Reasons::default();
    check_head(request, &after, &mut reasons);
    for ((field, old), (_, new)) in snapshot(before).into_iter().zip(snapshot(&after)) {
        if old != new {
            reasons.refuse(
                Reason::ChangedDuringChecks,
                format!("the PR's {field} changed during the checks, from {old} to {new}"),
            );
        }
    }
    let runs = check_rest(tracker, request, &after, &[], steer, &mut reasons).await?;
    Ok((reasons, runs))
}

/// The squash merge and its read-back, with the success post `landing` asks for, as [`land`]
/// maps them onto its [`Outcome`].
async fn merge<T, M>(
    tracker: &T,
    tokens: &M,
    request: &Request<'_>,
    title: &str,
    landing: Option<Before>,
) -> Result<Outcome, LandError<T::Error>>
where
    T: LandTracker + CheckRunPosts,
    M: MergeTokens<T>,
{
    let (squashed, check) = squash(
        tracker,
        tokens,
        &request.pr,
        request.sha,
        title,
        request.retry_delay,
        landing,
        request.on_wait,
    )
    .await?;
    let landing_check = match check {
        Some(LandingCheck::RestoreFailed) => {
            "; setting mintswarm/landing back failed, so it stays at success"
        }
        Some(LandingCheck::Left) => {
            "; someone else changed mintswarm/landing meanwhile, so it was not set back"
        }
        _ => "",
    };
    let refused = |reason, detail: String| {
        Outcome::Refused(vec![Refusal {
            reason,
            detail: detail + landing_check,
        }])
    };
    Ok(match squashed {
        Squashed::Merged { pull, head_branch } => Outcome::Merged(Box::new(Landed {
            pull: *pull,
            head_branch,
        })),
        Squashed::HeadMoved => refused(
            Reason::HeadNotApproved,
            format!(
                "GitHub refused the merge: the head is no longer {}; nothing was merged",
                request.sha.0
            ),
        ),
        Squashed::NotMergeable => refused(
            Reason::NotMergeable,
            "GitHub refused the merge (the keeper may be off the bypass list); nothing was \
                 merged"
                .to_owned(),
        ),
        Squashed::LandingNotPosted { detail, .. } => refused(
            Reason::LandingCheckNotPosted,
            format!("mintswarm/landing could not be set to success: {detail}; nothing was merged"),
        ),
    })
}

/// What the squash merge of [`squash`] came to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Squashed {
    /// The pull request was merged, as it reads back.
    Merged {
        /// The pull request, as it reads back.
        pull: Box<PullDetail>,
        /// What the head branch's read found.
        head_branch: HeadBranch,
    },
    /// GitHub refused the merge: the head is no longer the sha; nothing was merged.
    HeadMoved,
    /// GitHub refused the merge as not mergeable; nothing was merged.
    NotMergeable,
    /// The success post failed after its retry, so no merge was asked for; nothing was merged.
    LandingNotPosted {
        /// Whether the host refused the post for good ([`CheckRunPosts::refused_for_good`]).
        for_good: bool,
        /// The last post's error.
        detail: String,
    },
}

/// The squash merge of `pr` pinned to `sha`, titled `TITLE (#PR)` and with the pull request's
/// commit list as its message ([`commit_list`]), both neutralised by the tracker on the squash
/// surfaces ([`Merges::neutralise`]), with one token from `tokens`, dropped when this returns,
/// and its read-back: a merge that answered, or failed in a way that may have landed, counts
/// only when the pull request then reads merged, read again as [`read_back`] reads it, with
/// [`READ_BACK_RETRIES`] retries `delay` apart. A merged pull request's head branch is then
/// read as [`head_branch`] reads it, with [`HEAD_BRANCH_RETRIES`] retries `delay` apart.
///
/// With `landing`, the keeper's own `mintswarm/landing` on the head before the call, it runs in
/// this order: the read of the pull request's commits, whose failure ends the call with nothing
/// minted, posted or merged; the token's mint, whose failure, a rate limit's pause among them,
/// ends the call with nothing posted and no merge asked for; the success post ([`landing_success::post_success`]) unless
/// `landing` is [`Before::Success`], whose failure is [`Squashed::LandingNotPosted`] with no
/// merge asked for; the merge call; the read-back. After a post, a merge that landed nothing,
/// [`Squashed::HeadMoved`], [`Squashed::NotMergeable`], [`LandError::Merge`] or
/// [`LandError::NotMerged`], sets the check back ([`landing_success::restore`]), telling `on_wait`
/// of each rate limit's wait it makes first. A read-back
/// that fails sets nothing back, since the merge may have landed. Beside an `Ok` outcome comes
/// what became of the check, `None` when `landing` is `None` or the post failed; on the two
/// error exits a failed restore shows only in the `landing_check_restore_failed` log event, and
/// a check left as someone else changed it only in `landing_check_left`.
///
/// # Errors
///
/// [`LandError::Tracker`] when the commits' read, the token or the read-back fails,
/// [`LandError::Merge`] when the
/// merge fails and cannot have landed, and [`LandError::NotMerged`] when the pull request does
/// not read merged.
#[expect(
    clippy::too_many_arguments,
    reason = "each is one input of the merge call or its check"
)]
pub(super) async fn squash<T, M>(
    tracker: &T,
    tokens: &M,
    pr: &PrNumber,
    sha: &RevId,
    title: &str,
    delay: Duration,
    landing: Option<Before>,
    on_wait: OnWait<'_>,
) -> Result<(Squashed, Option<LandingCheck>), LandError<T::Error>>
where
    T: Merges + Reviews + RepoReads + CheckRunPosts,
    M: MergeTokens<T>,
{
    let commits = tracker
        .read_pull_commits(pr.clone())
        .await
        .map_err(LandError::Tracker)?;
    let title = tracker.neutralise(&format!("{title} (#{})", pr.0), Surface::SquashTitle);
    let message = tracker.neutralise(&commit_list(&commits), Surface::SquashMessage);
    let token = tokens.merge_token().await.map_err(LandError::Tracker)?;
    let mut check = None;
    let post = SuccessPost::unique();
    if let Some(before) = landing {
        if before == Before::Success {
            check = Some(LandingCheck::Kept);
        } else {
            if let Err(error) = landing_success::post_success(tracker, sha, &post).await {
                return Ok((
                    Squashed::LandingNotPosted {
                        for_good: T::refused_for_good(&error),
                        detail: error.to_string(),
                    },
                    None,
                ));
            }
            check = Some(LandingCheck::Posted);
        }
    }
    let posted = check == Some(LandingCheck::Posted);
    let set_back = async |check: Option<LandingCheck>| match (posted, landing) {
        (true, Some(before)) => {
            Some(landing_success::restore(tracker, pr, sha, before, &post, on_wait).await)
        }
        _ => check,
    };
    match tracker
        .merge(&token, pr.clone(), sha.clone(), title, message)
        .await
    {
        Ok(MergeOutcome::Merged(_)) => {}
        Ok(MergeOutcome::HeadMoved) => return Ok((Squashed::HeadMoved, set_back(check).await)),
        Ok(MergeOutcome::NotMergeable) => {
            return Ok((Squashed::NotMergeable, set_back(check).await));
        }
        Err(error) if T::may_have_landed(&error) => {}
        Err(error) => {
            set_back(check).await;
            return Err(LandError::Merge(error));
        }
    }
    drop(token);
    let merged = match read_back(tracker, pr, READ_BACK_RETRIES, delay).await {
        Ok(Some(merged)) => merged,
        Ok(None) => {
            set_back(check).await;
            return Err(LandError::NotMerged { pr: pr.0 });
        }
        Err(error) => return Err(LandError::Tracker(error)),
    };
    let head_branch = head_branch(tracker, &merged, HEAD_BRANCH_RETRIES, delay).await;
    Ok((
        Squashed::Merged {
            pull: Box::new(merged),
            head_branch,
        },
        check,
    ))
}

/// The read-back of `pr` after its merge: the pull request once it reads merged, read again up to
/// `retries` times, `delay` apart, while the read fails or does not show it merged. After the
/// last read, `None` for a pull request that still reads unmerged and the error of one that
/// still fails.
async fn read_back<T: Reviews>(
    tracker: &T,
    pr: &PrNumber,
    retries: usize,
    delay: Duration,
) -> Result<Option<PullDetail>, T::Error> {
    let mut attempt = 0;
    loop {
        let read = tracker.read_pull(pr.clone()).await;
        match read {
            Ok(pull) if pull.merged => return Ok(Some(pull)),
            Ok(_) if attempt >= retries => return Ok(None),
            Err(error) if attempt >= retries => return Err(error),
            _ => {
                attempt += 1;
                tokio::time::sleep(delay).await;
            }
        }
    }
}

/// What became of `pull`'s head branch after its merge. A branch that reads is read again up to
/// `retries` times, `delay` apart, and is [`HeadBranch::Kept`] at its last commit if it still
/// reads. A read that finds it [`RepoReadError::Inaccessible`] is confirmed: the base branch is
/// read, and when that succeeds the head is read once more, so only a second
/// [`RepoReadError::Inaccessible`] is [`HeadBranch::Deleted`] and a head that reads then is
/// [`HeadBranch::Kept`]. Any other failed read is [`HeadBranch::Unknown`], with its class.
///
/// A refused read is never taken for a deletion only when the confirming head read uses the same
/// credential the base read succeeded with. On the GitHub tracker it does: the repository-read
/// token is cached by `TokenClient` once minted, and a refused mint is not cached, so the third
/// read reuses the base read's token. `crates/server/tests/land.rs` pins this in
/// `a_head_branch_gone_after_the_merge_prints_deleted` (one mint for the three reads) and
/// `a_refused_first_mint_then_a_granted_one_reads_the_head_with_the_granted_token`. A `tracker`
/// whose reads each mint a new credential would break it.
pub(super) async fn head_branch<T: RepoReads>(
    tracker: &T,
    pull: &PullDetail,
    retries: usize,
    delay: Duration,
) -> HeadBranch {
    let mut attempt = 0;
    loop {
        match tracker.branch_head(&pull.branch).await {
            Ok(sha) if attempt >= retries => return HeadBranch::Kept(sha),
            Ok(_) => {
                attempt += 1;
                tokio::time::sleep(delay).await;
            }
            Err(RepoReadError::Inaccessible) => break,
            Err(error) => return HeadBranch::Unknown(error),
        }
    }
    if let Err(error) = tracker.branch_head(&pull.base).await {
        return HeadBranch::Unknown(error);
    }
    match tracker.branch_head(&pull.branch).await {
        Err(RepoReadError::Inaccessible) => HeadBranch::Deleted,
        Ok(sha) => HeadBranch::Kept(sha),
        Err(error) => HeadBranch::Unknown(error),
    }
}

/// The GitHub tracker [`land`] runs on as the keeper, with the logins its guards name.
#[derive(Debug)]
pub struct KeeperTracker {
    /// The tracker, minting each call's token from the keeper's checked App config.
    pub tracker: GitHubTracker<TokenClient>,
    /// The keeper's App slug.
    pub slug: String,
    /// The keeper's bot login.
    pub keeper: Login,
    /// The bee's bot login, from the first bee config that loads.
    pub bee: Login,
}

/// Why no [`KeeperTracker`] could be built. Each is found before any write; only
/// [`KeeperTrackerError::Sources`] follows a request, a parent read.
#[derive(Debug, thiserror::Error)]
pub enum KeeperTrackerError {
    /// The key store's environment or the keeper's App config was refused.
    #[error(transparent)]
    Mint(#[from] MintError),
    /// A client could not be built.
    #[error(transparent)]
    Client(#[from] ClientError),
    /// No bee config loads, so the bee's login is not known.
    #[error("no bee App config loads (set {BEE_CONFIG_VAR} or write the default one)")]
    NoBee,
    /// The bee config `MSW_APP_CONFIG` names does not load.
    #[error("cannot use the bee App config {}", path.display())]
    BeeConfig {
        /// The path `MSW_APP_CONFIG` names.
        path: std::path::PathBuf,
        /// Why.
        #[source]
        source: ConfigError,
    },
    /// The bee's config has a slug its bot login cannot be derived from.
    #[error("the bee App config has no usable slug '{slug}'")]
    BeeSlug {
        /// The slug.
        slug: String,
    },
    /// The project's sources could not be resolved: a code repository's parent could not be
    /// read. Nothing was written.
    #[error("the project's sources could not be resolved, so nothing was sent")]
    Sources(#[from] SourcesError),
}

/// The keeper's GitHub tracker for `owner/repo`, on GitHub at `source`, neutralising every
/// text it writes with the sources `record` names. The bee's config is the one `MSW_APP_CONFIG`
/// names, which must then load, else the default one; the keeper's App config is checked as
/// [`KeeperClient::new`](crate::keeper_client::KeeperClient::new) checks it, with `lookup`
/// reading the environment and `key_env` the key store's. The sources are then resolved with the
/// keeper's token client, reading the code repositories' parents only when `record` names a
/// source, and the tracker is built through the registry's
/// [`github_tracker`](crate::tracker::handles::github_tracker).
///
/// # Errors
///
/// [`KeeperTrackerError`]: a refusal before any request, or a parent that could not be read,
/// [`KeeperTrackerError::Sources`], with nothing written.
pub async fn keeper_tracker(
    owner: &str,
    repo: &str,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    record: &RecordSources,
) -> Result<KeeperTracker, KeeperTrackerError> {
    let env = key_env.map_err(MintError::from)?;
    let home = env.home.clone();
    let (tokens, config) = keeper_token_client(source, &lookup, Ok(env), record.token_sources())?;
    // A bee config named by the environment must load; only without one is the default used.
    let named = lookup(BEE_CONFIG_VAR)
        .filter(|value| !value.is_empty())
        .map(std::path::PathBuf::from);
    let bees = match named {
        Some(path) => vec![
            AppConfig::load(&path)
                .map_err(|source| KeeperTrackerError::BeeConfig { path, source })?,
        ],
        None => bee_configs(&lookup, &home),
    };
    let bee = bees.first().ok_or(KeeperTrackerError::NoBee)?;
    if !valid_slug(&bee.slug) {
        return Err(KeeperTrackerError::BeeSlug {
            slug: bee.slug.clone(),
        });
    }
    let bee = bee.bot_login();
    let keeper = config.bot_login();
    let tracker = github_tracker(owner, repo, source, tokens, &config, &keeper, record).await?;
    Ok(KeeperTracker {
        tracker,
        slug: config.slug.clone(),
        keeper,
        bee,
    })
}

/// The keeper's GitHub tracker for issue operations, such as
/// [`close_issue`](super::close_issue::close_issue), with the keeper's bot login.
#[derive(Debug)]
pub struct KeeperIssueTracker {
    /// The tracker, minting each call's token from the keeper's checked App config.
    pub tracker: GitHubTracker<TokenClient>,
    /// The keeper's bot login.
    pub keeper: Login,
}

/// The keeper's GitHub tracker for `owner/repo`, on GitHub at `source`, as [`keeper_tracker`]
/// builds it but with no bee config read: the keeper's App config is checked as
/// [`KeeperClient::new`](crate::keeper_client::KeeperClient::new) checks it, with `lookup`
/// reading the environment and `key_env` the key store's, and the sources `record` names are
/// resolved with the keeper's token client.
///
/// # Errors
///
/// [`KeeperTrackerError::Mint`] or [`KeeperTrackerError::Client`], before any request, or
/// [`KeeperTrackerError::Sources`], with nothing written.
pub async fn keeper_issue_tracker(
    owner: &str,
    repo: &str,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    record: &RecordSources,
) -> Result<KeeperIssueTracker, KeeperTrackerError> {
    let (tokens, config) = keeper_token_client(source, &lookup, key_env, record.token_sources())?;
    let keeper = config.bot_login();
    Ok(KeeperIssueTracker {
        tracker: github_tracker(owner, repo, source, tokens, &config, &keeper, record).await?,
        keeper,
    })
}

/// The GitHub tracker for `owner/repo` on GitHub at `source`, with `tokens` minted from the
/// keeper's App `config` and its clients acting as `keeper`, neutralising with the sources
/// `record` names, resolved with `tokens`.
async fn github_tracker(
    owner: &str,
    repo: &str,
    source: &MintSource,
    tokens: TokenClient,
    config: &AppConfig,
    keeper: &Login,
    record: &RecordSources,
) -> Result<GitHubTracker<TokenClient>, KeeperTrackerError> {
    let parents = TokenParents::new(&tokens, &source.api_base, source.retry, keeper.clone());
    let sources = resolve(record, &parents).await?;
    let api = source.api_base.as_str();
    let clock = Clock::system();
    let limiter = Arc::new(ContentLimiter::new(clock.clone()));
    let clients = GitHubClients {
        reads: GitHubReads::new(
            api,
            owner,
            repo,
            Kinds::issue_types([]),
            Vec::new(),
            keeper.clone(),
        )?
        .with_retry(source.retry),
        fields: FieldClient::new(api, owner, repo)?.with_retry(source.retry),
        statuses: StatusClient::new(api, owner, repo)?.with_retry(source.retry),
        comments: CommentClient::new(
            api,
            owner,
            repo,
            keeper.clone(),
            Arc::clone(&limiter),
            clock,
        )?
        .with_retry(source.retry),
        writes: IssueWrites::new(api, owner, repo, Arc::clone(&limiter))?.with_retry(source.retry),
        merges: MergeClient::new(api, owner, repo)?.with_retry(source.retry),
        pulls: PullWrites::new(api, owner, repo, Arc::clone(&limiter))?.with_retry(source.retry),
        reviews: ReviewWrites::new(api, owner, repo, Arc::clone(&limiter))?
            .with_retry(source.retry),
        checks: CheckRunWrites::new(api, owner, repo, config.app_id, limiter)?
            .with_retry(source.retry),
    };
    Ok(handles::github_tracker(
        owner, repo, tokens, clients, &sources,
    )?)
}
