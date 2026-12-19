//! The ceiling, `ceiling.yaml`: the hard limit on what any agent of a project may do.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::de::{Deserializer, Error as _};
use serde::ser::Serializer;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{Capability, Matcher};
use crate::pipeline::Version;

/// The project's hard limit on its agents. Every key of the document is optional, and an absent
/// ceiling is open: every capability, no denies, no credential targets and no network.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(from = "CeilingDocument", into = "CeilingDocument")]
#[schemars(with = "CeilingDocument")]
pub struct Ceiling {
    /// The capabilities an agent may declare; an explicit empty list allows none.
    pub capabilities: BTreeSet<Capability>,
    /// The denies that win over every grant and item rule, per capability: prefixes for `shell`,
    /// path globs for the others.
    pub deny: BTreeMap<Capability, Vec<Matcher>>,
    /// The credential targets stages may reach.
    pub credentials: Vec<String>,
    /// The network grant.
    pub network: Network,
}

/// The network grant: the hosts stages may reach.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct Network {
    /// The host names; none when absent.
    #[serde(default, deserialize_with = "non_empty_strings")]
    #[schemars(inner(length(min = 1)))]
    pub hosts: Vec<String>,
}

read_from_mapping!(Network);

impl Ceiling {
    /// The ceiling of a project without one: every capability, no denies, no credential targets
    /// and no network.
    pub fn open() -> Ceiling {
        Ceiling {
            capabilities: every_capability(),
            deny: BTreeMap::new(),
            credentials: Vec::new(),
            network: Network::default(),
        }
    }

    /// Reads a ceiling document; `None`, a project without the file, is the open ceiling. A file
    /// without content reads as null, which is refused: it may have lost its denies.
    ///
    /// # Errors
    ///
    /// What the document's form refuses, a bad matcher included.
    pub fn load(document: Option<Value>) -> Result<Ceiling, serde_json::Error> {
        document.map_or_else(|| Ok(Ceiling::open()), serde_json::from_value)
    }
}

impl Default for Ceiling {
    fn default() -> Ceiling {
        Ceiling::open()
    }
}

/// The project's hard limit on what any agent may do. Every key is optional.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
#[schemars(rename = "Ceiling")]
struct CeilingDocument {
    /// The format version, `1`.
    #[serde(default)]
    version: Version,
    /// The capabilities an agent may declare; all four when absent, none when empty.
    #[serde(
        default = "every_capability",
        deserialize_with = "distinct_capabilities"
    )]
    capabilities: BTreeSet<Capability>,
    /// The denies that win over every grant and item rule, per capability: command prefixes for
    /// `shell`, path globs relative to the worktree for the others.
    #[serde(
        default,
        deserialize_with = "read_denies",
        serialize_with = "write_denies"
    )]
    #[schemars(
        with = "BTreeMap<Capability, Vec<String>>",
        extend("propertyNames" = { "enum": Capability::ALL })
    )]
    deny: BTreeMap<Capability, Vec<Matcher>>,
    /// The credential targets stages may reach; none when absent.
    #[serde(default, deserialize_with = "non_empty_strings")]
    #[schemars(inner(length(min = 1)))]
    credentials: Vec<String>,
    /// The network grant; no network when absent.
    #[serde(default)]
    network: Network,
}

read_from_mapping!(CeilingDocument);

impl From<CeilingDocument> for Ceiling {
    fn from(document: CeilingDocument) -> Ceiling {
        Ceiling {
            capabilities: document.capabilities,
            deny: document.deny,
            credentials: document.credentials,
            network: document.network,
        }
    }
}

impl From<Ceiling> for CeilingDocument {
    fn from(ceiling: Ceiling) -> CeilingDocument {
        CeilingDocument {
            version: Version,
            capabilities: ceiling.capabilities,
            deny: ceiling.deny,
            credentials: ceiling.credentials,
            network: ceiling.network,
        }
    }
}

fn every_capability() -> BTreeSet<Capability> {
    Capability::ALL.iter().copied().collect()
}

/// Reads a list of capabilities that names none twice.
pub(crate) fn distinct_capabilities<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeSet<Capability>, D::Error> {
    let mut distinct = BTreeSet::new();
    for capability in Vec::<Capability>::deserialize(deserializer)? {
        if !distinct.insert(capability) {
            return Err(D::Error::custom(format!(
                "the capability `{capability}` is listed twice"
            )));
        }
    }
    Ok(distinct)
}

/// Reads a list of strings, none of them empty.
pub(super) fn non_empty_strings<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<String>, D::Error> {
    let strings = Vec::<String>::deserialize(deserializer)?;
    if strings.iter().any(String::is_empty) {
        return Err(D::Error::custom("an empty string in the list"));
    }
    Ok(strings)
}

fn read_denies<'de, D: Deserializer<'de>>(
    deserializer: D,
) -> Result<BTreeMap<Capability, Vec<Matcher>>, D::Error> {
    let read = |capability: Capability, text: String| {
        Matcher::parse(capability, &text, false).map_err(|reason| {
            D::Error::custom(format!("the `{capability}` deny {text:?}: {reason}"))
        })
    };
    BTreeMap::<Capability, Vec<String>>::deserialize(deserializer)?
        .into_iter()
        .map(|(capability, texts)| {
            let matchers = texts.into_iter().map(|text| read(capability, text));
            Ok((capability, matchers.collect::<Result<_, _>>()?))
        })
        .collect()
}

fn write_denies<S: Serializer>(
    denies: &BTreeMap<Capability, Vec<Matcher>>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    serializer.collect_map(denies.iter().map(|(capability, matchers)| {
        let texts: Vec<String> = matchers.iter().map(Matcher::to_string).collect();
        (capability, texts)
    }))
}
