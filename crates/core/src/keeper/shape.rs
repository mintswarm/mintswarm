//! The approved shape's push-time record and the keeper's chain of kept heads.
//!
//! A runner reports each push of a job branch as a `HeadPushed`: the new head, the head the
//! branch was at before it, and whether the new head kept that head's shape, compared by a
//! literal `git range-diff`. The plane records it as a [`HeadShape`], one row per pushed head,
//! keyed by the repository (`owner/name`, lower-cased), the branch and the head, replacing an
//! earlier report of the same head.
//!
//! [`HeadShapes::kept_chain`] walks back from a pull request's head ([`chain`]): while the row of
//! the current head says the shape was kept and its previous head has not been seen yet, the
//! previous head joins the chain and the walk steps to it. The seen set only ends a cycle. The
//! chain is the keeper's `same_shape`: an approval anchored at one of its heads counts. A head
//! with no row, or a row that says the shape changed, ends the chain.
//!
//! [`PgHeadShapes`] keeps the rows of one project in the `pull_head_shapes` table on the job
//! queue's pool, and [`MemoryHeadShapes`] keeps them in memory for tests. Its write and its read
//! are single statements outside the queue's lock, each waiting for its answer no longer than the
//! queue's statement limit. A write whose answer is missing may have happened
//! ([`HeadShapesError::may_have_committed`]); recording the same push again is safe.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use mintswarm_domain::ids::{ProjectId, RevId};

use crate::limited::{LimitedClient, StatementError, Unanswered};
use crate::queue::PgJobQueue;

#[cfg(all(test, feature = "pg-tests"))]
mod unanswered_test;

/// One reported push of a job branch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeadShape {
    /// The repository, `owner/name`; stored lower-cased.
    pub repository: String,
    /// The job branch pushed.
    pub branch: String,
    /// The full commit id the branch was pushed to.
    pub head: String,
    /// The full commit id the branch was at before the push.
    pub previous_head: String,
    /// Whether `head` kept the shape of `previous_head`.
    pub shape_kept: bool,
}

/// What went wrong in a head shapes store.
#[derive(Debug, thiserror::Error)]
pub enum HeadShapesError {
    /// No connection could be taken from the pool.
    #[error("no database connection: {0}")]
    Pool(#[from] deadpool_postgres::PoolError),
    /// A statement failed.
    #[error("the head shapes statement failed: {0}")]
    Postgres(#[from] tokio_postgres::Error),
    /// A statement got no answer in time, and the connection is closed. A write may have
    /// happened all the same.
    #[error("the head shapes statement got no answer: {0}")]
    Unanswered(#[source] Unanswered),
}

impl HeadShapesError {
    /// Whether a write that failed this way may have happened all the same.
    pub fn may_have_committed(&self) -> bool {
        matches!(self, Self::Unanswered(error) if error.may_have_committed())
    }
}

impl From<StatementError> for HeadShapesError {
    fn from(error: StatementError) -> Self {
        match error {
            StatementError::Postgres(error) => Self::Postgres(error),
            StatementError::Unanswered(error) => Self::Unanswered(error),
        }
    }
}

/// A future a [`HeadShapes`] store returns.
pub type ShapesFuture<'a, T> =
    Pin<Box<dyn Future<Output = Result<T, HeadShapesError>> + Send + 'a>>;

/// The record of pushed heads of one project.
pub trait HeadShapes: std::fmt::Debug + Send + Sync {
    /// Records `shape`, replacing a row of the same repository, branch and head.
    fn record(&self, shape: HeadShape) -> ShapesFuture<'_, ()>;

    /// The heads reached back from `head` of `branch` in `repository` through kept rows
    /// ([`chain`]), nearest first, `head` itself left out.
    fn kept_chain<'a>(
        &'a self,
        repository: &'a str,
        branch: &'a str,
        head: &'a RevId,
    ) -> ShapesFuture<'a, Vec<RevId>>;
}

/// The chain from `head` through kept rows, as the module doc describes; `row` gives a head's
/// previous head and whether its shape was kept, `None` when the head has no row.
pub fn chain(head: &str, row: impl Fn(&str) -> Option<(String, bool)>) -> Vec<RevId> {
    let mut seen = BTreeSet::from([head.to_owned()]);
    let mut out = Vec::new();
    let mut current = head.to_owned();
    while let Some((previous, true)) = row(&current) {
        if !seen.insert(previous.clone()) {
            break;
        }
        out.push(RevId(previous.clone()));
        current = previous;
    }
    out
}

/// The rows of every head of one branch, by head: its previous head and whether it kept the shape.
type Rows = BTreeMap<String, (String, bool)>;

/// The head shapes of one project in Postgres, on the job queue's pool.
#[derive(Clone, Debug)]
pub struct PgHeadShapes {
    queue: PgJobQueue,
    project: ProjectId,
}

impl PgHeadShapes {
    /// The head shapes of `project` in the database of `queue`.
    pub fn new(queue: PgJobQueue, project: ProjectId) -> Self {
        Self { queue, project }
    }

    /// A pooled connection of the queue under its statement limit.
    async fn client(&self) -> Result<LimitedClient, HeadShapesError> {
        let object = self.queue.pool().get().await?;
        Ok(LimitedClient::new(
            object,
            self.queue.bounds().statement_limit(),
        ))
    }
}

/// Writes or replaces a row.
const UPSERT: &str = "INSERT INTO mintswarm.pull_head_shapes \
     (project_id, repository, branch, head, previous_head, shape_kept, reported_at) \
     VALUES ($1, lower($2), $3, $4, $5, $6, statement_timestamp()) \
     ON CONFLICT (project_id, repository, branch, head) DO UPDATE SET \
     previous_head = EXCLUDED.previous_head, shape_kept = EXCLUDED.shape_kept, \
     reported_at = EXCLUDED.reported_at";

/// Every row of one branch.
const BRANCH_ROWS: &str = "SELECT head, previous_head, shape_kept \
     FROM mintswarm.pull_head_shapes \
     WHERE project_id = $1 AND repository = lower($2) AND branch = $3";

impl HeadShapes for PgHeadShapes {
    fn record(&self, shape: HeadShape) -> ShapesFuture<'_, ()> {
        Box::pin(async move {
            let client = self.client().await?;
            client
                .autocommit(async {
                    let statement = client.prepare_cached(UPSERT).await?;
                    client
                        .execute(
                            &statement,
                            &[
                                &self.project.0,
                                &shape.repository,
                                &shape.branch,
                                &shape.head,
                                &shape.previous_head,
                                &shape.shape_kept,
                            ],
                        )
                        .await
                })
                .await?;
            Ok(())
        })
    }

    fn kept_chain<'a>(
        &'a self,
        repository: &'a str,
        branch: &'a str,
        head: &'a RevId,
    ) -> ShapesFuture<'a, Vec<RevId>> {
        Box::pin(async move {
            let client = self.client().await?;
            let statement = client.prepare_cached(BRANCH_ROWS).await?;
            let rows: Rows = client
                .query(&statement, &[&self.project.0, &repository, &branch])
                .await?
                .iter()
                .map(|row| (row.get(0), (row.get(1), row.get(2))))
                .collect();
            Ok(chain(&head.0, |head| rows.get(head).cloned()))
        })
    }
}

/// Head shapes in memory, for tests.
#[derive(Clone, Debug, Default)]
pub struct MemoryHeadShapes {
    rows: Arc<Mutex<BTreeMap<(String, String), Rows>>>,
}

impl MemoryHeadShapes {
    /// An empty store.
    pub fn new() -> Self {
        Self::default()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeMap<(String, String), Rows>> {
        self.rows
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

impl HeadShapes for MemoryHeadShapes {
    fn record(&self, shape: HeadShape) -> ShapesFuture<'_, ()> {
        self.lock()
            .entry((shape.repository.to_ascii_lowercase(), shape.branch))
            .or_default()
            .insert(shape.head, (shape.previous_head, shape.shape_kept));
        Box::pin(async { Ok(()) })
    }

    fn kept_chain<'a>(
        &'a self,
        repository: &'a str,
        branch: &'a str,
        head: &'a RevId,
    ) -> ShapesFuture<'a, Vec<RevId>> {
        let rows = self
            .lock()
            .get(&(repository.to_ascii_lowercase(), branch.to_owned()))
            .cloned()
            .unwrap_or_default();
        Box::pin(async move { Ok(chain(&head.0, |head| rows.get(head).cloned())) })
    }
}

#[cfg(test)]
mod tests {
    use super::chain;
    use mintswarm_domain::ids::RevId;

    fn ids(names: &[&str]) -> Vec<RevId> {
        names.iter().map(|name| RevId((*name).to_owned())).collect()
    }

    #[test]
    fn the_chain_follows_kept_rows_and_stops_at_a_changed_or_missing_one() {
        let rows = |head: &str| match head {
            "d" => Some(("c".to_owned(), true)),
            "c" => Some(("b".to_owned(), true)),
            "b" => Some(("a".to_owned(), false)),
            _ => None,
        };
        assert_eq!(chain("d", rows), ids(&["c", "b"]));
        assert_eq!(chain("b", rows), ids(&[]));
        assert_eq!(chain("z", rows), ids(&[]));
    }

    #[test]
    fn a_cycle_ends_the_chain() {
        let rows = |head: &str| match head {
            "a" => Some(("b".to_owned(), true)),
            "b" => Some(("a".to_owned(), true)),
            _ => None,
        };
        assert_eq!(chain("a", rows), ids(&["b"]));
        let itself = |_: &str| Some(("a".to_owned(), true));
        assert_eq!(chain("a", itself), ids(&[]));
    }
}
