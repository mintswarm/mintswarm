//! The server lists no field options: no non-comment line under `src/` names the
//! `FieldCatalogue` trait, `field_options` or `label_options`, or imports
//! `mintswarm_domain::field::*`, as `#299` Decision 7 rereads #312's criterion. The scan is a copy
//! of the one in `mintswarm-core`'s `tests/field_maps.rs`, since a crate's tests read only inside
//! their crate.

use std::path::Path;

/// Whether `line` names `word` as a whole identifier.
fn names(line: &str, word: &str) -> bool {
    line.match_indices(word).any(|(at, _)| {
        let before = line[..at].chars().next_back();
        let after = line[at + word.len()..].chars().next();
        !before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            && !after.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// Whether a non-comment `line` names a field option lister, or imports every name of the
/// domain's field module, the trait included.
fn lists_options(line: &str) -> bool {
    !line.trim_start().starts_with("//")
        && (["FieldCatalogue", "field_options", "label_options"]
            .iter()
            .any(|word| names(line, word))
            || line.contains("mintswarm_domain::field::*"))
}

/// The lines under `dir` that [`lists_options`] flags, as `path:line`.
fn option_listers(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).expect("the source directory reads") {
            let path = entry.expect("the directory entry reads").path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            if path.extension().is_none_or(|ext| ext != "rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("the source file reads");
            for (number, line) in text.lines().enumerate() {
                if lists_options(line) {
                    found.push(format!("{}:{}", path.display(), number + 1));
                }
            }
        }
    }
    found
}

/// The server's code lists no field options.
#[test]
fn no_plane_code_lists_field_options() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let found = option_listers(&src);
    assert!(found.is_empty(), "{found:#?}");
}

#[test]
fn the_lister_scan_finds_a_lister() {
    assert!(lists_options(
        "use mintswarm_domain::field::FieldCatalogue;"
    ));
    assert!(lists_options("use mintswarm_domain::field::*;"));
    assert!(lists_options("client.field_options(&field)"));
    assert!(!lists_options("GitHubFieldCatalogue::new("));
    assert!(!lists_options("// FieldCatalogue in a comment"));
}
