//! The project setup: its work branch must be a valid branch name, and its required CI checks
//! default to `[gates]`.

use mintswarm_domain::setup::{DEFAULT_REQUIRED_CI, ProjectSetup, SetupError};
use mintswarm_domain::vcs::BranchName;

#[test]
fn a_valid_work_branch_is_kept() {
    let setup = ProjectSetup::new(BranchName("develop".into())).unwrap();
    assert_eq!(setup.work_branch, BranchName("develop".into()));
}

#[test]
fn an_invalid_work_branch_is_refused() {
    assert_eq!(
        ProjectSetup::new(BranchName("a..b".into())),
        Err(SetupError::InvalidWorkBranch("a..b".into()))
    );
}

fn with_required_ci(required_ci: Option<Vec<String>>) -> ProjectSetup {
    let mut setup = ProjectSetup::new(BranchName("master".into())).expect("a valid work branch");
    setup.required_ci = required_ci;
    setup
}

#[test]
fn a_new_setup_lists_no_required_ci_of_its_own() {
    let setup = ProjectSetup::new(BranchName("master".into())).unwrap();
    assert_eq!(setup.required_ci, None);
}

#[test]
fn an_absent_required_ci_gives_the_default() {
    assert_eq!(DEFAULT_REQUIRED_CI, &["gates"]);
    assert_eq!(
        with_required_ci(None).required_ci(),
        vec!["gates".to_owned()]
    );
}

#[test]
fn an_empty_required_ci_gives_no_names() {
    assert_eq!(
        with_required_ci(Some(vec![])).required_ci(),
        Vec::<String>::new()
    );
}

#[test]
fn a_listed_required_ci_gives_exactly_its_names_in_order() {
    assert_eq!(
        with_required_ci(Some(vec!["ci".into(), "gates".into()])).required_ci(),
        vec!["ci".to_owned(), "gates".to_owned()]
    );
}
