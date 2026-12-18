//! `GetBudget` (design #1892, §4): what is left of the harness accounts a project's runners use,
//! as the runners last reported it.
//!
//! The store judges everything that depends on the clock: whether a runner is live, whether its
//! throttle is in force and whether a limit has reset. [`budget`] is a pure function over those
//! rows:
//!
//! - Runners that name the same account nickname are one account. A runner that names none is an
//!   account of its own, since two unnamed runners may use different accounts. Named accounts
//!   come first, by nickname, then the unnamed ones by runner id; reports go by runner id and
//!   limits by name, all bytewise.
//! - A figure counts when it is known and has not reset. One with no readable reset time counts
//!   only while its runner is live, since no reset time ends it. An account's limit shows the
//!   highest figure that counts, with the reset and measurement times of the same report. On a
//!   tie it is the figure with the latest reset time, then the newest measurement; no time is
//!   before any time. When none counts, the share and the measurement time are unknown and the
//!   reset time is the latest reported.
//! - The measurement time is the runner's, served as reported, even when it lies after the
//!   plane's clock. Beyond that tie it decides nothing.
//! - An account is throttled while one of its reports' throttles is in force. One with no known
//!   end counts only while its runner is live, and then leaves the account's end unknown;
//!   otherwise the end is the latest of those that count.

use std::collections::BTreeMap;
use std::time::SystemTime;

use mintswarm_domain::ids::ProjectId;
use mintswarm_proto::control::v1 as pb;
use tonic::{Request, Response, Status};

use super::{ObserveService, jobs_error, project_not_found, timestamp};
use crate::item_dag::ItemDag;
use crate::queue::{BudgetLimit, BudgetRow, JobReads, ListedBudget};

impl<D: ItemDag, Q: JobReads> ObserveService<D, Q> {
    /// `GetBudget`: the project's accounts with their limits, throttles and runners' reports.
    pub async fn get_budget(
        &self,
        request: Request<pb::GetBudgetRequest>,
    ) -> Result<Response<pb::Budget>, Status> {
        let project = ProjectId(request.into_inner().project);
        let listed = self
            .jobs
            .budget(&project, self.liveness)
            .await
            .map_err(jobs_error)?;
        if !listed.known {
            return Err(project_not_found(&project));
        }
        Ok(Response::new(budget(project, &listed)))
    }
}

/// The budget of `project` from what its runners reported.
fn budget(project: ProjectId, listed: &ListedBudget) -> pb::Budget {
    let mut rows: Vec<&BudgetRow> = listed.rows.iter().collect();
    rows.sort_by(|a, b| a.runner.0.cmp(&b.runner.0));
    let mut named: BTreeMap<&str, Vec<&BudgetRow>> = BTreeMap::new();
    let mut unnamed = Vec::new();
    for row in rows {
        match &row.account {
            Some(nickname) => named.entry(nickname).or_default().push(row),
            None => unnamed.push(account("", &[row])),
        }
    }
    let mut accounts: Vec<pb::AccountBudget> = named
        .iter()
        .map(|(nickname, reports)| account(nickname, reports))
        .collect();
    accounts.append(&mut unnamed);
    pb::Budget {
        project: project.0,
        plane_time: Some(timestamp(listed.now)),
        accounts,
    }
}

/// The account `nickname` from its runners' reports, which are in the order of their ids.
fn account(nickname: &str, reports: &[&BudgetRow]) -> pb::AccountBudget {
    let mut figures: BTreeMap<&str, Vec<Figure<'_>>> = BTreeMap::new();
    for report in reports {
        for limit in &report.limits {
            figures
                .entry(&limit.name)
                .or_default()
                .push(Figure { report, limit });
        }
    }
    let ends: Vec<Option<SystemTime>> = reports
        .iter()
        .filter(|report| report.throttled && (report.throttled_until.is_some() || report.live))
        .map(|report| report.throttled_until)
        .collect();
    pb::AccountBudget {
        nickname: nickname.to_owned(),
        limits: figures
            .iter()
            .map(|(name, figures)| account_limit(name, figures))
            .collect(),
        throttled: !ends.is_empty(),
        // `None` when one of them has no known end.
        throttled_until: ends
            .into_iter()
            .collect::<Option<Vec<_>>>()
            .and_then(|ends| ends.into_iter().max())
            .map(timestamp),
        reports: reports.iter().map(|report| report_proto(report)).collect(),
    }
}

/// One report's figure for a limit, with the report it comes from.
#[derive(Clone, Copy)]
struct Figure<'a> {
    report: &'a BudgetRow,
    limit: &'a BudgetLimit,
}

impl Figure<'_> {
    /// The share used, when the figure counts for its account.
    fn counted(&self) -> Option<f64> {
        let ends = self.limit.resets_at.is_some() || self.report.live;
        self.limit
            .used_percent
            .filter(|_| !self.limit.reset && ends)
    }
}

/// The account's limit `name` from every report's figure for it.
fn account_limit(name: &str, figures: &[Figure<'_>]) -> pb::AccountLimit {
    let highest = figures
        .iter()
        .filter_map(|figure| figure.counted().map(|used| (used, figure)))
        .max_by(|(a, left), (b, right)| {
            a.total_cmp(b)
                .then_with(|| left.limit.resets_at.cmp(&right.limit.resets_at))
                .then_with(|| left.limit.observed_at.cmp(&right.limit.observed_at))
        });
    let (used_percent, resets_at, observed_at) = match highest {
        Some((used, figure)) => (Some(used), figure.limit.resets_at, figure.limit.observed_at),
        None => (
            None,
            figures
                .iter()
                .filter_map(|figure| figure.limit.resets_at)
                .max(),
            None,
        ),
    };
    pb::AccountLimit {
        name: name.to_owned(),
        used_percent,
        resets_at: resets_at.map(timestamp),
        observed_at: observed_at.map(timestamp),
    }
}

/// One runner's report as it is served.
fn report_proto(row: &BudgetRow) -> pb::AccountReport {
    let mut harnesses = row.harnesses.clone();
    harnesses.sort_unstable();
    let mut limits: Vec<&BudgetLimit> = row.limits.iter().collect();
    limits.sort_by(|a, b| a.name.cmp(&b.name));
    pb::AccountReport {
        runner: row.runner.0.clone(),
        harnesses,
        live: row.live,
        last_seen: Some(timestamp(row.last_seen)),
        limits: limits
            .into_iter()
            .map(|limit| pb::ReportedLimit {
                name: limit.name.clone(),
                used_percent: limit.used_percent,
                resets_at: limit.resets_at.map(timestamp),
                reset: limit.reset,
                observed_at: limit.observed_at.map(timestamp),
            })
            .collect(),
        throttled: row.throttled,
        throttled_until: row.throttled_until.map(timestamp),
    }
}
