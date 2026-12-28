//! The places an attempt runs in: its tree and harness directory, from a [`TreeSource`], and its
//! tool directory, from a [`ToolSource`].
//!
//! In production the tree is a work root's `repos/<repo-key>/`, emptied and cloned afresh from
//! its snapshot before every attempt ([`SnapshotTree`]), and the tool directory is the
//! `msw-vcs`/`msw-tracker` directory of [`crate::exec::tools`] ([`ServedTools`]). Tests give
//! plain directories instead.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use mintswarm_domain::ids::{RepoKey, RevId};
use mintswarm_domain::vcs::Vcs;

use crate::exec::git::{CloneMode, GitError, GitStore, Snapshots, WorkRoot};
use crate::exec::tools::{RequestSink, SharedOpenEmbedder, ToolDir, ToolError, TrackerJob};

/// Where one attempt runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Places {
    /// The tree, the harness's working directory, with the job inputs under
    /// `.mintswarm/job/inputs/`.
    pub tree: PathBuf,
    /// The harness directory, which gets the attempt files; emptied before each attempt.
    pub harness_dir: PathBuf,
}

/// Why the places of an attempt could not be prepared.
#[derive(Debug, thiserror::Error)]
pub enum PlaceError {
    /// The tree could not be emptied or cloned.
    #[error(transparent)]
    Git(#[from] GitError),
    /// The tool directory could not be opened.
    #[error(transparent)]
    Tools(#[from] ToolError),
    /// A stand-in's own failure.
    #[error("{0}")]
    Other(String),
}

/// The source of an attempt's tree and harness directory.
pub trait TreeSource {
    /// A fresh tree for the next attempt, and its harness directory.
    fn prepare(&self) -> Result<Places, PlaceError>;
}

/// An open tool directory, kept for the attempt and closed when dropped.
pub trait OpenTools {
    /// The directory, the stage's first `PATH` entry.
    fn path(&self) -> &Path;
}

impl OpenTools for ToolDir {
    fn path(&self) -> &Path {
        ToolDir::path(self)
    }
}

/// The source of an attempt's tool directory.
pub trait ToolSource {
    /// Opens the tool directory of the attempt `attempt_id`.
    fn open(&self, attempt_id: &str) -> Result<Box<dyn OpenTools>, PlaceError>;
}

/// A work root's tree of one repository, emptied and cloned afresh from the snapshot of `rev`
/// before each attempt.
#[derive(Debug)]
pub struct SnapshotTree {
    /// The work root.
    pub root: WorkRoot,
    /// The repository's snapshots.
    pub snapshots: Arc<Snapshots>,
    /// The repository's store.
    pub store: Arc<GitStore>,
    /// The commit the tree is cloned from.
    pub rev: RevId,
    /// The repository.
    pub repo: RepoKey,
    /// Whether files are cloned or copied.
    pub mode: CloneMode,
}

impl TreeSource for SnapshotTree {
    fn prepare(&self) -> Result<Places, PlaceError> {
        self.root.empty_tree(&self.repo)?;
        let (workspace, _) = self.root.clone_tree(
            &self.snapshots,
            &self.store,
            &self.rev,
            &self.repo,
            self.mode,
        )?;
        Ok(Places {
            tree: workspace.path,
            harness_dir: self.root.harness(),
        })
    }
}

/// The tool directory of [`crate::exec::tools`], serving the job of `base` and `head` and the
/// corpus at `corpus_dir`.
pub struct ServedTools<V> {
    /// The directory the client binaries are copied from.
    pub clients_dir: PathBuf,
    /// The job's VCS.
    pub vcs: Arc<V>,
    /// The job's base.
    pub base: RevId,
    /// The job's head.
    pub head: RevId,
    /// The corpus directory `msw-tracker` serves.
    pub corpus_dir: PathBuf,
    /// Opens the corpus's embedder.
    pub embedder: Arc<SharedOpenEmbedder>,
    /// Where every request is recorded.
    pub sink: Arc<dyn RequestSink>,
}

impl<V> ToolSource for ServedTools<V>
where
    V: Vcs<Error = GitError> + 'static,
{
    fn open(&self, attempt_id: &str) -> Result<Box<dyn OpenTools>, PlaceError> {
        let embedder = Arc::clone(&self.embedder);
        let dir = ToolDir::create(
            attempt_id,
            &self.clients_dir,
            Arc::clone(&self.vcs),
            self.base.clone(),
            self.head.clone(),
            TrackerJob {
                corpus_dir: self.corpus_dir.clone(),
                embedder: Box::new(move |path| embedder(path)),
            },
            Arc::clone(&self.sink),
        )?;
        Ok(Box::new(dir))
    }
}
