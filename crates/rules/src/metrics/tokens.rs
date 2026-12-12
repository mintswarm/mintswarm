//! The token figures: the four classes kept apart, per item and stage, and total context.
//!
//! No figure sums or weights the classes, since weights are prices. Where one figure is needed,
//! it is output, with total context beside it.

use mintswarm_domain::facts::catalogue::Tokens;

use super::figure::{Contribution, Shape};
use super::window::Attribution;
use super::{Definition, Ledger, stage_runs};

/// A token class.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Class {
    /// Input read neither from nor into the cache.
    UncachedInput,
    /// Input written into the cache.
    CacheWrite,
    /// Input read from the cache.
    CacheRead,
    Output,
}

impl Class {
    /// The class's part of the figure name.
    fn as_str(self) -> &'static str {
        match self {
            Class::UncachedInput => "uncached_input",
            Class::CacheWrite => "cache_write",
            Class::CacheRead => "cache_read",
            Class::Output => "output",
        }
    }

    /// The class's tokens in `tokens`, or the gap that leaves them unknown.
    fn of(self, tokens: &Tokens) -> Result<f64, &'static str> {
        let count = match self {
            Class::UncachedInput => tokens
                .input
                .checked_sub(tokens.cache_read)
                .and_then(|rest| rest.checked_sub(tokens.cache_creation))
                .ok_or(NEGATIVE_UNCACHED)?,
            Class::CacheWrite => tokens.cache_creation,
            Class::CacheRead => tokens.cache_read,
            Class::Output => tokens.output,
        };
        Ok(count as f64)
    }
}

/// The gap of a run whose input tokens are fewer than its two cache classes together.
pub const NEGATIVE_UNCACHED: &str = "negative_uncached_input";

/// `tokens_<class>`: the tokens of one class that stage runs used, per item and stage.
///
/// - **Definition:** the sum over the stage runs of the run's tokens of the class: uncached
///   input is `gen_ai.usage.input_tokens` less both cache classes, cache write is
///   `gen_ai.usage.cache_creation.input_tokens`, cache read is
///   `gen_ai.usage.cache_read.input_tokens` and output is `gen_ai.usage.output_tokens`. A run
///   whose input is less than its cache classes leaves uncached input unknown, with the gap
///   `negative_uncached_input`. Output is the one figure to show where only one fits.
/// - **Numerator:** that sum; it is the value.
/// - **Denominator:** the stage runs summed.
/// - **Attribution:** each run at its end.
/// - **Window:** runs that ended in the window, split by item, stage or week and by the run's
///   stage.
/// - **Source facts:** `stage_run` spans.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TokenClass(pub Class);

impl Definition for TokenClass {
    fn name(&self) -> String {
        format!("tokens_{}", self.0.as_str())
    }

    fn attribution(&self) -> Attribution {
        Attribution::RunEnd
    }

    fn shape(&self) -> Shape {
        Shape::Amount
    }

    fn per_stage(&self) -> bool {
        true
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        stage_runs(ledger).next().is_some()
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        runs(ledger, |tokens| self.0.of(tokens))
    }
}

/// `tokens_total_context`: the input stage runs read, cached or not, per item and stage.
///
/// - **Definition:** the sum over the stage runs of `gen_ai.usage.input_tokens`, which counts
///   uncached input and both cache classes; it is shown beside output, never summed with it.
/// - **Numerator:** that sum; it is the value.
/// - **Denominator:** the stage runs summed.
/// - **Attribution:** each run at its end.
/// - **Window:** runs that ended in the window, split by item, stage or week and by the run's
///   stage.
/// - **Source facts:** `stage_run` spans.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TotalContext;

impl Definition for TotalContext {
    fn name(&self) -> String {
        "tokens_total_context".to_owned()
    }

    fn attribution(&self) -> Attribution {
        Attribution::RunEnd
    }

    fn shape(&self) -> Shape {
        Shape::Amount
    }

    fn per_stage(&self) -> bool {
        true
    }

    fn recorded(&self, ledger: &Ledger) -> bool {
        stage_runs(ledger).next().is_some()
    }

    fn contributions<'a>(&self, ledger: &'a Ledger) -> Vec<Contribution<'a>> {
        runs(ledger, |tokens| Ok(tokens.input as f64))
    }
}

/// One contribution per stage run, of its stage, with `part` of its tokens.
fn runs<'a>(
    ledger: &'a Ledger,
    part: impl Fn(&Tokens) -> Result<f64, &'static str>,
) -> Vec<Contribution<'a>> {
    stage_runs(ledger)
        .map(|(fact, run)| Contribution {
            stage: Some(run.attributes.run.stage),
            ..Contribution::one(fact, part(&run.attributes.tokens))
        })
        .collect()
}
