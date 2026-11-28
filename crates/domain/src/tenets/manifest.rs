//! The export manifest, `.mintswarm/tenets.yaml`: the packs a repository hosts for others.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::names::{Namespace, Slug};

/// What a pack's author promises its importers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Intent {
    /// Ids stay stable, tags follow semver, tenets are deprecated before removal, and a strength
    /// is raised only in a minor or major release.
    Public,
    /// No promise: the pack may change or go at any time. Another repository importing it gives
    /// a reason.
    Internal,
}

/// One exported pack.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExportedPack {
    /// The pack's directory, relative to the repository root.
    #[schemars(length(min = 1))]
    pub path: String,
    /// What the author promises.
    pub intent: Intent,
}

/// `.mintswarm/tenets.yaml`, at that path in every tenet source: a git commit, or the root of
/// an https archive. It is the export declaration; the `tenets` section of
/// `.mintswarm/config.yaml` is the import configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Tenet manifest")]
pub struct Manifest {
    /// The `@<org>/<repo>` part of every id in these packs. Declared rather than read from the
    /// source's URL, so a mirror, a fork or an archive serves the same ids.
    pub namespace: Namespace,
    /// The exported packs, keyed by pack name; a pack's id is `<namespace>:<name>`.
    #[schemars(length(min = 1))]
    pub packs: BTreeMap<Slug, ExportedPack>,
}
