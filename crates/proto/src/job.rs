//! The job loop's and the job queue's rules over the job vocabulary, beside the generated
//! `job/v1` package: the pipeline table, its planner and the counters and facts its guards read,
//! the queue model in [`queue`], the assigner pass's rules in [`assignment`] and the kind
//! projection in [`projection`].
//!
//! The generated `Executor`, `JobStatus`, `BlockReason` and `WorkItemKind` are the job DAG's
//! stored vocabulary: each writes its `as_str_name()` through `Display`, and [`specified`] walks
//! the values of any of them.

/// Version 1 of the job vocabulary, generated from `job.proto`.
pub use crate::mintswarm::job::v1;

pub mod assignment;
pub mod counters;
pub mod planner;
pub mod projection;
pub mod queue;
pub mod table;

/// Implements `Display` as `as_str_name()` for generated `job/v1` enums, so log and error text
/// names a value as it is stored.
macro_rules! display_as_str_name {
    ($($name:ident),+ $(,)?) => {
        $(
            impl ::std::fmt::Display for v1::$name {
                fn fmt(&self, f: &mut ::std::fmt::Formatter<'_>) -> ::std::fmt::Result {
                    f.write_str(self.as_str_name())
                }
            }
        )+
    };
}

display_as_str_name!(Executor, JobStatus, BlockReason, WorkItemKind);

/// Every value of a generated enum other than its `*_UNSPECIFIED`, in number order: `E::try_from`
/// over the numbers from 1 up to the first one that does not convert.
///
/// The generated enums are numbered without gaps, so this walks every specified value without a
/// table of their names.
pub fn specified<E: TryFrom<i32>>() -> impl Iterator<Item = E> {
    (1..).map_while(|number| E::try_from(number).ok())
}
