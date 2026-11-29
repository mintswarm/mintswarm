//! Keeping `msw-state` in step with the tracker, design §4–§10.
//!
//! [`trigger`] reduces a normalised delivery to the issues it concerns, [`queue`] holds them in
//! one set per repository with one [`Worker`], [`evaluate`] evaluates one issue from fresh reads
//! under the [`rule`], and [`report`] posts the blocker notes of active issues.
//!
//! [`sweep`] reconciles what deliveries missed: the [`Sweeper`] lists the trusted issues updated
//! since its checkpoint and queues each with a sweep cause, and [`store`] keeps the checkpoint
//! per repository, moved on only when every evaluation of a sweep has completed.
//!
//! The queue is the repository's only one: [`crate::approvals`] queues its issues and pull
//! requests on it too, and the worker runs approvals after state-sync for the same number.

pub mod evaluate;
pub mod queue;
pub mod report;
pub mod rule;
pub mod store;
pub mod sweep;
pub mod trigger;

pub use evaluate::{Evaluation, Outcome, Settings};
pub use queue::{StateSync, Worker};
pub use sweep::{SweepTrigger, Sweeper};
