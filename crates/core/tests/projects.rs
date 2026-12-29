//! The project routes: every repository a project names, in each role, resolves to it, compared
//! in ASCII lower case; an unknown or empty repository does not; and two projects naming one
//! repository are refused, naming both. Whether a project is observed, over every pair of stored
//! mode and probe verdict.

use mintswarm_core::probe::ProbeVerdict;
use mintswarm_core::projects::{ProjectRoutes, Route, SharedRepository, observed};
use mintswarm_core::testing::project::{parts, record};
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::ProjectId;
use mintswarm_domain::project::{ProjectMode, ProjectRecord};

fn id(id: &str) -> ProjectId {
    ProjectId(id.to_owned())
}

/// Project `widgets`: code repositories `acme/widgets` and `acme/widgets-cli`, tracker
/// `acme/issues`, settings at `acme/settings` and memories at `acme/memories`.
fn widgets() -> ProjectRecord {
    let mut parts = parts(
        "widgets",
        &[("acme/widgets", "main"), ("acme/widgets-cli", "trunk")],
        "acme/issues",
    );
    parts
        .settings
        .as_mut()
        .expect("a settings location")
        .repository = "acme/settings".to_owned();
    parts.memories.repository = "acme/memories".to_owned();
    ProjectRecord::new(parts).expect("a valid record")
}

#[test]
fn each_role_resolves_to_its_project() {
    let routes = ProjectRoutes::new(&[
        widgets(),
        record("gadgets", &[("acme/gadgets", "main")], "acme/gadgets"),
    ])
    .expect("no repository is shared");
    for repository in [
        "acme/widgets",
        "acme/widgets-cli",
        "acme/issues",
        "acme/settings",
        "acme/memories",
    ] {
        assert_eq!(
            routes.project_of(Host::Github, repository),
            Some(&id("widgets")),
            "{repository}"
        );
        assert_eq!(
            routes.route(Host::Github, repository),
            Route::Project(&id("widgets")),
            "{repository}"
        );
    }
    assert_eq!(
        routes.project_of(Host::Github, "acme/gadgets"),
        Some(&id("gadgets"))
    );
}

#[test]
fn a_repository_resolves_in_any_case() {
    let routes = ProjectRoutes::new(&[widgets()]).expect("valid");
    for repository in ["ACME/Widgets", "acme/WIDGETS", "Acme/Settings"] {
        assert_eq!(
            routes.project_of(Host::Github, repository),
            Some(&id("widgets")),
            "{repository}"
        );
    }
}

#[test]
fn an_unknown_or_empty_repository_does_not_resolve() {
    let routes = ProjectRoutes::new(&[widgets()]).expect("valid");
    assert_eq!(routes.project_of(Host::Github, "acme/other"), None);
    assert_eq!(routes.route(Host::Github, "acme/other"), Route::Unknown);
    assert_eq!(routes.route(Host::Github, ""), Route::NoRepository);
    assert_eq!(
        ProjectRoutes::default().route(Host::Github, "acme/widgets"),
        Route::Unknown
    );
}

#[test]
fn one_project_may_name_a_repository_in_several_roles() {
    // The tracker, both locations and the memory store are all on the code repository.
    let one = record("solo", &[("acme/solo", "main")], "acme/solo");
    let routes = ProjectRoutes::new(&[one]).expect("one project's roles never clash");
    assert_eq!(
        routes.project_of(Host::Github, "acme/solo"),
        Some(&id("solo"))
    );
}

#[test]
fn two_projects_naming_one_repository_are_refused_naming_both() {
    let shared_code = record("gadgets", &[("Acme/Widgets", "main")], "acme/gadgets");
    let mut location = parts("gizmos", &[("acme/gizmos", "main")], "acme/gizmos");
    location
        .settings
        .as_mut()
        .expect("a settings location")
        .repository = "acme/widgets-cli".to_owned();
    let shared_location = ProjectRecord::new(location).expect("a valid record");
    for (other, repository) in [
        (shared_code, "Acme/Widgets"),
        (shared_location, "acme/widgets-cli"),
    ] {
        let error =
            ProjectRoutes::new(&[widgets(), other.clone()]).expect_err("a repository is shared");
        assert_eq!(
            error,
            SharedRepository {
                host: Host::Github,
                repository: repository.to_owned(),
                first: id("widgets"),
                second: other.id().clone(),
            }
        );
        let message = error.to_string();
        assert!(message.contains("\"widgets\""), "{message}");
        assert!(
            message.contains(&format!("{:?}", other.id().0)),
            "{message}"
        );
    }
}

#[test]
fn only_a_stored_observed_project_whose_probe_passed_is_observed() {
    let modes = [
        None,
        Some(ProjectMode::Observed),
        Some(ProjectMode::Owned),
        Some(ProjectMode::Released),
    ];
    let verdicts = [None, Some(ProbeVerdict::Held), Some(ProbeVerdict::Passed)];
    for mode in modes {
        for verdict in verdicts {
            let expected =
                mode == Some(ProjectMode::Observed) && verdict == Some(ProbeVerdict::Passed);
            assert_eq!(observed(mode, verdict), expected, "{mode:?} {verdict:?}");
        }
    }
    for mode in modes {
        assert!(!observed(mode, Some(ProbeVerdict::Held)), "{mode:?}");
    }
}
