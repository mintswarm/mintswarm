//! One approvals evaluation of one issue from fresh reads: read, judge, carry out and log.
//!
//! 1. Read the issue with all its comments.
//! 2. Read the `msw-state` value; an unset field is `none`. A read error or a value state-sync
//!    would not evaluate stops the evaluation as failed, with no judgement.
//! 3. Only when [`judge::needs_approver`] says a person's `approve` or `reject` is still to
//!    answer, read the issue's owner up its parent chain, then the owner's role.
//! 4. [`judge::judge`] every command comment.
//! 5. Carry out the verdicts in judging order, through [`write`](super::write): a fresh
//!    `approve` or `reject` reacts `+1`, posts its record, the commit point, and runs the shared
//!    steps (`msw-state` and the status, the release of the plane's assignments, and for a plan
//!    the shadow line and the decision artefact); a refusal, a help or a near miss gets its one
//!    answer.
//! 6. With no fresh decision, the completion pass: when a record of the plane's own answers a
//!    command after the latest, current package, run the shared steps for it, so a crash
//!    between the record and its effects is finished. The shared steps run only while
//!    `msw-state` is `awaiting approval` or the decision's target.
//!
//! Each evaluation gives one JSON line. The worker runs it after state-sync for the same
//! number, so the value it reads is the one state-sync left.

use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::tracker::{
    ArtifactReads, Assignments, Collaborators, CommentEdits, Comments, Fields, Issues, Reactions,
    Statuses,
};
use mintswarm_rules::render::decision::Ruling;
use serde_json::{Value, json};

use super::approver::{ApproverError, issue_owner};
use super::judge::{self, Approver, Facts, Judged, Verdict, latest_package, needs_approver};
use super::trigger::ApprovalCause;
use super::write::{self, Decided, Effects};
use crate::state_sync::Settings;
use crate::state_sync::evaluate::value_of;

/// Evaluates `issue`'s approvals for `cause`, carries out its verdicts, and gives its JSON
/// line:
///
/// - `evaluator` (`approvals`), `issue`, `cause` and `state`;
/// - `context`, `package` and `sha256` of the latest package;
/// - `judged`: each `comment`, `author`, `verdict`, and `check` and `reason` on a refusal;
/// - `wrote`: the names of the steps that wrote, in order (`react`, `record`, `value`,
///   `status`, `shadow`, `artifact`, `answer`);
/// - `release_called`: whether the plane's assignments were released; it does not mean anyone
///   was removed;
/// - `event`: the decision's `job::Event` (`approved` or `reject`) once its record, value,
///   status, shadow line or artefact was written, else `null`, and `approval_matches`, `true`
///   with an event, else `null`;
/// - `outcome`: `judged`; `deferred` when the value left the window before its write, logged
///   and not requeued; or `failed`, when a read or write failed or a step could not be done;
///   with a `detail` on a deferral or failure.
pub async fn evaluate<T>(
    tracker: &T,
    settings: &Settings,
    issue: IssueNumber,
    cause: ApprovalCause,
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
        + ArtifactReads,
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
    });
    let mut effects = Effects::default();
    let result = run(tracker, settings, issue, &mut line, &mut effects).await;
    line["wrote"] = effects.wrote.clone().into();
    line["release_called"] = effects.release_called.into();
    if let Some(event) = effects.event {
        line["event"] = event.as_str().into();
        line["approval_matches"] = true.into();
    }
    let mut failures = effects.failures;
    if let Err(detail) = result {
        failures.push(detail);
    }
    if !failures.is_empty() {
        line["outcome"] = "failed".into();
        line["detail"] = failures.join("; ").into();
    } else if let Some(detail) = effects.deferred {
        line["outcome"] = "deferred".into();
        line["detail"] = detail.into();
    }
    line
}

/// The evaluation's steps, filling `line`; an error is the failure's detail.
async fn run<T>(
    tracker: &T,
    settings: &Settings,
    issue: IssueNumber,
    line: &mut Value,
    effects: &mut Effects,
) -> Result<(), String>
where
    T: Issues
        + Fields
        + Collaborators
        + Statuses
        + Comments
        + Assignments
        + Reactions
        + CommentEdits
        + ArtifactReads,
{
    let read = tracker
        .read_issue(issue.clone(), None)
        .await
        .map_err(|error| format!("issue read: {error}"))?;
    let state = value_of(
        tracker
            .read_field(issue.clone(), &settings.state.field_ref())
            .await,
        &settings.state,
    )
    .map_err(|stop| stop.detail())?;
    line["state"] = state.as_str().into();

    let self_logins = settings.self_logins();
    if let Some(package) = latest_package(&read.comments, &self_logins) {
        line["context"] = package.kind.noun().into();
        line["package"] = package.comment.url.as_str().into();
        line["sha256"] = package.sha256.into();
    }

    let owner = if needs_approver(&read.comments, &self_logins) {
        match issue_owner(tracker, &read.issue).await {
            Ok(owner) => {
                let role = tracker
                    .read_permission(owner.clone())
                    .await
                    .map_err(|error| format!("role read: {error}"))?;
                Some(Some((owner, role)))
            }
            Err(ApproverError::Owner(_)) => Some(None),
            Err(ApproverError::Tracker(error)) => return Err(format!("owner read: {error}")),
        }
    } else {
        None
    };
    let approver = match &owner {
        None => Approver::NotRead,
        Some(None) => Approver::NoOwner,
        Some(Some((login, role))) => Approver::Owner { login, role: *role },
    };

    let judged = judge::judge(&Facts {
        issue: &read.issue,
        comments: &read.comments,
        trust: &settings.trust,
        approver,
        state: &state,
        actions: &settings.actions,
        self_logins: &self_logins,
    })
    .map_err(|error| error.to_string())?;
    line["judged"] = judged.iter().map(judged_line).collect();

    let comments = &read.comments;
    let mut fresh = false;
    for judged in &judged {
        let (ruling, binding, note) = match &judged.verdict {
            Verdict::Approve { binding, note } => (Ruling::Approved, binding, note),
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
        write::react(tracker, command.id, effects).await?;
        let record =
            write::post_record(tracker, &issue, command, ruling, binding, note, effects).await?;
        let decided = Decided {
            kind: binding.kind,
            ruling,
            package,
            command_id: command.id,
            command: Some(command),
            record_url: record.url,
        };
        write::complete(
            tracker, settings, &issue, comments, &state, &decided, effects,
        )
        .await?;
        if effects.deferred.is_some() {
            return Ok(());
        }
    }
    if !fresh && let Some(decided) = write::recorded(comments, &self_logins) {
        write::complete(
            tracker, settings, &issue, comments, &state, &decided, effects,
        )
        .await?;
    }
    Ok(())
}

/// One judged comment in the line.
fn judged_line(judged: &Judged) -> Value {
    let mut out = json!({
        "comment": judged.comment,
        "author": judged.author.0,
        "verdict": match &judged.verdict {
            Verdict::Approve { .. } => "approve",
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
