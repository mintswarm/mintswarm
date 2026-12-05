//! `ort-fetch`: pyke's static onnxruntime archive for the host, fetched once into the
//! directory the cargo config's `ORT_LIB_LOCATION` names.
//!
//! The archives, their URLs and their SHA-256 values are `ort.tsv`, copied verbatim from the
//! `build/download/dist.tsv` of the ort-sys release the workspace locks. The task writes only
//! under `build/ort/` of the config's root: it refuses a config whose `ORT_LIB_LOCATION` is not
//! [`LOCATION`], relative to that root. It downloads the archive into `build/ort/`, checks it,
//! unpacks it into a scratch directory there and renames that to the version's directory, whose
//! `.fetched` marker names the target and hash; a later run that finds the marker makes no
//! request.

use std::fs;
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};

use crate::fetch::{self, Transport};

/// The onnxruntime release the pinned archives build.
pub const VERSION: &str = "1.28.0";

/// `ORT_LIB_LOCATION` as the cargo config must give it, relative to the config's root.
pub const LOCATION: &str = "build/ort/1.28.0";

/// The pinned archives: ort-sys's `dist.tsv` rows for the supported hosts.
const DIST: &str = include_str!("ort.tsv");

/// The marker file in the version's directory that names the unpacked archive.
const MARKER: &str = ".fetched";

/// The LZMA2 dictionary size pyke's archives are written with (64 MiB).
const DICT_SIZE: u32 = 1 << 26;

/// One pinned archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Dist {
    pub target: String,
    pub feature_set: String,
    pub url: String,
    pub sha256: String,
}

/// The rows of a `dist.tsv`, under its header line.
fn parse(text: &str) -> Result<Vec<Dist>, String> {
    let mut lines = text.lines();
    if lines.next() != Some("target\tfeature_set\turl\tsha256_hash") {
        return Err("ort.tsv: the header line is not target, feature_set, url, sha256_hash".into());
    }
    lines
        .enumerate()
        .map(
            |(index, line)| match line.split('\t').collect::<Vec<_>>()[..] {
                [target, feature_set, url, sha256] => Ok(Dist {
                    target: target.to_owned(),
                    feature_set: feature_set.to_owned(),
                    url: url.to_owned(),
                    sha256: sha256.to_owned(),
                }),
                _ => Err(format!("ort.tsv line {}: not four columns", index + 2)),
            },
        )
        .collect()
}

/// The target triple of the host this task was built for, when ort-sys's dist has a static
/// archive for it.
fn host_target() -> Option<&'static str> {
    if cfg!(all(target_arch = "x86_64", target_os = "linux")) {
        Some("x86_64-unknown-linux-gnu")
    } else if cfg!(all(target_arch = "aarch64", target_os = "linux")) {
        Some("aarch64-unknown-linux-gnu")
    } else if cfg!(all(target_arch = "aarch64", target_os = "macos")) {
        Some("aarch64-apple-darwin")
    } else {
        None
    }
}

/// The root the cargo config at `config` resolves relative values against (the parent of its
/// `.cargo` directory), once its `ORT_LIB_LOCATION` is checked to be [`LOCATION`].
fn root(config: &Path) -> Result<PathBuf, String> {
    let shown = config.display();
    let dir = config
        .parent()
        .filter(|dir| dir.file_name().is_some_and(|name| name == ".cargo"))
        .ok_or_else(|| format!("{shown}: not a cargo config in a .cargo directory"))?;
    let text = fs::read_to_string(config).map_err(|e| format!("cannot read {shown}: {e}"))?;
    let table: toml::Table = text
        .parse()
        .map_err(|e| format!("{shown}: not a TOML document: {e}"))?;
    let entry = table
        .get("env")
        .and_then(|env| env.get("ORT_LIB_LOCATION"))
        .and_then(toml::Value::as_table)
        .ok_or_else(|| format!("{shown}: [env] has no ORT_LIB_LOCATION table"))?;
    let value = entry.get("value").and_then(toml::Value::as_str);
    let relative = entry.get("relative").and_then(toml::Value::as_bool);
    if value != Some(LOCATION) || relative != Some(true) {
        return Err(format!(
            "{shown}: ORT_LIB_LOCATION must be {{ value = \"{LOCATION}\", relative = true }}"
        ));
    }
    Ok(dir.parent().unwrap_or(Path::new("")).to_owned())
}

/// Fetches and unpacks the host's archive under the root of the cargo config at `config`.
pub fn run(config: &Path, transport: &dyn Transport) -> Result<(), String> {
    let root = root(config)?;
    let target = host_target().ok_or_else(|| {
        "this host has no pinned onnxruntime archive (x86_64 or aarch64 Linux, aarch64 macOS)"
            .to_owned()
    })?;
    let dists = parse(DIST)?;
    let dist = dists
        .iter()
        .find(|dist| dist.target == target)
        .ok_or_else(|| format!("ort.tsv has no row for {target}"))?;
    fetch(&root, dist, transport)
}

/// Makes `root/LOCATION` hold `dist` unpacked, fetching it only when its marker is absent or
/// names another archive.
fn fetch(root: &Path, dist: &Dist, transport: &dyn Transport) -> Result<(), String> {
    let ort = root.join("build/ort");
    let version_dir = root.join(LOCATION);
    let marker = format!("{}\t{}\n", dist.target, dist.sha256);
    if fs::read_to_string(version_dir.join(MARKER)).is_ok_and(|found| found == marker) {
        println!(
            "{} already holds onnxruntime {VERSION} for {} ({})",
            version_dir.display(),
            dist.target,
            dist.feature_set
        );
        return Ok(());
    }
    let archive = fetch::fetch_verified(
        transport,
        &dist.url,
        &dist.sha256,
        &ort,
        &format!("{}.tar.lzma2", dist.target),
    )?;
    let scratch = ort.join(format!(".tmp-{}", std::process::id()));
    let result = unpack(&archive, &scratch).and_then(|()| {
        fs::write(scratch.join(MARKER), &marker)
            .map_err(|e| format!("cannot write the marker in {}: {e}", scratch.display()))?;
        if version_dir.exists() {
            fs::remove_dir_all(&version_dir)
                .map_err(|e| format!("cannot replace {}: {e}", version_dir.display()))?;
        }
        fs::rename(&scratch, &version_dir)
            .map_err(|e| format!("cannot move the archive to {}: {e}", version_dir.display()))
    });
    if result.is_err() {
        let _ = fs::remove_dir_all(&scratch);
    }
    let _ = fs::remove_file(&archive);
    result?;
    println!(
        "{} holds onnxruntime {VERSION} for {} ({})",
        version_dir.display(),
        dist.target,
        dist.feature_set
    );
    Ok(())
}

/// Unpacks the `.tar.lzma2` at `archive` into the new directory `into`, refusing an entry that
/// would land outside it.
fn unpack(archive: &Path, into: &Path) -> Result<(), String> {
    let shown = archive.display();
    if into.exists() {
        fs::remove_dir_all(into).map_err(|e| format!("cannot clear {}: {e}", into.display()))?;
    }
    fs::create_dir_all(into).map_err(|e| format!("cannot create {}: {e}", into.display()))?;
    let file = fs::File::open(archive).map_err(|e| format!("cannot open {shown}: {e}"))?;
    let reader = lzma_rust2::Lzma2Reader::new(BufReader::new(file), DICT_SIZE, None);
    let mut tar = tar::Archive::new(reader);
    let entries = tar.entries().map_err(|e| unreadable(archive, &e))?;
    for entry in entries {
        let mut entry = entry.map_err(|e| unreadable(archive, &e))?;
        if !entry.unpack_in(into).map_err(|e| unreadable(archive, &e))? {
            return Err(format!(
                "{shown}: an entry's path leaves the archive's root"
            ));
        }
    }
    Ok(())
}

fn unreadable(archive: &Path, error: &io::Error) -> String {
    format!("cannot unpack {}: {error}", archive.display())
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use lzma_rust2::{Lzma2Options, Lzma2Writer};
    use sha2::{Digest, Sha256};

    use super::*;
    use crate::fetch::fake::FakeTransport;
    use crate::fetch::{hex, is_sha256};

    const URL: &str = "https://example.test/ort.tar.lzma2";

    const CONFIG: &str = "[env]\n\
        ORT_LIB_LOCATION = { value = \"build/ort/1.28.0\", relative = true, force = true }\n";

    /// A `.tar.lzma2` holding `files`, as pyke's archives are laid out.
    fn archive(files: &[(&str, &[u8])]) -> Vec<u8> {
        let mut builder = tar::Builder::new(Vec::new());
        for (path, body) in files {
            let mut header = tar::Header::new_ustar();
            header.set_size(body.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, path, *body).unwrap();
        }
        let tar = builder.into_inner().unwrap();
        let mut writer = Lzma2Writer::new(Vec::new(), Lzma2Options::with_preset(1));
        writer.write_all(&tar).unwrap();
        writer.finish().unwrap()
    }

    fn dist(body: &[u8]) -> Dist {
        Dist {
            target: "test-target".into(),
            feature_set: "none".into(),
            url: URL.into(),
            sha256: hex(&Sha256::digest(body)),
        }
    }

    /// Every file under `dir`, relative to it.
    fn files(dir: &Path) -> Vec<String> {
        fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    walk(base, &path, out);
                } else {
                    let relative = path.strip_prefix(base).unwrap();
                    out.push(relative.to_string_lossy().replace('\\', "/"));
                }
            }
        }
        let mut out = Vec::new();
        walk(dir, dir, &mut out);
        out.sort();
        out
    }

    fn scratch_root() -> tempfile::TempDir {
        let scratch = tempfile::tempdir().unwrap();
        fs::create_dir(scratch.path().join(".cargo")).unwrap();
        fs::write(scratch.path().join(".cargo/config.toml"), CONFIG).unwrap();
        scratch
    }

    #[test]
    fn the_pinned_rows_parse_and_name_the_version() {
        let dists = parse(DIST).unwrap();
        let targets: Vec<&str> = dists.iter().map(|d| d.target.as_str()).collect();
        assert_eq!(
            targets,
            [
                "aarch64-apple-darwin",
                "aarch64-unknown-linux-gnu",
                "x86_64-unknown-linux-gnu"
            ]
        );
        for dist in &dists {
            assert!(is_sha256(&dist.sha256), "{dist:?}");
            assert!(dist.url.contains(&format!("/ms@{VERSION}/")), "{dist:?}");
        }
        assert!(LOCATION.ends_with(VERSION));
    }

    #[test]
    fn the_happy_path_writes_only_under_build_ort() {
        let scratch = scratch_root();
        let body = archive(&[
            ("libonnxruntime.a", b"lib"),
            ("include/onnxruntime_c_api.h", b"header"),
        ]);
        let transport = FakeTransport::new(&[(URL, &body)]);
        fetch(scratch.path(), &dist(&body), &transport).unwrap();
        assert_eq!(
            files(scratch.path()),
            [
                ".cargo/config.toml",
                "build/ort/1.28.0/.fetched",
                "build/ort/1.28.0/include/onnxruntime_c_api.h",
                "build/ort/1.28.0/libonnxruntime.a",
            ]
        );
        assert_eq!(
            fs::read(scratch.path().join("build/ort/1.28.0/libonnxruntime.a")).unwrap(),
            b"lib"
        );
    }

    #[test]
    fn a_present_archive_makes_no_request() {
        let scratch = scratch_root();
        let body = archive(&[("libonnxruntime.a", b"lib")]);
        let transport = FakeTransport::new(&[(URL, &body)]);
        fetch(scratch.path(), &dist(&body), &transport).unwrap();
        let again = FakeTransport::new(&[]);
        fetch(scratch.path(), &dist(&body), &again).unwrap();
        assert!(again.requests.borrow().is_empty());
    }

    #[test]
    fn a_hash_mismatch_is_refused_and_writes_nothing() {
        let scratch = scratch_root();
        let before = files(scratch.path());
        let body = archive(&[("libonnxruntime.a", b"lib")]);
        let tampered = archive(&[("libonnxruntime.a", b"evil")]);
        let transport = FakeTransport::new(&[(URL, &tampered)]);
        let error = fetch(scratch.path(), &dist(&body), &transport).unwrap_err();
        assert!(error.contains("differs"), "{error}");
        assert_eq!(files(scratch.path()), before);
    }

    #[test]
    fn a_location_outside_build_is_refused_before_any_request() {
        for config in [
            "[env]\nORT_LIB_LOCATION = { value = \"../ort\", relative = true }\n",
            "[env]\nORT_LIB_LOCATION = { value = \"build/ort/1.28.0\" }\n",
            "[env]\nORT_LIB_LOCATION = \"build/ort/1.28.0\"\n",
            "[build]\n",
        ] {
            let scratch = scratch_root();
            let path = scratch.path().join(".cargo/config.toml");
            fs::write(&path, config).unwrap();
            let transport = FakeTransport::new(&[]);
            assert!(run(&path, &transport).is_err(), "{config}");
            assert!(transport.requests.borrow().is_empty());
            assert!(!scratch.path().join("build").exists());
        }
    }

    #[test]
    fn the_root_is_the_parent_of_the_cargo_directory() {
        let scratch = scratch_root();
        let path = scratch.path().join(".cargo/config.toml");
        assert_eq!(root(&path).unwrap(), scratch.path());
        let elsewhere = scratch.path().join("config.toml");
        fs::write(&elsewhere, CONFIG).unwrap();
        assert!(root(&elsewhere).is_err());
    }
}
