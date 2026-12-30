//! `mintswarm_proto::otlp`'s metrics samples: [`otlp::metrics_sample`] and
//! [`otlp::metrics_from_bytes`].

use std::time::{Duration, UNIX_EPOCH};

use mintswarm_proto::opentelemetry::proto::collector::metrics::v1::ExportMetricsServiceRequest;
use mintswarm_proto::opentelemetry::proto::metrics::v1::{
    ExponentialHistogram, ExponentialHistogramDataPoint, Histogram, HistogramDataPoint, Metric,
    NumberDataPoint, ResourceMetrics, ScopeMetrics, Sum, Summary, SummaryDataPoint, metric,
};
use mintswarm_proto::otlp::{self, Error};
use mintswarm_proto::test_fixtures::metrics_export;

fn metric(data: metric::Data) -> Metric {
    Metric {
        name: "m".to_owned(),
        data: Some(data),
        ..Metric::default()
    }
}

fn scope(metrics: Vec<Metric>) -> ScopeMetrics {
    ScopeMetrics {
        metrics,
        ..ScopeMetrics::default()
    }
}

#[test]
fn the_bytes_decode_back_to_the_same_request() {
    let export = metrics_export(&[10, 30, 20]);
    let sample = otlp::metrics_sample(&export);
    assert_eq!(otlp::metrics_from_bytes(&sample.bytes), Ok(export));
}

#[test]
fn the_latest_point_is_the_greatest_across_data_kinds_and_scopes() {
    let sum = metric(metric::Data::Sum(Sum {
        data_points: vec![NumberDataPoint {
            time_unix_nano: 5,
            ..NumberDataPoint::default()
        }],
        ..Sum::default()
    }));
    let histogram = metric(metric::Data::Histogram(Histogram {
        data_points: vec![HistogramDataPoint {
            time_unix_nano: 7,
            ..HistogramDataPoint::default()
        }],
        ..Histogram::default()
    }));
    let exponential = metric(metric::Data::ExponentialHistogram(ExponentialHistogram {
        data_points: vec![ExponentialHistogramDataPoint {
            time_unix_nano: 4_000_000_009,
            ..ExponentialHistogramDataPoint::default()
        }],
        ..ExponentialHistogram::default()
    }));
    let summary = metric(metric::Data::Summary(Summary {
        data_points: vec![
            SummaryDataPoint {
                time_unix_nano: 8,
                ..SummaryDataPoint::default()
            },
            SummaryDataPoint::default(),
        ],
    }));
    let mut export = metrics_export(&[3]);
    export.resource_metrics[0]
        .scope_metrics
        .push(scope(vec![sum, histogram]));
    export.resource_metrics.push(ResourceMetrics {
        scope_metrics: vec![scope(vec![summary]), scope(vec![exponential])],
        ..ResourceMetrics::default()
    });
    let sample = otlp::metrics_sample(&export);
    assert_eq!(
        sample.latest_point,
        Some(UNIX_EPOCH + Duration::from_nanos(4_000_000_009))
    );
}

#[test]
fn an_export_without_a_timed_point_has_no_latest_point() {
    assert_eq!(
        otlp::metrics_sample(&ExportMetricsServiceRequest::default()).latest_point,
        None
    );
    assert_eq!(
        otlp::metrics_sample(&metrics_export(&[])).latest_point,
        None
    );
    assert_eq!(
        otlp::metrics_sample(&metrics_export(&[0])).latest_point,
        None
    );
}

#[test]
fn bytes_that_are_not_a_request_are_refused() {
    assert!(matches!(
        otlp::metrics_from_bytes(&[0xff, 0xff, 0xff]),
        Err(Error::Protobuf(_))
    ));
}
