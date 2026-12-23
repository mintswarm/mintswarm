//! The `plane.directive_pending` plane event: an assigner pass raised a `capacity` job for a
//! runner job that the offer rule ([`offered_unless_homed`]) accepts, so the job is a pending
//! directive a console session may take (design #577, §7). The event is a wake-up: a session
//! reads the directive through `ObserveService.ListDirectives`.
//!
//! [`pending_events`] reads, after the pass has committed, the jobs it raised `capacity` for,
//! and gives one event per job the offer rule accepts, judged as the directive read judges it:
//! a job that is gone, has no project, issue number or tracker repository, or is not offered
//! gives none. A job taken or changed between the commit and the read gives none either; the
//! session's own pull finds it.
//!
//! The event's delivery key is `plane.directive_pending:<job id>:<capacity job id>`, so the
//! watch log stores one event per raised `capacity` job: a repeated append is a duplicate, and a
//! job raised again with a new `capacity` job gives a new event.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{IssueNumber, JobId, ProjectId};
use mintswarm_proto::job::offer::offered_unless_homed;
use mintswarm_proto::job::queue::{Job, RetrySettings};
use mintswarm_proto::watch::v1;

use super::github::identifier;
use super::merge_refused::PlaneEvent;
use crate::queue::{DirectiveQuery, JobReads, JobSelect, PgJobQueueError};

/// The kind of a pending directive's plane event.
pub const DIRECTIVE_PENDING_KIND: &str = "plane.directive_pending";

/// The `plane.directive_pending` event of `job`, a runner job of the issue `issue` on
/// `repository` (the tracker repository, `owner/name` in lower case), held back by the
/// `capacity` job `capacity`, with the issue's web address on the git host `git`:
///
/// - the subject is the issue, `ITEM_KIND_ISSUE`, with its URL and the job's id;
/// - the actor is the plane, `ACTOR_TYPE_PLANE` and `ACTOR_CLASS_PLANE`, with no login;
/// - the attributes are `job_kind`, the kind's generated name, and `attempt`, the attempt the
///   take would start, `job.attempts + 1` in decimal;
/// - the summary is `plane.directive_pending <owner/name>#<n> <job_kind> attempt <n>`, built
///   from those fields only;
/// - the body is `DirectivePending`, which carries nothing.
pub fn event(
    git: &GitHost,
    repository: &str,
    issue: IssueNumber,
    job: &Job,
    capacity: &JobId,
) -> PlaneEvent {
    let job_kind = job.kind.as_str_name();
    let attempt = (u64::from(job.attempts) + 1).to_string();
    let summary = format!(
        "{DIRECTIVE_PENDING_KIND} {}#{} {job_kind} attempt {attempt}",
        identifier(repository),
        issue.0
    );
    let event = v1::WatchEvent {
        kind: DIRECTIVE_PENDING_KIND.to_owned(),
        subject: Some(v1::Subject {
            repository: repository.to_owned(),
            item_kind: v1::ItemKind::Issue.into(),
            number: issue.0,
            url: format!("https://{git}/{repository}/issues/{}", issue.0),
            job_id: job.id.0.clone(),
            ..v1::Subject::default()
        }),
        actor: Some(v1::Actor {
            r#type: v1::ActorType::Plane.into(),
            class: v1::ActorClass::Plane.into(),
            ..v1::Actor::default()
        }),
        attributes: HashMap::from([
            ("job_kind".to_owned(), job_kind.to_owned()),
            ("attempt".to_owned(), attempt),
        ]),
        summary,
        body: Some(v1::watch_event::Body::DirectivePending(
            v1::DirectivePending {},
        )),
        ..v1::WatchEvent::default()
    };
    PlaneEvent {
        event,
        delivery: format!("{DIRECTIVE_PENDING_KIND}:{}:{}", job.id.0, capacity.0),
    }
}

/// The `plane.directive_pending` events of the jobs in `raised`, the jobs a committed pass
/// raised `capacity` for, read through `reads`, with the issues' web addresses on `git` and the
/// offer rule judged under `retries`, ordered by job id.
///
/// Each raised job's project comes from a [`JobSelect::One`] read; then one
/// [`JobReads::directives`] snapshot per project gives the rows the offer rule is applied to,
/// as the directive read applies it: a row is offered when its `capacity` job is its only
/// blocker and [`offered_unless_homed`] accepts it at the snapshot's clock, so a bound job of a
/// run whose home runner stands gives none. A job that is gone, has no project, or whose row
/// has no issue number or tracker repository gives no event.
pub async fn pending_events<R: JobReads>(
    reads: &R,
    git: &GitHost,
    raised: &[JobId],
    retries: &RetrySettings,
) -> Result<Vec<PlaneEvent>, PgJobQueueError> {
    let mut by_project: BTreeMap<ProjectId, BTreeSet<i64>> = BTreeMap::new();
    for id in raised {
        let Ok(key) = id.0.parse::<i64>() else {
            continue;
        };
        let listed = reads.jobs(&JobSelect::One(key)).await?;
        let Some(project) = listed.rows.into_iter().find_map(|row| row.project) else {
            continue;
        };
        by_project.entry(project).or_default().insert(key);
    }
    let mut events = Vec::new();
    for (project, keys) in by_project {
        let listed = reads
            .directives(&DirectiveQuery {
                project,
                holder: None,
            })
            .await?;
        for row in &listed.rows {
            let job = &row.listed.job;
            let Ok(key) = job.id.0.parse::<i64>() else {
                continue;
            };
            if !keys.contains(&key) {
                continue;
            }
            let (Some(capacity), 0) = (&row.capacity, row.other_edges) else {
                continue;
            };
            let accepted = offered_unless_homed(
                job,
                row.listed.paused,
                true,
                row.home_runner.is_some(),
                retries.for_kind(job.kind),
                listed.now,
            );
            let repository = &row.listed.tracker_repository;
            match (accepted, &row.listed.issue) {
                (Some(_), Some(issue)) if issue.0 != 0 && !repository.is_empty() => {
                    events.push((key, event(git, repository, issue.clone(), job, capacity)));
                }
                _ => {}
            }
        }
    }
    events.sort_by_key(|(key, _)| *key);
    Ok(events.into_iter().map(|(_, event)| event).collect())
}
