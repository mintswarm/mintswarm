//! `meta.trackers`: the trackers the corpus was last synced with, design #848 §6.2 and §7.1.
//!
//! The column holds a JSON array with one object per tracker, in the order synced:
//! `tracker_key`, `locator` (`owner/name` on GitHub), `role` (`tracking` or `source`) and `since`,
//! the cursor of the tracker's next incremental pass in GitHub's form `YYYY-MM-DDTHH:MM:SSZ`, or
//! `null` before a pass has completed. NULL in the column reads as no trackers. The GitHub source
//! writes it at the end of each pass; the seed reads it to resolve `owner/repo#N` references, and
//! the full pass compares it with the project setup.

use mintswarm_domain::ids::TrackerKey;
use mintswarm_domain::project::TrackerRole;
use serde::Deserialize;

use super::store::CorpusError;

/// The column the errors name.
const COLUMN: &str = "meta.trackers";

/// One tracker the corpus was synced with, and where its next incremental pass starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SyncedTracker {
    /// The tracker's key in the project.
    pub tracker_key: TrackerKey,
    /// The tracker's locator, `owner/name` on GitHub.
    pub locator: String,
    /// What the factory does with the tracker.
    pub role: TrackerRole,
    /// The cursor of the next incremental pass, as `YYYY-MM-DDTHH:MM:SSZ`; `None` before a pass.
    pub since: Option<String>,
}

/// A tracker as the JSON holds it.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Raw {
    tracker_key: String,
    locator: String,
    role: String,
    since: Option<String>,
}

/// The trackers `text` holds; `None` is no trackers, and a value of another shape, a key that
/// is not a tracker key or a role that is not one is [`CorpusError::Value`].
pub fn parse(text: Option<&str>) -> Result<Vec<SyncedTracker>, CorpusError> {
    let Some(text) = text else {
        return Ok(Vec::new());
    };
    let malformed = || CorpusError::Value {
        column: COLUMN,
        value: text.to_owned(),
    };
    let raw: Vec<Raw> = serde_json::from_str(text).map_err(|_| malformed())?;
    raw.into_iter()
        .map(|raw| {
            let role = TrackerRole::ALL
                .iter()
                .copied()
                .find(|role| role.as_str() == raw.role)
                .ok_or_else(malformed)?;
            Ok(SyncedTracker {
                tracker_key: TrackerKey::new(raw.tracker_key).map_err(|_| malformed())?,
                locator: raw.locator,
                role,
                since: raw.since,
            })
        })
        .collect()
}

/// `trackers` as the JSON array the column holds.
pub fn to_json(trackers: &[SyncedTracker]) -> String {
    serde_json::Value::Array(
        trackers
            .iter()
            .map(|tracker| {
                serde_json::json!({
                    "tracker_key": tracker.tracker_key.as_str(),
                    "locator": tracker.locator,
                    "role": tracker.role.as_str(),
                    "since": tracker.since,
                })
            })
            .collect(),
    )
    .to_string()
}
