//! What a process group is doing, for stall detection: each member's pid, start time, CPU time
//! and I/O counters, and [`Quiet`], which turns samples and output into a suspicion and a stall.
//!
//! - **Linux** reads `/proc/<pid>/stat` (the group, `utime`, `stime` and `starttime`) and
//!   `/proc/<pid>/io` (`rchar` and `wchar`), leaving the I/O out where it cannot be read.
//! - **macOS** lists the members with `proc_listpgrppids` and reads each one's counters with
//!   `proc_pid_rusage(RUSAGE_INFO_V2)`.
//! - **Elsewhere** a sample is empty, so output alone decides.
//!
//! The `/proc` reader is plain file reading and builds everywhere, so its tests run on every
//! platform against a made-up `/proc`.

use std::time::{Duration, Instant};

/// One member of a process group.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Member {
    /// Its pid.
    pub(crate) pid: i32,
    /// Its start time, in the platform's own unit.
    pub(crate) started: u64,
    /// Its CPU time, user and system, in the platform's own unit.
    pub(crate) cpu: u64,
    /// The bytes it read and wrote, when they could be read.
    pub(crate) io: Option<(u64, u64)>,
}

/// A process group's members, by pid.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Sample(pub(crate) Vec<Member>);

/// The members of the process group `pgid`, now.
pub(crate) fn sample(pgid: i32) -> Sample {
    #[cfg(target_os = "linux")]
    {
        proc_fs::sample(std::path::Path::new("/proc"), pgid)
    }
    #[cfg(target_os = "macos")]
    {
        macos::sample(pgid)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pgid;
        Sample::default()
    }
}

/// The reader of a Linux `/proc`.
#[cfg_attr(
    not(any(target_os = "linux", test)),
    expect(
        dead_code,
        reason = "only Linux reads /proc; the tests read a made-up one"
    )
)]
pub(crate) mod proc_fs {
    use std::path::Path;

    use super::{Member, Sample};

    /// What a process's `stat` line tells.
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub(crate) struct Stat {
        /// Its process group, field 5.
        pub(crate) pgrp: i32,
        /// Its user and system CPU time in clock ticks, fields 14 and 15 added.
        pub(crate) cpu: u64,
        /// Its start time in clock ticks after boot, field 22.
        pub(crate) starttime: u64,
    }

    /// Reads a `stat` line. The command, field 2, is in parentheses and may hold spaces and
    /// parentheses of its own, so the fields are counted after its last `)`.
    pub(crate) fn parse_stat(text: &str) -> Option<Stat> {
        let (_, rest) = text.rsplit_once(')')?;
        // Field 3, the state, is the first after the command.
        let fields: Vec<&str> = rest.split_whitespace().collect();
        let field = |n: usize| fields.get(n - 3).copied();
        let number = |n: usize| field(n)?.parse::<u64>().ok();
        Some(Stat {
            pgrp: field(5)?.parse().ok()?,
            cpu: number(14)?.checked_add(number(15)?)?,
            starttime: number(22)?,
        })
    }

    /// Reads the `rchar` and `wchar` of an `io` file.
    pub(crate) fn parse_io(text: &str) -> Option<(u64, u64)> {
        let value = |name: &str| {
            text.lines()
                .find_map(|line| line.strip_prefix(name)?.strip_prefix(':'))
                .and_then(|value| value.trim().parse::<u64>().ok())
        };
        Some((value("rchar")?, value("wchar")?))
    }

    /// The `stat` of the process `pid` under `root`.
    pub(crate) fn stat(root: &Path, pid: i32) -> Option<Stat> {
        let text = std::fs::read_to_string(root.join(pid.to_string()).join("stat")).ok()?;
        parse_stat(&text)
    }

    /// The members of the process group `pgid`, from the `/proc` at `root`.
    pub(crate) fn sample(root: &Path, pgid: i32) -> Sample {
        let Ok(entries) = std::fs::read_dir(root) else {
            return Sample::default();
        };
        let mut members: Vec<Member> = entries
            .flatten()
            .filter_map(|entry| entry.file_name().to_str()?.parse::<i32>().ok())
            .filter_map(|pid| {
                let stat = stat(root, pid)?;
                (stat.pgrp == pgid).then(|| Member {
                    pid,
                    started: stat.starttime,
                    cpu: stat.cpu,
                    io: std::fs::read_to_string(root.join(pid.to_string()).join("io"))
                        .ok()
                        .as_deref()
                        .and_then(parse_io),
                })
            })
            .collect();
        members.sort_by_key(|member| member.pid);
        Sample(members)
    }
}

/// The macOS sampler, over `libproc`.
#[cfg(target_os = "macos")]
mod macos {
    use std::mem::{MaybeUninit, size_of};

    use super::{Member, Sample};

    /// The most members one sample lists.
    const MOST_MEMBERS: usize = 4096;

    /// The pids of the process group `pgid`.
    #[expect(
        unsafe_code,
        reason = "proc_listpgrppids is a libproc call with a caller-given buffer"
    )]
    fn members(pgid: i32) -> Vec<i32> {
        let mut pids: Vec<libc::pid_t> = vec![0; MOST_MEMBERS];
        let Ok(size) = libc::c_int::try_from(pids.len() * size_of::<libc::pid_t>()) else {
            return Vec::new();
        };
        // SAFETY: the buffer is `pids`, valid and writable for exactly `size` bytes, and
        // `proc_listpgrppids` writes at most `size` bytes of pids into it and returns how many
        // pids it wrote, or a negative value on failure.
        let found = unsafe { libc::proc_listpgrppids(pgid, pids.as_mut_ptr().cast(), size) };
        let Ok(found) = usize::try_from(found) else {
            return Vec::new();
        };
        pids.truncate(found.min(MOST_MEMBERS));
        pids.retain(|pid| *pid > 0);
        pids
    }

    /// The resource usage of the process `pid`.
    #[expect(
        unsafe_code,
        reason = "proc_pid_rusage is a libproc call writing a C struct"
    )]
    fn usage(pid: i32) -> Option<libc::rusage_info_v2> {
        let mut info = MaybeUninit::<libc::rusage_info_v2>::zeroed();
        // SAFETY: with the flavour `RUSAGE_INFO_V2`, `proc_pid_rusage` writes one
        // `rusage_info_v2` through the pointer it is given, which here points at `info`, valid
        // and writable for that struct; libc types the parameter as `*mut rusage_info_t`, but
        // the kernel takes it as a pointer to the struct itself.
        let result =
            unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V2, info.as_mut_ptr().cast()) };
        // SAFETY: the struct holds only integers, so the zeroed bytes, or those the call wrote,
        // are a valid value either way.
        (result == 0).then(|| unsafe { info.assume_init() })
    }

    /// The members of the process group `pgid`.
    pub(super) fn sample(pgid: i32) -> Sample {
        let mut members: Vec<Member> = members(pgid)
            .into_iter()
            .filter_map(|pid| {
                let info = usage(pid)?;
                Some(Member {
                    pid,
                    started: info.ri_proc_start_abstime,
                    cpu: info.ri_user_time.saturating_add(info.ri_system_time),
                    io: Some((info.ri_diskio_bytesread, info.ri_diskio_byteswritten)),
                })
            })
            .collect();
        members.sort_by_key(|member| member.pid);
        Sample(members)
    }
}

/// What [`Quiet`] makes of a quiet stretch.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Verdict {
    /// The group has been quiet for the suspicion time: said once per quiet stretch.
    Suspect,
    /// The group has stayed quiet for the grace after the suspicion too.
    Stalled,
}

/// The quiet of one run: since when nothing happened, counted from the spawn until the first
/// activity. Activity is any output, or a sample that differs from the one before: another CPU
/// time or I/O count of a member, or another membership.
#[derive(Debug)]
pub(crate) struct Quiet {
    since: Instant,
    suspected: bool,
    last: Option<Sample>,
    suspect_after: Duration,
    grace: Duration,
}

impl Quiet {
    /// The quiet of a run spawned at `spawned`, suspected after `suspect_after` and stalled
    /// after a further `grace`.
    pub(crate) fn new(spawned: Instant, suspect_after: Duration, grace: Duration) -> Quiet {
        Quiet {
            since: spawned,
            suspected: false,
            last: None,
            suspect_after,
            grace,
        }
    }

    /// Something happened at `now`, such as output: the quiet starts again.
    pub(crate) fn activity(&mut self, now: Instant) {
        self.since = now;
        self.suspected = false;
    }

    /// Takes the sample `sample`, made at `now`. The first sample is the baseline the next is
    /// compared with.
    pub(crate) fn sample(&mut self, sample: Sample, now: Instant) -> Option<Verdict> {
        if self.last.as_ref().is_some_and(|last| *last != sample) {
            self.activity(now);
        }
        self.last = Some(sample);
        let quiet = now.saturating_duration_since(self.since);
        if quiet >= self.suspect_after.saturating_add(self.grace) {
            Some(Verdict::Stalled)
        } else if quiet >= self.suspect_after && !self.suspected {
            self.suspected = true;
            Some(Verdict::Suspect)
        } else {
            None
        }
    }

    /// How long the run has been quiet at `now`.
    pub(crate) fn quiet_for(&self, now: Instant) -> Duration {
        now.saturating_duration_since(self.since)
    }
}
