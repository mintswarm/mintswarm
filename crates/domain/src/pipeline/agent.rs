//! Agents and custom artefact kinds, the entries under a document's `agents` and `artefacts`.

use schemars::JsonSchema;
use serde::Deserialize;

use super::refs::FileRef;

/// An agent definition. Every key is optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Agent {
    /// The model it runs on.
    #[serde(default)]
    pub model: Option<String>,
    /// The reasoning effort.
    #[serde(default)]
    pub effort: Option<String>,
    /// The harness that runs it.
    #[serde(default)]
    pub harness: Option<String>,
    /// Its fragments, in order; empty when absent.
    #[serde(default)]
    pub fragments: Vec<FileRef>,
}

/// The format of a custom kind's artefacts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum KindFormat {
    /// Markdown, the default.
    #[default]
    Markdown,
    /// HTML.
    Html,
}

/// A custom artefact kind, an entry under `artefacts`. Every key is optional.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CustomKind {
    /// `markdown` or `html`; `markdown` when absent.
    #[serde(default)]
    pub format: KindFormat,
    /// The artefact template.
    #[serde(default)]
    pub template: Option<FileRef>,
    /// The instructions an agent writing the kind follows.
    #[serde(default)]
    pub instructions: Option<FileRef>,
}
