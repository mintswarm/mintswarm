//! `mintswarm-runner tool verdict-subjects`: the subjects a judged approval's safety verdicts
//! must cover, read as the plan floor reads them, for `msw-judged-land/preconditions.py`.
//!
//! ```text
//! mintswarm-runner tool verdict-subjects protected --globs FILE --paths FILE
//! mintswarm-runner tool verdict-subjects gate-words --gates FILE
//! ```
//!
//! - `protected` prints, as one JSON array, the paths of the PATHS file, a strict JSON array of
//!   strings, that a glob of the GLOBS file matches case-insensitively by
//!   [`mintswarm_rules::glob::matching`], the port of `floor.py`'s `matching`, each once, in
//!   their first order. GLOBS holds one glob per line, split as Python's `str.splitlines`
//!   splits, with empty lines skipped.
//! - `gate-words` prints, as one JSON array, `.mintswarm/config.yaml` and then the words every
//!   command of the `run` list of the GATES file, the `pipeline.gates` mapping as strict JSON,
//!   may name, the port of `floor.py`'s `gate_words`: each command is split strictly by
//!   [`shlex_split`], then into its words by [`shell_words`], and read by [`command_paths`]. As
//!   the floor does, it refuses a mapping whose `run` is neither absent, null nor a list, a gate
//!   that is not a mapping with a command string, and a command that does not split.
//!
//! The arguments after the subcommand follow [`plan_args`]: each flag once, as `--flag value`.
//! Relative paths resolve against the current directory; the tool opens no checkout, runs no
//! process and writes nothing. It exits 0 with the array on stdout, and 2 with one
//! `verdict-subjects: ` line on stderr on a usage error or any input it cannot read.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

use mintswarm_config::{shell_words, shlex_split};
use mintswarm_domain::records::Json;
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::glob::matching;
use mintswarm_rules::json::{self, Style};
use mintswarm_rules::plan_floor::config::command_paths;

use super::plan_args::{self, Spec};

/// The usage line of `protected`.
pub const PROTECTED_USAGE: &str =
    "usage: mintswarm-runner tool verdict-subjects protected --globs FILE --paths FILE";

/// The usage line of `gate-words`.
pub const GATE_WORDS_USAGE: &str =
    "usage: mintswarm-runner tool verdict-subjects gate-words --gates FILE";

/// The config every gate change names first, as `floor.py`'s `CONFIG`.
pub const CONFIG: &str = ".mintswarm/config.yaml";

const PROTECTED_SPEC: Spec = Spec {
    required: &["--globs", "--paths"],
    optional: &[],
    usage: PROTECTED_USAGE,
    issue: false,
};

const GATE_WORDS_SPEC: Spec = Spec {
    required: &["--gates"],
    optional: &[],
    usage: GATE_WORDS_USAGE,
    issue: false,
};

/// Runs the tool with `argv`, the arguments after `verdict-subjects`, resolving paths against
/// `cwd`. Failures to write either stream are ignored.
pub fn run(
    argv: &[OsString],
    cwd: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match execute(argv, cwd) {
        Ok(words) => {
            let array = Json::Array(words.into_iter().map(Json::String).collect());
            let _ = writeln!(stdout, "{}", json::dumps(&array, Style::LINE));
            let _ = stdout.flush();
            Ok(Verdict::Clean)
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "verdict-subjects: {unusable}");
            Err(unusable)
        }
    }
}

/// The subjects the subcommand of `argv` prints.
fn execute(argv: &[OsString], cwd: &Path) -> Result<Vec<String>, Unusable> {
    let usage = || Unusable::new(format!("{PROTECTED_USAGE}; {GATE_WORDS_USAGE}"));
    let Some((command, rest)) = argv.split_first() else {
        return Err(usage());
    };
    if command.as_os_str() == "protected" {
        let args = plan_args::parse(rest, &PROTECTED_SPEC)?;
        let text = read_text(cwd, args.required("--globs"))?;
        let globs: Vec<&str> = splitlines(&text)
            .into_iter()
            .filter(|glob| !glob.is_empty())
            .collect();
        let given = args.required("--paths");
        let paths = string_array(&read_json(cwd, given)?)
            .ok_or_else(|| Unusable::new(format!("{given} is not a JSON array of strings")))?;
        return Ok(protected(&globs, &paths));
    }
    if command.as_os_str() == "gate-words" {
        let args = plan_args::parse(rest, &GATE_WORDS_SPEC)?;
        let gates = read_json(cwd, args.required("--gates"))?;
        let mut words = vec![CONFIG.to_owned()];
        words.extend(gate_words(&gates).map_err(Unusable::new)?);
        return Ok(words);
    }
    Err(usage())
}

/// The text of the file `given`, which must be UTF-8.
fn read_text(cwd: &Path, given: &str) -> Result<String, Unusable> {
    let bytes =
        std::fs::read(cwd.join(given)).map_err(|e| Unusable::new(format!("{given}: {e}")))?;
    String::from_utf8(bytes).map_err(|_| Unusable::new(format!("{given} is not UTF-8")))
}

/// The strict JSON of the file `given`.
fn read_json(cwd: &Path, given: &str) -> Result<Json, Unusable> {
    json::read(&read_text(cwd, given)?)
        .map_err(|e| Unusable::new(format!("{given} is not strict JSON: {e}")))
}

/// The strings of `value`, a JSON array of strings, or `None`.
fn string_array(value: &Json) -> Option<Vec<String>> {
    let Json::Array(items) = value else {
        return None;
    };
    items
        .iter()
        .map(|item| match item {
            Json::String(text) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// The lines of `text` as Python's `str.splitlines` gives them: split at `\n`, `\r`, `\r\n`,
/// `\x0b`, `\x0c`, `\x1c`, `\x1d`, `\x1e`, `\x85`, `\u2028` and `\u2029`, with no empty line after
/// a final break.
fn splitlines(text: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut start = 0;
    let mut chars = text.char_indices().peekable();
    while let Some((at, c)) = chars.next() {
        let breaks = matches!(
            c,
            '\n' | '\r'
                | '\u{b}'
                | '\u{c}'
                | '\u{1c}'
                | '\u{1d}'
                | '\u{1e}'
                | '\u{85}'
                | '\u{2028}'
                | '\u{2029}'
        );
        if !breaks {
            continue;
        }
        lines.push(&text[start..at]);
        start = at + c.len_utf8();
        if c == '\r' && chars.peek().is_some_and(|(_, next)| *next == '\n') {
            chars.next();
            start += 1;
        }
    }
    if start < text.len() {
        lines.push(&text[start..]);
    }
    lines
}

/// The `paths` a glob of `globs` matches case-insensitively, each once, in their first order.
pub fn protected<S: AsRef<str>>(globs: &[S], paths: &[String]) -> Vec<String> {
    let mut hits: Vec<String> = Vec::new();
    for path in paths {
        if !hits.contains(path) && !matching(globs, path, true).is_empty() {
            hits.push(path.clone());
        }
    }
    hits
}

/// The words the commands of `gates`, the `pipeline.gates` mapping, may name, as `floor.py`'s
/// `gate_words` reads them, or the floor's message for a mapping it refuses.
pub fn gate_words(gates: &Json) -> Result<Vec<String>, String> {
    let Json::Object(entries) = gates else {
        return Err("config: pipeline.gates must be a mapping".to_owned());
    };
    let run = entries
        .iter()
        .find(|(key, _)| key == "run")
        .map(|(_, value)| value);
    let commands = match run {
        None | Some(Json::Null) => return Ok(Vec::new()),
        Some(Json::Array(commands)) => commands,
        Some(_) => return Err("config: pipeline.gates.run must be a list".to_owned()),
    };
    let mut words = Vec::new();
    for (index, gate) in commands.iter().enumerate() {
        let command = match gate {
            Json::Object(fields) => fields.iter().find(|(key, _)| key == "command"),
            _ => None,
        };
        let Some((_, Json::String(command))) = command else {
            return Err(format!(
                "config: pipeline.gates.run[{index}] must be a mapping with a command string"
            ));
        };
        let split =
            |error| format!("config: pipeline.gates.run[{index}].command: does not split: {error}");
        shlex_split(command).map_err(split)?;
        let split_words = shell_words(command).map_err(split)?;
        words.extend(
            command_paths(&split_words)
                .paths
                .into_iter()
                .map(|entry| entry.path),
        );
    }
    Ok(words)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_split_as_python_splits_them() {
        assert_eq!(
            splitlines("a\nb\r\nc\rd\u{2028}e\n"),
            ["a", "b", "c", "d", "e"]
        );
        assert_eq!(splitlines("a\n\nb"), ["a", "", "b"]);
        assert!(splitlines("").is_empty());
    }
}
