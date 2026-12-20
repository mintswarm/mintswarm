//! `mintswarm-runner tool landing-facts assemble` through the built binary, on temporary git
//! repositories whose `.mintswarm/dogfood/` holds only the project setup file, committed, with a
//! config at the base whose `tracker.actions.merge` row names the keeper App `acme-keeper` and
//! requires `mintswarm/cla`, the saved landing pages of
//! `mintswarm_rules::test_fixtures` with their placeholder head replaced by the repository's, and
//! rounds kept outside the repository. Each repository has its own `HOME` and no system or global
//! git config, and `MSW_KEEPER_CONFIG` names a full keeper config with slug `acme-keeper`.
//! Failures are checked by exit class and the tool's own wording only. The dispatch tests check
//! that only `fetch` leaves the facts file alone, and `fetched_pages_assemble_like_the_fixture_pages`
//! runs `fetch` in-process against a scripted local GitHub serving the same pages, then assembles
//! what it saved.

use std::ffi::OsString;
use std::fs;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

use mintswarm_domain::records::{Band, FactsRecord, Json, SteerVia};
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_rules::binding::digest;
use mintswarm_rules::exit;
use mintswarm_rules::json;
use mintswarm_rules::test_fixtures::{LANDING_PAGES, LANDING_PLACEHOLDER_HEAD};
use mintswarm_runner::tool::landing_facts;
use serde_json::{Value, json};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");
const FACTS: &str = ".mintswarm/job/inputs/landing/facts.json";
const RESPONSES: &str = ".mintswarm/job/landing/responses";
const APPROVED_AT: &str = "2026-11-22T12:00:00Z";
const APPROVAL_URL: &str = "https://github.com/mintswarm/mintswarm/pull/52#issuecomment-9001";
const MARKER: &str = "<!-- mintswarm: steer -->";

const REVIEW: &str = "---
status: complete
artefact: review
reason: \"\"
findings:
  - { id: F1, severity: minor, location: a.rs, claim: A claim., evidence: A test., suggested_fix: Fix it. }
---
# Review round 1: x

## Findings

One minor finding.

## Verdict

changes_required
";

/// An assessment with its envelope in its frontmatter.
const ASSESSMENT: &str = "---\nstatus: complete\nartefact: assessment\nquestions: []\n\
                          reason: \"\"\nenvelope: {\"confidence\": 88, \"band\": \"likely-safe\", \
                          \"hard_triggers\": [], \"reason\": \"y\", \"doubts\": [{\"statement\": \
                          \"s\", \"consequence\": \"c\", \"resolution\": \"r\"}]}\n---\n\
                          # Assessment: x\n\nThe judgement.\n";

/// The keeper App's slug, which the config's merge row lists.
const KEEPER_APP: &str = "acme-keeper";

/// The config at the base: one component, the pipeline block every config needs, and every
/// action row, the merge row trusting the keeper App and requiring `mintswarm/cla`.
const CONFIG: &str = "components:
  runner:
    paths: [\"crates/runner/**\"]
pipeline:
  plan:
    approval:
      mode: human
  plan-review: { max_rounds: 3 }
  design-review: { max_rounds: 3 }
  decomposition-review: { max_rounds: 3 }
  review: { max_rounds: 5 }
  landing:
    mode: human
    footprint: { lines_factor: 1.5 }
tracker:
  actions:
    approve_plan: { people: issue_owner, apps: [] }
    approve_design: { people: issue_owner, apps: [] }
    approve_decomposition: { people: issue_owner, apps: [] }
    approve_pr: { people: codeowners, apps: [] }
    merge: { people: none, apps: [acme-keeper], required_checks: [mintswarm/cla] }
";

/// The project setup file for the fixture's repository on `master`, with both locations at the
/// definitions directory.
fn setup() -> String {
    let location = mintswarm_config::DEFINITIONS_DIR;
    format!(
        "project: widgets
repositories:
  - {{ repo_key: acme--widgets, repo: acme/widgets, work_branch: master }}
trackers:
  - {{ tracker_key: acme--widgets, repo: acme/widgets }}
locations:
  definitions: {{ repo: acme/widgets, ref: master, path: {location} }}
  settings: {{ repo: acme/widgets, ref: master, path: {location} }}
memories: {{ backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }}
decision_tracker: acme--widgets
"
    )
}

/// What a run gave.
#[derive(Debug)]
struct Ran {
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

/// A repository with a base and a head commit, the saved pages, kept rounds and a keeper config.
struct Fixture {
    repo: TempDir,
    home: TempDir,
    outside: TempDir,
    head: String,
    base: String,
}

/// Runs git with no system or global config and `HOME` at `home`, in `dir`; its trimmed stdout.
fn git_in(dir: &Path, home: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("HOME", home)
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// A report whose every gate passed, for the input [`gates_input`] writes.
fn passing_report() -> Vec<u8> {
    serde_json::to_vec_pretty(&json!({
        "reportFormat": "CTRF",
        "results": {
            "tool": {"name": "mintswarm-gates"},
            "summary": {"tests": 1, "passed": 1, "failed": 0, "skipped": 0, "pending": 0, "other": 0},
            "tests": [{"name": "whitespace", "status": "passed", "duration": 1}],
        },
    }))
    .expect("the report serialises")
}

fn gates_input() -> Vec<u8> {
    b"{\"gates\": [{\"name\": \"whitespace\", \"command\": \"true\"}]}\n".to_vec()
}

/// Keeps a round under `rounds` as `keep-round` keeps it.
fn keep(rounds: &Path, kind: &str, number: u32, head: &str, files: &[(&str, Vec<u8>)]) {
    let dir = rounds.join(format!("{kind}-{number}"));
    fs::create_dir_all(&dir).expect("the round's directory");
    let mut listed: Vec<Value> = Vec::new();
    for (name, bytes) in files {
        fs::write(dir.join(name), bytes).expect("a kept file");
        listed.push(json!({"name": name, "sha256": digest(bytes)}));
    }
    listed.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
    let record = format!(
        "{{\"tool\": \"mintswarm-keep-round\", \"version\": 2, \"kind\": \"{kind}\", \"round\": \
         {number}, \"head\": \"{head}\", \"kept_at\": \"2026-11-22T13:00:00Z\", \"files\": {}}}\n",
        serde_json::to_string(&listed).expect("the files serialise")
    );
    fs::write(dir.join("round.json"), record).expect("round.json");
}

impl Fixture {
    fn new() -> Fixture {
        let repo = TempDir::new().expect("a repository");
        let home = TempDir::new().expect("a home");
        let outside = TempDir::new().expect("a place outside");
        let git = |args: &[&str]| git_in(repo.path(), home.path(), args);
        git(&["init", "-q"]);
        fs::write(repo.path().join(".gitignore"), ".mintswarm/job/\n").expect("the ignore file");
        fs::write(repo.path().join("a.txt"), "hi\n").expect("a file");
        let setup_file = mintswarm_config::SETUP_FILE;
        let setup_path = repo.path().join(setup_file);
        fs::create_dir_all(setup_path.parent().expect("a parent")).expect("the setup directory");
        fs::write(&setup_path, setup()).expect("the setup file");
        let config = repo.path().join(".mintswarm/config.yaml");
        fs::write(&config, CONFIG).expect("the config");
        git(&[
            "add",
            ".gitignore",
            "a.txt",
            ".mintswarm/config.yaml",
            setup_file,
        ]);
        git(&["commit", "-q", "-m", "base"]);
        let base = git(&["rev-parse", "HEAD"]);
        git(&["commit", "-q", "--allow-empty", "-m", "head"]);
        let head = git(&["rev-parse", "HEAD"]);
        let fixture = Fixture {
            repo,
            home,
            outside,
            head,
            base,
        };
        fixture.save_pages(&fixture.responses(), |text| text.to_owned());
        let rounds = fixture.rounds();
        keep(
            &rounds,
            "gates",
            1,
            &fixture.head,
            &[
                ("gates.ctrf.json", passing_report()),
                ("gates.input.json", gates_input()),
            ],
        );
        keep(
            &rounds,
            "review",
            1,
            &fixture.head,
            &[("review.md", REVIEW.as_bytes().to_vec())],
        );
        fixture.keeper_config(KEEPER_APP);
        fixture
    }

    fn path(&self) -> &Path {
        self.repo.path()
    }

    fn responses(&self) -> PathBuf {
        self.path().join(RESPONSES)
    }

    fn rounds(&self) -> PathBuf {
        self.outside.path().join("rounds")
    }

    fn keeper_path(&self) -> PathBuf {
        self.outside.path().join("keeper-app.json")
    }

    /// A full keeper config with `slug`.
    fn keeper_config(&self, slug: &str) {
        let config = json!({
            "app_id": 8, "slug": slug, "client_id": "Iv23keeper", "keychain_service": "acme-keeper",
            "key_store": "file", "bot_user_id": 8,
        });
        fs::write(self.keeper_path(), config.to_string()).expect("the keeper config");
    }

    /// Saves the pages into `dir`, the placeholder head replaced by the repository's and then
    /// `edit` applied to each text.
    fn save_pages(&self, dir: &Path, edit: impl Fn(&str) -> String) {
        fs::create_dir_all(dir).expect("the responses directory");
        for (name, text) in LANDING_PAGES {
            let text = edit(&text.replace(LANDING_PLACEHOLDER_HEAD, &self.head));
            fs::write(dir.join(name), text).expect("a page");
        }
    }

    /// The arguments with `replace` applied (`None` leaves an option out) and `extra` appended.
    fn args(&self, replace: &[(&str, Option<OsString>)], extra: &[&str]) -> Vec<OsString> {
        let mut args: Vec<(&str, Option<OsString>)> = vec![
            ("--responses", Some(RESPONSES.into())),
            ("--pr", Some("52".into())),
            ("--issue", Some("47".into())),
            ("--head", Some("HEAD".into())),
            ("--base", Some("HEAD~1".into())),
            ("--approver", Some("zmij".into())),
            ("--approved-at", Some(APPROVED_AT.into())),
            ("--approval-url", Some(APPROVAL_URL.into())),
            ("--rounds", Some(self.rounds().into())),
        ];
        for (name, value) in replace {
            match args.iter_mut().find(|(n, _)| n == name) {
                Some(entry) => entry.1.clone_from(value),
                None => args.push((name, value.clone())),
            }
        }
        let mut out: Vec<OsString> = vec!["assemble".into()];
        for (name, value) in args {
            if let Some(value) = value {
                out.push(name.into());
                out.push(value);
            }
        }
        out.extend(extra.iter().map(OsString::from));
        out
    }

    /// The binary in `cwd` with `args`, `MSW_KEEPER_CONFIG` at `keeper` and `PATH` at `path`.
    fn run_with(
        &self,
        cwd: &Path,
        args: &[OsString],
        keeper: &Path,
        path: Option<&OsString>,
    ) -> Ran {
        let mut command = Command::new(BIN);
        command
            .arg("tool")
            .arg("landing-facts")
            .args(["--worktree", "."])
            .args(args)
            .current_dir(cwd)
            .env_remove("GIT_DIR")
            .env_remove("GIT_WORK_TREE")
            .env("HOME", self.home.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("MSW_KEEPER_CONFIG", keeper);
        if let Some(path) = path {
            command.env("PATH", path);
        }
        let output = command.output().expect("the binary runs");
        Ran {
            code: output.status.code(),
            stdout: String::from_utf8_lossy(&output.stdout).into_owned(),
            stderr: String::from_utf8_lossy(&output.stderr).into_owned(),
        }
    }

    fn run(&self, args: &[OsString]) -> Ran {
        self.run_with(self.path(), args, &self.keeper_path(), None)
    }

    /// Writes a stale facts file under `cwd`.
    fn stale(cwd: &Path) {
        let facts = cwd.join(FACTS);
        fs::create_dir_all(facts.parent().expect("a parent")).expect("the facts directory");
        fs::write(facts, "{\"stale\": true}\n").expect("the stale facts");
    }

    /// A run that must exit 0; the facts it wrote.
    #[track_caller]
    fn facts(&self, args: &[OsString]) -> FactsRecord {
        Fixture::stale(self.path());
        let ran = self.run(args);
        assert_eq!(ran.code, Some(0), "{ran:?}");
        assert!(ran.stdout.starts_with("facts: "), "{ran:?}");
        let text = fs::read_to_string(self.path().join(FACTS)).expect("the facts");
        serde_json::from_str(&text).expect("the facts are a FactsRecord")
    }

    /// A run from `cwd` over a stale facts file there that must exit 2 with a `landing-facts: `
    /// line holding `fragment` and leave no facts file.
    #[track_caller]
    fn refused_in(&self, cwd: &Path, args: &[OsString], keeper: &Path, fragment: &str) {
        Fixture::stale(cwd);
        let ran = self.run_with(cwd, args, keeper, None);
        assert_eq!(ran.code, Some(2), "{fragment}: {ran:?}");
        assert!(
            ran.stderr.starts_with("landing-facts: ") && ran.stderr.lines().count() == 1,
            "{fragment}: {ran:?}"
        );
        assert!(ran.stderr.contains(fragment), "{fragment}: {ran:?}");
        assert!(
            !cwd.join(FACTS).exists(),
            "{fragment}: a facts file is left"
        );
    }

    #[track_caller]
    fn refused(&self, args: &[OsString], fragment: &str) {
        self.refused_in(self.path(), args, &self.keeper_path(), fragment);
    }
}

fn some(value: impl Into<OsString>) -> Option<OsString> {
    Some(value.into())
}

// --- criterion 1: the facts are written ----------------------------------------------------------

#[test]
fn a_full_run_writes_the_facts_and_exits_0() {
    let fixture = Fixture::new();
    let facts = fixture.facts(&fixture.args(&[], &[]));
    assert_eq!(
        (
            facts.tool.as_str(),
            facts.version,
            facts.pr.0,
            facts.issue.0
        ),
        ("mintswarm-landing-facts", 3, 52, 47)
    );
    assert_eq!(
        (facts.head.0.clone(), facts.base.0.clone()),
        (fixture.head.clone(), fixture.base.clone())
    );
    assert_eq!(facts.checks.len(), 4);
    assert_eq!(facts.steers.len(), 9);
    assert_eq!(
        facts
            .steers
            .iter()
            .filter(|s| s.via == SteerVia::Marker)
            .count(),
        3
    );
    assert_eq!(facts.gate_rounds.len(), 1);
    assert!(facts.gate_rounds[0].current && facts.gate_rounds[0].reason.is_none());
    assert_eq!(facts.review_rounds[0].findings.minor, 1);
    let text = fs::read_to_string(fixture.path().join(FACTS)).expect("the facts");
    let Json::Object(entries) = json::read(&text).expect("the facts are JSON") else {
        panic!("the facts are an object");
    };
    let keys: Vec<&str> = entries.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(
        keys,
        [
            "tool",
            "version",
            "pr",
            "issue",
            "head",
            "base",
            "fetched_at",
            "checks",
            "gate_rounds",
            "review_rounds",
            "steers",
            "review_requests",
            "approval"
        ]
    );
}

#[test]
fn the_steers_carry_their_text_and_place_and_the_configs_trust() {
    let fixture = Fixture::new();
    // dave's inline comment 4001 sits on a place; alice's comment 2001 is an outsider's
    fixture.save_pages(&fixture.responses(), |text| {
        let mut page: Value = serde_json::from_str(text).expect("a page");
        for item in page.as_array_mut().into_iter().flatten() {
            let url = item["html_url"].as_str().unwrap_or_default().to_owned();
            if url.ends_with("#discussion_r4001") {
                item["path"] = json!("a.txt");
                item["line"] = Value::Null;
                item["original_line"] = json!(3);
                item["diff_hunk"] = json!("@@ -1 +1 @@");
            }
        }
        page.to_string()
    });
    let roles = fixture.path().join(RESPONSES).join("permissions.json");
    fs::write(&roles, r#"{"alice": "read", "dave": "write"}"#).expect("the roles");
    let run = || {
        let facts = fixture.facts(&fixture.args(&[], &[]));
        assert_eq!(facts.steers.len(), 9);
        move |anchor: &str| {
            let end = format!("#{anchor}");
            let found = facts.steers.iter().find(|steer| steer.url.ends_with(&end));
            found.expect("the steer").clone()
        }
    };
    let steer = run();
    let inline = steer("discussion_r4001");
    assert_eq!(
        (inline.path.as_deref(), inline.line, inline.trusted),
        (Some("a.txt"), Some(3), true)
    );
    assert_eq!(inline.diff_hunk.as_deref(), Some("@@ -1 +1 @@"));
    assert!(inline.body.is_some());
    let review = steer("pullrequestreview-3001");
    assert!(review.state.is_some() && review.body.is_some());
    assert!(steer("issuecomment-1101").trusted, "the keeper's marker");
    assert!(!steer("issuecomment-2001").trusted);

    // a login the base config's intake trust lists is trusted, whatever its case
    let config = fixture.path().join(".mintswarm/config.yaml");
    let text = CONFIG.replace(
        "tracker:\n",
        "tracker:\n  ingest:\n    trusted: { labels: [mintswarm], authors: [Alice] }\n",
    );
    fs::write(&config, text).expect("the config");
    let git = |args: &[&str]| git_in(fixture.path(), fixture.home.path(), args);
    git(&["checkout", "-q", "--detach", &fixture.base]);
    git(&["commit", "-q", "-m", "trust", ".mintswarm/config.yaml"]);
    let base = git(&["rev-parse", "HEAD"]);
    git(&["checkout", "-q", "--detach", &fixture.head]);
    let facts = fixture.facts(&fixture.args(&[("--base", some(base))], &[]));
    let found = facts
        .steers
        .iter()
        .find(|s| s.url.ends_with("#issuecomment-2001"));
    assert!(found.expect("the steer").trusted);
}

#[test]
fn the_approval_variants_exit_0() {
    let fixture = Fixture::new();
    let facts = fixture.facts(&fixture.args(
        &[("--approval-url", None), ("--approval-id", some("9001"))],
        &[],
    ));
    assert_eq!(facts.approval.approval_ref.as_deref(), Some("9001"));
    let facts = fixture.facts(&fixture.args(&[("--approval-url", None)], &[]));
    assert_eq!(facts.approval.approval_ref, None);
    assert_eq!(facts.steers.len(), 10);

    let records = fixture.outside.path();
    fs::write(
        records.join("decision.json"),
        "{\"tool\": \"mintswarm-approval-decision\", \"decision\": \"auto\"}\n",
    )
    .expect("the decision");
    fs::write(
        records.join("floor.json"),
        "{\"tool\": \"mintswarm-plan-floor\", \"verdict\": \"clean\"}\n",
    )
    .expect("the floor");
    fs::write(records.join("assessment.md"), ASSESSMENT).expect("the assessment");
    let path = |name: &str| records.join(name).to_str().expect("UTF-8").to_owned();
    let (decision, floor, assessment) = (
        path("decision.json"),
        path("floor.json"),
        path("assessment.md"),
    );
    let facts = fixture.facts(&fixture.args(
        &[],
        &[
            "--decision",
            &decision,
            "--kickoff-floor",
            &floor,
            "--assessment",
            &assessment,
        ],
    ));
    let approval = facts.approval;
    assert!(approval.decision.is_some() && approval.kickoff_floor.is_some());
    let assessed = approval.assessment.expect("the assessment");
    assert_eq!(
        (assessed.confidence, assessed.band),
        (Some(88), Some(Band::LikelySafe))
    );
}

// --- criterion 2: unusable input -----------------------------------------------------------------

#[test]
fn bad_arguments_exit_2_with_no_facts_file() {
    let fixture = Fixture::new();
    let mut unknown = fixture.args(&[], &[]);
    unknown.extend(["--bogus".into(), "x".into()]);
    fixture.refused(&unknown, "unknown argument '--bogus'");
    fixture.refused(&fixture.args(&[], &["--pr", "52"]), "--pr is given twice");
    fixture.refused(&fixture.args(&[("--base", None)], &[]), "missing --base");
    fixture.refused(
        &fixture.args(&[], &["--decision"]),
        "--decision needs a value",
    );
    let not_utf8 = OsString::from_vec(b"zmij\xff".to_vec());
    fixture.refused(
        &fixture.args(&[("--approver", Some(not_utf8))], &[]),
        "is not UTF-8 text",
    );
    fixture.refused(
        &fixture.args(&[("--base", some("no-such-ref"))], &[]),
        "--base 'no-such-ref' does not resolve to a commit",
    );
    fixture.refused(
        &fixture.args(&[("--base", some("--all"))], &[]),
        "--base must not start with '-'",
    );
}

#[test]
fn another_command_or_none_exits_2_with_no_facts_file() {
    let fixture = Fixture::new();
    fixture.refused(&["bogus".into()], "landing-facts: usage: ");
    fixture.refused(&[], "landing-facts: usage: ");
}

#[test]
fn fetch_without_arguments_keeps_the_facts_file() {
    let fixture = Fixture::new();
    Fixture::stale(fixture.path());
    let ran = fixture.run(&["fetch".into()]);
    assert_eq!(ran.code, Some(2), "{ran:?}");
    assert!(
        ran.stderr.starts_with("landing-facts: ") && ran.stderr.lines().count() == 1,
        "{ran:?}"
    );
    assert_eq!(
        fs::read_to_string(fixture.path().join(FACTS)).expect("the facts file is kept"),
        "{\"stale\": true}\n"
    );
}

/// The request path of each saved landing page, for PR 52, issue 47 and `head`, in the order
/// fetch asks for them; `None` for `request.json`, which fetch writes itself.
fn page_path(name: &str, head: &str) -> Option<String> {
    let repo = "/repos/acme/widgets";
    let (path, page) = match name
        .rsplit_once('.')
        .map(|(stem, _)| stem)?
        .rsplit_once('.')
    {
        Some(("pull", "1")) => return Some(format!("{repo}/pulls/52")),
        Some(("check-runs", page)) => (format!("commits/{head}/check-runs?filter=latest&"), page),
        Some(("status", page)) => (format!("commits/{head}/status?"), page),
        Some(("pr-comments", page)) => ("issues/52/comments?".to_owned(), page),
        Some(("reviews", page)) => ("pulls/52/reviews?".to_owned(), page),
        Some(("review-comments", page)) => ("pulls/52/comments?".to_owned(), page),
        Some(("issue-comments", page)) => ("issues/47/comments?".to_owned(), page),
        _ => return None,
    };
    Some(format!("{repo}/{path}per_page=100&page={page}"))
}

/// The facts `assemble` writes from the pages in `responses`.
#[track_caller]
fn assembled(fixture: &Fixture, responses: &str) -> FactsRecord {
    fixture.facts(&fixture.args(&[("--responses", some(responses))], &[]))
}

/// The people who wrote an item of the saved landing pages, in the order fetch asks for their
/// permission, with the role GitHub answers.
const PEOPLE: [(&str, &str); 7] = [
    ("alice", "maintain"),
    ("bob", "read"),
    ("carol", "triage"),
    ("dave", "read"),
    ("erin", "none"),
    ("frank", "read"),
    ("zmij", "read"),
];

#[tokio::test(flavor = "multi_thread")]
async fn fetched_pages_assemble_like_the_fixture_pages() {
    let fixture = Fixture::new();
    let responder = Responder::start().await;
    let mut served = Vec::new();
    for (name, text) in LANDING_PAGES {
        if let Some(path) = page_path(name, &fixture.head) {
            responder.reply(200, text.replace(LANDING_PLACEHOLDER_HEAD, &fixture.head));
            served.push(path);
        }
    }
    assert_eq!(served.len(), LANDING_PAGES.len() - 1);
    for (_, role) in PEOPLE {
        responder.reply(
            200,
            json!({"role_name": role, "permission": "none"}).to_string(),
        );
    }
    let fetched = ".mintswarm/job/landing/fetched";
    let argv: Vec<OsString> = [
        "fetch",
        "--repo",
        "acme/widgets",
        "--pr",
        "52",
        "--issue",
        "47",
        "--head",
        fixture.head.as_str(),
        "--out",
        fetched,
    ]
    .iter()
    .map(OsString::from)
    .collect();
    let (cwd, base) = (fixture.path().to_owned(), responder.base.clone());
    let code = tokio::task::spawn_blocking(move || {
        let env = |name: &str| (name == "MSW_TOKEN").then(|| OsString::from("ghs_par1tyT0ken"));
        let (mut out, mut err) = (Vec::new(), Vec::new());
        let outcome = landing_facts::run(&argv, &cwd, &env, &base, &mut out, &mut err);
        (
            exit::code(&outcome),
            String::from_utf8_lossy(&err).into_owned(),
        )
    })
    .await
    .expect("the fetch runs");
    assert_eq!(code.0, 0, "{}", code.1);
    for (login, _) in PEOPLE {
        served.push(format!(
            "/repos/acme/widgets/collaborators/{login}/permission"
        ));
    }
    let requested: Vec<String> = responder
        .requests()
        .iter()
        .map(|request| request.path.clone())
        .collect();
    assert_eq!(requested, served);
    let mut from_fetch = assembled(&fixture, fetched);
    let from_fixture = assembled(&fixture, RESPONSES);
    let time = &from_fetch.fetched_at;
    let shape = time.len() == 20
        && time.bytes().enumerate().all(|(i, byte)| match i {
            4 | 7 => byte == b'-',
            10 => byte == b'T',
            13 | 16 => byte == b':',
            19 => byte == b'Z',
            _ => byte.is_ascii_digit(),
        });
    assert!(shape, "{time}");
    from_fetch.fetched_at.clone_from(&from_fixture.fetched_at);
    for steer in &mut from_fetch.steers {
        if steer.via == SteerVia::Account {
            assert_eq!(steer.trusted, steer.author == "alice", "{}", steer.url);
            steer.trusted = false;
        }
    }
    assert_eq!(from_fetch, from_fixture);
}

#[test]
fn malformed_pages_exit_2_with_no_facts_file() {
    let fixture = Fixture::new();
    let cases: [(&str, &str, Option<&str>, &str); 5] = [
        ("not JSON", "reviews.1.json", Some("{"), "is not JSON"),
        (
            "wrong shape",
            "status.1.json",
            Some("[]"),
            "is not of the expected shape",
        ),
        ("missing", "pull.1.json", None, "pull.1.json is missing"),
        (
            "a gap",
            "issue-comments.2.json",
            None,
            "the pages of issue-comments are not numbered 1 to k",
        ),
        (
            "truncated",
            "issue-comments.2.json",
            None,
            "the listing is truncated",
        ),
    ];
    for (what, name, content, fragment) in cases {
        let dir = fixture.outside.path().join(format!("responses-{what}"));
        fixture.save_pages(&dir, str::to_owned);
        match content {
            Some(content) => fs::write(dir.join(name), content).expect("the page"),
            None if what == "a gap" => {
                fs::rename(dir.join(name), dir.join("issue-comments.3.json")).expect("the move");
            }
            None => fs::remove_file(dir.join(name)).expect("the removal"),
        }
        let args = fixture.args(&[("--responses", some(dir))], &[]);
        fixture.refused(&args, fragment);
    }
}

#[test]
fn rounds_in_the_wrong_place_exit_2_with_no_facts_file() {
    let fixture = Fixture::new();
    fixture.refused(
        &fixture.args(&[("--rounds", some("rounds"))], &[]),
        "--rounds must be an absolute path",
    );
    let link = fixture.outside.path().join("rounds-link");
    symlink(fixture.rounds(), &link).expect("the link");
    fixture.refused(
        &fixture.args(&[("--rounds", some(&link))], &[]),
        "is a symbolic link",
    );
    let inside = fixture.path().join(".mintswarm/job/rounds");
    copy_dir(&fixture.rounds(), &inside);
    fixture.refused(
        &fixture.args(&[("--rounds", some(&inside))], &[]),
        "is inside the working directory",
    );
    if case_insensitive(fixture.outside.path()) {
        let name = fixture
            .path()
            .file_name()
            .expect("a name")
            .to_string_lossy();
        let variant = fixture
            .path()
            .with_file_name(name.to_uppercase())
            .join(".mintswarm/job/rounds");
        fixture.refused(
            &fixture.args(&[("--rounds", some(variant))], &[]),
            "kept rounds live in runner state",
        );
    }
    let file = fixture.outside.path().join("not-a-dir");
    fs::write(&file, "").expect("a file");
    fixture.refused(
        &fixture.args(&[("--rounds", some(&file))], &[]),
        "is not a directory of kept rounds",
    );
}

#[test]
fn rounds_inside_the_main_checkout_from_a_nested_worktree_exit_2() {
    let fixture = Fixture::new();
    let nested = fixture.path().join("nested");
    git_in(
        fixture.path(),
        fixture.home.path(),
        &["worktree", "add", "-q", "--detach", "nested"],
    );
    let in_main = fixture.path().join("state/rounds");
    copy_dir(&fixture.rounds(), &in_main);
    let responses = some(fixture.responses());
    let args = fixture.args(
        &[
            ("--responses", responses.clone()),
            ("--rounds", some(&in_main)),
        ],
        &[],
    );
    fixture.refused_in(&nested, &args, &fixture.keeper_path(), "the main checkout");
    // rounds in runner state are read from the nested worktree
    let args = fixture.args(&[("--responses", responses)], &[]);
    Fixture::stale(&nested);
    let ran = fixture.run_with(&nested, &args, &fixture.keeper_path(), None);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(nested.join(FACTS).exists());
}

#[test]
fn unusable_keeper_configs_exit_2_with_no_facts_file() {
    let fixture = Fixture::new();
    let args = fixture.args(&[], &[]);
    let missing = fixture.outside.path().join("no-keeper-app.json");
    fixture.refused_in(
        fixture.path(),
        &args,
        &missing,
        "cannot read the keeper's config",
    );
    let slugless = fixture.outside.path().join("slugless.json");
    fs::write(
        &slugless,
        "{\"app_id\": 8, \"client_id\": \"Iv23keeper\", \"keychain_service\": \"acme-keeper\"}",
    )
    .expect("the config");
    fixture.refused_in(
        fixture.path(),
        &args,
        &slugless,
        "cannot read the keeper's config",
    );
    fixture.keeper_config("acme keeper");
    fixture.refused(&args, "has no usable slug ('acme keeper'");
}

#[test]
fn the_keeper_config_is_read_only_when_a_marked_bot_item_is_met() {
    let fixture = Fixture::new();
    let dir = fixture.outside.path().join("responses-plain");
    fixture.save_pages(&dir, |text| text.replace(MARKER, "a steer"));
    let missing = fixture.outside.path().join("no-keeper-app.json");
    let args = fixture.args(&[("--responses", some(dir))], &[]);
    Fixture::stale(fixture.path());
    let ran = fixture.run_with(fixture.path(), &args, &missing, None);
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(fixture.path().join(FACTS).exists());
}

// --- the keeper's checks -------------------------------------------------------------------------

#[test]
fn keeper_runs_are_filtered_end_to_end() {
    let fixture = Fixture::new();
    let path = fixture.responses().join("check-runs.1.json");
    let mut runs: Value =
        serde_json::from_slice(&fs::read(&path).expect("the saved runs")).expect("JSON");
    let list = runs["check_runs"].as_array_mut().expect("a list");
    for (id, name, conclusion, app_id, slug) in [
        (20, "mintswarm/landing", "action_required", 8, KEEPER_APP),
        (21, "mintswarm/review", "failure", 8, KEEPER_APP),
        (22, "mintswarm/cla", "action_required", 8, KEEPER_APP),
        (23, "mintswarm/landing", "action_required", 1, "ci"),
    ] {
        list.push(json!({
            "id": id, "name": name, "status": "completed", "conclusion": conclusion,
            "app": {"id": app_id, "slug": slug},
        }));
    }
    runs["total_count"] = json!(list.len());
    fs::write(&path, runs.to_string()).expect("the saved runs");
    let facts = fixture.facts(&fixture.args(&[], &[]));
    let named = |name: &str, app: &str| {
        facts
            .checks
            .iter()
            .any(|check| check.name == name && check.app.as_deref() == Some(app))
    };
    assert!(named("mintswarm/cla", KEEPER_APP), "{:?}", facts.checks);
    assert!(named("mintswarm/landing", "ci"), "{:?}", facts.checks);
    assert!(
        !named("mintswarm/landing", KEEPER_APP),
        "{:?}",
        facts.checks
    );
    assert!(!named("mintswarm/review", KEEPER_APP), "{:?}", facts.checks);
    assert_eq!(facts.checks.len(), 6);
}

/// The setup file is read at the base: a working copy the runner refuses does not matter.
#[test]
fn the_setup_file_is_read_at_the_base_not_from_the_worktree() {
    let fixture = Fixture::new();
    fs::write(
        fixture.path().join(mintswarm_config::SETUP_FILE),
        format!("{}unknown_key: 1\n", setup()),
    )
    .expect("the worktree's setup file");
    fixture.facts(&fixture.args(&[], &[]));
}

#[test]
fn a_config_that_does_not_load_at_the_base_exits_2_with_no_facts_file() {
    #[track_caller]
    fn refused(fixture: &Fixture, args: &[OsString], fragment: &str) {
        Fixture::stale(fixture.path());
        let ran = fixture.run(args);
        assert_eq!(ran.code, Some(2), "{ran:?}");
        assert!(
            ran.stderr.starts_with("landing-facts: ") && ran.stderr.lines().count() == 1,
            "{ran:?}"
        );
        assert!(ran.stderr.contains(fragment), "{fragment}: {ran:?}");
        assert!(!fixture.path().join(FACTS).exists(), "a facts file is left");
    }

    // no setup file at the base, though the worktree holds one
    let fixture = Fixture::new();
    let git = |args: &[&str]| git_in(fixture.path(), fixture.home.path(), args);
    git(&["rm", "-q", "--cached", mintswarm_config::SETUP_FILE]);
    git(&["commit", "-q", "-m", "no setup file"]);
    let bare = git(&["rev-parse", "HEAD"]);
    assert!(fixture.path().join(mintswarm_config::SETUP_FILE).is_file());
    refused(
        &fixture,
        &fixture.args(&[("--base", some(bare.as_str()))], &[]),
        mintswarm_config::SETUP_FILE,
    );

    // no config at the base: a base commit that holds the setup file alone
    let fixture = Fixture::new();
    let git = |args: &[&str]| git_in(fixture.path(), fixture.home.path(), args);
    git(&[
        "rm",
        "-q",
        "--cached",
        ".mintswarm/config.yaml",
        ".gitignore",
        "a.txt",
    ]);
    git(&["commit", "-q", "-m", "no config"]);
    let bare = git(&["rev-parse", "HEAD"]);
    refused(
        &fixture,
        &fixture.args(&[("--base", some(bare.as_str()))], &[]),
        "no .mintswarm/config.yaml at the base",
    );
}

// --- criteria 5 and 6: git only, and no dogfood scripts -----------------------------------------

#[test]
fn only_git_runs() {
    let fixture = Fixture::new();
    let markers = TempDir::new().expect("a marker place");
    let marker = markers.path().join("ran");
    let stubs = TempDir::new().expect("a stub place");
    for name in ["python3", "yq", "gh", "bash"] {
        let stub = stubs.path().join(name);
        fs::write(
            &stub,
            format!("#!/bin/sh\necho {name} >> '{}'\nexit 1\n", marker.display()),
        )
        .expect("the stub");
        fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("the mode");
    }
    let mut path = stubs.path().as_os_str().to_owned();
    if let Some(rest) = std::env::var_os("PATH") {
        path.push(":");
        path.push(rest);
    }
    let assessment = fixture.outside.path().join("assessment.md");
    fs::write(&assessment, ASSESSMENT).expect("the assessment");
    let args = fixture.args(&[], &["--assessment", assessment.to_str().expect("UTF-8")]);
    let ran = fixture.run_with(fixture.path(), &args, &fixture.keeper_path(), Some(&path));
    assert_eq!(ran.code, Some(0), "{ran:?}");
    assert!(
        !marker.exists(),
        "a stub ran: {:?}",
        fs::read_to_string(&marker)
    );
    let text = fs::read_to_string(fixture.path().join(FACTS)).expect("the facts");
    let facts: FactsRecord = serde_json::from_str(&text).expect("a FactsRecord");
    assert!(facts.steers.iter().any(|s| s.via == SteerVia::Marker));
    assert_eq!(facts.review_rounds.len(), 1);
}

#[test]
fn it_works_without_the_dogfood_scripts() {
    let fixture = Fixture::new();
    let dogfood: Vec<_> = fs::read_dir(fixture.path().join(".mintswarm/dogfood"))
        .expect("the dogfood directory")
        .map(|entry| entry.expect("an entry").file_name())
        .collect();
    let setup_name = Path::new(mintswarm_config::SETUP_FILE)
        .file_name()
        .expect("a file name");
    assert_eq!(dogfood, [setup_name]);
    let assessment = fixture.outside.path().join("assessment.md");
    fs::write(&assessment, ASSESSMENT).expect("the assessment");
    let facts =
        fixture.facts(&fixture.args(&[], &["--assessment", assessment.to_str().expect("UTF-8")]));
    let assessed = facts.approval.assessment.expect("the assessment");
    assert_eq!(
        (assessed.confidence, assessed.band),
        (Some(88), Some(Band::LikelySafe))
    );
}

// --- helpers -------------------------------------------------------------------------------------

/// Copies the directory tree `from` to `to`.
fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("the copy");
    for entry in fs::read_dir(from).expect("the source") {
        let entry = entry.expect("an entry");
        let target = to.join(entry.file_name());
        if entry.file_type().expect("a type").is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("a copied file");
        }
    }
}

/// Whether the temporary file system ignores case.
fn case_insensitive(dir: &Path) -> bool {
    fs::write(dir.join("CaseProbe"), "").expect("the probe");
    dir.join("caseprobe").exists()
}
