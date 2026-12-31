//! `mintswarm-server token`: an installation token for one repository, narrowed to the
//! permissions asked for, printed alone on stdout. The App JWT and the private key never reach
//! stdout or stderr.
//!
//! The record options, `--config` or `--project-setup`, give the project records whose token
//! sources the client carries: a token for a source tracker's repository asks only for
//! `issues: read` and `metadata: read`, or anything but `issues: write` on a source that is also
//! a code repository. With neither option, and for a record that does not load, every request is
//! refused before GitHub is reached.

use std::error::Error;
use std::ffi::OsString;
use std::io::Write;

use mintswarm_core::mint::{MintError, MintSource, Role, mint_token};
use mintswarm_github::{KeyStoreEnv, KeyStoreError, Permissions, PermissionsError};

use crate::records::{RecordArgs, RecordError};

/// The exit code of a refusal before GitHub is reached.
pub const REFUSED: u8 = 2;
/// The exit code of a failure while reaching GitHub, or one GitHub answered.
pub const FAILED: u8 = 1;

/// What is asked for, as given on the command line.
#[derive(Clone, Debug)]
pub struct Request {
    /// The App to mint as.
    pub role: Role,
    /// The repository, as `OWNER/NAME`.
    pub repo: String,
    /// The permissions, as a JSON object of names to `read` or `write`.
    pub permissions: String,
    /// The record options: where the project records whose token sources the client carries
    /// come from.
    pub records: RecordArgs,
}

/// Why `token` printed no token.
#[derive(Debug, thiserror::Error)]
enum TokenCommandError {
    #[error("--repo must be OWNER/NAME, not '{0}'")]
    Repo(String),
    #[error(transparent)]
    Records(#[from] RecordError),
    #[error(transparent)]
    Permissions(#[from] PermissionsError),
    #[error(transparent)]
    Mint(#[from] MintError),
    #[error("cannot write the token to stdout")]
    Write,
}

impl TokenCommandError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Repo(_) | Self::Records(_) | Self::Permissions(_) => REFUSED,
            Self::Mint(error) if error.before_request() => REFUSED,
            Self::Mint(_) | Self::Write => FAILED,
        }
    }
}

/// Runs `token`: loads the records `request`'s record options name, then mints the token it asks
/// for from GitHub at `source` with the records' token sources, with `lookup` reading the
/// environment and `key_env` the key store's environment, and writes `<token>\n` to `stdout`.
/// Records that do not load, or no record option, are a refusal. Gives 0 with the token; otherwise writes nothing to `stdout` and one
/// `mintswarm-server token: ` line to `stderr`, and gives [`REFUSED`] for a failure before GitHub
/// is reached and [`FAILED`] for one while reaching it or answered by it, or for a token that
/// cannot be written to `stdout`.
pub async fn run(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> u8 {
    match mint(request, source, lookup, key_env, stdout).await {
        Ok(()) => 0,
        Err(error) => {
            // Nothing more can be done when stderr fails too; the exit code still says it.
            let _ = writeln!(stderr, "{}", error_line("token", &error));
            error.exit_code()
        }
    }
}

async fn mint(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    stdout: &mut impl Write,
) -> Result<(), TokenCommandError> {
    let records = request.records.load(&lookup).await?;
    let (owner, repo) =
        split_repo(&request.repo).ok_or_else(|| TokenCommandError::Repo(request.repo.clone()))?;
    let permissions = Permissions::from_json(&request.permissions)?;
    let token = mint_token(
        request.role,
        owner,
        repo,
        &permissions,
        source,
        lookup,
        key_env,
        records.token_sources(),
    )
    .await?;
    let line = format!("{}\n", token.expose());
    stdout
        .write_all(line.as_bytes())
        .and_then(|()| stdout.flush())
        .map_err(|_| TokenCommandError::Write)
}

/// `OWNER/NAME` split in two, each part non-empty; `None` for anything else.
pub(crate) fn split_repo(repo: &str) -> Option<(&str, &str)> {
    let (owner, name) = repo.split_once('/')?;
    (!owner.is_empty() && !name.is_empty() && !name.contains('/')).then_some((owner, name))
}

/// `mintswarm-server <command>: ` and the error's text, each source in its chain appended after
/// `: ` unless its text already ends the line, on one line.
pub(crate) fn error_line(command: &str, error: &(dyn Error + 'static)) -> String {
    let mut line = format!("mintswarm-server {command}: {error}");
    let mut source = error.source();
    while let Some(cause) = source {
        let text = cause.to_string();
        if !line.ends_with(&text) {
            line.push_str(": ");
            line.push_str(&text);
        }
        source = cause.source();
    }
    line.replace(['\n', '\r'], " ")
}

#[cfg(test)]
mod tests {
    use super::split_repo;

    #[test]
    fn repo_is_exactly_owner_and_name() {
        assert_eq!(split_repo("octo/widgets"), Some(("octo", "widgets")));
        for bad in [
            "",
            "octo",
            "/widgets",
            "octo/",
            "/",
            "octo/widgets/extra",
            "octo//w",
        ] {
            assert_eq!(split_repo(bad), None, "{bad}");
        }
    }
}
