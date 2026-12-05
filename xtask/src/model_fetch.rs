//! `model-fetch`: the files a model pins file names, fetched once into
//! `DIR/models/<pins file stem>/` and checked against their recorded SHA-256 values.
//!
//! A pins file is a tab-separated table with the header `file`, `url`, `sha256`: one row for
//! each file, whose URL is a Hugging Face `resolve` URL at a fixed commit. A file already present
//! with its pinned hash is not fetched again.
//!
//! An empty hash is refused, unless the run records first hashes (`--record`). Such a run
//! fetches only the rows without a hash. It reads the commit-pinned tree listing of each
//! directory those rows name first, so a file the listing stores in LFS is fetched against the
//! listing's `lfs.oid` (the file's SHA-256) and refused when it differs. A file outside LFS is
//! recorded as fetched, because Hugging Face publishes only its git blob SHA-1. The pins file is
//! rewritten only once every file is in place.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::Value;

use crate::fetch::{self, Transport};

/// The header line of a pins file.
const HEADER: &str = "file\turl\tsha256";

/// One pinned file.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Pin {
    file: String,
    url: String,
    sha256: String,
}

/// Where a Hugging Face `resolve` URL points: the listing of its directory, and its path in the
/// repository.
#[derive(Debug, PartialEq, Eq)]
struct Resolved {
    listing: String,
    path: String,
}

/// The rows of a pins file.
fn parse(text: &str, shown: &str) -> Result<Vec<Pin>, String> {
    let mut lines = text.lines();
    if lines.next() != Some(HEADER) {
        return Err(format!("{shown}: the header line is not file, url, sha256"));
    }
    lines
        .enumerate()
        .map(
            |(index, line)| match line.split('\t').collect::<Vec<_>>()[..] {
                [file, url, sha256]
                    if !file.is_empty() && !file.contains(['/', '\\']) && file != ".." =>
                {
                    Ok(Pin {
                        file: file.to_owned(),
                        url: url.to_owned(),
                        sha256: sha256.to_owned(),
                    })
                }
                _ => Err(format!(
                    "{shown} line {}: not a file name, a URL and a hash",
                    index + 2
                )),
            },
        )
        .collect()
}

/// The pins file's text for `pins`.
fn render(pins: &[Pin]) -> String {
    let mut text = format!("{HEADER}\n");
    for pin in pins {
        text.push_str(&format!("{}\t{}\t{}\n", pin.file, pin.url, pin.sha256));
    }
    text
}

/// The tree listing and repository path of a `https://huggingface.co/<owner>/<repo>/resolve/
/// <commit>/<path>` URL.
fn resolve(url: &str) -> Result<Resolved, String> {
    let rest = url
        .strip_prefix("https://huggingface.co/")
        .ok_or_else(|| format!("{url}: not a huggingface.co URL"))?;
    let parts: Vec<&str> = rest.splitn(5, '/').collect();
    let [owner, repo, "resolve", commit, path] = parts[..] else {
        return Err(format!("{url}: not a resolve URL at a commit"));
    };
    if commit.len() != 40 || !commit.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(format!("{url}: does not name a full commit hash"));
    }
    let dir = path.rsplit_once('/').map(|(dir, _)| dir);
    let mut listing = format!("https://huggingface.co/api/models/{owner}/{repo}/tree/{commit}");
    if let Some(dir) = dir {
        listing.push('/');
        listing.push_str(dir);
    }
    Ok(Resolved {
        listing,
        path: path.to_owned(),
    })
}

/// The `lfs.oid` of each LFS file a tree listing holds, and `None` for each other file, by path.
fn listing_entries(body: &[u8], url: &str) -> Result<BTreeMap<String, Option<String>>, String> {
    let entries: Value =
        serde_json::from_slice(body).map_err(|e| format!("{url}: not a JSON listing: {e}"))?;
    let entries = entries
        .as_array()
        .ok_or_else(|| format!("{url}: the listing is not an array"))?;
    let mut found = BTreeMap::new();
    for entry in entries {
        if entry.get("type").and_then(Value::as_str) != Some("file") {
            continue;
        }
        let path = entry
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("{url}: a listed file has no path"))?;
        let oid = match entry.get("lfs") {
            None | Some(Value::Null) => None,
            Some(lfs) => Some(
                lfs.get("oid")
                    .and_then(Value::as_str)
                    .filter(|oid| fetch::is_sha256(oid))
                    .ok_or_else(|| format!("{url}: {path}'s lfs.oid is not a SHA-256"))?
                    .to_owned(),
            ),
        };
        found.insert(path.to_owned(), oid);
    }
    Ok(found)
}

/// Fetches the files `pins_file` names into `dir/models/<stem>/`, recording the empty hashes
/// first when `record` is set.
pub fn run(
    pins_file: &Path,
    dir: &Path,
    record: bool,
    transport: &dyn Transport,
) -> Result<(), String> {
    let shown = pins_file.display().to_string();
    let text = fs::read_to_string(pins_file).map_err(|e| format!("cannot read {shown}: {e}"))?;
    let mut pins = parse(&text, &shown)?;
    let stem = pins_file
        .file_stem()
        .and_then(|stem| stem.to_str())
        .ok_or_else(|| format!("{shown}: no file stem"))?;
    let model_dir = dir.join("models").join(stem);
    let unrecorded: Vec<usize> = (0..pins.len())
        .filter(|&i| pins[i].sha256.is_empty())
        .collect();
    if !unrecorded.is_empty() && !record {
        return Err(format!(
            "{shown}: no SHA-256 is recorded for {}; record it with --record",
            unrecorded
                .iter()
                .map(|&i| pins[i].file.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if record {
        record_hashes(&mut pins, &unrecorded, &model_dir, transport)?;
    } else {
        for pin in &pins {
            fetch_pinned(pin, &model_dir, transport)?;
        }
    }
    if !unrecorded.is_empty() {
        fs::write(pins_file, render(&pins)).map_err(|e| format!("cannot write {shown}: {e}"))?;
        println!("recorded {} hashes in {shown}", unrecorded.len());
    }
    Ok(())
}

/// Fetches `pin` into `model_dir` unless it is already there with its pinned hash.
fn fetch_pinned(pin: &Pin, model_dir: &Path, transport: &dyn Transport) -> Result<(), String> {
    let path = model_dir.join(&pin.file);
    if fetch::file_sha256(&path).is_ok_and(|hash| hash == pin.sha256) {
        println!("{} is present", path.display());
        return Ok(());
    }
    fetch::fetch_verified(transport, &pin.url, &pin.sha256, model_dir, &pin.file)?;
    println!("fetched {}", path.display());
    Ok(())
}

/// Fetches the rows at `unrecorded`, checking each LFS file against its tree listing, and fills
/// in their hashes.
fn record_hashes(
    pins: &mut [Pin],
    unrecorded: &[usize],
    model_dir: &Path,
    transport: &dyn Transport,
) -> Result<(), String> {
    let mut listings: BTreeMap<String, BTreeMap<String, Option<String>>> = BTreeMap::new();
    let mut resolved = Vec::new();
    for &i in unrecorded {
        let target = resolve(&pins[i].url)?;
        if !listings.contains_key(&target.listing) {
            let body = fetch::get_bytes(transport, &target.listing)?;
            let entries = listing_entries(&body, &target.listing)?;
            listings.insert(target.listing.clone(), entries);
        }
        resolved.push((i, target));
    }
    for (i, target) in resolved {
        let pin = &pins[i];
        let lfs = listings
            .get(&target.listing)
            .and_then(|entries| entries.get(&target.path))
            .ok_or_else(|| format!("{}: {} is not in its tree listing", pin.url, target.path))?;
        let hash = match lfs {
            Some(oid) => {
                fetch::fetch_verified(transport, &pin.url, oid, model_dir, &pin.file)?;
                oid.clone()
            }
            None => fetch::fetch_recording(transport, &pin.url, model_dir, &pin.file)?.1,
        };
        println!("{}\t{hash}", pin.file);
        pins[i].sha256 = hash;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use sha2::{Digest, Sha256};

    use super::*;
    use crate::fetch::fake::FakeTransport;
    use crate::fetch::hex;

    const COMMIT: &str = "ea104dacec62c0de699686887e3f920caeb4f3e3";

    fn url(path: &str) -> String {
        format!("https://huggingface.co/o/m/resolve/{COMMIT}/{path}")
    }

    fn listing(dir: &str) -> String {
        let mut url = format!("https://huggingface.co/api/models/o/m/tree/{COMMIT}");
        if !dir.is_empty() {
            url.push('/');
            url.push_str(dir);
        }
        url
    }

    fn sha(bytes: &[u8]) -> String {
        hex(&Sha256::digest(bytes))
    }

    /// A pins file for `model.onnx` (in LFS under `onnx/`) and `config.json` (in git), with
    /// the given hashes, in a scratch directory.
    fn scratch(model_hash: &str, config_hash: &str) -> (tempfile::TempDir, std::path::PathBuf) {
        let scratch = tempfile::tempdir().unwrap();
        let pins = scratch.path().join("small.tsv");
        let text = render(&[
            Pin {
                file: "model.onnx".into(),
                url: url("onnx/model.onnx"),
                sha256: model_hash.into(),
            },
            Pin {
                file: "config.json".into(),
                url: url("config.json"),
                sha256: config_hash.into(),
            },
        ]);
        fs::write(&pins, text).unwrap();
        (scratch, pins)
    }

    fn listings(model_oid: &str) -> (String, String) {
        let top = serde_json::json!([
            {"type": "directory", "path": "onnx", "oid": "x", "size": 0},
            {"type": "file", "path": "config.json", "oid": "0123", "size": 6},
        ]);
        let onnx = serde_json::json!([
            {"type": "file", "path": "onnx/model.onnx", "oid": "4567", "size": 5,
             "lfs": {"oid": model_oid, "size": 5, "pointerSize": 134}},
        ]);
        (top.to_string(), onnx.to_string())
    }

    fn transport(model_oid: &str) -> FakeTransport {
        let (top, onnx) = listings(model_oid);
        FakeTransport::new(&[
            (&url("onnx/model.onnx"), b"model"),
            (&url("config.json"), b"config"),
            (&listing(""), top.as_bytes()),
            (&listing("onnx"), onnx.as_bytes()),
        ])
    }

    #[test]
    fn resolve_urls_map_to_their_listing() {
        assert_eq!(
            resolve(&url("onnx/model.onnx")).unwrap(),
            Resolved {
                listing: listing("onnx"),
                path: "onnx/model.onnx".into()
            }
        );
        assert_eq!(resolve(&url("config.json")).unwrap().listing, listing(""));
        assert!(resolve("https://huggingface.co/o/m/resolve/main/config.json").is_err());
        assert!(resolve("https://example.test/o/m/resolve/x/config.json").is_err());
    }

    #[test]
    fn pinned_files_land_under_the_stem_and_are_skipped_when_present() {
        let (scratch, pins) = scratch(&sha(b"model"), &sha(b"config"));
        let transport = transport(&sha(b"model"));
        run(&pins, scratch.path(), false, &transport).unwrap();
        let model_dir = scratch.path().join("models/small");
        assert_eq!(fs::read(model_dir.join("model.onnx")).unwrap(), b"model");
        assert_eq!(fs::read(model_dir.join("config.json")).unwrap(), b"config");
        let again = FakeTransport::new(&[]);
        run(&pins, scratch.path(), false, &again).unwrap();
        assert!(again.requests.borrow().is_empty());
    }

    #[test]
    fn a_mismatch_is_refused() {
        let (scratch, pins) = scratch(&sha(b"other"), &sha(b"config"));
        let error = run(&pins, scratch.path(), false, &transport(&sha(b"model"))).unwrap_err();
        assert!(error.contains("differs"), "{error}");
        assert!(!scratch.path().join("models/small/model.onnx").exists());
    }

    #[test]
    fn an_empty_hash_needs_record() {
        let (scratch, pins) = scratch(&sha(b"model"), "");
        let transport = transport(&sha(b"model"));
        let error = run(&pins, scratch.path(), false, &transport).unwrap_err();
        assert!(error.contains("config.json"), "{error}");
        assert!(transport.requests.borrow().is_empty());
    }

    #[test]
    fn a_record_run_checks_lfs_files_against_the_listing() {
        let (scratch, pins) = scratch("", "");
        let transport = transport(&sha(b"model"));
        run(&pins, scratch.path(), true, &transport).unwrap();
        let recorded = parse(&fs::read_to_string(&pins).unwrap(), "pins").unwrap();
        assert_eq!(recorded[0].sha256, sha(b"model"));
        assert_eq!(recorded[1].sha256, sha(b"config"));
        let again = FakeTransport::new(&[]);
        run(&pins, scratch.path(), false, &again).unwrap();
        assert!(again.requests.borrow().is_empty());
    }

    #[test]
    fn a_record_run_fetches_only_the_empty_rows() {
        let (scratch, pins) = scratch(&sha(b"model"), "");
        let transport = transport(&sha(b"model"));
        run(&pins, scratch.path(), true, &transport).unwrap();
        let requests = transport.requests.borrow();
        assert_eq!(*requests, [listing(""), url("config.json")]);
    }

    #[test]
    fn a_record_run_refuses_another_lfs_oid_and_keeps_the_pins_file() {
        let (scratch, pins) = scratch("", "");
        let before = fs::read_to_string(&pins).unwrap();
        let error = run(&pins, scratch.path(), true, &transport(&sha(b"other"))).unwrap_err();
        assert!(error.contains("differs"), "{error}");
        assert_eq!(fs::read_to_string(&pins).unwrap(), before);
        assert!(!scratch.path().join("models/small/model.onnx").exists());
    }

    #[test]
    fn a_file_name_with_a_path_is_refused() {
        let text = format!("{HEADER}\n../x\t{}\t\n", url("x"));
        assert!(parse(&text, "pins").is_err());
    }
}
