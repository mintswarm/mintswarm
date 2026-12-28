//! Recovery after a restart: the attempts a runner left unfinished are marked `lost`, and the
//! process group each recorded is killed when it is still the same group.
//!
//! A recorded group is killed only when the machine has not rebooted since it was recorded (the
//! boot ids match) and no live process with the group's id has a start time other than the
//! recorded leader's. A reboot, or a leader whose pid another process took, leaves the group
//! alone, so a reused id is never killed; the attempt is marked `lost` either way.
//!
//! - **Linux** reads the boot id from `/proc/sys/kernel/random/boot_id` and a leader's start time
//!   from field 22 of `/proc/<pid>/stat`.
//! - **macOS** reads the boot time with `sysctlbyname("kern.boottime")` and a leader's start time
//!   with `proc_pidinfo(PROC_PIDTBSDINFO)`.

use std::time::SystemTime;

use mintswarm_proto::runner::v1::{AttemptOutcome, AttemptOutcomeKind, runner_event};
use rustix::process::{Pid, Signal};

use super::link_event;
use crate::exec::store::{AttemptEnd, Store, StoreError};

/// What a recovery did.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Recovery {
    /// The attempts marked `lost`.
    pub lost: Vec<String>,
    /// The process groups killed, by id.
    pub killed: Vec<i32>,
    /// The tool directories swept.
    pub swept: usize,
}

/// The id of the current boot, when it can be read.
pub fn boot_id() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        let text = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
        Some(text.trim().to_owned()).filter(|id| !id.is_empty())
    }
    #[cfg(target_os = "macos")]
    {
        macos::boot_time()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        None
    }
}

/// The start time of the live process `pid`, when it can be read: `None` when there is no such
/// process.
pub fn start_time(pid: i32) -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        super::sample::proc_fs::stat(std::path::Path::new("/proc"), pid)
            .map(|stat| stat.starttime.to_string())
    }
    #[cfg(target_os = "macos")]
    {
        macos::start_time(pid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

/// Marks every unfinished attempt in `store` `lost`, with an `AttemptOutcome` link event at
/// `now` fenced by the attempt's recorded lease epoch, killing each recorded process group the guard of the module doc lets it.
pub fn recover(store: &mut Store, now: SystemTime) -> Result<Recovery, StoreError> {
    let boot = boot_id();
    let mut recovery = Recovery::default();
    for row in store.unfinished_attempts()? {
        let same_group = |pgid: i32| {
            let same_boot = boot.is_some() && row.boot_id == boot;
            let leader = start_time(pgid);
            same_boot && (leader.is_none() || leader == row.leader_started)
        };
        if let Some(pgid) = row.pgid.filter(|pgid| *pgid > 1)
            && same_group(pgid)
            && let Some(group) = Pid::from_raw(pgid)
            && rustix::process::kill_process_group(group, Signal::KILL).is_ok()
        {
            recovery.killed.push(pgid);
        }
        let job_id = row.job_id.clone().unwrap_or_default();
        store.transaction(|tx| {
            tx.end_attempt(
                &row.attempt_id,
                &AttemptEnd {
                    outcome: AttemptOutcomeKind::Lost,
                    session_id: None,
                    output_sha256: None,
                    transcript_blob: None,
                },
            )?;
            tx.append_link_event(&link_event(
                &job_id,
                &row.attempt_id,
                row.lease_epoch.unwrap_or(0),
                now,
                runner_event::Body::Outcome(AttemptOutcome {
                    kind: AttemptOutcomeKind::Lost.into(),
                    reason: "the runner restarted while the attempt ran".to_owned(),
                    head: None,
                }),
            ))?;
            Ok(())
        })?;
        recovery.lost.push(row.attempt_id);
    }
    Ok(recovery)
}

/// The macOS boot time and process start times.
#[cfg(target_os = "macos")]
mod macos {
    use std::mem::{MaybeUninit, size_of};

    /// The boot time, as `<seconds>.<microseconds>`.
    #[expect(
        unsafe_code,
        reason = "sysctlbyname is a C call writing a struct timeval"
    )]
    pub(super) fn boot_time() -> Option<String> {
        let mut boot = MaybeUninit::<libc::timeval>::zeroed();
        let mut size = size_of::<libc::timeval>();
        // SAFETY: the name is a NUL-terminated C string; `kern.boottime` is a `struct timeval`,
        // and `boot` is valid and writable for `size` bytes, which the call reads first and sets
        // to the bytes it wrote. No new value is given.
        let result = unsafe {
            libc::sysctlbyname(
                c"kern.boottime".as_ptr(),
                boot.as_mut_ptr().cast(),
                &mut size,
                std::ptr::null_mut(),
                0,
            )
        };
        if result != 0 || size != size_of::<libc::timeval>() {
            return None;
        }
        // SAFETY: a `timeval` holds only integers, so the bytes the call wrote are a valid value.
        let boot = unsafe { boot.assume_init() };
        Some(format!("{}.{:06}", boot.tv_sec, boot.tv_usec))
    }

    /// The start time of the process `pid`, as `<seconds>.<microseconds>`.
    #[expect(
        unsafe_code,
        reason = "proc_pidinfo is a libproc call writing a C struct"
    )]
    pub(super) fn start_time(pid: i32) -> Option<String> {
        let mut info = MaybeUninit::<libc::proc_bsdinfo>::zeroed();
        let size = libc::c_int::try_from(size_of::<libc::proc_bsdinfo>()).ok()?;
        // SAFETY: with the flavour `PROC_PIDTBSDINFO`, `proc_pidinfo` writes at most `size` bytes
        // of one `proc_bsdinfo` into `info`, which is valid and writable for that struct, and
        // returns the bytes it wrote.
        let written = unsafe {
            libc::proc_pidinfo(
                pid,
                libc::PROC_PIDTBSDINFO,
                0,
                info.as_mut_ptr().cast(),
                size,
            )
        };
        if written != size {
            return None;
        }
        // SAFETY: the struct holds only integers and integer arrays, and the call wrote all of
        // it, so it is a valid value.
        let info = unsafe { info.assume_init() };
        Some(format!(
            "{}.{:06}",
            info.pbi_start_tvsec, info.pbi_start_tvusec
        ))
    }
}
