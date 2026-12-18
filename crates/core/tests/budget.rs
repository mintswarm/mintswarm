//! `ObserveService.GetBudget`'s grouping (design #1892, §4.2 and §4.3) over a store that serves
//! ready-made rows: the order of accounts, reports and limits, unnamed runners kept apart, which
//! figures count for an account, the account's throttle, and an unknown project. What SQL decides
//! is in `budget_pg.rs`.

#![cfg(test)]

use std::time::{Duration, SystemTime};

use mintswarm_core::item_dag::MemoryItemDag;
use mintswarm_core::observe::{ERROR_DOMAIN, ObserveService};
use mintswarm_core::queue::{
    BudgetLimit, BudgetRow, DirectiveQuery, JobReads, JobSelect, ListedBudget, ListedDirectives,
    ListedJobs, ListedRuns, PgJobQueueError, RunQuery,
};
use mintswarm_core::testing::item_dag::{PROJECT, project_view};
use mintswarm_core::watch::ProjectAdmission;
use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{ProjectId, RunnerId};
use mintswarm_proto::control::v1 as pb;
use mintswarm_proto::job::queue::RetrySettings;
use mintswarm_proto::prost_types::Timestamp;
use tonic::{Code, Request, Status};
use tonic_types::StatusExt;

/// The store's clock, in seconds since the Unix epoch.
const NOW: u64 = 10_000;

/// The liveness window the service is given.
const LIVENESS: Duration = Duration::from_secs(17);

fn at(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(seconds)
}

fn stamp(seconds: u64) -> Option<Timestamp> {
    Some(Timestamp::from(at(seconds)))
}

/// A store that knows [`PROJECT`] and serves its budget rows; no other read is asked of it.
struct FakeBudget(Vec<BudgetRow>);

impl JobReads for FakeBudget {
    async fn jobs(&self, _select: &JobSelect) -> Result<ListedJobs, PgJobQueueError> {
        unreachable!("GetBudget reads no jobs")
    }

    async fn budget(
        &self,
        project: &ProjectId,
        liveness: Duration,
    ) -> Result<ListedBudget, PgJobQueueError> {
        assert_eq!(liveness, LIVENESS, "the service's own window");
        let known = project.0 == PROJECT;
        Ok(ListedBudget {
            known,
            now: at(NOW),
            rows: if known { self.0.clone() } else { Vec::new() },
        })
    }

    async fn stage_runs(&self, _query: &RunQuery) -> Result<ListedRuns, PgJobQueueError> {
        unreachable!("GetBudget reads no stage runs")
    }

    async fn directives(
        &self,
        _query: &DirectiveQuery,
    ) -> Result<ListedDirectives, PgJobQueueError> {
        unreachable!("GetBudget reads no directives")
    }
}

async fn ask(rows: Vec<BudgetRow>, project: &str) -> Result<pb::Budget, Status> {
    ObserveService::new(
        MemoryItemDag::new().with_project(project_view()),
        FakeBudget(rows),
        RetrySettings::default(),
        ProjectAdmission::default(),
        GitHost::default(),
    )
    .with_liveness(LIVENESS)
    .get_budget(Request::new(pb::GetBudgetRequest {
        project: project.to_owned(),
    }))
    .await
    .map(tonic::Response::into_inner)
}

async fn budget(rows: Vec<BudgetRow>) -> pb::Budget {
    ask(rows, PROJECT).await.expect("a budget")
}

/// The one account of `rows`.
async fn one_account(rows: Vec<BudgetRow>) -> pb::AccountBudget {
    let mut accounts = budget(rows).await.accounts;
    assert_eq!(accounts.len(), 1, "{accounts:?}");
    accounts.remove(0)
}

/// The one limit of the one account of `rows`, as its used share and reset time.
async fn one_limit(rows: Vec<BudgetRow>) -> (Option<f64>, Option<Timestamp>) {
    let limits = one_account(rows).await.limits;
    assert_eq!(limits.len(), 1, "{limits:?}");
    (limits[0].used_percent, limits[0].resets_at)
}

/// A live runner on the account `nickname`, with no limits and no throttle.
fn live(runner: &str, nickname: &str, limits: Vec<BudgetLimit>) -> BudgetRow {
    BudgetRow {
        runner: RunnerId(runner.to_owned()),
        account: (!nickname.is_empty()).then(|| nickname.to_owned()),
        harnesses: vec!["claude".to_owned()],
        live: true,
        last_seen: at(NOW - 5),
        throttled: false,
        throttled_until: None,
        limits,
    }
}

/// [`live`], but no longer live.
fn gone(runner: &str, nickname: &str, limits: Vec<BudgetLimit>) -> BudgetRow {
    BudgetRow {
        live: false,
        ..live(runner, nickname, limits)
    }
}

/// `row` throttled until `until`, or open-endedly.
fn throttled(row: BudgetRow, until: Option<u64>) -> BudgetRow {
    BudgetRow {
        throttled: true,
        throttled_until: until.map(at),
        ..row
    }
}

/// The figure `used` of the limit `name`, reset when `resets_at` is not after [`NOW`], as the
/// store judges it.
fn limit(name: &str, used: Option<f64>, resets_at: Option<u64>) -> BudgetLimit {
    BudgetLimit {
        name: name.to_owned(),
        used_percent: used,
        resets_at: resets_at.map(at),
        reset: resets_at.is_some_and(|resets_at| resets_at <= NOW),
        observed_at: None,
    }
}

/// `limit` measured at `observed_at`.
fn measured(limit: BudgetLimit, observed_at: u64) -> BudgetLimit {
    BudgetLimit {
        observed_at: Some(at(observed_at)),
        ..limit
    }
}

#[tokio::test]
async fn accounts_reports_and_limits_are_in_bytewise_order() {
    let budget = budget(vec![
        live("r5", "", vec![]),
        live("r4", "b", vec![]),
        live(
            "r3",
            "a",
            vec![
                limit("seven_day", Some(1.0), Some(NOW + 9)),
                limit("Five", Some(2.0), Some(NOW + 9)),
                limit("five_hour", Some(3.0), Some(NOW + 9)),
            ],
        ),
        live("R9", "a", vec![limit("opus", Some(4.0), Some(NOW + 9))]),
        live("r2", "", vec![]),
        live("r1", "B", vec![]),
    ])
    .await;
    assert_eq!(budget.project, PROJECT);
    assert_eq!(budget.plane_time, stamp(NOW));
    let order: Vec<(&str, Vec<&str>)> = budget
        .accounts
        .iter()
        .map(|account| {
            let runners = account.reports.iter().map(|report| report.runner.as_str());
            (account.nickname.as_str(), runners.collect())
        })
        .collect();
    assert_eq!(
        order,
        [
            ("B", vec!["r1"]),
            ("a", vec!["R9", "r3"]),
            ("b", vec!["r4"]),
            ("", vec!["r2"]),
            ("", vec!["r5"]),
        ],
        "named accounts first, and each unnamed runner on its own"
    );
    let a = &budget.accounts[1];
    let limits: Vec<&str> = a.limits.iter().map(|limit| limit.name.as_str()).collect();
    assert_eq!(limits, ["Five", "five_hour", "opus", "seven_day"]);
    let reported: Vec<&str> = a.reports[1]
        .limits
        .iter()
        .map(|limit| limit.name.as_str())
        .collect();
    assert_eq!(reported, ["Five", "five_hour", "seven_day"]);
}

#[tokio::test]
async fn a_report_serves_the_runner_as_it_is_stored() {
    let row = BudgetRow {
        harnesses: vec!["codex".to_owned(), "claude".to_owned()],
        ..throttled(
            gone(
                "r1",
                "work",
                vec![
                    measured(limit("five_hour", Some(80.0), Some(NOW - 1)), NOW + 7),
                    limit("seven_day", None, None),
                ],
            ),
            Some(NOW + 60),
        )
    };
    assert_eq!(
        one_account(vec![row]).await.reports,
        [pb::AccountReport {
            runner: "r1".to_owned(),
            harnesses: vec!["claude".to_owned(), "codex".to_owned()],
            live: false,
            last_seen: stamp(NOW - 5),
            limits: vec![
                pb::ReportedLimit {
                    name: "five_hour".to_owned(),
                    used_percent: Some(80.0),
                    resets_at: stamp(NOW - 1),
                    reset: true,
                    observed_at: stamp(NOW + 7),
                },
                pb::ReportedLimit {
                    name: "seven_day".to_owned(),
                    used_percent: None,
                    resets_at: None,
                    reset: false,
                    observed_at: None,
                },
            ],
            throttled: true,
            throttled_until: stamp(NOW + 60),
        }]
    );
}

/// The highest figure wins with the reset time of its own report, not the latest one; on a tie
/// the latest time wins, over none too.
#[tokio::test]
async fn a_limit_shows_the_highest_figure_with_its_own_reset_time() {
    let figure = |used, resets_at| vec![limit("five_hour", Some(used), resets_at)];
    assert_eq!(
        one_limit(vec![
            live("r1", "a", figure(40.0, Some(NOW + 90))),
            gone("r2", "a", figure(70.0, Some(NOW + 30))),
            live("r3", "a", figure(0.0, Some(NOW + 60))),
        ])
        .await,
        (Some(70.0), stamp(NOW + 30))
    );
    assert_eq!(
        one_limit(vec![
            live("r1", "a", figure(70.0, Some(NOW + 30))),
            live("r2", "a", figure(70.0, Some(NOW + 50))),
            live("r3", "a", figure(70.0, Some(NOW + 40))),
            live("r4", "a", figure(70.0, None)),
        ])
        .await,
        (Some(70.0), stamp(NOW + 50))
    );
    assert_eq!(
        one_limit(vec![live("r1", "a", figure(0.0, Some(NOW + 30)))]).await,
        (Some(0.0), stamp(NOW + 30)),
        "a reported 0 % is a figure"
    );
}

/// The account's measurement time is that of the figure shown: the highest one, then the latest
/// reset time, then the newest measurement, where a known time beats none. It is served even when
/// it lies after the plane's clock.
#[tokio::test]
async fn a_limit_shows_when_its_own_figure_was_measured() {
    let figure = |used, resets_at, observed_at: Option<u64>| {
        let limit = limit("five_hour", Some(used), Some(resets_at));
        vec![match observed_at {
            Some(observed_at) => measured(limit, observed_at),
            None => limit,
        }]
    };
    for (what, rows, expected) in [
        (
            "the highest figure, though an older one",
            vec![
                live("r1", "a", figure(40.0, NOW + 90, Some(NOW - 1))),
                live("r2", "a", figure(70.0, NOW + 30, Some(NOW - 900))),
            ],
            stamp(NOW - 900),
        ),
        (
            "the latest reset time among equal figures, though an older one",
            vec![
                live("r1", "a", figure(70.0, NOW + 90, Some(NOW - 900))),
                live("r2", "a", figure(70.0, NOW + 30, Some(NOW - 1))),
            ],
            stamp(NOW - 900),
        ),
        (
            "the newest measurement among equal figures and reset times",
            vec![
                live("r1", "a", figure(70.0, NOW + 30, Some(NOW - 50))),
                live("r2", "a", figure(70.0, NOW + 30, Some(NOW + 20))),
                live("r3", "a", figure(70.0, NOW + 30, Some(NOW - 10))),
                live("r4", "a", figure(70.0, NOW + 30, None)),
            ],
            stamp(NOW + 20),
        ),
        (
            "the shown figure's own unknown time, not another report's",
            vec![
                live("r1", "a", figure(40.0, NOW + 30, Some(NOW - 1))),
                live("r2", "a", figure(70.0, NOW + 30, None)),
            ],
            None,
        ),
        (
            "no figure that counts",
            vec![live("r1", "a", figure(70.0, NOW - 1, Some(NOW - 5)))],
            None,
        ),
    ] {
        let account = one_account(rows).await;
        assert_eq!(account.limits[0].observed_at, expected, "{what}");
    }
}

#[tokio::test]
async fn a_reset_or_unknown_figure_does_not_count() {
    assert_eq!(
        one_limit(vec![
            live(
                "r1",
                "a",
                vec![limit("five_hour", Some(99.0), Some(NOW - 1))]
            ),
            live("r2", "a", vec![limit("five_hour", None, Some(NOW + 90))]),
            live(
                "r3",
                "a",
                vec![limit("five_hour", Some(10.0), Some(NOW + 30))]
            ),
        ])
        .await,
        (Some(10.0), stamp(NOW + 30))
    );
}

#[tokio::test]
async fn a_figure_with_no_reset_time_counts_only_from_a_live_runner() {
    let open = || vec![limit("five_hour", Some(60.0), None)];
    assert_eq!(
        one_limit(vec![live("r1", "a", open())]).await,
        (Some(60.0), None)
    );
    assert_eq!(
        one_limit(vec![gone("r1", "a", open())]).await,
        (None, None),
        "the limit is listed, its use is not known"
    );
}

#[tokio::test]
async fn when_no_figure_counts_the_latest_reset_time_is_given() {
    assert_eq!(
        one_limit(vec![
            live(
                "r1",
                "a",
                vec![limit("five_hour", Some(99.0), Some(NOW - 50))]
            ),
            live(
                "r2",
                "a",
                vec![limit("five_hour", Some(20.0), Some(NOW - 10))]
            ),
            gone("r3", "a", vec![limit("five_hour", Some(60.0), None)]),
        ])
        .await,
        (None, stamp(NOW - 10))
    );
}

/// The account's throttle for each mix of reports: whether one is in force, and its end.
#[tokio::test]
async fn an_account_is_throttled_by_the_throttles_that_count() {
    let finite = |runner, seconds| throttled(live(runner, "a", vec![]), Some(NOW + seconds));
    let gone_finite = |runner, seconds| throttled(gone(runner, "a", vec![]), Some(NOW + seconds));
    let open = |runner| throttled(live(runner, "a", vec![]), None);
    let gone_open = |runner| throttled(gone(runner, "a", vec![]), None);
    for (what, rows, expected) in [
        ("none", vec![live("r1", "a", vec![])], (false, None)),
        (
            "the latest of two finite ends",
            vec![finite("r1", 60), finite("r2", 30), live("r3", "a", vec![])],
            (true, stamp(NOW + 60)),
        ),
        (
            "a finite one from a gone runner",
            vec![gone_finite("r1", 60)],
            (true, stamp(NOW + 60)),
        ),
        (
            "an open-ended one from a live runner",
            vec![open("r1")],
            (true, None),
        ),
        (
            "an open-ended one from a gone runner",
            vec![gone_open("r1")],
            (false, None),
        ),
        (
            "a finite one beside a live runner's open-ended one",
            vec![finite("r1", 60), open("r2")],
            (true, None),
        ),
        (
            "a finite one beside a gone runner's open-ended one",
            vec![finite("r1", 60), gone_open("r2")],
            (true, stamp(NOW + 60)),
        ),
    ] {
        let account = one_account(rows).await;
        assert_eq!(
            (account.throttled, account.throttled_until),
            expected,
            "{what}"
        );
    }
}

#[tokio::test]
async fn an_unknown_project_is_not_found() {
    let status = ask(vec![], "nowhere").await.expect_err("no such project");
    assert_eq!(status.code(), Code::NotFound);
    let info = status
        .get_error_details()
        .error_info()
        .cloned()
        .expect("an ErrorInfo");
    assert_eq!(
        (info.reason.as_str(), info.domain.as_str()),
        ("PROJECT_NOT_FOUND", ERROR_DOMAIN)
    );
    assert_eq!(info.metadata["project"], "nowhere");
}
