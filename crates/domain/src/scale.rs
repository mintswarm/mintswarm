//! Canonical ordinal scales and the size scale, design §4.1 and §5.
//!
//! A scale is a fixed, ordered list of values. A tracker field maps onto one through a
//! [`FieldMap`](crate::field::FieldMap). [`SizeJudgement`] is a stage's judged size with its
//! reasons, as an analysis's and a plan's frontmatter hold it under `size`.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::question::null_as_default;

/// A canonical ordinal scale: a fixed list of values in ascending order.
pub trait Scale: Copy + Ord + 'static {
    /// Every value of the scale, in ascending order.
    const ALL: &'static [Self];

    /// The value's canonical name, as the config and serde spell it.
    ///
    /// A canonical name never contains `-`: [`ScaleRange::parse`] splits `lo-hi` on the
    /// first `-`, so a name with one could not be used in a range.
    fn name(self) -> &'static str;

    /// The value with this canonical name, if any.
    fn parse(name: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|value| value.name() == name)
    }
}

/// The canonical size of a piece of work, design §5.
///
/// It is an ordinal judgement and states no wall-clock time. It is called "size" because
/// `StageJob.effort` already means reasoning effort.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Size {
    /// `XS`.
    #[serde(rename = "XS")]
    Xs,
    /// `S`.
    #[serde(rename = "S")]
    S,
    /// `M`.
    #[serde(rename = "M")]
    M,
    /// `L`.
    #[serde(rename = "L")]
    L,
    /// `XL`.
    #[serde(rename = "XL")]
    Xl,
    /// `2XL`.
    #[serde(rename = "2XL")]
    Xxl,
    /// `3XL`.
    #[serde(rename = "3XL")]
    Xxxl,
    /// `4XL`.
    #[serde(rename = "4XL")]
    Xxxxl,
}

impl Scale for Size {
    const ALL: &'static [Self] = &[
        Self::Xs,
        Self::S,
        Self::M,
        Self::L,
        Self::Xl,
        Self::Xxl,
        Self::Xxxl,
        Self::Xxxxl,
    ];

    fn name(self) -> &'static str {
        match self {
            Self::Xs => "XS",
            Self::S => "S",
            Self::M => "M",
            Self::L => "L",
            Self::Xl => "XL",
            Self::Xxl => "2XL",
            Self::Xxxl => "3XL",
            Self::Xxxxl => "4XL",
        }
    }
}

impl fmt::Display for Size {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// The fewest reasons a [`SizeJudgement`] gives.
pub const MIN_SIZE_REASONS: usize = 1;

/// The most reasons a [`SizeJudgement`] gives.
pub const MAX_SIZE_REASONS: usize = 3;

/// A judged size with its reasons: the proto `SizeJudgement`.
///
/// `value` reads only as a [`Size`] name, as written; `reasons` may be absent or `null`, which
/// reads as an empty list, and [`SizeJudgement::problem`] then refuses it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SizeJudgement {
    /// The size.
    pub value: Size,
    /// The reasons, each on one line.
    #[serde(default, deserialize_with = "null_as_default")]
    pub reasons: Vec<String>,
}

impl SizeJudgement {
    /// Why the judgement is unusable: fewer than [`MIN_SIZE_REASONS`] or more than
    /// [`MAX_SIZE_REASONS`] reasons, or a blank one; `None` when it is usable.
    pub fn problem(&self) -> Option<String> {
        let count = self.reasons.len();
        if !(MIN_SIZE_REASONS..=MAX_SIZE_REASONS).contains(&count) {
            return Some(format!(
                "a size needs {MIN_SIZE_REASONS} to {MAX_SIZE_REASONS} reasons, not {count}"
            ));
        }
        self.reasons
            .iter()
            .position(|reason| reason.trim().is_empty())
            .map(|index| format!("size reason {} is blank", index + 1))
    }
}

/// A contiguous span `lo-hi` of a scale, bounds included; one value when `lo == hi`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ScaleRange<S: Scale> {
    lo: S,
    hi: S,
}

/// Why a range text does not parse.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ScaleRangeError {
    /// The text, or one of its bounds, is empty.
    Empty,
    /// A bound is not a value of the scale.
    Unknown {
        /// The unknown bound.
        name: String,
    },
    /// The lower bound lies above the upper one.
    Reversed,
}

impl fmt::Display for ScaleRangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("the range is empty"),
            Self::Unknown { name } => write!(f, "{name:?} is not a value of the scale"),
            Self::Reversed => f.write_str("the lower bound lies above the upper one"),
        }
    }
}

impl std::error::Error for ScaleRangeError {}

impl<S: Scale> ScaleRange<S> {
    /// The span from `lo` to `hi`, or `None` if `lo` lies above `hi`.
    pub fn new(lo: S, hi: S) -> Option<Self> {
        (lo <= hi).then_some(Self { lo, hi })
    }

    /// The span holding only `value`.
    pub fn single(value: S) -> Self {
        Self {
            lo: value,
            hi: value,
        }
    }

    /// The lower bound.
    pub fn lo(self) -> S {
        self.lo
    }

    /// The upper bound.
    pub fn hi(self) -> S {
        self.hi
    }

    /// Whether `value` lies inside the span.
    pub fn contains(self, value: S) -> bool {
        self.lo <= value && value <= self.hi
    }

    /// Parse `lo-hi`, or one value, by the scale's canonical names.
    pub fn parse(text: &str) -> Result<Self, ScaleRangeError> {
        let text = text.trim();
        if text.is_empty() {
            return Err(ScaleRangeError::Empty);
        }
        let bound = |name: &str| {
            let name = name.trim();
            if name.is_empty() {
                return Err(ScaleRangeError::Empty);
            }
            S::parse(name).ok_or_else(|| ScaleRangeError::Unknown {
                name: name.to_owned(),
            })
        };
        match text.split_once('-') {
            None => bound(text).map(Self::single),
            Some((lo, hi)) => Self::new(bound(lo)?, bound(hi)?).ok_or(ScaleRangeError::Reversed),
        }
    }
}

impl<S: Scale> fmt::Display for ScaleRange<S> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.lo == self.hi {
            f.write_str(self.lo.name())
        } else {
            write!(f, "{}-{}", self.lo.name(), self.hi.name())
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{Scale, ScaleRange, ScaleRangeError, Size, SizeJudgement};

    fn judgement(value: serde_json::Value) -> Result<SizeJudgement, serde_json::Error> {
        serde_json::from_value(value)
    }

    #[test]
    fn a_size_judgement_reads_each_size_as_written() {
        for size in Size::ALL {
            let read = judgement(json!({ "value": size.name(), "reasons": ["One."] }))
                .expect("the judgement reads");
            assert_eq!(read.value, *size);
            assert_eq!(read.problem(), None);
        }
        for name in ["xl", "Xl", "XXL", "5XL", ""] {
            assert!(
                judgement(json!({ "value": name, "reasons": ["One."] })).is_err(),
                "{name}"
            );
        }
    }

    #[test]
    fn a_size_judgement_needs_one_to_three_reasons() {
        for reasons in [json!(null), json!([]), json!(["a", "b", "c", "d"])] {
            let read = judgement(json!({ "value": "M", "reasons": reasons }))
                .expect("the judgement reads");
            assert!(read.problem().is_some(), "{reasons}");
        }
        let absent = judgement(json!({ "value": "M" })).expect("absent reasons read");
        assert!(absent.reasons.is_empty() && absent.problem().is_some());
        let blank = judgement(json!({ "value": "M", "reasons": ["One.", " "] }))
            .expect("the judgement reads");
        assert_eq!(blank.problem().as_deref(), Some("size reason 2 is blank"));
        let three = judgement(json!({ "value": "M", "reasons": ["a", "b", "c"] }))
            .expect("the judgement reads");
        assert_eq!(three.problem(), None);
    }

    #[test]
    fn a_size_judgement_without_a_value_or_with_another_key_is_refused() {
        assert!(judgement(json!({ "reasons": ["One."] })).is_err());
        assert!(judgement(json!({ "value": "M", "reasons": ["One."], "note": "x" })).is_err());
    }

    #[test]
    fn range_parses_spans_and_single_values() {
        let span = ScaleRange::<Size>::parse("XS-S").unwrap();
        assert_eq!((span.lo(), span.hi()), (Size::Xs, Size::S));
        assert!(span.contains(Size::Xs) && span.contains(Size::S) && !span.contains(Size::M));
        assert_eq!(span.to_string(), "XS-S");
        let one = ScaleRange::<Size>::parse("2XL").unwrap();
        assert_eq!(one, ScaleRange::single(Size::Xxl));
        assert_eq!(one.to_string(), "2XL");
    }

    #[test]
    fn size_names_contain_no_range_separator() {
        assert!(Size::ALL.iter().all(|size| !size.name().contains('-')));
    }

    #[test]
    fn range_rejects_empty_unknown_and_reversed_text() {
        assert_eq!(ScaleRange::<Size>::parse(""), Err(ScaleRangeError::Empty));
        assert_eq!(
            ScaleRange::<Size>::parse("XS-"),
            Err(ScaleRangeError::Empty)
        );
        assert_eq!(
            ScaleRange::<Size>::parse("XXL"),
            Err(ScaleRangeError::Unknown { name: "XXL".into() })
        );
        assert_eq!(
            ScaleRange::<Size>::parse("L-S"),
            Err(ScaleRangeError::Reversed)
        );
    }

    #[test]
    fn parse_finds_no_unknown_name() {
        assert_eq!(Size::parse("xs"), None);
    }
}
