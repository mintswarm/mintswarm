//! The vendored OTLP protos: the pinned tag, the exact file set with each file's SHA-256, and
//! the fetcher's offline refusals.
//!
//! The vendored tree is the directory that holds the fetcher, the `--vendor-script` file, so no
//! path to it is written here.
//!
//! The fetcher cases run copies of the `--vendor-script` file in scratch directories under the
//! system's temporary directory, after checking that the file parses. Every proxy variable points
//! at a loopback listener the case holds: a fetcher that tried to fetch never leaves the machine,
//! and its connection to the listener fails the case, so a refusal is told apart from a fetch
//! that failed.

use std::collections::BTreeMap;
use std::fs;
use std::io::ErrorKind;
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use mintswarm_domain::digest::sha256_hex;

/// The pinned OTLP proto release.
pub const TAG: &str = "v1.10.0";

/// Every vendored file in the vendored tree, relative to it, with its SHA-256,
/// as upstream release v1.10.0 has it.
pub const FILES: &[(&str, &str)] = &[
    (
        "LICENSE",
        "c71d239df91726fc519c6eb72d318ec65820627232b2f796219e87dcf35d0ab4",
    ),
    (
        "proto/collector/logs/v1/logs_service.proto",
        "0252687fc8f59d139ced709d383e83678e9bd4957bdbe76077242f1c32363fa5",
    ),
    (
        "proto/collector/metrics/v1/metrics_service.proto",
        "2bb3c6adee5f7609c8a32c5e4b1ec57057320015e298e9cf136699a42abc24d7",
    ),
    (
        "proto/collector/trace/v1/trace_service.proto",
        "03c8cc4e3e101087d884392d6eda32152ad5cd696e6344f50deaa59804a75c7a",
    ),
    (
        "proto/common/v1/common.proto",
        "833db934b8b08be193940aa412f26a9ed8c564dfa8ea3517dc583f5064142731",
    ),
    (
        "proto/logs/v1/logs.proto",
        "6b2e1eba0c01ae2da47927c63eabfaf3f151ee7ad846f2cdf3b2b71fb61004fe",
    ),
    (
        "proto/metrics/v1/metrics.proto",
        "d0a53dda45ad100edbf25675f5b339ce8bf689bdc51816f8cf19b0d51464e1a4",
    ),
    (
        "proto/resource/v1/resource.proto",
        "e0a7cdc0ffcfeffaa2606e8611839735ebffaa2d6acdf33e9356f2c48ae692d3",
    ),
    (
        "proto/trace/v1/trace.proto",
        "c3fb1385c90b8bc08a2a462e28b5d0c422c7b524a839f75f75e3cd9f64f36956",
    ),
];

/// The files at the top of the vendored tree that are the repository's own, not
/// vendored; every other file anywhere under it must be in [`FILES`].
pub const NOT_VENDORED: &[&str] = &[".gitattributes", "VENDOR", "vendor.py"];

/// The proxy variables a fetcher case points at its listener.
const PROXIES: [&str; 6] = [
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "ALL_PROXY",
    "all_proxy",
];

/// How long a fetcher case may run before it is stopped and fails.
const CASE_TIMEOUT: Duration = Duration::from_secs(60);

/// How often a running case's listener and exit are polled.
const POLL: Duration = Duration::from_millis(10);

/// Checks that the script parses, without running it or writing a bytecode cache.
const PARSE: &str = "import sys; compile(open(sys.argv[1], 'rb').read(), sys.argv[1], 'exec')";

/// Every regular file under `dir`, recursively, or the problem reading it.
fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), String> {
    let entries = fs::read_dir(dir).map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
    for entry in entries {
        let entry = entry.map_err(|e| format!("cannot read {}: {e}", dir.display()))?;
        let kind = entry
            .file_type()
            .map_err(|e| format!("cannot read {}: {e}", entry.path().display()))?;
        if kind.is_dir() {
            walk(&entry.path(), out)?;
        } else if kind.is_file() {
            out.push(entry.path());
        }
    }
    Ok(())
}

/// The value of VENDOR's `name` line.
fn vendor_value(text: &str, name: &str) -> Option<String> {
    text.lines()
        .filter(|line| !line.starts_with('#'))
        .find_map(|line| {
            let (key, value) = line.split_once(' ').unwrap_or((line, ""));
            (key == name).then(|| value.trim().to_owned())
        })
}

/// The vendored tree: the directory that holds the fetcher `script`.
pub fn tree_of(script: &Path) -> &Path {
    match script.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir,
        _ => Path::new("."),
    }
}

/// Checks that the vendored tree `dir` holds exactly `files` with their SHA-256 values, besides
/// [`NOT_VENDORED`] at its top, and that its `VENDOR` records `tag` and a hash.
pub fn check_set(dir: &Path, tag: &str, files: &[(&str, &str)]) -> Vec<String> {
    let mut problems = Vec::new();
    let vendor = dir.join("VENDOR");
    match fs::read_to_string(&vendor) {
        Ok(text) => {
            let recorded = vendor_value(&text, "tag");
            if recorded.as_deref() != Some(tag) {
                problems.push(format!(
                    "{}: records tag {}, not the pinned {tag}",
                    vendor.display(),
                    recorded.as_deref().unwrap_or("none")
                ));
            }
            let digest = vendor_value(&text, "sha256").unwrap_or_default();
            if digest.len() != 64
                || !digest
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            {
                problems.push(format!(
                    "{}: the sha256 line is not 64 lowercase hex digits",
                    vendor.display()
                ));
            }
        }
        Err(e) => problems.push(format!("cannot read {}: {e}", vendor.display())),
    }
    let mut paths = Vec::new();
    if let Err(problem) = walk(dir, &mut paths) {
        problems.push(problem);
        return problems;
    }
    let mut actual = BTreeMap::new();
    for path in paths {
        let Ok(relative) = path.strip_prefix(dir) else {
            continue;
        };
        let Some(name) = relative.to_str() else {
            problems.push(format!("{}: the name is not UTF-8", path.display()));
            continue;
        };
        let name = name.replace(std::path::MAIN_SEPARATOR, "/");
        if !name.contains('/') && NOT_VENDORED.contains(&name.as_str()) {
            continue;
        }
        match fs::read(&path) {
            Ok(bytes) => {
                actual.insert(name, sha256_hex(&bytes));
            }
            Err(e) => problems.push(format!("cannot read {}: {e}", path.display())),
        }
    }
    for (name, digest) in files {
        match actual.remove(*name) {
            None => problems.push(format!(
                "{}: a pinned vendored file is missing",
                dir.join(name).display()
            )),
            Some(found) if found != *digest => problems.push(format!(
                "{}: has sha256 {found}, not the pinned {digest}",
                dir.join(name).display()
            )),
            Some(_) => {}
        }
    }
    for name in actual.keys() {
        problems.push(format!(
            "{}: not in the pinned vendored set",
            dir.join(name).display()
        ));
    }
    problems
}

/// One fetcher case: its name, the VENDOR it runs beside, and the fetcher's arguments.
struct Case {
    name: &'static str,
    vendor: String,
    args: &'static [&'static str],
}

/// A scratch directory that is removed when dropped.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Tells apart the scratch directories of one process's runs.
static RUN: AtomicU32 = AtomicU32::new(0);

/// Accepts and drops every connection waiting on `listener`, and returns how many there were.
fn drain(listener: &TcpListener) -> usize {
    let mut count = 0;
    loop {
        match listener.accept() {
            Ok(_) => count += 1,
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(_) => return count,
        }
    }
}

/// Runs a copy of `script` as `vendor.py` beside a VENDOR holding `case.vendor`, in a fresh
/// scratch directory, with the proxy variables pointing at a loopback listener. Returns the
/// problem when it does not exit 1, connects to the listener, leaves anything but `VENDOR` and
/// `vendor.py` behind, or runs past [`CASE_TIMEOUT`].
fn run_case(script: &Path, case: &Case) -> Result<(), String> {
    let run = RUN.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "mintswarm-xtask-{}-{run}-{}",
        std::process::id(),
        case.name
    ));
    let shown = dir.display().to_string();
    let at = |e: std::io::Error| format!("fetcher case {}: {shown}: {e}", case.name);
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(at)?;
    }
    fs::create_dir_all(&dir).map_err(at)?;
    let scratch = Scratch(dir);
    fs::copy(script, scratch.0.join("vendor.py")).map_err(|e| {
        format!(
            "fetcher case {}: cannot copy {}: {e}",
            case.name,
            script.display()
        )
    })?;
    fs::write(scratch.0.join("VENDOR"), &case.vendor).map_err(at)?;
    let listener = TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.set_nonblocking(true).map(|()| l))
        .map_err(|e| format!("fetcher case {}: cannot listen on loopback: {e}", case.name))?;
    let proxy = format!(
        "http://127.0.0.1:{}",
        listener
            .local_addr()
            .map_err(|e| format!("fetcher case {}: {e}", case.name))?
            .port()
    );
    let mut command = Command::new("python3");
    command
        .arg("-I")
        .arg("vendor.py")
        .args(case.args)
        .current_dir(&scratch.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .env_remove("NO_PROXY")
        .env_remove("no_proxy");
    for name in PROXIES {
        command.env(name, &proxy);
    }
    let mut child = command
        .spawn()
        .map_err(|e| format!("fetcher case {}: cannot run python3: {e}", case.name))?;
    let started = Instant::now();
    let mut connections = 0;
    let mut timed_out = false;
    let status = loop {
        connections += drain(&listener);
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if started.elapsed() > CASE_TIMEOUT => {
                let _ = child.kill();
                timed_out = true;
                break child.wait().ok();
            }
            Ok(None) => std::thread::sleep(POLL),
            Err(e) => return Err(format!("fetcher case {}: {e}", case.name)),
        }
    };
    connections += drain(&listener);
    let mut names: Vec<String> = fs::read_dir(&scratch.0)
        .map_err(at)?
        .filter_map(Result::ok)
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    let mut problems = Vec::new();
    if timed_out {
        problems.push(format!("runs past {} seconds", CASE_TIMEOUT.as_secs()));
    } else if let Some(status) = status.filter(|s| s.code() != Some(1)) {
        problems.push(format!("exits with {status}, not 1"));
    }
    if connections > 0 {
        problems.push(format!(
            "tried the network: {connections} connections to the proxy"
        ));
    }
    if names != ["VENDOR", "vendor.py"] {
        problems.push(format!("leaves {names:?}, not only VENDOR and vendor.py"));
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "fetcher case {} ({}): {}",
            case.name,
            script.display(),
            problems.join("; ")
        ))
    }
}

/// The problem when `script` does not parse as Python.
fn parses(script: &Path) -> Result<(), String> {
    let status = Command::new("python3")
        .args(["-I", "-c", PARSE])
        .arg(script)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| format!("{}: cannot run python3: {e}", script.display()))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("{}: the fetcher does not parse", script.display()))
    }
}

/// Runs the fetcher `script`'s offline refusal cases: without a recorded hash it refuses to
/// fetch, and with one it refuses `--record-first-hash`. Returns the problem when the script
/// does not parse, and otherwise a problem per failed case.
pub fn run_fetcher_cases(script: &Path) -> Vec<String> {
    if let Err(problem) = parses(script) {
        return vec![problem];
    }
    let cases = [
        Case {
            name: "no-hash",
            vendor: format!("tag {TAG}\nsha256\n"),
            args: &[],
        },
        Case {
            name: "recorded",
            vendor: format!("tag {TAG}\nsha256 {}\n", "0".repeat(64)),
            args: &["--record-first-hash"],
        },
    ];
    cases
        .iter()
        .filter_map(|case| run_case(script, case).err())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A vendored tree in a temporary directory, and its two-file table.
    fn tree(tag: &str) -> (tempfile::TempDir, Vec<(&'static str, String)>) {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        fs::create_dir_all(dir.join("proto/v1")).unwrap();
        fs::write(
            dir.join("VENDOR"),
            format!("# pin\ntag {tag}\nsha256 {}\n", "a".repeat(64)),
        )
        .unwrap();
        fs::write(dir.join("vendor.py"), "").unwrap();
        fs::write(dir.join(".gitattributes"), "").unwrap();
        let mut table = Vec::new();
        for name in ["LICENSE", "proto/v1/a.proto"] {
            let text = format!("{name}\n");
            fs::write(dir.join(name), &text).unwrap();
            table.push((name, sha256_hex(text.as_bytes())));
        }
        (root, table)
    }

    fn table<'a>(files: &'a [(&'static str, String)]) -> Vec<(&'static str, &'a str)> {
        files.iter().map(|(n, d)| (*n, d.as_str())).collect()
    }

    #[test]
    fn a_clean_tree_passes() {
        let (root, files) = tree("v1");
        assert_eq!(
            check_set(root.path(), "v1", &table(&files)),
            Vec::<String>::new()
        );
    }

    #[test]
    fn an_unmatched_tag_fails() {
        let (root, files) = tree("v2");
        let problems = check_set(root.path(), "v1", &table(&files));
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("v2"));
    }

    #[test]
    fn a_bad_recorded_hash_fails() {
        let (root, files) = tree("v1");
        fs::write(
            root.path().join("VENDOR"),
            format!("tag v1\nsha256 {}\n", "A".repeat(64)),
        )
        .unwrap();
        assert_eq!(check_set(root.path(), "v1", &table(&files)).len(), 1);
    }

    #[test]
    fn a_changed_extra_or_missing_file_fails() {
        let (root, files) = tree("v1");
        let dir = root.path();
        fs::write(dir.join("LICENSE"), "changed\n").unwrap();
        fs::write(dir.join("proto/v1/b.proto"), "").unwrap();
        fs::remove_file(dir.join("proto/v1/a.proto")).unwrap();
        let problems = check_set(root.path(), "v1", &table(&files));
        assert_eq!(problems.len(), 3, "{problems:?}");
        assert!(problems[0].contains("LICENSE") && problems[0].contains("not the pinned"));
        assert!(problems[1].contains("a.proto") && problems[1].contains("missing"));
        assert!(problems[2].contains("b.proto") && problems[2].contains("not in the pinned"));
    }

    #[test]
    fn a_not_vendored_name_below_the_top_is_vendored() {
        let (root, files) = tree("v1");
        fs::write(root.path().join("proto/VENDOR"), "").unwrap();
        assert_eq!(check_set(root.path(), "v1", &table(&files)).len(), 1);
    }

    #[test]
    fn the_tree_is_the_fetcher_directory() {
        assert_eq!(tree_of(Path::new("a/b/vendor.py")), Path::new("a/b"));
        assert_eq!(tree_of(Path::new("vendor.py")), Path::new("."));
    }

    fn script(text: &str) -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("stub.py");
        fs::write(&path, text).unwrap();
        (dir, path)
    }

    #[test]
    fn a_refusing_fetcher_passes() {
        let (_dir, path) = script("import sys\nsys.exit(1)\n");
        assert_eq!(run_fetcher_cases(&path), Vec::<String>::new());
    }

    #[test]
    fn a_fetcher_that_succeeds_or_writes_fails_both_cases() {
        let (_dir, path) = script("open('fetched', 'w').close()\n");
        let problems = run_fetcher_cases(&path);
        assert_eq!(problems.len(), 2, "{problems:?}");
        assert!(problems[0].contains("no-hash") && problems[0].contains("not 1"));
        assert!(problems[1].contains("recorded") && problems[1].contains("fetched"));
    }

    #[test]
    fn a_fetcher_sees_only_the_loopback_proxy() {
        let (_dir, path) = script(
            "import os, sys\n\
             names = ['HTTPS_PROXY', 'https_proxy', 'HTTP_PROXY', 'http_proxy', 'ALL_PROXY', 'all_proxy']\n\
             values = {os.environ.get(p) for p in names}\n\
             ok = len(values) == 1 and values.pop().startswith('http://127.0.0.1:')\n\
             ok = ok and 'NO_PROXY' not in os.environ and 'no_proxy' not in os.environ\n\
             sys.exit(1 if ok else 0)\n",
        );
        assert_eq!(run_fetcher_cases(&path), Vec::<String>::new());
    }

    #[test]
    fn a_fetcher_that_tries_to_fetch_fails_both_cases() {
        let (_dir, path) = script(
            "import sys, urllib.request\n\
             try:\n    \
                 urllib.request.urlopen('https://example.invalid/x', timeout=10)\n\
             except OSError:\n    \
                 sys.exit(1)\n",
        );
        let problems = run_fetcher_cases(&path);
        assert_eq!(problems.len(), 2, "{problems:?}");
        for (problem, name) in problems.iter().zip(["no-hash", "recorded"]) {
            assert!(
                problem.contains(name) && problem.contains("tried the network"),
                "{problem}"
            );
        }
    }

    #[test]
    fn a_fetcher_that_does_not_parse_fails() {
        let (_dir, path) = script("import sys\nx(\nsys.exit(1)\n");
        let problems = run_fetcher_cases(&path);
        assert_eq!(problems.len(), 1, "{problems:?}");
        assert!(problems[0].contains("does not parse"), "{problems:?}");
    }
}
