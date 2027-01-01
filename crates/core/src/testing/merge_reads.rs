//! A scripted [`MergeReads`] for tests: each change's merge and each pair's ancestry set by the
//! test, an optional error for each of the two reads, and a count of the calls of each.
//!
//! An unscripted change or pair is [`RepoReadError::Inaccessible`], as a change or commit the
//! host does not show is, so a test never reads a missing script as "not merged" or
//! "descends".
//!
//! [`FakeMergeReads::floors`] wraps the reads as the [`CodeFloors`] apply takes, on
//! [`FAKE_SOURCE`], and [`unscripted_floors`] gives the code floors of a tree without a
//! code-floor header: nothing scripted and strict mode off.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};

use mintswarm_domain::hosting::{Ancestry, MergeCommit, MergeReads, RepoReadError};
use mintswarm_domain::ids::{PrNumber, RevId};

use crate::migrations::CodeFloors;

/// The repository, `owner/name`, that [`FakeMergeReads::floors`] records code floors on.
pub const FAKE_SOURCE: &str = "acme/fork";

/// The code floors of a tree without a code-floor header: nothing scripted, strict mode off.
pub fn unscripted_floors() -> CodeFloors<FakeMergeReads> {
    FakeMergeReads::default().floors(false)
}

/// The scripted reads. Build one with [`FakeMergeReads::default`] and the builder methods.
#[derive(Debug, Default)]
pub struct FakeMergeReads {
    merges: HashMap<PrNumber, MergeCommit>,
    /// Keyed by `(head, base)`.
    ancestry: HashMap<(RevId, RevId), Ancestry>,
    merge_error: Option<RepoReadError>,
    ancestry_error: Option<RepoReadError>,
    merge_calls: AtomicUsize,
    ancestry_calls: AtomicUsize,
}

impl FakeMergeReads {
    /// The reads with `change` merged as `commit`.
    #[must_use]
    pub fn merged(mut self, change: PrNumber, commit: RevId) -> Self {
        self.merges.insert(change, MergeCommit::Merged(commit));
        self
    }

    /// The reads with `change` known and not merged.
    #[must_use]
    pub fn not_merged(mut self, change: PrNumber) -> Self {
        self.merges.insert(change, MergeCommit::NotMerged);
        self
    }

    /// The reads with `head` standing to `base` as `ancestry` says.
    #[must_use]
    pub fn with_ancestry(mut self, head: RevId, base: RevId, ancestry: Ancestry) -> Self {
        self.ancestry.insert((head, base), ancestry);
        self
    }

    /// The reads failing every merge commit read with `error`.
    #[must_use]
    pub fn failing_merge_commit(mut self, error: RepoReadError) -> Self {
        self.merge_error = Some(error);
        self
    }

    /// The reads failing every ancestry read with `error`.
    #[must_use]
    pub fn failing_ancestry(mut self, error: RepoReadError) -> Self {
        self.ancestry_error = Some(error);
        self
    }

    /// The code floors read through these reads on [`FAKE_SOURCE`], strict when `strict` is
    /// set.
    pub fn floors(self, strict: bool) -> CodeFloors<Self> {
        CodeFloors::new(self, FAKE_SOURCE.to_owned(), strict)
    }

    /// How many merge commit reads were made.
    pub fn merge_commit_calls(&self) -> usize {
        self.merge_calls.load(Ordering::SeqCst)
    }

    /// How many ancestry reads were made.
    pub fn ancestry_calls(&self) -> usize {
        self.ancestry_calls.load(Ordering::SeqCst)
    }

    fn read_merge(&self, change: &PrNumber) -> Result<MergeCommit, RepoReadError> {
        self.merge_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(error) = &self.merge_error {
            return Err(error.clone());
        }
        self.merges
            .get(change)
            .cloned()
            .ok_or(RepoReadError::Inaccessible)
    }

    fn read_ancestry(&self, head: &RevId, base: &RevId) -> Result<Ancestry, RepoReadError> {
        self.ancestry_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(error) = &self.ancestry_error {
            return Err(error.clone());
        }
        self.ancestry
            .get(&(head.clone(), base.clone()))
            .copied()
            .ok_or(RepoReadError::Inaccessible)
    }
}

impl MergeReads for FakeMergeReads {
    fn merge_commit(
        &self,
        change: PrNumber,
    ) -> impl Future<Output = Result<MergeCommit, RepoReadError>> + Send {
        let read = self.read_merge(&change);
        async move { read }
    }

    fn ancestry(
        &self,
        head: &RevId,
        base: &RevId,
    ) -> impl Future<Output = Result<Ancestry, RepoReadError>> + Send {
        let read = self.read_ancestry(head, base);
        async move { read }
    }
}

#[cfg(test)]
mod tests {
    use super::FakeMergeReads;
    use mintswarm_domain::hosting::{Ancestry, MergeCommit, MergeReads, RepoReadError};
    use mintswarm_domain::ids::{PrNumber, RevId};

    fn rev(c: char) -> RevId {
        RevId(c.to_string().repeat(40))
    }

    #[tokio::test]
    async fn a_scripted_change_reads_as_set_and_an_unknown_one_is_an_error() {
        let reads = FakeMergeReads::default()
            .merged(PrNumber(7), rev('a'))
            .not_merged(PrNumber(8));
        assert_eq!(
            reads.merge_commit(PrNumber(7)).await,
            Ok(MergeCommit::Merged(rev('a')))
        );
        assert_eq!(
            reads.merge_commit(PrNumber(8)).await,
            Ok(MergeCommit::NotMerged)
        );
        assert_eq!(
            reads.merge_commit(PrNumber(9)).await,
            Err(RepoReadError::Inaccessible)
        );
        assert_eq!(reads.merge_commit_calls(), 3);
        assert_eq!(reads.ancestry_calls(), 0);
    }

    #[tokio::test]
    async fn a_scripted_pair_reads_as_set_and_an_unknown_one_is_an_error() {
        let reads = FakeMergeReads::default()
            .with_ancestry(rev('b'), rev('a'), Ancestry::Descends)
            .with_ancestry(rev('a'), rev('b'), Ancestry::DoesNotDescend);
        assert_eq!(
            reads.ancestry(&rev('b'), &rev('a')).await,
            Ok(Ancestry::Descends)
        );
        assert_eq!(
            reads.ancestry(&rev('a'), &rev('b')).await,
            Ok(Ancestry::DoesNotDescend)
        );
        assert_eq!(
            reads.ancestry(&rev('c'), &rev('a')).await,
            Err(RepoReadError::Inaccessible)
        );
        assert_eq!(reads.ancestry_calls(), 3);
        assert_eq!(reads.merge_commit_calls(), 0);
    }

    #[tokio::test]
    async fn a_scripted_error_wins_over_the_scripts() {
        let limited = RepoReadError::RateLimited { retry_after: None };
        let reads = FakeMergeReads::default()
            .merged(PrNumber(7), rev('a'))
            .with_ancestry(rev('b'), rev('a'), Ancestry::Descends)
            .failing_merge_commit(limited.clone())
            .failing_ancestry(RepoReadError::Unexpected);
        assert_eq!(reads.merge_commit(PrNumber(7)).await, Err(limited));
        assert_eq!(
            reads.ancestry(&rev('b'), &rev('a')).await,
            Err(RepoReadError::Unexpected)
        );
        assert_eq!(reads.merge_commit_calls(), 1);
        assert_eq!(reads.ancestry_calls(), 1);
    }
}
