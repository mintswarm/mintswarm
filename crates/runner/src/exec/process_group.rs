//! A child that leads its own process group, and the order in which such a group is ended.
//!
//! The child is spawned with `process_group(0)`, so its pid is the group's id. Whether it has
//! exited is asked with `waitid(NOWAIT)`, which leaves it unreaped: while it is a zombie its pid,
//! and so the group id, cannot be given to another process. The last signal of every run goes to
//! the group before the leader is reaped, so it can never reach a group that reused the id. A
//! group dropped before it was reaped gets SIGKILL.
//!
//! The usage poll of [`crate::harness::usage`] and the attempt supervisor of
//! [`crate::exec::attempt`] both end their children through it.

use std::process::ExitStatus;
use std::time::Duration;

use rustix::io::Errno;
use rustix::process::{Pid, Signal, WaitId, WaitIdOptions};
use tokio::process::Child;
use tokio::time::{sleep, timeout};

/// The pause between two checks whether the leader has exited.
const EXIT_CHECK: Duration = Duration::from_millis(20);

/// A child and the process group it leads.
#[derive(Debug)]
pub struct Group {
    child: Child,
    /// The leader's pid while it is not reaped, and so still names its group.
    leader: Option<Pid>,
}

impl Group {
    /// The group `child` leads; `child` must have been spawned with `process_group(0)`.
    pub fn from_child(child: Child) -> Group {
        let leader = child
            .id()
            .and_then(|id| i32::try_from(id).ok())
            .and_then(Pid::from_raw);
        Group { child, leader }
    }

    /// The leader's pid, the group's id, until the leader is reaped or can no longer be waited
    /// for.
    pub fn leader(&self) -> Option<Pid> {
        self.leader
    }

    /// Signals the whole group. A group that is gone, or whose only process has exited, refuses
    /// the signal, which leaves nothing to do.
    pub fn signal(&self, signal: Signal) {
        if let Some(leader) = self.leader {
            let _ = rustix::process::kill_process_group(leader, signal);
        }
    }

    /// Waits until the leader has exited, without reaping it. An error means that it cannot be
    /// waited for, so its pid may name another process and is forgotten.
    pub async fn exited(&mut self) -> Result<(), Errno> {
        let leader = self.leader.ok_or(Errno::CHILD)?;
        let options = WaitIdOptions::EXITED | WaitIdOptions::NOWAIT | WaitIdOptions::NOHANG;
        loop {
            match rustix::process::waitid(WaitId::Pid(leader), options) {
                Ok(Some(_)) => return Ok(()),
                Ok(None) | Err(Errno::INTR) => sleep(EXIT_CHECK).await,
                Err(error) => {
                    self.leader = None;
                    return Err(error);
                }
            }
        }
    }

    /// Reaps the leader within `bound`, after the group's last signal. `None` when it could not
    /// be reaped in time or at all.
    pub async fn reap(&mut self, bound: Duration) -> Option<ExitStatus> {
        match timeout(bound, self.child.wait()).await {
            Ok(Ok(status)) => {
                self.leader = None;
                Some(status)
            }
            Ok(Err(_)) | Err(_) => None,
        }
    }
}

impl Drop for Group {
    /// Only a run dropped before its end still has a leader: its owner went without ending it,
    /// or its end's grace ran out.
    fn drop(&mut self) {
        self.signal(Signal::KILL);
    }
}
