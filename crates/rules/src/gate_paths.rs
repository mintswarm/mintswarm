//! The gate paths rule: the tracked files a gate's command loads that the gate's `paths` do not
//! cover.
//!
//! For each `gates.run` entry with `paths`, [`findings`] starts from the command's words, as the
//! plan floor derives them, and follows the load sites of every script it reaches:
//!
//! - a command word that is a tracked file, or a directory holding tracked files, is a load at
//!   the site `command`;
//! - a loaded Python script (`.py`, or a `#!` line naming `python`) is read for anchored `Path`
//!   chains that end in a literal join, `spec_from_file_location` and subprocess argv entries;
//! - a loaded shell script (`.sh`, or a `#!` line naming `sh` or `bash`) is read for `source`,
//!   `.`, `bash` and `python3` with a literal path;
//! - every `crates/**/*.rs` file is read for literal `include_str!` and `include_bytes!` targets
//!   outside `crates/`, which are loads of each of [`RUST_GATES`] the config has.
//!
//! A file reached by expanding a directory is a load but is not read. Strings in no load-site
//! position, comments and docstrings are data and give nothing. A load is covered by the gate's
//! `paths`, by `gates.run_all` or by being [`CONFIG`]; a gate without `paths` covers everything.
//! Each uncovered path gives one [`Finding`] per gate, at its first site in sorted order.
//!
//! The rule does no I/O: the caller lists the tracked files and reads them through a closure.

mod python;
mod rust;
mod shell;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::ops::Bound;

use mintswarm_config::{RunGate, shlex_split};

use crate::exit::Unusable;
use crate::gate_select::{CONFIG, Gates};
use crate::glob::Glob;
use crate::plan_floor::config::command_words;

/// The gates whose `paths` must cover the files the Rust sources include.
pub const RUST_GATES: [&str; 3] = ["rust-lint", "rust-test", "rust-test-postgres"];

/// The Rust sources read for includes.
const RUST_SOURCES: &str = "crates/**/*.rs";

/// The closure that gives a tracked file's bytes, or `None` when it has none.
pub type ReadFile<'r> = dyn FnMut(&str) -> Result<Option<Vec<u8>>, Unusable> + 'r;

/// Where a load was found.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Site {
    /// A word of the gate's command.
    Command,
    /// A line of a tracked file.
    Line {
        /// The file.
        file: String,
        /// The line, from 1.
        line: usize,
    },
}

impl fmt::Display for Site {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Site::Command => f.write_str("command"),
            Site::Line { file, line } => write!(f, "{file}:{line}"),
        }
    }
}

/// A loaded file a gate's `paths` do not cover.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Finding {
    /// The gate.
    pub gate: String,
    /// The loaded file.
    pub path: String,
    /// The first site, in sorted order, that loads it.
    pub site: Site,
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: {} is not covered by its paths, loaded at {}",
            self.gate, self.path, self.site
        )
    }
}

/// Whether `path` is covered for `gate`: the gate has no `paths` or an empty list, the path
/// matches `run_all` or one of the gate's `paths`, or it is [`CONFIG`]. Globs match
/// case-insensitively, as selection matches them.
pub fn covered(gate: &RunGate, run_all: &[String], path: &str) -> bool {
    let globs = match gate.paths.as_deref() {
        None | Some([]) => return true,
        Some(globs) => globs,
    };
    path == CONFIG
        || run_all
            .iter()
            .chain(globs)
            .any(|glob| Glob::new(glob).matches_ci(path))
}

/// The findings for `gates`, given the tracked `files` and `read`, which gives a tracked file's
/// bytes or `None`. Findings come in config order of the gates, then by path.
pub fn findings(
    gates: Gates<'_>,
    files: &[String],
    read: &mut ReadFile<'_>,
) -> Result<Vec<Finding>, Unusable> {
    let tree = Tree::new(files);
    let mut reader = Reader {
        read,
        cache: HashMap::new(),
    };
    let checked = |gate: &&RunGate| matches!(gate.paths.as_deref(), Some([_, ..]));

    let includes = if gates
        .run
        .iter()
        .filter(checked)
        .any(|gate| RUST_GATES.contains(&gate.name.as_str()))
    {
        includes(&tree, &mut reader)?
    } else {
        Vec::new()
    };

    let mut out = Vec::new();
    for gate in gates.run.iter().filter(checked) {
        let mut loads = walk(gate, &tree, &mut reader)?;
        if RUST_GATES.contains(&gate.name.as_str()) {
            for (path, site) in &includes {
                add(&mut loads, path, site.clone());
            }
        }
        out.extend(
            loads
                .into_iter()
                .filter(|(path, _)| !covered(gate, gates.run_all, path))
                .map(|(path, site)| Finding {
                    gate: gate.name.clone(),
                    path,
                    site,
                }),
        );
    }
    Ok(out)
}

/// A path a scanner found at a load site: the first of `candidates` that is a tracked file is
/// loaded, or, when `dirs` allows it and none is, the first that is a directory holding tracked
/// files.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Found {
    /// The line of the site, from 1.
    line: usize,
    /// The repository paths it may name, in order.
    candidates: Vec<String>,
    /// Whether a directory counts.
    dirs: bool,
}

/// The tracked files.
struct Tree<'a> {
    files: BTreeSet<&'a str>,
}

impl<'a> Tree<'a> {
    fn new(files: &'a [String]) -> Self {
        Tree {
            files: files.iter().map(String::as_str).collect(),
        }
    }

    fn is_file(&self, path: &str) -> bool {
        self.files.contains(path)
    }

    /// The tracked files under the directory `dir`, which is not the root.
    fn under(&self, dir: &str) -> Vec<&'a str> {
        if dir.is_empty() {
            return Vec::new();
        }
        let prefix = format!("{dir}/");
        self.files
            .range::<str, _>((Bound::Included(prefix.as_str()), Bound::Unbounded))
            .take_while(|file| file.starts_with(&prefix))
            .copied()
            .collect()
    }
}

/// The read closure with each file read once.
struct Reader<'r> {
    read: &'r mut ReadFile<'r>,
    cache: HashMap<String, Option<String>>,
}

impl Reader<'_> {
    /// The file's text, or `None` when it is missing or not UTF-8.
    fn text(&mut self, path: &str) -> Result<Option<&str>, Unusable> {
        if !self.cache.contains_key(path) {
            let text = (self.read)(path)?.and_then(|bytes| String::from_utf8(bytes).ok());
            self.cache.insert(path.to_owned(), text);
        }
        Ok(self.cache[path].as_deref())
    }
}

/// The languages whose scripts are followed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Script {
    Python,
    Shell,
}

/// The language of the file `path` with `text`, by its extension or its `#!` line.
fn script(path: &str, text: &str) -> Option<Script> {
    if path.ends_with(".py") {
        return Some(Script::Python);
    }
    if path.ends_with(".sh") {
        return Some(Script::Shell);
    }
    let line = text.lines().next()?.strip_prefix("#!")?;
    let names: Vec<&str> = line
        .split_whitespace()
        .map(|word| word.rsplit('/').next().unwrap_or(word))
        .collect();
    if names.iter().any(|name| name.starts_with("python")) {
        Some(Script::Python)
    } else if names.iter().any(|name| matches!(*name, "sh" | "bash")) {
        Some(Script::Shell)
    } else {
        None
    }
}

/// Records `site` for `path`, keeping the first in sorted order.
fn add(loads: &mut BTreeMap<String, Site>, path: &str, site: Site) {
    match loads.get_mut(path) {
        Some(first) if *first <= site => {}
        Some(first) => *first = site,
        None => {
            loads.insert(path.to_owned(), site);
        }
    }
}

/// Every file `gate`'s command loads, transitively, with its first site.
fn walk(
    gate: &RunGate,
    tree: &Tree<'_>,
    reader: &mut Reader<'_>,
) -> Result<BTreeMap<String, Site>, Unusable> {
    let words = shlex_split(&gate.command).unwrap_or_default();
    let dirs = working_dirs(&words);
    let mut loads = BTreeMap::new();
    let mut queue: Vec<String> = Vec::new();

    for word in command_words(&words) {
        let word = word.trim_end_matches('/');
        let found = Found {
            line: 0,
            candidates: vec![word.to_owned()],
            dirs: true,
        };
        load(&found, Site::Command, tree, &mut loads, &mut queue);
    }

    let mut visited = HashSet::new();
    while let Some(file) = queue.pop() {
        if !visited.insert(file.clone()) {
            continue;
        }
        let Some(text) = reader.text(&file)? else {
            continue;
        };
        let found = match script(&file, text) {
            Some(Script::Python) => python::scan(&file, text, &dirs),
            Some(Script::Shell) => shell::scan(&file, text, &dirs),
            None => continue,
        };
        for found in found {
            let site = Site::Line {
                file: file.clone(),
                line: found.line,
            };
            load(&found, site, tree, &mut loads, &mut queue);
        }
    }
    Ok(loads)
}

/// Records what `found` names at `site`, queueing a loaded file to be read.
fn load(
    found: &Found,
    site: Site,
    tree: &Tree<'_>,
    loads: &mut BTreeMap<String, Site>,
    queue: &mut Vec<String>,
) {
    let candidates = || found.candidates.iter().filter(|path| !path.is_empty());
    if let Some(file) = candidates().find(|path| tree.is_file(path)) {
        add(loads, file, site);
        queue.push(file.clone());
        return;
    }
    if !found.dirs {
        return;
    }
    if let Some(files) = candidates()
        .map(|dir| tree.under(dir))
        .find(|files| !files.is_empty())
    {
        for file in files {
            add(loads, file, site.clone());
        }
    }
}

/// The directories a command runs in: the root, written as an empty path, and the directory
/// after each `cd ARG`, joined to the earlier ones as the plan floor joins them.
fn working_dirs(words: &[String]) -> Vec<String> {
    let mut dirs = vec![String::new()];
    let mut directory: Vec<&str> = Vec::new();
    for (index, word) in words.iter().enumerate() {
        if index > 0 && words[index - 1] == "cd" {
            let mut word = word.as_str();
            while let Some(rest) = word.strip_prefix("./") {
                word = rest;
            }
            directory.extend(
                word.split('/')
                    .filter(|segment| !matches!(*segment, "" | ".")),
            );
            dirs.push(directory.join("/"));
        }
    }
    dirs
}

/// Every literal include target outside `crates/` that a tracked Rust source names, with its
/// site.
fn includes(tree: &Tree<'_>, reader: &mut Reader<'_>) -> Result<Vec<(String, Site)>, Unusable> {
    let sources = Glob::new(RUST_SOURCES);
    let mut out = Vec::new();
    for file in tree.files.iter().filter(|file| sources.matches(file)) {
        let Some(text) = reader.text(file)? else {
            continue;
        };
        for (line, literal) in rust::scan(text) {
            let Some(target) = resolve(parent(file), &literal) else {
                continue;
            };
            if !target.starts_with("crates/") && tree.is_file(&target) {
                let site = Site::Line {
                    file: (*file).to_owned(),
                    line,
                };
                out.push((target, site));
            }
        }
    }
    Ok(out)
}

/// The directory of the repository path `path`, empty at the root.
fn parent(path: &str) -> &str {
    path.rsplit_once('/').map_or("", |(dir, _)| dir)
}

/// `segments` with the relative path `rel` appended: `.` and empty segments are dropped and
/// `..` drops one. `None` when `rel` is absolute or climbs above the root.
fn extend(mut segments: Vec<String>, rel: &str) -> Option<Vec<String>> {
    if rel.starts_with('/') {
        return None;
    }
    for segment in rel.split('/') {
        match segment {
            "" | "." => {}
            ".." => {
                segments.pop()?;
            }
            segment => segments.push(segment.to_owned()),
        }
    }
    Some(segments)
}

/// The repository path of `rel` from the directory `base`, as [`extend`] joins them.
fn resolve(base: &str, rel: &str) -> Option<String> {
    extend(segments(base), rel).map(|segments| segments.join("/"))
}

/// The segments of the repository path `path`; none at the root.
fn segments(path: &str) -> Vec<String> {
    path.split('/')
        .filter(|segment| !segment.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The candidates of a relative literal in a script: the path from each working directory.
fn from_dirs(dirs: &[String], literal: &str) -> Vec<String> {
    dirs.iter()
        .filter_map(|dir| resolve(dir, literal))
        .collect()
}
