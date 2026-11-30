//! The composites' step record over stub steps and a stub HEAD, each in a temporary directory: a
//! rerun resumes after the last completed step while HEAD is unchanged, starts again from the
//! first step when HEAD moved, keeps a step's own HEAD move as the reference, never reads a record
//! under another key, and refuses a record it cannot use with exit 2 before any step runs. One
//! test runs the driver in a real git checkout from a subdirectory. Failures are checked by exit
//! code only, never by wording.

use std::cell::RefCell;
use std::fs;
use std::num::NonZeroU32;
use std::path::Path;
use std::process::Command;
use std::rc::Rc;

use mintswarm_domain::ids::RevId;
use mintswarm_rules::exit::{self, Outcome, Unusable, Verdict};
use mintswarm_runner::tool::step_record::{self, HeadReader, Step, StepKey};
use tempfile::TempDir;

/// The step names of every stub composite.
const NAMES: [&str; 5] = ["commit", "gates", "push", "publish", "state"];

/// What the stub steps share: the stub HEAD, the steps that ran, and how each step behaves.
#[derive(Default)]
struct World {
    head: Option<String>,
    ran: Vec<&'static str>,
    /// The step that fails, and how.
    fail: Option<(&'static str, Outcome)>,
    /// The step that moves HEAD, and where to.
    moves: Option<(&'static str, String)>,
}

type Shared = Rc<RefCell<World>>;

/// The stub HEAD, read from the shared world.
struct StubHead(Shared);

impl HeadReader for StubHead {
    fn head(&mut self) -> Result<RevId, Unusable> {
        self.0
            .borrow()
            .head
            .clone()
            .map(RevId)
            .ok_or_else(|| Unusable::new("no HEAD"))
    }
}

fn rev(c: char) -> String {
    c.to_string().repeat(40)
}

fn address(round: u32) -> StepKey {
    StepKey::Address(NonZeroU32::new(round).expect("a round from 1"))
}

/// The stub steps over `NAMES`: each logs its name, then moves HEAD or fails as the world says.
fn steps<'a>() -> Vec<Step<'a, Shared>> {
    NAMES
        .iter()
        .map(|&name| {
            Step::new(name, move |world: &mut Shared| {
                let mut world = world.borrow_mut();
                world.ran.push(name);
                if let Some((moving, to)) = world.moves.clone()
                    && moving == name
                {
                    world.head = Some(to);
                }
                match &world.fail {
                    Some((failing, outcome)) if *failing == name => outcome.clone(),
                    _ => Ok(Verdict::Clean),
                }
            })
        })
        .collect()
}

/// A temporary record directory and the shared world, with HEAD at `a…`.
struct Fixture {
    dir: TempDir,
    world: Shared,
}

impl Fixture {
    fn new() -> Self {
        let world = World {
            head: Some(rev('a')),
            ..World::default()
        };
        Fixture {
            dir: TempDir::new().expect("a temporary directory"),
            world: Rc::new(RefCell::new(world)),
        }
    }

    fn records(&self) -> &Path {
        self.dir.path()
    }

    /// Runs the stub composite under `key`; its exit code and the steps that ran.
    fn run(&self, key: StepKey) -> (u8, Vec<&'static str>) {
        self.world.borrow_mut().ran.clear();
        let mut ctx = Rc::clone(&self.world);
        let mut head = StubHead(Rc::clone(&self.world));
        let mut stderr = Vec::new();
        let outcome = step_record::run(
            self.records(),
            key,
            &mut steps(),
            &mut head,
            &mut ctx,
            &mut stderr,
        );
        let ran = self.world.borrow().ran.clone();
        (exit::code(&outcome), ran)
    }

    fn fail_at(&self, name: &'static str) {
        self.world.borrow_mut().fail = Some((name, Ok(Verdict::Hit)));
    }

    fn heal(&self) {
        self.world.borrow_mut().fail = None;
    }

    fn set_head(&self, c: char) {
        self.world.borrow_mut().head = Some(rev(c));
    }

    fn has_record(&self, key: StepKey) -> bool {
        key.record_path(self.records()).exists()
    }

    /// The names of the files in the record directory.
    fn files(&self) -> Vec<String> {
        let Ok(entries) = fs::read_dir(self.records()) else {
            return Vec::new();
        };
        let mut names: Vec<String> = entries
            .map(|entry| {
                entry
                    .expect("an entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        names.sort();
        names
    }
}

#[test]
fn a_rerun_with_head_unchanged_resumes_at_the_failed_step() {
    let fixture = Fixture::new();
    fixture.fail_at("push");
    assert_eq!(
        fixture.run(StepKey::Ship),
        (1, vec!["commit", "gates", "push"])
    );
    assert!(fixture.has_record(StepKey::Ship));
    fixture.heal();
    assert_eq!(
        fixture.run(StepKey::Ship),
        (0, vec!["push", "publish", "state"])
    );
}

#[test]
fn an_unusable_step_stops_the_run_with_exit_2_and_is_resumed() {
    let fixture = Fixture::new();
    fixture.world.borrow_mut().fail = Some(("gates", Err(Unusable::new("broken"))));
    assert_eq!(fixture.run(StepKey::Ship), (2, vec!["commit", "gates"]));
    fixture.heal();
    assert_eq!(
        fixture.run(StepKey::Ship),
        (0, vec!["gates", "push", "publish", "state"])
    );
}

#[test]
fn a_rerun_after_head_moved_runs_every_step() {
    let fixture = Fixture::new();
    fixture.fail_at("publish");
    assert_eq!(fixture.run(StepKey::Ship).0, 1);
    fixture.heal();
    fixture.set_head('c');
    assert_eq!(fixture.run(StepKey::Ship), (0, NAMES.to_vec()));
}

#[test]
fn a_dropped_record_is_not_revived_when_head_comes_back() {
    let fixture = Fixture::new();
    fixture.fail_at("publish");
    assert_eq!(fixture.run(StepKey::Ship).0, 1);
    fixture.set_head('c');
    fixture.fail_at("commit");
    assert_eq!(fixture.run(StepKey::Ship), (1, vec!["commit"]));
    fixture.heal();
    fixture.set_head('a');
    assert_eq!(fixture.run(StepKey::Ship), (0, NAMES.to_vec()));
}

#[test]
fn a_step_that_moves_head_makes_its_head_the_reference() {
    let fixture = Fixture::new();
    fixture.world.borrow_mut().moves = Some(("gates", rev('b')));
    fixture.fail_at("publish");
    assert_eq!(
        fixture.run(StepKey::Ship),
        (1, vec!["commit", "gates", "push", "publish"])
    );
    fixture.heal();
    fixture.world.borrow_mut().moves = None;
    assert_eq!(fixture.run(StepKey::Ship), (0, vec!["publish", "state"]));
}

#[test]
fn a_completed_run_leaves_no_record_and_the_next_key_runs_every_step() {
    let fixture = Fixture::new();
    assert_eq!(fixture.run(StepKey::Ship), (0, NAMES.to_vec()));
    assert_eq!(fixture.files(), Vec::<String>::new());
    assert_eq!(fixture.run(address(1)), (0, NAMES.to_vec()));
    assert_eq!(fixture.files(), Vec::<String>::new());
    assert_eq!(fixture.run(address(2)), (0, NAMES.to_vec()));
    assert_eq!(fixture.files(), Vec::<String>::new());
}

#[test]
fn a_record_under_another_key_is_never_consulted() {
    let fixture = Fixture::new();
    fixture.fail_at("push");
    assert_eq!(fixture.run(StepKey::Ship).0, 1);
    fixture.heal();
    assert_eq!(fixture.run(address(1)), (0, NAMES.to_vec()));
    assert!(
        fixture.has_record(StepKey::Ship),
        "ship's record is untouched"
    );

    fixture.fail_at("push");
    assert_eq!(fixture.run(address(1)).0, 1);
    fixture.heal();
    assert_eq!(fixture.run(address(2)), (0, NAMES.to_vec()));
}

/// Runs the stub composite on a record holding `text`; it must exit 2 and run no step.
fn refused(text: &str) {
    let fixture = Fixture::new();
    fs::write(StepKey::Ship.record_path(fixture.records()), text).expect("a record");
    assert_eq!(fixture.run(StepKey::Ship), (2, vec![]), "{text}");
}

#[test]
fn an_unreadable_record_runs_no_step() {
    let a = rev('a');
    refused("not json");
    refused("");
    refused(r#"{"key": "ship"}"#);
    refused(&format!(
        r#"{{"key": "address-1", "steps": [{{"name": "commit", "head_before": "{a}", "head_after": "{a}"}}]}}"#
    ));
    refused(&format!(
        r#"{{"key": "ship", "steps": [{{"name": "gates", "head_before": "{a}", "head_after": "{a}"}}]}}"#
    ));
    let six: Vec<String> = NAMES
        .iter()
        .chain(["extra"].iter())
        .map(|name| format!(r#"{{"name": "{name}", "head_before": "{a}", "head_after": "{a}"}}"#))
        .collect();
    refused(&format!(
        r#"{{"key": "ship", "steps": [{}]}}"#,
        six.join(",")
    ));
}

#[test]
fn a_record_that_is_a_directory_runs_no_step() {
    let fixture = Fixture::new();
    fs::create_dir(StepKey::Ship.record_path(fixture.records())).expect("a directory");
    assert_eq!(fixture.run(StepKey::Ship), (2, vec![]));
}

#[test]
fn no_head_runs_no_step() {
    let fixture = Fixture::new();
    fixture.world.borrow_mut().head = None;
    assert_eq!(fixture.run(StepKey::Ship), (2, vec![]));
}

/// Runs git in `dir` with a fixed identity and no user config.
fn git(dir: &Path, args: &[&str]) {
    let output = Command::new("git")
        .args(args)
        .current_dir(dir)
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Fixture")
        .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
        .env("GIT_AUTHOR_DATE", "2026-01-01T00:00:00Z")
        .env("GIT_COMMITTER_NAME", "Fixture")
        .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
        .env("GIT_COMMITTER_DATE", "2026-01-01T00:00:00Z")
        .output()
        .expect("git runs");
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn a_run_in_a_checkout_keeps_its_record_under_the_top() {
    let repo = TempDir::new().expect("a temporary repository");
    let top = repo.path();
    git(top, &["-c", "init.defaultBranch=master", "init", "-q"]);
    git(top, &["commit", "-q", "--allow-empty", "-m", "base"]);
    let sub = top.join("crates/runner");
    fs::create_dir_all(&sub).expect("a subdirectory");
    let record = StepKey::Ship.record_path(&top.join(step_record::STEPS_DIR));

    let world = Rc::new(RefCell::new(World::default()));
    let run = |world: &Shared| {
        world.borrow_mut().ran.clear();
        let mut ctx = Rc::clone(world);
        let outcome = step_record::run_in_checkout(
            &sub,
            StepKey::Ship,
            &mut steps(),
            &mut ctx,
            &mut Vec::new(),
        );
        (exit::code(&outcome), world.borrow().ran.clone())
    };

    world.borrow_mut().fail = Some(("push", Ok(Verdict::Hit)));
    assert_eq!(run(&world), (1, vec!["commit", "gates", "push"]));
    assert!(record.is_file(), "the record is under the top");
    world.borrow_mut().fail = None;
    assert_eq!(run(&world), (0, vec!["push", "publish", "state"]));
    assert!(!record.exists(), "a completed run removes the record");
}

#[test]
fn a_checkout_without_a_commit_runs_no_step() {
    let repo = TempDir::new().expect("a temporary repository");
    git(
        repo.path(),
        &["-c", "init.defaultBranch=master", "init", "-q"],
    );
    let world = Rc::new(RefCell::new(World::default()));
    let mut ctx = Rc::clone(&world);
    let outcome = step_record::run_in_checkout(
        repo.path(),
        StepKey::Ship,
        &mut steps(),
        &mut ctx,
        &mut Vec::new(),
    );
    assert_eq!(exit::code(&outcome), 2);
    assert!(world.borrow().ran.is_empty());
}
