//! The settings-location checks of `project fields check` (#900's re-scope of #313), made after
//! the field roles and writing nothing to `field_maps`:
//!
//! - **CODEOWNERS:** the CODEOWNERS file at the settings location's head, read with the
//!   operator's token, has a rule with owners covering each of the location's documents:
//!   `settings.yaml`, each tracker's mapping, `trust.yaml`, each repository settings document
//!   and a path under `permissions/`, or `config.yaml` alone in the legacy shape. A missing
//!   file is an error, and so is an uncovered path, every one named.
//! - **Code-owner review:** a ruleset rule on the settings ref requires code-owner review. Only
//!   rulesets count: classic branch protection is not read, and the error says so.
//! - **Roles:** each tracker's serves report, from [`probe_project`] with the keeper's key, and
//!   the bee's when the settings name it. A tracker whose serves report lacks its record role,
//!   or that has no report, is an error, whatever the probe failure behind it, an uncovered
//!   tracker or a mapping that is missing or does not load among them. Without a keeper in the settings, a warning that the roles were not checked.
//! - **Fork:** when the settings, or the definitions, are on the work branch of a code repository
//!   that is a fork, a warning naming the parent (`fork` and `fork_definitions`), since every
//!   pull request from the work branch carries them upstream; never an error. Each repository's
//!   parent is read once, with the operator's token.
//!
//! The App keys are read once from the SecretStore, used only to build the probe's token
//! clients, and dropped with them: no key, and no detail of a key's error, is printed.
//!
//! Each result is one line on stdout: `ok <check>`, `warning <check>: <what>` or
//! `error <check>: <what>`, with the serves reports as `serves <tracker> ...` lines.

use std::io::Write;
use std::sync::Arc;
use std::time::Duration;

use mintswarm_config::PlaneConfig;
use mintswarm_core::app_keys::{app_token_client, read_app_keys};
use mintswarm_core::ext::PgSecretStore;
use mintswarm_core::pins::github::GitHubPinHost;
use mintswarm_core::pins::{HostedRepo, PinHost};
use mintswarm_core::plane;
use mintswarm_core::probe::github::GitHubProbeHost;
use mintswarm_core::probe::{ProbeFailure, probe_project};
use mintswarm_core::tracker::sources::token_sources_of;
use mintswarm_domain::codeowners;
use mintswarm_domain::hosting::CODEOWNERS_PATHS;
use mintswarm_domain::project::{AppRole, ProjectRecord};
use mintswarm_domain::tracker::{Kinds, Login};
use mintswarm_domain::vcs::RepoPath;
use mintswarm_github::{
    Clock, ContentLimiter, GitHubReads, KeyStoreEnv, KeyStoreError, Rule, RulesetClient, Token,
    Tools, plane_installation_permissions,
};

use super::{OperatorTokens, line, split};
use crate::serve::{app_pairs, load_keeper};
use crate::setup_fork::upstream_advice;

/// Why the CODEOWNERS and the review checks matter, printed with their errors.
const REASON: &str = "settings steer the factory, so a change to them needs a code owner's review";

/// How long the App keys' read waits for the SecretStore before the roles check gives up.
const KEY_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// How often the App keys' read retries while the SecretStore cannot be read.
const KEY_READ_INTERVAL: Duration = Duration::from_secs(1);

/// What the settings checks read through.
pub(crate) struct Inputs<'a> {
    /// The plane's settings: the database, the SecretStore and the Apps.
    pub(crate) config: &'a PlaneConfig,
    /// The project's record.
    pub(crate) record: &'a ProjectRecord,
    /// GitHub's REST API.
    pub(crate) api: &'a str,
    /// The operator's token.
    pub(crate) token: &'a Token,
    /// The pin host over the operator's token.
    pub(crate) host: &'a GitHubPinHost<OperatorTokens>,
    /// The key store's environment the SecretStore opens with.
    pub(crate) env: Result<KeyStoreEnv, KeyStoreError>,
}

/// Makes the settings checks, printing each result on `out`; whether any is an error.
pub(crate) async fn run(inputs: Inputs<'_>, out: &mut impl Write) -> bool {
    let mut failed = false;
    failed |= codeowners_check(&inputs, out).await;
    failed |= review_check(&inputs, out).await;
    fork_check(&inputs, out).await;
    failed |= roles_check(inputs, out).await;
    failed
}

fn error(out: &mut impl Write, check: &str, what: &str) -> bool {
    line(out, &format!("error {check}: {what}"));
    true
}

fn warning(out: &mut impl Write, check: &str, what: &str) {
    line(out, &format!("warning {check}: {what}"));
}

/// `name` under the location's `path`, from the repository's root.
fn at_location(path: &str, name: &str) -> String {
    let path = path.trim_end_matches('/');
    if path.is_empty() {
        name.to_owned()
    } else {
        format!("{path}/{name}")
    }
}

/// The paths of the location's documents CODEOWNERS must cover, from the repository's root:
/// `settings.yaml`, each tracker's mapping, `trust.yaml`, each code repository's repository
/// settings document and a path under `permissions/`; `config.yaml` alone in the legacy shape,
/// which holds them all.
/// Each path is given with the name an uncovered one is reported by: the path itself, but for
/// the stand-in under `permissions/`, reported as the grants' template.
fn document_paths(record: &ProjectRecord, path: &str, legacy: bool) -> Vec<(String, String)> {
    if legacy {
        let config = at_location(path, "config.yaml");
        return vec![(config.clone(), config)];
    }
    let mut names = vec!["settings.yaml".to_owned()];
    for tracker in record.trackers() {
        let name = format!("mappings/{}.yaml", tracker.mapping);
        if !names.contains(&name) {
            names.push(name);
        }
    }
    names.push("trust.yaml".to_owned());
    for repository in record.repositories() {
        names.push(format!("repository-settings/{}.yaml", repository.repo_key));
    }
    let mut paths: Vec<(String, String)> = names
        .iter()
        .map(|name| {
            let at = at_location(path, name);
            (at.clone(), at)
        })
        .collect();
    paths.push((
        at_location(path, "permissions/agent/capability/name.yaml"),
        at_location(path, "permissions/<agent>/<capability>/<name>.yaml"),
    ));
    paths
}

/// The CODEOWNERS check; whether it is an error.
async fn codeowners_check(inputs: &Inputs<'_>, out: &mut impl Write) -> bool {
    const CHECK: &str = "codeowners";
    let location = inputs.record.settings();
    let repo = HostedRepo::of_location(location);
    let head = match inputs.host.branch_head(&repo, &location.git_ref).await {
        Ok(head) => head,
        Err(cause) => {
            return error(
                out,
                CHECK,
                &format!("the settings location's head cannot be read: {cause}"),
            );
        }
    };
    let mut text = None;
    for candidate in CODEOWNERS_PATHS {
        let path = RepoPath(candidate.as_bytes().to_vec());
        match inputs.host.read_file(&repo, &head, &path).await {
            Ok(Some(bytes)) => {
                text = Some(String::from_utf8_lossy(&bytes).into_owned());
                break;
            }
            Ok(None) => {}
            Err(cause) => {
                return error(out, CHECK, &format!("{candidate} cannot be read: {cause}"));
            }
        }
    }
    let Some(text) = text else {
        return error(
            out,
            CHECK,
            &format!(
                "{} has no CODEOWNERS file at {}; {REASON}",
                location.repository, head.0
            ),
        );
    };
    let settings = RepoPath(at_location(&location.path, "settings.yaml").into_bytes());
    let legacy = match inputs.host.read_file(&repo, &head, &settings).await {
        Ok(found) => found.is_none(),
        Err(cause) => {
            return error(
                out,
                CHECK,
                &format!("settings.yaml cannot be read: {cause}"),
            );
        }
    };
    let parsed = codeowners::parse(&text);
    let uncovered: Vec<String> = document_paths(inputs.record, &location.path, legacy)
        .into_iter()
        .filter(|(path, _)| {
            !parsed
                .rules
                .matching_rule(path)
                .is_some_and(|rule| !rule.owners.is_empty())
        })
        .map(|(_, named)| named)
        .collect();
    if uncovered.is_empty() {
        line(out, &format!("ok {CHECK}"));
        return false;
    }
    error(
        out,
        CHECK,
        &format!(
            "no CODEOWNERS rule gives {} an owner; {REASON}",
            uncovered.join(", ")
        ),
    )
}

/// The code-owner review check, from rulesets alone; whether it is an error.
async fn review_check(inputs: &Inputs<'_>, out: &mut impl Write) -> bool {
    const CHECK: &str = "code_owner_review";
    let location = inputs.record.settings();
    let (owner, name) = split(&location.repository);
    let client = match RulesetClient::new(
        inputs.api,
        owner,
        name,
        Arc::new(ContentLimiter::new(Clock::system())),
    ) {
        Ok(client) => client,
        Err(cause) => return error(out, CHECK, &format!("the rulesets cannot be read: {cause}")),
    };
    let rules = match client.branch_rules(inputs.token, &location.git_ref).await {
        Ok(rules) => rules,
        Err(cause) => {
            return error(
                out,
                CHECK,
                &format!(
                    "the rules of {} cannot be read: {cause}",
                    location.git_ref.0
                ),
            );
        }
    };
    let required = rules.iter().any(
        |rule| matches!(&rule.rule, Rule::PullRequest(pull) if pull.require_code_owner_review),
    );
    if required {
        line(out, &format!("ok {CHECK}"));
        return false;
    }
    error(
        out,
        CHECK,
        &format!(
            "no ruleset requires code-owner review on {} of {} (classic branch protection is \
             not read); {REASON}",
            location.git_ref.0, location.repository
        ),
    )
}

/// The fork checks of the settings and the definitions, warnings at most.
async fn fork_check(inputs: &Inputs<'_>, out: &mut impl Write) {
    let record = inputs.record;
    // Each repository's parent as read, by its locator in ASCII lower case, or the warning its
    // read gave.
    let mut parents: Vec<(String, Result<Option<String>, String>)> = Vec::new();
    for (check, what, location) in [
        ("fork", "settings", record.settings()),
        ("fork_definitions", "definitions", record.definitions()),
    ] {
        if !record.in_tree(location) {
            continue;
        }
        let key = location.repository.to_ascii_lowercase();
        let index = match parents.iter().position(|(seen, _)| *seen == key) {
            Some(index) => index,
            None => {
                let read = read_parent(inputs, &location.repository).await;
                parents.push((key, read));
                parents.len() - 1
            }
        };
        match &parents[index].1 {
            Ok(None) => {}
            Ok(Some(parent)) => warning(
                out,
                check,
                &upstream_advice(what, &location.repository, parent, &location.git_ref.0),
            ),
            Err(why) => warning(out, check, why),
        }
    }
}

/// The parent of `repository` read with the operator's token, or the warning a failed read
/// gives.
async fn read_parent(inputs: &Inputs<'_>, repository: &str) -> Result<Option<String>, String> {
    let (owner, name) = split(repository);
    let reads = GitHubReads::new(
        inputs.api,
        owner,
        name,
        Kinds::issue_types([]),
        Vec::new(),
        Login(String::new()),
    )
    .map_err(|cause| format!("the repository cannot be read: {cause}"))?;
    reads
        .read_fork_parent(inputs.token)
        .await
        .map_err(|cause| format!("whether {repository} is a fork cannot be read: {cause}"))
}

/// The roles check through the probe; whether it is an error. The App keys are read once, here,
/// and go only into the probe's token clients.
async fn roles_check(inputs: Inputs<'_>, out: &mut impl Write) -> bool {
    const CHECK: &str = "roles";
    let config = inputs.config;
    if !config.apps.contains_key(&AppRole::Keeper) {
        warning(
            out,
            CHECK,
            "the settings name no keeper, so the roles each tracker serves were not checked",
        );
        return false;
    }
    let Ok(store) = PgSecretStore::open(&config.secret_store, &Tools::default(), inputs.env).await
    else {
        return error(out, CHECK, "the SecretStore cannot be opened");
    };
    let Ok(pool) = plane::database_config(&config.database)
        .map_err(|_| ())
        .and_then(|db| plane::open_pool(&db).map_err(|_| ()))
    else {
        return error(out, CHECK, "the database cannot be opened");
    };
    let mut roles = vec![AppRole::Keeper];
    if config.apps.contains_key(&AppRole::Bee) {
        roles.push(AppRole::Bee);
    }
    let reading = read_app_keys(
        &pool,
        &store,
        &config.apps,
        &roles,
        KEY_READ_INTERVAL,
        |_| {},
    );
    let Ok(mut keys) = tokio::time::timeout(KEY_READ_TIMEOUT, reading).await else {
        return error(
            out,
            CHECK,
            "the App keys cannot be read from the SecretStore",
        );
    };
    // The keeper's and the bee's clients carry the token sources of the config's projects.
    let sources = token_sources_of(&config.projects);
    let Some(Ok(keeper)) = keys
        .remove(&AppRole::Keeper)
        .map(|read| load_keeper(inputs.api, &config.apps, read, sources.clone()))
    else {
        return error(
            out,
            CHECK,
            "the keeper's key cannot be read, or does not sign as the keeper App",
        );
    };
    let mut apps = vec![(AppRole::Keeper, Arc::clone(&keeper.tokens))];
    if let (Some(Ok(entry)), Some(app)) =
        (keys.remove(&AppRole::Bee), config.apps.get(&AppRole::Bee))
        && let Ok(client) = app_token_client(
            inputs.api,
            AppRole::Bee,
            app,
            &entry,
            Clock::system(),
            sources,
        )
    {
        apps.push((
            AppRole::Bee,
            Arc::new(client.with_limit(plane_installation_permissions())),
        ));
    }
    drop(keys);
    let host = GitHubProbeHost::new(
        GitHubPinHost::new(inputs.api, Arc::clone(&keeper.tokens), keeper.bot.clone()),
        apps,
    );
    let report = probe_project(inputs.record, &host, &app_pairs(&config.apps)).await;
    drop(host);
    drop(keeper);
    for serves in &report.serves {
        let roles: Vec<&str> = serves.serves.iter().map(|role| role.as_str()).collect();
        let roles = if roles.is_empty() {
            "none".to_owned()
        } else {
            roles.join(" ")
        };
        line(out, &format!("serves {} {roles}", serves.tracker));
        for missing in &serves.missing {
            line(
                out,
                &format!("  missing {} {}", missing.role, missing.capability.name()),
            );
        }
    }
    let mut failed = false;
    for tracker in inputs.record.trackers() {
        let serves = report
            .serves
            .iter()
            .find(|serves| serves.tracker == tracker.tracker_key);
        if serves.is_some_and(|serves| serves.serves.contains(&tracker.role)) {
            continue;
        }
        let missing: Vec<String> = serves
            .into_iter()
            .flat_map(|serves| &serves.missing)
            .filter(|missing| missing.role == tracker.role)
            .map(|missing| missing.capability.name())
            .collect();
        let why = if missing.is_empty() {
            "the probe gave no serves report for it".to_owned()
        } else {
            missing.join(", ")
        };
        failed |= error(
            out,
            CHECK,
            &format!(
                "tracker {} cannot serve its record role {}: {why}",
                tracker.tracker_key, tracker.role
            ),
        );
    }
    for failure in &report.failures {
        let names_a_tracker = matches!(
            failure,
            ProbeFailure::NotCovered { .. }
                | ProbeFailure::MissingMapping { .. }
                | ProbeFailure::DocumentNotLoaded { .. }
        );
        if names_a_tracker {
            line(
                out,
                &format!("  probe {}: {}", failure.check(), failure.subject()),
            );
        }
    }
    if !failed {
        line(out, &format!("ok {CHECK}"));
    }
    failed
}
