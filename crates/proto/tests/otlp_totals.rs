//! `mintswarm_proto::otlp`'s totals snapshot, [`otlp::totals_snapshot`]: one resource per
//! instance with its ids, counters as monotonic cumulative sums and histograms as cumulative
//! histograms from the instance's start to its last flush, a counter above `i64::MAX`
//! saturating, a time before the epoch read as 0, series of one name sharing one metric, the
//! runner samples passed through byte-equal after the instances, the same input giving the same
//! bytes, and sample bytes that do not decode refused.

use std::collections::BTreeMap;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mintswarm_proto::opentelemetry::proto::collector::metrics::v1::ExportMetricsServiceRequest;
use mintswarm_proto::opentelemetry::proto::common::v1::{AnyValue, KeyValue, any_value};
use mintswarm_proto::opentelemetry::proto::metrics::v1::{
    AggregationTemporality, Metric, ResourceMetrics, metric, number_data_point,
};
use mintswarm_proto::otlp::{self, Error, TotalsInstance, TotalsSeries, TotalsValue};
use mintswarm_proto::test_fixtures::metrics_export;
use prost::Message as _;

const SERVICE: &str = "mintswarm-server";

fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds) + Duration::from_nanos(7)
}

fn nanos(seconds: u64) -> u64 {
    seconds * 1_000_000_000 + 7
}

fn labels(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
        .collect()
}

fn counter(name: &str, pairs: &[(&str, &str)], value: u64) -> TotalsSeries {
    TotalsSeries {
        name: name.to_owned(),
        labels: labels(pairs),
        value: TotalsValue::Counter(value),
    }
}

fn histogram(name: &str, pairs: &[(&str, &str)], counts: Vec<u64>, sum: f64) -> TotalsSeries {
    TotalsSeries {
        name: name.to_owned(),
        labels: labels(pairs),
        value: TotalsValue::Histogram {
            bounds: vec![0.1, 1.0],
            counts,
            sum,
        },
    }
}

fn instance(id: &str, started: u64, flushed: u64, series: Vec<TotalsSeries>) -> TotalsInstance {
    TotalsInstance {
        id: id.to_owned(),
        started: at(started),
        flushed: at(flushed),
        series,
    }
}

fn string(key: &str, value: &str) -> KeyValue {
    KeyValue {
        key: key.to_owned(),
        value: Some(AnyValue {
            value: Some(any_value::Value::StringValue(value.to_owned())),
        }),
        ..KeyValue::default()
    }
}

fn snapshot(instances: &[TotalsInstance], samples: &[Vec<u8>]) -> ExportMetricsServiceRequest {
    otlp::totals_snapshot(SERVICE, instances, samples.iter().map(Vec::as_slice))
        .expect("the snapshot builds")
        .metrics
        .expect("the snapshot holds a request")
}

fn metrics(resource: &ResourceMetrics) -> &[Metric] {
    assert_eq!(resource.scope_metrics.len(), 1);
    let scope = &resource.scope_metrics[0];
    assert_eq!(scope.scope, None, "the scope has no name or version");
    &scope.metrics
}

fn two_instances() -> Vec<TotalsInstance> {
    vec![
        instance(
            "a",
            1_800_000_000,
            1_800_000_300,
            vec![counter("polls", &[("result", "ok")], 3)],
        ),
        instance(
            "b",
            1_800_000_100,
            1_800_000_400,
            vec![
                histogram("latency", &[("outcome", "ok")], vec![1, 2, 3], 4.5),
                counter("polls", &[("result", "failed")], 1),
            ],
        ),
    ]
}

#[test]
fn each_instance_is_one_resource_with_its_ids() {
    let request = snapshot(&two_instances(), &[]);
    assert_eq!(request.resource_metrics.len(), 2);
    for (resource, id) in request.resource_metrics.iter().zip(["a", "b"]) {
        let attributes = &resource.resource.as_ref().expect("a resource").attributes;
        assert_eq!(
            attributes,
            &vec![
                string("service.name", SERVICE),
                string("service.instance.id", id)
            ]
        );
    }
}

#[test]
fn a_counter_is_a_monotonic_cumulative_sum_from_its_instances_start() {
    let request = snapshot(&two_instances(), &[]);
    let metrics = metrics(&request.resource_metrics[0]);
    assert_eq!(metrics.len(), 1);
    assert_eq!(metrics[0].name, "polls");
    let Some(metric::Data::Sum(sum)) = &metrics[0].data else {
        panic!("a counter is a sum: {:?}", metrics[0].data);
    };
    assert!(sum.is_monotonic);
    assert_eq!(
        sum.aggregation_temporality,
        AggregationTemporality::Cumulative as i32
    );
    assert_eq!(sum.data_points.len(), 1);
    let point = &sum.data_points[0];
    assert_eq!(point.start_time_unix_nano, nanos(1_800_000_000));
    assert_eq!(point.attributes, vec![string("result", "ok")]);
    assert_eq!(point.value, Some(number_data_point::Value::AsInt(3)));
}

#[test]
fn a_counter_above_the_largest_integer_saturates() {
    let instances = [instance("a", 1, 2, vec![counter("polls", &[], u64::MAX)])];
    let request = snapshot(&instances, &[]);
    let Some(metric::Data::Sum(sum)) = &metrics(&request.resource_metrics[0])[0].data else {
        panic!("a counter is a sum");
    };
    assert_eq!(
        sum.data_points[0].value,
        Some(number_data_point::Value::AsInt(i64::MAX))
    );
}

#[test]
fn a_histogram_is_cumulative_with_its_bounds_counts_and_sum() {
    let request = snapshot(&two_instances(), &[]);
    let metrics = metrics(&request.resource_metrics[1]);
    assert_eq!(metrics[0].name, "latency");
    let Some(metric::Data::Histogram(histogram)) = &metrics[0].data else {
        panic!("a histogram is a histogram: {:?}", metrics[0].data);
    };
    assert_eq!(
        histogram.aggregation_temporality,
        AggregationTemporality::Cumulative as i32
    );
    assert_eq!(histogram.data_points.len(), 1);
    let point = &histogram.data_points[0];
    assert_eq!(point.explicit_bounds, vec![0.1, 1.0]);
    assert_eq!(point.bucket_counts, vec![1, 2, 3]);
    assert_eq!(point.count, 6);
    assert_eq!(point.sum, Some(4.5));
    assert_eq!(point.start_time_unix_nano, nanos(1_800_000_100));
    assert_eq!(point.attributes, vec![string("outcome", "ok")]);
}

#[test]
fn points_are_timed_at_the_instances_last_flush() {
    let request = snapshot(&two_instances(), &[]);
    let times = |resource: &ResourceMetrics| -> Vec<u64> {
        metrics(resource)
            .iter()
            .flat_map(|metric| match &metric.data {
                Some(metric::Data::Sum(sum)) => sum
                    .data_points
                    .iter()
                    .map(|p| p.time_unix_nano)
                    .collect::<Vec<_>>(),
                Some(metric::Data::Histogram(histogram)) => histogram
                    .data_points
                    .iter()
                    .map(|p| p.time_unix_nano)
                    .collect::<Vec<_>>(),
                other => panic!("no other data: {other:?}"),
            })
            .collect()
    };
    assert_eq!(
        times(&request.resource_metrics[0]),
        vec![nanos(1_800_000_300)]
    );
    assert_eq!(
        times(&request.resource_metrics[1]),
        vec![nanos(1_800_000_400); 2]
    );
}

#[test]
fn a_time_before_the_epoch_reads_as_zero() {
    let before = UNIX_EPOCH - Duration::from_secs(1);
    let instances = [TotalsInstance {
        id: "a".to_owned(),
        started: before,
        flushed: before,
        series: vec![counter("polls", &[], 1)],
    }];
    let request = snapshot(&instances, &[]);
    let Some(metric::Data::Sum(sum)) = &metrics(&request.resource_metrics[0])[0].data else {
        panic!("a counter is a sum");
    };
    assert_eq!(sum.data_points[0].start_time_unix_nano, 0);
    assert_eq!(sum.data_points[0].time_unix_nano, 0);
}

#[test]
fn series_of_one_name_share_one_metric() {
    let instances = [instance(
        "a",
        1,
        2,
        vec![
            counter("polls", &[("result", "changed")], 1),
            counter("polls", &[("result", "failed")], 2),
            counter("requests", &[], 3),
        ],
    )];
    let request = snapshot(&instances, &[]);
    let metrics = metrics(&request.resource_metrics[0]);
    assert_eq!(
        metrics.iter().map(|m| m.name.as_str()).collect::<Vec<_>>(),
        vec!["polls", "requests"]
    );
    let Some(metric::Data::Sum(sum)) = &metrics[0].data else {
        panic!("a counter is a sum");
    };
    assert_eq!(
        sum.data_points
            .iter()
            .map(|p| p.attributes.clone())
            .collect::<Vec<_>>(),
        vec![
            vec![string("result", "changed")],
            vec![string("result", "failed")]
        ]
    );
}

#[test]
fn each_sample_is_passed_through_byte_equal() {
    let one = metrics_export(&[10, 20]);
    let mut two = metrics_export(&[30]);
    two.resource_metrics
        .extend(metrics_export(&[40, 50]).resource_metrics);
    let samples = vec![
        otlp::metrics_sample(&one).bytes,
        otlp::metrics_sample(&two).bytes,
    ];
    let instances = two_instances();
    let request = snapshot(&instances, &samples);
    assert_eq!(request.resource_metrics.len(), instances.len() + 1 + 2);
    let mut rest = &request.resource_metrics[instances.len()..];
    for bytes in &samples {
        let count = otlp::metrics_from_bytes(bytes)
            .expect("the sample decodes")
            .resource_metrics
            .len();
        let (slice, after) = rest.split_at(count);
        let again = ExportMetricsServiceRequest {
            resource_metrics: slice.to_vec(),
        };
        assert_eq!(&again.encode_to_vec(), bytes);
        rest = after;
    }
    assert!(rest.is_empty());
}

#[test]
fn the_same_input_gives_the_same_bytes() {
    let samples = vec![otlp::metrics_sample(&metrics_export(&[10])).bytes];
    let first = otlp::totals_snapshot(SERVICE, &two_instances(), samples.iter().map(Vec::as_slice))
        .expect("the snapshot builds");
    let second =
        otlp::totals_snapshot(SERVICE, &two_instances(), samples.iter().map(Vec::as_slice))
            .expect("the snapshot builds");
    assert_eq!(first.encode_to_vec(), second.encode_to_vec());
}

#[test]
fn undecodable_sample_bytes_are_a_protobuf_error() {
    let samples: [&[u8]; 1] = [&[0xff, 0xff, 0xff]];
    let result = otlp::totals_snapshot(SERVICE, &two_instances(), samples);
    assert!(matches!(result, Err(Error::Protobuf(_))), "{result:?}");
}
