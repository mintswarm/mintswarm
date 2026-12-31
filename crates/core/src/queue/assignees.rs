//! The assignment job: the one `effect` job of an issue that brings its assignees in line with
//! its interactions, planned in the transaction that opens or ends one of them.
//!
//! [`RecordWriter::write`] and [`write_outcome_in`], the only places that write an interaction's
//! record and its ending, plan it with [`plan_in`] for an interaction of [`ASSIGNING`] that has an
//! issue and lists someone. The job has no work item, so it neither keeps one nor blocks a job,
//! and all plans of an issue coalesce into it under [`assignment_key`].
//!
//! Its payload has three sorts of top-level key, each but the first with a fresh UUIDv7 as its
//! value, so the carry rule of a completion keeps what was written during the attempt:
//!
//! - `action`, always [`SYNC_ASSIGNMENT`];
//! - `interaction:<interaction id>`, an interaction the job acts for;
//! - `restore:<login>`, a person an attempt was about to remove.
//!
//! [`crate::executor::effect`] runs it.
//!
//! [`RecordWriter::write`]: super::interactions::RecordWriter::write
//! [`write_outcome_in`]: super::interactions::write_outcome_in

use std::time::Duration;

use mintswarm_domain::ids::{IssueNumber, ProjectId};
use mintswarm_domain::tracker::Login;
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::{Coalesced, JobQueue, NewJob, NewJobScope, ServiceScope};
use mintswarm_proto::job::v1::{Executor, InteractionKind, JobKind};
use serde_json::{Map, Value, json};
use tokio_postgres::Row;
use uuid::Uuid;

use super::locked::LockedTx;
use super::postgres::{PgJobQueue, PgJobQueueError, insert_job_in, merge_held_in, pg};
use super::rows::{self, from_bigint, get, to_bigint};
use super::sql;
use crate::limited::LimitedClient;

/// The kinds whose interactions assign the people they list to their issue.
const ASSIGNING: [InteractionKind; 4] = [
    InteractionKind::Answer,
    InteractionKind::Permission,
    InteractionKind::Escalation,
    InteractionKind::Cancelled,
];

/// The payload key that says what an `effect` job does.
pub(super) const ACTION: &str = "action";
/// The assignment job's [`ACTION`].
pub(crate) const SYNC_ASSIGNMENT: &str = "sync_assignment";
/// The prefix of the payload key of an interaction the job acts for.
const INTERACTION: &str = "interaction:";
/// The prefix of the payload key of a person an attempt was about to remove.
const RESTORE: &str = "restore:";

/// What an `effect` job's `payload` says it does, `None` when it says nothing.
pub(crate) fn action(payload: &Value) -> Option<&str> {
    payload.get(ACTION)?.as_str()
}

/// The payload of an assignment job that acts for nothing: the base a completed run carries.
pub(crate) fn idle_payload() -> Value {
    json!({ ACTION: SYNC_ASSIGNMENT })
}

/// What an assignment job's payload asks for.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Asked {
    /// The interactions the job acts for.
    pub(crate) interactions: Vec<Uuid>,
    /// The people an earlier attempt was about to remove.
    pub(crate) restore: Vec<Login>,
}

impl Asked {
    /// What `payload` asks for. A key of neither sort is ignored.
    pub(crate) fn of(payload: &Value) -> Self {
        let mut asked = Self::default();
        for key in payload.as_object().into_iter().flat_map(Map::keys) {
            if let Some(id) = key.strip_prefix(INTERACTION) {
                asked.interactions.extend(Uuid::parse_str(id));
            } else if let Some(login) = key.strip_prefix(RESTORE) {
                asked.restore.push(Login(login.to_owned()));
            }
        }
        asked
    }
}

/// An interaction of [`ASSIGNING`] that lists someone.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AssigningInteraction {
    /// Its id.
    pub(crate) id: Uuid,
    /// The logins it lists.
    pub(crate) logins: Vec<Login>,
    /// Whether it has no outcome yet.
    pub(crate) open: bool,
}

/// The coalesce key of the assignment job of `issue` in `project`. It names the action, so the
/// effects of another action never merge into it.
pub(crate) fn assignment_key(project: &ProjectId, issue: &IssueNumber) -> String {
    format!("effect:{SYNC_ASSIGNMENT}:{}:{}", project.0, issue.0)
}

/// The assignment job of `issue` in `project` with each of `keys` set to a fresh value.
fn assignment_job(
    project: &ProjectId,
    issue: &IssueNumber,
    keys: impl IntoIterator<Item = String>,
) -> NewJob {
    let mut payload = Map::from_iter([(ACTION.to_owned(), Value::from(SYNC_ASSIGNMENT))]);
    for key in keys {
        payload.insert(key, Value::from(Uuid::now_v7().to_string()));
    }
    NewJob {
        scope: NewJobScope::Service(ServiceScope {
            project: project.clone(),
            issue: Some(issue.clone()),
        }),
        kind: Kind::Job(JobKind::Effect),
        executor: Executor::Plane,
        requirements: json!({}),
        payload: Value::Object(payload),
        priority: 0,
        delay: Duration::ZERO,
        coalesce_key: Some(assignment_key(project, issue)),
    }
}

/// Plans the assignment job of the issue of the interaction `id`, whose record is written, in the
/// open transaction. An interaction of a kind outside [`ASSIGNING`], without an issue or that
/// lists nobody plans nothing.
pub(super) async fn plan_for_in(tx: &LockedTx, id: Uuid) -> Result<(), PgJobQueueError> {
    let row = tx.query_one(sql::INTERACTION_ASSIGNS, &[&id]).await?;
    let kind = rows::kind(&get::<String>(&row, 2)?)?;
    let assigning = matches!(kind, Kind::Interaction(kind) if ASSIGNING.contains(&kind));
    let (Some(issue), true, true) = (get::<Option<i64>>(&row, 1)?, assigning, get(&row, 3)?) else {
        return Ok(());
    };
    let project = ProjectId(get(&row, 0)?);
    plan_in(
        tx,
        &project,
        &IssueNumber(from_bigint(issue, "issue")?),
        &[id],
    )
    .await
}

/// Plans the assignment job of `issue` in `project` for the interactions `ids`, in the open
/// transaction.
async fn plan_in(
    tx: &LockedTx,
    project: &ProjectId,
    issue: &IssueNumber,
    ids: &[Uuid],
) -> Result<(), PgJobQueueError> {
    let job = assignment_job(
        project,
        issue,
        ids.iter().map(|id| format!("{INTERACTION}{id}")),
    );
    let key = assignment_key(project, issue);
    if merge_held_in(tx, &key, &job).await?.is_none() {
        insert_job_in(tx, &job, 0).await?;
    }
    Ok(())
}

/// The rows of [`PgJobQueue::assigning_interactions`] on the snapshot's connection `client`, for
/// the stored kind names `kinds`.
async fn read_assigning(
    client: &LimitedClient,
    project: &str,
    issue: i64,
    kinds: &[&str],
    named: &[Uuid],
) -> Result<Vec<Row>, PgJobQueueError> {
    let statement = client
        .prepare_cached(sql::ASSIGNING_INTERACTIONS)
        .await
        .map_err(pg)?;
    client
        .query(&statement, &[&project, &issue, &kinds, &named])
        .await
        .map_err(pg)
}

impl PgJobQueue {
    /// The interactions of `issue` in `project` that list someone, of the four kinds that assign
    /// the people they list: the open ones, and of the ended ones those of `named`, in the order
    /// they opened. Read without the lock, in a [`Snapshot`](super::Snapshot).
    pub(crate) async fn assigning_interactions(
        &self,
        project: &ProjectId,
        issue: &IssueNumber,
        named: &[Uuid],
    ) -> Result<Vec<AssigningInteraction>, PgJobQueueError> {
        let kinds = ASSIGNING
            .iter()
            .map(|kind| rows::kind_name(Kind::Interaction(*kind)))
            .collect::<Result<Vec<_>, _>>()?;
        let issue = to_bigint(issue.0, "issue")?;
        let snapshot = self.begin_snapshot().await?;
        let read = read_assigning(snapshot.client(), &project.0, issue, &kinds, named).await;
        snapshot
            .end(read)
            .await?
            .iter()
            .map(|row| {
                Ok(AssigningInteraction {
                    id: get(row, 0)?,
                    logins: get::<Vec<String>>(row, 1)?.into_iter().map(Login).collect(),
                    open: get(row, 2)?,
                })
            })
            .collect()
    }

    /// Plans the assignment job of `issue` in `project` for every open interaction that assigns
    /// someone, and nothing when there is none. The interactions are read without the lock: one
    /// stored before the read is seen, and one stored after it plans the job itself.
    pub(crate) async fn plan_assignments(
        &self,
        project: &ProjectId,
        issue: &IssueNumber,
    ) -> Result<(), PgJobQueueError> {
        let open: Vec<Uuid> = self
            .assigning_interactions(project, issue, &[])
            .await?
            .into_iter()
            .map(|interaction| interaction.id)
            .collect();
        if open.is_empty() {
            return Ok(());
        }
        let tx = self.begin_locked().await?;
        let planned = plan_in(&tx, project, issue, &open).await;
        tx.finish(planned).await
    }

    /// Records in the assignment job of `issue` in `project` that an attempt is about to remove
    /// `people`, so that a later run can assign them again. Only [`Coalesced::Rerun`] says that
    /// the job is still leased, and that it runs once more after the attempt.
    pub(crate) async fn record_removal(
        &self,
        project: &ProjectId,
        issue: &IssueNumber,
        people: &[Login],
    ) -> Result<Coalesced, PgJobQueueError> {
        let keys = people.iter().map(|login| format!("{RESTORE}{}", login.0));
        self.coalesce(assignment_job(project, issue, keys)).await
    }
}

#[cfg(test)]
mod tests {
    use mintswarm_domain::ids::{IssueNumber, ProjectId};
    use mintswarm_domain::tracker::Login;
    use serde_json::json;
    use uuid::Uuid;

    use super::{Asked, INTERACTION, RESTORE, action, assignment_job, idle_payload};

    #[test]
    fn a_payload_reads_back_what_it_asks_for() {
        let id = Uuid::now_v7();
        let keys = [format!("{INTERACTION}{id}"), format!("{RESTORE}ann:b")];
        let project = ProjectId("p".to_owned());
        let job = assignment_job(&project, &IssueNumber(7), keys.clone());
        assert_eq!(
            job.coalesce_key.as_deref(),
            Some("effect:sync_assignment:p:7")
        );
        assert_eq!(action(&job.payload), Some("sync_assignment"));
        assert_eq!(
            Asked::of(&job.payload),
            Asked {
                interactions: vec![id],
                restore: vec![Login("ann:b".to_owned())],
            }
        );
        let again = assignment_job(&project, &IssueNumber(7), keys.clone());
        for key in &keys {
            assert_ne!(job.payload[key], again.payload[key], "each plan is fresh");
        }
    }

    #[test]
    fn other_payloads_ask_for_nothing() {
        for payload in [
            idle_payload(),
            json!(null),
            json!({ "interaction:x": 1, "other": 2 }),
        ] {
            assert_eq!(Asked::of(&payload), Asked::default(), "{payload}");
        }
        assert_eq!(action(&json!({ "action": 1 })), None);
        assert_eq!(action(&json!([])), None);
    }
}
