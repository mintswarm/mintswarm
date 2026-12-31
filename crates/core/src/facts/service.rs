//! [`FactsServiceImpl`], the RPCs of `mintswarm.facts.v1.FactsService` over the facts table, the
//! totals table and the telemetry sink: the fact feed's `ListFacts`, `GetReport`, the report
//! `tool metrics report` prints, and `GetTotals`, the totals snapshot.
//!
//! - **Cursor.** A page's `next` is its last row's feed id as hyphenated UUID text, and `after`
//!   on an empty page. An `after` that does not parse as a UUID is `INVALID_ARGUMENT`
//!   `CURSOR_INVALID`; any text that parses is a position in the feed.
//! - **Limit.** Zero reads as [`PAGE_SIZE_DEFAULT`], a larger limit is capped at
//!   [`PAGE_SIZE_MAX`], and a negative one is `INVALID_ARGUMENT` `LIMIT_INVALID`.
//! - **Failures.** No connection, a closed one or no answer in time is `UNAVAILABLE`
//!   `DATABASE_UNAVAILABLE`; any other failure, a stored row or runner sample that does not
//!   decode included, is `INTERNAL` `DATABASE_FAILED`. This holds alike for the facts table, the
//!   totals table and the telemetry sink. Each failure is logged.
//! - **Sessions.** With [`FactsServiceImpl::with_sessions`], every RPC calls the session check
//!   first while at least one login provider is served at the time of the call.
//! - **Report.** `GetReport` reads every row in feed order through [`PgFacts::every`], decodes
//!   each with [`otlp::decode_bytes`], and folds, reports and renders them with
//!   `rules::metrics`'s `fold`, `report` and `render`, so it computes no figure itself. Before any
//!   read it refuses, with `INVALID_ARGUMENT`, a window that does not parse as the tool reads it
//!   (`WINDOW_INVALID`), an unspecified or unknown grouping (`GROUPING_INVALID`) or format
//!   (`FORMAT_INVALID`), and an `at` before the Unix epoch (`AT_INVALID`).
//! - **Clock.** The report's ages count at the request's `at`, in whole seconds, or, when it is
//!   unset, at the service's clock: `SystemTime::now` unless [`FactsServiceImpl::with_clock`]
//!   sets another. A clock before the Unix epoch is logged and answered `INTERNAL`
//!   `CLOCK_INVALID`.
//! - **Totals.** `GetTotals`, after the session check, reads every live instance's series through
//!   [`PgTotals::read`], paired with [`HISTOGRAMS`], and every stored runner sample through
//!   [`TelemetrySink::read`], and answers the totals snapshot [`otlp::totals_snapshot`] builds:
//!   one resource per live instance, by id, then every sample's resources as the runner sent
//!   them, newest first. Every value comes from the database, so every instance reading the
//!   same rows answers the same bytes. A stored histogram the read cannot pair is logged and
//!   left out.
//!
//! The rows' bytes go to [`otlp::list_facts_page`], [`otlp::decode_bytes`] and
//! [`otlp::totals_snapshot`], and the totals as plain values, so this module names no OTLP type.

use std::str::FromStr as _;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use mintswarm_proto::facts::v1::facts_service_server::FactsService;
use mintswarm_proto::facts::v1::{
    FactsReportFormat, FactsReportGrouping, GetReportRequest, GetReportResponse, GetTotalsRequest,
    GetTotalsResponse, ListFactsRequest, ListFactsResponse,
};
use mintswarm_proto::otlp;
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_rules::metrics::render::{Format, render};
use mintswarm_rules::metrics::{By, Window, fold, report};
use tonic::{Code, Request, Response, Status};
use uuid::Uuid;

use super::plane::PLANE_SERVICE_NAME;
use super::{PgFacts, PgFactsError, StoredFact};
use crate::auth_service::SessionCheck;
use crate::observe::{PAGE_SIZE_DEFAULT, PAGE_SIZE_MAX, error};
use crate::telemetry_sink::{TelemetrySink, TelemetrySinkError};
use crate::totals::{HISTOGRAMS, InstanceTotals, PgTotals, PgTotalsError, SeriesValue};

/// The fact feed's `FactsService` over a [`PgFacts`] store, the totals table ([`PgTotals`]) and
/// the telemetry sink ([`TelemetrySink`]).
#[derive(Clone, Debug)]
pub struct FactsServiceImpl {
    store: PgFacts,
    totals: PgTotals,
    telemetry: Arc<dyn TelemetrySink>,
    sessions: Option<SessionCheck>,
    /// The time a report without `at` is rendered at.
    clock: fn() -> SystemTime,
}

impl FactsServiceImpl {
    /// The service over the facts `store`, the `totals` table and the `telemetry` sink, answering
    /// without a session.
    pub fn new(store: PgFacts, totals: PgTotals, telemetry: Arc<dyn TelemetrySink>) -> Self {
        Self {
            store,
            totals,
            telemetry,
            sessions: None,
            clock: SystemTime::now,
        }
    }

    /// The service whose reports without `at` are rendered at the time `clock` gives.
    #[must_use]
    pub fn with_clock(mut self, clock: fn() -> SystemTime) -> Self {
        self.clock = clock;
        self
    }

    /// The service requiring a session through `check` on every RPC called while at least one
    /// login provider is served at the time of the call: a refused session is
    /// `UNAUTHENTICATED`, before the request is read.
    #[must_use]
    pub fn with_sessions(mut self, check: SessionCheck) -> Self {
        self.sessions = Some(check);
        self
    }

    /// Checks the session of `request`, when the service requires one now: it holds a check
    /// and a login provider is served.
    async fn authenticate<T>(&self, request: &Request<T>) -> Result<(), Status> {
        if let Some(check) = &self.sessions
            && check.serves_providers()
        {
            check.authenticate(request.metadata()).await?;
        }
        Ok(())
    }
}

/// The feed id `text` reads after: `None` for empty text, and `INVALID_ARGUMENT`
/// `CURSOR_INVALID` for text that does not parse as a UUID.
pub(crate) fn after(text: &str) -> Result<Option<Uuid>, Status> {
    if text.is_empty() {
        return Ok(None);
    }
    Uuid::try_parse(text).map(Some).map_err(|_| {
        error(
            Code::InvalidArgument,
            "CURSOR_INVALID",
            "the cursor is not one the feed gave",
            &[],
        )
    })
}

/// The number of rows a `limit` asks for: [`PAGE_SIZE_DEFAULT`] for zero, at most
/// [`PAGE_SIZE_MAX`], and `INVALID_ARGUMENT` `LIMIT_INVALID` for a negative one.
pub(crate) fn limit(limit: i32) -> Result<u32, Status> {
    let rows = match usize::try_from(limit) {
        Ok(0) => PAGE_SIZE_DEFAULT,
        Ok(rows) => rows.min(PAGE_SIZE_MAX),
        Err(_) => {
            return Err(error(
                Code::InvalidArgument,
                "LIMIT_INVALID",
                "the limit is negative",
                &[],
            ));
        }
    };
    Ok(u32::try_from(rows).unwrap_or(u32::MAX))
}

/// The report window `text` names, as `tool metrics report` reads its `--window`, and
/// `INVALID_ARGUMENT` `WINDOW_INVALID` for text it refuses.
pub(crate) fn window(text: &str) -> Result<Window, Status> {
    Window::from_str(text).map_err(|_| {
        error(
            Code::InvalidArgument,
            "WINDOW_INVALID",
            "the window is not FROM..TO of two dates YYYY-MM-DD, FROM before TO",
            &[],
        )
    })
}

/// The grouping `value` names, and `INVALID_ARGUMENT` `GROUPING_INVALID` for an unspecified or
/// unknown one.
pub(crate) fn grouping(value: i32) -> Result<By, Status> {
    match FactsReportGrouping::try_from(value) {
        Ok(FactsReportGrouping::Item) => Ok(By::Item),
        Ok(FactsReportGrouping::Stage) => Ok(By::Stage),
        Ok(FactsReportGrouping::Week) => Ok(By::Week),
        Ok(FactsReportGrouping::Unspecified) | Err(_) => Err(error(
            Code::InvalidArgument,
            "GROUPING_INVALID",
            "the grouping is unspecified or unknown",
            &[],
        )),
    }
}

/// The format `value` names, and `INVALID_ARGUMENT` `FORMAT_INVALID` for an unspecified or
/// unknown one.
pub(crate) fn format(value: i32) -> Result<Format, Status> {
    match FactsReportFormat::try_from(value) {
        Ok(FactsReportFormat::Markdown) => Ok(Format::Markdown),
        Ok(FactsReportFormat::JsonLines) => Ok(Format::Jsonl),
        Ok(FactsReportFormat::Csv) => Ok(Format::Csv),
        Ok(FactsReportFormat::Unspecified) | Err(_) => Err(error(
            Code::InvalidArgument,
            "FORMAT_INVALID",
            "the format is unspecified or unknown",
            &[],
        )),
    }
}

/// The seconds since the Unix epoch a report is rendered at: `at`'s whole seconds, its nanos
/// dropped, or `now`'s when `at` is unset. An `at` before the epoch is `INVALID_ARGUMENT`
/// `AT_INVALID`; a `now` before it is logged and `INTERNAL` `CLOCK_INVALID`.
pub(crate) fn at_seconds(at: Option<&Timestamp>, now: SystemTime) -> Result<u64, Status> {
    match at {
        Some(at) => u64::try_from(at.seconds).map_err(|_| {
            error(
                Code::InvalidArgument,
                "AT_INVALID",
                "the time is before the Unix epoch",
                &[],
            )
        }),
        None => now
            .duration_since(UNIX_EPOCH)
            .map(|since| since.as_secs())
            .map_err(|_| {
                tracing::warn!("the plane's clock reads before the Unix epoch");
                error(
                    Code::Internal,
                    "CLOCK_INVALID",
                    "the plane's clock reads before the Unix epoch",
                    &[],
                )
            }),
    }
}

/// The page's `next`: the last row's feed id as hyphenated text, or `after` as it was sent when
/// there is no row.
pub(crate) fn next(after: &str, rows: &[StoredFact]) -> String {
    match rows.last() {
        Some(row) => row.feed_id.hyphenated().to_string(),
        None => after.to_owned(),
    }
}

/// The status of a store failure, logged: `UNAVAILABLE` `DATABASE_UNAVAILABLE` when no connection
/// could be had, it closed or the database did not answer in time, and `INTERNAL`
/// `DATABASE_FAILED` for any other.
pub(crate) fn store_status(failure: PgFactsError) -> Status {
    tracing::warn!(error = %failure, "a fact feed read failed");
    let unreachable = match &failure {
        PgFactsError::Pool(_) | PgFactsError::Unanswered(_) => true,
        PgFactsError::Query(error) => error.is_closed(),
        _ => false,
    };
    unreachable_or_failed(unreachable)
}

/// The status of a totals table failure, logged, as [`store_status`] gives a facts store's.
pub(crate) fn totals_status(failure: PgTotalsError) -> Status {
    tracing::warn!(error = %failure, "a totals read failed");
    let unreachable = match &failure {
        PgTotalsError::Pool(_) | PgTotalsError::Unanswered(_) => true,
        PgTotalsError::Query(error) => error.is_closed(),
        _ => false,
    };
    unreachable_or_failed(unreachable)
}

/// The status of a telemetry sink failure, logged, as [`store_status`] gives a facts store's.
pub(crate) fn sink_status(failure: TelemetrySinkError) -> Status {
    tracing::warn!(error = %failure, "a telemetry sink read failed");
    let unreachable = match &failure {
        TelemetrySinkError::Pool(_) | TelemetrySinkError::Unanswered(_) => true,
        TelemetrySinkError::Postgres(error) => error.is_closed(),
    };
    unreachable_or_failed(unreachable)
}

/// `UNAVAILABLE` `DATABASE_UNAVAILABLE` when `unreachable`, else `INTERNAL` `DATABASE_FAILED`.
fn unreachable_or_failed(unreachable: bool) -> Status {
    if unreachable {
        error(
            Code::Unavailable,
            "DATABASE_UNAVAILABLE",
            "the database is unreachable",
            &[],
        )
    } else {
        failed()
    }
}

/// `instance` as the snapshot builder's plain input, its id as hyphenated UUID text.
fn totals_instance(instance: InstanceTotals) -> otlp::TotalsInstance {
    otlp::TotalsInstance {
        id: instance.instance.id.hyphenated().to_string(),
        started: instance.instance.started,
        flushed: instance.flushed,
        series: instance
            .series
            .into_iter()
            .map(|series| otlp::TotalsSeries {
                name: series.name,
                labels: series.labels,
                value: match series.value {
                    SeriesValue::Counter(value) => otlp::TotalsValue::Counter(value),
                    SeriesValue::Histogram {
                        bounds,
                        counts,
                        sum,
                    } => otlp::TotalsValue::Histogram {
                        bounds: bounds.to_vec(),
                        counts,
                        sum,
                    },
                },
            })
            .collect(),
    }
}

/// `INTERNAL` `DATABASE_FAILED`.
fn failed() -> Status {
    error(Code::Internal, "DATABASE_FAILED", "the read failed", &[])
}

#[tonic::async_trait]
impl FactsService for FactsServiceImpl {
    async fn list_facts(
        &self,
        request: Request<ListFactsRequest>,
    ) -> Result<Response<ListFactsResponse>, Status> {
        self.authenticate(&request).await?;
        let request = request.into_inner();
        let from = after(&request.after)?;
        let rows = limit(request.limit)?;
        let page = self.store.page(from, rows).await.map_err(store_status)?;
        let next = next(&request.after, &page);
        let response = otlp::list_facts_page(
            page.iter().map(|row| (row.signal, row.bytes.as_slice())),
            next,
        )
        .map_err(|failure| {
            tracing::warn!(error = %failure, "a stored fact does not decode");
            failed()
        })?;
        Ok(Response::new(response))
    }

    async fn get_report(
        &self,
        request: Request<GetReportRequest>,
    ) -> Result<Response<GetReportResponse>, Status> {
        self.authenticate(&request).await?;
        let request = request.into_inner();
        let window = window(&request.window)?;
        let by = grouping(request.by)?;
        let format = format(request.format)?;
        let at = at_seconds(request.at.as_ref(), (self.clock)())?;
        let page_rows = u32::try_from(PAGE_SIZE_MAX).unwrap_or(u32::MAX);
        let rows = self.store.every(page_rows).await.map_err(store_status)?;
        let facts = rows
            .iter()
            .map(|row| otlp::decode_bytes(row.signal, &row.bytes))
            .collect::<Result<Vec<_>, _>>()
            .map_err(|failure| {
                tracing::warn!(error = %failure, "a stored fact does not decode");
                failed()
            })?;
        let ledger = fold(facts);
        let text = render(&report(&ledger, &window, by), format, at);
        Ok(Response::new(GetReportResponse { text }))
    }

    async fn get_totals(
        &self,
        request: Request<GetTotalsRequest>,
    ) -> Result<Response<GetTotalsResponse>, Status> {
        self.authenticate(&request).await?;
        let read = self.totals.read(HISTOGRAMS).await.map_err(totals_status)?;
        let samples = self.telemetry.read().await.map_err(sink_status)?;
        for unpaired in &read.unpaired {
            tracing::warn!(
                instance = %unpaired.instance,
                name = %unpaired.name,
                labels = ?unpaired.labels,
                why = ?unpaired.why,
                "a stored histogram is left out of the totals snapshot"
            );
        }
        let instances: Vec<_> = read.instances.into_iter().map(totals_instance).collect();
        let response = otlp::totals_snapshot(
            PLANE_SERVICE_NAME,
            &instances,
            samples.iter().map(|sample| sample.bytes.as_slice()),
        )
        .map_err(|failure| {
            tracing::warn!(error = %failure, "a stored runner sample does not decode");
            failed()
        })?;
        Ok(Response::new(response))
    }
}
