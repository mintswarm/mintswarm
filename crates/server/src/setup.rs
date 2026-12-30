//! `mintswarm-server project setup settings`: the setup step that fills in a project's settings
//! location and writes the default repository settings documents (design #900 §4, §8.2).
//!
//! [`run`] loads a project setup file with [`load_project_setup`]. When the file names
//! `locations.settings`, the step reports it and leaves the file alone. Otherwise it adds one
//! `settings` line under `locations` ([`insert_settings`]), leaving every other line's bytes as
//! they were: the settings branch [`SETTINGS_BRANCH`] at the root of the definitions repository,
//! or, when the project chose its main branch for its definitions, the definitions location
//! itself ([`proposed_location`]), never refused on a work branch. It then writes
//! [`DEFAULT_DOCUMENT`] as `repository-settings/<repo-key>.yaml` ([`document_path`]) under the
//! settings location's path in a checkout of that location, for each code repository that has
//! none, and never overwrites one.
//!
//! The step sends no request and reads no environment: it gives no work-branch advice and
//! commits nothing, which are the setup PR's and the fork onboarding's work.

use std::fmt;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use mintswarm_config::{DocumentKind, load_project_setup, parse_yaml};
use mintswarm_domain::ids::RepoKey;
use mintswarm_domain::project::{Location, ProjectDraft};
use mintswarm_domain::vcs::BranchName;
use serde_json::{Value, json};

use crate::token::error_line;

/// The exit code of a refusal before anything is written.
pub const REFUSED: u8 = 2;

/// The exit code of a failure after the checks, while writing.
pub const FAILED: u8 = 1;

/// The settings branch a project's settings are kept on by default.
pub const SETTINGS_BRANCH: &str = "mintswarm-settings";

/// The repository settings document setup writes for each code repository: code owners approve
/// pull requests, and the keeper merges.
pub const DEFAULT_DOCUMENT: &str = "actions:\n  approve_pr: { people: codeowners, apps: [] }\n  merge:      { people: none, apps: [keeper] }\n";

/// The command's name in its stderr lines.
const COMMAND: &str = "project setup settings";

/// The key the step adds under `locations`.
const LOCATIONS: &str = "locations";

/// What the step works on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// The project setup file, read and, when it names no settings location, rewritten.
    pub setup: PathBuf,
    /// A checkout of the settings location, or an empty directory when it does not exist yet.
    pub dir: PathBuf,
    /// Whether the project chose its main branch for its definitions, and so keeps its settings
    /// at the definitions location.
    pub definitions_on_main: bool,
}

/// Why a settings entry cannot be inserted into a setup file's text.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum InsertError {
    /// No line, or more than one, is `locations:` at column 0.
    #[error("the setup file has no single `locations:` line at column 0")]
    NoLocations,
    /// The `locations:` line holds a value or an anchor, such as a flow mapping.
    #[error(
        "`locations` is not a block mapping (a value or an anchor follows its colon), so the settings entry cannot be added"
    )]
    NotBlock,
    /// The `locations` block has no content line.
    #[error("`locations` has no entry under it")]
    Empty,
    /// The edited text does not read back as the original with the settings location added.
    #[error(
        "the edited setup file does not read back as the original with the settings location added"
    )]
    Mismatch,
}

/// Why the step stopped.
#[derive(Debug, thiserror::Error)]
enum SetupError {
    #[error("cannot read the setup file {}", path.display())]
    ReadSetup { path: PathBuf, source: io::Error },
    #[error("the setup file {} is not UTF-8", path.display())]
    NotUtf8 { path: PathBuf },
    #[error("the setup file {} does not load", path.display())]
    LoadSetup {
        path: PathBuf,
        source: mintswarm_config::Error,
    },
    #[error("cannot edit the setup file {}", path.display())]
    Insert { path: PathBuf, source: InsertError },
    #[error("--dir {} is not a directory", path.display())]
    NotDirectory { path: PathBuf },
    #[error("{} under --dir is a symlink or not a directory", path.display())]
    BadComponent { path: PathBuf },
    #[error("cannot read {}", path.display())]
    Inspect { path: PathBuf, source: io::Error },
    #[error("cannot write the setup file {}", path.display())]
    WriteSetup { path: PathBuf, source: io::Error },
    #[error("cannot write {}", path.display())]
    WriteDocument { path: PathBuf, source: io::Error },
    #[error("cannot write to stdout")]
    Output(#[source] io::Error),
}

impl SetupError {
    fn exit_code(&self) -> u8 {
        match self {
            SetupError::ReadSetup { .. }
            | SetupError::NotUtf8 { .. }
            | SetupError::LoadSetup { .. }
            | SetupError::Insert { .. }
            | SetupError::NotDirectory { .. }
            | SetupError::BadComponent { .. }
            | SetupError::Inspect { .. } => REFUSED,
            SetupError::WriteSetup { .. }
            | SetupError::WriteDocument { .. }
            | SetupError::Output(_) => FAILED,
        }
    }
}

/// Runs the step: 0 when done, [`REFUSED`] with one stderr line when a check fails before
/// anything is written, [`FAILED`] with one stderr line when a write fails after the checks. The
/// stdout lines already printed stay as the record of what was done.
pub fn run(request: &Request, stdout: &mut impl Write, stderr: &mut impl Write) -> u8 {
    match settle(request, stdout) {
        Ok(()) => 0,
        Err(error) => {
            // Nothing more can be done when stderr fails too; the exit code still says it.
            let _ = writeln!(stderr, "{}", error_line(COMMAND, &error));
            error.exit_code()
        }
    }
}

/// The settings location setup proposes for `draft`: the definitions location when the project
/// chose its main branch for its definitions, otherwise the settings branch at the root of the
/// definitions repository. It is never checked against the work branches.
pub fn proposed_location(draft: &ProjectDraft, definitions_on_main: bool) -> Location {
    let definitions = draft.definitions();
    if definitions_on_main {
        definitions.clone()
    } else {
        Location {
            git_ref: BranchName(SETTINGS_BRANCH.to_owned()),
            path: String::new(),
            ..definitions.clone()
        }
    }
}

/// The repository settings document of the repository keyed `key`, under its location's path.
pub fn document_path(key: &RepoKey) -> String {
    DocumentKind::RepositorySettings
        .template()
        .replace("<repo-key>", key.as_str())
}

/// `value` as a scalar inside a flow mapping: plain when it reads back unchanged there, otherwise
/// double-quoted with JSON escapes, which YAML reads the same.
pub fn flow_scalar(value: &str) -> String {
    if is_plain(value) {
        value.to_owned()
    } else {
        quoted(value)
    }
}

/// Whether `value` reads back as itself, a string, as a plain scalar in a flow mapping.
fn is_plain(value: &str) -> bool {
    const INDICATORS: &[char] = &[
        '-', '?', ':', '#', '&', '*', '!', '|', '>', '\'', '"', '%', '@', '`',
    ];
    let Some(first) = value.chars().next() else {
        return false;
    };
    if value.contains([',', '[', ']', '{', '}'])
        || INDICATORS.contains(&first)
        || value.contains(": ")
        || value.contains(" #")
        || value.ends_with(':')
        || value.trim() != value
        || value.contains(['\n', '\r', '\t'])
    {
        return false;
    }
    parse_yaml(&format!("{{ k: {value} }}")).is_ok_and(|read| read == json!({ "k": value }))
}

/// `value` double-quoted, with JSON escapes.
fn quoted(value: &str) -> String {
    Value::String(value.to_owned()).to_string()
}

/// One line of the text, without its ending, and its ending.
pub(crate) struct Line<'a> {
    pub(crate) content: &'a str,
    pub(crate) ending: &'a str,
}

/// The lines of `text`, each with its ending: `\r\n`, `\n`, or empty for a last line without
/// one.
pub(crate) fn lines(text: &str) -> Vec<Line<'_>> {
    text.split_inclusive('\n')
        .map(|line| {
            let ending = if line.ends_with("\r\n") {
                "\r\n"
            } else if line.ends_with('\n') {
                "\n"
            } else {
                ""
            };
            Line {
                content: &line[..line.len() - ending.len()],
                ending,
            }
        })
        .collect()
}

/// Whether `content` holds something other than blanks and a comment.
pub(crate) fn is_content(content: &str) -> bool {
    let trimmed = content.trim_start_matches([' ', '\t']);
    !trimmed.is_empty() && !trimmed.starts_with('#')
}

/// What follows `locations:` on its line, when the line is that key at column 0.
fn locations_rest(content: &str) -> Option<&str> {
    let rest = content.strip_prefix(LOCATIONS)?.strip_prefix(':')?;
    (rest.is_empty() || rest.starts_with([' ', '\t'])).then_some(rest)
}

/// The text with `settings: { repo: R, ref: F, path: "P" }` added as the last entry of the
/// block-style `locations` mapping, with the block's indentation and the `locations:` line's
/// ending, and every other line's bytes as they were. The result is checked by reading it back:
/// it must parse as the original with `locations.settings` set, and load into a record whose
/// settings location is `location`.
pub fn insert_settings(text: &str, location: &Location) -> Result<String, InsertError> {
    let lines = lines(text);
    let mut found = lines
        .iter()
        .enumerate()
        .filter_map(|(i, line)| locations_rest(line.content).map(|rest| (i, rest)));
    let Some((start, rest)) = found.next() else {
        return Err(InsertError::NoLocations);
    };
    if found.next().is_some() {
        return Err(InsertError::NoLocations);
    }
    if is_content(rest) {
        return Err(InsertError::NotBlock);
    }
    let block = lines[start + 1..]
        .iter()
        .take_while(|line| !is_content(line.content) || line.content.starts_with([' ', '\t']))
        .count();
    let block = &lines[start + 1..start + 1 + block];
    let first = block
        .iter()
        .position(|line| is_content(line.content))
        .ok_or(InsertError::Empty)?;
    let last = block
        .iter()
        .rposition(|line| is_content(line.content))
        .ok_or(InsertError::Empty)?;
    let indent_len =
        block[first].content.len() - block[first].content.trim_start_matches([' ', '\t']).len();
    let indent = &block[first].content[..indent_len];
    let ending = match lines[start].ending {
        "" => "\n",
        ending => ending,
    };
    let entry = format!(
        "{indent}settings: {{ repo: {}, ref: {}, path: {} }}",
        flow_scalar(&location.repository),
        flow_scalar(&location.git_ref.0),
        quoted(&location.path),
    );

    let after = start + 1 + last;
    let mut edited = String::with_capacity(text.len() + entry.len() + 2);
    for (i, line) in lines.iter().enumerate() {
        edited.push_str(line.content);
        edited.push_str(line.ending);
        if i == after {
            if line.ending.is_empty() {
                edited.push_str(ending);
                edited.push_str(&entry);
            } else {
                edited.push_str(&entry);
                edited.push_str(ending);
            }
        }
    }
    check_insertion(text, &edited, location)?;
    Ok(edited)
}

/// Whether `edited` reads back as `original` with `locations.settings` set to `location`.
fn check_insertion(original: &str, edited: &str, location: &Location) -> Result<(), InsertError> {
    let mut expected = parse_yaml(original).map_err(|_| InsertError::Mismatch)?;
    let locations = expected
        .get_mut(LOCATIONS)
        .and_then(Value::as_object_mut)
        .ok_or(InsertError::Mismatch)?;
    locations.insert(
        "settings".to_owned(),
        json!({
            "repo": location.repository,
            "ref": location.git_ref.0,
            "path": location.path,
        }),
    );
    let read = parse_yaml(edited).map_err(|_| InsertError::Mismatch)?;
    if read != expected {
        return Err(InsertError::Mismatch);
    }
    let record = load_project_setup(edited)
        .map_err(|_| InsertError::Mismatch)?
        .into_record()
        .map_err(|_| InsertError::Mismatch)?;
    let settings = record.settings();
    if settings.repository != location.repository
        || settings.git_ref != location.git_ref
        || settings.path != location.path
    {
        return Err(InsertError::Mismatch);
    }
    Ok(())
}

/// A location as the report lines name it.
struct Named<'a>(&'a Location);

impl fmt::Display for Named<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "repo {}, ref {}, path {}",
            self.0.repository,
            self.0.git_ref,
            quoted(&self.0.path)
        )
    }
}

/// Every check, then every write.
fn settle(request: &Request, stdout: &mut impl Write) -> Result<(), SetupError> {
    let setup = &request.setup;
    let bytes = fs::read(setup).map_err(|source| SetupError::ReadSetup {
        path: setup.clone(),
        source,
    })?;
    let text = String::from_utf8(bytes).map_err(|_| SetupError::NotUtf8 {
        path: setup.clone(),
    })?;
    let draft = load_project_setup(&text).map_err(|source| SetupError::LoadSetup {
        path: setup.clone(),
        source,
    })?;

    let (location, edit) = match draft.settings() {
        Some(named) => (named.clone(), None),
        None => {
            let location = proposed_location(&draft, request.definitions_on_main);
            let edited =
                insert_settings(&text, &location).map_err(|source| SetupError::Insert {
                    path: setup.clone(),
                    source,
                })?;
            let real = fs::canonicalize(setup).map_err(|source| SetupError::Inspect {
                path: setup.clone(),
                source,
            })?;
            (location, Some((real, edited)))
        }
    };

    match fs::metadata(&request.dir) {
        Ok(metadata) if metadata.is_dir() => {}
        Ok(_) => {
            return Err(SetupError::NotDirectory {
                path: request.dir.clone(),
            });
        }
        Err(source) if source.kind() == io::ErrorKind::NotFound => {
            return Err(SetupError::NotDirectory {
                path: request.dir.clone(),
            });
        }
        Err(source) => {
            return Err(SetupError::Inspect {
                path: request.dir.clone(),
                source,
            });
        }
    }
    check_components(&request.dir, &location)?;

    match edit {
        None => writeln!(stdout, "settings location kept: {}", Named(&location)),
        Some((real, edited)) => {
            replace(&real, &edited).map_err(|source| SetupError::WriteSetup {
                path: setup.clone(),
                source,
            })?;
            writeln!(stdout, "settings location added: {}", Named(&location))
        }
    }
    .map_err(SetupError::Output)?;

    for repository in draft.repositories() {
        let relative = relative_document(&location, &repository.repo_key);
        let path = request.dir.join(&relative);
        let verb = if write_new(&path)? { "written" } else { "kept" };
        writeln!(stdout, "repository settings {verb}: {relative}").map_err(SetupError::Output)?;
    }
    Ok(())
}

/// The documents' path relative to `--dir`: the location's path joined with the document's
/// name.
fn relative_document(location: &Location, key: &RepoKey) -> String {
    if location.path.is_empty() {
        document_path(key)
    } else {
        format!("{}/{}", location.path, document_path(key))
    }
}

/// Checks each existing directory between `dir` and the documents, the location's path segments
/// and `repository-settings`: each must be a directory and not a symlink.
fn check_components(dir: &Path, location: &Location) -> Result<(), SetupError> {
    let parent = DocumentKind::RepositorySettings
        .template()
        .rsplit_once('/')
        .map_or("", |(parent, _)| parent);
    let mut path = dir.to_path_buf();
    let segments = location
        .path
        .split('/')
        .chain(parent.split('/'))
        .filter(|segment| !segment.is_empty());
    for segment in segments {
        path.push(segment);
        match fs::symlink_metadata(&path) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => return Err(SetupError::BadComponent { path }),
            Err(source) if source.kind() == io::ErrorKind::NotFound => break,
            Err(source) => return Err(SetupError::Inspect { path, source }),
        }
    }
    Ok(())
}

/// Writes [`DEFAULT_DOCUMENT`] to `path` when nothing is there, creating its directories: true
/// when written, false when something, even a symlink, already is there.
fn write_new(path: &Path) -> Result<bool, SetupError> {
    let failed = |source| SetupError::WriteDocument {
        path: path.to_path_buf(),
        source,
    };
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(failed)?;
    }
    let mut file = match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => file,
        Err(source) if source.kind() == io::ErrorKind::AlreadyExists => return Ok(false),
        Err(source) => return Err(failed(source)),
    };
    file.write_all(DEFAULT_DOCUMENT.as_bytes())
        .and_then(|()| file.sync_all())
        .map_err(failed)?;
    Ok(true)
}

/// Replaces the file at `real` with `text` through a temporary file beside it, with the
/// original's permissions, renamed over it; the temporary file is removed on failure.
pub(crate) fn replace(real: &Path, text: &str) -> io::Result<()> {
    let name = real
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let temporary = real.with_file_name(format!(".{name}.{}.tmp", std::process::id()));
    let written = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temporary)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::set_permissions(&temporary, fs::metadata(real)?.permissions())?;
        fs::rename(&temporary, real)
    })();
    if written.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    written
}
