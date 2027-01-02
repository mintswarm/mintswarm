//! The effects of a judged decision, design #548 §6.4, and the answers to the other commands.
//!
//! A fresh `approve`, `changes` or `reject` runs, in order:
//!
//! 1. for an approval only, [`check_and_store`]: each artefact the binding list names is read by
//!    its number, put in canonical form, and its sha256 compared with its entry's (check 12);
//!    only when every one matches is each canonical body put into the blob store under its
//!    sha256, before anything is written on the tracker. A mismatch, a listed number with no
//!    artefact on the issue (a read that fails as not found) and a put the store refuses are
//!    lasting: the command is answered with a refusal naming the entry, or a `plan approved`
//!    label set back with it, and nothing else is written. Any other read failure and a store
//!    failure fail the evaluation with nothing written on the tracker, and its `evaluate` job is
//!    tried again when the failure may clear. A changes request or a reject approves nothing, and
//!    is neither checked nor stored;
//! 2. [`react`]: `+1` on the command comment;
//! 3. [`post_record`]: the approval, changes or rejection record, keyed by its answer line, the
//!    commit point, which repeats the package's binding list. A record made from a `plan
//!    approved` label's sender answers no command, so it has no answer line and an empty note;
//!
//! then the shared steps [`complete`] runs:
//!
//! 4. `msw-state` set to the decision's target, read again just before the write, and the issue
//!    status repaired as state-sync's step 6 does;
//! 5. the assignments the plane's own logins made released;
//! 6. for an approved or rejected plan package with a Mode line only: the shadow record's
//!    maintainer decision line filled in shadow mode, and the maintainer's decision written into
//!    the `Plan approval decision` artefact. That artefact is located by the number in the record's `decision`
//!    entry ([`decision::bound`]), never by the Mode line's link, and its bytes, checked and
//!    stored in step 1 as they stood when the package was posted, are not checked again: it is
//!    read once, for the edit. A record without a `decision` entry, such as one posted before
//!    records carried a binding list, writes no artefact. The plan artefact is never edited. A
//!    changes request leaves both pending, since the revised plan gets a package of its own.
//!
//! Each `msw-state` write of step 4, of opening the wait and of a set-back that changes the value
//! is kept in [`Effects::transitions`], from the value read again to the value written, for the
//! approvals' `state_changed` facts; a write for a record whose stable line names a policy
//! ([`Decided::delegated`]) is marked so, and no fact is built for it.
//!
//! An evaluation with no fresh decision finds the record a crash may have left with
//! [`recorded`], and runs the shared steps for it. The shared steps run only inside a window,
//! [`in_window`]: while `msw-state` is `awaiting approval` or the decision's target, so nothing
//! a later stage set is undone; each is guarded by a read or is idempotent, so a step already
//! done writes nothing.
//!
//! A fresh decision outside the window, a command posted while the issue was `awaiting
//! approval` and judged after the value moved on, runs [`plan_steps`] only, step 6: its record
//! is posted, but the value, the status and the release stay inside the window. The completion
//! pass keeps the window, so a crash between a late record and its plan steps is not finished.
//!
//! A step that fails stops the evaluation with a [`Failed`], which says whether the failure may
//! clear ([`ReadFailure::may_clear`], for reads and writes alike). A failure that may clear has
//! the `evaluate` job tried again, and the second evaluation finishes what the first left: an
//! answered command is skipped, a recorded decision's shared steps run inside its window, and an
//! opening goes on from `awaiting approval`. A failure after which the next evaluation would not
//! take the step up is made lasting by the caller ([`Failed::lasting`]), so that a clean second
//! run does not hide it: the status repair after a set-back, and a late decision's plan steps.
//!
//! A refusal, a help and a near miss each get one answer, [`answer`], and no reaction.
//!
//! A `plan approved` that no record lets stand is put back by [`set_back`]: one set-back answer
//! per current package, then `msw-state` back to `awaiting approval`. [`approvals_value`] reads
//! the labels pair a label picker leaves, `awaiting approval` and `plan approved`, as
//! `plan approved`, and [`set_value`] resolves it to one label.

use std::fmt;
use std::time::SystemTime;

use mintswarm_config::AWAITING_APPROVAL;
use mintswarm_config::{NONE, PLAN_APPROVED, PLANNING, StateSettings};
use mintswarm_domain::field::{FieldError, FieldRead};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::records::{Decision, MaintainerDecision};
use mintswarm_domain::tracker::{
    ArtifactReads, Assignments, Comment, CommentEdits, Comments, Fields, Login, Reactions, Statuses,
};
use mintswarm_proto::job::v1;
use mintswarm_rules::binding::digest;
use mintswarm_rules::command::{BindingEntry, PackageKind};
use mintswarm_rules::output::canonical;
use mintswarm_rules::render::approval::{judged_decision, shadow_record_link};
use mintswarm_rules::render::decision::{
    self, ArtifactDecision, Marker, Record, Ruling, agrees, decide_artifact, decide_shadow,
};
use mintswarm_rules::render::message::{Messages, Reason};
use mintswarm_rules::template::RenderFault;

use super::facts::Fresh;
use super::judge::{Binding, Verdict, latest_package};
use crate::blob::{BlobStore, PutError};
use crate::state_sync::Settings;
use crate::state_sync::evaluate::{StatusError, Stop, repair_status, value_of};
use crate::tracker::{ReadFailure, ReadFailureKind};

/// What the evaluation's line records of the effects.
#[derive(Debug, Default)]
pub(crate) struct Effects {
    /// The names of the steps that wrote, in order; never `release`, which reports nothing.
    pub(crate) wrote: Vec<&'static str>,
    /// Whether [`Assignments::release`] was called, whether or not it removed anyone.
    pub(crate) release_called: bool,
    /// The decision's event, once its record, value, status, shadow line or artefact was
    /// written.
    pub(crate) event: Option<v1::Event>,
    /// The steps that could not be done and did not stop the sequence, each with its detail.
    pub(crate) failures: Vec<String>,
    /// Why the sequence was deferred: the value moved out of the window before its write.
    pub(crate) deferred: Option<String>,
    /// The `msw-state` writes that changed the value, in order.
    pub(crate) transitions: Vec<StateWrite>,
    /// The fresh decision whose record was posted, for its facts.
    pub(crate) fresh: Option<Fresh>,
}

/// One `msw-state` write that changed the value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StateWrite {
    /// The value replaced, as read again just before the write.
    pub(crate) from: String,
    /// The value written.
    pub(crate) to: String,
    /// When the write returned, on the process's clock.
    pub(crate) at: SystemTime,
    /// Whether it was written for a record decided under a policy, which gets no fact.
    pub(crate) delegated: bool,
}

/// A step's failure, which stops the evaluation.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Failed {
    /// What failed, for the line.
    pub(crate) detail: String,
    /// Whether it may clear and the next evaluation would take the step up, so the job is tried
    /// again.
    pub(crate) retry: bool,
}

impl Failed {
    /// The failure of the default template of the message `step` posts, which fails the step
    /// as a post that fails for good does.
    pub(crate) fn render(step: &str, fault: &RenderFault) -> Self {
        Self {
            detail: format!("{step} render: {fault}"),
            retry: false,
        }
    }

    /// The failure of the tracker call `step`, tried again when `error` may clear.
    pub(crate) fn tracker<E: ReadFailure + fmt::Display>(step: &str, error: &E) -> Self {
        Self {
            detail: format!("{step}: {error}"),
            retry: error.may_clear(),
        }
    }

    /// The same failure, not tried again.
    pub(crate) fn lasting(self) -> Self {
        Self {
            retry: false,
            ..self
        }
    }
}

/// A lasting failure with this detail.
impl From<String> for Failed {
    fn from(detail: String) -> Self {
        Self {
            detail,
            retry: false,
        }
    }
}

impl Effects {
    /// Records that `step` wrote for a decision ruled `ruling`.
    fn wrote(&mut self, step: &'static str, ruling: Option<Ruling>) {
        self.wrote.push(step);
        if let Some(ruling) = ruling {
            self.event = Some(event_of(ruling));
        }
    }
}

/// The job event of a decision.
fn event_of(ruling: Ruling) -> v1::Event {
    match ruling {
        Ruling::Approved => v1::Event::Approved,
        Ruling::ChangesRequested => v1::Event::ChangesRequested,
        Ruling::Rejected => v1::Event::Reject,
    }
}

/// The `msw-state` value a decision sets: `plan approved` for a plan approval, `planning` for a
/// design or decomposition approval and for every changes request, and `none` for every reject.
pub(crate) fn target_of(kind: PackageKind, ruling: Ruling) -> &'static str {
    match (ruling, kind) {
        (Ruling::Rejected, _) => NONE,
        (Ruling::ChangesRequested, _) => PLANNING,
        (Ruling::Approved, PackageKind::Plan) => PLAN_APPROVED,
        (Ruling::Approved, PackageKind::Design | PackageKind::Decomposition) => PLANNING,
    }
}

/// A decision to carry out: a fresh verdict's, or a record's [`recorded`] found.
#[derive(Clone, Debug)]
pub(crate) struct Decided<'a> {
    /// What the package asks to approve.
    pub(crate) kind: PackageKind,
    /// How it was decided.
    pub(crate) ruling: Ruling,
    /// The package comment, whose Mode line links the shadow record and the decision artefact.
    pub(crate) package: &'a Comment,
    /// The command comment the record answers; `None` for a record made from a label.
    pub(crate) command_id: Option<u64>,
    /// Who decided and when, in RFC 3339; `None` when the command comment is no longer among
    /// the comments read, or a label's record does not name them.
    pub(crate) approver: Option<(Login, String)>,
    /// The record comment's URL.
    pub(crate) record_url: String,
    /// The number of the record's `decision` entry, the artefact step 6 edits; `None` when the
    /// record lists none.
    pub(crate) decision: Option<u64>,
    /// Whether the record's stable line names a policy, as a judged-80 record's does: its
    /// writes get no fact.
    pub(crate) delegated: bool,
}

/// The number of the `decision` entry of the record `body`.
pub(crate) fn decision_of(body: &str) -> Option<u64> {
    decision::bound(body).and_then(|bound| bound.decision_number())
}

/// The order comments are taken in, as the judge takes them.
fn order(comment: &Comment) -> (&str, u64) {
    (comment.created_at.as_str(), comment.id)
}

/// Whether `login` is one of `self_logins`, compared ASCII case-insensitively, as the judge
/// compares them.
fn is_own(login: &Login, self_logins: &[Login]) -> bool {
    self_logins
        .iter()
        .any(|own| own.0.eq_ignore_ascii_case(&login.0))
}

/// The decision a record left for the latest package, for completion: only when the latest
/// package is current, and the latest decision record by one of `self_logins` answers a
/// command or is a label's plan approval, follows the package and has its kind. Otherwise nothing.
pub(crate) fn recorded<'a>(comments: &'a [Comment], self_logins: &[Login]) -> Option<Decided<'a>> {
    let package = latest_package(comments, self_logins)?;
    package.binding()?;
    let (record, kind, ruling, answer) = comments
        .iter()
        .filter(|comment| is_own(&comment.author, self_logins))
        .filter_map(|comment| match decision::read(&comment.body) {
            Some(Marker::Decision {
                kind,
                ruling,
                answer,
            }) => Some((comment, kind, ruling, answer)),
            _ => None,
        })
        .max_by(|a, b| order(a.0).cmp(&order(b.0)))?;
    if kind != package.kind || order(record) <= order(package.comment) {
        return None;
    }
    // A label makes plan approvals only.
    if answer.is_none() && (kind, ruling) != (PackageKind::Plan, Ruling::Approved) {
        return None;
    }
    Some(Decided {
        kind,
        ruling,
        package: package.comment,
        command_id: answer,
        approver: match answer {
            Some(id) => comments
                .iter()
                .find(|comment| comment.id == id)
                .map(|command| (command.author.clone(), command.created_at.clone())),
            None => decision::decided_by(&record.body),
        },
        record_url: record.url.clone(),
        decision: decision_of(&record.body),
        delegated: delegated(&record.body),
    })
}

/// Whether the record `body`'s stable line names a policy.
pub(crate) fn delegated(body: &str) -> bool {
    matches!(
        decision::decision_line(body),
        decision::Decided::Read(line) if line.policy.is_some()
    )
}

/// Why check 12 refuses a listed artefact: a lasting fault, which names the entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StoreRefusal {
    /// The entry names an artefact number the issue does not have.
    ArtefactMissing {
        /// The entry's kind.
        kind: String,
        /// The number it names.
        number: u64,
    },
    /// The artefact's canonical bytes do not have the sha256 the entry lists.
    DigestMismatch {
        /// The entry's kind.
        kind: String,
        /// The artefact's number.
        number: u64,
        /// The sha256 of the artefact's canonical bytes.
        actual: String,
        /// The sha256 the entry lists.
        listed: String,
    },
    /// The blob store refused the artefact.
    StoreRefused {
        /// The entry's kind.
        kind: String,
        /// The artefact's number.
        number: u64,
        /// The store's refusal.
        refusal: String,
    },
}

impl StoreRefusal {
    /// The refusal by its name, with the values its sentence names, as `reason.md` takes it.
    pub fn named(&self) -> Reason {
        match self {
            Self::ArtefactMissing { kind, number } => Reason::new("ArtefactMissing")
                .with("kind", kind.as_str())
                .with("number", *number),
            Self::DigestMismatch {
                kind,
                number,
                actual,
                listed,
            } => Reason::new("DigestMismatch")
                .with("kind", kind.as_str())
                .with("number", *number)
                .with("actual", actual.as_str())
                .with("listed", listed.as_str()),
            Self::StoreRefused {
                kind,
                number,
                refusal,
            } => Reason::new("StoreRefused")
                .with("kind", kind.as_str())
                .with("number", *number)
                .with("refusal", refusal.as_str()),
        }
    }
}

/// The reason as the evaluation report and the logs give it: the sentence the default
/// `reason.md` writes for [`StoreRefusal::named`].
impl fmt::Display for StoreRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&super::judge::said(&self.named()))
    }
}

/// What [`check_and_store`] found.
#[derive(Debug)]
pub(crate) enum Checked {
    /// Every listed artefact matched its entry and is stored.
    Stored,
    /// A lasting fault, answered with this reason, which names the entry.
    Refused(StoreRefusal),
    /// A read or a store that failed, which fails the evaluation.
    Failed(Failed),
}

/// Step 1: every artefact of `entries` read from `issue` by its number and put in canonical form,
/// every sha256 compared with its entry's, and only then each canonical body put into `blobs`.
/// Entries put before a refused put stay stored: they are kept by their own digest.
pub(crate) async fn check_and_store<T, B>(
    tracker: &T,
    blobs: &B,
    issue: &IssueNumber,
    entries: &[BindingEntry],
    effects: &mut Effects,
) -> Checked
where
    T: ArtifactReads,
    T::Error: ReadFailure,
    B: BlobStore,
{
    let mut bodies = Vec::with_capacity(entries.len());
    for entry in entries {
        let kind = entry.kind.as_str();
        let number = entry.number;
        match tracker.read_artifact(issue.clone(), number).await {
            Ok(artifact) => bodies.push(canonical(&artifact.body)),
            Err(error) if error.read_failure() == ReadFailureKind::NotFound => {
                return Checked::Refused(StoreRefusal::ArtefactMissing {
                    kind: kind.to_owned(),
                    number,
                });
            }
            Err(error) => {
                return Checked::Failed(Failed::tracker(
                    &format!("`{kind}` artefact {number} read"),
                    &error,
                ));
            }
        }
    }
    for (entry, body) in entries.iter().zip(&bodies) {
        let actual = digest(body.as_bytes());
        if actual != entry.sha256 {
            return Checked::Refused(StoreRefusal::DigestMismatch {
                kind: entry.kind.as_str().to_owned(),
                number: entry.number,
                actual,
                listed: entry.sha256.clone(),
            });
        }
    }
    for (entry, body) in entries.iter().zip(&bodies) {
        match blobs.put(&entry.sha256, body.as_bytes()).await {
            Ok(()) => {}
            Err(PutError::Refused(refusal)) => {
                return Checked::Refused(StoreRefusal::StoreRefused {
                    kind: entry.kind.as_str().to_owned(),
                    number: entry.number,
                    refusal: refusal.to_string(),
                });
            }
            Err(PutError::Store(error)) => {
                return Checked::Failed(Failed {
                    detail: format!(
                        "`{}` artefact {} store: {error}",
                        entry.kind.as_str(),
                        entry.number
                    ),
                    retry: true,
                });
            }
        }
    }
    effects.wrote("store", None);
    Checked::Stored
}

/// Step 2: `+1` on the command comment.
pub(crate) async fn react<T: Reactions<Error: ReadFailure>>(
    tracker: &T,
    comment: u64,
    effects: &mut Effects,
) -> Result<(), Failed> {
    tracker
        .react_plus_one(comment)
        .await
        .map_err(|error| Failed::tracker("reaction", &error))?;
    effects.wrote("react", None);
    Ok(())
}

/// Step 3: the record of the decision on `binding` by `approver` at `time`, answering the
/// command comment `answer`, or none for a label's record, with the binding's entries; gives the
/// record comment.
#[expect(
    clippy::too_many_arguments,
    reason = "each is one part of the record or the effects it adds to"
)]
pub(crate) async fn post_record<T: Comments<Error: ReadFailure>>(
    tracker: &T,
    issue: &IssueNumber,
    answer: Option<u64>,
    approver: &Login,
    time: &str,
    ruling: Ruling,
    binding: &Binding,
    note: &str,
    effects: &mut Effects,
) -> Result<Comment, Failed> {
    let body = decision::record(
        &Messages::builtin(),
        &Record {
            kind: binding.kind,
            ruling,
            answer,
            approver,
            time,
            package_url: &binding.package_url,
            sha256: &binding.sha256,
            entries: &binding.entries,
            note,
        },
    )
    .map_err(|fault| Failed::render("record", &fault))?
    .text;
    let record = tracker
        .post_comment(issue.clone(), body)
        .await
        .map_err(|error| Failed::tracker("record post", &error))?;
    effects.wrote("record", Some(ruling));
    Ok(record)
}

/// The one answer to a refused command, a help or a near miss; nothing for any other verdict.
pub(crate) async fn answer<T: Comments<Error: ReadFailure>>(
    tracker: &T,
    issue: &IssueNumber,
    comment: u64,
    verdict: &Verdict,
    effects: &mut Effects,
) -> Result<(), Failed> {
    let messages = Messages::builtin();
    let body = match verdict {
        Verdict::Refused(refusal) => refusal.answer(&messages, comment),
        Verdict::Help { context } => decision::help(&messages, comment, *context),
        Verdict::Hint { hint, context } => decision::hint(&messages, comment, hint, *context),
        Verdict::Approve { .. } | Verdict::Changes { .. } | Verdict::Reject { .. } => {
            return Ok(());
        }
    }
    .map_err(|fault| Failed::render("answer", &fault))?
    .text;
    tracker
        .post_comment(issue.clone(), body)
        .await
        .map_err(|error| Failed::tracker("answer post", &error))?;
    effects.wrote("answer", None);
    Ok(())
}

/// Whether `state` is in the window the shared steps of a `kind` decision ruled `ruling` run
/// in: `awaiting approval`, or the decision's target.
pub(crate) fn in_window(state: &str, kind: PackageKind, ruling: Ruling) -> bool {
    state == AWAITING_APPROVAL || state == target_of(kind, ruling)
}

/// Steps 4 to 6 for `decided`, only while `state`, the value the evaluation read, is in its
/// window. A tracker error stops the sequence and is its detail; a value that moved out of the
/// window before its write defers it.
pub(crate) async fn complete<T>(
    tracker: &T,
    settings: &Settings,
    issue: &IssueNumber,
    comments: &[Comment],
    state: &str,
    decided: &Decided<'_>,
    effects: &mut Effects,
) -> Result<(), Failed>
where
    T: Fields + Statuses + Assignments + CommentEdits + ArtifactReads,
    T::Error: ReadFailure,
{
    let target = target_of(decided.kind, decided.ruling);
    let window = |value: &str| in_window(value, decided.kind, decided.ruling);
    if !window(state) {
        return Ok(());
    }
    let before = effects.transitions.len();
    let set = set_value(
        tracker,
        settings,
        issue,
        target,
        &window,
        Some(decided.ruling),
        effects,
    )
    .await;
    for transition in &mut effects.transitions[before..] {
        transition.delegated = decided.delegated;
    }
    if !set? {
        return Ok(());
    }
    tracker
        .release(issue.clone())
        .await
        .map_err(|error| Failed::tracker("release", &error))?;
    effects.release_called = true;
    plan_steps(tracker, settings, issue, comments, decided, effects).await
}

/// Step 6 for `decided`: for a plan package with a Mode line only, the shadow line in shadow
/// mode and the decision artefact. Nothing for any other package, nor for a changes request.
pub(crate) async fn plan_steps<T>(
    tracker: &T,
    settings: &Settings,
    issue: &IssueNumber,
    comments: &[Comment],
    decided: &Decided<'_>,
    effects: &mut Effects,
) -> Result<(), Failed>
where
    T: CommentEdits + ArtifactReads,
    T::Error: ReadFailure,
{
    if decided.kind != PackageKind::Plan || decided.ruling == Ruling::ChangesRequested {
        return Ok(());
    }
    let body = decided.package.body.as_str();
    let Some(judged) = judged_decision(body) else {
        return Ok(());
    };
    if let Some(shadow) = shadow_record_link(body) {
        fill_shadow(
            tracker,
            &settings.self_logins(),
            comments,
            shadow,
            judged,
            decided,
            effects,
        )
        .await?;
    }
    write_artifact(tracker, issue, judged, decided, effects).await
}

/// The `msw-state` value of `read`, and whether it was the labels pair `awaiting approval` and
/// `plan approved`, in either order, which reads as `plan approved`. Any other read gives what
/// [`value_of`] gives.
pub(crate) fn approvals_value(
    read: Result<FieldRead, FieldError>,
    state: &StateSettings,
) -> Result<(String, bool), Stop> {
    if let Ok(FieldRead::Conflict(values)) = &read {
        let mut names: Vec<&str> = values.iter().map(|value| value.name.as_str()).collect();
        names.sort_unstable();
        if names == [AWAITING_APPROVAL, PLAN_APPROVED] {
            return Ok((PLAN_APPROVED.to_owned(), true));
        }
    }
    value_of(read, state).map(|value| (value, false))
}

/// Reads `issue`'s `msw-state` value as [`approvals_value`] does. An unconfigured value and a
/// labels conflict are lasting failures.
pub(crate) async fn read_value<T: Fields>(
    tracker: &T,
    state: &StateSettings,
    issue: &IssueNumber,
) -> Result<(String, bool), Failed> {
    let read = tracker.read_field(issue.clone(), &state.field_ref()).await;
    let retry = read.as_ref().is_err_and(ReadFailure::may_clear);
    approvals_value(read, state).map_err(|stop| Failed {
        detail: stop.detail(),
        retry,
    })
}

/// Step 4: `msw-state` set to `target` when it differs or reads as the labels pair, then the
/// status repaired. Gives whether the sequence goes on: not when the value read again left the
/// window, which defers it. The writes carry `ruling`'s event; with none, they log no event. A
/// write that changes the value is kept in [`Effects::transitions`].
pub(crate) async fn set_value<T>(
    tracker: &T,
    settings: &Settings,
    issue: &IssueNumber,
    target: &'static str,
    in_window: &impl Fn(&str) -> bool,
    ruling: Option<Ruling>,
    effects: &mut Effects,
) -> Result<bool, Failed>
where
    T: Fields + Statuses,
    T::Error: ReadFailure,
{
    let field = settings.state.field_ref();
    let (again, pair) = read_value(tracker, &settings.state, issue).await?;
    if !in_window(&again) {
        effects.deferred = Some(format!(
            "the value moved to {again:?} before the {target:?} write"
        ));
        return Ok(false);
    }
    if again != target || pair {
        tracker
            .set_field(issue.clone(), &field, Some(target))
            .await
            .map_err(|error| Failed::tracker("field write", &error))?;
        effects.wrote("value", ruling);
        if again != target {
            effects.transitions.push(StateWrite {
                from: again.clone(),
                to: target.to_owned(),
                at: SystemTime::now(),
                delegated: false,
            });
        }
    }
    let repaired = repair_status(tracker, &settings.state, issue, target)
        .await
        .map_err(|error| match &error {
            StatusError::Read(source) => Failed::tracker("status read", source),
            StatusError::Write(source) => Failed::tracker("status write", source),
        })?;
    if let Some(repair) = repaired
        && repair.wrote
    {
        effects.wrote("status", ruling);
    }
    Ok(true)
}

/// A `plan approved` no record lets stand, put back: with a current `package`, its one
/// set-back answer for `reason`, unless a comment by one of the plane's own logins already
/// is one, then `msw-state` back to `awaiting approval` while it is still `plan approved`.
/// Gives whether the evaluation goes on, as [`set_value`] does.
pub(crate) async fn set_back<T>(
    tracker: &T,
    settings: &Settings,
    issue: &IssueNumber,
    comments: &[Comment],
    package: Option<&Comment>,
    reason: &Reason,
    effects: &mut Effects,
) -> Result<bool, Failed>
where
    T: Comments + Fields + Statuses,
    T::Error: ReadFailure,
{
    if let Some(package) = package {
        let self_logins = settings.self_logins();
        let answered = comments.iter().any(|comment| {
            is_own(&comment.author, &self_logins)
                && decision::read(&comment.body) == Some(Marker::SetBack(package.id))
        });
        if !answered {
            let body = decision::set_back(&Messages::builtin(), package.id, reason)
                .map_err(|fault| Failed::render("set-back", &fault))?
                .text;
            tracker
                .post_comment(issue.clone(), body)
                .await
                .map_err(|error| Failed::tracker("set-back post", &error))?;
            effects.wrote("set_back", None);
        }
    }
    let in_window = |value: &str| value == PLAN_APPROVED;
    set_value(
        tracker,
        settings,
        issue,
        AWAITING_APPROVAL,
        &in_window,
        None,
        effects,
    )
    .await
}

/// Step 6, in shadow mode: the maintainer decision line of the shadow record at `link`, a
/// comment by one of `self_logins`, filled when it is still pending.
async fn fill_shadow<T: CommentEdits<Error: ReadFailure>>(
    tracker: &T,
    self_logins: &[Login],
    comments: &[Comment],
    link: &str,
    judged: Decision,
    decided: &Decided<'_>,
    effects: &mut Effects,
) -> Result<(), Failed> {
    let Some(shadow) = comments
        .iter()
        .find(|comment| is_own(&comment.author, self_logins) && comment.url == link)
    else {
        effects
            .failures
            .push(format!("shadow record {link} not found"));
        return Ok(());
    };
    let Some(body) = decide_shadow(&shadow.body, decided.ruling, judged, &decided.record_url)
    else {
        return Ok(());
    };
    tracker
        .edit_comment(shadow.id, body)
        .await
        .map_err(|error| Failed::tracker("shadow edit", &error))?;
    effects.wrote("shadow", Some(decided.ruling));
    Ok(())
}

/// Step 6: the maintainer's decision written into the `Plan approval decision` artefact the
/// record's `decision` entry numbers, unless it holds one already. The artefact is read once, for
/// the edit, and never checked against its entry.
async fn write_artifact<T>(
    tracker: &T,
    issue: &IssueNumber,
    judged: Decision,
    decided: &Decided<'_>,
    effects: &mut Effects,
) -> Result<(), Failed>
where
    T: ArtifactReads + CommentEdits,
    T::Error: ReadFailure,
{
    let Some((approver, time)) = &decided.approver else {
        effects.failures.push(match decided.command_id {
            Some(id) => format!("command comment {id} not found"),
            None => format!("approver of {} not found", decided.record_url),
        });
        return Ok(());
    };
    let Some(number) = decided.decision else {
        effects.failures.push(format!(
            "record {} lists no decision artefact",
            decided.record_url
        ));
        return Ok(());
    };
    let artifact = tracker
        .read_artifact(issue.clone(), number)
        .await
        .map_err(|error| Failed::tracker("artefact read", &error))?;
    let maintainer = MaintainerDecision {
        ruling: decided.ruling,
        approver: approver.0.clone(),
        time: time.clone(),
        agrees: agrees(decided.ruling, judged),
        record: decided.record_url.clone(),
    };
    match decide_artifact(&artifact.body, &maintainer) {
        ArtifactDecision::Written(body) => {
            tracker
                .update_artifact(issue.clone(), number, body)
                .await
                .map_err(|error| Failed::tracker("artefact write", &error))?;
            effects.wrote("artifact", Some(decided.ruling));
        }
        ArtifactDecision::AlreadyDecided => {}
        ArtifactDecision::NotJsonObject => effects
            .failures
            .push(format!("decision artefact {number} is not a JSON object")),
        ArtifactDecision::NotCanonical => effects.failures.push(format!(
            "decision artefact {number} is not in the disk form"
        )),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_reject_sets_none() {
        for kind in PackageKind::ALL {
            assert_eq!(target_of(kind, Ruling::Rejected), NONE);
            assert_eq!(target_of(kind, Ruling::ChangesRequested), PLANNING);
        }
        assert_eq!(
            target_of(PackageKind::Plan, Ruling::Approved),
            PLAN_APPROVED
        );
        assert_eq!(target_of(PackageKind::Design, Ruling::Approved), PLANNING);
    }
}
