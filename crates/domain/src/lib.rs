//! Domain types for mintswarm: the vocabulary shared by the control plane, the runners and the
//! tools.

pub mod analysis;
pub mod approval;
pub mod artefact;
pub mod assessment;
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
pub mod facts;
pub mod field;
pub mod frontmatter;
pub mod glossary;
pub mod handoff;
pub mod hosting;
pub mod ids;
pub mod item_dag;
pub mod item_graph;
pub mod markup;
pub mod names;
pub mod ownership;
pub mod pipeline;
pub mod plan;
pub mod plane;
pub mod priority;
pub mod probe;
pub mod project;
pub mod projection;
pub mod question;
pub mod queue;
pub mod records;
pub mod related;
pub mod retry;
pub mod review;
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

pub use analysis::{AnalysisData, AnalysisSplit, SplitReason};
pub use artefact::ArtefactKind;
pub use assessment::{AssessmentData, AssessmentEnvelope, LandingData};
pub use decomposition::{ChildKind, DecompositionChild, DecompositionData};
pub use design::DesignData;
pub use frontmatter::{Frontmatter, FrontmatterError, Header, KindFrontmatter, NoData, read_kind};
pub use handoff::{HandoffData, VerificationRow};
pub use plan::{Assumption, Dependency, Footprint, PlanData};
pub use question::{
    Question, QuestionKind, QuestionOption, QuestionShape, QuestionViolation, Recommendation,
    Reference, ReferenceKind,
};
pub use related::{RelatedItem, Relation};
pub use review::{
    AddressData, ExternalTriageData, ExternalTriagePoint, ExternalTriageVerdict, Finding,
    FindingResponse, MergeTriageData, MergeTriagePoint, MergeTriageVerdict, Response, ReviewData,
    Severity,
};
pub use scale::SizeJudgement;

/// Test fixtures exported to other crates' tests, behind the `test-fixtures` feature.
#[cfg(feature = "test-fixtures")]
pub mod test_fixtures {
    /// The fact id fixture `tests/facts.rs` checks: items with their trace, root and span ids,
    /// and one or more example facts per kind with their span and fact ids, computed
    /// independently of this crate.
    pub const FACT_IDS: &str = include_str!("../tests/fixtures/fact-ids.json");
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
