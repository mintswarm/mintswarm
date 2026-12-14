//! The one rule for a pipeline pull request: a pull request a mintswarm pipeline lands, whose
//! `mintswarm/landing` check the session or the keeper posts. Until the engine derives pipeline
//! pull requests from the compiled program (#1616), and replaces this rule, one is a pull
//! request whose head branch is under `mintswarm/` and whose author is the bee.
//!
//! The keeper's skipped poster ([`super::skipped`]) uses it to leave pipeline pull requests to
//! their pipeline, and the success post ([`super::landing_success`]) reuses it. The bee's logins
//! come from its App configs; the author is compared with each with or without its `[bot]`
//! suffix, ignoring ASCII case, as [`is_bee`] compares a thread's author. The prefix
//! includes the slash, so a `mintswarm-glossary/` head is not a pipeline pull request.

use mintswarm_domain::review_threads::is_bee;
use mintswarm_domain::tracker::{Login, PullDetail};

/// The head branch prefix of a pipeline pull request, its slash included.
pub const PIPELINE_BRANCH_PREFIX: &str = "mintswarm/";

/// Whether `pull` is a pipeline pull request: its head branch starts with
/// [`PIPELINE_BRANCH_PREFIX`] and its author is one of `bees`. A pull request whose author was
/// deleted, or any pull request when `bees` is empty, is not one.
pub fn is_pipeline_pull(pull: &PullDetail, bees: &[Login]) -> bool {
    pull.branch.0.starts_with(PIPELINE_BRANCH_PREFIX)
        && pull
            .author
            .as_ref()
            .is_some_and(|author| bees.iter().any(|bee| is_bee(author, bee)))
}
