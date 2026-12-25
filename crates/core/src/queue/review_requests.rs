//! The open review request jobs of one pull request, read with their records' subjects: without
//! the lock in a [`Snapshot`], before `reconcile_pull`'s reads of members, and again in its
//! [`LockedTx`], where it opens and ends them.

use mintswarm_domain::ids::{InteractionId, JobId, PrNumber, ProjectId};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::v1::InteractionKind;
use serde_json::Value;
use tokio_postgres::Row;

use super::locked::LockedTx;
use super::postgres::{PgJobQueue, PgJobQueueError, pg};
use super::rows::{self, get, job_id, to_bigint};
use super::sql;

/// A live review request job of a pull request, with its record.
#[derive(Clone, Debug, PartialEq)]
pub struct OpenReviewRequest {
    /// The job.
    pub job: JobId,
    /// Its interaction's record.
    pub interaction: InteractionId,
    /// The record's subject, as written.
    pub subject: Value,
}

/// The parameters of [`sql::REVIEW_REQUESTS_OF_PULL`]: the project, the repository, the pull
/// request's number and the kind's stored name.
fn params(
    project: &ProjectId,
    repository: &str,
    number: &PrNumber,
) -> Result<(String, String, i64, &'static str), PgJobQueueError> {
    Ok((
        project.0.clone(),
        repository.to_owned(),
        to_bigint(number.0, "pull")?,
        rows::kind_name(Kind::Interaction(InteractionKind::ReviewRequest))?,
    ))
}

/// One row of [`sql::REVIEW_REQUESTS_OF_PULL`].
fn open_request(row: &Row) -> Result<OpenReviewRequest, PgJobQueueError> {
    let subject: String = get(row, 2)?;
    Ok(OpenReviewRequest {
        job: job_id(get(row, 0)?),
        interaction: InteractionId(get::<uuid::Uuid>(row, 1)?.to_string()),
        subject: serde_json::from_str(&subject).map_err(|error| {
            PgJobQueueError::OutOfRange(format!("a review request's subject: {error}"))
        })?,
    })
}

impl PgJobQueue {
    /// The live review request jobs of the pull request `number` of `repository` (`owner/name`
    /// in ASCII lower case) in `project`, in the order of their jobs, read without the lock in
    /// one snapshot.
    pub async fn review_requests_of_pull(
        &self,
        project: &ProjectId,
        repository: &str,
        number: &PrNumber,
    ) -> Result<Vec<OpenReviewRequest>, PgJobQueueError> {
        let (project, repository, number, kind) = params(project, repository, number)?;
        let snapshot = self.begin_snapshot().await?;
        let client = snapshot.client();
        let result = async {
            let statement = client
                .prepare_cached(sql::REVIEW_REQUESTS_OF_PULL)
                .await
                .map_err(pg)?;
            client
                .query(&statement, &[&project, &repository, &number, &kind])
                .await
                .map_err(pg)?
                .iter()
                .map(open_request)
                .collect::<Result<Vec<_>, _>>()
        }
        .await;
        snapshot.end(result).await
    }

    /// [`PgJobQueue::review_requests_of_pull`] in the locked transaction `tx`.
    pub(crate) async fn review_requests_of_pull_in(
        tx: &LockedTx,
        project: &ProjectId,
        repository: &str,
        number: &PrNumber,
    ) -> Result<Vec<OpenReviewRequest>, PgJobQueueError> {
        let (project, repository, number, kind) = params(project, repository, number)?;
        tx.query(
            sql::REVIEW_REQUESTS_OF_PULL,
            &[&project, &repository, &number, &kind],
        )
        .await?
        .iter()
        .map(open_request)
        .collect()
    }
}
