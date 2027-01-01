//! The screen tool, driven through `run` in a temporary directory over a scripted OSV transport
//! that answers the batch query and the advisory GETs and records every call. Each test lays out
//! `packages.json`, `prefetch.json` and the `metadata.json` files itself, with a small typosquat
//! list and a fixed today.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fs;
use std::path::Path;
use std::sync::Mutex;

use mintswarm_domain::time::days_from_civil;
use serde_json::{Value, json};

use super::record::{Record, add_advisories};
use super::{live_transport, run};
use crate::tool::dependencies::advisories::{AdvisoryError, AdvisorySource, Answer, Package};
use crate::tool::dependencies::transport::{Method, Refusal, Transport, TransportError};
use crate::tool::dependencies::typosquat::{NamesError, PopularNames};

/// The typosquat list of every test.
const NAMES: &str = r#"{
  "popular": {"crates.io": ["serde", "tokio"], "npm": ["lodash", "react"]},
  "exempt": {"crates.io": [], "npm": []}
}"#;

/// The fixed today: 2026-12-01.
fn today() -> u64 {
    days_from_civil(2026, 12, 1).unwrap()
}

fn names() -> PopularNames {
    PopularNames::parse(NAMES).unwrap()
}

// --- the OSV double -----------------------------------------------------------------------

/// One request the double received.
#[derive(Clone, Debug)]
struct Call {
    method: Method,
    url: String,
    body: Option<Value>,
}

/// A transport that answers like OSV from a script: the advisory ids of each package name, the
/// entry of each id, and whether the batch query fails.
#[derive(Default)]
struct Osv {
    /// The ids each package name has.
    ids: BTreeMap<String, Vec<String>>,
    /// The entry of each id; an id without one answers status 500.
    entries: BTreeMap<String, Value>,
    /// Whether the batch query fails.
    fail_batch: bool,
    calls: Mutex<Vec<Call>>,
}

impl Osv {
    /// A double where each `(name, ids)` pair lists the ids of that package name.
    fn with(hits: &[(&str, &[&str])]) -> Self {
        let mut osv = Osv::default();
        for (name, ids) in hits {
            let ids: Vec<String> = ids.iter().map(|id| (*id).to_owned()).collect();
            for id in &ids {
                osv.entries.insert(id.clone(), entry(id));
            }
            osv.ids.insert((*name).to_owned(), ids);
        }
        osv
    }

    fn calls(&self) -> Vec<Call> {
        self.calls.lock().unwrap().clone()
    }

    /// The queries of every batch query, in order.
    fn queries(&self) -> Vec<Value> {
        self.calls()
            .iter()
            .filter(|call| call.method == Method::Post)
            .flat_map(|call| {
                call.body.as_ref().unwrap()["queries"]
                    .as_array()
                    .unwrap()
                    .clone()
            })
            .collect()
    }
}

/// The OSV entry for `id`.
fn entry(id: &str) -> Value {
    json!({ "id": id, "summary": format!("summary of {id}"), "aliases": [format!("CVE-{id}")] })
}

impl Transport for Osv {
    fn request(
        &self,
        method: Method,
        url: &str,
        _cap: usize,
        body: Option<&[u8]>,
    ) -> Result<Vec<u8>, TransportError> {
        let call = Call {
            method,
            url: url.to_owned(),
            body: body.map(|body| serde_json::from_slice(body).unwrap()),
        };
        self.calls.lock().unwrap().push(call.clone());
        let answer = if method == Method::Post {
            if self.fail_batch {
                return Err(TransportError::Status(503));
            }
            let results: Vec<Value> = call.body.as_ref().unwrap()["queries"]
                .as_array()
                .unwrap()
                .iter()
                .map(|query| {
                    let name = query["package"]["name"].as_str().unwrap();
                    let vulns: Vec<Value> = self
                        .ids
                        .get(name)
                        .into_iter()
                        .flatten()
                        .map(|id| json!({ "id": id }))
                        .collect();
                    json!({ "vulns": vulns })
                })
                .collect();
            json!({ "results": results })
        } else {
            let id = url.strip_prefix("https://api.osv.dev/v1/vulns/").unwrap();
            match self.entries.get(id) {
                Some(entry) => entry.clone(),
                None => return Err(TransportError::Status(500)),
            }
        };
        Ok(answer.to_string().into_bytes())
    }
}

// --- the workspace ------------------------------------------------------------------------

/// A packages.json entry.
fn package(ecosystem: &str, name: &str, version: &str) -> Value {
    json!({
        "ecosystem": ecosystem,
        "lockfile": if ecosystem == "cargo" { "Cargo.lock" } else { "web/pnpm-lock.yaml" },
        "name": name,
        "version": version,
        "source": "registry",
        "registry": true,
        "checksum": if ecosystem == "cargo" { json!("ab") } else { Value::Null },
        "integrity": if ecosystem == "npm" { json!("sha512-x") } else { Value::Null },
        "direct": true,
        "previous": [],
    })
}

/// The `prefetch.json` record of `entry`: fetched into its directory.
fn fetched(entry: &Value) -> Value {
    json!({
        "ecosystem": entry["ecosystem"],
        "lockfile": entry["lockfile"],
        "name": entry["name"],
        "version": entry["version"],
        "status": "fetched",
        "reason": "",
        "dir": dir_of(entry),
    })
}

/// The `prefetch.json` record of `entry` with `status` and `reason` and no directory.
fn not_fetched(entry: &Value, status: &str, reason: &str) -> Value {
    let mut record = fetched(entry);
    record["status"] = json!(status);
    record["reason"] = json!(reason);
    record["dir"] = Value::Null;
    record
}

/// The package directory of `entry`, relative to the output directory.
fn dir_of(entry: &Value) -> String {
    format!(
        "{}/{}@{}",
        entry["ecosystem"].as_str().unwrap(),
        entry["name"].as_str().unwrap(),
        entry["version"].as_str().unwrap()
    )
}

/// The registry metadata of an established crate with no problem.
fn clean_crate() -> Value {
    json!({
        "crate": {
            "created_at": "2020-01-01T00:00:00Z",
            "downloads": 1_000_000,
            "repository": "https://github.com/example/demo",
        },
        "version": {
            "created_at": "2025-01-01T00:00:00Z",
            "published_by": "alice",
            "yanked": false,
        },
        "previous": { "created_at": "2024-06-01T00:00:00Z", "published_by": "alice" },
    })
}

/// The registry metadata of an established npm package with no problem.
fn clean_npm() -> Value {
    json!({
        "source": "packument",
        "created": "2019-03-01T00:00:00Z",
        "time": "2025-02-01T00:00:00Z",
        "publisher": "bob",
        "previous": { "time": "2024-01-01T00:00:00Z", "publisher": "bob" },
        "repository": "https://github.com/example/widget",
        "deprecated": null,
        "downloads": "unavailable",
    })
}

/// The registry metadata of a crate that raises every evidence flag: created and published
/// days ago, by a new publisher, with few downloads and no repository, and yanked.
fn suspicious_crate() -> Value {
    json!({
        "crate": {
            "created_at": "2026-11-20T00:00:00Z",
            "downloads": 12,
            "repository": null,
        },
        "version": {
            "created_at": "2026-11-28T00:00:00Z",
            "published_by": "mallory",
            "yanked": true,
        },
        "previous": { "created_at": "2026-11-21T00:00:00Z", "published_by": "alice" },
    })
}

/// One package of a workspace: its packages.json entry, its prefetch.json record and the
/// registry metadata written into its directory, when there is any.
struct Laid {
    entry: Value,
    prefetch: Value,
    registry: Option<Value>,
}

/// A fetched package with `registry` as its metadata.
fn laid(entry: Value, registry: Value) -> Laid {
    Laid {
        prefetch: fetched(&entry),
        entry,
        registry: Some(registry),
    }
}

/// A temporary directory whose `out` holds `packages`, laid out as prefetch leaves them.
fn workspace(packages: &[Laid]) -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    let out = root.path().join("out");
    fs::create_dir(&out).unwrap();
    let entries: Vec<&Value> = packages.iter().map(|laid| &laid.entry).collect();
    let records: Vec<&Value> = packages.iter().map(|laid| &laid.prefetch).collect();
    fs::write(
        out.join("packages.json"),
        json!({ "packages": entries }).to_string(),
    )
    .unwrap();
    fs::write(
        out.join("prefetch.json"),
        json!({ "packages": records }).to_string(),
    )
    .unwrap();
    for laid in packages {
        if let Some(registry) = &laid.registry {
            let dir = out.join(dir_of(&laid.entry));
            fs::create_dir_all(&dir).unwrap();
            let metadata = json!({ "registry": registry, "build_time": "none", "found": [] });
            fs::write(dir.join("metadata.json"), metadata.to_string()).unwrap();
        }
    }
    root
}

/// What a run gave: whether it exited 0, its stdout and its stderr.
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

/// Runs the tool with `args` in `cwd` through `transport`.
fn run_with(args: &[&str], cwd: &Path, transport: &dyn Transport) -> Ran {
    run_named(args, cwd, transport, Ok(&names()))
}

/// Reviews `root/out` through `transport`, which must exit 0, and gives the records of
/// `screen.json`.
fn review_ok(root: &Path, transport: &dyn Transport) -> Vec<Value> {
    let ran = run_with(&["review", "--dir", "out"], root, transport);
    assert!(ran.ok, "{}", ran.stderr);
    let text = fs::read_to_string(root.join("out").join("screen.json")).unwrap();
    let value: Value = serde_json::from_str(&text).unwrap();
    value["packages"].as_array().unwrap().clone()
}

/// Asserts that `record` is unscreened for a reason starting with `prefix`, and flagged.
fn assert_unscreened(record: &Value, prefix: &str) {
    assert_eq!(record["status"], "unscreened", "{record}");
    let reason = record["reason"].as_str().unwrap();
    assert!(reason.starts_with(prefix), "{reason}");
    assert!(
        record["flags"]
            .as_array()
            .unwrap()
            .contains(&json!("unscreened")),
        "{record}"
    );
    assert_eq!(record["flagged"], true, "{record}");
}

// --- criterion 1 --------------------------------------------------------------------------

#[test]
fn review_writes_the_version_1_record() {
    let root = workspace(&[
        laid(package("cargo", "demo", "1.2.3"), clean_crate()),
        laid(package("npm", "widget", "2.0.0"), clean_npm()),
    ]);
    let osv = Osv::with(&[("demo", &["RUSTSEC-2026-0001"])]);
    let ran = run_with(&["review", "--dir", "./out"], root.path(), &osv);
    assert!(ran.ok, "{}", ran.stderr);
    assert_eq!(
        ran.stdout,
        "2 screened, 0 unscreened, 1 flagged: out/screen.json\n"
    );
    let text = fs::read_to_string(root.path().join("out").join("screen.json")).unwrap();
    let expected = r#"{
  "advisory_source": "osv",
  "date": "2026-12-01",
  "mode": "review",
  "packages": [
    {
      "direct": true,
      "disqualifiers": [
        "advisory"
      ],
      "ecosystem": "crates.io",
      "flagged": true,
      "flags": [
        "advisory"
      ],
      "lockfile": "Cargo.lock",
      "name": "demo",
      "problems": {
        "advisories": [
          {
            "aliases": [
              "CVE-RUSTSEC-2026-0001"
            ],
            "id": "RUSTSEC-2026-0001",
            "source": "osv",
            "summary": "summary of RUSTSEC-2026-0001"
          }
        ],
        "deprecated": null,
        "typosquat_of": null,
        "yanked": false
      },
      "reason": "",
      "signals": {
        "age_days": 2526,
        "downloads": 1000000,
        "previous_publisher": "alice",
        "publisher": "alice",
        "publisher_changed": false,
        "repository": "https://github.com/example/demo",
        "version_age_days": 699
      },
      "status": "screened",
      "version": "1.2.3"
    },
    {
      "direct": true,
      "disqualifiers": [],
      "ecosystem": "npm",
      "flagged": false,
      "flags": [],
      "lockfile": "web/pnpm-lock.yaml",
      "name": "widget",
      "problems": {
        "advisories": [],
        "deprecated": null,
        "typosquat_of": null,
        "yanked": null
      },
      "reason": "",
      "signals": {
        "age_days": 2832,
        "downloads": "unavailable",
        "previous_publisher": "bob",
        "publisher": "bob",
        "publisher_changed": false,
        "repository": "https://github.com/example/widget",
        "version_age_days": 668
      },
      "status": "screened",
      "version": "2.0.0"
    }
  ],
  "tool": "dependency-screen",
  "version": 1
}
"#;
    assert_eq!(text, expected);
    let urls: Vec<String> = osv.calls().into_iter().map(|call| call.url).collect();
    assert_eq!(
        urls,
        [
            "https://api.osv.dev/v1/querybatch",
            "https://api.osv.dev/v1/vulns/RUSTSEC-2026-0001",
        ]
    );
}

#[test]
fn a_withdrawn_advisory_is_left_out() {
    let root = workspace(&[laid(package("cargo", "demo", "1.2.3"), clean_crate())]);
    let mut osv = Osv::with(&[("demo", &["RUSTSEC-2026-0001", "RUSTSEC-2026-0002"])]);
    let mut withdrawn = entry("RUSTSEC-2026-0002");
    withdrawn["withdrawn"] = json!("2026-02-01T00:00:00Z");
    osv.entries
        .insert("RUSTSEC-2026-0002".to_owned(), withdrawn);
    let records = review_ok(root.path(), &osv);
    let ids: Vec<&Value> = records[0]["problems"]["advisories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|advisory| &advisory["id"])
        .collect();
    assert_eq!(ids, [&json!("RUSTSEC-2026-0001")]);
    assert_eq!(records[0]["status"], "screened");
}

// --- criterion 2 --------------------------------------------------------------------------

#[test]
fn a_refused_package_is_unscreened() {
    let entry = package("cargo", "demo", "1.2.3");
    let root = workspace(&[Laid {
        prefetch: not_fetched(&entry, "refused", "Cargo.lock has no checksum for it"),
        entry,
        registry: None,
    }]);
    let osv = Osv::default();
    let records = review_ok(root.path(), &osv);
    assert_unscreened(
        &records[0],
        "prefetch refused: Cargo.lock has no checksum for it",
    );
    assert!(osv.calls().is_empty());
}

#[test]
fn a_failed_package_is_unscreened() {
    let entry = package("npm", "widget", "2.0.0");
    let root = workspace(&[Laid {
        prefetch: not_fetched(&entry, "failed", "the integrity does not match"),
        entry,
        registry: None,
    }]);
    let records = review_ok(root.path(), &Osv::default());
    assert_unscreened(&records[0], "prefetch failed: the integrity does not match");
}

#[test]
fn missing_metadata_is_unscreened() {
    let entry = package("cargo", "demo", "1.2.3");
    let root = workspace(&[Laid {
        prefetch: fetched(&entry),
        entry,
        registry: None,
    }]);
    let records = review_ok(root.path(), &Osv::default());
    assert_unscreened(&records[0], "cannot read cargo/demo@1.2.3/metadata.json: ");
}

#[test]
fn unreadable_metadata_is_unscreened() {
    let root = workspace(&[
        laid(package("cargo", "notjson", "1.0.0"), clean_crate()),
        laid(package("cargo", "linked", "1.0.0"), clean_crate()),
        laid(package("cargo", "noregistry", "1.0.0"), clean_crate()),
    ]);
    let out = root.path().join("out");
    fs::write(out.join("cargo/notjson@1.0.0/metadata.json"), "not JSON").unwrap();
    let linked = out.join("cargo/linked@1.0.0/metadata.json");
    let target = out.join("elsewhere.json");
    fs::rename(&linked, &target).unwrap();
    std::os::unix::fs::symlink(&target, &linked).unwrap();
    fs::write(
        out.join("cargo/noregistry@1.0.0/metadata.json"),
        json!({ "registry": "none" }).to_string(),
    )
    .unwrap();
    let records = review_ok(root.path(), &Osv::default());
    assert_unscreened(
        &records[0],
        "cannot read cargo/notjson@1.0.0/metadata.json: ",
    );
    assert_unscreened(
        &records[1],
        "cannot read cargo/linked@1.0.0/metadata.json: a symlink",
    );
    assert_unscreened(
        &records[2],
        "cannot read cargo/noregistry@1.0.0/metadata.json: no registry metadata",
    );
}

#[test]
fn a_directory_prefetch_does_not_name_is_unscreened() {
    let entry = package("cargo", "demo", "1.2.3");
    let mut prefetch = fetched(&entry);
    prefetch["dir"] = json!("cargo/../demo@1.2.3");
    let root = workspace(&[Laid {
        prefetch,
        entry,
        registry: Some(clean_crate()),
    }]);
    let records = review_ok(root.path(), &Osv::default());
    assert_unscreened(
        &records[0],
        "prefetch.json gives no usable directory for cargo/demo@1.2.3",
    );
}

#[test]
fn a_failed_query_unscreens_every_screened_package() {
    let refused = package("cargo", "local", "0.1.0");
    let root = workspace(&[
        laid(package("cargo", "demo", "1.2.3"), clean_crate()),
        laid(package("npm", "widget", "2.0.0"), clean_npm()),
        Laid {
            prefetch: not_fetched(&refused, "refused", "not from the public registry: path"),
            entry: refused,
            registry: None,
        },
    ]);
    let osv = Osv {
        fail_batch: true,
        ..Osv::default()
    };
    let records = review_ok(root.path(), &osv);
    assert_unscreened(&records[0], "advisory query failed: ");
    assert_unscreened(&records[1], "advisory query failed: ");
    assert_unscreened(&records[2], "prefetch refused: ");
    assert_eq!(osv.queries().len(), 2);
}

/// An advisory source whose answer is fixed.
struct Fixed(Answer);

impl AdvisorySource for Fixed {
    fn name(&self) -> &str {
        "fixed"
    }

    fn query(&self, _packages: &[Package]) -> Result<Answer, AdvisoryError> {
        Ok(self.0.clone())
    }
}

/// A screened record of `name` 1.0.0 on crates.io, before advisories.
fn screened_record(name: &str) -> Record {
    let value = json!({
        "name": name,
        "ecosystem": "crates.io",
        "version": "1.0.0",
        "status": "screened",
        "reason": "",
        "problems": { "advisories": null },
    });
    value.as_object().unwrap().clone()
}

#[test]
fn a_package_the_answer_lacks_is_unscreened() {
    let mut records = vec![screened_record("demo")];
    add_advisories(&mut records, &Fixed(Answer::new()));
    assert_eq!(records[0]["status"], "unscreened");
    assert_eq!(
        records[0]["reason"],
        "advisory query failed: no answer for this package"
    );

    // A package whose answer holds an error, here a failed entry GET, is unscreened alone.
    let root = workspace(&[
        laid(package("cargo", "demo", "1.2.3"), clean_crate()),
        laid(package("npm", "widget", "2.0.0"), clean_npm()),
    ]);
    let mut osv = Osv::with(&[("demo", &["RUSTSEC-2026-0009"])]);
    osv.entries.clear();
    let records = review_ok(root.path(), &osv);
    assert_unscreened(
        &records[0],
        "advisory query failed: https://api.osv.dev/v1/vulns/",
    );
    assert_eq!(records[1]["status"], "screened");
}

// --- criterion 3 --------------------------------------------------------------------------

/// The flags of `record`.
fn flags(record: &Value) -> Vec<&str> {
    record["flags"]
        .as_array()
        .unwrap()
        .iter()
        .map(|flag| flag.as_str().unwrap())
        .collect()
}

#[test]
fn flags_follow_the_documented_order() {
    let npm = json!({
        "source": "packument",
        "created": "2026-11-25T00:00:00Z",
        "time": "2026-11-30T00:00:00Z",
        "publisher": "mallory",
        "previous": { "time": "2026-11-26T00:00:00Z", "publisher": "bob" },
        "repository": null,
        "deprecated": "replaced by lodash",
        "downloads": "unavailable",
    });
    let root = workspace(&[
        laid(package("cargo", "serdes", "0.1.0"), suspicious_crate()),
        laid(package("cargo", "tokoi", "0.1.0"), suspicious_crate()),
        laid(package("npm", "lodahs", "1.0.0"), npm),
    ]);
    let mut osv = Osv::with(&[
        ("serdes", &["RUSTSEC-2026-0101"]),
        ("tokoi", &["RUSTSEC-2026-0102"]),
        ("lodahs", &["GHSA-xxxx-yyyy-zzzz"]),
    ]);
    osv.entries.remove("RUSTSEC-2026-0102");
    let records = review_ok(root.path(), &osv);
    assert_eq!(
        flags(&records[0]),
        [
            "advisory",
            "yanked",
            "typosquat",
            "new_package",
            "new_version",
            "publisher_changed",
            "low_downloads",
            "no_repository",
        ]
    );
    assert_eq!(
        flags(&records[1]),
        [
            "yanked",
            "typosquat",
            "new_package",
            "new_version",
            "publisher_changed",
            "low_downloads",
            "no_repository",
            "unscreened",
        ]
    );
    assert_eq!(
        flags(&records[2]),
        [
            "advisory",
            "deprecated",
            "typosquat",
            "new_package",
            "new_version",
            "publisher_changed",
            "no_repository",
        ]
    );
    assert_eq!(records[0]["problems"]["typosquat_of"], "serde");
    assert_eq!(records[1]["problems"]["typosquat_of"], "tokio");
    assert_eq!(records[2]["problems"]["typosquat_of"], "lodash");
    assert_eq!(records[2]["problems"]["deprecated"], "replaced by lodash");
    for record in &records {
        assert_eq!(record["flagged"], true);
    }
}

// --- criterion 4 --------------------------------------------------------------------------

#[test]
fn an_unavailable_signal_never_flags() {
    let root = workspace(&[
        laid(package("cargo", "demo", "1.2.3"), json!({ "version": {} })),
        laid(
            package("npm", "widget", "2.0.0"),
            json!({ "source": "versions" }),
        ),
    ]);
    let records = review_ok(root.path(), &Osv::default());
    for record in &records {
        assert_eq!(record["status"], "screened", "{record}");
        for (key, value) in record["signals"].as_object().unwrap() {
            assert_eq!(value, "unavailable", "{key}: {record}");
        }
        assert_eq!(record["flags"], json!([]), "{record}");
        assert_eq!(record["flagged"], false, "{record}");
    }
}

// --- further cases ------------------------------------------------------------------------

#[test]
fn no_packages_json_removes_a_stale_screen_json_symlink() {
    let root = tempfile::tempdir().unwrap();
    let out = root.path().join("out");
    fs::create_dir(&out).unwrap();
    let target = root.path().join("kept.json");
    fs::write(&target, "{}").unwrap();
    std::os::unix::fs::symlink(&target, out.join("screen.json")).unwrap();
    let osv = Osv::default();
    let ran = run_with(&["review", "--dir", "out"], root.path(), &osv);
    assert!(ran.ok, "{}", ran.stderr);
    assert_eq!(ran.stdout, "no packages.json\n");
    assert!(fs::symlink_metadata(out.join("screen.json")).is_err());
    assert_eq!(fs::read_to_string(&target).unwrap(), "{}");
    assert!(osv.calls().is_empty());
}

#[test]
fn a_malformed_or_mismatched_prefetch_json_exits_2() {
    let entry = package("cargo", "demo", "1.2.3");
    let mut renamed = fetched(&entry);
    renamed["name"] = json!("other");
    let mut no_reason = fetched(&entry);
    no_reason.as_object_mut().unwrap().remove("reason");
    let mut numbered_dir = fetched(&entry);
    numbered_dir["dir"] = json!(1);
    let texts = [
        None,
        Some("not JSON".to_owned()),
        Some(json!({ "packages": [] }).to_string()),
        Some(json!({ "packages": [renamed] }).to_string()),
        Some(json!({ "packages": [no_reason] }).to_string()),
        Some(json!({ "packages": [numbered_dir] }).to_string()),
    ];
    for text in texts {
        let root = workspace(&[laid(entry.clone(), clean_crate())]);
        let out = root.path().join("out");
        match &text {
            Some(text) => fs::write(out.join("prefetch.json"), text).unwrap(),
            None => fs::remove_file(out.join("prefetch.json")).unwrap(),
        }
        let osv = Osv::default();
        let ran = run_with(&["review", "--dir", "out"], root.path(), &osv);
        assert!(!ran.ok, "{text:?}");
        assert!(ran.stderr.starts_with("screen: "), "{}", ran.stderr);
        assert!(!out.join("screen.json").exists());
        assert!(osv.calls().is_empty());
    }
}

#[test]
fn bad_arguments_exit_2() {
    let root = tempfile::tempdir().unwrap();
    let review = "usage: mintswarm-runner tool screen review --dir DIR";
    let plan = "usage: mintswarm-runner tool screen plan --plan PATH --root DIR --out FILE";
    let packages = "usage: mintswarm-runner tool screen packages --record FILE";
    for (args, usages) in [
        (&[][..], &[plan, review, packages][..]),
        (&["packages"][..], &[packages][..]),
        (&["packages", "--dir", "."][..], &[packages][..]),
        (&["review"][..], &[review][..]),
        (&["review", "--dir"][..], &[review][..]),
        (&["review", "--out", "x"][..], &[review][..]),
        (&["plan", "--dir", "."][..], &[plan][..]),
        (&["check", "--dir", "."][..], &[plan, review, packages][..]),
    ] {
        let ran = run_with(args, root.path(), &Osv::default());
        assert!(!ran.ok, "{args:?}");
        assert!(ran.stderr.starts_with("screen: "), "{}", ran.stderr);
        for usage in usages {
            assert!(ran.stderr.contains(usage), "{}", ran.stderr);
        }
        assert!(ran.stdout.is_empty());
    }
}

#[test]
fn an_unwritable_output_exits_2() {
    let root = workspace(&[laid(package("cargo", "demo", "1.2.3"), clean_crate())]);
    let out = root.path().join("out");
    let mode = |bits: u32| {
        use std::os::unix::fs::PermissionsExt as _;
        fs::Permissions::from_mode(bits)
    };
    fs::set_permissions(&out, mode(0o555)).unwrap();
    let ran = run_with(&["review", "--dir", "out"], root.path(), &Osv::default());
    fs::set_permissions(&out, mode(0o755)).unwrap();
    assert!(!ran.ok);
    assert!(
        ran.stderr
            .starts_with("screen: cannot write out/screen.json"),
        "{}",
        ran.stderr
    );
}

#[test]
fn a_broken_name_list_exits_2() {
    let root = workspace(&[laid(package("cargo", "demo", "1.2.3"), clean_crate())]);
    let broken = PopularNames::parse("[]").map(|_| ()).unwrap_err();
    let ran = run_named(
        &["review", "--dir", "out"],
        root.path(),
        &Osv::default(),
        Err(broken),
    );
    assert!(!ran.ok);
    assert!(ran.stderr.starts_with("screen: "), "{}", ran.stderr);
    assert!(!root.path().join("out").join("screen.json").exists());
}

#[test]
fn dates_read_from_their_first_ten_characters() {
    let mut odd = clean_crate();
    odd["crate"]["created_at"] = json!("2020-13-01T00:00:00Z");
    odd["version"]["created_at"] = json!("2026-12-11T00:00:00Z");
    let mut short = clean_crate();
    short["crate"]["created_at"] = json!("2020-01");
    short["version"]["created_at"] = json!(20_250_101);
    let root = workspace(&[
        laid(package("cargo", "demo", "1.2.3"), odd),
        laid(package("cargo", "other", "1.0.0"), short),
    ]);
    let records = review_ok(root.path(), &Osv::default());
    assert_eq!(records[0]["signals"]["age_days"], "unavailable");
    assert_eq!(records[0]["signals"]["version_age_days"], -10);
    assert_eq!(flags(&records[0]), ["new_version"]);
    assert_eq!(records[1]["signals"]["age_days"], "unavailable");
    assert_eq!(records[1]["signals"]["version_age_days"], "unavailable");

    let mut future = clean_crate();
    future["crate"]["created_at"] = json!("2027-01-01");
    let root = workspace(&[laid(package("cargo", "demo", "1.2.3"), future)]);
    let records = review_ok(root.path(), &Osv::default());
    assert_eq!(records[0]["signals"]["age_days"], -31);
    assert_eq!(flags(&records[0]), ["new_package"]);
}

#[test]
fn a_package_in_two_lockfiles_is_queried_once() {
    let first = package("cargo", "demo", "1.2.3");
    let mut second = first.clone();
    second["lockfile"] = json!("tools/Cargo.lock");
    second["direct"] = json!("yes");
    let root = workspace(&[
        laid(first, clean_crate()),
        Laid {
            prefetch: fetched(&second),
            entry: second,
            registry: None,
        },
    ]);
    let osv = Osv::with(&[("demo", &["RUSTSEC-2026-0001"])]);
    let records = review_ok(root.path(), &osv);
    assert_eq!(osv.queries().len(), 1);
    assert_eq!(records.len(), 2);
    for record in &records {
        assert_eq!(flags(record), ["advisory"]);
    }
    assert_eq!(records[0]["direct"], true);
    assert_eq!(records[1]["direct"], Value::Null);
    assert_eq!(records[1]["lockfile"], "tools/Cargo.lock");
}

// --- criterion 5 --------------------------------------------------------------------------

#[test]
fn the_live_transport_reaches_osv_only() {
    let argv: Vec<OsString> = ["review", "--dir", "out"]
        .iter()
        .map(OsString::from)
        .collect();
    let transport = live_transport(&argv);
    let result = transport.request(
        Method::Get,
        "https://crates.io/api/v1/crates/serde",
        1024,
        None,
    );
    assert!(
        matches!(result, Err(TransportError::Refused(Refusal::Host))),
        "{result:?}"
    );
}

#[test]
fn packages_prints_a_records_packages_and_makes_no_request() {
    let root = tempfile::tempdir().unwrap();
    let record = json!({
        "tool": "dependency-screen",
        "version": 1,
        "mode": "plan",
        "packages": [{
            "name": "demo",
            "manifest": "Cargo.toml",
            "status": "screened",
            "reason": "",
            "disqualifiers": [],
            "version": "1.2.3",
        }],
    });
    fs::write(root.path().join("screen.json"), record.to_string()).unwrap();
    let osv = Osv::default();
    let ran = run_with(&["packages", "--record", "screen.json"], root.path(), &osv);
    assert!(ran.ok, "{}", ran.stderr);
    let printed: Value = serde_json::from_str(&ran.stdout).unwrap();
    assert_eq!(
        printed,
        json!({"status": "usable", "packages": record["packages"]})
    );
    fs::write(root.path().join("bad.json"), "{").unwrap();
    let ran = run_with(&["packages", "--record", "bad.json"], root.path(), &osv);
    assert!(ran.ok, "{}", ran.stderr);
    let printed: Value = serde_json::from_str(&ran.stdout).unwrap();
    assert_eq!(printed["status"], "unusable-record");
    let ran = run_with(&["packages", "--record", "missing.json"], root.path(), &osv);
    assert!(!ran.ok);
    assert!(ran.stderr.starts_with("screen: "), "{}", ran.stderr);
    assert!(osv.calls().is_empty());
}
