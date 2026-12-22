//! The root document, pipelines, import entries and a pipeline pack's `pack.yaml`.
//!
//! Which files a document set holds, how imports resolve, and the rules across fields (a tag's
//! pack word equal to the imported pack's, documents that are `.yaml` files) are the loader's
//! questions, not the parser's.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::de::{self, Deserializer};
use serde::{Deserialize, Serialize, Serializer};

use super::FormError;
use super::action::{Action, WorkState};
use super::agent::{Agent, CustomKind};
use super::call::CallSite;
use super::refs::{PACK_WORD, SEGMENT, check_path};
use super::reserved::CONTROL_WORDS;
use super::scalar::{MAX_NAME_LENGTH, NOT_NAMES, Name};
use super::trigger::Trigger;

/// The format version of a definitions document, a `pack.yaml` and the permission documents:
/// only `1` is read.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Version;

impl Version {
    /// The one version read.
    pub const CURRENT: u64 = 1;
}

impl<'de> Deserialize<'de> for Version {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let version = u64::deserialize(deserializer)?;
        if version != Self::CURRENT {
            return Err(de::Error::custom(FormError::new(
                "format version",
                version.to_string(),
                "the only version read is 1",
            )));
        }
        Ok(Version)
    }
}

impl Serialize for Version {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_u64(Self::CURRENT)
    }
}

impl JsonSchema for Version {
    fn schema_name() -> Cow<'static, str> {
        "Version".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "const": Version::CURRENT,
            "description": "The format version; the only version read is 1.",
        })
    }
}

/// A definitions document: `version` and the optional sections.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Document {
    /// The format version, `1`.
    pub version: Version,
    /// The agents, by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub agents: BTreeMap<Name, Agent>,
    /// The custom artefact kinds, by name.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub artefacts: BTreeMap<Name, CustomKind>,
    /// The actions, by name.
    #[serde(default)]
    pub actions: Actions,
    /// The pipelines, by name.
    #[serde(default)]
    pub pipelines: BTreeMap<Name, Pipeline>,
    /// The pipeline packs imported.
    #[serde(default)]
    pub imports: Vec<Import>,
}

/// A document's `actions`: each action by its name. The loader refuses a reserved word as an
/// action name ([`super::reserved`]); the schema refuses the control words.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Actions(pub BTreeMap<Name, Action>);

impl<'de> Deserialize<'de> for Actions {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        BTreeMap::<Name, Action>::deserialize(deserializer).map(Actions)
    }
}

impl JsonSchema for Actions {
    fn schema_name() -> Cow<'static, str> {
        "Actions".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let action = generator.subschema_for::<Action>();
        let not_names: Vec<&str> = NOT_NAMES
            .iter()
            .chain(CONTROL_WORDS.iter())
            .copied()
            .collect();
        json_schema!({
            "type": "object",
            "propertyNames": { "pattern": Name::pattern(), "not": { "enum": not_names } },
            "additionalProperties": action,
            "description": "The actions, by name; the schema refuses the control words, and the loader refuses every reserved word.",
        })
    }
}

/// A pipeline: a top-level sequence with a trigger.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Pipeline {
    /// What starts a run.
    pub trigger: Trigger,
    /// The call list.
    pub calls: Vec<CallSite>,
    /// The state of its call sites.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<WorkState>,
}

/// [`PACK_WORD`]'s pattern without its anchors.
fn pack_word_core() -> String {
    PACK_WORD
        .pattern()
        .trim_start_matches('^')
        .trim_end_matches('$')
        .to_owned()
}

/// A pipeline pack's word: its owner or its name, `[a-z0-9][a-z0-9._-]*`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PackWord(String);

impl PackWord {
    /// Parses a pack word, refusing one longer than [`MAX_NAME_LENGTH`] characters.
    pub fn parse(text: &str) -> Result<PackWord, FormError> {
        if text.len() > MAX_NAME_LENGTH {
            return Err(FormError::new(
                "pack word",
                text,
                format!("it holds more than {MAX_NAME_LENGTH} characters"),
            ));
        }
        if !PACK_WORD.matches(text) {
            return Err(FormError::new(
                "pack word",
                text,
                format!("it must match {}", PACK_WORD.pattern()),
            ));
        }
        Ok(PackWord(text.to_owned()))
    }

    /// The schema `pattern`.
    pub fn pattern() -> String {
        PACK_WORD.pattern()
    }

    /// The word as written.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PackWord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

string_form!(PackWord, custom_schema);

impl JsonSchema for PackWord {
    fn schema_name() -> Cow<'static, str> {
        "PackWord".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "pattern": PackWord::pattern(),
            "maxLength": MAX_NAME_LENGTH,
            "description": "A pipeline pack's owner or name: lower-case letters and digits, then also `.`, `_` and `-`, of at most 100 characters.",
        })
    }
}

/// `@<owner>/<pack>`: an imported pipeline pack, as pack references name it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PackName {
    /// The pack's owner.
    pub owner: PackWord,
    /// The pack.
    pub pack: PackWord,
}

impl PackName {
    /// Parses a pack name.
    pub fn parse(text: &str) -> Result<PackName, FormError> {
        const FORM: &str = "pack name";
        let refuse = || FormError::new(FORM, text, "it must be `@<owner>/<pack>`");
        let rest = text.strip_prefix('@').ok_or_else(refuse)?;
        let (owner, pack) = rest.split_once('/').ok_or_else(refuse)?;
        let word = |part: &str| {
            PackWord::parse(part).map_err(|e| FormError::new(FORM, text, e.to_string()))
        };
        Ok(PackName {
            owner: word(owner)?,
            pack: word(pack)?,
        })
    }

    /// The schema `pattern`.
    pub fn pattern() -> String {
        let word = pack_word_core();
        format!("^@{word}/{word}$")
    }
}

impl fmt::Display for PackName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "@{}/{}", self.owner, self.pack)
    }
}

string_form!(PackName, "A pipeline pack, `@<owner>/<pack>`.");

/// Where an imported pack's repository is fetched from: an `https://`, `git+https://` or
/// `git+ssh://` URL.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PackUrl(String);

impl PackUrl {
    /// The schemes a pack URL starts with.
    pub const SCHEMES: [&str; 3] = ["https://", "git+https://", "git+ssh://"];

    /// Parses a pack URL.
    pub fn parse(text: &str) -> Result<PackUrl, FormError> {
        let rest = Self::SCHEMES
            .iter()
            .find_map(|scheme| text.strip_prefix(scheme));
        match rest {
            Some(rest) if !rest.is_empty() => Ok(PackUrl(text.to_owned())),
            _ => Err(FormError::new(
                "pack URL",
                text,
                "it must start with `https://`, `git+https://` or `git+ssh://`, followed by a host",
            )),
        }
    }

    /// The schema `pattern`.
    pub fn pattern() -> String {
        r"^(https://|git\+https://|git\+ssh://).+$".to_owned()
    }

    /// The URL as written.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PackUrl {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

string_form!(
    PackUrl,
    "A pack repository URL, starting with `https://`, `git+https://` or `git+ssh://`."
);

/// A release version, `X.Y.Z`, each part a decimal integer without a leading zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct SemVer {
    /// `X`.
    pub major: u64,
    /// `Y`.
    pub minor: u64,
    /// `Z`.
    pub patch: u64,
}

/// One part of a [`SemVer`]: `0`, or a decimal integer without a leading zero.
const SEMVER_PART: &str = "(0|[1-9][0-9]*)";

impl SemVer {
    /// Parses a release version.
    pub fn parse(text: &str) -> Result<SemVer, FormError> {
        let refuse = || {
            FormError::new(
                "release version",
                text,
                "it must be `X.Y.Z`, each a decimal integer without a leading zero",
            )
        };
        let part = |part: &str| -> Result<u64, FormError> {
            if part.is_empty()
                || !part.bytes().all(|b| b.is_ascii_digit())
                || (part.len() > 1 && part.starts_with('0'))
            {
                return Err(refuse());
            }
            part.parse().map_err(|_| refuse())
        };
        let mut parts = text.split('.');
        let (Some(major), Some(minor), Some(patch), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(refuse());
        };
        Ok(SemVer {
            major: part(major)?,
            minor: part(minor)?,
            patch: part(patch)?,
        })
    }

    /// The schema `pattern`.
    pub fn pattern() -> String {
        format!("^{SEMVER_PART}\\.{SEMVER_PART}\\.{SEMVER_PART}$")
    }
}

impl fmt::Display for SemVer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

string_form!(
    SemVer,
    "A release version, `X.Y.Z`, each part a decimal integer without a leading zero."
);

/// `<pack>/vX.Y.Z`: the release tag an import pins.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Tag {
    /// The pack word the tag starts with.
    pub pack: PackWord,
    /// The release version.
    pub version: SemVer,
}

impl Tag {
    /// Parses a release tag.
    pub fn parse(text: &str) -> Result<Tag, FormError> {
        const FORM: &str = "release tag";
        let refuse = |reason: String| FormError::new(FORM, text, reason);
        let Some((pack, version)) = text.split_once("/v") else {
            return Err(refuse("it must be `<pack>/vX.Y.Z`".to_owned()));
        };
        Ok(Tag {
            pack: PackWord::parse(pack).map_err(|e| refuse(e.to_string()))?,
            version: SemVer::parse(version).map_err(|e| refuse(e.to_string()))?,
        })
    }

    /// The schema `pattern`.
    pub fn pattern() -> String {
        let word = pack_word_core();
        format!("^{word}/v{SEMVER_PART}\\.{SEMVER_PART}\\.{SEMVER_PART}$")
    }
}

impl fmt::Display for Tag {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}/v{}", self.pack, self.version)
    }
}

string_form!(Tag, "A release tag, `<pack>/vX.Y.Z`.");

/// An entry under `imports`: a pipeline pack, its repository and the tag it is pinned to.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Import {
    /// The pack, `@<owner>/<pack>`.
    pub pack: PackName,
    /// The repository it is fetched from.
    pub from: PackUrl,
    /// The release tag it is pinned to.
    pub tag: Tag,
}

/// A path inside a pipeline pack: `/`-separated non-empty segments, none of them `.` or `..`,
/// with no `\`.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PackPath(String);

impl PackPath {
    /// Parses a pack path.
    pub fn parse(text: &str) -> Result<PackPath, FormError> {
        check_path("pack path", text, text)?;
        Ok(PackPath(text.to_owned()))
    }

    /// The schema `pattern`.
    pub fn pattern() -> String {
        format!("^{SEGMENT}(/{SEGMENT})*$")
    }

    /// The path as written.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PackPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

string_form!(
    PackPath,
    "A path inside a pipeline pack: non-empty `/` segments, none of them `.` or `..`."
);

/// A pipeline pack's `pack.yaml`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PackManifest {
    /// The pack's name, the second word of `@<owner>/<pack>`.
    pub name: PackWord,
    /// The pack's release version.
    pub version: SemVer,
    /// The format version, `1`.
    pub format: Version,
    /// The definitions documents it holds; empty when absent.
    #[serde(default)]
    pub documents: Vec<PackPath>,
    /// The other files it holds, such as fragments and templates; empty when absent.
    #[serde(default)]
    pub files: Vec<PackPath>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pack_word_holds_at_most_100_characters() {
        let word = format!("a{}", "b".repeat(MAX_NAME_LENGTH - 1));
        assert!(PackWord::parse(&word).is_ok());
        assert!(PackWord::parse(&format!("{word}c")).is_err());
        let name = format!("@{word}/{word}");
        assert!(PackName::parse(&name).is_ok(), "{name}");
        assert!(PackName::parse(&format!("@{word}c/{word}")).is_err());
        assert!(PackName::parse(&format!("@{word}/{word}c")).is_err());
    }
}
