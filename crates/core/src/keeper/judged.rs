//! The keeper's judged approval, design §8: it approves a factory pull request in the
//! maintainer's place when the landing decision record and the pull request pass the judged
//! landing policy, then lands it through [`land`](super::land).
//!
//! [`approve_judged`] runs every guard before its first write:
//!
//! 1. It reads the landing decision record, the issue's `decision` artefact by its number, and
//!    the changed files, and checks the record against the pull request, the approved head and
//!    the [`Policy`] ([`policy::check_record`]). When every changed path, on both sides of a
//!    rename, lies in an experimental folder of the policy ([`policy::only_experimental`]), the
//!    experimental exemption applies: the judgement but its steer verdicts, and every floor rule
//!    but those on the checks, the review, the steers and the review requests, are ignored, and
//!    nothing else is.
//! 2. It checks the changed files ([`policy::check_files`]): at least one, and a safe
//!    verdict in the record on each protected one, on either side of a rename, in an
//!    experimental folder too.
//! 3. It runs [`land::check`], the land operation's pull, head, check, status and thread guards
//!    with the answered threads counted as resolved, writing nothing, and with the judged steer
//!    guard in place of the approval steer guard: every steer on the PR but the keeper's approval
//!    steer of the head, and every one on the issue since the plan's approval, must be in the
//!    record with the text it has now, and none may withdraw the work. A steer the landing judge
//!    did not read as it stands is for a person.
//!
//! Any refusal ends it with [`Outcome::Refused`], every refusal listed and nothing written; a
//! dry run that passes ends with [`Outcome::Passed`] and nothing written. Otherwise it writes, in
//! this order: it resolves the answered bot threads ([`resolve_answered`]), posts the keeper's
//! approving review at the head, citing the record ([`ReviewApprovals::approve`]), posts the
//! approval steer naming the head, the policy and the record ([`Comments::post_comment`]), both
//! naming the experimental exemption as their ground when it applied, and
//! runs the land operation, which finds that steer, holds the live steers against the record again
//! before the merge, mints the merge token, sets
//! `mintswarm/landing` to `success` unless the keeper's own run is already `success` (as the
//! session's judged verdict leaves it), and squash-merges, setting the check back if the merge
//! lands nothing. The report carries the review and the steer whatever the merge's outcome: a
//! guard that fails between the writes and the merge, such as a head that moves, leaves the pull
//! request approved and unmerged.

pub mod policy;

use std::time::Duration;

use mintswarm_config::ActionTrust;
use mintswarm_domain::SafetyVerdict;
use mintswarm_domain::hosting::artefact_url;
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::tracker::{ChangedFile, Comment, Comments, Login, Review, ReviewApprovals};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::STEER_MARKER;

pub use policy::{Policy, PolicyError};

use super::checks::Refusal;
use super::checks::steers::{APPROVAL_MARKER, JudgedSteers};
use super::land::{self, LandError, LandTracker, MergeTokens, Mode, Outcome};
use super::landing_success::OnWait;
use super::threads::{Answered, Resolution, resolve_answered};
use crate::tracker::CheckRunPosts;

/// What [`approve_judged`] is asked to do.
#[derive(Clone, Debug)]
pub struct Request<'a> {
    /// The repository, as `owner/name`.
    pub repo: &'a str,
    /// The work branch the pull request must target.
    pub base: &'a BranchName,
    /// The repository's required CI check names, which the land operation's check guard
    /// requires ([`land::Request::required_ci`]).
    pub required_ci: &'a [String],
    /// The pull request.
    pub pr: PrNumber,
    /// The head to approve and land.
    pub sha: &'a RevId,
    /// The issue the pull request is for, where the record is published.
    pub issue: IssueNumber,
    /// The issue's address artefacts, by number.
    pub address: &'a [u64],
    /// The issue's review artefacts, by number.
    pub review: &'a [u64],
    /// The landing decision record: the issue's `decision` artefact, by number.
    pub record: u64,
    /// The judged landing policy, from the base config.
    pub policy: &'a Policy,
    /// The keeper's bot login.
    pub keeper: &'a Login,
    /// The bee's bot login.
    pub bee: &'a Login,
    /// The `merge` row of `tracker.actions`, read at the base, which the land operation's check
    /// guard reads ([`land::Request::merge`]).
    pub merge: &'a ActionTrust,
    /// Whether to check everything and write nothing.
    pub dry_run: bool,
    /// The wait between reads of a pull request whose mergeability is not known yet.
    pub retry_delay: Duration,
    /// What is told of each wait before `mintswarm/landing` is set back.
    pub on_wait: OnWait<'a>,
}

impl<'a> Request<'a> {
    /// The land operation's request for the same pull request.
    fn land(&self) -> land::Request<'a> {
        land::Request {
            repo: self.repo,
            base: self.base,
            required_ci: self.required_ci,
            pr: self.pr.clone(),
            sha: self.sha,
            mode: Mode::Issue {
                issue: self.issue.clone(),
                address: self.address,
                review: self.review,
            },
            keeper: self.keeper,
            bee: self.bee,
            merge: self.merge,
            dry_run: self.dry_run,
            retry_delay: self.retry_delay,
            on_wait: self.on_wait,
        }
    }
}

/// The keeper's approval, as posted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Approval {
    /// The approving review.
    pub review: Review,
    /// The approval steer.
    pub steer: Comment,
}

/// What [`approve_judged`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// How it ended: refused before any write, a dry run that passed, or the land operation's
    /// outcome after the approval.
    pub outcome: Outcome,
    /// The threads it resolved, or a dry run would have.
    pub resolved: Vec<Answered>,
    /// One line per artefact the thread resolution skipped.
    pub skipped: Vec<String>,
    /// The review and the steer, once posted.
    pub approval: Option<Approval>,
    /// The landing record's URL, which the review and the steer cite.
    pub record_url: String,
}

/// The capabilities [`approve_judged`] reads and writes through.
pub trait JudgedTracker: LandTracker + ReviewApprovals + Comments + CheckRunPosts {}

impl<T> JudgedTracker for T where T: LandTracker + ReviewApprovals + Comments + CheckRunPosts {}

/// The approving review's body, for a change that took the experimental exemption when `exempt`.
pub fn review_body(policy: &Policy, exempt: bool, record_url: &str) -> String {
    format!(
        "Judged landing approval by the keeper under {}: {record_url}",
        policy.name(exempt)
    )
}

/// The approval steer's body: the steer marker, [`APPROVAL_MARKER`] and `Approved head: SHA`
/// first, then the policy, with the experimental exemption when `exempt`, and the record.
pub fn steer_body(sha: &RevId, policy: &Policy, exempt: bool, record_url: &str) -> String {
    format!(
        "{STEER_MARKER}\n{APPROVAL_MARKER}\nApproved head: {}\n\n> Approved by the keeper under {} \
         (landing record: {record_url}).\n",
        sha.0,
        policy.name(exempt)
    )
}

/// Approves and lands `request.pr` as the module doc describes, merging with a token from
/// `tokens`.
///
/// # Errors
///
/// [`LandError::Tracker`] when a read or a write fails, and the land operation's errors once it
/// runs. A refusal is no error: it is [`Outcome::Refused`].
pub async fn approve_judged<T, M>(
    tracker: &T,
    tokens: &M,
    request: &Request<'_>,
) -> Result<Report, LandError<T::Error>>
where
    T: JudgedTracker,
    M: MergeTokens<T>,
{
    let record_url = artefact_url(request.repo, request.issue.0, request.record);
    let mut report = Report {
        outcome: Outcome::Passed,
        resolved: Vec::new(),
        skipped: Vec::new(),
        approval: None,
        record_url,
    };
    let artifact = tracker
        .read_artifact(request.issue.clone(), request.record)
        .await
        .map_err(LandError::Tracker)?;
    let files = tracker
        .read_changed_files(request.pr.clone())
        .await
        .map_err(LandError::Tracker)?;
    let exempt = policy::only_experimental(
        &request.policy.experimental_folders,
        files.iter().flat_map(ChangedFile::paths),
    );
    let record = policy::parse_record(&artifact.body);
    let (mut refusals, verdicts): (Vec<Refusal>, Vec<SafetyVerdict>) = match &record {
        Ok(record) => (
            policy::check_record(record, &request.pr, request.sha, request.policy, exempt),
            policy::usable_verdicts(record).to_vec(),
        ),
        Err(refusal) => (vec![refusal.clone()], Vec::new()),
    };
    let inputs = record.as_ref().ok().map(|record| &record.inputs);
    let judged = JudgedSteers {
        steers: inputs.map_or(&[], |inputs| inputs.steers.as_slice()),
        approved_at: inputs.and_then(|inputs| inputs.approval.approved_at.as_deref()),
    };
    refusals.extend(policy::check_files(&files, &verdicts, request.policy));
    let land_request = request.land();
    let checked = land::check(tracker, &land_request, &judged).await?;
    if let Outcome::Refused(found) = checked.outcome {
        refusals.extend(found);
    }
    report.skipped = checked.skipped;
    if !refusals.is_empty() {
        report.outcome = Outcome::Refused(refusals);
        return Ok(report);
    }
    if request.dry_run {
        report.resolved = checked.resolved;
        return Ok(report);
    }
    let resolution = Resolution {
        repo: request.repo,
        issue: request.issue.clone(),
        pr: request.pr.clone(),
        sha: request.sha,
        bee: request.bee,
        keeper: request.keeper,
        address: request.address,
        review: request.review,
        dry_run: false,
    };
    report.skipped = Vec::new();
    resolve_answered(
        tracker,
        &resolution,
        &mut report.resolved,
        &mut report.skipped,
    )
    .await
    .map_err(LandError::Tracker)?;
    let review = tracker
        .approve(
            request.pr.clone(),
            request.sha.clone(),
            review_body(request.policy, exempt, &report.record_url),
        )
        .await
        .map_err(LandError::Tracker)?;
    let steer = tracker
        .post_comment(
            IssueNumber(request.pr.0),
            steer_body(request.sha, request.policy, exempt, &report.record_url),
        )
        .await
        .map_err(LandError::Tracker)?;
    report.approval = Some(Approval { review, steer });
    let landed = land::land_judged(tracker, tokens, &land_request, &judged).await?;
    report.resolved.extend(landed.resolved);
    report.skipped.extend(landed.skipped);
    report.outcome = landed.outcome;
    Ok(report)
}
