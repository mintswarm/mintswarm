//! What the engine reads from a run's recorded results alone: the last push, the committed
//! merges, and the attempts a failover has charged to a call. Each reads the results of the
//! [`RunView`], so a step also sees what it has just recorded itself.

use super::plan::FrameRef;
use super::state::{ReportedFact, ResultEnd};
use super::view::{ResultView, RunView};
use crate::ids::RevId;
use crate::pipeline::load::CallPlace;

/// A reported push.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Push<'a> {
    /// The position of the report among [`RunView::results`]. For a push that came late this
    /// orders the report only: the branch may have moved before results that stand earlier, so a
    /// call recorded before it is not known to be on the pushed head.
    pub at: usize,
    /// The commit it pushed.
    pub head: &'a RevId,
    /// Whether the job that pushed came late.
    pub late: bool,
}

/// The last push a result reports, a late one included; `None` when the run has not pushed yet.
pub fn last_push<'a>(view: &RunView<'a>) -> Option<Push<'a>> {
    view.results()
        .flat_map(|result| {
            result.facts.iter().filter_map(move |fact| match fact {
                ReportedFact::Pushed(head) => Some(Push {
                    at: result.at,
                    head,
                    late: result.late,
                }),
                ReportedFact::MergeCommitted | ReportedFact::Escalated(_) => None,
            })
        })
        .last()
}

/// Each result that reports a committed merge, a late one included. A refused merge reports none.
pub fn committed_merges<'a>(view: &RunView<'a>) -> impl Iterator<Item = ResultView<'a>> + use<'a> {
    view.results()
        .filter(|result| result.facts.contains(&ReportedFact::MergeCommitted))
}

/// The attempts that failovers have charged to the call at `place` in `frame`, in whatever pass,
/// since that call last finished.
///
/// A late result neither charges nor clears: its call is no longer wanted, so its end says nothing
/// about the call that replaced it.
pub fn charged_attempts(view: &RunView<'_>, frame: &FrameRef, place: &CallPlace) -> u32 {
    view.results()
        .filter(|result| !result.late && result.frame == *frame && result.place.same_call(place))
        .fold(0, |charged: u32, result| match result.end {
            ResultEnd::LostAttempt => charged.saturating_add(1),
            ResultEnd::Outcome(_) | ResultEnd::Status { .. } => 0,
            ResultEnd::Suspended => charged,
        })
}
