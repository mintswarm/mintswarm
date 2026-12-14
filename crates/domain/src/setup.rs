//! A project's setup: the choices made when a repository is set up for the factory, which no
//! party discovers for itself.
//!
//! The **work branch** is the branch the factory integrates into: its config is read at the work
//! branch's head, work is based on it and lands into it. It defaults to the repository's default
//! branch at setup time, but may be any branch the owner's flow needs. It is not a key of
//! `.mintswarm/config.yaml`, which itself lives on the work branch.
//!
//! The **required CI checks** are the check names github-actions posts on every pull request
//! into the work branch, which the keeper's merge guard requires to succeed. A setup that names
//! none of its own has [`DEFAULT_REQUIRED_CI`]; an explicit empty list means that no particular
//! CI check is required.

use std::fmt;

use crate::hosting::{RepoReadError, RepoReads};
use crate::vcs::BranchName;

/// A project's setup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectSetup {
    /// The branch the factory integrates into.
    pub work_branch: BranchName,
    /// The required CI checks as the setup lists them, `None` when it names none of its own.
    /// [`ProjectSetup::required_ci`] gives the names in force.
    pub required_ci: Option<Vec<String>>,
}

/// The required CI checks of a setup that lists none of its own.
pub const DEFAULT_REQUIRED_CI: &[&str] = &["gates"];

/// Why a setup value is refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SetupError {
    /// The work branch is not a valid branch name, as [`BranchName::is_valid`] reads it.
    InvalidWorkBranch(String),
}

impl fmt::Display for SetupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidWorkBranch(name) => {
                write!(f, "the work branch {name:?} is not a valid branch name")
            }
        }
    }
}

impl std::error::Error for SetupError {}

impl ProjectSetup {
    /// A setup with `work_branch`, which must be a valid branch name.
    pub fn new(work_branch: BranchName) -> Result<Self, SetupError> {
        if !BranchName::is_valid(&work_branch.0) {
            return Err(SetupError::InvalidWorkBranch(work_branch.0));
        }
        Ok(Self {
            work_branch,
            required_ci: None,
        })
    }

    /// The required CI check names in force: the listed names, in order, or
    /// [`DEFAULT_REQUIRED_CI`] when the setup lists none.
    pub fn required_ci(&self) -> Vec<String> {
        match &self.required_ci {
            Some(names) => names.clone(),
            None => DEFAULT_REQUIRED_CI
                .iter()
                .map(|name| (*name).to_owned())
                .collect(),
        }
    }

    /// The setup-time default: the repository's default branch as the work branch.
    pub async fn from_default_branch(reads: &impl RepoReads) -> Result<Self, RepoReadError> {
        let work_branch = reads.default_branch().await?;
        Self::new(work_branch).map_err(|_| RepoReadError::Unexpected)
    }
}
