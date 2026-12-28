//! Stall detection: a silent harness is stalled only after the grace, one writing output or
//! burning CPU is not; the platform sampler, the `/proc` reader on a made-up `/proc`, and
//! [`Quiet`]'s suspicion and stall.

use std::process::Stdio;
use std::time::{Duration, Instant};

use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use tempfile::TempDir;

use super::{KillOnDrop, World, fast, issue_input, outcomes, replies, spec, valid_reply, warnings};
use crate::exec::attempt::sample::{Member, Quiet, Sample, Verdict, proc_fs, sample};

const WALL_CLOCK: Duration = Duration::from_secs(20);

/// Whether `message` is the stall suspicion.
fn suspicion(message: &str) -> bool {
    message.contains("stall is suspected")
}

#[tokio::test]
async fn a_silent_harness_is_stalled_only_after_the_grace() {
    let world = World::new();
    let adapter = world.adapter("exec sleep 30\n", "");
    let settings = fast();
    let started = Instant::now();
    let report = world
        .run(
            &adapter,
            &spec("a-1", issue_input("issue\n"), WALL_CLOCK),
            &settings,
        )
        .await;
    let took = started.elapsed();

    assert_eq!(report.outcome, AttemptOutcomeKind::Stalled, "{report:?}");
    assert!(
        took >= settings.suspect_after + settings.grace,
        "stopped after {took:?}"
    );
    assert!(took < WALL_CLOCK, "stopped after {took:?}");
    let events = world.events("a-1");
    let warned = warnings(&events);
    assert_eq!(
        warned.iter().filter(|message| suspicion(message)).count(),
        1,
        "{warned:?}"
    );
    let suspected = events
        .iter()
        .position(|body| {
            matches!(
                body,
                mintswarm_proto::runner::v1::runner_event::Body::Warning(_)
            )
        })
        .unwrap();
    let ended = events
        .iter()
        .position(|body| {
            matches!(
                body,
                mintswarm_proto::runner::v1::runner_event::Body::Outcome(_)
            )
        })
        .unwrap();
    assert!(suspected < ended);
    assert_eq!(outcomes(&events)[0].0, AttemptOutcomeKind::Stalled);
    assert_eq!(world.row("a-1").outcome.as_deref(), Some("stalled"));
}

#[tokio::test]
async fn a_harness_that_keeps_writing_is_not_stalled() {
    let world = World::new();
    let script = format!(
        "i=0\nwhile [ $i -lt 20 ]; do printf '%s\\n' tick; sleep 0.1; i=$((i+1)); done\n{}",
        replies(&valid_reply())
    );
    let adapter = world.adapter(&script, "");
    let report = world
        .run(
            &adapter,
            &spec("a-1", issue_input("issue\n"), WALL_CLOCK),
            &fast(),
        )
        .await;

    assert_eq!(report.outcome, AttemptOutcomeKind::Succeeded, "{report:?}");
    let warned = warnings(&world.events("a-1"));
    assert!(
        !warned.iter().any(|message| suspicion(message)),
        "{warned:?}"
    );
}

#[tokio::test]
async fn a_busy_harness_is_not_stalled() {
    let world = World::new();
    // The loop spawns nothing and writes nothing: only its CPU time moves.
    let script = format!(
        "trap 'stop=1' USR1\n(sleep 2; kill -USR1 $$) >/dev/null 2>&1 &\nstop=0\n\
         while [ $stop -eq 0 ]; do :; done\n{}",
        replies(&valid_reply())
    );
    let adapter = world.adapter(&script, "");
    let report = world
        .run(
            &adapter,
            &spec("a-1", issue_input("issue\n"), WALL_CLOCK),
            &fast(),
        )
        .await;

    assert_eq!(report.outcome, AttemptOutcomeKind::Succeeded, "{report:?}");
    let warned = warnings(&world.events("a-1"));
    assert!(
        !warned.iter().any(|message| suspicion(message)),
        "{warned:?}"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn the_sampler_lists_every_member_of_a_group_with_its_counters() {
    use std::os::unix::process::CommandExt;

    let mut child = std::process::Command::new("/bin/sh")
        .args(["-c", "sleep 30 & wait"])
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pgid = i32::try_from(child.id()).unwrap();
    let _guard = KillOnDrop(vec![pgid]);
    let end = Instant::now() + Duration::from_secs(5);
    let members = loop {
        let found = sample(pgid);
        if found.0.len() == 2 || Instant::now() >= end {
            break found;
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(members.0.len(), 2, "{members:?}");
    assert!(members.0.iter().any(|member| member.pid == pgid));
    assert!(members.0.iter().all(|member| member.started > 0));
    drop(_guard);
    let _ = child.wait();
    let end = Instant::now() + Duration::from_secs(2);
    while !sample(pgid).0.is_empty() && Instant::now() < end {
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(sample(pgid).0.is_empty());
}

#[test]
fn the_proc_reader_reads_a_made_up_proc() {
    let proc_root = TempDir::new().unwrap();
    let process = |pid: i32, pgrp: i32, io: Option<&str>| {
        let dir = proc_root.path().join(pid.to_string());
        std::fs::create_dir(&dir).unwrap();
        // The command holds a space and a `)`, as a command may.
        let stat = format!(
            "{pid} (a) b) S 1 {pgrp} {pgrp} 0 -1 4194304 100 0 0 0 7 5 0 0 20 0 1 0 4242 1000 \
             10 18446744073709551615 0 0 0 0 0 0 0 0 0 0 0 0 17 3 0 0 0 0 0\n"
        );
        std::fs::write(dir.join("stat"), stat).unwrap();
        if let Some(io) = io {
            std::fs::write(dir.join("io"), io).unwrap();
        }
    };
    process(10, 10, Some("rchar: 11\nwchar: 22\nsyscr: 1\n"));
    process(12, 10, None);
    process(13, 99, None);
    std::fs::create_dir(proc_root.path().join("self")).unwrap();

    let stat = proc_fs::stat(proc_root.path(), 10).unwrap();
    assert_eq!((stat.pgrp, stat.cpu, stat.starttime), (10, 12, 4242));
    assert_eq!(
        proc_fs::sample(proc_root.path(), 10),
        Sample(vec![
            Member {
                pid: 10,
                started: 4242,
                cpu: 12,
                io: Some((11, 22)),
            },
            Member {
                pid: 12,
                started: 4242,
                cpu: 12,
                io: None,
            },
        ])
    );
    assert!(proc_fs::parse_stat("garbage").is_none());
    assert_eq!(proc_fs::parse_io("rchar: 1\n"), None);
}

#[test]
fn quiet_suspects_once_and_then_stalls() {
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let member = |cpu: u64| {
        Sample(vec![Member {
            pid: 1,
            started: 1,
            cpu,
            io: None,
        }])
    };
    let mut quiet = Quiet::new(
        start,
        Duration::from_millis(100),
        Duration::from_millis(200),
    );
    assert_eq!(quiet.sample(member(1), at(50)), None);
    assert_eq!(quiet.sample(member(1), at(100)), Some(Verdict::Suspect));
    assert_eq!(quiet.sample(member(1), at(150)), None);
    // CPU moved: the quiet starts again, and the suspicion may come again.
    assert_eq!(quiet.sample(member(2), at(200)), None);
    assert_eq!(quiet.sample(member(2), at(299)), None);
    assert_eq!(quiet.sample(member(2), at(300)), Some(Verdict::Suspect));
    quiet.activity(at(350));
    assert_eq!(quiet.sample(member(2), at(649)), Some(Verdict::Suspect));
    assert_eq!(quiet.sample(member(2), at(650)), Some(Verdict::Stalled));
}
