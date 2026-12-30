//! The recompute's triggers: the push hook that wakes a project's loop, and the loop, which
//! recomputes once at its start and on each wake.

use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, PoisonError, RwLock};

use deadpool_postgres::Pool;
use mintswarm_domain::auth::AcceptancePolicy;
use mintswarm_domain::ids::ProjectId;
use tokio::sync::Notify;

use super::{
    DefaultNames, Placement, PlacementReads, RecomputeError, Recomputed, Unavailable, recompute,
};
use crate::watch::{HandOff, Normalised, settings_push};

/// The wake of each project's [`accepted_loop`], keyed by project. A clone is a handle on the
/// same table.
#[derive(Clone, Debug, Default)]
pub struct AcceptedMarks {
    wakes: Arc<RwLock<HashMap<ProjectId, Arc<Notify>>>>,
}

impl AcceptedMarks {
    /// Registers `project`, replacing any earlier entry, and gives the wake its loop waits on.
    pub fn register(&self, project: &ProjectId) -> Arc<Notify> {
        let wake = Arc::new(Notify::new());
        // A writer only inserts one entry, so a poisoned table is still consistent.
        self.wakes
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(project.clone(), Arc::clone(&wake));
        wake
    }

    /// Wakes `project`'s loop, and says whether it is registered. A wake while the loop
    /// recomputes is kept for its next wait.
    pub fn wake(&self, project: &ProjectId) -> bool {
        let wakes = self.wakes.read().unwrap_or_else(PoisonError::into_inner);
        let Some(wake) = wakes.get(project) else {
            return false;
        };
        wake.notify_one();
        true
    }
}

/// The ingest hook that wakes a project's [`accepted_loop`] on a stored `push` that may move one
/// of its accepted states, as [`Placement::wakes`] says from the repository and branch
/// [`settings_push`] reads and the default branch's name `names` keeps. Only this instance's
/// loops are woken; the others recompute on their own next push or at their start.
pub fn pushes(
    marks: &AcceptedMarks,
    placements: Arc<BTreeMap<ProjectId, Placement>>,
    names: DefaultNames,
) -> HandOff {
    let marks = marks.clone();
    Arc::new(move |project: &ProjectId, normalised: &Normalised| {
        let Some((repository, branch)) = settings_push(normalised) else {
            return;
        };
        let Some(placement) = placements.get(project) else {
            return;
        };
        if placement.wakes(&repository, &branch, names.get(project).as_ref()) {
            marks.wake(project);
        }
    })
}

/// What one run of [`accepted_loop`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AcceptedReport {
    /// A row was written or removed.
    Moved,
    /// The rows stay as they were.
    Unchanged,
    /// An ownership read is unavailable; every row stays where it is.
    Unavailable(Unavailable),
    /// The store failed, or other writers kept changing the rows; every row this run read
    /// stays where it is.
    Failed(String),
}

impl From<Result<Recomputed, RecomputeError>> for AcceptedReport {
    fn from(result: Result<Recomputed, RecomputeError>) -> Self {
        match result {
            Ok(Recomputed::Moved) => Self::Moved,
            Ok(Recomputed::Unchanged) => Self::Unchanged,
            Err(RecomputeError::Unavailable(unavailable)) => Self::Unavailable(unavailable),
            Err(error) => Self::Failed(error_chain(&error)),
        }
    }
}

/// `error` and its sources, joined by `: `.
fn error_chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(": ");
        text.push_str(&cause.to_string());
        source = cause.source();
    }
    text
}

/// Keeps `placement`'s accepted states up to date for as long as it runs; it never returns. It
/// recomputes them with [`recompute`] over `pool` and `reads`, under `policy`, once at its start
/// and again each time `wake` is notified, and reports each run's outcome. A failed run changes
/// nothing, and the next wake tries again.
pub async fn accepted_loop(
    pool: Pool,
    reads: PlacementReads,
    placement: Placement,
    policy: Option<AcceptancePolicy>,
    names: DefaultNames,
    wake: Arc<Notify>,
    mut report: impl FnMut(AcceptedReport),
) {
    loop {
        report(
            recompute(&pool, &reads, &placement, policy, &names)
                .await
                .into(),
        );
        wake.notified().await;
    }
}
