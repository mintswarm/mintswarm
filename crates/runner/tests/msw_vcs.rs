//! `mintswarm-runner tool msw-vcs` end to end over a work tree built in the test, and the client
//! end to end.
//!
//! Tool mode: each case runs the built binary in a work tree whose history has a root `R`, a
//! main-line base `B` and a job line `H1`, `H` from `R`, with `.mintswarm/job/inputs/vcs.json`
//! naming `B`, and compares stdout, stderr and the exit code with the literal text written in the
//! test:
//!
//! - `log_lists_the_commits_and_their_paths`: `log`, `log base`, `log merge-base..head -- dir` and
//!   an empty `log head..head`;
//! - `diff_gives_each_form`: the patch, `--numstat`, `--name-only` and `--raw` of `diff --job`, and
//!   `diff base head -- a.txt`;
//! - `show_gives_the_commit_a_file_and_a_tree`: `show head`, `show head:a.txt` and `show head:dir`;
//! - `an_unknown_revision_exits_3`: a full id that names no commit;
//! - `a_missing_or_invalid_job_input_exits_4`: `vcs.json` missing, not an object, and with a branch
//!   name as `base`.
//!
//! End to end: the built `msw-vcs` client, copied into an attempt's tool directory, answers from
//! an unrelated working directory with only `PATH` in its environment.

use std::path::Path;
use std::process::{self, Command};
use std::sync::Arc;
use std::{env, fs};

use mintswarm_domain::ids::{RepoKey, RevId};
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::runner::v1::{ProbeResult, probe_result};
use mintswarm_runner::exec::git::{GitStore, store_path};
use mintswarm_runner::exec::tools::{RequestRecord, RequestSink, ToolDir, TrackerJob};

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");
const CLIENT: &str = env!("CARGO_BIN_EXE_msw-vcs");

/// The repository a fixture git call works on.
enum GitDir<'a> {
    /// A bare store: `GIT_DIR` is the store.
    Bare(&'a Path),
    /// A work tree: `GIT_DIR` is its `.git` and `GIT_WORK_TREE` the tree itself.
    WorkTree(&'a Path),
}

/// Fixture git on `repo`, with no configuration from the system or the user, fixed identities
/// and `date` as the author and committer date.
fn git(repo: &GitDir<'_>, args: &[&str], input: &str, date: &str) -> String {
    use std::io::Write;
    let mut command = Command::new("git");
    command
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap_or_default());
    match repo {
        GitDir::Bare(store) => {
            command.env("GIT_DIR", store);
        }
        GitDir::WorkTree(dir) => {
            command
                .env("GIT_DIR", dir.join(".git"))
                .env("GIT_WORK_TREE", dir)
                .current_dir(dir);
        }
    }
    let mut child = command
        .envs([
            ("GIT_CONFIG_NOSYSTEM", "1"),
            ("GIT_CONFIG_GLOBAL", "/dev/null"),
            ("LC_ALL", "C"),
            ("GIT_AUTHOR_NAME", "Ada Author"),
            ("GIT_AUTHOR_EMAIL", "ada@example.invalid"),
            ("GIT_COMMITTER_NAME", "Cy Committer"),
            ("GIT_COMMITTER_EMAIL", "cy@example.invalid"),
            ("GIT_AUTHOR_DATE", date),
            ("GIT_COMMITTER_DATE", date),
        ])
        .args(args)
        .stdin(process::Stdio::piped())
        .stdout(process::Stdio::piped())
        .spawn()
        .expect("git runs");
    child
        .stdin
        .take()
        .expect("a stdin pipe")
        .write_all(input.as_bytes())
        .expect("git takes its input");
    let output = child.wait_with_output().expect("git ends");
    assert!(output.status.success(), "git {args:?} failed");
    String::from_utf8(output.stdout)
        .expect("UTF-8 output")
        .trim_end()
        .to_owned()
}

/// What a tool run gave.
#[derive(Debug, PartialEq)]
struct Ran {
    stdout: String,
    stderr: String,
    code: Option<i32>,
}

/// The expected run: `stdout`, nothing on stderr and exit 0.
fn ok(stdout: &str) -> Ran {
    Ran {
        stdout: stdout.to_owned(),
        stderr: String::new(),
        code: Some(0),
    }
}

/// The expected refusal: nothing on stdout, `stderr` and `code`.
fn refused(stderr: &str, code: i32) -> Ran {
    Ran {
        stdout: String::new(),
        stderr: stderr.to_owned(),
        code: Some(code),
    }
}

/// A work tree whose history is a root `R` (`a.txt`, `dir/c.txt`), a main-line base `B` that adds
/// `main.txt`, and a job line from `R`: `H1` changes `a.txt` and adds `b.txt`, and `H` changes
/// `dir/c.txt`. `H` is checked out and `vcs.json` names `B` as the base.
struct Worktree {
    dir: tempfile::TempDir,
    r: String,
    b: String,
    h1: String,
    h: String,
}

impl Worktree {
    fn new() -> Worktree {
        let dir = tempfile::TempDir::new().expect("a temporary directory");
        let root = dir.path();
        let repo = GitDir::WorkTree(root);
        let write = |path: &str, text: &str| {
            let path = root.join(path);
            fs::create_dir_all(path.parent().expect("a parent")).expect("the parent directory");
            fs::write(path, text).expect("a file");
        };
        let commit = |paths: &[&str], subject: &str, date: &str| {
            let mut add = vec!["add", "--"];
            add.extend(paths);
            git(&repo, &add, "", date);
            git(&repo, &["commit", "-q", "-m", subject], "", date);
            git(&repo, &["rev-parse", "HEAD"], "", date)
        };
        git(
            &repo,
            &["init", "-q", "-b", "main"],
            "",
            "2026-01-01T00:00:00Z",
        );
        write("a.txt", "a\n");
        write("dir/c.txt", "c\n");
        let r = commit(&["a.txt", "dir/c.txt"], "root", "2026-01-01T00:00:00Z");
        write("main.txt", "main\n");
        let b = commit(&["main.txt"], "main: add main", "2026-01-02T00:00:00Z");
        git(
            &repo,
            &["checkout", "-q", "-b", "job", &r],
            "",
            "2026-01-03T00:00:00Z",
        );
        write("a.txt", "a\nmore\n");
        write("b.txt", "b\n");
        let h1 = commit(
            &["a.txt", "b.txt"],
            "job: edit a, add b",
            "2026-01-03T00:00:00Z",
        );
        write("dir/c.txt", "c\nmore\n");
        let h = commit(&["dir/c.txt"], "job: edit c", "2026-01-04T10:30:00Z");
        let worktree = Worktree { dir, r, b, h1, h };
        worktree.vcs_json(Some(&format!("{{\"base\": \"{}\"}}", worktree.b)));
        worktree
    }

    /// Writes `.mintswarm/job/inputs/vcs.json` with `text`, or removes it.
    fn vcs_json(&self, text: Option<&str>) {
        let path = self.dir.path().join(".mintswarm/job/inputs/vcs.json");
        match text {
            Some(text) => {
                fs::create_dir_all(path.parent().expect("a parent")).expect("the inputs");
                fs::write(path, text).expect("vcs.json");
            }
            None => fs::remove_file(path).expect("vcs.json is removed"),
        }
    }

    /// `BIN tool msw-vcs argv` in the work tree.
    fn run(&self, argv: &[&str]) -> Ran {
        let output = Command::new(BIN)
            .env_clear()
            .env("PATH", env::var_os("PATH").unwrap_or_default())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .current_dir(self.dir.path())
            .arg("tool")
            .arg("msw-vcs")
            .args(["--worktree", "."])
            .args(argv)
            .output()
            .expect("the tool runs");
        Ran {
            stdout: String::from_utf8(output.stdout).expect("UTF-8 stdout"),
            stderr: String::from_utf8(output.stderr).expect("UTF-8 stderr"),
            code: output.status.code(),
        }
    }
}

#[test]
fn log_lists_the_commits_and_their_paths() {
    let w = Worktree::new();
    let (r, b, h1, h) = (&w.r, &w.b, &w.h1, &w.h);
    let job_c = format!(
        "commit {h}\nparent {h1}\nauthor Ada Author <ada@example.invalid>\n\
         date 2026-01-04T10:30:00Z\nsubject job: edit c\npath M dir/c.txt\n"
    );
    assert_eq!(
        w.run(&["log"]),
        ok(&format!(
            "{job_c}\ncommit {h1}\nparent {r}\nauthor Ada Author <ada@example.invalid>\n\
             date 2026-01-03T00:00:00Z\nsubject job: edit a, add b\npath M a.txt\npath A b.txt\n"
        ))
    );
    assert_eq!(
        w.run(&["log", "base"]),
        ok(&format!(
            "commit {b}\nparent {r}\nauthor Ada Author <ada@example.invalid>\n\
             date 2026-01-02T00:00:00Z\nsubject main: add main\npath A main.txt\n\n\
             commit {r}\nauthor Ada Author <ada@example.invalid>\n\
             date 2026-01-01T00:00:00Z\nsubject root\npath A a.txt\npath A dir/c.txt\n"
        ))
    );
    assert_eq!(w.run(&["log", "merge-base..head", "--", "dir"]), ok(&job_c));
    assert_eq!(w.run(&["log", "head..head"]), ok(""));
}

#[test]
fn diff_gives_each_form() {
    let w = Worktree::new();
    let a_patch = "diff --git a/a.txt b/a.txt\n\
                   index 78981922613b2afb6025042ff6bd878ac1994e85..\
                   d49c2e721b44b101b9b65c1e2847063a0f0c53b9 100644\n\
                   --- a/a.txt\n+++ b/a.txt\n@@ -1 +1,2 @@\n a\n+more\n";
    assert_eq!(
        w.run(&["diff", "--job"]),
        ok(&format!(
            "{a_patch}diff --git a/b.txt b/b.txt\nnew file mode 100644\n\
             index 0000000000000000000000000000000000000000..\
             61780798228d17af2d34fce4cfbdf35556832472\n\
             --- /dev/null\n+++ b/b.txt\n@@ -0,0 +1 @@\n+b\n\
             diff --git a/dir/c.txt b/dir/c.txt\n\
             index f2ad6c76f0115a6ba5b00456a849810e7ec0af20..\
             fcfcb6951794d32a501226b5eff692d86508bb18 100644\n\
             --- a/dir/c.txt\n+++ b/dir/c.txt\n@@ -1 +1,2 @@\n c\n+more\n"
        ))
    );
    assert_eq!(
        w.run(&["diff", "--numstat", "--job"]),
        ok("1\t0\ta.txt\n1\t0\tb.txt\n1\t0\tdir/c.txt\n")
    );
    assert_eq!(
        w.run(&["diff", "--name-only", "--job"]),
        ok("a.txt\nb.txt\ndir/c.txt\n")
    );
    assert_eq!(
        w.run(&["diff", "--raw", "--job"]),
        ok(":100644 100644 78981922613b2afb6025042ff6bd878ac1994e85 \
            d49c2e721b44b101b9b65c1e2847063a0f0c53b9 M\ta.txt\n\
            :000000 100644 0000000000000000000000000000000000000000 \
            61780798228d17af2d34fce4cfbdf35556832472 A\tb.txt\n\
            :100644 100644 f2ad6c76f0115a6ba5b00456a849810e7ec0af20 \
            fcfcb6951794d32a501226b5eff692d86508bb18 M\tdir/c.txt\n")
    );
    assert_eq!(w.run(&["diff", "base", "head", "--", "a.txt"]), ok(a_patch));
}

#[test]
fn show_gives_the_commit_a_file_and_a_tree() {
    let w = Worktree::new();
    let (h1, h) = (&w.h1, &w.h);
    assert_eq!(
        w.run(&["show", "head"]),
        ok(&format!(
            "commit {h}\nparent {h1}\nauthor Ada Author <ada@example.invalid>\n\
             date 2026-01-04T10:30:00Z\nsubject job: edit c\npath M dir/c.txt\n\n    job: edit c\n"
        ))
    );
    assert_eq!(w.run(&["show", "head:a.txt"]), ok("a\nmore\n"));
    assert_eq!(
        w.run(&["show", "head:dir"]),
        ok("100644 fcfcb6951794d32a501226b5eff692d86508bb18\tdir/c.txt\n")
    );
}

#[test]
fn an_unknown_revision_exits_3() {
    let w = Worktree::new();
    let missing = "0123456789abcdef0123456789abcdef01234567";
    assert_eq!(
        w.run(&["show", missing]),
        refused(
            &format!("msw-vcs: unknown revision or path: {missing}\n"),
            3
        )
    );
}

#[test]
fn a_missing_or_invalid_job_input_exits_4() {
    let w = Worktree::new();
    w.vcs_json(None);
    assert_eq!(
        w.run(&["log"]),
        refused(
            "msw-vcs: missing job input .mintswarm/job/inputs/vcs.json\n",
            4
        )
    );
    w.vcs_json(Some("[]"));
    assert_eq!(
        w.run(&["log"]),
        refused(
            "msw-vcs: invalid job input .mintswarm/job/inputs/vcs.json\n",
            4
        )
    );
    w.vcs_json(Some("{\"base\": \"main\"}"));
    assert_eq!(
        w.run(&["log"]),
        refused(
            "msw-vcs: base in .mintswarm/job/inputs/vcs.json is not a full commit id\n",
            4
        )
    );
}

struct Discard;

impl RequestSink for Discard {
    fn record(&self, _request: &RequestRecord) -> Result<(), String> {
        Ok(())
    }
}

#[test]
fn the_client_answers_with_only_its_path() {
    let dir = tempfile::TempDir::new().expect("a temporary directory");
    let state = dir.path().join("state");
    let path = store_path(&state, &RepoKey::new("repo").expect("a repo key"));
    let probe = ProbeResult {
        id: "tool.git".to_owned(),
        source: String::new(),
        // 2026-11-26T00:00:00Z.
        observed_at: Some(Timestamp {
            seconds: 1_795_651_200,
            nanos: 0,
        }),
        result: Some(probe_result::Result::Unknown(probe_result::Unknown {})),
    };
    let store = GitStore::create(&path, &probe).expect("a new store");

    let date = "2026-01-02T00:00:00Z";
    let tree = |name: &str, data: &str| {
        let blob = git(
            &GitDir::Bare(&path),
            &["hash-object", "-w", "--stdin"],
            data,
            date,
        );
        git(
            &GitDir::Bare(&path),
            &["mktree"],
            &format!("100644 blob {blob}\t{name}\n"),
            date,
        )
    };
    let base_tree = tree("a.txt", "a\n");
    let base = git(
        &GitDir::Bare(&path),
        &["commit-tree", &base_tree, "-m", "base"],
        "",
        date,
    );
    let head_tree = tree("b.txt", "b\n");
    let head = git(
        &GitDir::Bare(&path),
        &["commit-tree", &head_tree, "-p", &base, "-m", "job: add b"],
        "",
        "2026-01-03T00:00:00Z",
    );

    let attempt = format!("e2e{}", process::id());
    let tools = ToolDir::create(
        &attempt,
        Path::new(CLIENT).parent().expect("the clients' directory"),
        Arc::new(store),
        RevId(base.clone()),
        RevId(head.clone()),
        TrackerJob {
            corpus_dir: dir.path().join("no-corpus"),
            embedder: Box::new(|_| Err("no model".to_owned())),
        },
        Arc::new(Discard),
    )
    .expect("a tool directory");
    let tool_dir = tools.path().to_owned();
    for private in [&state, &path] {
        assert!(!tool_dir.starts_with(private), "{}", tool_dir.display());
    }
    let mut names: Vec<String> = fs::read_dir(&tool_dir)
        .expect("a readable tool directory")
        .map(|entry| {
            entry
                .expect("an entry")
                .file_name()
                .into_string()
                .expect("a UTF-8 name")
        })
        .collect();
    names.sort();
    assert_eq!(names, ["msw-tracker", "msw-vcs", "s"]);

    let elsewhere = dir.path().join("elsewhere");
    fs::create_dir(&elsewhere).expect("a working directory");
    let output = Command::new("msw-vcs")
        .env_clear()
        .env("PATH", &tool_dir)
        .current_dir(&elsewhere)
        .arg("log")
        .output()
        .expect("msw-vcs runs from PATH");
    assert_eq!(String::from_utf8_lossy(&output.stderr), "");
    assert_eq!(output.status.code(), Some(0));
    let expected = format!(
        "commit {head}\nparent {base}\nauthor Ada Author <ada@example.invalid>\n\
         date 2026-01-03T00:00:00Z\nsubject job: add b\npath D a.txt\npath A b.txt\n"
    );
    assert_eq!(String::from_utf8_lossy(&output.stdout), expected);

    tools.close().expect("the tool directory is removed");
    assert!(!tool_dir.exists());
}
