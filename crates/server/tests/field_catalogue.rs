//! The plane's code in the server lists no field options: no non-comment line under `src/` names
//! the `FieldCatalogue` trait, `field_options` or `label_options`, or imports
//! `mintswarm_domain::field::*`, as `#299` Decision 7 rereads #312's criterion. The operator's
//! admin commands, `project fields setup` and `check` in `src/project_fields.rs` and
//! `src/project_fields/`, are the one lister (design §4.6), so the scan leaves that module out
//! and nothing else. The scan is a copy of the one in `mintswarm-core`'s `tests/field_maps.rs`,
//! since a crate's tests read only inside their crate.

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

/// Whether `path`, relative to `src/`, is in the operator's admin module, which lists options.
fn operator_module(path: &Path) -> bool {
    path == Path::new("project_fields.rs") || path.starts_with("project_fields")
}

/// The lines under `dir` that [`lists_options`] flags, as `path:line`, but in the operator's
/// admin module ([`operator_module`]).
fn option_listers(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(next) = pending.pop() {
        for entry in std::fs::read_dir(&next).expect("the source directory reads") {
            let path = entry.expect("the directory entry reads").path();
            if path.strip_prefix(dir).is_ok_and(operator_module) {
                continue;
            }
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

/// The server's code lists no field options, but the operator's admin module.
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

#[test]
fn the_scan_leaves_out_the_operator_module_only() {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let src = dir.path().join("src");
    let lister = "use mintswarm_domain::field::FieldCatalogue;\n";
    for file in [
        "project_fields.rs",
        "project_fields/check.rs",
        "serve.rs",
        "tool/other.rs",
        "project_fields_extra.rs",
    ] {
        let path = src.join(file);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("the directory");
        std::fs::write(&path, lister).expect("the file is written");
    }
    let mut found: Vec<String> = option_listers(&src)
        .into_iter()
        .map(|line| {
            line.strip_prefix(&format!("{}/", src.display()))
                .expect("under src")
                .to_owned()
        })
        .collect();
    found.sort();
    assert_eq!(
        found,
        ["project_fields_extra.rs:1", "serve.rs:1", "tool/other.rs:1"]
    );
}
