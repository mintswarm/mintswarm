//! One evaluation of one issue from fresh reads, design §7 steps 1–6, with its blocker note.
//!
//! 1. Read the issue; an untrusted one is skipped. A closed issue is evaluated only on its own
//!    close or reopen, or, under the children mark, when it is a plan with sub-issues, and then
//!    only when it is not closed as not planned or as a duplicate; otherwise it is skipped, with
//!    no value or status written.
//! 2. For an open issue, read its blockers; unlisted ones count as open (B17).
//! 3. Read the `msw-state` value; an unset field is `none`, and an unconfigured value is logged
//!    and not written. For a decomposed parent, read its sub-issues for the children facts: a
//!    plan with sub-issues, open in `implementing`, or closed as completed, whatever its value,
//!    on its own close or under the children mark.
//! 4. Apply the [`rule`](super::rule). Under the children mark alone, a closed issue without
//!    children facts, or whose decision neither reopens it nor makes it `done`, is skipped with
//!    [`CLOSED`].
//! 5. Before writing a new value, read it again: when it moved, start again once, and when it
//!    moved again, defer. The value is written only when it differs. A close goes before the
//!    `done` write, and a reopen after the `implementing` write, so the reopen's own evaluation
//!    finds an active value.
//! 6. Under `status: issue_status`, write the status of the value written, or repair a wrong
//!    status on `queued`, `blocked` and `done`. Under `status: off` no status is written.
//!
//! When the rule asks for a report, the blocker note is posted through
//! [`report::post_if_changed`]. Every evaluation gives one [`Outcome`] and one JSON line, and
//! the [`Transition`] of the value it wrote, if any, which a later step's failure keeps.

use std::sync::Arc;
use std::time::SystemTime;

use mintswarm_config::{
    ActionTable, BLOCKED, DONE, IMPLEMENTING, NONE, QUEUED, StateSettings, StatusMode,
};
use mintswarm_domain::field::{FieldError, FieldFinding, FieldRead, FieldRef};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::source_ref::SourceRefs;
use mintswarm_domain::tracker::{
    Comment, Comments, Dependency, Direction, Fields, IssueState, IssueType, Issues, LabelHistory,
    Links, Login, Statuses,
};
use serde_json::{Value, json};

use super::report::{self, Report};
use super::rule::{BlockerChangeKind, Cause, Children, Facts, children, decide, open_blockers};
use crate::tracker::{UNTRUSTED_ISSUE, is_eligible};
use crate::trust_permissions::TrustRule;

/// The detail of a skip of a closed issue outside its own close or reopen, and of a closed
/// decomposed parent under the children mark that is neither reopened nor made `done`.
pub const CLOSED: &str = "the issue is closed";

/// What the evaluators on the queue need of the repository's config.
#[derive(Clone, Debug)]
pub struct Settings {
    /// The repository, `owner/name`.
    pub repository: String,
    /// The plane's login, whose notes are its own.
    pub bot: Login,
    /// The plane's other own logins, such as the runner's; never `bot` again.
    pub peer_logins: Vec<Login>,
    /// `tracker.ingest` with the trust permission: which issues the plane evaluates.
    pub trust: TrustRule,
    /// `tracker.state`.
    pub state: StateSettings,
    /// `tracker.actions`: who is trusted with each decision.
    pub actions: ActionTable,
    /// `approvals.since` of the plane's settings, a UTC time `YYYY-MM-DDTHH:MM:SSZ`: the
    /// approvals and keeper evaluations neither judge nor answer a comment created before it,
    /// unless one of the plane's own logins wrote it. `None` counts every comment.
    pub commands_since: Option<String>,
    /// The project's resolved sources, whose blockers the blocker note's key spells so that the
    /// neutraliser leaves it unchanged.
    pub sources: Arc<SourceRefs>,
}

impl Settings {
    /// Every login of the plane's own: `bot`, then `peer_logins`.
    pub fn self_logins(&self) -> Vec<Login> {
        std::iter::once(self.bot.clone())
            .chain(self.peer_logins.iter().cloned())
            .collect()
    }

    /// Whether the approvals and keeper evaluations count `comment`: one of the plane's own
    /// logins wrote it, or it was created at or after [`Settings::commands_since`]. Times in
    /// `YYYY-MM-DDTHH:MM:SSZ` form order as text.
    pub fn counts(&self, comment: &Comment) -> bool {
        let Some(since) = &self.commands_since else {
            return true;
        };
        comment.created_at.as_str() >= since.as_str()
            || std::iter::once(&self.bot)
                .chain(&self.peer_logins)
                .any(|login| login.0.eq_ignore_ascii_case(&comment.author.0))
    }
}

/// How an evaluation ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// It completed with a value or status write, or a post.
    Written,
    /// It completed with nothing to write or post.
    Unchanged,
    /// The issue is not evaluated: it is untrusted, closed outside its own close or reopen,
    /// closed as not planned or as a duplicate, or holds an unconfigured value. Nothing was
    /// written.
    Skipped,
    /// The value moved between its reads twice, so nothing was written.
    Deferred,
    /// A read or write failed; nothing was written after the failure.
    Failed,
}

impl Outcome {
    fn as_str(self) -> &'static str {
        match self {
            Self::Written => "written",
            Self::Unchanged => "unchanged",
            Self::Skipped => "skipped",
            Self::Deferred => "deferred",
            Self::Failed => "failed",
        }
    }
}

/// The `msw-state` value an evaluation wrote, for the `state_changed` the caller records.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Transition {
    /// The value replaced, as read again just before the write; `none` when it was unset.
    pub from: String,
    /// The value written.
    pub to: String,
    /// When the write returned, on the process's clock.
    pub at: SystemTime,
    /// The issue's type, as the pass that wrote read it; `None` when it has none.
    pub kind: Option<IssueType>,
    /// The issue's labels, as the pass that wrote read them.
    pub labels: Vec<String>,
}

/// One evaluation's outcome and its JSON line.
#[derive(Clone, Debug, PartialEq)]
pub struct Evaluation {
    pub outcome: Outcome,
    /// `evaluator` (`state_sync`), `issue`, `causes` (each blocker named `#N` in the
    /// repository, `owner/name#N` otherwise), `fan_out`, `value_before`, `value_after`,
    /// `wrote` (`value`, `status` and `issue_state`), `status_before`, `status_after`,
    /// `issue_state` (`closed`, `reopened` or null), `children` (`{open, completed}` or null),
    /// `reported` and `outcome`, with a `detail` on a skip, deferral or failure.
    pub line: Value,
    /// The state the evaluation put the issue in, `None` when it closed or reopened nothing.
    pub issue_state: Option<IssueState>,
    /// Whether the issues that hang on this one are to be evaluated after the write: the
    /// evaluation closed or reopened it, or made a closed parent `done` under the children mark.
    pub fan_out_after: bool,
    /// The value the evaluation wrote, kept whatever the outcome, so a later step's failure does
    /// not lose it; `None` when it wrote no new value.
    pub transition: Option<Transition>,
}

/// What the evaluation has done so far, for its line.
#[derive(Debug, Default)]
struct Line {
    value_before: Option<String>,
    value_after: Option<String>,
    wrote: Vec<&'static str>,
    status_before: Option<String>,
    status_after: Option<String>,
    reported: bool,
    issue_state: Option<IssueState>,
    children: Option<Children>,
    fan_out_after: bool,
    transition: Option<Transition>,
}

impl Line {
    fn finish(
        self,
        repository: &str,
        issue: &IssueNumber,
        cause: &Cause,
        outcome: Outcome,
        detail: Option<String>,
    ) -> Evaluation {
        let causes: Vec<Value> = match cause {
            Cause::Sweep => Vec::new(),
            Cause::Triggered { blocker_changes } => blocker_changes
                .iter()
                .map(|change| {
                    let blocker = report::name_of(&change.repository, change.blocker.0, repository);
                    json!({
                        "blocker": blocker,
                        "change": change_name(change.change),
                    })
                })
                .collect(),
        };
        let cause_name = match cause {
            Cause::Sweep => "sweep",
            Cause::Triggered { .. } => "triggered",
        };
        let line = json!({
            "evaluator": "state_sync",
            "issue": issue.0,
            "cause": cause_name,
            "causes": causes,
            "fan_out": Value::Null,
            "value_before": self.value_before,
            "value_after": self.value_after,
            "wrote": self.wrote,
            "status_before": self.status_before,
            "status_after": self.status_after,
            "issue_state": self.issue_state.map(|state| match state {
                IssueState::Open => "reopened",
                IssueState::Closed(_) => "closed",
            }),
            "children": self.children.map(|children| json!({
                "open": children.open,
                "completed": children.completed,
            })),
            "reported": self.reported,
            "outcome": outcome.as_str(),
            "detail": detail,
        });
        Evaluation {
            outcome,
            line,
            issue_state: self.issue_state,
            fan_out_after: self.fan_out_after && outcome != Outcome::Failed,
            transition: self.transition,
        }
    }
}

fn change_name(change: BlockerChangeKind) -> &'static str {
    match change {
        BlockerChangeKind::Closed => "closed",
        BlockerChangeKind::Reopened => "reopened",
        BlockerChangeKind::Added => "added",
        BlockerChangeKind::Removed => "removed",
    }
}

/// Why an evaluation stopped early.
pub(crate) enum Stop {
    Skipped(String),
    Failed(String),
}

impl Stop {
    /// What stopped it.
    pub(crate) fn detail(self) -> String {
        match self {
            Self::Skipped(detail) | Self::Failed(detail) => detail,
        }
    }
}

/// The value a field read gives: unset is `none`, an unconfigured value a skip, and a labels
/// conflict or any other error a failure.
pub(crate) fn value_of(
    read: Result<FieldRead, FieldError>,
    state: &StateSettings,
) -> Result<String, Stop> {
    let name = match read {
        Ok(FieldRead::Unset) => NONE.to_owned(),
        Ok(FieldRead::Value(value)) => value.name,
        Ok(FieldRead::Conflict(values)) => {
            let names: Vec<String> = values.into_iter().map(|value| value.name).collect();
            return Err(Stop::Failed(format!(
                "labels conflict: {}",
                names.join(", ")
            )));
        }
        Err(FieldError::Field(FieldFinding::OptionUnmapped)) => {
            return Err(Stop::Skipped("the value is not configured".to_owned()));
        }
        Err(error) => return Err(Stop::Failed(format!("field read: {error}"))),
    };
    if state.option(&name).is_none() {
        return Err(Stop::Skipped(format!(
            "the value {name:?} is not configured"
        )));
    }
    Ok(name)
}

/// Puts `issue` in `state` when there is one, and records it on the line.
async fn write_issue_state<T: Issues>(
    tracker: &T,
    issue: &IssueNumber,
    state: Option<IssueState>,
    line: &mut Line,
) -> Result<(), Stop> {
    let Some(state) = state else {
        return Ok(());
    };
    tracker
        .set_issue_state(issue.clone(), state)
        .await
        .map_err(|error| Stop::Failed(format!("issue state write: {error}")))?;
    line.wrote.push("issue_state");
    line.issue_state = Some(state);
    line.fan_out_after = true;
    Ok(())
}

/// What [`repair_status`] read and wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct StatusRepair {
    /// The status read; `None` when the issue has none.
    pub(crate) before: Option<String>,
    /// The status after the repair.
    pub(crate) after: Option<String>,
    /// Whether the status was written.
    pub(crate) wrote: bool,
}

/// Why [`repair_status`] failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum StatusError<E: std::error::Error + 'static> {
    /// The status could not be read.
    #[error("status read: {0}")]
    Read(#[source] E),
    /// The status could not be written.
    #[error("status write: {0}")]
    Write(#[source] E),
}

/// Under `status: issue_status`, sets `issue`'s status to the one the value `name` sets, when
/// the status read differs. `None` when nothing is read: under `status: off`, or when the value
/// sets no status.
pub(crate) async fn repair_status<T: Statuses>(
    tracker: &T,
    state: &StateSettings,
    issue: &IssueNumber,
    name: &str,
) -> Result<Option<StatusRepair>, StatusError<T::Error>> {
    if state.status != StatusMode::IssueStatus {
        return Ok(None);
    }
    let Some(status) = state.option(name).and_then(|option| option.status.clone()) else {
        return Ok(None);
    };
    let before = tracker
        .read_status(issue.clone())
        .await
        .map_err(StatusError::Read)?;
    if before.as_deref() == Some(status.as_str()) {
        return Ok(Some(StatusRepair {
            after: before.clone(),
            before,
            wrote: false,
        }));
    }
    tracker
        .set_status(issue.clone(), status.clone())
        .await
        .map_err(StatusError::Write)?;
    Ok(Some(StatusRepair {
        before,
        after: Some(status),
        wrote: true,
    }))
}

/// Evaluates `issue` for `cause` from fresh reads, writing only what differs.
///
/// `own_close` says whether the evaluation carries the issue's own close or reopen, and
/// `children` whether it carries the children mark: a change of the issue's children. Only
/// these evaluations may write to a closed issue, and under the children mark alone only to
/// reopen a decomposed parent or make it `done`.
pub async fn evaluate<T>(
    tracker: &T,
    settings: &Settings,
    issue: IssueNumber,
    cause: &Cause,
    own_close: bool,
    children: bool,
) -> Evaluation
where
    T: Issues + LabelHistory + Links + Fields + Statuses + Comments,
{
    let mut line = Line::default();
    let marks = Marks {
        own_close,
        children,
    };
    let (outcome, detail) = match run(tracker, settings, &issue, cause, marks, &mut line).await {
        Ok(Some(detail)) => (Outcome::Deferred, Some(detail)),
        Ok(None) if line.wrote.is_empty() && !line.reported => (Outcome::Unchanged, None),
        Ok(None) => (Outcome::Written, None),
        Err(Stop::Skipped(detail)) => (Outcome::Skipped, Some(detail)),
        Err(Stop::Failed(detail)) => (Outcome::Failed, Some(detail)),
    };
    line.finish(&settings.repository, &issue, cause, outcome, detail)
}

/// What an evaluation carries besides its cause.
#[derive(Clone, Copy, Debug)]
struct Marks {
    /// The issue's own close or reopen.
    own_close: bool,
    /// A change of the issue's children.
    children: bool,
}

/// Whether the issue is a decomposed parent whose children the evaluation reads: a plan with
/// sub-issues, open in `implementing`, or closed, whatever its value, on its own close or under
/// the children mark. A plan closed as not planned or as a duplicate is skipped before this.
fn reads_children(
    kind: Option<IssueType>,
    sub_issues: u64,
    closed: bool,
    current: &str,
    marks: Marks,
) -> bool {
    if kind != Some(IssueType::Plan) || sub_issues == 0 {
        return false;
    }
    if closed {
        marks.own_close || marks.children
    } else {
        current == IMPLEMENTING
    }
}

/// The evaluation's steps; `Ok(Some(_))` is a deferral, with its reason.
async fn run<T>(
    tracker: &T,
    settings: &Settings,
    issue: &IssueNumber,
    cause: &Cause,
    marks: Marks,
    line: &mut Line,
) -> Result<Option<String>, Stop>
where
    T: Issues + LabelHistory + Links + Fields + Statuses + Comments,
{
    let field: FieldRef = settings.state.field_ref();
    let mut restarted = false;
    loop {
        // Step 1.
        let read = tracker
            .read_issue(issue.clone(), None)
            .await
            .map_err(|error| Stop::Failed(format!("issue read: {error}")))?;
        let trusted = is_eligible(tracker, &settings.trust, &read.issue)
            .await
            .map_err(|error| Stop::Failed(format!("label setter read: {error}")))?;
        if !trusted {
            return Err(Stop::Skipped(UNTRUSTED_ISSUE.to_owned()));
        }
        let closed = !read.issue.state.eq_ignore_ascii_case("open");
        // Under the children mark alone, only a closed plan with sub-issues goes on.
        let mark_alone = closed && !marks.own_close;
        let parent = read.issue.issue_type == Some(IssueType::Plan) && read.issue.sub_issues > 0;
        if mark_alone && !(marks.children && parent) {
            return Err(Stop::Skipped(CLOSED.to_owned()));
        }
        if read.issue.closed_without_completion() {
            return Err(Stop::Skipped(
                "the issue is closed as not planned or a duplicate".to_owned(),
            ));
        }

        // Step 2.
        let listed: Vec<Dependency> = if closed {
            Vec::new()
        } else {
            tracker
                .read_dependencies(issue.clone(), Direction::BlockedBy)
                .await
                .map_err(|error| Stop::Failed(format!("blocker read: {error}")))?
        };
        let open = if closed {
            0
        } else {
            open_blockers(&listed, read.issue.blocked_by)
        };
        let listed_count = u64::try_from(listed.len()).unwrap_or(u64::MAX);
        let unreadable = read.issue.blocked_by.saturating_sub(listed_count);

        // Step 3.
        let current = value_of(
            tracker.read_field(issue.clone(), &field).await,
            &settings.state,
        )?;
        line.value_before = Some(current.clone());
        line.value_after = Some(current.clone());
        let kids = if reads_children(
            read.issue.issue_type,
            read.issue.sub_issues,
            closed,
            &current,
            marks,
        ) {
            let listed = tracker
                .read_sub_issues(issue.clone())
                .await
                .map_err(|error| Stop::Failed(format!("sub-issue read: {error}")))?;
            Some(children(&listed, read.issue.sub_issues))
        } else {
            None
        };
        line.children = kids;

        // Step 4.
        let facts = Facts {
            closed,
            open_blockers: open,
            current: &current,
            children: kids,
        };
        let decision = decide(facts, cause);
        if mark_alone {
            // Reopening the parent, or finishing a close whose `done` write failed.
            let reopens = decision.issue == Some(IssueState::Open);
            let finishes = decision.issue.is_none() && decision.next == Some(DONE);
            if kids.is_none() || !(reopens || finishes) {
                return Err(Stop::Skipped(CLOSED.to_owned()));
            }
        }

        // Step 5.
        let close = matches!(decision.issue, Some(IssueState::Closed(_)));
        let mut written = None;
        if let Some(next) = decision.next {
            let again = value_of(
                tracker.read_field(issue.clone(), &field).await,
                &settings.state,
            )?;
            if again != current {
                if restarted {
                    line.value_after = Some(again.clone());
                    return Ok(Some(format!(
                        "the value moved from {current:?} to {again:?} again"
                    )));
                }
                restarted = true;
                continue;
            }
            if close {
                write_issue_state(tracker, issue, decision.issue, line).await?;
            }
            tracker
                .set_field(issue.clone(), &field, Some(next))
                .await
                .map_err(|error| Stop::Failed(format!("field write: {error}")))?;
            line.wrote.push("value");
            line.value_after = Some(next.to_owned());
            line.transition = Some(Transition {
                from: again,
                to: next.to_owned(),
                at: SystemTime::now(),
                kind: read.issue.issue_type,
                labels: read.issue.labels.clone(),
            });
            written = Some(next);
            if mark_alone && next == DONE {
                line.fan_out_after = true;
            }
        }
        if !close {
            write_issue_state(tracker, issue, decision.issue, line).await?;
        }

        // Step 6.
        let target = written.or_else(|| {
            [QUEUED, BLOCKED, DONE]
                .into_iter()
                .find(|name| *name == current)
        });
        if let Some(name) = target
            && let Some(repair) = repair_status(tracker, &settings.state, issue, name)
                .await
                .map_err(|error| Stop::Failed(error.to_string()))?
        {
            line.status_before = repair.before;
            line.status_after = repair.after;
            if repair.wrote {
                line.wrote.push("status");
            }
        }

        // The blocker note.
        if decision.report {
            let changes = match cause {
                Cause::Triggered { blocker_changes } => blocker_changes.as_slice(),
                Cause::Sweep => &[],
            };
            let open_listed: Vec<Dependency> =
                listed.into_iter().filter(|blocker| blocker.open).collect();
            let note = Report {
                repository: &settings.repository,
                changes,
                open: &open_listed,
                unreadable,
                value: &current,
                sources: &settings.sources,
            };
            line.reported = report::post_if_changed(
                tracker,
                issue.clone(),
                &settings.bot,
                &read.comments,
                &note,
            )
            .await
            .map_err(|error| Stop::Failed(format!("note post: {error}")))?;
        }
        return Ok(None);
    }
}
