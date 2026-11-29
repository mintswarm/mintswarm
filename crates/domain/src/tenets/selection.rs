//! What tenets are selected by: a stage's [`Selection`], and the [`Profile`] a repository
//! declares for each component.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::names::{Domain, Ident, SystemValue};
use super::tenet::Kind;

/// A component's target system and domains, from `components.<name>` in
/// `.mintswarm/config.yaml`. A tenet's `applies.system` and `applies.domain` are matched
/// against it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    /// Named target-system dimensions (lang, tier, runtime, framework, engine…), each a list of
    /// values.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub system: BTreeMap<Ident, BTreeSet<SystemValue>>,
    /// The domains it is written for.
    #[serde(default, skip_serializing_if = "BTreeSet::is_empty")]
    pub domain: BTreeSet<Domain>,
}

impl Profile {
    /// Adds `other`'s values to this profile, dimension by dimension: a work item that spans
    /// components spans their profiles.
    pub fn extend(&mut self, other: &Profile) {
        for (dimension, values) in &other.system {
            self.system
                .entry(dimension.clone())
                .or_default()
                .extend(values.iter().cloned());
        }
        self.domain.extend(other.domain.iter().cloned());
    }
}

/// What a stage renders its tenets for: the runner builds it from the job, and
/// `mintswarm-tenets render` from its flags.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    /// The artefact kinds the stage produces or judges: implement writes code, tests, docs and
    /// its commit and PR text; review judges the code, tests and docs. At least one.
    #[schemars(length(min = 1))]
    pub kinds: BTreeSet<Kind>,
    /// The components the work item names. The components whose paths match [`Self::paths`]
    /// are added to them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<String>,
    /// The paths the work item touches: a plan's footprint entries or a change's files. Empty
    /// for an artefact without paths, such as a design; a tenet's `applies.paths` is then not
    /// consulted.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
}
