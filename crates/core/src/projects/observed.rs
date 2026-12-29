//! [`project_observed`]: the plane's one answer to whether a project is observed, from the
//! project's stored mode in `mintswarm.projects` and its latest probe verdict
//! ([`ProbeVerdicts`]). A held project, or one with no verdict yet, is not observed whatever its
//! stored mode; the stored mode is never changed here, and a reconcile still never changes it.

use mintswarm_domain::ids::ProjectId;
use mintswarm_domain::project::ProjectMode;
use tokio_postgres::Config;

use crate::limited::{AnswerLimit, LimitedClient, StatementError, Unanswered, answer_limit};
use crate::probe::{ProbeVerdict, ProbeVerdicts};
use crate::queue::LOCK_WAIT_DEFAULT;

/// A project's stored mode.
const MODE: &str = "SELECT mode FROM mintswarm.projects WHERE project_id = $1";

/// Why whether a project is observed could not be answered.
#[derive(Debug, thiserror::Error)]
pub enum ProjectObservedError {
    /// No connection to the plane's database could be made.
    #[error("cannot connect to the plane's database")]
    Connect(#[source] tokio_postgres::Error),
    /// The query failed.
    #[error("the plane's database failed")]
    Database(#[source] tokio_postgres::Error),
    /// The database did not answer in time.
    #[error(transparent)]
    Unanswered(Unanswered),
    /// The stored row holds a mode no project has.
    #[error("a stored project row holds the mode {0:?}")]
    Stored(String),
}

/// Whether a project whose stored mode is `stored` and whose latest probe verdict is `verdict` is
/// observed: only a stored `observed` project whose latest verdict passed is.
pub fn observed(stored: Option<ProjectMode>, verdict: Option<ProbeVerdict>) -> bool {
    matches!(
        (stored, verdict),
        (Some(ProjectMode::Observed), Some(ProbeVerdict::Passed))
    )
}

/// Whether `project` is observed: its stored mode, read from the database `config` names, waiting
/// at most 30 s for the connect, its startup exchange included, and for the answer, and its
/// latest verdict in `verdicts`, through [`observed`]. A project with no stored row is not
/// observed.
pub async fn project_observed(
    config: &Config,
    project: &ProjectId,
    verdicts: &ProbeVerdicts,
) -> Result<bool, ProjectObservedError> {
    let verdict = verdicts.get(project);
    let limit = AnswerLimit::new(answer_limit(LOCK_WAIT_DEFAULT));
    let client = LimitedClient::connect(config, limit.duration(), limit)
        .await
        .map_err(|error| match error {
            StatementError::Postgres(error) => ProjectObservedError::Connect(error),
            StatementError::Unanswered(error) => ProjectObservedError::Unanswered(error),
        })?;
    let row = client.query_opt(MODE, &[&project.0]).await;
    client.finish().await;
    let row = row.map_err(|error| match error {
        StatementError::Postgres(error) => ProjectObservedError::Database(error),
        StatementError::Unanswered(error) => ProjectObservedError::Unanswered(error),
    })?;
    let stored = match row {
        Some(row) => {
            let mode: String = row.try_get(0).map_err(ProjectObservedError::Database)?;
            let known = ProjectMode::ALL
                .iter()
                .copied()
                .find(|known| known.as_str() == mode)
                .ok_or(ProjectObservedError::Stored(mode))?;
            Some(known)
        }
        None => None,
    };
    Ok(observed(stored, verdict))
}
