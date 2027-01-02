//! The App manifests: the sign-in App's identity and redirect, user authorisation, permissions
//! and events, the keeper's and the bee's names, permissions and events without user
//! authorisation, the order of [`APP_SPECS`], each role's webhook given exactly when the
//! installation has a URL for it, and that each event comes with a permission the spec holds.

#![cfg(test)]

use std::ffi::OsString;

use mintswarm_config::{
    APP_SPECS, AppSpec, BEE_SPEC, KEEPER_EVENTS, KEEPER_SPEC, PlaneConfig, SIGN_IN_EVENTS,
    SIGN_IN_SPEC, WEBHOOK_ROLES, app_name, load_plane_config, manifest,
};
use mintswarm_domain::project::AppRole;
use serde_json::{Value, json};

const REDIRECT: &str = "http://127.0.0.1:8765/callback";

/// A plane listening on `listen` with `installation` appended.
fn config(listen: &str, installation: &str) -> PlaneConfig {
    let text = format!(
        "listen: {listen}\ndatabase:\n  url: postgres://db/mintswarm\nsecret_store:\n  key: {{ store: file, service: mintswarm-secret-store, account: plane }}\n{installation}"
    );
    load_plane_config(&text, |_: &str| None::<OsString>).expect("the config loads")
}

/// The sign-in manifest for base `mintswarm-acme` on `config`.
fn sign_in(config: &PlaneConfig) -> Value {
    let callback = format!("{}/auth/github/callback", config.installation.public_origin);
    manifest(
        &SIGN_IN_SPEC,
        "mintswarm-acme",
        &config.installation,
        REDIRECT,
        &callback,
    )
}

fn hosted() -> PlaneConfig {
    config(
        "0.0.0.0:8080",
        "installation:\n  public_origin: https://plane.acme.test\n",
    )
}

#[test]
fn the_manifest_names_the_app_and_takes_user_authorisation() {
    let manifest = sign_in(&hosted());
    assert_eq!(manifest["name"], "mintswarm-acme");
    assert_eq!(manifest["url"], "https://plane.acme.test");
    assert_eq!(manifest["public"], false);
    assert_eq!(manifest["redirect_url"], REDIRECT);
    assert_eq!(
        manifest["callback_urls"],
        json!(["https://plane.acme.test/auth/github/callback"])
    );
    assert_eq!(manifest["request_oauth_on_install"], false);
    let description = manifest["description"].as_str().expect("a description");
    assert!(
        description.contains("administration write only to set up branch protection, rulesets and repository settings"),
        "{description}"
    );
    // A manifest has no field for Device Flow or user-token expiry.
    let keys: Vec<&str> = manifest
        .as_object()
        .expect("an object")
        .keys()
        .map(String::as_str)
        .collect();
    for key in keys {
        assert!(
            [
                "name",
                "url",
                "description",
                "public",
                "redirect_url",
                "callback_urls",
                "request_oauth_on_install",
                "hook_attributes",
                "default_permissions",
                "default_events",
            ]
            .contains(&key),
            "{key}"
        );
    }
}

#[test]
fn the_name_is_the_base_with_the_sign_in_suffix() {
    assert_eq!(
        sign_in(&hosted())["name"],
        app_name("mintswarm-acme", AppRole::SignIn)
    );
    assert_eq!(
        app_name("mintswarm-acme", AppRole::SignIn),
        "mintswarm-acme"
    );
}

#[test]
fn the_permissions_are_decision_18s_with_issue_fields() {
    let manifest = sign_in(&hosted());
    assert_eq!(
        manifest["default_permissions"],
        json!({
            "contents": "write",
            "issues": "write",
            "pull_requests": "write",
            "administration": "write",
            "checks": "read",
            "statuses": "read",
            "metadata": "read",
            "members": "read",
            "issue_types": "write",
            "issue_fields": "write",
            "organization_projects": "write",
        })
    );
}

#[test]
fn the_events_are_the_eight_and_no_app_level_event() {
    let manifest = sign_in(&hosted());
    assert_eq!(
        manifest["default_events"],
        json!([
            "branch_protection_rule",
            "branch_protection_configuration",
            "repository_ruleset",
            "member",
            "membership",
            "organization",
            "team",
            "projects_v2_item",
        ])
    );
    for app_level in [
        "installation",
        "installation_repositories",
        "github_app_authorization",
        "push",
    ] {
        assert!(!SIGN_IN_EVENTS.contains(&app_level), "{app_level}");
    }
}

#[test]
fn each_event_comes_with_a_permission_the_spec_holds() {
    let permission = |event: &str| match event {
        "branch_protection_rule" | "branch_protection_configuration" | "repository_ruleset" => {
            "administration"
        }
        "projects_v2_item" => "organization_projects",
        "member" | "membership" | "organization" | "team" => "members",
        other => panic!("no permission known for {other}"),
    };
    for event in SIGN_IN_EVENTS {
        let needed = permission(event);
        assert!(
            SIGN_IN_SPEC
                .default_permissions
                .iter()
                .any(|(name, _)| *name == needed),
            "{event} needs {needed}"
        );
    }
}

#[test]
fn an_explicit_envoy_url_gives_an_active_hook_with_it() {
    let config = config(
        "127.0.0.1:8080",
        "installation:\n  webhook_url:\n    envoy: https://hooks.acme.test/envoy\n",
    );
    assert_eq!(
        sign_in(&config)["hook_attributes"],
        json!({"url": "https://hooks.acme.test/envoy", "active": true})
    );
}

#[test]
fn an_https_origin_gives_the_derived_url() {
    assert_eq!(
        sign_in(&hosted())["hook_attributes"],
        json!({"url": "https://plane.acme.test/github/webhook/envoy", "active": true})
    );
}

#[test]
fn a_loopback_origin_without_a_url_leaves_the_hook_out() {
    let config = config("127.0.0.1:8080", "");
    let manifest = sign_in(&config);
    assert!(manifest.get("hook_attributes").is_none(), "{manifest}");
    for (key, value) in manifest.as_object().expect("an object") {
        if key.contains("hook") {
            let text = value.to_string();
            assert!(
                !text.contains("127.0.0.1") && !text.contains("localhost"),
                "{key}: {text}"
            );
        }
    }
}

/// `spec`'s manifest for base `mintswarm-acme` on `config`.
fn of(spec: &AppSpec, config: &PlaneConfig) -> Value {
    let callback = format!("{}/auth/github/callback", config.installation.public_origin);
    manifest(
        spec,
        "mintswarm-acme",
        &config.installation,
        REDIRECT,
        &callback,
    )
}

#[test]
fn each_spec_names_its_app_by_its_role() {
    for spec in APP_SPECS {
        assert_eq!(
            of(&spec, &hosted())["name"],
            app_name("mintswarm-acme", spec.role),
            "{:?}",
            spec.role
        );
    }
}

#[test]
fn the_keepers_permissions_and_events_are_exactly_its_sets() {
    let manifest = of(&KEEPER_SPEC, &hosted());
    assert_eq!(
        manifest["default_permissions"],
        json!({
            "contents": "write",
            "issues": "write",
            "pull_requests": "write",
            "checks": "write",
            "actions": "write",
            "workflows": "write",
            "merge_queues": "write",
            "issue_types": "read",
            "members": "read",
            "metadata": "read",
            "statuses": "read",
        })
    );
    assert_eq!(
        manifest["default_events"],
        json!([
            "check_run",
            "check_suite",
            "issue_comment",
            "issue_dependencies",
            "issues",
            "merge_group",
            "pull_request",
            "pull_request_review",
            "pull_request_review_comment",
            "pull_request_review_thread",
            "push",
            "status",
            "sub_issues",
            "workflow_job",
            "workflow_run",
        ])
    );
}

#[test]
fn the_bees_permissions_are_exactly_its_set_with_no_event() {
    let manifest = of(&BEE_SPEC, &hosted());
    assert_eq!(
        manifest["default_permissions"],
        json!({
            "contents": "write",
            "pull_requests": "write",
            "issues": "write",
            "workflows": "write",
            "checks": "read",
            "statuses": "read",
            "metadata": "read",
        })
    );
    assert_eq!(manifest["default_events"], json!([]));
}

#[test]
fn neither_the_keeper_nor_the_bee_takes_user_authorisation() {
    for spec in [KEEPER_SPEC, BEE_SPEC] {
        let manifest = of(&spec, &hosted());
        assert!(manifest.get("callback_urls").is_none(), "{manifest}");
        assert!(
            manifest.get("request_oauth_on_install").is_none(),
            "{manifest}"
        );
    }
}

#[test]
fn each_keeper_event_comes_with_a_permission_the_spec_holds() {
    let permission = |event: &str| match event {
        "check_run" | "check_suite" => "checks",
        "issue_comment" | "issue_dependencies" | "issues" | "sub_issues" => "issues",
        "pull_request"
        | "pull_request_review"
        | "pull_request_review_comment"
        | "pull_request_review_thread" => "pull_requests",
        "push" => "contents",
        "status" => "statuses",
        "workflow_job" | "workflow_run" => "actions",
        "merge_group" => "merge_queues",
        other => panic!("no permission known for {other}"),
    };
    for event in KEEPER_EVENTS {
        let needed = permission(event);
        assert!(
            KEEPER_SPEC
                .default_permissions
                .iter()
                .any(|(name, _)| *name == needed),
            "{event} needs {needed}"
        );
    }
}

#[test]
fn the_specs_hold_each_role_once_sign_in_first() {
    assert_eq!(APP_SPECS[0].role, AppRole::SignIn);
    for role in AppRole::ALL {
        assert_eq!(
            APP_SPECS.iter().filter(|spec| spec.role == *role).count(),
            1,
            "{role:?}"
        );
    }
}

#[test]
fn each_role_takes_its_own_path_on_an_https_origin() {
    for spec in APP_SPECS {
        let segment = WEBHOOK_ROLES
            .iter()
            .find(|(role, _)| *role == spec.role)
            .map(|(_, segment)| *segment)
            .expect("a segment per role");
        assert_eq!(
            of(&spec, &hosted())["hook_attributes"],
            json!({
                "url": format!("https://plane.acme.test/github/webhook/{segment}"),
                "active": true,
            }),
            "{:?}",
            spec.role
        );
    }
}

#[test]
fn a_loopback_origin_without_a_url_leaves_every_hook_out() {
    let config = config("127.0.0.1:8080", "");
    for spec in APP_SPECS {
        let manifest = of(&spec, &config);
        assert!(manifest.get("hook_attributes").is_none(), "{manifest}");
    }
}
