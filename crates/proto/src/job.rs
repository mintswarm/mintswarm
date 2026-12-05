//! The job loop's and the job queue's rules over the job vocabulary, beside the generated
//! `job/v1` package: the pipeline table, its planner and the counters and facts its guards read,
//! the queue model in [`queue`], the assigner pass's rules in [`assignment`] and the kind
//! projection in [`projection`].

/// Version 1 of the job vocabulary, generated from `job.proto`.
pub use crate::mintswarm::job::v1;

pub mod assignment;
pub mod counters;
pub mod planner;
pub mod projection;
pub mod queue;
pub mod table;
