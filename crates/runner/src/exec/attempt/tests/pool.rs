//! The worker pool: at most `workers` attempts at once, and a shutdown that ends a running
//! attempt as `cancelled`.

use std::sync::Arc;
use std::time::Duration;

use mintswarm_proto::runner::v1::AttemptOutcomeKind;
use tempfile::TempDir;

use super::{
    FakeAdapter, KillOnDrop, PlainTools, PlainTree, World, fast, issue_input, pids_of, replies,
    spec, valid_reply, wait_gone,
};
use crate::exec::attempt::WorkerPool;

/// The tree and tool directory of attempt `id`, under the world's directory.
fn places(world: &World, id: &str) -> (PlainTree, PlainTools) {
    let dir = world.tmp.path().join(id);
    (
        PlainTree {
            tree: dir.join("tree"),
            harness_dir: dir.join("harness"),
        },
        PlainTools(dir.join("tools")),
    )
}

#[tokio::test]
async fn at_most_workers_attempts_run_at_once() {
    let world = World::new();
    let log = world.fake_dir.join("log");
    let script = format!(
        "printf 'start\\n' >> {log}\nsleep 0.5\nprintf 'end\\n' >> {log}\n{}",
        replies(&valid_reply()),
        log = super::quote(&log.display().to_string()),
    );
    let tool_parent = TempDir::new().unwrap();
    let pool = WorkerPool::start(
        Arc::clone(&world.store),
        2,
        fast(),
        FakeAdapter::new(&world.fake_dir, &script, ""),
        tool_parent.path(),
    )
    .unwrap();
    assert_eq!(pool.workers(), 2);
    let specs: Vec<_> = ["a-1", "a-2", "a-3"]
        .iter()
        .map(|id| spec(id, issue_input("issue\n"), Duration::from_secs(30)))
        .collect();
    let places: Vec<_> = ["a-1", "a-2", "a-3"]
        .iter()
        .map(|id| places(&world, id))
        .collect();
    let (one, two, three) = tokio::join!(
        pool.run(&specs[0], &places[0].0, &places[0].1),
        pool.run(&specs[1], &places[1].0, &places[1].1),
        pool.run(&specs[2], &places[2].0, &places[2].1),
    );
    for report in [one, two, three] {
        let report = report.unwrap();
        assert_eq!(report.outcome, AttemptOutcomeKind::Succeeded, "{report:?}");
    }
    let lines = std::fs::read_to_string(&log).unwrap();
    let mut open = 0;
    let mut most = 0;
    for line in lines.lines() {
        match line {
            "start" => open += 1,
            "end" => open -= 1,
            other => panic!("unexpected line {other:?}"),
        }
        most = most.max(open);
    }
    assert_eq!(lines.lines().count(), 6, "{lines}");
    assert_eq!(most, 2, "{lines}");
}

#[tokio::test]
async fn shutdown_ends_a_running_attempt_as_cancelled() {
    let world = World::new();
    let script = "printf '%s\\n' \"$$\" > \"$FAKE_DIR/pids\"\nexec sleep 30\n";
    let tool_parent = TempDir::new().unwrap();
    let pool = WorkerPool::start(
        Arc::clone(&world.store),
        1,
        fast(),
        FakeAdapter::new(&world.fake_dir, script, ""),
        tool_parent.path(),
    )
    .unwrap();
    let spec = spec("a-1", issue_input("issue\n"), Duration::from_secs(30));
    let (tree, tools) = places(&world, "a-1");
    let (report, pid) = tokio::join!(pool.run(&spec, &tree, &tools), async {
        let pids = pids_of(&world.fake_dir, "pids").await;
        pool.shutdown().await;
        pids[0]
    });
    let _guard = KillOnDrop(vec![pid]);
    let report = report.unwrap();
    assert_eq!(report.outcome, AttemptOutcomeKind::Cancelled, "{report:?}");
    assert!(
        wait_gone(pid, Duration::from_secs(2)),
        "{pid} is still alive"
    );
    assert_eq!(world.row("a-1").outcome.as_deref(), Some("cancelled"));
    assert!(matches!(
        pool.run(&spec, &tree, &tools).await,
        Err(crate::exec::attempt::AttemptError::ShutDown)
    ));
}
