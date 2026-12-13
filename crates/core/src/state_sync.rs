//! Keeping `msw-state` in step with the tracker, design §4–§10.
//!
//! The evaluations run as service jobs on the Postgres job queue, with no state in memory:
//!
//! - [`queue`]'s [`StateSync`] hand-off plans each target of
//!   [`item_dag::trigger::reduce`](crate::item_dag::trigger::reduce), including the write that
//!   sets an issue to `queued`, as a pair (a `reconcile` and the `evaluate` it blocks) or as a
//!   `reconcile` alone.
//! - [`queue`]'s [`EvaluateHandler`] runs each `evaluate` job with the project's [`Evaluator`]:
//!   [`evaluate`] evaluates one issue from fresh reads under the [`rule`], and [`report`] posts
//!   the blocker notes of active issues. A fresh triggered evaluation repeats once, a settle
//!   delay later, on the same job.
//! - [`item_dag::sweep`](crate::item_dag::sweep) reconciles what deliveries missed: a `sweep`
//!   job per project lists the trusted issues since its checkpoint, the DAG's active set and the
//!   code repositories' pull requests, and plans their `reconcile`, `evaluate` and
//!   `reconcile_pull` jobs at the lower [`queue::SWEEP_PRIORITY`], which a later triggered
//!   hand-off raises; a `sweep_commit` job, blocked until every one of them has finished, stores
//!   the checkpoint per repository in [`store`].
//!
//! An `evaluate` job serves every evaluator of its number: [`crate::approvals`] plans its issues
//! and pull requests on the same jobs, and the handler runs approvals after state-sync, but only
//! when [`StateSync::with_approvals`] and [`Evaluator::with_approvals`] switch them on; they are
//! off by default.
//!
//! The three handlers read their projects from a [`Served`] table, which a caller may keep
//! filling while they run, as each project's settings load.

use std::collections::HashMap;
use std::sync::{Arc, PoisonError, RwLock};

use mintswarm_domain::ids::ProjectId;

pub mod evaluate;
pub mod queue;
pub mod report;
pub mod rule;
pub mod store;

pub use evaluate::{Evaluation, Outcome, Settings};
pub use queue::{EvaluateHandler, Evaluator, StateSync};

/// What a handler serves, by project: set and read by [`ProjectId`]. A clone is a handle on the
/// same table, so the code that builds each project's entry once its settings load and the
/// handler that reads it share one.
#[derive(Debug)]
pub struct Served<V> {
    projects: Arc<RwLock<HashMap<ProjectId, Arc<V>>>>,
}

impl<V> Clone for Served<V> {
    fn clone(&self) -> Self {
        Self {
            projects: Arc::clone(&self.projects),
        }
    }
}

impl<V> Default for Served<V> {
    fn default() -> Self {
        Self {
            projects: Arc::new(RwLock::new(HashMap::new())),
        }
    }
}

impl<V> Served<V> {
    /// Sets the entry of `project`, replacing any earlier one.
    pub fn set(&self, project: &ProjectId, value: V) {
        // A writer only inserts one entry, so a poisoned table is still consistent.
        self.projects
            .write()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(project.clone(), Arc::new(value));
    }

    /// The entry of `project`, `None` when it has none.
    pub fn get(&self, project: &ProjectId) -> Option<Arc<V>> {
        self.projects
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .get(project)
            .map(Arc::clone)
    }

    /// The projects with an entry, in no set order.
    pub fn projects(&self) -> Vec<ProjectId> {
        self.projects
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .keys()
            .cloned()
            .collect()
    }
}
