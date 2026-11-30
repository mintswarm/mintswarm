//! The artefact name renderer: `<Label> <issue> r<round>`, with no colon and no comma for any
//! kind.

use mintswarm_domain::ArtefactKind;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_rules::render::artefact::name;

#[test]
fn a_design_names_its_issue_and_round() {
    assert_eq!(
        name(ArtefactKind::Design, &IssueNumber(848), 2),
        "Design 848 r2"
    );
}

#[test]
fn the_first_round_is_written() {
    assert_eq!(
        name(ArtefactKind::Decision, &IssueNumber(7), 1),
        "Decision 7 r1"
    );
}

#[test]
fn no_name_holds_a_colon_or_a_comma() {
    for kind in ArtefactKind::ALL {
        let rendered = name(kind, &IssueNumber(848), 2);
        assert!(
            !rendered.contains(':') && !rendered.contains(','),
            "{kind:?}: {rendered}"
        );
        assert!(rendered.ends_with(" 848 r2"), "{kind:?}: {rendered}");
    }
}
