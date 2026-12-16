//! `mintswarm-runner tool commit` in temporary git repositories: the built binary runs as a child
//! with a cleared environment (only `PATH`, a temporary `HOME`, no global or system git config,
//! fixture author and committer variables and, outside the hook cases, a temporary bee config),
//! since the tool's git commands inherit its environment. The formatters are stubs: `exit 3`, an
//! upper-casing rewrite of `*.fmt` files, a marker `touch` outside the repository, a creator of
//! new files, a wrecker that deletes and rewrites files and then fails, a linker that retargets
//! links, a blocker that puts a link where an untracked file was, a waller that puts a directory
//! there and fails, and a flattener that puts a file where a directory was. The hook cases install
//! a `pre-commit` hook that runs `tool commit --worktree . --hook` and run a real `git commit`, also from a
//! linked worktree. Each repository has a setup file for its branch `trunk` in its work tree,
//! which [`Fixture::new`] commits with the config; the tool reads it from git, at `HEAD` or at
//! `origin/<branch>` with `--work-branch`, never from the work tree. Failures are checked by exit code and the
//! tool's own wording, never by text git writes.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

/// The bot identity the bee config below gives.
const BOT_LOGIN: &str = "test-bee[bot]";
const BOT_EMAIL: &str = "42+test-bee[bot]@users.noreply.github.com";

/// The sections every config needs besides `pipeline.gates`.
const PIPELINE: &str = "components: {}\n\
                        pipeline:\n  \
                          plan:\n    approval:\n      mode: human\n      \
                            limits: { files: 10, lines: 500, new_files: 3 }\n  \
                          plan-review: { max_rounds: 3 }\n  \
                          design-review: { max_rounds: 3 }\n  \
                          decomposition-review: { max_rounds: 3 }\n  \
                          review: { max_rounds: 5 }\n  \
                          landing:\n    mode: human\n    footprint: { lines_factor: 1.5 }\n";

/// The setup file's path in the work tree.
const SETUP_FILE: &str = ".mintswarm/dogfood/project-setup.yaml";

/// A setup file for one repository on the branch `trunk`, with both locations at `.mintswarm`.
const SETUP: &str = "project: fixture
repositories:
  - { repo_key: acme--widgets, repo: acme/widgets, work_branch: trunk }
trackers:
  - { tracker_key: acme--widgets, repo: acme/widgets }
locations:
  definitions: { repo: acme/widgets, ref: trunk, path: .mintswarm }
  settings: { repo: acme/widgets, ref: trunk, path: .mintswarm }
memories: { backend: github-branch, repo: acme/widgets, branch: mintswarm-memories }
decision_tracker: acme--widgets
";

/// Upper-cases every `*.fmt` file of the work tree, keeping its mode.
const UPPER: &str = "find . -name '*.fmt' ! -path './.git/*' | while read -r f; do \
                     tr a-z A-Z < \"$f\" > \"$f.tmp\" && cat \"$f.tmp\" > \"$f\" && rm \"$f.tmp\"; \
                     done\n";

/// Creates two files and removes `stray.txt`.
const CREATE: &str = "echo created > created.txt\nmkdir -p newdir\necho created > newdir/created.txt\n\
                      rm -f stray.txt\n";

/// Deletes `c.fmt` and `u.txt`, rewrites `t.fmt` and fails.
const WRECK: &str = "rm -f c.fmt u.txt\necho wrecked > t.fmt\nexit 4\n";

/// Retargets the links `ul` and `tl`.
const LINK: &str = "ln -sfn elsewhere ul\nln -sfn elsewhere tl\n";

/// Puts a link where `ua.txt` was, rewrites `ub.txt` and deletes `c.fmt`.
const BLOCK: &str = "rm -f ua.txt\nln -s elsewhere ua.txt\necho wrecked > ub.txt\nrm -f c.fmt\n";

/// Puts a directory where `ud.txt` was, rewrites `ub.txt`, deletes `c.fmt` and fails.
const WALL: &str = "rm -f ud.txt\nmkdir ud.txt\necho wrecked > ub.txt\nrm -f c.fmt\nexit 6\n";

/// Puts a file where the directory `ud` was.
const FLAT: &str = "rm -rf ud\necho made > ud\n";

/// A temporary directory holding the repository `repo`, the formatter scripts, the bee config and
/// the marker's place.
struct Fixture {
    tmp: TempDir,
    repo: PathBuf,
}

impl Fixture {
    /// A repository whose first commit holds the stub config, `t.fmt` and `c.fmt`.
    fn new() -> Fixture {
        let fixture = Fixture::bare();
        fixture.write(".mintswarm/config.yaml", &fixture.config());
        fixture.write("t.fmt", "tracked\n");
        fixture.write("c.fmt", "clean\n");
        fixture.git(&["add", "."]);
        fixture.git(&["commit", "-q", "-m", "base"]);
        fixture
    }

    /// A repository without commits, with the setup file in its work tree, and the scripts and
    /// bee config beside it.
    fn bare() -> Fixture {
        let tmp = TempDir::new().expect("a temporary directory");
        let repo = tmp.path().join("repo");
        fs::create_dir_all(&repo).expect("the repository directory");
        fs::create_dir_all(tmp.path().join("home")).expect("the home directory");
        fs::write(tmp.path().join("upper.sh"), UPPER).expect("upper.sh");
        fs::write(tmp.path().join("create.sh"), CREATE).expect("create.sh");
        fs::write(tmp.path().join("wreck.sh"), WRECK).expect("wreck.sh");
        fs::write(tmp.path().join("link.sh"), LINK).expect("link.sh");
        fs::write(tmp.path().join("block.sh"), BLOCK).expect("block.sh");
        fs::write(tmp.path().join("wall.sh"), WALL).expect("wall.sh");
        fs::write(tmp.path().join("flat.sh"), FLAT).expect("flat.sh");
        fs::write(
            tmp.path().join("bee-app.json"),
            r#"{"app_id": 1, "slug": "test-bee", "client_id": "Iv1test",
                "keychain_service": "test-bee", "key_store": "file", "bot_user_id": 42}"#,
        )
        .expect("bee-app.json");
        let fixture = Fixture { tmp, repo };
        fixture.git(&["init", "-q", "-b", "trunk"]);
        fixture.write(SETUP_FILE, SETUP);
        fixture
    }

    fn dir(&self) -> &Path {
        self.tmp.path()
    }

    /// The stub config: `broken` on `fail/**`, `upper` on `**/*.fmt`, `marker` on `web/**` and
    /// `creator` on `new/**`, `wrecker` on `wreck/**`, `linker` on `link/**`,
    /// `blocker` on `block/**`, `waller` on `wall/**` and `flattener` on `flat/**`.
    fn config(&self) -> String {
        let dir = self.dir().display();
        format!(
            "{PIPELINE}  gates:\n    run:\n      - name: check\n        command: \"true\"\n    \
             format:\n      \
             - name: broken\n        command: \"exit 3\"\n        paths: [\"fail/**\"]\n        gate: check\n      \
             - name: upper\n        command: \"sh {dir}/upper.sh\"\n        paths: [\"**/*.fmt\"]\n        gate: check\n      \
             - name: marker\n        command: \"touch {dir}/marker\"\n        paths: [\"web/**\"]\n        gate: check\n      \
             - name: creator\n        command: \"sh {dir}/create.sh\"\n        paths: [\"new/**\"]\n        gate: check\n      \
             - name: wrecker\n        command: \"sh {dir}/wreck.sh\"\n        paths: [\"wreck/**\"]\n        gate: check\n      \
             - name: linker\n        command: \"sh {dir}/link.sh\"\n        paths: [\"link/**\"]\n        gate: check\n      \
             - name: blocker\n        command: \"sh {dir}/block.sh\"\n        paths: [\"block/**\"]\n        gate: check\n      \
             - name: waller\n        command: \"sh {dir}/wall.sh\"\n        paths: [\"wall/**\"]\n        gate: check\n      \
             - name: flattener\n        command: \"sh {dir}/flat.sh\"\n        paths: [\"flat/**\"]\n        gate: check\n"
        )
    }

    /// `command` with the cleared environment.
    fn clear(&self, command: &mut Command) {
        command
            .env_clear()
            .env("PATH", std::env::var_os("PATH").unwrap_or_default())
            .env("HOME", self.dir().join("home"))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_AUTHOR_NAME", "Fixture Author")
            .env("GIT_AUTHOR_EMAIL", "author@example.invalid")
            .env("GIT_COMMITTER_NAME", "Fixture Committer")
            .env("GIT_COMMITTER_EMAIL", "committer@example.invalid");
    }

    /// `git ARGS` in `dir`, unchecked.
    fn git_output(&self, dir: &Path, args: &[&str]) -> Output {
        let mut command = Command::new("git");
        self.clear(&mut command);
        command.current_dir(dir).args(args);
        command.output().expect("git runs")
    }

    /// `git ARGS` in `dir`, which must succeed; its stdout.
    fn git_in(&self, dir: &Path, args: &[&str]) -> String {
        let output = self.git_output(dir, args);
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).expect("git's stdout is UTF-8")
    }

    fn git(&self, args: &[&str]) -> String {
        self.git_in(&self.repo, args)
    }

    fn head(&self) -> String {
        self.git(&["rev-parse", "HEAD"])
    }

    fn write(&self, name: &str, text: &str) {
        write_in(&self.repo, name, text);
    }

    fn read(&self, name: &str) -> String {
        fs::read_to_string(self.repo.join(name)).expect("a readable file")
    }

    /// `tool commit --worktree . ARGS` in `dir`, with the bee config.
    fn tool_in(&self, dir: &Path, args: &[&str]) -> Output {
        self.tool_with(dir, args, &self.dir().join("bee-app.json"))
    }

    fn tool(&self, args: &[&str]) -> Output {
        self.tool_in(&self.repo, args)
    }

    /// `tool commit --worktree . ARGS` in `dir`, with `MSW_APP_CONFIG` set to `bee`.
    fn tool_with(&self, dir: &Path, args: &[&str], bee: &Path) -> Output {
        let mut command = Command::new(BIN);
        self.clear(&mut command);
        command
            .current_dir(dir)
            .env("MSW_APP_CONFIG", bee)
            .args(["tool", "commit", "--worktree", "."])
            .args(args);
        command.output().expect("the tool runs")
    }

    /// The `pre-commit` hook, running `tool commit --worktree . --hook`.
    fn install_hook(&self) {
        let hook = self.repo.join(".git/hooks/pre-commit");
        fs::create_dir_all(hook.parent().expect("a hooks directory")).expect("the hooks directory");
        fs::write(
            &hook,
            format!("#!/bin/sh\nexec \"{BIN}\" tool commit --worktree . --hook\n"),
        )
        .expect("the hook");
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).expect("an executable hook");
    }

    /// The bytes of `name` in `HEAD`.
    fn committed(&self, name: &str) -> String {
        self.git(&["show", &format!("HEAD:{name}")])
    }
}

fn write_in(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    fs::create_dir_all(path.parent().expect("a parent")).expect("the parent directory");
    fs::write(path, text).expect("a written file");
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

/// The exit code is `code`, and stderr is lossily printed on failure.
fn exits(output: &Output, code: i32) {
    assert_eq!(output.status.code(), Some(code), "{}", stderr(output));
}

/// The tool exited `code` with one of its own lines on stderr, starting with `ours`.
fn refused(output: &Output, code: i32, ours: &str) {
    exits(output, code);
    let text = stderr(output);
    let last = text.lines().last().unwrap_or_default();
    assert!(last.starts_with(&format!("commit: {ours}")), "{text}");
}

#[test]
fn formats_and_commits_the_staged_paths() {
    let f = Fixture::new();
    f.write("f.fmt", "hello\n");
    let output = f.tool(&["-m", "add f", "--", "f.fmt"]);
    exits(&output, 0);
    assert_eq!(f.committed("f.fmt"), "HELLO\n");
    assert_eq!(f.git(&["log", "-1", "--format=%s"]), "add f\n");
    assert_eq!(f.git(&["status", "--porcelain"]), "");
}

#[test]
fn refuses_partial_staging() {
    let f = Fixture::new();
    let head = f.head();
    f.write("p.fmt", "one\n");
    f.git(&["add", "p.fmt"]);
    f.write("p.fmt", "two\n");
    let output = f.tool(&["-m", "x"]);
    refused(&output, 1, "these staged paths also have unstaged changes");
    assert!(stderr(&output).contains("p.fmt"));
    assert_eq!(f.head(), head);
    assert_eq!(f.read("p.fmt"), "two\n");
}

/// A conflicted merge of `side` into `trunk` on `m.fmt`.
fn conflict(f: &Fixture) {
    f.write("m.fmt", "base\n");
    f.git(&["add", "m.fmt"]);
    f.git(&["commit", "-q", "-m", "m"]);
    f.git(&["checkout", "-q", "-b", "side"]);
    f.write("m.fmt", "side\n");
    f.git(&["commit", "-q", "-am", "side"]);
    f.git(&["checkout", "-q", "trunk"]);
    f.write("m.fmt", "trunk\n");
    f.git(&["commit", "-q", "-am", "trunk"]);
    let merge = f.git_output(&f.repo, &["merge", "-q", "side"]);
    assert!(!merge.status.success(), "the merge did not conflict");
}

#[test]
fn refuses_an_unmerged_path() {
    let f = Fixture::new();
    conflict(&f);
    let head = f.head();
    let output = f.tool(&["-m", "x"]);
    refused(&output, 1, "resolve and stage these unmerged paths first");
    assert!(stderr(&output).contains("m.fmt"));
    assert_eq!(f.head(), head);
}

#[test]
fn a_failing_formatter_is_named_and_nothing_is_committed() {
    let f = Fixture::new();
    let head = f.head();
    f.write("fail/x.txt", "x\n");
    let output = f.tool(&["-m", "x", "--", "fail/x.txt"]);
    refused(&output, 1, "formatter broken failed");
    assert_eq!(f.head(), head);
}

#[test]
fn runs_only_the_formatters_whose_globs_match_a_staged_path() {
    let f = Fixture::new();
    f.write("g.fmt", "g\n");
    f.write("web/a.txt", "a\n");
    let output = f.tool(&["-m", "x", "--", "g.fmt", "web/a.txt"]);
    exits(&output, 0);
    let text = stderr(&output);
    assert!(text.contains("commit: running upper: "), "{text}");
    assert!(text.contains("commit: running marker: "), "{text}");
    assert!(!text.contains("commit: running broken"), "{text}");
    assert!(!text.contains("commit: running creator"), "{text}");
    assert!(!f.dir().join("created.txt").exists());
}

#[test]
fn runs_the_configured_command() {
    let f = Fixture::new();
    f.write("web/a.txt", "a\n");
    exits(&f.tool(&["-m", "x", "--", "web/a.txt"]), 0);
    assert!(
        f.dir().join("marker").exists(),
        "the marker command did not run"
    );
}

#[test]
fn with_no_formatter_selected_nothing_runs_and_nothing_is_restored() {
    let f = Fixture::new();
    f.write("stray.txt", "stray\n");
    f.write("plain.txt", "plain\n");
    let head = f.head();
    let output = f.tool(&["-m", "x", "--", "plain.txt"]);
    exits(&output, 0);
    let text = stderr(&output);
    assert!(!text.contains("commit: running"), "{text}");
    assert!(!text.contains("commit: restored"), "{text}");
    assert_eq!(f.read("stray.txt"), "stray\n");
    assert!(!f.dir().join("marker").exists());
    assert_ne!(f.head(), head);
    assert_eq!(f.committed("plain.txt"), "plain\n");
}

#[test]
fn restores_unstaged_files_a_formatter_changed_and_reports_them() {
    let f = Fixture::new();
    f.write("t.fmt", "changed\n");
    f.write("u.fmt", "untracked\n");
    f.write("x/e.fmt", "exec\n");
    let exec = f.repo.join("x/e.fmt");
    fs::set_permissions(&exec, fs::Permissions::from_mode(0o755)).expect("an executable file");
    f.write("s.fmt", "staged\n");
    let output = f.tool(&["-m", "x", "--", "s.fmt"]);
    exits(&output, 0);
    assert_eq!(f.committed("s.fmt"), "STAGED\n");
    assert_eq!(f.read("t.fmt"), "changed\n");
    assert_eq!(f.read("u.fmt"), "untracked\n");
    assert_eq!(f.read("x/e.fmt"), "exec\n");
    assert_eq!(f.read("c.fmt"), "clean\n");
    let mode = fs::metadata(&exec).expect("e.fmt").permissions().mode();
    assert_eq!(mode & 0o777, 0o755);
    let text = stderr(&output);
    for name in ["c.fmt", "t.fmt", "u.fmt", "x/e.fmt"] {
        assert!(
            text.contains(&format!("commit: restored {name}: ")),
            "{text}"
        );
    }
    assert!(!text.contains("commit: restored s.fmt"), "{text}");
    assert_eq!(
        f.git(&["status", "--porcelain"]),
        " M t.fmt\n?? u.fmt\n?? x/\n"
    );
}

#[test]
fn removes_files_a_formatter_created_and_puts_back_those_it_deleted() {
    let f = Fixture::new();
    f.write("stray.txt", "stray\n");
    f.write("new/a.txt", "a\n");
    let output = f.tool(&["-m", "x", "--", "new/a.txt"]);
    exits(&output, 0);
    assert!(!f.repo.join("created.txt").exists());
    assert!(!f.repo.join("newdir/created.txt").exists());
    let text = stderr(&output);
    assert!(text.contains("commit: restored created.txt: "), "{text}");
    assert!(
        text.contains("commit: restored newdir/created.txt: "),
        "{text}"
    );
    assert!(text.contains("commit: restored stray.txt: "), "{text}");
    assert_eq!(f.read("stray.txt"), "stray\n");
    assert_eq!(f.git(&["status", "--porcelain"]), "?? stray.txt\n");
}

#[test]
fn a_failing_formatter_still_puts_files_back() {
    let f = Fixture::new();
    let head = f.head();
    f.write("t.fmt", "changed\n");
    f.write("u.txt", "untracked\n");
    f.write("wreck/a.txt", "a\n");
    let output = f.tool(&["-m", "x", "--", "wreck/a.txt"]);
    refused(&output, 1, "formatter wrecker failed");
    let text = stderr(&output);
    for name in ["c.fmt", "t.fmt", "u.txt"] {
        assert!(
            text.contains(&format!("commit: restored {name}: ")),
            "{text}"
        );
    }
    assert_eq!(f.read("c.fmt"), "clean\n");
    assert_eq!(f.read("t.fmt"), "changed\n");
    assert_eq!(f.read("u.txt"), "untracked\n");
    assert_eq!(f.git(&["status", "--porcelain", "--", "c.fmt"]), "");
    assert_eq!(f.head(), head);
}

#[test]
fn restores_links_by_their_target() {
    let f = Fixture::new();
    std::os::unix::fs::symlink("a", f.repo.join("tl")).expect("the tracked link");
    f.git(&["add", "tl"]);
    f.git(&["commit", "-q", "-m", "tl"]);
    fs::remove_file(f.repo.join("tl")).expect("the old link removed");
    std::os::unix::fs::symlink("b", f.repo.join("tl")).expect("the retargeted link");
    std::os::unix::fs::symlink("target", f.repo.join("ul")).expect("the untracked link");
    f.write("link/a.txt", "a\n");
    let output = f.tool(&["-m", "x", "--", "link/a.txt"]);
    exits(&output, 0);
    let target = |name: &str| fs::read_link(f.repo.join(name)).expect("a link");
    assert_eq!(target("ul"), PathBuf::from("target"));
    assert_eq!(target("tl"), PathBuf::from("b"));
    let text = stderr(&output);
    for name in ["tl", "ul"] {
        assert!(
            text.contains(&format!("commit: restored {name}: ")),
            "{text}"
        );
    }
    assert_eq!(f.committed("link/a.txt"), "a\n");
}

/// `text` after whitespace cleanup: trailing whitespace stripped from each line, and leading and
/// trailing blank lines dropped.
fn cleaned(text: &str) -> String {
    let lines: Vec<&str> = text.lines().map(str::trim_end).collect();
    let start = lines
        .iter()
        .position(|line| !line.is_empty())
        .unwrap_or(lines.len());
    let end = lines
        .iter()
        .rposition(|line| !line.is_empty())
        .map_or(start, |i| i + 1);
    lines[start..end].join("\n")
}

#[test]
fn concludes_a_conflicted_merge() {
    let f = Fixture::new();
    conflict(&f);
    f.write("m.fmt", "merged\n");
    f.git(&["add", "m.fmt"]);
    let msg = f.git(&["rev-parse", "--git-path", "MERGE_MSG"]);
    let msg = fs::read_to_string(f.repo.join(msg.trim())).expect("MERGE_MSG");
    exits(&f.tool(&[]), 0);
    assert_eq!(
        cleaned(&f.git(&["log", "-1", "--format=%B"])),
        cleaned(&msg)
    );
    assert_eq!(
        f.git(&["log", "-1", "--format=%P"])
            .split_whitespace()
            .count(),
        2
    );
    assert_eq!(f.committed("m.fmt"), "MERGED\n");
}

#[test]
fn reads_paths_literally() {
    let f = Fixture::new();
    f.write("[ab].txt", "literal\n");
    f.write("a.txt", "glob\n");
    exits(&f.tool(&["-m", "x", "--", "[ab].txt"]), 0);
    assert_eq!(f.committed("[ab].txt"), "literal\n");
    assert_eq!(f.git(&["status", "--porcelain"]), "?? a.txt\n");
}

#[test]
fn commits_before_the_first_commit() {
    let f = Fixture::bare();
    f.write("x.fmt", "lower\n");
    exits(&f.tool(&["-m", "first", "--", "x.fmt"]), 0);
    assert_eq!(f.committed("x.fmt"), "lower\n");
}

#[test]
fn the_config_given_overrides_the_one_at_head() {
    let f = Fixture::new();
    let config = f.dir().join("other.yaml");
    fs::write(
        &config,
        format!(
            "{PIPELINE}  gates:\n    run:\n      - name: check\n        command: \"true\"\n    \
             format:\n      - name: marker\n        command: \"touch {}/marker\"\n        \
             paths: [\"**/*.fmt\"]\n        gate: check\n",
            f.dir().display()
        ),
    )
    .expect("the other config");
    f.write("o.fmt", "lower\n");
    let config = config.to_string_lossy().into_owned();
    exits(&f.tool(&["--config", &config, "-m", "x", "--", "o.fmt"]), 0);
    assert_eq!(f.committed("o.fmt"), "lower\n");
    assert!(f.dir().join("marker").exists());
}

#[test]
fn a_head_without_a_config_runs_no_formatter() {
    let f = Fixture::bare();
    f.write("a.txt", "a\n");
    f.git(&["add", "a.txt"]);
    f.git(&["commit", "-q", "-m", "base"]);
    f.write("y.fmt", "lower\n");
    let output = f.tool(&["-m", "x", "--", "y.fmt"]);
    exits(&output, 0);
    assert_eq!(f.committed("y.fmt"), "lower\n");
    assert!(!stderr(&output).contains("commit: running"));
}

#[test]
fn an_invalid_config_at_head_exits_2_and_commits_nothing() {
    let f = Fixture::bare();
    f.write(".mintswarm/config.yaml", "pipeline: [\n");
    f.git(&["add", "."]);
    f.git(&["commit", "-q", "-m", "base"]);
    let head = f.head();
    f.write("y.fmt", "lower\n");
    refused(&f.tool(&["-m", "x", "--", "y.fmt"]), 2, "unusable config ");
    assert_eq!(f.head(), head);
}

#[test]
fn the_author_and_committer_are_the_bot_identity() {
    let f = Fixture::new();
    f.write("a.txt", "a\n");
    exits(&f.tool(&["-m", "x", "--", "a.txt"]), 0);
    assert_eq!(
        f.git(&["log", "-1", "--format=%an%n%ae%n%cn%n%ce"]),
        format!("{BOT_LOGIN}\n{BOT_EMAIL}\n{BOT_LOGIN}\n{BOT_EMAIL}\n")
    );
}

#[test]
fn a_missing_bee_config_exits_2_and_changes_nothing() {
    let f = Fixture::new();
    let head = f.head();
    f.write("n.fmt", "lower\n");
    let output = f.tool_with(
        &f.repo,
        &["-m", "x", "--", "n.fmt"],
        &f.dir().join("missing.json"),
    );
    refused(&output, 2, "cannot use the App config");
    assert_eq!(f.head(), head);
    assert_eq!(f.git(&["status", "--porcelain"]), "?? n.fmt\n");
    assert_eq!(f.read("n.fmt"), "lower\n");
}

#[test]
fn usage_errors_exit_2() {
    let f = Fixture::new();
    let cases: [&[&str]; 11] = [
        &["--frob"],
        &["-m"],
        &["--config"],
        &["--config", "a", "--config", "b", "-m", "x"],
        &["--work-branch"],
        &[
            "--work-branch",
            "trunk",
            "--work-branch",
            "trunk",
            "-m",
            "x",
        ],
        &["--work-branch", "a..b", "-m", "x"],
        &["--hook", "-m", "x"],
        &["--hook", "--", "a.txt"],
        &["-m", "x", "--", ""],
        &[],
    ];
    for args in cases {
        let output = f.tool(args);
        exits(&output, 2);
        let text = stderr(&output);
        assert_eq!(text.lines().count(), 1, "{args:?}: {text}");
        assert!(
            text.starts_with("commit: ") && text.contains("usage: "),
            "{args:?}: {text}"
        );
    }
    assert_eq!(f.git(&["rev-list", "--count", "HEAD"]), "1\n");
}

#[test]
fn the_hook_formats_the_commit() {
    let f = Fixture::new();
    f.install_hook();
    f.write("h.fmt", "hook\n");
    f.git(&["add", "h.fmt"]);
    f.git(&["commit", "-q", "-m", "hook"]);
    assert_eq!(f.committed("h.fmt"), "HOOK\n");
    assert_eq!(f.git(&["status", "--porcelain"]), "");
}

#[test]
fn the_hook_formats_a_commit_all() {
    let f = Fixture::new();
    f.install_hook();
    f.write("t.fmt", "edited\n");
    f.git(&["commit", "-q", "-a", "-m", "hook"]);
    assert_eq!(f.committed("t.fmt"), "EDITED\n");
    assert_eq!(f.git(&["status", "--porcelain"]), "");
}

#[test]
fn the_hook_refuses_partial_staging() {
    let f = Fixture::new();
    f.install_hook();
    let head = f.head();
    f.write("q.fmt", "one\n");
    f.git(&["add", "q.fmt"]);
    f.write("q.fmt", "two\n");
    let output = f.git_output(&f.repo, &["commit", "-q", "-m", "hook"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("commit: these staged paths also have unstaged changes"),
        "{}",
        stderr(&output)
    );
    assert_eq!(f.head(), head);
}

/// `git commit -- p.fmt` in `dir` is refused by the hook and changes neither the index nor the
/// work tree.
fn hook_refuses_paths(f: &Fixture, dir: &Path) {
    let head = f.git_in(dir, &["rev-parse", "HEAD"]);
    write_in(dir, "p.fmt", "paths\n");
    f.git_in(dir, &["add", "p.fmt"]);
    let output = f.git_output(dir, &["commit", "-q", "-m", "hook", "--", "p.fmt"]);
    assert!(!output.status.success());
    assert!(
        stderr(&output).contains("commit: cannot format a commit with paths"),
        "{}",
        stderr(&output)
    );
    assert_eq!(f.git_in(dir, &["rev-parse", "HEAD"]), head);
    assert_eq!(f.git_in(dir, &["status", "--porcelain"]), "A  p.fmt\n");
    assert_eq!(f.git_in(dir, &["show", ":p.fmt"]), "paths\n");
    assert_eq!(
        fs::read_to_string(dir.join("p.fmt")).expect("p.fmt"),
        "paths\n"
    );
}

#[test]
fn the_hook_refuses_a_commit_with_paths() {
    let f = Fixture::new();
    f.install_hook();
    hook_refuses_paths(&f, &f.repo);
}

/// A linked worktree of `f`'s repository, on a new branch.
fn linked(f: &Fixture) -> PathBuf {
    let linked = f.dir().join("linked");
    let path = linked.to_string_lossy().into_owned();
    f.git(&["worktree", "add", "-q", "-b", "linked", &path]);
    linked
}

#[test]
fn the_hook_formats_a_commit_in_a_linked_worktree() {
    let f = Fixture::new();
    f.install_hook();
    let dir = linked(&f);
    write_in(&dir, "l.fmt", "linked\n");
    f.git_in(&dir, &["add", "l.fmt"]);
    f.git_in(&dir, &["commit", "-q", "-m", "hook"]);
    assert_eq!(f.git_in(&dir, &["show", "HEAD:l.fmt"]), "LINKED\n");
    assert_eq!(f.git_in(&dir, &["status", "--porcelain"]), "");
    assert_eq!(f.git(&["status", "--porcelain"]), "");
}

#[test]
fn the_hook_refuses_a_commit_with_paths_in_a_linked_worktree() {
    let f = Fixture::new();
    f.install_hook();
    let dir = linked(&f);
    hook_refuses_paths(&f, &dir);
    assert_eq!(f.git(&["status", "--porcelain"]), "");
}

#[test]
fn puts_back_a_file_a_formatter_replaced_with_a_link() {
    let f = Fixture::new();
    f.write("ua.txt", "a\n");
    f.write("ub.txt", "b\n");
    f.write("block/a.txt", "a\n");
    let output = f.tool(&["-m", "x", "--", "block/a.txt"]);
    exits(&output, 0);
    let meta = fs::symlink_metadata(f.repo.join("ua.txt")).expect("ua.txt");
    assert!(meta.is_file(), "ua.txt is still a link");
    assert_eq!(f.read("ua.txt"), "a\n");
    assert_eq!(f.read("ub.txt"), "b\n");
    assert_eq!(f.read("c.fmt"), "clean\n");
    let text = stderr(&output);
    for name in ["c.fmt", "ua.txt", "ub.txt"] {
        assert!(
            text.contains(&format!("commit: restored {name}: ")),
            "{text}"
        );
    }
}

#[test]
fn a_path_that_cannot_be_put_back_does_not_stop_the_others() {
    let f = Fixture::new();
    let head = f.head();
    f.write("ud.txt", "d\n");
    f.write("ub.txt", "b\n");
    f.write("wall/a.txt", "a\n");
    let output = f.tool(&["-m", "x", "--", "wall/a.txt"]);
    refused(&output, 2, "cannot put back these paths");
    let text = stderr(&output);
    let lines: Vec<&str> = text.lines().collect();
    assert!(lines[lines.len() - 1].ends_with(": ud.txt"), "{text}");
    assert!(
        lines[lines.len() - 2].starts_with("commit: formatter waller failed"),
        "{text}"
    );
    assert_eq!(f.read("ub.txt"), "b\n");
    assert_eq!(f.read("c.fmt"), "clean\n");
    for name in ["c.fmt", "ub.txt"] {
        assert!(
            text.contains(&format!("commit: restored {name}: ")),
            "{text}"
        );
    }
    assert_eq!(f.head(), head);
}

#[test]
fn puts_back_a_file_whose_directory_a_formatter_replaced_with_a_file() {
    let f = Fixture::new();
    f.write("ud/u.txt", "mine\n");
    f.write("flat/a.txt", "a\n");
    let output = f.tool(&["-m", "x", "--", "flat/a.txt"]);
    exits(&output, 0);
    assert!(f.repo.join("ud").is_dir(), "ud is not a directory again");
    assert_eq!(f.read("ud/u.txt"), "mine\n");
    let text = stderr(&output);
    for name in ["ud", "ud/u.txt"] {
        assert!(
            text.contains(&format!("commit: restored {name}: ")),
            "{text}"
        );
    }
    assert_eq!(f.committed("flat/a.txt"), "a\n");
}

#[test]
fn a_head_without_a_setup_file_runs_no_formatter() {
    let f = Fixture::new();
    f.git(&["rm", "-q", SETUP_FILE]);
    f.git(&["commit", "-q", "-m", "no setup"]);
    f.write("z.fmt", "lower\n");
    let output = f.tool(&["-m", "x", "--", "z.fmt"]);
    exits(&output, 0);
    assert_eq!(f.committed("z.fmt"), "lower\n");
    assert!(!stderr(&output).contains("commit: running"));
}

#[test]
fn no_head_with_a_setup_file_and_a_config_staged_runs_no_formatter() {
    let f = Fixture::bare();
    f.write(".mintswarm/config.yaml", &f.config());
    f.write("x.fmt", "lower\n");
    let output = f.tool(&["-m", "first", "--", ".mintswarm/config.yaml", "x.fmt"]);
    exits(&output, 0);
    assert_eq!(f.committed("x.fmt"), "lower\n");
    assert!(!stderr(&output).contains("commit: running"));
}

#[test]
fn an_out_of_tree_settings_location_is_not_read() {
    let f = Fixture::new();
    f.write(
        SETUP_FILE,
        &SETUP.replace(
            "settings: { repo: acme/widgets, ref: trunk,",
            "settings: { repo: acme/widgets, ref: mintswarm-settings,",
        ),
    );
    f.git(&["add", SETUP_FILE]);
    f.git(&["commit", "-q", "-m", "settings elsewhere"]);
    f.write("y.fmt", "lower\n");
    exits(&f.tool(&["-m", "x", "--", "y.fmt"]), 0);
    assert_eq!(f.committed("y.fmt"), "LOWER\n");
}

/// A block under `pipeline` that the runner's config schema does not know.
const UNKNOWN_BLOCK: &str = "  no-such-block:\n    x: 1\n";

/// A `pipeline` holding only `upper` on `**/*.fmt` and the unknown block.
fn upper_only(f: &Fixture) -> String {
    format!(
        "pipeline:\n  gates:\n    format:\n      \
         - name: upper\n        command: \"sh {}/upper.sh\"\n        paths: [\"**/*.fmt\"]\n        \
         gate: check\n{UNKNOWN_BLOCK}",
        f.dir().display()
    )
}

/// The stub config with its second entry, `upper`, missing its `command`.
fn without_upper_command(f: &Fixture) -> String {
    let config = f.config();
    let command = format!("        command: \"sh {}/upper.sh\"\n", f.dir().display());
    assert!(config.contains(&command));
    config.replace(&command, "")
}

/// Commits `text` as `.mintswarm/config.yaml`.
fn commit_config(f: &Fixture, text: &str) {
    f.write(".mintswarm/config.yaml", text);
    f.git(&["add", ".mintswarm/config.yaml"]);
    f.git(&["commit", "-q", "-m", "config"]);
}

/// `text` written beside the repository as `name`, its path as an argument.
fn given(f: &Fixture, name: &str, text: &str) -> String {
    let path = f.dir().join(name);
    fs::write(&path, text).expect("the config given");
    path.to_string_lossy().into_owned()
}

#[test]
fn an_unknown_key_at_head_outside_the_formatters_still_formats() {
    let f = Fixture::new();
    commit_config(&f, &format!("{}{UNKNOWN_BLOCK}", f.config()));
    f.write("u.fmt", "lower\n");
    let output = f.tool(&["-m", "x", "--", "u.fmt"]);
    exits(&output, 0);
    assert_eq!(f.committed("u.fmt"), "LOWER\n");
    assert!(stderr(&output).contains("commit: running upper"));
}

#[test]
fn an_unknown_key_in_the_config_given_still_formats() {
    let f = Fixture::new();
    let config = given(&f, "other.yaml", &format!("{}{UNKNOWN_BLOCK}", f.config()));
    f.write("u.fmt", "lower\n");
    let output = f.tool(&["--config", &config, "-m", "x", "--", "u.fmt"]);
    exits(&output, 0);
    assert_eq!(f.committed("u.fmt"), "LOWER\n");
    assert!(stderr(&output).contains("commit: running upper"));
}

#[test]
fn the_repository_document_under_definitions_is_read() {
    let f = Fixture::new();
    f.git(&["rm", "-q", ".mintswarm/config.yaml"]);
    f.write(".mintswarm/definitions.yaml", "{}\n");
    f.write(
        ".mintswarm/repositories/acme--widgets.yaml",
        &upper_only(&f),
    );
    f.git(&["add", ".mintswarm"]);
    f.git(&["commit", "-q", "-m", "documents"]);
    f.write("u.fmt", "lower\n");
    let output = f.tool(&["-m", "x", "--", "u.fmt"]);
    exits(&output, 0);
    assert_eq!(f.committed("u.fmt"), "LOWER\n");
    assert!(stderr(&output).contains("commit: running upper"));
}

#[test]
fn definitions_without_the_repository_document_exits_2() {
    let f = Fixture::new();
    f.git(&["rm", "-q", ".mintswarm/config.yaml"]);
    f.write(".mintswarm/definitions.yaml", "{}\n");
    f.git(&["add", ".mintswarm/definitions.yaml"]);
    f.git(&["commit", "-q", "-m", "definitions alone"]);
    let head = f.head();
    f.write("u.fmt", "lower\n");
    refused(
        &f.tool(&["-m", "x", "--", "u.fmt"]),
        2,
        "unusable config at HEAD",
    );
    assert_eq!(f.head(), head);
}

#[test]
fn a_malformed_entry_at_head_exits_2_naming_it() {
    let f = Fixture::new();
    commit_config(&f, &without_upper_command(&f));
    let head = f.head();
    f.write("u.fmt", "lower\n");
    let output = f.tool(&["-m", "x", "--", "u.fmt"]);
    refused(&output, 2, "unusable config at HEAD");
    assert!(stderr(&output).contains("pipeline.gates.format[1]"));
    assert_eq!(f.head(), head);
}

#[test]
fn a_malformed_entry_in_the_config_given_exits_2_naming_it() {
    let f = Fixture::new();
    let config = given(&f, "other.yaml", &without_upper_command(&f));
    let head = f.head();
    f.write("u.fmt", "lower\n");
    let output = f.tool(&["--config", &config, "-m", "x", "--", "u.fmt"]);
    refused(&output, 2, "unusable config");
    assert!(stderr(&output).contains("pipeline.gates.format[1]"));
    assert_eq!(f.head(), head);
}

#[test]
fn a_pipeline_that_is_not_a_mapping_exits_2() {
    let f = Fixture::new();
    commit_config(&f, "pipeline: [a]\n");
    let head = f.head();
    f.write("u.fmt", "lower\n");
    refused(
        &f.tool(&["-m", "x", "--", "u.fmt"]),
        2,
        "unusable config at HEAD",
    );
    assert_eq!(f.head(), head);
}

#[test]
fn a_config_given_that_does_not_parse_exits_2() {
    let f = Fixture::new();
    let config = given(&f, "other.yaml", "pipeline: [\n");
    let head = f.head();
    f.write("u.fmt", "lower\n");
    refused(
        &f.tool(&["--config", &config, "-m", "x", "--", "u.fmt"]),
        2,
        "unusable config",
    );
    assert_eq!(f.head(), head);
}

/// [`SETUP`] with a key on its repository entry that this reader refuses, as a job that adds a
/// setup key leaves it.
fn refused_setup() -> String {
    let refused = SETUP.replace(
        "work_branch: trunk }",
        "work_branch: trunk, no_such_key: 1 }",
    );
    assert_ne!(refused, SETUP);
    refused
}

#[test]
fn a_setup_file_in_the_work_tree_that_this_reader_refuses_is_not_read() {
    let f = Fixture::new();
    f.write(SETUP_FILE, &refused_setup());
    f.write("w.fmt", "lower\n");
    let output = f.tool(&["-m", "x", "--", "w.fmt"]);
    exits(&output, 0);
    assert_eq!(f.committed("w.fmt"), "LOWER\n");
}

#[test]
fn with_the_work_branch_the_setup_file_is_read_there_not_at_head() {
    let f = Fixture::new();
    f.git(&["update-ref", "refs/remotes/origin/trunk", "HEAD"]);
    f.write(SETUP_FILE, &refused_setup());
    f.git(&["add", SETUP_FILE]);
    f.git(&["commit", "-q", "-m", "a setup key"]);
    f.write("w.fmt", "lower\n");
    let head = f.head();
    refused(
        &f.tool(&["-m", "x", "--", "w.fmt"]),
        2,
        "unusable config at HEAD",
    );
    assert_eq!(f.head(), head);
    exits(
        &f.tool(&["--work-branch", "trunk", "-m", "x", "--", "w.fmt"]),
        0,
    );
    assert_eq!(f.committed("w.fmt"), "LOWER\n");
}

#[test]
fn the_hook_reads_the_setup_file_at_the_work_branch() {
    let f = Fixture::new();
    f.git(&["update-ref", "refs/remotes/origin/trunk", "HEAD"]);
    f.write(SETUP_FILE, &refused_setup());
    f.git(&["add", SETUP_FILE]);
    f.git(&["commit", "-q", "-m", "a setup key"]);
    let hook = f.repo.join(".git/hooks/pre-commit");
    fs::create_dir_all(hook.parent().expect("a hooks directory")).expect("the hooks directory");
    fs::write(
        &hook,
        format!("#!/bin/sh\nexec \"{BIN}\" tool commit --worktree . --work-branch trunk --hook\n"),
    )
    .expect("the hook");
    fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).expect("an executable hook");
    f.write("h.fmt", "lower\n");
    f.git(&["add", "h.fmt"]);
    f.git(&["commit", "-q", "-m", "hooked"]);
    assert_eq!(f.committed("h.fmt"), "LOWER\n");
}

#[test]
fn a_work_branch_without_its_remote_ref_exits_2_and_commits_nothing() {
    let f = Fixture::new();
    let head = f.head();
    f.write("w.fmt", "lower\n");
    refused(
        &f.tool(&["--work-branch", "trunk", "-m", "x", "--", "w.fmt"]),
        2,
        "unusable config at HEAD",
    );
    assert_eq!(f.head(), head);
}

#[test]
fn a_work_branch_without_a_setup_file_runs_no_formatter() {
    let f = Fixture::new();
    f.git(&["rm", "-q", "--cached", SETUP_FILE]);
    f.git(&["commit", "-q", "-m", "no setup"]);
    f.git(&["update-ref", "refs/remotes/origin/trunk", "HEAD"]);
    f.git(&["reset", "-q", "--hard", "HEAD~1"]);
    f.write("z.fmt", "lower\n");
    let output = f.tool(&["--work-branch", "trunk", "-m", "x", "--", "z.fmt"]);
    exits(&output, 0);
    assert_eq!(f.committed("z.fmt"), "lower\n");
    assert!(!stderr(&output).contains("commit: running"));
}
