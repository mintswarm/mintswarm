//! The approved shape of a job branch: whether a new head keeps the pull request's own change as
//! an old head had it, compared by a literal `git range-diff`.
//!
//! For the old head C, the new head H and the work branch's tip W, the comparison is
//! `git range-diff --no-color --no-notes -s <merge-base(C,W)>..C <merge-base(H,W)>..H`, run
//! through the store's neutral command builder. The shape is kept exactly when the output has at
//! least one line and every line is a pair header whose marker is `=`. Anything else is changed:
//! a `!`, `<` or `>` line, no merge base, or any git failure, such as a commit the store lacks.
//!
//! `--no-notes` and `-s` only fix the output: notes never affect the result, and the diff
//! bodies of `!` pairs are left out. The range-diff leaves merge commits out, so a conflict
//! resolved inside a merge of the work branch reads as kept.

use mintswarm_domain::ids::RevId;

use super::read;
use super::{GitError, GitStore};

impl GitStore {
    /// Whether `new` keeps the shape of `old`, each taken from its merge base with `work_tip`;
    /// any error reads as `false`.
    pub fn shape_kept(&self, old: &RevId, new: &RevId, work_tip: &RevId) -> bool {
        self.range_diff_kept(old, new, work_tip).unwrap_or(false)
    }

    /// The comparison behind [`GitStore::shape_kept`], with its errors.
    fn range_diff_kept(
        &self,
        old: &RevId,
        new: &RevId,
        work_tip: &RevId,
    ) -> Result<bool, GitError> {
        let Some(old_base) = read::merge_base(self, old, work_tip)? else {
            return Ok(false);
        };
        let Some(new_base) = read::merge_base(self, new, work_tip)? else {
            return Ok(false);
        };
        let old_range = format!("{}..{}", old_base.0, read::commit(self, old)?);
        let new_range = format!("{}..{}", new_base.0, read::commit(self, new)?);
        let out = self.git([
            "range-diff",
            "--no-color",
            "--no-notes",
            "-s",
            old_range.as_str(),
            new_range.as_str(),
        ])?;
        Ok(all_unchanged(&String::from_utf8_lossy(&out)))
    }
}

/// Whether `output` has at least one line and every line is a pair header marked `=`: the
/// first commit's number and id, the marker, then the second's.
fn all_unchanged(output: &str) -> bool {
    let mut lines = output.lines().peekable();
    lines.peek().is_some()
        && lines.all(|line| {
            let mut words = line.split_whitespace();
            matches!(
                (words.next(), words.next(), words.next(), words.next()),
                (Some(left), Some(_), Some("="), Some(right))
                    if is_number(left) && is_number(right)
            )
        })
}

/// Whether `word` is a commit's position, `N:`.
fn is_number(word: &str) -> bool {
    word.strip_suffix(':')
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}
