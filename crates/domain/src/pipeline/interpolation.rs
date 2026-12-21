//! Prose with `{<reference>}` placeholders, where `{{` and `}}` write literal braces.

use std::fmt;

use serde::{Deserialize, Serialize};

use super::FormError;
use super::refs::{ArtefactRef, ParamRef, SequenceInput};
use super::scalar::name_core;

/// The reference a placeholder names, written as its text between the braces.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum PlaceholderRef {
    /// `{<call>:<output>}`.
    Artefact(ArtefactRef),
    /// `{$in.<name>}`.
    Input(SequenceInput),
    /// `{$param.<name>}`, substituted at load.
    Param(ParamRef),
}

impl PlaceholderRef {
    /// Parses a placeholder's reference by its prefix.
    pub fn parse(text: &str) -> Result<PlaceholderRef, FormError> {
        if text.starts_with("$in.") {
            SequenceInput::parse(text).map(PlaceholderRef::Input)
        } else if text.starts_with("$param.") {
            ParamRef::parse(text).map(PlaceholderRef::Param)
        } else {
            ArtefactRef::parse(text).map(PlaceholderRef::Artefact)
        }
    }
}

impl fmt::Display for PlaceholderRef {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlaceholderRef::Artefact(reference) => write!(f, "{reference}"),
            PlaceholderRef::Input(input) => write!(f, "{input}"),
            PlaceholderRef::Param(param) => write!(f, "{param}"),
        }
    }
}

string_form!(PlaceholderRef, custom_schema);

/// One part of an interpolated text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Segment {
    /// Literal text, with the escapes read: `{{` is `{` here.
    Text(String),
    /// A placeholder.
    Placeholder(PlaceholderRef),
}

/// A prose string holding `{<reference>}` placeholders, read into its literal and placeholder
/// segments.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct Interpolated(pub Vec<Segment>);

impl Interpolated {
    /// Parses an interpolated text, refusing an unclosed `{`, a lone `}` and a placeholder that
    /// is no reference.
    pub fn parse(text: &str) -> Result<Interpolated, FormError> {
        const FORM: &str = "interpolated text";
        let mut segments = Vec::new();
        let mut literal = String::new();
        let mut chars = text.char_indices().peekable();
        while let Some((index, c)) = chars.next() {
            match c {
                '{' if chars.next_if(|&(_, next)| next == '{').is_some() => literal.push('{'),
                '}' if chars.next_if(|&(_, next)| next == '}').is_some() => literal.push('}'),
                '{' => {
                    let start = index + 1;
                    let Some(end) = text[start..].find(['{', '}']).map(|at| start + at) else {
                        return Err(FormError::new(FORM, text, "a `{` is never closed"));
                    };
                    if text[end..].starts_with('{') {
                        return Err(FormError::new(FORM, text, "a `{` is never closed"));
                    }
                    let reference = PlaceholderRef::parse(&text[start..end]).map_err(|e| {
                        FormError::new(FORM, text, format!("a placeholder is malformed: {e}"))
                    })?;
                    if !literal.is_empty() {
                        segments.push(Segment::Text(std::mem::take(&mut literal)));
                    }
                    segments.push(Segment::Placeholder(reference));
                    while chars.next_if(|&(at, _)| at <= end).is_some() {}
                }
                '}' => {
                    return Err(FormError::new(
                        FORM,
                        text,
                        "a lone `}` must be written `}}`",
                    ));
                }
                other => literal.push(other),
            }
        }
        if !literal.is_empty() {
            segments.push(Segment::Text(literal));
        }
        Ok(Interpolated(segments))
    }

    /// The schema `pattern`.
    pub fn pattern() -> String {
        let n = name_core();
        format!("^([^{{}}]|\\{{\\{{|\\}}\\}}|\\{{({n}:{n}|\\$in\\.{n}|\\$param\\.{n})\\}})*$")
    }
}

impl fmt::Display for Interpolated {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for segment in &self.0 {
            match segment {
                Segment::Text(text) => f.write_str(&text.replace('{', "{{").replace('}', "}}"))?,
                Segment::Placeholder(reference) => write!(f, "{{{reference}}}")?,
            }
        }
        Ok(())
    }
}

string_form!(
    Interpolated,
    "Prose with `{<reference>}` placeholders naming `<call>:<output>`, `$in.<name>` or `$param.<name>`; `{{` and `}}` write literal braces."
);
