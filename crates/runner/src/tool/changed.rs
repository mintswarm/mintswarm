//! What [`super::pr_labels`] and [`super::gate_select`] share: the paths a change touches, and
//! the messages of the set-up and VCS failures.
//!
//! The changed paths come from the diff between the merge base of base and head, and head.
//! Under the pinned `--no-renames` a rename is a deletion and an addition, so both its paths
//! count, a copy is an addition of its new path, and every deleted path counts.

use std::collections::BTreeSet;

use mintswarm_domain::vcs::{DiffOpts, Vcs};
use mintswarm_rules::exit::Unusable;

use super::msw_vcs::{JobScope, Setup};
use crate::exec::git::{GitError, GitStore};

/// The distinct paths the change in `scope` touches, sorted by bytes; unusable when one is not
/// UTF-8 or the VCS fails.
pub fn paths(store: &GitStore, scope: &JobScope) -> Result<Vec<String>, Unusable> {
    let changes = store
        .diff(&scope.merge_base, &scope.head, DiffOpts::default(), &[])
        .map_err(|error| failure(&error))?;
    let mut paths = BTreeSet::new();
    for change in &changes.files {
        // `old_path` only guards against a diff that reports renames
        for path in std::iter::once(&change.path).chain(change.old_path.as_ref()) {
            let path = String::from_utf8(path.0.clone())
                .map_err(|_| Unusable::new("a changed path is not UTF-8"))?;
            paths.insert(path);
        }
    }
    Ok(paths.into_iter().collect())
}

/// The message of a set-up error; `flag` names the revision a revision error is about.
pub fn setup_error(setup: &Setup, flag: &str) -> Unusable {
    match setup {
        Setup::Base => Unusable::new(format!("{flag} is not a full commit id")),
        Setup::Head => Unusable::new(format!("{flag} is not a commit")),
        Setup::MergeBase => Unusable::new("base and head do not have exactly one merge base"),
        Setup::NotInRepository => Unusable::new("not in a repository"),
        Setup::MissingInput | Setup::InvalidInput | Setup::Failure => vcs_failure(),
    }
}

/// The VCS failure.
pub fn vcs_failure() -> Unusable {
    Unusable::new("the VCS failed")
}

/// The VCS failure, after logging what failed.
pub fn failure(error: &GitError) -> Unusable {
    tracing::warn!(error = %error, "the VCS failed");
    vcs_failure()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revision_errors_name_the_flag() {
        assert!(
            setup_error(&Setup::Base, "--head")
                .message()
                .starts_with("--head ")
        );
    }
}
