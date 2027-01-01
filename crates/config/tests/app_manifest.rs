//! The sign-in App's manifest: its identity and redirect, user authorisation, permissions and
//! events, the webhook given exactly when the installation has a URL for the envoy, that each
//! event comes with a permission the spec holds, and the manifest check that names each field
//! GitHub's documented limits refuse.

#![cfg(test)]

use std::ffi::OsString;

use mintswarm_config::{
    PlaneConfig, SIGN_IN_EVENTS, SIGN_IN_SPEC, app_name, check_manifest, load_plane_config,
    manifest,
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

#[test]
fn the_sign_in_manifest_passes_its_check() {
    assert_eq!(
        check_manifest(&sign_in(&hosted()), &SIGN_IN_SPEC),
        Vec::<String>::new()
    );
    let hooked = config(
        "0.0.0.0:8080",
        "installation:\n  public_origin: https://plane.acme.test\n  webhook_url:\n    envoy: https://hooks.acme.test/envoy\n",
    );
    assert_eq!(
        check_manifest(&sign_in(&hooked), &SIGN_IN_SPEC),
        Vec::<String>::new()
    );
}

/// A change made to a manifest.
type Change = dyn Fn(&mut Value);

#[test]
fn each_refused_field_is_named() {
    let changed = |change: &Change| {
        let mut manifest = sign_in(&hosted());
        change(&mut manifest);
        check_manifest(&manifest, &SIGN_IN_SPEC)
    };
    let cases: [(&Change, &str); 10] = [
        (
            &|m| m["name"] = json!("a".repeat(35)),
            "name: longer than 34 characters",
        ),
        (
            &|m| m["name"] = json!("mintswarm acme"),
            "name: not made of letters, digits and -",
        ),
        (&|m| m["name"] = json!(""), "name: missing"),
        (
            &|m| m["url"] = json!("plane.acme.test"),
            "url: not an absolute http or https URL",
        ),
        (
            &|m| m["redirect_url"] = json!("ftp://127.0.0.1/"),
            "redirect_url: not an absolute http or https URL",
        ),
        (
            &|m| m["callback_urls"] = json!(["/auth/github/callback"]),
            "callback_urls: not absolute http or https URLs",
        ),
        (
            &|m| {
                m["hook_attributes"] =
                    json!({"url": "http://hooks.acme.test/envoy", "active": true})
            },
            "hook_attributes.url: not an https URL",
        ),
        (
            &|m| m["default_permissions"]["contents"] = json!("read"),
            "default_permissions: not the role's permissions",
        ),
        (
            &|m| m["default_events"] = json!(["push"]),
            "default_events: not the role's events",
        ),
        (
            &|m| {
                m.as_object_mut()
                    .expect("an object")
                    .remove("callback_urls");
            },
            "callback_urls: not absolute http or https URLs",
        ),
    ];
    for (change, field) in cases {
        assert_eq!(changed(change), [field]);
    }
    assert_eq!(check_manifest(&sign_in(&hosted()), &SIGN_IN_SPEC).len(), 0);
}
