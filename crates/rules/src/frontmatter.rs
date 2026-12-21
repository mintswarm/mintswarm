//! The one reader of a stage artefact's frontmatter, and the renderers that turn its data into
//! markdown for people.
//!
//! [`read`] splits a canonical document at its `---` lines with [`split`], parses the block with
//! [`mintswarm_config::parse_yaml`], resolves its `artefact` to an [`ArtefactKind`] and reads it
//! through [`mintswarm_proto::frontmatter::read_kind`], which validates it by the kind's schema rules:
//!
//! - line 1 is exactly `---` followed by LF; otherwise, a BOM or a `---\r` line included, the
//!   document has no frontmatter, [`ReadError::NoBlock`];
//! - the block ends at the next line that is exactly `---`, followed by LF or by the end of the
//!   document, which leaves an empty body; without one it is [`ReadError::Unclosed`];
//! - a block that is empty or holds only blank lines reads as null, and so is not a mapping;
//! - a mapping without a string `artefact` is [`ReadError::NoArtefact`], and a name no kind has
//!   is [`ReadError::UnknownArtefact`];
//! - whatever else the frontmatter reader refuses is [`ReadError::Schema`], `decision` included,
//!   which has no frontmatter, and a data-only kind such as `result`, whose document has no
//!   header and which no stage returns.
//!
//! [`read_data_document`] is the one reader of a stored data document: the document of a data-only
//! kind, or of a custom kind whose frontmatter is a data-only kind's data. The caller names the
//! data kind and the [`DataForm`] to expect, since the document tells neither:
//!
//! - [`DataForm::Bare`]: the whole text is one YAML document, a mapping of the data's keys alone;
//! - [`DataForm::Frontmatter`]: the block [`split`] returns holds that mapping, and may hold the
//!   header's keys beside it, which [`mintswarm_proto::frontmatter::read_data_beside_header`] drops; the body
//!   is not read;
//! - in both, the YAML holds no `---` line: a line of it that is `---`, alone or followed by white
//!   space, is [`ReadError::Yaml`]. A line ends at LF or at CR, as a YAML line does. The two
//!   `---` lines around a block are not part of it;
//! - the text is not checked to be canonical: whoever stores a document makes it so with
//!   [`crate::output::canonical`].
//!
//! The [`Document`] keeps the parsed value as written, so a caller can print the frontmatter
//! exactly as the document holds it, beside the typed frontmatter and the body.
//!
//! [`Renderers`] maps a data key to the function that renders it; [`render`] uses the built-in
//! table, and [`render_with`] any table, so a renderer added here needs no change in a caller
//! that passes the key through. The built-in keys are `envelope`, rendered by [`envelope`],
//! `findings`, rendered by [`findings`], `questions`, rendered by [`questions`], `related`,
//! rendered by [`related`], `responses`, rendered by [`responses`], and `verification`, rendered
//! by [`verification`].
//!
//! [`human_form`] renders a data-only kind's data, as [`mintswarm_proto::frontmatter::read_data`] reads it, in
//! its canonical human form, with one arm per data-only kind and no wildcard.

pub mod envelope;
pub mod findings;
pub mod human_form;
pub mod questions;
pub mod related;
pub mod responses;
pub mod verification;

use std::collections::BTreeMap;
use std::fmt;

use mintswarm_domain::ArtefactKind;
use mintswarm_proto::frontmatter::{
    DataFrontmatter, FrontmatterError, KindFrontmatter, read_data, read_data_beside_header,
    read_kind,
};
use serde_json::Value;

use crate::render::inert;

/// The line that opens and closes a frontmatter block.
const FENCE: &str = "---";

/// A document read through [`read`]: its frontmatter as written, the same frontmatter read as
/// its kind's type, and the body after the closing line.
#[derive(Clone, Debug, PartialEq)]
pub struct Document {
    /// The frontmatter as the YAML gives it, every key kept as written.
    pub value: Value,
    /// The frontmatter read as its kind's type.
    pub frontmatter: KindFrontmatter,
    /// Everything after the closing `---` line.
    pub body: String,
}

/// Why a document's frontmatter, or a stored document's data, was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ReadError {
    /// Line 1 is not exactly `---` followed by LF.
    NoBlock,
    /// No line after the first is exactly `---`.
    Unclosed,
    /// The YAML is not what the config parser accepts, with the parser's message, or a data
    /// document's holds a `---` line.
    Yaml(String),
    /// The frontmatter has no `artefact`, or it is not a string.
    NoArtefact,
    /// The `artefact` names no kind.
    UnknownArtefact { name: String },
    /// The frontmatter does not read as its kind's.
    Schema(FrontmatterError),
    /// The data of a stored data document does not read as its kind's.
    StoredData(FrontmatterError),
}

impl fmt::Display for ReadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoBlock => f.write_str("the document does not open with a --- line"),
            Self::Unclosed => f.write_str("the frontmatter has no closing --- line"),
            Self::Yaml(detail) => write!(f, "the document's YAML is not valid: {detail}"),
            Self::NoArtefact => f.write_str("the frontmatter names no artefact"),
            Self::UnknownArtefact { name } => write!(f, "no artefact kind is named {name:?}"),
            Self::Schema(error) => write!(f, "the frontmatter does not read: {error}"),
            Self::StoredData(error) => write!(f, "the document's data does not read: {error}"),
        }
    }
}

impl std::error::Error for ReadError {}

/// Splits `text` into its frontmatter block and its body, at the `---` lines the module doc
/// describes. The block holds every line between the two `---` lines, each with its LF.
///
/// # Errors
///
/// [`ReadError::NoBlock`] and [`ReadError::Unclosed`].
pub fn split(text: &str) -> Result<(&str, &str), ReadError> {
    let rest = text
        .strip_prefix(FENCE)
        .and_then(|rest| rest.strip_prefix('\n'))
        .ok_or(ReadError::NoBlock)?;
    let mut offset = 0;
    for line in rest.split_inclusive('\n') {
        if line.strip_suffix('\n').unwrap_or(line) == FENCE {
            let block = rest.get(..offset).unwrap_or_default();
            let body = rest.get(offset + line.len()..).unwrap_or_default();
            return Ok((block, body));
        }
        offset += line.len();
    }
    Err(ReadError::Unclosed)
}

/// Reads the frontmatter and body of `text`, as the module doc describes.
///
/// # Errors
///
/// In this order: [`ReadError::NoBlock`], [`ReadError::Unclosed`], [`ReadError::Yaml`],
/// [`ReadError::Schema`] with [`FrontmatterError::NotMapping`] for a block that is not a
/// mapping, [`ReadError::NoArtefact`], [`ReadError::UnknownArtefact`], and [`ReadError::Schema`]
/// for anything else the domain reader refuses.
pub fn read(text: &str) -> Result<Document, ReadError> {
    let (block, body) = split(text)?;
    let value = if block.trim().is_empty() {
        Value::Null
    } else {
        mintswarm_config::parse_yaml(block).map_err(|error| ReadError::Yaml(error.to_string()))?
    };
    let Value::Object(object) = &value else {
        return Err(ReadError::Schema(FrontmatterError::NotMapping));
    };
    let name = object
        .get("artefact")
        .and_then(Value::as_str)
        .ok_or(ReadError::NoArtefact)?;
    let kind = ArtefactKind::ALL
        .into_iter()
        .find(|kind| kind.as_str() == name)
        .ok_or_else(|| ReadError::UnknownArtefact {
            name: name.to_owned(),
        })?;
    let frontmatter = read_kind(kind, value.clone()).map_err(ReadError::Schema)?;
    Ok(Document {
        value,
        frontmatter,
        body: body.to_owned(),
    })
}

/// Where a stored data document holds its data.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DataForm {
    /// The whole text is the data: a data-only kind's document.
    Bare,
    /// The frontmatter block holds the data, maybe beside the header's keys, and a body follows:
    /// a custom kind's document.
    Frontmatter,
}

/// Reads `text`, a stored document in `form`, as the data of the data-only `kind`, as the module
/// doc describes.
///
/// # Errors
///
/// In this order: for [`DataForm::Frontmatter`], [`ReadError::NoBlock`] and
/// [`ReadError::Unclosed`]; [`ReadError::Yaml`] for a `---` line inside the YAML and for what the
/// parser refuses, empty YAML included; and [`ReadError::StoredData`] for what the domain
/// reader refuses, a kind that is not data-only among it.
pub fn read_data_document(
    kind: ArtefactKind,
    form: DataForm,
    text: &str,
) -> Result<DataFrontmatter, ReadError> {
    match form {
        DataForm::Bare => read_data(kind, unmarked_yaml(text)?),
        DataForm::Frontmatter => read_data_beside_header(kind, unmarked_yaml(split(text)?.0)?),
    }
    .map_err(ReadError::StoredData)
}

/// Parses `yaml`, which must hold no `---` line, one that is `---` alone or followed by white
/// space. The parser itself accepts one before the data.
fn unmarked_yaml(yaml: &str) -> Result<Value, ReadError> {
    let marked = yaml.split(['\n', '\r']).any(|line| {
        line.strip_prefix(FENCE)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    });
    if marked {
        return Err(ReadError::Yaml(
            "a data document's YAML holds no --- line".to_owned(),
        ));
    }
    mintswarm_config::parse_yaml(yaml).map_err(|error| ReadError::Yaml(error.to_string()))
}

/// Why a document's data could not be rendered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RenderError {
    /// No renderer has this key; `known` lists the keys that have one, in order.
    UnknownKey { key: String, known: Vec<String> },
    /// The question `id` breaks a rule of the bullet format, so no bullet could carry it back.
    Question {
        id: String,
        rule: questions::QuestionRule,
    },
    /// The document carries no envelope: it is neither an assessment nor a landing document, or
    /// a reply that left it out.
    NoEnvelope,
    /// The document's kind carries no related list: it is not an analysis, a design, a plan or
    /// a decomposition.
    NoRelated,
    /// The document is not a review, so it carries no findings.
    NoFindings,
    /// The document is not an address round, so it carries no responses.
    NoResponses,
    /// The document is not a handoff, so it carries no verification rows.
    NoVerification,
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownKey { key, known } => write!(
                f,
                "no renderer for the key {key:?}; the keys are {}",
                known.join(", ")
            ),
            Self::Question { id, rule } => write!(f, "question {id:?} cannot be rendered: {rule}"),
            Self::NoEnvelope => f.write_str("the document carries no envelope"),
            Self::NoRelated => f.write_str("the document's kind carries no related list"),
            Self::NoFindings => f.write_str("the document is not a review, so it has no findings"),
            Self::NoResponses => {
                f.write_str("the document is not an address round, so it has no responses")
            }
            Self::NoVerification => {
                f.write_str("the document is not a handoff, so it has no verification rows")
            }
        }
    }
}

impl std::error::Error for RenderError {}

/// A function that renders one data key of a document as markdown.
pub type Renderer = fn(&Document) -> Result<String, RenderError>;

/// The renderers by data key.
#[derive(Clone, Debug)]
pub struct Renderers {
    by_key: BTreeMap<String, Renderer>,
}

impl Default for Renderers {
    /// The built-in renderers: `envelope`, `findings`, `questions`, `related`, `responses` and
    /// `verification`.
    fn default() -> Self {
        Self {
            by_key: BTreeMap::new(),
        }
        .with("envelope", envelope::render)
        .with("findings", findings::render)
        .with("questions", questions::render)
        .with("related", related::render)
        .with("responses", responses::render)
        .with("verification", verification::render)
    }
}

impl Renderers {
    /// This table with `renderer` under `key`, replacing any renderer the key had.
    #[must_use]
    pub fn with(mut self, key: impl Into<String>, renderer: Renderer) -> Self {
        self.by_key.insert(key.into(), renderer);
        self
    }

    /// The keys that have a renderer, in order.
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.by_key.keys().map(String::as_str)
    }
}

/// Renders the data key `key` of `document` with the built-in renderers.
///
/// # Errors
///
/// As [`render_with`].
pub fn render(document: &Document, key: &str) -> Result<String, RenderError> {
    render_with(&Renderers::default(), document, key)
}

/// Renders the data key `key` of `document` with the renderer `renderers` holds for it.
///
/// # Errors
///
/// [`RenderError::UnknownKey`] when no renderer has the key, and whatever its renderer refuses.
pub fn render_with(
    renderers: &Renderers,
    document: &Document,
    key: &str,
) -> Result<String, RenderError> {
    let renderer = renderers
        .by_key
        .get(key)
        .ok_or_else(|| RenderError::UnknownKey {
            key: key.to_owned(),
            known: renderers.keys().map(str::to_owned).collect(),
        })?;
    renderer(document)
}

/// `text` as a markdown table cell: [`inert`], with each `|` escaped as `\|`.
fn cell(text: &str) -> String {
    inert(text).replace('|', "\\|")
}
