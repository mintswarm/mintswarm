//! Field maps (#312, design §4.3 to §4.5 of #299): the drift state of each field role of each
//! tracker of a project, the role's mapping read at its read point, passive checks on every
//! read and write, drift reported only inside mintswarm, and fallback to the role's default.
//!
//! - **The row.** One `field_maps` row per (project, tracker key, role). It tracks the role's
//!   mapping entry by `config_sha256`, the sha256 of the entry's canonical JSON
//!   ([`canonical_entry`], [`entry_sha256`]), with the settings commit and the time it was read
//!   at, and keeps the role's [`MapState`], the option ids reads observed and the drift entries.
//!   `revision` rises on every change but a `checked_at` reading.
//! - **Read points.** [`resolve`] reads the role's entry at its [`ReadPoint`]: a `PinnedBase`
//!   role through the work item's pins and the blob store ([`PinnedLocations`]), with no host
//!   call; a `WorkHead` role at the settings location's head, cached by commit and sha256. A
//!   read under the row's sha256 is observed whatever its age; a newer read under another sha256
//!   resets the row silently; an older one is evaluated alone and records nothing. An absent or
//!   `off` entry gives no reading, and is tracked under a sha256 of its own, so turning a role
//!   off closes its drift.
//! - **Passive checks.** [`evaluate`] decides what one read or write result does to the row: the
//!   findings it adds and reports once per sha256, what it clears under the ordering rule, the
//!   role's state, and the reading the consumer uses. Transport errors give no finding.
//! - **Recording.** [`PgFieldMaps`] records the outcome in Postgres, each write waiting at most
//!   [`FIELD_MAPS_LOCK_WAIT`], and appends one `field_map_drift` event to the job log per new
//!   finding. [`read_role`] and [`observe_write`] tie it together and always give a reading;
//!   each new finding also goes to the [`OperatorWarnings`] sink after the commit.
//!
//! Every SQL text the store sends is in `field_maps/sql.rs`.

mod postgres;
mod sql;

use std::collections::BTreeMap;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mintswarm_config::{
    LocationKind, LocationReader, MappingDocument, ProjectConfigError, TrackerMapping,
    load_tracker_mapping,
};
use mintswarm_domain::digest::{canonical_json, sha256_hex};
use mintswarm_domain::field::{
    FieldError, FieldFinding, FieldMap, FieldOption, FieldRead, FieldValue,
};
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::{IssueNumber, JobId, ProjectId, RevId, TrackerKey, WorkItemId};
use mintswarm_domain::project::{Location, ProjectRecord};
use mintswarm_domain::role::{ReadPoint, Role};
use mintswarm_domain::scale::Scale;
use mintswarm_domain::tracker::Fields;
use mintswarm_domain::vcs::{self, EntryKind, Listing, RepoPath};
use mintswarm_rules::field::{FallbackScope, ReadValue, fallback, read_value};
use serde_json::{Map, Value, json};

use crate::blob::BlobStore;
use crate::pins::{ConfigRow, HostedLocations, HostedRepo, PgPins, PgPinsError, PinHost};

pub use postgres::{FIELD_MAPS_LOCK_WAIT, Observed, PgFieldMaps, PgFieldMapsError, Recorded};

/// The job log kind of the event a new finding gives.
pub const FIELD_MAP_DRIFT: &str = "field_map_drift";

/// A `field_maps` row's key: the project, the tracker and the role.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FieldMapKey {
    /// The project.
    pub project: ProjectId,
    /// The tracker, by its key in the project record.
    pub tracker: TrackerKey,
    /// The role, by its name.
    pub role: &'static str,
}

impl FieldMapKey {
    /// The key of role `R` on tracker `tracker` of project `project`.
    pub fn of<R: Role>(project: ProjectId, tracker: TrackerKey) -> Self {
        Self {
            project,
            tracker,
            role: R::NAME,
        }
    }
}

/// A role's state, design §4.4.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MapState {
    /// No operator check has passed since the mapping or a drift changed.
    Unverified,
    /// An operator check passed and nothing drifted since.
    Ok,
    /// A mapping finding is active.
    Drifted,
}

impl MapState {
    /// The state's stored name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unverified => "unverified",
            Self::Ok => "ok",
            Self::Drifted => "drifted",
        }
    }

    /// The state of a stored name.
    pub fn parse(name: &str) -> Option<Self> {
        [Self::Unverified, Self::Ok, Self::Drifted]
            .into_iter()
            .find(|state| state.as_str() == name)
    }
}

/// Every finding, for reading a stored name back.
const FINDINGS: [FieldFinding; 7] = [
    FieldFinding::FieldMissing,
    FieldFinding::FieldRecreated,
    FieldFinding::OptionMissing,
    FieldFinding::OptionRenamed,
    FieldFinding::OptionUnmapped,
    FieldFinding::LabelsConflict,
    FieldFinding::WriteRejected,
];

/// The finding of a stored name.
fn finding_named(name: &str) -> Option<FieldFinding> {
    FINDINGS
        .into_iter()
        .find(|finding| finding.as_str() == name)
}

/// Whether `finding` covers the whole role.
fn whole_role(finding: FieldFinding) -> bool {
    matches!(
        finding,
        FieldFinding::FieldMissing | FieldFinding::FieldRecreated
    )
}

/// One issue a nameless entry holds a fallback for, with the revision it was added at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IssueMark {
    /// The issue.
    pub issue: IssueNumber,
    /// The revision at which the issue was added.
    pub since_revision: u64,
}

/// One drift entry of a row: a finding reported under the row's sha256, active or cleared.
///
/// A mapping finding is identified by its finding and option, the option `None` for a whole-role
/// finding and for a nameless one, an option finding whose option the adapter did not name; a
/// nameless entry lists the issues it holds a fallback for. A `labels_conflict` is identified by
/// its issue. A cleared entry stays listed, with `cleared_at` set, as the marker that it was
/// reported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriftEntry {
    /// What drifted.
    pub finding: FieldFinding,
    /// The option concerned, by name, when it is known.
    pub option: Option<String>,
    /// The issue, for a `labels_conflict`.
    pub issue: Option<IssueNumber>,
    /// The issues a nameless option finding holds a fallback for.
    pub issues: Vec<IssueMark>,
    /// The revision at which the entry was added or last came back.
    pub since_revision: u64,
    /// When the entry was first reported.
    pub reported_at: SystemTime,
    /// When the entry was added or last came back.
    pub opened_at: SystemTime,
    /// When the entry cleared; `None` while it is active.
    pub cleared_at: Option<SystemTime>,
}

/// Why a stored drift, options or state value could not be read back.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("a stored field map value is malformed: {0}")]
pub struct DecodeError(pub String);

/// `time` as whole microseconds since the Unix epoch.
fn micros(time: SystemTime) -> u64 {
    time.duration_since(UNIX_EPOCH)
        .map(|since| u64::try_from(since.as_micros()).unwrap_or(u64::MAX))
        .unwrap_or_default()
}

/// The time `micros` microseconds after the Unix epoch.
fn from_micros(micros: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_micros(micros)
}

impl DriftEntry {
    /// Whether the entry is active.
    pub fn is_active(&self) -> bool {
        self.cleared_at.is_none()
    }

    /// Whether the entry is a nameless option finding, which lists its issues.
    pub fn is_nameless(&self) -> bool {
        self.option.is_none()
            && self.issue.is_none()
            && !whole_role(self.finding)
            && self.finding != FieldFinding::LabelsConflict
    }

    /// The entry as stored: `{finding, option, issue, issues, since_revision, reported_at,
    /// opened_at, cleared_at}`, times in whole microseconds since the Unix epoch.
    pub fn to_json(&self) -> Value {
        json!({
            "finding": self.finding.as_str(),
            "option": self.option,
            "issue": self.issue.as_ref().map(|issue| issue.0),
            "issues": self.issues.iter().map(|mark| json!({
                "issue": mark.issue.0,
                "since_revision": mark.since_revision,
            })).collect::<Vec<_>>(),
            "since_revision": self.since_revision,
            "reported_at": micros(self.reported_at),
            "opened_at": micros(self.opened_at),
            "cleared_at": self.cleared_at.map(micros),
        })
    }

    /// The entry stored as `value`. One stored without `opened_at` reads as opened at its
    /// `reported_at`.
    pub fn from_json(value: &Value) -> Result<Self, DecodeError> {
        let bad = |what: &str| DecodeError(format!("drift entry {what}: {value}"));
        let object = value.as_object().ok_or_else(|| bad("is not an object"))?;
        let number = |key: &str| object.get(key).and_then(Value::as_u64);
        let finding = object
            .get("finding")
            .and_then(Value::as_str)
            .and_then(finding_named)
            .ok_or_else(|| bad("names no finding"))?;
        let option = match object.get("option") {
            None | Some(Value::Null) => None,
            Some(Value::String(option)) => Some(option.clone()),
            Some(_) => return Err(bad("has an option that is not text")),
        };
        let issue = match object.get("issue") {
            None | Some(Value::Null) => None,
            Some(issue) => Some(IssueNumber(
                issue.as_u64().ok_or_else(|| bad("has a malformed issue"))?,
            )),
        };
        let issues = match object.get("issues") {
            None | Some(Value::Null) => Vec::new(),
            Some(Value::Array(marks)) => marks
                .iter()
                .map(|mark| {
                    let issue = mark.get("issue").and_then(Value::as_u64);
                    let since = mark.get("since_revision").and_then(Value::as_u64);
                    match (issue, since) {
                        (Some(issue), Some(since_revision)) => Ok(IssueMark {
                            issue: IssueNumber(issue),
                            since_revision,
                        }),
                        _ => Err(bad("has a malformed issue mark")),
                    }
                })
                .collect::<Result<_, _>>()?,
            Some(_) => return Err(bad("has issues that are not a list")),
        };
        let cleared_at = match object.get("cleared_at") {
            None | Some(Value::Null) => None,
            Some(at) => Some(from_micros(
                at.as_u64()
                    .ok_or_else(|| bad("has a malformed cleared_at"))?,
            )),
        };
        let reported_at =
            from_micros(number("reported_at").ok_or_else(|| bad("has no reported_at"))?);
        let opened_at = match object.get("opened_at") {
            None | Some(Value::Null) => reported_at,
            Some(at) => from_micros(
                at.as_u64()
                    .ok_or_else(|| bad("has a malformed opened_at"))?,
            ),
        };
        Ok(Self {
            finding,
            option,
            issue,
            issues,
            since_revision: number("since_revision").ok_or_else(|| bad("has no since_revision"))?,
            reported_at,
            opened_at,
            cleared_at,
        })
    }
}

/// `drift` as stored: a JSON array of entries.
pub fn drift_to_json(drift: &[DriftEntry]) -> Value {
    Value::Array(drift.iter().map(DriftEntry::to_json).collect())
}

/// The entries stored as `value`.
pub fn drift_from_json(value: &Value) -> Result<Vec<DriftEntry>, DecodeError> {
    value
        .as_array()
        .ok_or_else(|| DecodeError(format!("drift is not a list: {value}")))?
        .iter()
        .map(DriftEntry::from_json)
        .collect()
}

/// `options` as stored: option name to the last option id a read observed.
pub fn options_to_json(options: &BTreeMap<String, u64>) -> Value {
    Value::Object(
        options
            .iter()
            .map(|(name, id)| (name.clone(), Value::from(*id)))
            .collect::<Map<_, _>>(),
    )
}

/// The options stored as `value`.
pub fn options_from_json(value: &Value) -> Result<BTreeMap<String, u64>, DecodeError> {
    value
        .as_object()
        .ok_or_else(|| DecodeError(format!("options are not an object: {value}")))?
        .iter()
        .map(|(name, id)| {
            id.as_u64()
                .map(|id| (name.clone(), id))
                .ok_or_else(|| DecodeError(format!("option {name:?} has id {id}")))
        })
        .collect()
}

/// One `field_maps` row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FieldMapRow {
    /// The sha256 of the canonical entry the row tracks.
    pub config_sha256: String,
    /// Where the project record pointed the tracker when the entry was read: the settings
    /// location's repository and path and the tracker's mapping name ([`config_source`]).
    pub config_source: String,
    /// The settings commit the row was last moved to.
    pub config_commit: RevId,
    /// The time of the read that last moved the row to its commit and source: the item's
    /// `pinned_at` for a `PinnedBase` role, the clock reading for a `WorkHead` one.
    pub config_at: SystemTime,
    /// Raised on every change but a `checked_at` reading.
    pub revision: u64,
    /// The revision the last operator check wrote, passing or failing, `None` before any.
    pub checked_revision: Option<u64>,
    /// Option name to the last option id a read observed.
    pub options: BTreeMap<String, u64>,
    /// The drift entries reported under `config_sha256`.
    pub drift: Vec<DriftEntry>,
    /// The role's state.
    pub state: MapState,
    /// When a read or write last checked the role.
    pub checked_at: Option<SystemTime>,
    /// When an operator check last passed.
    pub full_checked_at: Option<SystemTime>,
}

impl FieldMapRow {
    /// The row a new entry starts as: `unverified`, nothing drifted, nothing observed.
    pub fn fresh(
        config_sha256: String,
        config_source: String,
        config_commit: RevId,
        config_at: SystemTime,
    ) -> Self {
        Self {
            config_sha256,
            config_source,
            config_commit,
            config_at,
            revision: 0,
            checked_revision: None,
            options: BTreeMap::new(),
            drift: Vec::new(),
            state: MapState::Unverified,
            checked_at: None,
            full_checked_at: None,
        }
    }
}

/// One read or write result to check.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Observation {
    /// A read of the role's field on `issue`.
    Read {
        /// The issue read.
        issue: IssueNumber,
        /// What the read gave.
        result: Result<FieldRead, FieldError>,
    },
    /// A write of `option` to the role's field on `issue`, `None` clearing it.
    Write {
        /// The issue written.
        issue: IssueNumber,
        /// The option written, by name.
        option: Option<String>,
        /// What the write gave.
        result: Result<(), FieldError>,
    },
}

impl Observation {
    /// The issue observed.
    pub fn issue(&self) -> &IssueNumber {
        match self {
            Self::Read { issue, .. } | Self::Write { issue, .. } => issue,
        }
    }
}

/// Where a fallback value comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ValueSource {
    /// The map's default, with nothing to read.
    Default,
    /// The map's default, because what was read could not be used.
    Unreadable,
}

/// What a consumer uses for a role's value on one issue.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FieldReading<S: Scale> {
    /// The issue holds no value.
    Unset,
    /// The issue holds this mapped option.
    Mapped(FieldOption<S>),
    /// The scope is in fallback, or the read failed: the map's default.
    Fallback {
        /// The fallback value.
        value: S,
        /// Where it comes from.
        source: ValueSource,
        /// The finding behind it; `None` after a transport error with no last good value.
        finding: Option<FieldFinding>,
    },
    /// A transport error: the caller's last good value, recorded as unreadable.
    LastGood {
        /// The value.
        value: S,
    },
    /// The role's mapping could not be resolved: the caller's last good value as unreadable, or
    /// no value known, which the consumer treats as an unset field until the mapping resolves.
    Unresolved {
        /// The caller's last good value, if any.
        last_good: Option<S>,
    },
}

/// One new finding to report: one `field_map_drift` event and one operator warning.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    /// What drifted.
    pub finding: FieldFinding,
    /// The option concerned, by name, when it is known.
    pub option: Option<String>,
    /// The issue the observation was of.
    pub issue: IssueNumber,
}

/// What one observation does to a row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome<S: Scale> {
    /// The row after the observation; the row as it was when it records nothing.
    pub row: FieldMapRow,
    /// Whether the observation is recorded at all: false for a transport error, and for one
    /// whose revision read is below `checked_revision`.
    pub records: bool,
    /// Whether `drift`, `state` or `options` changed, so `revision` rose.
    pub changed: bool,
    /// The findings to report.
    pub reported: Vec<Report>,
    /// The reading the consumer uses.
    pub reading: FieldReading<S>,
}

impl<S: Scale> Outcome<S> {
    /// Whether the observation changes nothing but `checked_at`.
    pub fn is_clean(&self) -> bool {
        self.records && !self.changed
    }
}

/// The scope a drift entry's fallback covers, design §4.3: the whole role for `field_missing`
/// and `field_recreated`, the option for a named option finding, and the issue for a nameless
/// option finding and a `labels_conflict`.
pub fn scope_of(entry: &DriftEntry) -> FallbackScope {
    if whole_role(entry.finding) {
        return FallbackScope::Role;
    }
    match &entry.option {
        Some(option) => FallbackScope::Option(option.clone()),
        None => FallbackScope::Issue,
    }
}

/// The active entry whose fallback covers a read (`write` false) or a write of `option` on
/// `issue`, with its scope: a whole-role entry first, then a named option entry (for reads
/// `option_missing`, `option_renamed` and `option_unmapped`; for writes `write_rejected` and
/// `option_missing`), then a nameless entry that lists the issue, then the issue's
/// `labels_conflict`.
pub fn covering(
    drift: &[DriftEntry],
    issue: &IssueNumber,
    option: Option<&str>,
    write: bool,
) -> Option<(FieldFinding, FallbackScope)> {
    let active = || drift.iter().filter(|entry| entry.is_active());
    if let Some(entry) = active().find(|entry| whole_role(entry.finding)) {
        return Some((entry.finding, FallbackScope::Role));
    }
    if let Some(option) = option {
        let scoped: &[FieldFinding] = if write {
            &[FieldFinding::WriteRejected, FieldFinding::OptionMissing]
        } else {
            &[
                FieldFinding::OptionMissing,
                FieldFinding::OptionRenamed,
                FieldFinding::OptionUnmapped,
            ]
        };
        if let Some(entry) = active().find(|entry| {
            entry.option.as_deref() == Some(option) && scoped.contains(&entry.finding)
        }) {
            return Some((entry.finding, scope_of(entry)));
        }
    }
    if let Some(entry) = active()
        .find(|entry| entry.is_nameless() && entry.issues.iter().any(|mark| mark.issue == *issue))
    {
        return Some((entry.finding, FallbackScope::Issue));
    }
    active()
        .find(|entry| {
            entry.finding == FieldFinding::LabelsConflict && entry.issue.as_ref() == Some(issue)
        })
        .map(|entry| (entry.finding, FallbackScope::Issue))
}

/// How a new finding is identified.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Identity {
    /// A whole-role finding.
    Role,
    /// An option finding with its option's name.
    Option(String),
    /// An option finding whose option the adapter did not name.
    Nameless,
    /// A `labels_conflict` on one issue.
    Issue,
}

/// What one observation saw, before it meets the row.
struct Seen<S: Scale> {
    /// Whether the field was read or written at all, which clears the whole-role findings.
    field_ok: bool,
    /// The option a success read or wrote, whose findings it clears.
    cleared_option: Option<String>,
    /// Whether the issue now reads cleanly, so it leaves the nameless entries.
    leaves_nameless: bool,
    /// Whether the issue no longer conflicts, so its `labels_conflict` clears.
    ends_conflict: bool,
    /// The finding the observation carries.
    finding: Option<(FieldFinding, Identity)>,
    /// An option id observed for a mapped option.
    observed_id: Option<(String, u64)>,
    /// The option the reading concerns, for coverage.
    option: Option<String>,
    /// The reading before coverage.
    base: FieldReading<S>,
    /// A transport error: nothing is recorded.
    transport: bool,
}

/// What `observation` saw, interpreted by `map` against the option ids `options` recorded.
fn seen<S: Scale>(
    map: &FieldMap<S>,
    options: &BTreeMap<String, u64>,
    observation: &Observation,
    last_good: Option<S>,
) -> Seen<S> {
    let default = map.default();
    let fallback_to = |source, finding| FieldReading::Fallback {
        value: default,
        source,
        finding: Some(finding),
    };
    let nothing = || Seen {
        field_ok: false,
        cleared_option: None,
        leaves_nameless: false,
        ends_conflict: false,
        finding: None,
        observed_id: None,
        option: None,
        base: FieldReading::Unset,
        transport: false,
    };
    let transport = Seen {
        transport: true,
        base: match last_good {
            Some(value) => FieldReading::LastGood { value },
            None => FieldReading::Fallback {
                value: default,
                source: ValueSource::Default,
                finding: None,
            },
        },
        ..nothing()
    };
    match observation {
        Observation::Read { result, .. } => match result {
            Err(FieldError::Transport(_) | FieldError::Refused(_) | FieldError::Exhausted(_)) => {
                transport
            }
            Err(FieldError::Field(finding)) => {
                let finding = *finding;
                let (identity, source) = if whole_role(finding) {
                    (Identity::Role, ValueSource::Default)
                } else if finding == FieldFinding::LabelsConflict {
                    (Identity::Issue, ValueSource::Unreadable)
                } else {
                    (Identity::Nameless, ValueSource::Unreadable)
                };
                Seen {
                    finding: Some((finding, identity)),
                    base: fallback_to(source, finding),
                    ..nothing()
                }
            }
            Ok(read) => match (read, read_value(map, read)) {
                (_, ReadValue::Unset) => Seen {
                    field_ok: true,
                    leaves_nameless: true,
                    ends_conflict: true,
                    ..nothing()
                },
                (FieldRead::Value(value), ReadValue::Mapped(option)) => Seen {
                    field_ok: true,
                    cleared_option: Some(option.name.clone()),
                    leaves_nameless: true,
                    ends_conflict: true,
                    observed_id: value.option_id.map(|id| (option.name.clone(), id)),
                    option: Some(option.name.clone()),
                    base: FieldReading::Mapped(option.clone()),
                    ..nothing()
                },
                (FieldRead::Value(value), _) => {
                    let renamed = value.option_id.and_then(|id| {
                        options
                            .iter()
                            .find(|(name, known)| {
                                **known == id && **name != value.name && map.option(name).is_some()
                            })
                            .map(|(name, _)| name.clone())
                    });
                    let (finding, option) = match renamed {
                        Some(name) => (FieldFinding::OptionRenamed, name),
                        None => (FieldFinding::OptionUnmapped, value.name.clone()),
                    };
                    Seen {
                        field_ok: true,
                        ends_conflict: true,
                        finding: Some((finding, Identity::Option(option.clone()))),
                        option: Some(option),
                        base: fallback_to(ValueSource::Unreadable, finding),
                        ..nothing()
                    }
                }
                (_, _) => Seen {
                    field_ok: true,
                    finding: Some((FieldFinding::LabelsConflict, Identity::Issue)),
                    base: fallback_to(ValueSource::Unreadable, FieldFinding::LabelsConflict),
                    ..nothing()
                },
            },
        },
        Observation::Write { option, result, .. } => match result {
            Err(FieldError::Transport(_) | FieldError::Refused(_) | FieldError::Exhausted(_)) => {
                transport
            }
            Err(FieldError::Field(finding)) => {
                let finding = *finding;
                let identity = if whole_role(finding) {
                    Identity::Role
                } else if finding == FieldFinding::LabelsConflict {
                    Identity::Issue
                } else {
                    match option {
                        Some(option) => Identity::Option(option.clone()),
                        None => Identity::Nameless,
                    }
                };
                Seen {
                    finding: Some((finding, identity)),
                    option: option.clone(),
                    base: fallback_to(ValueSource::Default, finding),
                    ..nothing()
                }
            }
            Ok(()) => Seen {
                field_ok: true,
                cleared_option: option.clone(),
                leaves_nameless: true,
                ends_conflict: true,
                option: option.clone(),
                base: match option.as_deref().map(|name| map.option(name)) {
                    None => FieldReading::Unset,
                    Some(Some(mapped)) => FieldReading::Mapped(mapped.clone()),
                    Some(None) => FieldReading::Fallback {
                        value: default,
                        source: ValueSource::Unreadable,
                        finding: None,
                    },
                },
                ..nothing()
            },
        },
    }
}

/// The reading `base` gives once `drift`'s coverage of the observation applies: a whole-role
/// fallback first, then the observation's own fallback, then any other covering entry.
fn reading<S: Scale>(
    map: &FieldMap<S>,
    drift: &[DriftEntry],
    observation: &Observation,
    seen: &Seen<S>,
) -> FieldReading<S> {
    let write = matches!(observation, Observation::Write { .. });
    let covered = covering(drift, observation.issue(), seen.option.as_deref(), write);
    let value = fallback(
        map,
        &covered
            .as_ref()
            .map_or(FallbackScope::Role, |c| c.1.clone()),
    );
    match covered {
        Some((finding, FallbackScope::Role)) => FieldReading::Fallback {
            value,
            source: ValueSource::Default,
            finding: Some(finding),
        },
        _ if seen.transport || matches!(seen.base, FieldReading::Fallback { .. }) => {
            seen.base.clone()
        }
        Some((finding, _)) => FieldReading::Fallback {
            value,
            source: ValueSource::Unreadable,
            finding: Some(finding),
        },
        None => seen.base.clone(),
    }
}

/// Decide what `observation` does to `row`, the role's map being `map`.
///
/// `revision_read` is the row's revision as read before the tracker call, without a lock, so
/// anything committed after it may be newer than what the tracker answered; `now`
/// is the plane's clock, stamped on new and cleared entries; `last_good` is the caller's last
/// good value, given back after a transport error. The rules:
///
/// - **No record.** A transport or `Exhausted` error gives no finding and records nothing. An
///   observation whose `revision_read` is below `checked_revision` started before the last
///   operator check committed, and records nothing either.
/// - **Clearing (the ordering rule).** A success clears an entry, or an issue's place in a
///   nameless one, only when its `since_revision` is at or below `revision_read`. Any read or
///   write of the field clears the whole-role findings; a read or write of an option clears that
///   option's findings; an issue that reads cleanly leaves the nameless entries, which clear when
///   their last issue leaves; an issue that no longer conflicts clears its `labels_conflict`.
/// - **Adding.** A finding with no entry under its identity is added and reported. An active one
///   is kept, a nameless one gaining the issue; a cleared one comes back silently, opened anew.
/// - **State.** `drifted` while any mapping finding is active; back to `unverified` when the last
///   one clears; `labels_conflict` never changes it.
pub fn evaluate<S: Scale>(
    row: &FieldMapRow,
    map: &FieldMap<S>,
    observation: &Observation,
    revision_read: u64,
    now: SystemTime,
    last_good: Option<S>,
) -> Outcome<S> {
    let seen = seen(map, &row.options, observation, last_good);
    let checked_out = row
        .checked_revision
        .is_some_and(|checked| revision_read < checked);
    if seen.transport || checked_out {
        return Outcome {
            reading: reading(map, &row.drift, observation, &seen),
            row: row.clone(),
            records: false,
            changed: false,
            reported: Vec::new(),
        };
    }
    let issue = observation.issue();
    let since = row.revision + 1;
    let mut next = row.clone();
    for entry in next.drift.iter_mut().filter(|entry| entry.is_active()) {
        if entry.is_nameless() {
            if seen.leaves_nameless {
                let before = entry.issues.len();
                entry
                    .issues
                    .retain(|mark| !(mark.issue == *issue && mark.since_revision <= revision_read));
                if entry.issues.is_empty() && before > 0 {
                    entry.cleared_at = Some(now);
                }
            }
            continue;
        }
        if entry.since_revision > revision_read {
            continue;
        }
        let clears = if whole_role(entry.finding) {
            seen.field_ok
        } else if entry.finding == FieldFinding::LabelsConflict {
            seen.ends_conflict && entry.issue.as_ref() == Some(issue)
        } else {
            entry.option.is_some() && entry.option == seen.cleared_option
        };
        if clears {
            entry.cleared_at = Some(now);
        }
    }
    let mut reported = Vec::new();
    if let Some((finding, identity)) = &seen.finding {
        let (option, entry_issue) = match identity {
            Identity::Option(option) => (Some(option.clone()), None),
            Identity::Issue => (None, Some(issue.clone())),
            Identity::Role | Identity::Nameless => (None, None),
        };
        let nameless = *identity == Identity::Nameless;
        let mark = || IssueMark {
            issue: issue.clone(),
            since_revision: since,
        };
        let found = next.drift.iter_mut().find(|entry| {
            entry.finding == *finding && entry.option == option && entry.issue == entry_issue
        });
        match found {
            None => {
                next.drift.push(DriftEntry {
                    finding: *finding,
                    option: option.clone(),
                    issue: entry_issue,
                    issues: if nameless { vec![mark()] } else { Vec::new() },
                    since_revision: since,
                    reported_at: now,
                    opened_at: now,
                    cleared_at: None,
                });
                reported.push(Report {
                    finding: *finding,
                    option,
                    issue: issue.clone(),
                });
            }
            Some(entry) if entry.is_active() => {
                if nameless && !entry.issues.iter().any(|known| known.issue == *issue) {
                    entry.issues.push(mark());
                }
            }
            Some(entry) => {
                entry.cleared_at = None;
                entry.since_revision = since;
                entry.opened_at = now;
                entry.issues = if nameless { vec![mark()] } else { Vec::new() };
            }
        }
    }
    if let Some((name, id)) = &seen.observed_id {
        next.options.insert(name.clone(), *id);
    }
    let drifted = next
        .drift
        .iter()
        .any(|entry| entry.is_active() && entry.finding != FieldFinding::LabelsConflict);
    next.state = match (drifted, row.state) {
        (true, _) => MapState::Drifted,
        (false, MapState::Drifted) => MapState::Unverified,
        (false, state) => state,
    };
    let changed = next.drift != row.drift || next.state != row.state || next.options != row.options;
    if changed {
        next.revision = since;
    }
    next.checked_at = Some(now);
    Outcome {
        reading: reading(map, &next.drift, observation, &seen),
        row: next,
        records: true,
        changed,
        reported,
    }
}

/// The row after an operator check passed against `options`, the option ids the check listed:
/// `ok`, every mapping finding cleared, `revision` raised and `checked_revision` set to it.
/// `labels_conflict` entries are kept, since they concern an issue's labels, not the mapping.
pub fn pass_check(
    row: &FieldMapRow,
    options: BTreeMap<String, u64>,
    now: SystemTime,
) -> FieldMapRow {
    let mut next = row.clone();
    for entry in next
        .drift
        .iter_mut()
        .filter(|entry| entry.is_active() && entry.finding != FieldFinding::LabelsConflict)
    {
        entry.cleared_at = Some(now);
        entry.issues.clear();
    }
    next.state = MapState::Ok;
    next.options = options;
    next.revision = row.revision + 1;
    next.checked_revision = Some(next.revision);
    next.checked_at = Some(now);
    next.full_checked_at = Some(now);
    next
}

/// One finding of an operator check: what drifted, and the option concerned, by name, `None` for
/// `field_missing`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OperatorFinding {
    /// What drifted.
    pub finding: FieldFinding,
    /// The option concerned.
    pub option: Option<String>,
}

/// What an operator check finds when it compares `listed`, the options the tracker lists for the
/// role's field, with `map`, the role's mapping; `listed` is `None` when the field is not there.
/// `row`'s recorded option ids tell a rename.
///
/// - `field_missing` alone when the field is not there;
/// - `option_missing` for each mapped name not listed;
/// - `option_renamed` beside it when a listed option of another name holds the id `row` recorded
///   under the missing name;
/// - `option_unmapped` for each listed name not mapped.
///
/// Every option finding is named, so none is nameless. The findings are sorted by finding name,
/// then option.
pub fn operator_findings<S: Scale>(
    map: &FieldMap<S>,
    listed: Option<&[FieldValue]>,
    row: Option<&FieldMapRow>,
) -> Vec<OperatorFinding> {
    let Some(listed) = listed else {
        return vec![OperatorFinding {
            finding: FieldFinding::FieldMissing,
            option: None,
        }];
    };
    let named = |finding, option: &str| OperatorFinding {
        finding,
        option: Some(option.to_owned()),
    };
    let mut findings = Vec::new();
    for option in map.options() {
        if listed.iter().any(|value| value.name == option.name) {
            continue;
        }
        findings.push(named(FieldFinding::OptionMissing, &option.name));
        let recorded = row.and_then(|row| row.options.get(&option.name));
        if recorded.is_some_and(|id| listed.iter().any(|value| value.option_id == Some(*id))) {
            findings.push(named(FieldFinding::OptionRenamed, &option.name));
        }
    }
    for value in listed {
        if map.option(&value.name).is_none() {
            findings.push(named(FieldFinding::OptionUnmapped, &value.name));
        }
    }
    findings.sort_by(|one, other| {
        (one.finding.as_str(), &one.option).cmp(&(other.finding.as_str(), &other.option))
    });
    findings.dedup();
    findings
}

/// The row after an operator check failed with `findings` against `listed`, the option ids the
/// check listed: `drifted`, each finding added, kept or revived under the raised revision, every
/// other active mapping finding cleared, nameless entries included, since a full listing
/// replaces what passive reads could not name, and `revision` raised with `checked_revision` set
/// to it. `labels_conflict` entries are kept, as [`pass_check`] keeps them.
///
/// `options` becomes `listed`, and keeps the id recorded under each name an `option_missing`
/// finding names, so a rename found once is found again on the next check. `full_checked_at`
/// stays, since the check did not pass.
pub fn fail_check(
    row: &FieldMapRow,
    findings: &[OperatorFinding],
    listed: BTreeMap<String, u64>,
    now: SystemTime,
) -> FieldMapRow {
    let mut next = row.clone();
    let revision = row.revision + 1;
    let found = |entry: &DriftEntry| {
        entry.issue.is_none()
            && findings
                .iter()
                .any(|found| found.finding == entry.finding && found.option == entry.option)
    };
    for entry in next.drift.iter_mut().filter(|entry| {
        entry.is_active() && entry.finding != FieldFinding::LabelsConflict && !found(entry)
    }) {
        entry.cleared_at = Some(now);
        entry.issues.clear();
    }
    for finding in findings {
        let known = next.drift.iter_mut().find(|entry| {
            entry.issue.is_none()
                && entry.finding == finding.finding
                && entry.option == finding.option
        });
        match known {
            Some(entry) if entry.is_active() => {}
            Some(entry) => {
                entry.cleared_at = None;
                entry.since_revision = revision;
                entry.opened_at = now;
                entry.issues.clear();
            }
            None => next.drift.push(DriftEntry {
                finding: finding.finding,
                option: finding.option.clone(),
                issue: None,
                issues: Vec::new(),
                since_revision: revision,
                reported_at: now,
                opened_at: now,
                cleared_at: None,
            }),
        }
    }
    let mut options = listed;
    for finding in findings {
        if finding.finding != FieldFinding::OptionMissing {
            continue;
        }
        if let Some(name) = &finding.option
            && let Some(id) = row.options.get(name)
        {
            options.entry(name.clone()).or_insert(*id);
        }
    }
    let drifted = next
        .drift
        .iter()
        .any(|entry| entry.is_active() && entry.finding != FieldFinding::LabelsConflict);
    next.state = if drifted {
        MapState::Drifted
    } else {
        MapState::Unverified
    };
    next.options = options;
    next.revision = revision;
    next.checked_revision = Some(revision);
    next.checked_at = Some(now);
    next
}

/// The canonical form of a mapping entry: its JSON with every object's keys sorted, with no
/// whitespace. The order does not depend on how the entry was parsed.
pub fn canonical_entry(entry: &Value) -> Vec<u8> {
    canonical_json(entry)
}

/// The sha256 of an entry's canonical form, as lower-case hex: a row's `config_sha256`.
pub fn entry_sha256(entry: &Value) -> String {
    sha256_hex(&canonical_entry(entry))
}

/// A [`LocationReader`] over a work item's settings rows in `job_config` and the blob store: a
/// path read at the pinned commit maps to its row's sha256, and the sha256 to its bytes, with no
/// host call.
///
/// A path pinning did not read reads as absent, and so do one it read and found missing (a row
/// with no sha256) and a file of the definitions location, whose rows are never read: the two
/// locations can share a path and a commit. A row whose blob is missing, or a failing store,
/// fails the read; the cause is kept for [`PinnedLocations::failure`].
///
/// A listing serves only a path with a settings row at the commit: a regular file for a row with a
/// sha256, and nothing there for one without. The rows hold only what pinning read, so they cannot
/// say what any other path holds, and listing one is [`RepoReadError::OutOfRepository`]: a
/// directory, the permission tree and the ceiling among them, whose row is a definitions row.
#[derive(Debug)]
pub struct PinnedLocations<'a, B> {
    rows: &'a [ConfigRow],
    blobs: &'a B,
    failure: Mutex<Option<ResolveError>>,
}

impl<'a, B: BlobStore> PinnedLocations<'a, B> {
    /// A reader over `rows` and `blobs`.
    pub fn new(rows: &'a [ConfigRow], blobs: &'a B) -> Self {
        Self {
            rows,
            blobs,
            failure: Mutex::new(None),
        }
    }

    /// Why a read failed, when a blob was missing or the store failed.
    pub fn failure(&self) -> Option<ResolveError> {
        self.failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn fail(&self, error: ResolveError) -> RepoReadError {
        let detail = error.to_string();
        *self.failure.lock().unwrap_or_else(PoisonError::into_inner) = Some(error);
        RepoReadError::Transport(detail)
    }
}

impl<B: BlobStore> LocationReader for PinnedLocations<'_, B> {
    async fn read(
        &self,
        _location: &Location,
        commit: &RevId,
        path: &RepoPath,
    ) -> Result<Option<Vec<u8>>, RepoReadError> {
        let Some(sha256) = self
            .rows
            .iter()
            .find(|row| {
                row.location == LocationKind::Settings && row.commit == *commit && row.path == *path
            })
            .and_then(|row| row.sha256.clone())
        else {
            return Ok(None);
        };
        match self.blobs.get(&sha256).await {
            Ok(Some(bytes)) => Ok(Some(bytes)),
            Ok(None) => Err(self.fail(ResolveError::MissingBlob { sha256 })),
            Err(error) => Err(self.fail(ResolveError::Blob(error.to_string()))),
        }
    }

    async fn list(
        &self,
        _location: &Location,
        commit: &RevId,
        path: &RepoPath,
    ) -> Result<Listing, RepoReadError> {
        // Documents split from one `config.yaml` share its path and its sha256.
        let row = self
            .rows
            .iter()
            .find(|row| {
                row.location == LocationKind::Settings && row.commit == *commit && row.path == *path
            })
            .ok_or(RepoReadError::OutOfRepository)?;
        Ok(Listing {
            found: row.sha256.is_some().then(|| vcs::Entry {
                path: path.clone(),
                kind: EntryKind::File,
            }),
            ..Listing::default()
        })
    }
}

/// Why a role's mapping could not be resolved at its read point.
#[derive(Clone, Debug, thiserror::Error)]
pub enum ResolveError {
    /// The settings location's head could not be read.
    #[error("the settings head cannot be read: {0}")]
    Host(RepoReadError),
    /// The work item has no pins.
    #[error("the work item has no pins")]
    NoPins,
    /// The pins could not be read.
    #[error("the pins cannot be read: {0}")]
    Pins(String),
    /// A pinned document's blob is not in the store.
    #[error("the blob {sha256} of a pinned document is missing")]
    MissingBlob {
        /// Its sha256.
        sha256: String,
    },
    /// The blob store failed.
    #[error("the blob store failed: {0}")]
    Blob(String),
    /// The mapping could not be read or is refused, the tracker included.
    #[error("the mapping cannot be read: {0}")]
    Config(String),
    /// The field map state could not be read or written.
    #[error("the field map state failed: {0}")]
    Store(String),
}

impl From<PgPinsError> for ResolveError {
    fn from(error: PgPinsError) -> Self {
        Self::Pins(error.to_string())
    }
}

impl From<PgFieldMapsError> for ResolveError {
    fn from(error: PgFieldMapsError) -> Self {
        Self::Store(error.to_string())
    }
}

/// How a resolved mapping stands to the row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Standing {
    /// The row tracks this mapping: observations are recorded.
    Tracked,
    /// The mapping is older than the row's and differs from it: an observation is evaluated
    /// alone and records nothing.
    Stale,
}

/// A role's mapping as read at its read point.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Resolved<S: Scale> {
    /// The row's key.
    pub key: FieldMapKey,
    /// The role's map.
    pub map: FieldMap<S>,
    /// The sha256 of the canonical entry.
    pub sha256: String,
    /// Where the project record pointed the tracker ([`config_source`]).
    pub source: String,
    /// The settings commit it was read at.
    pub commit: RevId,
    /// The time of its read point: the item's `pinned_at`, or the plane's clock read before the
    /// head.
    pub at: SystemTime,
    /// How it stands to the row.
    pub standing: Standing,
}

/// A role's mapping entry as read, with its map.
type Entry<S> = (Value, FieldMap<S>);

/// The entry of role `R` in the mapping document `document`, with its map; `None` when the
/// entry is absent or `off`.
fn entry_of<R: Role>(
    document: &mintswarm_config::Document<MappingDocument>,
) -> Result<Option<Entry<R::Scale>>, ResolveError> {
    let Some(entry) = document
        .typed()
        .fields
        .as_ref()
        .and_then(|fields| fields.get(R::NAME))
    else {
        return Ok(None);
    };
    let mapping = TrackerMapping::from_document(document.typed())
        .map_err(|error| ResolveError::Config(error.to_string()))?;
    Ok(mapping.field_map::<R>().map(|map| (entry.clone(), map)))
}

/// The map of role `R` from its canonical `entry`, as cached; `None` when it does not build.
fn map_of_entry<R: Role>(entry: &Value) -> Option<FieldMap<R::Scale>> {
    let document = MappingDocument {
        fields: Some(json!({ R::NAME: entry })),
        ..MappingDocument::default()
    };
    TrackerMapping::from_document(&document)
        .ok()?
        .field_map::<R>()
}

/// Reads the mapping of tracker `tracker` of `record` at settings commit `commit` through
/// `reads`, and gives role `R`'s entry and map.
async fn read_entry<R: Role, L: LocationReader>(
    reads: &L,
    record: &ProjectRecord,
    tracker: &TrackerKey,
    commit: &RevId,
) -> Result<Option<Entry<R::Scale>>, ResolveError> {
    let document = load_tracker_mapping(reads, record, tracker, commit)
        .await
        .map_err(|error: ProjectConfigError| ResolveError::Config(error.to_string()))?;
    entry_of::<R>(&document)
}

/// How the row is moved, if at all, by a mapping read at `at` with `sha256` at `commit`, and how
/// the mapping stands to it, by the sha-then-age rules: under the row's sha256 a mapping is
/// tracked whatever its age, and moves the row's commit, source and time when it was read at
/// another commit or source and is no older than the row's; under another sha256 a mapping no
/// older than the row's resets it, and an older one is stale. A missing row is inserted.
fn standing(
    row: Option<&FieldMapRow>,
    sha256: &str,
    source: &str,
    commit: &RevId,
    at: SystemTime,
) -> (bool, Standing) {
    match row {
        None => (true, Standing::Tracked),
        Some(row) if row.config_sha256 == sha256 => (
            (row.config_commit != *commit || row.config_source != source) && at >= row.config_at,
            Standing::Tracked,
        ),
        Some(row) if at >= row.config_at => (true, Standing::Tracked),
        Some(_) => (false, Standing::Stale),
    }
}

/// What the project record decides about where tracker `tracker`'s mapping is read: the
/// settings location's repository and path and the mapping name the tracker names, as one text;
/// `None` when the record has no such tracker. A `WorkHead` row's cache holds only while this
/// and the head are unchanged.
pub fn config_source(record: &ProjectRecord, tracker: &TrackerKey) -> Option<String> {
    let entry = record
        .trackers()
        .iter()
        .find(|entry| entry.tracker_key == *tracker)?;
    let location = record.settings();
    Some(format!(
        "{}:{}:mappings/{}",
        location.repository,
        location.path,
        entry.mapping.as_str()
    ))
}

/// The sha256 a row tracks for a role that is off, that of the JSON string `"off"`: an absent
/// entry and every form of `off` give this one. A mapped entry is an object, so it never does.
fn off_sha256() -> String {
    entry_sha256(&json!("off"))
}

/// Tracks an off read of the role of `key`, made at `commit` at time `at`, as a mapping of its
/// own: `row` moves as [`standing`] says, which resets a mapped row no newer than the read and so
/// closes its drift. With no row it writes nothing, since there is no drift to close.
async fn track_off(
    maps: &PgFieldMaps,
    key: &FieldMapKey,
    row: Option<&FieldMapRow>,
    source: Option<&str>,
    commit: &RevId,
    at: SystemTime,
) -> Result<(), ResolveError> {
    let Some(row) = row else {
        return Ok(());
    };
    let source = tracked_source(source, &key.tracker)?;
    let sha256 = off_sha256();
    if standing(Some(row), &sha256, source, commit, at).0 {
        maps.track_config(key, &sha256, source, commit, at).await?;
    }
    Ok(())
}

/// The source of tracker `tracker`'s mapping, which the record names once its mapping loaded.
fn tracked_source<'a>(
    source: Option<&'a str>,
    tracker: &TrackerKey,
) -> Result<&'a str, ResolveError> {
    source.ok_or_else(|| ResolveError::Config(format!("the project has no tracker {tracker}")))
}

/// A role's mapping entry as read at its read point, before the row is moved: the row as read,
/// the entry and its map, the settings commit and the read point's time.
type Read<S> = (Option<FieldMapRow>, Value, FieldMap<S>, RevId, SystemTime);

/// Resolves role `R`'s mapping on tracker `tracker` of `record` at its read point, and moves the
/// row as the sha-then-age rules say. `None` when the entry is absent or `off`, once that is
/// tracked too: a row under another sha256 no newer than the read is reset, which closes its
/// drift, and a failed write fails the call. An off read with no row writes nothing.
///
/// - `PinnedBase` reads through the work item `item`'s pins and `blobs` ([`PinnedLocations`]),
///   with no host call; its time is the item's `pinned_at`.
/// - `WorkHead` reads as [`resolve_head`] does.
pub async fn resolve<R: Role, H: PinHost, B: BlobStore>(
    maps: &PgFieldMaps,
    pins: &PgPins,
    host: &H,
    blobs: &B,
    record: &ProjectRecord,
    tracker: &TrackerKey,
    item: &WorkItemId,
) -> Result<Option<Resolved<R::Scale>>, ResolveError> {
    let key = FieldMapKey::of::<R>(record.id().clone(), tracker.clone());
    let source = config_source(record, tracker);
    let read = match R::READ_POINT {
        ReadPoint::PinnedBase => {
            let (row, pinned_at) = maps.get(&key, Some(item)).await?;
            let pinned_at = pinned_at.ok_or(ResolveError::NoPins)?;
            let item_pins = pins.get(item).await?.ok_or(ResolveError::NoPins)?;
            let reads = PinnedLocations::new(&item_pins.rows, blobs);
            let commit = item_pins.pins.settings.clone();
            let read = read_entry::<R, _>(&reads, record, tracker, &commit).await;
            if let Some(failure) = reads.failure() {
                return Err(failure);
            }
            let Some((entry, map)) = read? else {
                track_off(
                    maps,
                    &key,
                    row.as_ref(),
                    source.as_deref(),
                    &commit,
                    pinned_at,
                )
                .await?;
                return Ok(None);
            };
            (row, entry, map, commit, pinned_at)
        }
        ReadPoint::WorkHead => {
            match read_head::<R, H, B>(maps, host, blobs, record, tracker, &key, source.as_deref())
                .await?
            {
                Some(read) => read,
                None => return Ok(None),
            }
        }
    };
    track(maps, key, source.as_deref(), tracker, read).await
}

/// Resolves role `R`'s mapping on tracker `tracker` of `record` at the head of the settings
/// location, whatever the role's read point, and moves the row as [`resolve`] does: the
/// `WorkHead` read point, which the operator's `project fields check` reads every role at.
///
/// It reads the plane's clock, then the head through `host`. When the row's `config_commit` is
/// that head and its `config_source` is what the record now decides ([`config_source`]), a row
/// tracking the role as off gives `None` at once, and any other gives the entry from `blobs`
/// under its sha256. Otherwise the entry is read through `host`, and its canonical bytes are put
/// in `blobs`.
pub async fn resolve_head<R: Role, H: PinHost, B: BlobStore>(
    maps: &PgFieldMaps,
    host: &H,
    blobs: &B,
    record: &ProjectRecord,
    tracker: &TrackerKey,
) -> Result<Option<Resolved<R::Scale>>, ResolveError> {
    let key = FieldMapKey::of::<R>(record.id().clone(), tracker.clone());
    let source = config_source(record, tracker);
    match read_head::<R, H, B>(maps, host, blobs, record, tracker, &key, source.as_deref()).await? {
        Some(read) => track(maps, key, source.as_deref(), tracker, read).await,
        None => Ok(None),
    }
}

/// Reads role `R`'s entry at the head of the settings location, as [`resolve_head`] describes;
/// `None` when it is absent or `off`, once that is tracked.
async fn read_head<R: Role, H: PinHost, B: BlobStore>(
    maps: &PgFieldMaps,
    host: &H,
    blobs: &B,
    record: &ProjectRecord,
    tracker: &TrackerKey,
    key: &FieldMapKey,
    source: Option<&str>,
) -> Result<Option<Read<R::Scale>>, ResolveError> {
    let now = maps.clock().await?;
    let location = record.settings();
    let head = host
        .branch_head(&HostedRepo::of_location(location), &location.git_ref)
        .await
        .map_err(ResolveError::Host)?;
    let (row, _) = maps.get(key, None).await?;
    let cached = match row
        .as_ref()
        .filter(|row| row.config_commit == head && Some(row.config_source.as_str()) == source)
    {
        Some(row) if row.config_sha256 == off_sha256() => return Ok(None),
        Some(row) => blobs
            .get(&row.config_sha256)
            .await
            .map_err(|error| ResolveError::Blob(error.to_string()))?
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .and_then(|entry| map_of_entry::<R>(&entry).map(|map| (entry, map))),
        None => None,
    };
    let (entry, map) = match cached {
        Some(hit) => hit,
        None => {
            let reads = HostedLocations::new(host);
            let Some((entry, map)) = read_entry::<R, _>(&reads, record, tracker, &head).await?
            else {
                track_off(maps, key, row.as_ref(), source, &head, now).await?;
                return Ok(None);
            };
            let bytes = canonical_entry(&entry);
            blobs
                .put(&sha256_hex(&bytes), &bytes)
                .await
                .map_err(|error| ResolveError::Blob(error.to_string()))?;
            (entry, map)
        }
    };
    Ok(Some((row, entry, map, head, now)))
}

/// Moves the row of `key` for the entry `read` as the sha-then-age rules say, and gives the
/// resolved mapping.
async fn track<S: Scale>(
    maps: &PgFieldMaps,
    key: FieldMapKey,
    source: Option<&str>,
    tracker: &TrackerKey,
    read: Read<S>,
) -> Result<Option<Resolved<S>>, ResolveError> {
    let (row, entry, map, commit, at) = read;
    let sha256 = entry_sha256(&entry);
    let source = tracked_source(source, tracker)?;
    let (moves, standing) = standing(row.as_ref(), &sha256, source, &commit, at);
    if moves {
        maps.track_config(&key, &sha256, source, &commit, at)
            .await?;
    }
    let source = source.to_owned();
    Ok(Some(Resolved {
        key,
        map,
        sha256,
        source,
        commit,
        at,
        standing,
    }))
}

/// A new finding, as the operator is warned of it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriftWarning {
    /// The row's key.
    pub key: FieldMapKey,
    /// The finding.
    pub report: Report,
    /// The sha256 of the mapping entry it was found under.
    pub config_sha256: String,
}

/// Where operator warnings about drift go.
pub trait OperatorWarnings: Send + Sync {
    /// Warns the operator of a new finding.
    fn warn(&self, warning: &DriftWarning);
}

/// Operator warnings as `tracing` warnings.
#[derive(Clone, Copy, Debug, Default)]
pub struct TracingWarnings;

impl OperatorWarnings for TracingWarnings {
    fn warn(&self, warning: &DriftWarning) {
        let report = &warning.report;
        tracing::warn!(
            target: "field_maps",
            project = %warning.key.project.0,
            tracker = %warning.key.tracker,
            role = warning.key.role,
            finding = report.finding.as_str(),
            option = report.option.as_deref().unwrap_or(""),
            issue = report.issue.0,
            config_sha256 = %warning.config_sha256,
            "the field role drifted from its mapping and runs on its default in the finding's \
             scope; check the tracker field against the mapping's fields entry for the role, \
             then fix the field or the mapping, or run the operator's fields check once fixed"
        );
    }
}

/// The job that read or wrote, the subject of its `field_map_drift` events.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ObservingJob {
    /// The job.
    pub id: JobId,
    /// The job's project.
    pub project: ProjectId,
    /// The job's tracker number.
    pub issue: IssueNumber,
}

/// What [`read_role`] and [`observe_write`] read and record through.
#[derive(Debug)]
pub struct FieldMapsContext<'a, H, B, W> {
    /// The field map state.
    pub maps: &'a PgFieldMaps,
    /// The work items' pins.
    pub pins: &'a PgPins,
    /// The hosting integration, for `WorkHead` roles.
    pub host: &'a H,
    /// The blob store.
    pub blobs: &'a B,
    /// Where new findings are warned of.
    pub warnings: &'a W,
    /// The project.
    pub record: &'a ProjectRecord,
    /// The tracker, by its key.
    pub tracker: &'a TrackerKey,
}

/// Resolves role `R`, logging a failure.
async fn resolved<R: Role, H: PinHost, B: BlobStore, W>(
    context: &FieldMapsContext<'_, H, B, W>,
    item: &WorkItemId,
) -> Result<Option<Resolved<R::Scale>>, ()> {
    resolve::<R, H, B>(
        context.maps,
        context.pins,
        context.host,
        context.blobs,
        context.record,
        context.tracker,
        item,
    )
    .await
    .map_err(|error| {
        tracing::warn!(
            target: "field_maps",
            project = %context.record.id().0,
            tracker = %context.tracker,
            role = R::NAME,
            %error,
            "the field role's mapping cannot be resolved; the read records nothing"
        );
    })
}

/// The row's revision, read without a lock before the tracker call, for the ordering and
/// check rules; `None` when the mapping is stale or the row cannot be read, so the observation
/// is evaluated alone and records nothing. A missing row reads as revision 0.
async fn revision_before<S: Scale, H, B, W>(
    context: &FieldMapsContext<'_, H, B, W>,
    resolved: &Resolved<S>,
) -> Option<u64> {
    if resolved.standing == Standing::Stale {
        return None;
    }
    match context.maps.get(&resolved.key, None).await {
        Ok((row, _)) => Some(row.map_or(0, |row| row.revision)),
        Err(error) => {
            tracing::warn!(target: "field_maps", role = resolved.key.role, %error,
                "the field map row cannot be read; the observation records nothing");
            None
        }
    }
}

/// Checks `observation` against `resolved` with `revision_read`, the revision read before the
/// tracker call, and records it, warning of each new finding after the commit. With no revision
/// read it is evaluated alone and records nothing.
async fn check<S: Scale, H, B, W: OperatorWarnings>(
    context: &FieldMapsContext<'_, H, B, W>,
    resolved: &Resolved<S>,
    job: &ObservingJob,
    observation: Observation,
    revision_read: Option<u64>,
    last_good: Option<S>,
) -> FieldReading<S> {
    let Some(revision_read) = revision_read else {
        let alone = FieldMapRow::fresh(
            resolved.sha256.clone(),
            resolved.source.clone(),
            resolved.commit.clone(),
            resolved.at,
        );
        return evaluate(
            &alone,
            &resolved.map,
            &observation,
            0,
            resolved.at,
            last_good,
        )
        .reading;
    };
    let observed = context
        .maps
        .observe(
            &resolved.key,
            &resolved.sha256,
            revision_read,
            job,
            &observation,
            &resolved.map,
            last_good,
        )
        .await;
    for report in &observed.reported {
        context.warnings.warn(&DriftWarning {
            key: resolved.key.clone(),
            report: report.clone(),
            config_sha256: resolved.sha256.clone(),
        });
    }
    observed.reading
}

/// Reads role `R` on `issue` for `job` of work item `item`: resolves the mapping at the role's
/// read point, reads the row's revision, reads the field through `fields`, checks and records
/// the read against that revision, and warns of each
/// new finding after the commit. `None` when the role's entry is absent or `off`.
///
/// It always gives a reading: an unresolved mapping gives [`FieldReading::Unresolved`] with
/// `last_good`, and a recording failure the reading evaluated against the unlocked row; both are
/// logged and record nothing.
pub async fn read_role<R, F, H, B, W>(
    context: &FieldMapsContext<'_, H, B, W>,
    fields: &F,
    job: &ObservingJob,
    item: &WorkItemId,
    issue: IssueNumber,
    last_good: Option<R::Scale>,
) -> Option<FieldReading<R::Scale>>
where
    R: Role,
    F: Fields,
    H: PinHost,
    B: BlobStore,
    W: OperatorWarnings,
{
    read_role_observed::<R, F, H, B, W>(context, fields, job, item, issue, last_good)
        .await
        .map(|(reading, _)| reading)
}

/// [`read_role`], also giving the [`FieldRead`] the tracker answered, `None` when the read
/// returned an error or was not made because the mapping could not be resolved.
pub async fn read_role_observed<R, F, H, B, W>(
    context: &FieldMapsContext<'_, H, B, W>,
    fields: &F,
    job: &ObservingJob,
    item: &WorkItemId,
    issue: IssueNumber,
    last_good: Option<R::Scale>,
) -> Option<(FieldReading<R::Scale>, Option<FieldRead>)>
where
    R: Role,
    F: Fields,
    H: PinHost,
    B: BlobStore,
    W: OperatorWarnings,
{
    let resolved = match resolved::<R, H, B, W>(context, item).await {
        Ok(Some(resolved)) => resolved,
        Ok(None) => return None,
        Err(()) => return Some((FieldReading::Unresolved { last_good }, None)),
    };
    Some(read_resolved_observed(context, &resolved, fields, job, issue, last_good).await)
}

/// Reads the field of the mapping `resolved`, which the caller resolved once with [`resolve`],
/// on `issue` for `job`: reads the row's revision, reads the field through `fields`, checks and
/// records the read against that revision, and warns of each new finding after the commit, as
/// [`read_role`] does. Gives the reading and the [`FieldRead`] the tracker answered, `None` when
/// the read returned an error.
pub async fn read_resolved_observed<S, F, H, B, W>(
    context: &FieldMapsContext<'_, H, B, W>,
    resolved: &Resolved<S>,
    fields: &F,
    job: &ObservingJob,
    issue: IssueNumber,
    last_good: Option<S>,
) -> (FieldReading<S>, Option<FieldRead>)
where
    S: Scale,
    F: Fields,
    W: OperatorWarnings,
{
    let revision_read = revision_before(context, resolved).await;
    let result = fields
        .read_field(issue.clone(), &resolved.map.field_ref())
        .await;
    let read = result.as_ref().ok().cloned();
    let observation = Observation::Read { issue, result };
    let reading = check(
        context,
        resolved,
        job,
        observation,
        revision_read,
        last_good,
    )
    .await;
    (reading, read)
}

/// Writes `option` of role `R` on `issue` for `job` of work item `item`, `None` clearing the
/// field: resolves the mapping as [`read_role`] does, writes through `fields`, and checks and
/// records the result. Nothing is written when the mapping cannot be resolved.
pub async fn observe_write<R, F, H, B, W>(
    context: &FieldMapsContext<'_, H, B, W>,
    fields: &F,
    job: &ObservingJob,
    item: &WorkItemId,
    issue: IssueNumber,
    option: Option<&str>,
) -> Option<FieldReading<R::Scale>>
where
    R: Role,
    F: Fields,
    H: PinHost,
    B: BlobStore,
    W: OperatorWarnings,
{
    let resolved = match resolved::<R, H, B, W>(context, item).await {
        Ok(Some(resolved)) => resolved,
        Ok(None) => return None,
        Err(()) => return Some(FieldReading::Unresolved { last_good: None }),
    };
    let revision_read = revision_before(context, &resolved).await;
    let result = fields
        .set_field(issue.clone(), &resolved.map.field_ref(), option)
        .await;
    let observation = Observation::Write {
        issue,
        option: option.map(str::to_owned),
        result,
    };
    Some(check(context, &resolved, job, observation, revision_read, None).await)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, UNIX_EPOCH};

    use mintswarm_domain::field::FieldFinding;
    use mintswarm_domain::ids::IssueNumber;
    use serde_json::json;

    use super::{DriftEntry, IssueMark, canonical_entry, entry_sha256, off_sha256};

    #[test]
    fn key_order_does_not_change_the_sha256() {
        let one =
            json!({"source": "field", "field": "Effort", "options": [{"name": "M", "range": "M"}]});
        let two: serde_json::Value = serde_json::from_str(
            r#"{"options": [{"range": "M", "name": "M"}], "field": "Effort", "source": "field"}"#,
        )
        .unwrap();
        assert_eq!(canonical_entry(&one), canonical_entry(&two));
        assert_eq!(entry_sha256(&one), entry_sha256(&two));
        assert_eq!(
            String::from_utf8(canonical_entry(&one)).unwrap(),
            r#"{"field":"Effort","options":[{"name":"M","range":"M"}],"source":"field"}"#
        );
        let other =
            json!({"source": "field", "field": "Size", "options": [{"name": "M", "range": "M"}]});
        assert_ne!(entry_sha256(&one), entry_sha256(&other));
    }

    #[test]
    fn a_drift_entry_round_trips_through_json() {
        let entry = DriftEntry {
            finding: FieldFinding::OptionUnmapped,
            option: None,
            issue: None,
            issues: vec![IssueMark {
                issue: IssueNumber(7),
                since_revision: 3,
            }],
            since_revision: 3,
            reported_at: UNIX_EPOCH + Duration::from_micros(1_700_000_000_000_001),
            opened_at: UNIX_EPOCH + Duration::from_micros(1_700_000_000_000_003),
            cleared_at: Some(UNIX_EPOCH + Duration::from_micros(1_700_000_000_000_002)),
        };
        assert_eq!(DriftEntry::from_json(&entry.to_json()).unwrap(), entry);
        let conflict = DriftEntry {
            finding: FieldFinding::LabelsConflict,
            option: None,
            issue: Some(IssueNumber(9)),
            issues: Vec::new(),
            since_revision: 1,
            reported_at: UNIX_EPOCH,
            opened_at: UNIX_EPOCH,
            cleared_at: None,
        };
        assert_eq!(
            DriftEntry::from_json(&conflict.to_json()).unwrap(),
            conflict
        );
        assert!(DriftEntry::from_json(&json!({"finding": "nope"})).is_err());
    }

    #[test]
    fn an_entry_without_opened_at_opened_when_it_was_reported() {
        let mut stored = json!({
            "finding": "field_missing",
            "since_revision": 1,
            "reported_at": 5,
        });
        let reported = UNIX_EPOCH + Duration::from_micros(5);
        for value in [None, Some(json!(null))] {
            if let Some(value) = value {
                stored["opened_at"] = value;
            }
            let entry = DriftEntry::from_json(&stored).unwrap();
            assert_eq!((entry.reported_at, entry.opened_at), (reported, reported));
        }
        stored["opened_at"] = json!(7);
        let entry = DriftEntry::from_json(&stored).unwrap();
        assert_eq!(entry.opened_at, UNIX_EPOCH + Duration::from_micros(7));
        for malformed in [json!("7"), json!(-7), json!(true), json!([])] {
            stored["opened_at"] = malformed;
            assert!(DriftEntry::from_json(&stored).is_err(), "{stored}");
        }
    }

    #[test]
    fn an_off_role_has_a_sha256_no_mapped_entry_gives() {
        assert_eq!(canonical_entry(&json!("off")), b"\"off\"");
        assert_ne!(off_sha256(), entry_sha256(&json!({"source": "off"})));
    }
}
