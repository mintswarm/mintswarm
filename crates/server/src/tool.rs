//! `mintswarm-server tool`: the plane's jobs and built-ins, each run for one subject from the
//! command line, as `mintswarm-runner tool` runs the runner's tools. Each entry is named after the
//! job or built-in it runs and calls the same code the plane runs, so the dogfood session reaches
//! a plane job through the plane app rather than a code path of its own.
//!
//! - [`file_tickets`]: `tool file-tickets`, the `file_tickets` built-in for one parent: an
//!   approved decomposition's children filed as the keeper.
//! - [`close_issue`]: `tool close-issue`, the keeper's issue close for one issue: closed as
//!   completed when a merged pull request delivered it, or as not planned when another issue
//!   replaced it, on the keeper's Q&A record of that decision.
//! - [`settle_threads`]: `tool settle-threads` resolves a pull request's settled review threads
//!   before approval is asked, and says which others are open.

pub mod close_issue;
pub mod file_tickets;
pub mod settle_threads;
