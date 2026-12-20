//! An exclusive advisory lock on an open file, released when its guard is dropped.

use std::fs::File;
use std::io;

use rustix::fs::{FlockOperation, flock};
use rustix::io::Errno;

/// A file held under an exclusive `flock` until this is dropped.
///
/// An `flock` belongs to the open file, not to one descriptor, and closing a descriptor releases
/// it only when no copy is left. A child being spawned, by any thread, holds a copy of every
/// descriptor until it execs, so closing alone can release the lock late. Dropping this unlocks
/// explicitly, which ends the lock for every copy at once.
#[derive(Debug)]
pub(crate) struct FileLock(File);

impl FileLock {
    /// Take an exclusive `flock` on `file`, waiting while another open file holds it. A wait that
    /// a signal interrupts is not retried: it is returned as an error of kind
    /// [`io::ErrorKind::Interrupted`], with no lock held.
    pub(crate) fn exclusive(file: File) -> io::Result<FileLock> {
        flock(&file, FlockOperation::LockExclusive)?;
        Ok(FileLock(file))
    }

    /// Take an exclusive `flock` on `file` without waiting. `Ok(None)` when another open file
    /// holds it.
    pub(crate) fn try_exclusive(file: File) -> io::Result<Option<FileLock>> {
        match flock(&file, FlockOperation::NonBlockingLockExclusive) {
            Ok(()) => Ok(Some(FileLock(file))),
            Err(errno) if errno == Errno::WOULDBLOCK => Ok(None),
            Err(errno) => Err(errno.into()),
        }
    }

    /// The locked file.
    pub(crate) fn file(&self) -> &File {
        &self.0
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        // The file is closed after this, which releases the lock once no copy is left.
        if let Err(errno) = flock(&self.0, FlockOperation::Unlock) {
            tracing::warn!(error = %errno, "a file lock was not released explicitly");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_dropped_lock_is_free_while_a_copy_is_open() {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join("lock");
        let take = || FileLock::try_exclusive(File::create(&path).unwrap()).unwrap();

        let lock = take().unwrap();
        // the copy a child being spawned holds until it execs
        let copy = lock.file().try_clone().unwrap();
        assert!(take().is_none());

        drop(lock);
        assert!(take().is_some());
        drop(copy);
    }
}
