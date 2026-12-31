//! The fact feed's pure helpers: the cursor, the limit, the next cursor, the statuses of the
//! facts store's, the totals table's and the telemetry sink's failures, and the report's window,
//! grouping, format and time; and `GetTotals` over a database it cannot reach, which is
//! `UNAVAILABLE` (`get_totals_over_an_unreachable_database_is_unavailable`).

use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use deadpool_postgres::{Manager, Pool, PoolError, Runtime};
use mintswarm_domain::facts::Signal;
use mintswarm_proto::facts::v1::facts_service_server::FactsService as _;
use mintswarm_proto::facts::v1::{FactsReportFormat, FactsReportGrouping, GetTotalsRequest};
use mintswarm_proto::prost_types::Timestamp;
use mintswarm_rules::metrics::By;
use mintswarm_rules::metrics::render::Format;
use tokio_postgres::NoTls;
use tonic::{Code, Request, Status};
use tonic_types::StatusExt as _;
use uuid::Uuid;

use super::service::{
    after, at_seconds, format, grouping, limit, next, sink_status, store_status, totals_status,
    window,
};
use super::{FactsServiceImpl, PgFacts, PgFactsError, StoredFact};
use crate::telemetry_sink::{MemoryTelemetrySink, TelemetrySinkError};
use crate::totals::{PgTotals, PgTotalsError};

const ID: &str = "0194f3a2-7b1c-7def-8abc-0123456789ab";

/// The `ErrorInfo` reason of `status`.
fn reason(status: &Status) -> String {
    status
        .get_details_error_info()
        .expect("an ErrorInfo")
        .reason
}

fn row(feed_id: Uuid) -> StoredFact {
    StoredFact {
        feed_id,
        signal: Signal::Log,
        bytes: Vec::new(),
    }
}

#[test]
fn an_empty_cursor_reads_from_the_oldest() {
    assert_eq!(after("").unwrap(), None);
}

#[test]
fn a_canonical_cursor_is_its_id() {
    assert_eq!(after(ID).unwrap(), Some(Uuid::parse_str(ID).unwrap()));
}

#[test]
fn every_form_of_one_id_is_that_id() {
    let id = Uuid::parse_str(ID).unwrap();
    let forms = [
        ID.to_uppercase(),
        id.simple().to_string(),
        id.braced().to_string(),
        id.urn().to_string(),
    ];
    for form in forms {
        assert_eq!(after(&form).unwrap(), Some(id), "{form}");
    }
}

#[test]
fn text_that_is_no_uuid_is_an_invalid_cursor() {
    for text in ["not-a-uuid".to_owned(), format!("{ID} ")] {
        let status = after(&text).expect_err("a malformed cursor");
        assert_eq!(status.code(), Code::InvalidArgument, "{text}");
        assert_eq!(reason(&status), "CURSOR_INVALID", "{text}");
    }
}

#[test]
fn the_limit_defaults_and_is_capped() {
    assert_eq!(limit(0).unwrap(), 50);
    for kept in [1, 7, 200] {
        assert_eq!(limit(kept).unwrap(), u32::try_from(kept).unwrap());
    }
    for capped in [201, i32::MAX] {
        assert_eq!(limit(capped).unwrap(), 200);
    }
}

#[test]
fn a_negative_limit_is_invalid() {
    for negative in [-1, i32::MIN] {
        let status = limit(negative).expect_err("a negative limit");
        assert_eq!(status.code(), Code::InvalidArgument);
        assert_eq!(reason(&status), "LIMIT_INVALID");
    }
}

#[test]
fn an_empty_page_carries_its_cursor_as_sent() {
    for sent in ["", ID, &ID.to_uppercase()] {
        assert_eq!(next(sent, &[]), sent);
    }
}

#[test]
fn a_page_with_rows_gives_its_last_feed_id() {
    let first = Uuid::from_u128(1);
    let last = Uuid::parse_str(ID).unwrap();
    assert_eq!(next("", &[row(first), row(last)]), ID);
}

#[test]
fn an_unknown_signal_is_a_failed_read() {
    let status = store_status(PgFactsError::Signal("metric".to_owned()));
    assert_eq!(status.code(), Code::Internal);
    assert_eq!(reason(&status), "DATABASE_FAILED");
}

#[test]
fn a_closed_pool_is_an_unavailable_database() {
    let status = store_status(PgFactsError::Pool(PoolError::Closed));
    assert_eq!(status.code(), Code::Unavailable);
    assert_eq!(reason(&status), "DATABASE_UNAVAILABLE");
}

#[test]
fn a_closed_pool_is_an_unavailable_totals_table_and_sink() {
    let totals = totals_status(PgTotalsError::Pool(PoolError::Closed));
    let sink = sink_status(TelemetrySinkError::Pool(PoolError::Closed));
    for status in [totals, sink] {
        assert_eq!(status.code(), Code::Unavailable);
        assert_eq!(reason(&status), "DATABASE_UNAVAILABLE");
    }
}

#[test]
fn a_stored_series_that_does_not_read_is_a_failed_read() {
    let status = totals_status(PgTotalsError::Stored("a negative count -1".to_owned()));
    assert_eq!(status.code(), Code::Internal);
    assert_eq!(reason(&status), "DATABASE_FAILED");
}

#[test]
fn a_window_as_the_tool_reads_it_parses() {
    let parsed = window("2025-11-26..2025-11-27").expect("a valid window");
    assert_eq!(parsed.to_string(), "2025-11-26..2025-11-27");
}

#[test]
fn a_malformed_or_empty_window_is_invalid() {
    for text in [
        "",
        "2025-11-26",
        "2025-11-27..2025-11-26",
        "2025-11-26..2025-11-26",
    ] {
        let status = window(text).expect_err("a bad window");
        assert_eq!(status.code(), Code::InvalidArgument, "{text}");
        assert_eq!(reason(&status), "WINDOW_INVALID", "{text}");
    }
}

#[test]
fn every_grouping_maps_and_an_unspecified_one_is_invalid() {
    let kept = [
        (FactsReportGrouping::Item, By::Item),
        (FactsReportGrouping::Stage, By::Stage),
        (FactsReportGrouping::Week, By::Week),
    ];
    for (value, by) in kept {
        assert_eq!(grouping(value.into()).unwrap(), by);
    }
    for value in [FactsReportGrouping::Unspecified.into(), 99, -1] {
        let status = grouping(value).expect_err("a bad grouping");
        assert_eq!(status.code(), Code::InvalidArgument, "{value}");
        assert_eq!(reason(&status), "GROUPING_INVALID", "{value}");
    }
}

#[test]
fn every_format_maps_and_an_unspecified_one_is_invalid() {
    let kept = [
        (FactsReportFormat::Markdown, Format::Markdown),
        (FactsReportFormat::JsonLines, Format::Jsonl),
        (FactsReportFormat::Csv, Format::Csv),
    ];
    for (value, kind) in kept {
        assert_eq!(format(value.into()).unwrap(), kind);
    }
    for value in [FactsReportFormat::Unspecified.into(), 99, -1] {
        let status = format(value).expect_err("a bad format");
        assert_eq!(status.code(), Code::InvalidArgument, "{value}");
        assert_eq!(reason(&status), "FORMAT_INVALID", "{value}");
    }
}

#[test]
fn a_set_at_gives_its_whole_seconds() {
    let at = Timestamp {
        seconds: 1_764_288_000,
        nanos: 999_999_999,
    };
    let now = UNIX_EPOCH + Duration::from_secs(5);
    assert_eq!(at_seconds(Some(&at), now).unwrap(), 1_764_288_000);
}

#[test]
fn an_at_before_the_epoch_is_invalid() {
    let at = Timestamp {
        seconds: -1,
        nanos: 0,
    };
    let status = at_seconds(Some(&at), UNIX_EPOCH).expect_err("a negative at");
    assert_eq!(status.code(), Code::InvalidArgument);
    assert_eq!(reason(&status), "AT_INVALID");
}

#[test]
fn an_unset_at_takes_the_clock() {
    let now = UNIX_EPOCH + Duration::from_millis(1_764_288_000_750);
    assert_eq!(at_seconds(None, now).unwrap(), 1_764_288_000);
}

#[test]
fn a_clock_before_the_epoch_is_an_internal_failure() {
    let now = UNIX_EPOCH - Duration::from_secs(1);
    let status = at_seconds(None, now).expect_err("a clock before the epoch");
    assert_eq!(status.code(), Code::Internal);
    assert_eq!(reason(&status), "CLOCK_INVALID");
}

/// A pool that never connects: building one does not connect.
fn unconnected_pool() -> Pool {
    Pool::builder(Manager::new(tokio_postgres::Config::new(), NoTls))
        .runtime(Runtime::Tokio1)
        .build()
        .expect("the pool settings are valid")
}

#[tokio::test]
async fn get_totals_over_an_unreachable_database_is_unavailable() {
    let service = FactsServiceImpl::new(
        PgFacts::new(unconnected_pool()),
        PgTotals::new(unconnected_pool()),
        Arc::new(MemoryTelemetrySink::new()),
    );
    let status = service
        .get_totals(Request::new(GetTotalsRequest::default()))
        .await
        .expect_err("the database is unreachable");
    assert_eq!(status.code(), Code::Unavailable);
    assert_eq!(reason(&status), "DATABASE_UNAVAILABLE");
}
