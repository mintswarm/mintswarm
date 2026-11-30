//! The composites' driver over an ordered list of named steps, and its step record: for one
//! composite and round, each step completed with the HEAD before and after it, so that a rerun
//! with HEAD unchanged resumes after the last completed step.
//!
//! The record of a [`StepKey`] is its own file, `.mintswarm/job/steps/ship.json` or
//! `address-N.json` under the checkout's top, so a record under another key is never read. It is
//! rewritten through [`atomic_write`] after every completed step, and removed when the run
//! completes every step; only a failed or interrupted run leaves one, for its own rerun.
//!
//! [`run`] reads the record before any step runs. A record that cannot be read or parsed, names
//! another key, or lists step names that are not a prefix of the step list, and a HEAD that names
//! no commit, end the run with [`Unusable`] (exit 2) before any step runs. When the record is not
//! empty and HEAD equals the HEAD read after its last step, every recorded step is skipped;
//! otherwise the record is dropped and the run starts from the first step. HEAD is read again
//! after each step, so a step that moves HEAD (a commit, a rebase) makes its new HEAD the
//! reference for the steps after it without declaring that it does.
//!
//! A step that succeeds but whose record write is lost, because the run is killed between the
//! two, runs again on the rerun: every step must be safe to repeat.

use std::fs;
use std::io::{ErrorKind, Write};
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};

use mintswarm_domain::ids::RevId;
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::io_phrase;
use serde::{Deserialize, Serialize};

use super::atomic_write;
use crate::exec::git::{GitError, GitStore};

/// Where the step records live, relative to the checkout's top.
pub const STEPS_DIR: &str = ".mintswarm/job/steps";

/// The composite and round a step record belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StepKey {
    /// `tool ship`.
    Ship,
    /// `tool address` in its round N.
    Address(NonZeroU32),
}

impl StepKey {
    /// The key's name, as its record names it: `ship` or `address-N`.
    pub fn name(self) -> String {
        match self {
            StepKey::Ship => "ship".to_owned(),
            StepKey::Address(round) => format!("address-{round}"),
        }
    }

    /// The path of the key's record in `record_dir`: `ship.json` or `address-N.json`.
    pub fn record_path(self, record_dir: &Path) -> PathBuf {
        record_dir.join(format!("{}.json", self.name()))
    }
}

/// One completed step: its name and the HEAD before and after it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Entry {
    /// The step's name.
    pub name: String,
    /// The commit HEAD named when the step started.
    pub head_before: RevId,
    /// The commit HEAD named when the step completed.
    pub head_after: RevId,
}

/// The step record of one key: the steps completed so far, in order.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Record {
    /// The name of the key the record belongs to, [`StepKey::name`].
    pub key: String,
    /// The completed steps, in the order they ran.
    pub steps: Vec<Entry>,
}

impl Record {
    /// The record of `key` with no step completed.
    pub fn empty(key: StepKey) -> Self {
        Record {
            key: key.name(),
            steps: Vec::new(),
        }
    }
}

/// The record of `key` at `path`: an empty record when there is no file, and [`Unusable`] when the
/// file cannot be read, is not a step record, or names another key.
pub fn read_record(path: &Path, key: StepKey) -> Result<Record, Unusable> {
    let shown = path.display();
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(Record::empty(key)),
        Err(error) => {
            return Err(Unusable::new(format!(
                "cannot read the step record {shown}: {}",
                io_phrase::read_phrase(error.kind())
            )));
        }
    };
    let record: Record = serde_json::from_slice(&bytes)
        .map_err(|_| Unusable::new(format!("{shown} is not a step record")))?;
    if record.key != key.name() {
        return Err(Unusable::new(format!(
            "the step record {shown} belongs to {}, not {}",
            record.key,
            key.name()
        )));
    }
    Ok(record)
}

/// The bytes of `record` as its file holds them: pretty JSON and a newline.
fn encode(record: &Record) -> Vec<u8> {
    let mut text = serde_json::to_string_pretty(record).expect("a record always serialises");
    text.push('\n');
    text.into_bytes()
}

/// Replaces the record at `path` with `record` through [`atomic_write`].
pub fn write_record(path: &Path, record: &Record) -> Result<(), Unusable> {
    atomic_write::write(path, &encode(record)).map_err(|error| {
        Unusable::new(format!(
            "cannot write the step record {}: {}",
            path.display(),
            io_phrase::write_phrase(error.kind())
        ))
    })
}

/// Removes the record at `path`; a record that is not there is already removed.
fn remove_record(path: &Path) -> Result<(), Unusable> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        Err(error) => Err(Unusable::new(format!(
            "cannot remove the step record {}: {}",
            path.display(),
            io_phrase::write_phrase(error.kind())
        ))),
    }
}

/// Where the driver reads HEAD from.
pub trait HeadReader {
    /// The commit HEAD names now, or [`Unusable`] when it names none or cannot be read.
    fn head(&mut self) -> Result<RevId, Unusable>;
}

/// The HEAD of the checkout that holds a directory, read afresh on every call.
#[derive(Clone, Debug)]
pub struct CheckoutHead {
    dir: PathBuf,
}

impl CheckoutHead {
    /// The HEAD of the checkout that holds `dir`.
    pub fn new(dir: impl Into<PathBuf>) -> Self {
        CheckoutHead { dir: dir.into() }
    }
}

impl HeadReader for CheckoutHead {
    fn head(&mut self) -> Result<RevId, Unusable> {
        open(&self.dir)?
            .head
            .ok_or_else(|| Unusable::new("HEAD names no commit"))
    }
}

/// The checkout that holds `dir`, or [`Unusable`].
fn open(dir: &Path) -> Result<crate::exec::git::Checkout, Unusable> {
    GitStore::open_checkout(dir).map_err(|error| match error {
        GitError::NotInRepository(_) => Unusable::new("not in a repository"),
        error => Unusable::new(format!("cannot read HEAD: {error}")),
    })
}

/// The work a step does on the composite's context `C`.
type StepFn<'a, C> = Box<dyn FnMut(&mut C) -> Outcome + 'a>;

/// One named step of a composite.
pub struct Step<'a, C> {
    name: &'static str,
    work: StepFn<'a, C>,
}

impl<'a, C> Step<'a, C> {
    /// The step `name`, doing `work`. [`Verdict::Clean`] completes it; [`Verdict::Hit`] and
    /// [`Unusable`] stop the run.
    pub fn new(name: &'static str, work: impl FnMut(&mut C) -> Outcome + 'a) -> Self {
        Step {
            name,
            work: Box::new(work),
        }
    }

    /// The step's name, as the record and the stderr line name it.
    pub fn name(&self) -> &'static str {
        self.name
    }
}

/// Runs `steps` in order on `ctx` under `key`'s record in `record_dir`, resuming after the last
/// completed step when HEAD, read from `head`, is unchanged since it completed.
///
/// The first step that does not give [`Verdict::Clean`] stops the run: its outcome is passed
/// through unchanged, after one line on `stderr` naming the step. A record that cannot be used, a
/// HEAD that cannot be read, and a record that cannot be written or removed end the run with
/// [`Unusable`], reported on `stderr`. A run that completes every step removes the record.
/// Failures to write to `stderr` are ignored.
pub fn run<C>(
    record_dir: &Path,
    key: StepKey,
    steps: &mut [Step<'_, C>],
    head: &mut impl HeadReader,
    ctx: &mut C,
    stderr: &mut impl Write,
) -> Outcome {
    let path = key.record_path(record_dir);
    let reported = |stderr: &mut dyn Write, unusable: Unusable| -> Outcome {
        let _ = writeln!(stderr, "{}: {unusable}", key.name());
        Err(unusable)
    };
    let mut record = match usable_record(&path, key, steps) {
        Ok(record) => record,
        Err(unusable) => return reported(stderr, unusable),
    };
    let mut current = match head.head() {
        Ok(current) => current,
        Err(unusable) => return reported(stderr, unusable),
    };
    let resumed = record
        .steps
        .last()
        .is_some_and(|last| last.head_after == current);
    if !resumed && !record.steps.is_empty() {
        // HEAD moved other than by a recorded step: the record no longer holds
        record.steps.clear();
        if let Err(unusable) = remove_record(&path) {
            return reported(stderr, unusable);
        }
    }
    let start = record.steps.len();
    for step in &mut steps[start..] {
        match (step.work)(ctx) {
            Ok(Verdict::Clean) => {}
            outcome => {
                let _ = writeln!(
                    stderr,
                    "{}: stopped at step {} (exit {})",
                    key.name(),
                    step.name,
                    mintswarm_rules::exit::code(&outcome)
                );
                return outcome;
            }
        }
        let after = match head.head() {
            Ok(after) => after,
            Err(unusable) => return reported(stderr, unusable),
        };
        record.steps.push(Entry {
            name: step.name.to_owned(),
            head_before: current,
            head_after: after.clone(),
        });
        current = after;
        if let Err(unusable) = write_record(&path, &record) {
            return reported(stderr, unusable);
        }
    }
    match remove_record(&path) {
        Ok(()) => Ok(Verdict::Clean),
        Err(unusable) => reported(stderr, unusable),
    }
}

/// The record of `key` at `path`, or [`Unusable`] when it cannot be read or its step names are
/// not a prefix of `steps`' names.
fn usable_record<C>(path: &Path, key: StepKey, steps: &[Step<'_, C>]) -> Result<Record, Unusable> {
    let record = read_record(path, key)?;
    let prefix = record.steps.len() <= steps.len()
        && record
            .steps
            .iter()
            .zip(steps)
            .all(|(entry, step)| entry.name == step.name);
    if !prefix {
        return Err(Unusable::new(format!(
            "the steps of the step record {} are not the steps of {}",
            path.display(),
            key.name()
        )));
    }
    Ok(record)
}

/// [`run`] in the checkout that holds `cwd`: the record under the checkout top's
/// [`STEPS_DIR`], and HEAD read from that checkout, so a run started from a subdirectory finds the
/// same record.
pub fn run_in_checkout<C>(
    cwd: &Path,
    key: StepKey,
    steps: &mut [Step<'_, C>],
    ctx: &mut C,
    stderr: &mut impl Write,
) -> Outcome {
    let top = match open(cwd) {
        Ok(checkout) => checkout.top,
        Err(unusable) => {
            let _ = writeln!(stderr, "{}: {unusable}", key.name());
            return Err(unusable);
        }
    };
    let mut head = CheckoutHead::new(&top);
    run(&top.join(STEPS_DIR), key, steps, &mut head, ctx, stderr)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(key: StepKey, names: &[&str]) -> Record {
        Record {
            key: key.name(),
            steps: names
                .iter()
                .map(|name| Entry {
                    name: (*name).to_owned(),
                    head_before: RevId("a".repeat(40)),
                    head_after: RevId("b".repeat(40)),
                })
                .collect(),
        }
    }

    #[test]
    fn keys_name_their_files() {
        let dir = Path::new("steps");
        assert_eq!(StepKey::Ship.record_path(dir), dir.join("ship.json"));
        let round = NonZeroU32::new(3).expect("3 is not zero");
        assert_eq!(
            StepKey::Address(round).record_path(dir),
            dir.join("address-3.json")
        );
    }

    #[test]
    fn a_missing_record_is_empty() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = StepKey::Ship.record_path(dir.path());
        assert_eq!(
            read_record(&path, StepKey::Ship),
            Ok(Record::empty(StepKey::Ship))
        );
    }

    #[test]
    fn a_written_record_reads_back() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = StepKey::Ship.record_path(dir.path());
        let written = record(StepKey::Ship, &["commit", "gates"]);
        write_record(&path, &written).expect("the record is written");
        assert_eq!(read_record(&path, StepKey::Ship), Ok(written));
    }

    #[test]
    fn unknown_fields_are_refused() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = StepKey::Ship.record_path(dir.path());
        fs::write(&path, r#"{"key": "ship", "steps": [], "extra": 1}"#).expect("a record");
        assert!(read_record(&path, StepKey::Ship).is_err());
    }

    /// Criterion 6: a write staged and dropped before its rename, as a killed run leaves it,
    /// leaves the previous record; a stray partial temporary beside the record is never read;
    /// and a full write gives the new record.
    #[test]
    fn an_interrupted_write_leaves_the_previous_record_or_the_new_one() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = StepKey::Ship.record_path(dir.path());
        let previous = record(StepKey::Ship, &["commit"]);
        let next = record(StepKey::Ship, &["commit", "gates"]);
        write_record(&path, &previous).expect("the previous record is written");

        let staged = atomic_write::stage(&path, &encode(&next)).expect("the new record is staged");
        drop(staged);
        assert_eq!(read_record(&path, StepKey::Ship), Ok(previous.clone()));

        let partial = encode(&next);
        fs::write(
            dir.path().join(".ship.json.partial"),
            &partial[..partial.len() / 2],
        )
        .expect("a stray partial temporary");
        assert_eq!(read_record(&path, StepKey::Ship), Ok(previous));

        write_record(&path, &next).expect("the new record is written");
        assert_eq!(read_record(&path, StepKey::Ship), Ok(next));
    }

    #[test]
    fn an_unreadable_record_says_so_in_our_words() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let path = StepKey::Ship.record_path(dir.path());
        fs::create_dir(&path).expect("a directory where the record goes");
        let refused = read_record(&path, StepKey::Ship).expect_err("a directory is no record");
        assert!(
            refused
                .message()
                .starts_with("cannot read the step record "),
            "{refused}"
        );
    }
}
