//! The broken-link transition has one writer: a scan of `crates/core/src` finds the
//! `refresh_failed` link state named on exactly one line that is not a comment, and that line
//! is inside `mark_link_broken`. No code outside this crate can write the state:
//! `auth_store::links::insert` and `update` refuse it, and the setter that writes it,
//! `links::set_state`, is crate-private.

use std::fs;
use std::path::{Path, PathBuf};

/// The source tree the scan reads.
const SOURCES: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/src");
/// The spellings of the state: the auth.v1 variant, its value name and the proto field name.
const NAMES: [&str; 3] = ["RefreshFailed", "REFRESH_FAILED", "refresh_failed"];
/// The file and function that hold the one writer.
const WRITER_FILE: &str = "auth_service/link_refresh.rs";
const WRITER: &str = "mark_link_broken";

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
    let root = Path::new(SOURCES);
    let files = rust_files(root);
    assert!(
        files.len() > 100,
        "the scan reads the crate's sources, not {}",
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
