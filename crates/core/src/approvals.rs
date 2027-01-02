//! Approvals: the home of the plane's approvals evaluator.
//!
//! - [`approver`]: the reads behind who approves, the tracker issue's owner up its parent
//!   chain and the CODEOWNERS approval groups of a pull request's changed paths, fed into the
//!   pure rules of [`mintswarm_rules::approver`].
//! - [`trigger`]: the deliveries that plan an issue for approvals, or a pull request for the
//!   keeper, on its `evaluate` job; a `plan approved` label's delivery carries its sender.
//! - [`judge`]: the pure judge of the approve, changes, reject and help comments of an issue.
//! - [`evaluate`]: one approvals evaluation from fresh reads, which an `evaluate` job runs after
//!   state-sync; it opens the wait on a package delivery, judges or sets back
//!   a hand-set `plan approved`, judges the commands, carries out the verdicts through
//!   [`write`], and logs.
//! - [`write`]: the effects of a decision in design #548 §6.4's order, with the record as the
//!   commit point and a completion pass that finishes them after a crash, and the answers to
//!   refusals, help and near misses.
//! - `facts`: the plane facts of an evaluation: the decision with its `human` wait, the root of
//!   an approved decomposition and the `state_changed` of each value the approvals wrote.

pub mod approver;
pub mod evaluate;
pub(crate) mod facts;
pub mod judge;
pub mod trigger;
pub mod write;
#[cfg(test)]
mod write_neutralise_test;
