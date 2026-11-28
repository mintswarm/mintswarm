//! The import configuration: the `tenets` section of `.mintswarm/config.yaml`.
//!
//! What needs the imported packs themselves is checked elsewhere: an override that lowers a
//! tenet's declared strength gives a reason, importing another repository's internal pack gives
//! a reason, an override names a tenet the pack has, and a derivable parameter isn't set here.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};

use super::names::{Ident, PackName, Slug};
use super::pack::Scalar;
use super::tenet::Strength;

/// Which side wins where a repository's own conventions and a tenet disagree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum Precedence {
    /// The tenets win.
    Tenets,
    /// The conventions win.
    Conventions,
}

/// The repository's own instruction documents, and which wins where they and a tenet disagree.
/// The order an agent follows is: the overrides here, then the winner, then the other, then
/// memories. A stage follows the winner and reports each conflict it finds.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Conventions {
    /// Globs over the repository's instruction documents (`AGENTS.md`, `CONTRIBUTING.md`,
    /// `docs/conventions/**`…).
    #[schemars(length(min = 1))]
    pub paths: Vec<String>,
    /// Which side wins; required, with no default.
    pub precedence: Precedence,
}

/// How an external pack is pinned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pin {
    /// A release tag, resolved to a hash and locked.
    Tag(String),
    /// A 40- or 64-digit commit, or `sha256:` and an archive's 64-digit digest.
    Hash(String),
}

/// Where an imported pack comes from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Origin {
    /// This repository, read at the job's base commit and located by its manifest; no pin.
    SelfRepo,
    /// Another repository or archive, read-only, at a pin.
    External {
        /// The `https://`, `git+https://` or `git+ssh://` URL.
        url: String,
        /// The tag or hash it is used at.
        pin: Pin,
    },
}

/// One tenet's override.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Override {
    /// The tenet applies at this strength. A strength lower than the declared one needs a
    /// reason, which is checked against the pack.
    Strength {
        /// The strength it applies at.
        strength: Strength,
        /// Why, if given.
        reason: Option<String>,
    },
    /// The tenet isn't applied at all: not rendered to any stage, and its findings aren't
    /// interpreted.
    Skip {
        /// Why.
        reason: String,
    },
}

/// One imported pack.
#[derive(Debug, Clone, PartialEq)]
pub struct Source {
    /// The pack, `@<org>/<repo>:<pack>`.
    pub pack: PackName,
    /// Where it comes from.
    pub origin: Origin,
    /// Whether it applies; `true` unless set.
    pub enabled: bool,
    /// How strongly it weighs against other packs, from 0 to 1, if set.
    pub bias: Option<f64>,
    /// Why this repository imports another repository's internal pack.
    pub reason: Option<String>,
    /// Values for parameters the repository records nowhere else.
    pub parameters: BTreeMap<Ident, Scalar>,
    /// Overrides, keyed by the tenet's slug within the pack.
    pub overrides: BTreeMap<Slug, Override>,
}

/// The `tenets` section of `.mintswarm/config.yaml`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(title = "Tenet settings")]
pub struct Settings {
    /// The repository's own instruction documents and their precedence.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub conventions: Option<Conventions>,
    /// The imported packs, in order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sources: Vec<Source>,
}

/// A source or an override as written, before its rules are checked.
mod raw {
    use super::*;

    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct Override {
        /// The strength the tenet applies at.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub strength: Option<Strength>,
        /// `true`: the tenet isn't applied at all.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(extend("const" = true))]
        pub skip: Option<bool>,
        /// Why; required when skipping, and when the strength is lower than the declared one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(length(min = 1))]
        pub reason: Option<String>,
    }

    #[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
    #[serde(deny_unknown_fields)]
    pub struct Source {
        /// The pack, `@<org>/<repo>:<pack>`.
        pub pack: PackName,
        /// `https://…`, `git+https://…` or `git+ssh://…` for another repository's packs; `self`
        /// for this repository's own, read at the job's base commit and located by its manifest.
        #[schemars(pattern("^(https://|git\\+https://|git\\+ssh://|self$)"))]
        pub from: String,
        /// The release tag an external pack is pinned to.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(length(min = 1))]
        pub tag: Option<String>,
        /// The commit or `sha256:` archive digest an external pack is pinned to.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(pattern(super::HASH_PATTERN))]
        pub hash: Option<String>,
        /// Whether the pack applies; `true` unless set.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub enabled: Option<bool>,
        /// How strongly the pack weighs against others, from 0 to 1.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(range(min = 0.0, max = 1.0))]
        pub bias: Option<f64>,
        /// Why this repository imports another repository's internal pack.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[schemars(length(min = 1))]
        pub reason: Option<String>,
        /// Values for parameters the repository records nowhere else.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub parameters: Option<BTreeMap<Ident, Scalar>>,
        /// Overrides, keyed by the tenet's slug within the pack.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pub tenets: Option<BTreeMap<Slug, Override>>,
    }
}

/// The schema `pattern` of a pin hash; [`is_hash`] is its matcher.
pub const HASH_PATTERN: &str = "^(sha256:[0-9a-f]{64}|[0-9a-f]{40}|[0-9a-f]{64})$";

/// A 40- or 64-digit lower-case hex commit, or `sha256:` and 64 lower-case hex digits.
pub fn is_hash(text: &str) -> bool {
    let hex = |part: &str| {
        part.bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    match text.strip_prefix("sha256:") {
        Some(digest) => digest.len() == 64 && hex(digest),
        None => (text.len() == 40 || text.len() == 64) && hex(text),
    }
}

/// A source or override that breaks a rule of the import configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuleError(pub String);

impl fmt::Display for RuleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RuleError {}

const SCHEMES: [&str; 3] = ["https://", "git+https://", "git+ssh://"];

impl TryFrom<raw::Override> for Override {
    type Error = RuleError;

    fn try_from(raw: raw::Override) -> Result<Self, RuleError> {
        match (raw.skip, raw.strength, raw.reason) {
            (Some(false), _, _) => Err(RuleError("skip is true when given".into())),
            (Some(true), Some(_), _) => Err(RuleError("a skipped tenet takes no strength".into())),
            (Some(true), None, Some(reason)) => Ok(Override::Skip { reason }),
            (Some(true), None, None) => Err(RuleError("skipping a tenet needs a reason".into())),
            (None, Some(strength), reason) => Ok(Override::Strength { strength, reason }),
            (None, None, _) => Err(RuleError("an override sets a strength or skip".into())),
        }
    }
}

impl From<Override> for raw::Override {
    fn from(value: Override) -> Self {
        match value {
            Override::Strength { strength, reason } => raw::Override {
                strength: Some(strength),
                skip: None,
                reason,
            },
            Override::Skip { reason } => raw::Override {
                strength: None,
                skip: Some(true),
                reason: Some(reason),
            },
        }
    }
}

impl TryFrom<raw::Source> for Source {
    type Error = RuleError;

    fn try_from(raw: raw::Source) -> Result<Self, RuleError> {
        let origin = if raw.from == "self" {
            if raw.tag.is_some() || raw.hash.is_some() {
                return Err(RuleError(
                    "a self import is read at the job's base commit and takes no tag or hash"
                        .into(),
                ));
            }
            Origin::SelfRepo
        } else if SCHEMES.iter().any(|scheme| raw.from.starts_with(scheme)) {
            let pin = match (raw.tag, raw.hash) {
                (Some(tag), None) if !tag.is_empty() => Pin::Tag(tag),
                (None, Some(hash)) if is_hash(&hash) => Pin::Hash(hash),
                (None, Some(hash)) => {
                    return Err(RuleError(format!(
                        "hash {hash:?} must match {HASH_PATTERN}"
                    )));
                }
                _ => {
                    return Err(RuleError(
                        "an external pack is pinned by exactly one of tag and hash".into(),
                    ));
                }
            };
            Origin::External { url: raw.from, pin }
        } else {
            return Err(RuleError(format!(
                "from must be self or start with https://, git+https:// or git+ssh://, not {:?}",
                raw.from
            )));
        };
        if let Some(bias) = raw.bias
            && !(0.0..=1.0).contains(&bias)
        {
            return Err(RuleError(format!("bias must be from 0 to 1, not {bias}")));
        }
        if raw.reason.as_deref() == Some("") {
            return Err(RuleError("reason must not be empty".into()));
        }
        let overrides = raw
            .tenets
            .unwrap_or_default()
            .into_iter()
            .map(|(slug, value)| {
                Override::try_from(value)
                    .map(|value| (slug.clone(), value))
                    .map_err(|e| RuleError(format!("tenets.{slug}: {e}")))
            })
            .collect::<Result<_, _>>()?;
        Ok(Source {
            pack: raw.pack,
            origin,
            enabled: raw.enabled.unwrap_or(true),
            bias: raw.bias,
            reason: raw.reason,
            parameters: raw.parameters.unwrap_or_default(),
            overrides,
        })
    }
}

impl From<Source> for raw::Source {
    fn from(value: Source) -> Self {
        let (from, tag, hash) = match value.origin {
            Origin::SelfRepo => ("self".to_owned(), None, None),
            Origin::External {
                url,
                pin: Pin::Tag(tag),
            } => (url, Some(tag), None),
            Origin::External {
                url,
                pin: Pin::Hash(hash),
            } => (url, None, Some(hash)),
        };
        raw::Source {
            pack: value.pack,
            from,
            tag,
            hash,
            enabled: (!value.enabled).then_some(false),
            bias: value.bias,
            reason: value.reason,
            parameters: (!value.parameters.is_empty()).then_some(value.parameters),
            tenets: (!value.overrides.is_empty()).then(|| {
                value
                    .overrides
                    .into_iter()
                    .map(|(k, v)| (k, v.into()))
                    .collect()
            }),
        }
    }
}

impl Serialize for Source {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        raw::Source::from(self.clone()).serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Source {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = raw::Source::deserialize(deserializer)?;
        let pack = raw.pack.clone();
        Source::try_from(raw).map_err(|e| serde::de::Error::custom(format!("{pack}: {e}")))
    }
}

impl JsonSchema for Source {
    fn schema_name() -> Cow<'static, str> {
        "Source".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let mut schema = raw::Source::json_schema(generator);
        // The pin rule the TryFrom above enforces: self takes no pin, an external pack exactly one.
        schema.insert(
            "allOf".into(),
            json_schema!({
                "allOf": [{
                    "if": { "properties": { "from": { "const": "self" } } },
                    "then": { "not": { "anyOf": [{ "required": ["tag"] }, { "required": ["hash"] }] } },
                    "else": { "oneOf": [{ "required": ["tag"] }, { "required": ["hash"] }] },
                }]
            })
            .get("allOf")
            .cloned()
            .unwrap_or_default(),
        );
        schema
    }
}

impl JsonSchema for Override {
    fn schema_name() -> Cow<'static, str> {
        "Override".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let mut schema = raw::Override::json_schema(generator);
        schema.insert("minProperties".into(), 1.into());
        // The skip rule the TryFrom above enforces: a skip needs a reason and takes no strength.
        schema.insert(
            "allOf".into(),
            json_schema!({
                "allOf": [{
                    "if": { "required": ["skip"] },
                    "then": { "required": ["reason"], "not": { "required": ["strength"] } },
                }]
            })
            .get("allOf")
            .cloned()
            .unwrap_or_default(),
        );
        schema
    }
}
