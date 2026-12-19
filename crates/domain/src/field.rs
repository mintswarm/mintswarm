//! Mapping a canonical scale onto one tracker field, design §4.
//!
//! A [`FieldMap`] is built from a raw [`FieldMapSpec`] and enforces the invariants of design
//! §4.1. The tracker sees only a non-generic [`FieldRef`], so its adapter never needs the scale.

use std::collections::{BTreeSet, HashSet};
use std::fmt;
use std::future::Future;

use serde::{Deserialize, Serialize};

use crate::retry::Exhausted;
use crate::scale::{Scale, ScaleRange, ScaleRangeError};

/// Where a role's value lives on the tracker. A role whose source is `off` has no map at all.
///
/// A field is referenced by its name only. Its id is resolved from the name at the tracker
/// edge and cached there, never written in configuration, because a recreated field gets a new
/// id.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "source", rename_all = "snake_case")]
pub enum FieldSource {
    /// An organisation issue field, single select.
    Field {
        /// The field's name.
        name: String,
    },
    /// One label per option.
    Labels {
        /// The label pattern, for example `effort:{option}`.
        label: String,
    },
}

/// The field a tracker reads or writes: its source and the option names the map knows.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FieldRef {
    /// Where the field lives on the tracker.
    pub source: FieldSource,
    /// The map's option names, in config order.
    pub options: Vec<String>,
}

/// A role's source as the config states it, before validation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SourceSpec {
    /// An organisation issue field, single select, by name.
    Field {
        /// The field's name.
        name: String,
    },
    /// One label per option.
    Labels {
        /// The label pattern, for example `effort:{option}`.
        label: String,
    },
}

/// One option entry as the config states it, before validation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OptionSpec {
    /// The tracker option's name.
    pub name: String,
    /// `lo-hi` or one value, by the scale's names.
    pub range: String,
    /// Whether the plane writes this option.
    pub write: bool,
    /// The value a person's choice stands for; the range's upper bound if `None`.
    pub reads_as: Option<String>,
}

/// A role's field mapping as the config states it, before validation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldMapSpec {
    /// Where the role's value lives on the tracker.
    pub source: SourceSpec,
    /// The role's default and fallback value, by name.
    pub default: String,
    /// The option entries, in config order.
    pub options: Vec<OptionSpec>,
}

/// A validated option entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldOption<S: Scale> {
    /// The tracker option's name.
    pub name: String,
    /// The scale values this option stands for.
    pub range: ScaleRange<S>,
    /// Whether the plane writes this option.
    pub write: bool,
    /// The value a person's choice of this option stands for.
    pub reads_as: S,
}

/// A validated mapping of the scale `S` onto one tracker field.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldMap<S: Scale> {
    source: FieldSource,
    default: S,
    options: Vec<FieldOption<S>>,
    read_only: bool,
}

/// Why a [`FieldMapSpec`] breaks an invariant of design §4.1.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldMapError {
    /// A labels-mode `label` does not hold `{option}` exactly once.
    LabelPattern { label: String },
    /// `default` is not a value of the scale.
    UnknownDefault { default: String },
    /// The map has no options.
    NoOptions,
    /// Two options share a name.
    DuplicateOption { option: String },
    /// An option's range does not parse.
    BadRange {
        option: String,
        range: String,
        reason: ScaleRangeError,
    },
    /// An option's `reads_as` is not a value of the scale.
    UnknownReadsAs { option: String, reads_as: String },
    /// An option's `reads_as` lies outside its range.
    ReadsAsOutsideRange {
        option: String,
        reads_as: String,
        range: String,
    },
    /// Two written options both cover a value.
    Overlap {
        value: String,
        first: String,
        second: String,
    },
    /// No written option covers a value.
    Uncovered { value: String },
}

impl fmt::Display for FieldMapError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LabelPattern { label } => {
                write!(f, "label {label:?} must hold {OPTION} exactly once")
            }
            Self::UnknownDefault { default } => {
                write!(f, "default {default:?} is not a value of the scale")
            }
            Self::NoOptions => f.write_str("the map has no options"),
            Self::DuplicateOption { option } => write!(f, "option {option:?} is repeated"),
            Self::BadRange {
                option,
                range,
                reason,
            } => write!(f, "option {option:?}: range {range:?}: {reason}"),
            Self::UnknownReadsAs { option, reads_as } => write!(
                f,
                "option {option:?}: reads_as {reads_as:?} is not a value of the scale"
            ),
            Self::ReadsAsOutsideRange {
                option,
                reads_as,
                range,
            } => write!(
                f,
                "option {option:?}: reads_as {reads_as} lies outside its range {range}"
            ),
            Self::Overlap {
                value,
                first,
                second,
            } => write!(
                f,
                "written options {first:?} and {second:?} both cover {value}"
            ),
            Self::Uncovered { value } => write!(f, "no written option covers {value}"),
        }
    }
}

impl std::error::Error for FieldMapError {}

impl<S: Scale> FieldMap<S> {
    /// Validate `spec` against the invariants of design §4.1, including R1's exemption: a role
    /// whose options are all `write: false` is read-only and needs no partition. A labels-mode
    /// pattern must hold `{option}` exactly once.
    pub fn new(spec: FieldMapSpec) -> Result<Self, FieldMapError> {
        let source = match spec.source {
            SourceSpec::Field { name } => FieldSource::Field { name },
            SourceSpec::Labels { label } => {
                if LabelPattern::new(&label).is_none() {
                    return Err(FieldMapError::LabelPattern { label });
                }
                FieldSource::Labels { label }
            }
        };
        let default = S::parse(&spec.default).ok_or_else(|| FieldMapError::UnknownDefault {
            default: spec.default.clone(),
        })?;
        if spec.options.is_empty() {
            return Err(FieldMapError::NoOptions);
        }
        let mut seen = HashSet::new();
        for option in &spec.options {
            if !seen.insert(option.name.as_str()) {
                return Err(FieldMapError::DuplicateOption {
                    option: option.name.clone(),
                });
            }
        }
        let options = spec
            .options
            .into_iter()
            .map(Self::option_from)
            .collect::<Result<Vec<_>, _>>()?;
        let read_only = options.iter().all(|option| !option.write);
        if !read_only {
            Self::check_partition(&options)?;
        }
        Ok(Self {
            source,
            default,
            options,
            read_only,
        })
    }

    fn option_from(spec: OptionSpec) -> Result<FieldOption<S>, FieldMapError> {
        let range = ScaleRange::parse(&spec.range).map_err(|reason| FieldMapError::BadRange {
            option: spec.name.clone(),
            range: spec.range.clone(),
            reason,
        })?;
        let reads_as = match &spec.reads_as {
            None => range.hi(),
            Some(text) => S::parse(text).ok_or_else(|| FieldMapError::UnknownReadsAs {
                option: spec.name.clone(),
                reads_as: text.clone(),
            })?,
        };
        if !range.contains(reads_as) {
            return Err(FieldMapError::ReadsAsOutsideRange {
                option: spec.name,
                reads_as: reads_as.name().to_owned(),
                range: range.to_string(),
            });
        }
        Ok(FieldOption {
            name: spec.name,
            range,
            write: spec.write,
            reads_as,
        })
    }

    /// Each value of the scale must be covered by exactly one written option.
    fn check_partition(options: &[FieldOption<S>]) -> Result<(), FieldMapError> {
        for &value in S::ALL {
            let mut covering = options
                .iter()
                .filter(|option| option.write && option.range.contains(value));
            match (covering.next(), covering.next()) {
                (None, _) => {
                    return Err(FieldMapError::Uncovered {
                        value: value.name().to_owned(),
                    });
                }
                (Some(first), Some(second)) => {
                    return Err(FieldMapError::Overlap {
                        value: value.name().to_owned(),
                        first: first.name.clone(),
                        second: second.name.clone(),
                    });
                }
                (Some(_), None) => {}
            }
        }
        Ok(())
    }

    /// Where the role's value lives.
    pub fn source(&self) -> &FieldSource {
        &self.source
    }

    /// The role's default, which is also its fallback value.
    pub fn default(&self) -> S {
        self.default
    }

    /// The option entries, in config order.
    pub fn options(&self) -> &[FieldOption<S>] {
        &self.options
    }

    /// Whether every option is `write: false`, so the role is only ever read.
    pub fn is_read_only(&self) -> bool {
        self.read_only
    }

    /// The option with this name, if any.
    pub fn option(&self, name: &str) -> Option<&FieldOption<S>> {
        self.options.iter().find(|option| option.name == name)
    }

    /// The non-generic reference the tracker reads and writes through.
    pub fn field_ref(&self) -> FieldRef {
        FieldRef {
            source: self.source.clone(),
            options: self
                .options
                .iter()
                .map(|option| option.name.clone())
                .collect(),
        }
    }
}

/// An option value as the tracker holds it.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct FieldValue {
    /// The field's id as the tracker returns it; `None` in labels mode. It is never configured:
    /// the tracker edge resolves it from the field's name and caches it.
    pub field_id: Option<u64>,
    /// The option's id, where the tracker has one.
    pub option_id: Option<u64>,
    /// The option's name.
    pub name: String,
}

/// What a read of a field on one issue found.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldRead {
    /// The issue has no value.
    Unset,
    /// The issue has one value.
    Value(FieldValue),
    /// The issue carries two or more of the role's labels (labels mode only, R3).
    Conflict(Vec<FieldValue>),
}

impl FieldRead {
    /// The drift finding the read carries: `LabelsConflict` for a conflict, `None` otherwise.
    pub fn finding(&self) -> Option<FieldFinding> {
        match self {
            Self::Conflict(_) => Some(FieldFinding::LabelsConflict),
            Self::Unset | Self::Value(_) => None,
        }
    }
}

/// One change of a role's field on an issue, as the tracker's timeline lists it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FieldChange {
    /// When the change was made, RFC 3339 as the tracker gives it.
    pub at: String,
    /// What changed.
    pub kind: FieldChangeKind,
}

/// What one [`FieldChange`] did to the field's options.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldChangeKind {
    /// The option was given to the issue: a label added, or a field set to it.
    Added(String),
    /// The option was taken away: a label removed, or a field changed from it. `None` clears
    /// the field, whatever it held.
    Removed(Option<String>),
}

/// The options an issue holds after `changes`, replayed in order from none: an add inserts its
/// option, a named removal removes it (an absent option is no error), and a clear empties the
/// set.
pub fn options_after<'a>(changes: impl IntoIterator<Item = &'a FieldChange>) -> BTreeSet<String> {
    let mut options = BTreeSet::new();
    for change in changes {
        match &change.kind {
            FieldChangeKind::Added(option) => {
                options.insert(option.clone());
            }
            FieldChangeKind::Removed(Some(option)) => {
                options.remove(option);
            }
            FieldChangeKind::Removed(None) => options.clear(),
        }
    }
    options
}

/// The placeholder a labels-mode pattern holds once, for the option's name.
pub const OPTION: &str = "{option}";

/// A label pattern split at its one placeholder: the one matcher for R3, used by the domain's
/// [`read_labels`] and by the tracker edge alike, and for any other label family whose pattern
/// holds one placeholder, such as `component:{name}`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LabelPattern<'a> {
    prefix: &'a str,
    suffix: &'a str,
}

impl<'a> LabelPattern<'a> {
    /// The pattern's parts, or `None` unless `pattern` holds [`OPTION`] exactly once.
    pub fn new(pattern: &'a str) -> Option<Self> {
        Self::with_placeholder(pattern, OPTION)
    }

    /// The pattern's parts around `placeholder`, or `None` unless `pattern` holds it exactly
    /// once.
    pub fn with_placeholder(pattern: &'a str, placeholder: &str) -> Option<Self> {
        if placeholder.is_empty() {
            return None;
        }
        let (prefix, suffix) = pattern.split_once(placeholder)?;
        (!suffix.contains(placeholder)).then_some(Self { prefix, suffix })
    }

    /// The text before the placeholder.
    pub fn prefix(&self) -> &'a str {
        self.prefix
    }

    /// The text after the placeholder.
    pub fn suffix(&self) -> &'a str {
        self.suffix
    }

    /// The label that names `option` under this pattern.
    pub fn label(&self, option: &str) -> String {
        format!("{}{option}{}", self.prefix, self.suffix)
    }

    /// The option `label` names under this pattern, or `None` when it does not match.
    ///
    /// The text around the option is compared ASCII case-insensitively, as GitHub compares label
    /// names, so `Effort:M` matches `effort:{option}`. The option itself is returned as written
    /// and must not be empty.
    pub fn option_of<'l>(&self, label: &'l str) -> Option<&'l str> {
        let rest = label.len().checked_sub(self.suffix.len())?;
        let head = label.get(..self.prefix.len())?;
        let tail = label.get(rest..)?;
        let option = label.get(self.prefix.len()..rest)?;
        (head.eq_ignore_ascii_case(self.prefix)
            && tail.eq_ignore_ascii_case(self.suffix)
            && !option.is_empty())
        .then_some(option)
    }
}

/// Read a role's value from an issue's labels in labels mode, R3, for any role.
///
/// A label matches when [`LabelPattern::option_of`] finds an option in it. No match reads as
/// [`FieldRead::Unset`], one as [`FieldRead::Value`] naming the option, and two or more as
/// [`FieldRead::Conflict`], whose [`finding`](FieldRead::finding) is `LabelsConflict`. A pattern
/// without exactly one `{option}` matches nothing.
pub fn read_labels(pattern: &str, labels: &[&str]) -> FieldRead {
    let Some(pattern) = LabelPattern::new(pattern) else {
        return FieldRead::Unset;
    };
    let mut values: Vec<FieldValue> = labels
        .iter()
        .filter_map(|label| pattern.option_of(label))
        .map(|name| FieldValue {
            field_id: None,
            option_id: None,
            name: name.to_owned(),
        })
        .collect();
    match values.len() {
        0 => FieldRead::Unset,
        1 => FieldRead::Value(values.remove(0)),
        _ => FieldRead::Conflict(values),
    }
}

/// A drift finding, design §4.3.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FieldFinding {
    /// The mapped field no longer exists on the tracker.
    FieldMissing,
    /// A field of the mapped name exists, but under a different id than the one the tracker edge
    /// resolved from the name and cached.
    FieldRecreated,
    /// A mapped option no longer exists on the field.
    OptionMissing,
    /// A mapped option's id is still there, but under a different name.
    OptionRenamed,
    /// The issue holds an option that the map does not list.
    OptionUnmapped,
    /// The issue carries two or more of the role's labels (labels mode only).
    LabelsConflict,
    /// The tracker refused a write of a mapped option.
    WriteRejected,
}

impl FieldFinding {
    /// The finding's name, as serde spells it.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FieldMissing => "field_missing",
            Self::FieldRecreated => "field_recreated",
            Self::OptionMissing => "option_missing",
            Self::OptionRenamed => "option_renamed",
            Self::OptionUnmapped => "option_unmapped",
            Self::LabelsConflict => "labels_conflict",
            Self::WriteRejected => "write_rejected",
        }
    }
}

impl fmt::Display for FieldFinding {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why a field read or write failed. Callers act on it under design §4.5.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldError {
    /// A drift-class refusal.
    Field(FieldFinding),
    /// A transport or unexpected-answer error; not drift.
    Transport(String),
    /// The tracker refused the call for good in a way that is not drift, or the call was refused
    /// before it was sent.
    Refused(String),
    /// A transient failure, such as a server error or a rate limit, that went on until the
    /// call's retries ran out; not drift.
    Exhausted(Exhausted),
}

impl From<Exhausted> for FieldError {
    fn from(exhausted: Exhausted) -> Self {
        Self::Exhausted(exhausted)
    }
}

impl fmt::Display for FieldError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Field(finding) => write!(f, "field error: {finding}"),
            Self::Transport(detail) => write!(f, "transport error: {detail}"),
            Self::Refused(detail) => write!(f, "refused: {detail}"),
            Self::Exhausted(exhausted) => write!(f, "transport error: {exhausted}"),
        }
    }
}

impl std::error::Error for FieldError {}

impl FieldError {
    /// Whether the field id the caller passed may no longer name the field, so the caller
    /// resolves the id again by the field's name before it treats the error as drift: the
    /// tracker does not know the field (`field_missing`), a field of the mapped name has another
    /// id (`field_recreated`), or the tracker refused a write (`write_rejected`).
    pub fn should_resolve_again(&self) -> bool {
        matches!(
            self,
            Self::Field(
                FieldFinding::FieldMissing
                    | FieldFinding::FieldRecreated
                    | FieldFinding::WriteRejected
            )
        )
    }
}

/// Lists a field's options. Only the operator's admin commands use it, never the plane.
pub trait FieldCatalogue: Send + Sync {
    /// Every option the tracker holds for this field, mapped or not.
    fn options(
        &self,
        field: &FieldRef,
    ) -> impl Future<Output = Result<Vec<FieldValue>, FieldError>> + Send;
}

#[cfg(test)]
mod tests {
    use super::{
        FieldError, FieldFinding, FieldMap, FieldMapError, FieldMapSpec, FieldSource, OptionSpec,
        SourceSpec,
    };
    use crate::retry::{Exhausted, Failure};
    use crate::scale::Size;

    fn option(name: &str, range: &str) -> OptionSpec {
        OptionSpec {
            name: name.into(),
            range: range.into(),
            write: true,
            reads_as: None,
        }
    }

    fn labels(options: Vec<OptionSpec>) -> FieldMapSpec {
        FieldMapSpec {
            source: SourceSpec::Labels {
                label: "effort:{option}".into(),
            },
            default: "M".into(),
            options,
        }
    }

    #[test]
    fn spans_partition_and_read_as_their_upper_bound() {
        let map = FieldMap::<Size>::new(labels(vec![
            option("Low", "XS-S"),
            option("Medium", "M-L"),
            option("High", "XL-4XL"),
        ]))
        .unwrap();
        assert_eq!(map.option("Medium").unwrap().reads_as, Size::L);
        assert_eq!(map.default(), Size::M);
        let field = map.field_ref();
        assert_eq!(field.options, ["Low", "Medium", "High"]);
        assert!(matches!(field.source, FieldSource::Labels { .. }));
    }

    #[test]
    fn a_stale_field_id_calls_for_resolving_again() {
        let again = |finding| FieldError::Field(finding).should_resolve_again();
        assert!(again(FieldFinding::FieldMissing));
        assert!(again(FieldFinding::FieldRecreated));
        assert!(again(FieldFinding::WriteRejected));
        for finding in [
            FieldFinding::OptionMissing,
            FieldFinding::OptionRenamed,
            FieldFinding::OptionUnmapped,
            FieldFinding::LabelsConflict,
        ] {
            assert!(!again(finding), "{finding}");
        }
        assert!(!FieldError::Transport("GET /x: 502".into()).should_resolve_again());
        let exhausted = Exhausted {
            endpoint: "GET /x".into(),
            attempts: 4,
            last: Failure::Status(502),
        };
        assert!(!FieldError::Exhausted(exhausted).should_resolve_again());
    }

    #[test]
    fn rejects_the_spec_errors_outside_the_invariants() {
        let check = |options, want: fn(&FieldMapError) -> bool| {
            let err = FieldMap::<Size>::new(labels(options)).unwrap_err();
            assert!(want(&err), "{err}");
        };
        check(vec![], |e| matches!(e, FieldMapError::NoOptions));
        check(vec![option("A", "XS-4XL"), option("A", "M")], |e| {
            matches!(e, FieldMapError::DuplicateOption { .. })
        });
        check(vec![option("A", "")], |e| {
            matches!(e, FieldMapError::BadRange { .. })
        });
        let mut odd = option("A", "XS-4XL");
        odd.reads_as = Some("5XL".into());
        check(vec![odd], |e| {
            matches!(e, FieldMapError::UnknownReadsAs { .. })
        });
    }
}
