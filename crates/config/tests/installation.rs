//! The installation settings, login providers and bootstrap operators of `mintswarm.yaml`: the
//! public origin and its local default, each App role's webhook URL, given or derived, and the
//! start-up warning, the config repository, the providers' admission rules and session limits,
//! the oidc provider's issuer, client and claim rule, the bootstrap operator forms, the
//! ownership policy and the admin window, that every section refuses an unknown key, and
//! `installation.yaml`, read only at the config repository's settings location.

#![cfg(test)]

use std::ffi::OsString;
use std::net::IpAddr;
use std::time::Duration;

use mintswarm_config::{
    BootstrapOperator, ClaimRule, Error, FORWARDING_INSTRUCTIONS, GitHubAdmission,
    INSTALLATION_FILE, LISTEN_ENV, OidcSettings, OwnershipSettings, PlaneConfig, ProviderKind,
    ProxySettings, SETTINGS_CLIENT_SECRET_PREFIX, StatedRules, TrustedProxy, WEBHOOK_PATH,
    WEBHOOK_ROLES, installation_path, load_plane_config, read_installation, webhook_path,
};
use mintswarm_domain::auth::{
    AcceptancePolicy, DEFAULT_ABSOLUTE_LIMIT, DEFAULT_ADMIN_WINDOW, DEFAULT_IDLE_LIMIT,
    OwnershipChanges, SecretRef, SessionLimits,
};
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{GitHubUserId, ProviderId};
use mintswarm_domain::project::{AppRole, Location};
use mintswarm_domain::tracker::RepoRole;
use mintswarm_domain::vcs::BranchName;

/// A document listening on `listen`, with `extra` appended.
fn document(listen: &str, extra: &str) -> String {
    format!(
        "listen: {listen}\ndatabase:\n  url: postgres://db/mintswarm\nsecret_store:\n  key: {{ store: file, service: mintswarm-secret-store, account: plane }}\n{extra}"
    )
}

fn load_with(text: &str, vars: &[(&str, &str)]) -> Result<PlaneConfig, Error> {
    let vars: Vec<(String, OsString)> = vars
        .iter()
        .map(|(name, value)| ((*name).to_owned(), OsString::from(value)))
        .collect();
    load_plane_config(text, move |name| {
        vars.iter()
            .find(|(known, _)| known == name)
            .map(|(_, value)| value.clone())
    })
}

fn load(text: &str) -> Result<PlaneConfig, Error> {
    load_with(text, &[])
}

/// [`load`] of a local plane's document with `extra` appended.
fn local(extra: &str) -> Result<PlaneConfig, Error> {
    load(&document("127.0.0.1:8080", extra))
}

fn schema_error_at(result: Result<PlaneConfig, Error>, path: &str) -> Error {
    let error = result.expect_err("the config is refused");
    assert!(matches!(error, Error::Schema { .. }), "{error:?}");
    assert_eq!(error.path(), path, "{error}");
    error
}

/// A project entry `id` serving each of `repos`, under `projects:`.
fn project(id: &str, repos: &[&str]) -> String {
    let mut text = format!("  - project_id: {id}\n    repositories:\n");
    for (index, repo) in repos.iter().enumerate() {
        text.push_str(&format!(
            "      - repo_key: r{index}\n        repo: {repo}\n        work_branch: main\n"
        ));
    }
    text.push_str(
        "    trackers:
      - tracker_key: t
        repo: o/t
        mapping: default
    locations:
      definitions:
        repo: o/t
        ref: main
        path: .mintswarm
      settings:
        repo: o/s
        ref: mintswarm-settings
        path: ''
    decision_tracker: t
",
    );
    text
}

/// Every role's webhook URL, given under `installation.webhook_url` as `https://smee.io/<role>`.
const EVERY_URL: &str = "installation:
  webhook_url:
    bee: https://smee.io/bee
    keeper: https://smee.io/keeper
    envoy: https://smee.io/envoy
";

#[test]
fn the_roles_are_the_receivers_path_segments() {
    assert_eq!(WEBHOOK_PATH, "/github/webhook");
    assert_eq!(
        WEBHOOK_ROLES,
        [
            (AppRole::Bee, "bee"),
            (AppRole::Keeper, "keeper"),
            (AppRole::SignIn, "envoy"),
        ]
    );
    assert_eq!(webhook_path(AppRole::SignIn), "/github/webhook/envoy");
}

#[test]
fn a_local_plane_without_a_public_origin_takes_its_listen_address() {
    let config = local("").expect("loads");
    assert_eq!(config.installation.public_origin, "http://127.0.0.1:8080");
    let config = load(&document("'[::1]:8080'", "")).expect("loads");
    assert_eq!(config.installation.public_origin, "http://[::1]:8080");
    let config = load_with(
        &document("0.0.0.0:8787", ""),
        &[(LISTEN_ENV, "127.0.0.1:9000")],
    )
    .expect("the override is applied first");
    assert_eq!(config.installation.public_origin, "http://127.0.0.1:9000");
}

#[test]
fn a_non_local_plane_without_a_public_origin_is_refused() {
    for listen in ["0.0.0.0:8787", "192.0.2.1:80"] {
        let error = schema_error_at(load(&document(listen, "")), "installation.public_origin");
        assert!(error.message().starts_with("is missing"), "{error}");
    }
    let config = load(&document(
        "0.0.0.0:8787",
        "installation:\n  public_origin: https://plane.example.test\n",
    ))
    .expect("loads");
    assert_eq!(
        config.installation.public_origin,
        "https://plane.example.test"
    );
}

#[test]
fn a_public_origin_with_a_path_query_fragment_or_user_info_is_refused() {
    for origin in [
        "https://x.test/p",
        "https://x.test?q",
        "https://x.test#f",
        "https://u@x.test",
        "https://x.test//",
        "ftp://x.test",
        "https://",
        "x.test",
    ] {
        schema_error_at(
            local(&format!("installation:\n  public_origin: '{origin}'\n")),
            "installation.public_origin",
        );
    }
    let config = local("installation:\n  public_origin: https://x.test:8443/\n").expect("loads");
    assert_eq!(config.installation.public_origin, "https://x.test:8443");
}

#[test]
fn a_webhook_url_is_used_exactly_as_given_path_included() {
    let config = local("installation:\n  webhook_url:\n    keeper: https://smee.io/AbC123\n")
        .expect("loads");
    assert_eq!(
        config.installation.webhook_url(AppRole::Keeper),
        Some("https://smee.io/AbC123")
    );
    let config = local(EVERY_URL).expect("loads");
    for (role, segment) in WEBHOOK_ROLES {
        assert_eq!(
            config.installation.webhook_url(role),
            Some(format!("https://smee.io/{segment}").as_str())
        );
    }
}

#[test]
fn a_loopback_origin_without_webhook_urls_warns_once_and_points_to_the_instructions() {
    let config = local("").expect("loads");
    assert!(config.installation.webhook_urls.is_empty());
    let warning = config.installation.webhook_warning().expect("a warning");
    assert!(!warning.contains('\n'), "one line: {warning}");
    assert!(warning.contains("installation.webhook_url"), "{warning}");
    assert!(warning.contains("bee, keeper, envoy"), "{warning}");
    assert!(
        warning.ends_with(&format!("see {FORWARDING_INSTRUCTIONS}")),
        "{warning}"
    );
    assert_eq!(
        FORWARDING_INSTRUCTIONS,
        "docs/architecture/authentication.md#forwarding-github-webhooks-to-a-local-plane"
    );
    // A role left without one is named, and the roles that have one are not.
    let config =
        local("installation:\n  webhook_url:\n    bee: https://smee.io/b\n").expect("loads");
    let warning = config.installation.webhook_warning().expect("a warning");
    assert!(warning.contains("keeper, envoy"), "{warning}");
    assert!(!warning.contains("bee"), "{warning}");
}

#[test]
fn a_loopback_origin_with_every_webhook_url_does_not_warn() {
    let config = local(EVERY_URL).expect("loads");
    assert_eq!(config.installation.webhook_warning(), None);
}

#[test]
fn a_webhook_url_on_a_loopback_host_is_refused() {
    for (_, role) in WEBHOOK_ROLES {
        for url in [
            "http://localhost:8787/x",
            "http://app.localhost/x",
            "http://127.0.0.2/x",
            "http://[::1]/x",
        ] {
            schema_error_at(
                local(&format!(
                    "installation:\n  webhook_url:\n    {role}: '{url}'\n"
                )),
                &format!("installation.webhook_url.{role}"),
            );
        }
    }
    for url in ["https://u@smee.io/x", "smee.io/x", "42"] {
        schema_error_at(
            local(&format!("installation:\n  webhook_url:\n    bee: {url}\n")),
            "installation.webhook_url.bee",
        );
    }
}

#[test]
fn a_non_loopback_origin_derives_each_roles_url_from_the_receiver_path() {
    let config = local("installation:\n  public_origin: https://plane.test\n").expect("loads");
    assert_eq!(
        config.installation.webhook_url(AppRole::Bee),
        Some("https://plane.test/github/webhook/bee")
    );
    assert_eq!(
        config.installation.webhook_url(AppRole::Keeper),
        Some("https://plane.test/github/webhook/keeper")
    );
    assert_eq!(
        config.installation.webhook_url(AppRole::SignIn),
        Some("https://plane.test/github/webhook/envoy")
    );
    assert_eq!(config.installation.webhook_warning(), None);
    // A given URL still wins for its own role.
    let config = local(
        "installation:\n  public_origin: https://plane.test\n  webhook_url:\n    envoy: https://smee.io/e\n",
    )
    .expect("loads");
    assert_eq!(
        config.installation.webhook_url(AppRole::SignIn),
        Some("https://smee.io/e")
    );
    assert_eq!(
        config.installation.webhook_url(AppRole::Bee),
        Some("https://plane.test/github/webhook/bee")
    );
}

#[test]
fn providers_without_session_limits_take_the_defaults_and_each_may_override_them() {
    let providers = "providers:
  github:
    kind: github
    admission: { role: write }
  ci:
    kind: token
";
    let config = local(providers).expect("loads");
    for id in ["github", "ci"] {
        let limits = config.providers[&ProviderId(id.to_owned())].session_limits;
        assert_eq!(limits.idle, DEFAULT_IDLE_LIMIT, "{id}");
        assert_eq!(limits.absolute, DEFAULT_ABSOLUTE_LIMIT, "{id}");
    }
    assert_eq!(DEFAULT_IDLE_LIMIT, Duration::from_secs(24 * 60 * 60));
    assert_eq!(
        DEFAULT_ABSOLUTE_LIMIT,
        Duration::from_secs(14 * 24 * 60 * 60)
    );
    let config = local(&format!(
        "{providers}    session_limits: {{ idle: 3600 }}\n"
    ))
    .expect("loads");
    assert_eq!(
        config.providers[&ProviderId("ci".to_owned())].session_limits,
        SessionLimits {
            idle: Duration::from_secs(3600),
            absolute: DEFAULT_ABSOLUTE_LIMIT,
        }
    );
    assert_eq!(
        config.providers[&ProviderId("github".to_owned())].session_limits,
        SessionLimits::default()
    );
    let config = local(&format!(
        "{providers}    session_limits: {{ absolute: 7200 }}\n"
    ))
    .expect("loads");
    assert_eq!(
        config.providers[&ProviderId("ci".to_owned())]
            .session_limits
            .absolute,
        Duration::from_secs(7200)
    );
    for bad in ["0", "-1", "1.5", "an hour"] {
        schema_error_at(
            local(&format!(
                "{providers}    session_limits: {{ idle: {bad} }}\n"
            )),
            "providers.ci.session_limits.idle",
        );
    }
}

#[test]
fn several_served_repositories_need_a_config_repository() {
    let two = format!(
        "projects:\n{}{}",
        project("a", &["acme/a"]),
        project("b", &["acme/b"])
    );
    let error = schema_error_at(local(&two), "installation.config_repository");
    assert!(error.message().starts_with("is missing"), "{error}");
    let config = local(&format!(
        "installation:\n  config_repository: acme/b\n{two}"
    ))
    .expect("loads");
    assert_eq!(
        config.installation.config_repository.as_deref(),
        Some("acme/b")
    );
}

#[test]
fn one_served_repository_is_the_config_repository() {
    let config = local(&format!("projects:\n{}", project("a", &["acme/widgets"]))).expect("loads");
    assert_eq!(
        config.installation.config_repository.as_deref(),
        Some("acme/widgets")
    );
    let config = local(&format!(
        "projects:\n{}{}",
        project("a", &["acme/widgets"]),
        project("b", &["acme/widgets"])
    ))
    .expect("one repository listed by two projects");
    assert_eq!(
        config.installation.config_repository.as_deref(),
        Some("acme/widgets")
    );
    let config = local(&format!(
        "projects:\n{}{}",
        project("a", &["acme/widgets"]),
        project("b", &["Acme/Widgets"])
    ))
    .expect("one repository spelt two ways");
    assert_eq!(
        config.installation.config_repository.as_deref(),
        Some("acme/widgets"),
        "the first spelling"
    );
    let config = local("").expect("loads");
    assert_eq!(config.installation.config_repository, None);
}

#[test]
fn a_config_repository_matches_ignoring_case_and_must_be_served() {
    let one = format!("projects:\n{}", project("a", &["acme/widgets"]));
    let config = local(&format!(
        "installation:\n  config_repository: Acme/Widgets\n{one}"
    ))
    .expect("loads");
    assert_eq!(
        config.installation.config_repository.as_deref(),
        Some("Acme/Widgets"),
        "kept as written"
    );
    let error = schema_error_at(
        local(&format!(
            "installation:\n  config_repository: acme/other\n{one}"
        )),
        "installation.config_repository",
    );
    assert_eq!(error.message(), "names no repository the plane serves");
    schema_error_at(
        local(&format!(
            "installation:\n  config_repository: widgets\n{one}"
        )),
        "installation.config_repository",
    );
}

/// A document with one github provider `gh` whose admission is `admission`.
fn github_provider(admission: &str) -> Result<PlaneConfig, Error> {
    local(&format!(
        "providers:\n  gh:\n    kind: github\n    admission: {admission}\n"
    ))
}

#[test]
fn a_github_admission_role_below_write_is_refused() {
    for role in ["read", "triage", "no_access", "owner"] {
        let error = schema_error_at(
            github_provider(&format!("{{ role: {role} }}")),
            "providers.gh.admission.role",
        );
        assert!(error.message().contains("write or higher"), "{error}");
    }
    schema_error_at(
        github_provider("{ organisations: [acme], role: read }"),
        "providers.gh.admission.role",
    );
    for (name, role) in [
        ("write", RepoRole::Write),
        ("maintain", RepoRole::Maintain),
        ("admin", RepoRole::Admin),
    ] {
        let config = github_provider(&format!("{{ role: {name} }}")).expect("loads");
        assert_eq!(
            config.providers[&ProviderId("gh".to_owned())].kind,
            ProviderKind::GitHub(GitHubAdmission {
                organisations: Vec::new(),
                logins: Vec::new(),
                role: Some(role),
            })
        );
    }
}

#[test]
fn a_github_admission_takes_organisations_and_logins_and_needs_one_rule() {
    let config = github_provider("{ organisations: [acme], logins: [alice, bob] }").expect("loads");
    assert_eq!(
        config.providers[&ProviderId("gh".to_owned())].kind,
        ProviderKind::GitHub(GitHubAdmission {
            organisations: vec!["acme".to_owned()],
            logins: vec!["alice".to_owned(), "bob".to_owned()],
            role: None,
        })
    );
    schema_error_at(github_provider("{}"), "providers.gh.admission");
    schema_error_at(
        github_provider("{ logins: [] }"),
        "providers.gh.admission.logins",
    );
    schema_error_at(
        github_provider("{ organisations: [''] }"),
        "providers.gh.admission.organisations[0]",
    );
    schema_error_at(
        local("providers:\n  gh:\n    kind: github\n"),
        "providers.gh.admission",
    );
    schema_error_at(
        local("providers:\n  gh:\n    kind: saml\n"),
        "providers.gh.kind",
    );
    schema_error_at(local("providers:\n  gh: {}\n"), "providers.gh.kind");
    schema_error_at(
        local("providers:\n  ci:\n    kind: token\n    admission: { role: write }\n"),
        "providers.ci.admission",
    );
}

/// A local plane with one oidc provider `sso` whose entry is `body`, each line indented under it.
fn oidc_provider(body: &str) -> Result<PlaneConfig, Error> {
    let mut entry = String::from("providers:\n  sso:\n    kind: oidc\n");
    for line in body.lines() {
        entry.push_str("    ");
        entry.push_str(line);
        entry.push('\n');
    }
    local(&entry)
}

/// The keys every oidc entry here needs but the one a case changes.
const OIDC_ISSUER: &str = "issuer: https://id.example.test/realms/acme";
const OIDC_CLIENT: &str = "client_id: mintswarm";
const OIDC_CLAIMS: &str = "admission: { claims: { groups: [engineers] } }";

fn oidc_entry(issuer: &str, client: &str, admission: &str) -> Result<PlaneConfig, Error> {
    oidc_provider(&format!("{issuer}\n{client}\n{admission}\n"))
}

#[test]
fn an_oidc_provider_takes_its_issuer_client_scopes_and_claim_rule() {
    let config = oidc_provider(
        "issuer: https://id.example.test/realms/acme\nclient_id: mintswarm\nclient_secret: oidc-client\nscopes: [profile, groups]\nadmission:\n  claims:\n    groups: [engineers, ops]\n    email: [alice@example.test]\nsession_limits: { idle: 600 }\n",
    )
    .expect("loads");
    let entry = &config.providers[&ProviderId("sso".to_owned())];
    assert_eq!(
        entry.kind,
        ProviderKind::Oidc(OidcSettings {
            issuer: "https://id.example.test/realms/acme".to_owned(),
            client_id: "mintswarm".to_owned(),
            client_secret: Some(SecretRef("oidc-client".to_owned())),
            scopes: vec!["profile".to_owned(), "groups".to_owned()],
            admission: ClaimRule {
                claims: [
                    ("email".to_owned(), vec!["alice@example.test".to_owned()]),
                    (
                        "groups".to_owned(),
                        vec!["engineers".to_owned(), "ops".to_owned()]
                    ),
                ]
                .into_iter()
                .collect(),
            },
        })
    );
    assert_eq!(entry.session_limits.idle, Duration::from_secs(600));
}

#[test]
fn an_oidc_provider_defaults_to_a_public_client_asking_only_openid() {
    let config = oidc_entry(OIDC_ISSUER, OIDC_CLIENT, OIDC_CLAIMS).expect("loads");
    let entry = &config.providers[&ProviderId("sso".to_owned())];
    let ProviderKind::Oidc(settings) = &entry.kind else {
        panic!("an oidc provider: {entry:?}");
    };
    assert_eq!(settings.client_secret, None);
    assert!(settings.scopes.is_empty());
    assert_eq!(entry.session_limits, SessionLimits::default());
    let loopback = oidc_entry("issuer: http://127.0.0.1:9000", OIDC_CLIENT, OIDC_CLAIMS)
        .expect("an http issuer on a loopback host loads");
    let ProviderKind::Oidc(settings) = &loopback.providers[&ProviderId("sso".to_owned())].kind
    else {
        panic!("an oidc provider");
    };
    assert_eq!(settings.issuer, "http://127.0.0.1:9000");
}

#[test]
fn an_oidc_provider_refuses_a_bad_issuer_client_or_claim_rule() {
    for (issuer, path) in [
        ("", "providers.sso.issuer"),
        ("issuer: http://id.example.test", "providers.sso.issuer"),
        (
            "issuer: 'https://id.example.test?tenant=a'",
            "providers.sso.issuer",
        ),
        (
            "issuer: 'https://id.example.test/#a'",
            "providers.sso.issuer",
        ),
        (
            "issuer: 'https://u@id.example.test'",
            "providers.sso.issuer",
        ),
        ("issuer: [https://id.example.test]", "providers.sso.issuer"),
    ] {
        let error = schema_error_at(oidc_entry(issuer, OIDC_CLIENT, OIDC_CLAIMS), path);
        assert!(!error.message().contains("example"), "{error}");
    }
    schema_error_at(
        oidc_entry(OIDC_ISSUER, "client_id: ''", OIDC_CLAIMS),
        "providers.sso.client_id",
    );
    schema_error_at(
        oidc_entry(OIDC_ISSUER, "", OIDC_CLAIMS),
        "providers.sso.client_id",
    );
    schema_error_at(
        oidc_entry(OIDC_ISSUER, OIDC_CLIENT, ""),
        "providers.sso.admission",
    );
    schema_error_at(
        oidc_entry(OIDC_ISSUER, OIDC_CLIENT, "admission: {}"),
        "providers.sso.admission.claims",
    );
    schema_error_at(
        oidc_entry(OIDC_ISSUER, OIDC_CLIENT, "admission: { claims: {} }"),
        "providers.sso.admission.claims",
    );
    schema_error_at(
        oidc_entry(
            OIDC_ISSUER,
            OIDC_CLIENT,
            "admission: { claims: { groups: [] } }",
        ),
        "providers.sso.admission.claims.groups",
    );
    schema_error_at(
        oidc_entry(
            OIDC_ISSUER,
            OIDC_CLIENT,
            "admission: { claims: { groups: [''] } }",
        ),
        "providers.sso.admission.claims.groups[0]",
    );
    schema_error_at(
        oidc_provider(&format!(
            "{OIDC_ISSUER}\n{OIDC_CLIENT}\n{OIDC_CLAIMS}\nscopes: []\n"
        )),
        "providers.sso.scopes",
    );
    schema_error_at(
        oidc_provider(&format!(
            "{OIDC_ISSUER}\n{OIDC_CLIENT}\n{OIDC_CLAIMS}\nclient_secret: ''\n"
        )),
        "providers.sso.client_secret",
    );
    for (extra, path) in [
        ("audience: x", "providers.sso.audience"),
        (
            "admission: { claims: { groups: [a] }, role: write }",
            "providers.sso.admission.role",
        ),
    ] {
        let body = if extra.starts_with("admission") {
            format!("{OIDC_ISSUER}\n{OIDC_CLIENT}\n{extra}\n")
        } else {
            format!("{OIDC_ISSUER}\n{OIDC_CLIENT}\n{OIDC_CLAIMS}\n{extra}\n")
        };
        let error = schema_error_at(oidc_provider(&body), path);
        assert!(error.message().starts_with("unknown key"), "{error}");
    }
}

#[test]
fn a_claim_rule_admits_by_a_string_or_an_array_element() {
    let rule = ClaimRule {
        claims: [
            ("groups".to_owned(), vec!["engineers".to_owned()]),
            ("hd".to_owned(), vec!["acme.test".to_owned()]),
        ]
        .into_iter()
        .collect(),
    };
    let claims = |value: serde_json::Value| value.as_object().cloned().expect("an object");
    assert!(rule.admits(&claims(
        serde_json::json!({ "groups": ["ops", "engineers"] })
    )));
    assert!(rule.admits(&claims(serde_json::json!({ "groups": "engineers" }))));
    assert!(rule.admits(&claims(
        serde_json::json!({ "groups": ["ops"], "hd": "acme.test" })
    )));
    assert!(!rule.admits(&claims(serde_json::json!({ "groups": ["ops", 7] }))));
    assert!(!rule.admits(&claims(serde_json::json!({ "groups": "Engineers" }))));
    assert!(!rule.admits(&claims(serde_json::json!({ "group": "engineers" }))));
    assert!(!rule.admits(&claims(serde_json::json!({}))));
}

#[test]
fn bootstrap_operators_take_three_forms() {
    let config =
        local("bootstrap_operators: ['github:12345', 'token:ci', 'oidc:https://id.test#u#1']\n")
            .expect("loads");
    assert_eq!(
        config.bootstrap_operators,
        [
            BootstrapOperator::GitHub(GitHubUserId(12345)),
            BootstrapOperator::Token("ci".to_owned()),
            BootstrapOperator::Oidc {
                issuer: "https://id.test".to_owned(),
                subject: "u#1".to_owned(),
            },
        ]
    );
    assert!(local("").expect("loads").bootstrap_operators.is_empty());
}

#[test]
fn a_bootstrap_operator_of_another_form_is_refused() {
    for entry in [
        "'github:abc'",
        "'github:0'",
        "'github:+1'",
        "'github:'",
        "'token:'",
        "'oidc:https://id.test'",
        "'oidc:#s'",
        "'oidc:https://id.test#'",
        "'oidc:id.test#s'",
        "'ldap:x'",
        "12345",
    ] {
        let error = schema_error_at(
            local(&format!("bootstrap_operators: ['token:ci', {entry}]\n")),
            "bootstrap_operators[1]",
        );
        assert!(
            error.message().contains("oidc:<issuer>#<subject>"),
            "{error}"
        );
    }
    schema_error_at(
        local("bootstrap_operators: token:ci\n"),
        "bootstrap_operators",
    );
}

#[test]
fn unknown_keys_are_refused_in_every_section() {
    for (extra, path) in [
        (
            "installation:\n  origin: https://x.test\n",
            "installation.origin",
        ),
        (
            "installation:\n  webhook_url:\n    sign-in: https://smee.io/s\n",
            "installation.webhook_url.sign-in",
        ),
        (
            "providers:\n  gh:\n    kind: github\n    admission: { role: write }\n    scope: x\n",
            "providers.gh.scope",
        ),
        (
            "providers:\n  ci:\n    kind: token\n    admission: x\n",
            "providers.ci.admission",
        ),
        (
            "providers:\n  gh:\n    kind: github\n    admission: { role: write, teams: [a] }\n",
            "providers.gh.admission.teams",
        ),
        (
            "providers:\n  ci:\n    kind: token\n    session_limits: { idle: 1, sliding: 2 }\n",
            "providers.ci.session_limits.sliding",
        ),
        (
            "installation:\n  ownership:\n    bogus: 1\n",
            "installation.ownership.bogus",
        ),
        (
            "installation:\n  ownership:\n    stated:\n      bogus: {}\n",
            "installation.ownership.stated.bogus",
        ),
    ] {
        let error = schema_error_at(local(extra), path);
        assert!(error.message().starts_with("unknown key"), "{error}");
    }
    for section in ["installation", "providers"] {
        schema_error_at(local(&format!("{section}: [x]\n")), section);
    }
}

#[test]
fn only_a_plain_http_origin_off_loopback_drops_secure_cookies() {
    for origin in [
        "https://plane.example.test",
        "http://127.0.0.1:8787",
        "http://localhost:8787",
        "http://[::1]:8787",
    ] {
        let config = local(&format!("installation:\n  public_origin: {origin}\n")).expect("loads");
        assert!(!config.installation.drops_secure_cookies(), "{origin}");
        assert_eq!(
            config.installation.insecure_origin_warning(),
            None,
            "{origin}"
        );
    }
    for origin in ["http://plane.example.test", "http://192.0.2.7:8787"] {
        let config = local(&format!("installation:\n  public_origin: {origin}\n")).expect("loads");
        assert!(config.installation.drops_secure_cookies(), "{origin}");
        let warning = config
            .installation
            .insecure_origin_warning()
            .expect("a warning");
        assert!(warning.contains("installation.public_origin"), "{warning}");
        assert!(warning.contains("https"), "{warning}");
        assert!(!warning.contains('\n'), "{warning}");
    }
    // The local default, http://<listen>, keeps the cookies.
    let config = local("").expect("loads");
    assert!(!config.installation.drops_secure_cookies());
}

/// [`local`] with `ownership`, the lines under `installation.ownership`, indented by four.
fn with_ownership(ownership: &str) -> Result<PlaneConfig, Error> {
    let block: String = ownership
        .lines()
        .map(|line| format!("    {line}\n"))
        .collect();
    local(&format!("installation:\n  ownership:\n{block}"))
}

#[test]
fn a_config_without_ownership_records_no_policy() {
    let config = local("").expect("loads");
    assert_eq!(config.installation.ownership, None);
    let config = local("installation:\n  ownership: null\n").expect("loads");
    assert_eq!(config.installation.ownership, None);
}

#[test]
fn an_empty_ownership_block_records_the_github_policy() {
    let config = local("installation:\n  ownership: {}\n").expect("loads");
    assert_eq!(
        config.installation.ownership,
        Some(OwnershipSettings {
            policy: AcceptancePolicy {
                changes: OwnershipChanges::Github,
                bypass_by_owner: false,
            },
            default_branch: None,
            settings_branch: None,
        })
    );
}

#[test]
fn reviewed_with_bypass_by_owner_loads_both_values() {
    let config = with_ownership("changes: reviewed\nbypass_by_owner: true").expect("loads");
    let ownership = config.installation.ownership.expect("a policy");
    assert_eq!(
        ownership.policy,
        AcceptancePolicy {
            changes: OwnershipChanges::Reviewed,
            bypass_by_owner: true,
        }
    );
    let config = with_ownership("changes: reviewed").expect("loads");
    let ownership = config.installation.ownership.expect("a policy");
    assert!(!ownership.policy.bypass_by_owner);
}

#[test]
fn stated_branch_rules_load_per_branch() {
    let config = with_ownership(
        "changes: github\nstated:\n  default_branch: { code_owner_review: true, dismiss_stale_approvals: false }",
    )
    .expect("loads");
    let ownership = config.installation.ownership.expect("a policy");
    assert_eq!(
        ownership.default_branch,
        Some(StatedRules {
            code_owner_review: true,
            dismiss_stale_approvals: false,
        })
    );
    assert_eq!(ownership.settings_branch, None);
}

#[test]
fn an_unknown_changes_value_is_refused_at_its_key() {
    for value in ["sometimes", "1", "[github]", "Reviewed"] {
        let error = schema_error_at(
            with_ownership(&format!("changes: {value}")),
            "installation.ownership.changes",
        );
        assert!(error.message().contains("github or reviewed"), "{error}");
    }
}

#[test]
fn bypass_by_owner_outside_reviewed_is_refused_at_its_key() {
    for ownership in [
        "changes: github\nbypass_by_owner: true",
        "changes: github\nbypass_by_owner: false",
        "bypass_by_owner: true",
    ] {
        let error = schema_error_at(
            with_ownership(ownership),
            "installation.ownership.bypass_by_owner",
        );
        assert!(error.message().contains("changes: reviewed"), "{error}");
    }
    schema_error_at(
        with_ownership("changes: reviewed\nbypass_by_owner: yes please"),
        "installation.ownership.bypass_by_owner",
    );
}

#[test]
fn a_stated_rule_is_required_and_boolean() {
    schema_error_at(
        with_ownership("stated:\n  settings_branch: { code_owner_review: true }"),
        "installation.ownership.stated.settings_branch.dismiss_stale_approvals",
    );
    schema_error_at(
        with_ownership(
            "stated:\n  default_branch: { code_owner_review: 1, dismiss_stale_approvals: true }",
        ),
        "installation.ownership.stated.default_branch.code_owner_review",
    );
    schema_error_at(
        with_ownership("stated:\n  default_branch: true"),
        "installation.ownership.stated.default_branch",
    );
}

#[test]
fn the_admin_window_defaults_to_two_hours() {
    let config = local("").expect("loads");
    assert_eq!(config.installation.admin_window, DEFAULT_ADMIN_WINDOW);
    assert_eq!(config.installation.admin_window, Duration::from_secs(7200));
    let config = local("installation:\n  admin_window: null\n").expect("loads");
    assert_eq!(config.installation.admin_window, DEFAULT_ADMIN_WINDOW);
}

#[test]
fn a_configured_admin_window_is_kept() {
    let config = local("installation:\n  admin_window: 600\n").expect("loads");
    assert_eq!(config.installation.admin_window, Duration::from_secs(600));
}

#[test]
fn an_admin_window_that_is_not_whole_seconds_above_zero_is_refused() {
    for value in ["0", "-1", "2h", "1.5"] {
        let error = schema_error_at(
            local(&format!("installation:\n  admin_window: {value}\n")),
            "installation.admin_window",
        );
        assert!(error.message().contains("whole seconds"), "{error}");
    }
}

/// A location on GitHub at `repository`, `git_ref` and `path`.
fn location(repository: &str, git_ref: &str, path: &str) -> Location {
    Location {
        host: Host::Github,
        repository: repository.to_owned(),
        git_ref: BranchName(git_ref.to_owned()),
        path: path.to_owned(),
        installation_id: None,
    }
}

/// An `installation.yaml` with a github, an oidc and a token provider.
const INSTALLATION: &str = "providers:
  sso:
    kind: oidc
    issuer: https://id.example.test
    client_id: mintswarm
    admission:
      claims: { groups: [engineers] }
  gh:
    kind: github
    admission:
      organisations: [acme]
      logins: [octocat]
      role: maintain
  ci:
    kind: token
    session_limits: { idle: 60, absolute: 600 }
";

/// The plane config of one project serving `o/x`, its settings at `o/s`, `mintswarm-settings`,
/// the root.
fn one_project_plane() -> PlaneConfig {
    local(&format!("projects:\n{}", project("p", &["o/x"]))).expect("loads")
}

#[test]
fn installation_yaml_at_the_config_repositorys_settings_location_parses_its_providers() {
    let config = one_project_plane();
    let home = config
        .config_settings_location()
        .expect("a config repository");
    assert_eq!(home, &location("o/s", "mintswarm-settings", ""));
    let content =
        read_installation(INSTALLATION, home, Some(home)).expect("installation.yaml is read");
    let github = &content.providers[&ProviderId("gh".to_owned())];
    assert_eq!(
        github.kind,
        ProviderKind::GitHub(GitHubAdmission {
            organisations: vec!["acme".to_owned()],
            logins: vec!["octocat".to_owned()],
            role: Some(RepoRole::Maintain),
        })
    );
    assert_eq!(github.session_limits, SessionLimits::default());
    let sso = &content.providers[&ProviderId("sso".to_owned())];
    assert_eq!(
        sso.kind,
        ProviderKind::Oidc(OidcSettings {
            issuer: "https://id.example.test".to_owned(),
            client_id: "mintswarm".to_owned(),
            client_secret: None,
            scopes: Vec::new(),
            admission: ClaimRule {
                claims: [("groups".to_owned(), vec!["engineers".to_owned()])]
                    .into_iter()
                    .collect(),
            },
        })
    );
    let token = &content.providers[&ProviderId("ci".to_owned())];
    assert_eq!(token.kind, ProviderKind::Token);
    assert_eq!(
        token.session_limits,
        SessionLimits {
            idle: Duration::from_secs(60),
            absolute: Duration::from_secs(600),
        }
    );
    // The repository is compared ignoring case, and a null document holds no providers.
    let found = location("O/S", "mintswarm-settings", "");
    let content = read_installation("~\n", &found, Some(home)).expect("an empty document");
    assert!(content.providers.is_empty());
}

#[test]
fn installation_yaml_elsewhere_is_refused_naming_its_home() {
    let config = one_project_plane();
    let home = config
        .config_settings_location()
        .expect("a config repository");
    let elsewhere = [
        location("o/t", "main", ".mintswarm"),
        location("o/s", "main", ""),
        location("o/s", "mintswarm-settings", ".mintswarm"),
        location("o/other", "mintswarm-settings", ""),
    ];
    let cases = elsewhere
        .iter()
        .map(|found| (found, Some(home)))
        .chain([(home, None)]);
    for (found, home) in cases {
        let error = read_installation(INSTALLATION, found, home).expect_err("refused");
        assert!(matches!(error, Error::Schema { .. }), "{error:?}");
        assert_eq!(error.path(), "", "{error}");
        let text = error.to_string();
        assert!(text.contains(INSTALLATION_FILE), "{text}");
        assert!(
            text.contains("the config repository's settings location"),
            "{text}"
        );
        assert!(text.contains(&found.repository), "{text}");
    }
}

#[test]
fn installation_yaml_refuses_keys_homed_elsewhere() {
    let home = location("o/s", "mintswarm-settings", "");
    let error = read_installation("pipeline:\n  clear: nit\n", &home, Some(&home))
        .expect_err("pipeline.clear is refused");
    assert_eq!(error.path(), "pipeline.clear", "{error}");
    assert!(error.to_string().contains("settings.yaml"), "{error}");
    let error = read_installation("bogus: 1\n", &home, Some(&home)).expect_err("refused");
    assert_eq!(error.path(), "bogus", "{error}");
    assert!(error.message().starts_with("unknown key"), "{error}");
}

/// An `installation.yaml` with one oidc provider `sso` whose `client_secret` is `name`.
fn oidc_installation(name: &str) -> String {
    format!(
        "providers:\n  sso:\n    kind: oidc\n    issuer: https://id.example.test\n    client_id: mintswarm\n    client_secret: {name}\n    admission:\n      claims: {{ groups: [engineers] }}\n"
    )
}

#[test]
fn installation_yaml_bounds_an_oidc_client_secret_to_its_prefix() {
    let home = location("o/s", "mintswarm-settings", "");
    for name in [
        "apps-sign-in-client-secret",
        "oidc-clients/",
        "github-link/1",
    ] {
        let error = read_installation(&oidc_installation(name), &home, Some(&home))
            .expect_err("a client secret outside oidc-clients/ is refused");
        assert!(matches!(error, Error::Schema { .. }), "{error:?}");
        assert_eq!(error.path(), "providers.sso.client_secret", "{error}");
        assert_eq!(
            error.message(),
            "must name an entry under oidc-clients/ in the store of secrets",
            "{error}"
        );
        // The message names the prefix, never the value; the prefix alone is the prefix.
        if name != SETTINGS_CLIENT_SECRET_PREFIX {
            assert!(!error.to_string().contains(name), "{error}");
        }
    }
    let content = read_installation(&oidc_installation("oidc-clients/sso"), &home, Some(&home))
        .expect("a client secret under oidc-clients/ is read");
    let ProviderKind::Oidc(settings) = &content.providers[&ProviderId("sso".to_owned())].kind
    else {
        panic!("an oidc provider");
    };
    assert_eq!(
        settings.client_secret,
        Some(SecretRef("oidc-clients/sso".to_owned()))
    );
    assert_eq!(SETTINGS_CLIENT_SECRET_PREFIX, "oidc-clients/");
    // The server config's own oidc providers still name any entry.
    let config = oidc_entry(
        OIDC_ISSUER,
        &format!("{OIDC_CLIENT}\nclient_secret: oidc-sso-client"),
        OIDC_CLAIMS,
    )
    .expect("loads");
    let ProviderKind::Oidc(settings) = &config.providers[&ProviderId("sso".to_owned())].kind else {
        panic!("an oidc provider");
    };
    assert_eq!(
        settings.client_secret,
        Some(SecretRef("oidc-sso-client".to_owned()))
    );
}

#[test]
fn the_installation_path_is_under_the_settings_location() {
    assert_eq!(
        installation_path(&location("o/s", "main", ".mintswarm")),
        ".mintswarm/installation.yaml"
    );
    assert_eq!(
        installation_path(&location("o/s", "mintswarm-settings", "")),
        "installation.yaml"
    );
}

/// A local plane with one proxy provider `proxy` whose entry is `body`, each line indented under
/// it.
fn proxy_provider(body: &str) -> Result<PlaneConfig, Error> {
    let mut entry = String::from("providers:\n  proxy:\n    kind: proxy\n");
    for line in body.lines() {
        entry.push_str("    ");
        entry.push_str(line);
        entry.push('\n');
    }
    local(&entry)
}

/// The settings of the one proxy provider of `config`.
fn proxy_settings(config: &PlaneConfig) -> &ProxySettings {
    match &config.providers[&ProviderId("proxy".to_owned())].kind {
        ProviderKind::Proxy(settings) => settings,
        other => panic!("not a proxy provider: {other:?}"),
    }
}

fn ip(text: &str) -> IpAddr {
    text.parse().expect("an address")
}

/// The providers entry of the compose proxy example, as `docker/compose.proxy.yaml`'s header
/// comment and the server README give it.
const COMPOSE_PROXY_EXAMPLE: &str = "installation:
  public_origin: http://localhost:8080
providers:
  proxy:
    kind: proxy
    header: X-Forwarded-User
    trusted_proxies: [172.30.87.2]
";

#[test]
fn the_compose_proxy_example_loads_with_its_trusted_address() {
    let config = local(COMPOSE_PROXY_EXAMPLE).expect("loads");
    let settings = proxy_settings(&config);
    assert_eq!(settings.header, "x-forwarded-user");
    assert_eq!(
        settings.trusted_proxies,
        vec![TrustedProxy {
            address: ip("172.30.87.2"),
            prefix: 32,
        }]
    );
    assert!(settings.trusts(ip("172.30.87.2")));
    assert!(!settings.trusts(ip("172.30.87.3")));
    assert_eq!(
        config.providers[&ProviderId("proxy".to_owned())].session_limits,
        SessionLimits::default()
    );
}

#[test]
fn a_proxy_provider_without_trusted_proxy_addresses_is_refused() {
    for trusted in ["", "trusted_proxies: ~\n", "trusted_proxies: []\n"] {
        let error = schema_error_at(
            proxy_provider(&format!("header: x-user\n{trusted}")),
            "providers.proxy.trusted_proxies",
        );
        assert!(error.message().contains("trusted proxy address"), "{error}");
    }
    schema_error_at(
        proxy_provider("header: x-user\ntrusted_proxies: 10.0.0.1\n"),
        "providers.proxy.trusted_proxies",
    );
    for bad in [
        "nowhere",
        "10.0.0.0/33",
        "fd00::/129",
        "10.0.0.0/",
        "10.0.0.0/+8",
        "''",
    ] {
        schema_error_at(
            proxy_provider(&format!(
                "header: x-user\ntrusted_proxies: [10.0.0.1, {bad}]\n"
            )),
            "providers.proxy.trusted_proxies[1]",
        );
    }
}

#[test]
fn a_proxy_provider_refuses_a_missing_or_unfit_header() {
    const TRUSTED: &str = "trusted_proxies: [10.0.0.1]";
    schema_error_at(proxy_provider(TRUSTED), "providers.proxy.header");
    for header in [
        "''",
        "'x-user!'",
        "'x user'",
        "'x_user:a'",
        "x-user-bin",
        "Authorization",
        "cookie",
        "host",
        "origin",
        "content-type",
        "x-mintswarm-client",
        "x-mintswarm-csrf",
        "forwarded",
        "X-Forwarded-For",
        "x-real-ip",
        "grpc-user",
        "x-mintswarm-proxy-user",
        "[x-user]",
    ] {
        schema_error_at(
            proxy_provider(&format!("header: {header}\n{TRUSTED}\n")),
            "providers.proxy.header",
        );
    }
    schema_error_at(
        proxy_provider(&format!("header: x-user\n{TRUSTED}\nadmission: {{}}\n")),
        "providers.proxy.admission",
    );
}

#[test]
fn two_proxy_providers_may_not_read_one_header() {
    let error = schema_error_at(
        local(
            "providers:\n  a:\n    kind: proxy\n    header: X-User\n    trusted_proxies: [10.0.0.1]\n  b:\n    kind: proxy\n    header: x-user\n    trusted_proxies: [10.0.0.2]\n",
        ),
        "providers.b.header",
    );
    assert!(
        error.message().contains("another proxy provider"),
        "{error}"
    );
    local(
        "providers:\n  a:\n    kind: proxy\n    header: x-user\n    trusted_proxies: [10.0.0.1]\n  b:\n    kind: proxy\n    header: x-person\n    trusted_proxies: [10.0.0.2]\n",
    )
    .expect("two headers load");
}

#[test]
fn a_proxy_provider_trusts_its_ranges_and_mapped_addresses() {
    let config = proxy_provider(
        "header: x-user\ntrusted_proxies: [172.30.87.0/24, 'fd00:1::/32', '::ffff:10.1.2.3', 192.0.2.9/0]\n",
    )
    .expect("loads");
    let settings = proxy_settings(&config);
    assert_eq!(
        settings.trusted_proxies[2],
        TrustedProxy {
            address: ip("10.1.2.3"),
            prefix: 32,
        }
    );
    for trusted in [
        "172.30.87.2",
        "172.30.87.255",
        "::ffff:172.30.87.2",
        "fd00:1::5",
        "fd00:1:ffff::1",
        "10.1.2.3",
        "::ffff:10.1.2.3",
        // A /0 range holds every IPv4 address.
        "203.0.113.1",
    ] {
        assert!(settings.trusts(ip(trusted)), "{trusted}");
    }
    for untrusted in ["fd00:2::1", "::1", "fe80::1"] {
        assert!(!settings.trusts(ip(untrusted)), "{untrusted}");
    }

    let narrow =
        proxy_provider("header: x-user\ntrusted_proxies: [172.30.87.0/24]\n").expect("loads");
    let settings = proxy_settings(&narrow);
    assert!(!settings.trusts(ip("172.30.88.1")));
    assert!(!settings.trusts(ip("::ffff:172.30.88.1")));
    assert_eq!(settings.subject(None, &[b"alice"]), None);
}

#[test]
fn the_value_rule_takes_one_visible_ascii_value_from_a_trusted_peer() {
    let config = local(COMPOSE_PROXY_EXAMPLE).expect("loads");
    let settings = proxy_settings(&config);
    let trusted = Some(ip("172.30.87.2"));
    assert_eq!(
        settings.subject(trusted, &[b"alice"]),
        Some("alice".to_owned())
    );
    assert_eq!(
        settings.subject(trusted, &[b"Alice Smith <a@example.test>"]),
        Some("Alice Smith <a@example.test>".to_owned())
    );
    assert_eq!(
        settings.subject(Some(ip("::ffff:172.30.87.2")), &[b"alice"]),
        Some("alice".to_owned())
    );
    assert_eq!(settings.subject(Some(ip("172.30.87.3")), &[b"alice"]), None);
    assert_eq!(settings.subject(None, &[b"alice"]), None);
    for values in [
        &[][..],
        &[&b"alice"[..], &b"alice"[..]][..],
        &[&b""[..]][..],
        &[&b" alice"[..]][..],
        &[&b"alice "[..]][..],
        &[&b"al\tice"[..]][..],
        &["José".as_bytes()][..],
        &[&b"al\x7fice"[..]][..],
    ] {
        assert_eq!(settings.subject(trusted, values), None, "{values:?}");
    }
}

#[test]
fn installation_yaml_refuses_a_proxy_provider() {
    let home = location("o/s", "mintswarm-settings", "");
    for entry in [
        "providers:\n  proxy:\n    kind: proxy\n    header: x-user\n    trusted_proxies: [10.0.0.1]\n",
        "providers:\n  proxy:\n    kind: proxy\n",
    ] {
        let error = read_installation(entry, &home, Some(&home)).expect_err("refused");
        assert!(matches!(error, Error::Schema { .. }), "{error:?}");
        assert_eq!(error.path(), "providers.proxy.kind", "{error}");
        assert!(error.message().contains("mintswarm.yaml"), "{error}");
    }
}
