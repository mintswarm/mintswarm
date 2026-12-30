//! `mintswarm_proto::otlp`'s feed builders: [`otlp::fact_record`], [`otlp::list_facts_page`]
//! and [`otlp::export_of`], over the golden journal lines.

use mintswarm_domain::facts::Signal;
use mintswarm_proto::facts::v1::{FactRecord, fact_record};
use mintswarm_proto::otlp::{self, Error, Export, json};
use mintswarm_proto::test_fixtures::JOURNAL_LINES;

/// The golden lines' requests, in file order.
fn golden() -> Vec<Export> {
    JOURNAL_LINES
        .lines()
        .map(|line| json::from_json(line).expect("a golden line reads"))
        .collect()
}

#[test]
fn every_golden_record_round_trips_with_the_case_of_its_signal() {
    let exports = golden();
    assert!(!exports.is_empty());
    for export in exports {
        let bytes = otlp::to_bytes(&export);
        let record = otlp::fact_record(export.signal(), &bytes).expect("the bytes decode");
        match (&record.record, export.signal()) {
            (Some(fact_record::Record::Spans(_)), Signal::Span)
            | (Some(fact_record::Record::Logs(_)), Signal::Log) => {}
            (case, signal) => panic!("{signal:?} gave {case:?}"),
        }
        assert_eq!(otlp::export_of(&record), Some(export));
    }
}

#[test]
fn a_page_keeps_the_rows_order_and_its_next() {
    let exports = golden();
    let mut rows: Vec<(Signal, Vec<u8>)> = exports
        .iter()
        .map(|export| (export.signal(), otlp::to_bytes(export)))
        .collect();
    rows.reverse();
    let page = otlp::list_facts_page(
        rows.iter()
            .map(|(signal, bytes)| (*signal, bytes.as_slice())),
        "a cursor".to_owned(),
    )
    .expect("every row decodes");
    assert_eq!(page.next, "a cursor");
    let back: Vec<Vec<u8>> = page
        .records
        .iter()
        .map(|record| otlp::to_bytes(&otlp::export_of(record).expect("a case is set")))
        .collect();
    let sent: Vec<Vec<u8>> = rows.into_iter().map(|(_, bytes)| bytes).collect();
    assert_eq!(back, sent);
}

#[test]
fn no_rows_give_no_records() {
    let page = otlp::list_facts_page(std::iter::empty(), "kept".to_owned()).expect("a page");
    assert!(page.records.is_empty());
    assert_eq!(page.next, "kept");
}

#[test]
fn bytes_of_no_request_of_their_signal_are_refused() {
    let garbage: &[u8] = &[0xff, 0xff, 0xff];
    for signal in [Signal::Span, Signal::Log] {
        assert!(matches!(
            otlp::fact_record(signal, garbage),
            Err(Error::Protobuf(_))
        ));
    }
    let log = golden()
        .into_iter()
        .find(|export| export.signal() == Signal::Log)
        .expect("a golden log record");
    let bytes = otlp::to_bytes(&log);
    assert!(matches!(
        otlp::fact_record(Signal::Span, &bytes),
        Err(Error::Protobuf(_))
    ));
}

#[test]
fn a_page_fails_on_a_row_that_does_not_decode() {
    let good = golden().remove(0);
    let bytes = otlp::to_bytes(&good);
    let garbage: &[u8] = &[0xff, 0xff, 0xff];
    let rows = [(good.signal(), bytes.as_slice()), (Signal::Span, garbage)];
    assert!(matches!(
        otlp::list_facts_page(rows, String::new()),
        Err(Error::Protobuf(_))
    ));
}

#[test]
fn a_record_with_no_case_holds_no_request() {
    assert_eq!(otlp::export_of(&FactRecord { record: None }), None);
}
