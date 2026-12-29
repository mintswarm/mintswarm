//! `mintswarm-server reclassify split` and `check-parent` against a scripted GitHub: the types
//! come from the kinds of the tracker mapping at the base commit, split from the
//! `.mintswarm/config.yaml` GitHub serves at that commit, never the worktree's; `split`
//! re-types an implementation issue once, confirms the type, posts one keeper comment and prints
//! its lines, and a re-run writes nothing more; `check-parent` passes a plan or design parent
//! only; and no secret leaks on any path.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

mod support;

use std::ffi::OsString;
use std::path::PathBuf;
use std::time::Duration;

use mintswarm_config::test_fixtures::REPO_CONFIG;
use mintswarm_core::mint::MintSource;
use mintswarm_github::RetryPolicy;
use mintswarm_github::test_fixtures::responder::{Request, Responder};
use mintswarm_server::reclassify::{self, Common, FAILED, REFUSED};
use mintswarm_server::records::RecordArgs;
use support::{Home, KEEPER_SLUG, assert_no_leak, pem_body, private_key, script_mint, windows};

const KEEPER_TOKEN: &str = "ghs_KeeperMintedT0ken0123456789abcdef";
const REPO: &str = "octo/widgets";
const BASE: &str = "0123456789abcdef0123456789abcdef01234567";
const ISSUE_PATH: &str = "/repos/octo/widgets/issues/7";
const COMMENTS_PATH: &str = "/repos/octo/widgets/issues/7/comments";
/// The analysis artefact's number, and the link the comment renders from it.
const ANALYSIS_ARTEFACT: u64 = 2;
const ANALYSIS_URL: &str = "https://github.com/octo/widgets/issues/7/artifacts/2";
const PREFIX: &str = "mintswarm-server reclassify: ";
const FINDING: &str = "the change spans two independent components";
const NOT_FOUND: &str = r#"{"message": "Not Found"}"#;

fn keeper_login() -> String {
    format!("{KEEPER_SLUG}[bot]")
}

fn comment_url(id: u64) -> String {
    format!("https://github.com/octo/widgets/issues/7#issuecomment-{id}")
}

/// The project setup file naming `octo/widgets` as the one repository and tracker, with its
/// settings in `.mintswarm` of `settings_repo`.
fn setup_text(settings_repo: &str) -> String {
    format!(
        "project: widgets\n\
         repositories:\n  - {{ repo_key: widgets, repo: {REPO}, work_branch: main }}\n\
         trackers:\n  - {{ tracker_key: issues, repo: {REPO}, mapping: default }}\n\
         locations:\n  definitions: {{ repo: {REPO}, ref: main, path: \".mintswarm\" }}\n  \
         settings: {{ repo: {settings_repo}, ref: main, path: \".mintswarm\" }}\n\
         memories: {{ backend: github-branch, repo: {REPO}, branch: mem }}\n\
         decision_tracker: issues\n"
    )
}

/// The base commit's `config.yaml`: the repository config whose kinds name `Epic` for plans
/// and `Blueprint` for designs, unlike the worktree's.
fn base_config() -> String {
    let config = REPO_CONFIG
        .replace("{ issue_type: Plan }", "{ issue_type: Epic }")
        .replace("{ issue_type: Design }", "{ issue_type: Blueprint }");
    assert!(config.contains("issue_type: Epic") && config.contains("issue_type: Blueprint"));
    config
}

/// A contents reply holding `text`.
fn contents(name: &str, text: &str) -> String {
    serde_json::json!({
        "type": "file",
        "encoding": "base64",
        "size": text.len(),
        "name": name,
        "path": format!(".mintswarm/{name}"),
        "content": base64(text.as_bytes()),
    })
    .to_string()
}

/// Standard base64 with padding.
fn base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in bytes.chunks(3) {
        let n = chunk
            .iter()
            .enumerate()
            .fold(0u32, |n, (i, byte)| n | u32::from(*byte) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(char::from(ALPHABET[(n >> (18 - 6 * i) & 63) as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// Scripts the read mint and the mapping read at [`BASE`]: no `settings.yaml` at a commit GitHub
/// knows, then `config.yaml`.
fn script_mapping(server: &Responder) {
    script_mint(server, KEEPER_TOKEN);
    server.reply(404, NOT_FOUND);
    server.reply(200, format!(r#"{{"sha": "{BASE}"}}"#));
    server.reply(200, contents("config.yaml", &base_config()));
}

/// The mapping-read requests [`script_mapping`] answers, as `METHOD path`.
fn mapping_reads() -> Vec<String> {
    vec![
        "POST /app/installations/4242/access_tokens".to_owned(),
        format!("GET /repos/octo/widgets/contents/.mintswarm/settings.yaml?ref={BASE}"),
        format!("GET /repos/octo/widgets/commits/{BASE}"),
        format!("GET /repos/octo/widgets/contents/.mintswarm/config.yaml?ref={BASE}"),
    ]
}

/// Issue 7 as GitHub answers a read or a type change, typed `kind`, or untyped for `None`.
fn issue(kind: Option<&str>) -> String {
    serde_json::json!({
        "id": 3_000_007, "number": 7, "title": "feat(core): two changes", "body": "Both.",
        "state": "open", "html_url": "https://github.com/octo/widgets/issues/7",
        "user": {"login": "maintainer", "id": 1, "type": "User"},
        "labels": [],
        "type": kind.map(|name| serde_json::json!({"id": 21, "name": name})),
        "created_at": "2026-12-01T09:00:00Z", "updated_at": "2026-12-01T10:00:00Z",
    })
    .to_string()
}

/// GitHub's JSON for comment `id` by `login` with `body`.
fn comment_json(id: u64, login: &str, body: &str) -> serde_json::Value {
    serde_json::json!({
        "id": id,
        "html_url": comment_url(id),
        "user": { "login": login, "id": 359_856_779, "type": "Bot" },
        "body": body,
        "created_at": "2026-12-01T11:00:00Z",
        "updated_at": "2026-12-01T11:00:00Z",
    })
}

/// The analysis with a proposed split, or none when `proposed` is false.
fn analysis(proposed: bool) -> String {
    let split = if proposed {
        format!(
            "{{proposed: true, reason: components, components: [core, docs], finding: {FINDING}}}"
        )
    } else {
        "{proposed: false, reason: none, finding: \"\"}".to_owned()
    };
    format!(
        "---\nstatus: complete\nartefact: analysis\nquestions: []\nreason: \"\"\nsplit: {split}\n\
         size: {{value: L, reasons: [\"two components\"]}}\nshort_title: Two Changes\n\
         glossary: {{terms: [], remove: []}}\n---\n\
         # Analysis\n"
    )
}

/// One run: its exit code, stdout, stderr and the requests GitHub saw.
struct Outcome {
    code: u8,
    stdout: String,
    stderr: String,
    requests: Vec<Request>,
}

impl Outcome {
    /// The requests as `METHOD path`, without the first installation lookup.
    fn summary(&self) -> Vec<String> {
        self.requests
            .iter()
            .map(|request| format!("{} {}", request.method, request.path))
            .filter(|line| !line.ends_with("/installation"))
            .collect()
    }

    /// The writes GitHub saw, without the token mints.
    fn writes(&self) -> Vec<&Request> {
        self.requests
            .iter()
            .filter(|request| request.method != "GET" && !request.path.ends_with("/access_tokens"))
            .collect()
    }

    fn assert_clean(&self) {
        let pem = String::from_utf8_lossy(private_key()).into_owned();
        let mut needles = vec![KEEPER_TOKEN.to_owned(), pem.clone()];
        needles.extend(windows(&pem_body(private_key())));
        for (what, text) in [("stdout", &self.stdout), ("stderr", &self.stderr)] {
            assert_no_leak(what, text, &needles);
        }
    }
}

fn source(home: &Home, server: &Responder) -> MintSource {
    MintSource {
        api_base: server.base.clone(),
        retry: RetryPolicy {
            attempts: 1,
            base_delay: Duration::from_millis(1),
            max_delay: Duration::from_millis(1),
            ..RetryPolicy::default()
        },
        tools: home.tools.clone(),
    }
}

/// Writes the setup file with settings in `settings_repo`, and gives the common options.
fn common(home: &Home, issue: u64, settings_repo: &str) -> Common {
    let setup = home.path().join("project-setup.yaml");
    std::fs::write(&setup, setup_text(settings_repo)).expect("cannot write the setup file");
    Common {
        repo: REPO.to_owned(),
        records: RecordArgs {
            config: None,
            project_setup: Some(setup.clone()),
        },
        setup,
        base: BASE.to_owned(),
        issue,
    }
}

fn split_request(home: &Home, proposed: bool) -> reclassify::Request {
    let path: PathBuf = home.path().join("analysis.md");
    std::fs::write(&path, analysis(proposed)).expect("cannot write the analysis");
    reclassify::Request::Split {
        common: common(home, 7, REPO),
        analysis: path,
        analysis_artefact: ANALYSIS_ARTEFACT,
    }
}

fn parent_request(home: &Home) -> reclassify::Request {
    reclassify::Request::CheckParent(common(home, 7, REPO))
}

async fn run(home: &Home, server: &Responder, request: &reclassify::Request) -> Outcome {
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let code = reclassify::run(
        request,
        &source(home, server),
        |_: &str| None::<OsString>,
        home.key_env(),
        &mut stdout,
        &mut stderr,
    )
    .await;
    let outcome = Outcome {
        code,
        stdout: String::from_utf8(stdout).expect("stdout is UTF-8"),
        stderr: String::from_utf8(stderr).expect("stderr is UTF-8"),
        requests: server.requests(),
    };
    outcome.assert_clean();
    outcome
}

/// Asserts a failure: `code`, nothing on stdout, and one `mintswarm-server reclassify: ` line
/// on stderr.
fn assert_failed(outcome: &Outcome, code: u8) {
    assert_eq!(outcome.code, code, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, "");
    assert!(
        outcome.stderr.starts_with(PREFIX)
            && outcome.stderr.ends_with('\n')
            && outcome.stderr.matches('\n').count() == 1,
        "stderr {:?}",
        outcome.stderr
    );
}

fn report(link: &str) -> String {
    format!(
        "kind: plan\nstate: Decomposing (re-classified as plan)\ncomment: {link}\n\
         package: Re-classified from Task to Epic: {FINDING} ({link})\n"
    )
}

/// A keeper home and a server scripted with the mapping read and the write mint.
async fn ready() -> (Home, Responder) {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    script_mapping(&server);
    script_mint(&server, KEEPER_TOKEN);
    (home, server)
}

/// The requests before the issue's own: the mapping read and the write mint.
fn before_issue() -> Vec<String> {
    let mut lines = mapping_reads();
    lines.push("POST /app/installations/4242/access_tokens".to_owned());
    lines
}

#[tokio::test]
async fn split_retypes_an_implementation_issue_as_the_mapping_plan_type_and_posts_one_keeper_comment()
 {
    let (home, server) = ready().await;
    server.reply(200, issue(Some("Task")));
    server.reply(200, issue(Some("Epic")));
    server.reply(
        201,
        comment_json(9301, &keeper_login(), "<!-- mintswarm: reclassified -->").to_string(),
    );
    let outcome = run(&home, &server, &split_request(&home, true)).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stderr, "");
    assert_eq!(outcome.stdout, report(&comment_url(9301)));
    let mut expected = before_issue();
    expected.extend([
        format!("GET {ISSUE_PATH}"),
        format!("PATCH {ISSUE_PATH}"),
        format!("POST {COMMENTS_PATH}"),
    ]);
    assert_eq!(outcome.summary(), expected);
    let writes = outcome.writes();
    assert_eq!(writes.len(), 2);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&writes[0].body).unwrap(),
        serde_json::json!({ "type": "Epic" })
    );
    let posted: serde_json::Value = serde_json::from_str(&writes[1].body).unwrap();
    let body = posted["body"].as_str().unwrap();
    assert!(
        body.starts_with("<!-- mintswarm: reclassified -->\n"),
        "{body}"
    );
    assert!(body.contains("from `Task` to `Epic`"), "{body}");
    assert!(
        body.contains(&format!("- **Analysis:** {ANALYSIS_URL}")),
        "{body}"
    );
    for request in &outcome.requests[2..] {
        if !request.path.ends_with("/installation") && !request.path.ends_with("/access_tokens") {
            assert_eq!(
                request.header("authorization"),
                Some(format!("Bearer {KEEPER_TOKEN}").as_str())
            );
        }
    }
}

#[tokio::test]
async fn a_type_github_did_not_take_exits_1_and_posts_no_comment() {
    let (home, server) = ready().await;
    server.reply(200, issue(Some("Task")));
    server.reply(200, issue(Some("Task")));
    let outcome = run(&home, &server, &split_request(&home, true)).await;
    assert_failed(&outcome, FAILED);
    assert_eq!(outcome.writes().len(), 1, "the PATCH only");
    assert!(outcome.stderr.contains("Epic"), "{}", outcome.stderr);
}

#[tokio::test]
async fn a_rerun_on_a_plan_issue_with_a_marker_comment_writes_nothing() {
    let (home, server) = ready().await;
    server.reply(200, issue(Some("Epic")));
    server.reply(200, issue(Some("Epic")));
    let marked = comment_json(
        9301,
        &keeper_login(),
        "<!-- mintswarm: reclassified -->\nRe-classified.",
    );
    server.reply(200, serde_json::json!([marked]).to_string());
    let outcome = run(&home, &server, &split_request(&home, true)).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert!(outcome.writes().is_empty());
    assert_eq!(outcome.stdout, report(&comment_url(9301)));
}

#[tokio::test]
async fn a_bee_authored_marker_counts_and_nothing_is_posted() {
    let (home, server) = ready().await;
    server.reply(200, issue(Some("Epic")));
    server.reply(200, issue(Some("Epic")));
    let marked = comment_json(
        9302,
        "mintswarm-dev-bee[bot]",
        "<!-- mintswarm: reclassified -->\nRe-classified.",
    );
    server.reply(200, serde_json::json!([marked]).to_string());
    let outcome = run(&home, &server, &split_request(&home, true)).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert!(outcome.writes().is_empty());
    assert_eq!(outcome.stdout, report(&comment_url(9302)));
}

#[tokio::test]
async fn a_rerun_without_a_marker_comment_posts_it_once() {
    let (home, server) = ready().await;
    server.reply(200, issue(Some("Epic")));
    server.reply(200, issue(Some("Epic")));
    let other = comment_json(9300, "maintainer", "Looks right.");
    server.reply(200, serde_json::json!([other]).to_string());
    server.reply(
        201,
        comment_json(9303, &keeper_login(), "<!-- mintswarm: reclassified -->").to_string(),
    );
    let outcome = run(&home, &server, &split_request(&home, true)).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    let writes = outcome.writes();
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].method, "POST");
    assert_eq!(writes[0].path, COMMENTS_PATH);
    assert_eq!(outcome.stdout, report(&comment_url(9303)));
}

#[tokio::test]
async fn split_prints_the_kind_state_comment_and_package_lines() {
    let (home, server) = ready().await;
    server.reply(200, issue(Some("Task")));
    server.reply(200, issue(Some("Epic")));
    server.reply(
        201,
        comment_json(9301, &keeper_login(), "<!-- mintswarm: reclassified -->").to_string(),
    );
    let first = run(&home, &server, &split_request(&home, true)).await;
    assert_eq!(first.code, 0, "stderr {:?}", first.stderr);

    // The re-run: the tokens are minted again by a new client.
    let (home, server) = ready().await;
    server.reply(200, issue(Some("Epic")));
    server.reply(200, issue(Some("Epic")));
    let marked = comment_json(9301, &keeper_login(), "<!-- mintswarm: reclassified -->");
    server.reply(200, serde_json::json!([marked]).to_string());
    let rerun = run(&home, &server, &split_request(&home, true)).await;
    assert_eq!(rerun.code, 0, "stderr {:?}", rerun.stderr);

    let expected = format!(
        "kind: plan\n\
         state: Decomposing (re-classified as plan)\n\
         comment: https://github.com/octo/widgets/issues/7#issuecomment-9301\n\
         package: Re-classified from Task to Epic: {FINDING} \
         (https://github.com/octo/widgets/issues/7#issuecomment-9301)\n"
    );
    assert_eq!(first.stdout, expected);
    assert_eq!(rerun.stdout, expected);
}

#[tokio::test]
async fn split_without_a_proposal_prints_the_implementation_kind_and_sends_nothing() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    let outcome = run(&home, &server, &split_request(&home, false)).await;
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stdout, "kind: implementation\n");
    assert!(outcome.requests.is_empty());
}

#[tokio::test]
async fn an_issue_of_another_type_is_refused_before_any_write() {
    for kind in [Some("Blueprint"), None] {
        let (home, server) = ready().await;
        server.reply(200, issue(kind));
        let outcome = run(&home, &server, &split_request(&home, true)).await;
        assert_failed(&outcome, REFUSED);
        assert!(outcome.writes().is_empty());
    }
}

#[tokio::test]
async fn bad_arguments_and_analyses_are_refused_before_any_request() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    let reclassify::Request::Split {
        common, analysis, ..
    } = split_request(&home, true)
    else {
        unreachable!()
    };
    let cases = [
        reclassify::Request::Split {
            common: Common {
                base: "HEAD".to_owned(),
                ..common.clone()
            },
            analysis: analysis.clone(),
            analysis_artefact: ANALYSIS_ARTEFACT,
        },
        reclassify::Request::Split {
            common: Common {
                repo: "widgets".to_owned(),
                ..common.clone()
            },
            analysis: analysis.clone(),
            analysis_artefact: ANALYSIS_ARTEFACT,
        },
        reclassify::Request::Split {
            common: common.clone(),
            analysis: home.path().join("missing.md"),
            analysis_artefact: ANALYSIS_ARTEFACT,
        },
        reclassify::Request::CheckParent(Common {
            setup: home.path().join("missing.yaml"),
            ..common.clone()
        }),
    ];
    for request in &cases {
        let outcome = run(&home, &server, request).await;
        assert_failed(&outcome, REFUSED);
        assert!(outcome.requests.is_empty(), "{request:?}");
    }
    std::fs::write(&analysis, "---\nartefact: plan\n---\n").unwrap();
    let outcome = run(
        &home,
        &server,
        &reclassify::Request::Split {
            common,
            analysis,
            analysis_artefact: ANALYSIS_ARTEFACT,
        },
    )
    .await;
    assert_failed(&outcome, REFUSED);
    assert!(outcome.requests.is_empty());
}

#[tokio::test]
async fn check_parent_exits_1_unless_the_parent_is_the_plan_or_design_type() {
    for (kind, passes) in [
        (Some("Epic"), true),
        (Some("Blueprint"), true),
        (Some("Task"), false),
        (None, false),
    ] {
        let (home, server) = ready().await;
        server.reply(200, issue(kind));
        let outcome = run(&home, &server, &parent_request(&home)).await;
        let mut expected = before_issue();
        expected.push(format!("GET {ISSUE_PATH}"));
        assert_eq!(outcome.summary(), expected, "{kind:?}");
        if passes {
            assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
            assert_eq!(
                outcome.stdout,
                format!(
                    "#7 is a {} issue: children may be filed under it\n",
                    kind.unwrap()
                )
            );
            assert_eq!(outcome.stderr, "");
        } else {
            assert_failed(&outcome, FAILED);
            assert_eq!(
                outcome.stderr,
                format!(
                    "{PREFIX}refusing to file children under #7: type {} is neither Epic nor \
                     Blueprint\n",
                    kind.unwrap_or("none")
                )
            );
        }
    }
}

#[tokio::test]
async fn the_base_commit_mapping_wins_over_the_worktree() {
    // The worktree's config, at the repository's root, names the default types.
    let local = std::fs::read_to_string("../../.mintswarm/config.yaml")
        .expect("the worktree's .mintswarm/config.yaml");
    assert!(local.contains("{ issue_type: Plan }") && local.contains("{ issue_type: Design }"));
    assert!(!local.contains("issue_type: Epic") && !local.contains("issue_type: Blueprint"));

    let (home, server) = ready().await;
    server.reply(200, issue(Some("Task")));
    server.reply(200, issue(Some("Epic")));
    server.reply(
        201,
        comment_json(9301, &keeper_login(), "<!-- mintswarm: reclassified -->").to_string(),
    );
    let split = run(&home, &server, &split_request(&home, true)).await;
    assert_eq!(split.code, 0, "stderr {:?}", split.stderr);
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&split.writes()[0].body).unwrap(),
        serde_json::json!({ "type": "Epic" })
    );
    assert_eq!(split.summary()[..4], mapping_reads()[..]);

    for (kind, code) in [("Blueprint", 0), ("Design", FAILED)] {
        let (home, server) = ready().await;
        server.reply(200, issue(Some(kind)));
        let outcome = run(&home, &server, &parent_request(&home)).await;
        assert_eq!(outcome.code, code, "{kind}: stderr {:?}", outcome.stderr);
        assert_eq!(outcome.summary()[..4], mapping_reads()[..]);
    }
}

#[tokio::test]
async fn a_settings_location_in_another_repository_exits_2_and_reads_no_contents() {
    let home = Home::new();
    home.put_keeper();
    let server = Responder::start().await;
    let request = reclassify::Request::CheckParent(common(&home, 7, "octo/settings"));
    let outcome = run(&home, &server, &request).await;
    assert_failed(&outcome, REFUSED);
    assert!(
        outcome
            .requests
            .iter()
            .all(|request| !request.path.contains("/contents/")),
        "{:?}",
        outcome.summary()
    );
}

/// `reclassify split` on the built binary: an artefact URL or a number below 1 is a usage
/// error, exit 2, before anything is read or sent.
#[test]
fn split_takes_the_analysis_artefact_as_a_number_only() {
    const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-server");
    let common = [
        "reclassify",
        "split",
        "7",
        "--repo",
        REPO,
        "--setup",
        "/nowhere/setup.yaml",
        "--analysis",
        "/nowhere/analysis.md",
        "--base",
        BASE,
    ];
    for extra in [
        &["--analysis-url", ANALYSIS_URL][..],
        &["--analysis-artefact", "0"][..],
        &["--analysis-artefact", ANALYSIS_URL][..],
        &[][..],
    ] {
        let output = std::process::Command::new(BIN)
            .args(common)
            .args(extra)
            .output()
            .expect("mintswarm-server runs");
        assert_eq!(output.status.code(), Some(2), "{extra:?}");
        assert!(output.stdout.is_empty(), "{extra:?}");
    }
}
