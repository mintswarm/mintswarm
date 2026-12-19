//! `mintswarm-runner tool check experimental --worktree DIR --config FILE [--markdown PATH...]`:
//! checks that production code does not depend on experimental code, by the rule of
//! [`mintswarm_rules::experimental`]: no tracked file outside the folders of
//! `pipeline.experimental_folders` names a path into them. It holds no project's own values: the
//! folders come only from `--config`, and the Markdown to search only from `--markdown`.
//!
//! # Inputs
//!
//! - `--worktree DIR`: a directory of the checkout whose commit at `HEAD` is searched.
//!   Uncommitted edits are not seen.
//! - `--config FILE`: the repository config, read as it stands on the filesystem. It must load.
//! - `--markdown PATH`, repeatable: a file or a directory, from the top of the repository, whose
//!   Markdown holds commands that are run, such as an agent's skills. One that names no Markdown
//!   file of the commit is refused, since a wrong path would leave that Markdown unsearched.
//!
//! # What is searched
//!
//! Every file of the commit outside the folders, and the target of every symlink there, except:
//!
//! - Markdown files, the `.md` ones, whose prose may name a folder, but for those at or under a
//!   `--markdown` path;
//! - ignore files, such as `.gitignore`, which the rule reads as naming no dependency;
//! - the file at `--config`, whose folder list and component paths name a folder by right. Only
//!   the commands it holds are searched: those of `pipeline.gates.run`, `pipeline.gates.format`
//!   and `pipeline.gates.toolchain`, and every item of the command of each converter of
//!   `pipeline.gates.report`.
//!
//! # Output
//!
//! The output is stable; gates and tests diff it. On stdout comes one line per path and line,
//! `<file>:<line>: <path>`, sorted by file, then line, the path as [`Reference::path`] gives
//! it. A symlink is reported at line 1 with its target, and so is a path of a command that stands
//! on no one line of the config.
//!
//! It exits 1 with any line and 0 with none, which no listed folder also gives. A missing,
//! repeated or unknown argument, a config that does not load, a directory in no repository or
//! without a commit, or a failed read is one `check experimental: ` line on stderr, exit 2 and
//! nothing on stdout.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use mintswarm_config::{RepoConfig, load_repo_config};
use mintswarm_domain::vcs::Vcs;
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::experimental::{
    Reference, command_references, inside, points_into, references,
};
use serde_json::Value;

use super::{path_flags, read};
use crate::exec::git::{GitError, GitStore, read_blobs};
use crate::tool::changed::failure;

/// The usage line, appended to the argument refusals.
pub const USAGE: &str = "usage: mintswarm-runner tool check experimental --worktree DIR \
                         --config FILE [--markdown PATH...]";

/// The git mode of a symlink, whose bytes are its target.
const SYMLINK: u32 = 0o120000;
/// The git mode of a gitlink, which has no bytes to read.
const GITLINK: u32 = 0o160000;

/// One path into a listed folder: the file, the line and the path.
type Finding = (String, usize, String);

/// Runs the check on `argv`, the arguments after `tool check experimental` exactly as given, in
/// the working directory `cwd`. Failures to write either stream are ignored.
pub fn run(
    argv: &[OsString],
    cwd: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match check(argv, cwd) {
        Ok(findings) => {
            for (file, line, path) in &findings {
                let _ = writeln!(stdout, "{file}:{line}: {path}");
            }
            let _ = stdout.flush();
            Ok(if findings.is_empty() {
                Verdict::Clean
            } else {
                Verdict::Hit
            })
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "check experimental: {unusable}");
            Err(unusable)
        }
    }
}

fn check(argv: &[OsString], cwd: &Path) -> Result<Vec<Finding>, Unusable> {
    let (worktree, config_path, markdown) = arguments(argv, cwd)?;
    let shown = config_path.display();
    let text = String::from_utf8(read(&config_path)?)
        .map_err(|_| Unusable::new(format!("{shown} is not UTF-8")))?;
    let config = load_repo_config(&text)
        .map_err(|error| Unusable::new(format!("{shown} does not load: {error}")))?;
    let folders = config.experimental_folders();

    let checkout = match GitStore::open_checkout(&worktree) {
        Ok(checkout) => checkout,
        Err(GitError::NotInRepository(_)) => return Err(Unusable::new("not in a repository")),
        Err(error) => return Err(failure(&error)),
    };
    let head = checkout
        .head
        .as_ref()
        .ok_or_else(|| Unusable::new("HEAD is not a commit"))?;
    if folders.is_empty() {
        return Ok(Vec::new());
    }
    let config_file = below(&checkout.top, &config_path);

    let store = &checkout.store;
    let mut findings = command_findings(
        &config,
        &text,
        config_file.as_deref().unwrap_or(&shown.to_string()),
    );
    let mut searched = store.list_tree(head).map_err(|error| failure(&error))?;
    for path in &markdown {
        let one = std::slice::from_ref(path);
        if !searched.iter().any(|entry| {
            let file = String::from_utf8_lossy(&entry.path.0);
            is_markdown(entry.mode, &file) && inside(one, &file)
        }) {
            let problem = format!("--markdown {path:?} names no Markdown file of the commit");
            return Err(Unusable::new(problem));
        }
    }
    searched.retain(|entry| {
        let file = String::from_utf8_lossy(&entry.path.0);
        entry.mode != GITLINK
            && (!is_markdown(entry.mode, &file) || inside(&markdown, &file))
            && !inside(folders, &file)
            && Some(file.as_ref()) != config_file.as_deref()
    });
    let ids: Vec<_> = searched.iter().map(|entry| &entry.blob).collect();
    let blobs = read_blobs(store, &ids).map_err(|error| failure(&error))?;
    for (entry, bytes) in searched.iter().zip(&blobs) {
        let file = String::from_utf8_lossy(&entry.path.0).into_owned();
        let text = String::from_utf8_lossy(bytes);
        if entry.mode == SYMLINK {
            if points_into(folders, &file, &text) {
                findings.push((file, 1, text.into_owned()));
            }
            continue;
        }
        for Reference { line, path } in references(folders, &file, &text) {
            findings.push((file.clone(), line, path));
        }
    }
    findings.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
    Ok(findings)
}

/// The worktree and the config, each given once and joined to `cwd` when relative, and the
/// `--markdown` paths without a leading `./` or a trailing `/`.
fn arguments(argv: &[OsString], cwd: &Path) -> Result<(PathBuf, PathBuf, Vec<String>), Unusable> {
    let names = ["--worktree", "--config"];
    let mut values = path_flags(argv, &names, &["--markdown"], USAGE)?;
    let markdown = values.pop().unwrap_or_default();
    let markdown = markdown
        .iter()
        .map(|path| {
            let path = path.to_string_lossy();
            let path = path.trim_start_matches("./").trim_end_matches('/');
            path.to_owned()
        })
        .collect();
    let mut once = values
        .iter()
        .zip(names)
        .map(|(given, name)| match &given[..] {
            [value] => Ok(cwd.join(value)),
            _ => Err(Unusable::new(format!("{name} given twice; {USAGE}"))),
        });
    let mut next = || once.next().expect("a list for each required flag");
    Ok((next()?, next()?, markdown))
}

/// Whether the entry of `mode` at `file` is a Markdown file, which a symlink is not.
fn is_markdown(mode: u32, file: &str) -> bool {
    mode != SYMLINK && file.to_ascii_lowercase().ends_with(".md")
}

/// `path` from the top of the worktree `top`, `/`-separated; `None` when it lies outside it.
fn below(top: &Path, path: &Path) -> Option<String> {
    let path = path.canonicalize().ok()?;
    let relative = path.strip_prefix(top.canonicalize().ok()?).ok()?;
    relative.to_str().map(str::to_owned)
}

/// Every command `config` holds: those of the gates, the formatters and the toolchain probes,
/// and each item of a converter's command as a quoted string, so an item that is exactly a
/// folder is read as one.
fn commands(config: &RepoConfig) -> Vec<String> {
    let gates = config.gates().iter().map(|gate| gate.command.clone());
    let formatters = config.formatters().iter().map(|f| f.command.clone());
    let converters = config
        .value()
        .pointer("/pipeline/gates/report/converters")
        .and_then(Value::as_object)
        .into_iter()
        .flat_map(|converters| converters.values())
        .filter_map(|converter| converter["command"].as_array())
        .flatten()
        .filter_map(Value::as_str)
        .map(|item| format!("\"{item}\""));
    gates
        .chain(formatters)
        .chain(converters)
        .chain(config.toolchain().iter().cloned())
        .collect()
}

/// The paths the commands of `config` name, each at every line of its `text`, the file `file`,
/// where a command names it.
fn command_findings(config: &RepoConfig, text: &str, file: &str) -> Vec<Finding> {
    let folders = config.experimental_folders();
    let mut named: Vec<String> = Vec::new();
    for command in commands(config) {
        for Reference { path, .. } in command_references(folders, file, &command) {
            if !named.contains(&path) {
                named.push(path);
            }
        }
    }
    let lines = command_lines(text);
    let mut findings = Vec::new();
    for path in named {
        let before = findings.len();
        for (line, text) in &lines {
            if command_references(folders, file, text)
                .iter()
                .any(|found| found.path == path)
            {
                findings.push((file.to_owned(), *line, path.clone()));
            }
        }
        if findings.len() == before {
            // An unquoted list item that is exactly a folder.
            let line = lines.iter().find(|(_, text)| {
                text.split(['[', ']', ','])
                    .any(|item| item.trim().trim_start_matches("- ") == path)
            });
            findings.push((file.to_owned(), line.map_or(1, |(line, _)| *line), path));
        }
    }
    findings
}

/// The numbered lines of the YAML `text` that belong to a `command` or `toolchain` key: the
/// key's own line and those below it that are indented deeper, or are its list's items.
fn command_lines(text: &str) -> Vec<(usize, &str)> {
    let mut key: Option<usize> = None;
    let mut lines = Vec::new();
    for (index, line) in text.lines().enumerate() {
        let indent = line.len() - line.trim_start().len();
        if let Some(column) = ["command:", "toolchain:"]
            .iter()
            .find_map(|name| line.find(name))
        {
            key = Some(column);
        } else if !line.trim().is_empty()
            && key.is_some_and(|column| {
                indent < column || (indent == column && !line.trim_start().starts_with('-'))
            })
        {
            key = None;
        }
        if key.is_some() {
            lines.push((index + 1, line));
        }
    }
    lines
}
