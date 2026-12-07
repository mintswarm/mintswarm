//! The shared `--worktree` argument of the worker tools.
//!
//! A worker tool works on one job's checkout, which it is given with `--worktree DIR` or
//! `--worktree=DIR` as the first argument after the tool's name, for example
//! `mintswarm-runner tool msw-vcs --worktree . log`. A relative DIR resolves against the current
//! directory, and the tool then resolves its own relative operands against the worktree, as
//! `git -C` does. A `--worktree` later in the arguments is the tool's own operand.
//!
//! [`split`] takes the flag off the front of a tool's operands. Whether a tool requires it,
//! refuses it or decides per subcommand is the binary's and the tool's business; see the
//! module doc of [`crate::tool`].

use std::ffi::{OsStr, OsString};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

/// The flag's name.
pub const FLAG: &str = "--worktree";

/// What [`split`] refuses.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum WorktreeError {
    /// `--worktree` as the last argument, with no value after it.
    #[error("{FLAG} needs a directory")]
    Missing,
    /// `--worktree` with an empty value.
    #[error("{FLAG} needs a non-empty directory")]
    Empty,
    /// `--worktree` given twice at the front.
    #[error("{FLAG} is given more than once")]
    Repeated,
}

/// The worktree the leading `--worktree` names, resolved against `cwd`, or none, and the
/// operands after it.
///
/// # Errors
///
/// A leading `--worktree` without a value, with an empty one, or followed by a second
/// leading `--worktree`.
pub fn split(
    operands: &[OsString],
    cwd: &Path,
) -> Result<(Option<PathBuf>, Vec<OsString>), WorktreeError> {
    let Some((value, rest)) = take(operands)? else {
        return Ok((None, operands.to_vec()));
    };
    if take(rest)?.is_some() {
        return Err(WorktreeError::Repeated);
    }
    // `.` components carry nothing, so `--worktree .` names the cwd itself
    let worktree = cwd.join(value).components().collect();
    Ok((Some(worktree), rest.to_vec()))
}

/// The value of a leading `--worktree` and the operands after it, if the first operand is one.
fn take(operands: &[OsString]) -> Result<Option<(&OsStr, &[OsString])>, WorktreeError> {
    let Some((first, rest)) = operands.split_first() else {
        return Ok(None);
    };
    let bytes = first.as_bytes();
    let (value, rest) = if bytes == FLAG.as_bytes() {
        let (value, rest) = rest.split_first().ok_or(WorktreeError::Missing)?;
        (value.as_os_str(), rest)
    } else if let Some(value) = bytes
        .strip_prefix(FLAG.as_bytes())
        .and_then(|tail| tail.strip_prefix(b"="))
    {
        (OsStr::from_bytes(value), rest)
    } else {
        return Ok(None);
    };
    if value.is_empty() {
        return Err(WorktreeError::Empty);
    }
    Ok(Some((value, rest)))
}

#[cfg(test)]
mod tests {
    use super::{WorktreeError, split};
    use std::ffi::OsString;
    use std::path::{Path, PathBuf};

    fn args(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    #[test]
    fn separate_value_resolves_against_the_cwd() {
        let (worktree, rest) =
            split(&args(&["--worktree", "job", "log", "-1"]), Path::new("/w")).expect("splits");
        assert_eq!(worktree, Some(PathBuf::from("/w/job")));
        assert_eq!(rest, args(&["log", "-1"]));
    }

    #[test]
    fn joined_value_resolves_against_the_cwd() {
        let (worktree, rest) =
            split(&args(&["--worktree=.", "diff"]), Path::new("/w")).expect("splits");
        assert_eq!(worktree, Some(PathBuf::from("/w")));
        assert_eq!(rest, args(&["diff"]));
    }

    #[test]
    fn absolute_value_is_kept() {
        let (worktree, _) = split(&args(&["--worktree", "/job"]), Path::new("/w")).expect("splits");
        assert_eq!(worktree, Some(PathBuf::from("/job")));
    }

    #[test]
    fn no_flag_leaves_the_operands() {
        let operands = args(&["log", "--worktree", "x"]);
        let (worktree, rest) = split(&operands, Path::new("/w")).expect("splits");
        assert_eq!(worktree, None);
        assert_eq!(rest, operands, "a later --worktree is the tool's operand");
    }

    #[test]
    fn empty_operands_have_no_worktree() {
        assert_eq!(split(&[], Path::new("/w")), Ok((None, Vec::new())));
    }

    #[test]
    fn empty_values_are_refused() {
        assert_eq!(
            split(&args(&["--worktree="]), Path::new("/w")),
            Err(WorktreeError::Empty)
        );
        assert_eq!(
            split(&args(&["--worktree", ""]), Path::new("/w")),
            Err(WorktreeError::Empty)
        );
    }

    #[test]
    fn a_missing_value_is_refused() {
        assert_eq!(
            split(&args(&["--worktree"]), Path::new("/w")),
            Err(WorktreeError::Missing)
        );
    }

    #[test]
    fn a_repeated_flag_is_refused() {
        assert_eq!(
            split(&args(&["--worktree", "a", "--worktree=b"]), Path::new("/w")),
            Err(WorktreeError::Repeated)
        );
    }

    #[test]
    fn a_prefix_that_is_not_the_flag_is_an_operand() {
        let operands = args(&["--worktrees", "x"]);
        assert_eq!(
            split(&operands, Path::new("/w")),
            Ok((None, operands.clone()))
        );
    }
}
