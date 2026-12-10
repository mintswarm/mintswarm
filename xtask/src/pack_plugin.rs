//! `pack plugin`: the plugin archive, `build/dist/mintswarm-session-plugin.tar.xz`, and its
//! `.sha256`, packed from the session plugin's files at HEAD and its built bundles.
//!
//! The plugin's files, every file under [`PACKAGE`] in HEAD's tree with its mode, and the
//! repository's marketplace, [`MARKETPLACE`], are read from git at HEAD; the bundles
//! ([`BUNDLES`]) are read from the working tree, where `pnpm --dir mcp build` writes them, and a
//! missing one is an error. HEAD's commit time is every entry's mtime. The marketplace must list
//! exactly one plugin, [`PLUGIN`], whose `source` the archive sets to `./mintswarm-session`.
//! Every check is made before anything is written, and the task writes nothing outside
//! `build/dist/`.
//!
//! The archive holds, in this order: `LICENSE.md`, `.claude-plugin/`,
//! `.claude-plugin/marketplace.json` and `mintswarm-session/`, then, sorted by path, the plugin's
//! files under `mintswarm-session/` and the bundles at their `build/mcp/` paths under it, where
//! the plugin's launcher, its hook module and `tool job-agent` look for them. Owners, modes and
//! compression are those of `pack tooling` ([`crate::pack`]), so the bytes are reproducible for
//! a given HEAD and set of bundles.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use sha2::{Digest, Sha256};

use crate::pack::{LICENSE, OUTPUT_DIR, contents, git, head, header, text, tree, write_file, xz};

/// The archive's file name.
pub const ARCHIVE: &str = "mintswarm-session-plugin.tar.xz";

/// The session plugin's package, whose files at HEAD the archive holds.
pub const PACKAGE: &str = "mcp/packages/session-plugin/";

/// The repository's marketplace, which the archive holds with its plugin's source rewritten.
pub const MARKETPLACE: &str = ".claude-plugin/marketplace.json";

/// The one plugin the marketplace lists.
pub const PLUGIN: &str = "mintswarm-session";

/// The bundles the archive holds, read from the working tree at these paths and packed at the
/// same paths under the plugin's directory.
pub const BUNDLES: [&str; 3] = [
    "build/mcp/session-mcp/index.mjs",
    "build/mcp/session-plugin/listener.mjs",
    "build/mcp/job-mcp/index.mjs",
];

/// HEAD's commit time, every entry's mtime.
fn commit_time(root: &Path, commit: &str) -> Result<u64, String> {
    let mtime = text(
        git(root, &["show", "-s", "--format=%ct", commit], &[])?,
        "the commit time",
    )?;
    mtime
        .trim()
        .parse()
        .map_err(|_| format!("the commit time `{}` is not a number", mtime.trim()))
}

/// The plugin's files at `commit`, by their path under the plugin's directory, each with its tar
/// mode and contents. A file whose git mode is neither `100644` nor `100755` is an error.
fn package_files(root: &Path, commit: &str) -> Result<BTreeMap<String, (u32, Vec<u8>)>, String> {
    let mut sources = Vec::new();
    let mut modes = Vec::new();
    for (path, mode) in tree(root, commit)? {
        if !path.starts_with(PACKAGE) {
            continue;
        }
        let mode = match mode.as_str() {
            "100644" => 0o644,
            "100755" => 0o755,
            _ => return Err(format!("`{path}` has git mode {mode}, not a regular file")),
        };
        sources.push(path);
        modes.push(mode);
    }
    if sources.is_empty() {
        return Err(format!("HEAD has no file under {PACKAGE}"));
    }
    let paths: Vec<&str> = sources.iter().map(String::as_str).collect();
    let blobs = contents(root, commit, &paths)?;
    Ok(sources
        .iter()
        .zip(modes)
        .zip(blobs)
        .map(|((source, mode), blob)| (source[PACKAGE.len()..].to_owned(), (mode, blob)))
        .collect())
}

/// The bundles, read from the working tree under `root`, by path. A missing one is named.
fn bundles(root: &Path) -> Result<Vec<(&'static str, Vec<u8>)>, String> {
    BUNDLES
        .iter()
        .map(|path| {
            fs::read(root.join(path))
                .map(|bytes| (*path, bytes))
                .map_err(|error| {
                    format!("cannot read the bundle {path}: {error}; run pnpm --dir mcp build")
                })
        })
        .collect()
}

/// The marketplace `text` with its one plugin, [`PLUGIN`], sourced from `./mintswarm-session`.
/// A marketplace that lists any other plugins is an error.
fn marketplace(text: &[u8]) -> Result<Vec<u8>, String> {
    let mut value: serde_json::Value =
        serde_json::from_slice(text).map_err(|error| format!("{MARKETPLACE}: {error}"))?;
    let plugins = value
        .get_mut("plugins")
        .and_then(serde_json::Value::as_array_mut)
        .ok_or_else(|| format!("{MARKETPLACE} has no plugins list"))?;
    let [plugin] = plugins.as_mut_slice() else {
        return Err(format!(
            "{MARKETPLACE} lists {} plugins, not only {PLUGIN}",
            plugins.len()
        ));
    };
    let plugin = plugin
        .as_object_mut()
        .ok_or_else(|| format!("{MARKETPLACE}'s plugin is not an object"))?;
    if plugin.get("name").and_then(serde_json::Value::as_str) != Some(PLUGIN) {
        return Err(format!("{MARKETPLACE}'s one plugin is not {PLUGIN}"));
    }
    plugin.insert("source".into(), format!("./{PLUGIN}").into());
    let mut bytes = serde_json::to_vec_pretty(&value)
        .map_err(|error| format!("cannot write {MARKETPLACE}: {error}"))?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// The uncompressed tar: the licence, the marketplace, then the plugin's directory with `files`,
/// sorted by path.
fn tar_bytes(
    license: &[u8],
    marketplace: &[u8],
    files: &BTreeMap<String, (u32, Vec<u8>)>,
    mtime: u64,
) -> Result<Vec<u8>, String> {
    let io = |error: std::io::Error| format!("cannot write the tar: {error}");
    let mut builder = tar::Builder::new(Vec::new());
    let mut append = |name: &str, mode: u32, data: Option<&[u8]>| {
        let (entry_type, data) = match data {
            Some(data) => (tar::EntryType::Regular, data),
            None => (tar::EntryType::Directory, &[][..]),
        };
        let mut entry = header(entry_type, mode, data.len() as u64, mtime);
        builder.append_data(&mut entry, name, data).map_err(io)
    };
    append(LICENSE, 0o644, Some(license))?;
    append(".claude-plugin/", 0o755, None)?;
    append(MARKETPLACE, 0o644, Some(marketplace))?;
    append(&format!("{PLUGIN}/"), 0o755, None)?;
    for (path, (mode, data)) in files {
        append(&format!("{PLUGIN}/{path}"), *mode, Some(data))?;
    }
    builder.into_inner().map_err(io)
}

/// Packs the plugin archive of the repository at `root` from HEAD and the built bundles, and
/// writes it and its `.sha256` under `root`'s [`OUTPUT_DIR`].
pub fn plugin(root: &Path) -> Result<(), String> {
    let commit = head(root)?;
    let commit = commit.as_str();
    let mtime = commit_time(root, commit)?;
    let mut files = package_files(root, commit)?;
    for (path, bytes) in bundles(root)? {
        if files.insert(path.to_owned(), (0o644, bytes)).is_some() {
            return Err(format!("{PACKAGE}{path} is tracked, where the bundle goes"));
        }
    }
    let fixed = contents(root, commit, &[LICENSE, MARKETPLACE])?;
    let rewritten = marketplace(&fixed[1])?;
    let archive = xz(&tar_bytes(&fixed[0], &rewritten, &files, mtime)?)?;
    let digest: String = Sha256::digest(&archive)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let dir = root.join(OUTPUT_DIR);
    fs::create_dir_all(&dir).map_err(|error| format!("cannot create {OUTPUT_DIR}: {error}"))?;
    write_file(&dir, ARCHIVE, &archive)?;
    write_file(
        &dir,
        &format!("{ARCHIVE}.sha256"),
        format!("{digest}  {ARCHIVE}\n").as_bytes(),
    )?;
    println!(
        "packed {} files into {OUTPUT_DIR}/{ARCHIVE}",
        files.len() + 2
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;
    use std::path::PathBuf;

    use super::*;
    use crate::pack::git_command;

    /// Runs git with `args` in `root`, which must succeed.
    fn run(root: &Path, args: &[&str]) -> String {
        let output = git_command(root).args(args).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    const MARKETPLACE_TEXT: &str = r#"{
  "name": "mintswarm",
  "owner": { "name": "mintswarm" },
  "plugins": [
    { "name": "mintswarm-session", "source": "./mcp/packages/session-plugin", "description": "d" }
  ]
}
"#;

    /// Writes `body` to `root/path`, making its directories.
    fn put(root: &Path, path: &str, body: &str) {
        let path = root.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
    }

    /// Commits the licence, the marketplace and everything under `mcp/`, never `build/`.
    fn commit(root: &Path, message: &str) {
        run(
            root,
            &["add", "--all", "--", "LICENSE.md", ".claude-plugin", "mcp"],
        );
        run(
            root,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "commit",
                "-q",
                "-m",
                message,
            ],
        );
    }

    /// A committed repository with a plugin package, a file outside it, and stub bundles in the
    /// working tree.
    fn repository() -> tempfile::TempDir {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path();
        for (path, body) in [
            ("LICENSE.md", "licence\n"),
            (MARKETPLACE, MARKETPLACE_TEXT),
            (
                "mcp/packages/session-plugin/.claude-plugin/plugin.json",
                "{}\n",
            ),
            ("mcp/packages/session-plugin/launch.mjs", "launch\n"),
            ("mcp/packages/session-plugin/hooks/session.ts", "session\n"),
            ("mcp/packages/session-plugin/run.sh", "#!/bin/sh\n"),
            ("mcp/packages/other/index.ts", "other\n"),
        ] {
            put(root, path, body);
        }
        fs::set_permissions(
            root.join("mcp/packages/session-plugin/run.sh"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        run(root, &["init", "-q"]);
        commit(root, "fixture");
        for path in BUNDLES {
            put(root, path, &format!("bundle {path}\n"));
        }
        scratch
    }

    fn archive(root: &Path) -> Vec<u8> {
        fs::read(root.join(OUTPUT_DIR).join(ARCHIVE)).unwrap()
    }

    /// Every file under `dir`, `.git` left out, relative to `dir`, sorted.
    fn files_under(dir: &Path) -> Vec<PathBuf> {
        fn walk(base: &Path, dir: &Path, found: &mut Vec<PathBuf>) {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.file_name().is_some_and(|name| name == ".git") {
                    continue;
                }
                if path.is_dir() {
                    walk(base, &path, found);
                } else {
                    found.push(path.strip_prefix(base).unwrap().to_owned());
                }
            }
        }
        let mut found = Vec::new();
        walk(dir, dir, &mut found);
        found.sort();
        found
    }

    /// The archive's entries: name, mode and contents.
    fn entries(root: &Path) -> Vec<(String, u32, String)> {
        let mtime: u64 = run(root, &["show", "-s", "--format=%ct", "HEAD"])
            .trim()
            .parse()
            .unwrap();
        let bytes = archive(root);
        let mut tar = tar::Archive::new(lzma_rust2::XzReader::new(bytes.as_slice(), false));
        let mut found = Vec::new();
        for entry in tar.entries().unwrap() {
            let mut entry = entry.unwrap();
            let header = entry.header().clone();
            let name = entry.path().unwrap().to_string_lossy().into_owned();
            assert_eq!(header.mtime().unwrap(), mtime, "{name}");
            assert_eq!(header.uid().unwrap(), 0, "{name}");
            assert_eq!(header.gid().unwrap(), 0, "{name}");
            let mut body = String::new();
            entry.read_to_string(&mut body).unwrap();
            found.push((name, header.mode().unwrap(), body));
        }
        found
    }

    #[test]
    fn the_archive_holds_the_plugin_its_bundles_and_the_rewritten_marketplace() {
        let scratch = repository();
        let root = scratch.path();
        plugin(root).unwrap();
        let found = entries(root);
        let names: Vec<(&str, u32)> = found
            .iter()
            .map(|(name, mode, _)| (name.as_str(), *mode))
            .collect();
        assert_eq!(
            names,
            [
                ("LICENSE.md", 0o644),
                (".claude-plugin/", 0o755),
                (".claude-plugin/marketplace.json", 0o644),
                ("mintswarm-session/", 0o755),
                ("mintswarm-session/.claude-plugin/plugin.json", 0o644),
                ("mintswarm-session/build/mcp/job-mcp/index.mjs", 0o644),
                ("mintswarm-session/build/mcp/session-mcp/index.mjs", 0o644),
                (
                    "mintswarm-session/build/mcp/session-plugin/listener.mjs",
                    0o644
                ),
                ("mintswarm-session/hooks/session.ts", 0o644),
                ("mintswarm-session/launch.mjs", 0o644),
                ("mintswarm-session/run.sh", 0o755),
            ]
        );
        let body = |name: &str| {
            found
                .iter()
                .find(|(found, _, _)| found == name)
                .map(|(_, _, body)| body.clone())
                .unwrap()
        };
        for path in BUNDLES {
            assert_eq!(
                body(&format!("mintswarm-session/{path}")),
                format!("bundle {path}\n")
            );
        }
        let market: serde_json::Value =
            serde_json::from_str(&body(".claude-plugin/marketplace.json")).unwrap();
        let plugins = market["plugins"].as_array().unwrap();
        assert_eq!(plugins.len(), 1);
        assert_eq!(plugins[0]["name"], "mintswarm-session");
        assert_eq!(plugins[0]["source"], "./mintswarm-session");
        assert_eq!(market["name"], "mintswarm");
    }

    #[test]
    fn the_bundles_sit_where_the_launcher_the_hook_module_and_job_agent_look() {
        assert_eq!(
            BUNDLES,
            [
                "build/mcp/session-mcp/index.mjs",
                "build/mcp/session-plugin/listener.mjs",
                "build/mcp/job-mcp/index.mjs",
            ]
        );
        let launcher = include_str!("../../mcp/packages/session-plugin/launch.mjs");
        assert!(launcher.contains("./build/mcp/session-mcp/index.mjs"));
        let hooks = include_str!("../../mcp/packages/session-plugin/hooks/session.ts");
        assert!(hooks.contains("\"build/mcp/session-plugin/listener.mjs\""));
        let job_agent = include_str!("../../crates/runner/src/tool/job_agent.rs");
        assert!(job_agent.contains("\"build/mcp/job-mcp/index.mjs\""));
    }

    #[test]
    fn the_checksum_names_the_archive_and_matches_it() {
        let scratch = repository();
        let root = scratch.path();
        plugin(root).unwrap();
        let digest: String = Sha256::digest(archive(root))
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let line = fs::read_to_string(root.join(OUTPUT_DIR).join(format!("{ARCHIVE}.sha256")));
        assert_eq!(line.unwrap(), format!("{digest}  {ARCHIVE}\n"));
    }

    #[test]
    fn two_runs_write_the_same_bytes() {
        let scratch = repository();
        let root = scratch.path();
        plugin(root).unwrap();
        let first = archive(root);
        plugin(root).unwrap();
        assert_eq!(archive(root), first);
    }

    #[test]
    fn the_task_writes_only_under_build_dist() {
        let scratch = repository();
        let root = scratch.path();
        let before = files_under(root);
        plugin(root).unwrap();
        let mut expected = before;
        expected.push(Path::new(OUTPUT_DIR).join(ARCHIVE));
        expected.push(Path::new(OUTPUT_DIR).join(format!("{ARCHIVE}.sha256")));
        expected.sort();
        assert_eq!(files_under(root), expected);
    }

    #[test]
    fn a_missing_bundle_is_named_before_anything_is_written() {
        let scratch = repository();
        let root = scratch.path();
        fs::remove_file(root.join(BUNDLES[2])).unwrap();
        let error = plugin(root).unwrap_err();
        assert!(error.contains(BUNDLES[2]), "{error}");
        assert!(!root.join(OUTPUT_DIR).exists());
    }

    #[test]
    fn a_marketplace_with_two_plugins_is_refused_before_anything_is_written() {
        let scratch = repository();
        let root = scratch.path();
        put(
            root,
            MARKETPLACE,
            r#"{"plugins": [{"name": "mintswarm-session"}, {"name": "other"}]}"#,
        );
        commit(root, "two plugins");
        let error = plugin(root).unwrap_err();
        assert!(error.contains("2 plugins"), "{error}");
        assert!(!root.join(OUTPUT_DIR).exists());
    }

    #[test]
    fn a_package_file_that_is_not_regular_is_refused() {
        let scratch = repository();
        let root = scratch.path();
        std::os::unix::fs::symlink("launch.mjs", root.join(PACKAGE).join("link.mjs")).unwrap();
        commit(root, "a link");
        let error = plugin(root).unwrap_err();
        assert!(error.contains("link.mjs"), "{error}");
        assert!(!root.join(OUTPUT_DIR).exists());
    }
}
