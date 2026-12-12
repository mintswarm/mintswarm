//! The plan mode, driven through the screen tool's `run` in a temporary directory over a recorded
//! transport that serves crates.io, sparse-index, npm and OSV bodies by URL and logs every call.
//! Each test writes the plan, and any lockfile, itself, with a small typosquat list and a fixed
//! today.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::sync::Mutex;

use mintswarm_domain::records::Verdict;
use mintswarm_domain::time::days_from_civil;
use mintswarm_rules::plan_floor::footprint::Dependency;
use serde_json::{Map, Value, json};

use super::screen_package;
use crate::tool::dependencies::screen::{live_transport, run};
use crate::tool::dependencies::transport::{Method, Refusal, Transport, TransportError};
use crate::tool::dependencies::typosquat::{NamesError, PopularNames};

/// The typosquat list of every test.
const NAMES: &str = r#"{
  "popular": {"crates.io": ["serde", "tokio"], "npm": ["lodash", "react"]},
  "exempt": {"crates.io": [], "npm": []}
}"#;

/// The batch query's URL.
const QUERYBATCH: &str = "https://api.osv.dev/v1/querybatch";

/// The fixed today: 2026-12-01.
fn today() -> u64 {
    days_from_civil(2026, 12, 1).unwrap()
}

/// Whole days from `year-month-day` to the fixed today.
fn age(year: u64, month: u64, day: u64) -> i64 {
    let from = days_from_civil(year, month, day).unwrap();
    i64::try_from(today()).unwrap() - i64::try_from(from).unwrap()
}

fn names() -> PopularNames {
    PopularNames::parse(NAMES).unwrap()
}

// --- the recorded transport ---------------------------------------------------------------

/// A transport that answers a `GET` with the body recorded for its URL, or status 404, and the
/// OSV batch query from the advisory ids recorded for each package name.
#[derive(Default)]
struct Recorded {
    /// The body of each URL.
    bodies: BTreeMap<String, String>,
    /// The advisory ids of each package name.
    advisories: BTreeMap<String, Vec<String>>,
    /// Whether the batch query fails.
    fail_batch: bool,
    calls: Mutex<Vec<(Method, String)>>,
}

/// One sparse-index release: its version, whether it is yanked, and its runtime dependencies.
fn release(vers: &str, yanked: bool, deps: &[&str]) -> Value {
    let deps: Vec<Value> = deps
        .iter()
        .map(|name| json!({ "name": name, "kind": "normal", "optional": false }))
        .collect();
    json!({ "name": "x", "vers": vers, "deps": deps, "yanked": yanked })
}

/// The sparse-index URL of the lower-case ASCII name `name`.
fn index_url(name: &str) -> String {
    let prefix = match name.len() {
        1 | 2 => name.len().to_string(),
        3 => format!("3/{}", &name[..1]),
        _ => format!("{}/{}", &name[..2], &name[2..4]),
    };
    format!("https://index.crates.io/{prefix}/{name}")
}

/// A dependency object naming each of `deps`.
fn dependency_map(deps: &[&str]) -> Map<String, Value> {
    deps.iter()
        .map(|dep| ((*dep).to_owned(), json!("^1.0.0")))
        .collect()
}

impl Recorded {
    /// Records `body` for `url`.
    fn serve(&mut self, url: &str, body: &Value) {
        self.bodies.insert(url.to_owned(), body.to_string());
    }

    /// Records the sparse index of `name` with `releases`.
    fn index(&mut self, name: &str, releases: &[Value]) {
        let lines: Vec<String> = releases.iter().map(Value::to_string).collect();
        self.bodies
            .insert(index_url(name), format!("{}\n\n", lines.join("\n")));
    }

    /// Records a crate that only the walk asks about: one release, 1.0.0, with `deps`.
    fn walked_crate(&mut self, name: &str, deps: &[&str]) {
        self.index(name, &[release("1.0.0", false, deps)]);
    }

    /// Records a declared crate's API, owners and index: versions `(num, created_at, yanked,
    /// publisher)` and the index releases.
    fn declared_crate(
        &mut self,
        name: &str,
        versions: &[(&str, &str, bool, &str)],
        index: &[Value],
    ) {
        let versions: Vec<Value> = versions
            .iter()
            .map(|(num, created, yanked, by)| {
                json!({
                    "num": num,
                    "created_at": created,
                    "yanked": yanked,
                    "crate_size": 4096,
                    "published_by": { "login": by },
                })
            })
            .collect();
        let api = format!("https://crates.io/api/v1/crates/{name}");
        self.serve(
            &api,
            &json!({
                "crate": {
                    "created_at": "2020-01-01T00:00:00Z",
                    "downloads": 123_456,
                    "repository": "https://github.com/example/demo",
                },
                "versions": versions,
            }),
        );
        self.serve(
            &format!("{api}/owners"),
            &json!({ "users": [{ "login": "zed" }, { "login": "bob" }, { "login": "alice" }] }),
        );
        self.index(name, index);
    }

    /// Records a declared crate with one clean release, 1.0.0, and no dependencies.
    fn clean_crate(&mut self, name: &str) {
        self.declared_crate(
            name,
            &[("1.0.0", "2020-01-01T00:00:00Z", false, "bob")],
            &[release("1.0.0", false, &[])],
        );
    }

    /// Records the packument of `name`, given whole as text so that its key order is kept.
    fn packument(&mut self, name: &str, text: &str) {
        let url = format!("https://registry.npmjs.org/{}", name.replace('/', "%2f"));
        self.bodies.insert(url, text.to_owned());
    }

    /// Records a packument of `name` whose one version, 1.0.0, has `deps`.
    fn simple_packument(&mut self, name: &str, deps: &[&str]) {
        let packument = json!({
            "dist-tags": { "latest": "1.0.0" },
            "versions": { "1.0.0": { "dependencies": dependency_map(deps) } },
            "time": { "1.0.0": "2026-01-01T00:00:00.000Z" },
        });
        self.packument(name, &packument.to_string());
    }

    /// Records the `latest` document of `name` with `deps`.
    fn latest(&mut self, name: &str, deps: &[&str]) {
        let url = format!(
            "https://registry.npmjs.org/{}/latest",
            name.replace('/', "%2f")
        );
        self.serve(&url, &json!({ "dependencies": dependency_map(deps) }));
    }

    fn calls(&self) -> Vec<(Method, String)> {
        self.calls.lock().unwrap().clone()
    }

    /// The URLs asked, in order.
    fn urls(&self) -> Vec<String> {
        self.calls().into_iter().map(|(_, url)| url).collect()
    }

    /// The URLs asked under `prefix`, in order.
    fn under(&self, prefix: &str) -> Vec<String> {
        self.urls()
            .into_iter()
            .filter(|url| url.starts_with(prefix))
            .collect()
    }

    /// The npm `latest` documents asked, in order.
    fn latest_asked(&self) -> Vec<String> {
        self.urls()
            .into_iter()
            .filter(|url| url.ends_with("/latest"))
            .collect()
    }
}

impl Transport for Recorded {
    fn request(
        &self,
        method: Method,
        url: &str,
        _cap: usize,
        body: Option<&[u8]>,
    ) -> Result<Vec<u8>, TransportError> {
        self.calls.lock().unwrap().push((method, url.to_owned()));
        if method == Method::Post {
            assert_eq!(url, QUERYBATCH);
            if self.fail_batch {
                return Err(TransportError::Status(503));
            }
            let query: Value = serde_json::from_slice(body.unwrap()).unwrap();
            let results: Vec<Value> = query["queries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|query| {
                    let name = query["package"]["name"].as_str().unwrap();
                    let vulns: Vec<Value> = self
                        .advisories
                        .get(name)
                        .into_iter()
                        .flatten()
                        .map(|id| json!({ "id": id }))
                        .collect();
                    json!({ "vulns": vulns })
                })
                .collect();
            return Ok(json!({ "results": results }).to_string().into_bytes());
        }
        if let Some(id) = url.strip_prefix("https://api.osv.dev/v1/vulns/") {
            let entry = json!({ "id": id, "summary": format!("summary of {id}"), "aliases": [] });
            return Ok(entry.to_string().into_bytes());
        }
        match self.bodies.get(url) {
            Some(body) => Ok(body.clone().into_bytes()),
            None => Err(TransportError::Status(404)),
        }
    }
}

// --- the workspace ------------------------------------------------------------------------

/// A plan whose footprint declares `deps`, each `(name, manifest)`.
fn plan_text(deps: &[(&str, &str)]) -> String {
    let mut files: Vec<String> = vec!["\"src/lib.rs\"".to_owned()];
    for (_, manifest) in deps {
        let quoted = format!("\"{manifest}\"");
        if !files.contains(&quoted) {
            files.push(quoted);
        }
    }
    let deps: Vec<String> = deps
        .iter()
        .map(|(name, manifest)| format!("{{ name: \"{name}\", manifest: \"{manifest}\" }}"))
        .collect();
    format!(
        "---\nstatus: complete\nartefact: plan\nreason: \"\"\n\
         footprint: {{ files: [{}], new_files: [], estimated_lines: 10, production_lines: 10, \
         new_dependencies: [{}], external_steps: [], gate_changes: [], \
         overridden_assumptions: [] }}\n\
         size: {{ value: \"S\", reasons: [One reason.] }}\n\
         glossary: {{ terms: [], remove: [] }}\n---\n\
         # Plan: a change\n\n## Steps\n1. Change it.\n\n## Verification\nIt works.\n",
        files.join(", "),
        deps.join(", ")
    )
}

/// A temporary checkout holding `plan.md` declaring `deps`, and `files`, each `(path, text)`.
fn workspace(deps: &[(&str, &str)], files: &[(&str, &str)]) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    fs::write(root.path().join("plan.md"), plan_text(deps)).unwrap();
    for (path, text) in files {
        let path = root.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    root
}

/// What a run printed and how it ended.
struct Ran {
    ok: bool,
    stdout: String,
    stderr: String,
}

/// Runs the tool with `args` in `cwd` through `transport`, with `names` as the list.
fn run_named(
    args: &[&str],
    cwd: &Path,
    transport: &dyn Transport,
    names: Result<&PopularNames, NamesError>,
) -> Ran {
    let argv: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let outcome = run(
        &argv,
        cwd,
        &mut stdout,
        &mut stderr,
        transport,
        names,
        today(),
    );
    Ran {
        ok: outcome.is_ok(),
        stdout: String::from_utf8(stdout).unwrap(),
        stderr: String::from_utf8(stderr).unwrap(),
    }
}

/// The arguments of a plan run in a workspace.
const ARGS: [&str; 7] = [
    "plan",
    "--plan",
    "plan.md",
    "--root",
    ".",
    "--out",
    "screen.json",
];

/// Screens the plan in `root` through `transport`, which must exit 0: the record and the output.
fn screen_ok(root: &Path, transport: &dyn Transport) -> (Value, String) {
    let ran = run_named(&ARGS, root, transport, Ok(&names()));
    assert!(ran.ok, "{}", ran.stderr);
    let text = fs::read_to_string(root.join("screen.json")).unwrap();
    (serde_json::from_str(&text).unwrap(), ran.stdout)
}

/// The only package of the record screened from `root` through `transport`.
fn only_package(root: &Path, transport: &dyn Transport) -> Value {
    let (record, _) = screen_ok(root, transport);
    let packages = record["packages"].as_array().unwrap();
    assert_eq!(packages.len(), 1, "{record}");
    packages[0].clone()
}

/// The `dependencies` of the only package screened from `root` through `registry`.
fn dependencies(root: &Path, registry: &Recorded) -> Value {
    only_package(root, registry)["dependencies"].clone()
}

// --- criterion 1: the record --------------------------------------------------------------

#[test]
fn a_crate_is_screened_into_the_version_1_record() {
    let root = workspace(&[("demo", "Cargo.toml")], &[]);
    let mut registry = Recorded::default();
    let mut chosen = release("1.2.0", false, &[]);
    chosen["deps"] = json!([
        { "name": "serde", "kind": "normal", "optional": false },
        { "name": "rand", "kind": "dev", "optional": false },
        { "name": "log", "kind": "normal", "optional": true },
        { "name": "json", "package": "serde_json", "kind": "normal", "optional": false },
        { "name": "serde", "kind": "build", "optional": false },
    ]);
    registry.declared_crate(
        "demo",
        &[
            ("1.3.0-beta.1", "2026-11-20T00:00:00Z", false, "bob"),
            ("1.2.0", "2026-10-01T00:00:00Z", false, "bob"),
            ("1.1.0", "2025-06-01T00:00:00Z", false, "alice"),
            ("1.0.0", "2020-01-01T00:00:00Z", false, "bob"),
        ],
        &[
            release("1.0.0", false, &[]),
            release("1.1.0", false, &[]),
            chosen,
            release("1.3.0-beta.1", false, &[]),
        ],
    );
    registry.walked_crate("serde", &[]);
    registry.walked_crate("serde_json", &["serde"]);
    let (record, stdout) = screen_ok(root.path(), &registry);
    assert_eq!(
        stdout,
        "1 screened, 0 unscreened, 0 with disqualifiers: screen.json\n"
    );
    let expected = json!({
        "tool": "dependency-screen",
        "version": 1,
        "mode": "plan",
        "date": "2026-12-01",
        "advisory_source": "osv",
        "packages": [{
            "name": "demo",
            "manifest": "Cargo.toml",
            "ecosystem": "crates.io",
            "version": "1.2.0",
            "status": "screened",
            "reason": "",
            "disqualifiers": [],
            "size": {
                "download_bytes": 4096,
                "unpacked_bytes": "unavailable",
                "file_count": "unavailable",
            },
            "dependencies": {
                "direct": 2,
                "transitive": 2,
                "approximate": false,
                "lockfile": null,
            },
            "author": {
                "publisher": "bob",
                "owners": ["alice", "bob", "zed"],
                "publisher_first_release": "2020-01-01T00:00:00Z",
                "previous_publisher": "alice",
                "publisher_changed": true,
            },
            "establishment": {
                "created": "2020-01-01T00:00:00Z",
                "age_days": age(2020, 1, 1),
                "releases": 4,
                "downloads": 123_456,
                "repository": "https://github.com/example/demo",
                "last_release": "2026-11-20T00:00:00Z",
            },
            "problems": {
                "advisories": [],
                "yanked": false,
                "deprecated": null,
                "typosquat_of": null,
            },
        }],
    });
    assert_eq!(record, expected);
    assert_eq!(
        registry.urls(),
        [
            "https://crates.io/api/v1/crates/demo".to_owned(),
            "https://crates.io/api/v1/crates/demo/owners".to_owned(),
            index_url("demo"),
            index_url("serde"),
            index_url("serde_json"),
            QUERYBATCH.to_owned(),
        ]
    );
    let text = fs::read_to_string(root.path().join("screen.json")).unwrap();
    assert!(
        text.starts_with("{\n  \"advisory_source\": \"osv\",\n"),
        "{text}"
    );
    assert!(text.ends_with("}\n"));
}

/// The packument of `widget`: latest 2.0.0, with a prerelease published after it.
const WIDGET: &str = r#"{
  "name": "widget",
  "dist-tags": {"latest": "2.0.0", "next": "2.1.0-rc.1"},
  "versions": {
    "1.0.0": {"_npmUser": {"name": "carol"}, "dependencies": {}},
    "2.0.0": {
      "_npmUser": {"name": "carol"},
      "dependencies": {"b-dep": "^1.0.0", "a-dep": "^2.0.0"},
      "devDependencies": {"jest": "^29.0.0"},
      "dist": {"unpackedSize": 2048, "fileCount": 12},
      "repository": {"type": "git", "url": "git+https://github.com/example/widget.git"}
    },
    "2.1.0-rc.1": {"_npmUser": {"name": "erin"}}
  },
  "time": {
    "created": "2021-03-01T00:00:00.000Z",
    "modified": "2026-11-15T00:00:00.000Z",
    "1.0.0": "2021-03-01T00:00:00.000Z",
    "2.0.0": "2026-11-01T00:00:00.000Z",
    "2.1.0-rc.1": "2026-11-15T00:00:00.000Z"
  },
  "maintainers": [{"name": "dave"}, {"name": "carol"}, "nobody"]
}"#;

#[test]
fn an_npm_package_is_screened_into_the_version_1_record() {
    let root = workspace(&[("widget", "web/package.json")], &[]);
    let mut registry = Recorded::default();
    registry.packument("widget", WIDGET);
    registry.latest("a-dep", &["c-dep"]);
    registry.latest("b-dep", &[]);
    registry.latest("c-dep", &[]);
    let package = only_package(root.path(), &registry);
    let expected = json!({
        "name": "widget",
        "manifest": "web/package.json",
        "ecosystem": "npm",
        "version": "2.0.0",
        "status": "screened",
        "reason": "",
        "disqualifiers": [],
        "size": {
            "download_bytes": "unavailable",
            "unpacked_bytes": 2048,
            "file_count": 12,
        },
        "dependencies": {
            "direct": 2,
            "transitive": 3,
            "approximate": false,
            "lockfile": null,
        },
        "author": {
            "publisher": "carol",
            "owners": ["carol", "dave"],
            "publisher_first_release": "2021-03-01T00:00:00.000Z",
            "previous_publisher": "carol",
            "publisher_changed": false,
        },
        "establishment": {
            "created": "2021-03-01T00:00:00.000Z",
            "age_days": age(2021, 3, 1),
            "releases": 3,
            "downloads": "unavailable",
            "repository": "git+https://github.com/example/widget.git",
            "last_release": "2026-11-15T00:00:00.000Z",
        },
        "problems": {
            "advisories": [],
            "yanked": null,
            "deprecated": null,
            "typosquat_of": null,
        },
    });
    assert_eq!(package, expected);
    assert_eq!(
        registry.urls(),
        [
            "https://registry.npmjs.org/widget",
            "https://registry.npmjs.org/a-dep/latest",
            "https://registry.npmjs.org/b-dep/latest",
            "https://registry.npmjs.org/c-dep/latest",
            QUERYBATCH,
        ]
    );
}

#[test]
fn a_deprecated_npm_version_is_disqualified() {
    let root = workspace(&[("old", "package.json"), ("older", "package.json")], &[]);
    let mut registry = Recorded::default();
    for (name, deprecated) in [("old", json!("use new instead")), ("older", json!(true))] {
        let packument = json!({
            "dist-tags": { "latest": "1.0.0" },
            "versions": { "1.0.0": { "deprecated": deprecated } },
        });
        registry.packument(name, &packument.to_string());
    }
    let (record, _) = screen_ok(root.path(), &registry);
    let packages = record["packages"].as_array().unwrap();
    assert_eq!(packages[0]["problems"]["deprecated"], "use new instead");
    assert_eq!(packages[1]["problems"]["deprecated"], "deprecated");
    for package in packages {
        assert_eq!(package["disqualifiers"], json!(["deprecated"]), "{package}");
        assert_eq!(package["author"]["publisher"], "unavailable", "{package}");
        assert_eq!(package["author"]["previous_publisher"], Value::Null);
        assert_eq!(package["establishment"]["age_days"], "unavailable");
    }
}

#[test]
fn the_pick_skips_prereleases_and_falls_back_to_yanked() {
    let root = workspace(
        &[
            ("newest", "Cargo.toml"),
            ("yanked", "Cargo.toml"),
            ("early", "Cargo.toml"),
        ],
        &[],
    );
    let mut registry = Recorded::default();
    registry.declared_crate(
        "newest",
        &[
            ("2.0.0-alpha.1", "2026-11-01T00:00:00Z", false, "bob"),
            ("1.10.0+first", "2026-06-01T00:00:00Z", false, "bob"),
            ("1.10.0+second", "2026-07-01T00:00:00Z", false, "bob"),
            ("1.11.0", "2026-08-01T00:00:00Z", true, "bob"),
            ("1.9.0", "2026-01-01T00:00:00Z", false, "bob"),
            ("01.20.0", "2026-01-01T00:00:00Z", false, "bob"),
        ],
        &[release("1.10.0+first", false, &[])],
    );
    registry.declared_crate(
        "yanked",
        &[
            ("1.0.0", "2026-01-01T00:00:00Z", true, "bob"),
            ("1.1.0", "2026-02-01T00:00:00Z", true, "bob"),
            ("1.2.0-rc.1", "2026-03-01T00:00:00Z", false, "bob"),
        ],
        &[release("1.1.0", true, &[])],
    );
    registry.declared_crate(
        "early",
        &[("0.1.0-alpha", "2026-01-01T00:00:00Z", false, "bob")],
        &[],
    );
    let (record, stdout) = screen_ok(root.path(), &registry);
    let packages = record["packages"].as_array().unwrap();
    assert_eq!(packages[0]["version"], "1.10.0+first");
    assert_eq!(packages[0]["problems"]["yanked"], false);
    assert_eq!(packages[1]["version"], "1.1.0");
    assert_eq!(packages[1]["problems"]["yanked"], true);
    assert_eq!(packages[1]["disqualifiers"], json!(["yanked"]));
    assert_eq!(packages[2]["status"], "unscreened");
    assert_eq!(packages[2]["reason"], "there is no release version");
    assert_eq!(
        stdout,
        "2 screened, 1 unscreened, 1 with disqualifiers: screen.json\n"
    );
}

/// A packument whose 1.0.0 and 1.0.1 share a publish time, in `first`, `second` order, each
/// `(version, publisher)`.
fn tied(first: (&str, &str), second: (&str, &str)) -> String {
    format!(
        r#"{{
  "dist-tags": {{"latest": "2.0.0"}},
  "versions": {{
    "{}": {{"_npmUser": {{"name": "{}"}}}},
    "{}": {{"_npmUser": {{"name": "{}"}}}},
    "2.0.0": {{"_npmUser": {{"name": "bob"}}}}
  }},
  "time": {{
    "created": "2026-01-01T00:00:00.000Z",
    "1.0.0": "2026-01-01T00:00:00.000Z",
    "1.0.1": "2026-01-01T00:00:00.000Z",
    "2.0.0": "2026-06-01T00:00:00.000Z"
  }}
}}"#,
        first.0, first.1, second.0, second.1
    )
}

#[test]
fn npm_history_keeps_document_order_on_equal_times() {
    for (text, previous, changed) in [
        (tied(("1.0.0", "alice"), ("1.0.1", "bob")), "bob", false),
        (tied(("1.0.1", "bob"), ("1.0.0", "alice")), "alice", true),
    ] {
        let root = workspace(&[("tie", "package.json")], &[]);
        let mut registry = Recorded::default();
        registry.packument("tie", &text);
        let package = only_package(root.path(), &registry);
        assert_eq!(package["author"]["previous_publisher"], previous, "{text}");
        assert_eq!(package["author"]["publisher_changed"], changed, "{text}");
        assert_eq!(
            package["author"]["publisher_first_release"], "2026-01-01T00:00:00.000Z",
            "{text}"
        );
    }
}

#[test]
fn an_advisory_or_typosquat_disqualifies() {
    let root = workspace(&[("tokio", "Cargo.toml"), ("sedre", "Cargo.toml")], &[]);
    let mut registry = Recorded::default();
    registry.clean_crate("tokio");
    registry.clean_crate("sedre");
    registry
        .advisories
        .insert("tokio".to_owned(), vec!["RUSTSEC-2026-0001".to_owned()]);
    let (record, stdout) = screen_ok(root.path(), &registry);
    let packages = record["packages"].as_array().unwrap();
    assert_eq!(packages[0]["disqualifiers"], json!(["advisory"]));
    assert_eq!(
        packages[0]["problems"]["advisories"],
        json!([{
            "id": "RUSTSEC-2026-0001",
            "summary": "summary of RUSTSEC-2026-0001",
            "source": "osv",
            "aliases": [],
        }])
    );
    assert_eq!(packages[1]["disqualifiers"], json!(["typosquat"]));
    assert_eq!(packages[1]["problems"]["typosquat_of"], "serde");
    assert_eq!(packages[1]["status"], "screened");
    assert_eq!(
        stdout,
        "2 screened, 0 unscreened, 2 with disqualifiers: screen.json\n"
    );
}

#[test]
fn a_failed_advisory_query_unscreens() {
    let root = workspace(&[("sedre", "Cargo.toml")], &[]);
    let mut registry = Recorded {
        fail_batch: true,
        ..Recorded::default()
    };
    registry.clean_crate("sedre");
    let (record, stdout) = screen_ok(root.path(), &registry);
    let package = &record["packages"][0];
    assert_eq!(package["status"], "unscreened");
    let reason = package["reason"].as_str().unwrap();
    assert!(reason.starts_with("advisory query failed: "), "{reason}");
    assert_eq!(package["disqualifiers"], json!(["typosquat"]));
    assert_eq!(
        stdout,
        "0 screened, 1 unscreened, 1 with disqualifiers: screen.json\n"
    );
}

#[test]
fn a_failed_registry_request_unscreens() {
    let root = workspace(&[("gone", "Cargo.toml"), ("missing", "package.json")], &[]);
    let registry = Recorded::default();
    let (record, _) = screen_ok(root.path(), &registry);
    let packages = record["packages"].as_array().unwrap();
    for package in packages {
        assert_eq!(package["status"], "unscreened", "{package}");
        assert_eq!(package["version"], Value::Null, "{package}");
        assert_eq!(package["dependencies"], Value::Null, "{package}");
    }
    let reason = packages[0]["reason"].as_str().unwrap();
    assert!(
        reason.starts_with("https://crates.io/api/v1/crates/gone: "),
        "{reason}"
    );
    let reason = packages[1]["reason"].as_str().unwrap();
    assert!(
        reason.starts_with("https://registry.npmjs.org/missing: "),
        "{reason}"
    );
    assert!(!registry.urls().contains(&QUERYBATCH.to_owned()));
}

#[test]
fn an_unsupported_or_unsafe_manifest_is_unscreened_without_requests() {
    let root = workspace(
        &[
            ("left", "requirements.txt"),
            ("Bad Name", "Cargo.toml"),
            ("bad name", "package.json"),
        ],
        &[],
    );
    let registry = Recorded::default();
    let (record, stdout) = screen_ok(root.path(), &registry);
    let packages = record["packages"].as_array().unwrap();
    assert_eq!(packages[0]["ecosystem"], Value::Null);
    assert_eq!(packages[0]["reason"], "unsupported manifest");
    assert_eq!(packages[0]["problems"], Value::Null);
    assert_eq!(
        packages[1]["reason"],
        "the name breaks the crates.io name rule"
    );
    assert_eq!(packages[2]["reason"], "the name breaks the npm name rule");
    for package in packages {
        assert_eq!(package["status"], "unscreened", "{package}");
        assert_eq!(package["disqualifiers"], json!([]), "{package}");
    }
    assert!(registry.calls().is_empty(), "{:?}", registry.urls());
    assert_eq!(
        stdout,
        "0 screened, 3 unscreened, 0 with disqualifiers: screen.json\n"
    );
    // The footprint reader already refuses such paths; the record still never trusts one.
    for manifest in [
        "web/./package.json",
        "../Cargo.toml",
        "/Cargo.toml",
        "a\\b/Cargo.toml",
    ] {
        let dependency = Dependency {
            name: "right".to_owned(),
            manifest: manifest.to_owned(),
        };
        let record = screen_package(&dependency, root.path(), &names(), &registry, today());
        assert_eq!(record["status"], "unscreened", "{manifest}");
        assert_eq!(
            record["reason"], "the manifest path is not a plain relative path",
            "{manifest}"
        );
        assert_eq!(record["problems"], Value::Null, "{manifest}");
    }
    assert!(registry.calls().is_empty(), "{:?}", registry.urls());
}

#[test]
fn no_declared_packages_write_an_empty_record() {
    let root = workspace(&[], &[]);
    let registry = Recorded::default();
    let (record, stdout) = screen_ok(root.path(), &registry);
    assert_eq!(
        record,
        json!({
            "tool": "dependency-screen",
            "version": 1,
            "mode": "plan",
            "date": "2026-12-01",
            "advisory_source": "osv",
            "packages": [],
        })
    );
    assert!(registry.calls().is_empty());
    assert_eq!(
        stdout,
        "0 screened, 0 unscreened, 0 with disqualifiers: screen.json\n"
    );
}

/// The frontmatter of a failed plan, which holds no footprint.
const FAILED_PLAN: &str = "---\nstatus: failed\nartefact: plan\nreason: An input is missing.\n\
                           glossary: { terms: [], remove: [] }\n---\n# Plan: a change\n";

#[test]
fn bad_arguments_unreadable_plans_and_unwritable_outputs_exit_2() {
    let root = workspace(&[("demo", "Cargo.toml")], &[]);
    fs::write(root.path().join("bare.md"), "# Plan: no frontmatter\n").unwrap();
    fs::write(root.path().join("failed.md"), FAILED_PLAN).unwrap();
    fs::write(root.path().join("binary.md"), [0xff, 0xfe, 0x00]).unwrap();
    fs::write(root.path().join("file"), "").unwrap();
    fs::create_dir(root.path().join("taken")).unwrap();
    let usage = "usage: mintswarm-runner tool screen plan --plan PATH --root DIR --out FILE";
    let cases: [(&[&str], &str); 10] = [
        (&["plan", "--plan", "plan.md", "--root", "."], usage),
        (
            &[
                "plan", "--plan", "plan.md", "--root", ".", "--out", "a", "--out", "b",
            ],
            usage,
        ),
        (
            &["plan", "--plan", "plan.md", "--root", ".", "--dir", "x"],
            usage,
        ),
        (
            &[
                "plan", "--plan", "plan.md", "--root", "nowhere", "--out", "s.json",
            ],
            "screen: --root nowhere is not a directory",
        ),
        (
            &[
                "plan", "--plan", "plan.md", "--root", "file", "--out", "s.json",
            ],
            "screen: --root file is not a directory",
        ),
        (
            &[
                "plan",
                "--plan",
                "missing.md",
                "--root",
                ".",
                "--out",
                "s.json",
            ],
            "screen: cannot read the plan missing.md: ",
        ),
        (
            &[
                "plan",
                "--plan",
                "binary.md",
                "--root",
                ".",
                "--out",
                "s.json",
            ],
            "screen: cannot read the plan binary.md: ",
        ),
        (
            &[
                "plan", "--plan", "bare.md", "--root", ".", "--out", "s.json",
            ],
            "screen: the plan's frontmatter is not usable",
        ),
        (
            &[
                "plan",
                "--plan",
                "failed.md",
                "--root",
                ".",
                "--out",
                "s.json",
            ],
            "screen: the plan's frontmatter holds no footprint",
        ),
        (
            &["plan", "--plan", "plan.md", "--root", ".", "--out", "taken"],
            "screen: cannot write taken: ",
        ),
    ];
    for (args, message) in cases {
        let mut registry = Recorded::default();
        registry.clean_crate("demo");
        let ran = run_named(args, root.path(), &registry, Ok(&names()));
        assert!(!ran.ok, "{args:?}");
        assert!(ran.stderr.contains(message), "{args:?}: {}", ran.stderr);
        assert!(ran.stderr.starts_with("screen: "), "{}", ran.stderr);
        assert!(ran.stdout.is_empty(), "{}", ran.stdout);
        assert!(!root.path().join("s.json").exists());
        if !args.contains(&"taken") {
            assert!(registry.calls().is_empty(), "{args:?}");
        }
    }
    let broken = PopularNames::parse("[]").map(|_| ()).unwrap_err();
    let registry = Recorded::default();
    let ran = run_named(&ARGS, root.path(), &registry, Err(broken));
    assert!(!ran.ok);
    assert!(
        ran.stderr.starts_with("screen: the typosquat list"),
        "{}",
        ran.stderr
    );
    assert!(!root.path().join("screen.json").exists());
    assert!(registry.calls().is_empty());
}

// --- criterion 2: the bounded walk --------------------------------------------------------

#[test]
fn a_deep_graph_stops_at_the_depth_bound() {
    let root = workspace(&[("root", "Cargo.toml")], &[]);
    let mut registry = Recorded::default();
    registry.declared_crate(
        "root",
        &[("1.0.0", "2020-01-01T00:00:00Z", false, "bob")],
        &[release("1.0.0", false, &["b"])],
    );
    registry.walked_crate("b", &["c"]);
    registry.walked_crate("c", &["d"]);
    registry.walked_crate("d", &["e"]);
    registry.walked_crate("e", &[]);
    let found = dependencies(root.path(), &registry);
    assert_eq!(found["direct"], 1);
    assert_eq!(found["transitive"], 3);
    assert_eq!(found["approximate"], true);
    assert_eq!(
        registry.under("https://index.crates.io/"),
        [index_url("root"), index_url("b"), index_url("c")]
    );
}

#[test]
fn a_graph_within_the_depth_bound_is_exact() {
    let root = workspace(&[("root", "Cargo.toml")], &[]);
    let mut registry = Recorded::default();
    registry.declared_crate(
        "root",
        &[("1.0.0", "2020-01-01T00:00:00Z", false, "bob")],
        &[release("1.0.0", false, &["b"])],
    );
    registry.walked_crate("b", &["c", "root"]);
    registry.walked_crate("c", &["b"]);
    let found = dependencies(root.path(), &registry);
    assert_eq!(found["transitive"], 2);
    assert_eq!(found["approximate"], false);
    assert_eq!(
        registry.under("https://index.crates.io/"),
        [index_url("root"), index_url("b"), index_url("c")]
    );
}

#[test]
fn a_wide_graph_stops_after_40_requests() {
    let root = workspace(&[("root", "Cargo.toml")], &[]);
    let mut registry = Recorded::default();
    let wide: Vec<String> = (0..45).map(|index| format!("w{index:02}")).collect();
    let wide_names: Vec<&str> = wide.iter().map(String::as_str).collect();
    registry.declared_crate(
        "root",
        &[("1.0.0", "2020-01-01T00:00:00Z", false, "bob")],
        &[release("1.0.0", false, &wide_names)],
    );
    for name in &wide {
        registry.walked_crate(name, &[]);
    }
    let found = dependencies(root.path(), &registry);
    assert_eq!(found["direct"], 45);
    assert_eq!(found["transitive"], 45);
    assert_eq!(found["approximate"], true);
    let walked = registry.under("https://index.crates.io/3/w/");
    assert_eq!(walked.len(), 40);
    assert_eq!(walked[0], index_url("w00"));
    assert_eq!(walked[39], index_url("w39"));
}

#[test]
fn a_failed_request_or_unaskable_name_makes_the_walk_approximate() {
    for (declared, approximate, asked) in [
        (&["Bad_Name"][..], true, &[][..]),
        (
            &["missing"][..],
            true,
            &["https://registry.npmjs.org/missing/latest"][..],
        ),
        (
            &["fine"][..],
            false,
            &["https://registry.npmjs.org/fine/latest"][..],
        ),
    ] {
        let root = workspace(&[("app", "package.json")], &[]);
        let mut registry = Recorded::default();
        registry.simple_packument("app", declared);
        registry.latest("fine", &[]);
        let found = dependencies(root.path(), &registry);
        assert_eq!(found["transitive"], 1, "{declared:?}");
        assert_eq!(found["approximate"], approximate, "{declared:?}");
        assert_eq!(registry.latest_asked(), asked, "{declared:?}");
    }
}

// --- criterion 3: the lockfile ------------------------------------------------------------

/// A `Cargo.lock` holding `names`.
fn cargo_lock(names: &[&str]) -> String {
    let mut text = "version = 4\n".to_owned();
    for name in names {
        text.push_str(&format!(
            "\n[[package]]\nname = \"{name}\"\nversion = \"1.0.0\"\n"
        ));
    }
    text
}

#[test]
fn locked_crates_are_not_asked_about() {
    let root_lock = cargo_lock(&["serde"]);
    let nested_lock = cargo_lock(&["serde_json", "Serde-Derive", "tools"]);
    let root = workspace(
        &[("demo", "tools/demo/Cargo.toml")],
        &[
            ("Cargo.lock", &root_lock),
            ("tools/Cargo.lock", &nested_lock),
        ],
    );
    let mut registry = Recorded::default();
    registry.declared_crate(
        "demo",
        &[("1.0.0", "2020-01-01T00:00:00Z", false, "bob")],
        &[release("1.0.0", false, &["serde", "serde-json"])],
    );
    registry.walked_crate("serde", &["serde_derive", "itoa"]);
    registry.walked_crate("itoa", &[]);
    let found = dependencies(root.path(), &registry);
    assert_eq!(found["lockfile"], "tools/Cargo.lock");
    assert_eq!(found["direct"], 2);
    assert_eq!(found["transitive"], 2);
    assert_eq!(found["approximate"], false);
    assert_eq!(
        registry.under("https://index.crates.io/"),
        [index_url("demo"), index_url("serde"), index_url("itoa")]
    );
}

/// A `pnpm-lock.yaml` with a leading `/`, a peer suffix and a scope in its keys.
const PNPM_LOCK: &str = "lockfileVersion: '9.0'\n\
                         packages:\n  \
                         /a-dep@1.0.0:\n    resolution: {integrity: sha512-x}\n  \
                         '@scope/b-dep@2.0.0(react@18.0.0)':\n    resolution: {integrity: sha512-y}\n  \
                         '@scope/C-Dep@3.0.0':\n    resolution: {integrity: sha512-z}\n";

#[test]
fn locked_npm_packages_are_not_asked_about() {
    let root = workspace(
        &[("app", "web/app/package.json")],
        &[("web/pnpm-lock.yaml", PNPM_LOCK)],
    );
    let mut registry = Recorded::default();
    registry.simple_packument("app", &["a-dep", "@scope/b-dep", "@scope/c-dep", "d-dep"]);
    registry.latest("d-dep", &["a-dep"]);
    let found = dependencies(root.path(), &registry);
    assert_eq!(found["lockfile"], "web/pnpm-lock.yaml");
    assert_eq!(found["direct"], 4);
    assert_eq!(found["transitive"], 1);
    assert_eq!(found["approximate"], false);
    assert_eq!(
        registry.latest_asked(),
        ["https://registry.npmjs.org/d-dep/latest"]
    );
}

#[test]
fn an_unreadable_lockfile_makes_the_count_approximate() {
    for text in [
        "[[package]\nname = \"serde\"\n",
        "version = 4\n",
        "package = \"serde\"\n",
    ] {
        let root = workspace(&[("demo", "Cargo.toml")], &[("Cargo.lock", text)]);
        let mut registry = Recorded::default();
        registry.clean_crate("demo");
        let found = dependencies(root.path(), &registry);
        assert_eq!(found["lockfile"], "Cargo.lock", "{text}");
        assert_eq!(found["approximate"], true, "{text}");
    }
    for (text, approximate) in [
        ("packages: [unclosed\n", true),
        ("packages: [a, b]\n", true),
        ("lockfileVersion: '9.0'\n", false),
        ("packages: null\n", false),
    ] {
        let root = workspace(&[("app", "package.json")], &[("pnpm-lock.yaml", text)]);
        let mut registry = Recorded::default();
        registry.simple_packument("app", &[]);
        let found = dependencies(root.path(), &registry);
        assert_eq!(found["lockfile"], "pnpm-lock.yaml", "{text}");
        assert_eq!(found["approximate"], approximate, "{text}");
    }
}

// --- criterion 4: the plan floor reads the record -----------------------------------------

/// The `dependency-screen` rule's verdict and reasons on the record written in `root` for the
/// plan there, through the public plan floor.
fn floor_screen(root: &Path) -> (Verdict, Vec<String>) {
    let plan = fs::read_to_string(root.join("plan.md")).unwrap();
    let screen = fs::read_to_string(root.join("screen.json")).unwrap();
    let footprint = mintswarm_rules::plan_floor::footprint::read(&plan).unwrap();
    let components = vec!["runner".to_owned()];
    let view = mintswarm_rules::plan_floor::config::view(
        ".mintswarm/config.yaml",
        mintswarm_config::test_fixtures::REPO_CONFIG.as_bytes(),
        &components,
    )
    .unwrap();
    let results = mintswarm_rules::plan_floor::rules::evaluate(
        &footprint,
        &components,
        &view,
        ".mintswarm/config.yaml",
        Some(&screen),
    );
    let found = results
        .into_iter()
        .find(|result| result.rule == "dependency-screen")
        .unwrap();
    (found.result, found.reasons)
}

#[test]
fn the_plan_floor_reads_the_written_record() {
    let root = workspace(&[("demo", "Cargo.toml")], &[]);
    let mut registry = Recorded::default();
    registry.clean_crate("demo");
    screen_ok(root.path(), &registry);
    assert_eq!(floor_screen(root.path()), (Verdict::Clean, Vec::new()));

    let root = workspace(
        &[("sedre", "Cargo.toml"), ("left", "requirements.txt")],
        &[],
    );
    let mut registry = Recorded::default();
    registry.clean_crate("sedre");
    screen_ok(root.path(), &registry);
    assert_eq!(
        floor_screen(root.path()),
        (
            Verdict::Hit,
            vec![
                "sedre 1.0.0 (Cargo.toml) is disqualified: typosquat".to_owned(),
                "left (requirements.txt) is unscreened: unsupported manifest".to_owned(),
            ]
        )
    );

    let root = workspace(&[], &[]);
    screen_ok(root.path(), &Recorded::default());
    assert_eq!(floor_screen(root.path()), (Verdict::Clean, Vec::new()));
}

// --- criterion 5: the transport -----------------------------------------------------------

#[test]
fn the_plan_live_transport_reaches_only_its_hosts() {
    let argv: Vec<OsString> = ARGS.iter().map(OsString::from).collect();
    let transport = live_transport(&argv);
    for url in [
        "https://static.crates.io/crates/serde/serde-1.0.0.crate",
        "https://example.com/",
    ] {
        let result = transport.request(Method::Get, url, 1024, None);
        assert!(
            matches!(result, Err(TransportError::Refused(Refusal::Host))),
            "{url}: {result:?}"
        );
    }
}
