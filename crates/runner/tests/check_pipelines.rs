//! `mintswarm-runner tool check pipelines` on the fixture sets under `fixtures/check-pipelines/`:
//! the valid set and an empty document set exit 0 with nothing printed; each invalid set exits 1
//! with an error line naming the file, the entry and the call path; a set whose calls nest past
//! the loader's depth exits 1 with one `nested_too_deep` line, and one nested past what the YAML
//! reader takes exits 2; a human action's `who` is
//! checked against the config's `tracker.actions`, and a `check_verdict` `$setting` reference
//! against the config's settings, or against the `--settings` directory's when it is given; an
//! agent's capabilities are checked against the definitions directory's `ceiling.yaml`, and one that
//! is refused exits 1 with a `bad_ceiling` line, with documents or without;
//! unusable input and bad arguments exit 2 with an empty stdout and one stderr line in the tool's
//! own words.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// The fixture root, the working directory of every run.
fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/check-pipelines")
}

/// `tool check pipelines` run in the fixture root with `args`.
fn run(args: &[&str]) -> Output {
    Command::new(BIN)
        .args(["tool", "check", "pipelines"])
        .args(args)
        .current_dir(root())
        .output()
        .expect("mintswarm-runner runs")
}

/// The check of the set `set` with the fixture packs and the config of `config`.
fn check_with_packs(set: &str, config: &str) -> Output {
    run(&[
        "--definitions",
        set,
        "--packs",
        "packs",
        "--config",
        &format!("{config}/config.yaml"),
    ])
}

/// The check of the set `set`, which imports nothing, with an empty packs directory, the config
/// of `config` and the extra arguments `extra`.
fn check_alone(set: &str, config: &str, extra: &[&str]) -> Output {
    let empty = TempDir::new().expect("a temporary directory");
    let packs = empty.path().to_str().expect("a UTF-8 path").to_owned();
    let config = format!("{config}/config.yaml");
    let mut args = vec!["--definitions", set, "--packs", &packs, "--config", &config];
    args.extend(extra);
    run(&args)
}

fn stdout(output: &Output) -> String {
    String::from_utf8(output.stdout.clone()).expect("stdout is UTF-8")
}

fn stderr(output: &Output) -> String {
    String::from_utf8(output.stderr.clone()).expect("stderr is UTF-8")
}

fn assert_clean(output: &Output) {
    assert_eq!(output.status.code(), Some(0), "{}", stderr(output));
    assert_eq!(stdout(output), "");
}

/// Exit 1 with a line naming `pipelines/main.yaml`, an entry, a call path and `code`.
fn assert_error(output: &Output, code: &str) {
    let out = stdout(output);
    assert_eq!(output.status.code(), Some(1), "{out}{}", stderr(output));
    let named = out.lines().any(|line| {
        (line.starts_with("pipelines/main.yaml: pipeline ")
            || line.starts_with("pipelines/main.yaml: action "))
            && line
                .find(": at ")
                .zip(line.find(&format!(": {code}: ")))
                .is_some_and(|(at, code)| at < code)
    });
    assert!(
        named,
        "no {code} line naming file, entry and call path: {out}"
    );
}

/// Exit 2, an empty stdout and one `check pipelines: ` line on stderr.
fn assert_unusable(output: &Output) {
    let err = stderr(output);
    assert_eq!(output.status.code(), Some(2), "{err}");
    assert_eq!(stdout(output), "");
    assert_eq!(err.lines().count(), 1, "{err}");
    assert!(err.starts_with("check pipelines: "), "{err}");
}

#[test]
fn a_valid_set_exits_0() {
    assert_clean(&check_with_packs("approve-pr", "config"));
}

#[test]
fn each_invalid_set_exits_1_naming_file_entry_and_call_path() {
    assert_error(
        &check_with_packs("approve-release", "config"),
        "unknown_tracker_action",
    );
    assert_error(
        &check_with_packs("missing-action", "config"),
        "missing_name",
    );
    assert_error(
        &check_alone("verdict", "config-without-knob", &[]),
        "unknown_setting",
    );
}

#[test]
fn unusable_input_exits_2() {
    assert_unusable(&check_with_packs("no-such-set", "config"));

    let dir = TempDir::new().expect("a temporary directory");
    let config = dir.path().join("config.yaml");
    fs::write(&config, "tracker: [unclosed\n").expect("the config is written");
    assert_unusable(&run(&[
        "--definitions",
        "approve-pr",
        "--packs",
        "packs",
        "--config",
        config.to_str().expect("a UTF-8 path"),
    ]));
}

#[test]
fn who_names_a_tracker_action_of_the_config() {
    assert_eq!(
        check_with_packs("approve-release", "config").status.code(),
        Some(1)
    );
    assert_clean(&check_with_packs("approve-pr", "config"));
}

#[test]
fn a_setting_reference_needs_the_knob() {
    assert_eq!(
        check_alone("verdict", "config-without-knob", &[])
            .status
            .code(),
        Some(1)
    );
    assert_clean(&check_alone("verdict", "config", &[]));
}

#[test]
fn settings_resolve_against_the_settings_directory() {
    assert_clean(&check_alone(
        "verdict",
        "config-without-knob",
        &["--settings", "settings"],
    ));
}

#[test]
fn an_empty_document_set_exits_0() {
    let dir = TempDir::new().expect("a temporary directory");
    fs::create_dir_all(dir.path().join("pipelines/templates")).expect("the directory is made");
    fs::write(dir.path().join("pipelines/templates/x.md"), "# X\n").expect("the file is written");
    assert_clean(&check_alone(
        dir.path().to_str().expect("a UTF-8 path"),
        "config",
        &[],
    ));
}

/// The document of the `capabilities` set.
const CAPABILITIES: &str =
    include_str!("fixtures/check-pipelines/capabilities/pipelines/main.yaml");

/// A definitions directory whose document set is the `capabilities` set's, or empty without
/// `documents`, with `ceiling.yaml` holding `ceiling` when given.
fn capabilities_set(documents: bool, ceiling: Option<&str>) -> TempDir {
    let dir = TempDir::new().expect("a temporary directory");
    let pipelines = dir.path().join("pipelines");
    fs::create_dir_all(&pipelines).expect("the directory is made");
    if documents {
        fs::write(pipelines.join("main.yaml"), CAPABILITIES).expect("the set is written");
    }
    if let Some(ceiling) = ceiling {
        fs::write(dir.path().join("ceiling.yaml"), ceiling).expect("the ceiling is written");
    }
    dir
}

/// The check of the definitions directory `dir` with the extra arguments `extra`.
fn check_dir(dir: &TempDir, extra: &[&str]) -> Output {
    check_alone(dir.path().to_str().expect("a UTF-8 path"), "config", extra)
}

/// Exit 1 with one line, the refused ceiling's.
fn assert_bad_ceiling(output: &Output, what: &str) {
    let out = stdout(output);
    assert_eq!(
        output.status.code(),
        Some(1),
        "{what}: {out}{}",
        stderr(output)
    );
    assert_eq!(out.lines().count(), 1, "{what}: {out}");
    assert!(
        out.starts_with("ceiling.yaml: bad_ceiling: "),
        "{what}: {out}"
    );
}

#[test]
fn an_agent_beyond_the_ceiling_exits_1_naming_its_call_paths() {
    for extra in [&[][..], &["--settings", "settings"]] {
        let output = check_alone("capabilities", "config", extra);
        let out = stdout(&output);
        assert_eq!(output.status.code(), Some(1), "{out}{}", stderr(&output));
        assert_eq!(out.lines().count(), 1, "{out}");
        assert!(
            out.starts_with(
                "pipelines/main.yaml: agent builder: at p/build: capability_beyond_ceiling: "
            ),
            "{out}"
        );
        assert!(out.contains("`shell`"), "{out}");
        assert!(out.contains("p/build, p/rebuild"), "{out}");
    }
}

#[test]
fn an_agent_within_the_ceiling_or_without_one_exits_0() {
    let allowing = capabilities_set(true, Some("capabilities: [read, shell]\n"));
    assert_clean(&check_dir(&allowing, &[]));
    assert_clean(&check_dir(&capabilities_set(true, None), &[]));
}

#[test]
fn a_refused_ceiling_exits_1_with_documents_or_without() {
    for documents in [true, false] {
        for ceiling in ["bogus: 1\n", "capabilities: [write]\n", ""] {
            let dir = capabilities_set(documents, Some(ceiling));
            let what = format!("{ceiling:?}, documents: {documents}");
            assert_bad_ceiling(&check_dir(&dir, &[]), &what);
            assert_bad_ceiling(&check_dir(&dir, &["--settings", "settings"]), &what);
        }
        assert_unusable(&check_dir(
            &capabilities_set(documents, Some("capabilities: [unclosed\n")),
            &[],
        ));
    }
}

#[cfg(unix)]
#[test]
fn a_linked_ceiling_exits_1_with_documents_or_without() {
    for documents in [true, false] {
        let dir = capabilities_set(documents, None);
        fs::write(dir.path().join("wide.yaml"), "{}\n").expect("the target is written");
        std::os::unix::fs::symlink("wide.yaml", dir.path().join("ceiling.yaml"))
            .expect("the link is made");
        assert_bad_ceiling(&check_dir(&dir, &[]), &format!("documents: {documents}"));
    }
}

#[test]
fn a_set_nested_past_the_limits_is_refused() {
    let set = |depth: usize| {
        let chain = (0..depth).fold(String::new(), |below, _| {
            format!("{{ call: escalate, on_status: {{ failed: [{below}] }} }}")
        });
        format!(
            "version: 1\n\
             agents: {{ w: {{}} }}\n\
             actions: {{ a: {{ impl: {{ kind: agent, agent: w }} }} }}\n\
             pipelines:\n  \
               p:\n    \
                 trigger: {{ issue: {{ type: Task }} }}\n    \
                 state: implementing\n    \
                 calls: [{{ call: a, after: [{chain}] }}]\n"
        )
    };
    let check = |depth: usize| {
        let dir = TempDir::new().expect("a temporary directory");
        let pipelines = dir.path().join("pipelines");
        fs::create_dir_all(&pipelines).expect("the directory is made");
        fs::write(pipelines.join("main.yaml"), set(depth)).expect("the set is written");
        check_alone(dir.path().to_str().expect("a UTF-8 path"), "config", &[])
    };
    // 23 calls below `a` are 24 deep, the expansion's limit.
    assert_clean(&check(23));

    let output = check(24);
    let out = stdout(&output);
    assert_eq!(output.status.code(), Some(1), "{out}{}", stderr(&output));
    assert_eq!(out.lines().count(), 1, "{out}");
    let path = format!("p/a/{}", vec!["escalate"; 24].join("/"));
    let line = format!("pipelines/main.yaml: pipeline p: at {path}: nested_too_deep: ");
    assert!(out.starts_with(&line), "{out}");

    // 60 calls nest the file past what the YAML reader takes.
    assert_unusable(&check(60));
}

#[test]
fn usage_errors_exit_2() {
    assert_unusable(&run(&["--definitions", "approve-pr", "--packs", "packs"]));
    assert_unusable(&run(&[
        "--definitions",
        "approve-pr",
        "--definitions",
        "approve-release",
        "--packs",
        "packs",
        "--config",
        "config/config.yaml",
    ]));
}
