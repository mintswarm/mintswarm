//! The crate part of the gate paths rule: the workspace members' Rust sources assigned to their
//! crates, their chains resolved and classed as build or test reads, the reads checked against
//! `crate_inputs`, and the package names checked against the members.

use std::collections::BTreeSet;

use mintswarm_config::Crates;

use super::rust::{self, Scan, Start, Step};
use super::{
    Finding, Inputs, Reader, Site, Tree, covers_dir, extend, parent, python, segments, shell,
};
use crate::exit::Unusable;
use crate::gate_select::Member;
use crate::glob::Glob;

/// How deep the returns of helpers that call helpers are followed.
const DEPTH: usize = 4;

/// What a read names.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Target {
    /// A repository path, a file or a directory.
    Path(String),
    /// A marker's glob.
    Glob(String),
    /// A literal that climbs above the repository root.
    Above(String),
}

impl Target {
    /// The path, glob or literal it names.
    fn text(&self) -> &str {
        match self {
            Target::Path(text) | Target::Glob(text) | Target::Above(text) => text,
        }
    }
}

/// A read outside its crate.
#[derive(Clone, Debug)]
struct Read {
    file: String,
    line: usize,
    target: Target,
    build: bool,
}

/// One member's Rust sources, scanned.
struct Crate<'m> {
    member: &'m Member,
    files: Vec<(String, Scan)>,
}

/// The unknown package names: each gate's `crates` entries in config order, then the
/// `crate_inputs` keys.
pub(super) fn names(inputs: &Inputs<'_>, members: &[Member]) -> Vec<Finding> {
    let known: BTreeSet<&str> = members.iter().map(|member| member.name.as_str()).collect();
    let mut out = Vec::new();
    for gate in inputs.run {
        if let Some(Crates::List(names)) = &gate.crates {
            out.extend(
                names
                    .iter()
                    .filter(|name| !known.contains(name.as_str()))
                    .map(|name| Finding::UnknownCrate {
                        owner: gate.name.clone(),
                        name: name.clone(),
                    }),
            );
        }
    }
    out.extend(
        inputs
            .crate_inputs
            .keys()
            .filter(|name| !known.contains(name.as_str()))
            .map(|name| Finding::UnknownCrate {
                owner: "crate_inputs".to_owned(),
                name: name.clone(),
            }),
    );
    out
}

/// The crate findings of every member's tracked Rust sources, unsorted.
pub(super) fn findings(
    inputs: &Inputs<'_>,
    members: &[Member],
    tree: &Tree<'_>,
    reader: &mut Reader<'_>,
) -> Result<Vec<Finding>, Unusable> {
    let mut crates: Vec<Crate<'_>> = members
        .iter()
        .map(|member| Crate {
            member,
            files: Vec::new(),
        })
        .collect();
    for file in tree.files.iter().filter(|file| file.ends_with(".rs")) {
        let Some(owner) = owner(members, file) else {
            continue;
        };
        if let Some(text) = reader.text(file)? {
            crates[owner]
                .files
                .push(((*file).to_owned(), rust::scan(text)));
        }
    }
    let mut out = Vec::new();
    for krate in &crates {
        let name = &krate.member.name;
        let mut reads = Vec::new();
        for (index, (file, scan)) in krate.files.iter().enumerate() {
            let site = |line: usize| Site::Line {
                file: file.clone(),
                line,
            };
            let (found, unmarked) = chain_reads(krate, index);
            reads.extend(found);
            out.extend(unmarked.into_iter().map(|line| Finding::Unmarked {
                krate: name.clone(),
                site: site(line),
            }));
            out.extend(
                scan.targets
                    .iter()
                    .map(|(line, literal)| Finding::BuildTarget {
                        krate: name.clone(),
                        site: site(*line),
                        literal: literal.clone(),
                    }),
            );
            for (line, script, at) in scripts(krate, index, tree, reader)? {
                out.push(Finding::Script {
                    krate: name.clone(),
                    site: site(line),
                    script,
                    line: at,
                });
            }
        }
        reads.sort_by(|a, b| {
            (&a.file, a.target.text(), a.line).cmp(&(&b.file, b.target.text(), b.line))
        });
        reads.dedup_by(|b, a| a.file == b.file && a.target.text() == b.target.text());
        let globs = inputs.crate_inputs.get(name).map_or(&[][..], Vec::as_slice);
        for read in &reads {
            let site = Site::Line {
                file: read.file.clone(),
                line: read.line,
            };
            let target = shown(&read.target, tree);
            if !read.build {
                out.push(Finding::TestRead {
                    krate: name.clone(),
                    site,
                    target,
                });
            } else if !globs.iter().any(|glob| covers(glob, &read.target, tree)) {
                out.push(Finding::BuildRead {
                    krate: name.clone(),
                    site,
                    target,
                });
            }
        }
        for glob in globs {
            let touched = |build: bool| {
                reads
                    .iter()
                    .filter(|read| read.build == build && touches(glob, &read.target, tree))
                    .min_by_key(|read| (&read.file, read.line))
            };
            if let (Some(read), None) = (touched(false), touched(true)) {
                out.push(Finding::TestOnlyInput {
                    krate: name.clone(),
                    glob: glob.clone(),
                    site: Site::Line {
                        file: read.file.clone(),
                        line: read.line,
                    },
                });
            }
        }
    }
    Ok(out)
}

/// The index of the member that owns `file`: the one with the longest directory holding it, a
/// member at the root last.
fn owner(members: &[Member], file: &str) -> Option<usize> {
    members
        .iter()
        .enumerate()
        .filter(|(_, member)| {
            member.dir.is_empty() || file.starts_with(&format!("{}/", member.dir))
        })
        .max_by_key(|(_, member)| member.dir.len())
        .map(|(index, _)| index)
}

/// Whether `path`, given as segments, lies in the directory `dir`, given as segments.
fn inside(path: &[String], dir: &[String]) -> bool {
    path.starts_with(dir)
}

/// The path `steps` reach from `base`; `None` when one is absolute or climbs above the root.
fn walk(base: Option<Vec<String>>, steps: &[Step]) -> Option<Vec<String>> {
    steps.iter().try_fold(base?, |mut path, step| match step {
        Step::Join { literal, .. } if literal.starts_with('/') => None,
        Step::Join { literal, .. } => extend(path, literal),
        Step::Parent => path.pop().map(|_| path),
    })
}

/// Where a chain of file `index` that starts at `start` starts, as segments.
fn base(krate: &Crate<'_>, index: usize, start: &Start, depth: usize) -> Option<Vec<String>> {
    let here = || Some(segments(parent(&krate.files[index].0)));
    match start {
        Start::Manifest => Some(segments(&krate.member.dir)),
        Start::Site => here(),
        Start::Call(name) => returned(krate, index, name, depth).or_else(here),
    }
}

/// The path the function `name` returns, by its definition in file `index` or else its only
/// definition with a returned chain in the crate.
fn returned(krate: &Crate<'_>, index: usize, name: &str, depth: usize) -> Option<Vec<String>> {
    if depth >= DEPTH {
        return None;
    }
    let defined = |file: usize| {
        krate.files[file]
            .1
            .functions
            .iter()
            .filter(|function| function.name == name)
            .find_map(|function| function.returns)
            .map(|chain| (file, chain))
    };
    let (file, chain) = defined(index).or_else(|| {
        let mut all = (0..krate.files.len()).filter_map(defined);
        match (all.next(), all.next()) {
            (Some(only), None) => Some(only),
            _ => None,
        }
    })?;
    let chain = &krate.files[file].1.chains[chain];
    walk(base(krate, file, &chain.start, depth + 1), &chain.steps)
}

/// Whether `file`, in the crate directory `dir`, is a `src/` file outside any `tests` directory
/// and not named `tests.rs`.
fn source(file: &str, dir: &str) -> bool {
    let rest = if dir.is_empty() {
        file
    } else {
        file.strip_prefix(dir).unwrap_or("").trim_start_matches('/')
    };
    rest.strip_prefix("src/").is_some_and(|rest| {
        let parts: Vec<&str> = rest.split('/').collect();
        !parts[..parts.len() - 1].contains(&"tests") && parts.last() != Some(&"tests.rs")
    })
}

/// Whether `file` is a test file: under a `tests` directory or named `tests.rs`.
fn test_file(file: &str) -> bool {
    let parts: Vec<&str> = file.split('/').collect();
    parts[..parts.len() - 1].contains(&"tests") || parts.last() == Some(&"tests.rs")
}

/// The reads of file `index` outside the crate, and the lines of its unmarked uses that do not
/// resolve.
fn chain_reads(krate: &Crate<'_>, index: usize) -> (Vec<Read>, Vec<usize>) {
    let (file, scan) = &krate.files[index];
    let dir = &krate.member.dir;
    let crate_dir = segments(dir);
    let build_script = *file
        == if dir.is_empty() {
            "build.rs".to_owned()
        } else {
            format!("{dir}/build.rs")
        };
    let in_test = |line: &usize| {
        scan.tests
            .iter()
            .any(|(first, last)| first <= line && line <= last)
    };
    let embeds: Vec<usize> = scan
        .chains
        .iter()
        .filter(|chain| chain.include && !chain.test && source(file, dir))
        .filter_map(|chain| chain.marker)
        .collect();
    let mut reads = Vec::new();
    let mut unmarked = Vec::new();
    for chain in &scan.chains {
        let build = build_script || (chain.include && !chain.test && source(file, dir));
        let helper = match &chain.start {
            Start::Call(name) => returned(krate, index, name, 0).is_some(),
            _ => false,
        };
        let mut path = base(krate, index, &chain.start, 0);
        let mut joined_inside = false;
        for step in &chain.steps {
            let Step::Join { literal, line } = step else {
                path = walk(path, std::slice::from_ref(step));
                continue;
            };
            if literal.starts_with('/') {
                path = None;
                break;
            }
            let next = walk(path, std::slice::from_ref(step));
            let leaves = !next.as_deref().is_some_and(|next| inside(next, &crate_dir));
            if leaves
                && literal.split('/').any(|part| part == "..")
                && !scan.markers.contains_key(line)
            {
                let target = next.as_ref().map_or_else(
                    || Target::Above(literal.clone()),
                    |next| Target::Path(next.join("/")),
                );
                reads.push(Read {
                    file: file.clone(),
                    line: *line,
                    target,
                    build,
                });
            }
            joined_inside = !leaves;
            path = next;
        }
        if helper {
            // A marker on the chain's own lines silences it, as it silences a climbing literal.
            let silenced = std::iter::once(chain.line)
                .chain(chain.steps.iter().filter_map(|step| match step {
                    Step::Join { line, .. } => Some(*line),
                    Step::Parent => None,
                }))
                .any(|line| scan.markers.contains_key(&line));
            if let Some(path) = path.filter(|path| !silenced && !inside(path, &crate_dir)) {
                reads.push(Read {
                    file: file.clone(),
                    line: chain.line,
                    target: Target::Path(path.join("/")),
                    build,
                });
            }
            continue;
        }
        if chain.start != Start::Manifest || chain.marked {
            continue;
        }
        if chain.steps.is_empty() || !(chain.whole || joined_inside) {
            unmarked.push(chain.line);
        } else if let Some(path) = path.filter(|path| !inside(path, &crate_dir)) {
            reads.push(Read {
                file: file.clone(),
                line: chain.line,
                target: Target::Path(path.join("/")),
                build,
            });
        }
    }
    let prefix = format!("{dir}/");
    for (line, globs) in &scan.markers {
        for glob in globs
            .iter()
            .filter(|glob| !dir.is_empty() && !glob.starts_with(&prefix))
        {
            reads.push(Read {
                file: file.clone(),
                line: *line,
                target: Target::Glob(glob.clone()),
                build: build_script || (embeds.contains(line) && !in_test(line)),
            });
        }
    }
    (reads, unmarked)
}

/// The scripts a test file `index` runs whose code leaves the crate: the line naming each, the
/// script and its first climbing line.
fn scripts(
    krate: &Crate<'_>,
    index: usize,
    tree: &Tree<'_>,
    reader: &mut Reader<'_>,
) -> Result<Vec<(usize, String, usize)>, Unusable> {
    let (file, scan) = &krate.files[index];
    if !scan.runs || !test_file(file) {
        return Ok(Vec::new());
    }
    let dir = &krate.member.dir;
    let in_crate = tree.under(dir);
    let script = |path: &str| path.ends_with(".py") || path.ends_with(".sh");
    let mut named: Vec<(String, usize)> = Vec::new();
    for chain in &scan.chains {
        if let Some(path) = walk(base(krate, index, &chain.start, 0), &chain.steps) {
            let path = path.join("/");
            if script(&path) && in_crate.contains(&path.as_str()) {
                named.push((path, chain.line));
            }
        }
        for step in &chain.steps {
            let Step::Join { literal, line } = step else {
                continue;
            };
            let literal = literal.trim_start_matches("./");
            if !script(literal) {
                continue;
            }
            let suffix = format!("/{literal}");
            named.extend(
                in_crate
                    .iter()
                    .filter(|path| path.ends_with(&suffix))
                    .map(|path| ((*path).to_owned(), *line)),
            );
        }
    }
    named.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
    named.dedup_by(|b, a| a.0 == b.0);
    let mut out = Vec::new();
    for (path, line) in named {
        let Some(text) = reader.text(&path)? else {
            continue;
        };
        let climbs = if path.ends_with(".py") {
            python::escapes(text)
        } else {
            shell::escapes(text)
        };
        if let Some(first) = climbs.first() {
            out.push((line, path, *first));
        }
    }
    Ok(out)
}

/// The target as a finding shows it: a directory holding tracked files ends in `/`.
fn shown(target: &Target, tree: &Tree<'_>) -> String {
    match target {
        Target::Path(path) if path.is_empty() => "./".to_owned(),
        Target::Path(path) if !tree.under(path).is_empty() => format!("{path}/"),
        target => target.text().to_owned(),
    }
}

/// Whether the `crate_inputs` glob `glob` covers the read of `target`: a file it matches, a
/// directory by [`covers_dir`], a marker glob equal to it or whose tracked files it all matches.
fn covers(glob: &str, target: &Target, tree: &Tree<'_>) -> bool {
    let matcher = Glob::new(glob);
    match target {
        Target::Path(path) if !tree.under(path).is_empty() => covers_dir(glob, path),
        Target::Path(path) => matcher.matches_ci(path),
        Target::Glob(marker) => {
            let equal = glob == marker;
            let marker = Glob::new(marker);
            let mut files = tree
                .files
                .iter()
                .filter(|file| marker.matches_ci(file))
                .peekable();
            equal || (files.peek().is_some() && files.all(|file| matcher.matches_ci(file)))
        }
        Target::Above(_) => false,
    }
}

/// Whether the `crate_inputs` glob `glob` touches the read of `target`: it covers it, or it
/// matches a tracked file the read takes in.
fn touches(glob: &str, target: &Target, tree: &Tree<'_>) -> bool {
    if covers(glob, target, tree) {
        return true;
    }
    let matcher = Glob::new(glob);
    match target {
        Target::Path(path) => tree.under(path).iter().any(|file| matcher.matches_ci(file)),
        Target::Glob(marker) => {
            let marker = Glob::new(marker);
            tree.files
                .iter()
                .any(|file| marker.matches_ci(file) && matcher.matches_ci(file))
        }
        Target::Above(_) => false,
    }
}
