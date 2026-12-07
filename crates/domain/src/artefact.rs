//! The artefact kinds: the closed set of documents the pipeline writes for a work item, each
//! approvable or evidence.
//!
//! The proto `ArtefactKind` in `api/proto/mintswarm/runner/v1/artefact.proto` is the one list of
//! kinds. `build.rs` generates [`ArtefactKind`] from it, with its serde names, its
//! approvable/evidence split from each value's `artefact_class` option, and its frontmatter
//! mapping from the `artefact_data` and `artefact_without_frontmatter` options:
//! [`ArtefactKind::data_message`] and [`ArtefactKind::has_frontmatter`]. No variant and no
//! mapping is written here. This set is not the selection axis of the tenets,
//! [`crate::tenets::Kind`].

include!(concat!(env!("OUT_DIR"), "/artefact_kind.rs"));

#[cfg(test)]
mod codegen;

#[cfg(test)]
mod tests {
    use super::ArtefactKind;

    /// The frontmatter's `artefact` values, and `decision`.
    const NAMES: [&str; 13] = [
        "analysis",
        "design",
        "plan",
        "decomposition",
        "assessment",
        "handoff",
        "address",
        "gates",
        "review",
        "landing",
        "decision",
        "merge_triage",
        "external_triage",
    ];

    #[test]
    fn each_name_is_the_serde_name_of_its_kind() {
        for name in NAMES {
            let quoted = format!("\"{name}\"");
            let kind: ArtefactKind = serde_json::from_str(&quoted).expect("the name deserialises");
            assert_eq!(
                serde_json::to_string(&kind).expect("the kind serialises"),
                quoted
            );
            assert_eq!(kind.as_str(), name);
        }
    }

    #[test]
    fn the_names_are_every_kind() {
        let mut all: Vec<&str> = ArtefactKind::ALL.iter().map(|kind| kind.as_str()).collect();
        let mut names = NAMES.to_vec();
        all.sort_unstable();
        names.sort_unstable();
        assert_eq!(all, names);
    }

    #[test]
    fn evidence_is_not_approvable() {
        for kind in ArtefactKind::ALL {
            assert_ne!(kind.is_approvable(), kind.is_evidence(), "{kind:?}");
        }
    }

    #[test]
    fn only_decision_has_no_frontmatter() {
        for kind in ArtefactKind::ALL {
            assert_eq!(
                kind.has_frontmatter(),
                kind != ArtefactKind::Decision,
                "{kind:?}"
            );
        }
        assert_eq!(ArtefactKind::Decision.data_message(), None);
    }
}
