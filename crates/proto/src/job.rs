//! The job vocabulary and the job queue's hand-written rules: the generated [`v1`] package, the
//! queue model in [`queue`], the assigner pass's rules in [`assignment`] and the kind projection
//! in [`projection`].

pub use crate::mintswarm::job::v1;

pub mod assignment;
pub mod projection;
pub mod queue;
