//! The GitHub App manifests `mintswarm-server setup apps` posts through GitHub's manifest flow,
//! built from one [`AppSpec`] per App role: its permissions, the events it subscribes to and
//! whether it takes user authorisation. Only the sign-in App's spec, [`SIGN_IN_SPEC`], exists
//! yet.
//!
//! [`SIGN_IN_EVENTS`] is the one list of the events the sign-in App subscribes to: the manifest's
//! `default_events` and the webhook receiver's expected events for the envoy both come from it.
//! The App-level events, `installation`, `installation_repositories` and
//! `github_app_authorization`, reach every App without a subscription and are not in it.
//!
//! [`manifest`] gives an App's webhook as `hook_attributes` exactly when the installation has a
//! webhook URL for its role; with none, it leaves `hook_attributes` out, which creates the App
//! with its webhook inactive and its `default_events` kept. A manifest has no field for Device
//! Flow or for user-token expiry, so `setup apps` walks the operator through both after creation.

use mintswarm_domain::project::AppRole;
use serde_json::{Map, Value, json};

use crate::installation::InstallationSettings;
use crate::plane::app_name;

/// One App role's manifest settings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AppSpec {
    /// The role the App plays, which its name suffix and webhook URL come from.
    pub role: AppRole,
    /// The App's description, shown on its GitHub page and its install page.
    pub description: &'static str,
    /// `default_permissions`: each permission's name and its access, `read` or `write`.
    pub default_permissions: &'static [(&'static str, &'static str)],
    /// `default_events`: the events the App subscribes to.
    pub events: &'static [&'static str],
    /// Whether the App takes user authorisation, and so carries `callback_urls`.
    pub user_authorisation: bool,
}

/// The events the sign-in App subscribes to: the rule and protection events, which come only
/// with `administration`, the membership events, and the organisation projects' item event (design
/// #634 decision 18). The App-level events are left out, since they come without a subscription.
pub const SIGN_IN_EVENTS: [&str; 8] = [
    "branch_protection_rule",
    "branch_protection_configuration",
    "repository_ruleset",
    "member",
    "membership",
    "organization",
    "team",
    "projects_v2_item",
];

/// The sign-in App's spec: the permissions of design #634 decision 18 with `issue_fields` write,
/// the events of [`SIGN_IN_EVENTS`], and user authorisation.
pub const SIGN_IN_SPEC: AppSpec = AppSpec {
    role: AppRole::SignIn,
    description: "Signs people in to mintswarm and acts on GitHub as the signed-in person, within \
        what that person may do. It asks for administration write only to set up branch \
        protection, rulesets and repository settings when the person asks mintswarm to configure \
        a repository, and uses it for nothing else.",
    default_permissions: &[
        ("contents", "write"),
        ("issues", "write"),
        ("pull_requests", "write"),
        ("administration", "write"),
        ("checks", "read"),
        ("statuses", "read"),
        ("metadata", "read"),
        ("members", "read"),
        ("issue_types", "write"),
        ("issue_fields", "write"),
        ("organization_projects", "write"),
    ],
    events: &SIGN_IN_EVENTS,
    user_authorisation: true,
};

/// The JSON manifest of the App `spec` describes, for an installation whose Apps share the base
/// name `base`:
///
/// - `name` is [`app_name`] of `base` and the spec's role, `url` is
///   [`InstallationSettings::public_origin`], with the description and `public: false`;
/// - `redirect_url` is `redirect_url`, where GitHub sends the browser back with the code;
/// - with user authorisation, `callback_urls` is `[callback_url]` and
///   `request_oauth_on_install` is false;
/// - `default_permissions` and `default_events` are the spec's;
/// - `hook_attributes` is `{url, active: true}` exactly when the installation has a webhook URL
///   for the role, and absent otherwise, which creates the App with its webhook inactive.
pub fn manifest(
    spec: &AppSpec,
    base: &str,
    installation: &InstallationSettings,
    redirect_url: &str,
    callback_url: &str,
) -> Value {
    let mut map = Map::new();
    map.insert("name".into(), json!(app_name(base, spec.role)));
    map.insert("url".into(), json!(installation.public_origin));
    map.insert("description".into(), json!(spec.description));
    map.insert("public".into(), json!(false));
    map.insert("redirect_url".into(), json!(redirect_url));
    if spec.user_authorisation {
        map.insert("callback_urls".into(), json!([callback_url]));
        map.insert("request_oauth_on_install".into(), json!(false));
    }
    if let Some(url) = installation.webhook_url(spec.role) {
        map.insert(
            "hook_attributes".into(),
            json!({"url": url, "active": true}),
        );
    }
    let permissions: Map<String, Value> = spec
        .default_permissions
        .iter()
        .map(|(name, access)| ((*name).to_owned(), json!(access)))
        .collect();
    map.insert("default_permissions".into(), Value::Object(permissions));
    map.insert("default_events".into(), json!(spec.events));
    Value::Object(map)
}
