//! `tool landing-decision` against `landing/decision.py`'s captured runs,
//! `tests/fixtures/landing_decision.jsonl`, written by `tests/fixtures/landing_decision_capture.py`.
//!
//! The fixture repository is rebuilt from the recipe with git plumbing under the capture's fixed
//! identities and dates, and its commit ids are checked against the recorded ones; every commit
//! holds the project setup file, which the tool reads at the base. Each case's files are written
//! into the worktree, and the built binary runs on the case's arguments. Every case exits as `decision.py` did; on exit 0 and 1 the
//! record, stdout and stderr are byte for byte `decision.py`'s, and on exit 2 no record is left
//! and stderr is one `landing-decision: ` line.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");
const FIXTURE: &str = include_str!("fixtures/landing_decision.jsonl");
const RECORD: &str = ".mintswarm/job/outputs/landing.json";
const IDENTITY: [(&str, &str); 4] = [
    ("GIT_AUTHOR_NAME", "Ada Lovelace"),
    ("GIT_AUTHOR_EMAIL", "ada@example.com"),
    ("GIT_COMMITTER_NAME", "Ada Lovelace"),
    ("GIT_COMMITTER_EMAIL", "ada@example.com"),
];

fn real_git() -> PathBuf {
    std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default())
        .map(|dir| dir.join("git"))
        .find(|path| path.is_file())
        .expect("git is on PATH")
}

/// The bytes of a fixture's `{"utf8": text}` or `{"hex": digits}`.
fn bytes(value: &Value) -> Vec<u8> {
    if let Some(text) = value["utf8"].as_str() {
        return text.as_bytes().to_vec();
    }
    let digits = value["hex"].as_str().expect("utf8 or hex bytes");
    (0..digits.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&digits[i..i + 2], 16).expect("hex"))
        .collect()
}

struct Repo {
    dir: TempDir,
    work: PathBuf,
}

impl Repo {
    fn git(&self, args: &[&str], stdin: &[u8], envs: &[(&str, String)]) -> String {
        use std::io::Write as _;
        let mut child = Command::new(real_git())
            .current_dir(&self.work)
            .env_clear()
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("HOME", self.dir.path())
            .envs(envs.iter().map(|(k, v)| (*k, v.as_str())))
            .args(args)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .expect("git runs");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(stdin)
            .expect("git's stdin");
        let output = child.wait_with_output().expect("git ends");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout)
            .expect("UTF-8")
            .trim()
            .to_owned()
    }

    /// The repository the recipe declares, its commit ids checked against the recorded ones.
    fn build(recipe: &Value) -> Repo {
        let dir = TempDir::new().expect("a temporary directory");
        let work = dir.path().join("work");
        fs::create_dir(&work).expect("the worktree");
        let repo = Repo { dir, work };
        let branch = recipe["branch"].as_str().expect("a branch");
        repo.git(&["init", "--quiet", "--template=", "-b", branch], b"", &[]);
        let mut ids: Vec<String> = Vec::new();
        for (n, commit) in recipe["commits"]
            .as_array()
            .expect("commits")
            .iter()
            .enumerate()
        {
            let index = [(
                "GIT_INDEX_FILE",
                repo.dir
                    .path()
                    .join(format!("index-{n}"))
                    .display()
                    .to_string(),
            )];
            for file in commit["files"].as_array().expect("files") {
                let oid = repo.git(
                    &["hash-object", "-w", "--stdin"],
                    &bytes(&file["bytes"]),
                    &[],
                );
                let path = file["path"].as_str().expect("a path");
                let mode = file["mode"].as_str().expect("a mode");
                repo.git(
                    &[
                        "update-index",
                        "--add",
                        "--cacheinfo",
                        &format!("{mode},{oid},{path}"),
                    ],
                    b"",
                    &index,
                );
            }
            let tree = repo.git(&["write-tree"], b"", &index);
            let mut args = vec!["commit-tree".to_owned(), tree];
            for parent in commit["parents"].as_array().expect("parents") {
                let parent = usize::try_from(parent.as_u64().expect("an index")).expect("fits");
                args.extend(["-p".to_owned(), ids[parent].clone()]);
            }
            let date = format!("{} +0000", commit["time"].as_u64().expect("a time"));
            let mut envs: Vec<(&str, String)> = IDENTITY
                .iter()
                .map(|(k, v)| (*k, (*v).to_owned()))
                .collect();
            envs.push(("GIT_AUTHOR_DATE", date.clone()));
            envs.push(("GIT_COMMITTER_DATE", date));
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            let id = repo.git(&args, &bytes(&commit["message"]), &envs);
            assert_eq!(id, commit["id"].as_str().expect("an id"), "commit {n}");
            repo.git(&["update-ref", &format!("refs/heads/c{n}"), &id], b"", &[]);
            ids.push(id);
        }
        repo.git(
            &["update-ref", &format!("refs/heads/{branch}"), &ids[0]],
            b"",
            &[],
        );
        repo
    }

    fn write(&self, path: &str, data: &[u8]) {
        let file = self.work.join(path);
        fs::create_dir_all(file.parent().expect("a parent")).expect("a directory");
        fs::write(file, data).expect("a file");
    }

    /// The case's files, in a worktree cleared of the last case's.
    fn lay_out(&self, case: &Value) {
        for directory in ["cases", ".mintswarm"] {
            let path = self.work.join(directory);
            if path.exists() {
                fs::remove_dir_all(path).expect("the last case's files");
            }
        }
        for file in case["files"].as_array().expect("files") {
            self.write(
                file["path"].as_str().expect("a path"),
                &bytes(&file["bytes"]),
            );
        }
    }

    fn run(&self, argv: &[&str]) -> Output {
        let tmp = self.dir.path().join("tmp");
        fs::create_dir_all(&tmp).expect("a TMPDIR");
        Command::new(BIN)
            .current_dir(&self.work)
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.dir.path())
            .env("TMPDIR", &tmp)
            .args(["tool", "landing-decision", "--worktree", "."])
            .args(argv)
            .output()
            .expect("the tool runs")
    }

    fn record(&self) -> Option<String> {
        let path: &Path = &self.work.join(RECORD);
        path.exists()
            .then(|| fs::read_to_string(path).expect("the record"))
    }
}

/// The project setup file every commit of the recipe holds: the fixture repository on `master`,
/// with both locations at the in-tree definitions directory, so the config is
/// `.mintswarm/config.yaml` as `decision.py` reads it.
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

#[test]
fn every_captured_case_matches_decision_py() {
    let mut lines = FIXTURE
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).expect("a fixture line is JSON"));
    let recipe = lines.next().expect("the recipe");
    assert_eq!(recipe["kind"], "recipe");
    // every commit holds the setup file the tool reads at the base
    for commit in recipe["commits"].as_array().expect("commits") {
        let held = commit["files"]
            .as_array()
            .expect("files")
            .iter()
            .find(|file| file["path"] == mintswarm_config::SETUP_FILE)
            .map(|file| bytes(&file["bytes"]));
        assert_eq!(held, Some(setup().into_bytes()), "{}", commit["id"]);
    }
    let repo = Repo::build(&recipe);
    let mut exits = Vec::new();
    for case in lines {
        assert_eq!(case["kind"], "case");
        let name = case["name"].as_str().expect("a name");
        repo.lay_out(&case);
        let argv: Vec<&str> = case["argv"]
            .as_array()
            .expect("argv")
            .iter()
            .map(|arg| arg.as_str().expect("an argument"))
            .collect();
        let output = repo.run(&argv);
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        let exit = case["exit"].as_i64().expect("an exit code");
        assert_eq!(
            output.status.code().map(i64::from),
            Some(exit),
            "{name}: {stderr}"
        );
        exits.push(exit);
        if exit == 2 {
            assert!(repo.record().is_none(), "{name}: a record is left");
            assert!(output.stdout.is_empty(), "{name}");
            assert_eq!(stderr.lines().count(), 1, "{name}: {stderr}");
            assert!(stderr.starts_with("landing-decision: "), "{name}: {stderr}");
            continue;
        }
        assert_eq!(
            repo.record().as_deref(),
            case["record"].as_str(),
            "{name}: the record"
        );
        assert_eq!(
            String::from_utf8(output.stdout).expect("UTF-8 stdout"),
            case["stdout"].as_str().expect("stdout"),
            "{name}: stdout"
        );
        assert_eq!(stderr, case["stderr"].as_str().expect("stderr"), "{name}");
    }
    // the capture covers every outcome
    for wanted in [0, 1, 2] {
        assert!(exits.contains(&wanted), "no case exits {wanted}");
    }
}
