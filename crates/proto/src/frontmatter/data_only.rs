//! The reader of a data-only kind's document: its data message alone, with no stage-result
//! header. [`read_data`] reads it for a kind the caller supplies, since the document names none,
//! into [`DataFrontmatter`], one variant per data-only kind. [`read_data_beside_header`] reads the
//! same data from a frontmatter that may hold the header's keys beside it.
//!
//! It applies the data message's generated rule table, [`mintswarm_domain::artefact::message_rules`], as
//! [`read_kind`](super::read_kind) applies it to a kind's data keys, and refuses any key that is
//! not a field of the variant's type, as serde derive names them, or, for the generated
//! `QuestionsData` and `AssumptionsData`, as their descriptors name them.

use mintswarm_domain::access_request::AccessRequestData;
use mintswarm_domain::action_result::ResultData;
use mintswarm_domain::analysis::AnalysisData;
use mintswarm_domain::approval_data::{ApprovalPackageData, ApprovalRecordData};
use mintswarm_domain::artefact::ArtefactKind;
use mintswarm_domain::assessment::VerdictData;
use mintswarm_domain::decomposition::DecompositionData;
use mintswarm_domain::design::DesignData;
use mintswarm_domain::feedback_kinds::{ReviewResultData, SteerData};
use mintswarm_domain::gate_report::GateReportData;
use mintswarm_domain::glossary::Changes;
use mintswarm_domain::landing_kinds::{CandidateData, PrRefData, RefusalData};
use mintswarm_domain::plan::PlanData;
use mintswarm_domain::record_kinds::{FloorRecordData, TicketRefsData};
use mintswarm_domain::review::{AddressData, finding_ids_problem};
use prost::{Message, Name};
use serde::de::DeserializeOwned;
use serde_json::{Map, Value};

use super::{
    FrontmatterError, check_object, descriptor, is_header_key, questions_unknown_key,
    required_present, safety_verdicts_usable, struct_fields,
};
use crate::runner::v1::{AssumptionsData, QuestionKind, QuestionsData};
use crate::serde_naming::{self, Read};

/// A data-only kind's document, read as the type its data needs: one variant per data-only kind.
#[derive(Clone, Debug, PartialEq)]
pub enum DataFrontmatter {
    /// A `result`: the status, outcome and artefacts an action returns.
    Result(ResultData),
    /// A `questions`: a stage's questions, each of any kind.
    Questions(QuestionsData),
    /// An `assumptions`: the assumptions a stage went ahead with, each of kind `assumption`.
    Assumptions(AssumptionsData),
    /// An `access_request`: an agent's request for access it lacks.
    AccessRequest(AccessRequestData),
    /// A `gate_report`: one gate round's verdict, counts and per-gate outcomes.
    GateReport(GateReportData),
    /// A `verdict`: an assessment envelope and its safety verdicts, bound to the revision it
    /// judged.
    Verdict(VerdictData),
    /// An `approval_record`: the keeper's record of the answer to a human action.
    ApprovalRecord(ApprovalRecordData),
    /// An `approval_package`: the text that asks for an approval and the digests it binds.
    ApprovalPackage(ApprovalPackageData),
    /// A `candidate`: the landing candidate, what may merge.
    Candidate(CandidateData),
    /// A `pr_ref`: an opened pull request and the run that opened it.
    PrRef(PrRefData),
    /// A `refusal`: why a pull request could not land.
    Refusal(RefusalData),
    /// A `steer`: a person's feedback and where, when and by whom it was given.
    Steer(SteerData),
    /// A `review_result`: a review's verdict and the findings still open.
    ReviewResult(ReviewResultData),
    /// A `floor_record`: a floor's outcome, its counts and each rule hit.
    FloorRecord(FloorRecordData),
    /// A `ticket_refs`: the tickets filed and whether filing was partial.
    TicketRefs(TicketRefsData),
    /// A `plan_data`: a plan's related items, footprint, size and glossary changes.
    PlanData(PlanData),
    /// An `analysis_data`: an analysis's related items, split, size, short title and glossary
    /// changes.
    AnalysisData(AnalysisData),
    /// A `decomposition_data`: a decomposition's children and related items.
    DecompositionData(DecompositionData),
    /// A `glossary_changes`: the glossary entries to add or replace and the terms to remove.
    GlossaryChanges(Changes),
    /// A `design_data`: a design's related items and glossary changes.
    DesignData(DesignData),
    /// An `address_data`: an address round's responses to a review's findings.
    AddressData(AddressData),
}

impl DataFrontmatter {
    /// The kind the document was read for.
    pub const fn kind(&self) -> ArtefactKind {
        match self {
            Self::Result(_) => ArtefactKind::Result,
            Self::Questions(_) => ArtefactKind::Questions,
            Self::Assumptions(_) => ArtefactKind::Assumptions,
            Self::AccessRequest(_) => ArtefactKind::AccessRequest,
            Self::GateReport(_) => ArtefactKind::GateReport,
            Self::Verdict(_) => ArtefactKind::Verdict,
            Self::ApprovalRecord(_) => ArtefactKind::ApprovalRecord,
            Self::ApprovalPackage(_) => ArtefactKind::ApprovalPackage,
            Self::Candidate(_) => ArtefactKind::Candidate,
            Self::PrRef(_) => ArtefactKind::PrRef,
            Self::Refusal(_) => ArtefactKind::Refusal,
            Self::Steer(_) => ArtefactKind::Steer,
            Self::ReviewResult(_) => ArtefactKind::ReviewResult,
            Self::FloorRecord(_) => ArtefactKind::FloorRecord,
            Self::TicketRefs(_) => ArtefactKind::TicketRefs,
            Self::PlanData(_) => ArtefactKind::PlanData,
            Self::AnalysisData(_) => ArtefactKind::AnalysisData,
            Self::DecompositionData(_) => ArtefactKind::DecompositionData,
            Self::GlossaryChanges(_) => ArtefactKind::GlossaryChanges,
            Self::DesignData(_) => ArtefactKind::DesignData,
            Self::AddressData(_) => ArtefactKind::AddressData,
        }
    }
}

/// Reads `value` as the document of the data-only `kind`.
///
/// # Errors
///
/// In this order: [`FrontmatterError::NotDataOnly`] for a kind that is not data-only,
/// [`FrontmatterError::NoDataReader`] for a data-only kind no arm here reads, whatever the value,
/// [`FrontmatterError::NotMapping`], then the first breach of the string and null rules of the
/// kind's data message, as [`Frontmatter::from_value`](super::Frontmatter::from_value) checks
/// them, [`FrontmatterError::UnknownKey`] for the first key that is no field of the data type,
/// then, for `questions` and `assumptions`, for the first key inside the list that is no field of
/// a question or its parts, named by its path such as `$.questions[0].extra`, and
/// [`FrontmatterError::Data`] when the data does not deserialise, when an `assumptions` item's
/// kind is not `assumption`, when a `verdict`'s safety verdict has no subject, a blank subject or
/// a blank reason, when a `review_result` finding's id is blank or given twice, or when
/// a `plan_data`, an `analysis_data`, a `design_data` or an `address_data` breaks what
/// [`PlanData::problem`], [`AnalysisData::problem`], [`DesignData::problem`] or
/// [`AddressData::problem`] refuses for a reply that is not `failed`: a missing footprint, split,
/// size, short title, glossary or list of responses, a bad size name or reason count, a bad short
/// title, a bad footprint path or a finding answered twice among them, or a `glossary_changes` that [`Changes::problem`] refuses, an entry
/// with an empty definition. The deserialisation refuses, among others, an unknown key nested in
/// a `verdict`'s envelope, doubts or safety verdicts, in an `approval_package`'s bindings, in a `review_result`'s
/// findings, in a `plan_data`'s footprint, in an `analysis_data`'s split, in a
/// `decomposition_data`'s children, in a `design_data`'s related items, in an `address_data`'s
/// responses or in a `glossary_changes` entry, a `glossary_changes` entry
/// without its `term`, `definition` or `kind`, or with a `kind` that is neither `domain` nor
/// `project`, a `verdict` band that is none of the five band identifiers, a `verdict` safety
/// verdict's result that is neither `safe` nor `unsafe`, an
/// `approval_record` mode that is none of the four approval modes, a `refusal` kind that is none
/// of the three refusal kinds, a `0` in a `candidate`'s `pr`, a `pr_ref`'s `number`, a
/// `ticket_refs` ticket's `number` or a `decomposition_data` child's `existing`, a
/// `review_result` verdict that is neither `pass` nor `changes_required`, a `steer` kind or via
/// that is none of its values, and a `floor_record` outcome that is neither `clean` nor `hit`. A
/// `decomposition_data` without its `children`, or with them `null`, breaks the null rules.
pub fn read_data(kind: ArtefactKind, value: Value) -> Result<DataFrontmatter, FrontmatterError> {
    /// Reads a checked object as one data-only kind's variant.
    type Reader = fn(Map<String, Value>) -> Result<DataFrontmatter, FrontmatterError>;
    if !kind.is_data_only() {
        return Err(FrontmatterError::NotDataOnly { kind });
    }
    let reader: Reader = match kind {
        // Each data-only kind adds an arm here, beside a `DataFrontmatter` variant holding its
        // data type.
        ArtefactKind::Result => |object| read_object(object).map(DataFrontmatter::Result),
        ArtefactKind::Questions => {
            |object| read_list(object, "questions").map(DataFrontmatter::Questions)
        }
        ArtefactKind::Assumptions => |object| {
            let data: AssumptionsData = read_list(object, "assumptions")?;
            match data
                .assumptions
                .iter()
                .find(|item| item.kind() != QuestionKind::Assumption)
            {
                Some(item) => Err(FrontmatterError::Data(format!(
                    "assumptions item {} has kind {}, not assumption",
                    item.id,
                    kind_name(item.kind())
                ))),
                None => Ok(DataFrontmatter::Assumptions(data)),
            }
        },
        ArtefactKind::AccessRequest => {
            |object| read_object(object).map(DataFrontmatter::AccessRequest)
        }
        ArtefactKind::GateReport => |object| read_object(object).map(DataFrontmatter::GateReport),
        ArtefactKind::Verdict => |object| {
            let data: VerdictData = read_object(object)?;
            safety_verdicts_usable(&data.safety_verdicts)?;
            Ok(DataFrontmatter::Verdict(data))
        },
        ArtefactKind::ApprovalRecord => {
            |object| read_object(object).map(DataFrontmatter::ApprovalRecord)
        }
        ArtefactKind::ApprovalPackage => {
            |object| read_object(object).map(DataFrontmatter::ApprovalPackage)
        }
        ArtefactKind::Candidate => |object| read_object(object).map(DataFrontmatter::Candidate),
        ArtefactKind::PrRef => |object| read_object(object).map(DataFrontmatter::PrRef),
        ArtefactKind::Refusal => |object| read_object(object).map(DataFrontmatter::Refusal),
        ArtefactKind::Steer => |object| read_object(object).map(DataFrontmatter::Steer),
        ArtefactKind::ReviewResult => |object| {
            let data: ReviewResultData = read_object(object)?;
            match finding_ids_problem(&data.findings) {
                Some(problem) => Err(FrontmatterError::Data(problem)),
                None => Ok(DataFrontmatter::ReviewResult(data)),
            }
        },
        ArtefactKind::FloorRecord => |object| read_object(object).map(DataFrontmatter::FloorRecord),
        ArtefactKind::TicketRefs => |object| read_object(object).map(DataFrontmatter::TicketRefs),
        ArtefactKind::PlanData => |object| {
            let data: PlanData = read_object(object)?;
            match data.problem(false) {
                Some(problem) => Err(FrontmatterError::Data(problem)),
                None => Ok(DataFrontmatter::PlanData(data)),
            }
        },
        ArtefactKind::AnalysisData => |object| {
            let data: AnalysisData = read_object(object)?;
            match data.problem(false) {
                Some(problem) => Err(FrontmatterError::Data(problem)),
                None => Ok(DataFrontmatter::AnalysisData(data)),
            }
        },
        ArtefactKind::DecompositionData => {
            |object| read_object(object).map(DataFrontmatter::DecompositionData)
        }
        ArtefactKind::GlossaryChanges => |object| {
            let data: Changes = read_object(object)?;
            match data.problem() {
                Some(problem) => Err(FrontmatterError::Data(problem)),
                None => Ok(DataFrontmatter::GlossaryChanges(data)),
            }
        },
        ArtefactKind::DesignData => |object| {
            let data: DesignData = read_object(object)?;
            match data.problem(false) {
                Some(problem) => Err(FrontmatterError::Data(problem)),
                None => Ok(DataFrontmatter::DesignData(data)),
            }
        },
        ArtefactKind::AddressData => |object| {
            let data: AddressData = read_object(object)?;
            match data.problem(false) {
                Some(problem) => Err(FrontmatterError::Data(problem)),
                None => Ok(DataFrontmatter::AddressData(data)),
            }
        },
        _ => return Err(FrontmatterError::NoDataReader { kind }),
    };
    let Value::Object(object) = value else {
        return Err(FrontmatterError::NotMapping);
    };
    check_object(
        &object,
        kind.data_message()
            .and_then(mintswarm_domain::artefact::message_rules),
        "$",
    )?;
    reader(object)
}

/// Reads `value` as the data of the data-only `kind`, from a frontmatter that may hold the
/// header's keys beside it, as a document of a custom kind does. Each of the
/// [`header_keys`](super::header_keys) is dropped, except one the kind's data message has itself, such as a
/// `gate_report`'s `commit`; [`read_data`] then reads the rest, so any other unknown key is
/// refused.
///
/// # Errors
///
/// As [`read_data`].
pub fn read_data_beside_header(
    kind: ArtefactKind,
    mut value: Value,
) -> Result<DataFrontmatter, FrontmatterError> {
    if let Value::Object(object) = &mut value {
        let fields = kind
            .data_message()
            .and_then(mintswarm_domain::artefact::message_rules)
            .map_or(&[][..], |rules| rules.fields);
        object.retain(|key, _| !is_header_key(key) || fields.iter().any(|field| field.name == key));
    }
    read_data(kind, value)
}

/// The serde name of a question's `kind`, as a document writes it.
const fn kind_name(kind: QuestionKind) -> &'static str {
    match kind {
        QuestionKind::Unspecified => "unspecified",
        QuestionKind::MustDecide => "must_decide",
        QuestionKind::Recommended => "recommended",
        QuestionKind::Assumption => "assumption",
    }
}

/// Reads `object` as the generated `D`, whose one field `key` is a list of questions: refuses
/// first a key that is no field of `D`, then a key inside the list that is no field of a question
/// or its parts, then a required key of a question or its parts that is absent or `null`, and
/// then what [`serde_naming::from_value`] refuses.
fn read_list<D: Message + Name + Default>(
    object: Map<String, Value>,
    key: &str,
) -> Result<D, FrontmatterError> {
    let message = descriptor::<D>();
    if let Some(unknown) = object
        .keys()
        .find(|name| message.get_field_by_name(name).is_none())
    {
        return Err(FrontmatterError::UnknownKey {
            key: unknown.clone(),
        });
    }
    if let Some(list) = object.get(key) {
        questions_unknown_key(list, &format!("$.{key}"))?;
    }
    let value = Value::Object(object);
    required_present(&value, &message, &[], "$").map_err(FrontmatterError::Data)?;
    serde_naming::from_value(&value, Read::Strict)
        .map_err(|error| FrontmatterError::Data(error.to_string()))
}

/// Reads `object` as `D`, refusing first a key that is no field of `D`.
fn read_object<D: DeserializeOwned>(object: Map<String, Value>) -> Result<D, FrontmatterError> {
    known_keys::<D>(&object)?;
    deserialise(object)
}

/// Refuses the first key of `object` that is no field of `D`.
fn known_keys<D: DeserializeOwned>(object: &Map<String, Value>) -> Result<(), FrontmatterError> {
    let names = struct_fields::<D>().ok_or(FrontmatterError::DataNotAStruct)?;
    match object.keys().find(|key| !names.contains(&key.as_str())) {
        Some(key) => Err(FrontmatterError::UnknownKey { key: key.clone() }),
        None => Ok(()),
    }
}

/// Deserialises `object` as `D`.
fn deserialise<D: DeserializeOwned>(object: Map<String, Value>) -> Result<D, FrontmatterError> {
    serde_json::from_value(Value::Object(object))
        .map_err(|error| FrontmatterError::Data(error.to_string()))
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use mintswarm_domain::access_request::AccessRequestData;
    use mintswarm_domain::action_result::{ResultArtefact, ResultData, ResultStatus};
    use mintswarm_domain::artefact::ArtefactKind;
    use mintswarm_domain::gate_report::{
        GateReportData, GateReportEntry, GateReportStatus, GateReportVerdict,
    };

    use super::{DataFrontmatter, read_data, read_data_beside_header};
    use crate::frontmatter::FrontmatterError;
    use crate::runner::v1::{
        AssumptionsData, Question, QuestionKind, QuestionOption, QuestionRecommendation,
        QuestionShape, QuestionsData,
    };

    fn result(value: Value) -> Result<DataFrontmatter, FrontmatterError> {
        read_data(ArtefactKind::Result, value)
    }

    #[test]
    fn a_complete_result_with_an_outcome_reads() {
        let read = result(json!({
            "status": "complete",
            "outcome": "change",
            "artefacts": [{ "kind": "plan", "name": "plan" }],
        }))
        .expect("a complete result reads");
        assert_eq!(read.kind(), ArtefactKind::Result);
        assert_eq!(
            read,
            DataFrontmatter::Result(ResultData {
                status: ResultStatus::Complete,
                outcome: Some("change".to_owned()),
                artefacts: vec![ResultArtefact {
                    kind: "plan".to_owned(),
                    name: "plan".to_owned(),
                }],
            })
        );
    }

    #[test]
    fn a_suspended_result_without_an_outcome_reads() {
        let read = result(json!({ "status": "suspended" })).expect("a suspended result reads");
        assert_eq!(
            read,
            DataFrontmatter::Result(ResultData {
                status: ResultStatus::Suspended,
                outcome: None,
                artefacts: Vec::new(),
            })
        );
    }

    #[test]
    fn an_unknown_status_is_refused() {
        assert!(matches!(
            result(json!({ "status": "done" })),
            Err(FrontmatterError::Data(_))
        ));
    }

    #[test]
    fn a_result_breaking_its_rules_or_keys_is_refused() {
        assert!(matches!(
            result(json!({ "status": "complete", "outcome": "two\nlines" })),
            Err(FrontmatterError::LineBreak { at }) if at == "$.outcome"
        ));
        assert!(matches!(
            result(json!({ "status": "complete", "outcome": "" })),
            Err(FrontmatterError::Empty { at }) if at == "$.outcome"
        ));
        assert!(matches!(
            result(json!({ "status": "failed", "artefacts": null })),
            Err(FrontmatterError::Null { at }) if at == "$.artefacts"
        ));
        assert!(matches!(
            result(json!({ "status": "failed", "artefact": "result" })),
            Err(FrontmatterError::UnknownKey { key }) if key == "artefact"
        ));
        assert!(matches!(
            result(
                json!({ "status": "failed", "artefacts": [{ "kind": "plan", "name": "p", "x": 1 }] })
            ),
            Err(FrontmatterError::Data(_))
        ));
        assert!(matches!(
            result(json!([])),
            Err(FrontmatterError::NotMapping)
        ));
    }

    #[test]
    fn a_kind_that_is_not_data_only_is_refused() {
        for kind in ArtefactKind::ALL
            .into_iter()
            .filter(|kind| !kind.is_data_only())
        {
            assert_eq!(
                read_data(kind, json!({})),
                Err(FrontmatterError::NotDataOnly { kind }),
                "{kind:?}"
            );
        }
    }

    /// A `one` question of `kind` as JSON, with two options and a recommendation.
    fn question_json(kind: &str) -> Value {
        json!({
            "id": "q1",
            "kind": kind,
            "question": "Which reader?",
            "why": "It decides where the arms go.",
            "shape": "one",
            "options": [
                { "id": "a", "label": "Domain", "consequence": "one place", "recommended": 80, "selected": true },
                { "id": "b", "label": "Runner", "consequence": "no domain change", "trade_off": "far", "recommended": 20 },
            ],
            "recommendation": { "reason": "The types live in domain." },
        })
    }

    /// The question `question_json` writes, of `kind`.
    fn question(kind: QuestionKind) -> Question {
        Question {
            id: "q1".to_owned(),
            kind: kind.into(),
            question: "Which reader?".to_owned(),
            why: "It decides where the arms go.".to_owned(),
            shape: QuestionShape::One.into(),
            options: vec![
                QuestionOption {
                    id: "a".to_owned(),
                    label: "Domain".to_owned(),
                    consequence: "one place".to_owned(),
                    trade_off: None,
                    recommended: Some(80),
                    selected: Some(true),
                },
                QuestionOption {
                    id: "b".to_owned(),
                    label: "Runner".to_owned(),
                    consequence: "no domain change".to_owned(),
                    trade_off: Some("far".to_owned()),
                    recommended: Some(20),
                    selected: None,
                },
            ],
            recommendation: Some(QuestionRecommendation {
                answer: None,
                reason: "The types live in domain.".to_owned(),
                confidence: None,
            }),
            references: Vec::new(),
        }
    }

    #[test]
    fn a_questions_document_reads() {
        let read = read_data(
            ArtefactKind::Questions,
            json!({ "questions": [question_json("must_decide")] }),
        )
        .expect("a questions document reads");
        assert_eq!(read.kind(), ArtefactKind::Questions);
        assert_eq!(
            read,
            DataFrontmatter::Questions(QuestionsData {
                questions: vec![question(QuestionKind::MustDecide)],
            })
        );
    }

    #[test]
    fn an_assumptions_document_reads() {
        let read = read_data(
            ArtefactKind::Assumptions,
            json!({ "assumptions": [question_json("assumption")] }),
        )
        .expect("an assumptions document reads");
        assert_eq!(read.kind(), ArtefactKind::Assumptions);
        assert_eq!(
            read,
            DataFrontmatter::Assumptions(AssumptionsData {
                assumptions: vec![question(QuestionKind::Assumption)],
            })
        );
    }

    #[test]
    fn an_empty_or_absent_list_reads_as_empty() {
        for value in [json!({ "questions": [] }), json!({})] {
            assert_eq!(
                read_data(ArtefactKind::Questions, value),
                Ok(DataFrontmatter::Questions(QuestionsData {
                    questions: Vec::new()
                }))
            );
        }
        for value in [json!({ "assumptions": [] }), json!({})] {
            assert_eq!(
                read_data(ArtefactKind::Assumptions, value),
                Ok(DataFrontmatter::Assumptions(AssumptionsData {
                    assumptions: Vec::new()
                }))
            );
        }
    }

    #[test]
    fn a_null_list_is_refused() {
        assert!(matches!(
            read_data(ArtefactKind::Questions, json!({ "questions": null })),
            Err(FrontmatterError::Null { at }) if at == "$.questions"
        ));
        assert!(matches!(
            read_data(ArtefactKind::Assumptions, json!({ "assumptions": null })),
            Err(FrontmatterError::Null { at }) if at == "$.assumptions"
        ));
    }

    #[test]
    fn an_unknown_key_is_refused_with_its_path() {
        let mut item = question_json("recommended");
        item["options"][1]["extra"] = json!("x");
        assert!(matches!(
            read_data(ArtefactKind::Questions, json!({ "questions": [item] })),
            Err(FrontmatterError::UnknownKey { key }) if key == "$.questions[0].options[1].extra"
        ));
        let mut item = question_json("assumption");
        item["recommendation"]["extra"] = json!("x");
        assert!(matches!(
            read_data(ArtefactKind::Assumptions, json!({ "assumptions": [item] })),
            Err(FrontmatterError::UnknownKey { key })
                if key == "$.assumptions[0].recommendation.extra"
        ));
        assert!(matches!(
            read_data(ArtefactKind::Questions, json!({ "questions": [], "status": "complete" })),
            Err(FrontmatterError::UnknownKey { key }) if key == "status"
        ));
    }

    #[test]
    fn an_assumption_of_another_kind_is_refused() {
        for kind in ["must_decide", "recommended"] {
            assert_eq!(
                read_data(
                    ArtefactKind::Assumptions,
                    json!({ "assumptions": [question_json(kind)] })
                ),
                Err(FrontmatterError::Data(format!(
                    "assumptions item q1 has kind {kind}, not assumption"
                ))),
                "{kind}"
            );
        }
    }

    #[test]
    fn an_access_request_reads() {
        let read = read_data(
            ArtefactKind::AccessRequest,
            json!({
                "access": "contents: write on mintswarm/tenets",
                "purpose": "Push the tenet branch",
                "reason": "The job edits tenets.\nIts token reads only.",
            }),
        )
        .expect("an access request reads");
        assert_eq!(read.kind(), ArtefactKind::AccessRequest);
        assert_eq!(
            read,
            DataFrontmatter::AccessRequest(AccessRequestData {
                access: "contents: write on mintswarm/tenets".to_owned(),
                purpose: "Push the tenet branch".to_owned(),
                reason: "The job edits tenets.\nIts token reads only.".to_owned(),
            })
        );
    }

    #[test]
    fn an_access_request_breaking_its_rules_or_keys_is_refused() {
        let base = json!({ "access": "a", "purpose": "p", "reason": "r" });
        let with = |key: &str, value: Value| {
            let mut value_of = base.clone();
            value_of[key] = value;
            read_data(ArtefactKind::AccessRequest, value_of)
        };
        assert!(matches!(
            with("access", json!("two\nlines")),
            Err(FrontmatterError::LineBreak { at }) if at == "$.access"
        ));
        assert!(matches!(
            with("reason", json!("")),
            Err(FrontmatterError::Empty { at }) if at == "$.reason"
        ));
        assert!(matches!(
            with("target", json!("x")),
            Err(FrontmatterError::UnknownKey { key }) if key == "target"
        ));
        assert!(matches!(
            read_data(
                ArtefactKind::AccessRequest,
                json!({ "access": "a", "purpose": "p" })
            ),
            Err(FrontmatterError::Data(_))
        ));
    }

    #[test]
    fn a_gate_report_reads() {
        let read = read_data(
            ArtefactKind::GateReport,
            json!({
                "round": 2,
                "commit": "abc123",
                "verdict": "failed",
                "passed": 1,
                "failed": 1,
                "skipped": 0,
                "gates": [
                    { "name": "rust-format", "status": "passed" },
                    { "name": "rust-test", "status": "failed", "message": "1 failed", "output": "a\nb" },
                ],
            }),
        )
        .expect("a gate report reads");
        assert_eq!(read.kind(), ArtefactKind::GateReport);
        assert_eq!(
            read,
            DataFrontmatter::GateReport(GateReportData {
                round: 2,
                commit: "abc123".to_owned(),
                verdict: GateReportVerdict::Failed,
                passed: 1,
                failed: 1,
                skipped: 0,
                gates: vec![
                    GateReportEntry {
                        name: "rust-format".to_owned(),
                        status: GateReportStatus::Passed,
                        message: None,
                        output: None,
                    },
                    GateReportEntry {
                        name: "rust-test".to_owned(),
                        status: GateReportStatus::Failed,
                        message: Some("1 failed".to_owned()),
                        output: Some("a\nb".to_owned()),
                    },
                ],
            })
        );
    }

    #[test]
    fn a_gate_report_breaking_its_rules_or_keys_is_refused() {
        let report = |gates: Value| {
            read_data(
                ArtefactKind::GateReport,
                json!({
                    "round": 1, "commit": "abc", "verdict": "passed",
                    "passed": 0, "failed": 0, "skipped": 0, "gates": gates,
                }),
            )
        };
        assert!(matches!(
            report(Value::Null),
            Err(FrontmatterError::Null { at }) if at == "$.gates"
        ));
        assert!(matches!(
            report(json!([{ "name": "g", "status": "passed", "output": "" }])),
            Err(FrontmatterError::Empty { at }) if at == "$.gates[0].output"
        ));
        assert!(matches!(
            report(json!([{ "name": "g", "status": "passed", "x": 1 }])),
            Err(FrontmatterError::Data(_))
        ));
        assert!(matches!(
            report(json!([{ "name": "g", "status": "flaky" }])),
            Err(FrontmatterError::Data(_))
        ));
    }

    #[test]
    fn an_address_data_reads_and_refuses_what_an_address_round_refuses() {
        let read = read_data(
            ArtefactKind::AddressData,
            json!({ "responses": [
                { "finding": "F1", "response": "fixed", "commit": "abc1234", "detail": "Done." },
            ] }),
        )
        .expect("an address data document reads");
        assert_eq!(read.kind(), ArtefactKind::AddressData);
        let DataFrontmatter::AddressData(data) = read else {
            panic!("an address_data reads as its own variant");
        };
        let responses = data.responses.expect("the responses are there");
        assert_eq!(responses.len(), 1);
        assert_eq!(responses[0].commit.as_deref(), Some("abc1234"));
        let left = json!({ "finding": "F1", "response": "left", "detail": "Below." });
        for value in [
            json!({}),
            json!({ "responses": null }),
            json!({ "responses": [left, left] }),
            json!({ "responses": [{ "finding": "F1", "response": "left", "detail": "" }] }),
        ] {
            assert!(
                matches!(
                    read_data(ArtefactKind::AddressData, value.clone()),
                    Err(FrontmatterError::Data(_))
                ),
                "{value}"
            );
        }
    }

    /// `data` with every header key beside it.
    fn beside_header(mut data: Value) -> Value {
        for (key, value) in [
            ("status", json!("complete")),
            ("artefact", json!("review")),
            ("questions", json!([])),
            ("reason", json!("")),
            ("commit", json!("feat: a title")),
            ("pr_title", json!("feat: a title")),
        ] {
            data[key] = value;
        }
        data
    }

    #[test]
    fn the_header_is_dropped_beside_the_data() {
        let data = json!({ "verdict": "pass", "findings": [] });
        let alone = read_data(ArtefactKind::ReviewResult, data.clone()).expect("the data reads");
        for value in [data.clone(), beside_header(data.clone())] {
            assert_eq!(
                read_data_beside_header(ArtefactKind::ReviewResult, value),
                Ok(alone.clone())
            );
        }
        assert!(matches!(
            read_data(ArtefactKind::ReviewResult, beside_header(data)),
            Err(FrontmatterError::UnknownKey { .. })
        ));
    }

    #[test]
    fn a_header_key_the_data_has_itself_is_kept() {
        let mut value = beside_header(json!({
            "round": 1, "verdict": "passed", "passed": 0, "failed": 0, "skipped": 0,
        }));
        value["commit"] = json!("abc123");
        let read = read_data_beside_header(ArtefactKind::GateReport, value)
            .expect("a gate report beside a header reads");
        let DataFrontmatter::GateReport(report) = read else {
            panic!("a gate_report reads as its own variant");
        };
        assert_eq!(report.commit, "abc123");
    }

    #[test]
    fn any_other_key_beside_the_data_is_refused() {
        let mut value = beside_header(json!({ "verdict": "pass", "findings": [] }));
        value["round"] = json!(1);
        assert_eq!(
            read_data_beside_header(ArtefactKind::ReviewResult, value),
            Err(FrontmatterError::UnknownKey {
                key: "round".to_owned()
            })
        );
        assert_eq!(
            read_data_beside_header(ArtefactKind::ReviewResult, json!([])),
            Err(FrontmatterError::NotMapping)
        );
        assert_eq!(
            read_data_beside_header(ArtefactKind::Review, json!({ "findings": [] })),
            Err(FrontmatterError::NotDataOnly {
                kind: ArtefactKind::Review
            })
        );
    }
}
