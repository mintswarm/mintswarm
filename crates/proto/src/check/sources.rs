//! The `sources` field of a `StageJob` and a `StepJob`: its receive checks and
//! its conversion to and from the domain's
//! [`SourceRefs`](mintswarm_domain::source_ref::SourceRefs).
//!
//! One helper parses and checks the field, so the wire checks and the public
//! conversions read every locator with one parser and refuse it with one
//! typed error.

use mintswarm_domain::source_ref::{self as domain, RepoLocator};

use super::{At, ReceiveError, Rule, full_name};
use crate::runner::v1::{SourceRefs, StageJob, StepJob, source_refs};

/// The domain sources the job's `sources` field holds, under the job at `at`.
///
/// An absent field, or one with no sources, is no sources. Each source's
/// `locator` and then each of its `forks` must be `owner/name`; a source whose
/// locator equals an earlier one, ignoring ASCII case, is `DuplicateSource`. A
/// fork repeated, under one source or several, is accepted.
pub(super) fn source_refs(
    at: &At<'_>,
    m: Option<&SourceRefs>,
) -> Result<domain::SourceRefs, ReceiveError> {
    let Some(m) = m else {
        return Ok(domain::SourceRefs::empty());
    };
    let at = at.child("sources");
    let mut sources: Vec<domain::SourceRepo> = Vec::with_capacity(m.sources.len());
    for (index, source) in m.sources.iter().enumerate() {
        let at = at.item("sources", index);
        let locator = at.repo_locator("locator", &source.locator)?;
        let forks = source
            .forks
            .iter()
            .enumerate()
            .map(|(index, fork)| at.item("forks", index).repo_locator("", fork))
            .collect::<Result<Vec<RepoLocator>, ReceiveError>>()?;
        if sources.iter().any(|earlier| earlier.locator == locator) {
            return Err(at.fail("locator", Rule::DuplicateSource));
        }
        sources.push(domain::SourceRepo { locator, forks });
    }
    Ok(domain::SourceRefs::new(sources))
}

impl StageJob {
    /// The job's source repositories as the domain's `SourceRefs`: none when
    /// `sources` is absent, and the receive check's error when it breaks a
    /// rule.
    pub fn source_refs(&self) -> Result<domain::SourceRefs, ReceiveError> {
        let name = full_name::<Self>();
        source_refs(&At::root(&name), self.sources.as_ref())
    }
}

impl StepJob {
    /// The job's source repositories as the domain's `SourceRefs`: none when
    /// `sources` is absent, and the receive check's error when it breaks a
    /// rule.
    pub fn source_refs(&self) -> Result<domain::SourceRefs, ReceiveError> {
        let name = full_name::<Self>();
        source_refs(&At::root(&name), self.sources.as_ref())
    }
}

impl From<&domain::SourceRefs> for SourceRefs {
    /// Each source and fork as its locator's text, as given, in order.
    fn from(refs: &domain::SourceRefs) -> Self {
        SourceRefs {
            sources: refs
                .sources()
                .iter()
                .map(|source| source_refs::SourceRepo {
                    locator: source.locator.to_string(),
                    forks: source.forks.iter().map(ToString::to_string).collect(),
                })
                .collect(),
        }
    }
}
