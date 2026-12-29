//! The `sources` field of a `StageJob` and a `StepJob` converts into the
//! domain's `SourceRefs` with every source and fork intact, as given and in
//! order, and back; an absent field is no sources.

#![cfg(test)]

use mintswarm_domain::source_ref::{RepoLocator, SourceRefs as DomainSourceRefs, SourceRepo};
use mintswarm_proto::runner::v1::{SourceRefs, StageJob, StepJob, source_refs};

/// Two sources in mixed case: one with two forks and one with none.
fn wire_refs() -> SourceRefs {
    SourceRefs {
        sources: vec![
            source_refs::SourceRepo {
                locator: "Upstream/Repo".to_owned(),
                forks: vec!["mintswarm/Repo".to_owned(), "Other-Org/repo.rs".to_owned()],
            },
            source_refs::SourceRepo {
                locator: "second/lib_x".to_owned(),
                forks: Vec::new(),
            },
        ],
    }
}

fn locator(text: &str) -> RepoLocator {
    RepoLocator::parse(text).expect("a locator")
}

/// The text of each source and its forks, as the domain holds them.
fn texts(refs: &DomainSourceRefs) -> Vec<(String, Vec<String>)> {
    refs.sources()
        .iter()
        .map(|source| {
            (
                source.locator.to_string(),
                source.forks.iter().map(ToString::to_string).collect(),
            )
        })
        .collect()
}

#[test]
fn stage_and_step_job_source_refs_round_trip_into_the_domain() {
    let stage = StageJob {
        sources: Some(wire_refs()),
        ..StageJob::default()
    };
    let step = StepJob {
        sources: Some(wire_refs()),
        ..StepJob::default()
    };
    let expected = vec![
        (
            "Upstream/Repo".to_owned(),
            vec!["mintswarm/Repo".to_owned(), "Other-Org/repo.rs".to_owned()],
        ),
        ("second/lib_x".to_owned(), Vec::new()),
    ];
    for domain in [
        stage
            .source_refs()
            .expect("the stage job's sources convert"),
        step.source_refs().expect("the step job's sources convert"),
    ] {
        assert_eq!(texts(&domain), expected);
        assert_eq!(SourceRefs::from(&domain), wire_refs());
    }

    let domain = DomainSourceRefs::new(vec![
        SourceRepo {
            locator: locator("Upstream/Repo"),
            forks: vec![locator("mintswarm/Repo"), locator("Other-Org/repo.rs")],
        },
        SourceRepo {
            locator: locator("second/lib_x"),
            forks: Vec::new(),
        },
    ]);
    let back = StageJob {
        sources: Some(SourceRefs::from(&domain)),
        ..StageJob::default()
    }
    .source_refs()
    .expect("the written sources convert");
    assert_eq!(back, domain);
    assert_eq!(texts(&back), texts(&domain));
}

#[test]
fn a_job_without_sources_converts_to_empty_source_refs() {
    for sources in [None, Some(SourceRefs::default())] {
        let stage = StageJob {
            sources: sources.clone(),
            ..StageJob::default()
        };
        let step = StepJob {
            sources,
            ..StepJob::default()
        };
        assert_eq!(stage.source_refs(), Ok(DomainSourceRefs::empty()));
        assert_eq!(step.source_refs(), Ok(DomainSourceRefs::empty()));
    }
    assert_eq!(
        SourceRefs::from(&DomainSourceRefs::empty()),
        SourceRefs::default()
    );
}
