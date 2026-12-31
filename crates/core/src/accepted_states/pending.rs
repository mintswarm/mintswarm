//! The pending change of a branch with an accepted state: a unified line diff of the files that
//! decide its owners, read at the accepted commit and at the head.
//!
//! [`line_diff`] renders one file's change from a longest-common-subsequence table, with three
//! lines of context, and [`pending_diff`] joins the changes of a branch's paths: each of
//! [`CODEOWNERS_PATHS`] on the default branch, and those and the files under the settings
//! location's path on a separate settings branch. Its reads are bounded: at most
//! [`MAX_DIFF_FILES`] paths are read, at both commits, and reading stops once the joined text
//! passes [`BODY_LIMIT`]. Every path left unread, and a listing too large to read, is named in a
//! note that opens the text, and the text is then marked truncated.

use std::collections::BTreeSet;
use std::fmt::Write as _;

use mintswarm_domain::hosting::CODEOWNERS_PATHS;
use mintswarm_domain::ids::RevId;
use mintswarm_proto::watch::v1::UntrustedText;

use super::{FileList, FileReads, FileText, Unavailable};
use crate::watch::{BODY_LIMIT, untrusted};

/// The most lines a side of one file's diff is compared by; a longer side is shown as wholly
/// removed and added.
pub const MAX_DIFF_LINES: usize = 2_000;

/// The most paths one pending change reads, each at both commits.
pub const MAX_DIFF_FILES: usize = 50;

/// The lines of context around each change.
const CONTEXT: usize = 3;

/// The line that stands for a side that is not UTF-8 text.
const NOT_TEXT: &str = "(the file is not UTF-8 text)";

/// The line that stands for a side too large to read inline.
const TOO_LARGE: &str = "(the file is too large to show)";

/// One step of the edit script between two sides.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Edit {
    /// The old line at the first index equals the new line at the second.
    Same(usize, usize),
    /// The old line at the index is removed.
    Removed(usize),
    /// The new line at the index is added.
    Added(usize),
}

/// The lines of one side, each with its newline when it has one.
fn lines(text: &str) -> Vec<&str> {
    text.split_inclusive('\n').collect()
}

/// The edit script from `old` to `new`: their common prefix and suffix kept, and the middle
/// compared with a longest-common-subsequence table, or wholly removed and added when either side
/// has more than [`MAX_DIFF_LINES`] lines.
fn edits(old: &[&str], new: &[&str]) -> Vec<Edit> {
    let mut script = Vec::new();
    if old.len() > MAX_DIFF_LINES || new.len() > MAX_DIFF_LINES {
        script.extend((0..old.len()).map(Edit::Removed));
        script.extend((0..new.len()).map(Edit::Added));
        return script;
    }
    let prefix = old
        .iter()
        .zip(new)
        .take_while(|(old, new)| old == new)
        .count();
    let suffix = old[prefix..]
        .iter()
        .rev()
        .zip(new[prefix..].iter().rev())
        .take_while(|(old, new)| old == new)
        .count();
    script.extend((0..prefix).map(|at| Edit::Same(at, at)));
    let old_middle = &old[prefix..old.len() - suffix];
    let new_middle = &new[prefix..new.len() - suffix];
    let (rows, columns) = (old_middle.len(), new_middle.len());
    // table[i][j]: the longest common subsequence of old_middle[i..] and new_middle[j..].
    let width = columns + 1;
    let mut table = vec![0u16; (rows + 1) * width];
    for i in (0..rows).rev() {
        for j in (0..columns).rev() {
            table[i * width + j] = if old_middle[i] == new_middle[j] {
                table[(i + 1) * width + j + 1] + 1
            } else {
                table[(i + 1) * width + j].max(table[i * width + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < rows || j < columns {
        if i < rows && j < columns && old_middle[i] == new_middle[j] {
            script.push(Edit::Same(prefix + i, prefix + j));
            i += 1;
            j += 1;
        } else if i < rows
            && (j == columns || table[(i + 1) * width + j] >= table[i * width + j + 1])
        {
            script.push(Edit::Removed(prefix + i));
            i += 1;
        } else {
            script.push(Edit::Added(prefix + j));
            j += 1;
        }
    }
    let (old_end, new_end) = (old.len() - suffix, new.len() - suffix);
    script.extend((0..suffix).map(|at| Edit::Same(old_end + at, new_end + at)));
    script
}

/// A hunk's range for a side: the first line, 1-based, and the count, with GNU diff's forms for
/// a count of 0 or 1.
fn range(start: usize, count: usize) -> String {
    match count {
        0 => format!("{start},0"),
        1 => format!("{}", start + 1),
        _ => format!("{},{count}", start + 1),
    }
}

/// Writes `line` with `mark`, and GNU diff's marker when it has no newline.
fn push_line(out: &mut String, mark: char, line: &str) {
    out.push(mark);
    match line.strip_suffix('\n') {
        Some(line) => {
            out.push_str(line);
            out.push('\n');
        }
        None => {
            out.push_str(line);
            out.push_str("\n\\ No newline at end of file\n");
        }
    }
}

/// The unified diff of the file at `path` from `old` to `new`, each `None` when there is no
/// file, with `--- a/<path>` and `+++ b/<path>` (or `/dev/null` for a missing side) and `@@`
/// hunks with three lines of context. A side over [`MAX_DIFF_LINES`] lines is shown as wholly
/// removed and added, and a side that is not text, or is too large to read, as one line saying
/// so. Identical sides, and two missing ones, give an empty string; two such one-line sides are
/// shown, since whether they differ cannot be told.
pub fn line_diff(path: &str, old: Option<&FileText>, new: Option<&FileText>) -> String {
    let unread = |content: Option<&FileText>| {
        matches!(content, Some(FileText::NotText | FileText::TooLarge))
    };
    let side = |content: Option<&FileText>| -> Option<Vec<String>> {
        content.map(|content| match content {
            FileText::Text(text) => lines(text).into_iter().map(str::to_owned).collect(),
            FileText::NotText => vec![format!("{NOT_TEXT}\n")],
            FileText::TooLarge => vec![format!("{TOO_LARGE}\n")],
        })
    };
    if old == new && !unread(old) {
        return String::new();
    }
    let (old_lines, new_lines) = (side(old).unwrap_or_default(), side(new).unwrap_or_default());
    let old_refs: Vec<&str> = old_lines.iter().map(String::as_str).collect();
    let new_refs: Vec<&str> = new_lines.iter().map(String::as_str).collect();
    let script = if unread(old) || unread(new) {
        let mut script: Vec<Edit> = (0..old_refs.len()).map(Edit::Removed).collect();
        script.extend((0..new_refs.len()).map(Edit::Added));
        script
    } else {
        edits(&old_refs, &new_refs)
    };
    let mut out = String::new();
    let _ = writeln!(
        out,
        "--- {}",
        old.map_or_else(|| "/dev/null".to_owned(), |_| format!("a/{path}"))
    );
    let _ = writeln!(
        out,
        "+++ {}",
        new.map_or_else(|| "/dev/null".to_owned(), |_| format!("b/{path}"))
    );
    for hunk in hunks(&script) {
        let (old_start, old_count, new_start, new_count) = hunk_ranges(&script, &hunk);
        let _ = writeln!(
            out,
            "@@ -{} +{} @@",
            range(old_start, old_count),
            range(new_start, new_count)
        );
        for edit in &script[hunk] {
            match *edit {
                Edit::Same(at, _) => push_line(&mut out, ' ', old_refs[at]),
                Edit::Removed(at) => push_line(&mut out, '-', old_refs[at]),
                Edit::Added(at) => push_line(&mut out, '+', new_refs[at]),
            }
        }
    }
    out
}

/// The ranges of `script`'s hunks, each a change or a run of changes with up to
/// [`CONTEXT`] unchanged lines around it, two runs merging when at most twice that lies between.
fn hunks(script: &[Edit]) -> Vec<std::ops::Range<usize>> {
    let changed: Vec<usize> = script
        .iter()
        .enumerate()
        .filter(|(_, edit)| !matches!(edit, Edit::Same(..)))
        .map(|(at, _)| at)
        .collect();
    let mut hunks: Vec<std::ops::Range<usize>> = Vec::new();
    for at in changed {
        let start = at.saturating_sub(CONTEXT);
        let end = (at + 1 + CONTEXT).min(script.len());
        match hunks.last_mut() {
            Some(last) if start <= last.end => last.end = end,
            _ => hunks.push(start..end),
        }
    }
    hunks
}

/// The old start and count and the new start and count of `script[hunk]`, starts 0-based: each
/// side's count of lines before the hunk, and its lines in it.
fn hunk_ranges(script: &[Edit], hunk: &std::ops::Range<usize>) -> (usize, usize, usize, usize) {
    let count = |edits: &[Edit]| {
        edits.iter().fold((0, 0), |(old, new), edit| match edit {
            Edit::Same(..) => (old + 1, new + 1),
            Edit::Removed(_) => (old + 1, new),
            Edit::Added(_) => (old, new + 1),
        })
    };
    let (old_start, new_start) = count(&script[..hunk.start]);
    let (old_count, new_count) = count(&script[hunk.clone()]);
    (old_start, old_count, new_start, new_count)
}

/// The pending change of a branch from `accepted` to `head`, read through `files`: the diffs, in
/// path order, of every path that differs between the two commits, each of [`CODEOWNERS_PATHS`]
/// when `settings_dir` is `None`, and otherwise the sorted union, without repeats, of those and
/// the regular files under `settings_dir` at either commit. When either listing is too large to
/// read, only [`CODEOWNERS_PATHS`] are read and the note says so.
///
/// At most [`MAX_DIFF_FILES`] paths are read, at both commits, so one call makes at most two list
/// reads and twice that many text reads, and reading stops once the joined text passes
/// [`BODY_LIMIT`]. A note that opens the text names a listing too large to read and every path
/// left unread, at most [`MAX_DIFF_FILES`] of them, counting the rest, and the text is then
/// marked truncated; it goes out through [`untrusted`], cut at [`BODY_LIMIT`].
///
/// # Errors
///
/// [`Unavailable`] when a read fails.
pub async fn pending_diff(
    files: &dyn FileReads,
    accepted: &RevId,
    head: &RevId,
    settings_dir: Option<&str>,
) -> Result<UntrustedText, Unavailable> {
    let mut union: BTreeSet<String> = CODEOWNERS_PATHS
        .iter()
        .map(|path| (*path).to_owned())
        .collect();
    let mut too_large_dir = None;
    if let Some(dir) = settings_dir {
        match (
            files.files_under(accepted, dir).await?,
            files.files_under(head, dir).await?,
        ) {
            (FileList::Files(old), FileList::Files(new)) => {
                union.extend(old);
                union.extend(new);
            }
            _ => too_large_dir = Some(dir),
        }
    }
    let paths: Vec<String> = union.into_iter().collect();
    let mut diffs = String::new();
    let mut unread: Vec<&str> = Vec::new();
    for (at, path) in paths.iter().enumerate() {
        if at >= MAX_DIFF_FILES || diffs.len() > BODY_LIMIT {
            unread.push(path);
            continue;
        }
        let old = files.text_at(accepted, path).await?;
        let new = files.text_at(head, path).await?;
        diffs.push_str(&line_diff(path, old.as_ref(), new.as_ref()));
    }
    let mut text = String::new();
    if let Some(dir) = too_large_dir {
        if dir.is_empty() {
            text.push_str("The repository's files are too many to list");
        } else {
            let _ = write!(text, "The files under {dir} are too many to list");
        }
        text.push_str(", so their changes are not shown.\n");
    }
    if !unread.is_empty() {
        let named: Vec<&str> = unread.iter().take(MAX_DIFF_FILES).copied().collect();
        if unread.len() == 1 {
            text.push_str("1 path was not read, so its changes are not shown: ");
        } else {
            let _ = write!(
                text,
                "{} paths were not read, so their changes are not shown: ",
                unread.len()
            );
        }
        text.push_str(&named.join(", "));
        if unread.len() > named.len() {
            let _ = write!(text, ", and {} more", unread.len() - named.len());
        }
        text.push('\n');
    }
    text.push_str(&diffs);
    let mut shown = untrusted(&text);
    if too_large_dir.is_some() || !unread.is_empty() {
        shown.truncated = true;
    }
    Ok(shown)
}
