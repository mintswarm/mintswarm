//! The frontmatter of a stage artefact: the YAML block that opens the document, holding the
//! header and the kind's data keys at its top level, or, for a data-only kind, its data keys
//! alone.
//!
//! The header is the generated [`StageResult`] without the two fields the saver fills,
//! [`SAVER_FIELDS`], `outputs` and `round`, which a read header leaves at their defaults. A kind's
//! data keys are the fields of the message its `artefact_data`
//! option names, [`ArtefactKind::data_message`]; a kind without that option has the header keys
//! only, read here with [`NoData`]. A design reads [`DesignData`], its related list and its
//! glossary changes, into [`KindFrontmatter::Design`]; an analysis reads [`AnalysisData`], its
//! related list beside its split, size, short title and glossary changes, into
//! [`KindFrontmatter::Analysis`]; a plan reads [`PlanData`], its related list beside its
//! footprint, size and glossary changes, into [`KindFrontmatter::Plan`]; a review reads
//! [`ReviewData`], its findings, into [`KindFrontmatter::Review`]; an address document reads
//! [`AddressData`], its responses, into [`KindFrontmatter::Address`]; a handoff reads
//! [`HandoffData`], its verification rows, into [`KindFrontmatter::Handoff`]; a merge triage
//! reads [`MergeTriageData`], its verdict and points, into [`KindFrontmatter::MergeTriage`]; an
//! external triage reads [`ExternalTriageData`], its verdict and points, into
//! [`KindFrontmatter::ExternalTriage`]; a memory assessment reads [`MemoryAssessmentData`], its
//! score and its reason, hard triggers and the memories it supersedes or conflicts with, into
//! [`KindFrontmatter::MemoryAssessment`];
//! [`KindFrontmatter::related`] gives the related list of those and of a decomposition, and
//! [`KindFrontmatter::glossary`] the glossary changes of an analysis, a design or a plan. A kind
//! whose [`ArtefactKind::has_frontmatter`] is false has no frontmatter.
//!
//! A data-only kind, whose [`ArtefactKind::is_data_only`] is true, has no header: its document is
//! its data message alone. [`read_kind`] and [`Frontmatter::from_value`] refuse it with
//! [`FrontmatterError::DataOnly`], which lists the kinds a stage may return, and [`read_data`]
//! reads it for a kind the caller supplies into [`DataFrontmatter`], by the same rules.
//! [`read_data_beside_header`] reads that data where the header's keys may stand beside it.
//! `mintswarm-server check --frontmatter-schemas` keeps one generated JSON Schema per kind under
//! `api/schemas/runner/v1/frontmatter/`, and [`Frontmatter::from_value`] reads a kind's
//! frontmatter by the same rules: snake_case keys, lower-case enum values, no other key at any
//! depth, the string and null rules, and the kind's own `artefact`. A header key's strings, and
//! any string the data message's rule table does not describe, hold no line break. A data key's
//! strings and nulls follow the generated table of its message, [`mintswarm_domain::artefact::message_rules`],
//! the rules the schema writes: a single line by default, a `line` neither empty nor holding a
//! line feed, a `text` not empty, a `multiline` string anything; a repeated field of a
//! `never_null` message never `null`, and a `present` field neither absent nor `null`.
//!
//! The keys are split between the header and the data by the header's keys, [`header_keys`]: the
//! fields of the `StageResult` descriptor but the [`SAVER_FIELDS`], and the field names serde
//! derive gives the data type. The keys of each question, option, recommendation and reference
//! are checked against the fields of the `Question`, `QuestionOption`, `QuestionRecommendation`
//! and `QuestionReference` descriptors, so no list of keys is written here. A header key, or a key
//! of a question or its parts, that the schema generator's rule requires may be neither absent nor
//! `null`. The header is then read with [`serde_naming::from_value`] and checked by
//! [`check::stage_header`], the stage result's field rules without `round`, `outputs`, the question
//! checks and the status rule, which the savers run.
//!
//! [`artefact_kind`] maps the header's wire `artefact` to the domain [`ArtefactKind`], and
//! [`KindFrontmatter::kind`] gives a read document's kind through it.

use std::fmt;
use std::sync::LazyLock;

use mintswarm_domain::analysis::AnalysisData;
use mintswarm_domain::artefact::{ArtefactKind, FieldRules, MessageRules, NullRule, StringBreach};
use mintswarm_domain::assessment::{
    AssessmentData, AssessmentEnvelope, LandingData, SafetyVerdict, SteerVerdict,
};
use mintswarm_domain::decomposition::DecompositionData;
use mintswarm_domain::design::DesignData;
use mintswarm_domain::glossary::Changes;
use mintswarm_domain::handoff::{HandoffData, VerificationRow};
use mintswarm_domain::memory_assessment::MemoryAssessmentData;
use mintswarm_domain::plan::PlanData;
use mintswarm_domain::related::RelatedItem;
use mintswarm_domain::review::{
    AddressData, ExternalTriageData, Finding, FindingResponse, MergeTriageData, ReviewData,
};
use prost::Name;
use prost_reflect::{Kind, MessageDescriptor};
use serde::de::{self, DeserializeOwned, Visitor};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::check::{self, ReceiveError};
use crate::runner::v1::{ArtefactKind as WireKind, Question, StageResult, StageStatus};
use crate::schema::{SAVER_FIELDS, is_required};
use crate::serde_naming::{self, Read};

mod data_only;

pub use data_only::{DataFrontmatter, read_data, read_data_beside_header};

/// The descriptor of the generated message `M`.
fn descriptor<M: Name>() -> MessageDescriptor {
    crate::json::descriptor::<M>().expect("every generated message has a descriptor")
}

/// The header's keys: the fields of the `StageResult` descriptor but the [`SAVER_FIELDS`], in
/// declaration order.
pub fn header_keys() -> &'static [String] {
    static KEYS: LazyLock<Vec<String>> = LazyLock::new(|| {
        descriptor::<StageResult>()
            .fields()
            .map(|field| field.name().to_owned())
            .filter(|name| !SAVER_FIELDS.contains(&name.as_str()))
            .collect()
    });
    &KEYS
}

/// Whether `key` is one of the [`header_keys`].
fn is_header_key(key: &str) -> bool {
    header_keys().iter().any(|name| name == key)
}

/// The domain kind of the wire `ArtefactKind` value `raw`, by its serde name; `None` for 0 and for
/// a number the enum does not define.
pub fn artefact_kind(raw: i32) -> Option<ArtefactKind> {
    let wire = WireKind::try_from(raw).ok()?;
    let name = wire
        .as_str_name()
        .strip_prefix("ARTEFACT_KIND_")?
        .to_ascii_lowercase();
    ArtefactKind::ALL
        .into_iter()
        .find(|kind| kind.as_str() == name)
}

/// The data of a kind without data keys: no field, and any key refused.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct NoData {}

/// A kind's frontmatter: the header and the kind's data.
#[derive(Clone, Debug, PartialEq)]
pub struct Frontmatter<D = NoData> {
    /// The header, with `outputs` and `round` at their defaults.
    pub header: StageResult,
    /// The kind's data.
    pub data: D,
}

/// Why a frontmatter was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrontmatterError {
    /// The kind's documents carry no frontmatter.
    NoFrontmatter { kind: ArtefactKind },
    /// The frontmatter, or a data-only document, is not a mapping.
    NotMapping,
    /// A string holds a carriage return or a line feed its rule refuses; `at` is its path, such
    /// as `$.questions[0].why`.
    LineBreak { at: String },
    /// A string whose rule is `line` or `text` is empty; `at` is its path.
    Empty { at: String },
    /// A field that is never `null`, a repeated field of a `never_null` message or a `present`
    /// field, is `null`; `at` is its path.
    Null { at: String },
    /// A `present` field is absent; `at` is its path.
    Absent { at: String },
    /// The data type does not name its fields through serde derive, for example because it
    /// flattens or has a hand-written `Deserialize`.
    DataNotAStruct,
    /// A data field is named like a header field.
    DataClash { key: String },
    /// A key is neither a header key nor a data key, or a key inside `questions` is no field
    /// of its question, option, recommendation or reference; `key` is the top-level key, or the
    /// nested key's path, such as `$.questions[0].options[1].extra`.
    UnknownKey { key: String },
    /// The header keys do not read as a [`StageResult`], for example because `artefact` is
    /// missing or `null`.
    Header(String),
    /// The header reads, but breaks the field rules [`check::stage_header`] checks, such as an
    /// empty question id.
    HeaderRules(Vec<ReceiveError>),
    /// The data keys do not read as the data type.
    Data(String),
    /// The `artefact` is another kind than the one read for.
    WrongKind {
        expected: ArtefactKind,
        found: ArtefactKind,
    },
    /// The kind names a data message, but [`read_kind`] has no arm that reads its data.
    NoDataType { kind: ArtefactKind },
    /// The kind is data-only: its document has no header, so no stage returns it and
    /// [`read_kind`] does not read it; [`read_data`] does.
    DataOnly { kind: ArtefactKind },
    /// [`read_data`] was asked to read a kind that is not data-only.
    NotDataOnly { kind: ArtefactKind },
    /// The kind is data-only, but [`read_data`] has no arm that reads its data.
    NoDataReader { kind: ArtefactKind },
}

impl fmt::Display for FrontmatterError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoFrontmatter { kind } => {
                write!(f, "a {} document carries no frontmatter", kind.as_str())
            }
            Self::NotMapping => f.write_str("the YAML is not a mapping"),
            Self::LineBreak { at } => write!(f, "{at} holds a line break"),
            Self::Empty { at } => write!(f, "{at} is empty"),
            Self::Null { at } => write!(f, "{at} is null"),
            Self::Absent { at } => write!(f, "{at} is absent"),
            Self::DataNotAStruct => f.write_str("the data type names no fields"),
            Self::DataClash { key } => write!(f, "the data key {key} is a header key"),
            Self::UnknownKey { key } => write!(f, "unknown key {key}"),
            Self::Header(detail) => write!(f, "the header does not read: {detail}"),
            Self::HeaderRules(errors) => {
                let listed: Vec<String> = errors.iter().map(ToString::to_string).collect();
                write!(f, "the header breaks its rules: {}", listed.join("; "))
            }
            Self::Data(detail) => write!(f, "the data does not read: {detail}"),
            Self::WrongKind { expected, found } => write!(
                f,
                "the artefact is {}, not {}",
                found.as_str(),
                expected.as_str()
            ),
            Self::NoDataType { kind } => {
                write!(f, "the {} data has no type to read it", kind.as_str())
            }
            Self::DataOnly { kind } => {
                let kinds: Vec<&str> = ArtefactKind::ALL
                    .into_iter()
                    .filter(|kind| !kind.is_data_only())
                    .map(ArtefactKind::as_str)
                    .collect();
                write!(
                    f,
                    "a {} document is its data alone and no stage returns it; a stage result's \
                     artefact is one of {}",
                    kind.as_str(),
                    kinds.join(" | ")
                )
            }
            Self::NotDataOnly { kind } => {
                write!(f, "a {} document is not data-only", kind.as_str())
            }
            Self::NoDataReader { kind } => {
                write!(f, "the {} data has no reader", kind.as_str())
            }
        }
    }
}

impl std::error::Error for FrontmatterError {}

impl<D: DeserializeOwned> Frontmatter<D> {
    /// Reads `value` as the frontmatter of a `kind` document.
    ///
    /// # Errors
    ///
    /// In this order: [`FrontmatterError::NoFrontmatter`] for a kind without frontmatter,
    /// [`FrontmatterError::DataOnly`] for a data-only kind, [`FrontmatterError::NotMapping`], then the first breach of the string and null rules:
    /// each object's keys are checked in order, [`FrontmatterError::LineBreak`],
    /// [`FrontmatterError::Empty`] or [`FrontmatterError::Null`] for a string or `null` that
    /// breaks its rule, a nested message's checks running in full when its key is reached, and
    /// [`FrontmatterError::Absent`] for the object's first absent `present` field once its own
    /// keys are checked; then [`FrontmatterError::DataNotAStruct`] and
    /// [`FrontmatterError::DataClash`] for a data type that cannot split the keys,
    /// [`FrontmatterError::UnknownKey`] for the first key in neither type, then for the first
    /// unknown key inside `questions`, [`FrontmatterError::Header`] when a required header key, or
    /// a required key of a question or its parts, is absent or `null`, or the header does not
    /// read, [`FrontmatterError::HeaderRules`] when it breaks [`check::stage_header`],
    /// [`FrontmatterError::Data`] when the data does not deserialise, and
    /// [`FrontmatterError::WrongKind`].
    pub fn from_value(kind: ArtefactKind, value: Value) -> Result<Self, FrontmatterError> {
        read_with_rules(
            kind,
            value,
            kind.data_message()
                .and_then(mintswarm_domain::artefact::message_rules),
        )
    }
}

/// [`Frontmatter::from_value`] with `rules` as the data message's rule table; the test fixtures
/// pass a fixture message's.
pub(crate) fn read_with_rules<D: DeserializeOwned>(
    kind: ArtefactKind,
    value: Value,
    rules: Option<&'static MessageRules>,
) -> Result<Frontmatter<D>, FrontmatterError> {
    if !kind.has_frontmatter() {
        return Err(FrontmatterError::NoFrontmatter { kind });
    }
    if kind.is_data_only() {
        return Err(FrontmatterError::DataOnly { kind });
    }
    let Value::Object(object) = value else {
        return Err(FrontmatterError::NotMapping);
    };
    check_object(&object, rules, "$")?;
    let data_names = struct_fields::<D>().ok_or(FrontmatterError::DataNotAStruct)?;
    if let Some(key) = data_names.iter().find(|name| is_header_key(name)) {
        return Err(FrontmatterError::DataClash {
            key: (*key).to_owned(),
        });
    }

    let mut header = Map::new();
    let mut data = Map::new();
    for (key, field) in object {
        if is_header_key(&key) {
            header.insert(key, field);
        } else if data_names.contains(&key.as_str()) {
            data.insert(key, field);
        } else {
            return Err(FrontmatterError::UnknownKey { key });
        }
    }
    if let Some(questions) = header.get("questions") {
        questions_unknown_key(questions, "$.questions")?;
    }
    let header = Value::Object(header);
    required_present(&header, &descriptor::<StageResult>(), &SAVER_FIELDS, "$")
        .map_err(FrontmatterError::Header)?;
    let header: StageResult = serde_naming::from_value(&header, Read::Strict)
        .map_err(|error| FrontmatterError::Header(error.to_string()))?;
    let broken = check::stage_header(&header);
    if !broken.is_empty() {
        return Err(FrontmatterError::HeaderRules(broken));
    }
    let data: D = serde_json::from_value(Value::Object(data))
        .map_err(|error| FrontmatterError::Data(error.to_string()))?;
    match artefact_kind(header.artefact) {
        Some(found) if found == kind => Ok(Frontmatter { header, data }),
        Some(found) => Err(FrontmatterError::WrongKind {
            expected: kind,
            found,
        }),
        None => Err(FrontmatterError::Header(format!(
            "$.artefact has the unknown value {}",
            header.artefact
        ))),
    }
}

/// A document's frontmatter, read as the type its kind's data needs: one variant per data type.
#[derive(Clone, Debug, PartialEq)]
pub enum KindFrontmatter {
    /// A kind with the header keys only.
    Plain(Frontmatter<NoData>),
    /// An analysis, with its related list, split, size, short title and glossary changes.
    Analysis(Frontmatter<AnalysisData>),
    /// A design, with its related list and glossary changes.
    Design(Frontmatter<DesignData>),
    /// A plan, with its related list, footprint, size and glossary changes.
    Plan(Frontmatter<PlanData>),
    /// A decomposition, with its children and its related list.
    Decomposition(Frontmatter<DecompositionData>),
    /// An assessment, with its envelope and safety verdicts.
    Assessment(Frontmatter<AssessmentData>),
    /// A landing document, with its envelope, safety verdicts and steer verdicts.
    Landing(Frontmatter<LandingData>),
    /// A review round, with its findings.
    Review(Frontmatter<ReviewData>),
    /// An address round, with its responses.
    Address(Frontmatter<AddressData>),
    /// A handoff, with its verification rows.
    Handoff(Frontmatter<HandoffData>),
    /// A merge triage, with its verdict and points.
    MergeTriage(Frontmatter<MergeTriageData>),
    /// An external triage, with its verdict and points.
    ExternalTriage(Frontmatter<ExternalTriageData>),
    /// A memory assessment, with its score and its reason, hard triggers and the memories it names.
    MemoryAssessment(Frontmatter<MemoryAssessmentData>),
}

impl KindFrontmatter {
    /// The kind the document was read for: its header's `artefact`, through [`artefact_kind`].
    pub fn kind(&self) -> ArtefactKind {
        artefact_kind(self.header().artefact).expect("a read header names a known kind")
    }

    /// The header's status; `Unspecified` only for a header this reader did not read.
    pub fn status(&self) -> StageStatus {
        self.header().status()
    }

    /// The header, whatever the kind's data.
    pub fn header(&self) -> &StageResult {
        match self {
            Self::Plain(frontmatter) => &frontmatter.header,
            Self::Analysis(frontmatter) => &frontmatter.header,
            Self::Design(frontmatter) => &frontmatter.header,
            Self::Plan(frontmatter) => &frontmatter.header,
            Self::Decomposition(frontmatter) => &frontmatter.header,
            Self::Assessment(frontmatter) => &frontmatter.header,
            Self::Landing(frontmatter) => &frontmatter.header,
            Self::Review(frontmatter) => &frontmatter.header,
            Self::Address(frontmatter) => &frontmatter.header,
            Self::Handoff(frontmatter) => &frontmatter.header,
            Self::MergeTriage(frontmatter) => &frontmatter.header,
            Self::ExternalTriage(frontmatter) => &frontmatter.header,
            Self::MemoryAssessment(frontmatter) => &frontmatter.header,
        }
    }

    /// The assessment envelope of an assessment or a landing document, when it has one.
    pub fn envelope(&self) -> Option<&AssessmentEnvelope> {
        match self {
            Self::Assessment(frontmatter) => frontmatter.data.envelope.as_ref(),
            Self::Landing(frontmatter) => frontmatter.data.envelope.as_ref(),
            Self::Plain(_)
            | Self::Analysis(_)
            | Self::Design(_)
            | Self::Plan(_)
            | Self::Decomposition(_)
            | Self::Review(_)
            | Self::Address(_)
            | Self::Handoff(_)
            | Self::MergeTriage(_)
            | Self::ExternalTriage(_)
            | Self::MemoryAssessment(_) => None,
        }
    }

    /// The safety verdicts of an assessment or a landing document, empty when the key is absent
    /// or `null`; `None` for a kind that carries none.
    pub fn safety_verdicts(&self) -> Option<&[SafetyVerdict]> {
        match self {
            Self::Assessment(frontmatter) => Some(&frontmatter.data.safety_verdicts),
            Self::Landing(frontmatter) => Some(&frontmatter.data.safety_verdicts),
            Self::Plain(_)
            | Self::Analysis(_)
            | Self::Design(_)
            | Self::Plan(_)
            | Self::Decomposition(_)
            | Self::Review(_)
            | Self::Address(_)
            | Self::Handoff(_)
            | Self::MergeTriage(_)
            | Self::ExternalTriage(_)
            | Self::MemoryAssessment(_) => None,
        }
    }

    /// The steer verdicts of a landing document, empty when the key is absent or `null`; `None`
    /// for a kind that carries none.
    pub fn steer_verdicts(&self) -> Option<&[SteerVerdict]> {
        match self {
            Self::Landing(frontmatter) => Some(&frontmatter.data.steer_verdicts),
            Self::Assessment(_)
            | Self::Plain(_)
            | Self::Analysis(_)
            | Self::Design(_)
            | Self::Plan(_)
            | Self::Decomposition(_)
            | Self::Review(_)
            | Self::Address(_)
            | Self::Handoff(_)
            | Self::MergeTriage(_)
            | Self::ExternalTriage(_)
            | Self::MemoryAssessment(_) => None,
        }
    }

    /// The related list of an analysis, a design, a plan or a decomposition, empty when the key
    /// is absent or `null`; `None` for a kind that carries no related list.
    pub fn related(&self) -> Option<&[RelatedItem]> {
        match self {
            Self::Analysis(frontmatter) => Some(&frontmatter.data.related),
            Self::Design(frontmatter) => Some(&frontmatter.data.related),
            Self::Plan(frontmatter) => Some(&frontmatter.data.related),
            Self::Decomposition(frontmatter) => Some(&frontmatter.data.related),
            Self::Plain(_)
            | Self::Assessment(_)
            | Self::Landing(_)
            | Self::Review(_)
            | Self::Address(_)
            | Self::Handoff(_)
            | Self::MergeTriage(_)
            | Self::ExternalTriage(_)
            | Self::MemoryAssessment(_) => None,
        }
    }

    /// The glossary changes of an analysis, a design or a plan, `None` when the key is absent or
    /// `null`, as it may be on a failed reply, or for a kind that carries no glossary changes.
    pub fn glossary(&self) -> Option<&Changes> {
        match self {
            Self::Analysis(frontmatter) => frontmatter.data.glossary.as_ref(),
            Self::Design(frontmatter) => frontmatter.data.glossary.as_ref(),
            Self::Plan(frontmatter) => frontmatter.data.glossary.as_ref(),
            Self::Plain(_)
            | Self::Decomposition(_)
            | Self::Assessment(_)
            | Self::Landing(_)
            | Self::Review(_)
            | Self::Address(_)
            | Self::Handoff(_)
            | Self::MergeTriage(_)
            | Self::ExternalTriage(_)
            | Self::MemoryAssessment(_) => None,
        }
    }

    /// The data of an analysis; `None` for any other kind.
    pub fn analysis(&self) -> Option<&AnalysisData> {
        match self {
            Self::Analysis(frontmatter) => Some(&frontmatter.data),
            _ => None,
        }
    }

    /// The data of a plan; `None` for any other kind.
    pub fn plan(&self) -> Option<&PlanData> {
        match self {
            Self::Plan(frontmatter) => Some(&frontmatter.data),
            _ => None,
        }
    }

    /// The findings of a review round, empty for a failed reply without them; `None` for any
    /// other kind.
    pub fn findings(&self) -> Option<&[Finding]> {
        match self {
            Self::Review(frontmatter) => Some(frontmatter.data.findings.as_deref().unwrap_or(&[])),
            _ => None,
        }
    }

    /// The responses of an address round, empty for a failed reply without them; `None` for any
    /// other kind.
    pub fn responses(&self) -> Option<&[FindingResponse]> {
        match self {
            Self::Address(frontmatter) => {
                Some(frontmatter.data.responses.as_deref().unwrap_or(&[]))
            }
            _ => None,
        }
    }

    /// The verification rows of a handoff, empty for a failed reply without them; `None` for any
    /// other kind.
    pub fn verification(&self) -> Option<&[VerificationRow]> {
        match self {
            Self::Handoff(frontmatter) => {
                Some(frontmatter.data.verification.as_deref().unwrap_or(&[]))
            }
            _ => None,
        }
    }

    /// The data of a merge triage, its verdict and points; `None` for any other kind.
    pub fn merge_triage(&self) -> Option<&MergeTriageData> {
        match self {
            Self::MergeTriage(frontmatter) => Some(&frontmatter.data),
            _ => None,
        }
    }

    /// The data of an external triage, its verdict and points; `None` for any other kind.
    pub fn external_triage(&self) -> Option<&ExternalTriageData> {
        match self {
            Self::ExternalTriage(frontmatter) => Some(&frontmatter.data),
            _ => None,
        }
    }

    /// The data of a memory assessment, its score, its reason and lists; `None` for any other kind.
    pub fn memory_assessment(&self) -> Option<&MemoryAssessmentData> {
        match self {
            Self::MemoryAssessment(frontmatter) => Some(&frontmatter.data),
            _ => None,
        }
    }
}

/// Reads `value` as the frontmatter of a `kind` document, with the data type the kind needs.
///
/// # Errors
///
/// [`FrontmatterError::DataOnly`] for a data-only kind, which [`read_data`] reads,
/// [`FrontmatterError::NoDataType`] for a kind whose [`ArtefactKind::data_message`] is set but
/// that no arm here reads, [`FrontmatterError::Data`] for a `complete` assessment or landing
/// document without an envelope, for a safety verdict that [`SafetyVerdict::problem`] refuses, for
/// a steer verdict that [`SteerVerdict::problem`] refuses or a second one on the same steer, for
/// analysis data that [`AnalysisData::problem`] refuses, for design data that
/// [`DesignData::problem`] refuses, for plan data that [`PlanData::problem`] refuses, for review, address, handoff, merge triage and external triage data that
/// [`ReviewData::problem`], [`AddressData::problem`], [`HandoffData::problem`],
/// [`MergeTriageData::problem`] and [`ExternalTriageData::problem`] refuse, for memory assessment
/// data that [`MemoryAssessmentData::problem`] refuses, and otherwise what [`Frontmatter::from_value`] refuses, such as
/// [`FrontmatterError::NoFrontmatter`] for a kind without frontmatter. Before any of these, an
/// analysis, a design or a plan whose `glossary` holds a `\r` or a `\n` anywhere is refused with
/// [`FrontmatterError::LineBreak`], since a stage result's values never span lines, though the
/// `GlossaryEntry` message lets a definition span lines and a term hold a carriage return.
pub fn read_kind(kind: ArtefactKind, value: Value) -> Result<KindFrontmatter, FrontmatterError> {
    match kind {
        // Each family child adds an arm here for the kind whose data type it adds, beside a
        // `KindFrontmatter` variant holding `Frontmatter<ThatData>`.
        ArtefactKind::Analysis => {
            glossary_single_line(&value)?;
            let read: Frontmatter<AnalysisData> = Frontmatter::from_value(kind, value)?;
            analysis_checks(&read)?;
            Ok(KindFrontmatter::Analysis(read))
        }
        ArtefactKind::Plan => {
            glossary_single_line(&value)?;
            let read: Frontmatter<PlanData> = Frontmatter::from_value(kind, value)?;
            plan_checks(&read)?;
            Ok(KindFrontmatter::Plan(read))
        }
        ArtefactKind::Review => {
            let read: Frontmatter<ReviewData> = Frontmatter::from_value(kind, value)?;
            data_problem(&read.header, |failed| read.data.problem(failed))?;
            Ok(KindFrontmatter::Review(read))
        }
        ArtefactKind::Address => {
            let read: Frontmatter<AddressData> = Frontmatter::from_value(kind, value)?;
            data_problem(&read.header, |failed| read.data.problem(failed))?;
            Ok(KindFrontmatter::Address(read))
        }
        ArtefactKind::Handoff => {
            let read: Frontmatter<HandoffData> = Frontmatter::from_value(kind, value)?;
            data_problem(&read.header, |failed| read.data.problem(failed))?;
            Ok(KindFrontmatter::Handoff(read))
        }
        ArtefactKind::MergeTriage => {
            let read: Frontmatter<MergeTriageData> = Frontmatter::from_value(kind, value)?;
            data_problem(&read.header, |failed| read.data.problem(failed))?;
            Ok(KindFrontmatter::MergeTriage(read))
        }
        ArtefactKind::ExternalTriage => {
            let read: Frontmatter<ExternalTriageData> = Frontmatter::from_value(kind, value)?;
            data_problem(&read.header, |failed| read.data.problem(failed))?;
            Ok(KindFrontmatter::ExternalTriage(read))
        }
        ArtefactKind::MemoryAssessment => {
            let read: Frontmatter<MemoryAssessmentData> = Frontmatter::from_value(kind, value)?;
            let complete = read.header.status() == StageStatus::Complete;
            if let Some(problem) = read.data.problem(complete) {
                return Err(FrontmatterError::Data(problem));
            }
            Ok(KindFrontmatter::MemoryAssessment(read))
        }
        ArtefactKind::Design => {
            glossary_single_line(&value)?;
            let read: Frontmatter<DesignData> = Frontmatter::from_value(kind, value)?;
            data_problem(&read.header, |failed| read.data.problem(failed))?;
            Ok(KindFrontmatter::Design(read))
        }
        ArtefactKind::Decomposition => {
            Frontmatter::from_value(kind, value).map(KindFrontmatter::Decomposition)
        }
        ArtefactKind::Assessment => {
            let read: Frontmatter<AssessmentData> = Frontmatter::from_value(kind, value)?;
            envelope_present(&read.header, read.data.envelope.as_ref())?;
            safety_verdicts_usable(&read.data.safety_verdicts)?;
            Ok(KindFrontmatter::Assessment(read))
        }
        ArtefactKind::Landing => {
            let read: Frontmatter<LandingData> = Frontmatter::from_value(kind, value)?;
            envelope_present(&read.header, read.data.envelope.as_ref())?;
            safety_verdicts_usable(&read.data.safety_verdicts)?;
            steer_verdicts_usable(&read.data.steer_verdicts)?;
            Ok(KindFrontmatter::Landing(read))
        }
        _ if kind.is_data_only() => Err(FrontmatterError::DataOnly { kind }),
        _ if kind.data_message().is_some() => Err(FrontmatterError::NoDataType { kind }),
        _ => Frontmatter::from_value(kind, value).map(KindFrontmatter::Plain),
    }
}

/// Refuses the first string under the `glossary` key of the stage result `value` that holds `\r`
/// or `\n`, at its path under `$.glossary`.
fn glossary_single_line(value: &Value) -> Result<(), FrontmatterError> {
    match value.get("glossary") {
        Some(glossary) => line_break(glossary, "$.glossary"),
        None => Ok(()),
    }
}

/// Refuses what the analysis schema cannot: [`AnalysisData::problem`] for the reply's status.
fn analysis_checks(read: &Frontmatter<AnalysisData>) -> Result<(), FrontmatterError> {
    match read
        .data
        .problem(read.header.status() == StageStatus::Failed)
    {
        Some(problem) => Err(FrontmatterError::Data(problem)),
        None => Ok(()),
    }
}

/// Refuses what the plan schema cannot: [`PlanData::problem`] for the reply's status.
fn plan_checks(read: &Frontmatter<PlanData>) -> Result<(), FrontmatterError> {
    match read
        .data
        .problem(read.header.status() == StageStatus::Failed)
    {
        Some(problem) => Err(FrontmatterError::Data(problem)),
        None => Ok(()),
    }
}

/// Refuses the data when `problem`, given whether the reply is `failed`, names why it is unusable.
fn data_problem(
    header: &StageResult,
    problem: impl FnOnce(bool) -> Option<String>,
) -> Result<(), FrontmatterError> {
    match problem(header.status() == StageStatus::Failed) {
        Some(problem) => Err(FrontmatterError::Data(problem)),
        None => Ok(()),
    }
}

/// Refuses a `complete` reply whose envelope is absent or `null`; the schema cannot require it.
fn envelope_present(
    header: &StageResult,
    envelope: Option<&AssessmentEnvelope>,
) -> Result<(), FrontmatterError> {
    if header.status() == StageStatus::Complete && envelope.is_none() {
        return Err(FrontmatterError::Data(
            "a complete reply needs an envelope".to_owned(),
        ));
    }
    Ok(())
}

/// Refuses the first steer verdict that [`SteerVerdict::problem`] refuses or that is on the same
/// steer as one before it; the schema cannot.
fn steer_verdicts_usable(verdicts: &[SteerVerdict]) -> Result<(), FrontmatterError> {
    for (index, verdict) in verdicts.iter().enumerate() {
        let repeated = verdicts[..index]
            .iter()
            .any(|earlier| earlier.steer == verdict.steer);
        let problem = verdict
            .problem()
            .or_else(|| repeated.then_some("is on a steer that has one already"));
        if let Some(problem) = problem {
            return Err(FrontmatterError::Data(format!(
                "steer_verdicts[{index}] {problem}"
            )));
        }
    }
    Ok(())
}

/// Refuses the first safety verdict that [`SafetyVerdict::problem`] refuses; the schema cannot.
fn safety_verdicts_usable(verdicts: &[SafetyVerdict]) -> Result<(), FrontmatterError> {
    for (index, verdict) in verdicts.iter().enumerate() {
        if let Some(problem) = verdict.problem() {
            return Err(FrontmatterError::Data(format!(
                "safety_verdicts[{index}] {problem}"
            )));
        }
    }
    Ok(())
}

/// The items of `value` with their paths under `at`, when it is an array.
fn items<'a>(value: Option<&'a Value>, at: &str) -> Vec<(String, &'a Value)> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .enumerate()
                .map(|(index, item)| (format!("{at}[{index}]"), item))
                .collect()
        })
        .unwrap_or_default()
}

/// The message descriptor of `field`'s values, when they are messages.
fn nested(field: &prost_reflect::FieldDescriptor) -> Option<MessageDescriptor> {
    match field.kind() {
        Kind::Message(message) if !field.is_map() => Some(message),
        _ => None,
    }
}

/// Refuses the first key of the object `value`, at path `at`, that is no field of `message`, then
/// the first inside each nested message's value, in field order. A value that is not an object is
/// left to the read.
fn unknown_key(
    value: &Value,
    message: &MessageDescriptor,
    at: &str,
) -> Result<(), FrontmatterError> {
    let Some(object) = value.as_object() else {
        return Ok(());
    };
    if let Some(key) = object
        .keys()
        .find(|key| message.get_field_by_name(key).is_none())
    {
        return Err(FrontmatterError::UnknownKey {
            key: format!("{at}.{key}"),
        });
    }
    for field in message.fields() {
        let Some(inner) = nested(&field) else {
            continue;
        };
        let at = format!("{at}.{}", field.name());
        if field.is_list() {
            for (at, item) in items(object.get(field.name()), &at) {
                unknown_key(item, &inner, &at)?;
            }
        } else if let Some(item) = object.get(field.name()) {
            unknown_key(item, &inner, &at)?;
        }
    }
    Ok(())
}

/// Refuses the first key inside the list of questions `questions`, at path `at`, that is no
/// field of its question, option, recommendation or reference, as their descriptors name them.
fn questions_unknown_key(questions: &Value, at: &str) -> Result<(), FrontmatterError> {
    let question = descriptor::<Question>();
    for (at, item) in items(Some(questions), at) {
        unknown_key(item, &question, &at)?;
    }
    Ok(())
}

/// Names the first field of `message` but `skip` that the schema generator's rule requires and
/// that the object `value`, at path `at`, holds as absent or `null`, then the first inside each
/// nested message's value, in field order. A value that is not an object is left to the read.
fn required_present(
    value: &Value,
    message: &MessageDescriptor,
    skip: &[&str],
    at: &str,
) -> Result<(), String> {
    let Some(object) = value.as_object() else {
        return Ok(());
    };
    for field in message
        .fields()
        .filter(|field| !skip.contains(&field.name()))
    {
        let at = format!("{at}.{}", field.name());
        match object.get(field.name()) {
            None if is_required(&field) => return Err(format!("{at} is missing")),
            Some(Value::Null) if is_required(&field) => return Err(format!("{at} is null")),
            _ => {}
        }
    }
    for field in message.fields() {
        let Some(inner) = nested(&field) else {
            continue;
        };
        let at = format!("{at}.{}", field.name());
        if field.is_list() {
            for (at, item) in items(object.get(field.name()), &at) {
                required_present(item, &inner, &[], &at)?;
            }
        } else if let Some(item) = object.get(field.name()) {
            required_present(item, &inner, &[], &at)?;
        }
    }
    Ok(())
}

/// Refuses the first value of `object`, at path `at`, that breaks `rules`: the keys in order,
/// each key `rules` describes by its field's rules, a nested message checked in full, its own
/// absent `present` fields included, when its key is reached, and any other key by
/// [`line_break`]; then the object's first `present` field that is absent. Without rules, every
/// key is read by [`line_break`].
fn check_object(
    object: &Map<String, Value>,
    rules: Option<&'static MessageRules>,
    at: &str,
) -> Result<(), FrontmatterError> {
    for (key, value) in object {
        let at = format!("{at}.{key}");
        match rules.and_then(|rules| rules.field(key)) {
            Some(field) => check_field(value, field, &at)?,
            None => line_break(value, &at)?,
        }
    }
    let absent = rules
        .into_iter()
        .flat_map(|rules| rules.fields)
        .find(|field| field.null == NullRule::Present && !object.contains_key(field.name));
    match absent {
        Some(field) => Err(FrontmatterError::Absent {
            at: format!("{at}.{}", field.name),
        }),
        None => Ok(()),
    }
}

/// Refuses `value`, the value of `field` at path `at`, when it breaks the field's rules: a
/// `null` the field refuses, then each item of a list or the value itself by [`check_single`].
fn check_field(value: &Value, field: &FieldRules, at: &str) -> Result<(), FrontmatterError> {
    match value {
        Value::Null if field.null == NullRule::Allowed => Ok(()),
        Value::Null => Err(FrontmatterError::Null { at: at.to_owned() }),
        Value::Array(items) if field.list => items
            .iter()
            .enumerate()
            .try_for_each(|(index, item)| check_single(item, field, &format!("{at}[{index}]"))),
        _ if field.list => line_break(value, at),
        _ => check_single(value, field, at),
    }
}

/// Refuses one value of `field` at path `at` that breaks its rules: a string by its
/// [`StringRule`](mintswarm_domain::artefact::StringRule), an object by its nested message's rules, and anything else, a value of
/// another type included, by [`line_break`].
fn check_single(value: &Value, field: &FieldRules, at: &str) -> Result<(), FrontmatterError> {
    match (value, field.string, field.nested) {
        (Value::String(text), Some(rule), _) => match rule.breach(text) {
            Some(StringBreach::Empty) => Err(FrontmatterError::Empty { at: at.to_owned() }),
            Some(StringBreach::LineBreak) => Err(FrontmatterError::LineBreak { at: at.to_owned() }),
            None => Ok(()),
        },
        (Value::Object(object), _, Some(nested)) => check_object(object, Some(nested), at),
        _ => line_break(value, at),
    }
}

/// Refuses the first string in `value`, at path `at`, that holds `\r` or `\n`.
fn line_break(value: &Value, at: &str) -> Result<(), FrontmatterError> {
    match value {
        Value::String(text) if text.contains(['\r', '\n']) => {
            Err(FrontmatterError::LineBreak { at: at.to_owned() })
        }
        Value::Array(items) => items
            .iter()
            .enumerate()
            .try_for_each(|(index, item)| line_break(item, &format!("{at}[{index}]"))),
        Value::Object(object) => object
            .iter()
            .try_for_each(|(key, field)| line_break(field, &format!("{at}.{key}"))),
        _ => Ok(()),
    }
}

/// The field names serde derive passes to `deserialize_struct` for `T`, or `None` when `T` does
/// not deserialise as a plain struct.
fn struct_fields<T: DeserializeOwned>() -> Option<&'static [&'static str]> {
    let mut fields = None;
    // The capturing deserialiser always fails once it has the names; the error is not needed.
    let _ = T::deserialize(Capture {
        fields: &mut fields,
    });
    fields
}

/// A deserialiser that records the field names of a `deserialize_struct` call and fails every
/// call.
struct Capture<'a> {
    fields: &'a mut Option<&'static [&'static str]>,
}

impl<'de> de::Deserializer<'de> for Capture<'_> {
    type Error = de::value::Error;

    fn deserialize_any<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, Self::Error> {
        Err(de::Error::custom("only the field names are read"))
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        fields: &'static [&'static str],
        _visitor: V,
    ) -> Result<V::Value, Self::Error> {
        *self.fields = Some(fields);
        Err(de::Error::custom("only the field names are read"))
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf
        option unit unit_struct newtype_struct seq tuple tuple_struct map enum identifier
        ignored_any
    }
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;
    use serde_json::{Value, json};

    use mintswarm_domain::analysis::SplitReason;
    use mintswarm_domain::artefact::ArtefactKind;
    use mintswarm_domain::assessment::{SafetyResult, SafetyVerdict, SteerResult, SteerVerdict};
    use mintswarm_domain::decomposition::ChildKind;
    use mintswarm_domain::glossary::{Changes, TermKind};
    use mintswarm_domain::records::{Band, Doubt};
    use mintswarm_domain::related::{RelatedItem, Relation};
    use mintswarm_domain::review::{
        ExternalTriageData, ExternalTriageVerdict, MergeTriageData, MergeTriageVerdict, Response,
        Severity,
    };
    use mintswarm_domain::scale::Size;

    use super::{
        Frontmatter, FrontmatterError, KindFrontmatter, NoData, header_keys, read_kind,
        struct_fields,
    };
    use crate::check::{ReceiveError, Rule};
    use crate::runner::v1::{ArtefactKind as WireKind, StageStatus};

    fn minimal() -> Value {
        json!({
            "status": "complete",
            "artefact": "plan",
            "reason": "",
            "pr_title": "feat(domain): a title",
            "commit": null,
        })
    }

    fn read(value: Value) -> Result<Frontmatter, FrontmatterError> {
        Frontmatter::<NoData>::from_value(ArtefactKind::Plan, value)
    }

    #[derive(Debug, Deserialize)]
    #[serde(deny_unknown_fields)]
    struct SomeData {
        size: String,
        #[serde(default)]
        extra: Vec<String>,
    }

    #[derive(Debug, Deserialize)]
    struct Clashing {
        #[serde(rename = "reason")]
        _reason: String,
    }

    #[derive(Debug, Deserialize)]
    struct Flattened {
        #[serde(flatten)]
        _inner: SomeData,
    }

    #[test]
    fn the_minimal_frontmatter_reads() {
        let frontmatter = read(minimal()).expect("the minimal frontmatter reads");
        assert_eq!(frontmatter.header.status(), StageStatus::Complete);
        assert_eq!(frontmatter.header.artefact(), WireKind::Plan);
        assert!(frontmatter.header.questions.is_empty());
        assert_eq!(frontmatter.header.commit, None);
        assert_eq!(
            frontmatter.header.pr_title.as_deref(),
            Some("feat(domain): a title")
        );
    }

    #[test]
    fn null_questions_read_as_none() {
        let mut value = minimal();
        value["questions"] = Value::Null;
        assert!(
            read(value)
                .expect("null questions read")
                .header
                .questions
                .is_empty()
        );
    }

    #[test]
    fn the_header_names_are_its_fields() {
        assert_eq!(
            header_keys(),
            [
                "status",
                "artefact",
                "questions",
                "reason",
                "commit",
                "pr_title"
            ]
        );
    }

    #[test]
    fn a_kind_without_frontmatter_is_refused() {
        let mut value = minimal();
        value["artefact"] = json!("decision");
        assert_eq!(
            Frontmatter::<NoData>::from_value(ArtefactKind::Decision, value),
            Err(FrontmatterError::NoFrontmatter {
                kind: ArtefactKind::Decision
            })
        );
    }

    #[test]
    fn a_non_mapping_is_refused() {
        assert_eq!(read(json!(["status"])), Err(FrontmatterError::NotMapping));
    }

    #[test]
    fn a_line_break_is_refused_at_any_depth() {
        let mut value = minimal();
        value["reason"] = json!("one\ntwo");
        assert!(matches!(read(value), Err(FrontmatterError::LineBreak { at }) if at == "$.reason"));

        let mut value = minimal();
        value["questions"] = json!([{ "why": "one\rtwo" }]);
        assert!(matches!(
            read(value),
            Err(FrontmatterError::LineBreak { at }) if at == "$.questions[0].why"
        ));
    }

    #[test]
    fn an_unknown_key_is_refused() {
        let mut value = minimal();
        value["prTitle"] = json!("x");
        assert!(
            matches!(read(value), Err(FrontmatterError::UnknownKey { key }) if key == "prTitle")
        );
    }

    /// A change to a question.
    type Mutation = fn(&mut Value);

    #[test]
    fn an_unknown_key_inside_questions_is_refused() {
        let question = json!({
            "id": "q1",
            "kind": "assumption",
            "question": "Which?",
            "why": "It decides.",
            "shape": "one",
            "options": [
                { "id": "a", "label": "A", "consequence": "One", "recommended": 70, "selected": true },
                { "id": "b", "label": "B", "consequence": "Two", "recommended": 30 }
            ],
            "recommendation": { "reason": "Simpler" },
            "references": [{ "kind": "url", "target": "https://example.com" }]
        });
        let mut value = minimal();
        value["questions"] = json!([question.clone()]);
        read(value).expect("a known question reads");

        let cases: [(&str, Mutation); 5] = [
            ("$.questions[0].extra", |q| q["extra"] = json!(1)),
            ("$.questions[0].options[1].extra", |q| {
                q["options"][1]["extra"] = json!(1);
            }),
            ("$.questions[0].recommendation.extra", |q| {
                q["recommendation"]["extra"] = json!(1);
            }),
            ("$.questions[0].recommendation.choice", |q| {
                q["recommendation"]["choice"] = json!(["a"]);
            }),
            ("$.questions[0].references[0].extra", |q| {
                q["references"][0]["extra"] = json!(1);
            }),
        ];
        for (path, mutate) in cases {
            let mut changed = question.clone();
            mutate(&mut changed);
            let mut value = minimal();
            value["questions"] = json!([changed]);
            assert!(
                matches!(read(value), Err(FrontmatterError::UnknownKey { ref key }) if key == path),
                "{path}"
            );
        }
    }

    #[test]
    fn an_absent_or_null_selected_reads_as_not_selected() {
        let mut value = minimal();
        value["questions"] = json!([{
            "id": "q1",
            "kind": "assumption",
            "question": "Which?",
            "why": "It decides.",
            "shape": "one",
            "options": [
                { "id": "a", "label": "A", "consequence": "One", "recommended": 70, "selected": true },
                { "id": "b", "label": "B", "consequence": "Two", "recommended": 20 },
                { "id": "c", "label": "C", "consequence": "Three", "recommended": 10, "selected": null }
            ],
            "recommendation": { "reason": "Simpler" },
        }]);
        let frontmatter = read(value).expect("the question reads");
        let question = &frontmatter.header.questions[0];
        let selected: Vec<Option<bool>> = question.options.iter().map(|o| o.selected).collect();
        assert_eq!(selected, [Some(true), None, None]);
        let ids: Vec<&str> = crate::check::selection(question)
            .into_iter()
            .map(|o| o.id.as_str())
            .collect();
        assert_eq!(ids, ["a"]);
    }

    #[test]
    fn a_header_that_does_not_read_is_refused() {
        let mut value = minimal();
        value.as_object_mut().expect("an object").remove("artefact");
        assert!(matches!(read(value), Err(FrontmatterError::Header(_))));

        let mut value = minimal();
        value["status"] = json!("COMPLETE");
        assert!(matches!(read(value), Err(FrontmatterError::Header(_))));
    }

    #[test]
    fn an_absent_or_null_required_key_is_refused() {
        let question = json!({
            "id": "q1",
            "kind": "assumption",
            "question": "Which?",
            "why": "It decides.",
            "shape": "yes_no",
            "options": [
                { "id": "yes", "label": "Yes", "consequence": "Simpler", "trade_off": null, "recommended": 70, "selected": true },
                { "id": "no", "label": "No", "consequence": "Harder", "recommended": 30, "selected": null }
            ],
            "recommendation": { "answer": null, "reason": "Simpler" },
            "references": [{ "kind": "url", "target": "https://example.com", "lines": null }]
        });
        let mut value = minimal();
        value["questions"] = json!([question.clone()]);
        read(value).expect("a question with its optional keys null reads");

        for path in [
            "reason",
            "questions.0.why",
            "questions.0.recommendation.reason",
            "questions.0.references.0.target",
        ] {
            for absent in [true, false] {
                let mut value = minimal();
                value["questions"] = json!([question.clone()]);
                let (parents, key) = path.rsplit_once('.').unwrap_or(("", path));
                let mut target = &mut value;
                for step in parents.split('.').filter(|step| !step.is_empty()) {
                    target = match step.parse::<usize>() {
                        Ok(index) => &mut target[index],
                        Err(_) => &mut target[step],
                    };
                }
                let object = target.as_object_mut().expect("an object");
                if absent {
                    object.remove(key);
                } else {
                    object.insert(key.to_owned(), Value::Null);
                }
                assert!(
                    matches!(read(value), Err(FrontmatterError::Header(_))),
                    "{path} absent: {absent}"
                );
            }
        }
    }

    #[test]
    fn an_empty_question_id_breaks_the_header_rules() {
        let mut value = minimal();
        value["questions"] = json!([{
            "id": "",
            "kind": "assumption",
            "question": "Which?",
            "why": "It decides.",
            "shape": "yes_no",
            "options": [
                { "id": "yes", "label": "Yes", "consequence": "Simpler", "recommended": 70, "selected": true },
                { "id": "no", "label": "No", "consequence": "Harder", "recommended": 30 }
            ],
            "recommendation": { "reason": "Simpler" },
        }]);
        assert_eq!(
            read(value),
            Err(FrontmatterError::HeaderRules(vec![ReceiveError {
                message: "mintswarm.runner.v1.StageResult".to_owned(),
                field: "questions[0].id".to_owned(),
                rule: Rule::EmptyId,
            }]))
        );
    }

    #[test]
    fn another_kind_is_refused() {
        let mut value = minimal();
        value["artefact"] = json!("analysis");
        assert_eq!(
            read(value),
            Err(FrontmatterError::WrongKind {
                expected: ArtefactKind::Plan,
                found: ArtefactKind::Analysis
            })
        );
    }

    #[test]
    fn data_keys_go_to_the_data() {
        let mut value = minimal();
        value["size"] = json!("L");
        let frontmatter =
            Frontmatter::<SomeData>::from_value(ArtefactKind::Plan, value).expect("the data reads");
        assert_eq!(frontmatter.data.size, "L");
        assert!(frontmatter.data.extra.is_empty());
        assert!(
            read({
                let mut value = minimal();
                value["size"] = json!("L");
                value
            })
            .is_err_and(|error| matches!(error, FrontmatterError::UnknownKey { .. }))
        );
    }

    #[test]
    fn data_that_does_not_read_is_refused() {
        assert!(matches!(
            Frontmatter::<SomeData>::from_value(ArtefactKind::Plan, minimal()),
            Err(FrontmatterError::Data(_))
        ));
    }

    #[test]
    fn a_data_type_that_cannot_split_the_keys_is_refused() {
        assert!(matches!(
            Frontmatter::<Clashing>::from_value(ArtefactKind::Plan, minimal()),
            Err(FrontmatterError::DataClash { key }) if key == "reason"
        ));
        assert!(matches!(
            Frontmatter::<Flattened>::from_value(ArtefactKind::Plan, minimal()),
            Err(FrontmatterError::DataNotAStruct)
        ));
    }

    #[test]
    fn no_data_names_no_fields() {
        assert_eq!(struct_fields::<NoData>(), Some(&[][..]));
        assert_eq!(struct_fields::<String>(), None);
    }

    /// The minimal sample for `kind`, with one child for a decomposition, an envelope for an
    /// assessment or a landing document, a split, a size and a short title for an analysis, a
    /// footprint and a size for a plan, empty glossary changes for an analysis, a design and a
    /// plan, an empty list for a review, an address round and a handoff, and a `clean` verdict
    /// with no point for a merge triage.
    fn minimal_of(kind: ArtefactKind) -> Value {
        let mut value = minimal();
        value["artefact"] = json!(kind.as_str());
        if kind == ArtefactKind::Analysis {
            value["split"] = json!({
                "proposed": false,
                "reason": "none",
                "components": ["domain"],
                "finding": ""
            });
            value["size"] = json!({ "value": "M", "reasons": ["One reader moves."] });
            value["short_title"] = json!("Command line");
        }
        if kind == ArtefactKind::Plan {
            value["footprint"] = json!({
                "files": ["crates/domain/src/plan.rs"],
                "new_files": ["crates/domain/src/plan.rs"],
                "estimated_lines": 120,
                "production_lines": 80,
                "new_dependencies": [],
                "external_steps": [],
                "gate_changes": [],
                "overridden_assumptions": []
            });
            value["size"] = json!({ "value": "S", "reasons": ["One module."] });
        }
        if GLOSSARY.contains(&kind) {
            value["glossary"] = json!({ "terms": [], "remove": [] });
        }
        if kind == ArtefactKind::Decomposition {
            value["children"] = json!([{ "key": "a", "kind": "implementation", "title": "A" }]);
        }
        if let Some(key) = list_key(kind) {
            value[key] = json!([]);
        }
        if matches!(
            kind,
            ArtefactKind::MergeTriage | ArtefactKind::ExternalTriage
        ) {
            value["verdict"] = json!("clean");
            value["points"] = json!([]);
        }
        if kind == ArtefactKind::MemoryAssessment {
            value["score"] = json!(80);
            value["score_reason"] = json!("A lesson about the gates.");
        }
        if matches!(kind, ArtefactKind::Assessment | ArtefactKind::Landing) {
            value["envelope"] = json!({
                "confidence": 72,
                "band": "needs-review",
                "hard_triggers": ["config"],
                "reason": "It changes the config.",
                "doubts": [{
                    "statement": "The gate may miss it.",
                    "consequence": "A broken gate lands.",
                    "resolution": "Run the gate."
                }]
            });
        }
        value
    }

    #[test]
    fn every_kind_with_frontmatter_reads_through_its_arm() {
        for kind in ArtefactKind::ALL
            .into_iter()
            .filter(|kind| !kind.is_data_only())
        {
            let read = read_kind(kind, minimal_of(kind));
            if kind.has_frontmatter() {
                let frontmatter = read.expect("a minimal sample reads");
                assert_eq!(frontmatter.kind(), kind);
                if kind == ArtefactKind::Decomposition {
                    assert!(
                        matches!(&frontmatter, KindFrontmatter::Decomposition(read)
                            if read.data.children.len() == 1),
                        "{kind:?}"
                    );
                } else if kind == ArtefactKind::Assessment {
                    assert!(
                        matches!(frontmatter, KindFrontmatter::Assessment(_)),
                        "{kind:?}"
                    );
                } else if kind == ArtefactKind::Landing {
                    assert!(
                        matches!(frontmatter, KindFrontmatter::Landing(_)),
                        "{kind:?}"
                    );
                } else if kind == ArtefactKind::Analysis {
                    assert!(
                        matches!(&frontmatter, KindFrontmatter::Analysis(read)
                            if read.data.related.is_empty()
                                && read.data.short_title.as_deref() == Some("Command line")),
                        "{kind:?}"
                    );
                } else if kind == ArtefactKind::Plan {
                    assert!(
                        matches!(&frontmatter, KindFrontmatter::Plan(read)
                            if read.data.related.is_empty() && read.data.footprint.is_some()),
                        "{kind:?}"
                    );
                } else if kind == ArtefactKind::Review {
                    assert_eq!(frontmatter.findings(), Some(&[][..]), "{kind:?}");
                } else if kind == ArtefactKind::Address {
                    assert_eq!(frontmatter.responses(), Some(&[][..]), "{kind:?}");
                } else if kind == ArtefactKind::Handoff {
                    assert_eq!(frontmatter.verification(), Some(&[][..]), "{kind:?}");
                } else if kind == ArtefactKind::MergeTriage {
                    assert_eq!(
                        frontmatter.merge_triage(),
                        Some(&MergeTriageData {
                            verdict: Some(MergeTriageVerdict::Clean),
                            points: Some(Vec::new()),
                        }),
                        "{kind:?}"
                    );
                } else if kind == ArtefactKind::ExternalTriage {
                    assert_eq!(
                        frontmatter.external_triage(),
                        Some(&ExternalTriageData {
                            verdict: Some(ExternalTriageVerdict::Clean),
                            points: Some(Vec::new()),
                        }),
                        "{kind:?}"
                    );
                } else if kind == ArtefactKind::MemoryAssessment {
                    assert_eq!(
                        frontmatter.memory_assessment().and_then(|data| data.score),
                        Some(80),
                        "{kind:?}"
                    );
                } else if kind == ArtefactKind::Design {
                    assert!(
                        matches!(&frontmatter, KindFrontmatter::Design(read)
                            if read.data.related.is_empty()
                                && read.data.glossary == Some(Changes::default())),
                        "{kind:?}"
                    );
                } else {
                    assert!(matches!(frontmatter, KindFrontmatter::Plain(_)), "{kind:?}");
                }
            } else {
                assert_eq!(read, Err(FrontmatterError::NoFrontmatter { kind }));
            }
        }
    }

    #[test]
    fn no_kind_lacks_a_data_type() {
        for kind in ArtefactKind::ALL
            .into_iter()
            .filter(|kind| !kind.is_data_only())
        {
            assert!(
                !matches!(
                    read_kind(kind, minimal_of(kind)),
                    Err(FrontmatterError::NoDataType { .. })
                ),
                "{kind:?}"
            );
        }
    }

    fn decomposition(change: impl FnOnce(&mut Value)) -> Result<KindFrontmatter, FrontmatterError> {
        let mut value = minimal_of(ArtefactKind::Decomposition);
        change(&mut value);
        read_kind(ArtefactKind::Decomposition, value)
    }

    #[test]
    fn a_decomposition_reads_its_children() {
        let read = decomposition(|value| {
            value["children"][0]["components"] = json!(["domain"]);
            value["children"][0]["depends_on"] = Value::Null;
            value["children"][0]["external_waits"] = json!([859, 0]);
            value["children"][0]["existing"] = json!(1299);
        })
        .expect("the decomposition reads");
        let KindFrontmatter::Decomposition(read) = read else {
            panic!("not a decomposition: {read:?}");
        };
        let [child] = read.data.children.as_slice() else {
            panic!("one child: {:?}", read.data.children);
        };
        assert_eq!(child.key, "a");
        assert_eq!(child.kind, ChildKind::Implementation);
        assert_eq!(child.components, ["domain"]);
        assert!(child.depends_on.is_empty());
        assert_eq!(child.external_waits, [859, 0]);
        assert_eq!(child.existing, std::num::NonZeroU32::new(1299));
    }

    #[test]
    fn a_child_with_a_null_existing_reads_as_none() {
        let read = decomposition(|value| value["children"][0]["existing"] = Value::Null)
            .expect("the decomposition reads");
        let KindFrontmatter::Decomposition(read) = read else {
            panic!("not a decomposition: {read:?}");
        };
        assert_eq!(read.data.children[0].existing, None);
    }

    #[test]
    fn a_decomposition_without_children_is_refused() {
        let missing = decomposition(|value| {
            value.as_object_mut().expect("an object").remove("children");
        });
        assert!(
            matches!(missing, Err(FrontmatterError::Absent { .. })),
            "{missing:?}"
        );
        let null = decomposition(|value| value["children"] = Value::Null);
        assert!(
            matches!(null, Err(FrontmatterError::Null { .. })),
            "{null:?}"
        );
    }

    #[test]
    fn a_needs_input_decomposition_with_no_children_reads() {
        let read = decomposition(|value| {
            value["status"] = json!("needs_input");
            value["children"] = json!([]);
        })
        .expect("an empty list reads");
        assert!(
            matches!(&read, KindFrontmatter::Decomposition(read) if read.data.children.is_empty())
        );
    }

    #[test]
    fn a_child_with_a_body_field_or_a_bad_wait_is_refused() {
        let cases: [(&str, Mutation); 9] = [
            ("problem", |value| {
                value["children"][0]["problem"] = json!("A body");
            }),
            ("a string wait", |value| {
                value["children"][0]["external_waits"] = json!(["x"]);
            }),
            ("a fractional wait", |value| {
                value["children"][0]["external_waits"] = json!([1.5]);
            }),
            ("a negative wait", |value| {
                value["children"][0]["external_waits"] = json!([-1]);
            }),
            ("kind design", |value| {
                value["children"][0]["kind"] = json!("design");
            }),
            ("a zero existing", |value| {
                value["children"][0]["existing"] = json!(0);
            }),
            ("a negative existing", |value| {
                value["children"][0]["existing"] = json!(-1);
            }),
            ("a string existing", |value| {
                value["children"][0]["existing"] = json!("x");
            }),
            ("a fractional existing", |value| {
                value["children"][0]["existing"] = json!(1.5);
            }),
        ];
        for (name, mutate) in cases {
            let read = decomposition(mutate);
            assert!(
                matches!(read, Err(FrontmatterError::Data(_))),
                "{name}: {read:?}"
            );
        }
    }

    /// Reads the minimal `kind` sample after `change`.
    fn judged(
        kind: ArtefactKind,
        change: impl FnOnce(&mut Value),
    ) -> Result<KindFrontmatter, FrontmatterError> {
        let mut value = minimal_of(kind);
        change(&mut value);
        read_kind(kind, value)
    }

    const JUDGED: [ArtefactKind; 2] = [ArtefactKind::Assessment, ArtefactKind::Landing];

    #[test]
    fn an_envelope_reads() {
        for kind in JUDGED {
            let read = judged(kind, |_| {}).expect("the envelope reads");
            let envelope = read.envelope().expect("an envelope");
            assert_eq!(envelope.confidence, 72, "{kind:?}");
            assert_eq!(envelope.band, Band::NeedsReview, "{kind:?}");
            assert_eq!(envelope.hard_triggers, ["config"], "{kind:?}");
            assert_eq!(envelope.reason, "It changes the config.", "{kind:?}");
            assert_eq!(
                envelope.doubts,
                [Doubt {
                    statement: "The gate may miss it.".to_owned(),
                    consequence: "A broken gate lands.".to_owned(),
                    resolution: "Run the gate.".to_owned(),
                }],
                "{kind:?}"
            );
        }
    }

    #[test]
    fn absent_or_null_envelope_lists_read_as_empty() {
        for kind in JUDGED {
            let absent = judged(kind, |value| {
                let envelope = value["envelope"].as_object_mut().expect("an object");
                envelope.remove("hard_triggers");
                envelope.remove("doubts");
            })
            .expect("absent lists read");
            let envelope = absent.envelope().expect("an envelope");
            assert!(envelope.hard_triggers.is_empty() && envelope.doubts.is_empty());

            let null = judged(kind, |value| {
                value["envelope"]["hard_triggers"] = Value::Null;
                value["envelope"]["doubts"] = Value::Null;
            })
            .expect("null lists read");
            let envelope = null.envelope().expect("an envelope");
            assert!(envelope.hard_triggers.is_empty() && envelope.doubts.is_empty());
        }
    }

    #[test]
    fn a_complete_reply_without_an_envelope_is_refused() {
        for kind in JUDGED {
            let missing = judged(kind, |value| {
                value.as_object_mut().expect("an object").remove("envelope");
            });
            assert!(
                matches!(missing, Err(FrontmatterError::Data(_))),
                "{kind:?}: {missing:?}"
            );
            let null = judged(kind, |value| value["envelope"] = Value::Null);
            assert!(
                matches!(null, Err(FrontmatterError::Data(_))),
                "{kind:?}: {null:?}"
            );
        }
    }

    #[test]
    fn a_failed_reply_without_an_envelope_reads() {
        for kind in JUDGED {
            let read = judged(kind, |value| {
                value["status"] = json!("failed");
                value["reason"] = json!("An input is missing.");
                value.as_object_mut().expect("an object").remove("envelope");
            })
            .expect("a failed reply reads without an envelope");
            assert_eq!(read.envelope(), None, "{kind:?}");
        }
    }

    #[test]
    fn a_malformed_envelope_is_refused() {
        let cases: [(&str, Mutation); 7] = [
            ("an unknown band", |value| {
                value["envelope"]["band"] = json!("likely_safe");
            }),
            ("an unknown envelope key", |value| {
                value["envelope"]["extra"] = json!(1);
            }),
            ("an unknown doubt key", |value| {
                value["envelope"]["doubts"][0]["extra"] = json!(1);
            }),
            ("a string confidence", |value| {
                value["envelope"]["confidence"] = json!("72");
            }),
            ("a fractional confidence", |value| {
                value["envelope"]["confidence"] = json!(72.5);
            }),
            ("a negative confidence", |value| {
                value["envelope"]["confidence"] = json!(-1);
            }),
            ("a doubt without a resolution", |value| {
                value["envelope"]["doubts"][0]
                    .as_object_mut()
                    .expect("an object")
                    .remove("resolution");
            }),
        ];
        for kind in JUDGED {
            for (name, mutate) in cases {
                let read = judged(kind, mutate);
                assert!(
                    matches!(read, Err(FrontmatterError::Data(_))),
                    "{kind:?} {name}: {read:?}"
                );
            }
        }
    }

    #[test]
    fn safety_verdicts_read_beside_the_envelope() {
        for kind in JUDGED {
            let read = judged(kind, |value| {
                value["safety_verdicts"] = json!([
                    { "subjects": ["Makefile"], "result": "unsafe", "reason": "A gate goes." }
                ]);
            })
            .expect("a safety verdict reads");
            assert_eq!(
                read.safety_verdicts(),
                Some(
                    &[SafetyVerdict {
                        subjects: vec!["Makefile".to_owned()],
                        result: SafetyResult::Unsafe,
                        reason: "A gate goes.".to_owned(),
                    }][..]
                ),
                "{kind:?}"
            );
            let absent = judged(kind, |_| {}).expect("no list reads");
            assert_eq!(absent.safety_verdicts(), Some(&[][..]), "{kind:?}");
        }
        let plan = read_kind(ArtefactKind::Plan, minimal_of(ArtefactKind::Plan)).expect("a plan");
        assert_eq!(plan.safety_verdicts(), None);
    }

    #[test]
    fn a_malformed_safety_verdict_is_refused() {
        let cases = [
            json!({ "subjects": [], "result": "safe", "reason": "Why." }),
            json!({ "subjects": ["Makefile", " "], "result": "safe", "reason": "Why." }),
            json!({ "subjects": ["Makefile"], "result": "safe", "reason": " " }),
            json!({ "subjects": ["Makefile"], "result": "unknown", "reason": "Why." }),
            json!({ "subjects": ["Makefile"], "reason": "Why." }),
            json!({ "subjects": ["Makefile"], "result": "safe", "reason": "Why.", "extra": 1 }),
        ];
        for kind in JUDGED {
            for verdict in &cases {
                let read = judged(kind, |value| {
                    value["safety_verdicts"] = json!([verdict]);
                });
                assert!(
                    matches!(read, Err(FrontmatterError::Data(_))),
                    "{kind:?} {verdict}: {read:?}"
                );
            }
        }
    }

    #[test]
    fn steer_verdicts_read_on_a_landing_document_only() {
        let entry =
            json!({ "steer": "https://x/1", "result": "not_followed", "evidence": "No test." });
        let read = judged(ArtefactKind::Landing, |value| {
            value["steer_verdicts"] = json!([entry]);
        })
        .expect("a steer verdict reads");
        assert_eq!(
            read.steer_verdicts(),
            Some(
                &[SteerVerdict {
                    steer: "https://x/1".to_owned(),
                    result: SteerResult::NotFollowed,
                    evidence: "No test.".to_owned(),
                }][..]
            )
        );
        let absent = judged(ArtefactKind::Landing, |_| {}).expect("no list reads");
        assert_eq!(absent.steer_verdicts(), Some(&[][..]));
        let assessment = judged(ArtefactKind::Assessment, |_| {}).expect("an assessment");
        assert_eq!(assessment.steer_verdicts(), None);
        let refused = judged(ArtefactKind::Assessment, |value| {
            value["steer_verdicts"] = json!([entry]);
        });
        assert!(refused.is_err(), "{refused:?}");
    }

    #[test]
    fn steer_results_are_named_as_they_are_written() {
        for result in [
            SteerResult::Followed,
            SteerResult::NotFollowed,
            SteerResult::ForAPerson,
        ] {
            assert_eq!(json!(result), json!(result.name()));
        }
    }

    /// The kinds that carry glossary changes.
    const GLOSSARY: [ArtefactKind; 3] = [
        ArtefactKind::Analysis,
        ArtefactKind::Design,
        ArtefactKind::Plan,
    ];

    #[test]
    fn each_glossary_kind_reads_its_changes() {
        for kind in GLOSSARY {
            let mut value = minimal_of(kind);
            value["glossary"] = json!({
                "terms": [{
                    "term": "bee",
                    "aliases": ["the bee"],
                    "definition": "The customer's App.",
                    "kind": "project",
                    "see": ["keeper"],
                    "refs": ["docs/architecture/runner-protocol.md"],
                    "symbols": ["Bee"]
                }],
                "remove": ["steward"]
            });
            let read = read_kind(kind, value).expect("the changes read");
            let changes = read.glossary().expect("glossary changes");
            assert_eq!(changes.terms.len(), 1, "{kind:?}");
            assert_eq!(changes.terms[0].kind, TermKind::Project, "{kind:?}");
            assert_eq!(changes.remove[0].as_str(), "steward", "{kind:?}");
        }
    }

    #[test]
    fn a_glossary_kind_without_glossary_is_refused_unless_failed() {
        for kind in GLOSSARY {
            for status in ["complete", "needs_input", "failed"] {
                let mut value = minimal_of(kind);
                value["status"] = json!(status);
                value["reason"] = json!("An input is missing.");
                value.as_object_mut().expect("an object").remove("glossary");
                if status == "failed" {
                    let object = value.as_object_mut().expect("an object");
                    for key in ["split", "size", "short_title", "footprint"] {
                        object.remove(key);
                    }
                }
                let read = read_kind(kind, value);
                if status == "failed" {
                    assert_eq!(read.expect("a failed reply reads").glossary(), None);
                } else {
                    assert!(
                        matches!(&read, Err(FrontmatterError::Data(problem))
                            if problem.ends_with("needs glossary")),
                        "{kind:?} {status}: {read:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn malformed_glossary_changes_are_refused() {
        let cases: [(&str, Mutation); 6] = [
            ("an unknown key", |g| g["add"] = json!([])),
            ("an unknown entry key", |g| {
                g["terms"][0]["note"] = json!("x")
            }),
            ("a missing definition", |g| {
                g["terms"][0]
                    .as_object_mut()
                    .expect("an object")
                    .remove("definition");
            }),
            ("an unknown term kind", |g| {
                g["terms"][0]["kind"] = json!("system")
            }),
            ("an empty term", |g| g["terms"][0]["term"] = json!("")),
            ("an empty definition", |g| {
                g["terms"][0]["definition"] = json!("")
            }),
        ];
        for kind in GLOSSARY {
            for (name, mutate) in cases {
                let mut value = minimal_of(kind);
                value["glossary"]["terms"] =
                    json!([{ "term": "bee", "definition": "An App.", "kind": "project" }]);
                mutate(&mut value["glossary"]);
                let read = read_kind(kind, value);
                assert!(
                    matches!(
                        read,
                        Err(FrontmatterError::Data(_) | FrontmatterError::Empty { .. })
                    ),
                    "{kind:?} {name}: {read:?}"
                );
            }
        }
    }

    #[test]
    fn a_glossary_line_break_is_refused_in_a_stage_result() {
        let cases: [(&str, Mutation); 4] = [
            ("a multi-line definition", |g| {
                g["terms"][0]["definition"] = json!("An App.\nIt acts.")
            }),
            ("a carriage return in a term", |g| {
                g["terms"][0]["term"] = json!("bee\r")
            }),
            ("a carriage return in an alias", |g| {
                g["terms"][0]["aliases"] = json!(["the\rbee"])
            }),
            ("a carriage return in a removal", |g| {
                g["remove"] = json!(["steward\r"])
            }),
        ];
        for kind in GLOSSARY {
            for (name, mutate) in cases {
                let mut value = minimal_of(kind);
                value["glossary"]["terms"] =
                    json!([{ "term": "bee", "definition": "An App.", "kind": "project" }]);
                mutate(&mut value["glossary"]);
                let read = read_kind(kind, value);
                assert!(
                    matches!(&read, Err(FrontmatterError::LineBreak { at })
                        if at.starts_with("$.glossary.")),
                    "{kind:?} {name}: {read:?}"
                );
            }
        }
    }

    #[test]
    fn other_kinds_carry_no_glossary() {
        for kind in ArtefactKind::ALL {
            if GLOSSARY.contains(&kind) || !kind.has_frontmatter() || kind.is_data_only() {
                continue;
            }
            let read = read_kind(kind, minimal_of(kind)).expect("a minimal sample reads");
            assert_eq!(read.glossary(), None, "{kind:?}");
            let mut value = minimal_of(kind);
            value["glossary"] = json!({ "terms": [], "remove": [] });
            assert_eq!(
                read_kind(kind, value),
                Err(FrontmatterError::UnknownKey {
                    key: "glossary".to_owned()
                }),
                "{kind:?}"
            );
        }
    }

    /// The kinds that carry a related list; the decomposition last.
    const RELATED: [ArtefactKind; 4] = [
        ArtefactKind::Analysis,
        ArtefactKind::Design,
        ArtefactKind::Plan,
        ArtefactKind::Decomposition,
    ];

    /// Reads the minimal `kind` sample with a two-row related list, after `change`.
    fn related(
        kind: ArtefactKind,
        change: impl FnOnce(&mut Value),
    ) -> Result<KindFrontmatter, FrontmatterError> {
        let mut value = minimal_of(kind);
        value["related"] = json!([
            { "item": "#12", "relation": "depends_on", "evidence": "It needs the store." },
            { "item": "acme/tools#3", "relation": "overlaps", "evidence": "Same reader." }
        ]);
        change(&mut value);
        read_kind(kind, value)
    }

    #[test]
    fn each_related_kind_reads_its_rows() {
        for kind in RELATED {
            let read = related(kind, |_| {}).expect("the related list reads");
            let rows = read.related().expect("a related list");
            assert_eq!(
                rows,
                [
                    RelatedItem {
                        item: "#12".to_owned(),
                        relation: Relation::DependsOn,
                        evidence: "It needs the store.".to_owned(),
                    },
                    RelatedItem {
                        item: "acme/tools#3".to_owned(),
                        relation: Relation::Overlaps,
                        evidence: "Same reader.".to_owned(),
                    },
                ],
                "{kind:?}"
            );
        }
    }

    #[test]
    fn an_absent_or_null_related_list_reads_as_empty() {
        for kind in RELATED {
            let absent = related(kind, |value| {
                value.as_object_mut().expect("an object").remove("related");
            })
            .expect("an absent list reads");
            assert_eq!(absent.related(), Some(&[][..]), "{kind:?}");
            let null =
                related(kind, |value| value["related"] = Value::Null).expect("a null list reads");
            assert_eq!(null.related(), Some(&[][..]), "{kind:?}");
        }
    }

    #[test]
    fn a_related_row_missing_a_field_is_refused() {
        for kind in RELATED {
            for field in ["item", "relation", "evidence"] {
                let read = related(kind, |value| {
                    value["related"][1]
                        .as_object_mut()
                        .expect("an object")
                        .remove(field);
                });
                assert!(
                    matches!(read, Err(FrontmatterError::Data(_))),
                    "{kind:?} {field}: {read:?}"
                );
            }
        }
    }

    #[test]
    fn other_kinds_carry_no_related_list() {
        for kind in ArtefactKind::ALL {
            if RELATED.contains(&kind) || !kind.has_frontmatter() || kind.is_data_only() {
                continue;
            }
            let read = read_kind(kind, minimal_of(kind)).expect("a minimal sample reads");
            assert_eq!(read.related(), None, "{kind:?}");
            let mut value = minimal_of(kind);
            value["related"] = json!([]);
            assert_eq!(
                read_kind(kind, value),
                Err(FrontmatterError::UnknownKey {
                    key: "related".to_owned()
                }),
                "{kind:?}"
            );
        }
    }

    /// Reads the minimal analysis after `change`.
    fn analysis(change: impl FnOnce(&mut Value)) -> Result<KindFrontmatter, FrontmatterError> {
        let mut value = minimal_of(ArtefactKind::Analysis);
        change(&mut value);
        read_kind(ArtefactKind::Analysis, value)
    }

    #[test]
    fn an_analysis_reads_its_split_size_and_short_title() {
        let read = analysis(|value| {
            value["split"] = json!({
                "proposed": true,
                "reason": "components",
                "components": ["domain", "web"],
                "finding": "Two independent changes."
            });
            value["size"]["value"] = json!("2XL");
        })
        .expect("the analysis reads");
        let data = read.analysis().expect("analysis data");
        let split = data.split.as_ref().expect("a split");
        assert!(split.proposed);
        assert_eq!(split.reason, SplitReason::Components);
        assert_eq!(split.components, ["domain", "web"]);
        assert_eq!(split.finding, "Two independent changes.");
        let size = data.size.as_ref().expect("a size");
        assert_eq!(size.value, Size::Xxl);
        assert_eq!(size.reasons, ["One reader moves."]);
        assert_eq!(data.short_title.as_deref(), Some("Command line"));
        assert_eq!(read.related(), Some(&[][..]));
    }

    #[test]
    fn a_complete_or_needs_input_analysis_without_a_key_is_refused() {
        for status in ["complete", "needs_input"] {
            for key in ["split", "size", "short_title", "glossary"] {
                let missing = analysis(|value| {
                    value["status"] = json!(status);
                    value.as_object_mut().expect("an object").remove(key);
                });
                assert!(
                    matches!(missing, Err(FrontmatterError::Data(_))),
                    "{status} {key}: {missing:?}"
                );
                let null = analysis(|value| {
                    value["status"] = json!(status);
                    value[key] = Value::Null;
                });
                assert!(
                    matches!(null, Err(FrontmatterError::Data(_))),
                    "{status} {key}: {null:?}"
                );
            }
        }
    }

    #[test]
    fn a_failed_analysis_without_the_keys_reads() {
        let read = analysis(|value| {
            value["status"] = json!("failed");
            value["reason"] = json!("An input is missing.");
            let object = value.as_object_mut().expect("an object");
            for key in ["split", "size", "short_title", "glossary"] {
                object.remove(key);
            }
        })
        .expect("a failed analysis reads without the keys");
        let data = read.analysis().expect("analysis data");
        assert!(data.split.is_none() && data.size.is_none() && data.short_title.is_none());
    }

    #[test]
    fn absent_or_null_split_components_read_as_empty() {
        let absent = analysis(|value| {
            value["split"]
                .as_object_mut()
                .expect("an object")
                .remove("components");
        })
        .expect("absent components read");
        let null = analysis(|value| value["split"]["components"] = Value::Null)
            .expect("null components read");
        for read in [absent, null] {
            let split = read
                .analysis()
                .and_then(|data| data.split.as_ref())
                .expect("a split");
            assert!(split.components.is_empty());
        }
    }

    #[test]
    fn a_malformed_analysis_is_refused() {
        let cases: [(&str, Mutation); 12] = [
            ("a proposed split with reason none", |value| {
                value["split"]["proposed"] = json!(true);
                value["split"]["finding"] = json!("Two changes.");
            }),
            ("a proposed split with a blank finding", |value| {
                value["split"]["proposed"] = json!(true);
                value["split"]["reason"] = json!("other");
            }),
            ("an unknown split key", |value| {
                value["split"]["extra"] = json!(1);
            }),
            ("an unknown reason", |value| {
                value["split"]["reason"] = json!("size");
            }),
            ("a split without proposed", |value| {
                value["split"]
                    .as_object_mut()
                    .expect("an object")
                    .remove("proposed");
            }),
            ("a lower-case size", |value| {
                value["size"]["value"] = json!("m");
            }),
            ("an unknown size", |value| {
                value["size"]["value"] = json!("5XL");
            }),
            ("no size reasons", |value| {
                value["size"]["reasons"] = json!([]);
            }),
            ("absent size reasons", |value| {
                value["size"]
                    .as_object_mut()
                    .expect("an object")
                    .remove("reasons");
            }),
            ("four size reasons", |value| {
                value["size"]["reasons"] = json!(["a", "b", "c", "d"]);
            }),
            ("a blank size reason", |value| {
                value["size"]["reasons"] = json!(["a", ""]);
            }),
            ("a one-word short title", |value| {
                value["short_title"] = json!("Command");
            }),
        ];
        for (name, mutate) in cases {
            let read = analysis(mutate);
            assert!(
                matches!(read, Err(FrontmatterError::Data(_))),
                "{name}: {read:?}"
            );
        }
    }

    #[test]
    fn only_an_analysis_has_analysis_data() {
        for kind in ArtefactKind::ALL {
            if kind == ArtefactKind::Analysis || !kind.has_frontmatter() || kind.is_data_only() {
                continue;
            }
            let read = read_kind(kind, minimal_of(kind)).expect("a minimal sample reads");
            assert_eq!(read.analysis(), None, "{kind:?}");
        }
    }

    /// Reads the minimal plan after `change`.
    fn plan(change: impl FnOnce(&mut Value)) -> Result<KindFrontmatter, FrontmatterError> {
        let mut value = minimal_of(ArtefactKind::Plan);
        change(&mut value);
        read_kind(ArtefactKind::Plan, value)
    }

    #[test]
    fn a_plan_reads_its_footprint_and_size() {
        let read = plan(|_| {}).expect("the plan reads");
        let data = read.plan().expect("plan data");
        let footprint = data.footprint.as_ref().expect("a footprint");
        assert_eq!(footprint.files, ["crates/domain/src/plan.rs"]);
        assert_eq!(footprint.new_files, ["crates/domain/src/plan.rs"]);
        assert_eq!(
            (footprint.estimated_lines, footprint.production_lines),
            (120, 80)
        );
        assert_eq!(data.size.as_ref().map(|size| size.value), Some(Size::S));
        assert_eq!(read.related(), Some(&[][..]));
    }

    #[test]
    fn a_complete_or_needs_input_plan_without_a_key_is_refused() {
        for status in ["complete", "needs_input"] {
            for key in ["footprint", "size", "glossary"] {
                let missing = plan(|value| {
                    value["status"] = json!(status);
                    value.as_object_mut().expect("an object").remove(key);
                });
                assert!(
                    matches!(missing, Err(FrontmatterError::Data(_))),
                    "{status} {key}: {missing:?}"
                );
            }
        }
    }

    #[test]
    fn a_failed_plan_without_both_keys_reads() {
        let read = plan(|value| {
            value["status"] = json!("failed");
            value["reason"] = json!("An input is missing.");
            let object = value.as_object_mut().expect("an object");
            object.remove("footprint");
            object.remove("size");
            object.remove("glossary");
        })
        .expect("a failed plan reads without the keys");
        let data = read.plan().expect("plan data");
        assert!(data.footprint.is_none() && data.size.is_none());
    }

    #[test]
    fn a_failed_plan_with_a_bad_footprint_is_refused() {
        let read = plan(|value| {
            value["status"] = json!("failed");
            value["reason"] = json!("An input is missing.");
            value["footprint"]["files"] = json!([".mintswarm/job/outputs/plan.md"]);
            value["footprint"]["new_files"] = json!([]);
        });
        assert!(matches!(read, Err(FrontmatterError::Data(_))), "{read:?}");
    }

    #[test]
    fn a_malformed_plan_is_refused() {
        let cases: [(&str, Mutation); 7] = [
            ("empty files", |value| {
                value["footprint"]["files"] = json!([]);
            }),
            ("a new file outside files", |value| {
                value["footprint"]["new_files"] = json!(["README.md"]);
            }),
            ("production over estimated", |value| {
                value["footprint"]["production_lines"] = json!(200);
            }),
            ("an unknown footprint key", |value| {
                value["footprint"]["extra"] = json!(1);
            }),
            ("a string line count", |value| {
                value["footprint"]["estimated_lines"] = json!("120");
            }),
            ("a lower-case size", |value| {
                value["size"]["value"] = json!("s");
            }),
            ("four size reasons", |value| {
                value["size"]["reasons"] = json!(["a", "b", "c", "d"]);
            }),
        ];
        for (name, mutate) in cases {
            let read = plan(mutate);
            assert!(
                matches!(read, Err(FrontmatterError::Data(_))),
                "{name}: {read:?}"
            );
        }
    }

    #[test]
    fn only_a_plan_has_plan_data() {
        for kind in ArtefactKind::ALL {
            if kind == ArtefactKind::Plan || !kind.has_frontmatter() || kind.is_data_only() {
                continue;
            }
            let read = read_kind(kind, minimal_of(kind)).expect("a minimal sample reads");
            assert_eq!(read.plan(), None, "{kind:?}");
        }
    }

    #[test]
    fn read_kind_refuses_every_data_only_kind() {
        let data_only: Vec<ArtefactKind> = ArtefactKind::ALL
            .into_iter()
            .filter(|kind| kind.is_data_only())
            .collect();
        assert!(data_only.contains(&ArtefactKind::Result));
        for kind in data_only {
            let mut value = minimal();
            value["artefact"] = json!(kind.as_str());
            assert_eq!(
                read_kind(kind, value),
                Err(FrontmatterError::DataOnly { kind }),
                "{kind:?}"
            );
            assert_eq!(
                Frontmatter::<NoData>::from_value(kind, json!({ "status": "complete" })),
                Err(FrontmatterError::DataOnly { kind }),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn the_data_only_refusal_lists_the_kinds_a_stage_returns() {
        let message = FrontmatterError::DataOnly {
            kind: ArtefactKind::Result,
        }
        .to_string();
        let stage_kinds: Vec<&str> = ArtefactKind::ALL
            .into_iter()
            .filter(|kind| !kind.is_data_only())
            .map(ArtefactKind::as_str)
            .collect();
        assert!(
            message.ends_with(&format!("one of {}", stage_kinds.join(" | "))),
            "{message}"
        );
        assert!(message.starts_with("a result document"), "{message}");
    }

    #[test]
    fn no_data_only_kind_lacks_a_reader() {
        for kind in ArtefactKind::ALL
            .into_iter()
            .filter(|kind| kind.is_data_only())
        {
            assert!(
                !matches!(
                    super::read_data(kind, json!({})),
                    Err(FrontmatterError::NoDataReader { .. })
                ),
                "{kind:?}"
            );
        }
    }

    #[test]
    fn decision_is_refused_by_read_kind() {
        let mut value = minimal();
        value["artefact"] = json!("decision");
        assert_eq!(
            read_kind(ArtefactKind::Decision, value),
            Err(FrontmatterError::NoFrontmatter {
                kind: ArtefactKind::Decision
            })
        );
    }

    /// The required list of the review loop's kinds: `findings`, `responses` or `verification`.
    fn list_key(kind: ArtefactKind) -> Option<&'static str> {
        match kind {
            ArtefactKind::Review => Some("findings"),
            ArtefactKind::Address => Some("responses"),
            ArtefactKind::Handoff => Some("verification"),
            _ => None,
        }
    }

    const LOOP_KINDS: [ArtefactKind; 3] = [
        ArtefactKind::Review,
        ArtefactKind::Address,
        ArtefactKind::Handoff,
    ];

    /// Reads the minimal `kind` sample after `change`.
    fn looped(
        kind: ArtefactKind,
        change: impl FnOnce(&mut Value),
    ) -> Result<KindFrontmatter, FrontmatterError> {
        let mut value = minimal_of(kind);
        change(&mut value);
        read_kind(kind, value)
    }

    #[test]
    fn a_review_reads_its_findings() {
        let read = looped(ArtefactKind::Review, |value| {
            value["findings"] = json!([{
                "id": "F1",
                "severity": "major",
                "location": "crates/domain/src/review.rs:10",
                "claim": "A claim.",
                "evidence": "Some evidence.",
                "suggested_fix": "A fix."
            }]);
        })
        .expect("the review reads");
        let findings = read.findings().expect("findings");
        assert_eq!(findings.len(), 1);
        assert_eq!(findings[0].severity, Severity::Major);
    }

    #[test]
    fn an_address_round_reads_its_responses() {
        let read = looped(ArtefactKind::Address, |value| {
            value["responses"] = json!([
                { "finding": "F1", "response": "fixed", "commit": "abc1234", "detail": "Fixed." },
                { "finding": "F2", "response": "fixed", "detail": "Fixed." },
                { "finding": "F3", "response": "disputed", "detail": "It holds." }
            ]);
        })
        .expect("the address round reads");
        let responses = read.responses().expect("responses");
        assert_eq!(responses[0].commit.as_deref(), Some("abc1234"));
        assert_eq!(responses[1].commit, None);
        assert_eq!(responses[2].response, Response::Disputed);
    }

    #[test]
    fn a_handoff_reads_its_verification() {
        let read = looped(ArtefactKind::Handoff, |value| {
            value["verification"] = json!([{ "criterion": "It reads.", "evidence": "A test." }]);
        })
        .expect("the handoff reads");
        assert_eq!(read.verification().map(<[_]>::len), Some(1));
    }

    #[test]
    fn an_absent_or_null_loop_list_is_refused_unless_failed() {
        for kind in LOOP_KINDS {
            let key = list_key(kind).expect("a loop kind has a list");
            for status in ["complete", "needs_input"] {
                let absent = looped(kind, |value| {
                    value["status"] = json!(status);
                    value.as_object_mut().expect("an object").remove(key);
                });
                assert!(
                    matches!(absent, Err(FrontmatterError::Data(_))),
                    "{kind:?} {status}: {absent:?}"
                );
                let null = looped(kind, |value| {
                    value["status"] = json!(status);
                    value[key] = Value::Null;
                });
                assert!(
                    matches!(null, Err(FrontmatterError::Data(_))),
                    "{kind:?} {status}: {null:?}"
                );
            }
            let failed = looped(kind, |value| {
                value["status"] = json!("failed");
                value["reason"] = json!("An input is missing.");
                value.as_object_mut().expect("an object").remove(key);
            })
            .expect("a failed reply reads without its list");
            assert_eq!(failed.status(), StageStatus::Failed);
        }
    }

    #[test]
    fn malformed_loop_data_is_refused() {
        let finding = json!({
            "id": "F1",
            "severity": "nit",
            "location": "a.rs",
            "claim": "A claim.",
            "evidence": "Evidence.",
            "suggested_fix": "A fix."
        });
        let mut critical = finding.clone();
        critical["severity"] = json!("critical");
        let cases = [
            (ArtefactKind::Review, "findings", json!([critical])),
            (
                ArtefactKind::Review,
                "findings",
                json!([finding.clone(), finding]),
            ),
            (
                ArtefactKind::Address,
                "responses",
                json!([{ "finding": "F1", "response": "maybe", "detail": "Hm." }]),
            ),
            (
                ArtefactKind::Address,
                "responses",
                json!([{ "finding": "F1", "response": "disputed", "detail": "" }]),
            ),
            (
                ArtefactKind::Handoff,
                "verification",
                json!([{ "criterion": "", "evidence": "A test." }]),
            ),
            (
                ArtefactKind::Handoff,
                "verification",
                json!([{ "criterion": "It reads.", "evidence": "A test.", "extra": 1 }]),
            ),
        ];
        for (kind, key, list) in cases {
            let read = looped(kind, |value| value[key] = list.clone());
            assert!(
                matches!(read, Err(FrontmatterError::Data(_))),
                "{kind:?} {list}: {read:?}"
            );
        }
    }

    #[test]
    fn a_merge_triage_reads_its_verdict_and_points() {
        let read = judged(ArtefactKind::MergeTriage, |value| {
            value["verdict"] = json!("investigate");
            value["points"] = json!([{
                "id": "P1",
                "location": "crates/domain/src/review.rs:10",
                "concern": "The resolution drops a check."
            }]);
        })
        .expect("the merge triage reads");
        let data = read.merge_triage().expect("merge triage data");
        assert_eq!(data.verdict, Some(MergeTriageVerdict::Investigate));
        let points = data.points.as_deref().expect("points");
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].id, "P1");
        assert_eq!(points[0].concern, "The resolution drops a check.");
    }

    #[test]
    fn malformed_merge_triage_data_is_refused() {
        let point = json!({ "id": "P1", "location": "a.rs", "concern": "A concern." });
        let cases: [(&str, Value, Value); 5] = [
            (
                "a clean triage with a point",
                json!("clean"),
                json!([point.clone()]),
            ),
            (
                "an investigate triage with no point",
                json!("investigate"),
                json!([]),
            ),
            ("an unknown verdict", json!("maybe"), json!([])),
            (
                "a repeated point",
                json!("investigate"),
                json!([point.clone(), point]),
            ),
            (
                "a point with an extra key",
                json!("investigate"),
                json!([{ "id": "P1", "location": "a.rs", "concern": "A concern.", "x": 1 }]),
            ),
        ];
        for (name, verdict, points) in cases {
            let read = judged(ArtefactKind::MergeTriage, |value| {
                value["verdict"] = verdict.clone();
                value["points"] = points.clone();
            });
            assert!(
                matches!(read, Err(FrontmatterError::Data(_))),
                "{name}: {read:?}"
            );
        }
        let absent = judged(ArtefactKind::MergeTriage, |value| {
            value.as_object_mut().expect("an object").remove("verdict");
        });
        assert!(
            matches!(absent, Err(FrontmatterError::Data(_))),
            "{absent:?}"
        );
        judged(ArtefactKind::MergeTriage, |value| {
            value["status"] = json!("failed");
            value["reason"] = json!("An input is missing.");
            let object = value.as_object_mut().expect("an object");
            object.remove("verdict");
            object.remove("points");
        })
        .expect("a failed merge triage reads without its data");
    }

    #[test]
    fn a_memory_assessment_reads_its_score_its_reason_and_lists() {
        let read = judged(ArtefactKind::MemoryAssessment, |value| {
            value["score"] = json!(-40);
            value["hard_triggers"] = json!(["secret"]);
            value["supersedes"] = json!(["stage/implement/gates.md"]);
            value["conflicts_with"] = json!(null);
        })
        .expect("the memory assessment reads");
        let data = read.memory_assessment().expect("memory assessment data");
        assert_eq!(data.score, Some(-40));
        assert_eq!(
            data.score_reason.as_deref(),
            Some("A lesson about the gates.")
        );
        assert_eq!(data.hard_triggers, ["secret"]);
        assert_eq!(data.supersedes, ["stage/implement/gates.md"]);
        assert!(data.conflicts_with.is_empty());
        assert_eq!(read.kind(), ArtefactKind::MemoryAssessment);
    }

    #[test]
    fn read_kind_refuses_what_the_memory_assessment_data_refuses() {
        type Case = (&'static str, fn(&mut Value));
        let cases: [Case; 3] = [
            ("no score", |value| {
                value.as_object_mut().expect("an object").remove("score");
            }),
            ("no score reason", |value| {
                value
                    .as_object_mut()
                    .expect("an object")
                    .remove("score_reason");
            }),
            ("a score of 101", |value| value["score"] = json!(101)),
        ];
        for (name, change) in cases {
            let read = judged(ArtefactKind::MemoryAssessment, change);
            assert!(
                matches!(read, Err(FrontmatterError::Data(_))),
                "{name}: {read:?}"
            );
        }
        judged(ArtefactKind::MemoryAssessment, |value| {
            value["status"] = json!("failed");
            value["reason"] = json!("An input is missing.");
            let object = value.as_object_mut().expect("an object");
            object.remove("score");
            object.remove("score_reason");
        })
        .expect("a failed memory assessment reads without its score");
    }

    #[test]
    fn an_external_triage_reads_its_verdict_and_points() {
        let read = judged(ArtefactKind::ExternalTriage, |value| {
            value["verdict"] = json!("decline");
            value["points"] = json!([{
                "id": "P1",
                "location": ".github/workflows/ci.yaml:12",
                "concern": "The workflow sends a secret to a new host.",
                "fix": "Drop the step that posts the token."
            }]);
        })
        .expect("the external triage reads");
        let data = read.external_triage().expect("external triage data");
        assert_eq!(data.verdict, Some(ExternalTriageVerdict::Decline));
        let points = data.points.as_deref().expect("points");
        assert_eq!(points.len(), 1);
        assert_eq!(points[0].id, "P1");
        assert_eq!(points[0].fix, "Drop the step that posts the token.");
    }

    #[test]
    fn read_kind_refuses_a_clean_external_triage_with_a_point() {
        let mut value = minimal_of(ArtefactKind::ExternalTriage);
        value["points"] = json!([{
            "id": "P1",
            "location": "src/lib.rs",
            "concern": "A concern.",
            "fix": "A fix."
        }]);
        let read = read_kind(ArtefactKind::ExternalTriage, value);
        assert!(matches!(read, Err(FrontmatterError::Data(_))), "{read:?}");
    }

    #[test]
    fn malformed_external_triage_data_is_refused() {
        let point = json!({
            "id": "P1",
            "location": "a.rs",
            "concern": "A concern.",
            "fix": "A fix."
        });
        let cases: [(&str, Value, Value); 6] = [
            (
                "a clean triage with a point",
                json!("clean"),
                json!([point.clone()]),
            ),
            (
                "a declining triage with no point",
                json!("decline"),
                json!([]),
            ),
            ("an unknown verdict", json!("maybe"), json!([])),
            (
                "a repeated point",
                json!("decline"),
                json!([point.clone(), point]),
            ),
            (
                "a point without a fix",
                json!("decline"),
                json!([{ "id": "P1", "location": "a.rs", "concern": "A concern." }]),
            ),
            (
                "a point with an extra key",
                json!("decline"),
                json!([{
                    "id": "P1",
                    "location": "a.rs",
                    "concern": "A concern.",
                    "fix": "A fix.",
                    "x": 1
                }]),
            ),
        ];
        for (name, verdict, points) in cases {
            let read = judged(ArtefactKind::ExternalTriage, |value| {
                value["verdict"] = verdict.clone();
                value["points"] = points.clone();
            });
            assert!(
                matches!(read, Err(FrontmatterError::Data(_))),
                "{name}: {read:?}"
            );
        }
        let absent = judged(ArtefactKind::ExternalTriage, |value| {
            value.as_object_mut().expect("an object").remove("verdict");
        });
        assert!(
            matches!(absent, Err(FrontmatterError::Data(_))),
            "{absent:?}"
        );
        judged(ArtefactKind::ExternalTriage, |value| {
            value["status"] = json!("failed");
            value["reason"] = json!("An input is missing.");
            let object = value.as_object_mut().expect("an object");
            object.remove("verdict");
            object.remove("points");
        })
        .expect("a failed external triage reads without its data");
    }

    #[test]
    fn only_the_loop_kinds_have_loop_lists() {
        for kind in ArtefactKind::ALL {
            if !kind.has_frontmatter() || kind.is_data_only() {
                continue;
            }
            let read = read_kind(kind, minimal_of(kind)).expect("a minimal sample reads");
            assert_eq!(
                read.findings().is_some(),
                kind == ArtefactKind::Review,
                "{kind:?}"
            );
            assert_eq!(
                read.responses().is_some(),
                kind == ArtefactKind::Address,
                "{kind:?}"
            );
            assert_eq!(
                read.verification().is_some(),
                kind == ArtefactKind::Handoff,
                "{kind:?}"
            );
        }
    }
}

#[cfg(test)]
mod rule_tests {
    use serde_json::{Value, json};

    use mintswarm_domain::artefact::ArtefactKind;
    use mintswarm_domain::test_fixtures::{RulesData, fixture_rules};

    use super::{Frontmatter, FrontmatterError, read_with_rules};

    const RULES: &str = "mintswarm.domain.fixtures.RulesData";
    const CHANGED: &str = "mintswarm.domain.fixtures.RulesDataChanged";

    /// A plan frontmatter with the fixture's data keys, every rule kept, after `change`.
    fn sample(change: impl FnOnce(&mut Value)) -> Value {
        let mut value = json!({
            "status": "complete",
            "artefact": "plan",
            "reason": "",
            "title": "a title",
            "summary": "a summary",
            "body": "a body",
            "tags": ["a"],
            "items": [{ "text": "an item" }],
            "note": "",
            "lead": { "text": "a lead" },
        });
        change(&mut value);
        value
    }

    /// Reads `value` under the plan kind with the fixture message `message`'s rules.
    fn read(value: Value, message: &str) -> Result<Frontmatter<RulesData>, FrontmatterError> {
        let rules = fixture_rules(message).expect("the fixture message has rules");
        read_with_rules(ArtefactKind::Plan, value, Some(rules))
    }

    #[test]
    fn a_sample_keeping_every_rule_reads() {
        let read = read(sample(|_| {}), RULES).expect("the sample reads");
        assert_eq!(
            read.data.lead.map(|lead| lead.text).as_deref(),
            Some("a lead")
        );
        let read = read_absent(&["tags", "items", "note"]);
        assert!(read.data.tags.is_empty() && read.data.items.is_empty());
    }

    /// The sample without `keys`, read with the fixture `RulesData` rules.
    fn read_absent(keys: &[&str]) -> Frontmatter<RulesData> {
        let value = sample(|value| {
            for key in keys {
                value.as_object_mut().map(|object| object.remove(*key));
            }
        });
        read(value, RULES).expect("absent never-null lists and an absent note read")
    }

    #[test]
    fn a_multi_line_text_and_multiline_key_read() {
        let value = sample(|value| {
            value["body"] = json!("two\nlines");
            value["note"] = json!("also\r\ntwo");
            value["items"][0]["text"] = json!("nested\nlines");
        });
        let read = read(value, RULES).expect("text and multiline span lines");
        assert_eq!(read.data.body, "two\nlines");
    }

    #[test]
    fn an_empty_text_or_line_is_refused() {
        for (key, path) in [("body", "$.body"), ("summary", "$.summary")] {
            let value = sample(|value| value[key] = json!(""));
            assert!(
                matches!(read(value, RULES), Err(FrontmatterError::Empty { at }) if at == path),
                "{key}"
            );
        }
        let value = sample(|value| value["items"][0]["text"] = json!(""));
        assert!(matches!(
            read(value, RULES),
            Err(FrontmatterError::Empty { at }) if at == "$.items[0].text"
        ));
    }

    #[test]
    fn a_line_feed_in_a_line_or_a_default_string_is_refused() {
        for key in ["summary", "title"] {
            let value = sample(|value| value[key] = json!("two\nlines"));
            assert!(
                matches!(read(value, RULES), Err(FrontmatterError::LineBreak { .. })),
                "{key}"
            );
        }
    }

    #[test]
    fn null_for_a_never_null_list_or_a_present_field_is_refused() {
        for key in ["tags", "items", "lead"] {
            let value = sample(|value| value[key] = Value::Null);
            assert!(
                matches!(read(value, RULES), Err(FrontmatterError::Null { at }) if at == format!("$.{key}")),
                "{key}"
            );
        }
        let value = sample(|value| value["note"] = Value::Null);
        read(value, RULES).expect("a null note reads");
    }

    #[test]
    fn an_absent_present_field_is_refused() {
        let value = sample(|value| {
            value.as_object_mut().map(|object| object.remove("lead"));
        });
        assert!(matches!(
            read(value, RULES),
            Err(FrontmatterError::Absent { at }) if at == "$.lead"
        ));
    }

    #[test]
    fn a_line_break_in_a_header_key_is_still_refused() {
        let value = sample(|value| value["reason"] = json!("two\nlines"));
        assert!(matches!(
            read(value, RULES),
            Err(FrontmatterError::LineBreak { at }) if at == "$.reason"
        ));
    }

    #[test]
    fn the_changed_rule_changes_the_answer() {
        let value = sample(|value| value["body"] = json!("two\nlines"));
        read(value.clone(), RULES).expect("a text body spans lines");
        assert!(matches!(
            read(value, CHANGED),
            Err(FrontmatterError::LineBreak { at }) if at == "$.body"
        ));
    }
}
