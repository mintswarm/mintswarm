//! `mintswarm-server token` against a scripted GitHub: one token on stdout, a request narrowed to
//! one repository and exactly the permissions asked for, GitHub's refusal of an ungranted
//! permission, the keeper refused the bee's config before any request, and neither the App JWT
//! nor any part of the private key in the output on any path.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::collections::HashMap;
use std::ffi::OsString;

use mintswarm_core::mint::{MintSource, Role};
use mintswarm_github::RetryPolicy;
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_server::records::RecordArgs;
use mintswarm_server::token::{self, FAILED, REFUSED};
use support::{
    BEE_CLIENT, BEE_SLUG, Home, KEEPER_APP_ID, KEEPER_CLIENT, Named, assert_no_leak, binary,
    pem_body, private_key, put_project_setup, script_mint, tracking_records, windows,
};

const TOKEN: &str = "ghs_T0kenSecretValue0123456789abcdef";
const REPO: &str = "octo/widgets";
const PERMISSIONS: &str = r#"{"contents":"write","issues":"read"}"#;
const PREFIX: &str = "mintswarm-server token: ";

/// PEM-shaped text that is no RSA key, with a body distinctive enough to look for.
const MALFORMED_KEY: &str = "-----BEGIN RSA PRIVATE KEY-----\n\
    TUFMRk9STUVELUtFWS1NQVJLRVItOTlhYmNkZWZnaGlqa2xtbm9wcXJzdHV2d3h5ejAxMjM0NTY3\n\
    ODlBQkNERUZHSElKS0xNTk9QUVJTVFVWV1hZWg==\n\
    -----END RSA PRIVATE KEY-----\n";

/// One run of `token`: its exit code, stdout, stderr and the requests GitHub saw.
struct Outcome {
    code: u8,
    stdout: String,
    stderr: String,
    requests: Vec<Request>,
}

/// The record options of a case.
enum CaseRecords {
    /// A project setup file naming [`REPO`] as its tracking tracker and code repository.
    Tracking,
    /// The options given.
    Given(RecordArgs),
}

/// What a case asks for and the environment it runs in.
struct Case<'a> {
    role: Role,
    repo: &'a str,
    permissions: &'a str,
    vars: Vec<(&'static str, OsString)>,
    records: CaseRecords,
}

impl Default for Case<'_> {
    fn default() -> Self {
        Self {
            role: Role::Bee,
            repo: REPO,
            permissions: PERMISSIONS,
            vars: Vec::new(),
            records: CaseRecords::Tracking,
        }
    }
}

/// Runs `token::run` for `case` in `home` against `server`, one attempt per request.
async fn run(home: &Home, server: &Responder, case: &Case<'_>) -> Outcome {
    let records = match &case.records {
        CaseRecords::Tracking => tracking_records(home.path(), REPO),
        CaseRecords::Given(records) => records.clone(),
    };
    let request = token::Request {
        role: case.role,
        repo: case.repo.to_owned(),
        permissions: case.permissions.to_owned(),
        records,
    };
    let source = MintSource {
        api_base: server.base.clone(),
        retry: RetryPolicy {
            attempts: 1,
            ..RetryPolicy::default()
        },
        tools: home.tools.clone(),
    };
    let vars: HashMap<&str, OsString> = case.vars.iter().cloned().collect();
    let lookup = |name: &str| vars.get(name).cloned();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let code = token::run(
        &request,
        &source,
        lookup,
        home.key_env(),
        &mut stdout,
        &mut stderr,
    )
    .await;
    Outcome {
        code,
        stdout: String::from_utf8(stdout).expect("stdout is UTF-8"),
        stderr: String::from_utf8(stderr).expect("stderr is UTF-8"),
        requests: server.requests(),
    }
}

/// The access-token request's body.
fn mint_body(outcome: &Outcome) -> serde_json::Value {
    let post = outcome
        .requests
        .iter()
        .find(|request| request.method == "POST")
        .expect("no access-token request");
    serde_json::from_str(&post.body).expect("the access-token request is not JSON")
}

/// Asserts a failure: `code`, nothing on stdout, and one `mintswarm-server token: ` line on stderr.
fn assert_failed(outcome: &Outcome, code: u8, what: &str) {
    assert_eq!(outcome.code, code, "{what}: stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, "", "{what}");
    assert!(
        outcome.stderr.starts_with(PREFIX)
            && outcome.stderr.ends_with('\n')
            && outcome.stderr.matches('\n').count() == 1,
        "{what}: stderr {:?}",
        outcome.stderr
    );
}

#[tokio::test]
async fn prints_one_token_for_one_repository_and_exactly_the_permissions_asked_for() {
    let home = Home::new();
    let server = Responder::start().await;
    script_mint(&server, TOKEN);
    let outcome = run(&home, &server, &Case::default()).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{TOKEN}\n"));
    assert_eq!(outcome.stderr, "");
    assert_eq!(outcome.requests.len(), 2);
    assert_eq!(outcome.requests[0].method, "GET");
    assert_eq!(outcome.requests[0].path, "/repos/octo/widgets/installation");
    assert_eq!(outcome.requests[1].method, "POST");
    assert_eq!(
        outcome.requests[1].path,
        "/app/installations/4242/access_tokens"
    );
    assert_eq!(
        mint_body(&outcome),
        serde_json::json!({
            "repositories": ["widgets"],
            "permissions": {"contents": "write", "issues": "read"},
        })
    );
}

#[tokio::test]
async fn a_permission_the_installation_lacks_exits_non_zero_without_a_token() {
    let home = Home::new();
    let server = Responder::start().await;
    server.reply(200, r#"{"id": 4242}"#);
    server.reply(
        422,
        r#"{"message": "The permissions requested are not granted to this installation."}"#,
    );
    let case = Case {
        permissions: r#"{"administration":"write"}"#,
        ..Case::default()
    };
    let outcome = run(&home, &server, &case).await;
    assert_failed(&outcome, FAILED, "422");
    assert_eq!(outcome.requests.len(), 2);
    assert_eq!(
        mint_body(&outcome),
        serde_json::json!({
            "repositories": ["widgets"],
            "permissions": {"administration": "write"},
        })
    );
}

#[tokio::test]
async fn the_keeper_is_refused_the_bees_config_without_contacting_github() {
    let home = Home::new();
    let bee = home.config("bee-app.json");
    home.put_config("keeper-app.json", KEEPER_APP_ID, BEE_SLUG, KEEPER_CLIENT);
    for (vars, wording) in [
        (
            vec![("MSW_KEEPER_CONFIG", bee.clone().into_os_string())],
            "is the bee's config",
        ),
        (Vec::new(), "has the bee's slug"),
    ] {
        let server = Responder::start().await;
        script_mint(&server, TOKEN);
        let case = Case {
            role: Role::Keeper,
            vars,
            ..Case::default()
        };
        let outcome = run(&home, &server, &case).await;
        assert_failed(&outcome, REFUSED, wording);
        assert!(outcome.stderr.contains(wording), "{:?}", outcome.stderr);
        assert!(
            outcome.requests.is_empty(),
            "{wording}: GitHub was contacted"
        );
    }
}

#[tokio::test]
async fn the_keeper_mints_with_its_own_config() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    script_mint(&server, TOKEN);
    let case = Case {
        role: Role::Keeper,
        ..Case::default()
    };
    let outcome = run(&home, &server, &case).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{TOKEN}\n"));
    assert_eq!(outcome.requests.len(), 2);
}

#[tokio::test]
async fn an_error_line_prints_no_source_twice() {
    let home = Home::new();
    let server = Responder::start().await;
    let case = Case {
        vars: vec![(
            "MSW_APP_CONFIG",
            home.config("missing.json").into_os_string(),
        )],
        ..Case::default()
    };
    let outcome = run(&home, &server, &case).await;
    assert_failed(&outcome, REFUSED, "missing bee config");
    let segments: Vec<&str> = outcome.stderr.trim_end().rsplit(": ").take(2).collect();
    assert_eq!(segments.len(), 2, "{:?}", outcome.stderr);
    assert_ne!(segments[0], segments[1], "{:?}", outcome.stderr);
    assert!(outcome.requests.is_empty());
}

/// How a leak-test row sets up its home and GitHub.
enum Setup {
    /// The bee's home as [`Home::new`] makes it.
    Plain,
    /// The bee's config replaced by text that is not JSON.
    MalformedConfig,
    /// The bee's key removed from the store.
    MissingKey,
    /// The bee's key replaced by [`MALFORMED_KEY`].
    MalformedKey,
}

/// What GitHub answers in a leak-test row.
enum GitHub {
    /// Nothing is scripted; the row must not reach GitHub.
    Unreached,
    /// The installation lookup answers this status.
    Installation(u16),
    /// The installation is found and the token request answers this status and body.
    Mint(u16, String),
    /// The installation is found and the token request's connection is dropped.
    DroppedMint,
}

struct Row {
    what: &'static str,
    setup: Setup,
    case: Case<'static>,
    github: GitHub,
    code: u8,
}

fn rows() -> Vec<Row> {
    let row = |what, setup, case, github, code| Row {
        what,
        setup,
        case,
        github,
        code,
    };
    let bee = |permissions| Case {
        permissions,
        ..Case::default()
    };
    let keeper = || Case {
        role: Role::Keeper,
        ..Case::default()
    };
    let token_body = |token: &str, expires_at: &str| {
        format!(r#"{{"token": "{token}", "expires_at": "{expires_at}"}}"#)
    };
    vec![
        row(
            "success",
            Setup::Plain,
            Case::default(),
            GitHub::Mint(201, token_body(TOKEN, "2099-01-01T00:00:00Z")),
            0,
        ),
        row(
            "missing bee config",
            Setup::Plain,
            Case {
                vars: vec![("MSW_APP_CONFIG", OsString::from("/nonexistent/bee.json"))],
                ..Case::default()
            },
            GitHub::Unreached,
            REFUSED,
        ),
        row(
            "malformed bee config",
            Setup::MalformedConfig,
            Case::default(),
            GitHub::Unreached,
            REFUSED,
        ),
        row(
            "keeper with the bee's path",
            Setup::Plain,
            Case {
                role: Role::Keeper,
                vars: vec![("MSW_KEEPER_CONFIG", OsString::from("BEE_PATH"))],
                ..Case::default()
            },
            GitHub::Unreached,
            REFUSED,
        ),
        row(
            "keeper with the bee's slug",
            Setup::Plain,
            Case {
                role: Role::Keeper,
                vars: vec![("MSW_KEEPER_CONFIG", OsString::from("BEE_SLUG"))],
                ..Case::default()
            },
            GitHub::Unreached,
            REFUSED,
        ),
        row(
            "missing keeper config",
            Setup::Plain,
            keeper(),
            GitHub::Unreached,
            REFUSED,
        ),
        row(
            "missing key",
            Setup::MissingKey,
            Case::default(),
            GitHub::Unreached,
            REFUSED,
        ),
        row(
            "malformed key",
            Setup::MalformedKey,
            Case::default(),
            GitHub::Unreached,
            REFUSED,
        ),
        row(
            "refused --repo",
            Setup::Plain,
            Case {
                repo: "octo",
                ..Case::default()
            },
            GitHub::Unreached,
            REFUSED,
        ),
        row(
            "repo with an extra segment",
            Setup::Plain,
            Case {
                repo: "octo/widgets/extra",
                ..Case::default()
            },
            GitHub::Unreached,
            REFUSED,
        ),
        row(
            "permissions not JSON",
            Setup::Plain,
            bee("contents=write"),
            GitHub::Unreached,
            REFUSED,
        ),
        row(
            "permissions not an object",
            Setup::Plain,
            bee(r#"["contents"]"#),
            GitHub::Unreached,
            REFUSED,
        ),
        row(
            "duplicate permission",
            Setup::Plain,
            bee(r#"{"contents":"write","contents":"read"}"#),
            GitHub::Unreached,
            REFUSED,
        ),
        row(
            "permission name refused",
            Setup::Plain,
            bee(r#"{"Contents":"read"}"#),
            GitHub::Unreached,
            REFUSED,
        ),
        row(
            "installation 404",
            Setup::Plain,
            Case::default(),
            GitHub::Installation(404),
            FAILED,
        ),
        row(
            "access token 401",
            Setup::Plain,
            Case::default(),
            GitHub::Mint(401, r#"{"message": "Bad credentials"}"#.to_owned()),
            FAILED,
        ),
        row(
            "access token 422",
            Setup::Plain,
            Case::default(),
            GitHub::Mint(422, r#"{"message": "not granted"}"#.to_owned()),
            FAILED,
        ),
        row(
            "access token 503",
            Setup::Plain,
            Case::default(),
            GitHub::Mint(503, r#"{"message": "unavailable"}"#.to_owned()),
            FAILED,
        ),
        row(
            "access token connection dropped",
            Setup::Plain,
            Case::default(),
            GitHub::DroppedMint,
            FAILED,
        ),
        row(
            "not an installation token",
            Setup::Plain,
            Case::default(),
            GitHub::Mint(
                201,
                token_body("gho_NotAnInstallationToken", "2099-01-01T00:00:00Z"),
            ),
            FAILED,
        ),
        row(
            "response not JSON",
            Setup::Plain,
            Case::default(),
            GitHub::Mint(201, "<html>not json</html>".to_owned()),
            FAILED,
        ),
        row(
            "malformed expires_at",
            Setup::Plain,
            Case::default(),
            GitHub::Mint(201, token_body(TOKEN, "tomorrow")),
            FAILED,
        ),
    ]
}

#[tokio::test]
async fn neither_the_jwt_nor_the_key_appears_in_the_output_on_any_path() {
    let mut outputs = Vec::new();
    let mut jwts = Vec::new();
    for mut row in rows() {
        let home = Home::new();
        match row.setup {
            Setup::Plain => {}
            Setup::MalformedConfig => {
                std::fs::write(home.config("bee-app.json"), "{not json")
                    .expect("cannot spoil the App config");
            }
            Setup::MissingKey => home.remove_key(BEE_SLUG, BEE_CLIENT),
            Setup::MalformedKey => home.put_key(BEE_SLUG, BEE_CLIENT, MALFORMED_KEY.as_bytes()),
        }
        for (_, value) in &mut row.case.vars {
            if value == "BEE_PATH" {
                *value = home.config("bee-app.json").into_os_string();
            } else if value == "BEE_SLUG" {
                *value = home
                    .put_config("other-keeper.json", KEEPER_APP_ID, BEE_SLUG, KEEPER_CLIENT)
                    .into_os_string();
            }
        }
        let server = Responder::start().await;
        match &row.github {
            GitHub::Unreached => {}
            GitHub::Installation(status) => server.reply(*status, r#"{"message": "Not Found"}"#),
            GitHub::Mint(status, body) => {
                server.reply(200, r#"{"id": 4242}"#);
                server.reply(*status, body.clone());
            }
            GitHub::DroppedMint => {
                server.reply(200, r#"{"id": 4242}"#);
                server.drop_connection();
            }
        }
        let outcome = run(&home, &server, &row.case).await;
        if row.code == 0 {
            assert_eq!(outcome.code, 0, "{}: stderr {:?}", row.what, outcome.stderr);
            assert_eq!(outcome.stdout, format!("{TOKEN}\n"), "{}", row.what);
        } else {
            assert_failed(&outcome, row.code, row.what);
        }
        if matches!(row.github, GitHub::Unreached) {
            assert!(
                outcome.requests.is_empty(),
                "{}: GitHub was contacted",
                row.what
            );
        } else {
            assert!(
                !outcome.requests.is_empty(),
                "{}: GitHub was not contacted",
                row.what
            );
        }
        for request in &outcome.requests {
            let jwt = request
                .header("authorization")
                .and_then(|value| value.strip_prefix("Bearer "))
                .expect("a request without a bearer JWT");
            jwts.push(jwt.to_owned());
        }
        outputs.push((row.what, outcome.stdout, outcome.stderr));
    }

    let mut needles = windows(&pem_body(private_key()));
    needles.extend(windows(&pem_body(MALFORMED_KEY.as_bytes())));
    assert!(!jwts.is_empty(), "no JWT was recorded");
    for jwt in &jwts {
        needles.push(jwt.clone());
        needles.extend(jwt.split('.').map(str::to_owned));
    }
    for (what, stdout, stderr) in &outputs {
        assert_no_leak(what, stdout, &needles);
        assert_no_leak(what, stderr, &needles);
    }
}

/// The `token` arguments of a keeper mint on [`REPO`], with `--project-setup` naming `setup`.
fn token_args(setup: &str) -> [&str; 9] {
    [
        "token",
        "--role",
        "keeper",
        "--repo",
        REPO,
        "--permissions",
        PERMISSIONS,
        "--project-setup",
        setup,
    ]
}

#[test]
fn the_binary_refuses_the_keeper_the_bees_config() {
    let home = Home::new();
    let home_var = home.path().as_os_str().to_owned();
    let bee = home.config("bee-app.json").into_os_string();
    let slug = home
        .put_config("keeper-app.json", KEEPER_APP_ID, BEE_SLUG, KEEPER_CLIENT)
        .into_os_string();
    let setup = put_project_setup(home.path(), REPO, Named::Tracking);
    let setup = setup.to_str().expect("a UTF-8 path");
    for (keeper, wording) in [(&bee, "is the bee's config"), (&slug, "has the bee's slug")] {
        let output = binary(
            &token_args(setup),
            &[("HOME", &home_var), ("MSW_KEEPER_CONFIG", keeper)],
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{wording}: {stderr:?}");
        assert!(output.stdout.is_empty(), "{wording}");
        assert!(
            stderr.starts_with(PREFIX) && stderr.matches('\n').count() == 1,
            "{stderr:?}"
        );
        assert!(stderr.contains(wording), "{stderr:?}");
        assert_no_leak(wording, &stderr, &windows(&pem_body(private_key())));
    }
}

#[test]
fn the_binary_refuses_an_unusable_key_store_environment() {
    let home = Home::new();
    let home_var = home.path().as_os_str().to_owned();
    let bad_timeout = OsString::from("soon");
    let setup = put_project_setup(home.path(), REPO, Named::Tracking);
    let args = [
        "token",
        "--role",
        "bee",
        "--repo",
        REPO,
        "--permissions",
        PERMISSIONS,
        "--project-setup",
        setup.to_str().expect("a UTF-8 path"),
    ];
    for (what, vars) in [
        ("no HOME", vec![]),
        (
            "invalid MSW_KEY_STORE_TIMEOUT",
            vec![("HOME", &home_var), ("MSW_KEY_STORE_TIMEOUT", &bad_timeout)],
        ),
    ] {
        let output = binary(&args, &vars);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(output.status.code(), Some(2), "{what}: {stderr:?}");
        assert!(output.stdout.is_empty(), "{what}");
        assert!(
            stderr.starts_with(PREFIX) && stderr.matches('\n').count() == 1,
            "{what}: {stderr:?}"
        );
        assert_no_leak(what, &stderr, &windows(&pem_body(private_key())));
    }
}

#[test]
fn the_binary_needs_permissions() {
    let home = Home::new();
    let home_var = home.path().as_os_str().to_owned();
    let output = binary(
        &["token", "--role", "bee", "--repo", REPO],
        &[("HOME", &home_var)],
    );
    assert_eq!(output.status.code(), Some(2));
    assert!(output.stdout.is_empty());
}

/// The record options of a project setup file under `home` naming `upstream/widgets` as a
/// source tracker, whose work goes to `octo/home`.
fn source_records(home: &Home) -> RecordArgs {
    let dir = home.path().join("source-records");
    std::fs::create_dir_all(&dir).expect("cannot make the records directory");
    RecordArgs {
        config: None,
        project_setup: Some(put_project_setup(&dir, "upstream/widgets", Named::Source)),
    }
}

#[tokio::test]
async fn a_source_named_by_the_project_setup_is_refused_issues_write_and_mints_the_read_pair() {
    let home = Home::new();
    for role in [Role::Bee, Role::Keeper] {
        let server = Responder::start().await;
        script_mint(&server, TOKEN);
        let refused = Case {
            role,
            repo: "upstream/widgets",
            permissions: r#"{"issues":"write"}"#,
            records: CaseRecords::Given(source_records(&home)),
            ..Case::default()
        };
        let outcome = run(&home, &server, &refused).await;
        assert_failed(&outcome, REFUSED, "issues write on a source");
        assert!(outcome.requests.is_empty(), "GitHub was contacted");
    }
    let server = Responder::start().await;
    script_mint(&server, TOKEN);
    let read = Case {
        repo: "upstream/widgets",
        permissions: r#"{"issues":"read","metadata":"read"}"#,
        records: CaseRecords::Given(source_records(&home)),
        ..Case::default()
    };
    let outcome = run(&home, &server, &read).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, format!("{TOKEN}\n"));
    assert_eq!(
        mint_body(&outcome),
        serde_json::json!({
            "repositories": ["widgets"],
            "permissions": {"issues": "read", "metadata": "read"},
        })
    );
}

#[tokio::test]
async fn without_a_record_option_every_request_is_refused_before_github() {
    let home = Home::new();
    for permissions in [
        r#"{"issues":"write"}"#,
        r#"{"contents":"read"}"#,
        r#"{"issues":"read","metadata":"read"}"#,
    ] {
        let server = Responder::start().await;
        script_mint(&server, TOKEN);
        let case = Case {
            permissions,
            records: CaseRecords::Given(RecordArgs::default()),
            ..Case::default()
        };
        let outcome = run(&home, &server, &case).await;
        assert_failed(&outcome, REFUSED, permissions);
        assert!(
            outcome.stderr.contains("--project-setup"),
            "{:?}",
            outcome.stderr
        );
        assert!(
            outcome.requests.is_empty(),
            "{permissions}: GitHub was contacted"
        );
    }
}

#[test]
fn every_token_command_in_the_readme_names_a_record_option() {
    let readme = std::fs::read_to_string(concat!(env!("CARGO_MANIFEST_DIR"), "/README.md"))
        .expect("the README is read");
    let mut fenced = false;
    let mut commands = 0;
    let mut joined = String::new();
    for line in readme.lines() {
        if line.trim_start().starts_with("```") {
            fenced = !fenced;
            joined.clear();
            continue;
        }
        if !fenced {
            continue;
        }
        if let Some(head) = line.strip_suffix('\\') {
            joined.push_str(head);
            continue;
        }
        joined.push_str(line);
        if joined.contains("mintswarm-server token") {
            commands += 1;
            assert!(
                joined.contains("--project-setup") || joined.contains("--config"),
                "a token command without a record option: {joined}"
            );
        }
        joined.clear();
    }
    assert!(commands > 0, "the README shows no token command");
}
