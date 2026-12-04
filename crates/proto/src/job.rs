//! The job loop's rules over the job vocabulary: the pipeline table, its planner and the
//! counters and facts its guards read, beside the generated `job/v1` package.

/// Version 1 of the job vocabulary, generated from `job.proto`.
pub use crate::mintswarm::job::v1;

pub mod counters;
pub mod planner;
pub mod table;
