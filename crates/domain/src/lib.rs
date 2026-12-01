//! Domain types for mintswarm: the vocabulary shared by the control plane, the runners and the
//! tools.

pub mod approval;
pub mod artefact;
pub mod auth;
pub mod codeowners;
pub mod cost;
pub mod ctrf;
pub mod digest;
pub mod facts;
pub mod field;
pub mod glossary;
pub mod hosting;
pub mod ids;
pub mod item_dag;
pub mod item_graph;
pub mod job;
pub mod ownership;
pub mod plane;
pub mod priority;
pub mod probe;
pub mod project;
pub mod question;
pub mod queue;
pub mod records;
pub mod retry;
pub mod role;
pub mod scale;
pub mod setup;
pub mod short_title;
pub mod tenets;
pub mod time;
pub mod tracker;
pub mod vcs;
pub mod work;

pub use artefact::ArtefactKind;
pub use question::{
    Question, QuestionKind, QuestionOption, QuestionShape, QuestionViolation, Recommendation,
    Reference, ReferenceKind,
};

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
