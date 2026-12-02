//! The layout and encoding rules: `layout-files`, `encoding` and `conventions-title`, over the
//! walk of one pack directory. `layout-settings-dir` and `layout-unreferenced` need the settings
//! entries and are checked with them, in [`super::fields::check_settings`].

use super::{EntryKind, Pack, Tree};

/// The byte order mark a file must not start with.
const BOM: &[u8] = b"\xef\xbb\xbf";

/// The files a pack holds at its top, beside `settings/`.
const TOP_FILES: [&str; 2] = ["pack.yaml", "conventions.md"];

/// Walks the pack directory: reads `pack.yaml`, `conventions.md` and the files under
/// `settings/`, and reports every other entry, every symlink and a missing file.
pub(super) fn walk(tree: &Tree, pack: &mut Pack) {
    let dir = pack.id.clone();
    for (name, kind) in tree.children(&dir) {
        match kind {
            EntryKind::File(bytes) if TOP_FILES.contains(&name) => read_file(pack, name, bytes),
            EntryKind::Dir if name == "settings" => {
                pack.has_settings_dir = true;
                walk_settings(tree, pack, &format!("{dir}/settings"), "settings");
            }
            EntryKind::Symlink { .. } => pack.add("layout-files", &format!("{name}: a symlink")),
            _ => pack.add("layout-files", &format!("{name}: not part of a pack")),
        }
    }
    for name in TOP_FILES {
        if tree.get(&format!("{dir}/{name}")).is_none() {
            pack.add("layout-files", &format!("{name}: missing"));
        }
    }
    let untitled = pack
        .texts
        .get("conventions.md")
        .is_some_and(|text| !text.split('\n').next().unwrap_or("").starts_with("# "));
    if untitled {
        pack.add(
            "conventions-title",
            "conventions.md: the first line is not a `# ` title",
        );
    }
}

/// Walks a directory under `settings/`: `path` in the tree, `rel` in the pack.
fn walk_settings(tree: &Tree, pack: &mut Pack, path: &str, rel: &str) {
    let children = tree.children(path);
    if children.is_empty() && rel != "settings" {
        pack.add("layout-files", &format!("{rel}: an empty directory"));
    }
    for (name, kind) in children {
        let sub = format!("{rel}/{name}");
        match kind {
            EntryKind::Symlink { .. } => pack.add("layout-files", &format!("{sub}: a symlink")),
            EntryKind::Dir => walk_settings(tree, pack, &format!("{path}/{name}"), &sub),
            EntryKind::File(bytes) => {
                pack.settings_files.insert(sub.clone());
                read_file(pack, &sub, bytes);
            }
            EntryKind::Other => pack.add("layout-files", &format!("{sub}: not a regular file")),
        }
    }
}

/// Applies the encoding rule to a file and keeps its text, without a leading BOM, when it is
/// UTF-8.
fn read_file(pack: &mut Pack, rel: &str, bytes: &[u8]) {
    let mut raw = bytes;
    if let Some(rest) = raw.strip_prefix(BOM) {
        pack.add("encoding", &format!("{rel}: starts with a BOM"));
        raw = rest;
    }
    if raw.contains(&b'\r') {
        pack.add("encoding", &format!("{rel}: holds a CR byte"));
    }
    match std::str::from_utf8(raw) {
        Ok(text) => {
            pack.texts.insert(rel.to_owned(), text.to_owned());
        }
        Err(error) => pack.add(
            "encoding",
            &format!("{rel}: not UTF-8 at byte {}", error.valid_up_to()),
        ),
    }
}
