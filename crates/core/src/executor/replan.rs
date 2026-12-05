//! The `replan` handler, a stub until the `replan` rules land: it completes every job with no
//! effect, touching neither the work-item DAG nor the queue beyond the completion.

use mintswarm_proto::job::queue::Job;

use super::{Done, HandlerFuture, PlaneJobHandler};

/// The handler of `replan`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Replan;

impl PlaneJobHandler for Replan {
    fn run(&self, _job: Job) -> HandlerFuture {
        Box::pin(async { Ok(Done::default()) })
    }
}
