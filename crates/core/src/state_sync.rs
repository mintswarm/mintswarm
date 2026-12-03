//! Keeping `msw-state` in step with the tracker, design §4–§10.
//!
//! The evaluations run as service jobs on the Postgres job queue, with no state in memory:
//!
//! - [`trigger`] reduces a normalised delivery to the issues it concerns, and [`queue`]'s
//!   [`StateSync`] hand-off coalesces one `evaluate` job per number of a project.
//! - [`queue`]'s [`EvaluateHandler`] runs each `evaluate` job with the project's [`Evaluator`]:
//!   [`evaluate`] evaluates one issue from fresh reads under the [`rule`], and [`report`] posts
//!   the blocker notes of active issues. A fresh triggered evaluation repeats once, a settle
//!   delay later, on the same job.
//! - [`sweep`] reconciles what deliveries missed: a `sweep` job per project lists the trusted
//!   issues updated since its checkpoint and plans an `evaluate` job for each with a sweep
//!   cause, and a `sweep_commit` job, blocked until every one of them has finished, stores the
//!   checkpoint per repository in [`store`].
//!
//! An `evaluate` job serves every evaluator of its number: [`crate::approvals`] plans its issues
//! and pull requests on the same jobs, and the handler runs approvals after state-sync.

pub mod evaluate;
pub mod queue;
pub mod report;
pub mod rule;
pub mod store;
pub mod sweep;
pub mod trigger;

pub use evaluate::{Evaluation, Outcome, Settings};
pub use queue::{EvaluateHandler, Evaluator, StateSync};
pub use sweep::{SweepCommitHandler, SweepHandler};
