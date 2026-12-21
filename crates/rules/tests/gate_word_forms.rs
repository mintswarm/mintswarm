//! The forms in which a gate command names a file, as the plan floor's `gate_words` reads them
//! (the cases of `.claude/skills/msw-judged-land/selftest.py`), run on the gate paths rule and on
//! the readiness check's gate words: each file a found form names is a command load and a gate
//! word, and the file a negative form names is neither.

use std::collections::BTreeMap;

use mintswarm_config::RunGate;
use mintswarm_rules::exit::Unusable;
use mintswarm_rules::gate_paths::{Finding, Inputs, Site, findings};
use mintswarm_rules::readiness::gate_words;
use serde_json::json;

/// The forms that name a file: the form, the command and the file it names.
const FOUND: [(&str, &str, &str); 20] = [
    (
        "after a `cd` and a `..`",
        "cd web && node ../mcp/x.mjs",
        "mcp/x.mjs",
    ),
    (
        "after a `cd` back",
        "cd web/apps && cd .. && node run.mjs",
        "web/run.mjs",
    ),
    (
        "through a `..` at the root",
        "node web/../mcp/x.mjs",
        "mcp/x.mjs",
    ),
    (
        "with a `.` and an empty segment",
        "bash tools/.//x.sh",
        "tools/x.sh",
    ),
    (
        "after a `cd` that a semicolon ends",
        "cd web; node run.mjs",
        "web/run.mjs",
    ),
    ("before a semicolon", "bash tools/x.sh; true", "tools/x.sh"),
    (
        "before an ampersand without a space",
        "bash tools/x.sh&& true",
        "tools/x.sh",
    ),
    (
        "after a pipe without a space",
        "true |tools/x.sh",
        "tools/x.sh",
    ),
    ("in a subshell", "(cd web && node run.mjs)", "web/run.mjs"),
    (
        "in a second subshell",
        "(cd web && node a.mjs) && (cd mcp && node run.mjs)",
        "mcp/run.mjs",
    ),
    (
        "in the directory of a closed subshell",
        "(cd web && true) && node run.mjs",
        "web/run.mjs",
    ),
    (
        "after a quoted closing parenthesis",
        "(cd web && echo ')' && node run.mjs)",
        "web/run.mjs",
    ),
    (
        "after an escaped closing parenthesis",
        r"(cd web && find . \) && node run.mjs)",
        "web/run.mjs",
    ),
    (
        "in a case branch",
        "(cd web && case $X in a) node run.mjs;; esac)",
        "web/run.mjs",
    ),
    (
        "after a quoted opening parenthesis",
        "(cd web && echo '(') && (cd mcp && node run.mjs)",
        "mcp/run.mjs",
    ),
    ("whose name is shell punctuation", "cat '(&)'", "(&)"),
    (
        "that a redirection reads",
        "cat <tools/x.txt",
        "tools/x.txt",
    ),
    (
        "that a redirection writes",
        "true >>tools/x.txt",
        "tools/x.txt",
    ),
    (
        "as an option's value",
        "tool --config=tools/x.yaml",
        "tools/x.yaml",
    ),
    (
        "as an option's value after a `cd`",
        "cd web && tool --config=../tools/x.yaml",
        "tools/x.yaml",
    ),
];

/// The forms that do not name a file: the form, the command and the file it must not name.
const NOT_FOUND: [(&str, &str, &str); 2] = [
    (
        "outside the repository",
        "cd web && node ../../mcp/x.mjs",
        "mcp/x.mjs",
    ),
    (
        "whose quoted name holds a semicolon",
        "bash 'tools/x.sh;y'",
        "tools/x.sh",
    ),
];

/// Every form, with whether it names its file.
fn forms() -> impl Iterator<Item = (&'static str, &'static str, &'static str, bool)> {
    FOUND
        .iter()
        .map(|&(form, command, file)| (form, command, file, true))
        .chain(
            NOT_FOUND
                .iter()
                .map(|&(form, command, file)| (form, command, file, false)),
        )
}

/// Whether the gate paths rule reports `file` as an uncovered load of `command` at the site
/// `command`, the gate's `paths` covering nothing and `file` the one tracked file.
fn gate_paths_loads(command: &str, file: &str) -> bool {
    let gate = RunGate {
        name: "g".to_owned(),
        command: command.to_owned(),
        timeout: 1800,
        paths: Some(vec!["no-such/**".to_owned()]),
        crates: None,
        cache: true,
    };
    let crate_inputs = BTreeMap::new();
    let sources = vec![".mintswarm/config.yaml".to_owned()];
    let inputs = Inputs {
        run: std::slice::from_ref(&gate),
        run_all: &[],
        crate_inputs: &crate_inputs,
        sources: &sources,
    };
    let files = vec![file.to_owned()];
    let mut read = |_: &str| -> Result<Option<Vec<u8>>, Unusable> { Ok(Some(b"\n".to_vec())) };
    findings(inputs, &[], &files, &mut read)
        .expect("findings")
        .iter()
        .any(|finding| {
            matches!(finding, Finding::Uncovered { path, site: Site::Command, .. } if path == file)
        })
}

#[test]
fn gate_paths_finds_a_file_in_every_form() {
    for (form, command, file, found) in forms() {
        assert_eq!(
            gate_paths_loads(command, file),
            found,
            "a file {form}: `{command}` and {file}"
        );
    }
}

#[test]
fn readiness_finds_a_file_in_every_form() {
    for (form, command, file, found) in forms() {
        let config = json!({"pipeline": {"gates": {"run": [{"name": "x", "command": command}]}}});
        assert_eq!(
            gate_words(&config).iter().any(|word| word == file),
            found,
            "a file {form}: `{command}` and {file}"
        );
    }
}
