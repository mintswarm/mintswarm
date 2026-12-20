//! `mintswarm-server project setup settings`: the settings entry added under `locations` with
//! every other line's bytes kept, the definitions location copied with `--definitions-on-main`
//! also on a work branch, flow indicators quoted, a named settings location kept, the default
//! repository settings documents written, never overwritten and loading as repository settings,
//! nothing written outside the setup file and `--dir` and no request sent, and the refusals.

mod support;

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::future::{Future, ready};
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::task::{Context, Poll, Waker};

use mintswarm_config::{
    Action, LocationReader, People, Pins, load_project_config, load_project_setup, parse_yaml,
};
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::{RepoKey, RevId};
use mintswarm_domain::project::{AppRole, Location, ProjectRecord};
use mintswarm_domain::vcs::{BranchName, Entry, EntryKind, Listing, RepoPath};
use mintswarm_github::test_fixtures::responder::Responder;
use mintswarm_server::setup::{
    self, DEFAULT_DOCUMENT, REFUSED, Request, SETTINGS_BRANCH, document_path, flow_scalar,
    insert_settings, proposed_location,
};
use serde_json::json;
use support::{binary, temp_dir};

/// The dogfood shape without its `settings` line: aligned flow entries and trailing comments.
const DOGFOOD: &str = "\
# The project's setup.
project: p
repositories:
  - { repo_key: a, repo: o/a, work_branch: main }   # the first
  - { repo_key: b, repo: o/b, work_branch: main }
trackers:
  - { tracker_key: issues, repo: o/a }
locations:
  definitions: { repo: o/defs, ref: main,   path: .mintswarm }   # where definitions live
memories: { backend: github-branch, repo: o/a, branch: mintswarm-memories }
decision_tracker: issues
";

/// `definitions` as a nested block mapping, followed by a column-0 comment.
const NESTED: &str = "\
project: p
repositories:
  - repo_key: a
    repo: o/a
    work_branch: main
trackers:
  - { tracker_key: issues, repo: o/a }
locations:
    definitions:
        repo: o/defs
        ref: main
        path: \"\"
    # an indented comment
# a column-0 comment
memories: { backend: github-branch, repo: o/a, branch: mintswarm-memories }
decision_tracker: issues
";

/// The settings-branch entry the step adds to these fixtures, without indentation or ending.
const ENTRY: &str = "settings: { repo: o/defs, ref: mintswarm-settings, path: \"\" }";

/// A setup file with definitions at `definitions`, a flow mapping's inside, and `settings`
/// when given.
fn setup_text(definitions: &str, settings: Option<&str>) -> String {
    let settings = settings.map_or_else(String::new, |entry| format!("  settings: {entry}\n"));
    format!(
        "project: p\nrepositories:\n  - {{ repo_key: a, repo: o/a, work_branch: main }}\n  - {{ repo_key: b, repo: o/b, work_branch: main }}\n\
         trackers:\n  - {{ tracker_key: issues, repo: o/a }}\nlocations:\n  definitions: {{ {definitions} }}\n{settings}\
         memories: {{ backend: github-branch, repo: o/a, branch: mem }}\ndecision_tracker: issues\n"
    )
}

/// What a run gave.
struct Outcome {
    code: u8,
    stdout: String,
    stderr: String,
}

/// A temporary root with the setup file in `project/` and `--dir` at `settings/`.
struct Workspace {
    root: tempfile::TempDir,
}

impl Workspace {
    fn new(setup: &[u8]) -> Self {
        let root = temp_dir();
        std::fs::create_dir(root.path().join("project")).expect("cannot create project/");
        std::fs::create_dir(root.path().join("settings")).expect("cannot create settings/");
        std::fs::write(
            root.path().join("project").join("project-setup.yaml"),
            setup,
        )
        .expect("cannot write the setup file");
        Self { root }
    }

    fn setup(&self) -> PathBuf {
        self.root.path().join("project").join("project-setup.yaml")
    }

    fn dir(&self) -> PathBuf {
        self.root.path().join("settings")
    }

    fn setup_bytes(&self) -> Vec<u8> {
        std::fs::read(self.setup()).expect("cannot read the setup file")
    }

    fn setup_string(&self) -> String {
        String::from_utf8(self.setup_bytes()).expect("a UTF-8 setup file")
    }

    /// Runs the step through the library.
    fn run(&self, definitions_on_main: bool) -> Outcome {
        self.run_with(self.setup(), self.dir(), definitions_on_main)
    }

    fn run_with(&self, setup: PathBuf, dir: PathBuf, definitions_on_main: bool) -> Outcome {
        let request = Request {
            setup,
            dir,
            definitions_on_main,
        };
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let code = setup::run(&request, &mut stdout, &mut stderr);
        Outcome {
            code,
            stdout: String::from_utf8(stdout).expect("UTF-8 stdout"),
            stderr: String::from_utf8(stderr).expect("UTF-8 stderr"),
        }
    }

    /// Runs the step through the built binary with `vars`.
    fn run_binary(&self, definitions_on_main: bool, vars: &[(&str, &OsString)]) -> Outcome {
        let setup = self.setup();
        let dir = self.dir();
        let mut args = vec![
            "project",
            "setup",
            "settings",
            "--setup",
            setup.to_str().expect("a UTF-8 path"),
            "--dir",
            dir.to_str().expect("a UTF-8 path"),
        ];
        if definitions_on_main {
            args.push("--definitions-on-main");
        }
        let output = binary(&args, vars);
        Outcome {
            code: u8::try_from(output.status.code().expect("an exit code")).expect("a small code"),
            stdout: String::from_utf8(output.stdout).expect("UTF-8 stdout"),
            stderr: String::from_utf8(output.stderr).expect("UTF-8 stderr"),
        }
    }
}

/// The record `text` loads into.
fn record(text: &str) -> ProjectRecord {
    load_project_setup(text)
        .expect("the setup loads")
        .into_record()
        .expect("the setup makes a record")
}

fn repo_key(key: &str) -> RepoKey {
    RepoKey::new(key).expect("a repo key")
}

/// Asserts the settings location of `record` is `(repo, git_ref, path)`.
fn assert_settings(record: &ProjectRecord, repo: &str, git_ref: &str, path: &str) {
    let settings = record.settings();
    assert_eq!(settings.repository, repo);
    assert_eq!(settings.git_ref, BranchName(git_ref.to_owned()));
    assert_eq!(settings.path, path);
}

#[test]
fn settings_branch_entry_is_added_and_every_other_line_kept() {
    let crlf = DOGFOOD.replace('\n', "\r\n");
    let unterminated = DOGFOOD
        .replace("memories: { backend: github-branch, repo: o/a, branch: mintswarm-memories }\ndecision_tracker: issues\n", "decision_tracker: issues\nmemories: { backend: github-branch, repo: o/a, branch: mintswarm-memories }\n")
        .replace("locations:\n  definitions: { repo: o/defs, ref: main,   path: .mintswarm }   # where definitions live\n", "")
        + "locations:\n  definitions: { repo: o/defs, ref: main, path: .mintswarm }";
    // (text, line ending, indentation of the added line)
    let cases: [(&str, &str, &str); 4] = [
        (DOGFOOD, "\n", "  "),
        (&crlf, "\r\n", "  "),
        (&unterminated, "\n", "  "),
        (NESTED, "\n", "    "),
    ];
    for (text, ending, indent) in cases {
        let workspace = Workspace::new(text.as_bytes());
        let outcome = workspace.run(false);
        assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
        assert_eq!(outcome.stderr, "");
        let edited = workspace.setup_string();
        let line = format!("{indent}{ENTRY}");
        let removed = if text.ends_with('\n') {
            edited.replacen(&format!("{line}{ending}"), "", 1)
        } else {
            edited.replacen(&format!("{ending}{line}"), "", 1)
        };
        assert_eq!(removed, text, "edited {edited:?}");
        assert_eq!(edited.matches(ENTRY).count(), 1, "edited {edited:?}");
        assert_settings(&record(&edited), "o/defs", SETTINGS_BRANCH, "");
        assert!(
            outcome.stdout.starts_with(
                "settings location added: repo o/defs, ref mintswarm-settings, path \"\"\n"
            ),
            "{:?}",
            outcome.stdout
        );
    }
}

#[test]
fn definitions_on_main_copies_the_definitions_location_on_a_work_branch() {
    let text = setup_text("repo: o/a, ref: main, path: .mintswarm", None);
    let workspace = Workspace::new(text.as_bytes());
    let outcome = workspace.run_binary(true, &[]);
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stderr, "");
    let edited = workspace.setup_string();
    assert!(
        edited.contains("\n  settings: { repo: o/a, ref: main, path: \".mintswarm\" }\n"),
        "{edited:?}"
    );
    let record = record(&edited);
    assert_settings(&record, "o/a", "main", ".mintswarm");
    assert_eq!(
        record.work_branch(&repo_key("a")),
        Some(&BranchName("main".to_owned()))
    );
    assert!(record.in_tree(record.settings()));
    for key in ["a", "b"] {
        let document = workspace
            .dir()
            .join(".mintswarm")
            .join("repository-settings")
            .join(format!("{key}.yaml"));
        assert_eq!(
            std::fs::read_to_string(&document).expect("the document"),
            DEFAULT_DOCUMENT
        );
    }
    assert_eq!(
        outcome.stdout,
        "settings location added: repo o/a, ref main, path \".mintswarm\"\n\
         repository settings written: .mintswarm/repository-settings/a.yaml\n\
         repository settings written: .mintswarm/repository-settings/b.yaml\n"
    );
}

#[test]
fn flow_indicators_are_quoted_in_repo_and_ref() {
    assert_eq!(flow_scalar("o/defs"), "o/defs");
    assert_eq!(flow_scalar("main"), "main");
    assert_eq!(flow_scalar(SETTINGS_BRANCH), SETTINGS_BRANCH);
    assert_eq!(flow_scalar("true"), "\"true\"");
    assert_eq!(flow_scalar(""), "\"\"");
    for indicator in [',', '{', '}', ']'] {
        let repo = format!("o/a{indicator}b");
        let git_ref = format!("x{indicator}y");
        assert_eq!(flow_scalar(&repo), format!("\"{repo}\""));
        assert_eq!(flow_scalar(&git_ref), format!("\"{git_ref}\""));
        let text = setup_text(
            &format!("repo: \"{repo}\", ref: \"{git_ref}\", path: \"\""),
            None,
        );
        for definitions_on_main in [false, true] {
            let workspace = Workspace::new(text.as_bytes());
            let outcome = workspace.run(definitions_on_main);
            assert_eq!(outcome.code, 0, "{indicator}: stderr {:?}", outcome.stderr);
            let expected_ref = if definitions_on_main {
                git_ref.as_str()
            } else {
                SETTINGS_BRANCH
            };
            assert_settings(&record(&workspace.setup_string()), &repo, expected_ref, "");
        }
    }
}

#[test]
fn named_settings_location_is_kept() {
    let text = setup_text(
        "repo: o/defs, ref: main, path: .mintswarm",
        Some("{ repo: o/s,   ref: cfg, path: conf }   # kept as written"),
    );
    for definitions_on_main in [false, true] {
        let workspace = Workspace::new(text.as_bytes());
        let outcome = workspace.run(definitions_on_main);
        assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
        assert_eq!(workspace.setup_bytes(), text.as_bytes());
        assert_eq!(
            outcome.stdout.lines().next(),
            Some("settings location kept: repo o/s, ref cfg, path \"conf\"")
        );
        assert!(
            workspace
                .dir()
                .join("conf/repository-settings/a.yaml")
                .is_file()
        );
    }
}

#[test]
fn default_documents_for_two_repositories() {
    let workspace = Workspace::new(DOGFOOD.as_bytes());
    let outcome = workspace.run(false);
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(document_path(&repo_key("a")), "repository-settings/a.yaml");
    for key in ["a", "b"] {
        let relative = document_path(&repo_key(key));
        let text = std::fs::read_to_string(workspace.dir().join(&relative)).expect("the document");
        assert_eq!(text, DEFAULT_DOCUMENT);
        assert_eq!(
            parse_yaml(&text).expect("YAML"),
            json!({"actions": {
                "approve_pr": {"people": "codeowners", "apps": []},
                "merge": {"people": "none", "apps": ["keeper"]},
            }})
        );
        assert!(
            outcome
                .stdout
                .contains(&format!("repository settings written: {relative}\n")),
            "{:?}",
            outcome.stdout
        );
    }
}

/// Files by repository and path, at any commit.
#[derive(Default)]
struct Reader {
    files: BTreeMap<(String, String), Vec<u8>>,
}

impl Reader {
    fn put(&mut self, location: &Location, name: &str, bytes: Vec<u8>) {
        let path = if location.path.is_empty() {
            name.to_owned()
        } else {
            format!("{}/{name}", location.path)
        };
        self.files
            .insert((location.repository.clone(), path), bytes);
    }
}

impl LocationReader for Reader {
    fn read(
        &self,
        location: &Location,
        _commit: &RevId,
        path: &RepoPath,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, RepoReadError>> + Send {
        let path = String::from_utf8(path.0.clone()).expect("a UTF-8 path");
        ready(Ok(self
            .files
            .get(&(location.repository.clone(), path))
            .cloned()))
    }

    fn list(
        &self,
        location: &Location,
        _commit: &RevId,
        path: &RepoPath,
    ) -> impl Future<Output = Result<Listing, RepoReadError>> + Send {
        let held = self.files.keys();
        let held = held.filter(|(repository, _)| *repository == location.repository);
        let entries: Vec<Entry> = held
            .map(|(_, path)| Entry {
                path: RepoPath(path.as_bytes().to_vec()),
                kind: EntryKind::File,
            })
            .collect();
        // It cannot say what a repository it holds nothing of has.
        ready(if entries.is_empty() {
            Err(RepoReadError::Inaccessible)
        } else {
            Ok(Listing::of_entries(path, entries))
        })
    }
}

/// Runs a future that never waits.
fn block_on<F: Future>(future: F) -> F::Output {
    let mut future = pin!(future);
    let mut context = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(output) = future.as_mut().poll(&mut context) {
            return output;
        }
    }
}

#[test]
fn the_fake_lists_the_files_under_a_directory() {
    let workspace = Workspace::new(DOGFOOD.as_bytes());
    assert_eq!(workspace.run(false).code, 0);
    let project = record(&workspace.setup_string());
    let mut reader = Reader::default();
    let location = Location {
        path: "factory".to_owned(),
        ..project.settings().clone()
    };
    for name in ["mappings/b.yaml", "mappings/a.yaml", "mappings-old/c.yaml"] {
        reader.put(&location, name, b"x".to_vec());
    }
    let commit = RevId("1111111111111111111111111111111111111111".to_owned());
    let path = |text: &str| RepoPath(text.as_bytes().to_vec());
    let list = |location: &Location, at: &str| block_on(reader.list(location, &commit, &path(at)));
    assert_eq!(
        list(&location, "factory/mappings")
            .expect("a listing")
            .files,
        [
            path("factory/mappings/a.yaml"),
            path("factory/mappings/b.yaml")
        ]
    );
    assert_eq!(list(&location, "absent"), Ok(Listing::default()));
    let unknown = Location {
        repository: "octo/unknown".to_owned(),
        ..location.clone()
    };
    assert_eq!(list(&unknown, "absent"), Err(RepoReadError::Inaccessible));
}

#[test]
fn default_documents_load_as_repository_settings() {
    let workspace = Workspace::new(DOGFOOD.as_bytes());
    let outcome = workspace.run(false);
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    let project = record(&workspace.setup_string());
    let mut reader = Reader::default();
    reader.put(project.definitions(), "definitions.yaml", b"{}\n".to_vec());
    for key in ["a", "b"] {
        reader.put(
            project.definitions(),
            &format!("repositories/{key}.yaml"),
            format!("components:\n  api-{key}:\n    paths: [\"{key}/**\"]\n").into_bytes(),
        );
        let relative = document_path(&repo_key(key));
        reader.put(
            project.settings(),
            &relative,
            std::fs::read(workspace.dir().join(&relative)).expect("the document"),
        );
    }
    reader.put(
        project.settings(),
        "settings.yaml",
        b"pipeline:\n  plan:\n    approval:\n      mode: human\n      limits: { files: 10, lines: 500, new_files: 5 }\n  plan-review: { max_rounds: 3 }\n  design-review: { max_rounds: 3 }\n  decomposition-review: { max_rounds: 3 }\n  review: { max_rounds: 5 }\n  landing:\n    mode: human\n    footprint: { lines_factor: 1.5 }\n".to_vec(),
    );
    reader.put(
        project.settings(),
        "mappings/default.yaml",
        b"kinds:\n  source: labels\n".to_vec(),
    );
    let pins = Pins {
        definitions: RevId("1111111111111111111111111111111111111111".to_owned()),
        settings: RevId("2222222222222222222222222222222222222222".to_owned()),
    };
    let config = block_on(load_project_config(&reader, &project, &pins, None))
        .expect("the project config loads");
    for key in ["a", "b"] {
        assert!(config.repository_settings(&repo_key(key)).is_some());
        let actions = config
            .repository_actions(&repo_key(key))
            .expect("the actions")
            .expect("the repository");
        let approve = actions.get(Action::ApprovePr);
        assert_eq!(approve.people, People::Codeowners);
        assert!(approve.apps.is_empty());
        let merge = actions.get(Action::Merge);
        assert_eq!(merge.people, People::None);
        assert_eq!(merge.apps, vec![AppRole::Keeper]);
    }
}

#[test]
fn existing_document_is_kept() {
    let workspace = Workspace::new(DOGFOOD.as_bytes());
    let documents = workspace.dir().join("repository-settings");
    std::fs::create_dir(&documents).expect("cannot create the documents directory");
    let existing = b"not: [valid yaml\n";
    std::fs::write(documents.join("a.yaml"), existing).expect("cannot write a.yaml");
    let outcome = workspace.run(false);
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(
        std::fs::read(documents.join("a.yaml")).expect("a.yaml"),
        existing
    );
    assert!(
        outcome
            .stdout
            .contains("repository settings kept: repository-settings/a.yaml\n"),
        "{:?}",
        outcome.stdout
    );
    assert_eq!(
        std::fs::read_to_string(documents.join("b.yaml")).expect("b.yaml"),
        DEFAULT_DOCUMENT
    );

    let workspace = Workspace::new(DOGFOOD.as_bytes());
    let documents = workspace.dir().join("repository-settings");
    std::fs::create_dir(&documents).expect("cannot create the documents directory");
    let target = workspace.root.path().join("target.yaml");
    std::fs::write(&target, b"target\n").expect("cannot write the target");
    symlink(&target, documents.join("a.yaml")).expect("cannot link a.yaml");
    let outcome = workspace.run(false);
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(std::fs::read(&target).expect("the target"), b"target\n");
    assert!(
        outcome
            .stdout
            .contains("repository settings kept: repository-settings/a.yaml\n"),
        "{:?}",
        outcome.stdout
    );
}

/// Every file under `root`, by its path relative to it, with its bytes.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, files: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for entry in std::fs::read_dir(dir).expect("cannot list a directory") {
            let path = entry.expect("a directory entry").path();
            if path.is_dir() {
                walk(root, &path, files);
            } else {
                let relative = path.strip_prefix(root).expect("under the root").to_owned();
                files.insert(relative, std::fs::read(&path).expect("cannot read a file"));
            }
        }
    }
    let mut files = BTreeMap::new();
    walk(root, root, &mut files);
    files
}

#[tokio::test(flavor = "multi_thread")]
async fn writes_only_the_setup_file_and_dir_and_sends_no_request() {
    let server = Responder::start().await;
    let workspace = Workspace::new(DOGFOOD.as_bytes());
    let sibling = workspace.root.path().join("sibling");
    std::fs::create_dir(&sibling).expect("cannot create the sibling");
    std::fs::write(sibling.join("file.txt"), b"untouched\n").expect("cannot write the sibling");
    let before = snapshot(workspace.root.path());

    let base = OsString::from(&server.base);
    let names = [
        "HTTPS_PROXY",
        "HTTP_PROXY",
        "ALL_PROXY",
        "https_proxy",
        "http_proxy",
        "all_proxy",
    ];
    let vars: Vec<(&str, &OsString)> = names.iter().map(|name| (*name, &base)).collect();
    let outcome = workspace.run_binary(false, &vars);
    assert_eq!(outcome.code, 0, "stderr {:?}", outcome.stderr);
    assert_eq!(outcome.stderr, "");

    let after = snapshot(workspace.root.path());
    let setup = PathBuf::from("project/project-setup.yaml");
    for (path, bytes) in &before {
        if *path != setup {
            assert_eq!(after.get(path), Some(bytes), "{} changed", path.display());
        }
    }
    assert_ne!(after.get(&setup), before.get(&setup));
    for path in after.keys().filter(|path| !before.contains_key(*path)) {
        assert!(path.starts_with("settings"), "{} was added", path.display());
    }
    let forms = [
        "settings location added: ",
        "settings location kept: ",
        "repository settings written: ",
        "repository settings kept: ",
    ];
    for line in outcome.stdout.lines() {
        assert!(
            forms.iter().any(|form| line.starts_with(form)),
            "unexpected line {line:?}"
        );
        assert!(!line.contains("work branch"), "advice in {line:?}");
    }
    assert!(server.requests().is_empty());
}

#[test]
fn refusals_write_nothing() {
    let flow = DOGFOOD.replace(
        "locations:\n  definitions: { repo: o/defs, ref: main,   path: .mintswarm }   # where definitions live\n",
        "locations: { definitions: { repo: o/defs, ref: main, path: .mintswarm } }\n",
    );
    let unloadable = DOGFOOD.replace("decision_tracker: issues\n", "decision_tracker: nobody\n");
    let not_utf8 = [DOGFOOD.as_bytes(), b"# \xff\n"].concat();

    let check = |workspace: &Workspace, setup: &[u8], outcome: Outcome, what: &str| {
        assert_eq!(outcome.code, REFUSED, "{what}: stdout {:?}", outcome.stdout);
        assert_eq!(outcome.stdout, "", "{what}");
        assert_eq!(
            outcome.stderr.lines().count(),
            1,
            "{what}: {:?}",
            outcome.stderr
        );
        assert!(
            outcome
                .stderr
                .starts_with("mintswarm-server project setup settings: "),
            "{what}: {:?}",
            outcome.stderr
        );
        assert_eq!(workspace.setup_bytes(), setup, "{what}");
        assert!(
            !workspace.dir().join("repository-settings/a.yaml").exists(),
            "{what}"
        );
    };

    for (what, setup) in [
        ("flow-style locations", flow.as_bytes().to_vec()),
        (
            "a setup file that does not load",
            unloadable.as_bytes().to_vec(),
        ),
        ("a setup file that is not UTF-8", not_utf8),
    ] {
        let workspace = Workspace::new(&setup);
        let outcome = workspace.run(false);
        check(&workspace, &setup, outcome, what);
    }

    let workspace = Workspace::new(DOGFOOD.as_bytes());
    let missing = workspace.root.path().join("missing");
    let outcome = workspace.run_with(workspace.setup(), missing.clone(), false);
    check(&workspace, DOGFOOD.as_bytes(), outcome, "a missing --dir");
    assert!(!missing.exists());

    let workspace = Workspace::new(DOGFOOD.as_bytes());
    let file = workspace.root.path().join("file");
    std::fs::write(&file, b"").expect("cannot write the file");
    let outcome = workspace.run_with(workspace.setup(), file, false);
    check(&workspace, DOGFOOD.as_bytes(), outcome, "a file as --dir");

    let workspace = Workspace::new(DOGFOOD.as_bytes());
    let elsewhere = workspace.root.path().join("elsewhere");
    std::fs::create_dir(&elsewhere).expect("cannot create elsewhere");
    symlink(&elsewhere, workspace.dir().join("repository-settings"))
        .expect("cannot link repository-settings");
    let outcome = workspace.run(false);
    check(
        &workspace,
        DOGFOOD.as_bytes(),
        outcome,
        "a symlinked repository-settings",
    );
    assert_eq!(std::fs::read_dir(&elsewhere).expect("elsewhere").count(), 0);
}

#[test]
fn insertion_refuses_what_it_cannot_place() {
    let draft = load_project_setup(DOGFOOD).expect("the setup loads");
    let location = proposed_location(&draft, false);
    assert_eq!(location.git_ref, BranchName(SETTINGS_BRANCH.to_owned()));
    assert_eq!(location.path, "");
    assert_eq!(location.repository, "o/defs");
    assert!(insert_settings("project: p\n", &location).is_err());
    let anchored = DOGFOOD.replace("locations:\n", "locations: &l\n");
    assert!(insert_settings(&anchored, &location).is_err());
}
