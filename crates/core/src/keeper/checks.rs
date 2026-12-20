//! Whether a factory pull request is ready to merge, design §8: the pull request, check, status
//! and thread guards the keeper's land operation makes, the linked issue, re-requested
//! reviewers, and the approvals' cover of the CODEOWNERS approval groups.
//!
//! The pull request, check and status guards are shared with the land operation
//! ([`keeper::land`](crate::keeper::land)), which adds its own approval rules: the approval
//! steer ([`steers`]) or, for a glossary PR, the glossary workflow's conditions ([`glossary`]).
//! The keeper's judged approval ([`keeper::judged`](crate::keeper::judged)) adds the reasons of
//! its record, policy and changed-file checks.
//! Each shared guard records a detail sentence beside its [`Reason`], which the land operation
//! prints and [`evaluate`] drops.
//!
//! [`evaluate`] is pure: the caller reads every fact from the tracker and passes it in
//! [`Facts`]; nothing here reads, posts or merges. The [`Outcome`] carries every failing guard
//! as a [`Reason`] class, each at most once and in guard order, so a reply keyed on the reason
//! set does not depend on how the guards are written. [`Reason::summary`] is the reason set's
//! rendered key: the text a merge refusal lists for each reason, with
//! [`Outcome::missing_ci`] naming the missing required CI checks, and with what makes the issue
//! pass after that of [`Reason::IssueUntrusted`]: a trusted actor sets its trusted label, and a
//! label that is already there is removed and set again. The approvals are collected by the
//! private `approvals` module, which states when an approval stands.

use std::collections::BTreeMap;

use mintswarm_config::{AWAITING_MERGE, ActionTrust};
use mintswarm_domain::approval::ApprovalGroup;
use mintswarm_domain::ids::{IssueNumber, RevId};
use mintswarm_domain::tracker::{
    CheckRun, CheckSuite, CombinedStatus, Comment, Issue, Login, PullDetail, RepoRole,
    RequestedReviewers, Review, ReviewThread, is_keeper_app, skips_keeper_check,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_rules::approver::Cover;

mod approvals;
pub mod glossary;
pub mod steers;

pub(super) use approvals::deciding;

/// The App that must have made every required CI check's run and every run of its suite.
pub const ACTIONS_APP: &str = "github-actions";
/// The prefix of every factory branch.
pub const BRANCH_PREFIX: &str = "mintswarm/";
/// The label that holds a pull request back from the merge.
pub const HOLD_LABEL: &str = "hold";
/// The most commit statuses one page shows; more cannot all be checked.
pub const STATUS_PAGE: u64 = 100;

/// The issue a pull request's branch links, as the caller read it.
#[derive(Clone, Copy, Debug)]
pub struct LinkedIssue<'a> {
    /// The issue.
    pub issue: &'a Issue,
    /// Its `msw-state` value; `None` when it has none.
    pub state: Option<&'a str>,
    /// Whether it passes intake trust, as the same read found.
    pub trusted: bool,
}

/// What [`evaluate`] reads of one pull request and its surroundings.
#[derive(Clone, Copy, Debug)]
pub struct Facts<'a> {
    /// The repository the plane serves, in `owner/name` form.
    pub repo: &'a str,
    /// The branch factory pull requests merge into.
    pub base: &'a BranchName,
    /// The repository's required CI check names, which guard 5 requires from `github-actions`
    /// ([`ProjectSetup::required_ci`](mintswarm_domain::setup::ProjectSetup::required_ci)).
    pub required_ci: &'a [String],
    /// The pull request's own fields.
    pub pull: &'a PullDetail,
    /// The issue its branch names (see [`linked_issue`]); `None` when it has none or it could
    /// not be found.
    pub linked: Option<LinkedIssue<'a>>,
    /// The `approve_pr` row of `tracker.actions`.
    pub approve_pr: &'a ActionTrust,
    /// The `merge` row of `tracker.actions`, read at the base: its `apps` are the keeper Apps,
    /// whose suites and runs outside its `required_checks` guard 5 skips.
    pub merge: &'a ActionTrust,
    /// Every review of the pull request, in host order.
    pub reviews: &'a [Review],
    /// The pull request's conversation comments, read for the Approve hint and, by
    /// [`keeper::merge`](crate::keeper::merge), for the keeper's own merge-ready records,
    /// merge refusals and answers.
    pub comments: &'a [Comment],
    /// Every review thread of the pull request.
    ///
    /// The caller must treat a failed read as an error and never pass an empty list for it:
    /// an empty list passes the thread guard.
    pub threads: &'a [ReviewThread],
    /// The people and teams a review is requested from.
    ///
    /// The caller must treat a failed read as an error and never pass an empty value for it:
    /// an empty value passes the re-request guard.
    pub requested: &'a RequestedReviewers,
    /// The commit the check runs, suites and statuses were read at.
    pub checks_at: &'a RevId,
    /// The latest check runs on `checks_at`.
    pub runs: &'a [CheckRun],
    /// The check suites on `checks_at`.
    pub suites: &'a [CheckSuite],
    /// The commit statuses on `checks_at`.
    ///
    /// The caller must treat a failed read as an error and never pass an empty value for it:
    /// an empty value passes the status guard.
    pub statuses: &'a CombinedStatus,
    /// The approval groups of the pull request's changed paths at the base.
    pub groups: &'a [ApprovalGroup],
    /// The role of each approver on the repository, keyed by the login as the host spells it.
    pub roles: &'a BTreeMap<Login, RepoRole>,
    /// The approved commits below the head whose interdiff against the head is empty; a
    /// commit that is not listed counts as changed.
    pub same_shape: &'a [RevId],
}

/// Why a pull request is not ready to merge, in guard order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Reason {
    /// The branch names no issue, no issue was supplied, or the supplied one is another.
    NoLinkedIssue,
    /// The linked issue does not pass intake trust.
    IssueUntrusted,
    /// The linked issue's `msw-state` is not `awaiting merge`.
    IssueNotAwaitingMerge,
    /// The pull request is not open.
    NotOpen,
    /// The pull request is a draft.
    Draft,
    /// The pull request targets another base.
    WrongBase,
    /// The head branch is not a `mintswarm/*` branch.
    NotFactoryBranch,
    /// The head branch is not in this repository.
    ForkHead,
    /// The pull request carries the `hold` label.
    Hold,
    /// The host has not worked out whether the pull request is mergeable.
    MergeabilityUnknown,
    /// The host reports the pull request not mergeable.
    NotMergeable,
    /// The pull request conflicts with its base.
    Conflict,
    /// The checks were read at a commit other than the head.
    ChecksNotAtHead,
    /// No github-actions run of a required CI check.
    NoRequiredCiCheck,
    /// A required CI check run's suite is not among the commit's.
    RequiredCiSuiteMissing,
    /// A run in a required CI check run's suite was made by another App.
    ForeignRequiredCiRun,
    /// A check suite with runs has not completed with `success` (or `skipped`, outside the
    /// required CI checks' suites).
    SuiteNotSucceeded,
    /// A check run has not completed with `success` (or `skipped`, outside the required CI
    /// checks' suites).
    RunNotSucceeded,
    /// A glossary PR's head has no completed, successful `glossary` run by `github-actions`.
    NoGlossaryCheck,
    /// There are more statuses than one page shows.
    TooManyStatuses,
    /// A commit status is not `success`.
    StatusNotSucceeded,
    /// A review thread is unresolved.
    UnresolvedThreads,
    /// A review was requested again from someone who has reviewed.
    ReviewRerequested,
    /// The `approve_pr` row trusts no people with CODEOWNERS, so no approval counts.
    ApprovalsNotTrusted,
    /// The approvals that count do not cover every approval group.
    NotCovered,
    /// An approval was not shown to keep the approved shape (changed, or not yet compared).
    ShapeChanged,
    /// The head is not the sha the maintainer approved: it moved since the approval.
    HeadNotApproved,
    /// The `mintswarm/*` head branch names another issue than the one given.
    ForeignIssue,
    /// No approval steer by the keeper names the approved head.
    NoApprovalSteer,
    /// A steer after the approval steer withdraws it.
    ApprovalWithdrawn,
    /// A glossary PR was not opened by the bee.
    NotOpenedByBee,
    /// A glossary PR changes no file.
    NoChangedFiles,
    /// A glossary PR changes a file outside the glossary.
    NonGlossaryFile,
    /// A glossary PR's body does not open with the glossary marker.
    NoGlossaryMarker,
    /// A glossary PR's body does not cite exactly one source comment of the repository.
    SourceNotSingle,
    /// A glossary PR's source comment cannot be read.
    SourceUnreadable,
    /// A glossary PR's source comment by the keeper is not a plan or design approval record.
    SourceNotRecord,
    /// A glossary PR's source comment was written by a bot other than the keeper.
    SourceByBot,
    /// A glossary PR's source comment is by a person without admin or maintain permission, or
    /// whose permission cannot be read.
    SourceNotPermitted,
    /// A glossary PR's source comment was not written before the PR.
    SourceNotBefore,
    /// A steer is on a glossary PR, which takes it out of the glossary workflow.
    SteerOnGlossaryPr,
    /// A steer on a pull request the keeper would approve in the maintainer's place, or on its
    /// issue, is not settled: the landing judge gave it no followed verdict or did not read it as
    /// it stands, or it withdraws the work.
    SteerOnJudgedPr,
    /// A judged landing's record does not read as a landing decision record, or names another
    /// tool or version.
    RecordTool,
    /// A judged landing's record judged another pull request or another head.
    RecordHead,
    /// A judged landing's floor layer is not usable, left rules not evaluated, or has no rules.
    FloorFailed,
    /// A landing floor rule hit.
    FloorHit,
    /// The landing judgement holds a hard trigger the judged landing policy does not waive.
    HardTrigger,
    /// The landing judgement is not usable, or its confidence is missing or below the judged
    /// landing policy's threshold.
    LowConfidence,
    /// A judged landing's pull request changes no file.
    NoChanges,
    /// A judged landing's judgement gives an unsafe verdict, or no safe one on a protected path
    /// the pull request changes, on either side of a rename, or on a waived hard trigger it lists.
    SafetyVerdict,
    /// A field of the pull request changed between the checks and the merge.
    ChangedDuringChecks,
    /// The keeper could not set the pipeline pull request's `mintswarm/landing` to `success`
    /// before the merge.
    LandingCheckNotPosted,
}

impl Reason {
    /// The reason as one short sentence without a closing full stop: the text a merge refusal
    /// lists (followed by the missing names for [`Reason::NoRequiredCiCheck`], and for
    /// [`Reason::IssueUntrusted`] by what makes the issue pass: a trusted actor sets its trusted
    /// label, and a label that is already there is removed and set again).
    ///
    /// These texts are fixed. A refusal posted before refusals carried a stable line is recognised
    /// by them, so an edit here would make it count as another refusal. Change what a refusal says
    /// where it is rendered, keyed by the reason's name.
    pub fn summary(self) -> &'static str {
        match self {
            Reason::NoLinkedIssue => "the branch links no issue",
            Reason::IssueUntrusted => "the linked issue is not trusted",
            Reason::IssueNotAwaitingMerge => "the linked issue is not awaiting merge",
            Reason::NotOpen => "the pull request is not open",
            Reason::Draft => "the pull request is a draft",
            Reason::WrongBase => "the pull request targets another base",
            Reason::NotFactoryBranch => "the head branch is not a factory branch",
            Reason::ForkHead => "the head branch is not in this repository",
            Reason::Hold => "the pull request carries the hold label",
            Reason::MergeabilityUnknown => {
                "GitHub has not worked out whether the pull request is mergeable"
            }
            Reason::NotMergeable => "GitHub reports the pull request not mergeable",
            Reason::Conflict => "the pull request conflicts with its base",
            Reason::ChecksNotAtHead => "the checks were read at another commit than the head",
            Reason::NoRequiredCiCheck => "a required CI check is missing",
            Reason::RequiredCiSuiteMissing => "a required CI check's suite is missing",
            Reason::ForeignRequiredCiRun => {
                "a run in a required CI check's suite is by another App"
            }
            Reason::SuiteNotSucceeded => "a check suite has not succeeded",
            Reason::RunNotSucceeded => "a check run has not succeeded",
            Reason::NoGlossaryCheck => "the glossary check has not succeeded",
            Reason::TooManyStatuses => "there are more statuses than one page shows",
            Reason::StatusNotSucceeded => "a commit status has not succeeded",
            Reason::UnresolvedThreads => "a review thread is unresolved",
            Reason::ReviewRerequested => "a review was requested again",
            Reason::ApprovalsNotTrusted => "no approval is trusted",
            Reason::NotCovered => "the approvals do not cover every approval group",
            Reason::ShapeChanged => "an approval was not shown to keep the approved shape",
            Reason::HeadNotApproved => "the head moved since it was checked",
            Reason::ForeignIssue => "the head branch names another issue",
            Reason::NoApprovalSteer => "no approval steer names the head",
            Reason::ApprovalWithdrawn => "a later steer withdraws the approval",
            Reason::NotOpenedByBee => "the glossary pull request was not opened by the bee",
            Reason::NoChangedFiles => "the glossary pull request changes no file",
            Reason::NonGlossaryFile => {
                "the glossary pull request changes a file outside the glossary"
            }
            Reason::NoGlossaryMarker => "the glossary pull request's body has no glossary marker",
            Reason::SourceNotSingle => {
                "the glossary pull request does not cite exactly one source comment"
            }
            Reason::SourceUnreadable => "the glossary pull request's source comment cannot be read",
            Reason::SourceNotRecord => {
                "the glossary pull request's source is not an approval record"
            }
            Reason::SourceByBot => "the glossary pull request's source was written by another bot",
            Reason::SourceNotPermitted => {
                "the glossary pull request's source author may not approve it"
            }
            Reason::SourceNotBefore => {
                "the glossary pull request's source was not written before it"
            }
            Reason::SteerOnGlossaryPr => "a steer is on the glossary pull request",
            Reason::SteerOnJudgedPr => "a steer on the pull request or its issue is not settled",
            Reason::RecordTool => "the landing decision record does not read as one",
            Reason::RecordHead => "the landing decision record judged another pull request or head",
            Reason::FloorFailed => "the landing floor is not usable",
            Reason::FloorHit => "a landing floor rule hit",
            Reason::HardTrigger => "the landing judgement holds a hard trigger",
            Reason::LowConfidence => "the landing judgement's confidence is too low",
            Reason::NoChanges => "the pull request changes no file",
            Reason::SafetyVerdict => {
                "the judgement gives no safe verdict on a protected path or a waived hard trigger"
            }
            Reason::ChangedDuringChecks => "the pull request changed during the checks",
            Reason::LandingCheckNotPosted => {
                "the keeper could not set mintswarm/landing to success"
            }
        }
    }
}

/// One failing guard: its class and a sentence naming what failed, the run, status, steer
/// author or file among them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    /// The guard's class.
    pub reason: Reason,
    /// What failed, as one sentence without a closing full stop.
    pub detail: String,
}

/// A person's Approve command comment on the pull request: it approves nothing, and the reply
/// points at the review.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ApproveHint {
    /// The comment's id.
    pub comment: u64,
    /// The pull request's files page, where the review is given.
    pub review_url: String,
}

/// What [`evaluate`] decided.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// Whether the pull request may be merged: exactly when `reasons` is empty.
    pub merge_ready: bool,
    /// Every failing guard's class, each at most once, in guard order.
    pub reasons: Vec<Reason>,
    /// The required CI check names with no run by `github-actions`, in `required_ci` order:
    /// the names behind [`Reason::NoRequiredCiCheck`].
    pub missing_ci: Vec<String>,
    /// The pull request's head.
    pub head: RevId,
    /// The approving reviews that count, in host order.
    pub approvals: Vec<Review>,
    /// How far those approvals cover the approval groups.
    pub cover: Cover,
    /// The Approve command comments, in host order.
    pub hints: Vec<ApproveHint>,
}

/// The issue a factory branch names: `N` of `mintswarm/<N>-<slug>`, or `None` for any other
/// branch.
pub fn linked_issue(branch: &BranchName) -> Option<IssueNumber> {
    let rest = branch.0.strip_prefix(BRANCH_PREFIX)?;
    let (number, slug) = rest.split_once('-')?;
    if number.is_empty() || slug.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    number.parse().ok().map(IssueNumber)
}

/// The reasons found so far, each class kept once, and every refusal with its detail.
#[derive(Debug, Default)]
pub(crate) struct Reasons {
    reasons: Vec<Reason>,
    refusals: Vec<Refusal>,
    missing_ci: Vec<String>,
}

impl Reasons {
    fn push(&mut self, reason: Reason) {
        if !self.reasons.contains(&reason) {
            self.reasons.push(reason);
        }
    }

    fn push_if(&mut self, failed: bool, reason: Reason) {
        if failed {
            self.push(reason);
        }
    }

    /// Records `reason` once, and the refusal with its detail every time.
    pub(crate) fn refuse(&mut self, reason: Reason, detail: impl Into<String>) {
        self.push(reason);
        self.refusals.push(Refusal {
            reason,
            detail: detail.into(),
        });
    }

    /// Every refusal recorded, in order.
    pub(crate) fn into_refusals(self) -> Vec<Refusal> {
        self.refusals
    }

    /// Whether nothing was refused.
    pub(crate) fn is_empty(&self) -> bool {
        self.reasons.is_empty()
    }
}

/// Whether the pull request in `facts` is ready to merge, with every failing guard's reason.
///
/// The guards run in this order, and all of them run:
///
/// 1. The linked issue exists, is trusted and is `awaiting merge`.
/// 2. The pull request is open, not a draft, on the base, from a `mintswarm/*` branch in this
///    repository (compared ignoring ASCII case), and has no `hold` label in any case.
/// 3. It is mergeable and does not conflict.
/// 4. The checks were read at the head.
/// 5. Each required CI check (`required_ci`) has a run by `github-actions`, each such run has
///    its suite among the commit's, every run of that suite is by `github-actions`, and every
///    suite with runs and every run completed with `success`; a `skipped` one passes only
///    outside the required CI checks' suites.
///    The keeper checks, the suites and runs by an App of the `merge` row, are skipped, but
///    for the runs its `required_checks` names.
/// 6. One page shows every status, and every status is `success`.
/// 7. No review thread is unresolved and no review is requested again.
/// 8. The approvals that count cover every approval group.
pub fn evaluate(facts: &Facts<'_>) -> Outcome {
    let mut reasons = Reasons::default();
    check_linked(facts, &mut reasons);
    check_pull(
        facts.repo,
        facts.base,
        facts.pull,
        BRANCH_PREFIX,
        &mut reasons,
    );
    reasons.push_if(facts.checks_at != &facts.pull.head, Reason::ChecksNotAtHead);
    check_runs(
        facts.runs,
        facts.suites,
        facts.merge,
        facts.required_ci,
        false,
        &mut reasons,
    );
    check_statuses(facts.statuses, &mut reasons);
    check_reviews(facts, &mut reasons);
    let collected = approvals::collect(facts);
    reasons.push_if(!collected.trusted, Reason::ApprovalsNotTrusted);
    if !collected.cover.covered {
        reasons.push(Reason::NotCovered);
        reasons.push_if(collected.shape_dropped, Reason::ShapeChanged);
    }
    Outcome {
        merge_ready: reasons.reasons.is_empty(),
        reasons: reasons.reasons,
        missing_ci: reasons.missing_ci,
        head: facts.pull.head.clone(),
        approvals: collected.approvals,
        cover: collected.cover,
        hints: approvals::hints(facts),
    }
}

/// Guard 1: the linked issue.
fn check_linked(facts: &Facts<'_>, reasons: &mut Reasons) {
    let linked = linked_issue(&facts.pull.branch)
        .and_then(|number| facts.linked.filter(|linked| linked.issue.number == number));
    let Some(linked) = linked else {
        reasons.push(Reason::NoLinkedIssue);
        return;
    };
    reasons.push_if(!linked.trusted, Reason::IssueUntrusted);
    reasons.push_if(
        linked.state != Some(AWAITING_MERGE),
        Reason::IssueNotAwaitingMerge,
    );
}

/// Guards 2 and 3: the pull request's own fields and its mergeability: open, not a draft, on
/// `base`, from a branch under `prefix` whose repository is `repo` (ignoring ASCII case), no
/// `hold` label in any case, mergeable and not conflicting.
pub(crate) fn check_pull(
    repo: &str,
    base: &BranchName,
    pull: &PullDetail,
    prefix: &str,
    reasons: &mut Reasons,
) {
    if pull.state != "open" {
        reasons.refuse(
            Reason::NotOpen,
            format!("the PR is {}, not open", pull.state),
        );
    }
    if pull.draft {
        reasons.refuse(Reason::Draft, "the PR is a draft");
    }
    if &pull.base != base {
        reasons.refuse(
            Reason::WrongBase,
            format!("the PR targets '{}', not {}", pull.base.0, base.0),
        );
    }
    if !pull.branch.0.starts_with(prefix) {
        reasons.refuse(
            Reason::NotFactoryBranch,
            format!(
                "the head branch '{}' is not a {prefix}* branch",
                pull.branch.0
            ),
        );
    }
    if !pull
        .head_repo
        .as_deref()
        .is_some_and(|head| head.eq_ignore_ascii_case(repo))
    {
        reasons.refuse(
            Reason::ForkHead,
            format!(
                "the head branch is in {}, not {repo}",
                pull.head_repo.as_deref().unwrap_or("a deleted repository")
            ),
        );
    }
    if pull
        .labels
        .iter()
        .any(|label| label.eq_ignore_ascii_case(HOLD_LABEL))
    {
        reasons.refuse(
            Reason::Hold,
            format!("the PR carries the {HOLD_LABEL} label"),
        );
    }
    match pull.mergeable {
        None => reasons.refuse(
            Reason::MergeabilityUnknown,
            "GitHub has not worked out whether the PR is mergeable",
        ),
        Some(false) => reasons.refuse(Reason::NotMergeable, "GitHub reports the PR not mergeable"),
        Some(true) => {}
    }
    if pull.mergeable_state.as_deref() == Some("dirty") {
        reasons.refuse(
            Reason::Conflict,
            format!("the PR conflicts with {}", base.0),
        );
    }
}

/// Whether a run, suite or status ended well: completed with `success`.
fn succeeded(status: Option<&str>, conclusion: Option<&str>) -> bool {
    status == Some("completed") && conclusion == Some("success")
}

/// Guard 5: the check runs and suites. Each name of `required_ci` must have a run by
/// `github-actions`, and each such run its suite among the commit's with every run of it by
/// `github-actions`; every suite with runs and every run must have completed with `success`, a
/// `skipped` one passing only outside the suites of those runs. With an empty `required_ci` no
/// particular run is required, and `skipped` passes everywhere. With `glossary`, a completed,
/// successful `glossary` run by `github-actions` is needed too.
///
/// The reasons keep guard order whatever the list's order: the presence of every name is
/// checked first, then, run by run, the suites of the named runs and the runs in them.
///
/// The keeper checks are skipped: a suite by an App of `merge.apps` is not judged, nor is a
/// run by one of those Apps whose name `merge.required_checks` does not hold. A listed run is
/// judged like any other, and a listed name with no run passes.
pub(crate) fn check_runs(
    runs: &[CheckRun],
    suites: &[CheckSuite],
    merge: &ActionTrust,
    required_ci: &[String],
    glossary: bool,
    reasons: &mut Reasons,
) {
    let by_actions = |run: &&CheckRun| run.app.as_deref() == Some(ACTIONS_APP);
    if glossary
        && !runs.iter().filter(by_actions).any(|run| {
            run.name == glossary::GLOSSARY_CHECK
                && succeeded(Some(&run.status), run.conclusion.as_deref())
        })
    {
        reasons.refuse(
            Reason::NoGlossaryCheck,
            format!(
                "no completed, successful {} check run by {ACTIONS_APP}",
                glossary::GLOSSARY_CHECK
            ),
        );
    }
    let named: Vec<&CheckRun> = runs
        .iter()
        .filter(by_actions)
        .filter(|run| required_ci.contains(&run.name))
        .collect();
    for name in required_ci {
        if !named.iter().any(|run| &run.name == name) {
            reasons.refuse(
                Reason::NoRequiredCiCheck,
                format!("no {name} check run by {ACTIONS_APP}"),
            );
            reasons.missing_ci.push(name.clone());
        }
    }
    let protected_suites: Vec<Option<u64>> = named.iter().map(|run| run.suite).collect();
    for named_run in &named {
        let Some(suite) = named_run
            .suite
            .filter(|id| suites.iter().any(|suite| suite.id == *id))
        else {
            reasons.refuse(
                Reason::RequiredCiSuiteMissing,
                format!(
                    "the check suite {} of {} is not among the commit's check suites",
                    named_run
                        .suite
                        .map_or_else(|| "none".to_owned(), |id| id.to_string()),
                    named_run.name
                ),
            );
            continue;
        };
        for run in runs
            .iter()
            .filter(|run| run.suite == Some(suite) && run.app.as_deref() != Some(ACTIONS_APP))
        {
            reasons.refuse(
                Reason::ForeignRequiredCiRun,
                format!(
                    "the check run {} in check suite {suite} is by {}, not {ACTIONS_APP}",
                    run.name,
                    run.app.as_deref().unwrap_or("no App")
                ),
            );
        }
    }
    let skipped_outside = |conclusion: Option<&str>, suite: Option<u64>| {
        conclusion == Some("skipped") && !protected_suites.contains(&suite)
    };
    for suite in suites.iter().filter(|suite| {
        suite.latest_check_runs_count > 0 && !is_keeper_app(suite.app.as_deref(), &merge.apps)
    }) {
        let label = format!(
            "the check suite {} of {}",
            suite.id,
            suite.app.as_deref().unwrap_or("no App")
        );
        if suite.status.as_deref() != Some("completed") {
            reasons.refuse(
                Reason::SuiteNotSucceeded,
                format!(
                    "{label} is {}, not completed",
                    suite.status.as_deref().unwrap_or("of no status")
                ),
            );
        } else if !succeeded(suite.status.as_deref(), suite.conclusion.as_deref())
            && !skipped_outside(suite.conclusion.as_deref(), Some(suite.id))
        {
            reasons.refuse(
                Reason::SuiteNotSucceeded,
                format!(
                    "{label} concluded {}, not success",
                    suite.conclusion.as_deref().unwrap_or("nothing")
                ),
            );
        }
    }
    for run in runs.iter().filter(|run| {
        !skips_keeper_check(
            run.app.as_deref(),
            &run.name,
            &merge.apps,
            &merge.required_checks,
        )
    }) {
        if run.status != "completed" {
            reasons.refuse(
                Reason::RunNotSucceeded,
                format!(
                    "the check run {} is {}, not completed",
                    run.name, run.status
                ),
            );
        } else if !succeeded(Some(&run.status), run.conclusion.as_deref())
            && !skipped_outside(run.conclusion.as_deref(), run.suite)
        {
            reasons.refuse(
                Reason::RunNotSucceeded,
                format!(
                    "the check run {} concluded {}, not success",
                    run.name,
                    run.conclusion.as_deref().unwrap_or("nothing")
                ),
            );
        }
    }
}

/// Guard 6: the commit statuses: one page shows them all, and every one is `success`.
pub(crate) fn check_statuses(combined: &CombinedStatus, reasons: &mut Reasons) {
    let listed = u64::try_from(combined.statuses.len()).unwrap_or(u64::MAX);
    if combined.total_count > STATUS_PAGE || combined.total_count > listed {
        reasons.refuse(
            Reason::TooManyStatuses,
            format!(
                "the commit has {} statuses, more than one page of {STATUS_PAGE} shows",
                combined.total_count
            ),
        );
    }
    for status in &combined.statuses {
        if status.conclusion.as_deref() != Some("success") {
            reasons.refuse(
                Reason::StatusNotSucceeded,
                format!(
                    "the status {} is {}, not success",
                    status.name,
                    status.conclusion.as_deref().unwrap_or("pending")
                ),
            );
        }
    }
}

/// The thread guard: no review thread is unresolved.
pub(crate) fn check_threads(threads: &[ReviewThread], reasons: &mut Reasons) {
    let open = threads.iter().filter(|thread| !thread.resolved).count();
    if open > 0 {
        reasons.refuse(
            Reason::UnresolvedThreads,
            format!("{open} review thread(s) unresolved"),
        );
    }
}

/// Guard 7: unresolved threads and re-requested reviewers.
///
/// A requested user is pending again when they have an earlier `APPROVED` or
/// `CHANGES_REQUESTED` review; a first request, and any team request, does not block.
fn check_reviews(facts: &Facts<'_>, reasons: &mut Reasons) {
    check_threads(facts.threads, reasons);
    let rerequested = facts.requested.users.iter().any(|user| {
        facts.reviews.iter().any(|review| {
            review.author.0.eq_ignore_ascii_case(&user.0)
                && matches!(review.state.as_str(), "APPROVED" | "CHANGES_REQUESTED")
        })
    });
    reasons.push_if(rerequested, Reason::ReviewRerequested);
}
