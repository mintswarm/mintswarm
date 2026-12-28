//! Handle registries for tests: one tracker under [`tracker_key`], tracking or a source.

use std::sync::Arc;

use mintswarm_domain::ids::TrackerKey;
use mintswarm_domain::project::TrackerRole;

use crate::tracker::handles::TrackerHandles;

/// The key of the one tracker of [`tracking_handles`] and [`source_handles`]: `octo--widgets`.
pub fn tracker_key() -> TrackerKey {
    TrackerKey::new("octo--widgets").expect("a tracker key")
}

/// The registry of one tracking tracker under [`tracker_key`], with `tracker` as its handle.
pub fn tracking_handles<T>(tracker: Arc<T>) -> Arc<TrackerHandles<T>> {
    Arc::new(TrackerHandles::new([(
        tracker_key(),
        TrackerRole::Tracking,
        Some(tracker),
    )]))
}

/// The registry of one source tracker under [`tracker_key`], with `tracker` as its handle.
pub fn source_handles<T>(tracker: Arc<T>) -> Arc<TrackerHandles<T>> {
    Arc::new(TrackerHandles::new([(
        tracker_key(),
        TrackerRole::Source,
        Some(tracker),
    )]))
}
