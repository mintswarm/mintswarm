//! `mintswarm-runner tool check pipelines --definitions DIR --packs DIR... --config FILE
//! [--settings DIR]`: checks a project's pipeline definitions and the pipeline packs they may
//! import with the pipeline loader, against the tracker action names, the settings tree and the
//! ceiling of the project values it is given, and, with `--settings`, builds the project's
//! permission policy. It holds no project's own values: the action names
//! and the settings come only from `--config` and `--settings`, and the ceiling only from
//! `--definitions`.
//!
//! # Inputs
//!
//! - `--definitions DIR`: the definitions directory, whose document set is every `.yaml` file
//!   under its `pipelines/`. The project's ceiling is the `ceiling.yaml` in it, with or without
//!   `--settings`; without that file the ceiling is open.
//! - `--packs DIR`: a directory of pipeline packs laid out as `<owner>/<pack>/`; it may repeat,
//!   and the packs of every value are given to the loader in order.
//! - `--config FILE`: the repository config, which must parse as YAML.
//! - `--settings DIR`: the settings location's directory, read by `read_load_context`:
//!   `settings.yaml` with its repository settings documents, or else its `config.yaml`. Without
//!   it, the context comes from the directory holding `--config`, with `--config` itself
//!   standing in for `config.yaml` there when that directory holds no `settings.yaml`. With it, the
//!   permission policy is built too: from the stage files and the ceiling of `--definitions` and
//!   the permission tree `permissions/` of `--settings`.
//!
//! # The permission policy
//!
//! With `--settings` the policy is built as the pin builds it ([`project_policy`]), also when the
//! document set is empty or does not compile, so that what would fail the pin fails here. It is not
//! built when one of its sources is refused, which is an error of its own:
//!
//! - a `--definitions` or `--settings` directory that is itself a symbolic link, whether or not its
//!   argument ends in `/` or `/.`; one that holds a `.git` entry, or that is reached through a link
//!   above it, is accepted;
//! - a `ceiling.yaml` that is refused;
//! - what is no regular file in a stage file's place, or on the way to one;
//! - a symbolic link, a nested repository, an empty directory or a special file in the permission
//!   tree, or at it;
//! - a stage file, the `ceiling.yaml` or the permission tree found only under another letter case,
//!   on a disk that ignores it: the pin reads names in their exact case and would find nothing.
//!
//! # Output
//!
//! On stdout come the loader's errors, one line each in its `Display` form: the file, the entry
//! and the call path, then the code and the message. An empty document set is not compiled.
//!
//! A `ceiling.yaml` that holds YAML but no ceiling, that has no content, or that is not a plain
//! file, such as a symbolic link, is the loader's `bad_ceiling` error, found in phase 9; with an
//! empty document set its line is printed all the same.
//!
//! A program that compiles is read back from its canonical bytes and compared with the compiled
//! one, its bytes and its sha256 included. When it does not read back equal, stdout has one line
//! instead, `the compiled program does not read back: ` and why, which names no file or entry.
//! The line guards the program's form: the loader refuses a set whose calls nest deeper than
//! the program's reader allows, with `nested_too_deep` at its place.
//!
//! With `--settings` there follows one line for each refused source, `<path>: not_plain_file: ` and
//! what it is, or `<path>: wrong_case: ` and its spelling on disk; one for the first stage file
//! that does not parse, `<path>: stage_invalid: ` and why,
//! or one for each error of the policy: its file, its code and what is wrong. The path of a stage
//! file starts in `--definitions`, that of a grant in `--settings`. An error that the pin tolerates,
//! leaving the grant out, is a warning: its line starts with `warning: `.
//!
//! It exits 1 with any of these lines but the warnings, which leave the exit code as it is, and 0
//! with none. A missing, repeated or unknown argument, a
//! `--config` it cannot read or parse, or a definitions, packs or settings directory it cannot
//! read, a file in one that is not YAML among them, `ceiling.yaml` included, or a
//! permission tree it cannot read, is one `check pipelines: ` line on stderr,
//! exit 2 and nothing on stdout.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt::Display;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

use mintswarm_config::{
    DiskError, DiskGrantsError, PERMISSION_TREE, PipelinesReadError, STAGE_FILES, StageFileError,
    list_disk, parse_yaml, project_policy, read_ceiling, read_definitions, read_disk_grants,
    read_load_context, read_packs,
};
use mintswarm_domain::permissions::CeilingFile;
use mintswarm_domain::pipeline::load::{CompiledProgram, ContextCeiling, LoadInput, compile};
use mintswarm_domain::vcs::{Entry, EntryKind, RepoPath};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};

use super::{path_flags, read};

/// The usage line, appended to the argument refusals.
pub const USAGE: &str = "usage: mintswarm-runner tool check pipelines --definitions DIR \
                         --packs DIR... --config FILE [--settings DIR]";

/// The ceiling's file name in the definitions directory.
const CEILING: &str = "ceiling.yaml";

/// Runs the check on `argv`, the arguments after `tool check pipelines` exactly as given, in the
/// working directory `cwd`. Failures to write either stream are ignored.
pub fn run(
    argv: &[OsString],
    cwd: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match check(argv, cwd) {
        Ok(findings) => {
            for error in &findings.errors {
                let _ = writeln!(stdout, "{error}");
            }
            for warning in &findings.warnings {
                let _ = writeln!(stdout, "warning: {warning}");
            }
            let _ = stdout.flush();
            Ok(if findings.errors.is_empty() {
                Verdict::Clean
            } else {
                Verdict::Hit
            })
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "check pipelines: {unusable}");
            Err(unusable)
        }
    }
}

/// The lines to print.
#[derive(Default)]
struct Findings {
    /// The errors, which make the check fail.
    errors: Vec<String>,
    /// The warnings, without their prefix, which do not.
    warnings: Vec<String>,
}

/// The lines to print for the arguments `argv`: the loader's errors, or why the compiled program
/// does not read back; none when the set compiles and reads back. An empty set gives the line of a
/// refused ceiling, or none. With `--settings`, the lines of the permission policy follow.
fn check(argv: &[OsString], cwd: &Path) -> Result<Findings, Unusable> {
    let flags = path_flags(
        argv,
        &["--definitions", "--packs", "--config"],
        &["--settings"],
        USAGE,
    )?;
    let [definitions, packs, config, settings] = <[Vec<PathBuf>; 4]>::try_from(flags)
        .map_err(|_| Unusable::new(format!("unexpected arguments; {USAGE}")))?;
    for (name, values) in [
        ("--definitions", &definitions),
        ("--config", &config),
        ("--settings", &settings),
    ] {
        if values.len() > 1 {
            return Err(Unusable::new(format!("{name} given twice; {USAGE}")));
        }
    }
    let mut refused_bases = Vec::new();
    if let Some(settings) = settings.first() {
        for (name, dir) in [("--definitions", &definitions[0]), ("--settings", settings)] {
            if is_link(&cwd.join(dir))? {
                refused_bases.push(format!(
                    "{name} {}: not_plain_file: it is {}",
                    dir.display(),
                    EntryKind::Link
                ));
            }
        }
    }
    let definitions = cwd.join(&definitions[0]);
    let config_path = cwd.join(&config[0]);
    let settings = settings.first().map(|dir| cwd.join(dir));

    let bytes = read(&config_path)?;
    let text = std::str::from_utf8(&bytes)
        .map_err(|_| Unusable::new(format!("{} is not UTF-8", config_path.display())))?;
    let config = parse_yaml(text).map_err(|error| {
        Unusable::new(format!("{} is not YAML: {error}", config_path.display()))
    })?;

    let project = read_definitions(&definitions).map_err(unusable)?;
    let mut given = Vec::new();
    for dir in &packs {
        given.extend(read_packs(&cwd.join(dir)).map_err(unusable)?);
    }
    let context = match &settings {
        Some(dir) => read_load_context(dir, None),
        None => {
            let dir = config_path.parent().unwrap_or(cwd);
            read_load_context(dir, Some(&config)).map_err(|error| match error {
                PipelinesReadError::Split { source, .. } => PipelinesReadError::Split {
                    path: config_path.clone(),
                    source,
                },
                other => other,
            })
        }
    }
    .map_err(unusable)?;
    let ceiling = read_ceiling(&definitions).map_err(unusable)?;
    let context = context.with_ceiling(ceiling.clone());
    let bad_ceiling = context.bad_ceiling().map(|error| error.to_string());

    let mut findings = Findings::default();
    // Cited by the policy's denies, and printed nowhere.
    let ceiling_sha256 = project.listing.get(CEILING).cloned().unwrap_or_default();
    if project.documents.is_empty() {
        findings.errors.extend(bad_ceiling.clone());
    } else {
        let input = LoadInput {
            project,
            packs: given,
        };
        findings.errors = match compile(input, &context) {
            Ok(program) => read_back(&program).err().into_iter().collect(),
            Err(errors) => errors.iter().map(ToString::to_string).collect(),
        };
    }
    let Some(settings) = settings else {
        return Ok(findings);
    };
    let mut refused = refused_bases;
    // A set that stops before the phase that reads the ceiling does not name it.
    refused.extend(bad_ceiling.filter(|line| !findings.errors.contains(line)));
    if refused.is_empty()
        && let ContextCeiling::Read(ceiling) = ceiling
    {
        let ceiling = CeilingFile {
            path: CEILING.to_owned(),
            blob: ceiling_sha256,
            ceiling,
        };
        check_policy(&definitions, &settings, ceiling, &mut findings)?;
    }
    findings.errors.extend(refused);
    Ok(findings)
}

/// Whether the directory `dir` is itself a symbolic link. A trailing `/` or `/.`, with which the
/// system would follow the link, is dropped first; a path that is not there is none.
fn is_link(dir: &Path) -> Result<bool, Unusable> {
    let dir: PathBuf = dir.components().collect();
    match fs::symlink_metadata(&dir) {
        Ok(metadata) => Ok(metadata.is_symlink()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(source) => Err(disk(DiskError::Io { path: dir, source })),
    }
}

/// The stage files of the definitions directory `definitions`, by name. What is no regular file in
/// the place of one, or on the way to it, is added to `refused`, once. Each is looked up by its own
/// path, so on a disk that ignores letter case a file under another case is found, as
/// `ceiling.yaml` is; [`wrong_case`] reports it.
fn stage_files(
    definitions: &Path,
    refused: &mut Vec<Entry>,
) -> Result<BTreeMap<String, Vec<u8>>, Unusable> {
    let mut files = BTreeMap::new();
    for name in STAGE_FILES {
        let path = RepoPath(name.as_bytes().to_vec());
        match list_disk(definitions, &path)
            .map_err(disk)?
            .has_plain_file(&path)
        {
            Ok(true) => {
                files.insert(name.to_owned(), read(&definitions.join(name))?);
            }
            Ok(false) => {}
            Err(entry) if refused.contains(&entry) => {}
            Err(entry) => refused.push(entry),
        }
    }
    Ok(files)
}

/// The line for the source `path` of the directory `dir` when the disk finds it only under another
/// letter case; none when nothing is there.
fn wrong_case(dir: &Path, path: &str) -> Result<Option<String>, Unusable> {
    let io = |path: PathBuf, source| disk(DiskError::Io { path, source });
    let full = dir.join(path);
    match fs::symlink_metadata(&full) {
        Ok(_) => {}
        Err(error) if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => {
            return Ok(None);
        }
        Err(source) => return Err(io(full, source)),
    }
    let held = held_path(path, |parent| {
        let parent = dir.join(parent);
        fs::read_dir(&parent)
            .and_then(|entries| {
                entries
                    .map(|entry| Ok(entry?.file_name().to_string_lossy().into_owned()))
                    .collect()
            })
            .map_err(|source| io(parent, source))
    })?;
    Ok((held != path).then(|| {
        format!(
            "{path}: wrong_case: on disk it is `{held}`, and the pin reads names in their exact \
             letter case"
        )
    }))
}

/// The path `path` as the directories on it spell it: each segment as it is where its directory
/// holds that very name, or else as the name there that differs only in letter case. A segment with
/// neither stays as it is. `names` gives the names in a directory by its path, empty for the first.
fn held_path<E>(path: &str, names: impl Fn(&str) -> Result<Vec<String>, E>) -> Result<String, E> {
    // Both ways, since some letters are one only in upper case and others only in lower case.
    let fold = |name: &str| name.to_lowercase().to_uppercase();
    let mut held = String::new();
    for segment in path.split('/') {
        let names = names(&held)?;
        let name = if names.iter().any(|name| name == segment) {
            segment
        } else {
            let other = names.iter().find(|name| fold(name) == fold(segment));
            other.map_or(segment, String::as_str)
        };
        if !held.is_empty() {
            held.push('/');
        }
        held.push_str(name);
    }
    Ok(held)
}

/// Builds the permission policy from the stage files of the directory `definitions`, its ceiling
/// `ceiling` and the permission tree of `settings`, and adds its errors and warnings to
/// `findings`, or the sources it refuses.
fn check_policy(
    definitions: &Path,
    settings: &Path,
    ceiling: CeilingFile,
    findings: &mut Findings,
) -> Result<(), Unusable> {
    let mut refused = Vec::new();
    let stages = stage_files(definitions, &mut refused)?;
    let grants = match read_disk_grants(settings) {
        Ok(grants) => grants,
        Err(DiskGrantsError::Refused(entries)) => {
            refused.extend(entries);
            BTreeMap::new()
        }
        Err(error) => return Err(Unusable::new(error.to_string())),
    };
    let mut miscased = Vec::new();
    miscased.extend(wrong_case(definitions, CEILING)?);
    for name in stages.keys() {
        miscased.extend(wrong_case(definitions, name)?);
    }
    miscased.extend(wrong_case(settings, PERMISSION_TREE)?);
    if !refused.is_empty() || !miscased.is_empty() {
        findings.errors.extend(refused.iter().map(|entry| {
            let path = String::from_utf8_lossy(&entry.path.0);
            format!("{path}: not_plain_file: it is {}", entry.kind)
        }));
        findings.errors.extend(miscased);
        return Ok(());
    }
    let stage_file = |name: &str| {
        let bytes = stages.get(name)?;
        Some((name.to_owned(), bytes.as_slice()))
    };
    match project_policy(stage_file, Some(&ceiling), &grants) {
        Ok(build) => {
            for error in &build.errors {
                let lines = if error.is_tolerated() {
                    &mut findings.warnings
                } else {
                    &mut findings.errors
                };
                lines.push(error.to_string());
            }
        }
        Err(StageFileError { path, error }) => {
            findings
                .errors
                .push(format!("{path}: stage_invalid: {error}"));
        }
    }
    Ok(())
}

fn disk(error: DiskError) -> Unusable {
    Unusable::new(error.to_string())
}

/// Reads `program` back from its canonical bytes, and gives the line that says why it does not
/// read back equal. The reader compares the bytes itself.
fn read_back(program: &CompiledProgram) -> Result<(), String> {
    let refused = |why: &dyn Display| format!("the compiled program does not read back: {why}");
    let read = CompiledProgram::from_canonical_bytes(&program.canonical_bytes())
        .map_err(|error| refused(&error))?;
    if read != *program {
        return Err(refused(&"it reads back as another program"));
    }
    if read.sha256() != program.sha256() {
        return Err(refused(&"it reads back with another sha256"));
    }
    Ok(())
}

fn unusable(error: PipelinesReadError) -> Unusable {
    Unusable::new(error.to_string())
}

#[cfg(test)]
mod tests {
    use std::convert::Infallible;

    use mintswarm_domain::pipeline::load::{
        DocumentSet, LoadContext, LoadInput, ResolvedSettings, compile,
    };
    use serde_json::json;

    use super::{held_path, read_back};

    /// The path `path` in directories that hold the paths `files`, matched by their exact case.
    fn held(path: &str, files: &[&str]) -> String {
        let names = |dir: &str| {
            let under = |file: &&str| {
                let rest = if dir.is_empty() {
                    file
                } else {
                    file.strip_prefix(dir)?.strip_prefix('/')?
                };
                rest.split('/').next().map(str::to_owned)
            };
            Ok::<_, Infallible>(files.iter().filter_map(under).collect())
        };
        held_path(path, names).unwrap()
    }

    #[test]
    fn a_path_is_spelt_as_its_directories_hold_it() {
        for (path, files, expected) in [
            ("stages/plan.md", &["stages/plan.md"][..], "stages/plan.md"),
            ("stages/plan.md", &["Stages/plan.md"], "Stages/plan.md"),
            ("stages/plan.md", &["stages/Plan.md"], "stages/Plan.md"),
            ("stages/plan.md", &["STAGES/Plan.MD"], "STAGES/Plan.MD"),
            ("ceiling.yaml", &["Ceiling.yaml"], "Ceiling.yaml"),
            ("permissions", &["Permissions/plan/a.yaml"], "Permissions"),
            // Letters beyond ASCII that the disk takes for an `s` and a `k`.
            ("permissions", &["permi\u{17f}sions/a"], "permi\u{17f}sions"),
            ("k.yaml", &["\u{212a}.yaml"], "\u{212a}.yaml"),
            // The exact name wins beside another case.
            (
                "ceiling.yaml",
                &["Ceiling.yaml", "ceiling.yaml"],
                "ceiling.yaml",
            ),
            // No name differs only in case.
            ("ceiling.yaml", &["ceiling.yml"], "ceiling.yaml"),
        ] {
            assert_eq!(held(path, files), expected, "{path} in {files:?}");
        }
    }

    #[test]
    fn a_program_that_does_not_read_back_gives_its_line() {
        let document = json!({
            "version": 1,
            "agents": { "w": {} },
            "actions": { "a": { "impl": { "kind": "agent", "agent": "w" } } },
            "pipelines": { "p": {
                "trigger": { "issue": { "type": "Task" } },
                "state": "implementing",
                "calls": [{ "call": "a" }],
            } },
        });
        let input = LoadInput {
            project: DocumentSet {
                documents: vec![("pipelines/main.yaml".to_owned(), document)],
                listing: [("pipelines/main.yaml".to_owned(), "0".repeat(64))].into(),
                contents: Default::default(),
            },
            packs: Vec::new(),
        };
        let nested = (0..130).fold(json!([]), |below, _| json!([below]));
        let mut resolved = ResolvedSettings::default();
        resolved.agent = Some(nested);
        let context = LoadContext::default().with_resolved_settings(resolved);
        let program = compile(input, &context).unwrap_or_else(|errors| panic!("{errors:#?}"));
        let line = read_back(&program).expect_err("the program does not read back");
        let why = line
            .strip_prefix("the compiled program does not read back: ")
            .unwrap_or_else(|| panic!("{line}"));
        assert!(!why.trim().is_empty(), "{line}");
    }
}
