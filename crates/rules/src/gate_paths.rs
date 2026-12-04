//! The gate paths rule: what a gate's command loads that its `paths` do not cover, and the reads
//! of each workspace crate's Rust sources that leave the crate.
//!
//! [`findings`] gives three groups, in this order.
//!
//! **Argument coverage.** For each `gates.run` entry that declares `paths` or `crates` (a gate
//! with `paths: []`, or with neither, always runs and is exempt), it starts from the command's
//! words, as the plan floor derives them, with each `NAME=path` word read as its value, and
//! follows the load sites of every script it reaches:
//!
//! - a command word that is a tracked file, or a directory holding tracked files, is a load at
//!   the site `command`; a word under `build/` is a build output and is not, and neither is the
//!   root, a word such as `.` that names the repository itself: only `**` could cover it, and a
//!   gate whose `paths` hold `**` is selected by every change, so a gate that reads the whole
//!   tree is left undeclared instead; the word after `cargo` and its global flags (`+toolchain`,
//!   `--locked`, and `-C` and `--config` with their values) is cargo's subcommand and is never a
//!   load, and neither are the values of `--color` and `-Z`, while the values of `-C` and
//!   `--config` still are;
//! - a loaded Python script (`.py`, or a `#!` line naming `python`) is read for anchored `Path`
//!   chains that end in a literal join, `spec_from_file_location` and subprocess argv entries;
//! - a loaded shell script (`.sh`, or a `#!` line naming `sh` or `bash`) is read for `source`,
//!   `.`, `bash` and `python3` with a literal path.
//!
//! A directory a script names is expanded to its files, which are loads but are not read. Strings
//! in no load-site position, comments and docstrings are data and give nothing. A file is covered
//! by a glob of the gate's `paths`, or of `gates.run_all` other than the config's source paths
//! themselves, that matches it; a command-word directory only by `**` or a glob ending in `/**`
//! whose part before it matches the directory or one of its ancestors. So a source path of the
//! config is never covered implicitly. Each uncovered path gives one [`Finding::Uncovered`] per
//! gate, at its first site in sorted order.
//!
//! **Package names.** A `crates` list entry or a `gates.crate_inputs` key that names no
//! workspace member is a [`Finding::UnknownCrate`].
//!
//! **Crate reads.** Each tracked `.rs` file belongs to the member whose directory is the longest
//! that holds it. Its `CARGO_MANIFEST_DIR` uses, path-forming literals and `// gate-inputs:`
//! markers give reads; a read is a build read when its site is the crate's `build.rs`, or a
//! literal `include_str!` or `include_bytes!` in a `src/` file outside any `tests` directory and
//! not named `tests.rs`, and a test read otherwise:
//!
//! - a use resolves when it is joined to literals inside `Path::new(…)`, `PathBuf::from(…)` or
//!   `concat!(…)`, followed by `.join("<lit>")` and `.parent()` steps, and also when a
//!   non-literal follows a literal step into the crate; any other use, the bare crate root bound,
//!   returned or passed on among them, needs a marker, `// gate-inputs: <glob>[, …]` or
//!   `// gate-inputs: none`, on its line, on the comment lines directly above its statement, or
//!   above its function, and is otherwise a [`Finding::Unmarked`]. A marker's globs outside the
//!   crate are reads at its line;
//! - a literal with a `..` part in the argument of `include_*!`, `.join`, `Path::new`,
//!   `PathBuf::from` or a `concat!` holding the crate directory, resolved from the crate
//!   directory when its chain starts there (or at a call of a function returning such a chain)
//!   and from the site's directory otherwise, is a read of its target when that leaves the crate,
//!   unless a marker sits on its own line;
//! - a resolved use whose path leaves the crate is a read of it;
//! - a build read not covered by the crate's `crate_inputs` is a [`Finding::BuildRead`], every
//!   test read is a [`Finding::TestRead`], and a `crate_inputs` entry that test reads touch and
//!   no build read does is a [`Finding::TestOnlyInput`];
//! - a string literal without whitespace whose path parts hold `build` then `target` is a
//!   [`Finding::BuildTarget`];
//! - a test file that runs `python3`, `python`, `bash` or `sh` runs the tracked in-crate `.py`
//!   and `.sh` files it names by a resolved chain or a `.join` literal; such a script whose code
//!   leaves the crate is a [`Finding::Script`].
//!
//! The crate findings come by crate, then file, then line. The rule does no I/O: the caller lists
//! the tracked files, reads them through a closure and gives the workspace members.

mod crates;
mod python;
mod rust;
mod shell;

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::ops::Bound;

use mintswarm_config::{RepoConfig, RunGate, shlex_split};

use crate::exit::Unusable;
use crate::gate_select::Member;
use crate::glob::Glob;
use crate::plan_floor::config::command_words;

/// The closure that gives a tracked file's bytes, or `None` when it has none.
pub type ReadFile<'r> = dyn FnMut(&str) -> Result<Option<Vec<u8>>, Unusable> + 'r;

/// The parts of the config the rule reads.
#[derive(Clone, Copy, Debug)]
pub struct Inputs<'a> {
    /// `pipeline.gates.run`, in config order.
    pub run: &'a [RunGate],
    /// `pipeline.gates.run_all`.
    pub run_all: &'a [String],
    /// `pipeline.gates.crate_inputs`, by crate name.
    pub crate_inputs: &'a BTreeMap<String, Vec<String>>,
    /// The paths of the config's source documents, which `run_all` never covers implicitly.
    pub sources: &'a [String],
}

impl<'a> Inputs<'a> {
    /// The parts of `config` the rule reads, with the paths of its source documents `sources`.
    pub fn new(config: &'a RepoConfig, sources: &'a [String]) -> Self {
        Inputs {
            run: config.gates(),
            run_all: config.run_all(),
            crate_inputs: config.crate_inputs(),
            sources,
        }
    }
}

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

/// One finding. A path shown for a directory ends in `/`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Finding {
    /// A loaded path the gate's `paths` do not cover.
    Uncovered {
        /// The gate.
        gate: String,
        /// The loaded path.
        path: String,
        /// The first site, in sorted order, that loads it.
        site: Site,
    },
    /// A `crates` entry of the gate `owner`, or a `crate_inputs` key when `owner` is
    /// `crate_inputs`, that names no workspace member.
    UnknownCrate {
        /// The gate's name or `crate_inputs`.
        owner: String,
        /// The name.
        name: String,
    },
    /// A build read outside the crate that its `crate_inputs` do not cover.
    BuildRead {
        /// The crate.
        krate: String,
        /// The read's site.
        site: Site,
        /// What it reads: a path or a marker's glob.
        target: String,
    },
    /// A test or run-time read outside the crate.
    TestRead {
        /// The crate.
        krate: String,
        /// The read's site.
        site: Site,
        /// What it reads: a path or a marker's glob.
        target: String,
    },
    /// A `CARGO_MANIFEST_DIR` use that does not resolve, without a marker.
    Unmarked {
        /// The crate.
        krate: String,
        /// The use.
        site: Site,
    },
    /// A string literal naming a `build/target` path.
    BuildTarget {
        /// The crate.
        krate: String,
        /// The literal's site.
        site: Site,
        /// The literal.
        literal: String,
    },
    /// A test running an in-crate script whose code leaves the crate.
    Script {
        /// The crate.
        krate: String,
        /// Where the test names the script.
        site: Site,
        /// The script.
        script: String,
        /// The script's first line that leaves the crate, from 1.
        line: usize,
    },
    /// A `crate_inputs` entry that test reads touch and no build read does.
    TestOnlyInput {
        /// The crate.
        krate: String,
        /// The entry.
        glob: String,
        /// The first test read it touches.
        site: Site,
    },
}

impl Finding {
    /// The crate, the site's file and line of a crate finding; `None` for the others.
    fn crate_key(&self) -> Option<(&str, &Site)> {
        match self {
            Finding::Uncovered { .. } | Finding::UnknownCrate { .. } => None,
            Finding::BuildRead { krate, site, .. }
            | Finding::TestRead { krate, site, .. }
            | Finding::Unmarked { krate, site }
            | Finding::BuildTarget { krate, site, .. }
            | Finding::Script { krate, site, .. }
            | Finding::TestOnlyInput { krate, site, .. } => Some((krate, site)),
        }
    }
}

impl fmt::Display for Finding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Finding::Uncovered { gate, path, site } => {
                write!(
                    f,
                    "{gate}: {path} is not covered by its paths, loaded at {site}"
                )
            }
            Finding::UnknownCrate { owner, name } => {
                write!(f, "{owner}: {name} is not a workspace member")
            }
            Finding::BuildRead {
                krate,
                site,
                target,
            } => write!(
                f,
                "{krate}: {site} is a build read of {target}, not covered by its crate_inputs"
            ),
            Finding::TestRead {
                krate,
                site,
                target,
            } => write!(f, "{krate}: {site} reads {target}, outside the crate"),
            Finding::Unmarked { krate, site } => write!(
                f,
                "{krate}: {site} uses CARGO_MANIFEST_DIR in a form that does not resolve, without a gate-inputs marker"
            ),
            Finding::BuildTarget {
                krate,
                site,
                literal,
            } => write!(f, "{krate}: {site} names the build/target path {literal}"),
            Finding::Script {
                krate,
                site,
                script,
                line,
            } => write!(
                f,
                "{krate}: {site} runs {script}, which leaves the crate at line {line}"
            ),
            Finding::TestOnlyInput { krate, glob, site } => write!(
                f,
                "{krate}: crate_inputs entry {glob} is read only by tests, first at {site}"
            ),
        }
    }
}

/// Whether `gate` is held to argument coverage: it declares `paths` or `crates`, and its `paths`
/// are not an empty list.
fn checked(gate: &RunGate) -> bool {
    match gate.paths.as_deref() {
        Some([]) => false,
        Some(_) => true,
        None => gate.crates.is_some(),
    }
}

/// Whether the glob `glob` covers the whole directory `dir`: it is `**`, or it ends in `/**` and
/// its part before that matches `dir` or one of its ancestors, case-insensitively.
fn covers_dir(glob: &str, dir: &str) -> bool {
    if glob == "**" {
        return true;
    }
    let Some(prefix) = glob.strip_suffix("/**") else {
        return false;
    };
    let prefix = Glob::new(prefix);
    let mut at = dir;
    loop {
        if prefix.matches_ci(at) {
            return true;
        }
        match at.rsplit_once('/') {
            Some((up, _)) => at = up,
            None => return false,
        }
    }
}

/// Whether `path`, a directory when `dir` is set, is covered for `gate`: by a glob of its `paths`
/// or of `run_all` other than one of the config's source paths `sources`, a file when the glob
/// matches it and a directory when the glob is `**` or ends in `/**` with its part before
/// matching the directory or an ancestor. Globs match case-insensitively, as selection matches
/// them.
pub fn covered(
    gate: &RunGate,
    run_all: &[String],
    sources: &[String],
    path: &str,
    dir: bool,
) -> bool {
    let own = gate.paths.as_deref().unwrap_or_default();
    own.iter()
        .chain(run_all.iter().filter(|glob| !sources.contains(glob)))
        .any(|glob| {
            if dir {
                covers_dir(glob, path)
            } else {
                Glob::new(glob).matches_ci(path)
            }
        })
}

/// The findings for `inputs`, given the workspace `members`, the tracked `files` and `read`,
/// which gives a tracked file's bytes or `None`: the uncovered loads in config order of the gates,
/// then by path; then the unknown package names; then the crate findings by crate, file and line.
pub fn findings(
    inputs: Inputs<'_>,
    members: &[Member],
    files: &[String],
    read: &mut ReadFile<'_>,
) -> Result<Vec<Finding>, Unusable> {
    let tree = Tree::new(files);
    let mut reader = Reader {
        read,
        cache: HashMap::new(),
    };
    let mut out = Vec::new();
    for gate in inputs.run.iter().filter(|gate| checked(gate)) {
        let loads = walk(gate, &tree, &mut reader)?;
        out.extend(
            loads
                .into_iter()
                .filter(|(load, _)| {
                    !covered(gate, inputs.run_all, inputs.sources, &load.path, load.dir)
                })
                .map(|(load, site)| Finding::Uncovered {
                    gate: gate.name.clone(),
                    path: load.shown(),
                    site,
                }),
        );
    }
    out.extend(crates::names(&inputs, members));
    let mut found = crates::findings(&inputs, members, &tree, &mut reader)?;
    found.sort_by(|a, b| a.crate_key().cmp(&b.crate_key()));
    out.extend(found);
    Ok(out)
}

/// A loaded path, a directory when `dir` is set.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Load {
    path: String,
    dir: bool,
}

impl Load {
    /// The path as a finding shows it: a directory ends in `/`.
    fn shown(&self) -> String {
        if self.dir {
            format!("{}/", self.path)
        } else {
            self.path.clone()
        }
    }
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

/// Records `site` for `load`, keeping the first in sorted order.
fn add(loads: &mut BTreeMap<Load, Site>, load: Load, site: Site) {
    match loads.get_mut(&load) {
        Some(first) if *first <= site => {}
        Some(first) => *first = site,
        None => {
            loads.insert(load, site);
        }
    }
}

/// A file load.
fn file(path: &str) -> Load {
    Load {
        path: path.to_owned(),
        dir: false,
    }
}

/// `word` with a leading `NAME=` taken away, `NAME` a shell variable name.
fn assigned(word: &str) -> &str {
    match word.split_once('=') {
        Some((name, value))
            if name.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') =>
        {
            value
        }
        _ => word,
    }
}

/// The indices of `words` that are cargo's subcommand or the value of its `--color` or `-Z`
/// flag; the values of `-C` and `--config` are stepped over but stay loads.
fn cargo_words(words: &[String]) -> HashSet<usize> {
    let mut marked = HashSet::new();
    for (i, word) in words.iter().enumerate() {
        if word != "cargo" {
            continue;
        }
        let mut j = i + 1;
        while let Some(flag) = words.get(j).filter(|w| w.starts_with(['+', '-'])) {
            if matches!(flag.as_str(), "--color" | "-Z") {
                marked.insert(j + 1);
                j += 2;
            } else if matches!(flag.as_str(), "--config" | "-C") {
                j += 2;
            } else {
                j += 1;
            }
        }
        if let Some(sub) = words.get(j)
            && !matches!(sub.as_str(), "&&" | "||" | ";" | "|")
        {
            marked.insert(j);
        }
    }
    marked
}

/// The index of the word of `words` that each output of [`command_words`] comes from.
fn origins(words: &[String]) -> Vec<usize> {
    let mut out = Vec::new();
    for k in 0..words.len() {
        let extra = command_words(&words[..=k]).len() - command_words(&words[..k]).len();
        out.extend(std::iter::repeat_n(k, extra));
    }
    out
}

/// Every path `gate`'s command loads, transitively, with its first site.
fn walk(
    gate: &RunGate,
    tree: &Tree<'_>,
    reader: &mut Reader<'_>,
) -> Result<BTreeMap<Load, Site>, Unusable> {
    let words: Vec<String> = shlex_split(&gate.command)
        .unwrap_or_default()
        .iter()
        .map(|word| assigned(word).to_owned())
        .collect();
    let dirs = working_dirs(&words);
    let mut loads = BTreeMap::new();
    let mut queue: Vec<String> = Vec::new();

    let skipped = cargo_words(&words);
    for (word, origin) in command_words(&words).into_iter().zip(origins(&words)) {
        if skipped.contains(&origin) {
            continue;
        }
        let Some(path) = resolve("", &word).filter(|path| !path.is_empty()) else {
            continue;
        };
        if path == "build" || path.starts_with("build/") {
            continue;
        }
        if tree.is_file(&path) {
            add(&mut loads, file(&path), Site::Command);
            queue.push(path);
        } else if !tree.under(&path).is_empty() {
            add(&mut loads, Load { path, dir: true }, Site::Command);
        }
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

/// Records what `found` names at `site`, queueing a loaded file to be read; a directory gives
/// each of its files.
fn load(
    found: &Found,
    site: Site,
    tree: &Tree<'_>,
    loads: &mut BTreeMap<Load, Site>,
    queue: &mut Vec<String>,
) {
    let candidates = || found.candidates.iter().filter(|path| !path.is_empty());
    if let Some(path) = candidates().find(|path| tree.is_file(path)) {
        add(loads, file(path), site);
        queue.push(path.clone());
        return;
    }
    if !found.dirs {
        return;
    }
    if let Some(files) = candidates()
        .map(|dir| tree.under(dir))
        .find(|files| !files.is_empty())
    {
        for path in files {
            add(loads, file(path), site.clone());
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
