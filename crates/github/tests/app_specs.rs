//! The App specs `setup apps` creates the keeper's and the bee's Apps from, checked against the
//! permission sets the code asks for: the keeper's spec is the plane set with the run approvals'
//! and decision 18's writes and covers the merge, and the bee's covers every credential
//! intention's set.
#![cfg(test)]

use mintswarm_config::{AppSpec, BEE_SPEC, KEEPER_SPEC};
use mintswarm_github::{Permissions, WorkflowRuns, Workflows, plane_installation_permissions};
use mintswarm_proto::runner::v1::{
    FetchBinding, OpenPullRequestBinding, PushBinding, credential_request::Binding,
};
use serde_json::{Map, Value};

/// The permission set `spec`'s `default_permissions` give.
fn requested(spec: &AppSpec) -> Permissions {
    let object: Map<String, Value> = spec
        .default_permissions
        .iter()
        .map(|(name, access)| ((*name).to_owned(), Value::from(*access)))
        .collect();
    Permissions::from_json(&Value::Object(object).to_string()).expect("a permission set")
}

#[test]
fn the_keeper_requests_the_plane_set_with_run_approvals_and_decision_18() {
    assert_eq!(
        requested(&KEEPER_SPEC),
        plane_installation_permissions()
            .and(WorkflowRuns::permissions())
            .and(Permissions::write(["workflows", "merge_queues"]))
    );
}

#[test]
fn the_bee_requests_the_dogfood_bee_set() {
    assert_eq!(
        requested(&BEE_SPEC),
        Permissions::write(["contents", "pull_requests", "issues", "workflows"])
            .and(Permissions::read(["checks", "statuses", "metadata"]))
    );
}

#[test]
fn every_credential_intention_lies_within_the_bees_set() {
    let bee = requested(&BEE_SPEC);
    for binding in [
        Binding::Fetch(FetchBinding::default()),
        Binding::Push(PushBinding::default()),
        Binding::OpenPullRequest(OpenPullRequestBinding::default()),
    ] {
        for workflows in [Workflows::Changed, Workflows::Unchanged] {
            assert_eq!(
                Permissions::for_binding(&binding, workflows).outside(&bee),
                None,
                "{binding:?} {workflows:?}"
            );
        }
    }
}

#[test]
fn the_merge_lies_within_the_keepers_set() {
    assert_eq!(Permissions::merge().outside(&requested(&KEEPER_SPEC)), None);
}
