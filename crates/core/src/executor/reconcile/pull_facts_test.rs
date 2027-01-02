//! The rules of a `reconcile_pull` run's facts: [`authored_by`], [`reverted_pr`],
//! [`pr_opened`] and [`pr_reverted`].

use mintswarm_domain::facts::catalogue::{Pr, PrAuthor, ProvenanceKind, ProvenanceSource};
use mintswarm_domain::facts::{Fact, Item, LogFact};
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{IssueNumber, PrNumber};
use mintswarm_domain::tracker::{IssueType, Login};
use mintswarm_proto::otlp::{self, Export};

use super::pull_facts::{PullFactWriter, authored_by, pr_opened, pr_reverted, reverted_pr};
use crate::facts::plane::{plane_item_at, plane_origin};

/// `2026-11-24T08:00:00Z` in Unix seconds.
const CREATED: u64 = 1_795_507_200;

fn writer() -> PullFactWriter {
    PullFactWriter {
        origin: plane_origin("0190a9b8-0000-7000-8000-000000000001", "plane-host"),
        factory: vec![
            Login("mintswarm-dev-bee[bot]".to_owned()),
            Login("mintswarm-dev-keeper[bot]".to_owned()),
        ],
    }
}

/// The item of issue 4 in `o/code`, an implementation of the component `core`.
fn item() -> Item {
    plane_item_at(
        Host::Github,
        "o/code",
        IssueNumber(4),
        IssueType::Implementation,
        vec!["core".to_owned()],
    )
    .expect("an item")
}

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

fn decoded(export: &Export) -> Fact {
    otlp::decode(export).expect("the fact decodes")
}

#[test]
fn a_factory_bot_login_in_either_case_is_the_factory() {
    let factory = writer().factory;
    for name in [
        "mintswarm-dev-bee[bot]",
        "Mintswarm-Dev-Keeper[BOT]",
        "MINTSWARM-DEV-BEE[bot]",
    ] {
        assert_eq!(
            authored_by(Some(&login(name)), &factory),
            PrAuthor::Factory,
            "{name}"
        );
    }
}

#[test]
fn a_person_another_bot_and_an_absent_author_are_human() {
    let factory = writer().factory;
    for name in ["alice", "dependabot[bot]", "mintswarm-dev-bee"] {
        assert_eq!(
            authored_by(Some(&login(name)), &factory),
            PrAuthor::Human,
            "{name}"
        );
    }
    assert_eq!(authored_by(None, &factory), PrAuthor::Human);
}

#[test]
fn github_s_revert_body_names_the_reverted_pr() {
    let body = "Reverts o/code#40\r\n\r\nThe change broke the build.";
    assert_eq!(reverted_pr(body, "o/code"), Some(PrNumber(40)));
    assert_eq!(reverted_pr("Reverts O/Code#7", "o/code"), Some(PrNumber(7)));
    assert_eq!(
        reverted_pr("Why:\nReverts o/code#12  \nmore", "o/code"),
        Some(PrNumber(12))
    );
}

#[test]
fn any_other_body_names_no_reverted_pr() {
    for body in [
        "",
        "Reverts other/code#40",
        "Reverts o/code-fork#40",
        "> Reverts o/code#40",
        "    Reverts o/code#40",
        " Reverts o/code#40",
        "Reverts o/code#0",
        "Reverts o/code#",
        "Reverts o/code#4a",
        "Reverts o/code#+4",
        "Reverts o/code#40 and more",
        "reverts o/code#40",
        "Reverts #40",
        "This reverts o/code#40",
    ] {
        assert_eq!(reverted_pr(body, "o/code"), None, "{body:?}");
    }
}

#[test]
fn pr_opened_is_a_plane_fact_on_the_item_at_created_at() {
    let export = pr_opened(
        &writer(),
        item(),
        &PrNumber(40),
        Some(&login("mintswarm-dev-bee[bot]")),
        "2026-11-24T08:00:00Z",
    )
    .expect("the fact builds");
    let Fact::PrOpened(LogFact {
        item: on,
        time,
        attributes,
        ..
    }) = decoded(&export)
    else {
        panic!("a pr_opened");
    };
    assert_eq!(on, item());
    assert_eq!(time, CREATED * 1_000_000_000);
    assert_eq!(attributes.provenance.kind, ProvenanceKind::Live);
    assert_eq!(attributes.provenance.source, ProvenanceSource::Plane);
    assert_eq!(
        attributes.pr,
        Pr {
            number: 40,
            authored_by: PrAuthor::Factory,
        }
    );
}

#[test]
fn pr_opened_by_a_person_is_human() {
    let export = pr_opened(
        &writer(),
        item(),
        &PrNumber(41),
        Some(&login("alice")),
        "2026-11-24T08:00:00Z",
    )
    .expect("the fact builds");
    let Fact::PrOpened(LogFact { attributes, .. }) = decoded(&export) else {
        panic!("a pr_opened");
    };
    assert_eq!(attributes.pr.authored_by, PrAuthor::Human);
}

#[test]
fn pr_opened_with_no_readable_created_at_builds_none() {
    for created_at in ["", "2026-11-24", "yesterday"] {
        assert!(
            pr_opened(&writer(), item(), &PrNumber(40), None, created_at).is_none(),
            "{created_at:?}"
        );
    }
}

#[test]
fn pr_reverted_names_the_reverted_pr_and_the_revert_at_merged_at() {
    let export = pr_reverted(
        &writer(),
        item(),
        &PrNumber(40),
        Some(&login("mintswarm-dev-bee[bot]")),
        &PrNumber(41),
        Some("2026-11-24T08:00:00Z"),
    )
    .expect("the fact builds");
    let Fact::PrReverted(LogFact {
        item: on,
        time,
        attributes,
        ..
    }) = decoded(&export)
    else {
        panic!("a pr_reverted");
    };
    assert_eq!(on, item());
    assert_eq!(time, CREATED * 1_000_000_000);
    assert_eq!(attributes.provenance.source, ProvenanceSource::Plane);
    assert_eq!(
        attributes.pr,
        Pr {
            number: 40,
            authored_by: PrAuthor::Factory,
        }
    );
    assert_eq!(attributes.revert_pr, 41);
}

#[test]
fn pr_reverted_with_no_merged_at_builds_none() {
    for merged_at in [None, Some(""), Some("soon")] {
        assert!(
            pr_reverted(
                &writer(),
                item(),
                &PrNumber(40),
                None,
                &PrNumber(41),
                merged_at
            )
            .is_none(),
            "{merged_at:?}"
        );
    }
}

#[test]
fn a_rerun_builds_the_same_bytes() {
    let build = || {
        pr_opened(
            &writer(),
            item(),
            &PrNumber(40),
            None,
            "2026-11-24T08:00:00Z",
        )
    };
    assert_eq!(build(), build());
}
