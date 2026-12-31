//! The facts command: `facts report` makes one `mintswarm.facts.v1.FactsService.GetReport`
//! call and writes the answer's `text` on stdout as it is, with no newline added, not as
//! ProtoJSON.
//!
//! The window is sent as given, so the plane is the one that parses it. `--by` and `--format`
//! take the spellings of `tool metrics report`, and `--at` an RFC 3339 time, unset when absent.
//! A refused call fails before anything is written.

use std::io::Write as _;
use std::str::FromStr as _;

use mintswarm_proto::facts::v1::facts_service_client::FactsServiceClient;
use mintswarm_proto::facts::v1::{FactsReportFormat, FactsReportGrouping, GetReportRequest};
use mintswarm_proto::prost_types::Timestamp;

use crate::commands::{Connection, call};
use crate::error::Error;
use crate::{Grouping, ReportFormat};

/// Reads `--at`, an RFC 3339 time such as `2025-11-28T00:00:00Z`.
///
/// # Errors
///
/// The text that `clap` reports as a usage error when `text` is no such time.
pub fn parse_at(text: &str) -> Result<Timestamp, String> {
    Timestamp::from_str(text).map_err(|error| format!("{text:?} is not an RFC 3339 time: {error}"))
}

impl From<Grouping> for FactsReportGrouping {
    fn from(by: Grouping) -> Self {
        match by {
            Grouping::Item => Self::Item,
            Grouping::Stage => Self::Stage,
            Grouping::Week => Self::Week,
        }
    }
}

impl From<ReportFormat> for FactsReportFormat {
    fn from(format: ReportFormat) -> Self {
        match format {
            ReportFormat::Md => Self::Markdown,
            ReportFormat::Jsonl => Self::JsonLines,
            ReportFormat::Csv => Self::Csv,
        }
    }
}

/// Asks the plane for the report of `window`, grouped `by`, in `format`, rendered at `at` or
/// at the plane's clock, and writes its text on stdout as it is.
///
/// # Errors
///
/// The errors of [`call`], before anything is written, and [`Error::Internal`] when stdout
/// cannot be written.
pub async fn report(
    connection: &Connection,
    window: String,
    by: Grouping,
    format: ReportFormat,
    at: Option<Timestamp>,
) -> Result<(), Error> {
    let request = GetReportRequest {
        window,
        by: FactsReportGrouping::from(by).into(),
        format: FactsReportFormat::from(format).into(),
        at,
    };
    let answer = call(
        connection,
        FactsServiceClient::new,
        |mut client| async move { client.get_report(request).await },
    )
    .await?;
    let write = |error: std::io::Error| Error::Internal(format!("cannot write stdout: {error}"));
    let mut stdout = std::io::stdout().lock();
    stdout.write_all(answer.text.as_bytes()).map_err(write)?;
    stdout.flush().map_err(write)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn at_is_an_rfc_3339_time() {
        assert_eq!(
            parse_at("2025-11-28T00:00:00Z").expect("a time"),
            Timestamp {
                seconds: 1_764_288_000,
                nanos: 0,
            }
        );
        for bad in ["yesterday", "", "2025-13-01T00:00:00Z"] {
            assert!(parse_at(bad).is_err(), "{bad:?}");
        }
    }
}
