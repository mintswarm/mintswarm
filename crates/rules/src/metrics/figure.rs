//! A figure: one derived value with what it rests on.
//!
//! A value, numerator and denominator are each `None` when unknown, and a report shows `None`
//! as unknown, never as 0. Every figure carries its [`Coverage`] and the instant of the newest
//! fact it rests on, from which a report shows its age.

use std::collections::BTreeMap;

use mintswarm_domain::facts::Fact;
use mintswarm_domain::facts::catalogue::{ProvenanceKind, Stage};

/// The gap of a figure whose source facts the whole ledger never holds.
pub const NEVER_RECORDED: &str = "never_recorded";

/// The gap of a contribution whose fact lacks the optional key the figure reads.
pub const MISSING_KEY: &str = "missing_key";

/// The gap of a time figure whose item depends on an item that has no root yet.
pub const NO_ROOT: &str = "no_root";

/// The gap of a time figure whose item has no `picked_up` fact.
pub const NO_PICKUP: &str = "no_pickup";

/// How a figure's value comes from its numerator and denominator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// The value is the numerator: a count or a sum; the denominator counts the contributions.
    Amount,
    /// The value is the numerator over the denominator, unknown when the denominator is 0.
    Ratio,
}

/// What one fact gives a figure.
#[derive(Clone, Debug, PartialEq)]
pub struct Contribution<'a> {
    /// The attributed fact, which places the contribution in a window and a group.
    pub fact: &'a Fact,
    /// The stage it belongs to, for a figure split by stage.
    pub stage: Option<Stage>,
    /// The name it belongs to, for a figure split by name: the row's figure is
    /// `<figure>_<split>`.
    pub split: Option<String>,
    /// The instant that places it in a window, in Unix nanoseconds, when the figure's
    /// attribution takes it from the contribution rather than from the fact.
    pub at: Option<u64>,
    /// The other facts it rests on, counted in the coverage.
    pub also: Vec<&'a Fact>,
    /// Its part of the numerator, or the gap that leaves it unknown.
    pub numerator: Result<f64, &'static str>,
    /// Its part of the denominator.
    pub denominator: f64,
}

impl<'a> Contribution<'a> {
    /// A contribution of `numerator` over 1 from `fact` alone.
    pub fn one(fact: &'a Fact, numerator: Result<f64, &'static str>) -> Self {
        Contribution {
            fact,
            stage: None,
            split: None,
            at: None,
            also: Vec::new(),
            numerator,
            denominator: 1.0,
        }
    }
}

/// What a figure's facts leave out.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Coverage {
    /// The contributing facts.
    pub facts: u64,
    /// Those of them that were reconstructed.
    pub reconstructed: u64,
    /// Each gap met, by name, with how often: the facts' provenance gaps and the figure's own.
    pub gaps: BTreeMap<String, u64>,
}

impl Coverage {
    /// The share of the contributing facts that were reconstructed; unknown without facts.
    pub fn reconstructed_share(&self) -> Option<f64> {
        (self.facts > 0).then(|| self.reconstructed as f64 / self.facts as f64)
    }

    /// Counts the gap `name` once more.
    pub fn gap(&mut self, name: &str) {
        *self.gaps.entry(name.to_owned()).or_default() += 1;
    }
}

/// One derived value.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Figure {
    pub value: Option<f64>,
    pub numerator: Option<f64>,
    pub denominator: Option<f64>,
    pub coverage: Coverage,
    /// The newest contributing fact's instant, in Unix nanoseconds.
    pub newest: Option<u64>,
}

impl Figure {
    /// A figure whose source the ledger never holds: unknown, with [`NEVER_RECORDED`].
    pub fn never_recorded() -> Self {
        let mut figure = Figure::default();
        figure.coverage.gap(NEVER_RECORDED);
        figure
    }

    /// The figure of `shape` over `contributions`. The numerator is the sum of their parts,
    /// unknown when any part is, and the denominator the sum of theirs; every fact they rest on
    /// counts in the coverage and the newest instant.
    pub fn of(shape: Shape, contributions: &[&Contribution<'_>]) -> Self {
        let mut figure = Figure::default();
        let mut numerator = Some(0.0);
        let mut denominator = 0.0;
        for contribution in contributions {
            figure.note(contribution.fact);
            for fact in &contribution.also {
                figure.note(fact);
            }
            match contribution.numerator {
                Ok(part) => numerator = numerator.map(|sum| sum + part),
                Err(gap) => {
                    numerator = None;
                    figure.coverage.gap(gap);
                }
            }
            denominator += contribution.denominator;
        }
        figure.numerator = numerator;
        figure.denominator = Some(denominator);
        figure.value = match shape {
            Shape::Amount => numerator,
            Shape::Ratio => numerator
                .filter(|_| denominator > 0.0)
                .map(|n| n / denominator),
        };
        figure
    }

    /// Counts `fact` as contributing.
    fn note(&mut self, fact: &Fact) {
        let provenance = fact.provenance();
        self.coverage.facts += 1;
        if provenance.kind == ProvenanceKind::Reconstructed {
            self.coverage.reconstructed += 1;
        }
        for gap in provenance.gaps.iter().flatten() {
            self.coverage.gap(gap);
        }
        self.newest = self.newest.max(Some(fact.instant()));
    }
}
