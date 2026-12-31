#![cfg(test)]
//! `facts report` against a stub `FactsService`: it makes exactly one `GetReport` with the
//! window as given, the grouping and format its flags name and `at` when `--at` is given, and
//! writes the answer's text on stdout byte for byte. Bad values are usage errors before any
//! call, and a refused report prints one error line and nothing on stdout. The checks read the
//! exit code and the class only, never the error's text.

mod stub;

use mintswarm_proto::facts::v1::{FactsReportFormat, FactsReportGrouping, GetReportRequest};
use mintswarm_proto::prost_types::Timestamp;
use stub::{
    Home, REFUSE_DENIED, REFUSE_INVALID, REFUSE_UNAUTHENTICATED, REFUSE_UNAVAILABLE, REPORT_TEXT,
    Stub,
};

/// The window every accepted report asks for.
const WINDOW: &str = "2025-11-26..2025-11-27";

/// Every grouping, as `--by` spells it and as the contract names it.
const GROUPINGS: [(&str, FactsReportGrouping); 3] = [
    ("item", FactsReportGrouping::Item),
    ("stage", FactsReportGrouping::Stage),
    ("week", FactsReportGrouping::Week),
];

/// Every format, as `--format` spells it and as the contract names it.
const FORMATS: [(&str, FactsReportFormat); 3] = [
    ("md", FactsReportFormat::Markdown),
    ("jsonl", FactsReportFormat::JsonLines),
    ("csv", FactsReportFormat::Csv),
];

/// A home whose default config points at `stub`, with no project.
fn home_for(stub: &Stub) -> Home {
    let home = Home::new();
    home.write_default(&format!("address = \"{}\"\n", stub.address()));
    home
}

#[tokio::test(flavor = "multi_thread")]
async fn report_prints_the_text_byte_for_byte() {
    for (by, grouping) in GROUPINGS {
        for (format, kind) in FORMATS {
            let stub = Stub::start().await;
            let home = home_for(&stub);
            let output = home
                .run(&[
                    "facts",
                    "report",
                    "--window",
                    WINDOW,
                    "--by",
                    by,
                    "--format",
                    format,
                    "--at",
                    "2025-11-28T00:00:00Z",
                ])
                .await;
            assert_eq!(output.status.code(), Some(0), "{by} {format} {output:?}");
            assert_eq!(output.stdout, REPORT_TEXT.as_bytes(), "{by} {format}");
            assert!(output.stderr.is_empty(), "{by} {format} {output:?}");
            assert_eq!(
                stub.single::<GetReportRequest>("GetReport"),
                GetReportRequest {
                    window: WINDOW.to_owned(),
                    by: grouping.into(),
                    format: kind.into(),
                    at: Some(Timestamp {
                        seconds: 1_764_288_000,
                        nanos: 0,
                    }),
                },
                "{by} {format}"
            );
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn an_absent_at_is_left_unset() {
    let stub = Stub::start().await;
    let home = home_for(&stub);
    let output = home
        .run(&[
            "facts", "report", "--window", WINDOW, "--by", "week", "--format", "csv",
        ])
        .await;
    assert_eq!(output.status.code(), Some(0), "{output:?}");
    assert_eq!(output.stdout, REPORT_TEXT.as_bytes());
    assert_eq!(stub.single::<GetReportRequest>("GetReport").at, None);
}

#[tokio::test(flavor = "multi_thread")]
async fn bad_values_are_usage_errors_before_any_call() {
    let bad = [
        [
            "--by",
            "month",
            "--format",
            "md",
            "--at",
            "2025-11-28T00:00:00Z",
        ],
        [
            "--by",
            "item",
            "--format",
            "xml",
            "--at",
            "2025-11-28T00:00:00Z",
        ],
        ["--by", "item", "--format", "md", "--at", "yesterday"],
    ];
    for flags in bad {
        let stub = Stub::start().await;
        let home = home_for(&stub);
        let mut args = vec!["facts", "report", "--window", WINDOW];
        args.extend(flags);
        let output = home.run(&args).await;
        assert_eq!(output.status.code(), Some(2), "{flags:?} {output:?}");
        assert!(output.stdout.is_empty(), "{flags:?}");
        assert_eq!(stub.total(), 0, "{flags:?} makes no call");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn refused_reports_print_one_line_and_no_text() {
    let refusals = [
        (REFUSE_INVALID, "INVALID_ARGUMENT WINDOW_INVALID"),
        (REFUSE_UNAUTHENTICATED, "UNAUTHENTICATED"),
        (REFUSE_DENIED, "PERMISSION_DENIED"),
        (REFUSE_UNAVAILABLE, "UNAVAILABLE"),
    ];
    for (window, class) in refusals {
        let stub = Stub::start().await;
        let home = home_for(&stub);
        let output = home
            .run(&[
                "facts", "report", "--window", window, "--by", "item", "--format", "md",
            ])
            .await;
        assert_eq!(output.status.code(), Some(1), "{window} {output:?}");
        assert!(output.stdout.is_empty(), "{window}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert_eq!(stderr.lines().count(), 1, "{window} {stderr}");
        assert!(
            stub::class(&output).starts_with(class),
            "{window} {}",
            stub::class(&output)
        );
        assert_eq!(
            stub.single::<GetReportRequest>("GetReport").window,
            window,
            "{window}"
        );
    }
}
