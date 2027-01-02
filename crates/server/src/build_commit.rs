//! The build commit: the commit a `mintswarm-server` binary was built from, given to the build
//! as a full commit id in `MINTSWARM_BUILD_COMMIT`. [`check`] accepts an unset or empty value as
//! no build commit and a full id as that commit, and refuses anything else, and
//! [`version_line`] is the version output with the commit in brackets.
//!
//! `build.rs` includes this file too, so it uses only `std`.

use std::fmt;

/// The variable the build reads the build commit from.
pub const VARIABLE: &str = "MINTSWARM_BUILD_COMMIT";

/// The length of a full commit id, in hex digits.
const FULL_LENGTH: usize = 40;

/// A non-empty build commit value that is not a full commit id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NotACommit(pub String);

impl fmt::Display for NotACommit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{VARIABLE} is {:?}, which is not a full commit id: 40 lower-case hex digits",
            self.0
        )
    }
}

impl std::error::Error for NotACommit {}

/// Checks a build commit value: unset or empty is no build commit, exactly 40 lower-case hex
/// digits is that commit, and anything else is refused.
pub fn check(value: Option<&str>) -> Result<Option<&str>, NotACommit> {
    match value {
        None | Some("") => Ok(None),
        Some(commit)
            if commit.len() == FULL_LENGTH
                && commit
                    .bytes()
                    .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) =>
        {
            Ok(Some(commit))
        }
        Some(other) => Err(NotACommit(other.to_owned())),
    }
}

/// The version output: `version` alone with no build commit, or `version (commit)`.
pub fn version_line(version: &str, commit: Option<&str>) -> String {
    match commit {
        None => version.to_owned(),
        Some(commit) => format!("{version} ({commit})"),
    }
}
