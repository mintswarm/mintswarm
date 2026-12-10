//! `pack tooling`: the tooling archive, `build/dist/mintswarm-tooling.tar.xz`, and its
//! `.sha256`, packed from the files of HEAD that `packaging/release/tooling.txt` selects.
//!
//! Every input is read from git at HEAD, never from the working tree, so the archive is a
//! function of the commit alone: the paths and modes from `git ls-tree -r`, the contents from
//! `git cat-file --batch`, and HEAD's commit time as every entry's mtime. `--version` must equal
//! the `[workspace.package] version` of HEAD's `Cargo.toml`; it is checked before anything is
//! written. The task writes nothing outside `build/dist/`.
//!
//! The one change made to a file's content is the release tag: the selected file whose target is
//! [`TAGGED`], the adopter's glossary workflow, must hold [`TAG_PLACEHOLDER`] exactly once, and
//! the archive holds it with `v` and the version in its place. A list that selects no such file,
//! or a file without the placeholder or with it more than once, is an error, found before
//! anything is written.
//!
//! `pack tooling --check` ([`check`]) writes nothing: it checks at HEAD that the list selects the
//! adopter's workflows and the yq action, the files it selects for the two workflows with
//! [`crate::workflows::check`], and that the glossary workflow takes the workspace version's tag.
//!
//! The archive holds, in this order: `LICENSE.md`, `bge-small-en-v1.5.tsv` (from
//! `crates/runner/tests/fixtures/`), a `tree/` directory, then `tree/<target>` for every selected
//! file, sorted by target. Every entry has uid and gid 0, empty user and group names, and mode
//! `0644`, or `0755` for a directory or an executable file. The tar is compressed with xz preset
//! 6, a CRC64 check and one thread, so the bytes are reproducible.
//!
//! The list format, one entry per line (blank lines and lines starting with `#` are ignored):
//!
//! - `SOURCE [TARGET]` includes the files `SOURCE` matches. `SOURCE` is a path relative to the
//!   repository root, with no leading `/`, no empty, `.` or `..` segment and no `**`; a `*`
//!   matches any characters within one path segment. A trailing `/` makes it a directory that
//!   matches every file beneath it. `TARGET`, allowed only on a source without `*`, replaces the
//!   source under `tree/`: a directory ending in `/` for a directory source, a file path for a
//!   file source.
//! - `!SOURCE` drops the included files it matches. It takes no target.
//!
//! An include that matches no file, an exclusion that drops nothing, two files that map to the
//! same target and a selected file whose git mode is neither `100644` nor `100755` (a symlink or
//! a submodule) are errors. Paths with spaces are not supported.

use std::collections::BTreeMap;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use lzma_rust2::{XzOptions, XzWriter};
use sha2::{Digest, Sha256};

/// The list of files the archive's `tree/` holds, relative to the repository root.
pub const LIST: &str = "packaging/release/tooling.txt";

/// The directory the task writes into, relative to the repository root.
pub(crate) const OUTPUT_DIR: &str = "build/dist";

/// The archive's file name.
pub const ARCHIVE: &str = "mintswarm-tooling.tar.xz";

/// The licence, packed at the archive's top level.
pub(crate) const LICENSE: &str = "LICENSE.md";

/// The model pins file, packed at the archive's top level under its own name.
const PINS: &str = "crates/runner/tests/fixtures/bge-small-en-v1.5.tsv";

/// The manifest whose `[workspace.package] version` `--version` must equal.
const MANIFEST: &str = "Cargo.toml";

/// The xz preset the archive is compressed with.
const PRESET: u32 = 6;

/// The target under `tree/` whose [`TAG_PLACEHOLDER`] the pack replaces with the release tag:
/// the adopter's glossary workflow.
pub const TAGGED: &str = ".github/workflows/mintswarm-glossary.yml";

/// The placeholder the pack replaces with the release tag, `v` and the version.
pub const TAG_PLACEHOLDER: &str = "__MINTSWARM_TAG__";

/// The target under `tree/` of the adopter's gates workflow.
const GATES_TARGET: &str = ".github/workflows/mintswarm-gates.yml";

/// The targets under `tree/` that [`check`] requires the list to select: the adopter's two
/// workflows and the yq action the gates workflow uses.
const SHIPPED: &[&str] = &[
    GATES_TARGET,
    TAGGED,
    ".github/actions/mintswarm-yq/action.yml",
];

/// mintswarm's own gates workflow, whose yq pin the shipped one must equal.
const REFERENCE: &str = ".github/workflows/gates.yml";

// The neutral git environment, copied from `crates/runner/src/exec/git/env.rs`, which is their
// source: keep them in step with it. They are copied rather than shared because xtask cannot
// depend on `mintswarm-runner`, which would pull in onnxruntime.

/// Variables removed from every git command's environment.
const DROPPED_ENV: &[&str] = &[
    // Configuration from the environment.
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_CONFIG_SYSTEM",
    // Diff drivers and options.
    "GIT_EXTERNAL_DIFF",
    "GIT_DIFF_OPTS",
    // Where the repository and its objects are.
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_INDEX_FILE",
    "GIT_OBJECT_DIRECTORY",
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_COMMON_DIR",
    "GIT_SHALLOW_FILE",
    "GIT_NAMESPACE",
    "GIT_PREFIX",
    "GIT_REPLACE_REF_BASE",
    "GIT_ATTR_SOURCE",
    "GIT_DEFAULT_HASH",
    "GIT_DEFAULT_REF_FORMAT",
    "GIT_TEMPLATE_DIR",
    // Tracing, which could write a request or a credential to a file.
    "GIT_CURL_VERBOSE",
    // Prompts and transports.
    "GIT_ASKPASS",
    "SSH_ASKPASS",
    "GIT_SSH",
    "GIT_SSH_COMMAND",
    "GIT_PROTOCOL_FROM_USER",
    "GIT_SMART_HTTP",
    // Which programs git runs.
    "GIT_EXEC_PATH",
    // Pathspec magic.
    "GIT_GLOB_PATHSPECS",
    "GIT_NOGLOB_PATHSPECS",
    "GIT_ICASE_PATHSPECS",
    // The credential helper's input, set only on a fetch or push that has a credential.
    "MSW_TOKEN",
    "MSW_GIT_HOST",
];

/// Prefixes of further variables removed from every git command's environment.
const DROPPED_ENV_PREFIXES: &[&str] = &[
    "GIT_CONFIG_KEY_",
    "GIT_CONFIG_VALUE_",
    "GIT_TRACE",
    "GIT_SSL_",
    "GIT_HTTP_",
];

/// Variables every git command gets, whatever the parent environment holds.
const FIXED_ENV: &[(&str, &str)] = &[
    ("GIT_CONFIG_NOSYSTEM", "1"),
    ("GIT_CONFIG_GLOBAL", "/dev/null"),
    ("GIT_GRAFT_FILE", "/dev/null"),
    ("GIT_ATTR_NOSYSTEM", "1"),
    ("GIT_NO_REPLACE_OBJECTS", "1"),
    ("GIT_NO_LAZY_FETCH", "1"),
    ("GIT_TERMINAL_PROMPT", "0"),
    ("GIT_OPTIONAL_LOCKS", "0"),
    ("GIT_LITERAL_PATHSPECS", "1"),
    ("LC_ALL", "C"),
];

/// A git command on the repository at `root`, with the neutral environment: every
/// [`DROPPED_ENV`] variable and every current variable starting with one of
/// [`DROPPED_ENV_PREFIXES`] removed, and every [`FIXED_ENV`] value set. The current process's
/// own environment is never changed.
pub fn git_command(root: &Path) -> Command {
    let mut command = Command::new("git");
    neutral_env(&mut command);
    command.arg("-C").arg(root);
    command
}

/// Gives `command` the neutral environment: every [`DROPPED_ENV`] variable and every current
/// variable starting with one of [`DROPPED_ENV_PREFIXES`] removed, and every [`FIXED_ENV`] value
/// set. The current process's own environment is never changed.
pub(crate) fn neutral_env(command: &mut Command) {
    for (name, _) in std::env::vars_os() {
        let text = name.to_string_lossy();
        if DROPPED_ENV_PREFIXES
            .iter()
            .any(|prefix| text.starts_with(prefix))
        {
            command.env_remove(&name);
        }
    }
    for name in DROPPED_ENV {
        command.env_remove(name);
    }
    command.envs(FIXED_ENV.iter().copied());
}

/// One line of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// The line's number in the list, from 1.
    pub line: usize,
    /// Whether the line is an exclusion (`!`).
    pub exclude: bool,
    /// The source pattern, as written.
    pub source: String,
    /// The target that replaces the source under `tree/`, if any.
    pub target: Option<String>,
}

/// One file the archive's `tree/` holds.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selected {
    /// The file's path in the repository.
    pub source: String,
    /// Its path under `tree/`.
    pub target: String,
    /// Its tar mode: `0o644` or `0o755`.
    pub mode: u32,
}

/// Checks a path of the list: relative, with no empty, `.` or `..` segment and no `**`, and no
/// `*` unless `glob`. A trailing `/` is allowed and not checked as a segment.
fn check_path(path: &str, glob: bool) -> Result<(), String> {
    if path.starts_with('/') {
        return Err(format!("`{path}` starts with /"));
    }
    if path.contains("**") {
        return Err(format!("`{path}` holds **"));
    }
    if !glob && path.contains('*') {
        return Err(format!("`{path}` holds *, which a target cannot"));
    }
    let body = path.strip_suffix('/').unwrap_or(path);
    for segment in body.split('/') {
        if segment.is_empty() || segment == "." || segment == ".." {
            return Err(format!("`{path}` has an empty, . or .. segment"));
        }
    }
    Ok(())
}

/// The entries of a list's `text`.
pub fn parse_list(text: &str) -> Result<Vec<Entry>, String> {
    let mut entries = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = index + 1;
        let trimmed = raw.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let error = |message: String| format!("{LIST} line {line}: {message}");
        let tokens: Vec<&str> = trimmed.split_whitespace().collect();
        let (first, target) = match tokens[..] {
            [first] => (first, None),
            [first, target] => (first, Some(target)),
            _ => return Err(error("more than a source and a target".into())),
        };
        let (exclude, source) = match first.strip_prefix('!') {
            Some(source) => (true, source),
            None => (false, first),
        };
        check_path(source, true).map_err(error)?;
        if let Some(target) = target {
            if exclude {
                return Err(error("an exclusion takes no target".into()));
            }
            if source.contains('*') {
                return Err(error(format!("`{source}` holds *, so it takes no target")));
            }
            check_path(target, false).map_err(error)?;
            if source.ends_with('/') != target.ends_with('/') {
                return Err(error(format!(
                    "`{source}` and `{target}` are not both directories or both files"
                )));
            }
        }
        entries.push(Entry {
            line,
            exclude,
            source: source.to_owned(),
            target: target.map(str::to_owned),
        });
    }
    Ok(entries)
}

/// Whether `name` matches the segment `pattern`, where `*` matches any characters.
fn segment_matches(pattern: &str, name: &str) -> bool {
    let (pattern, name) = (pattern.as_bytes(), name.as_bytes());
    let (mut p, mut n) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while n < name.len() {
        if p < pattern.len() && pattern[p] == b'*' {
            star = Some((p, n));
            p += 1;
        } else if p < pattern.len() && pattern[p] == name[n] {
            p += 1;
            n += 1;
        } else if let Some((star_p, star_n)) = star {
            p = star_p + 1;
            n = star_n + 1;
            star = Some((star_p, star_n + 1));
        } else {
            return false;
        }
    }
    pattern[p..].iter().all(|&byte| byte == b'*')
}

/// Whether the file `path` matches the source `pattern`: segment by segment, and with more
/// segments beneath a directory pattern.
fn matches(pattern: &str, path: &str) -> bool {
    let (body, directory) = match pattern.strip_suffix('/') {
        Some(body) => (body, true),
        None => (pattern, false),
    };
    let wanted: Vec<&str> = body.split('/').collect();
    let parts: Vec<&str> = path.split('/').collect();
    let count_fits = if directory {
        parts.len() > wanted.len()
    } else {
        parts.len() == wanted.len()
    };
    count_fits
        && wanted
            .iter()
            .zip(&parts)
            .all(|(pattern, name)| segment_matches(pattern, name))
}

/// The files `entries` select from `files`, each a path with its git mode, sorted by target.
pub fn select(entries: &[Entry], files: &[(String, String)]) -> Result<Vec<Selected>, String> {
    let mut by_target: BTreeMap<String, (String, &str)> = BTreeMap::new();
    for entry in entries.iter().filter(|entry| !entry.exclude) {
        let mut found = false;
        for (path, mode) in files
            .iter()
            .filter(|(path, _)| matches(&entry.source, path))
        {
            found = true;
            let target = match &entry.target {
                Some(target) if target.ends_with('/') => {
                    format!("{target}{}", &path[entry.source.len()..])
                }
                Some(target) => target.clone(),
                None => path.clone(),
            };
            if let Some((other, _)) = by_target.get(&target) {
                return Err(format!(
                    "{LIST} line {}: `{path}` and `{other}` both map to tree/{target}",
                    entry.line
                ));
            }
            by_target.insert(target, (path.clone(), mode));
        }
        if !found {
            return Err(format!(
                "{LIST} line {}: `{}` matches no file of HEAD",
                entry.line, entry.source
            ));
        }
    }
    let included: Vec<String> = by_target.values().map(|(path, _)| path.clone()).collect();
    for entry in entries.iter().filter(|entry| entry.exclude) {
        if !included.iter().any(|path| matches(&entry.source, path)) {
            return Err(format!(
                "{LIST} line {}: `!{}` drops no included file",
                entry.line, entry.source
            ));
        }
        by_target.retain(|_, (path, _)| !matches(&entry.source, path));
    }
    by_target
        .into_iter()
        .map(|(target, (source, mode))| {
            let mode = match mode {
                "100644" => 0o644,
                "100755" => 0o755,
                _ => {
                    return Err(format!(
                        "`{source}` has git mode {mode}, not a regular file"
                    ));
                }
            };
            Ok(Selected {
                source,
                target,
                mode,
            })
        })
        .collect()
}

/// The standard output of the git command `args` on `root`, with `input` on its standard input;
/// any exit status but 0 is an error. The input is written from a second thread while the output
/// is read, so neither pipe can fill and block the other.
pub(crate) fn git(root: &Path, args: &[&str], input: &[u8]) -> Result<Vec<u8>, String> {
    let name = args.first().copied().unwrap_or_default();
    let mut command = git_command(root);
    command
        .args(args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot run git {name}: {error}"))?;
    let stdin = child.stdin.take();
    let (written, output) = std::thread::scope(|scope| {
        let writer = scope.spawn(move || match stdin {
            Some(mut stdin) => stdin.write_all(input),
            None => Ok(()),
        });
        let output = child.wait_with_output();
        (writer.join(), output)
    });
    let output = output.map_err(|error| format!("cannot wait for git {name}: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git {name} failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    match written {
        Ok(Ok(())) => Ok(output.stdout),
        Ok(Err(error)) => Err(format!("cannot write to git {name}: {error}")),
        Err(_) => Err(format!("cannot write to git {name}: the thread panicked")),
    }
}

/// The text of a git command's output.
pub(crate) fn text(bytes: Vec<u8>, what: &str) -> Result<String, String> {
    String::from_utf8(bytes).map_err(|_| format!("{what} is not UTF-8"))
}

/// The paths and modes of the regular files, symlinks and submodules of `commit`'s tree.
pub(crate) fn tree(root: &Path, commit: &str) -> Result<Vec<(String, String)>, String> {
    let listing = text(git(root, &["ls-tree", "-r", "-z", commit], &[])?, "ls-tree")?;
    listing
        .split('\0')
        .filter(|record| !record.is_empty())
        .map(|record| {
            let (meta, path) = record
                .split_once('\t')
                .ok_or_else(|| format!("ls-tree printed `{record}`"))?;
            let mode = meta.split(' ').next().unwrap_or_default();
            Ok((path.to_owned(), mode.to_owned()))
        })
        .collect()
}

/// The contents of `paths` at `commit`, in their order.
pub(crate) fn contents(root: &Path, commit: &str, paths: &[&str]) -> Result<Vec<Vec<u8>>, String> {
    let input: String = paths
        .iter()
        .map(|path| format!("{commit}:{path}\n"))
        .collect();
    let output = git(root, &["cat-file", "--batch"], input.as_bytes())?;
    let mut rest = &output[..];
    let mut blobs = Vec::with_capacity(paths.len());
    for path in paths {
        let end = rest
            .iter()
            .position(|&byte| byte == b'\n')
            .ok_or("cat-file printed a truncated header")?;
        let header = String::from_utf8_lossy(&rest[..end]).into_owned();
        rest = &rest[end + 1..];
        let fields: Vec<&str> = header.split(' ').collect();
        let size = match fields[..] {
            [_, "blob", size] => size
                .parse::<usize>()
                .map_err(|_| format!("cat-file printed `{header}`"))?,
            _ => return Err(format!("`{path}` is not a file of HEAD: {header}")),
        };
        if rest.len() < size + 1 {
            return Err(format!("cat-file printed a truncated `{path}`"));
        }
        blobs.push(rest[..size].to_vec());
        rest = &rest[size + 1..];
    }
    Ok(blobs)
}

/// The `[workspace.package] version` of a `Cargo.toml`.
fn workspace_version(manifest: &[u8]) -> Result<String, String> {
    let manifest = std::str::from_utf8(manifest).map_err(|_| "Cargo.toml is not UTF-8")?;
    let value: toml::Table = manifest
        .parse()
        .map_err(|error| format!("Cargo.toml: {error}"))?;
    value
        .get("workspace")
        .and_then(|workspace| workspace.get("package"))
        .and_then(|package| package.get("version"))
        .and_then(toml::Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| "Cargo.toml has no [workspace.package] version".into())
}

/// A tar header for one entry, with the fixed owner and `mtime`.
pub(crate) fn header(entry_type: tar::EntryType, mode: u32, size: u64, mtime: u64) -> tar::Header {
    let mut header = tar::Header::new_gnu();
    header.set_entry_type(entry_type);
    header.set_mode(mode);
    header.set_size(size);
    header.set_mtime(mtime);
    header.set_uid(0);
    header.set_gid(0);
    header
}

/// The uncompressed tar: the licence and pins file, then `tree/` and the selected files.
fn tar_bytes(
    license: &[u8],
    pins: &[u8],
    files: &[(Selected, Vec<u8>)],
    mtime: u64,
) -> Result<Vec<u8>, String> {
    let io = |error: std::io::Error| format!("cannot write the tar: {error}");
    let mut builder = tar::Builder::new(Vec::new());
    let pins_name = PINS.rsplit('/').next().unwrap_or(PINS);
    for (name, data) in [(LICENSE, license), (pins_name, pins)] {
        let mut file = header(tar::EntryType::Regular, 0o644, data.len() as u64, mtime);
        builder.append_data(&mut file, name, data).map_err(io)?;
    }
    let mut directory = header(tar::EntryType::Directory, 0o755, 0, mtime);
    builder
        .append_data(&mut directory, "tree/", std::io::empty())
        .map_err(io)?;
    for (selected, data) in files {
        let mut file = header(
            tar::EntryType::Regular,
            selected.mode,
            data.len() as u64,
            mtime,
        );
        builder
            .append_data(
                &mut file,
                format!("tree/{}", selected.target),
                data.as_slice(),
            )
            .map_err(io)?;
    }
    builder.into_inner().map_err(io)
}

/// `bytes`, compressed as single-threaded xz with [`PRESET`] and a CRC64 check.
pub(crate) fn xz(bytes: &[u8]) -> Result<Vec<u8>, String> {
    let io = |error: std::io::Error| format!("cannot compress the tar: {error}");
    let mut writer = XzWriter::new(Vec::new(), XzOptions::with_preset(PRESET)).map_err(io)?;
    writer.write_all(bytes).map_err(io)?;
    writer.finish().map_err(io)
}

/// Writes `bytes` to `dir/name` through a temporary file in `dir`, renamed into place.
pub(crate) fn write_file(dir: &Path, name: &str, bytes: &[u8]) -> Result<(), String> {
    let scratch = dir.join(format!(".{name}.tmp"));
    let path = dir.join(name);
    fs::write(&scratch, bytes)
        .and_then(|()| fs::rename(&scratch, &path))
        .map_err(|error| format!("cannot write {}: {error}", path.display()))
}

/// HEAD's commit id in the repository at `root`.
pub(crate) fn head(root: &Path) -> Result<String, String> {
    let commit = text(
        git(root, &["rev-parse", "--verify", "HEAD^{commit}"], &[])?,
        "HEAD",
    )?;
    Ok(commit.trim().to_owned())
}

/// The workspace version of `commit`'s `Cargo.toml`.
fn head_version(root: &Path, commit: &str) -> Result<String, String> {
    let [manifest] = <[Vec<u8>; 1]>::try_from(contents(root, commit, &[MANIFEST])?)
        .map_err(|_| "cat-file printed no manifest")?;
    workspace_version(&manifest)
}

/// The files `commit`'s list selects from `commit`'s tree.
fn selection(root: &Path, commit: &str) -> Result<Vec<Selected>, String> {
    let [list] = <[Vec<u8>; 1]>::try_from(contents(root, commit, &[LIST])?)
        .map_err(|_| "cat-file printed no list")?;
    let list = std::str::from_utf8(&list).map_err(|_| format!("{LIST} is not UTF-8"))?;
    select(&parse_list(list)?, &tree(root, commit)?)
}

/// `selected`, each with its contents at `commit`.
fn with_contents(
    root: &Path,
    commit: &str,
    selected: Vec<Selected>,
) -> Result<Vec<(Selected, Vec<u8>)>, String> {
    let paths: Vec<&str> = selected.iter().map(|file| file.source.as_str()).collect();
    let blobs = contents(root, commit, &paths)?;
    Ok(selected.into_iter().zip(blobs).collect())
}

/// How many times `needle` occurs in `haystack`, without overlaps.
fn occurrences(haystack: &[u8], needle: &[u8]) -> usize {
    let mut count = 0;
    let mut at = 0;
    while at + needle.len() <= haystack.len() {
        if haystack[at..].starts_with(needle) {
            count += 1;
            at += needle.len();
        } else {
            at += 1;
        }
    }
    count
}

/// Writes the release tag, `v` and `version`, in place of the one [`TAG_PLACEHOLDER`] of the file
/// whose target is [`TAGGED`], and leaves every other file as it is. A list that selects no such
/// file, and a file without the placeholder or with more than one, are errors.
fn stamp(files: &mut [(Selected, Vec<u8>)], version: &str) -> Result<(), String> {
    let Some((selected, data)) = files.iter_mut().find(|(file, _)| file.target == TAGGED) else {
        return Err(format!("{LIST} selects no file for tree/{TAGGED}"));
    };
    let placeholder = TAG_PLACEHOLDER.as_bytes();
    let count = occurrences(data, placeholder);
    if count != 1 {
        return Err(format!(
            "`{}` holds {TAG_PLACEHOLDER} {count} times, not once",
            selected.source
        ));
    }
    let at = data
        .windows(placeholder.len())
        .position(|window| window == placeholder)
        .ok_or_else(|| format!("`{}` lost its placeholder", selected.source))?;
    data.splice(
        at..at + placeholder.len(),
        format!("v{version}").into_bytes(),
    );
    Ok(())
}

/// Checks the tooling archive's workflows at HEAD of the repository at `root`, writing nothing:
/// that the list selects every [`SHIPPED`] target, the files it selects for the two workflow
/// targets with [`crate::workflows::check`], before the tag is stamped, and that the glossary
/// workflow takes the release tag of HEAD's workspace version.
pub fn check(root: &Path) -> Result<(), String> {
    let commit = head(root)?;
    let commit = commit.as_str();
    let version = head_version(root, commit)?;
    let selected = selection(root, commit)?;
    let missing: Vec<&str> = SHIPPED
        .iter()
        .copied()
        .filter(|target| !selected.iter().any(|file| file.target == *target))
        .collect();
    if !missing.is_empty() {
        return Err(format!(
            "{LIST} selects nothing for tree/{}",
            missing.join(", tree/")
        ));
    }
    let mut files = with_contents(root, commit, selected)?;
    let shipped = |target: &str| {
        let (file, data) = files
            .iter()
            .find(|(file, _)| file.target == target)
            .ok_or_else(|| format!("{LIST} selects nothing for tree/{target}"))?;
        String::from_utf8(data.clone()).map_err(|_| format!("`{}` is not UTF-8", file.source))
    };
    let gates = shipped(GATES_TARGET)?;
    let glossary = shipped(TAGGED)?;
    let reference = contents(root, commit, &[REFERENCE])?;
    let reference =
        String::from_utf8(reference[0].clone()).map_err(|_| format!("{REFERENCE} is not UTF-8"))?;
    crate::workflows::check(&gates, &glossary, &reference)?;
    stamp(&mut files, &version)?;
    let stamped = files
        .iter()
        .find(|(file, _)| file.target == TAGGED)
        .map(|(_, data)| String::from_utf8_lossy(data).into_owned())
        .unwrap_or_default();
    let wanted = format!("RELEASE_TAG: \"v{version}\"");
    if !stamped.contains(&wanted) {
        return Err(format!("the packed tree/{TAGGED} does not hold `{wanted}`"));
    }
    println!("checked the shipped workflows");
    Ok(())
}

/// Packs the tooling archive of the repository at `root` from HEAD, for `version`, which must
/// equal the workspace version, and writes it and its `.sha256` under `root`'s
/// [`OUTPUT_DIR`].
pub fn tooling(root: &Path, version: &str) -> Result<(), String> {
    let commit = head(root)?;
    let commit = commit.as_str();
    let workspace = head_version(root, commit)?;
    if version.starts_with('v') {
        return Err(format!(
            "--version {version}: give the version without the tag's leading v"
        ));
    }
    if version != workspace {
        return Err(format!(
            "--version {version} is not the workspace version {workspace} of HEAD's Cargo.toml"
        ));
    }
    let mtime = text(
        git(root, &["show", "-s", "--format=%ct", commit], &[])?,
        "the commit time",
    )?;
    let mtime: u64 = mtime
        .trim()
        .parse()
        .map_err(|_| format!("the commit time `{}` is not a number", mtime.trim()))?;
    let fixed = contents(root, commit, &[LICENSE, PINS])?;
    let mut files = with_contents(root, commit, selection(root, commit)?)?;
    stamp(&mut files, version)?;
    let archive = xz(&tar_bytes(&fixed[0], &fixed[1], &files, mtime)?)?;
    let digest: String = Sha256::digest(&archive)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let dir = root.join(OUTPUT_DIR);
    fs::create_dir_all(&dir).map_err(|error| format!("cannot create {OUTPUT_DIR}: {error}"))?;
    write_file(&dir, ARCHIVE, &archive)?;
    write_file(
        &dir,
        &format!("{ARCHIVE}.sha256"),
        format!("{digest}  {ARCHIVE}\n").as_bytes(),
    )?;
    println!(
        "packed {} files into {OUTPUT_DIR}/{ARCHIVE}",
        files.len() + 2
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;
    use std::io::Read;
    use std::os::unix::fs::PermissionsExt;

    use super::*;

    /// Reads all of `reader`.
    fn read_all(mut reader: impl Read) -> Vec<u8> {
        let mut bytes = Vec::new();
        reader.read_to_end(&mut bytes).unwrap();
        bytes
    }

    fn files(paths: &[&str]) -> Vec<(String, String)> {
        paths
            .iter()
            .map(|path| ((*path).to_owned(), "100644".to_owned()))
            .collect()
    }

    fn targets(list: &str, paths: &[&str]) -> Result<Vec<String>, String> {
        let selected = select(&parse_list(list)?, &files(paths))?;
        Ok(selected.into_iter().map(|file| file.target).collect())
    }

    #[test]
    fn a_directory_target_replaces_the_prefix() {
        assert_eq!(
            targets("a/ b/\n", &["a/x/y", "c/z"]),
            Ok(vec!["b/x/y".to_owned()])
        );
    }

    #[test]
    fn a_star_matches_within_one_segment() {
        assert_eq!(
            targets(
                "msw-*/\n",
                &["msw-one/f", "other/f", "msw-two/sub/g", "msw-x"]
            ),
            Ok(vec!["msw-one/f".to_owned(), "msw-two/sub/g".to_owned()])
        );
        assert_eq!(
            targets("msw-*/f\n", &["msw-one/f", "msw-one/sub/f"]),
            Ok(vec!["msw-one/f".to_owned()])
        );
        assert!(!segment_matches("msw-*", "other"));
        assert!(segment_matches("a*b*c", "aXbYbc"));
        assert!(!matches("msw-*", "msw-one/sub"));
    }

    #[test]
    fn an_exclusion_drops_a_file() {
        assert_eq!(
            targets("d/\n!d/secret.yaml\n", &["d/a.py", "d/secret.yaml"]),
            Ok(vec!["d/a.py".to_owned()])
        );
    }

    #[test]
    fn a_file_target_renames_the_file() {
        assert_eq!(
            targets("a/b.txt c/d.txt\n", &["a/b.txt"]),
            Ok(vec!["c/d.txt".to_owned()])
        );
    }

    #[test]
    fn comments_and_blank_lines_are_ignored() {
        assert_eq!(
            parse_list("# a comment\n\n  a/  \n"),
            Ok(vec![Entry {
                line: 3,
                exclude: false,
                source: "a/".into(),
                target: None,
            }])
        );
    }

    #[test]
    fn an_include_that_matches_nothing_is_an_error() {
        let error = targets("a/\nmissing/\n", &["a/x"]).unwrap_err();
        assert!(error.contains("line 2"), "{error}");
    }

    #[test]
    fn an_exclusion_that_drops_nothing_is_an_error() {
        let error = targets("a/\n!b/x\n", &["a/x", "b/x"]).unwrap_err();
        assert!(error.contains("line 2"), "{error}");
    }

    #[test]
    fn two_files_on_one_target_are_an_error() {
        assert!(targets("a/x c/x\nb/x c/x\n", &["a/x", "b/x"]).is_err());
        assert!(targets("a/ c/\nc/\n", &["a/x", "c/x"]).is_err());
    }

    #[test]
    fn malformed_lines_are_errors() {
        for list in [
            "a*/ b/\n",
            "a/ b\n",
            "a b/\n",
            "a/../b/\n",
            "a/**/b\n",
            "/a/\n",
            "a/ /b/\n",
            "a/ b/../c/\n",
            "!a/ b/\n",
            "a b c\n",
            "a//b\n",
            "./a\n",
        ] {
            assert!(parse_list(list).is_err(), "{list:?}");
        }
    }

    #[test]
    fn a_file_that_is_not_regular_is_an_error() {
        let entries = parse_list("a/\n").unwrap();
        let mut tree = files(&["a/x"]);
        tree.push(("a/link".into(), "120000".into()));
        assert!(select(&entries, &tree).is_err());
        let tree = vec![("a/module".into(), "160000".into())];
        assert!(select(&entries, &tree).is_err());
        let tree = vec![("a/run".into(), "100755".into())];
        assert_eq!(select(&entries, &tree).unwrap()[0].mode, 0o755);
    }

    #[test]
    fn git_command_applies_the_neutral_environment() {
        let command = git_command(Path::new("."));
        let envs: Vec<(&OsStr, Option<&OsStr>)> = command.get_envs().collect();
        for removed in ["GIT_DIR", "GIT_INDEX_FILE", "GIT_CONFIG_PARAMETERS"] {
            assert!(
                envs.contains(&(OsStr::new(removed), None)),
                "{removed}: {envs:?}"
            );
        }
        for (name, value) in [
            ("GIT_NO_REPLACE_OBJECTS", "1"),
            ("GIT_GRAFT_FILE", "/dev/null"),
            ("LC_ALL", "C"),
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ] {
            assert!(
                envs.contains(&(OsStr::new(name), Some(OsStr::new(value)))),
                "{name}: {envs:?}"
            );
        }
        let args: Vec<&OsStr> = command.get_args().collect();
        assert_eq!(args, [OsStr::new("-C"), OsStr::new(".")]);
    }

    /// Runs git with `args` in `root`, which must succeed.
    fn run(root: &Path, args: &[&str]) -> String {
        let output = git_command(root).args(args).output().unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }

    const FIXTURE_LIST: &str = "# the fixture list
skills/msw-*/
stages.md
dogfood/
!dogfood/project-setup.yaml
extra/ moved/
notes/a.txt renamed/b.txt
ci/ .github/
";

    /// A committed repository whose list uses an exclusion, a directory target and a file
    /// target, with a file the list leaves out.
    fn repository() -> tempfile::TempDir {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path();
        let files = [
            ("Cargo.toml", "[workspace.package]\nversion = \"1.2.3\"\n"),
            ("LICENSE.md", "licence\n"),
            (PINS, "file\tsha256\n"),
            (LIST, FIXTURE_LIST),
            ("skills/msw-one/SKILL.md", "one\n"),
            ("skills/msw-one/run.sh", "#!/bin/sh\n"),
            ("skills/other/SKILL.md", "other\n"),
            ("stages.md", "stages\n"),
            ("dogfood/tool.py", "tool\n"),
            ("dogfood/project-setup.yaml", "setup\n"),
            ("extra/deep/x.txt", "x\n"),
            ("notes/a.txt", "a\n"),
            (
                "ci/workflows/mintswarm-glossary.yml",
                "tag: __MINTSWARM_TAG__\n",
            ),
        ];
        for (path, body) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body).unwrap();
        }
        fs::set_permissions(
            root.join("skills/msw-one/run.sh"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        run(root, &["init", "-q"]);
        run(root, &["add", "."]);
        run(
            root,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "commit",
                "-q",
                "-m",
                "fixture",
            ],
        );
        scratch
    }

    fn archive(root: &Path) -> Vec<u8> {
        fs::read(root.join(OUTPUT_DIR).join(ARCHIVE)).unwrap()
    }

    #[test]
    fn the_archive_holds_the_selected_files_of_head() {
        let scratch = repository();
        let root = scratch.path();
        fs::write(root.join("stages.md"), "an uncommitted edit\n").unwrap();
        tooling(root, "1.2.3").unwrap();
        let mtime: u64 = run(root, &["show", "-s", "--format=%ct", "HEAD"])
            .trim()
            .parse()
            .unwrap();
        let bytes = archive(root);
        let reader = lzma_rust2::XzReader::new(bytes.as_slice(), false);
        let mut tar = tar::Archive::new(reader);
        let mut found = Vec::new();
        for entry in tar.entries().unwrap() {
            let entry = entry.unwrap();
            let header = entry.header().clone();
            let name = entry.path().unwrap().to_string_lossy().into_owned();
            assert_eq!(header.mtime().unwrap(), mtime, "{name}");
            assert_eq!(header.uid().unwrap(), 0, "{name}");
            assert_eq!(header.gid().unwrap(), 0, "{name}");
            let mode = header.mode().unwrap();
            let body = String::from_utf8(read_all(entry)).unwrap();
            found.push((name, mode, body));
        }
        let expected = [
            ("LICENSE.md", 0o644, "licence\n"),
            ("bge-small-en-v1.5.tsv", 0o644, "file\tsha256\n"),
            ("tree/", 0o755, ""),
            (
                "tree/.github/workflows/mintswarm-glossary.yml",
                0o644,
                "tag: v1.2.3\n",
            ),
            ("tree/dogfood/tool.py", 0o644, "tool\n"),
            ("tree/moved/deep/x.txt", 0o644, "x\n"),
            ("tree/renamed/b.txt", 0o644, "a\n"),
            ("tree/skills/msw-one/SKILL.md", 0o644, "one\n"),
            ("tree/skills/msw-one/run.sh", 0o755, "#!/bin/sh\n"),
            ("tree/stages.md", 0o644, "stages\n"),
        ];
        let expected: Vec<(String, u32, String)> = expected
            .iter()
            .map(|(name, mode, body)| ((*name).to_owned(), *mode, (*body).to_owned()))
            .collect();
        assert_eq!(found, expected);
    }

    #[test]
    fn the_checksum_names_the_archive_and_matches_it() {
        let scratch = repository();
        let root = scratch.path();
        tooling(root, "1.2.3").unwrap();
        let digest: String = Sha256::digest(archive(root))
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let line = fs::read_to_string(root.join(OUTPUT_DIR).join(format!("{ARCHIVE}.sha256")));
        assert_eq!(line.unwrap(), format!("{digest}  {ARCHIVE}\n"));
    }

    #[test]
    fn two_runs_write_the_same_bytes() {
        let scratch = repository();
        let root = scratch.path();
        tooling(root, "1.2.3").unwrap();
        let first = archive(root);
        tooling(root, "1.2.3").unwrap();
        assert_eq!(archive(root), first);
    }

    #[test]
    fn the_task_writes_only_under_build_dist() {
        let scratch = repository();
        let root = scratch.path();
        tooling(root, "1.2.3").unwrap();
        assert_eq!(
            run(root, &["status", "--porcelain", "--ignored"]),
            "?? build/\n"
        );
        let names = |dir: &Path| -> Vec<String> {
            let mut names: Vec<String> = fs::read_dir(dir)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
                .collect();
            names.sort();
            names
        };
        assert_eq!(names(&root.join("build")), ["dist"]);
        assert_eq!(
            names(&root.join(OUTPUT_DIR)),
            [ARCHIVE.to_owned(), format!("{ARCHIVE}.sha256")]
        );
    }

    /// A selected file on `target` holding `body`.
    fn file(target: &str, body: &str) -> (Selected, Vec<u8>) {
        let selected = Selected {
            source: format!("src/{target}"),
            target: target.to_owned(),
            mode: 0o644,
        };
        (selected, body.as_bytes().to_vec())
    }

    #[test]
    fn stamp_writes_the_tag_into_the_glossary_workflow_only() {
        let mut files = vec![
            file("a/other.yml", "tag: __MINTSWARM_TAG__\n"),
            file(TAGGED, "env:\n  RELEASE_TAG: \"__MINTSWARM_TAG__\"\n"),
        ];
        stamp(&mut files, "1.2.3").unwrap();
        assert_eq!(files[0].1, b"tag: __MINTSWARM_TAG__\n");
        assert_eq!(files[1].1, b"env:\n  RELEASE_TAG: \"v1.2.3\"\n");
    }

    #[test]
    fn stamp_refuses_a_missing_or_repeated_placeholder() {
        for body in ["no tag\n", "__MINTSWARM_TAG__ __MINTSWARM_TAG__\n"] {
            let mut files = vec![file(TAGGED, body)];
            let error = stamp(&mut files, "1.2.3").unwrap_err();
            assert!(error.contains(TAG_PLACEHOLDER), "{error}");
            assert_eq!(files[0].1, body.as_bytes(), "{body}");
        }
    }

    #[test]
    fn stamp_refuses_a_list_without_the_glossary_workflow() {
        let mut files = vec![file("a/other.yml", "tag: __MINTSWARM_TAG__\n")];
        let error = stamp(&mut files, "1.2.3").unwrap_err();
        assert!(error.contains(TAGGED), "{error}");
    }

    #[test]
    fn the_pack_refuses_a_glossary_workflow_without_the_placeholder() {
        let scratch = repository();
        let root = scratch.path();
        fs::write(
            root.join("ci/workflows/mintswarm-glossary.yml"),
            "tag: v0\n",
        )
        .unwrap();
        run(
            root,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "commit",
                "-q",
                "-am",
                "no placeholder",
            ],
        );
        assert!(tooling(root, "1.2.3").is_err());
        assert!(!root.join("build").exists());
    }

    #[test]
    fn check_refuses_a_list_without_the_workflows() {
        let scratch = repository();
        let root = scratch.path();
        let error = check(root).unwrap_err();
        assert!(
            error.contains(".github/workflows/mintswarm-gates.yml"),
            "{error}"
        );
        assert!(
            error.contains(".github/actions/mintswarm-yq/action.yml"),
            "{error}"
        );
        assert!(!root.join("build").exists());
    }

    /// A committed repository holding `files`.
    fn committed(files: &[(&str, &str)]) -> tempfile::TempDir {
        let scratch = tempfile::tempdir().unwrap();
        let root = scratch.path();
        for (path, body) in files {
            let path = root.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, body).unwrap();
        }
        run(root, &["init", "-q"]);
        run(root, &["add", "."]);
        run(
            root,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@example.com",
                "commit",
                "-q",
                "-m",
                "fixture",
            ],
        );
        scratch
    }

    #[test]
    fn check_reads_the_files_the_list_selects_for_the_workflows() {
        const GATES: &str = include_str!("../tests/fixtures/workflows/mintswarm-gates.yml");
        const GLOSSARY: &str = include_str!("../tests/fixtures/workflows/mintswarm-glossary.yml");
        const GLOSSARY_LINE: &str = "packaging/release/github/workflows/mintswarm-glossary.yml \
             .github/workflows/mintswarm-glossary.yml\n";
        const YQ: &str = "yq/ .github/actions/mintswarm-yq/\n";
        let broken = GATES.replacen("    if: ${{ always() }}\n", "", 1);
        assert_ne!(broken, GATES);
        let plain = format!("packaging/release/github/ .github/\n{YQ}");
        // The gates workflow at its usual source is still in the tree, but the list ships
        // another file in its place.
        let swapped = format!(
            "other/mintswarm-gates.yml .github/workflows/mintswarm-gates.yml\n{GLOSSARY_LINE}{YQ}"
        );
        for (list, wanted) in [(plain.as_str(), true), (swapped.as_str(), false)] {
            let scratch = committed(&[
                ("Cargo.toml", "[workspace.package]\nversion = \"1.2.3\"\n"),
                (LIST, list),
                (
                    REFERENCE,
                    include_str!("../tests/fixtures/workflows/gates.yml"),
                ),
                (
                    "packaging/release/github/workflows/mintswarm-gates.yml",
                    GATES,
                ),
                (
                    "packaging/release/github/workflows/mintswarm-glossary.yml",
                    GLOSSARY,
                ),
                ("other/mintswarm-gates.yml", &broken),
                ("yq/action.yml", "name: yq\n"),
            ]);
            let result = check(scratch.path());
            if wanted {
                assert_eq!(result, Ok(()), "{list}");
            } else {
                let error = result.unwrap_err();
                assert!(
                    error.contains("mintswarm-gates.yml") && error.contains("always()"),
                    "{error}"
                );
            }
            assert!(!scratch.path().join("build").exists(), "{list}");
        }
    }

    #[test]
    fn another_version_is_refused_before_anything_is_written() {
        let scratch = repository();
        let root = scratch.path();
        for version in ["2.0.0", "v1.2.3"] {
            assert!(tooling(root, version).is_err(), "{version}");
            assert!(!root.join("build").exists(), "{version}");
        }
    }
}
