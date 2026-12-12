//! The tool-call figures: how much of the agents' work the activity rules could not read.

use mintswarm_domain::facts::Fact;
use mintswarm_domain::facts::catalogue::ActivitySource;

use super::figure::{Contribution, Shape};
use super::window::Attribution;
use super::{Definition, Ledger};

/// `tool_calls_unparsed`: the share of tool calls whose shell command the activity rules could
/// not read.
///
/// - **Definition:** the tool calls whose `mintswarm.activity.source` is `unparsed`, over all
///   tool calls; unknown with no tool calls.
/// - **Numerator:** the tool calls with source `unparsed`.
/// - **Denominator:** all tool calls.
/// - **Attribution:** each tool call at its own end, so a run across a window edge splits its
///   calls.
/// - **Window:** tool calls that ended in the window, by item, stage or week.
/// - **Source facts:** `tool_call` spans.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UnparsedShare;

impl Definition for UnparsedShare {
    fn name(&self) -> String {
        "tool_calls_unparsed".to_owned()
    }

    fn attribution(&self) -> Attribution {
        Attribution::CallEnd
    }

    fn shape(&self) -> Shape {
        Shape::Ratio
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        ledger
            .facts()
            .iter()
            .any(|fact| matches!(fact, Fact::ToolCall(_)))
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        ledger
            .facts()
            .iter()
            .filter_map(|fact| match fact {
                Fact::ToolCall(call) => {
                    let unparsed = call.attributes.activity_source == ActivitySource::Unparsed;
                    Some(Contribution::one(fact, Ok(f64::from(u8::from(unparsed)))))
                }
                _ => None,
            })
            .collect()
    }
}
