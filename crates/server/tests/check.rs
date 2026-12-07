//! Runs `mintswarm-server check` on fixtures written into a temporary directory: each of the
//! seven checks passing, each broken in turn, `--write`, and the inputs it cannot use.

use std::fmt::Write as _;
use std::path::PathBuf;
use std::process::{Command, Output};

use mintswarm_config::test_fixtures::REPO_CONFIG;
use mintswarm_proto::schema::{data_schemas, frontmatter_schemas, stage_result_schema};
use mintswarm_server::check::{
    ACTION_KIND_HEADER, CODEC_LINK, CONTRACT_NAMES, JOURNAL_HEADING, SECTION_12, auth_methods,
};
use mintswarm_server::webhooks::KEEPER_SUBSCRIBED;
use serde_json::json;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-server");

/// The exit code of a run with findings.
const FINDINGS: i32 = 1;
/// The exit code of a run whose input is unusable, and of clap's usage errors.
const UNUSABLE: i32 = 2;

/// The golden journal line of the `pr_merged` example.
const PR_MERGED: &str = r#"{"resourceLogs":[{"resource":{"attributes":[{"key":"service.name","value":{"stringValue":"mintswarm-session"}},{"key":"service.version","value":{"stringValue":"0.1.0"}},{"key":"service.instance.id","value":{"stringValue":"00000000-0000-4000-8000-000000000001"}},{"key":"host.name","value":{"stringValue":"host.example"}}]},"scopeLogs":[{"logRecords":[{"attributes":[{"key":"mintswarm.item.tracker","value":{"stringValue":"github.com"}},{"key":"mintswarm.item.repository","value":{"stringValue":"mintswarm/mintswarm"}},{"key":"mintswarm.item.number","value":{"intValue":"412"}},{"key":"mintswarm.item.kind","value":{"stringValue":"implementation"}},{"key":"mintswarm.item.components","value":{"arrayValue":{"values":[{"stringValue":"domain"},{"stringValue":"api"}]}}},{"key":"mintswarm.fact.id","value":{"stringValue":"db63123d3cce46e88f34b2ad5b9da373"}},{"key":"mintswarm.provenance","value":{"stringValue":"live"}},{"key":"mintswarm.provenance.source","value":{"stringValue":"session"}},{"key":"mintswarm.pr.number","value":{"intValue":"531"}},{"key":"mintswarm.pr.authored_by","value":{"stringValue":"factory"}}],"eventName":"mintswarm.pr.merged","spanId":"37918123b9c931f3","timeUnixNano":"1764151200000000000","traceId":"fb343d9dee5c0c0dde897ba9e839efff"}],"schemaUrl":"https://opentelemetry.io/schemas/1.40.0","scope":{"name":"mintswarm.facts","version":"1"}}]}]}"#;

/// The seven inputs, each passing unless a test replaces it.
struct Fixtures {
    dir: TempDir,
}

impl Fixtures {
    fn new() -> Self {
        let fixtures = Self {
            dir: TempDir::new().expect("a temporary directory"),
        };
        fixtures.put("config.yaml", REPO_CONFIG);
        fixtures.put("keeper.json", manifest(&KEEPER_SUBSCRIBED));
        fixtures.put("authentication.md", authentication(&SECTION_12));
        fixtures.put("metrics.md", metrics(PR_MERGED));
        fixtures.put(
            "schema.json",
            stage_result_schema().expect("the schema generates"),
        );
        std::fs::create_dir(fixtures.path("frontmatter")).expect("the directory is created");
        for schema in frontmatter_schemas().expect("the frontmatter schemas generate") {
            fixtures.put(&format!("frontmatter/{}", schema.file_name), schema.text);
        }
        std::fs::create_dir(fixtures.path("data")).expect("the directory is created");
        for schema in data_schemas().expect("the data schemas generate") {
            fixtures.put(&format!("data/{}", schema.file_name), schema.text);
        }
        fixtures
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn put(&self, name: &str, content: impl AsRef<[u8]>) {
        std::fs::write(self.path(name), content).expect("the fixture writes");
    }

    /// Runs the check with all seven flags.
    fn run_all(&self) -> Output {
        let args = [
            ("--config", "config.yaml"),
            ("--keeper-manifest", "keeper.json"),
            ("--authentication", "authentication.md"),
            ("--metrics", "metrics.md"),
            ("--stage-result-schema", "schema.json"),
            ("--frontmatter-schemas", "frontmatter"),
            ("--data-schemas", "data"),
        ];
        let mut command = Command::new(BIN);
        command.arg("check");
        for (flag, name) in args {
            command.arg(flag).arg(self.path(name));
        }
        command.output().expect("mintswarm-server check runs")
    }
}

fn check(args: &[&std::ffi::OsStr]) -> Output {
    Command::new(BIN)
        .arg("check")
        .args(args)
        .output()
        .expect("mintswarm-server check runs")
}

fn manifest(events: &[&str]) -> String {
    json!({ "name": "keeper", "default_events": events }).to_string()
}

/// An authentication doc with the `ActionKind` table of `rows`, naming every required name.
fn authentication(rows: &[(&str, &str)]) -> String {
    let mut doc = format!("# Authentication\n\n{ACTION_KIND_HEADER} Action (§12) | Note |\n");
    doc.push_str("| --- | --- | --- |\n");
    for (value, label) in rows {
        writeln!(doc, "| `{value}` | {label} | |").expect("writes to a string");
    }
    doc.push('\n');
    let methods = auth_methods().expect("the descriptors decode");
    let names = methods
        .iter()
        .map(String::as_str)
        .chain(CONTRACT_NAMES.iter().copied());
    for name in names {
        writeln!(doc, "- `{name}`").expect("writes to a string");
    }
    doc
}

/// A metrics doc whose journal line section shows `line`.
fn metrics(line: &str) -> String {
    format!(
        "# Metrics\n\n{JOURNAL_HEADING}\n\nOne fact is one line, defined by [`otlp.rs`{CODEC_LINK}.\n\n\
         ```text\n{line}\n```\n\n## Provenance\n\nMore.\n"
    )
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8")
}

/// Asserts the run exited 1 with a finding of `flag` on stdout.
fn assert_finding(output: &Output, flag: &str) {
    let stdout = stdout(output);
    assert_eq!(output.status.code(), Some(FINDINGS), "stdout: {stdout}");
    assert!(
        stdout
            .lines()
            .any(|line| line.starts_with(&format!("{flag}: "))),
        "no {flag} finding in: {stdout}"
    );
}

#[test]
fn passing_files_exit_0_with_no_output() {
    let fixtures = Fixtures::new();
    let output = fixtures.run_all();
    assert_eq!(
        output.status.code(),
        Some(0),
        "stdout: {}, stderr: {}",
        stdout(&output),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stdout.is_empty());
}

#[test]
fn a_config_without_escalated_is_a_finding() {
    let fixtures = Fixtures::new();
    let config: String = REPO_CONFIG
        .lines()
        .filter(|line| !line.contains("{ name: escalated"))
        .map(|line| format!("{line}\n"))
        .collect();
    assert_ne!(config, REPO_CONFIG, "the snapshot lists escalated");
    fixtures.put("config.yaml", config);
    assert_finding(&fixtures.run_all(), "config");
}

#[test]
fn a_manifest_missing_an_event_is_a_finding() {
    let fixtures = Fixtures::new();
    fixtures.put("keeper.json", manifest(&KEEPER_SUBSCRIBED[1..]));
    assert_finding(&fixtures.run_all(), "keeper-manifest");
}

#[test]
fn a_doc_missing_an_action_kind_row_is_a_finding() {
    let fixtures = Fixtures::new();
    fixtures.put("authentication.md", authentication(&SECTION_12[1..]));
    assert_finding(&fixtures.run_all(), "authentication");
}

#[test]
fn a_changed_journal_line_is_a_finding() {
    let fixtures = Fixtures::new();
    let line = PR_MERGED.replace(
        "db63123d3cce46e88f34b2ad5b9da373",
        "db63123d3cce46e88f34b2ad5b9da374",
    );
    assert_ne!(line, PR_MERGED);
    fixtures.put("metrics.md", metrics(&line));
    assert_finding(&fixtures.run_all(), "metrics");
}

#[test]
fn a_changed_schema_byte_is_a_finding() {
    let fixtures = Fixtures::new();
    let mut schema = stage_result_schema()
        .expect("the schema generates")
        .into_bytes();
    let at = schema.len() / 2;
    schema[at] = schema[at].wrapping_add(1);
    fixtures.put("schema.json", schema);
    assert_finding(&fixtures.run_all(), "stage-result-schema");
}

#[test]
fn a_schema_that_is_not_utf8_is_a_finding() {
    let fixtures = Fixtures::new();
    fixtures.put("schema.json", [0xff, 0xfe, b'{', b'}']);
    assert_finding(&fixtures.run_all(), "stage-result-schema");
}

#[test]
fn write_creates_the_schema_which_then_passes() {
    let dir = TempDir::new().expect("a temporary directory");
    let path = dir.path().join("a/b/schema.json");
    let output = check(&[
        "--stage-result-schema".as_ref(),
        path.as_os_str(),
        "--write".as_ref(),
    ]);
    assert_eq!(output.status.code(), Some(0));
    let written = std::fs::read_to_string(&path).expect("the schema is written");
    assert_eq!(
        written,
        stage_result_schema().expect("the schema generates")
    );
    let output = check(&["--stage-result-schema".as_ref(), path.as_os_str()]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stdout.is_empty());
}

/// The file names of the generated frontmatter schemas, sorted.
fn frontmatter_names() -> Vec<String> {
    let mut names: Vec<String> = frontmatter_schemas()
        .expect("the frontmatter schemas generate")
        .into_iter()
        .map(|schema| schema.file_name)
        .collect();
    names.sort();
    names
}

/// The file names in `dir`, sorted.
fn listed(dir: &std::path::Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(dir)
        .expect("the directory reads")
        .map(|entry| {
            entry
                .expect("a directory entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

#[test]
fn a_changed_frontmatter_schema_byte_is_a_finding() {
    let fixtures = Fixtures::new();
    let name = format!("frontmatter/{}", frontmatter_names()[0]);
    let mut schema = std::fs::read(fixtures.path(&name)).expect("the schema reads");
    let at = schema.len() / 2;
    schema[at] = schema[at].wrapping_add(1);
    fixtures.put(&name, schema);
    assert_finding(&fixtures.run_all(), "frontmatter-schemas");
}

#[test]
fn a_missing_frontmatter_schema_is_a_finding() {
    let fixtures = Fixtures::new();
    let name = format!("frontmatter/{}", frontmatter_names()[0]);
    std::fs::remove_file(fixtures.path(&name)).expect("the schema is removed");
    assert_finding(&fixtures.run_all(), "frontmatter-schemas");
}

#[test]
fn a_stray_frontmatter_schema_is_a_finding() {
    let fixtures = Fixtures::new();
    fixtures.put("frontmatter/decision.schema.json", "{}\n");
    assert_finding(&fixtures.run_all(), "frontmatter-schemas");
}

#[test]
fn write_creates_the_frontmatter_schemas_which_then_pass() {
    let dir = TempDir::new().expect("a temporary directory");
    let schemas = dir.path().join("a/frontmatter");
    std::fs::create_dir_all(&schemas).expect("the directory is created");
    std::fs::write(schemas.join("stray.schema.json"), "{}\n").expect("the stray file writes");
    std::fs::write(schemas.join("notes.txt"), "kept\n").expect("the other file writes");
    let output = check(&[
        "--frontmatter-schemas".as_ref(),
        schemas.as_os_str(),
        "--write".as_ref(),
    ]);
    assert_eq!(output.status.code(), Some(0));
    let mut expected = frontmatter_names();
    expected.push("notes.txt".to_owned());
    expected.sort();
    assert_eq!(listed(&schemas), expected);
    for schema in frontmatter_schemas().expect("the frontmatter schemas generate") {
        let written =
            std::fs::read_to_string(schemas.join(&schema.file_name)).expect("the schema reads");
        assert_eq!(written, schema.text);
    }
    let output = check(&["--frontmatter-schemas".as_ref(), schemas.as_os_str()]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stdout.is_empty());
}

/// The file names of the generated data-shape schemas, sorted.
fn data_names() -> Vec<String> {
    let mut names: Vec<String> = data_schemas()
        .expect("the data schemas generate")
        .into_iter()
        .map(|schema| schema.file_name)
        .collect();
    names.sort();
    names
}

#[test]
fn a_changed_data_schema_byte_is_a_finding() {
    let fixtures = Fixtures::new();
    let name = format!("data/{}", data_names()[0]);
    let mut schema = std::fs::read(fixtures.path(&name)).expect("the schema reads");
    let at = schema.len() / 2;
    schema[at] = schema[at].wrapping_add(1);
    fixtures.put(&name, schema);
    assert_finding(&fixtures.run_all(), "data-schemas");
}

#[test]
fn a_missing_data_schema_is_a_finding() {
    let fixtures = Fixtures::new();
    let name = format!("data/{}", data_names()[0]);
    std::fs::remove_file(fixtures.path(&name)).expect("the schema is removed");
    assert_finding(&fixtures.run_all(), "data-schemas");
}

#[test]
fn a_stray_data_schema_is_a_finding() {
    let fixtures = Fixtures::new();
    fixtures.put("data/review_placement.schema.json", "{}\n");
    assert_finding(&fixtures.run_all(), "data-schemas");
}

#[test]
fn write_creates_the_data_schemas_which_then_pass() {
    let dir = TempDir::new().expect("a temporary directory");
    let schemas = dir.path().join("a/data");
    std::fs::create_dir_all(&schemas).expect("the directory is created");
    std::fs::write(schemas.join("stray.schema.json"), "{}\n").expect("the stray file writes");
    let output = check(&[
        "--data-schemas".as_ref(),
        schemas.as_os_str(),
        "--write".as_ref(),
    ]);
    assert_eq!(output.status.code(), Some(0));
    assert_eq!(listed(&schemas), data_names());
    for schema in data_schemas().expect("the data schemas generate") {
        let written =
            std::fs::read_to_string(schemas.join(&schema.file_name)).expect("the schema reads");
        assert_eq!(written, schema.text);
    }
    let output = check(&["--data-schemas".as_ref(), schemas.as_os_str()]);
    assert_eq!(output.status.code(), Some(0));
    assert!(output.stdout.is_empty());
}

fn assert_unusable(args: &[&std::ffi::OsStr]) {
    let output = check(args);
    assert_eq!(output.status.code(), Some(UNUSABLE), "{args:?}");
    assert!(output.stdout.is_empty(), "{args:?}");
}

#[test]
fn unusable_runs_exit_2() {
    let fixtures = Fixtures::new();
    let config = fixtures.path("config.yaml");
    let schema = fixtures.path("schema.json");
    assert_unusable(&[]);
    assert_unusable(&["--write".as_ref()]);
    assert_unusable(&[
        "--write".as_ref(),
        "--stage-result-schema".as_ref(),
        schema.as_os_str(),
        "--config".as_ref(),
        config.as_os_str(),
    ]);
    let frontmatter = fixtures.path("frontmatter");
    assert_unusable(&[
        "--write".as_ref(),
        "--frontmatter-schemas".as_ref(),
        frontmatter.as_os_str(),
        "--metrics".as_ref(),
        fixtures.path("metrics.md").as_os_str(),
    ]);
    let missing = fixtures.path("missing.yaml");
    assert_unusable(&["--config".as_ref(), missing.as_os_str()]);
    fixtures.put("config.yaml", [0xff, 0xfe, b'a']);
    assert_unusable(&["--config".as_ref(), config.as_os_str()]);
}
