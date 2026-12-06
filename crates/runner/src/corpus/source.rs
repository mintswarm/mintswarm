//! The corpus sources, design #848 §7: where the changes the store applies come from.
//!
//! A [`CorpusSource`] compares what its tracker holds with what the corpus holds, seen through
//! a [`StoredView`], and gives the differences as numbered [`Change`]s in a [`Pass`], with the
//! head the writer records once every change has applied. [`github::GitHubSource`] reads the
//! project's GitHub trackers; the plane feed is the second source (planned), and only it serves
//! [`CorpusSource::snapshot`].

pub mod github;

use mintswarm_domain::corpus::DocumentKey;
use mintswarm_domain::ids::{IssueNumber, TrackerKey};

use super::apply::Change;
use super::store::{CorpusError, CorpusReader, CorpusWriter};
use super::stored::{self, AuthorRow, StoredDocument, StoredItem};
use super::trackers::SyncedTracker;

/// What a source reads of the corpus it numbers its changes against.
pub trait StoredView {
    /// The last applied change, `meta.seq`.
    fn seq(&self) -> Result<i64, CorpusError>;

    /// The trackers the corpus was last synced with, `meta.trackers`.
    fn trackers(&self) -> Result<Vec<SyncedTracker>, CorpusError>;

    /// When the last full pass listed, `meta.full_pass_at`, `None` when there was none.
    fn full_pass_at(&self) -> Result<Option<String>, CorpusError>;

    /// Every document not marked deleted, by tracker key, number and part: the item, then the
    /// comments by id, then the artefacts.
    fn live_documents(&self) -> Result<Vec<DocumentKey>, CorpusError>;

    /// The stored record of `tracker#number`, `None` when there is none.
    fn item(
        &self,
        tracker: &TrackerKey,
        number: &IssueNumber,
    ) -> Result<Option<StoredItem>, CorpusError>;

    /// The stored hashes of the document `key`, `None` when there is none.
    fn document(&self, key: &DocumentKey) -> Result<Option<StoredDocument>, CorpusError>;

    /// The items of `tracker` whose stored parent is `tracker#parent`, ascending.
    fn children(
        &self,
        tracker: &TrackerKey,
        parent: &IssueNumber,
    ) -> Result<Vec<IssueNumber>, CorpusError>;

    /// The `authors` cache of `tracker`.
    fn authors(&self, tracker: &TrackerKey) -> Result<Vec<AuthorRow>, CorpusError>;
}

/// The view of a corpus that holds nothing: a missing file, one of another schema version, and
/// one `--rebuild` recreates.
#[derive(Clone, Copy, Debug, Default)]
pub struct EmptyCorpus;

impl StoredView for EmptyCorpus {
    fn seq(&self) -> Result<i64, CorpusError> {
        Ok(0)
    }

    fn trackers(&self) -> Result<Vec<SyncedTracker>, CorpusError> {
        Ok(Vec::new())
    }

    fn full_pass_at(&self) -> Result<Option<String>, CorpusError> {
        Ok(None)
    }

    fn live_documents(&self) -> Result<Vec<DocumentKey>, CorpusError> {
        Ok(Vec::new())
    }

    fn item(&self, _: &TrackerKey, _: &IssueNumber) -> Result<Option<StoredItem>, CorpusError> {
        Ok(None)
    }

    fn document(&self, _: &DocumentKey) -> Result<Option<StoredDocument>, CorpusError> {
        Ok(None)
    }

    fn children(&self, _: &TrackerKey, _: &IssueNumber) -> Result<Vec<IssueNumber>, CorpusError> {
        Ok(Vec::new())
    }

    fn authors(&self, _: &TrackerKey) -> Result<Vec<AuthorRow>, CorpusError> {
        Ok(Vec::new())
    }
}

/// [`StoredView`] over a type that holds a corpus connection.
macro_rules! stored_view {
    ($type:ty) => {
        impl StoredView for $type {
            fn seq(&self) -> Result<i64, CorpusError> {
                <$type>::seq(self)
            }

            fn trackers(&self) -> Result<Vec<SyncedTracker>, CorpusError> {
                <$type>::trackers(self)
            }

            fn full_pass_at(&self) -> Result<Option<String>, CorpusError> {
                <$type>::full_pass_at(self)
            }

            fn live_documents(&self) -> Result<Vec<DocumentKey>, CorpusError> {
                stored::live_documents(self.conn())
            }

            fn item(
                &self,
                tracker: &TrackerKey,
                number: &IssueNumber,
            ) -> Result<Option<StoredItem>, CorpusError> {
                stored::item(self.conn(), tracker, number)
            }

            fn document(&self, key: &DocumentKey) -> Result<Option<StoredDocument>, CorpusError> {
                stored::document(self.conn(), key)
            }

            fn children(
                &self,
                tracker: &TrackerKey,
                parent: &IssueNumber,
            ) -> Result<Vec<IssueNumber>, CorpusError> {
                stored::children(self.conn(), tracker, parent)
            }

            fn authors(&self, tracker: &TrackerKey) -> Result<Vec<AuthorRow>, CorpusError> {
                stored::authors(self.conn(), tracker)
            }
        }
    };
}

stored_view!(CorpusReader);
stored_view!(CorpusWriter);

/// What a pass ends with: the trackers to record in `meta.trackers`, the `authors` rows to
/// cache and, after a full pass, the `meta.full_pass_at` to record, written after every change
/// has applied.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Head {
    /// The trackers synced, each with the cursor of its next pass.
    pub trackers: Vec<SyncedTracker>,
    /// The permissions read in the pass, by tracker.
    pub authors: Vec<(TrackerKey, AuthorRow)>,
    /// The item listing's `Date` after a full pass, `None` after an incremental one.
    pub full_pass_at: Option<String>,
}

/// One pass of a source: its changes, numbered from `from_seq + 1`, and its head.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Pass {
    /// The `meta.seq` the changes were numbered after.
    pub from_seq: i64,
    /// The changes, in order.
    pub changes: Vec<Change>,
    /// What the writer records once every change has applied.
    pub head: Head,
}

/// Why a source gave no pass.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    /// The source does not serve this call.
    #[error("the {0} source does not serve snapshots")]
    Unsupported(&'static str),
    /// A tracker read failed. The text is `context` alone; the underlying error is only the
    /// `source()`.
    #[error("{context}")]
    Read {
        /// What was being read.
        context: String,
        /// The underlying error.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// What the tracker or the project's config gave cannot be used.
    #[error("{0}")]
    Unusable(String),
    /// The corpus could not be read.
    #[error(transparent)]
    Corpus(#[from] CorpusError),
}

/// A source of corpus changes.
pub trait CorpusSource {
    /// The changes that bring the corpus `stored` shows in step with the source, numbered from
    /// `seq + 1`, where `seq` is the `meta.seq` they will be applied after, and the head to
    /// record after them. Nothing is written.
    fn changes(&mut self, seq: i64, stored: &dyn StoredView) -> Result<Pass, SourceError>;

    /// Every current document of the source, for a corpus too far behind to follow its changes:
    /// the plane feed's resync. A source without snapshots answers
    /// [`SourceError::Unsupported`].
    fn snapshot(&mut self) -> Result<Pass, SourceError>;
}
