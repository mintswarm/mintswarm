//! The scalar forms with no reference inside: names, durations and `command` exit codes.

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fmt;

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};

use super::FormError;
use crate::tenets::names::IDENT;

/// The words a name's grammar matches that are never names, because the YAML reader turns them
/// into a boolean or a null.
pub(crate) const NOT_NAMES: [&str; 3] = ["true", "false", "null"];

/// [`Name`]'s pattern without its anchors, the word the composite forms' patterns are built
/// from.
pub fn name_core() -> String {
    let pattern = IDENT.pattern();
    pattern
        .trim_start_matches('^')
        .trim_end_matches('$')
        .to_owned()
}

/// The most characters a [`Name`] holds. Every call path below a call repeats its names, so a
/// longer one would multiply through the pipeline loader's expansion.
pub const MAX_NAME_LENGTH: usize = 100;

/// A name: `[a-z][a-z0-9_]*`, none of `true`, `false` and `null`, of at most
/// [`MAX_NAME_LENGTH`] characters. Agents, actions, kinds, pipelines, call sites, `as:` names,
/// outcomes, parameters, inputs and outputs are names.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Name(String);

impl Name {
    /// Parses a name, refusing a string outside the grammar, `true`, `false` and `null`, and
    /// one longer than [`MAX_NAME_LENGTH`] characters.
    pub fn parse(text: &str) -> Result<Name, FormError> {
        if text.len() > MAX_NAME_LENGTH {
            return Err(FormError::new(
                "name",
                text,
                format!("it holds more than {MAX_NAME_LENGTH} characters"),
            ));
        }
        if !IDENT.matches(text) {
            return Err(FormError::new(
                "name",
                text,
                format!("it must match {}", IDENT.pattern()),
            ));
        }
        if NOT_NAMES.contains(&text) {
            return Err(FormError::new(
                "name",
                text,
                "`true`, `false` and `null` are not names",
            ));
        }
        Ok(Name(text.to_owned()))
    }

    /// The schema `pattern`.
    pub fn pattern() -> String {
        IDENT.pattern()
    }

    /// The name as written.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Name {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

string_form!(Name, custom_schema);

impl JsonSchema for Name {
    fn schema_name() -> Cow<'static, str> {
        "Name".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "pattern": Name::pattern(),
            "maxLength": MAX_NAME_LENGTH,
            "not": { "enum": NOT_NAMES },
            "description": "A name: lower-case letters, digits and `_`, starting with a letter, none of `true`, `false` and `null`, and at most 100 characters.",
        })
    }
}

/// An outcome: a [`Name`] other than `default`, which is a routing key and never an outcome.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Outcome(Name);

impl Outcome {
    /// Parses an outcome, refusing what [`Name::parse`] refuses and `default`.
    pub fn parse(text: &str) -> Result<Outcome, FormError> {
        let name = Name::parse(text)?;
        if name.as_str() == "default" {
            return Err(FormError::new(
                "outcome",
                text,
                "`default` is a routing key and never an outcome",
            ));
        }
        Ok(Outcome(name))
    }

    /// The schema `pattern`.
    pub fn pattern() -> String {
        Name::pattern()
    }

    /// The outcome as written.
    pub fn as_str(&self) -> &str {
        self.0.as_str()
    }

    /// The outcome as a name.
    pub fn name(&self) -> &Name {
        &self.0
    }
}

impl fmt::Display for Outcome {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

string_form!(Outcome, custom_schema);

impl JsonSchema for Outcome {
    fn schema_name() -> Cow<'static, str> {
        "Outcome".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        let not_outcomes: Vec<&str> = NOT_NAMES.iter().copied().chain(["default"]).collect();
        json_schema!({
            "type": "string",
            "pattern": Outcome::pattern(),
            "maxLength": MAX_NAME_LENGTH,
            "not": { "enum": not_outcomes },
            "description": "An outcome: a name other than `default`, which is a routing key, of at most 100 characters.",
        })
    }
}

/// A duration's unit.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DurationUnit {
    /// `m`.
    Minutes,
    /// `h`.
    Hours,
    /// `d`.
    Days,
}

impl DurationUnit {
    /// The unit's letter.
    pub const fn letter(self) -> char {
        match self {
            DurationUnit::Minutes => 'm',
            DurationUnit::Hours => 'h',
            DurationUnit::Days => 'd',
        }
    }
}

/// A duration: a positive decimal integer without a leading zero, then `m`, `h` or `d`, such as
/// `30m`, `4h` or `2d`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Duration {
    /// The number of units, at least 1.
    pub amount: u32,
    /// The unit.
    pub unit: DurationUnit,
}

impl Duration {
    /// Parses a duration.
    pub fn parse(text: &str) -> Result<Duration, FormError> {
        let refuse = |reason: &str| FormError::new("duration", text, reason);
        let unit = match text.chars().last() {
            Some('m') => DurationUnit::Minutes,
            Some('h') => DurationUnit::Hours,
            Some('d') => DurationUnit::Days,
            _ => return Err(refuse("it must end in `m`, `h` or `d`")),
        };
        let digits = &text[..text.len() - 1];
        if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
            return Err(refuse("it must start with a decimal integer"));
        }
        if digits.starts_with('0') {
            return Err(refuse("it must be positive, without a leading zero"));
        }
        let amount = digits
            .parse()
            .map_err(|_| refuse("the integer is too large"))?;
        Ok(Duration { amount, unit })
    }

    /// The schema `pattern`.
    pub fn pattern() -> String {
        "^[1-9][0-9]*[mhd]$".to_owned()
    }
}

impl fmt::Display for Duration {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}{}", self.amount, self.unit.letter())
    }
}

string_form!(
    Duration,
    "A duration: a positive integer without a leading zero, then `m`, `h` or `d`."
);

/// A `command` action's exit-code key: a decimal string from 0 to 255, without a sign or a
/// leading zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ExitCode(pub u8);

impl ExitCode {
    /// Parses an exit-code key.
    pub fn parse(text: &str) -> Result<ExitCode, FormError> {
        let refuse = |reason: &str| FormError::new("exit code", text, reason);
        if text.is_empty() || !text.bytes().all(|b| b.is_ascii_digit()) {
            return Err(refuse("it must be a decimal integer without a sign"));
        }
        if text.len() > 1 && text.starts_with('0') {
            return Err(refuse("it must have no leading zero"));
        }
        text.parse()
            .map(ExitCode)
            .map_err(|_| refuse("it must be at most 255"))
    }

    /// The schema `pattern`, which states the 0 to 255 range exactly.
    pub fn pattern() -> String {
        "^(0|[1-9][0-9]?|1[0-9]{2}|2[0-4][0-9]|25[0-5])$".to_owned()
    }
}

impl fmt::Display for ExitCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

string_form!(
    ExitCode,
    "An exit code from 0 to 255, written as a decimal string without a sign or a leading zero."
);

/// A `command` action's `exit_codes`: each listed exit code's outcome. An exit code that isn't
/// listed gives the status `failed`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(transparent)]
pub struct ExitCodes(pub BTreeMap<ExitCode, Outcome>);

impl JsonSchema for ExitCodes {
    fn schema_name() -> Cow<'static, str> {
        "ExitCodes".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let outcome = generator.subschema_for::<Outcome>();
        json_schema!({
            "type": "object",
            "propertyNames": { "pattern": ExitCode::pattern() },
            "additionalProperties": outcome,
            "description": "Each listed exit code's outcome; an exit code not listed gives the status `failed`.",
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_and_an_outcome_hold_at_most_100_characters() {
        let text = format!("a{}", "b".repeat(MAX_NAME_LENGTH - 1));
        assert!(Name::parse(&text).is_ok());
        assert!(Outcome::parse(&text).is_ok());
        let longer = format!("{text}c");
        assert!(Name::parse(&longer).is_err());
        assert!(Outcome::parse(&longer).is_err());
    }
}
