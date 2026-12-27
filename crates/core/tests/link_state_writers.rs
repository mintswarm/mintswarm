//! The broken-link transition has one writer: a scan of the `src` tree of every workspace member
//! finds the `refresh_failed` link state named on exactly one line that is not a comment, and
//! that line is inside `mark_link_broken`. The generated auth.v1 code is written to `OUT_DIR`,
//! outside every `src` tree.

use std::fs;
use std::path::{Path, PathBuf};

/// The workspace root, whose `Cargo.toml` lists the members the scan reads.
const WORKSPACE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../..");
/// The spellings of the state: the auth.v1 variant, its value name and the proto field name.
const NAMES: [&str; 3] = ["RefreshFailed", "REFRESH_FAILED", "refresh_failed"];
/// The file and function that hold the one writer.
const WRITER_FILE: &str = "crates/core/src/auth_service/link_refresh.rs";
const WRITER: &str = "mark_link_broken";

/// The members the workspace manifest `manifest` lists, as paths from the workspace root.
fn members(manifest: &str) -> Vec<String> {
    let start = manifest
        .find("members = [")
        .expect("the manifest lists its members");
    let list = &manifest[start..];
    let end = list.find(']').expect("the member list ends");
    list[..end]
        .split('"')
        .skip(1)
        .step_by(2)
        .map(str::to_owned)
        .collect()
}

/// Every `.rs` file under `dir`, sorted.
fn rust_files(dir: &Path) -> Vec<PathBuf> {
    let mut found = Vec::new();
    let mut entries: Vec<_> = fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("{} reads: {error}", dir.display()))
        .map(|entry| entry.expect("the directory entry reads").path())
        .collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            found.extend(rust_files(&path));
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            found.push(path);
        }
    }
    found
}

/// The function a top-level item line declares, if it declares one.
fn top_level_fn(line: &str) -> Option<&str> {
    if line.starts_with(char::is_whitespace) {
        return None;
    }
    let mut rest = line;
    for prefix in [
        "pub(crate) ",
        "pub(super) ",
        "pub ",
        "const ",
        "async ",
        "unsafe ",
    ] {
        rest = rest.strip_prefix(prefix).unwrap_or(rest);
    }
    let name = rest.strip_prefix("fn ")?;
    name.split(['(', '<']).next()
}

/// The 0-based line range of `function`'s body in `lines`: from its signature to the next
/// top-level `fn`, or the end of the file.
fn body_of(lines: &[&str], function: &str) -> std::ops::Range<usize> {
    let start = lines
        .iter()
        .position(|line| top_level_fn(line) == Some(function))
        .unwrap_or_else(|| panic!("{WRITER_FILE} declares {function}"));
    let end = lines[start + 1..]
        .iter()
        .position(|line| top_level_fn(line).is_some())
        .map_or(lines.len(), |next| start + 1 + next);
    start..end
}

#[test]
fn mark_link_broken_is_the_only_writer_of_refresh_failed() {
    let root = Path::new(WORKSPACE);
    let manifest = fs::read_to_string(root.join("Cargo.toml")).expect("the manifest reads");
    let members = members(&manifest);
    for member in ["crates/core", "crates/server"] {
        assert!(members.iter().any(|listed| listed == member), "{members:?}");
    }
    let files: Vec<PathBuf> = members
        .iter()
        .map(|member| root.join(member).join("src"))
        .filter(|src| src.is_dir())
        .flat_map(|src| rust_files(&src))
        .collect();
    assert!(
        files.len() > 300,
        "the scan reads the workspace's sources, not {}",
        files.len()
    );
    let mut hits = Vec::new();
    for file in &files {
        let text = fs::read_to_string(file).expect("the source reads");
        let relative = file
            .strip_prefix(root)
            .expect("the file is under the root")
            .to_string_lossy()
            .replace('\\', "/");
        for (number, line) in text.lines().enumerate() {
            if line.trim_start().starts_with("//") {
                continue;
            }
            if NAMES.iter().any(|name| line.contains(name)) {
                hits.push((relative.clone(), number));
            }
        }
    }
    assert_eq!(
        hits.len(),
        1,
        "the state is named outside a comment once, in {WRITER}: {hits:?}"
    );
    let (file, line) = &hits[0];
    assert_eq!(file, WRITER_FILE, "{hits:?}");
    let text = fs::read_to_string(root.join(WRITER_FILE)).expect("the writer's file reads");
    let lines: Vec<&str> = text.lines().collect();
    let body = body_of(&lines, WRITER);
    assert!(
        body.contains(line),
        "line {} is outside {WRITER}, lines {}..{}",
        line + 1,
        body.start + 1,
        body.end
    );
}

#[test]
fn a_top_level_fn_is_found_and_an_indented_one_is_not() {
    assert_eq!(
        top_level_fn("pub async fn mark_link_broken(tx: &PgTx)"),
        Some("mark_link_broken")
    );
    assert_eq!(
        top_level_fn("fn unix_secs(at: SystemTime) -> u64 {"),
        Some("unix_secs")
    );
    assert_eq!(top_level_fn("pub(crate) fn encode<T>("), Some("encode"));
    assert_eq!(top_level_fn("    pub async fn user_token(&self)"), None);
    assert_eq!(top_level_fn("let fn_name = 1;"), None);
}

#[test]
fn the_members_are_read_from_the_manifest() {
    let manifest =
        "[workspace]\nmembers = [\n    \"crates/domain\",\n    \"xtask\",\n]\n\n[x]\ny = [\"z\"]\n";
    assert_eq!(members(manifest), ["crates/domain", "xtask"]);
}
