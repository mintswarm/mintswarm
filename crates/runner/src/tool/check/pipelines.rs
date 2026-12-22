//! `mintswarm-runner tool check pipelines --definitions DIR --packs DIR... --config FILE
//! [--settings DIR]`: checks a project's pipeline definitions and the pipeline packs they may
//! import with the pipeline loader, against the tracker action names, the settings tree and the
//! ceiling of the project values it is given. It holds no project's own values: the action names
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
//!   standing in for `config.yaml` there when that directory holds no `settings.yaml`.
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
//! It exits 1 with any of these lines and 0 with none. A missing, repeated or unknown argument, a
//! `--config` it cannot read or parse, or a definitions, packs or settings directory it cannot
//! read, a file in one that is not YAML among them, `ceiling.yaml` included, is one `check pipelines: ` line on stderr,
//! exit 2 and nothing on stdout.

use std::ffi::OsString;
use std::fmt::Display;
use std::io::Write;
use std::path::{Path, PathBuf};

use mintswarm_config::{
    PipelinesReadError, parse_yaml, read_ceiling, read_definitions, read_load_context, read_packs,
};
use mintswarm_domain::pipeline::load::{CompiledProgram, LoadInput, compile};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};

use super::{path_flags, read};

/// The usage line, appended to the argument refusals.
pub const USAGE: &str = "usage: mintswarm-runner tool check pipelines --definitions DIR \
                         --packs DIR... --config FILE [--settings DIR]";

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
            for finding in &findings {
                let _ = writeln!(stdout, "{finding}");
            }
            let _ = stdout.flush();
            Ok(if findings.is_empty() {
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

/// The lines to print for the arguments `argv`: the loader's errors, or why the compiled program
/// does not read back; none when the set compiles and reads back. An empty set gives the line of a
/// refused ceiling, or none.
fn check(argv: &[OsString], cwd: &Path) -> Result<Vec<String>, Unusable> {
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
    .map_err(unusable)?
    .with_ceiling(read_ceiling(&definitions).map_err(unusable)?);

    if project.documents.is_empty() {
        let refused = context.bad_ceiling();
        return Ok(refused.iter().map(ToString::to_string).collect());
    }
    let input = LoadInput {
        project,
        packs: given,
    };
    Ok(match compile(input, &context) {
        Ok(program) => read_back(&program).err().into_iter().collect(),
        Err(errors) => errors.iter().map(ToString::to_string).collect(),
    })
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
    use mintswarm_domain::pipeline::load::{
        DocumentSet, LoadContext, LoadInput, ResolvedSettings, compile,
    };
    use serde_json::json;

    use super::read_back;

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
