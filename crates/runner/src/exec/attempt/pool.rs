//! The worker pool: at most `workers` attempts at once, each under its own supervisor.
//!
//! The pool spawns nothing. [`WorkerPool::run`] returns a future that waits for one of the
//! pool's permits and then supervises the attempt; its caller drives it, so neither the adapter
//! nor its reader needs to be `Send`. [`WorkerPool::shutdown`] stops every running attempt through
//! the stop ladder as `cancelled` and waits until every permit has come back. Dropping the pool
//! only sets the shutdown; a group still alive when its attempt's future is dropped gets SIGKILL.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::SystemTime;

use tokio::sync::{Semaphore, watch};

use super::{
    AttemptError, AttemptReport, AttemptSpec, Recovery, SupervisorSettings, ToolSource, TreeSource,
    recover,
};
use crate::exec::store::{Store, StoreError};
use crate::exec::tools;
use crate::harness::adapter::HarnessAdapter;

/// The runner's workers, over one store and one harness adapter.
pub struct WorkerPool<A> {
    store: Arc<Mutex<Store>>,
    adapter: A,
    settings: SupervisorSettings,
    workers: u32,
    permits: Semaphore,
    shutdown: watch::Sender<bool>,
    watching: watch::Receiver<bool>,
    recovery: Recovery,
}

impl<A> std::fmt::Debug for WorkerPool<A> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerPool")
            .field("workers", &self.workers)
            .field("settings", &self.settings)
            .field("recovery", &self.recovery)
            .finish_non_exhaustive()
    }
}

impl<A: HarnessAdapter> WorkerPool<A> {
    /// A pool of `workers` workers, at least one, over `store`. It first recovers the attempts
    /// a runner left unfinished in the store, then sweeps the tool directories a killed runner
    /// left in `tool_parent`, the system temporary directory in production.
    pub fn start(
        store: Arc<Mutex<Store>>,
        workers: u64,
        settings: SupervisorSettings,
        adapter: A,
        tool_parent: &Path,
    ) -> Result<WorkerPool<A>, StoreError> {
        let mut recovery = {
            let mut store = store.lock().unwrap_or_else(PoisonError::into_inner);
            recover(&mut store, SystemTime::now())?
        };
        recovery.swept = tools::sweep(tool_parent);
        if !recovery.lost.is_empty() {
            tracing::warn!(
                lost = recovery.lost.len(),
                killed = recovery.killed.len(),
                "attempts left unfinished by an earlier runner are lost"
            );
        }
        let workers = u32::try_from(workers.max(1)).unwrap_or(u32::MAX);
        let (shutdown, watching) = watch::channel(false);
        Ok(WorkerPool {
            store,
            adapter,
            settings,
            workers,
            permits: Semaphore::new(workers as usize),
            shutdown,
            watching,
            recovery,
        })
    }

    /// What the start's recovery did.
    pub fn recovery(&self) -> &Recovery {
        &self.recovery
    }

    /// How many attempts run at once at most.
    pub fn workers(&self) -> u32 {
        self.workers
    }

    /// Waits for a free worker, then supervises the attempt of `spec` in the tree of `tree`
    /// with the tool directory of `tools`; see [`super::run`]. A pool that is shutting down
    /// starts no attempt.
    pub async fn run(
        &self,
        spec: &AttemptSpec,
        tree: &dyn TreeSource,
        tools: &dyn ToolSource,
    ) -> Result<AttemptReport, AttemptError> {
        let _permit = self
            .permits
            .acquire()
            .await
            .map_err(|_| AttemptError::ShutDown)?;
        if *self.watching.borrow() {
            return Err(AttemptError::ShutDown);
        }
        super::run(
            spec,
            tree,
            tools,
            &self.store,
            &self.adapter,
            &self.settings,
            &self.watching,
        )
        .await
    }

    /// Stops every running attempt as `cancelled`, through the stop ladder, and waits until
    /// every worker is free. No attempt starts afterwards.
    pub async fn shutdown(&self) {
        self.shutdown.send_replace(true);
        if let Ok(all) = self.permits.acquire_many(self.workers).await {
            drop(all);
        }
    }
}

impl<A> Drop for WorkerPool<A> {
    fn drop(&mut self) {
        self.shutdown.send_replace(true);
    }
}
