//! The template files of a definitions directory and of pack directories, keyed as
//! [`TemplateSet::load`](mintswarm_rules::template::TemplateSet::load) takes them.
//!
//! Three roots are read, and each file's key comes from its path below its root alone; the
//! root's own name and the path above it are never inspected:
//!
//! - [`Root::Templates`], a definitions directory's `pipelines/templates/`: a file at `<path>`
//!   is keyed by its local reference, `pipelines/templates/<path>`;
//! - [`Root::Overrides`], a definitions directory's `pipelines/overrides/`: a file at
//!   `<owner>/<pack>/<path>` overrides `@<owner>/<pack>/<path>`;
//! - [`Root::Pack`], a directory of packs laid out as `<owner>/<pack>/<path>`: such a file is
//!   keyed `@<owner>/<pack>/<path>`.
//!
//! Inside a pack, an override included, only files whose `<path>` has a `templates` directory
//! component are templates; a pack's pipeline documents are not. A file whose name holds
//! `.example.` is example data, not a template, and a file or directory below a root whose name
//! starts with a dot is skipped. Names and contents that are not UTF-8 are refused.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use mintswarm_rules::exit::Unusable;

/// The kind of directory a template file is read from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Root {
    /// A definitions directory's `pipelines/templates/`.
    Templates,
    /// A definitions directory's `pipelines/overrides/`.
    Overrides,
    /// A directory of packs, `<owner>/<pack>/<path>`.
    Pack,
}

/// The template files of one render: the set's files and the overrides, each keyed by the
/// reference it holds or replaces.
#[derive(Debug, Default)]
pub(crate) struct Collected {
    /// The set's files, by their full reference.
    pub(crate) files: BTreeMap<String, String>,
    /// The overrides, by the reference of the file each replaces.
    pub(crate) overrides: BTreeMap<String, String>,
}

/// The set key of the file at `relative`, its path below a root of kind `root` split into
/// components, or `None` when the file is not a template: a hidden component, a name holding
/// `.example.`, or, for a pack file or an override, no `templates` directory inside the pack.
pub(crate) fn key(root: Root, relative: &[&str]) -> Option<String> {
    let (name, _) = relative.split_last()?;
    if relative
        .iter()
        .any(|part| part.is_empty() || part.starts_with('.'))
        || name.contains(".example.")
    {
        return None;
    }
    match root {
        Root::Templates => Some(format!("pipelines/templates/{}", relative.join("/"))),
        Root::Overrides | Root::Pack => {
            let [owner, pack, inside @ ..] = relative else {
                return None;
            };
            let (_, directories) = inside.split_last()?;
            if !directories.contains(&"templates") {
                return None;
            }
            Some(format!("@{owner}/{pack}/{}", inside.join("/")))
        }
    }
}

/// Collects the template files of `definitions`' `pipelines/templates/` and
/// `pipelines/overrides/`, either of which may be absent, and of each of `packs`.
///
/// # Errors
///
/// A missing `definitions` or pack directory, a directory or file that cannot be read, a name or
/// content that is not UTF-8, and a key two pack directories both give.
pub(crate) fn collect(definitions: &Path, packs: &[PathBuf]) -> Result<Collected, Unusable> {
    require_dir(definitions)?;
    let mut collected = Collected::default();
    let pipelines = definitions.join("pipelines");
    for (root, dir) in [
        (Root::Templates, pipelines.join("templates")),
        (Root::Overrides, pipelines.join("overrides")),
    ] {
        if dir.is_dir() {
            let into = match root {
                Root::Overrides => &mut collected.overrides,
                _ => &mut collected.files,
            };
            walk(root, &dir, &mut Vec::new(), into)?;
        }
    }
    for pack in packs {
        require_dir(pack)?;
        let mut files = BTreeMap::new();
        walk(Root::Pack, pack, &mut Vec::new(), &mut files)?;
        for (key, source) in files {
            if collected.files.contains_key(&key) {
                return Err(Unusable::new(format!(
                    "`{key}` is given by two pack directories"
                )));
            }
            collected.files.insert(key, source);
        }
    }
    Ok(collected)
}

/// Refuses `dir` unless it is a directory.
fn require_dir(dir: &Path) -> Result<(), Unusable> {
    if dir.is_dir() {
        Ok(())
    } else {
        Err(Unusable::new(format!(
            "{} is not a directory",
            dir.display()
        )))
    }
}

/// Reads the templates below `dir`, at `relative` below the root of kind `root`, into `into`.
fn walk(
    root: Root,
    dir: &Path,
    relative: &mut Vec<String>,
    into: &mut BTreeMap<String, String>,
) -> Result<(), Unusable> {
    let cannot =
        |error: std::io::Error| Unusable::new(format!("cannot read {}: {error}", dir.display()));
    let mut entries = std::fs::read_dir(dir)
        .map_err(cannot)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(cannot)?;
    entries.sort_by_key(std::fs::DirEntry::file_name);
    for entry in entries {
        let path = entry.path();
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            return Err(Unusable::new(format!(
                "{} has a name that is not UTF-8",
                path.display()
            )));
        };
        if name.starts_with('.') {
            continue;
        }
        relative.push(name);
        if path.is_dir() {
            walk(root, &path, relative, into)?;
        } else {
            let parts: Vec<&str> = relative.iter().map(String::as_str).collect();
            if let Some(key) = key(root, &parts) {
                let bytes = std::fs::read(&path).map_err(|error| {
                    Unusable::new(format!("cannot read {}: {error}", path.display()))
                })?;
                let source = String::from_utf8(bytes)
                    .map_err(|_| Unusable::new(format!("{} is not UTF-8", path.display())))?;
                into.insert(key, source);
            }
        }
        relative.pop();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key_of(root: Root, path: &str) -> Option<String> {
        key(root, &path.split('/').collect::<Vec<_>>())
    }

    #[test]
    fn pack_files_are_keyed_by_full_reference() {
        assert_eq!(
            key_of(Root::Pack, "o/p/templates/partials/b.md").as_deref(),
            Some("@o/p/templates/partials/b.md")
        );
    }

    #[test]
    fn local_files_are_keyed_by_local_reference() {
        assert_eq!(
            key_of(Root::Templates, "replies/a.md").as_deref(),
            Some("pipelines/templates/replies/a.md")
        );
    }

    #[test]
    fn overrides_are_keyed_by_the_reference_they_replace() {
        assert_eq!(
            key_of(Root::Overrides, "o/p/templates/a.md").as_deref(),
            Some("@o/p/templates/a.md")
        );
    }

    #[test]
    fn pack_files_outside_templates_are_left_out() {
        assert_eq!(key_of(Root::Pack, "o/p/pipelines/main.yaml"), None);
        assert_eq!(key_of(Root::Overrides, "o/p/pipelines/main.yaml"), None);
        assert_eq!(key_of(Root::Pack, "o/p/templates"), None);
        assert_eq!(key_of(Root::Pack, "o/templates/a.md"), None);
    }

    #[test]
    fn example_data_is_left_out() {
        assert_eq!(key_of(Root::Pack, "o/p/templates/a.example.json"), None);
        assert_eq!(key_of(Root::Templates, "a.example.yaml"), None);
    }

    #[test]
    fn hidden_entries_below_the_root_are_left_out() {
        assert_eq!(key_of(Root::Pack, "o/p/templates/.cache/x.md"), None);
        assert_eq!(key_of(Root::Pack, "o/p/templates/.a.md.swp"), None);
        assert_eq!(key_of(Root::Templates, ".DS_Store"), None);
    }
}
