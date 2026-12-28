//! `mintswarm-server comment`: posts a UTF-8 body from a file as one comment on an issue or a
//! pull request, as the keeper, with a token minted in process, and prints the comment's URL on
//! stdout. The keeper's App config is refused when it is missing, has no usable slug, or is the
//! bee's, and an inherited `MSW_TOKEN` is never read. Before anything is sent, the repository is
//! resolved against the project records the record options give ([`crate::records`]): with
//! neither `--config` nor `--project-setup`, for a repository the records do not name, and for
//! a source tracker's, the comment is refused.
//!
//! With `--key KEY` the keeper's comment carrying `<!-- mintswarm: KEY -->` is edited in place,
//! or left when its body is equal, or posted when there is none; with `--external` the marker
//! guard refuses a body holding any other `<!-- mintswarm:` line before any request. Both go
//! through [`KeeperClient::post_pr_comment`]; without either, the body is posted as before.

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use mintswarm_core::keeper_client::{KeeperClient, KeeperError};
use mintswarm_core::mint::MintSource;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_github::{KeyStoreEnv, KeyStoreError, STEER_MARKER};

use crate::records::{HandleError, RecordArgs, RecordError};
use crate::token::{error_line, split_repo};

/// The exit code of a refusal before GitHub is reached.
pub const REFUSED: u8 = 2;
/// The exit code of a failure while reaching GitHub, one GitHub answered, an attempt that may
/// have landed, or a comment posted by another author or whose URL could not be written.
pub const FAILED: u8 = 1;

/// The marker line `--marker` opens the body with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Marker {
    /// [`STEER_MARKER`]: the comment relays the maintainer.
    Steer,
}

impl Marker {
    /// The marker's line.
    pub fn line(self) -> &'static str {
        match self {
            Self::Steer => STEER_MARKER,
        }
    }
}

/// What is asked for, as given on the command line.
#[derive(Clone, Debug)]
pub struct Request {
    /// The repository, as `OWNER/NAME`.
    pub repo: String,
    /// The issue or pull request number.
    pub issue: u64,
    /// The file holding the body, UTF-8.
    pub body_file: PathBuf,
    /// The marker line that opens the body, if any.
    pub marker: Option<Marker>,
    /// The key whose marker line opens the body and finds the keeper's comment to edit, if any.
    pub key: Option<String>,
    /// Whether the comment is a keeper post on an external pull request, under the marker
    /// guard.
    pub external: bool,
    /// Where the project records `repo` is resolved against come from.
    pub records: RecordArgs,
}

/// Why `comment` printed no URL.
#[derive(Debug, thiserror::Error)]
enum CommentCommandError {
    #[error("--repo must be OWNER/NAME, not '{0}'")]
    Repo(String),
    #[error("cannot read the body file {}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("the body file {} is not UTF-8", path.display())]
    NotText { path: PathBuf },
    #[error("the body file {} is blank", path.display())]
    Blank { path: PathBuf },
    #[error(transparent)]
    Records(#[from] RecordError),
    #[error(transparent)]
    Keeper(#[from] KeeperError),
    #[error(
        "the comment was posted at {url}, but its URL could not be written to stdout; do not post \
         it again"
    )]
    Write { url: String },
}

impl CommentCommandError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Repo(_) | Self::Read { .. } | Self::NotText { .. } | Self::Blank { .. } => {
                REFUSED
            }
            Self::Records(_) => REFUSED,
            Self::Keeper(error) if error.before_request() => REFUSED,
            Self::Keeper(_) | Self::Write { .. } => FAILED,
        }
    }
}

/// Runs `comment`: posts the body `request` names on GitHub at `source` as the keeper, with
/// `lookup` reading the environment and `key_env` the key store's environment, and writes the
/// comment's URL and LF to `stdout`. Gives 0 with the URL; otherwise writes nothing to `stdout`
/// and one `mintswarm-server comment: ` line to `stderr`, and gives [`REFUSED`] for a bad
/// argument, an unusable body file, records that refuse the repository ([`RecordError`]), a
/// source tracker's among them, or a refusal before GitHub is reached, and [`FAILED`] for
/// anything else. Two [`FAILED`] lines say the comment was posted, with its URL: a comment by
/// another author than the keeper's bot, and a URL that could not be written to `stdout`.
/// Neither must be posted again.
pub async fn run(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> u8 {
    match post(request, source, lookup, key_env, stdout).await {
        Ok(()) => 0,
        Err(error) => {
            // Nothing more can be done when stderr fails too; the exit code still says it.
            let _ = writeln!(stderr, "{}", error_line("comment", &error));
            error.exit_code()
        }
    }
}

async fn post(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    stdout: &mut impl Write,
) -> Result<(), CommentCommandError> {
    let (owner, repo) =
        split_repo(&request.repo).ok_or_else(|| CommentCommandError::Repo(request.repo.clone()))?;
    let body = read_body(&request.body_file)?;
    let body = match request.marker {
        Some(marker) => with_marker(&body, marker),
        None => body,
    };
    let records = request.records.load(&lookup).await?;
    let keeper = records
        .keeper_handle(&request.repo, || {
            KeeperClient::new(owner, repo, source, lookup, key_env)
        })
        .map_err(|error| match error {
            HandleError::Record(error) => CommentCommandError::Records(error),
            HandleError::Build(error) => CommentCommandError::Keeper(error),
        })?;
    let keeper = &*keeper;
    let url = if request.key.is_some() || request.external {
        keeper
            .post_pr_comment(
                IssueNumber(request.issue),
                &body,
                request.key.as_deref(),
                request.external,
            )
            .await?
            .url
    } else {
        keeper
            .post_comment(IssueNumber(request.issue), &body)
            .await?
            .url
    };
    let line = format!("{url}\n");
    stdout
        .write_all(line.as_bytes())
        .and_then(|()| stdout.flush())
        .map_err(|_| CommentCommandError::Write { url })
}

/// The text of the body file at `path`, refused when it cannot be read, is not UTF-8 or is
/// blank.
fn read_body(path: &Path) -> Result<String, CommentCommandError> {
    let bytes = std::fs::read(path).map_err(|source| CommentCommandError::Read {
        path: path.to_owned(),
        source,
    })?;
    let text = String::from_utf8(bytes).map_err(|_| CommentCommandError::NotText {
        path: path.to_owned(),
    })?;
    if text.trim().is_empty() {
        return Err(CommentCommandError::Blank {
            path: path.to_owned(),
        });
    }
    Ok(text)
}

/// `body` opened by `marker`'s line and LF, unless its first line, trimmed, already is it.
fn with_marker(body: &str, marker: Marker) -> String {
    let line = marker.line();
    let first = body.split('\n').next().unwrap_or_default();
    if first.trim() == line {
        body.to_owned()
    } else {
        format!("{line}\n{body}")
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use mintswarm_github::STEER_MARKER;

    use super::{CommentCommandError, Marker, REFUSED, read_body, with_marker};

    #[test]
    fn the_marker_opens_the_body() {
        assert_eq!(
            with_marker("Approved.\n", Marker::Steer),
            format!("{STEER_MARKER}\nApproved.\n")
        );
    }

    #[test]
    fn a_body_already_opened_by_the_marker_is_not_doubled() {
        for body in [
            format!("{STEER_MARKER}\nApproved.\n"),
            format!("  {STEER_MARKER}\r\nApproved."),
        ] {
            assert_eq!(with_marker(&body, Marker::Steer), body);
        }
    }

    #[test]
    fn a_marker_further_down_still_gets_one_on_top() {
        let body = format!("<!-- mintswarm: plan approved -->\n{STEER_MARKER}\n");
        assert_eq!(
            with_marker(&body, Marker::Steer),
            format!("{STEER_MARKER}\n{body}")
        );
    }

    #[test]
    fn a_blank_or_missing_body_file_is_refused() {
        let temp = tempfile::TempDir::new().expect("a temporary directory");
        let dir = temp.path();
        let blank = dir.join("blank.md");
        std::fs::write(&blank, " \n\t\r\n").expect("the file is written");
        let error = read_body(&blank).expect_err("a blank body");
        assert!(
            matches!(error, CommentCommandError::Blank { .. }),
            "{error:?}"
        );
        assert_eq!(error.exit_code(), REFUSED);
        let binary = dir.join("binary.md");
        std::fs::write(&binary, b"\xff\xfe").expect("the file is written");
        let error = read_body(&binary).expect_err("not UTF-8");
        assert!(
            matches!(error, CommentCommandError::NotText { .. }),
            "{error:?}"
        );
        let error = read_body(Path::new("/nonexistent/body.md")).expect_err("missing");
        assert!(
            matches!(error, CommentCommandError::Read { .. }),
            "{error:?}"
        );
        assert_eq!(error.exit_code(), REFUSED);
    }
}
