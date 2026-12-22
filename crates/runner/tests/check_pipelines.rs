//! `mintswarm-runner tool check pipelines` on the fixture sets under `fixtures/check-pipelines/`:
//! the valid set and an empty document set exit 0 with nothing printed; each invalid set exits 1
//! with an error line naming the file, the entry and the call path; a set whose calls nest past
//! the loader's depth exits 1 with one `nested_too_deep` line, and one nested past what the YAML
//! reader takes exits 2; a human action's `who` is
//! checked against the config's `tracker.actions`, and a `check_verdict` `$setting` reference
//! against the config's settings, or against the `--settings` directory's when it is given; an
//! agent's capabilities are checked against the definitions directory's `ceiling.yaml`, and one that
//! is refused exits 1 with a `bad_ceiling` line, with documents or without;
//! with `--settings` the permission policy is built: an error the pin tolerates is a warning that
//! leaves the exit code, any other is an error line, and a source that is no plain file is refused;
//! unusable input and bad arguments exit 2 with an empty stdout and one stderr line in the tool's
//! own words.

use std::fs;
use std::os::unix::fs::symlink;
use std::os::unix::net::UnixListener;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use mintswarm_domain::permissions::ShellMatcher;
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

/// The stage file of the agent `plan`, which declares `capabilities`.
fn stage(capabilities: &str) -> String {
    format!(
        "---\nname: plan\ndescription: Plans.\ncapabilities: [{capabilities}]\n\
         tier: strong\n---\nPlan.\n"
    )
}

/// A definitions directory `definitions` with the stage `plan` and a settings directory
/// `settings`, side by side in a directory of their own.
struct Project {
    dir: TempDir,
}

impl Project {
    fn new(capabilities: &str) -> Project {
        let dir = TempDir::new().expect("a temporary directory");
        let project = Project { dir };
        project.write("definitions/pipelines/agents/plan.md", &stage(capabilities));
        project.write("settings/settings.yaml", "{}\n");
        project
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn write(&self, name: &str, text: &str) {
        self.make(name.rsplit_once('/').expect("a file in a directory").0);
        fs::write(self.path(name), text).expect("the file is written");
    }

    fn make(&self, name: &str) {
        fs::create_dir_all(self.path(name)).expect("the directory is made");
    }

    /// Writes a shell grant of `agent` under the name its matcher asks for, and gives its path in
    /// the settings directory.
    fn grant(&self, agent: &str, effect: &str, text: &str) -> String {
        let matcher = ShellMatcher::parse(text, false).expect("a matcher");
        let name = mintswarm_domain::permissions::Matcher::Shell(matcher).file_name();
        let path = format!("permissions/{agent}/shell/{name}");
        self.write(&format!("settings/{path}"), &rule(effect, text));
        path
    }

    fn check(&self) -> Output {
        self.check_at("definitions", "settings")
    }

    /// The check of the directories `definitions` and `settings` of this project.
    fn check_at(&self, definitions: &str, settings: &str) -> Output {
        // Joined as text, so that a trailing `/` stays.
        let at = |name: &str| format!("{}/{name}", self.dir.path().display());
        check_alone(&at(definitions), "config", &["--settings", &at(settings)])
    }
}

fn rule(effect: &str, text: &str) -> String {
    format!("version: 1\neffect: {effect}\nmatch: \"{text}\"\n")
}

/// Exit 1 with one line on stdout, which starts with `start`.
fn assert_one_error(output: &Output, start: &str) {
    let out = stdout(output);
    assert_eq!(output.status.code(), Some(1), "{out}{}", stderr(output));
    assert_eq!(out.lines().count(), 1, "{out}");
    assert!(out.starts_with(start), "{start:?}: {out}");
}

#[test]
fn a_policy_without_errors_prints_nothing() {
    let project = Project::new("read, shell");
    assert_clean(&project.check());
    project.grant("plan", "deny", "git push");
    project.grant("plan", "allow", "cargo test");
    assert_clean(&project.check());
}

#[test]
fn a_tolerated_error_is_a_warning_that_leaves_the_exit_code() {
    let project = Project::new("read, shell");
    let path = project.grant("nobody", "deny", "git push");
    let output = project.check();
    let out = stdout(&output);
    assert_eq!(output.status.code(), Some(0), "{out}{}", stderr(&output));
    assert_eq!(
        out,
        format!("warning: {path}: UnknownAgent: agent `nobody`\n")
    );

    // Beside an error of the pipeline definitions, which keeps its exit code and its line.
    project.write("definitions/pipelines/main.yaml", "version: 1\nbogus: 1\n");
    let output = project.check();
    let out = stdout(&output);
    assert_eq!(output.status.code(), Some(1), "{out}");
    assert!(out.starts_with("pipelines/main.yaml: "), "{out}");
    assert!(out.contains("\nwarning: permissions/nobody/"), "{out}");
}

#[test]
fn an_untolerated_error_exits_1_with_documents_or_without() {
    let bad_deny = "permissions/plan/shell/x.yaml";
    for documents in [None, Some(CAPABILITIES), Some("version: 1\nbogus: 1\n")] {
        let project = Project::new("read, shell");
        if let Some(text) = documents {
            project.write("definitions/pipelines/main.yaml", text);
        }
        let has = |output: &Output, start: &str| {
            let out = stdout(output);
            assert_eq!(output.status.code(), Some(1), "{out}{}", stderr(output));
            assert!(
                out.lines().any(|line| line.starts_with(start)),
                "{start}: {out}"
            );
        };
        project.write(&format!("settings/{bad_deny}"), &rule("deny", "git *"));
        has(
            &project.check(),
            &format!("{bad_deny}: BadMatcher: agent `plan`"),
        );
        fs::remove_file(project.path(&format!("settings/{bad_deny}"))).expect("removed");

        // The emptied directory is refused, so it goes too.
        fs::remove_dir_all(project.path("settings/permissions")).expect("removed");
        project.write("definitions/ceiling.yaml", "capabilities: [read]\n");
        has(
            &project.check(),
            "pipelines/agents/plan.md: CapabilityBeyondCeiling: agent `plan`: `shell`",
        );
    }
}

#[test]
fn a_refused_ceiling_skips_the_policy_whatever_the_definitions_do() {
    for link in [true, false] {
        for documents in ["", "version: 1\nbogus: 1\n"] {
            let project = Project::new("read");
            if !documents.is_empty() {
                project.write("definitions/pipelines/main.yaml", documents);
            }
            let ceiling = project.path("definitions/ceiling.yaml");
            if link {
                project.write("definitions/wide.yaml", "{}\n");
                symlink("wide.yaml", ceiling).expect("the link is made");
            } else {
                project.make("definitions/ceiling.yaml/x");
            }
            project.write(
                "settings/permissions/plan/shell/x.yaml",
                &rule("deny", "git *"),
            );
            let output = project.check();
            let out = stdout(&output);
            assert_eq!(output.status.code(), Some(1), "{out}{}", stderr(&output));
            let bad = out.matches("ceiling.yaml: bad_ceiling: ").count();
            assert_eq!(bad, 1, "{out}");
            assert!(!out.contains("BadMatcher"), "{out}");
        }
    }
}

#[test]
fn no_entry_of_the_permission_tree_is_skipped() {
    const FILE: &str = "settings/permissions/plan/shell/x.yaml";
    type Make = fn(&Project);
    let cases: [(&str, &str, Make); 7] = [
        (
            "permissions/plan/shell/x.yaml",
            "a symbolic link",
            |project| {
                project.write("settings/rule.yaml", &rule("deny", "git push"));
                project.make("settings/permissions/plan/shell");
                symlink(project.path("settings/rule.yaml"), project.path(FILE)).expect("linked");
            },
        ),
        ("permissions/plan", "a symbolic link", |project| {
            project.write("settings/elsewhere/shell/x.yaml", &rule("deny", "git"));
            project.make("settings/permissions");
            symlink("../elsewhere", project.path("settings/permissions/plan")).expect("linked");
        }),
        ("permissions", "a symbolic link", |project| {
            project.write("settings/real/plan/shell/x.yaml", &rule("deny", "git"));
            symlink("real", project.path("settings/permissions")).expect("linked");
        }),
        ("permissions/plan", "a nested repository", |project| {
            project.write("settings/permissions/plan/shell/x.yaml", "x");
            project.make("settings/permissions/plan/.git");
        }),
        ("permissions/plan", "an empty directory", |project| {
            project.make("settings/permissions/plan");
        }),
        ("permissions", "an empty directory", |project| {
            project.make("settings/permissions");
        }),
        ("permissions", "a regular file", |project| {
            project.write("settings/permissions", "x");
        }),
    ];
    for (path, kind, make) in cases {
        let project = Project::new("shell");
        make(&project);
        let line = format!("{path}: not_plain_file: it is {kind}");
        assert_one_error(&project.check(), &line);
    }

    // A special file. A socket's path must be short, so its directory is the project's own.
    let project = Project::new("shell");
    project.make("settings/permissions");
    let socket = UnixListener::bind(project.path("settings/permissions/s")).expect("a socket");
    let line = "permissions/s: not_plain_file: it is neither a file nor a directory";
    assert_one_error(&project.check(), line);
    drop(socket);
}

/// On a disk that ignores letter case a source under another case is found, and is an error that
/// names both spellings, since the pin does not find it. On any other disk it is absent here too.
#[test]
fn a_source_under_another_letter_case_is_an_error_where_the_disk_finds_it() {
    for (from, to, named) in [
        (
            "definitions/pipelines/agents",
            "definitions/pipelines/Agents",
            "pipelines/agents/plan.md: wrong_case: on disk it is `pipelines/Agents/plan.md`,",
        ),
        (
            "definitions/pipelines/agents/plan.md",
            "definitions/pipelines/agents/Plan.md",
            "pipelines/agents/plan.md: wrong_case: on disk it is `pipelines/agents/Plan.md`,",
        ),
        (
            "definitions/ceiling.yaml",
            "definitions/Ceiling.yaml",
            "ceiling.yaml: wrong_case: on disk it is `Ceiling.yaml`,",
        ),
        (
            "settings/permissions",
            "settings/Permissions",
            "permissions: wrong_case: on disk it is `Permissions`,",
        ),
    ] {
        let project = Project::new("read, shell");
        project.grant("plan", "deny", "git push");
        project.write("definitions/ceiling.yaml", "capabilities: [read, shell]\n");
        assert_clean(&project.check());

        let aside = project.path("aside");
        fs::rename(project.path(from), &aside).expect("moved aside");
        fs::rename(&aside, project.path(to)).expect("moved back");
        let output = project.check();
        if project.path(from).exists() {
            assert_one_error(&output, named);
        } else {
            // Without its stage file the agent is unknown; the other two are optional.
            let out = stdout(&output);
            assert_eq!(output.status.code(), Some(0), "{out}{}", stderr(&output));
            let unknown = out.contains("UnknownAgent: agent `plan`");
            assert_eq!(
                unknown,
                named.starts_with("pipelines/agents/"),
                "{to}: {out}"
            );
        }
    }
}

#[test]
fn a_stage_file_that_is_linked_or_does_not_parse_exits_1() {
    const STAGE: &str = "definitions/pipelines/agents/plan.md";
    let project = Project::new("read");
    fs::rename(
        project.path(STAGE),
        project.path("definitions/pipelines/plan.md"),
    )
    .expect("moved");
    symlink("../plan.md", project.path(STAGE)).expect("linked");
    let line = "pipelines/agents/plan.md: not_plain_file: it is a symbolic link";
    assert_one_error(&project.check(), line);

    let project = Project::new("read");
    let agents = project.path("definitions/pipelines/agents");
    fs::rename(&agents, project.path("definitions/pipelines/real")).expect("moved");
    symlink("real", &agents).expect("linked");
    let line = "pipelines/agents: not_plain_file: it is a symbolic link";
    assert_one_error(&project.check(), line);

    let project = Project::new("read");
    project.write(STAGE, "# Plan\n");
    assert_one_error(
        &project.check(),
        "pipelines/agents/plan.md: stage_invalid: ",
    );
    // Without `--settings` the stage files are not read.
    let definitions = project.path("definitions");
    let definitions = definitions.to_str().expect("a UTF-8 path");
    assert_clean(&check_alone(definitions, "config", &[]));
}

#[test]
fn a_settings_directory_that_holds_a_git_entry_is_accepted() {
    let project = Project::new("shell");
    project.make("settings/.git");
    project.make("definitions/.git");
    project.grant("plan", "deny", "git push");
    assert_clean(&project.check());
}

#[test]
fn a_settings_directory_reached_through_a_link_above_it_is_accepted() {
    let project = Project::new("shell");
    project.grant("plan", "deny", "git push");
    symlink(".", project.path("above")).expect("linked");
    assert_clean(&project.check_at("above/definitions", "above/settings"));
}

#[test]
fn a_settings_directory_that_is_itself_a_link_is_refused() {
    let project = Project::new("shell");
    // The policy of the linked directory has an error, and is not built.
    project.write(
        "settings/permissions/plan/shell/x.yaml",
        &rule("deny", "git *"),
    );
    symlink("settings", project.path("linked")).expect("linked");
    for given in ["linked", "linked/", "linked/."] {
        assert_one_error(&project.check_at("definitions", given), "--settings ");
    }
}

#[test]
fn a_definitions_directory_that_is_itself_a_link_is_refused() {
    let project = Project::new("shell");
    symlink("definitions", project.path("linked")).expect("linked");
    for given in ["linked", "linked/", "linked/."] {
        assert_one_error(&project.check_at(given, "settings"), "--definitions ");
        // Without `--settings` it is followed, as before.
        let given = format!("{}/{given}", project.dir.path().display());
        assert_clean(&check_alone(&given, "config", &[]));
    }
}
