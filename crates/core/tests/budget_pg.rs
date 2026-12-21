//! `ObserveService.GetBudget` over `PgJobQueue` on a real database (design #1892, §4): what SQL
//! decides of the presence the runners' `Hello` and heartbeat write. Covers whether a limit has
//! reset, a runner is live and a throttle is in force, when a figure was measured, what an
//! unreadable or missing part reads as, which runners are in the answer, what each empty part means, and the account nickname a
//! `Hello` stores. How the rows group into accounts is in `budget.rs`.
//!
//! Runs only with `--features pg-tests` and a local Postgres or container image.

#![cfg(all(test, feature = "pg-tests"))]

use std::time::{Duration, SystemTime};

use deadpool_postgres::{Manager, Pool, Runtime};
use mintswarm_core::item_dag::PgItemDag;
use mintswarm_core::migrations;
use mintswarm_core::observe::ObserveService;
use mintswarm_core::queue::{PgJobQueue, PresenceWritten};
use mintswarm_core::registry::PgRegistry;
use mintswarm_core::testing::pg::{self, TestDatabase};
use mintswarm_core::testing::registry::register_runner;
use mintswarm_core::watch::ProjectAdmission;
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{ProjectId, RunnerId};
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::job::queue::RetrySettings;
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_proto::runner::v1::{Harness, Heartbeat, Hello, RunnerMode, RunnerState, usage};
use serde_json::{Value, json};
use tokio_postgres::{Client, NoTls};
use tonic::{Code, Request, Status};
use tonic_types::StatusExt;

const PROJECT: &str = "p";
const OTHER_PROJECT: &str = "q";
const LEASE: Duration = Duration::from_secs(60);

/// A time long past and two far off, as a runner reports them.
const PAST: &str = "2001-01-01T00:00:00Z";
const FUTURE: &str = "2999-01-01T00:00:00Z";
const LATER: &str = "2999-06-01T02:00:00.5+02:00";

/// [`PAST`], [`FUTURE`] and [`LATER`] as instants.
const PAST_AT: Timestamp = Timestamp {
    seconds: 978_307_200,
    nanos: 0,
};
const FUTURE_AT: Timestamp = Timestamp {
    seconds: 32_472_144_000,
    nanos: 0,
};
const LATER_AT: Timestamp = Timestamp {
    seconds: 32_485_190_400,
    nanos: 500_000_000,
};

/// 10000-01-01T00:00:00Z, a time RFC 3339 cannot write: a heartbeat's throttle at it is stored
/// as unreadable.
const UNWRITABLE: Timestamp = Timestamp {
    seconds: 253_402_300_800,
    nanos: 0,
};

struct Plane {
    _db: TestDatabase,
    queue: PgJobQueue,
    admin: Client,
}

/// A migrated database holding [`PROJECT`] and [`OTHER_PROJECT`], its queue and an admin
/// connection.
async fn setup() -> Plane {
    let (db, _) = pg::migrated_database(migrations::embedded())
        .await
        .expect("the test database is migrated");
    let (admin, connection) = db
        .config()
        .connect(NoTls)
        .await
        .expect("the test database accepts connections");
    tokio::spawn(connection);
    for project in [PROJECT, OTHER_PROJECT] {
        admin
            .execute(
                "INSERT INTO mintswarm.projects \
                 (project_id, name, weight, row_version) VALUES ($1, $1, 1, 1)",
                &[&project],
            )
            .await
            .expect("the test database answers");
    }
    let pool = Pool::builder(Manager::new(db.config().clone(), NoTls))
        .max_size(4)
        .wait_timeout(Some(Duration::from_secs(5)))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid");
    Plane {
        queue: PgJobQueue::new(pool),
        admin,
        _db: db,
    }
}

impl Plane {
    async fn register(&self, project: &str, runner: &str) {
        register_runner(
            self.queue.pool(),
            &ProjectId(project.to_owned()),
            &RunnerId(runner.to_owned()),
        )
        .await
        .expect("the runner registers");
    }

    async fn hello(&self, runner: &str, account: Option<&str>) -> PresenceWritten {
        self.queue
            .hello_presence(&RunnerId(runner.to_owned()), &hello(account), "i-1", LEASE)
            .await
            .expect("the queue answers")
            .expect("the runner is registered")
    }

    /// Registers `runner` to [`PROJECT`] and says hello on `account`.
    async fn connect(&self, runner: &str, account: Option<&str>) {
        self.register(PROJECT, runner).await;
        self.hello(runner, account).await;
    }

    /// Reports `limits` and `throttled_until` for `runner`.
    async fn report(
        &self,
        runner: &str,
        limits: Vec<usage::Limit>,
        throttled_until: Option<Timestamp>,
    ) {
        let heartbeat = Heartbeat {
            state: RunnerState::Online.into(),
            workers_free: 1,
            workers_total: 1,
            throttled_until,
            budget: limits,
            ..Heartbeat::default()
        };
        self.queue
            .heartbeat_presence(&RunnerId(runner.to_owned()), &heartbeat, "i-1", LEASE)
            .await
            .expect("the queue answers")
            .expect("the runner said hello");
    }

    /// Stores `limits` as `runner`'s budget, written straight to its row, so a time a heartbeat
    /// cannot carry stays in the stored text.
    async fn store_budget(&self, runner: &str, limits: Vec<Value>) {
        let budget = Value::Array(limits).to_string();
        self.admin
            .execute(
                "UPDATE mintswarm.runners SET budget = $2::text::jsonb WHERE runner_id = $1",
                &[&runner, &budget],
            )
            .await
            .expect("the test database answers");
    }

    /// Asks for the budget of `project`, with runners live within `liveness`.
    async fn ask(&self, project: &str, liveness: Duration) -> Result<pb::Budget, Status> {
        ObserveService::new(
            PgItemDag::new(self.queue.pool().clone()),
            self.queue.clone(),
            RetrySettings::default(),
            ProjectAdmission::default(),
            GitHost::default(),
        )
        .with_liveness(liveness)
        .get_budget(Request::new(pb::GetBudgetRequest {
            project: project.to_owned(),
        }))
        .await
        .map(tonic::Response::into_inner)
    }

    async fn budget(&self) -> pb::Budget {
        self.ask(PROJECT, LEASE).await.expect("a budget")
    }

    /// The nickname stored for `runner`.
    async fn nickname(&self, runner: &str) -> Option<String> {
        self.admin
            .query_one(
                "SELECT account_nickname FROM mintswarm.runners WHERE runner_id = $1",
                &[&runner],
            )
            .await
            .expect("the test database answers")
            .get(0)
    }
}

/// The `Hello` of a worker runner with the harnesses `codex` and `claude` on `account`.
fn hello(account: Option<&str>) -> Hello {
    let harness = |id: &str| Harness {
        id: id.to_owned(),
        version: "2.0".to_owned(),
        ..Harness::default()
    };
    Hello {
        runner_version: "0.1.0".to_owned(),
        host: "host".to_owned(),
        harnesses: vec![harness("codex"), harness("claude")],
        account: account.unwrap_or_default().to_owned(),
        workers_total: 1,
        mode: RunnerMode::Worker.into(),
        ..Hello::default()
    }
}

/// The heartbeat limit `name`, with `used_percent` used.
fn limit(name: &str, used_percent: f64, resets_at: Option<Timestamp>) -> usage::Limit {
    usage::Limit {
        name: name.to_owned(),
        used_percent,
        resets_at,
        observed_at: None,
    }
}

/// The stored limit `name`, with `used_percent` used, a NaN stored as no number, and its reset
/// time as stored text.
fn stored(name: &str, used_percent: f64, resets_at: Option<&str>) -> Value {
    json!({
        "name": name,
        "used_percent": used_percent,
        "resets_at": resets_at,
        "observed_at": null,
    })
}

/// The stored limit `limit` measured at `observed_at`, as stored text.
fn measured(mut limit: Value, observed_at: &str) -> Value {
    limit["observed_at"] = json!(observed_at);
    limit
}

/// The nicknames of `budget`'s accounts, each with its runners.
fn accounts(budget: &pb::Budget) -> Vec<(&str, Vec<&str>)> {
    budget
        .accounts
        .iter()
        .map(|account| {
            let runners = account.reports.iter().map(|report| report.runner.as_str());
            (account.nickname.as_str(), runners.collect())
        })
        .collect()
}

/// A past, a future and an unreadable reset time, and a figure that is not a number beside good
/// ones: only its own part of the report is unset.
#[tokio::test]
async fn sql_reads_each_limit_of_a_report() {
    let plane = setup().await;
    plane.connect("r1", Some("work")).await;
    plane
        .store_budget(
            "r1",
            vec![
                stored("a", 90.0, Some(PAST)),
                stored("b", 41.5, Some(LATER)),
                stored("c", 30.0, Some("tomorrow")),
                stored("d", f64::NAN, Some(FUTURE)),
                stored("e", 0.0, None),
            ],
        )
        .await;
    let budget = plane.budget().await;
    assert_eq!(accounts(&budget), [("work", vec!["r1"])]);
    let account = &budget.accounts[0];
    let reported: Vec<_> = account.reports[0]
        .limits
        .iter()
        .map(|l| (l.name.as_str(), l.used_percent, l.resets_at, l.reset))
        .collect();
    assert_eq!(
        reported,
        [
            ("a", Some(90.0), Some(PAST_AT), true),
            ("b", Some(41.5), Some(LATER_AT), false),
            ("c", Some(30.0), None, false),
            ("d", None, Some(FUTURE_AT), false),
            ("e", Some(0.0), None, false),
        ]
    );
    let shown: Vec<_> = account
        .limits
        .iter()
        .map(|l| (l.name.as_str(), l.used_percent, l.resets_at))
        .collect();
    assert_eq!(
        shown,
        [
            ("a", None, Some(PAST_AT)),
            ("b", Some(41.5), Some(LATER_AT)),
            ("c", Some(30.0), None),
            ("d", None, Some(FUTURE_AT)),
            ("e", Some(0.0), None),
        ]
    );
    assert_eq!(account.reports[0].harnesses, ["claude", "codex"]);
}

/// The measurement time goes from the heartbeat to the account's limit and to the runner's own
/// report, even when it lies after the plane's clock. An absent or unreadable one, or a limit
/// stored without the key, is unset on its own.
#[tokio::test]
async fn the_measurement_time_is_read_back_from_a_report() {
    let plane = setup().await;
    plane.connect("r1", Some("work")).await;
    plane
        .store_budget(
            "r1",
            vec![
                measured(stored("a", 41.5, Some(LATER)), PAST),
                measured(stored("b", 30.0, Some(FUTURE)), LATER),
                measured(stored("c", 20.0, Some(FUTURE)), "this morning"),
                stored("d", 10.0, Some(FUTURE)),
                measured(stored("e", 90.0, Some(PAST)), PAST),
            ],
        )
        .await;
    plane.connect("r2", Some("old")).await;
    plane
        .admin
        .execute(
            "UPDATE mintswarm.runners SET budget = $2::text::jsonb WHERE runner_id = $1",
            &[
                &"r2",
                &r#"[{"name": "five_hour", "used_percent": 5, "resets_at": null}]"#,
            ],
        )
        .await
        .expect("the test database answers");
    let budget = plane.budget().await;
    let [old, work] = budget.accounts.as_slice() else {
        panic!("two accounts: {budget:?}");
    };
    let shown: Vec<_> = work
        .limits
        .iter()
        .map(|l| (l.name.as_str(), l.used_percent, l.observed_at))
        .collect();
    assert_eq!(
        shown,
        [
            ("a", Some(41.5), Some(PAST_AT)),
            ("b", Some(30.0), Some(LATER_AT)),
            ("c", Some(20.0), None),
            ("d", Some(10.0), None),
            ("e", None, None),
        ]
    );
    let reported: Vec<_> = work.reports[0]
        .limits
        .iter()
        .map(|l| (l.name.as_str(), l.observed_at))
        .collect();
    assert_eq!(
        reported,
        [
            ("a", Some(PAST_AT)),
            ("b", Some(LATER_AT)),
            ("c", None),
            ("d", None),
            ("e", Some(PAST_AT)),
        ]
    );
    assert_eq!(
        (old.limits[0].used_percent, old.limits[0].observed_at),
        (Some(5.0), None)
    );
    assert_eq!(old.reports[0].limits[0].observed_at, None);
}

/// Elements with no text name are left out, and a budget that is not an array has no limits.
#[tokio::test]
async fn a_budget_that_is_not_a_list_of_named_limits_is_still_read() {
    let plane = setup().await;
    plane.connect("r1", Some("a")).await;
    plane.connect("r2", Some("b")).await;
    for (runner, budget) in [
        (
            "r1",
            r#"[1, {"used_percent": 5}, {"name": 7}, {"name": "x", "used_percent": "9"}]"#,
        ),
        ("r2", "{}"),
    ] {
        plane
            .admin
            .execute(
                "UPDATE mintswarm.runners SET budget = $2::text::jsonb WHERE runner_id = $1",
                &[&runner, &budget],
            )
            .await
            .expect("the test database answers");
    }
    let budget = plane.budget().await;
    assert_eq!(
        budget.accounts[0].reports[0].limits,
        [pb::ReportedLimit {
            name: "x".to_owned(),
            ..pb::ReportedLimit::default()
        }]
    );
    assert!(budget.accounts[1].limits.is_empty());
    assert!(budget.accounts[1].reports[0].limits.is_empty());
}

/// The window the service is given decides whether a runner is live, and with it whether a
/// figure with no reset time and an unreadable throttle count.
#[tokio::test]
async fn a_runner_is_live_within_the_service_s_window() {
    let plane = setup().await;
    for runner in ["r1", "r2"] {
        plane.connect(runner, Some(runner)).await;
        plane
            .report(
                runner,
                vec![limit("five_hour", 60.0, None)],
                Some(UNWRITABLE),
            )
            .await;
    }
    plane
        .admin
        .execute(
            "UPDATE mintswarm.runners \
             SET last_seen = statement_timestamp() - interval '30 seconds' \
             WHERE runner_id = 'r2'",
            &[],
        )
        .await
        .expect("the test database answers");
    let state = |budget: &pb::Budget| -> Vec<(bool, Option<f64>, bool)> {
        budget
            .accounts
            .iter()
            .map(|account| {
                assert!(account.reports[0].throttled, "the report's own throttle");
                (
                    account.reports[0].live,
                    account.limits[0].used_percent,
                    account.throttled,
                )
            })
            .collect()
    };
    let short = plane
        .ask(PROJECT, Duration::from_secs(15))
        .await
        .expect("a budget");
    assert_eq!(
        state(&short),
        [(true, Some(60.0), true), (false, None, false)]
    );
    assert_eq!(
        state(&plane.budget().await),
        [(true, Some(60.0), true), (true, Some(60.0), true)]
    );
    let time = |at: &Option<Timestamp>| {
        SystemTime::try_from(at.expect("a time")).expect("a time in range")
    };
    let age = |account: &pb::AccountBudget| {
        time(&short.plane_time)
            .duration_since(time(&account.reports[0].last_seen))
            .expect("the runner was seen before the read")
    };
    assert!(age(&short.accounts[0]) < Duration::from_secs(15));
    assert!(age(&short.accounts[1]) >= Duration::from_secs(30));
}

/// A running throttle with its end, an expired one and an unreadable one, whose stored
/// `infinity` is never served.
#[tokio::test]
async fn a_throttle_is_served_while_it_is_in_force() {
    let plane = setup().await;
    for (runner, until) in [
        ("r1", Some(FUTURE_AT)),
        ("r2", Some(PAST_AT)),
        ("r3", Some(UNWRITABLE)),
        ("r4", None),
    ] {
        plane.connect(runner, None).await;
        plane.report(runner, vec![], until).await;
    }
    let budget = plane.budget().await;
    let throttles: Vec<_> = budget
        .accounts
        .iter()
        .map(|account| {
            let report = &account.reports[0];
            assert_eq!(
                (account.throttled, account.throttled_until),
                (report.throttled, report.throttled_until)
            );
            (
                report.runner.as_str(),
                report.throttled,
                report.throttled_until,
            )
        })
        .collect();
    assert_eq!(
        throttles,
        [
            ("r1", true, Some(FUTURE_AT)),
            ("r2", false, None),
            ("r3", true, None),
            ("r4", false, None),
        ]
    );
}

/// Two runners on one nickname are one account, unnamed runners stay apart, an empty nickname is
/// none, and another project's runner is left out, even on the same nickname.
#[tokio::test]
async fn runners_group_by_the_nickname_their_hello_names() {
    let plane = setup().await;
    plane.connect("r1", Some("work")).await;
    plane.connect("r2", None).await;
    plane.connect("r3", Some("work")).await;
    plane.connect("r4", Some("")).await;
    plane.register(OTHER_PROJECT, "r5").await;
    plane.hello("r5", Some("work")).await;
    assert_eq!(plane.nickname("r1").await.as_deref(), Some("work"));
    assert_eq!(plane.nickname("r4").await, None);
    assert_eq!(
        accounts(&plane.budget().await),
        [
            ("work", vec!["r1", "r3"]),
            ("", vec!["r2"]),
            ("", vec!["r4"]),
        ]
    );
    let other = plane.ask(OTHER_PROJECT, LEASE).await.expect("a budget");
    assert_eq!(accounts(&other), [("work", vec!["r5"])]);
}

/// The rows of design #1892, §4.4: no accounts without a connected runner that is not revoked,
/// an account with no limits, and a limit with no used share.
#[tokio::test]
async fn each_empty_part_of_the_answer_has_its_meaning() {
    let plane = setup().await;
    let empty = plane.budget().await;
    assert_eq!(empty.project, PROJECT);
    assert!(empty.plane_time.is_some());
    assert!(empty.accounts.is_empty(), "no runner");

    plane.register(PROJECT, "r1").await;
    assert!(
        plane.budget().await.accounts.is_empty(),
        "a registered runner that never connected"
    );

    plane.hello("r1", Some("work")).await;
    let connected = plane.budget().await;
    assert_eq!(accounts(&connected), [("work", vec!["r1"])]);
    assert!(connected.accounts[0].limits.is_empty(), "no limits yet");

    plane
        .report("r1", vec![limit("five_hour", 80.0, Some(PAST_AT))], None)
        .await;
    assert_eq!(
        plane.budget().await.accounts[0].limits,
        [pb::AccountLimit {
            name: "five_hour".to_owned(),
            used_percent: None,
            resets_at: Some(PAST_AT),
            observed_at: None,
        }]
    );

    let revoked = PgRegistry::new(plane.queue.pool().clone())
        .revoke_runner(&RunnerId("r1".to_owned()))
        .await
        .expect("the registry answers");
    assert!(revoked);
    assert!(
        plane.budget().await.accounts.is_empty(),
        "a project whose only runner is revoked"
    );

    let status = plane.ask("nowhere", LEASE).await.expect_err("no project");
    assert_eq!(status.code(), Code::NotFound);
    let reason = status
        .get_error_details()
        .error_info()
        .map(|info| info.reason.clone());
    assert_eq!(reason.as_deref(), Some("PROJECT_NOT_FOUND"));
}

/// A `Hello` with the same nickname keeps the figures; a changed one, to none included, clears
/// them and wakes the assigner, since they belong to the previous account.
#[tokio::test]
async fn a_changed_nickname_clears_the_figures() {
    let plane = setup().await;
    plane.connect("r1", None).await;
    let report = || plane.report("r1", vec![limit("five_hour", 80.0, None)], Some(FUTURE_AT));
    let figures = |budget: pb::Budget| {
        assert_eq!(budget.accounts.len(), 1);
        let account = &budget.accounts[0];
        (
            account.nickname.clone(),
            account.limits.len(),
            account.throttled,
        )
    };
    let mut stored = None;
    for next in [Some("work"), Some("home"), None, Some("work"), Some("")] {
        report().await;
        let same = plane.hello("r1", stored).await;
        assert!(!same.notified, "the nickname is still {stored:?}");
        assert_eq!(
            figures(plane.budget().await),
            (stored.unwrap_or_default().to_owned(), 1, true),
            "the nickname is still {stored:?}"
        );
        let changed = plane.hello("r1", next).await;
        assert!(changed.notified, "{stored:?} to {next:?}");
        assert_eq!(
            figures(plane.budget().await),
            (next.unwrap_or_default().to_owned(), 0, false),
            "{stored:?} to {next:?}"
        );
        stored = next;
    }
}
