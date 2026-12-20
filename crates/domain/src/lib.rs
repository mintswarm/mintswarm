//! Domain types for mintswarm: the vocabulary shared by the control plane, the runners and the
//! tools.

pub mod access_request;
pub mod action_result;
pub mod analysis;
pub mod approval;
pub mod approval_data;
pub mod artefact;
pub mod assessment;
pub mod assignees;
pub mod auth;
pub mod cla;
pub mod codeowners;
pub mod corpus;
pub mod cost;
pub mod ctrf;
pub mod data_kinds;
pub mod decomposition;
pub mod design;
pub mod digest;
pub mod engine;
pub mod facts;
pub mod feedback_kinds;
pub mod field;
pub mod frontmatter;
pub mod gate_report;
pub mod glossary;
pub mod handoff;
pub mod hosting;
pub mod ids;
pub mod interaction;
pub mod item_dag;
pub mod item_graph;
pub mod landing_kinds;
pub mod markup;
pub mod names;
pub mod ownership;
pub mod permissions;
pub mod pipeline;
pub mod plan;
pub mod plane;
pub mod priority;
pub mod probe;
pub mod process_log;
pub mod project;
pub mod projection;
pub mod question;
pub mod queue;
pub mod record_kinds;
pub mod records;
pub mod related;
pub mod retry;
pub mod review;
pub mod review_threads;
pub mod role;
pub mod scale;
pub mod setup;
pub mod short_title;
pub mod source_ref;
pub mod tenets;
pub mod time;
pub mod tracker;
pub mod vcs;
pub mod work;

pub use access_request::AccessRequestData;
pub use action_result::{ResultArtefact, ResultData, ResultStatus};
pub use analysis::{AnalysisData, AnalysisSplit, SplitReason};
pub use approval_data::{ApprovalBinding, ApprovalPackageData, ApprovalRecordData};
pub use artefact::ArtefactKind;
pub use assessment::{
    AssessmentData, AssessmentEnvelope, LandingData, SafetyResult, SafetyVerdict, SteerResult,
    SteerVerdict, VerdictData,
};
pub use decomposition::{ChildKind, DecompositionChild, DecompositionData};
pub use design::DesignData;
pub use feedback_kinds::{ReviewResultData, SteerData, SteerSource};
pub use frontmatter::{
    DataFrontmatter, Frontmatter, FrontmatterError, Header, KindFrontmatter, NoData, read_data,
    read_data_beside_header, read_kind,
};
pub use gate_report::{GateReportData, GateReportEntry, GateReportStatus, GateReportVerdict};
pub use handoff::{HandoffData, VerificationRow};
pub use landing_kinds::{CandidateData, PrRefData, RefusalData, RefusalKind};
pub use plan::{Assumption, Dependency, Footprint, PlanData};
pub use question::{
    AssumptionsData, Question, QuestionKind, QuestionOption, QuestionShape, QuestionViolation,
    QuestionsData, Recommendation, Reference, ReferenceKind,
};
pub use record_kinds::{FloorHit, FloorOutcome, FloorRecordData, TicketRef, TicketRefsData};
pub use related::{RelatedItem, Relation};
pub use review::{
    AddressData, ExternalTriageData, ExternalTriagePoint, ExternalTriageVerdict, Finding,
    FindingResponse, FindingRoute, MergeTriageData, MergeTriagePoint, MergeTriageVerdict, Response,
    ReviewData, Severity,
};
pub use scale::SizeJudgement;

/// Test fixtures exported to other crates' tests, behind the `test-fixtures` feature, and
/// compiled for this crate's own tests too, which read the string rules fixture.
#[cfg(any(test, feature = "test-fixtures"))]
pub mod test_fixtures {
    use serde::Deserialize;
    use serde_json::Value;

    use crate::artefact::{ArtefactKind, MessageRules};
    use crate::frontmatter::{Frontmatter, FrontmatterError};

    /// The fact id fixture `tests/facts.rs` checks: items with their trace, root and span ids,
    /// and one or more example facts per kind with their span and fact ids, computed
    /// independently of this crate.
    pub const FACT_IDS: &str = include_str!("../tests/fixtures/fact-ids.json");

    include!(concat!(env!("OUT_DIR"), "/string_rules_fixture.rs"));

    /// The encoded descriptor set `build.rs` compiles: `artefact.proto`, `data.proto`,
    /// `events.proto` and the string rules fixture `tests/fixtures/string_rules.proto`, with
    /// their imports, so that a schema test walks the very descriptors the fixture's rule table
    /// comes from.
    pub const STRING_RULES_DESCRIPTORS: &[u8] =
        include_bytes!(concat!(env!("OUT_DIR"), "/string_rules_fixture.bin"));

    /// The rules of the fixture message `full_name`, such as
    /// `mintswarm.domain.fixtures.RulesData`, from the fixture's generated table.
    pub fn fixture_rules(full_name: &str) -> Option<&'static MessageRules> {
        crate::artefact::lookup(&FIXTURE_RULES, full_name)
    }

    /// The Rust type the fixture messages `RulesData` and `RulesDataChanged` read into: the
    /// same fields, with the requiredness the schema generator gives them.
    #[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct RulesData {
        pub title: String,
        pub summary: String,
        pub body: String,
        #[serde(default)]
        pub tags: Vec<String>,
        #[serde(default)]
        pub items: Vec<RulesItem>,
        #[serde(default)]
        pub note: Option<String>,
        #[serde(default)]
        pub lead: Option<RulesItem>,
    }

    /// The fixture message `RulesItem`.
    #[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
    #[serde(deny_unknown_fields)]
    pub struct RulesItem {
        pub text: String,
    }

    /// Reads `value` as a `kind` frontmatter whose data keys are the fixture message `message`
    /// with its rules, as [`Frontmatter::from_value`] reads a kind's own data message; an unknown
    /// `message` reads with no rules.
    ///
    /// # Errors
    ///
    /// What [`Frontmatter::from_value`] refuses.
    pub fn read_with_fixture_rules(
        kind: ArtefactKind,
        value: Value,
        message: &str,
    ) -> Result<Frontmatter<RulesData>, FrontmatterError> {
        crate::frontmatter::read_with_rules(kind, value, fixture_rules(message))
    }
}

/// The name of this crate, as Cargo knows it.
pub const CRATE_NAME: &str = env!("CARGO_PKG_NAME");

#[cfg(test)]
mod tests {
    use super::CRATE_NAME;

    #[test]
    fn crate_name_is_mintswarm_domain() {
        assert_eq!(CRATE_NAME, "mintswarm-domain");
    }
}
