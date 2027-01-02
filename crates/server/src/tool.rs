//! `mintswarm-server tool`: the plane's jobs and built-ins, each run for one subject from the
//! command line, as `mintswarm-runner tool` runs the runner's tools. Each entry is named after the
//! job or built-in it runs and calls the same code the plane runs, so the dogfood session reaches
//! a plane job through the plane app rather than a code path of its own.
//!
//! - [`file_tickets`]: `tool file-tickets`, the `file_tickets` built-in for one parent: an
//!   approved decomposition's children filed as the keeper.
//! - [`close_issue`]: `tool close-issue`, the keeper's issue close for one issue: closed as
//!   completed when a merged pull request delivered it, or as not planned when another issue
//!   replaced it, on the keeper's Q&A record of that decision.
//! - [`settle_threads`]: `tool settle-threads` resolves a pull request's settled review threads
//!   before approval is asked, and says which others are open.
//! - [`tag_release`]: `tool tag-release`, the keeper's release tag: the annotated tag
//!   `vX.Y.Z[-pre]` on a commit of the work branch whose workspace version it names, on the
//!   keeper's Q&A record of the maintainer's request.
//!
//! [`work_branch`] reads a repository's work branch from a project setup file for the keeper
//! tools that take `--setup`.

pub mod close_issue;
pub mod file_tickets;
pub mod settle_threads;
pub mod tag_release;

use std::path::{Path, PathBuf};

use mintswarm_config::load_project_setup;
use mintswarm_domain::project::ProjectRecordError;
use mintswarm_domain::vcs::BranchName;

/// Why the setup file gave no work branch for a repository. Every one is a refusal before
/// GitHub is reached.
#[derive(Debug, thiserror::Error)]
pub(crate) enum WorkBranchError {
    #[error("cannot read the project setup {}", path.display())]
    ReadSetup {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("the project setup {}", path.display())]
    LoadSetup {
        path: PathBuf,
        #[source]
        source: mintswarm_config::Error,
    },
    #[error("the project setup {}", path.display())]
    Record {
        path: PathBuf,
        #[source]
        source: ProjectRecordError,
    },
    #[error("the project setup {} names no repository {repo}", path.display())]
    NoRepository { path: PathBuf, repo: String },
}

/// The work branch of `repo` in the setup file at `setup`, the repository compared ignoring
/// ASCII case.
pub(crate) fn work_branch(setup: &Path, repo: &str) -> Result<BranchName, WorkBranchError> {
    let path = setup.to_path_buf();
    let text = std::fs::read_to_string(setup).map_err(|source| WorkBranchError::ReadSetup {
        path: path.clone(),
        source,
    })?;
    let record = load_project_setup(&text)
        .map_err(|source| WorkBranchError::LoadSetup {
            path: path.clone(),
            source,
        })?
        .into_record()
        .map_err(|source| WorkBranchError::Record {
            path: path.clone(),
            source,
        })?;
    record
        .repositories()
        .iter()
        .find(|repository| repository.repository.eq_ignore_ascii_case(repo))
        .map(|repository| repository.setup.work_branch.clone())
        .ok_or_else(|| WorkBranchError::NoRepository {
            path,
            repo: repo.to_owned(),
        })
}
