//! One approvals evaluation of one issue from fresh reads: read, open the wait, judge, carry
//! out and log.
//!
//! 1. Read the issue with all its comments, and leave out those created before
//!    `approvals.since` ([`Settings::counts`]) by anyone but the plane's own logins.
//! 2. Read the `msw-state` value; an unset field is `none`, and the labels pair `awaiting
//!    approval` and `plan approved` is `plan approved`. A read error or a value state-sync would
//!    not evaluate stops the evaluation as failed, with no judgement.
//! 3. Open the wait: on a trusted issue, under [`ApprovalCause::Opened`], with a current
//!    package not decided yet, and from the lifecycle window (after `blocked` and up to
//!    `awaiting approval` in `tracker.state.options` order), set `awaiting approval` and assign
//!    the issue's owner for the package's kind; an unowned issue is assigned its root code
//!    owners, read from CODEOWNERS at the head of the work branch. An issue already `awaiting
//!    approval` is included, so a second run finishes an opening that failed after its value
//!    was written; a value, status or assignment already in place is not written again.
//! 4. A hand-set `plan approved`: on a trusted issue whose current package no plan approval
//!    record decides, the value goes to another record's target when one decides the package;
//!    a carried label sender that passes [`judge::judge_label`] has the package's listed
//!    artefacts checked and stored ([`write::check_and_store`]), then records the approval and
//!    runs the shared steps; a lasting fault in the check sets the value back with its reason;
//!    otherwise the value is set back with one set-back answer per current
//!    package, and under [`ApprovalCause::Opened`] the owner is assigned as on opening. The
//!    label and the open commands are taken in time order: when the owner's `approve`, `changes`
//!    or bare `reject` still to answer predates the label's delivery, the label is not judged, the value
//!    is set back, and the commands decide. A command by anyone else could never decide, and a
//!    `reject` naming a target stage decides nothing, so neither holds the label back. The
//!    delivery's time is when the plane received it, an upper bound on when the label was set.
//! 5. Only when [`judge::needs_approver`] says a person's `approve`, `changes` or `reject` is
//!    still to answer, or a label is judged, read the issue's owner up its parent chain, then the owner's
//!    role, or, on an unowned issue, the role of each person whose command or label is judged
//!    ([`judge::deciders`]); each is read once. Only when such a command is still to answer and the value the
//!    commands are judged with is not `awaiting approval`, read the `msw-state` history from the
//!    tracker's timeline ([`FieldHistory`]), so check 5 judges the value at each command's time.
//!    A failed history read fails the evaluation with nothing more written, and its job tries
//!    again.
//! 6. [`judge::judge`] every command comment, with the value steps 3 and 4 left and the history
//!    step 5 read. After a label's record, the commands are judged with that record among the
//!    comments and as the label found the issue, `awaiting approval`, so a later `approve`,
//!    `changes` or `reject` is refused as already decided (check 9).
//! 7. Carry out the verdicts in judging order, through [`write`](super::write): a fresh
//!    `approve` has its package's listed artefacts checked and stored first (check 12); then a
//!    fresh `approve`, `changes` or `reject` reacts `+1`, posts its record, the commit point, and
//!    runs the shared steps (`msw-state` and the status, the release of the plane's assignments,
//!    and for an approved or rejected plan the shadow line and the decision artefact); a refusal, a help or a near miss gets its
//!    one answer. A fresh decision whose value is outside the shared steps' window
//!    ([`write::in_window`]), a command posted while awaiting approval and judged later, runs
//!    the plan steps alone ([`write::plan_steps`]): no value, status or release. An `approve` refused by check 12 gets the refusal answer, and the pass stops
//!    there: the later commands are judged afresh by the next evaluation. A check that failed in
//!    a way that may clear fails the evaluation with nothing written, and its job tries again.
//! 8. With no fresh decision, the completion pass: when a record of the plane's own answers a
//!    command, or was made from a label, after the latest, current package, run the shared steps
//!    for it, so a crash between the record and its effects is finished. The shared steps run
//!    only while `msw-state` is `awaiting approval` or the decision's target, and the completion pass runs
//!    no plan steps outside that window.
//!
//! With a [`FactWriter`] and a reader of the item's stored facts ([`evaluate_with_facts`]), the
//! item's facts and, for an approved decomposition, the issue's parent are read once, for a
//! decision only: a fresh one after its check 12 and before its first write on the tracker (the
//! reaction, or a label's record), and a recorded one before the completion pass's steps. For a
//! fresh decision a read that fails fails the evaluation with nothing written, and its job tries
//! again. Once the steps
//! end, however they end, the decision, its wait, a decomposed root and the `state_changed` of
//! each value written are built (`facts::build`), so a record posted before a later failure
//! keeps its facts. The completion pass takes a record's decision again, so a record whose facts
//! a crash or a lapsed lease lost gets them; they are built only when the item's stored facts do
//! not hold the decision already. There a failed read fails nothing: the facts are unrecorded,
//! the steps run, and the next evaluation finds the record again.
//!
//! Each evaluation gives one JSON line. The number's `evaluate` job runs it after state-sync, so
//! the value it reads is the one state-sync left.

use std::collections::BTreeMap;

use mintswarm_config::{AWAITING_APPROVAL, BLOCKED, PLAN_APPROVED};
use mintswarm_domain::facts::Fact;
use mintswarm_domain::field::FieldChange;
use mintswarm_domain::hosting::RepoReads;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::{
    ArtifactReads, AssignmentReason, Assignments, CodeOwners, Collaborators, Comment, CommentEdits,
    Comments, FieldHistory, Fields, Issue, IssueType, Issues, LabelHistory, Login, Reactions,
    RepoRole, Statuses, is_bot,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_proto::otlp::Export;
use mintswarm_rules::approver::IssueOwner;
use mintswarm_rules::command::PackageKind;
use mintswarm_rules::render::decision::{self, Ruling};
use mintswarm_rules::render::message::Reason;
use serde_json::{Value, json};

use super::approver::{self, ApproverError, issue_owner};
use super::facts::{self, Fresh, Subject};
use super::judge::{
    self, Approver, Facts, Judged, Refusal, Verdict, latest_package, needs_approver, placed,
};
use super::trigger::{ApprovalCause, Sender};
use super::write::{self, Checked, Decided, Effects, Failed, target_of};
use crate::blob::BlobStore;
use crate::facts::ItemFacts;
use crate::state_sync::Settings;
use crate::state_sync::evaluate::CLOSED;
use crate::state_sync::queue::FactWriter;
use crate::tracker::{ReadFailure, is_eligible};

/// The name of the set-back reason when no one judged who set `plan approved`.
const UNREAD_SENDER: &str = "UnreadSender";

/// The name of the set-back reason when a command posted before the label decides instead.
const COMMAND_FIRST: &str = "CommandFirst";

/// Evaluates `issue`'s approvals for `cause`, with the sender of a `plan approved` label when
/// its delivery carried one, carries out its verdicts, and gives its JSON line:
///
/// - `evaluator` (`approvals`), `issue`, `cause` and `state`, the value first read;
/// - `context`, `package` and `sha256` of the latest package;
/// - `judged`: each `comment`, `author`, `verdict`, and `check` and `reason` on a refusal; an
///   `approve` refused by check 12, the bytes of a listed artefact, is `refused` with check 12,
///   and the commands after it are left out, since the pass stops there;
/// - `wrote`: the names of the steps that wrote, in order (`store` once every listed artefact
///   was put into the blob store, `react`, `record`, `value`, `status`, `shadow`, `artifact`,
///   `answer`, `set_back` for the set-back answer posted, and `assign` for an assignment called,
///   whether or not it added anyone);
/// - `release_called`: whether the plane's assignments were released; it does not mean anyone
///   was removed;
/// - `event`: the decision's `job/v1` `Event` by its generated name (`EVENT_APPROVED`,
///   `EVENT_CHANGES_REQUESTED` or `EVENT_REJECT`) once its record, value, status, shadow line or artefact was written, else
///   `null`, and `approval_matches`, `true` with an event, else `null`; opening the wait and a
///   set-back log no event; lines logged before the generated names keep `approved` or `reject`
///   as written;
/// - `outcome`: `judged`; `skipped` when the issue is closed, with nothing read past the issue
///   and nothing written; `deferred` when the value left the window before its write, logged
///   and not tried again; or `failed`, when a read or write failed or a step could not be done,
///   such as an opening with no owner to assign; with a `detail` on a deferral or failure, and
///   on a pass that stopped at a check-12 refusal;
/// - `history`: the `msw-state` history check 5 judged with: `not_read` when it was not needed,
///   `placed` when it was read and its replay reads as the value judged, and `incomplete` when it
///   was read and does not, so check 5 judged the current value;
/// - `retry`: `true` when a read, a write or the blob store failed in a way that may clear
///   ([`ReadFailure::may_clear`]), so the `evaluate` job is tried again and finishes what is
///   left. A refusal and an item not found are lasting, of a write as of a read, as are an
///   unconfigured value and a labels conflict. It is also `false`, whatever failed, where the
///   next evaluation would not take the step up: the status repair after a set-back, unless the
///   cause is [`ApprovalCause::Opened`] and the latest package is current, and a late decision's
///   plan steps;
/// - `facts`: `off`, since this form builds no fact; [`evaluate_with_facts`] gives the facts'
///   summary there.
///
/// `blobs` is where the canonical bytes of an approval's listed artefacts are put.
/// `work_branch` is the branch whose head CODEOWNERS is read at for the root code owners of an
/// unowned issue; with none, opening an unowned issue's wait assigns no one.
pub async fn evaluate<T, B>(
    tracker: &T,
    blobs: &B,
    settings: &Settings,
    work_branch: Option<&BranchName>,
    issue: IssueNumber,
    cause: ApprovalCause,
    label: Option<&Sender>,
) -> Value
where
    T: Issues
        + Fields
        + Collaborators
        + Statuses
        + Comments
        + Assignments
        + Reactions
        + CommentEdits
        + ArtifactReads
        + FieldHistory
        + LabelHistory
        + CodeOwners
        + RepoReads,
    T::Error: ReadFailure,
    B: BlobStore,
{
    evaluate_with_facts(
        tracker,
        blobs,
        settings,
        work_branch,
        issue,
        cause,
        label,
        None,
        None,
    )
    .await
    .0
}

/// [`evaluate`], with the facts of what it decided and wrote: written by `writer`, over the
/// item's stored facts `item_facts` reads, as the module doc describes. The line's `facts` is
/// `off` without a writer, and otherwise the summary `facts::build`
/// gives: `decision`, `wait`, `root` and `state_changed`. Without a reader a fresh decision's
/// facts are `unrecorded`, as `no item facts reader`.
///
/// The facts come back beside the line, whatever the line's outcome and `retry`, for the
/// caller to append in the job's completion or failure.
#[expect(
    clippy::too_many_arguments,
    reason = "the evaluation's inputs and the facts' writer and reader"
)]
pub async fn evaluate_with_facts<T, B>(
    tracker: &T,
    blobs: &B,
    settings: &Settings,
    work_branch: Option<&BranchName>,
    issue: IssueNumber,
    cause: ApprovalCause,
    label: Option<&Sender>,
    writer: Option<&FactWriter>,
    item_facts: Option<&dyn ItemFacts>,
) -> (Value, Vec<Export>)
where
    T: Issues
        + Fields
        + Collaborators
        + Statuses
        + Comments
        + Assignments
        + Reactions
        + CommentEdits
        + ArtifactReads
        + FieldHistory
        + LabelHistory
        + CodeOwners
        + RepoReads,
    T::Error: ReadFailure,
    B: BlobStore,
{
    let mut line = json!({
        "evaluator": "approvals",
        "issue": issue.0,
        "cause": cause.as_str(),
        "state": Value::Null,
        "context": Value::Null,
        "package": Value::Null,
        "sha256": Value::Null,
        "judged": [],
        "wrote": [],
        "release_called": false,
        "event": Value::Null,
        "approval_matches": Value::Null,
        "outcome": "judged",
        "detail": Value::Null,
        "history": "not_read",
        "retry": false,
        "facts": "off",
    });
    let mut effects = Effects::default();
    let mut stored = Stored {
        writer,
        reader: item_facts,
        subject: None,
        read: None,
        parent: None,
    };
    let result = run(
        tracker,
        blobs,
        settings,
        work_branch,
        issue.clone(),
        cause,
        label,
        &mut line,
        &mut effects,
        &mut stored,
    )
    .await;
    line["wrote"] = effects.wrote.clone().into();
    line["release_called"] = effects.release_called.into();
    if let Some(event) = effects.event {
        line["event"] = event.as_str_name().into();
        line["approval_matches"] = true.into();
    }
    let mut exports = Vec::new();
    if let Some(writer) = writer {
        let built = stored.build(writer, &issue, &effects);
        line["facts"] = built.summary;
        exports = built.exports;
    }
    let mut failures = effects.failures;
    if let Err(failed) = result {
        line["retry"] = failed.retry.into();
        failures.push(failed.detail);
    }
    if !failures.is_empty() {
        line["outcome"] = "failed".into();
        line["detail"] = failures.join("; ").into();
    } else if let Some(detail) = effects.deferred {
        line["outcome"] = "deferred".into();
        line["detail"] = detail.into();
    }
    (line, exports)
}

/// The issue as the facts' subject: what the evaluation read of it.
struct Read {
    kind: Option<IssueType>,
    labels: Vec<String>,
    created_at: Option<String>,
}

/// The facts' writer and the reader of the item's stored facts, with what was read: the issue,
/// once its read succeeded, and the item's facts, once a fresh decision needed them.
struct Stored<'a> {
    writer: Option<&'a FactWriter>,
    reader: Option<&'a dyn ItemFacts>,
    subject: Option<Read>,
    /// The item's facts as read, or why the read failed; `None` until read, and never read
    /// without a writer, a reader and an item.
    read: Option<Result<Vec<Fact>, String>>,
    /// The issue's parent as read, or why the read failed, for an approved decomposition's
    /// root; `None` until read.
    parent: Option<Result<Option<IssueNumber>, String>>,
}

impl Stored<'_> {
    /// `read` as the facts' subject of `issue`.
    fn subject<'a>(read: &'a Read, issue: &'a IssueNumber) -> Subject<'a> {
        Subject {
            issue,
            kind: read.kind,
            labels: &read.labels,
            created_at: read.created_at.as_deref(),
        }
    }

    /// Reads what the facts of a fresh decision of `kind` and `ruling` on `issue` need, as
    /// [`Stored::gather`] does. A read that fails is a failure tried again, with nothing written on
    /// the tracker yet.
    async fn ensure<T>(
        &mut self,
        tracker: &T,
        issue: &IssueNumber,
        kind: PackageKind,
        ruling: Ruling,
    ) -> Result<(), Failed>
    where
        T: Collaborators,
        T::Error: ReadFailure,
    {
        self.gather(tracker, issue, kind, ruling).await;
        for (step, read) in [
            (
                "item facts read",
                self.read.as_ref().map(|read| read.as_ref().err()),
            ),
            (
                "parent read",
                self.parent.as_ref().map(|read| read.as_ref().err()),
            ),
        ] {
            if let Some(Some(error)) = read {
                return Err(Failed {
                    detail: format!("{step}: {error}"),
                    retry: true,
                });
            }
        }
        Ok(())
    }

    /// Reads what the facts of a decision of `kind` and `ruling` on `issue` need, each once and
    /// only with a writer and an item to key them by: the item's stored facts, with a reader,
    /// and, for an approved decomposition, the issue's parent, unless the facts read failed. A
    /// failed read is kept, for [`Stored::ensure`] to fail on or, for a recorded decision, for
    /// its facts to be unrecorded with.
    async fn gather<T>(
        &mut self,
        tracker: &T,
        issue: &IssueNumber,
        kind: PackageKind,
        ruling: Ruling,
    ) where
        T: Collaborators,
        T::Error: ReadFailure,
    {
        let (Some(writer), Some(subject)) = (self.writer, &self.subject) else {
            return;
        };
        let Ok(item) = facts::item(writer, &Self::subject(subject, issue)) else {
            return;
        };
        if let (Some(reader), None) = (self.reader, &self.read) {
            self.read = Some(reader.item_facts(item.key()).await);
        }
        if matches!(self.read, Some(Err(_))) {
            return;
        }
        if (kind, ruling) == (PackageKind::Decomposition, Ruling::Approved) && self.parent.is_none()
        {
            self.parent = Some(
                tracker
                    .read_parent(issue.clone())
                    .await
                    .map(|parent| parent.map(|parent| parent.number))
                    .map_err(|error| error.to_string()),
            );
        }
    }

    /// The facts of `effects` on `issue`, written by `writer`, over what [`Stored::ensure`]
    /// read.
    fn build(
        &self,
        writer: &FactWriter,
        issue: &IssueNumber,
        effects: &Effects,
    ) -> facts::ApprovalFacts {
        let unread = Read {
            kind: None,
            labels: Vec::new(),
            created_at: None,
        };
        let subject = Self::subject(self.subject.as_ref().unwrap_or(&unread), issue);
        let fresh = effects.fresh.as_ref();
        let parent = if fresh.is_some_and(facts::wants_root) {
            self.parent
                .clone()
                .unwrap_or_else(|| Err("the parent was not read".to_owned()))
        } else {
            Ok(None)
        };
        let stored = match (self.reader, &self.read) {
            (None, _) => None,
            (Some(_), Some(read)) => Some(read.clone()),
            (Some(_), None) => Some(Err("the item's facts were not read".to_owned())),
        };
        facts::build(
            writer,
            &subject,
            fresh,
            stored,
            parent,
            &effects.transitions,
        )
    }
}

/// The issue's owner and the roles judged with, each read once, at its first need.
#[derive(Default)]
struct Reads {
    /// The owner: `None` until read, then `Some(None)` when the parent chain gives none.
    owner: Option<Option<IssueOwner>>,
    /// The roles read so far, by login as given.
    roles: BTreeMap<Login, RepoRole>,
}

impl Reads {
    /// The owner of `issue`, read on the first call.
    async fn owner<T: Collaborators<Error: ReadFailure>>(
        &mut self,
        tracker: &T,
        issue: &Issue,
    ) -> Result<Option<IssueOwner>, Failed> {
        if self.owner.is_none() {
            self.owner = Some(match issue_owner(tracker, issue).await {
                Ok(owner) => Some(owner),
                Err(ApproverError::Owner(_) | ApproverError::NoAssignee { .. }) => None,
                Err(ApproverError::Tracker(error)) => {
                    return Err(Failed::tracker("owner read", &error));
                }
            });
        }
        Ok(self.owner.clone().flatten())
    }

    /// Reads `login`'s role, unless it was read before.
    async fn role<T: Collaborators<Error: ReadFailure>>(
        &mut self,
        tracker: &T,
        login: &Login,
    ) -> Result<(), Failed> {
        if !self.roles.contains_key(login) {
            let role = tracker
                .read_permission(login.clone())
                .await
                .map_err(|error| Failed::tracker("role read", &error))?;
            self.roles.insert(login.clone(), role);
        }
        Ok(())
    }

    /// The owner of `issue` and the roles the judge needs, each read on its first need: the
    /// owner's, or, on an unowned issue, each of `people`'s. `None` when the parent chain gives
    /// no owner, and then no role is read.
    async fn approver<T: Collaborators<Error: ReadFailure>>(
        &mut self,
        tracker: &T,
        issue: &Issue,
        people: &[Login],
    ) -> Result<Option<IssueOwner>, Failed> {
        let Some(owner) = self.owner(tracker, issue).await? else {
            return Ok(None);
        };
        match &owner {
            IssueOwner::Person(login) => self.role(tracker, login).await?,
            IssueOwner::Unowned => {
                for login in people {
                    self.role(tracker, login).await?;
                }
            }
        }
        Ok(Some(owner))
    }
}

/// The judge's view of the owner [`Reads::approver`] gave, with the roles it read.
fn approver_of<'a>(
    owner: Option<&'a IssueOwner>,
    roles: &'a BTreeMap<Login, RepoRole>,
) -> Approver<'a> {
    match owner {
        None => Approver::NoOwner,
        Some(IssueOwner::Person(login)) => Approver::Owner {
            login,
            role: roles.get(login).copied().unwrap_or(RepoRole::NoAccess),
        },
        Some(IssueOwner::Unowned) => Approver::Unowned { roles },
    }
}

/// The assignment reason of a package of `kind`.
fn reason_of(kind: PackageKind) -> AssignmentReason {
    match kind {
        PackageKind::Plan => AssignmentReason::Plan,
        PackageKind::Design => AssignmentReason::Design,
        PackageKind::Decomposition => AssignmentReason::Decomposition,
    }
}

/// Whether `value` is in the lifecycle window the wait opens from: strictly after `blocked`
/// and up to `awaiting approval` by position in `tracker.state.options`.
fn opens_from(settings: &Settings, value: &str) -> bool {
    let position = |name: &str| {
        settings
            .state
            .options
            .iter()
            .position(|option| option.name == name)
    };
    match (
        position(BLOCKED),
        position(value),
        position(AWAITING_APPROVAL),
    ) {
        (Some(blocked), Some(value), Some(awaiting)) => blocked < value && value <= awaiting,
        _ => false,
    }
}

/// Assigns `issue`'s owner for a package of `kind`, or, when it is unowned, its root code
/// owners at the head of `work_branch`; with no owner, or unowned with no work branch or no
/// root code owners, assigns no one and records the failure, which is lasting.
async fn assign_owner<T>(
    tracker: &T,
    issue: &Issue,
    reads: &mut Reads,
    work_branch: Option<&BranchName>,
    kind: PackageKind,
    effects: &mut Effects,
) -> Result<(), Failed>
where
    T: Collaborators + Assignments + CodeOwners + RepoReads,
    T::Error: ReadFailure,
{
    const NO_OWNER: &str = "no owner to assign";
    let Some(owner) = reads.owner(tracker, issue).await? else {
        effects.failures.push(NO_OWNER.to_owned());
        return Ok(());
    };
    let base = match (&owner, work_branch) {
        (IssueOwner::Unowned, Some(branch)) => Some(
            tracker
                .branch_head(branch)
                .await
                .map_err(|error| Failed::tracker("work branch head read", &error))?,
        ),
        _ => None,
    };
    match approver::assign_owner(tracker, issue, Some(owner), base, reason_of(kind)).await {
        Ok(_) => {}
        Err(ApproverError::NoAssignee { .. }) => {
            effects.failures.push(NO_OWNER.to_owned());
            return Ok(());
        }
        Err(ApproverError::Tracker(error)) => return Err(Failed::tracker("assignment", &error)),
        Err(error @ ApproverError::Owner(_)) => return Err(format!("assignment: {error}").into()),
    }
    effects.wrote.push("assign");
    Ok(())
}

/// The evaluation's steps, filling `line`; an error is the failure that stopped it.
#[expect(
    clippy::too_many_arguments,
    reason = "the evaluation's inputs and the line and effects it fills"
)]
async fn run<T, B>(
    tracker: &T,
    blobs: &B,
    settings: &Settings,
    work_branch: Option<&BranchName>,
    issue: IssueNumber,
    cause: ApprovalCause,
    label: Option<&Sender>,
    line: &mut Value,
    effects: &mut Effects,
    stored: &mut Stored<'_>,
) -> Result<(), Failed>
where
    T: Issues
        + Fields
        + Collaborators
        + Statuses
        + Comments
        + Assignments
        + Reactions
        + CommentEdits
        + ArtifactReads
        + FieldHistory
        + LabelHistory
        + CodeOwners
        + RepoReads,
    T::Error: ReadFailure,
    B: BlobStore,
{
    let read = tracker
        .read_issue(issue.clone(), None)
        .await
        .map_err(|error| Failed::tracker("issue read", &error))?;
    stored.subject = Some(Read {
        kind: read.issue.issue_type,
        labels: read.issue.labels.clone(),
        created_at: read.created_at.clone(),
    });
    if !read.issue.state.eq_ignore_ascii_case("open") {
        line["outcome"] = "skipped".into();
        line["detail"] = CLOSED.into();
        return Ok(());
    }
    let (first, _) = write::read_value(tracker, &settings.state, &issue).await?;
    line["state"] = first.as_str().into();

    let self_logins = settings.self_logins();
    let counted: Vec<Comment> = read
        .comments
        .iter()
        .filter(|comment| settings.counts(comment))
        .cloned()
        .collect();
    let comments = &counted;
    let package = latest_package(comments, &self_logins);
    if let Some(package) = &package {
        line["context"] = package.kind.noun().into();
        line["package"] = package.comment.url.as_str().into();
        line["sha256"] = package.sha256.clone().into();
    }
    let current = package.as_ref().filter(|package| package.sha256.is_some());
    let trusted = is_eligible(tracker, &settings.trust, &read.issue)
        .await
        .map_err(|error| Failed::tracker("label setter read", &error))?;
    let mut reads = Reads::default();
    // The value the evaluation carries on with: the first read, then each step's write.
    let mut state = first.clone();
    // The record a label's sender passed with, which the commands are then judged against.
    let mut label_record = None;

    // Opening the wait.
    if cause == ApprovalCause::Opened
        && trusted
        && let Some(package) = current
        && judge::decided(comments, &self_logins).is_none()
        && opens_from(settings, &state)
    {
        let in_window = |value: &str| value == first || value == AWAITING_APPROVAL;
        if !write::set_value(
            tracker,
            settings,
            &issue,
            AWAITING_APPROVAL,
            &in_window,
            None,
            effects,
        )
        .await?
        {
            return Ok(());
        }
        assign_owner(
            tracker,
            &read.issue,
            &mut reads,
            work_branch,
            package.kind,
            effects,
        )
        .await?;
        AWAITING_APPROVAL.clone_into(&mut state);
    }

    // A hand-set `plan approved`.
    if trusted && state == PLAN_APPROVED && !judge::plan_approved_recorded(comments, &self_logins) {
        let hand_set = |value: &str| value == PLAN_APPROVED;
        if let Some((kind, ruling)) = judge::decided(comments, &self_logins) {
            let target = target_of(kind, ruling);
            if !write::set_value(tracker, settings, &issue, target, &hand_set, None, effects)
                .await?
            {
                return Ok(());
            }
            target.clone_into(&mut state);
        } else {
            let reason = match label {
                None => Some(Reason::new(UNREAD_SENDER)),
                Some(sender) => {
                    let mut people = judge::deciders(comments, &self_logins);
                    if !sender.is_bot
                        && !is_bot(&sender.login.0, None)
                        && !people.contains(&sender.login)
                    {
                        people.push(sender.login.clone());
                    }
                    let owner = reads.approver(tracker, &read.issue, &people).await?;
                    let approver = approver_of(owner.as_ref(), &reads.roles);
                    let facts = Facts {
                        issue: &read.issue,
                        comments,
                        trusted,
                        approver,
                        state: &state,
                        history: None,
                        actions: &settings.actions,
                        self_logins: &self_logins,
                    };
                    let first =
                        judge::decision_before(comments, &self_logins, &approver, &sender.at);
                    match judge::judge_label(&facts, sender).map_err(|error| error.to_string())? {
                        _ if first => Some(Reason::new(COMMAND_FIRST)),
                        Err(refusal) => Some(refusal.named()),
                        Ok(binding) => match write::check_and_store(
                            tracker,
                            blobs,
                            &issue,
                            &binding.entries,
                            effects,
                        )
                        .await
                        {
                            Checked::Refused(reason) => Some(reason.named()),
                            Checked::Failed(failed) => return Err(failed),
                            Checked::Stored => {
                                let package = comments
                                    .iter()
                                    .find(|comment| comment.id == binding.package_id)
                                    .ok_or_else(|| {
                                        format!("package comment {} not found", binding.package_id)
                                    })?;
                                stored
                                    .ensure(tracker, &issue, binding.kind, Ruling::Approved)
                                    .await?;
                                let record = write::post_record(
                                    tracker,
                                    &issue,
                                    None,
                                    &sender.login,
                                    &sender.at,
                                    Ruling::Approved,
                                    &binding,
                                    "",
                                    effects,
                                )
                                .await?;
                                effects.fresh = Some(Fresh {
                                    kind: binding.kind,
                                    ruling: Ruling::Approved,
                                    url: record.url.clone(),
                                    time: record.created_at.clone(),
                                    actor: sender.login.clone(),
                                    package_url: binding.package_url.clone(),
                                    recovered: false,
                                });
                                let decided = Decided {
                                    kind: binding.kind,
                                    ruling: Ruling::Approved,
                                    package,
                                    command_id: None,
                                    approver: Some((sender.login.clone(), sender.at.clone())),
                                    record_url: record.url.clone(),
                                    decision: write::decision_of(&record.body),
                                    delegated: false,
                                };
                                write::complete(
                                    tracker, settings, &issue, comments, &state, &decided, effects,
                                )
                                .await?;
                                if effects.deferred.is_some() {
                                    return Ok(());
                                }
                                label_record = Some(record);
                                None
                            }
                        },
                    }
                }
            };
            if let Some(reason) = reason {
                let answered = current.map(|package| package.comment);
                if !write::set_back(
                    tracker, settings, &issue, comments, answered, &reason, effects,
                )
                .await
                .map_err(|failed| {
                    // Only an opening, which needs a current package, goes on from `awaiting
                    // approval`, so no other evaluation repairs the status after it was written.
                    let opens = cause == ApprovalCause::Opened && current.is_some();
                    if !opens && effects.wrote.contains(&"value") {
                        failed.lasting()
                    } else {
                        failed
                    }
                })? {
                    return Ok(());
                }
                AWAITING_APPROVAL.clone_into(&mut state);
                if cause == ApprovalCause::Opened
                    && let Some(package) = current
                {
                    assign_owner(
                        tracker,
                        &read.issue,
                        &mut reads,
                        work_branch,
                        package.kind,
                        effects,
                    )
                    .await?;
                }
            }
        }
    }

    // After a label's record, the commands see it, and are judged as the label found the issue.
    let with_record: Vec<_>;
    let (seen, judged_state) = match label_record {
        Some(record) => {
            with_record = comments.iter().cloned().chain([record]).collect();
            (with_record.as_slice(), AWAITING_APPROVAL)
        }
        None => (comments.as_slice(), state.as_str()),
    };
    let needed = needs_approver(seen, &self_logins);
    let owner = if needed {
        let people = judge::deciders(seen, &self_logins);
        Some(reads.approver(tracker, &read.issue, &people).await?)
    } else {
        None
    };
    let history: Option<Vec<FieldChange>> = if needed && judged_state != AWAITING_APPROVAL {
        let changes = tracker
            .read_field_history(issue.clone(), &settings.state.field_ref())
            .await
            .map_err(|error| Failed::tracker("state history read", &error))?;
        line["history"] = if placed(&changes, judged_state) {
            "placed"
        } else {
            "incomplete"
        }
        .into();
        Some(changes)
    } else {
        None
    };
    let judged = judge::judge(&Facts {
        issue: &read.issue,
        comments: seen,
        trusted,
        approver: owner.as_ref().map_or(Approver::NotRead, |owner| {
            approver_of(owner.as_ref(), &reads.roles)
        }),
        state: judged_state,
        history: history.as_deref(),
        actions: &settings.actions,
        self_logins: &self_logins,
    })
    .map_err(|error| error.to_string())?;
    line["judged"] = judged.iter().map(judged_line).collect();

    let judged_all = &judged;
    let mut fresh = false;
    for (at, judged) in judged_all.iter().enumerate() {
        let (ruling, binding, note) = match &judged.verdict {
            Verdict::Approve { binding, note } => (Ruling::Approved, binding, note),
            Verdict::Changes { binding, note } => (Ruling::ChangesRequested, binding, note),
            Verdict::Reject { binding, note } => (Ruling::Rejected, binding, note),
            verdict => {
                write::answer(tracker, &issue, judged.comment, verdict, effects).await?;
                continue;
            }
        };
        fresh = true;
        let command = comments
            .iter()
            .find(|comment| comment.id == judged.comment)
            .ok_or_else(|| format!("command comment {} not found", judged.comment))?;
        let package = comments
            .iter()
            .find(|comment| comment.id == binding.package_id)
            .ok_or_else(|| format!("package comment {} not found", binding.package_id))?;
        if ruling == Ruling::Approved {
            match write::check_and_store(tracker, blobs, &issue, &binding.entries, effects).await {
                Checked::Stored => {}
                Checked::Refused(reason) => {
                    let refused = Verdict::Refused(Refusal::Bytes(reason));
                    let mut lines: Vec<Value> = judged_all[..at].iter().map(judged_line).collect();
                    lines.push(judged_line(&Judged {
                        verdict: refused.clone(),
                        ..judged.clone()
                    }));
                    line["judged"] = lines.into();
                    line["detail"] = format!(
                        "the pass stopped at comment {}, refused by check 12; the commands after \
                         it are judged by the next evaluation",
                        command.id
                    )
                    .into();
                    write::answer(tracker, &issue, command.id, &refused, effects).await?;
                    return Ok(());
                }
                Checked::Failed(failed) => return Err(failed),
            }
        }
        stored.ensure(tracker, &issue, binding.kind, ruling).await?;
        write::react(tracker, command.id, effects).await?;
        let record = write::post_record(
            tracker,
            &issue,
            Some(command.id),
            &command.author,
            &command.created_at,
            ruling,
            binding,
            note,
            effects,
        )
        .await?;
        effects.fresh = Some(Fresh {
            kind: binding.kind,
            ruling,
            url: command.url.clone(),
            time: command.created_at.clone(),
            actor: command.author.clone(),
            package_url: binding.package_url.clone(),
            recovered: false,
        });
        let decided = Decided {
            kind: binding.kind,
            ruling,
            package,
            command_id: Some(command.id),
            approver: Some((command.author.clone(), command.created_at.clone())),
            decision: write::decision_of(&record.body),
            record_url: record.url,
            delegated: false,
        };
        if write::in_window(&state, decided.kind, ruling) {
            write::complete(
                tracker, settings, &issue, comments, &state, &decided, effects,
            )
            .await?;
            if effects.deferred.is_some() {
                return Ok(());
            }
        } else {
            // A late decision: its record stands, and no value a later stage set is undone. The
            // completion pass keeps the window, so it would not finish these steps.
            write::plan_steps(tracker, settings, &issue, comments, &decided, effects)
                .await
                .map_err(Failed::lasting)?;
        }
    }
    if !fresh && let Some(decided) = write::recorded(comments, &self_logins) {
        // A record a crash or a lapsed lease left without its facts gets them now, unless the
        // item's stored facts hold its decision already. A failed read fails nothing: the
        // facts are unrecorded, and the next evaluation finds the record again.
        if let Some(again) = recovered(comments, &decided) {
            stored
                .gather(tracker, &issue, again.kind, again.ruling)
                .await;
            effects.fresh = Some(again);
        }
        write::complete(
            tracker, settings, &issue, comments, &state, &decided, effects,
        )
        .await?;
    }
    Ok(())
}

/// The decision of the record `decided` names, taken again for its facts: the command's URL
/// and `created_at`, or, for a label record, the record's own; the stable line's approver,
/// else the command's author. `None` for a record under a policy, or one whose command, record
/// or approver is not among `comments`.
fn recovered(comments: &[Comment], decided: &Decided<'_>) -> Option<Fresh> {
    if decided.delegated {
        return None;
    }
    let record = comments
        .iter()
        .find(|comment| comment.url == decided.record_url)?;
    let at = match decided.command_id {
        Some(id) => comments.iter().find(|comment| comment.id == id)?,
        None => record,
    };
    let actor = decision::decided_by(&record.body)
        .map(|(login, _)| login)
        .or_else(|| decided.approver.as_ref().map(|(login, _)| login.clone()))?;
    Some(Fresh {
        kind: decided.kind,
        ruling: decided.ruling,
        url: at.url.clone(),
        time: at.created_at.clone(),
        actor,
        package_url: decided.package.url.clone(),
        recovered: true,
    })
}

/// One judged comment in the line.
fn judged_line(judged: &Judged) -> Value {
    let mut out = json!({
        "comment": judged.comment,
        "author": judged.author.0,
        "verdict": match &judged.verdict {
            Verdict::Approve { .. } => "approve",
            Verdict::Changes { .. } => "changes",
            Verdict::Reject { .. } => "reject",
            Verdict::Refused(_) => "refused",
            Verdict::Help { .. } => "help",
            Verdict::Hint { .. } => "hint",
        },
    });
    if let Verdict::Refused(refusal) = &judged.verdict {
        out["check"] = refusal.check().into();
        out["reason"] = refusal.reason().into();
    }
    out
}
