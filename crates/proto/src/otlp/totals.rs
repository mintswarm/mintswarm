//! The totals snapshot: `FactsService.GetTotals`' answer, built from plain values so the plane
//! names no OTLP type.

use std::collections::BTreeMap;
use std::time::{SystemTime, UNIX_EPOCH};

use super::{Error, metrics_from_bytes};
use crate::facts::v1::GetTotalsResponse;
use crate::opentelemetry::proto::collector::metrics::v1::ExportMetricsServiceRequest;
use crate::opentelemetry::proto::common::v1::{AnyValue, KeyValue, any_value};
use crate::opentelemetry::proto::metrics::v1::{
    AggregationTemporality, Histogram, HistogramDataPoint, Metric, NumberDataPoint,
    ResourceMetrics, ScopeMetrics, Sum, metric, number_data_point,
};
use crate::opentelemetry::proto::resource::v1::Resource;

/// One plane instance's series, as the totals store reads them.
#[derive(Clone, Debug, PartialEq)]
pub struct TotalsInstance {
    /// The instance's `service.instance.id`.
    pub id: String,
    /// When it started, each point's `start_time_unix_nano`.
    pub started: SystemTime,
    /// Its last flush, each point's `time_unix_nano`.
    pub flushed: SystemTime,
    /// Its series, in the order the snapshot gives them.
    pub series: Vec<TotalsSeries>,
}

/// One series of an instance: a metric's name, its labels and its value.
#[derive(Clone, Debug, PartialEq)]
pub struct TotalsSeries {
    /// The metric's name.
    pub name: String,
    /// Its labels, the point's attributes in key order.
    pub labels: BTreeMap<String, String>,
    /// Its cumulative value.
    pub value: TotalsValue,
}

/// A series' cumulative value.
#[derive(Clone, Debug, PartialEq)]
pub enum TotalsValue {
    /// A counter's value.
    Counter(u64),
    /// A histogram's explicit buckets.
    Histogram {
        /// The ascending explicit bounds.
        bounds: Vec<f64>,
        /// One count per bucket, `bounds.len() + 1` of them.
        counts: Vec<u64>,
        /// The sum of every value observed.
        sum: f64,
    },
}

impl TotalsValue {
    /// Whether `self` and `other` are of the same kind, so their series share one metric.
    fn same_kind(&self, other: &Self) -> bool {
        matches!(
            (self, other),
            (Self::Counter(_), Self::Counter(_)) | (Self::Histogram { .. }, Self::Histogram { .. })
        )
    }
}

/// The totals snapshot of `instances` and the runner samples `samples`, in the order given.
///
/// Each instance is one `ResourceMetrics` with `service.name` `service_name` and its
/// `service.instance.id`, and one scope with no name or version. Each run of consecutive series
/// of one name and kind is one metric, each series one point whose attributes are its labels: a
/// counter a monotonic cumulative `Sum` of an integer, saturating at `i64::MAX`, and a histogram
/// a cumulative `Histogram` with its bounds, counts, total count and sum. Every point starts at
/// its instance's `started` and is timed at its `flushed`, a time before the epoch read as 0.
///
/// After the instances come the `resource_metrics` of each sample, the protobuf bytes of a
/// metrics export request, unchanged; bytes that do not decode are [`Error::Protobuf`].
pub fn totals_snapshot<'a>(
    service_name: &str,
    instances: &[TotalsInstance],
    samples: impl IntoIterator<Item = &'a [u8]>,
) -> Result<GetTotalsResponse, Error> {
    let mut resource_metrics: Vec<ResourceMetrics> = instances
        .iter()
        .map(|instance| instance_resource(service_name, instance))
        .collect();
    for bytes in samples {
        resource_metrics.extend(metrics_from_bytes(bytes)?.resource_metrics);
    }
    Ok(GetTotalsResponse {
        metrics: Some(ExportMetricsServiceRequest { resource_metrics }),
    })
}

/// The string attribute `key` of `value`.
fn attribute(key: &str, value: &str) -> KeyValue {
    KeyValue {
        key: key.to_owned(),
        value: Some(AnyValue {
            value: Some(any_value::Value::StringValue(value.to_owned())),
        }),
        ..KeyValue::default()
    }
}

/// Nanoseconds since the epoch of `time`, 0 before it, saturating at `u64::MAX`.
fn nanos(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|since| u64::try_from(since.as_nanos()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

/// The `ResourceMetrics` of `instance`.
fn instance_resource(service_name: &str, instance: &TotalsInstance) -> ResourceMetrics {
    let start = nanos(instance.started);
    let time = nanos(instance.flushed);
    let mut metrics: Vec<Metric> = Vec::new();
    let mut previous: Option<&TotalsSeries> = None;
    for series in &instance.series {
        let joins = previous
            .is_some_and(|last| last.name == series.name && last.value.same_kind(&series.value));
        if !joins {
            metrics.push(empty_metric(series));
        }
        if let Some(Metric {
            data: Some(data), ..
        }) = metrics.last_mut()
        {
            add_point(data, series, start, time);
        }
        previous = Some(series);
    }
    ResourceMetrics {
        resource: Some(Resource {
            attributes: vec![
                attribute("service.name", service_name),
                attribute("service.instance.id", &instance.id),
            ],
            ..Resource::default()
        }),
        scope_metrics: vec![ScopeMetrics {
            metrics,
            ..ScopeMetrics::default()
        }],
        ..ResourceMetrics::default()
    }
}

/// The metric of `series`' name and kind, with no point yet.
fn empty_metric(series: &TotalsSeries) -> Metric {
    let cumulative = AggregationTemporality::Cumulative as i32;
    let data = match series.value {
        TotalsValue::Counter(_) => metric::Data::Sum(Sum {
            data_points: Vec::new(),
            aggregation_temporality: cumulative,
            is_monotonic: true,
        }),
        TotalsValue::Histogram { .. } => metric::Data::Histogram(Histogram {
            data_points: Vec::new(),
            aggregation_temporality: cumulative,
        }),
    };
    Metric {
        name: series.name.clone(),
        data: Some(data),
        ..Metric::default()
    }
}

/// Adds `series`' point, from `start` to `time`, to `data`, a metric of its kind.
fn add_point(data: &mut metric::Data, series: &TotalsSeries, start: u64, time: u64) {
    let attributes: Vec<KeyValue> = series
        .labels
        .iter()
        .map(|(key, value)| attribute(key, value))
        .collect();
    match (data, &series.value) {
        (metric::Data::Sum(sum), TotalsValue::Counter(value)) => {
            sum.data_points.push(NumberDataPoint {
                attributes,
                start_time_unix_nano: start,
                time_unix_nano: time,
                value: Some(number_data_point::Value::AsInt(
                    i64::try_from(*value).unwrap_or(i64::MAX),
                )),
                ..NumberDataPoint::default()
            });
        }
        (
            metric::Data::Histogram(histogram),
            TotalsValue::Histogram {
                bounds,
                counts,
                sum,
            },
        ) => {
            histogram.data_points.push(HistogramDataPoint {
                attributes,
                start_time_unix_nano: start,
                time_unix_nano: time,
                count: counts
                    .iter()
                    .fold(0u64, |total, count| total.saturating_add(*count)),
                sum: Some(*sum),
                bucket_counts: counts.clone(),
                explicit_bounds: bounds.clone(),
                ..HistogramDataPoint::default()
            });
        }
        _ => {}
    }
}
