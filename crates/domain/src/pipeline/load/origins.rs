//! The candidate origins of phase 4's cross-run refs, found over the occurrence walk.
//!
//! For `origin_run`, a candidate is a pipeline that is triggered neither by a `pr` trigger nor by
//! a `comment` trigger on a PR, and that has an occurrence calling `open_draft_pr`. For
//! `previous_run`, it is a pipeline with a `rematch` among its occurrences' chain entries or its
//! trigger's `limit.exceeded` chain. Occurring is an over-approximation of reaching: whether the
//! referenced output is assigned on every path to the ref is phase 7's question, and a candidate
//! that the program never reaches is still checked here.

use super::driver::Ir;
use super::resolve::{action_chains, site_chains};
use super::walk::{Called, Occurrence};
use crate::pipeline::call::{Chain, ChainEntry};
use crate::pipeline::scalar::Name;
use crate::pipeline::trigger::{CommentSubject, TriggerOn};

/// The candidate origins of each run provider.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Origins {
    /// The candidates of `origin_run`, sorted.
    origin_run: Vec<Name>,
    /// The candidates of `previous_run`, sorted.
    previous_run: Vec<Name>,
}

/// Whether `chain` holds a `rematch`.
fn rematches(chain: &Chain) -> bool {
    chain
        .0
        .iter()
        .any(|entry| matches!(entry, ChainEntry::Rematch))
}

impl Origins {
    /// The candidate origins of the pipelines of `ir`, over their occurrences `found`.
    pub(super) fn new(ir: &Ir, found: &[Occurrence<'_>]) -> Origins {
        let mut origins = Origins::default();
        for (name, defined) in &ir.namespace.pipelines {
            let own = || found.iter().filter(move |o| o.pipeline == name);
            let pr_subject = match &defined.value.trigger.on {
                TriggerOn::Pr(_) => true,
                TriggerOn::Comment(comment) => matches!(comment.subject, CommentSubject::Pr(_)),
                TriggerOn::Issue(_) => false,
            };
            let opens_pr = own().any(|o| {
                matches!(o.called, Called::Builtin(signature) if signature.name == "open_draft_pr")
            });
            if !pr_subject && opens_pr {
                origins.origin_run.push(name.clone());
            }
            let trigger_rematches = defined
                .value
                .trigger
                .limit
                .as_ref()
                .is_some_and(|limit| rematches(&limit.exceeded));
            let occurrence_rematches = own().any(|o| {
                site_chains(o.site).any(rematches)
                    || matches!(o.called, Called::Instance(action) if action_chains(action).any(rematches))
            });
            if trigger_rematches || occurrence_rematches {
                origins.previous_run.push(name.clone());
            }
        }
        origins
    }

    /// The candidate origins of the run provider `provider`; empty for any other provider.
    pub(super) fn candidates(&self, provider: &str) -> &[Name] {
        match provider {
            "origin_run" => &self.origin_run,
            "previous_run" => &self.previous_run,
            _ => &[],
        }
    }
}
