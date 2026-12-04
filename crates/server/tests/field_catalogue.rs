//! The server lists no field options: no non-comment line under `src/` names the
//! `FieldCatalogue` trait, `field_options` or `label_options`, as `#299` Decision 7 rereads
//! #312's criterion. The id lookup by name stays in the plane's tracker adapter.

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

/// The non-comment lines under `dir` that name a field option lister, as `path:line`.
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
                if line.trim_start().starts_with("//") {
                    continue;
                }
                if ["FieldCatalogue", "field_options", "label_options"]
                    .iter()
                    .any(|word| names(line, word))
                {
                    found.push(format!("{}:{}", path.display(), number + 1));
                }
            }
        }
    }
    found
}

#[test]
fn no_plane_code_lists_field_options() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let found = option_listers(&src);
    assert!(found.is_empty(), "{found:#?}");
}
