//! The GitHub App manifests `mintswarm-server setup apps` posts through GitHub's manifest flow,
//! built from one [`AppSpec`] per App role: its permissions, the events it subscribes to and
//! whether it takes user authorisation: [`SIGN_IN_SPEC`], [`KEEPER_SPEC`] and [`BEE_SPEC`], which
//! [`APP_SPECS`] lists in the order `setup apps` creates them.
//!
//! [`SIGN_IN_EVENTS`] and [`KEEPER_EVENTS`] are the one lists of the events the sign-in App and
//! the keeper App subscribe to: each manifest's `default_events` and the webhook receiver's
//! expected events for the envoy and the keeper come from them. The bee subscribes to no event.
//! The App-level events, `installation`, `installation_repositories` and
//! `github_app_authorization`, reach every App without a subscription and are in neither list.
//!
//! [`manifest`] gives an App's webhook as `hook_attributes` exactly when the installation has a
//! webhook URL for its role; with none, it leaves `hook_attributes` out, which creates the App
//! with its webhook inactive and its `default_events` kept. A manifest has no field for Device
//! Flow or for user-token expiry, so `setup apps` walks the operator through both after creation.
//!
//! [`check_manifest`] gives the fields GitHub's form would refuse, so a tool reports them before
//! the page instead of leaving them to GitHub's form, whose refusal never reaches it.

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

/// The events the keeper App subscribes to: the repository events the control plane watches, for
/// its checks, issues, pull requests, reviews, pushes and statuses, with the workflow and merge
/// queue events of design #634 decision 18, in alphabetical order. The App-level events are left
/// out, since they come without a subscription.
pub const KEEPER_EVENTS: [&str; 15] = [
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
];

/// The keeper App's spec: the plane permission set, with `actions` write for approving workflow
/// runs and `workflows` and `merge_queues` write of design #634 decision 18, the events of
/// [`KEEPER_EVENTS`], and no user authorisation.
pub const KEEPER_SPEC: AppSpec = AppSpec {
    role: AppRole::Keeper,
    description: "The control plane of this mintswarm installation: it receives the \
        repositories' webhooks, records decisions on issues and pull requests, and merges the \
        pull requests that are approved.",
    default_permissions: &[
        ("contents", "write"),
        ("issues", "write"),
        ("pull_requests", "write"),
        ("checks", "write"),
        ("actions", "write"),
        ("workflows", "write"),
        ("merge_queues", "write"),
        ("issue_types", "read"),
        ("members", "read"),
        ("metadata", "read"),
        ("statuses", "read"),
    ],
    events: &KEEPER_EVENTS,
    user_authorisation: false,
};

/// The bee App's spec: the permissions the installation's jobs are done with, no event and no
/// user authorisation.
pub const BEE_SPEC: AppSpec = AppSpec {
    role: AppRole::Bee,
    description: "Runs the jobs of this mintswarm installation: it pushes branches, opens pull \
        requests and comments on issues.",
    default_permissions: &[
        ("contents", "write"),
        ("pull_requests", "write"),
        ("issues", "write"),
        ("workflows", "write"),
        ("checks", "read"),
        ("statuses", "read"),
        ("metadata", "read"),
    ],
    events: &[],
    user_authorisation: false,
};

/// Every App role's spec, in the order `setup apps` creates the Apps: the sign-in App, the
/// keeper, then the bee.
pub const APP_SPECS: [AppSpec; 3] = [SIGN_IN_SPEC, KEEPER_SPEC, BEE_SPEC];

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

/// The longest App name GitHub's form takes, from GitHub's documentation.
pub const MAX_APP_NAME: usize = 34;

/// The fields of `manifest` that GitHub's documented limits refuse, or that differ from `spec`,
/// each as `FIELD: why`, in the manifest's field order; empty when it passes:
///
/// - `name`: 1 to [`MAX_APP_NAME`] characters, each an ASCII letter, digit or `-`;
/// - `url`, `redirect_url` and each of `callback_urls`: absolute http or https URLs;
/// - `hook_attributes.url`, when there is a hook: an https URL;
/// - `default_permissions` and `default_events`: exactly `spec`'s.
pub fn check_manifest(manifest: &Value, spec: &AppSpec) -> Vec<String> {
    let mut refused = Vec::new();
    name_and_url(manifest, &mut refused);
    redirect_url(manifest, &mut refused);
    if spec.user_authorisation {
        let callbacks = manifest.get("callback_urls").and_then(Value::as_array);
        let good = callbacks.is_some_and(|urls| {
            !urls.is_empty()
                && urls
                    .iter()
                    .all(|url| url.as_str().is_some_and(|url| absolute_url(url, false)))
        });
        if !good {
            refused.push("callback_urls: not absolute http or https URLs".to_owned());
        }
    }
    hook_url(manifest, &mut refused);
    let permissions: Map<String, Value> = spec
        .default_permissions
        .iter()
        .map(|(name, access)| ((*name).to_owned(), json!(access)))
        .collect();
    if manifest.get("default_permissions") != Some(&Value::Object(permissions)) {
        refused.push("default_permissions: not the role's permissions".to_owned());
    }
    if manifest.get("default_events") != Some(&json!(spec.events)) {
        refused.push("default_events: not the role's events".to_owned());
    }
    refused
}

/// The lowest port a loopback redirect may name, above the privileged ones.
pub const MIN_LOOPBACK_PORT: u16 = 1024;

/// The fields of a manifest whose redirect a loopback listener takes, such as the dogfood
/// `store-credentials.sh create` runs, that GitHub's documented limits or that listener refuse,
/// each as `FIELD: why`, in the manifest's field order; empty when it passes. It checks `name`,
/// `url` and `hook_attributes.url` as [`check_manifest`] does, and also:
///
/// - `redirect_url`: `http://127.0.0.1:PORT/`, with PORT from [`MIN_LOOPBACK_PORT`] to 65535;
/// - `public`: false.
///
/// Its permissions and events are the role's own manifest's, so they are not checked.
pub fn check_loopback_manifest(manifest: &Value) -> Vec<String> {
    let mut refused = Vec::new();
    name_and_url(manifest, &mut refused);
    if loopback_redirect_port(manifest).is_none() {
        refused.push(format!(
            "redirect_url: not http://127.0.0.1:PORT/ with PORT from {MIN_LOOPBACK_PORT} to 65535"
        ));
    }
    hook_url(manifest, &mut refused);
    if manifest.get("public") != Some(&Value::Bool(false)) {
        refused.push("public: not false".to_owned());
    }
    refused
}

/// The port of `manifest`'s `redirect_url` when it is `http://127.0.0.1:PORT/` with PORT from
/// [`MIN_LOOPBACK_PORT`] to 65535, written without a leading zero.
pub fn loopback_redirect_port(manifest: &Value) -> Option<u16> {
    let url = manifest.get("redirect_url").and_then(Value::as_str)?;
    let port = url.strip_prefix("http://127.0.0.1:")?.strip_suffix('/')?;
    if port.starts_with('0') || !port.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    port.parse::<u16>()
        .ok()
        .filter(|port| *port >= MIN_LOOPBACK_PORT)
}

/// The `name` and `url` refusals of `manifest`.
fn name_and_url(manifest: &Value, refused: &mut Vec<String>) {
    match manifest.get("name").and_then(Value::as_str) {
        None | Some("") => refused.push("name: missing".to_owned()),
        Some(name) if name.chars().count() > MAX_APP_NAME => {
            refused.push(format!("name: longer than {MAX_APP_NAME} characters"));
        }
        Some(name) if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '-') => {
            refused.push("name: not made of letters, digits and -".to_owned());
        }
        Some(_) => {}
    }
    if !manifest
        .get("url")
        .and_then(Value::as_str)
        .is_some_and(|url| absolute_url(url, false))
    {
        refused.push("url: not an absolute http or https URL".to_owned());
    }
}

/// The `redirect_url` refusal of `manifest`.
fn redirect_url(manifest: &Value, refused: &mut Vec<String>) {
    if !manifest
        .get("redirect_url")
        .and_then(Value::as_str)
        .is_some_and(|url| absolute_url(url, false))
    {
        refused.push("redirect_url: not an absolute http or https URL".to_owned());
    }
}

/// The `hook_attributes.url` refusal of `manifest`, when it has a hook.
fn hook_url(manifest: &Value, refused: &mut Vec<String>) {
    if let Some(hook) = manifest.get("hook_attributes")
        && !hook
            .get("url")
            .and_then(Value::as_str)
            .is_some_and(|url| absolute_url(url, true))
    {
        refused.push("hook_attributes.url: not an https URL".to_owned());
    }
}

/// Whether `url` is an absolute https URL, or also http unless `https_only`, with a host.
fn absolute_url(url: &str, https_only: bool) -> bool {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://").filter(|_| !https_only));
    rest.is_some_and(|rest| {
        let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
        !host.is_empty() && !url.chars().any(|c| c.is_whitespace() || c.is_control())
    })
}
