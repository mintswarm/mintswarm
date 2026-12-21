//! The stage definition parser, and the interim source of the agent capabilities.
//!
//! [`parse_stage_definition`] reads a stage file's frontmatter by the subset
//! `.mintswarm/pipelines/agents/README.md` describes, as `render-agents.py` does, and keeps the body byte
//! for byte. [`stage_capabilities`] gives the capabilities each stage of [`STAGE_FILES`]
//! declares, and goes away with that list.

use std::collections::BTreeMap;

use mintswarm_domain::permissions::Capability;

use crate::homes::{STAGE_DIR, STAGE_FILES};

/// The frontmatter keys, all required, in the order a missing one is reported.
const KEYS: [&str; 4] = ["name", "description", "capabilities", "tier"];

/// The optional frontmatter keys.
const OPTIONAL_KEYS: [&str; 1] = ["includes"];

/// A stage's default model class, used when the config names no model.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tier {
    /// The most capable model.
    Strong,
    /// A balanced model.
    Standard,
    /// A small, fast model.
    Light,
}

impl Tier {
    /// Every tier.
    pub const ALL: [Tier; 3] = [Tier::Strong, Tier::Standard, Tier::Light];

    /// The tier a definition names `name`.
    pub fn from_name(name: &str) -> Option<Tier> {
        Tier::ALL.into_iter().find(|tier| tier.name() == name)
    }

    /// Its name in a definition.
    pub fn name(self) -> &'static str {
        match self {
            Tier::Strong => "strong",
            Tier::Standard => "standard",
            Tier::Light => "light",
        }
    }
}

/// A stage definition's frontmatter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StageFrontmatter {
    /// The stage's name, equal to the file name without `.md`.
    pub name: String,
    /// The description, as written.
    pub description: String,
    /// The capabilities in source order, duplicates kept.
    pub capabilities: Vec<Capability>,
    /// The default model class.
    pub tier: Tier,
    /// The fragments the stage includes, in source order; empty when `includes` is absent.
    pub includes: Vec<String>,
}

/// Why a stage definition could not be parsed; each variant is one rule.
#[derive(Debug, thiserror::Error)]
pub enum StageDefinitionError {
    /// The definition is not UTF-8.
    #[error("the stage definition is not UTF-8")]
    NotUtf8,
    /// The first line is not `---`.
    #[error("the stage definition must start with a `---` line")]
    NoOpening,
    /// A frontmatter line is not `key: value`.
    #[error("line {line}: expected `key: value`")]
    NotKeyValue {
        /// The line, counted from 1.
        line: usize,
    },
    /// A frontmatter key is none of those a definition may have.
    #[error("line {line}: unknown key {key:?}")]
    UnknownKey {
        /// The line, counted from 1.
        line: usize,
        /// The key.
        key: String,
    },
    /// A frontmatter key is given twice.
    #[error("line {line}: duplicate key {key:?}")]
    DuplicateKey {
        /// The line, counted from 1.
        line: usize,
        /// The key.
        key: String,
    },
    /// No `---` line closes the frontmatter.
    #[error("the frontmatter has no closing `---` line")]
    NoClosing,
    /// Required keys are missing.
    #[error("missing keys: {}", .0.join(", "))]
    MissingKeys(Vec<&'static str>),
    /// `name` is not the file name without `.md`.
    #[error("name {name:?} does not match the file name {stage:?}")]
    NameMismatch {
        /// The `name` given.
        name: String,
        /// The file name without `.md`.
        stage: String,
    },
    /// `description` holds characters that are not allowed.
    #[error("the description contains characters that are not allowed: {}", code_points(.0))]
    DescriptionCharacters(Vec<char>),
    /// `capabilities` is not a `[ ]` list.
    #[error("capabilities must be a [ ] list")]
    CapabilitiesNotList,
    /// `capabilities` is an empty list.
    #[error("capabilities must not be empty")]
    CapabilitiesEmpty,
    /// `capabilities` names unknown capabilities.
    #[error("unknown capabilities: {}", .0.join(", "))]
    UnknownCapabilities(Vec<String>),
    /// `tier` is not a known tier.
    #[error("unknown tier {0:?}")]
    UnknownTier(String),
    /// `includes` is not a `[ ]` list.
    #[error("includes must be a [ ] list")]
    IncludesNotList,
    /// A fragment name, in `includes` or a fragment's file name, is not a lowercase stem.
    #[error(
        "`{0}` is not a fragment name: ASCII lowercase letters, digits and `-`, starting with a letter or digit"
    )]
    InvalidFragmentName(String),
    /// `includes` names a fragment twice.
    #[error("fragment `{0}` is included twice")]
    IncludedTwice(String),
}

/// `U+XXXX` for each character, comma-separated.
fn code_points(chars: &[char]) -> String {
    chars
        .iter()
        .map(|c| format!("U+{:04X}", u32::from(*c)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Python's `str.isspace`: Unicode white space and the separators U+001C–U+001F.
fn is_space(c: char) -> bool {
    c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c)
}

/// Python's `str.strip()` with no arguments.
fn strip(s: &str) -> &str {
    s.trim_matches(is_space)
}

/// Whether `c` may not appear in a description.
fn disallowed(c: char) -> bool {
    c != '\t' && (c.is_control() || matches!(c, '\u{fffe}' | '\u{ffff}' | '\u{2028}' | '\u{2029}'))
}

/// A frontmatter value: text, or the `capabilities` or `includes` list.
enum Field {
    Text(String),
    List(Vec<String>),
}

/// Whether `bytes` open with the `---` line a stage definition's frontmatter starts with, the
/// line [`parse_stage_definition`] requires first. A `.md` beside the stage files that does
/// not, such as a pack agent fragment, is not a stage definition.
pub fn opens_with_frontmatter(bytes: &[u8]) -> bool {
    let first = bytes
        .split(|byte| *byte == b'\n')
        .next()
        .unwrap_or_default();
    first.strip_suffix(b"\r").unwrap_or(first) == b"---"
}

/// Parse the definition of `stage` from its bytes; the frontmatter and the body.
///
/// The rules are `render-agents.py` `parse()`'s, checked in its order: the input splits on
/// LF only, one trailing CR is removed from each frontmatter line, values are not trimmed, and
/// only `capabilities` and `includes` are read as `[ ]` lists.
pub fn parse_stage_definition(
    stage: &str,
    bytes: &[u8],
) -> Result<(StageFrontmatter, String), StageDefinitionError> {
    let text = std::str::from_utf8(bytes).map_err(|_| StageDefinitionError::NotUtf8)?;
    let pieces: Vec<&str> = text.split('\n').collect();
    let first = pieces[0];
    if first.strip_suffix('\r').unwrap_or(first) != "---" {
        return Err(StageDefinitionError::NoOpening);
    }
    let all: Vec<&str> = KEYS.iter().chain(&OPTIONAL_KEYS).copied().collect();
    let mut fields: [Option<Field>; 5] = [None, None, None, None, None];
    let mut body = None;
    for (index, piece) in pieces.iter().enumerate().skip(1) {
        let line = index + 1;
        let stripped = piece.strip_suffix('\r').unwrap_or(piece);
        if stripped == "---" {
            body = Some(pieces[index + 1..].join("\n"));
            break;
        }
        if strip(stripped).is_empty() || stripped.trim_start_matches(is_space).starts_with('#') {
            continue;
        }
        let Some((key, value)) = stripped.split_once(": ") else {
            return Err(StageDefinitionError::NotKeyValue { line });
        };
        let Some(slot) = all.iter().position(|known| *known == key) else {
            return Err(StageDefinitionError::UnknownKey {
                line,
                key: key.to_owned(),
            });
        };
        if fields[slot].is_some() {
            return Err(StageDefinitionError::DuplicateKey {
                line,
                key: key.to_owned(),
            });
        }
        fields[slot] = Some(
            if matches!(all[slot], "capabilities" | "includes")
                && value.starts_with('[')
                && value.ends_with(']')
            {
                let inner = value.get(1..value.len() - 1).unwrap_or("");
                Field::List(
                    inner
                        .split(',')
                        .map(strip)
                        .filter(|item| !item.is_empty())
                        .map(str::to_owned)
                        .collect(),
                )
            } else {
                Field::Text(value.to_owned())
            },
        );
    }
    let body = body.ok_or(StageDefinitionError::NoClosing)?;

    let missing: Vec<&'static str> = KEYS
        .iter()
        .zip(&fields)
        .filter(|(_, field)| field.is_none())
        .map(|(key, _)| *key)
        .collect();
    if !missing.is_empty() {
        return Err(StageDefinitionError::MissingKeys(missing));
    }
    let [
        Some(name),
        Some(description),
        Some(capabilities),
        Some(tier),
        includes,
    ] = fields
    else {
        unreachable!("every required key is present");
    };
    // Only `capabilities` and `includes` are ever read as lists.
    let text = |field: Field| match field {
        Field::Text(text) => text,
        Field::List(_) => unreachable!("only capabilities and includes are lists"),
    };
    let (name, description, tier) = (text(name), text(description), text(tier));
    if name != stage {
        return Err(StageDefinitionError::NameMismatch {
            name,
            stage: stage.to_owned(),
        });
    }
    let control: Vec<char> = description.chars().filter(|c| disallowed(*c)).collect();
    if !control.is_empty() {
        return Err(StageDefinitionError::DescriptionCharacters(control));
    }
    let Field::List(capabilities) = capabilities else {
        return Err(StageDefinitionError::CapabilitiesNotList);
    };
    if capabilities.is_empty() {
        return Err(StageDefinitionError::CapabilitiesEmpty);
    }
    let unknown: Vec<String> = capabilities
        .iter()
        .filter(|item| Capability::from_name(item).is_none())
        .cloned()
        .collect();
    if !unknown.is_empty() {
        return Err(StageDefinitionError::UnknownCapabilities(unknown));
    }
    let capabilities = capabilities
        .iter()
        .filter_map(|item| Capability::from_name(item))
        .collect();
    let Some(tier) = Tier::from_name(&tier) else {
        return Err(StageDefinitionError::UnknownTier(tier));
    };
    let includes = match includes {
        None => Vec::new(),
        Some(Field::List(includes)) => includes,
        Some(Field::Text(_)) => return Err(StageDefinitionError::IncludesNotList),
    };
    for (index, name) in includes.iter().enumerate() {
        if !valid_fragment_name(name) {
            return Err(StageDefinitionError::InvalidFragmentName(name.clone()));
        }
        if includes[index + 1..].contains(name) || includes[..index].contains(name) {
            return Err(StageDefinitionError::IncludedTwice(name.clone()));
        }
    }
    Ok((
        StageFrontmatter {
            name,
            description,
            capabilities,
            tier,
            includes,
        },
        body,
    ))
}

/// Whether `name` is ASCII lowercase letters, digits and `-`, starting with a letter or digit.
pub fn valid_fragment_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

/// A stage file that could not be parsed, by its path.
#[derive(Debug, thiserror::Error)]
#[error("{path}: {error}")]
pub struct StageFileError {
    /// The file's path, as the lookup gave it.
    pub path: String,
    /// The rule it breaks.
    pub error: StageDefinitionError,
}

/// The capabilities each stage declares, by stage name, in source order with duplicates kept.
///
/// `file` gives the path and the bytes of the stage file it is asked for by name, such as
/// `pipelines/agents/plan.md`, or `None` when it is absent; it is asked for each of [`STAGE_FILES`] in
/// order. An absent stage is left out, and the first file that does not parse is the error.
pub fn stage_capabilities<'a>(
    file: impl Fn(&str) -> Option<(String, &'a [u8])>,
) -> Result<BTreeMap<String, Vec<Capability>>, StageFileError> {
    let mut declared = BTreeMap::new();
    for name in STAGE_FILES {
        let Some((path, bytes)) = file(name) else {
            continue;
        };
        let stage = name.strip_prefix(STAGE_DIR).unwrap_or(name);
        let stage = stage.strip_suffix(".md").unwrap_or(stage);
        let (frontmatter, _) =
            parse_stage_definition(stage, bytes).map_err(|error| StageFileError { path, error })?;
        declared.insert(frontmatter.name, frontmatter.capabilities);
    }
    Ok(declared)
}
