//! The prefetch tool, driven through `run` in a temporary directory over a recording transport
//! double that maps each URL to a scripted result, records every call and may run a hook that
//! changes the file system mid-run. The tests carry their own cases and expected outputs; their
//! archives are built here with a raw tar header writer, gzipped with `flate2` and digested with
//! `sha2` and `base64`.

use std::collections::{HashMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::Write as _;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use flate2::Compression;
use flate2::write::GzEncoder;
use serde_json::{Value, json};
use sha2::{Digest as _, Sha256, Sha512};

use super::registry::{first_max, newest, parse_packument, quote, scalar, scalar_cut};
use super::select::{
    build_time, crate_selection, js_partial, js_strings, normpath, npm_selection, py_space,
    py_word, rust_partial, strip_rust,
};
use super::{Copied, Ecosystem, Entry, live_transport, load, packed_file, refusal, remove, run};
use crate::tool::dependencies::archive::{Archive, Expected, Limits};
use crate::tool::dependencies::transport::{
    Method, Refusal, Transport, TransportError, Unavailable,
};

// --- archives -----------------------------------------------------------------------------

/// A 512-byte ustar header with a correct checksum.
fn header(name: &str, kind: u8, size: usize, link: &str) -> Vec<u8> {
    let mut block = vec![0u8; 512];
    block[..name.len()].copy_from_slice(name.as_bytes());
    let mode = if kind == b'5' {
        b"0000755\0"
    } else {
        b"0000644\0"
    };
    block[100..108].copy_from_slice(mode);
    block[108..116].copy_from_slice(b"0000000\0");
    block[116..124].copy_from_slice(b"0000000\0");
    block[124..136].copy_from_slice(format!("{size:011o}\0").as_bytes());
    block[136..148].copy_from_slice(b"00000000000\0");
    block[156] = kind;
    block[157..157 + link.len()].copy_from_slice(link.as_bytes());
    block[257..263].copy_from_slice(b"ustar\0");
    block[263..265].copy_from_slice(b"00");
    block[148..156].copy_from_slice(b"        ");
    let sum: u32 = block.iter().map(|byte| u32::from(*byte)).sum();
    block[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    block
}

/// A member of an archive under construction.
enum Member<'a> {
    File(&'a str, &'a [u8]),
    Dir(&'a str),
    Symlink(&'a str, &'a str),
}

/// The gzipped tarball of `members`.
fn targz(members: &[Member<'_>]) -> Vec<u8> {
    let mut tar = Vec::new();
    for member in members {
        match member {
            Member::File(name, data) => {
                tar.extend(header(name, b'0', data.len(), ""));
                let mut padded = data.to_vec();
                padded.resize(data.len().div_ceil(512) * 512, 0);
                tar.extend(padded);
            }
            Member::Dir(name) => tar.extend(header(name, b'5', 0, "")),
            Member::Symlink(name, target) => tar.extend(header(name, b'2', 0, target)),
        }
    }
    tar.extend([0u8; 1024]);
    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&tar).unwrap();
    encoder.finish().unwrap()
}

/// The hex SHA-256 of `data`, as a Cargo.lock checksum gives it.
fn sha256(data: &[u8]) -> String {
    Sha256::digest(data)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The pnpm integrity of `data`.
fn integrity(data: &[u8]) -> String {
    format!("sha512-{}", STANDARD.encode(Sha512::digest(data)))
}

/// `data` opened as an archive under its own checksum.
fn open(data: &[u8], top: Option<&str>) -> Archive {
    Archive::open(
        std::io::Cursor::new(data.to_vec()),
        &Expected::Checksum(&sha256(data)),
        top,
        &Limits::default(),
    )
    .unwrap()
}

// --- the transport double -----------------------------------------------------------------

/// A scripted result of a request.
enum Reply {
    Body(Vec<u8>),
    Status(u16),
    Send,
    Refused(Refusal),
}

/// A hook run before a URL's reply is given.
type Hook = Box<dyn Fn() + Send + Sync>;

/// The recording transport double: a scripted result per URL, every call recorded with its cap,
/// and an optional hook per URL. An unscripted URL fails to send. Downloads go through the
/// provided [`Transport::download`], which makes a request.
#[derive(Default)]
struct Recorded {
    replies: HashMap<String, Reply>,
    hooks: HashMap<String, Hook>,
    calls: Mutex<Vec<String>>,
    caps: Mutex<HashMap<String, usize>>,
}

impl Recorded {
    fn reply(mut self, url: &str, reply: Reply) -> Self {
        self.replies.insert(url.to_owned(), reply);
        self
    }

    fn body(self, url: &str, body: impl Into<Vec<u8>>) -> Self {
        self.reply(url, Reply::Body(body.into()))
    }

    fn hook(mut self, url: &str, hook: impl Fn() + Send + Sync + 'static) -> Self {
        self.hooks.insert(url.to_owned(), Box::new(hook));
        self
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }

    /// The cap of the latest request of `url`.
    fn cap(&self, url: &str) -> Option<usize> {
        self.caps.lock().unwrap().get(url).copied()
    }
}

impl Transport for Recorded {
    fn request(
        &self,
        method: Method,
        url: &str,
        cap: usize,
        body: Option<&[u8]>,
    ) -> Result<Vec<u8>, TransportError> {
        assert_eq!(method, Method::Get);
        assert!(body.is_none());
        self.calls.lock().unwrap().push(url.to_owned());
        self.caps.lock().unwrap().insert(url.to_owned(), cap);
        if let Some(hook) = self.hooks.get(url) {
            hook();
        }
        match self.replies.get(url) {
            Some(Reply::Body(body)) => Ok(body.clone()),
            Some(Reply::Status(status)) => Err(TransportError::Status(*status)),
            Some(Reply::Send) => Err(TransportError::Send("connection reset".to_owned())),
            Some(Reply::Refused(refusal)) => Err(TransportError::Refused(*refusal)),
            None => Err(TransportError::Send("unscripted".to_owned())),
        }
    }
}

// --- running the tool ---------------------------------------------------------------------

/// A temporary output directory holding `packages.json` with `packages`.
fn workspace(packages: &[Value]) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    fs::write(
        dir.path().join("packages.json"),
        json!({ "packages": packages }).to_string(),
    )
    .unwrap();
    dir
}

/// What a run gave: whether it exited 0, its stdout and its stderr.
struct Ran {
    ok: bool,
    stdout: String,
    stderr: String,
}

/// Runs the tool with `args` in `cwd` through `transport`.
fn run_with(args: &[&str], cwd: &Path, transport: &dyn Transport) -> Ran {
    let argv: Vec<OsString> = args.iter().map(OsString::from).collect();
    let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
    let outcome = run(&argv, cwd, &mut stdout, &mut stderr, transport);
    Ran {
        ok: outcome.is_ok(),
        stdout: String::from_utf8(stdout).unwrap(),
        stderr: String::from_utf8(stderr).unwrap(),
    }
}

/// Runs the tool on `dir` through `transport`, which must exit 0, and gives the records of
/// `prefetch.json`.
fn prefetch_ok(dir: &Path, transport: &dyn Transport) -> Vec<Value> {
    let ran = run_with(&["--dir", "out"], dir.parent().unwrap(), transport);
    assert!(ran.ok, "{}", ran.stderr);
    records(dir)
}

/// The records of `dir/prefetch.json`.
fn records(dir: &Path) -> Vec<Value> {
    let text = fs::read_to_string(dir.join("prefetch.json")).unwrap();
    assert!(text.ends_with("}\n"));
    let value: Value = serde_json::from_str(&text).unwrap();
    value["packages"].as_array().unwrap().clone()
}

/// A workspace whose output directory is `<tmp>/out`, holding `packages`.
fn out_dir(packages: &[Value]) -> (tempfile::TempDir, PathBuf) {
    let root = tempfile::tempdir().unwrap();
    let out = root.path().join("out");
    fs::create_dir(&out).unwrap();
    fs::write(
        out.join("packages.json"),
        json!({ "packages": packages }).to_string(),
    )
    .unwrap();
    (root, out)
}

/// A packages.json entry of a crate.
fn crate_entry(name: &str, version: &str, checksum: Option<&str>) -> Value {
    json!({
        "ecosystem": "cargo",
        "lockfile": "Cargo.lock",
        "name": name,
        "version": version,
        "source": "registry+https://github.com/rust-lang/crates.io-index",
        "registry": true,
        "checksum": checksum,
        "integrity": null,
        "direct": true,
        "previous": [],
    })
}

/// A packages.json entry of an npm package.
fn npm_entry(name: &str, version: &str, integrity: Option<&str>) -> Value {
    json!({
        "ecosystem": "npm",
        "lockfile": "pnpm-lock.yaml",
        "name": name,
        "version": version,
        "source": "registry",
        "registry": true,
        "checksum": null,
        "integrity": integrity,
        "direct": true,
        "previous": [],
    })
}

/// Asserts that `record` has `status` and `reason`, and that no directory, final or partial,
/// was written for its package under `out`.
fn assert_outcome(out: &Path, record: &Value, status: &str, reason: &str) {
    assert_eq!(record["status"], status, "{record}");
    assert_eq!(record["reason"], reason, "{record}");
    assert_eq!(record["dir"], Value::Null, "{record}");
    let ecosystem = record["ecosystem"].as_str().unwrap();
    let name = record["name"].as_str().unwrap();
    let version = record["version"].as_str().unwrap();
    let target = out.join(ecosystem).join(format!("{name}@{version}"));
    assert!(!target.exists(), "{}", target.display());
    let (parent, leaf) = (target.parent().unwrap(), target.file_name().unwrap());
    let partial = parent.join(format!(".{}.partial", leaf.to_string_lossy()));
    assert!(!partial.exists(), "{}", partial.display());
    assert_no_packed_archive(out);
}

/// Asserts that no packed archive is left under `out`.
fn assert_no_packed_archive(out: &Path) {
    let packed = out.join(".archive.partial");
    assert!(
        fs::symlink_metadata(&packed).is_err(),
        "{}",
        packed.display()
    );
}

/// The mode bits of `path`.
fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

// --- the crate fixture ----------------------------------------------------------------------

const CRATE_API: &str = "https://crates.io/api/v1/crates/demo";
const CRATE_OWNERS: &str = "https://crates.io/api/v1/crates/demo/owners";
const CRATE_ARCHIVE: &str = "https://static.crates.io/crates/demo/demo-1.2.3.crate";

const DEMO_TOML: &[u8] = b"[package]\nname = \"demo\"\nversion = \"1.2.3\"\n\n[lib]\nproc-macro = true\npath = \"src/macros/lib.rs\"\n";
const DEMO_BUILD: &[u8] = b"fn main() {}\n";
const DEMO_HELPER: &[u8] = b"pub fn help() {}\n";
const DEMO_LIB: &[u8] = b"mod inner;\npub use inner::*;\n";
const DEMO_DEEP: &[u8] = b"pub struct Deep;\n";
const DEMO_INNER: &[u8] = b"pub fn inner() {}\n";

/// The crate archive: a build script, a `build/` module and a proc-macro whose root's
/// directory holds a nested module, beside files that are never copied.
fn demo_archive() -> Vec<u8> {
    targz(&[
        Member::Dir("demo-1.2.3/"),
        Member::File("demo-1.2.3/Cargo.toml", DEMO_TOML),
        Member::File("demo-1.2.3/build.rs", DEMO_BUILD),
        Member::File("demo-1.2.3/build/helper.rs", DEMO_HELPER),
        Member::File("demo-1.2.3/src/macros/lib.rs", DEMO_LIB),
        Member::File("demo-1.2.3/src/macros/deep/x.rs", DEMO_DEEP),
        Member::File("demo-1.2.3/src/macros/inner.rs", DEMO_INNER),
        Member::File("demo-1.2.3/src/other.rs", b"pub fn other() {}\n"),
        Member::File("demo-1.2.3/README.md", b"readme\n"),
    ])
}

/// The crates.io responses for `demo`.
fn crate_meta() -> Value {
    json!({
        "crate": {
            "created_at": "2020-01-01T00:00:00Z",
            "updated_at": "2024-04-01T00:00:00Z",
            "downloads": 1000,
            "recent_downloads": 10,
            "repository": "https://example.invalid/demo",
            "homepage": null,
            "description": "dropped",
        },
        "versions": [
            {"num": "1.2.3", "created_at": "2024-03-01", "yanked": false, "license": "MIT",
             "downloads": 5, "rust_version": "1.70", "published_by": {"login": "alice"},
             "checksum": "dropped"},
            {"num": "1.2.2", "created_at": "2024-02-01", "yanked": true, "license": "MIT",
             "downloads": 3, "rust_version": null, "published_by": {"login": "bob"}},
            {"num": "1.2.4", "created_at": "2024-04-01", "yanked": false, "license": "MIT",
             "downloads": 1, "rust_version": null, "published_by": null},
            "not a version",
        ],
    })
}

/// A transport serving the crate fixture with `archive`.
fn crate_transport(archive: Vec<u8>) -> Recorded {
    Recorded::default()
        .body(CRATE_API, crate_meta().to_string())
        .body(
            CRATE_OWNERS,
            json!({"users": [{"login": "alice", "kind": "user", "id": 1}, 7]}).to_string(),
        )
        .body(CRATE_ARCHIVE, archive)
}

// --- the npm fixture ------------------------------------------------------------------------

const NPM_PACKUMENT: &str = "https://registry.npmjs.org/@scope%2ftool";
const NPM_DOCUMENT: &str = "https://registry.npmjs.org/@scope%2ftool/2.0.0";
const NPM_TARBALL: &str = "https://registry.npmjs.org/@scope/tool/-/tool-2.0.0.tgz";

const TOOL_PACKAGE: &[u8] =
    b"{\"name\": \"@scope/tool\", \"scripts\": {\"postinstall\": \"node scripts/setup.js\"}}\n";
const TOOL_SETUP: &[u8] = b"console.log(\"ready\");\n";

/// The npm tarball: a manifest with a `postinstall` script and the script it runs.
fn tool_archive() -> Vec<u8> {
    targz(&[
        Member::Dir("package/"),
        Member::File("package/package.json", TOOL_PACKAGE),
        Member::File("package/scripts/setup.js", TOOL_SETUP),
        Member::File("package/README.md", b"readme\n"),
    ])
}

/// The locked release, as the packument and the version document give it.
fn tool_release() -> Value {
    json!({
        "name": "@scope/tool",
        "version": "2.0.0",
        "_npmUser": {"name": "frank"},
        "maintainers": [{"name": "frank"}, {"name": "grace"}],
        "dist": {"tarball": NPM_TARBALL},
        "scripts": {"postinstall": "node scripts/setup.js"},
        "license": {"type": "MIT"},
        "repository": {"url": "git+https://example.invalid/tool.git"},
        "hasInstallScript": true,
    })
}

/// The packument, as text so that its `versions` keep their order: 1.5.0 and 1.4.0 share a
/// publish time, and 1.5.0 comes first. `time` holds the locked version's time when `locked`.
fn tool_packument(locked: bool) -> String {
    let locked_time = if locked {
        ", \"2.0.0\": \"2024-05-01\""
    } else {
        ""
    };
    format!(
        "{{\"name\": \"@scope/tool\", \"versions\": {{\
         \"1.0.0\": {{\"_npmUser\": {{\"name\": \"carol\"}}}}, \
         \"1.5.0\": {{\"_npmUser\": {{\"name\": \"dave\"}}, \"deprecated\": \"old\"}}, \
         \"1.4.0\": {{\"_npmUser\": {{\"name\": \"erin\"}}}}, \
         \"2.0.0\": {release}}}, \
         \"time\": {{\"created\": \"2023-01-01\", \"modified\": \"2024-05-01\", \
         \"1.0.0\": \"2023-01-01\", \"1.5.0\": \"2023-06-01\", \"1.4.0\": \"2023-06-01\"\
         {locked_time}}}, \
         \"maintainers\": [{{\"name\": \"frank\"}}, \"not a maintainer\"]}}",
        release = tool_release(),
    )
}

/// A transport serving the npm fixture's packument and `archive`.
fn npm_transport(archive: Vec<u8>) -> Recorded {
    Recorded::default()
        .body(NPM_PACKUMENT, tool_packument(true))
        .body(NPM_TARBALL, archive)
}

/// The trimmed fields every npm fixture shares, whatever its source.
fn tool_release_fields() -> Value {
    json!({
        "publisher": "frank",
        "license": "MIT",
        "repository": "git+https://example.invalid/tool.git",
        "deprecated": null,
        "scripts": {"postinstall": "node scripts/setup.js"},
        "hasInstallScript": true,
        "downloads": "unavailable",
    })
}

/// `base` with `extra`'s keys added.
fn merged(base: Value, extra: Value) -> Value {
    let mut map = base.as_object().unwrap().clone();
    map.extend(extra.as_object().unwrap().clone());
    Value::Object(map)
}

/// The `metadata.json` of the package under `out/<relative>`.
fn metadata(out: &Path, relative: &str) -> Value {
    let path = out.join(relative).join("metadata.json");
    assert_eq!(mode(&path), 0o644);
    let text = fs::read_to_string(path).unwrap();
    assert!(text.ends_with("}\n"));
    serde_json::from_str(&text).unwrap()
}

/// The `files` list entry of a copied file.
fn listed(number: usize, path: &str, data: &[u8]) -> Value {
    json!({
        "archive_path": path,
        "file": format!("files/{number}.txt"),
        "bytes": data.len(),
        "sha256": sha256(data),
    })
}

/// Asserts that `out/<relative>/files/N.txt` hold `expected`, in order, at mode 0644.
fn assert_files(out: &Path, relative: &str, expected: &[&[u8]]) {
    let files = out.join(relative).join("files");
    for (number, data) in (1..).zip(expected) {
        let file = files.join(format!("{number}.txt"));
        assert_eq!(fs::read(&file).unwrap(), *data, "{}", file.display());
        assert_eq!(mode(&file), 0o644);
    }
    assert_eq!(fs::read_dir(files).unwrap().count(), expected.len());
}

// --- criterion 1: fetched packages ----------------------------------------------------------

#[test]
fn a_crate_with_a_build_script_is_fetched() {
    let archive = demo_archive();
    let checksum = sha256(&archive);
    let (_root, out) = out_dir(&[crate_entry("demo", "1.2.3", Some(&checksum))]);
    let transport = crate_transport(archive);
    let records = prefetch_ok(&out, &transport);
    assert_eq!(
        records,
        vec![json!({
            "ecosystem": "cargo", "lockfile": "Cargo.lock", "name": "demo", "version": "1.2.3",
            "status": "fetched", "reason": "", "dir": "cargo/demo@1.2.3",
        })]
    );
    assert_eq!(transport.calls(), [CRATE_API, CRATE_OWNERS, CRATE_ARCHIVE]);
    let expected = json!({
        "registry": {
            "crate": {
                "created_at": "2020-01-01T00:00:00Z",
                "updated_at": "2024-04-01T00:00:00Z",
                "downloads": 1000,
                "recent_downloads": 10,
                "repository": "https://example.invalid/demo",
                "homepage": null,
            },
            "version": {
                "created_at": "2024-03-01", "yanked": false, "license": "MIT", "downloads": 5,
                "rust_version": "1.70", "published_by": "alice",
            },
            "owners": [{"login": "alice", "kind": "user"}],
            "versions_count": 3,
            "history": [
                {"num": "1.2.4", "created_at": "2024-04-01", "yanked": false},
                {"num": "1.2.3", "created_at": "2024-03-01", "yanked": false},
                {"num": "1.2.2", "created_at": "2024-02-01", "yanked": true},
            ],
            "previous": {"num": "1.2.2", "created_at": "2024-02-01", "published_by": "bob"},
        },
        "build_time": ["build.rs", "proc-macro"],
        "found": ["build.rs", "proc-macro"],
        "files": [
            listed(1, "Cargo.toml", DEMO_TOML),
            listed(2, "build.rs", DEMO_BUILD),
            listed(3, "build/helper.rs", DEMO_HELPER),
            listed(4, "src/macros/lib.rs", DEMO_LIB),
            listed(5, "src/macros/deep/x.rs", DEMO_DEEP),
            listed(6, "src/macros/inner.rs", DEMO_INNER),
        ],
    });
    assert_eq!(metadata(&out, "cargo/demo@1.2.3"), expected);
    assert_files(
        &out,
        "cargo/demo@1.2.3",
        &[
            DEMO_TOML,
            DEMO_BUILD,
            DEMO_HELPER,
            DEMO_LIB,
            DEMO_DEEP,
            DEMO_INNER,
        ],
    );
    assert_eq!(mode(&out.join("prefetch.json")), 0o644);
}

#[test]
fn an_npm_package_with_an_install_script_is_fetched() {
    let archive = tool_archive();
    let hash = integrity(&archive);
    let (_root, out) = out_dir(&[npm_entry("@scope/tool", "2.0.0", Some(&hash))]);
    let transport = npm_transport(archive);
    let root = out.parent().unwrap().to_owned();
    let ran = run_with(&["--dir", "out"], &root, &transport);
    assert!(ran.ok, "{}", ran.stderr);
    assert_eq!(
        ran.stdout,
        "1 fetched, 0 refused, 0 failed: out/prefetch.json\n"
    );
    let records = records(&out);
    assert_eq!(records[0]["status"], "fetched");
    assert_eq!(records[0]["dir"], "npm/@scope/tool@2.0.0");
    assert_eq!(transport.calls(), [NPM_PACKUMENT, NPM_TARBALL]);
    let registry = merged(
        json!({
            "source": "packument",
            "created": "2023-01-01",
            "modified": "2024-05-01",
            "versions_count": 4,
            "history": [
                {"version": "2.0.0", "time": null, "deprecated": false},
                {"version": "1.5.0", "time": "2023-06-01", "deprecated": true},
                {"version": "1.4.0", "time": "2023-06-01", "deprecated": false},
                {"version": "1.0.0", "time": "2023-01-01", "deprecated": false},
            ],
            "time": "2024-05-01",
            "previous": {"version": "1.5.0", "time": "2023-06-01", "publisher": "dave"},
            "maintainers": ["frank"],
        }),
        tool_release_fields(),
    );
    let mut expected_history = registry["history"].clone();
    expected_history[0]["time"] = json!("2024-05-01");
    let registry = merged(registry, json!({ "history": expected_history }));
    let expected = json!({
        "registry": registry,
        "build_time": ["postinstall"],
        "found": ["postinstall"],
        "files": [
            listed(1, "package.json", TOOL_PACKAGE),
            listed(2, "scripts/setup.js", TOOL_SETUP),
        ],
    });
    assert_eq!(metadata(&out, "npm/@scope/tool@2.0.0"), expected);
    assert_files(&out, "npm/@scope/tool@2.0.0", &[TOOL_PACKAGE, TOOL_SETUP]);
}

#[test]
fn the_npm_version_document_is_used_over_the_cap() {
    let archive = tool_archive();
    let hash = integrity(&archive);
    let (_root, out) = out_dir(&[npm_entry("@scope/tool", "2.0.0", Some(&hash))]);
    let transport = Recorded::default()
        .reply(NPM_PACKUMENT, Reply::Refused(Refusal::OverCap))
        .body(NPM_DOCUMENT, tool_release().to_string())
        .body(NPM_TARBALL, archive);
    let records = prefetch_ok(&out, &transport);
    assert_eq!(records[0]["status"], "fetched", "{}", records[0]);
    assert_eq!(
        transport.calls(),
        [NPM_PACKUMENT, NPM_DOCUMENT, NPM_TARBALL]
    );
    let expected = merged(
        json!({
            "source": "version document",
            "created": null,
            "modified": null,
            "versions_count": null,
            "history": null,
            "time": null,
            "previous": null,
            "maintainers": ["frank", "grace"],
        }),
        tool_release_fields(),
    );
    assert_eq!(
        metadata(&out, "npm/@scope/tool@2.0.0")["registry"],
        expected
    );
}

#[test]
fn a_version_document_of_another_version_fails() {
    let (_root, out) = out_dir(&[npm_entry("@scope/tool", "2.0.0", Some(&integrity(b"x")))]);
    let mut release = tool_release();
    release["version"] = json!("2.0.1");
    let transport = Recorded::default()
        .reply(NPM_PACKUMENT, Reply::Refused(Refusal::OverCap))
        .body(NPM_DOCUMENT, release.to_string());
    let records = prefetch_ok(&out, &transport);
    assert_outcome(
        &out,
        &records[0],
        "failed",
        "version 2.0.0 is not on registry.npmjs.org",
    );
}

#[test]
fn npm_previous_is_left_out_without_a_locked_time() {
    let archive = tool_archive();
    let hash = integrity(&archive);
    let (_root, out) = out_dir(&[npm_entry("@scope/tool", "2.0.0", Some(&hash))]);
    let transport = Recorded::default()
        .body(NPM_PACKUMENT, tool_packument(false))
        .body(NPM_TARBALL, archive);
    prefetch_ok(&out, &transport);
    let registry = metadata(&out, "npm/@scope/tool@2.0.0")["registry"].clone();
    assert_eq!(registry["time"], Value::Null);
    assert!(registry.get("previous").is_none(), "{registry}");
    assert_eq!(registry["versions_count"], 4);
}

#[test]
fn crate_previous_is_left_out_without_a_locked_time() {
    let archive = demo_archive();
    let checksum = sha256(&archive);
    let (_root, out) = out_dir(&[crate_entry("demo", "1.2.3", Some(&checksum))]);
    let mut meta = crate_meta();
    meta["versions"][0]["created_at"] = Value::Null;
    let transport = crate_transport(archive).body(CRATE_API, meta.to_string());
    prefetch_ok(&out, &transport);
    let registry = metadata(&out, "cargo/demo@1.2.3")["registry"].clone();
    assert!(registry.get("previous").is_none(), "{registry}");
}

// --- criterion 2: failed packages -----------------------------------------------------------

#[test]
fn a_checksum_mismatch_fails() {
    let (_root, out) = out_dir(&[crate_entry("demo", "1.2.3", Some(&sha256(b"other")))]);
    let records = prefetch_ok(&out, &crate_transport(demo_archive()));
    assert_outcome(
        &out,
        &records[0],
        "failed",
        "the archive's SHA-256 differs from the Cargo.lock checksum",
    );
}

#[test]
fn an_integrity_mismatch_fails() {
    let (_root, out) = out_dir(&[npm_entry(
        "@scope/tool",
        "2.0.0",
        Some(&integrity(b"other")),
    )]);
    let records = prefetch_ok(&out, &npm_transport(tool_archive()));
    assert_outcome(
        &out,
        &records[0],
        "failed",
        "the archive's SHA-512 differs from the lockfile integrity",
    );
}

#[test]
fn an_integrity_without_sha512_fails() {
    let (_root, out) = out_dir(&[npm_entry("@scope/tool", "2.0.0", Some("sha1-AAAA"))]);
    let transport = npm_transport(tool_archive());
    let records = prefetch_ok(&out, &transport);
    assert_outcome(
        &out,
        &records[0],
        "failed",
        "the lockfile integrity has no sha512 hash",
    );
    assert!(transport.calls().is_empty());
}

#[test]
fn an_unsafe_member_fails() {
    let dotdot = targz(&[
        Member::Dir("package/"),
        Member::File("package/package.json", TOOL_PACKAGE),
        Member::File("package/../evil.js", b"x"),
    ]);
    let link = targz(&[
        Member::Dir("package/"),
        Member::File("package/package.json", TOOL_PACKAGE),
        Member::Symlink("package/link.js", "/etc/passwd"),
    ]);
    for (archive, reason) in [
        (
            dotdot,
            "unsafe archive member \"package/../evil.js\": a '..' or empty component",
        ),
        (link, "unsafe archive member \"package/link.js\": a link"),
    ] {
        let hash = integrity(&archive);
        let (_root, out) = out_dir(&[npm_entry("@scope/tool", "2.0.0", Some(&hash))]);
        let records = prefetch_ok(&out, &npm_transport(archive));
        assert_outcome(&out, &records[0], "failed", reason);
    }
}

/// The manifest of a package whose `postinstall` runs `dist/index.js`.
const DIST_PACKAGE: &[u8] =
    b"{\"name\": \"@scope/tool\", \"scripts\": {\"postinstall\": \"node dist/index.js\"}}\n";
const DIST_INDEX: &[u8] = b"module.exports = require(\"./agent\");\n";

/// An npm tarball laid out as some published packages are: its script under a name with a `.`
/// component, then again under its plain name with `second`, then the manifest.
fn dotted_archive(second: &[u8]) -> Vec<u8> {
    targz(&[
        Member::File("package/./dist/index.js", DIST_INDEX),
        Member::File("package/dist/index.js", second),
        Member::File("package/package.json", DIST_PACKAGE),
    ])
}

#[test]
fn an_archive_with_repeated_dot_paths_is_fetched() {
    let archive = dotted_archive(DIST_INDEX);
    let hash = integrity(&archive);
    let (_root, out) = out_dir(&[npm_entry("@scope/tool", "2.0.0", Some(&hash))]);
    let records = prefetch_ok(&out, &npm_transport(archive));
    assert_eq!(records[0]["status"], "fetched", "{}", records[0]);
    assert_eq!(records[0]["dir"], "npm/@scope/tool@2.0.0");
    let metadata = metadata(&out, "npm/@scope/tool@2.0.0");
    assert_eq!(metadata["found"], json!(["postinstall"]));
    assert_eq!(
        metadata["files"],
        json!([
            listed(1, "package.json", DIST_PACKAGE),
            listed(2, "dist/index.js", DIST_INDEX),
        ])
    );
    assert_files(&out, "npm/@scope/tool@2.0.0", &[DIST_PACKAGE, DIST_INDEX]);

    // The same layout with a second copy that differs.
    let archive = dotted_archive(b"module.exports = require(\"./other\");\n");
    let hash = integrity(&archive);
    let (_root, out) = out_dir(&[npm_entry("@scope/tool", "2.0.0", Some(&hash))]);
    let records = prefetch_ok(&out, &npm_transport(archive));
    assert_outcome(
        &out,
        &records[0],
        "failed",
        "archive member \"package/dist/index.js\" collides with \"dist/index.js\"",
    );
    assert!(!out.join("npm").exists());
}

#[test]
fn an_ambiguous_archive_fails() {
    // A file that is also a directory, in an npm package.
    let package = targz(&[
        Member::Dir("package/"),
        Member::File("package/package.json", TOOL_PACKAGE),
        Member::File("package/scripts/setup.js", TOOL_SETUP),
        Member::File("package/scripts", b"x"),
    ]);
    // Cargo's own marker, in a crate.
    let marked = targz(&[
        Member::Dir("demo-1.2.3/"),
        Member::File("demo-1.2.3/Cargo.toml", DEMO_TOML),
        Member::File("demo-1.2.3/build.rs", DEMO_BUILD),
        Member::File("demo-1.2.3/src/.cargo-ok", b"x"),
    ]);
    let (hash, checksum) = (integrity(&package), sha256(&marked));
    for (entry, transport, reason, ecosystem) in [
        (
            npm_entry("@scope/tool", "2.0.0", Some(&hash)),
            npm_transport(package),
            "ambiguous archive member \"package/scripts\": a path that is both a file and a directory",
            "npm",
        ),
        (
            crate_entry("demo", "1.2.3", Some(&checksum)),
            crate_transport(marked),
            "ambiguous archive member \"demo-1.2.3/src/.cargo-ok\": a name that Cargo keeps for itself",
            "cargo",
        ),
    ] {
        let (_root, out) = out_dir(&[entry]);
        let records = prefetch_ok(&out, &transport);
        assert_outcome(&out, &records[0], "failed", reason);
        assert!(!out.join(ecosystem).exists(), "{ecosystem}");
    }
}

#[test]
fn a_failed_fetch_fails() {
    let archive = demo_archive();
    let checksum = sha256(&archive);
    for (reply, reason) in [
        (
            Reply::Status(404),
            "https://crates.io/api/v1/crates/demo: the response has status 404",
        ),
        (
            Reply::Send,
            "https://crates.io/api/v1/crates/demo: the request failed: connection reset",
        ),
    ] {
        let (_root, out) = out_dir(&[crate_entry("demo", "1.2.3", Some(&checksum))]);
        let transport = crate_transport(archive.clone()).reply(CRATE_API, reply);
        let records = prefetch_ok(&out, &transport);
        assert_outcome(&out, &records[0], "failed", reason);
    }
}

#[test]
fn a_response_that_is_not_json_fails() {
    let archive = demo_archive();
    let (_root, out) = out_dir(&[crate_entry("demo", "1.2.3", Some(&sha256(&archive)))]);
    let transport = crate_transport(archive).body(CRATE_OWNERS, "<html>");
    let records = prefetch_ok(&out, &transport);
    assert_outcome(
        &out,
        &records[0],
        "failed",
        "https://crates.io/api/v1/crates/demo/owners: not JSON",
    );
}

#[test]
fn an_archive_over_its_cap_fails() {
    let archive = demo_archive();
    let (_root, out) = out_dir(&[crate_entry("demo", "1.2.3", Some(&sha256(&archive)))]);
    let transport = crate_transport(archive).reply(CRATE_ARCHIVE, Reply::Refused(Refusal::OverCap));
    let records = prefetch_ok(&out, &transport);
    assert_outcome(
        &out,
        &records[0],
        "failed",
        "https://static.crates.io/crates/demo/demo-1.2.3.crate: refused: the response is over the cap",
    );
}

#[test]
fn an_unbuildable_transport_fails_each_fetch() {
    let (_root, out) = out_dir(&[
        crate_entry("demo", "1.2.3", Some(&sha256(b"x"))),
        npm_entry("@scope/tool", "2.0.0", Some(&integrity(b"x"))),
    ]);
    let transport = Unavailable("no TLS backend".to_owned());
    let records = prefetch_ok(&out, &transport);
    assert_outcome(
        &out,
        &records[0],
        "failed",
        "https://crates.io/api/v1/crates/demo: the transport could not be built: no TLS backend",
    );
    assert_outcome(
        &out,
        &records[1],
        "failed",
        "https://registry.npmjs.org/@scope%2ftool: the transport could not be built: no TLS backend",
    );
}

// --- criterion 3: refused packages ----------------------------------------------------------

/// Runs the tool on one entry through an empty recording transport, and asserts it is refused
/// with `reason` and no request.
fn assert_refused(entry: Value, reason: &str) {
    let (_root, out) = out_dir(&[entry]);
    let transport = Recorded::default();
    let records = prefetch_ok(&out, &transport);
    assert_outcome(&out, &records[0], "refused", reason);
    assert!(transport.calls().is_empty(), "{:?}", transport.calls());
}

#[test]
fn a_non_registry_package_is_refused() {
    let mut entry = crate_entry("demo", "1.2.3", Some("ab"));
    entry["registry"] = json!(false);
    entry["source"] = json!("git+https://example.invalid/demo");
    assert_refused(
        entry,
        "not from the public registry: git+https://example.invalid/demo",
    );
}

#[test]
fn a_bad_crate_name_is_refused() {
    assert_refused(
        crate_entry("../demo", "1.2.3", Some("ab")),
        "the name breaks the crates.io name rule",
    );
}

#[test]
fn a_bad_npm_name_is_refused() {
    for name in [
        "@Scope/tool",
        "../tool",
        ".hidden",
        "@scope/",
        &"a".repeat(215),
    ] {
        assert_refused(
            npm_entry(name, "1.0.0", Some("sha512-AAAA")),
            "the name breaks the npm name rule",
        );
    }
}

#[test]
fn a_bad_version_is_refused() {
    for version in ["../1", "", "1.0 beta", &"1".repeat(65)] {
        assert_refused(
            crate_entry("demo", version, Some("ab")),
            "the version breaks the version rule",
        );
    }
}

#[test]
fn a_crate_without_checksum_is_refused() {
    for checksum in [None, Some("")] {
        assert_refused(
            crate_entry("demo", "1.2.3", checksum),
            "Cargo.lock has no checksum for it",
        );
    }
}

#[test]
fn an_npm_package_without_integrity_is_refused() {
    for hash in [None, Some("")] {
        assert_refused(
            npm_entry("tool", "1.0.0", hash),
            "pnpm-lock.yaml has no integrity for it",
        );
    }
}

#[test]
fn a_refused_entry_does_not_shadow_a_valid_one() {
    let archive = demo_archive();
    let checksum = sha256(&archive);
    let (_root, out) = out_dir(&[
        crate_entry("demo", "1.2.3", None),
        crate_entry("demo", "1.2.3", Some(&checksum)),
        crate_entry("demo", "1.2.3", None),
        crate_entry("demo", "1.2.3", Some(&checksum)),
        crate_entry("demo", "1.2.3", Some(&sha256(b"other"))),
    ]);
    let transport = crate_transport(archive);
    let records = prefetch_ok(&out, &transport);
    let statuses: Vec<&str> = records
        .iter()
        .map(|record| record["status"].as_str().unwrap())
        .collect();
    assert_eq!(
        statuses,
        ["refused", "fetched", "refused", "fetched", "failed"]
    );
    assert_eq!(records[3]["dir"], "cargo/demo@1.2.3");
    assert_eq!(
        records[4]["reason"],
        "another lockfile entry for this version has a different hash"
    );
    // The archive was fetched once, for the first valid entry.
    assert_eq!(transport.calls(), [CRATE_API, CRATE_OWNERS, CRATE_ARCHIVE]);
}

#[test]
fn a_foreign_tarball_is_refused() {
    let hash = integrity(&tool_archive());
    for (tarball, reason) in [
        (
            json!("https://evil.invalid/tool-2.0.0.tgz"),
            "dist.tarball is not on https://registry.npmjs.org/: 'https://evil.invalid/tool-2.0.0.tgz'",
        ),
        (
            json!(null),
            "dist.tarball is not on https://registry.npmjs.org/: None",
        ),
    ] {
        let mut release = tool_release();
        release["dist"]["tarball"] = tarball;
        let (_root, out) = out_dir(&[npm_entry("@scope/tool", "2.0.0", Some(&hash))]);
        let transport = Recorded::default()
            .reply(NPM_PACKUMENT, Reply::Refused(Refusal::OverCap))
            .body(NPM_DOCUMENT, release.to_string());
        let records = prefetch_ok(&out, &transport);
        assert_outcome(&out, &records[0], "refused", reason);
        assert_eq!(transport.calls(), [NPM_PACKUMENT, NPM_DOCUMENT]);
    }
    // A tarball the transport refuses before sending is refused too.
    let (_root, out) = out_dir(&[npm_entry("@scope/tool", "2.0.0", Some(&hash))]);
    let transport = Recorded::default()
        .body(NPM_PACKUMENT, tool_packument(true))
        .reply(NPM_TARBALL, Reply::Refused(Refusal::Host));
    let records = prefetch_ok(&out, &transport);
    assert_outcome(
        &out,
        &records[0],
        "refused",
        &format!("dist.tarball: {NPM_TARBALL}: refused: the host is not allowed"),
    );
}

// --- criterion 4: exit 2 --------------------------------------------------------------------

#[test]
fn bad_arguments_exit_2() {
    let dir = tempfile::tempdir().unwrap();
    for args in [
        &[][..],
        &["--bogus", "x"][..],
        &["--dir", ""][..],
        &["--dir", "a", "--dir", "b"][..],
    ] {
        let ran = run_with(args, dir.path(), &Recorded::default());
        assert!(!ran.ok, "{args:?}");
        assert!(ran.stderr.starts_with("prefetch: "), "{}", ran.stderr);
    }
}

#[test]
fn a_malformed_packages_json_exits_2() {
    let bad_entry = {
        let mut entry = crate_entry("demo", "1.2.3", Some("ab"));
        entry["registry"] = json!("yes");
        json!({ "packages": [entry] }).to_string()
    };
    let missing_hash = {
        let mut entry = npm_entry("tool", "1.0.0", Some("x"));
        entry.as_object_mut().unwrap().remove("checksum");
        json!({ "packages": [entry] }).to_string()
    };
    for text in [
        "not JSON".to_owned(),
        "{\"x\": 1}".to_owned(),
        "[]".to_owned(),
        bad_entry,
        missing_hash,
        json!({"packages": [{"ecosystem": "pip"}]}).to_string(),
    ] {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("packages.json"), &text).unwrap();
        let transport = Recorded::default();
        let ran = run_with(&["--dir", "."], dir.path(), &transport);
        assert!(!ran.ok, "{text}");
        assert!(!dir.path().join("prefetch.json").exists());
        assert!(transport.calls().is_empty());
    }
}

#[test]
fn load_reads_direct_as_a_json_boolean_only() {
    let mut entries = Vec::new();
    for direct in [
        json!(true),
        json!(false),
        json!("yes"),
        json!(1),
        Value::Null,
    ] {
        let mut entry = crate_entry("demo", "1.2.3", Some("ab"));
        entry["direct"] = direct;
        entries.push(entry);
    }
    let mut missing = crate_entry("demo", "1.2.3", Some("ab"));
    missing.as_object_mut().unwrap().remove("direct");
    entries.push(missing);
    let dir = workspace(&entries);
    let loaded = load(&dir.path().join("packages.json"), "packages.json").unwrap();
    let direct: Vec<Option<bool>> = loaded.iter().map(|entry| entry.direct).collect();
    assert_eq!(direct, [Some(true), Some(false), None, None, None, None]);
}

#[test]
fn an_unwritable_output_exits_2() {
    let dir = workspace(&[]);
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o555)).unwrap();
    let ran = run_with(&["--dir", "."], dir.path(), &Recorded::default());
    fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!ran.ok);
    assert!(
        ran.stderr.starts_with("prefetch: cannot write"),
        "{}",
        ran.stderr
    );
}

#[test]
fn a_package_directory_that_cannot_be_created_exits_2() {
    let archive = demo_archive();
    let (_root, out) = out_dir(&[crate_entry("demo", "1.2.3", Some(&sha256(&archive)))]);
    let cargo = out.join("cargo");
    let hooked = cargo.clone();
    let transport = crate_transport(archive).hook(CRATE_ARCHIVE, move || {
        fs::create_dir(&hooked).unwrap();
        fs::set_permissions(&hooked, fs::Permissions::from_mode(0o555)).unwrap();
    });
    let ran = run_with(&["--dir", "out"], out.parent().unwrap(), &transport);
    fs::set_permissions(&cargo, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!ran.ok);
    assert!(!out.join("prefetch.json").exists());
}

#[test]
fn a_failed_rename_removes_the_partial_directory_and_exits_2() {
    let archive = demo_archive();
    let (_root, out) = out_dir(&[crate_entry("demo", "1.2.3", Some(&sha256(&archive)))]);
    let target = out.join("cargo").join("demo@1.2.3");
    let hooked = target.clone();
    let transport = crate_transport(archive).hook(CRATE_ARCHIVE, move || {
        fs::create_dir_all(&hooked).unwrap();
        fs::write(hooked.join("occupied"), "x").unwrap();
    });
    let ran = run_with(&["--dir", "out"], out.parent().unwrap(), &transport);
    assert!(!ran.ok);
    assert!(!out.join("cargo").join(".demo@1.2.3.partial").exists());
    assert!(target.join("occupied").exists());
}

// --- criteria 5 and 6 -----------------------------------------------------------------------

#[test]
fn the_live_transport_is_narrowed_to_the_registries() {
    let transport = live_transport();
    let result = transport.request(Method::Get, "https://api.osv.dev/v1/querybatch", 1024, None);
    assert!(
        matches!(result, Err(TransportError::Refused(Refusal::Host))),
        "{result:?}"
    );
}

#[test]
fn cargo_toml_is_read_without_yq() {
    let archive = open(
        &targz(&[
            Member::Dir("demo-1.0.0/"),
            Member::File(
                "demo-1.0.0/Cargo.toml",
                b"[package]\nname = \"demo\"\nbuild = \"./gen.rs\"\n\n[lib]\nproc_macro = true\n",
            ),
            Member::File("demo-1.0.0/gen.rs", b"fn main() {}\n"),
            Member::File("demo-1.0.0/src/lib.rs", b"pub fn f() {}\n"),
            Member::File("demo-1.0.0/src/a/b.rs", b"\n"),
            Member::File("demo-1.0.0/build.rs", b"fn main() {}\n"),
        ]),
        Some("demo-1.0.0"),
    );
    let selection = crate_selection(&archive).unwrap();
    assert_eq!(selection.found, ["build=gen.rs", "proc-macro"]);
    assert_eq!(
        selection.selected,
        ["Cargo.toml", "gen.rs", "src/lib.rs", "src/a/b.rs"]
    );
    assert!(!selection.undetermined);
    assert_eq!(
        selection.roots,
        HashSet::from(["gen.rs".to_owned(), "src/lib.rs".to_owned()])
    );
}

#[test]
fn an_unreadable_cargo_toml_is_undetermined() {
    for manifest in [
        &b"[package\n"[..],
        &b"[package]\nbuild = 7\n"[..],
        &[0xff, 0xfe][..],
    ] {
        let archive = open(
            &targz(&[
                Member::Dir("demo-1.0.0/"),
                Member::File("demo-1.0.0/Cargo.toml", manifest),
            ]),
            Some("demo-1.0.0"),
        );
        let selection = crate_selection(&archive).unwrap();
        assert!(selection.undetermined, "{manifest:?}");
    }
}

#[test]
fn a_top_level_lib_path_selects_the_whole_archive() {
    let archive = open(
        &targz(&[
            Member::Dir("demo-1.0.0/"),
            Member::File(
                "demo-1.0.0/Cargo.toml",
                b"[package]\nbuild = false\n[lib]\ncrate-type = [\"proc-macro\"]\npath = \"lib.rs\"\n",
            ),
            Member::File("demo-1.0.0/lib.rs", b"\n"),
            Member::File("demo-1.0.0/other/x.rs", b"\n"),
            Member::File("demo-1.0.0/build.rs", b"\n"),
        ]),
        Some("demo-1.0.0"),
    );
    let selection = crate_selection(&archive).unwrap();
    assert_eq!(selection.found, ["proc-macro"]);
    assert_eq!(
        selection.selected,
        ["Cargo.toml", "lib.rs", "build.rs", "other/x.rs"]
    );
}

// --- build time -----------------------------------------------------------------------------

/// The `build_time` of an npm package built from `members` under `package/`.
fn npm_build_time(members: &[(&str, &[u8])]) -> Value {
    let names: Vec<String> = members
        .iter()
        .map(|(name, _)| format!("package/{name}"))
        .collect();
    let mut all = vec![Member::Dir("package/")];
    all.extend(
        names
            .iter()
            .zip(members)
            .map(|(name, (_, data))| Member::File(name, data)),
    );
    let mut archive = open(&targz(&all), None);
    let selection = npm_selection(&archive).unwrap();
    archive.load(&selection.selected).unwrap();
    let copied: Vec<Copied> = selection
        .selected
        .iter()
        .map(|path| (path.clone(), archive.read(path).unwrap().to_vec()))
        .collect();
    build_time(Ecosystem::Npm, &archive, &copied, &selection).unwrap()
}

#[test]
fn a_non_js_install_script_is_partial() {
    let time = npm_build_time(&[
        (
            "package.json",
            b"{\"scripts\": {\"install\": \"sh install.sh\"}}",
        ),
        ("install.sh", b"echo hi\n"),
    ]);
    assert_eq!(time, "partial");
}

#[test]
fn binding_gyp_is_partial() {
    let time = npm_build_time(&[("package.json", b"{}"), ("binding.gyp", b"{}")]);
    assert_eq!(time, "partial");
}

#[test]
fn undetermined_wins_over_partial() {
    let time = npm_build_time(&[
        (
            "package.json",
            b"{\"scripts\": {\"postinstall\": \"sh missing.sh\"}}",
        ),
        ("binding.gyp", b"{}"),
    ]);
    assert_eq!(time, "undetermined");
}

#[test]
fn no_install_code_is_none() {
    let time = npm_build_time(&[("package.json", b"{\"scripts\": {\"test\": \"x\"}}")]);
    assert_eq!(time, "none");
    let time = npm_build_time(&[("package.json", b"{\"scripts\": 7}")]);
    assert_eq!(time, "undetermined");
}

#[test]
fn whitespace_is_python_isspace() {
    for c in [
        '\u{1c}', '\u{1d}', '\u{1e}', '\u{1f}', '\u{85}', '\u{3000}', ' ', '\t',
    ] {
        assert!(py_space(c), "{:?}", c);
    }
    for c in ['\u{200b}', 'a', '_'] {
        assert!(!py_space(c), "{:?}", c);
    }
    for separator in ['\u{1c}', '\u{1f}', '\u{85}', '\u{3000}'] {
        // Written as JSON escapes, since a raw control character is not valid JSON.
        let manifest = json!({"scripts": {"install": format!("node{separator}a.js")}}).to_string();
        let time = npm_build_time(&[("package.json", manifest.as_bytes()), ("a.js", b"x;\n")]);
        assert_eq!(time, json!(["install"]), "{separator:?}");
    }
}

#[test]
fn word_characters_are_python_isalnum() {
    assert!(py_word('\u{e9}'));
    assert!(py_word('_'));
    assert!(py_word('7'));
    assert!(!py_word('\u{345}'));
    assert!(!py_word('\u{24b6}'));
    assert!(!py_word('-'));
    // A combining mark makes a word boundary, so the indirect loader before it is found.
    let archive = open(&targz(&[Member::Dir("package/")]), None);
    let copied = HashSet::new();
    assert!(js_partial("a.js", "eval\u{345}", &copied, &archive).unwrap());
    assert!(js_partial("a.js", "\u{24b6}eval", &copied, &archive).unwrap());
    assert!(!js_partial("a.js", "\u{e9}eval", &copied, &archive).unwrap());
}

// --- the Rust scanner -----------------------------------------------------------------------

/// Whether `text` at `path` is partial with `copied` and the roots `roots`.
fn rust(path: &str, text: &str, copied: &[&str], roots: &[&str]) -> bool {
    let copied: HashSet<&str> = copied.iter().copied().collect();
    let roots: HashSet<String> = roots.iter().map(|root| (*root).to_owned()).collect();
    rust_partial(path, text, &copied, &roots)
}

#[test]
fn rust_include_macros_are_partial() {
    for text in [
        "fn f() { let s = include_str!(\"x\"); }",
        "const B: &[u8] = include_bytes ! (\"x\");",
        "include!(\"gen.rs\");",
    ] {
        assert!(rust("build.rs", text, &[], &["build.rs"]), "{text}");
    }
    for text in [
        "// include!(\"x\")\nfn f() {}",
        "fn f() { let s = \"include!(x)\"; }",
        "fn includes() {} fn f() { includes(); }",
    ] {
        assert!(!rust("build.rs", text, &[], &["build.rs"]), "{text}");
    }
}

#[test]
fn rust_path_attributes_are_partial() {
    for text in [
        "#[path = \"x.rs\"] mod x;",
        "#![cfg_attr(unix, path = \"x\")]",
        "# [ path=\"x.rs\" ] mod x;",
        "#[cfg(unix]",
    ] {
        assert!(rust("src/lib.rs", text, &["src/x.rs"], &[]), "{text}");
    }
    assert!(!rust(
        "src/lib.rs",
        "#[derive(Debug)] struct S { paths: u8 }",
        &[],
        &[]
    ));
}

#[test]
fn rust_mod_in_macro_rules_is_partial() {
    assert!(rust(
        "src/lib.rs",
        "macro_rules! m { () => { mod x; } }",
        &["src/x.rs"],
        &[]
    ));
    assert!(!rust(
        "src/lib.rs",
        "macro_rules! m { () => { modx!(); } }",
        &[],
        &[]
    ));
}

#[test]
fn rust_mod_declarations_resolve_against_the_copied_files() {
    assert!(!rust("src/lib.rs", "mod a;", &["src/a.rs"], &[]));
    assert!(!rust("src/lib.rs", "mod a;", &["src/a/mod.rs"], &[]));
    assert!(rust("src/lib.rs", "mod a;", &[], &[]));
    assert!(!rust("src/foo.rs", "mod bar;", &["src/foo/bar.rs"], &[]));
    assert!(rust("src/foo.rs", "mod bar;", &["src/bar.rs"], &[]));
    assert!(!rust("gen.rs", "mod bar;", &["bar.rs"], &["gen.rs"]));
    assert!(!rust(
        "src/lib.rs",
        "mod outer { mod inner; }",
        &["src/outer/inner.rs"],
        &[]
    ));
    assert!(!rust("src/lib.rs", "mod r#type;", &["src/type.rs"], &[]));
    assert!(rust("src/lib.rs", "mod 1;", &[], &[]));
    assert!(rust("src/lib.rs", "pub(crate) mod", &[], &[]));
}

#[test]
fn rust_unbalanced_braces_are_partial() {
    assert!(rust("build.rs", "fn main() {", &[], &["build.rs"]));
    assert!(rust("build.rs", "}", &[], &["build.rs"]));
    assert!(!rust(
        "build.rs",
        "fn main() { let c = '{'; }",
        &[],
        &["build.rs"]
    ));
    assert!(!rust(
        "build.rs",
        "fn main() { let s = r#\"{\"#; let t = \"}\\\"\"; }",
        &[],
        &["build.rs"]
    ));
    assert!(!rust(
        "build.rs",
        "fn f<'a>(x: &'a str) { /* { /* } */ */ }",
        &[],
        &["build.rs"]
    ));
}

#[test]
fn rust_unterminated_comments_and_literals_are_partial() {
    for text in ["/* /* */", "let s = \"open;", "let s = r#\"open\";"] {
        assert!(strip_rust(text).is_none(), "{text}");
        assert!(rust("build.rs", text, &[], &["build.rs"]), "{text}");
    }
    let stripped: String = strip_rust("a // x\nb /* y */ c 'z' \"w\" br#\"v\"#")
        .unwrap()
        .into_iter()
        .collect();
    assert_eq!(stripped, "a  \nb   c ' ' \"\" \"\"");
}

// --- the JS scanner -------------------------------------------------------------------------

/// The archive the JS scanner tests look files up in.
fn js_archive() -> Archive {
    open(
        &targz(&[
            Member::Dir("package/"),
            Member::File("package/package.json", b"{}"),
            Member::File("package/a.js", b"\n"),
            Member::File("package/b.js", b"\n"),
            Member::File("package/scripts/a.js", b"\n"),
            Member::File("package/scripts/b.js", b"\n"),
            Member::File("package/lib/data.json", b"{}"),
            Member::File("package/Lib.js", b"\n"),
        ]),
        None,
    )
}

/// Whether script `path` with `text` is partial with `copied`.
fn js(path: &str, text: &str, copied: &[&str]) -> bool {
    let copied: HashSet<&str> = copied.iter().copied().collect();
    js_partial(path, text, &copied, &js_archive()).unwrap()
}

#[test]
fn js_indirect_loaders_are_partial() {
    for text in [
        "eval(x)",
        "new Function('x')",
        "createRequire(u)",
        "m._load(x)",
        "x.child_process",
        "vm.run()",
    ] {
        assert!(js("a.js", text, &["a.js"]), "{text}");
    }
    assert!(!js("a.js", "evaluate(); Functions;", &["a.js"]));
}

#[test]
fn js_loaders_must_be_calls_with_one_literal() {
    for text in [
        "require(name)",
        "require (\"./b.js\")",
        "import x from './b.js'",
        "require(`./b.js`)",
        "require('./b' + x)",
    ] {
        assert!(js("a.js", text, &["a.js", "b.js"]), "{text}");
    }
    assert!(!js("a.js", "require( './b.js' )", &["a.js", "b.js"]));
    assert!(!js("a.js", "import('./b')", &["a.js", "b.js"]));
}

#[test]
fn js_literals_resolving_to_uncopied_files_are_partial() {
    let copied = ["a.js"];
    assert!(js("a.js", "x = 'lib/data';", &copied));
    assert!(js("a.js", "x = './b';", &copied));
    assert!(js("a.js", "x = '../lib/data.json';", &copied));
    assert!(js("a.js", "x = './missing';", &copied));
    assert!(!js("a.js", "x = 'plain words';", &copied));
    assert!(!js("a.js", "x = '/abs/path';", &copied));
    assert!(!js("a.js", "x = './b';", &["a.js", "b.js"]));
    // From a script in a directory, a relative literal must resolve to a copied file from both
    // that directory and the package root.
    let nested = ["scripts/a.js", "scripts/b.js"];
    assert!(js("scripts/a.js", "x = './b';", &nested));
    assert!(js("scripts/a.js", "x = '../../outside';", &nested));
    assert!(!js(
        "scripts/a.js",
        "x = './b';",
        &["scripts/a.js", "scripts/b.js", "b.js"]
    ));
    // A literal that matches a file only when case is ignored fails the package.
    let archive = js_archive();
    let copied: HashSet<&str> = copied.into_iter().collect();
    assert!(js_partial("a.js", "x = 'lib.js';", &copied, &archive).is_err());
}

#[test]
fn normpath_follows_posixpath() {
    for (path, expected) in [
        ("", "."),
        ("a/./b/../c", "a/c"),
        ("../x", "../x"),
        ("a/../../x", "../x"),
        ("/../x", "/x"),
        ("//a", "//a"),
        ("///a", "/a"),
        ("a/..", "."),
        ("a//b/", "a/b"),
    ] {
        assert_eq!(normpath(path), expected, "{path:?}");
    }
}

#[test]
fn js_string_follows_the_regex_backtracking() {
    // Each case was checked against python3 on the regex of prefetch.py.
    let cases: [(&str, &[&str]); 5] = [
        ("x = \"ab\\\" + y", &["ab\\"]),
        ("x = \"ab\\\" + \"y\"", &["ab\\\" + "]),
        ("\"\\\"\"", &["\\\""]),
        ("require(\"./a\\\") + \"./evil\"", &["./a\\\") + "]),
        ("\"\" + \"x\"", &[" + "]),
    ];
    for (text, expected) in cases {
        assert_eq!(js_strings(text), expected, "{text:?}");
    }
    let long = format!("'{}'", "a".repeat(513));
    assert!(js_strings(&long).is_empty());
    let longest = format!("'{}'", "a".repeat(512));
    assert_eq!(js_strings(&longest), ["a".repeat(512)]);
    assert!(js_strings("'a\nb'").is_empty());
    assert_eq!(js_strings("`a` 'b'"), ["a", "b"]);
}

// --- the registries -------------------------------------------------------------------------

#[test]
fn quote_percent_encodes_as_python() {
    assert_eq!(quote("a b/\u{e9}~_.-Z9"), "a%20b%2F%C3%A9~_.-Z9");
    assert_eq!(quote("1.0.0+build"), "1.0.0%2Bbuild");
}

#[test]
fn scalar_truncates_strings_and_drops_containers() {
    let long = json!("x".repeat(600));
    assert_eq!(scalar(Some(&long)).as_str().unwrap().chars().count(), 500);
    assert_eq!(
        scalar_cut(Some(&long), 1000)
            .as_str()
            .unwrap()
            .chars()
            .count(),
        600
    );
    let accented = json!("\u{e9}".repeat(600));
    assert_eq!(
        scalar(Some(&accented)).as_str().unwrap().chars().count(),
        500
    );
    assert_eq!(scalar(Some(&json!(5))), json!(5));
    assert_eq!(scalar(Some(&json!(true))), json!(true));
    assert_eq!(scalar(Some(&json!({"a": 1}))), Value::Null);
    assert_eq!(scalar(Some(&json!([1]))), Value::Null);
    assert_eq!(scalar(None), Value::Null);
}

#[test]
fn versions_that_are_not_an_object_read_as_empty() {
    for text in [
        "{\"versions\": [1, 2], \"time\": {}}",
        "{\"versions\": \"x\", \"time\": {}}",
        "{\"versions\": null, \"time\": {}}",
    ] {
        let packument = parse_packument("u", text.as_bytes()).unwrap();
        assert!(packument.versions.is_empty(), "{text}");
        assert!(packument.rest.contains_key("time"), "{text}");
    }
    let packument = parse_packument("u", b"[1, {\"versions\": {}}]").unwrap();
    assert!(packument.versions.is_empty() && packument.rest.is_empty());
    assert!(parse_packument("u", b"{\"versions\": ").is_err());
}

#[test]
fn a_duplicate_version_key_keeps_its_first_place_and_last_value() {
    let text = "{\"versions\": {\"1.0.0\": {\"a\": 1}, \"2.0.0\": {}, \"1.0.0\": {\"a\": 2}}, \
                \"time\": 1, \"time\": 2}";
    let packument = parse_packument("u", text.as_bytes()).unwrap();
    assert_eq!(
        packument.versions,
        vec![
            ("1.0.0".to_owned(), json!({"a": 2})),
            ("2.0.0".to_owned(), json!({})),
        ]
    );
    assert_eq!(packument.rest["time"], 2);
}

#[test]
fn history_ties_keep_the_registry_order() {
    let items = vec![("a", "1"), ("b", "1"), ("c", "2"), ("d", "")];
    let sorted = newest(items, |(_, time)| (*time).to_owned());
    assert_eq!(sorted, [("c", "2"), ("a", "1"), ("b", "1"), ("d", "")]);
    let many: Vec<usize> = (0..30).collect();
    assert_eq!(newest(many, |_| String::new()), (0..20).collect::<Vec<_>>());
    assert_eq!(
        first_max([("a", 1), ("b", 2), ("c", 2)], |(_, n)| *n),
        Some(("b", 2))
    );
}

// --- the package entries and the stale output -----------------------------------------------

/// An entry of `ecosystem` with the given fields.
fn entry(
    ecosystem: Ecosystem,
    name: &str,
    version: &str,
    registry: bool,
    hash: Option<&str>,
) -> Entry {
    Entry {
        ecosystem,
        lockfile: "lock".to_owned(),
        name: name.to_owned(),
        version: version.to_owned(),
        source: "s".repeat(600),
        registry,
        checksum: hash.map(str::to_owned),
        integrity: hash.map(str::to_owned),
        direct: None,
    }
}

#[test]
fn refusal_gives_the_first_reason_in_order() {
    let not_registry = refusal(&entry(Ecosystem::Cargo, "../x", "", false, None)).unwrap();
    assert_eq!(
        not_registry,
        format!("not from the public registry: {}", "s".repeat(500))
    );
    assert_eq!(
        refusal(&entry(Ecosystem::Cargo, "../x", "", true, None)).as_deref(),
        Some("the name breaks the crates.io name rule")
    );
    assert_eq!(
        refusal(&entry(Ecosystem::Cargo, "x", "", true, None)).as_deref(),
        Some("Cargo.lock has no checksum for it")
    );
    assert_eq!(
        refusal(&entry(Ecosystem::Npm, "X", "", true, None)).as_deref(),
        Some("the name breaks the npm name rule")
    );
    assert_eq!(
        refusal(&entry(Ecosystem::Npm, "x", "", true, None)).as_deref(),
        Some("pnpm-lock.yaml has no integrity for it")
    );
    assert_eq!(
        refusal(&entry(Ecosystem::Npm, "x", "", true, Some("h"))).as_deref(),
        Some("the version breaks the version rule")
    );
    assert_eq!(
        refusal(&entry(
            Ecosystem::Npm,
            "@a/b.c_d~e-f",
            "1.0.0-rc.1+b",
            true,
            Some("h")
        )),
        None
    );
    assert_eq!(
        refusal(&entry(
            Ecosystem::Cargo,
            &"a".repeat(64),
            "1",
            true,
            Some("h")
        )),
        None
    );
    assert_eq!(
        refusal(&entry(
            Ecosystem::Cargo,
            &"a".repeat(65),
            "1",
            true,
            Some("h")
        ))
        .as_deref(),
        Some("the name breaks the crates.io name rule")
    );
}

#[test]
fn the_stale_output_is_removed_without_following_symlinks() {
    let root = tempfile::tempdir().unwrap();
    let outside = root.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("kept"), "x").unwrap();
    let out = root.path().join("out");
    fs::create_dir(&out).unwrap();
    std::os::unix::fs::symlink(&outside, out.join("cargo")).unwrap();
    fs::create_dir_all(out.join("npm").join("x@1")).unwrap();
    fs::write(out.join("prefetch.json"), "{}").unwrap();
    let ran = run_with(&["--dir", "out/"], root.path(), &Recorded::default());
    assert!(ran.ok, "{}", ran.stderr);
    assert_eq!(ran.stdout, "no packages.json\n");
    for stale in ["cargo", "npm", "prefetch.json"] {
        assert!(fs::symlink_metadata(out.join(stale)).is_err(), "{stale}");
    }
    assert!(outside.join("kept").exists());
    // `remove` leaves a missing path alone.
    remove(&out.join("missing")).unwrap();
}

#[test]
fn an_empty_packages_list_writes_an_empty_record() {
    let dir = workspace(&[]);
    let ran = run_with(&["--dir", "."], dir.path(), &Recorded::default());
    assert!(ran.ok, "{}", ran.stderr);
    assert_eq!(
        ran.stdout,
        "0 fetched, 0 refused, 0 failed: ./prefetch.json\n"
    );
    assert_eq!(
        fs::read_to_string(dir.path().join("prefetch.json")).unwrap(),
        "{\n  \"packages\": []\n}\n"
    );
}

// --- the packed archive ---------------------------------------------------------------------

#[test]
fn the_archive_is_fetched_under_the_packed_limit() {
    let limit = 512 * 1024 * 1024;
    let archive = demo_archive();
    let (_root, out) = out_dir(&[crate_entry("demo", "1.2.3", Some(&sha256(&archive)))]);
    let transport = crate_transport(archive);
    let records = prefetch_ok(&out, &transport);
    assert_eq!(records[0]["status"], "fetched", "{}", records[0]);
    assert_eq!(transport.cap(CRATE_ARCHIVE), Some(limit));
    let archive = tool_archive();
    let (_root, out) = out_dir(&[npm_entry(
        "@scope/tool",
        "2.0.0",
        Some(&integrity(&archive)),
    )]);
    let transport = npm_transport(archive);
    let records = prefetch_ok(&out, &transport);
    assert_eq!(records[0]["status"], "fetched", "{}", records[0]);
    assert_eq!(transport.cap(NPM_TARBALL), Some(limit));
}

#[test]
fn the_packed_archive_leaves_no_file() {
    let fetched = demo_archive();
    let unsafe_archive = targz(&[
        Member::Dir("demo-1.2.3/"),
        Member::File("demo-1.2.3/Cargo.toml", DEMO_TOML),
        Member::Symlink("demo-1.2.3/link", "/etc/passwd"),
    ]);
    for (archive, checksum, status) in [
        (fetched.clone(), sha256(&fetched), "fetched"),
        (fetched.clone(), sha256(b"other"), "failed"),
        (unsafe_archive.clone(), sha256(&unsafe_archive), "failed"),
    ] {
        let (_root, out) = out_dir(&[crate_entry("demo", "1.2.3", Some(&checksum))]);
        // The file is unlinked before the download starts.
        let watched = out.clone();
        let transport = crate_transport(archive).hook(CRATE_ARCHIVE, move || {
            assert_no_packed_archive(&watched);
        });
        let records = prefetch_ok(&out, &transport);
        assert_eq!(records[0]["status"], status, "{}", records[0]);
        assert_eq!(
            transport.calls().last().map(String::as_str),
            Some(CRATE_ARCHIVE)
        );
        assert_no_packed_archive(&out);
    }
}

#[test]
fn a_leftover_packed_archive_is_not_followed() {
    let archive = demo_archive();
    let (root, out) = out_dir(&[crate_entry("demo", "1.2.3", Some(&sha256(&archive)))]);
    let outside = root.path().join("outside");
    fs::write(&outside, "kept").unwrap();
    std::os::unix::fs::symlink(&outside, out.join(".archive.partial")).unwrap();
    let records = prefetch_ok(&out, &crate_transport(archive));
    assert_eq!(records[0]["status"], "fetched", "{}", records[0]);
    assert_eq!(fs::read_to_string(&outside).unwrap(), "kept");
    assert_no_packed_archive(&out);
}

#[test]
fn the_packed_file_is_private_unlinked_and_new() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join(".archive.partial");
    let file = packed_file(&path).unwrap();
    assert_eq!(file.metadata().unwrap().permissions().mode() & 0o777, 0o600);
    assert!(fs::symlink_metadata(&path).is_err());
    fs::write(&path, "x").unwrap();
    let error = packed_file(&path).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(fs::read_to_string(&path).unwrap(), "x");
}
