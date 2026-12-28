//! Recovery after a crash: a restart kills the recorded process group and marks the attempt
//! `lost`, and a group whose boot or leader does not match the record is left alone.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use mintswarm_proto::runner::v1::{AttemptOutcomeKind, RunnerEvent, runner_event};
use prost::Message;
use rustix::process::Pid;
use tempfile::TempDir;

use super::{KillOnDrop, World, events, fast, issue_input, read_pids, spec, wait_gone};
use crate::exec::attempt::{AttemptSpec, WorkerPool, boot_id, recover, start_time};
use crate::exec::store::{AttemptGroup, NewAttempt, OutboxMode, Store, SystemClock};

/// The variable naming the directory [`crash_child`] works in.
const CRASH_ENV: &str = "MSW_TEST_ATTEMPT_CRASH_DIR";

/// What [`crash_child`] prints once its attempt's group is recorded.
const RECORDED_SENTINEL: &str = "msw-test: attempt group recorded";

/// Not a test of its own: [`a_restart_kills_the_recorded_group_and_marks_the_attempt_lost`]
/// runs it in a child process, where it starts an attempt and aborts once the attempt's group
/// is recorded. Without [`CRASH_ENV`] it does nothing.
#[test]
#[ignore = "a helper run by another test in a child process"]
fn crash_child() {
    let Some(dir) = std::env::var_os(CRASH_ENV) else {
        return;
    };
    let world = World::at(TempDir::new_in(Path::new(&dir)).unwrap());
    // The parent reads the runner directory's path from here.
    std::fs::write(
        Path::new(&dir).join("world"),
        world.tmp.path().as_os_str().as_encoded_bytes(),
    )
    .unwrap();
    let adapter = world.adapter(
        "sleep 60 &\nprintf '%s %s\\n' \"$$\" \"$!\" > \"$FAKE_DIR/pids\"\nwait\n",
        "",
    );
    let spec = AttemptSpec {
        lease_epoch: 3,
        ..spec("a-crash", issue_input("issue\n"), Duration::from_secs(120))
    };
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let settings = fast();
    runtime.block_on(async {
        // The crash comes inside the watch, while the attempt's future is alive: a dropped
        // future would kill its group, as a crash does not.
        let watch = async {
            loop {
                let recorded = world.store.lock().unwrap().attempt("a-crash").unwrap();
                let pids = world.fake_dir.join("pids");
                if recorded.is_some_and(|row| row.pgid.is_some())
                    && std::fs::read_to_string(&pids).is_ok_and(|text| text.ends_with('\n'))
                {
                    // libtest has written the test's name without a newline; start a line.
                    println!("\n{RECORDED_SENTINEL}");
                    std::io::stdout().flush().unwrap();
                    std::process::abort();
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::select! {
            () = watch => {}
            _ = world.run(&adapter, &spec, &settings) => panic!("the attempt ended"),
        }
    });
}

#[test]
fn a_restart_kills_the_recorded_group_and_marks_the_attempt_lost() {
    let dir = TempDir::new().unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args([
            "exec::attempt::tests::recover::crash_child",
            "--exact",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CRASH_ENV, dir.path())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let mut recorded = false;
    let mut line = String::new();
    while stdout.read_line(&mut line).unwrap() > 0 {
        if line.trim_end() == RECORDED_SENTINEL {
            recorded = true;
            break;
        }
        line.clear();
    }
    let status = child.wait().unwrap();
    assert!(recorded, "the child never recorded its attempt: {status}");
    assert!(!status.success(), "the child did not crash: {status}");

    let world_dir =
        std::path::PathBuf::from(std::fs::read_to_string(dir.path().join("world")).unwrap());
    let pids = read_pids(&world_dir.join("fake"), "pids");
    let _guard = KillOnDrop(vec![pids[0]]);
    let pgid = Pid::from_raw(pids[0]).unwrap();
    assert!(
        rustix::process::test_kill_process_group(pgid).is_ok(),
        "the group died with the runner"
    );

    let store = Store::open(
        &world_dir.join("runner"),
        SystemClock,
        OutboxMode::Suppressed,
    )
    .unwrap();
    let store = Arc::new(Mutex::new(store));
    let tool_parent = TempDir::new().unwrap();
    let pool = WorkerPool::start(
        Arc::clone(&store),
        1,
        fast(),
        super::FakeAdapter::new(&world_dir.join("fake"), "", ""),
        tool_parent.path(),
    )
    .unwrap();
    for pid in &pids {
        assert!(
            wait_gone(*pid, Duration::from_secs(2)),
            "{pid} is still alive"
        );
    }
    assert_eq!(pool.recovery().lost, ["a-crash"]);
    assert_eq!(pool.recovery().killed, [pids[0]]);

    let store = store.lock().unwrap();
    let row = store.attempt("a-crash").unwrap().unwrap();
    assert_eq!(row.outcome.as_deref(), Some("lost"));
    assert!(row.ended_at.is_some());
    let epochs: Vec<u64> = store
        .unacked_link_events(1, 100)
        .unwrap()
        .into_iter()
        .map(|event| RunnerEvent::decode(event.payload.as_slice()).unwrap())
        .filter(|event| event.attempt_id == "a-crash")
        .map(|event| event.lease_epoch)
        .collect();
    assert_eq!(epochs, [3, 3], "the lost outcome keeps the attempt's fence");
    let bodies = events(&store, "a-crash");
    assert!(
        matches!(bodies.as_slice(), [runner_event::Body::Started(_), runner_event::Body::Outcome(outcome)]
            if outcome.kind() == AttemptOutcomeKind::Lost),
        "{bodies:?}"
    );
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[test]
fn a_mismatched_leader_or_boot_is_not_killed() {
    let mut sleeper = Command::new("/bin/sleep")
        .arg("60")
        .process_group(0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let pgid = i32::try_from(sleeper.id()).unwrap();
    let _guard = KillOnDrop(vec![pgid]);
    let boot = boot_id().expect("the boot id is readable here");
    let started = start_time(pgid).expect("the leader's start time is readable here");

    let tmp = TempDir::new().unwrap();
    let mut store = Store::open(
        &tmp.path().join("runner"),
        SystemClock,
        OutboxMode::Suppressed,
    )
    .unwrap();
    let forged = [
        ("a-leader", boot.clone(), format!("{started}-not")),
        ("a-boot", format!("{boot}-not"), started.clone()),
    ];
    for (id, boot_id, leader_started) in &forged {
        store
            .start_attempt(&NewAttempt {
                attempt_id: (*id).to_owned(),
                job_id: "job-1".to_owned(),
                step: "review".to_owned(),
                n: 1,
                harness: "fake".to_owned(),
                model: None,
                effort: None,
                lease_epoch: 0,
            })
            .unwrap();
        store
            .set_attempt_group(
                id,
                &AttemptGroup {
                    pgid,
                    boot_id: Some(boot_id.clone()),
                    leader_started: Some(leader_started.clone()),
                },
            )
            .unwrap();
    }

    let recovery = recover(&mut store, SystemTime::now()).unwrap();
    assert!(recovery.killed.is_empty(), "{recovery:?}");
    let mut lost = recovery.lost.clone();
    lost.sort();
    assert_eq!(lost, ["a-boot", "a-leader"]);
    std::thread::sleep(Duration::from_millis(100));
    assert!(
        sleeper.try_wait().unwrap().is_none(),
        "the group was killed"
    );
    for (id, _, _) in &forged {
        assert_eq!(
            store.attempt(id).unwrap().unwrap().outcome.as_deref(),
            Some("lost")
        );
    }
    drop(_guard);
    let _ = sleeper.wait();
}
