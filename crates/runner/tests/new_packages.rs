//! `mintswarm-runner tool new-packages`, run as the built binary on temporary git repositories,
//! each made here with its own `HOME` and no system or global git config, and commits built with
//! git plumbing as whole trees. The expected output is stated by the tests themselves. Failures
//! are checked by exit class and the tool's own wording only.

use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");
const CONFIG: &str = ".mintswarm/config.yaml";
const CRATES: &str = "registry+https://github.com/rust-lang/crates.io-index";

/// A config the runner's loader accepts, with `pipeline.review.dependencies` set to `review`.
fn config(review: &str) -> Vec<u8> {
    format!(
        "components:\n  docs: {{ description: The documentation. }}\n\
         pipeline:\n  plan:\n    approval:\n      mode: human\n      \
         limits: {{ files: 10, lines: 500, new_files: 3 }}\n  \
         review:\n    max_rounds: 3\n    dependencies: {review}\n  \
         plan-review: {{ max_rounds: 3 }}\n  \
         design-review: {{ max_rounds: 3 }}\n  \
         decomposition-review: {{ max_rounds: 3 }}\n  \
         landing:\n    mode: human\n    footprint: {{ lines_factor: 1.5 }}\n"
    )
    .into_bytes()
}

const CARGO_BASE: &str = "version = 4\n\n\
    [[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\"serde\"]\n\n\
    [[package]]\nname = \"serde\"\nversion = \"1.0.0\"\n\
    source = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"aa\"\n";

const CARGO_HEAD: &str = "version = 4\n\n\
    [[package]]\nname = \"app\"\nversion = \"0.1.0\"\ndependencies = [\"serde 1.0.1\"]\n\n\
    [[package]]\nname = \"serde\"\nversion = \"1.0.0\"\n\
    source = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"aa\"\n\n\
    [[package]]\nname = \"serde\"\nversion = \"1.0.1\"\n\
    source = \"registry+https://github.com/rust-lang/crates.io-index\"\nchecksum = \"bb\"\n";

const PNPM_HEAD: &str = "lockfileVersion: '9.0'\n\
    importers:\n  .:\n    dependencies:\n      left-pad:\n        specifier: ^1.0.0\n        version: 1.3.0\n\
    packages:\n  left-pad@1.3.0:\n    resolution: { integrity: \"sha512-\u{e9}\" }\n";

/// The project setup file for the fixture's repository on `master`, with both locations at
/// the definitions directory. Every fixture commit holds it ([`Fixture::commit`]), since the tool
/// reads it at the base commit.
fn setup() -> String {
    let location = mintswarm_config::DEFINITIONS_DIR;
    format!(
        "project: widgets
repositories:
  - {{ repo_key: acme--widgets, repo: acme/widgets, work_branch: master }}
trackers:
  - {{ tracker_key: acme--widgets, repo: acme/widgets }}
locations:
  definitions: {{ repo: acme/widgets, ref: master, path: {location} }}
  settings: {{ repo: acme/widgets, ref: master, path: {location} }}
memories: {{ backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }}
decision_tracker: acme--widgets
"
    )
}

/// Writes `text` at the setup file's path in the working tree under `repo`.
fn write_setup(repo: &Path, text: &str) {
    let path = repo.join(mintswarm_config::SETUP_FILE);
    fs::create_dir_all(path.parent().expect("a parent")).expect("the setup directory");
    fs::write(path, text).expect("the setup file");
}

/// A temporary repository, its `HOME`, and a place for outputs.
struct Fixture {
    dir: TempDir,
    counter: std::cell::Cell<u32>,
}

impl Fixture {
    fn new() -> Fixture {
        let dir = TempDir::new().expect("a temporary directory");
        for name in ["repo", "home", "out"] {
            fs::create_dir(dir.path().join(name)).expect("a fixture directory");
        }
        let fixture = Fixture {
            dir,
            counter: std::cell::Cell::new(0),
        };
        fixture.git(&["init", "-q", "-b", "master"], b"");
        fixture
    }

    fn repo(&self) -> PathBuf {
        self.dir.path().join("repo")
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn out(&self) -> PathBuf {
        self.dir.path().join("out")
    }

    fn env(&self, command: &mut Command) {
        for name in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_INDEX_FILE",
            "GIT_CONFIG_PARAMETERS",
            "GIT_CONFIG_COUNT",
        ] {
            command.env_remove(name);
        }
        command
            .env("HOME", self.home())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "new-packages test")
            .env("GIT_AUTHOR_EMAIL", "test@example.invalid")
            .env("GIT_COMMITTER_NAME", "new-packages test")
            .env("GIT_COMMITTER_EMAIL", "test@example.invalid")
            .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
            .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z");
    }

    /// Fixture git in the repository, with `stdin`; it must succeed.
    fn git_with(&self, args: &[&str], stdin: &[u8], index: Option<&Path>) -> String {
        let mut command = Command::new("git");
        self.env(&mut command);
        if let Some(index) = index {
            command.env("GIT_INDEX_FILE", index);
        }
        let mut child = command
            .args(args)
            .current_dir(self.repo())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("git runs");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(stdin)
            .expect("stdin is written");
        let output = child.wait_with_output().expect("git ends");
        assert!(output.status.success(), "fixture git {args:?} failed");
        String::from_utf8(output.stdout)
            .expect("UTF-8 output")
            .trim_end()
            .to_owned()
    }

    fn git(&self, args: &[&str], stdin: &[u8]) -> String {
        self.git_with(args, stdin, None)
    }

    fn next(&self) -> u32 {
        self.counter.set(self.counter.get() + 1);
        self.counter.get()
    }

    /// A commit of `files` (path, mode, bytes) and [`setup`] at the setup file's path as the
    /// whole tree.
    fn commit(&self, files: &[(&str, &str, &[u8])]) -> String {
        let setup = setup();
        let mut files = files.to_vec();
        files.push((mintswarm_config::SETUP_FILE, "100644", setup.as_bytes()));
        self.commit_tree(&files)
    }

    /// A commit of `files` (path, mode, bytes) alone as the whole tree.
    fn commit_tree(&self, files: &[(&str, &str, &[u8])]) -> String {
        let number = self.next();
        let index = self.dir.path().join(format!("index-{number}"));
        let mut records = Vec::new();
        for (path, mode, data) in files {
            let blob = self.git(&["hash-object", "-w", "--stdin"], data);
            records.extend_from_slice(format!("{mode} {blob}\t{path}").as_bytes());
            records.push(0);
        }
        self.git_with(
            &["update-index", "-z", "--index-info"],
            &records,
            Some(&index),
        );
        let tree = self.git_with(&["write-tree"], b"", Some(&index));
        self.git(
            &["commit-tree", &tree, "-m", &format!("fixture {number}")],
            b"",
        )
    }

    /// A commit of regular files.
    fn commit_files(&self, files: &[(&str, &[u8])]) -> String {
        let files: Vec<(&str, &str, &[u8])> = files
            .iter()
            .map(|(path, data)| (*path, "100644", *data))
            .collect();
        self.commit(&files)
    }

    /// Run the binary with `args` in the repository, with `path` as `PATH` when given.
    fn run(&self, args: &[&str], path: Option<&OsString>) -> Output {
        let mut command = Command::new(BIN);
        self.env(&mut command);
        if let Some(path) = path {
            command.env("PATH", path);
        }
        command
            .arg("tool")
            .arg("new-packages")
            .args(["--worktree", "."])
            .args(args)
            .current_dir(self.repo())
            .output()
            .expect("the binary runs")
    }

    /// Run with `--base`, `--head` and `--out` set to the fixture's output directory.
    fn diff(&self, base: &str, head: &str) -> Output {
        let out = self.out();
        self.run(
            &[
                "--base",
                base,
                "--head",
                head,
                "--out",
                out.to_str().expect("UTF-8"),
            ],
            None,
        )
    }

    fn packages_json(&self) -> Option<String> {
        fs::read_to_string(self.out().join("packages.json")).ok()
    }

    fn stale(&self) {
        fs::write(self.out().join("packages.json"), "{\"stale\": true}\n").expect("stale file");
    }
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn problems(fixture: &Fixture) -> serde_json::Value {
    let text = fixture.packages_json().expect("packages.json is written");
    let report: serde_json::Value = serde_json::from_str(&text).expect("JSON");
    report["problems"].clone()
}

/// The directories on `PATH` searched for `name`.
fn which(name: &str) -> PathBuf {
    std::env::var_os("PATH")
        .and_then(|path| {
            std::env::split_paths(&path)
                .map(|dir| dir.join(name))
                .find(|candidate| candidate.is_file())
        })
        .expect("the program is on PATH")
}

fn executable(path: &Path, body: &str) {
    fs::write(path, body).expect("the script");
    fs::set_permissions(path, fs::Permissions::from_mode(0o755)).expect("the mode");
}

#[test]
fn no_process_but_git_runs() {
    let fixture = Fixture::new();
    let markers = TempDir::new().expect("a marker place");
    let marker = |name: &str| markers.path().join(name);
    let script = format!("#!/bin/sh\ntouch '{}'\n", marker("script").display());
    let base = fixture.commit(&[
        (CONFIG, "100644", &config("agent")),
        ("Cargo.lock", "100644", CARGO_BASE.as_bytes()),
        (
            ".mintswarm/dogfood/dependencies/new-packages.py",
            "100755",
            script.as_bytes(),
        ),
    ]);
    let head = fixture.commit(&[
        (CONFIG, "100644", &config("agent")),
        ("Cargo.lock", "100644", CARGO_HEAD.as_bytes()),
        ("web/pnpm-lock.yaml", "100644", PNPM_HEAD.as_bytes()),
        (
            ".mintswarm/dogfood/dependencies/new-packages.py",
            "100755",
            script.as_bytes(),
        ),
    ]);
    // the script is in the worktree too, where a careless tool would run it
    fixture.git(&["read-tree", "--reset", "-u", &head], b"");
    let stubs = TempDir::new().expect("a stub place");
    for name in ["yq", "python3", "python"] {
        executable(
            &stubs.path().join(name),
            &format!("#!/bin/sh\ntouch '{}'\nexit 1\n", marker(name).display()),
        );
    }
    let log = marker("git.log");
    executable(
        &stubs.path().join("git"),
        &format!(
            "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\nexec '{}' \"$@\"\n",
            log.display(),
            which("git").display()
        ),
    );
    let mut path = stubs.path().as_os_str().to_owned();
    if let Some(rest) = std::env::var_os("PATH") {
        path.push(":");
        path.push(rest);
    }
    let out = fixture.out();
    let output = fixture.run(
        &[
            "--base",
            &base,
            "--head",
            &head,
            "--out",
            out.to_str().expect("UTF-8"),
        ],
        Some(&path),
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(fixture.packages_json().is_some());
    for name in ["script", "yq", "python3", "python"] {
        assert!(!marker(name).exists(), "{name} ran");
    }
    let logged = fs::read_to_string(&log).expect("git ran through the wrapper");
    assert!(!logged.is_empty());
    for line in logged.lines() {
        assert!(
            !line.split(' ').any(|arg| arg == "fetch"),
            "git fetch ran: {line}"
        );
    }
}

#[test]
fn remote_tracking_base_reads_its_config() {
    let fixture = Fixture::new();
    let base = fixture.commit_files(&[
        (CONFIG, &config("agent")),
        ("Cargo.lock", CARGO_BASE.as_bytes()),
    ]);
    let head = fixture.commit_files(&[
        (CONFIG, &config("off")),
        ("Cargo.lock", CARGO_HEAD.as_bytes()),
    ]);
    fixture.git(&["update-ref", "refs/heads/master", &head], b"");
    fixture.git(&["update-ref", "refs/remotes/origin/master", &base], b"");
    let output = fixture.diff("origin/master", "HEAD");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let report: serde_json::Value =
        serde_json::from_str(&fixture.packages_json().expect("written")).expect("JSON");
    assert_eq!(report["base"], base.as_str());
    assert_eq!(report["head"], head.as_str());
}

/// The setup file is read at the base commit: a working copy of it the runner refuses, or one
/// that names another definitions location, does not matter.
#[test]
fn the_setup_file_is_read_at_the_base_not_from_the_worktree() {
    let fixture = Fixture::new();
    let base = fixture.commit_files(&[
        (CONFIG, &config("agent")),
        ("Cargo.lock", CARGO_BASE.as_bytes()),
    ]);
    let head = fixture.commit_files(&[
        (CONFIG, &config("agent")),
        ("Cargo.lock", CARGO_HEAD.as_bytes()),
    ]);
    write_setup(&fixture.repo(), &format!("{}unknown_key: 1\n", setup()));
    let output = fixture.diff(&base, &head);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert!(fixture.packages_json().is_some());
}

/// A base commit without the setup file has no project record: exit 2 and no packages file,
/// whatever the working tree holds.
#[test]
fn a_base_without_the_setup_file_exits_2() {
    let fixture = Fixture::new();
    let base = fixture.commit_tree(&[(CONFIG, "100644", config("agent").as_slice())]);
    let head = fixture.commit_files(&[(CONFIG, &config("agent"))]);
    write_setup(&fixture.repo(), &setup());
    fixture.stale();
    let output = fixture.diff(&base, &head);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(fixture.packages_json(), None);
}

#[test]
fn base_without_config_exits_2() {
    let fixture = Fixture::new();
    let base = fixture.commit_files(&[("README.md", b"x\n")]);
    let head = fixture.commit_files(&[(CONFIG, &config("agent"))]);
    fixture.stale();
    let output = fixture.diff(&base, &head);
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        stderr(&output),
        format!("new-packages: no .mintswarm/config.yaml at {base}\n")
    );
    assert_eq!(fixture.packages_json(), None);
}

#[test]
fn missing_plan_approval_names_it() {
    let fixture = Fixture::new();
    let no_approval: &[u8] = b"pipeline:\n  review:\n    dependencies: agent\n";
    let old_shape: &[u8] = b"agents:\n  default: { model: opus }\n\
        pipeline:\n  plan_approval: { mode: human }\n  dependencies: { review: agent }\n  \
        review: { max_rounds: 3 }\n";
    for text in [no_approval, old_shape] {
        let base = fixture.commit_files(&[(CONFIG, text), ("Cargo.lock", CARGO_BASE.as_bytes())]);
        let head = fixture.commit_files(&[(CONFIG, text), ("Cargo.lock", CARGO_HEAD.as_bytes())]);
        let output = fixture.diff(&base, &head);
        assert_eq!(output.status.code(), Some(2));
        assert_eq!(
            stderr(&output),
            "new-packages: config: pipeline.plan.approval is missing\n"
        );
    }
}

#[test]
fn unknown_package_key_is_a_problem() {
    let fixture = Fixture::new();
    for (extra, key) in [
        ("\n[package.extra]\nk = 1\n", "extra"),
        ("kind = \"x\"\n", "kind"),
    ] {
        let base = fixture.commit_files(&[
            (CONFIG, &config("agent")),
            ("Cargo.lock", CARGO_BASE.as_bytes()),
        ]);
        let head_lock = format!("{CARGO_HEAD}{extra}");
        let head = fixture.commit_files(&[
            (CONFIG, &config("agent")),
            ("Cargo.lock", head_lock.as_bytes()),
        ]);
        let output = fixture.diff(&base, &head);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        assert_eq!(
            problems(&fixture),
            serde_json::json!([{
                "path": "Cargo.lock",
                "problem": format!(
                    "cannot read the head lockfile: package 3 (serde) has an unknown key '{key}'"
                ),
            }])
        );
    }
}

#[test]
fn symlinked_lockfile_is_a_problem() {
    let fixture = Fixture::new();
    let base = fixture.commit_files(&[
        (CONFIG, &config("agent")),
        ("Cargo.lock", CARGO_BASE.as_bytes()),
    ]);
    let head = fixture.commit(&[
        (CONFIG, "100644", &config("agent")),
        ("Cargo.lock", "120000", b"elsewhere.lock"),
        ("elsewhere.lock", "100644", CARGO_HEAD.as_bytes()),
    ]);
    let output = fixture.diff(&base, &head);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        problems(&fixture),
        serde_json::json!([{
            "path": "Cargo.lock",
            "problem": format!(
                "cannot read the head lockfile: not a regular file at {head} (mode 120000)"
            ),
        }])
    );
}

#[test]
fn packages_json_is_byte_exact() {
    let fixture = Fixture::new();
    let base = fixture.commit_files(&[
        (CONFIG, &config("agent")),
        ("Cargo.lock", CARGO_BASE.as_bytes()),
    ]);
    let head = fixture.commit_files(&[
        (CONFIG, &config("agent")),
        ("Cargo.lock", CARGO_HEAD.as_bytes()),
        ("web/pnpm-lock.yaml", PNPM_HEAD.as_bytes()),
        ("crates/a/Cargo.toml", b"[package]\n"),
        ("web/package.json", b"{}\n"),
    ]);
    let output = fixture.diff(&base, &head);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let expected = format!(
        r#"{{
  "base": "{base}",
  "changed": [
    "Cargo.lock",
    "crates/a/Cargo.toml",
    "web/package.json",
    "web/pnpm-lock.yaml"
  ],
  "head": "{head}",
  "packages": [
    {{
      "checksum": "bb",
      "direct": true,
      "ecosystem": "cargo",
      "integrity": null,
      "lockfile": "Cargo.lock",
      "name": "serde",
      "previous": [
        "1.0.0"
      ],
      "registry": true,
      "source": "{CRATES}",
      "version": "1.0.1"
    }},
    {{
      "checksum": null,
      "direct": true,
      "ecosystem": "npm",
      "integrity": "sha512-\u00e9",
      "lockfile": "web/pnpm-lock.yaml",
      "name": "left-pad",
      "previous": [],
      "registry": true,
      "source": "registry",
      "version": "1.3.0"
    }}
  ],
  "problems": []
}}
"#
    );
    assert_eq!(fixture.packages_json().expect("written"), expected);
    let out = fixture.out();
    assert_eq!(
        stdout(&output),
        format!(
            "2 new or upgraded packages, 0 problems: {}/packages.json\n",
            out.display()
        )
    );
}

/// A commit's files, path and bytes.
type Files<'a> = &'a [(&'a str, &'a [u8])];

#[test]
fn stale_packages_json_is_removed_on_every_exit() {
    let fixture = Fixture::new();
    let lock = |text: &'static str| ("Cargo.lock", text.as_bytes());
    let off = config("off");
    let agent = config("agent");
    let cases: [(Files<'_>, Files<'_>, i32, bool); 4] = [
        // off
        (
            &[(CONFIG, &off), lock(CARGO_BASE)],
            &[(CONFIG, &off), lock(CARGO_HEAD)],
            0,
            false,
        ),
        // no dependency change
        (
            &[(CONFIG, &agent), ("README.md", b"a\n")],
            &[(CONFIG, &agent), ("README.md", b"b\n")],
            0,
            false,
        ),
        // exit 2
        (&[("README.md", b"a\n")], &[(CONFIG, &agent)], 2, false),
        // success
        (
            &[(CONFIG, &agent), lock(CARGO_BASE)],
            &[(CONFIG, &agent), lock(CARGO_HEAD)],
            0,
            true,
        ),
    ];
    for (base, head, code, written) in cases {
        let base = fixture.commit_files(base);
        let head = fixture.commit_files(head);
        fixture.stale();
        let output = fixture.diff(&base, &head);
        assert_eq!(output.status.code(), Some(code), "{}", stderr(&output));
        let text = fixture.packages_json();
        assert_eq!(text.is_some(), written);
        assert!(!text.is_some_and(|text| text.contains("stale")));
    }
    // arguments are checked first: a refused one leaves the file alone
    fixture.stale();
    let out = fixture.out();
    let output = fixture.run(
        &[
            "--out",
            out.to_str().expect("UTF-8"),
            "--base",
            "-x",
            "--head",
            "HEAD",
        ],
        None,
    );
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        stderr(&output),
        "new-packages: --base must not start with '-': '-x'\n"
    );
    assert!(fixture.packages_json().is_some());
}

#[test]
fn cargo_lock_forms_are_read() {
    let fixture = Fixture::new();
    let hidden = "git+https://evil.example/h.git#1";
    let table =
        format!("[[package]]\nname = \"hidden\"\nversion = \"0.1.0\"\nsource = \"{hidden}\"\n");
    let forms = [
        format!("{CARGO_BASE}\n{table}").replace('\n', "\r\n"),
        format!(
            "{CARGO_BASE}\n[[\"package\"]]\n\"name\" = \"hidden\"\n'version' = \"0.1.0\"\nsource = \"{hidden}\"\n"
        ),
        format!(
            "version = 4\npackage = [{{ name = \"app\", version = \"0.1.0\", dependencies = [\"serde\"] }}, \
             {{ name = \"serde\", version = \"1.0.0\", source = \"{CRATES}\", checksum = \"aa\" }}, \
             {{ name = \"hidden\", version = \"0.1.0\", source = \"{hidden}\" }}]\n"
        ),
        format!("{CARGO_BASE}\n[metadata]\nk = \"v\"\n\n{table}"),
    ];
    for form in forms {
        let base = fixture.commit_files(&[
            (CONFIG, &config("agent")),
            ("Cargo.lock", CARGO_BASE.as_bytes()),
        ]);
        let head =
            fixture.commit_files(&[(CONFIG, &config("agent")), ("Cargo.lock", form.as_bytes())]);
        let output = fixture.diff(&base, &head);
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        let report: serde_json::Value =
            serde_json::from_str(&fixture.packages_json().expect("written")).expect("JSON");
        assert_eq!(
            report["packages"],
            serde_json::json!([{
                "checksum": null,
                "direct": false,
                "ecosystem": "cargo",
                "integrity": null,
                "lockfile": "Cargo.lock",
                "name": "hidden",
                "previous": [],
                "registry": false,
                "source": hidden,
                "version": "0.1.0",
            }]),
            "{form}"
        );
        assert_eq!(report["problems"], serde_json::json!([]), "{form}");
    }
}
