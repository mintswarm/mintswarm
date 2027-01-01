//! Code floors at apply: the reader of the plane source repository, the repository, and whether
//! strict mode is on, and the resolution of each pending file's code-floor header to the
//! change's merge commit.
//!
//! [`apply`](super::apply) resolves the headers under the migration lock, after the plan and
//! the interim narrowing rule and before any file runs, for the pending files only, and it reads
//! each change once. A resolved header is recorded in its file's migration ledger row as the
//! change, its merge commit and the repository. With strict mode on, a header that cannot be
//! resolved, because the change is not merged, is not found, or its read fails, refuses the
//! whole run before any file runs. With it off, the file is applied and its row records the
//! change and the repository with no merge commit, and the run gives a warning.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::fmt;

use mintswarm_domain::hosting::{Ancestry, MergeCommit, MergeReads, RepoReadError};
use mintswarm_domain::ids::{PrNumber, RevId};

use super::tree::Migration;

/// What apply resolves code-floor headers with: the plane source repository's reader, the
/// repository as `owner/name`, and whether strict mode is on; and, once
/// [`with_gate`](Self::with_gate) turns it on, the descent gate's build commit and its memo.
///
/// The memo keeps every answer of the reader the gate asked for as long as the value lives,
/// which is one start: every caller builds its floors once per start, so each check of that
/// start asks only what no earlier check answered.
#[derive(Debug)]
pub struct CodeFloors<M> {
    reads: M,
    repository: String,
    strict: bool,
    /// `Some` once the gate is on, with the build commit, `None` in it when there is none.
    gate: Option<Option<RevId>>,
    /// The gate's answers for this start.
    pub(crate) memo: tokio::sync::Mutex<Memo>,
}

/// The descent gate's answers for one start: each re-resolved change's merge commit read and
/// each `floor_commit`'s ancestry read, kept whatever they gave.
#[derive(Debug, Default)]
pub(crate) struct Memo {
    /// Keyed by the change.
    pub(crate) merges: BTreeMap<i64, Result<MergeCommit, RepoReadError>>,
    /// Keyed by the `floor_commit`, asked against the build commit.
    pub(crate) ancestry: BTreeMap<String, Result<Ancestry, RepoReadError>>,
}

impl<M: MergeReads> CodeFloors<M> {
    /// The code floors read through `reads` on `repository`, `owner/name`, refusing an
    /// unresolved header when `strict` is set, with the descent gate off: apply then checks no
    /// code floor row, so a caller that serves or migrates a database turns the gate on with
    /// [`with_gate`](Self::with_gate).
    pub fn new(reads: M, repository: String, strict: bool) -> Self {
        Self {
            reads,
            repository,
            strict,
            gate: None,
            memo: tokio::sync::Mutex::default(),
        }
    }

    /// These floors with the descent gate on, for a binary built from `build`, `None` for a
    /// binary without a build commit: every apply through them, and every
    /// [`descend`](super::descend), refuses a binary it cannot show descends from every code
    /// floor row of the migration ledger.
    #[must_use]
    pub fn with_gate(mut self, build: Option<RevId>) -> Self {
        self.gate = Some(build);
        self
    }

    /// Whether the descent gate is on.
    pub fn gated(&self) -> bool {
        self.gate.is_some()
    }

    /// The build commit the gate checks, `None` when the gate is off or the binary has none.
    pub fn build(&self) -> Option<&RevId> {
        self.gate.as_ref().and_then(Option::as_ref)
    }

    /// The reader.
    pub fn reads(&self) -> &M {
        &self.reads
    }

    /// The repository, `owner/name`, that the reader reads and the migration ledger records.
    pub fn repository(&self) -> &str {
        &self.repository
    }

    /// Whether strict mode is on.
    pub fn strict(&self) -> bool {
        self.strict
    }
}

/// Why a code-floor header did not resolve to a merge commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UnresolvedReason {
    /// The change is open, or closed without being merged.
    NotMerged,
    /// The read failed; an unknown change is [`RepoReadError::Inaccessible`].
    Read(RepoReadError),
}

impl fmt::Display for UnresolvedReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotMerged => f.write_str("is not merged"),
            Self::Read(RepoReadError::Inaccessible) => {
                f.write_str("is not found, or the repository is not accessible")
            }
            Self::Read(error) => write!(f, "could not be read: {error}"),
        }
    }
}

/// A pending file whose code-floor header did not resolve to a merge commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnresolvedFloor {
    /// The up file, relative to the tree root.
    pub file: String,
    /// The change the header names.
    pub change: i64,
    /// The repository the change was read on, `owner/name`.
    pub repository: String,
    /// Why it did not resolve.
    pub reason: UnresolvedReason,
}

impl fmt::Display for UnresolvedFloor {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: the code-floor change #{} on {} {}",
            self.file, self.change, self.repository, self.reason
        )
    }
}

/// The code floor a file's migration ledger row records: the change, its merge commit when it
/// resolved, and the repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RecordedFloor {
    /// `floor_change`.
    pub(crate) change: i64,
    /// `floor_commit`; `None` when the header did not resolve.
    pub(crate) commit: Option<String>,
    /// `floor_source`.
    pub(crate) repository: String,
}

/// Resolves the code-floor headers of `pending`, in its order. Gives one entry per file,
/// `None` for a file without the header, and every file whose header did not resolve. Each
/// distinct change is read once, and a file without the header makes no read.
pub(crate) async fn resolve<M: MergeReads>(
    floors: &CodeFloors<M>,
    pending: &[&Migration],
) -> (Vec<Option<RecordedFloor>>, Vec<UnresolvedFloor>) {
    let mut reads: BTreeMap<i64, Result<MergeCommit, RepoReadError>> = BTreeMap::new();
    let mut recorded = Vec::with_capacity(pending.len());
    let mut unresolved = Vec::new();
    for migration in pending {
        let Some(change) = migration.code_floor else {
            recorded.push(None);
            continue;
        };
        let read = match reads.entry(change) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(
                floors
                    .reads
                    .merge_commit(PrNumber(change.unsigned_abs()))
                    .await,
            ),
        };
        let reason = match read {
            Ok(MergeCommit::Merged(commit)) => {
                recorded.push(Some(RecordedFloor {
                    change,
                    commit: Some(commit.0.clone()),
                    repository: floors.repository.clone(),
                }));
                continue;
            }
            Ok(MergeCommit::NotMerged) => UnresolvedReason::NotMerged,
            Err(error) => UnresolvedReason::Read(error.clone()),
        };
        unresolved.push(UnresolvedFloor {
            file: migration.up.clone(),
            change,
            repository: floors.repository.clone(),
            reason,
        });
        recorded.push(Some(RecordedFloor {
            change,
            commit: None,
            repository: floors.repository.clone(),
        }));
    }
    (recorded, unresolved)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::migrations::validate;
    use crate::testing::merge_reads::{FAKE_SOURCE, FakeMergeReads};
    use mintswarm_domain::ids::RevId;

    const A: &str = "mintswarm/migrations/20260101000000_a.up.sql";
    const B: &str = "mintswarm/migrations/20260102000000_b.up.sql";
    const C: &str = "mintswarm/migrations/20260103000000_c.up.sql";

    fn rev(c: char) -> RevId {
        RevId(c.to_string().repeat(40))
    }

    async fn resolved(
        floors: &CodeFloors<FakeMergeReads>,
        tree: &[(&str, &[u8])],
    ) -> (Vec<Option<RecordedFloor>>, Vec<UnresolvedFloor>) {
        let report = validate(tree).unwrap();
        let pending: Vec<&Migration> = report.migrations.iter().collect();
        resolve(floors, &pending).await
    }

    fn floor(change: i64, commit: Option<RevId>) -> Option<RecordedFloor> {
        Some(RecordedFloor {
            change,
            commit: commit.map(|commit| commit.0),
            repository: FAKE_SOURCE.to_owned(),
        })
    }

    #[tokio::test]
    async fn a_change_named_twice_is_read_once() {
        let floors = FakeMergeReads::default()
            .merged(PrNumber(7), rev('a'))
            .floors(true);
        let tree: &[(&str, &[u8])] = &[
            (A, b"-- migrate: code-floor #7\nSELECT 1;\n"),
            (B, b"-- migrate: code-floor #7\nSELECT 2;\n"),
        ];
        let (recorded, unresolved) = resolved(&floors, tree).await;
        assert_eq!(
            recorded,
            [floor(7, Some(rev('a'))), floor(7, Some(rev('a')))]
        );
        assert!(unresolved.is_empty());
        assert_eq!(floors.reads().merge_commit_calls(), 1);
    }

    #[tokio::test]
    async fn an_unmerged_change_a_failed_read_and_an_unknown_change_are_unresolved() {
        let tree: &[(&str, &[u8])] = &[(A, b"-- migrate: code-floor #8\nSELECT 1;\n")];
        let limited = RepoReadError::RateLimited { retry_after: None };
        for (reads, reason) in [
            (
                FakeMergeReads::default().not_merged(PrNumber(8)),
                UnresolvedReason::NotMerged,
            ),
            (
                FakeMergeReads::default()
                    .merged(PrNumber(8), rev('a'))
                    .failing_merge_commit(limited.clone()),
                UnresolvedReason::Read(limited.clone()),
            ),
            (
                FakeMergeReads::default(),
                UnresolvedReason::Read(RepoReadError::Inaccessible),
            ),
        ] {
            let floors = reads.floors(false);
            let (recorded, unresolved) = resolved(&floors, tree).await;
            assert_eq!(recorded, [floor(8, None)], "{reason}");
            assert_eq!(
                unresolved,
                [UnresolvedFloor {
                    file: A.to_owned(),
                    change: 8,
                    repository: FAKE_SOURCE.to_owned(),
                    reason: reason.clone(),
                }],
                "{reason}"
            );
            assert_eq!(floors.reads().merge_commit_calls(), 1, "{reason}");
        }
    }

    #[tokio::test]
    async fn a_file_without_the_header_has_no_floor_and_makes_no_read() {
        let floors = FakeMergeReads::default()
            .merged(PrNumber(7), rev('a'))
            .floors(true);
        let tree: &[(&str, &[u8])] = &[
            (A, b"SELECT 1;\n"),
            (B, b"-- migrate: code-floor #7\nSELECT 2;\n"),
            (C, b"SELECT 3;\n"),
        ];
        let (recorded, _) = resolved(&floors, tree).await;
        assert_eq!(recorded, [None, floor(7, Some(rev('a'))), None]);
        assert_eq!(floors.reads().merge_commit_calls(), 1);

        let none = FakeMergeReads::default().floors(true);
        let (recorded, unresolved) = resolved(&none, &[(A, b"SELECT 1;\n")]).await;
        assert_eq!(recorded, [None]);
        assert!(unresolved.is_empty());
        assert_eq!(none.reads().merge_commit_calls(), 0);
    }

    #[test]
    fn an_unresolved_floor_names_the_file_the_change_and_the_repository() {
        let unresolved = UnresolvedFloor {
            file: A.to_owned(),
            change: 8,
            repository: FAKE_SOURCE.to_owned(),
            reason: UnresolvedReason::NotMerged,
        };
        assert_eq!(
            unresolved.to_string(),
            format!("{A}: the code-floor change #8 on acme/fork is not merged")
        );
    }
}
