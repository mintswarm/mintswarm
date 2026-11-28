//! The effects of a judged decision, design #548 §6.4, and the answers to the other commands.
//!
//! A fresh `approve` or `reject` runs, in order:
//!
//! 1. [`react`]: `+1` on the command comment;
//! 2. [`post_record`]: the approval or rejection record, keyed by its answer line, the commit
//!    point;
//!
//! then the shared steps [`complete`] runs:
//!
//! 3. `msw-state` set to the decision's target, read again just before the write, and the issue
//!    status repaired as state-sync's step 6 does;
//! 4. the assignments the plane's own logins made released;
//! 5. for a plan package with a Mode line only: the shadow record's maintainer decision line
//!    filled in shadow mode, and the maintainer's decision written into the `Plan approval
//!    decision` artefact. The plan artefact is never edited.
//!
//! An evaluation with no fresh decision finds the record a crash may have left with
//! [`recorded`], and runs the shared steps for it. The shared steps run only inside a window,
//! while `msw-state` is `awaiting approval` or the decision's target, so nothing a later stage
//! set is undone; each is guarded by a read or is idempotent, so a step already done writes
//! nothing.
//!
//! A refusal, a help and a near miss each get one answer, [`answer`], and no reaction.

use mintswarm_config::AWAITING_APPROVAL;
use mintswarm_config::{NONE, PLAN_APPROVED, PLANNING};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::job::Event;
use mintswarm_domain::records::{Decision, MaintainerDecision};
use mintswarm_domain::tracker::{
    ArtifactReads, Assignments, Comment, CommentEdits, Comments, Fields, Login, Reactions, Statuses,
};
use mintswarm_rules::command::PackageKind;
use mintswarm_rules::render::approval::{decision_link, judged_decision, shadow_record_link};
use mintswarm_rules::render::decision::{
    self, ArtifactDecision, Marker, Record, Ruling, agrees, decide_artifact, decide_shadow,
};

use super::judge::{Binding, Verdict, latest_package};
use crate::state_sync::Settings;
use crate::state_sync::evaluate::{repair_status, value_of};

/// What the evaluation's line records of the effects.
#[derive(Debug, Default)]
pub(crate) struct Effects {
    /// The names of the steps that wrote, in order; never `release`, which reports nothing.
    pub(crate) wrote: Vec<&'static str>,
    /// Whether [`Assignments::release`] was called, whether or not it removed anyone.
    pub(crate) release_called: bool,
    /// The decision's event, once its record, value, status, shadow line or artefact was
    /// written.
    pub(crate) event: Option<Event>,
    /// The steps that could not be done and did not stop the sequence, each with its detail.
    pub(crate) failures: Vec<String>,
    /// Why the sequence was deferred: the value moved out of the window before its write.
    pub(crate) deferred: Option<String>,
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
fn event_of(ruling: Ruling) -> Event {
    match ruling {
        Ruling::Approved => Event::Approved,
        Ruling::Rejected => Event::Reject,
    }
}

/// The `msw-state` value a decision sets: `plan approved` for a plan approval, `planning` for a
/// design or decomposition approval, and `none` for every reject.
pub(crate) fn target_of(kind: PackageKind, ruling: Ruling) -> &'static str {
    match (ruling, kind) {
        (Ruling::Rejected, _) => NONE,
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
    /// The command comment the record answers.
    pub(crate) command_id: u64,
    /// That comment, when it is still among the comments read.
    pub(crate) command: Option<&'a Comment>,
    /// The record comment's URL.
    pub(crate) record_url: String,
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
/// command, follows the package and has its kind. Otherwise nothing.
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
    let command_id = answer?;
    if kind != package.kind || order(record) <= order(package.comment) {
        return None;
    }
    Some(Decided {
        kind,
        ruling,
        package: package.comment,
        command_id,
        command: comments.iter().find(|comment| comment.id == command_id),
        record_url: record.url.clone(),
    })
}

/// Step 1: `+1` on the command comment.
pub(crate) async fn react<T: Reactions>(
    tracker: &T,
    comment: u64,
    effects: &mut Effects,
) -> Result<(), String> {
    tracker
        .react_plus_one(comment)
        .await
        .map_err(|error| format!("reaction: {error}"))?;
    effects.wrote("react", None);
    Ok(())
}

/// Step 2: the record of `command`'s decision on `binding`, with the command's author as the
/// approver and its `created_at` as the time; gives the record comment.
pub(crate) async fn post_record<T: Comments>(
    tracker: &T,
    issue: &IssueNumber,
    command: &Comment,
    ruling: Ruling,
    binding: &Binding,
    note: &str,
    effects: &mut Effects,
) -> Result<Comment, String> {
    let body = decision::record(&Record {
        kind: binding.kind,
        ruling,
        answer: Some(command.id),
        approver: &command.author,
        time: &command.created_at,
        package_url: &binding.package_url,
        sha256: &binding.sha256,
        note,
    });
    let record = tracker
        .post_comment(issue.clone(), body)
        .await
        .map_err(|error| format!("record post: {error}"))?;
    effects.wrote("record", Some(ruling));
    Ok(record)
}

/// The one answer to a refused command, a help or a near miss; nothing for any other verdict.
pub(crate) async fn answer<T: Comments>(
    tracker: &T,
    issue: &IssueNumber,
    comment: u64,
    verdict: &Verdict,
    effects: &mut Effects,
) -> Result<(), String> {
    let body = match verdict {
        Verdict::Refused(refusal) => decision::refusal(comment, &refusal.reason()),
        Verdict::Help { context } => decision::help(comment, *context),
        Verdict::Hint { hint, context } => decision::hint(comment, hint, *context),
        Verdict::Approve { .. } | Verdict::Reject { .. } => return Ok(()),
    };
    tracker
        .post_comment(issue.clone(), body)
        .await
        .map_err(|error| format!("answer post: {error}"))?;
    effects.wrote("answer", None);
    Ok(())
}

/// Steps 3 to 5 for `decided`, only while `state`, the value the evaluation read, is in its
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
) -> Result<(), String>
where
    T: Fields + Statuses + Assignments + CommentEdits + ArtifactReads,
{
    let target = target_of(decided.kind, decided.ruling);
    let in_window = |value: &str| value == AWAITING_APPROVAL || value == target;
    if !in_window(state) {
        return Ok(());
    }
    if !set_state(
        tracker, settings, issue, decided, target, &in_window, effects,
    )
    .await?
    {
        return Ok(());
    }
    tracker
        .release(issue.clone())
        .await
        .map_err(|error| format!("release: {error}"))?;
    effects.release_called = true;
    if decided.kind != PackageKind::Plan {
        return Ok(());
    }
    let body = decided.package.body.as_str();
    let (Some(judged), Some(link)) = (judged_decision(body), decision_link(body)) else {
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
    write_artifact(tracker, settings, issue, link, judged, decided, effects).await
}

/// Step 3: `msw-state` set to `target` when it differs, then the status repaired. Gives
/// whether the sequence goes on: not when the value read again left the window.
async fn set_state<T>(
    tracker: &T,
    settings: &Settings,
    issue: &IssueNumber,
    decided: &Decided<'_>,
    target: &'static str,
    in_window: &impl Fn(&str) -> bool,
    effects: &mut Effects,
) -> Result<bool, String>
where
    T: Fields + Statuses,
{
    let field = settings.state.field_ref();
    let again = value_of(
        tracker.read_field(issue.clone(), &field).await,
        &settings.state,
    )
    .map_err(|stop| stop.detail())?;
    if !in_window(&again) {
        effects.deferred = Some(format!(
            "the value moved to {again:?} before the {target:?} write"
        ));
        return Ok(false);
    }
    if again != target {
        tracker
            .set_field(issue.clone(), &field, Some(target))
            .await
            .map_err(|error| format!("field write: {error}"))?;
        effects.wrote("value", Some(decided.ruling));
    }
    if let Some(repair) = repair_status(tracker, &settings.state, issue, target).await?
        && repair.wrote
    {
        effects.wrote("status", Some(decided.ruling));
    }
    Ok(true)
}

/// Step 5, in shadow mode: the maintainer decision line of the shadow record at `link`, a
/// comment by one of `self_logins`, filled when it is still pending.
async fn fill_shadow<T: CommentEdits>(
    tracker: &T,
    self_logins: &[Login],
    comments: &[Comment],
    link: &str,
    judged: Decision,
    decided: &Decided<'_>,
    effects: &mut Effects,
) -> Result<(), String> {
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
        .map_err(|error| format!("shadow edit: {error}"))?;
    effects.wrote("shadow", Some(decided.ruling));
    Ok(())
}

/// The number of the artefact `link` names, when it is exactly
/// `https://github.com/{repository}/issues/{issue}/artifacts/{number}`, the host and repository
/// in any ASCII case.
fn artifact_number(link: &str, repository: &str, issue: &IssueNumber) -> Option<u64> {
    // GitHub takes owner and repository names in any case, so that part is compared ignoring
    // ASCII case; the issue and artefact numbers are compared as written.
    let repo = format!("https://github.com/{repository}/issues/");
    let rest = link
        .get(..repo.len())
        .filter(|head| head.eq_ignore_ascii_case(&repo))
        .and_then(|_| link.get(repo.len()..))?;
    let number = rest.strip_prefix(&format!("{}/artifacts/", issue.0))?;
    let digits = !number.is_empty() && number.bytes().all(|c| c.is_ascii_digit());
    if !digits || number.starts_with('0') {
        return None;
    }
    number.parse().ok()
}

/// Step 5: the maintainer's decision written into the `Plan approval decision` artefact at
/// `link`, unless it holds one already.
async fn write_artifact<T>(
    tracker: &T,
    settings: &Settings,
    issue: &IssueNumber,
    link: &str,
    judged: Decision,
    decided: &Decided<'_>,
    effects: &mut Effects,
) -> Result<(), String>
where
    T: ArtifactReads + CommentEdits,
{
    let Some(command) = decided.command else {
        effects
            .failures
            .push(format!("command comment {} not found", decided.command_id));
        return Ok(());
    };
    let Some(number) = artifact_number(link, &settings.repository, issue) else {
        effects.failures.push(format!(
            "decision link {link} is not an artefact of this issue"
        ));
        return Ok(());
    };
    let artifact = tracker
        .read_artifact(issue.clone(), number)
        .await
        .map_err(|error| format!("artefact read: {error}"))?;
    let maintainer = MaintainerDecision {
        ruling: decided.ruling,
        approver: command.author.0.clone(),
        time: command.created_at.clone(),
        agrees: agrees(decided.ruling, judged),
        record: decided.record_url.clone(),
    };
    match decide_artifact(&artifact.body, &maintainer) {
        ArtifactDecision::Written(body) => {
            tracker
                .update_artifact(issue.clone(), number, body)
                .await
                .map_err(|error| format!("artefact write: {error}"))?;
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
    fn only_this_issues_artefacts_are_taken() {
        let issue = IssueNumber(7);
        let base = "https://github.com/o/r/issues/7/artifacts/";
        assert_eq!(artifact_number(&format!("{base}3"), "o/r", &issue), Some(3));
        assert_eq!(
            artifact_number("https://github.com/O/R/issues/7/artifacts/3", "o/r", &issue),
            Some(3)
        );
        assert_eq!(
            artifact_number("https://GitHub.com/o/R/issues/7/artifacts/4", "O/r", &issue),
            Some(4)
        );
        for link in [
            format!("{base}03"),
            base.to_owned(),
            format!("{base}3/"),
            format!("{base}3#x"),
            "https://github.com/o/r/issues/8/artifacts/3".to_owned(),
            "https://github.com/o/other/issues/7/artifacts/3".to_owned(),
            "https://github.com/O/R/issues/7/Artifacts/3".to_owned(),
            "https://github.com/o/r/issues/7/artifacts/3x".to_owned(),
        ] {
            assert_eq!(artifact_number(&link, "o/r", &issue), None, "{link}");
        }
    }

    #[test]
    fn every_reject_sets_none() {
        for kind in PackageKind::ALL {
            assert_eq!(target_of(kind, Ruling::Rejected), NONE);
        }
        assert_eq!(
            target_of(PackageKind::Plan, Ruling::Approved),
            PLAN_APPROVED
        );
        assert_eq!(target_of(PackageKind::Design, Ruling::Approved), PLANNING);
    }
}
