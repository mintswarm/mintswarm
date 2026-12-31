#![cfg(test)]
//! `facts report` over an imported journal, with `--features pg-tests`: the journal fixture
//! under `tests/fixtures/journal/`, a copy of the server's import fixture, is loaded into a
//! migrated test database's facts table with `facts_import::run`, `FactsService` is hosted over
//! that table on loopback, and the built binary's stdout is compared byte for byte with the
//! report of the tool's pipeline over the same journal (`otlp::journal::read` in write order,
//! then `rules::metrics`'s `fold`, `report` and `render`), the steps `tool metrics report`
//! runs. Every grouping and format is checked, at `--at 2025-11-28T00:00:00Z`, over a window
//! inside the fixture's span, whose report has rows, and one that holds none of its facts.

#[cfg(feature = "pg-tests")]
#[allow(
    dead_code,
    reason = "this test runs the binary through Home alone, and compiles the whole stub"
)]
mod stub;

#[cfg(feature = "pg-tests")]
mod pg {
    use std::path::{Path, PathBuf};
    use std::sync::Arc;

    use mintswarm_core::facts::{FactsServiceImpl, PgFacts};
    use mintswarm_core::migrations;
    use mintswarm_core::plane;
    use mintswarm_core::telemetry_sink::MemoryTelemetrySink;
    use mintswarm_core::testing::pg::{self, TestDatabase};
    use mintswarm_core::totals::PgTotals;
    use mintswarm_proto::facts::v1::facts_service_server::FactsServiceServer;
    use mintswarm_proto::otlp;
    use mintswarm_rules::metrics::render::{Format, render};
    use mintswarm_rules::metrics::{By, Report, Window, fold, report};
    use mintswarm_server::facts_import;
    use tokio::net::TcpListener;
    use tokio::sync::oneshot;
    use tokio_stream::wrappers::TcpListenerStream;
    use tonic::transport::Server;

    use super::stub::Home;

    /// A window inside the fixture's span.
    const INSIDE: &str = "2025-11-26..2025-11-27";

    /// A window that holds none of the fixture's facts.
    const EMPTY: &str = "2026-11-21..2026-11-23";

    /// The time the reports are rendered at, as `--at` takes it.
    const AT_FLAG: &str = "2025-11-28T00:00:00Z";

    /// [`AT_FLAG`] in seconds since the epoch.
    const AT: u64 = 1_764_288_000;

    /// Every grouping, as `--by` spells it and as the tool takes it.
    const GROUPINGS: [(&str, By); 3] =
        [("item", By::Item), ("stage", By::Stage), ("week", By::Week)];

    /// Every format, as `--format` spells it and as the tool takes it.
    const FORMATS: [(&str, Format); 3] = [
        ("md", Format::Markdown),
        ("jsonl", Format::Jsonl),
        ("csv", Format::Csv),
    ];

    /// The journal fixture's directory.
    fn fixture_dir() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/journal")
    }

    /// A migrated test database with the journal fixture imported by `facts import`.
    async fn imported() -> TestDatabase {
        let (db, _) = pg::migrated_database(migrations::embedded())
            .await
            .expect("the test database is migrated");
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let code = facts_import::run(&fixture_dir(), db.config(), &mut stdout, &mut stderr).await;
        assert_eq!(code, 0, "{}", String::from_utf8_lossy(&stderr));
        db
    }

    /// `FactsService` over `db`'s facts and totals tables on `127.0.0.1:0`: its address as the
    /// config's `address`, and the sender that stops it.
    async fn host(db: &TestDatabase) -> (String, oneshot::Sender<()>) {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback port is free");
        let addr = listener.local_addr().expect("the listener has an address");
        let pool = plane::open_pool(db.config()).expect("a pool");
        let service = FactsServiceImpl::new(
            PgFacts::new(pool.clone()),
            PgTotals::new(pool),
            Arc::new(MemoryTelemetrySink::new()),
        );
        let (stop, stopped) = oneshot::channel::<()>();
        tokio::spawn(
            Server::builder()
                .add_service(FactsServiceServer::new(service))
                .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                    let _ = stopped.await;
                }),
        );
        (format!("http://{addr}"), stop)
    }

    /// The report the tool's pipeline gives over the fixture: the day files read with
    /// `otlp::journal::read` and put in write order, then folded, reported and rendered.
    fn expected(window: &str, by: By, format: Format) -> (Report, String) {
        let mut days: Vec<_> = otlp::journal::read(&fixture_dir())
            .expect("the fixture is a journal")
            .map(|day| day.expect("a day file reads"))
            .collect();
        days.reverse();
        let ledger = fold(days.into_iter().flat_map(|day| day.into_facts()));
        let window: Window = window.parse().expect("a valid window");
        let report = report(&ledger, &window, by);
        let text = render(&report, format, AT);
        (report, text)
    }

    /// Asserts that `facts report` over `window` prints the tool's pipeline for every grouping
    /// and format, and that the expected report has rows exactly when `rows` is true.
    async fn assert_reports_equal(home: &Home, window: &str, rows: bool) {
        for (by_flag, by) in GROUPINGS {
            for (format_flag, format) in FORMATS {
                let (report, text) = expected(window, by, format);
                assert_eq!(
                    !report.rows.is_empty(),
                    rows,
                    "{window} {by_flag} {format_flag}"
                );
                let output = home
                    .run(&[
                        "facts",
                        "report",
                        "--window",
                        window,
                        "--by",
                        by_flag,
                        "--format",
                        format_flag,
                        "--at",
                        AT_FLAG,
                    ])
                    .await;
                assert_eq!(
                    output.status.code(),
                    Some(0),
                    "{window} {by_flag} {format_flag} {output:?}"
                );
                assert_eq!(
                    String::from_utf8(output.stdout).expect("the report is UTF-8"),
                    text,
                    "{window} {by_flag} {format_flag}"
                );
            }
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn report_over_the_imported_journal_equals_the_tool_pipeline() {
        let db = imported().await;
        let (address, _stop) = host(&db).await;
        let home = Home::new();
        home.write_default(&format!("address = \"{address}\"\n"));

        assert_reports_equal(&home, INSIDE, true).await;
        assert_reports_equal(&home, EMPTY, false).await;
    }
}
