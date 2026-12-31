//! The component labels a project names its components by on its tracker: one resolver,
//! [`ComponentLabels`], built from a `tracker.components` block, for every reader and writer.
//!
//! The block's `source` says where the tracker keeps an item's components: `labels`, or `field`
//! when it is absent. Its `label` is the label template, which holds [`NAME`] exactly once and
//! may carry any prefix or suffix, or none: `component:{name}`, `svc:{name}` and a bare `{name}`
//! are all templates. Its optional `labels` maps a component's name to its exact label, for
//! labels no one template builds, such as `svc:station` beside `infra`. A component's label is
//! its `labels` entry when there is one, else the template with its name in place of [`NAME`].
//!
//! Labels mode requires the template. Field mode does not, and builds [`DEFAULT_TEMPLATE`] when
//! it is absent, for the pull request labels a project in field mode still gets.
//!
//! A label names a component only when it is the label built for a declared component, compared
//! ignoring ASCII case as GitHub compares label names ([`ComponentLabels::name_of`]). So a bare
//! template never reads `bug` as a component unless `bug` is declared, and a label for a
//! component no one declared names none.

use std::collections::BTreeMap;
use std::fmt;

use serde_json::Value;

/// The placeholder a component label template holds once, for the component's name.
pub const NAME: &str = "{name}";

/// The label template in field mode when the block names none.
pub const DEFAULT_TEMPLATE: &str = "component:{name}";

/// Where the tracker keeps an item's components.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Source {
    /// In labels, which the readers read through the mapping.
    Labels,
    /// In a field; the labels are written on pull requests only.
    #[default]
    Field,
}

/// Why a `tracker.components` block does not resolve, or its labels do not suit the components.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// The block is not a mapping.
    Block,
    /// `source` is neither `labels` nor `field`.
    Source {
        /// The source as given, in JSON.
        source: String,
    },
    /// Labels mode names no `label` template.
    MissingTemplate,
    /// The `label` template is not a string holding [`NAME`] exactly once.
    Template {
        /// The template as given, in JSON.
        template: String,
    },
    /// `labels` is not a mapping of names to non-empty label strings.
    Labels,
    /// A `labels` key names no declared component.
    Undeclared {
        /// The key.
        name: String,
    },
    /// Two declared components are given the same label, ignoring ASCII case.
    Shared {
        /// The first component, in name order.
        first: String,
        /// The second component.
        second: String,
        /// The label they share.
        label: String,
    },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Block => f.write_str("config: tracker.components must be a mapping"),
            Error::Source { source } => write!(
                f,
                "config: tracker.components.source {source} must be labels or field"
            ),
            Error::MissingTemplate => f.write_str(
                "config: tracker.components.label is required when tracker.components.source is \
                 labels",
            ),
            Error::Template { template } => write!(
                f,
                "config: tracker.components.label {template} must hold {NAME} exactly once"
            ),
            Error::Labels => f.write_str(
                "config: tracker.components.labels must map component names to non-empty labels",
            ),
            Error::Undeclared { name } => write!(
                f,
                "config: tracker.components.labels names {name:?}, which is not a component"
            ),
            Error::Shared {
                first,
                second,
                label,
            } => write!(
                f,
                "config: tracker.components gives components {first:?} and {second:?} the same \
                 label {label:?}"
            ),
        }
    }
}

impl std::error::Error for Error {}

/// The component labels of a `tracker.components` block: its source, its label template split at
/// its one [`NAME`], and its per-name labels.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ComponentLabels {
    source: Source,
    prefix: String,
    suffix: String,
    labels: BTreeMap<String, String>,
}

impl Default for ComponentLabels {
    /// Field mode with [`DEFAULT_TEMPLATE`] and no per-name labels, as an absent block reads.
    fn default() -> Self {
        Self::template(Source::Field, DEFAULT_TEMPLATE).unwrap_or_else(|| Self {
            source: Source::Field,
            prefix: String::new(),
            suffix: String::new(),
            labels: BTreeMap::new(),
        })
    }
}

impl ComponentLabels {
    /// The resolver of `template` in `source`, with no per-name labels; `None` unless it holds
    /// [`NAME`] exactly once.
    fn template(source: Source, template: &str) -> Option<Self> {
        let (prefix, suffix) = template.split_once(NAME)?;
        (!suffix.contains(NAME)).then(|| Self {
            source,
            prefix: prefix.to_owned(),
            suffix: suffix.to_owned(),
            labels: BTreeMap::new(),
        })
    }

    /// The resolver of the `tracker.components` block `block`, `None` when it is absent.
    ///
    /// An absent `source` or `field` is field mode, `labels` labels mode, and any other value an
    /// error. Labels mode requires `label`; field mode reads an absent one as
    /// [`DEFAULT_TEMPLATE`]. `label` must hold [`NAME`] exactly once, with anything around it or
    /// nothing. `labels`, when given, must map names to non-empty strings. Whether its keys are
    /// declared components is [`checked`](Self::checked) apart.
    pub fn from_block(block: Option<&Value>) -> Result<Self, Error> {
        let Some(block) = block else {
            return Ok(Self::default());
        };
        let block = block.as_object().ok_or(Error::Block)?;
        let source = match block.get("source") {
            None => Source::Field,
            Some(Value::String(source)) if source == "field" => Source::Field,
            Some(Value::String(source)) if source == "labels" => Source::Labels,
            Some(other) => {
                return Err(Error::Source {
                    source: other.to_string(),
                });
            }
        };
        let mut resolved = match (block.get("label"), source) {
            (None, Source::Labels) => return Err(Error::MissingTemplate),
            (None, Source::Field) => Self::default(),
            (Some(Value::String(template)), _) => {
                Self::template(source, template).ok_or_else(|| Error::Template {
                    template: Value::String(template.clone()).to_string(),
                })?
            }
            (Some(other), _) => {
                return Err(Error::Template {
                    template: other.to_string(),
                });
            }
        };
        if let Some(labels) = block.get("labels") {
            let labels = labels.as_object().ok_or(Error::Labels)?;
            for (name, label) in labels {
                match label {
                    Value::String(label) if !label.is_empty() => {
                        resolved.labels.insert(name.clone(), label.clone());
                    }
                    _ => return Err(Error::Labels),
                }
            }
        }
        Ok(resolved)
    }

    /// Where the block says the tracker keeps an item's components.
    pub fn source(&self) -> Source {
        self.source
    }

    /// Whether the components are read from labels: labels mode.
    pub fn reads_labels(&self) -> bool {
        self.source == Source::Labels
    }

    /// The label of the component `name`: its per-name label when there is one, else the
    /// template with `name` in place of [`NAME`].
    pub fn label(&self, name: &str) -> String {
        match self.labels.get(name) {
            Some(label) => label.clone(),
            None => format!("{}{name}{}", self.prefix, self.suffix),
        }
    }

    /// These labels, once they suit the declared components `names`: every per-name label's key
    /// is one of them, and no two of them are given the same label, ignoring ASCII case.
    pub fn checked<N: AsRef<str>>(self, names: impl IntoIterator<Item = N>) -> Result<Self, Error> {
        let mut names: Vec<String> = names.into_iter().map(|n| n.as_ref().to_owned()).collect();
        names.sort();
        names.dedup();
        if let Some(name) = self.labels.keys().find(|key| !names.contains(key)) {
            return Err(Error::Undeclared { name: name.clone() });
        }
        let mut seen: BTreeMap<String, &str> = BTreeMap::new();
        for name in &names {
            let label = self.label(name);
            if let Some(first) = seen.insert(label.to_ascii_lowercase(), name) {
                return Err(Error::Shared {
                    first: first.to_owned(),
                    second: name.clone(),
                    label,
                });
            }
        }
        Ok(self)
    }

    /// The declared component of `names` whose label is `label`, ignoring ASCII case; `None`
    /// when no declared component's label is.
    pub fn name_of<N: AsRef<str>>(
        &self,
        label: &str,
        names: impl IntoIterator<Item = N>,
    ) -> Option<N> {
        names
            .into_iter()
            .find(|name| self.label(name.as_ref()).eq_ignore_ascii_case(label))
    }

    /// The declared components of `names` that `labels` carry, in label order and each once.
    pub fn names_of<L: AsRef<str>, N: AsRef<str>>(
        &self,
        labels: &[L],
        names: impl IntoIterator<Item = N>,
    ) -> Vec<String> {
        let names: Vec<N> = names.into_iter().collect();
        let mut found: Vec<String> = Vec::new();
        for label in labels {
            if let Some(name) = self.name_of(label.as_ref(), names.iter().map(AsRef::as_ref))
                && !found.iter().any(|known| known == name)
            {
                found.push(name.to_owned());
            }
        }
        found
    }
}
