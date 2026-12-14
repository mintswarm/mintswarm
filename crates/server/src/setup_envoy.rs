//! The envoy's part of the setup steps that write rulesets as the envoy's signed-in user, which
//! `project setup memories` and `project setup landing` share.
//!
//! [`sign_in`] runs the envoy's device flow, printing the sign-in line, and checks that
//! `GET /user/installations` holds the envoy's installation with `administration: write` over
//! the repository. [`present`] matches each expected ruleset with the repository's own ruleset
//! of its name, refusing one that differs. [`say`] and [`state`] write the steps' stdout lines.
//! Every failure is an [`EnvoyError`], whose [`exit_code`](EnvoyError::exit_code) is
//! [`REFUSED`] for a refusal before anything is written and [`FAILED`] otherwise.

use std::io::{self, Write};

use mintswarm_github::{
    ClientError, EnvoyConfig, ReadError, RetryPolicy, Ruleset, RulesetClient, RulesetError, Token,
    UserInstallationReads, UserTokenClient, UserTokenError, UserTokens,
};

use crate::setup_memories::{FAILED, REFUSED, differences};

/// The `source_type` of a ruleset the repository holds itself.
pub(crate) const REPOSITORY_SOURCE: &str = "Repository";

/// The permission the envoy's installation must hold at write level to create rulesets.
pub(crate) const ADMINISTRATION: &str = "administration";

/// Why the envoy's sign-in, a ruleset match or a stdout line failed.
#[derive(Debug, thiserror::Error)]
pub(crate) enum EnvoyError {
    #[error("cannot build a GitHub client")]
    Client(#[source] ClientError),
    #[error("the envoy's device flow was refused")]
    DeviceRefused(#[source] UserTokenError),
    #[error("the envoy's device flow failed")]
    Device(#[source] UserTokenError),
    #[error("cannot read the signed-in user's installations")]
    Installations(#[source] ReadError),
    #[error("{slug} is not installed for the signed-in user")]
    NotInstalled { slug: String },
    #[error("{slug} lacks administration: write")]
    NoAdministration { slug: String },
    #[error("{slug} does not cover {repository}")]
    NotCovered { slug: String, repository: String },
    #[error("cannot read the repository's rulesets")]
    Rulesets(#[source] RulesetError),
    #[error("ruleset {name} differs: {differences}")]
    Differs { name: String, differences: String },
    #[error("cannot write to stdout")]
    Output(#[source] io::Error),
}

impl EnvoyError {
    /// [`REFUSED`] for a refusal before anything is written, [`FAILED`] otherwise.
    pub(crate) fn exit_code(&self) -> u8 {
        match self {
            Self::Client(_)
            | Self::DeviceRefused(_)
            | Self::NotInstalled { .. }
            | Self::NoAdministration { .. }
            | Self::NotCovered { .. }
            | Self::Differs { .. } => REFUSED,
            Self::Device(_) | Self::Installations(_) | Self::Rulesets(_) | Self::Output(_) => {
                FAILED
            }
        }
    }
}

/// A device-flow error as a refusal when GitHub refused the sign-in, and as a failure otherwise.
pub(crate) fn device_error(error: UserTokenError) -> EnvoyError {
    match error {
        UserTokenError::DeviceExpired
        | UserTokenError::AccessDenied
        | UserTokenError::DeviceFlowDisabled
        | UserTokenError::IncorrectClientCredentials
        | UserTokenError::IncorrectDeviceCode
        | UserTokenError::Refused { .. } => EnvoyError::DeviceRefused(error),
        _ => EnvoyError::Device(error),
    }
}

/// Signs in as the envoy's user through the device flow at `web_base` and GitHub's API at `api`,
/// writing the verification URL and the user code to `stdout`, and checks that the signed-in
/// user's installations hold the envoy's, with `administration: write`, covering `repository`
/// (`OWNER/NAME`, matched ignoring ASCII case).
///
/// The tokens it gives are for the caller's run only, never printed or stored.
pub(crate) async fn sign_in(
    web_base: &str,
    api: &str,
    retry: RetryPolicy,
    envoy: &EnvoyConfig,
    repository: &str,
    stdout: &mut impl Write,
) -> Result<UserTokens, EnvoyError> {
    let users = UserTokenClient::new(web_base, api, &envoy.client_id)
        .map_err(EnvoyError::Client)?
        .with_retry(retry);
    let device = users.start_device().await.map_err(device_error)?;
    say(
        stdout,
        &format!(
            "sign in: open {} and enter {}",
            device.verification_uri, device.user_code
        ),
    )?;
    let tokens = users.wait_for_device(&device).await.map_err(device_error)?;
    let user = tokens.access();

    let reads = UserInstallationReads::new(api)
        .map_err(EnvoyError::Client)?
        .with_retry(retry);
    let installations = reads.list(user).await.map_err(EnvoyError::Installations)?;
    let installation = installations
        .iter()
        .find(|found| found.app_id == envoy.app_id)
        .ok_or_else(|| EnvoyError::NotInstalled {
            slug: envoy.slug.clone(),
        })?;
    if installation.level(ADMINISTRATION) != Some("write") {
        return Err(EnvoyError::NoAdministration {
            slug: envoy.slug.clone(),
        });
    }
    let covered = reads
        .repositories(user, installation.id)
        .await
        .map_err(EnvoyError::Installations)?;
    if !covered
        .iter()
        .any(|name| name.eq_ignore_ascii_case(repository))
    {
        return Err(EnvoyError::NotCovered {
            slug: envoy.slug.clone(),
            repository: repository.to_owned(),
        });
    }
    Ok(tokens)
}

/// The id of the repository's own ruleset of each expected name, `None` where there is none,
/// each read by id and refused as [`EnvoyError::Differs`] when it differs.
pub(crate) async fn present(
    rulesets: &RulesetClient,
    user: &Token,
    expected: &[Ruleset],
) -> Result<Vec<Option<u64>>, EnvoyError> {
    let listed = rulesets.list(user).await.map_err(EnvoyError::Rulesets)?;
    let mut present = Vec::with_capacity(expected.len());
    for want in expected {
        let Some(summary) = listed
            .iter()
            .find(|summary| summary.source_type == REPOSITORY_SOURCE && summary.name == want.name)
        else {
            present.push(None);
            continue;
        };
        let read = rulesets
            .read(user, summary.id)
            .await
            .map_err(EnvoyError::Rulesets)?;
        let found = differences(want, &read.ruleset);
        if !found.is_empty() {
            return Err(EnvoyError::Differs {
                name: want.name.clone(),
                differences: found.join("; "),
            });
        }
        present.push(Some(read.id));
    }
    Ok(present)
}

/// Writes `line` and a line break to `stdout`, flushed so it shows at once.
pub(crate) fn say(stdout: &mut impl Write, line: &str) -> Result<(), EnvoyError> {
    writeln!(stdout, "{line}")
        .and_then(|()| stdout.flush())
        .map_err(EnvoyError::Output)
}

/// `created` or `already present`.
pub(crate) fn state(created: bool) -> &'static str {
    if created {
        "created"
    } else {
        "already present"
    }
}

#[cfg(test)]
mod tests {
    use mintswarm_github::{ClientError, ReadError, RulesetError, UserTokenError};

    use super::{EnvoyError, device_error};
    use crate::setup_memories::{FAILED, REFUSED};

    fn not_found() -> ReadError {
        ReadError::NotFound {
            endpoint: "GET /x".to_owned(),
        }
    }

    #[test]
    fn refusals_exit_2() {
        let refused = [
            EnvoyError::Client(ClientError::Client),
            device_error(UserTokenError::AccessDenied),
            device_error(UserTokenError::DeviceExpired),
            device_error(UserTokenError::Refused {
                code: "other".to_owned(),
            }),
            EnvoyError::NotInstalled {
                slug: "acme-envoy".to_owned(),
            },
            EnvoyError::NoAdministration {
                slug: "acme-envoy".to_owned(),
            },
            EnvoyError::NotCovered {
                slug: "acme-envoy".to_owned(),
                repository: "acme/widgets".to_owned(),
            },
            EnvoyError::Differs {
                name: "x".to_owned(),
                differences: "y".to_owned(),
            },
        ];
        for error in &refused {
            assert_eq!(error.exit_code(), REFUSED, "{error:?}");
        }
    }

    #[test]
    fn failures_exit_1() {
        let failed = [
            device_error(UserTokenError::Transport {
                endpoint: "POST /login/device/code".to_owned(),
            }),
            EnvoyError::Installations(not_found()),
            EnvoyError::Rulesets(RulesetError::Read(not_found())),
            EnvoyError::Output(std::io::Error::other("closed")),
        ];
        for error in &failed {
            assert_eq!(error.exit_code(), FAILED, "{error:?}");
        }
    }
}
