//! `migrate check` through real git: throwaway repositories whose `master` holds the base tree,
//! with a branch checked out on top.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-server");

const DIR: &str = "mintswarm/migrations";

fn up(version: &str, name: &str) -> String {
    format!("{DIR}/{version}_{name}.up.sql")
}

fn down(version: &str, name: &str) -> String {
    format!("{DIR}/{version}_{name}.down.sql")
}

fn git(dir: &Path, args: &[&str]) -> String {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(["-c", "commit.gpgsign=false"])
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("git runs");
    assert!(output.status.success(), "git {args:?}: {output:?}");
    String::from_utf8(output.stdout)
        .expect("git prints UTF-8")
        .trim()
        .to_owned()
}

/// A repository whose tree is under `db/migrations`, with `master` holding `t1` at
/// 20260101000000 and `t3` at 20260103000000, each with a down, and the branch `work` checked
/// out from it.
struct Repository {
    dir: tempfile::TempDir,
}

impl Repository {
    fn new() -> Self {
        let dir = tempfile::Builder::new()
            .prefix("mintswarm-migrate-check-")
            .tempdir_in(env!("CARGO_TARGET_TMPDIR"))
            .expect("a temporary directory");
        let repository = Self { dir };
        git(repository.root(), &["init", "-q", "-b", "master"]);
        repository.write(&up("20260101000000", "t1"), "CREATE TABLE t1 (id int);\n");
        repository.write(&down("20260101000000", "t1"), "DROP TABLE t1;\n");
        repository.write(&up("20260103000000", "t3"), "CREATE TABLE t3 (id int);\n");
        repository.write(&down("20260103000000", "t3"), "DROP TABLE t3;\n");
        repository.commit("base");
        git(repository.root(), &["checkout", "-q", "-b", "work"]);
        repository
    }

    fn root(&self) -> &Path {
        self.dir.path()
    }

    fn tree(&self) -> PathBuf {
        self.root().join("db").join("migrations")
    }

    fn write(&self, file: &str, text: &str) {
        let path = self.tree().join(file);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("the folder");
        std::fs::write(path, text).expect("the file");
    }

    fn remove(&self, file: &str) {
        std::fs::remove_file(self.tree().join(file)).expect("the file is removed");
    }

    fn commit(&self, message: &str) {
        git(self.root(), &["add", "db"]);
        git(self.root(), &["commit", "-q", "-m", message]);
    }

    /// Runs `migrate check --base <base>` from the repository root with a relative tree.
    fn check(&self, base: &str) -> Output {
        run(self.root(), &["--base", base, "--tree", "db/migrations"])
    }
}

fn run(cwd: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .args(["migrate", "check"])
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .output()
        .expect("the server runs")
}

fn stdout(output: &Output) -> String {
    String::from_utf8_lossy(&output.stdout).into_owned()
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).into_owned()
}

#[test]
fn a_valid_branch_exits_zero_and_prints_its_new_files_in_version_order() {
    let repository = Repository::new();
    repository.write(&up("20260104000000", "t4"), "CREATE TABLE t4 (id int);\n");
    repository.write(&down("20260104000000", "t4"), "DROP TABLE t4;\n");
    repository.write(&up("20260102000000", "t2"), "CREATE TABLE t2 (id int);\n");
    repository.write(&down("20260102000000", "t2"), "DROP TABLE t2;\n");
    repository.commit("new");
    let output = repository.check("master");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(
        stdout(&output),
        format!(
            "{}\n{}\n",
            up("20260102000000", "t2"),
            up("20260104000000", "t4")
        )
    );
    assert!(
        stderr(&output).contains("2 new migration(s) against merge base"),
        "{}",
        stderr(&output)
    );
}

/// A change made to a repository's tree on disk.
type Edit = fn(&Repository);

#[test]
fn an_edited_deleted_or_renamed_base_file_exits_one_naming_it() {
    let edits: [(&str, Edit); 4] = [
        ("edited up", |repository| {
            repository.write(
                &up("20260101000000", "t1"),
                "CREATE TABLE t1 (id bigint);\n",
            );
        }),
        ("edited down", |repository| {
            repository.write(&down("20260103000000", "t3"), "DROP TABLE IF EXISTS t3;\n");
        }),
        ("deleted", |repository| {
            repository.remove(&down("20260103000000", "t3"));
        }),
        ("renamed", |repository| {
            repository.remove(&down("20260101000000", "t1"));
            repository.write(&down("20260101000000", "gone"), "DROP TABLE t1;\n");
        }),
    ];
    let named = [
        up("20260101000000", "t1"),
        down("20260103000000", "t3"),
        down("20260103000000", "t3"),
        down("20260101000000", "t1"),
    ];
    for ((case, edit), file) in edits.into_iter().zip(named) {
        let repository = Repository::new();
        edit(&repository);
        let output = repository.check("master");
        assert_eq!(output.status.code(), Some(1), "{case}: {}", stderr(&output));
        assert!(
            stderr(&output).contains(&format!(
                "error: {file}: the file is present at the merge base"
            )),
            "{case}: {}",
            stderr(&output)
        );
        assert_eq!(stdout(&output), "", "{case}");
    }
}

#[test]
fn changes_on_the_base_branch_after_the_branch_point_are_not_reported() {
    let repository = Repository::new();
    repository.write(&up("20260102000000", "t2"), "CREATE TABLE t2 (id int);\n");
    repository.write(&down("20260102000000", "t2"), "DROP TABLE t2;\n");
    repository.commit("branch");
    git(repository.root(), &["checkout", "-q", "master"]);
    repository.write(&up("20260105000000", "t5"), "CREATE TABLE t5 (id int);\n");
    repository.write(
        &up("20260101000000", "t1"),
        "CREATE TABLE t1 (id bigint);\n",
    );
    repository.commit("master moves on");
    git(repository.root(), &["checkout", "-q", "work"]);
    let output = repository.check("master");
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), format!("{}\n", up("20260102000000", "t2")));
    let errors = stderr(&output);
    assert!(!errors.contains("t5"), "{errors}");
    assert!(!errors.contains("t1"), "{errors}");
}

#[test]
fn a_new_file_with_a_bad_version_exits_one() {
    let repository = Repository::new();
    repository.write(&format!("{DIR}/202601020000_t2.up.sql"), "SELECT 1;\n");
    let output = repository.check("master");
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains("202601020000_t2.up.sql: the version is not 14 digits"),
        "{}",
        stderr(&output)
    );
}

#[test]
fn a_grant_in_a_new_down_exits_one_naming_the_file_and_the_statement() {
    let repository = Repository::new();
    repository.write(&up("20260102000000", "t2"), "CREATE TABLE t2 (id int);\n");
    repository.write(
        &down("20260102000000", "t2"),
        "GRANT SELECT ON t1 TO reader;\nDROP TABLE t2;\n",
    );
    let output = repository.check("master");
    assert_eq!(output.status.code(), Some(1), "{}", stderr(&output));
    assert!(
        stderr(&output).contains(&format!(
            "error: {}:1: GRANT SELECT ON t1 TO reader:",
            down("20260102000000", "t2")
        )),
        "{}",
        stderr(&output)
    );
}

#[test]
fn an_unknown_rev_or_a_base_with_no_common_history_exits_two() {
    let repository = Repository::new();
    let unknown = repository.check("no-such-branch");
    assert_eq!(unknown.status.code(), Some(2), "{}", stderr(&unknown));
    assert!(
        stderr(&unknown).contains("names no commit"),
        "{}",
        stderr(&unknown)
    );

    git(
        repository.root(),
        &["checkout", "-q", "--orphan", "unrelated"],
    );
    git(repository.root(), &["rm", "-q", "-r", "--cached", "db"]);
    git(
        repository.root(),
        &["commit", "-q", "--allow-empty", "-m", "unrelated"],
    );
    git(repository.root(), &["checkout", "-q", "-f", "work"]);
    let unrelated = repository.check("unrelated");
    assert_eq!(unrelated.status.code(), Some(2), "{}", stderr(&unrelated));
    assert!(
        stderr(&unrelated).contains("shallow clone"),
        "{}",
        stderr(&unrelated)
    );
}

#[test]
fn a_rev_starting_with_a_dash_is_refused_before_git_reads_it() {
    let repository = Repository::new();
    for rev in ["--output=/tmp/x", "-h", "--all"] {
        let output = run(
            repository.root(),
            &[&format!("--base={rev}"), "--tree", "db/migrations"],
        );
        assert_eq!(output.status.code(), Some(2), "{rev}: {}", stderr(&output));
        assert!(
            stderr(&output).contains("a revision cannot start with `-`"),
            "{rev}: {}",
            stderr(&output)
        );
        assert_eq!(stdout(&output), "", "{rev}");
    }
}

#[test]
fn a_run_from_another_directory_gives_the_same_output() {
    let repository = Repository::new();
    repository.write(&up("20260102000000", "t2"), "CREATE TABLE t2 (id int);\n");
    let from_root = repository.check("master");
    let elsewhere = tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).expect("a directory");
    let tree = repository.tree();
    let tree = tree.to_str().expect("a UTF-8 path");
    let from_elsewhere = run(elsewhere.path(), &["--base", "master", "--tree", tree]);
    assert_eq!(from_root.status.code(), Some(0), "{}", stderr(&from_root));
    assert_eq!(from_elsewhere.status.code(), from_root.status.code());
    assert_eq!(stdout(&from_elsewhere), stdout(&from_root));
    assert_eq!(stderr(&from_elsewhere), stderr(&from_root));
    assert!(
        stderr(&from_root).contains("warning: "),
        "{}",
        stderr(&from_root)
    );
}

#[test]
fn migrate_help_lists_check() {
    let output = Command::new(BIN)
        .args(["migrate", "--help"])
        .output()
        .expect("the server runs");
    assert!(output.status.success());
    assert!(
        stdout(&output)
            .lines()
            .any(|line| line.trim_start().starts_with("check ")),
        "{}",
        stdout(&output)
    );
}
