//! `mintswarm-server project setup memories` against the fake GitHub, from an empty bare
//! repository: the first run creates `mintswarm-memories` with an empty tree and both rulesets,
//! and a second run changes neither. The binary runs with only a temporary `HOME`, the three
//! role configs and a `PATH` holding a work-tree `git` fake in its environment.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::os::unix::fs::PermissionsExt;

use mintswarm_domain::vcs::BranchName;
use mintswarm_github::EMPTY_TREE;
use mintswarm_github::test_fixtures::fake_github::{FakeApp, FakeGitHub, FakeInstallation};
use mintswarm_server::setup_memories::{
    CHANGE_RULESET, STORE_RULESET, differences, expected_change, expected_store,
};
use support::{
    BEE_APP_ID, BEE_CLIENT, BEE_SLUG, ENVOY_APP_ID, ENVOY_CLIENT, ENVOY_SLUG, Home, KEEPER_APP_ID,
    KEEPER_CLIENT, KEEPER_SLUG, binary, public_key, temp_dir,
};

const BRANCH: &str = "mintswarm-memories";

const SETUP: &str = "\
project: p
repositories:
  - { repo_key: a, repo: acme/widgets, work_branch: main }
trackers:
  - { tracker_key: issues, repo: acme/widgets }
locations:
  definitions: { repo: acme/widgets, ref: main, path: .mintswarm }
memories: { backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }
decision_tracker: issues
";

fn permissions(grants: &[(&str, &str)]) -> BTreeMap<String, String> {
    grants
        .iter()
        .map(|(name, level)| ((*name).to_owned(), (*level).to_owned()))
        .collect()
}

#[test]
fn the_step_sets_up_the_store_on_an_empty_repository_once() {
    let home = Home::new();
    home.put_keeper();
    home.put_envoy();
    let setup = home.path().join("project-setup.yaml");
    std::fs::write(&setup, SETUP).unwrap();
    let bin = home.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let git = bin.join("git");
    std::fs::write(&git, "#!/bin/sh\necho false\n").unwrap();
    std::fs::set_permissions(&git, std::fs::Permissions::from_mode(0o755)).unwrap();

    let fake_dir = temp_dir();
    let fake = FakeGitHub::builder(fake_dir.path(), "acme/widgets")
        .app(FakeApp {
            app_id: BEE_APP_ID,
            client_id: BEE_CLIENT.to_owned(),
            slug: BEE_SLUG.to_owned(),
            public_key_pem: Some(public_key().to_vec()),
            installation: Some(FakeInstallation {
                id: 4242,
                permissions: permissions(&[("contents", "write"), ("metadata", "read")]),
            }),
        })
        .app(FakeApp {
            app_id: KEEPER_APP_ID,
            client_id: KEEPER_CLIENT.to_owned(),
            slug: KEEPER_SLUG.to_owned(),
            public_key_pem: Some(public_key().to_vec()),
            installation: None,
        })
        .app(FakeApp {
            app_id: ENVOY_APP_ID,
            client_id: ENVOY_CLIENT.to_owned(),
            slug: ENVOY_SLUG.to_owned(),
            public_key_pem: None,
            installation: Some(FakeInstallation {
                id: 77,
                permissions: permissions(&[("administration", "write"), ("metadata", "read")]),
            }),
        })
        .start()
        .unwrap();
    assert_eq!(fake.branch(BRANCH), None);

    let vars: Vec<(&str, OsString)> = vec![
        ("HOME", home.path().as_os_str().to_owned()),
        (
            "MSW_APP_CONFIG",
            home.config("bee-app.json").into_os_string(),
        ),
        (
            "MSW_KEEPER_CONFIG",
            home.config("keeper-app.json").into_os_string(),
        ),
        (
            "MSW_ENVOY_CONFIG",
            home.config("envoy-app.json").into_os_string(),
        ),
        ("PATH", bin.into_os_string()),
    ];
    let vars: Vec<(&str, &OsString)> = vars.iter().map(|(name, value)| (*name, value)).collect();
    let (api, web) = (fake.api_base(), fake.web_base());
    let setup = setup.to_str().unwrap();
    let run = || {
        binary(
            &[
                "project",
                "setup",
                "memories",
                "--setup",
                setup,
                "--github-api",
                &api,
                "--github-web",
                &web,
            ],
            &vars,
        )
    };

    let first = run();
    assert_eq!(
        first.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&first.stderr)
    );
    assert_eq!(fake.tree_of(BRANCH).as_deref(), Some(EMPTY_TREE));
    let head = fake.branch(BRANCH);
    let rulesets = fake.rulesets();
    let names: Vec<&str> = rulesets
        .iter()
        .map(|(_, ruleset)| ruleset.name.as_str())
        .collect();
    assert_eq!(names, [STORE_RULESET, CHANGE_RULESET]);
    let expected = [
        expected_store(KEEPER_APP_ID, &BranchName(BRANCH.to_owned())),
        expected_change(BEE_APP_ID),
    ];
    for ((_, found), want) in rulesets.iter().zip(&expected) {
        assert!(differences(want, found).is_empty(), "{}", want.name);
    }
    let writes = fake.writes();

    let second = run();
    assert_eq!(
        second.status.code(),
        Some(0),
        "{}",
        String::from_utf8_lossy(&second.stderr)
    );
    assert_eq!(fake.branch(BRANCH), head);
    assert_eq!(fake.rulesets(), rulesets);
    assert_eq!(fake.writes(), writes);
}
