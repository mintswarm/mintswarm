//! The experimental dependency rule: the paths a file outside the experimental folders,
//! `pipeline.experimental_folders`, names inside one of them.
//!
//! [`references`] searches a file's text, one line at a time, for candidates:
//!
//! - in every file, each run of letters, digits and `_-./@*` that holds a `/`;
//! - in `Cargo.toml`, `package.json`, `tsconfig*.json` and YAML files, a quoted string that is
//!   exactly a listed folder;
//! - in YAML files, the value of a `working-directory` key, quoted or not.
//!
//! [`points_into`] decides whether a candidate is a path into a listed folder. A leading `/` is
//! dropped, and so is a leading variable, `$X` or `${X}`. What is left is joined to the top of
//! the repository and to each directory above the file, its `.` and `..` segments resolved
//! wherever they stand and a `..` with nothing before it dropped; it points into a folder when
//! one of the results is the folder or lies under it. So `../../lab/a`, `crates/x/../../lab/a`
//! and `$ROOT/lab/a` point into the folder `lab`, and `tests/lab/a` does not.
//!
//! A path put together at run time, a wildcard that covers a folder, and a bare folder name in
//! any other place are not found.

/// A path into a listed folder, as a file names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    /// The line that names it, from 1.
    pub line: usize,
    /// The path as written, without its variable.
    pub path: String,
}

/// Whether `path` is one of `folders` or lies under one, compared by segment and by case.
pub fn inside(folders: &[String], path: &str) -> bool {
    folders.iter().any(|folder| {
        path.strip_prefix(folder.as_str())
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('/'))
    })
}

/// Whether `candidate`, as the file `file` names it, points into one of `folders`.
pub fn points_into(folders: &[String], file: &str, candidate: &str) -> bool {
    let mut above: Vec<&str> = file.split('/').collect();
    while above.pop().is_some() {
        let mut resolved: Vec<&str> = Vec::new();
        for segment in above.iter().copied().chain(candidate.split('/')) {
            match segment {
                "" | "." => {}
                ".." => {
                    resolved.pop();
                }
                segment => resolved.push(segment),
            }
        }
        if inside(folders, &resolved.join("/")) {
            return true;
        }
    }
    false
}

/// Every path into one of `folders` that `text`, the contents of the file `file`, names, in the
/// order of the text and each once per line.
pub fn references(folders: &[String], file: &str, text: &str) -> Vec<Reference> {
    let name = file.rsplit('/').next().unwrap_or(file);
    let yaml = name.ends_with(".yaml") || name.ends_with(".yml");
    let quoted = yaml
        || matches!(name, "Cargo.toml" | "package.json")
        || (name.starts_with("tsconfig") && name.ends_with(".json"));
    let mut found: Vec<Reference> = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let mut candidates: Vec<(usize, &str)> =
            runs(line).filter(|(_, run)| run.contains('/')).collect();
        if quoted {
            candidates.extend(quoted_folders(line, folders));
        }
        if yaml {
            candidates.extend(working_directory(line));
        }
        candidates.sort_unstable();
        for (_, candidate) in candidates {
            let reference = Reference {
                line: index + 1,
                path: candidate.to_owned(),
            };
            if points_into(folders, file, candidate) && !found.contains(&reference) {
                found.push(reference);
            }
        }
    }
    found
}

/// Whether `c` belongs to a run of path characters.
fn path_char(c: char) -> bool {
    c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '@' | '*')
}

/// The runs of path characters in `line`, each with the byte it starts at. A run that a `$`
/// stands before starts after the variable's name.
fn runs(line: &str) -> impl Iterator<Item = (usize, &str)> {
    let mut at = 0;
    std::iter::from_fn(move || {
        let mut start = at + line[at..].find(path_char)?;
        let end = line[start..]
            .find(|c| !path_char(c))
            .map_or(line.len(), |length| start + length);
        at = end;
        if line[..start].ends_with('$') {
            start = line[start..end]
                .find(|c: char| !(c.is_alphanumeric() || c == '_'))
                .map_or(end, |length| start + length);
        }
        Some((start, &line[start..end]))
    })
}

/// The listed folders that `line` holds as a whole quoted string.
fn quoted_folders<'l>(
    line: &'l str,
    folders: &'l [String],
) -> impl Iterator<Item = (usize, &'l str)> {
    folders.iter().flat_map(move |folder| {
        ['"', '\'']
            .into_iter()
            .filter_map(move |quote| line.find(&format!("{quote}{folder}{quote}")))
            .map(move |at| (at + 1, folder.as_str()))
    })
}

/// The value of a `working-directory` key on `line`, when it is a run of path characters.
fn working_directory(line: &str) -> Option<(usize, &str)> {
    const KEY: &str = "working-directory";
    let at = line.find(KEY)?;
    if line[..at].ends_with(path_char) {
        return None;
    }
    let value = line[at + KEY.len()..]
        .trim_start_matches(['"', '\''])
        .trim_start()
        .strip_prefix(':')?
        .trim_start()
        .trim_start_matches(['"', '\'']);
    let start = line.len() - value.len();
    runs(line).find(|(run, _)| *run == start)
}
