//! The experimental dependency rule: the paths a file outside the experimental folders,
//! `pipeline.experimental_folders`, names inside one of them.
//!
//! [`references`] searches a file's text for candidates. A name is a run of letters, digits and
//! `_-./@*`.
//!
//! In every file:
//!
//! - each name that holds a `/`, also without a leading `-I`, `-L`, `-C` or printf conversion
//!   (`%s/lab/a`), or the `@` before the file of a curl option (`-d @lab/a`);
//! - what follows `-I`, `-L` or `-C` in the same word, and the argument of `cd`, `pushd` and
//!   `-C`, also as the next string of an argument list;
//! - a path built from strings: the arguments of `join`, `joinpath`, `Path`, its variants,
//!   `Path::new`, `PathBuf::from`, `chdir`, `current_dir`, `path.resolve`, and `resolve` with
//!   more than one argument, and the operands of `/`. Neighbouring strings are joined, so
//!   `join(root, "tests", "lab")` is `tests/lab`.
//!
//! In one kind of file:
//!
//! - Python: the modules of `import` and `from … import`, their dots read as `/`;
//! - a Dockerfile: the sources of `COPY` and `ADD` that are not copied `--from` another stage;
//! - `Cargo.toml`, `package.json`, `tsconfig*.json` and YAML: a quoted string that is exactly a
//!   listed folder;
//! - YAML: an unquoted list item, and the value of a `working-directory`, `working_dir`, `path`,
//!   `context`, `build` or `directory` key.
//!
//! [`points_into`] decides whether a candidate is a path into a listed folder. A leading `/` is
//! dropped, and so is a leading variable, `$X` or `${X}`. What is left is joined to the top of
//! the repository and to each directory above the file, its `.` and `..` segments resolved
//! wherever they stand and a `..` with nothing before it dropped; it points into a folder when
//! one of the results is the folder or lies under it. So `../../lab/a`, `crates/x/../../lab/a`
//! and `$ROOT/lab/a` point into the folder `lab`, and `tests/lab/a` does not.
//!
//! # What keeps a folder out
//!
//! These name a folder to leave it out, and are no dependency:
//!
//! - an ignore file, such as `.gitignore`, `.dockerignore` or `x.dockerignore`;
//! - in TOML, JSON, YAML and `*.config.js`-like files, the string or list of a key such as
//!   `exclude`, `ignores` or `paths-ignore`;
//! - a pattern after `!`, `:^` or `:(exclude)`, the value of `--exclude`, `--exclude-dir`,
//!   `--ignore` or `--ignore-pattern`, and the pattern of `find`'s `-not -path`.
//!
//! # What is not found
//!
//! - a path put together at run time, such as `"la" + "b"`, or read from a variable or a file;
//! - a wildcard or a parent directory that covers the folder, such as `COPY . /src`;
//! - a bare folder name anywhere else: an argument of another command or option (`cp -r lab /x`,
//!   `--directory lab`, `python3 -m lab`), of another function (`PathBuf::push`, `open`), a `cwd`
//!   setting, a Makefile prerequisite, or a key of YAML not named above;
//! - a module loaded by name, such as `import_module("lab.model")`, and a name on a later line
//!   of a Python import;
//! - `@lab/a` outside a curl option, which looks the same as a package of the npm scope `@lab`.

mod forms;
mod kept_out;

use regex::Regex;

/// A path into a listed folder, as a file names it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    /// The line that names it, from 1.
    pub line: usize,
    /// The path as written, without its variable or option; a path built from strings is the
    /// strings joined, and a Python module keeps its dots.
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
    // The file lies outside every folder, so a path into one spells the folder's last segment.
    let spelt = folders
        .iter()
        .filter_map(|folder| folder.rsplit('/').next())
        .any(|segment| text.contains(segment));
    let name = file.rsplit('/').next().unwrap_or(file);
    if !spelt || kept_out::ignore_file(name) {
        return Vec::new();
    }
    let lists = kept_out::lists(name, text);
    let mut candidates = forms::candidates(folders, file, text);
    candidates.retain(|candidate| {
        points_into(folders, file, &candidate.path)
            && !lists.iter().any(|list| list.contains(&candidate.at))
            && !kept_out::pattern(before(text, candidate.at))
    });
    candidates.sort_by_key(|candidate| candidate.at);
    let mut found: Vec<Reference> = Vec::new();
    for candidate in candidates {
        let reference = Reference {
            line: text[..candidate.at].matches('\n').count() + 1,
            path: candidate.shown,
        };
        if !found.contains(&reference) {
            found.push(reference);
        }
    }
    found
}

/// The line of `text` up to the byte `at`.
fn before(text: &str, at: usize) -> &str {
    let start = text[..at].rfind('\n').map_or(0, |newline| newline + 1);
    &text[start..at]
}

/// The pattern `pattern`, which is a constant of this module.
fn fixed(pattern: &str) -> Regex {
    Regex::new(pattern).expect("a constant pattern compiles")
}
