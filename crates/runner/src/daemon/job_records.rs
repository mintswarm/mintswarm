//! The job records: one file `run/jobs/<job id>.json` in the runner directory for each job with a
//! bound stage, holding the job's memory pin and the steps bound for it, from the job's first
//! `BindStage` until its `EndJob`.
//!
//! A record reads `{"job_id": "...", "pin": "<commit>", "steps": [...]}`, its steps sorted and
//! without repeats, so the same record is always the same bytes. It is written atomically with
//! [`atomic_write`], whose temporary file, and so the record, has mode 0600, and `run/jobs/` has
//! mode 0700.
//!
//! One records lock serialises every read, write and removal. It is taken as an owned guard, and
//! the guard moves into the blocking task that does the file work, so a caller that is dropped
//! mid-call keeps the lock until that work ends: two first bindings never pin twice, and a
//! cancelled binding never lets another reorder around its write. Each of those tasks also holds a
//! clone of the daemon's store, whose lock owns the runner directory, so the directory lock
//! outlives every record's file work.
//!
//! A record is unreadable when it is not a regular file, does not parse as the shape above, names
//! another job than its file's, or has a pin that is not 40 or 64 lower-case hexadecimal digits.
//! Binding and reading refuse an unreadable record and leave it as it is; [`JobRecords::end`]
//! removes it.

use std::collections::BTreeSet;
use std::future::Future;
use std::io::ErrorKind;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use mintswarm_domain::ids::{RepoKey, RevId};
use serde::{Deserialize, Serialize};
use tokio::sync::OwnedMutexGuard;

use crate::exec::store::Store;
use crate::runner_dir::RUN_DIR;
use crate::tool::atomic_write;

/// The directory of the job records under the run directory.
const JOBS_DIR: &str = "jobs";

/// One job's record as its file holds it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JobRecord {
    /// The job's id, the file's name without `.json`.
    pub job_id: String,
    /// The memory pin: the memory store commit the job is pinned to.
    pub pin: String,
    /// The steps bound for the job, sorted and without repeats.
    pub steps: Vec<String>,
}

impl JobRecord {
    /// The record's pin as a revision.
    pub fn pin(&self) -> RevId {
        RevId(self.pin.clone())
    }

    /// Whether `step` is bound for the job.
    pub fn has_step(&self, step: &RepoKey) -> bool {
        self.steps.iter().any(|bound| bound == step.as_str())
    }
}

/// What went wrong with the job records.
#[derive(Debug, thiserror::Error)]
pub enum RecordError {
    /// `run/jobs` is not a directory.
    #[error("{0} is not a directory")]
    NotDirectory(PathBuf),
    /// A record cannot be read as a job record; the reason is fixed text, never the file's.
    #[error("the job record {path} cannot be read: {reason}")]
    Unreadable {
        /// The record's path.
        path: PathBuf,
        /// Why it cannot be read.
        reason: &'static str,
    },
    /// A file operation failed.
    #[error("{what} {path}")]
    Io {
        /// What was done.
        what: &'static str,
        /// The path it was done on.
        path: PathBuf,
        /// The error.
        #[source]
        source: std::io::Error,
    },
    /// The blocking task that did the file work did not finish.
    #[error("the job record task did not finish: {0}")]
    Join(String),
}

/// Why a binding failed: the records, or the pin the first binding asked for.
#[derive(Debug, thiserror::Error)]
pub enum BindError<E> {
    /// The records failed.
    #[error(transparent)]
    Record(#[from] RecordError),
    /// The pin could not be had.
    #[error("the memory pin could not be had")]
    Pin(#[source] E),
}

/// A pause in a record's write, after the write has started and before its rename, for tests
/// that drop a binding mid-write: the write sends on `started`, then waits on `release`.
#[cfg(test)]
pub(crate) struct WriteHook {
    /// Told when the write has started.
    pub(crate) started: std::sync::mpsc::Sender<()>,
    /// Waited on before the rename.
    pub(crate) release: std::sync::mpsc::Receiver<()>,
}

/// The job records of a runner directory.
#[derive(Clone)]
pub struct JobRecords {
    dir: PathBuf,
    lock: Arc<tokio::sync::Mutex<()>>,
    held: Arc<Mutex<Store>>,
    #[cfg(test)]
    hook: Arc<Mutex<Option<WriteHook>>>,
}

impl std::fmt::Debug for JobRecords {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("JobRecords")
            .field("dir", &self.dir)
            .finish_non_exhaustive()
    }
}

impl JobRecords {
    /// The job records of `runner_dir`, in `run/jobs/`, created with mode 0700 when it is
    /// missing; `held` is the daemon's store, a clone of which every file task holds.
    ///
    /// # Errors
    ///
    /// [`RecordError::NotDirectory`] when `run/jobs` is a symbolic link or another kind of file,
    /// which is left as it is, and [`RecordError::Io`] when it cannot be created or its mode set.
    pub fn open(runner_dir: &Path, held: Arc<Mutex<Store>>) -> Result<JobRecords, RecordError> {
        let dir = runner_dir.join(RUN_DIR).join(JOBS_DIR);
        match std::fs::symlink_metadata(&dir) {
            Ok(metadata) if metadata.file_type().is_dir() => {}
            Ok(_) => return Err(RecordError::NotDirectory(dir)),
            Err(error) if error.kind() == ErrorKind::NotFound => std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(&dir)
                .map_err(io("cannot create", &dir))?,
            Err(error) => return Err(io("cannot read", &dir)(error)),
        }
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .map_err(io("cannot set the mode of", &dir))?;
        Ok(JobRecords {
            dir,
            lock: Arc::new(tokio::sync::Mutex::new(())),
            held,
            #[cfg(test)]
            hook: Arc::new(Mutex::new(None)),
        })
    }

    /// The path of `job`'s record.
    pub fn path(&self, job: &RepoKey) -> PathBuf {
        self.dir.join(format!("{job}.json"))
    }

    /// Pauses the next record write as `hook` says.
    #[cfg(test)]
    pub(crate) fn set_write_hook(&self, hook: WriteHook) {
        *self.hook.lock().unwrap() = Some(hook);
    }

    /// Binds `step` for `job`: the job's pin, which `pin` gives when the job has no record yet.
    /// `pin` is awaited only then, under the records lock. A step already bound leaves the record
    /// as it is.
    ///
    /// # Errors
    ///
    /// [`BindError::Pin`] with `pin`'s error, and [`BindError::Record`] when the record is
    /// unreadable or cannot be written.
    pub async fn bind<E>(
        &self,
        job: &RepoKey,
        step: &RepoKey,
        pin: impl Future<Output = Result<RevId, E>>,
    ) -> Result<RevId, BindError<E>> {
        let guard = Arc::clone(&self.lock).lock_owned().await;
        let (guard, record) = self.blocking_read(guard, job).await?;
        let record = match record {
            Some(record) if record.has_step(step) => return Ok(record.pin()),
            Some(mut record) => {
                record.steps.push(step.as_str().to_owned());
                record
            }
            None => {
                let pin = pin.await.map_err(BindError::Pin)?;
                JobRecord {
                    job_id: job.as_str().to_owned(),
                    pin: pin.0,
                    steps: vec![step.as_str().to_owned()],
                }
            }
        };
        let pin = record.pin();
        self.blocking_write(guard, job, record).await?;
        Ok(pin)
    }

    /// `job`'s record, `None` when it has none.
    ///
    /// # Errors
    ///
    /// [`RecordError::Unreadable`] for an unreadable record, and [`RecordError::Io`] or
    /// [`RecordError::Join`] when it cannot be read.
    pub async fn get(&self, job: &RepoKey) -> Result<Option<JobRecord>, RecordError> {
        let guard = Arc::clone(&self.lock).lock_owned().await;
        let (_guard, record) = self.blocking_read(guard, job).await?;
        Ok(record)
    }

    /// Removes `job`'s record, an unreadable one included; a job with no record is left as it is.
    ///
    /// # Errors
    ///
    /// [`RecordError::Io`] or [`RecordError::Join`] when the record cannot be removed.
    pub async fn end(&self, job: &RepoKey) -> Result<(), RecordError> {
        let guard = Arc::clone(&self.lock).lock_owned().await;
        let held = Arc::clone(&self.held);
        let path = self.path(job);
        tokio::task::spawn_blocking(move || {
            let _held = held;
            let removed = match std::fs::remove_file(&path) {
                Err(error) if error.kind() != ErrorKind::NotFound => {
                    Err(io("cannot remove", &path)(error))
                }
                _ => Ok(()),
            };
            drop(guard);
            removed
        })
        .await
        .map_err(|error| RecordError::Join(error.to_string()))?
    }

    /// What the next write does between its start and its rename: waits as the test's
    /// [`WriteHook`] says, once.
    #[cfg(test)]
    fn pause(&self) -> impl FnOnce() + Send + 'static {
        let hook = self.hook.lock().unwrap().take();
        move || {
            if let Some(hook) = hook {
                let _ = hook.started.send(());
                let _ = hook.release.recv();
            }
        }
    }

    /// What the next write does between its start and its rename: nothing.
    #[cfg(not(test))]
    fn pause(&self) -> impl FnOnce() + Send + 'static {
        || {}
    }

    /// Reads `job`'s record in a blocking task that holds `guard` and returns it with the record.
    async fn blocking_read(
        &self,
        guard: OwnedMutexGuard<()>,
        job: &RepoKey,
    ) -> Result<(OwnedMutexGuard<()>, Option<JobRecord>), RecordError> {
        let held = Arc::clone(&self.held);
        let path = self.path(job);
        let job = job.clone();
        let (guard, record) = tokio::task::spawn_blocking(move || {
            let _held = held;
            let record = read(&path, &job);
            (guard, record)
        })
        .await
        .map_err(|error| RecordError::Join(error.to_string()))?;
        Ok((guard, record?))
    }

    /// Writes `record` as `job`'s record in a blocking task that holds `guard` until the rename
    /// has returned.
    async fn blocking_write(
        &self,
        guard: OwnedMutexGuard<()>,
        job: &RepoKey,
        mut record: JobRecord,
    ) -> Result<(), RecordError> {
        let held = Arc::clone(&self.held);
        let path = self.path(job);
        let pause = self.pause();
        let steps: BTreeSet<String> = record.steps.drain(..).collect();
        record.steps = steps.into_iter().collect();
        tokio::task::spawn_blocking(move || {
            let _held = held;
            let written = write(&path, &record, pause);
            drop(guard);
            written
        })
        .await
        .map_err(|error| RecordError::Join(error.to_string()))?
    }
}

/// The record at `path` for `job`, `None` when there is none.
fn read(path: &Path, job: &RepoKey) -> Result<Option<JobRecord>, RecordError> {
    let unreadable = |reason| RecordError::Unreadable {
        path: path.to_owned(),
        reason,
    };
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_file() => {}
        Ok(_) => return Err(unreadable("it is not a regular file")),
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io("cannot read", path)(error)),
    }
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(io("cannot read", path)(error)),
    };
    let record: JobRecord =
        serde_json::from_slice(&bytes).map_err(|_| unreadable("it is not a job record"))?;
    if record.job_id != job.as_str() {
        return Err(unreadable("it names another job"));
    }
    if !is_commit(&record.pin) {
        return Err(unreadable("its pin is not a full commit id"));
    }
    Ok(Some(record))
}

/// Writes `record` at `path` atomically, calling `pause` before the rename.
fn write(path: &Path, record: &JobRecord, pause: impl FnOnce()) -> Result<(), RecordError> {
    let mut bytes = serde_json::to_vec_pretty(record).expect("a job record serialises");
    bytes.push(b'\n');
    let staged = atomic_write::stage(path, &bytes).map_err(io("cannot write", path))?;
    pause();
    staged.persist().map_err(io("cannot write", path))
}

/// Whether `pin` is 40 or 64 lower-case hexadecimal digits: a full SHA-1 or SHA-256 commit id.
fn is_commit(pin: &str) -> bool {
    matches!(pin.len(), 40 | 64)
        && pin
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// A mapper of an I/O error to [`RecordError::Io`] for `what` on `path`.
fn io<'a>(what: &'static str, path: &'a Path) -> impl FnOnce(std::io::Error) -> RecordError + 'a {
    move |source| RecordError::Io {
        what,
        path: path.to_owned(),
        source,
    }
}
