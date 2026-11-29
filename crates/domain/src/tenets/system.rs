//! Target-system dimensions, and the canonical language names the `lang` dimension takes.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::ops::Deref;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};

use super::names::{IDENT, Ident, SystemValue};

/// The dimension whose values are canonical language names.
pub const LANG: &str = "lang";

/// Abbreviations and alternative spellings that `lang` refuses, each with the canonical name it
/// means. Values match exactly, so a pack and a repository must spell a language the same way:
/// its full name, lowercase, as GitHub Linguist names it. Any such name is accepted; these are
/// refused only because they are the usual ways of missing it.
pub const NOT_CANONICAL: [(&str, &str); 12] = [
    ("cpp", "c++"),
    ("csharp", "c#"),
    ("fsharp", "f#"),
    ("golang", "go"),
    ("js", "javascript"),
    ("jsx", "javascript"),
    ("py", "python"),
    ("rs", "rust"),
    ("sh", "shell"),
    ("ts", "typescript"),
    ("tsx", "typescript"),
    ("yml", "yaml"),
];

/// Named target-system dimensions (`lang`, `tier`, `runtime`, `framework`, `engine`…), each a
/// set of values. `lang` takes canonical language names: lowercase full names, never one of
/// [`NOT_CANONICAL`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(
    try_from = "BTreeMap<Ident, BTreeSet<SystemValue>>",
    into = "BTreeMap<Ident, BTreeSet<SystemValue>>"
)]
pub struct System(BTreeMap<Ident, BTreeSet<SystemValue>>);

impl System {
    /// Whether it names no dimension.
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Adds `other`'s values, dimension by dimension.
    pub fn extend(&mut self, other: &System) {
        for (dimension, values) in &other.0 {
            self.0
                .entry(dimension.clone())
                .or_default()
                .extend(values.iter().cloned());
        }
    }
}

impl Deref for System {
    type Target = BTreeMap<Ident, BTreeSet<SystemValue>>;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<'a> IntoIterator for &'a System {
    type Item = (&'a Ident, &'a BTreeSet<SystemValue>);
    type IntoIter = std::collections::btree_map::Iter<'a, Ident, BTreeSet<SystemValue>>;

    fn into_iter(self) -> Self::IntoIter {
        self.0.iter()
    }
}

impl TryFrom<BTreeMap<Ident, BTreeSet<SystemValue>>> for System {
    type Error = SystemError;

    fn try_from(map: BTreeMap<Ident, BTreeSet<SystemValue>>) -> Result<Self, SystemError> {
        if let Some(values) = map.iter().find(|(d, _)| d.as_str() == LANG).map(|(_, v)| v)
            && let Some(bad) = values
                .iter()
                .find(|v| NOT_CANONICAL.iter().any(|(alias, _)| *alias == v.as_str()))
        {
            return Err(SystemError(bad.as_str().to_owned()));
        }
        Ok(System(map))
    }
}

impl From<System> for BTreeMap<Ident, BTreeSet<SystemValue>> {
    fn from(system: System) -> Self {
        system.0
    }
}

impl JsonSchema for System {
    fn schema_name() -> Cow<'static, str> {
        "System".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let value = generator.subschema_for::<SystemValue>();
        json_schema!({
            "description": "Named target-system dimensions (lang, tier, runtime, framework, engine…), each a list of values. `lang` takes canonical language names: full names, lowercase, as GitHub Linguist names them.",
            "type": "object",
            "properties": {
                LANG: {
                    "type": "array",
                    "items": {
                        "allOf": [
                            value.clone(),
                            { "not": { "enum": NOT_CANONICAL.iter().map(|(alias, _)| *alias).collect::<Vec<_>>() } }
                        ]
                    },
                    "uniqueItems": true
                }
            },
            "patternProperties": {
                IDENT.pattern(): { "type": "array", "items": value, "uniqueItems": true }
            },
            "additionalProperties": false
        })
    }
}

/// A `lang` value that is not a canonical language name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SystemError(pub String);

impl fmt::Display for SystemError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let canonical = NOT_CANONICAL
            .iter()
            .find(|(alias, _)| *alias == self.0)
            .map_or("its full name", |(_, canonical)| canonical);
        write!(
            f,
            "lang {:?} is not a canonical language name; write {canonical:?}",
            self.0
        )
    }
}

impl std::error::Error for SystemError {}

#[cfg(test)]
mod tests {
    use super::*;

    fn system(lang: &[&str]) -> Result<System, SystemError> {
        let values = lang
            .iter()
            .map(|v| SystemValue::try_from(*v).expect("a system value"))
            .collect();
        System::try_from(BTreeMap::from([(
            Ident::try_from(LANG).expect("an ident"),
            values,
        )]))
    }

    #[test]
    fn lang_takes_any_full_name() {
        assert!(system(&["rust", "typescript", "c++", "c#", "zig", "cobol"]).is_ok());
    }

    #[test]
    fn lang_refuses_the_usual_abbreviations() {
        assert_eq!(
            system(&["rust", "ts"]).unwrap_err().to_string(),
            "lang \"ts\" is not a canonical language name; write \"typescript\""
        );
        for (alias, canonical) in NOT_CANONICAL {
            assert!(system(&[alias]).is_err(), "{alias}");
            assert!(system(&[canonical]).is_ok(), "{canonical}");
        }
    }

    #[test]
    fn other_dimensions_take_any_value() {
        let map = BTreeMap::from([(
            Ident::try_from("framework").expect("an ident"),
            BTreeSet::from([SystemValue::try_from("ts").expect("a value")]),
        )]);
        assert!(System::try_from(map).is_ok());
    }
}
