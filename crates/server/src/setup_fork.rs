//! Setup's fork onboarding (design #900 T11): what `project setup settings` reads, judges and
//! prints for a code repository that is a fork.
//!
//! - **Reading:** [`read_forks`] reads each code repository with the operator's token, one
//!   `GET /repos/{owner}/{repo}` each in file order, and keeps the forks as [`Fork`]s.
//! - **Judging:** when the setup file has no tracking tracker, [`judge_forks`] reads each fork's
//!   parent with the operator's token, then the keeper's installation on the fork and on the
//!   parent with a read-only keeper client ([`keeper_client`]), which mints no token. [`judge`]
//!   decides from those facts alone:
//!   - the fork can serve tracking when the keeper's installation on it holds `issues` at
//!     `write` or `admin`, its issues being off a fix and not a bar;
//!   - the parent can serve when the keeper's installation on it holds `issues` at `write` or
//!     `admin` and its issues are on;
//!   - when the parent can serve, both are offered ([`Judgement::Offer`]), the fork's offer naming
//!     what it lacks, and the fork recommended unless the operator maintains the parent;
//!   - when only the fork can, the fixes ([`Judgement::Fixes`]): turn its issues on when they are
//!     off, add it as a tracking tracker and the decision tracker, and add the parent as a source
//!     tracker whose target is the fork's tracker;
//!   - when neither can, why for each ([`Judgement::Neither`]).
//!
//!   [`finding_lines`] gives the finding's stdout lines. Nothing is written to the fork or the
//!   parent: every request is a `GET`.
//! - **The settings branch:** [`settings_fork`] chooses the fork whose own settings branch a
//!   setup file with no settings location gets.
//! - **Advice:** [`upstream_advice`] is the sentence setup and the operator check give for
//!   settings or definitions on a fork's work branch: every pull request from the work branch
//!   carries them upstream to the parent.

use std::ffi::OsString;

use mintswarm_core::mint::MintSource;
use mintswarm_core::watch::{KeeperConfigError, keeper_config};
use mintswarm_domain::project::{CodeRepository, Location};
use mintswarm_domain::tracker::{Kinds, Login, RepoRole};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{
    ClientError, Clock, ForkFacts, GitHubReads, KeyStoreEnv, KeyStoreError, ReadError,
    RepoInstallation, Sources, Token, TokenClient, TokenError,
};

use crate::project_fields::split;

/// Why the keeper's client reads only.
const READ_ONLY: &str = "setup's fork onboarding only reads the keeper's installations";

/// A code repository that is a fork, as the operator's token read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fork {
    /// The fork, `owner/name` as the setup file names it.
    pub repository: String,
    /// Its work branch, from the setup file.
    pub work_branch: BranchName,
    /// The repository it is a fork of, as the host names it.
    pub parent: String,
    /// Whether the fork has issues enabled.
    pub has_issues: bool,
}

/// What a fork lacks to serve the tracking its offer proposes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Lack {
    /// Its issues are off.
    IssuesOff,
    /// The keeper's installation is missing on it, or does not hold `issues` at write.
    KeeperWrite,
}

/// Why a repository cannot serve tracking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Reason {
    /// No installation of the keeper covers it.
    NotCovered,
    /// The keeper's installation on it does not hold `issues` at write.
    NoIssuesWrite,
    /// Its issues are off.
    IssuesOff,
}

impl Reason {
    fn text(self) -> &'static str {
        match self {
            Self::NotCovered => "the keeper's installation does not cover it",
            Self::NoIssuesWrite => "the keeper's installation does not hold issues at write",
            Self::IssuesOff => "issues are off",
        }
    }
}

/// Which of the two offered trackers is recommended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Recommended {
    /// The fork: the operator does not maintain the parent.
    Fork,
    /// The parent: the operator maintains it.
    Parent,
}

/// What setup proposes for a fork when the setup file has no tracking tracker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Judgement {
    /// The parent can serve tracking: the fork and the parent are both offered.
    Offer {
        /// What the fork lacks, in the order the offer names it.
        fork_lacks: Vec<Lack>,
        /// The one recommended.
        recommended: Recommended,
    },
    /// Only the fork can serve tracking, with these fixes.
    Fixes {
        /// Whether its issues are off, so turning them on is a fix.
        issues_off: bool,
    },
    /// Neither can serve tracking.
    Neither {
        /// Why the fork cannot.
        fork_why: Vec<Reason>,
        /// Why the parent cannot.
        parent_why: Vec<Reason>,
    },
}

/// Why the fork onboarding's reads stopped setup.
#[derive(Debug, thiserror::Error)]
pub enum ForkError {
    /// A repository's client cannot be built.
    #[error("cannot read {repository}")]
    Client {
        repository: String,
        source: ClientError,
    },
    /// A repository read with the operator's token failed.
    #[error("cannot read whether {repository} is a fork")]
    ForkRead {
        repository: String,
        source: ReadError,
    },
    /// The key store's environment cannot be read.
    #[error("the key store's environment cannot be read")]
    KeyStore(#[source] KeyStoreError),
    /// The keeper's role config cannot be used.
    #[error("the keeper's role config cannot be used")]
    KeeperConfig(#[source] KeeperConfigError),
    /// The keeper's client cannot be built.
    #[error("the keeper's client cannot be built")]
    KeeperClient(#[source] TokenError),
    /// The keeper's installation on a repository cannot be read; a 404 is no installation and
    /// never this.
    #[error("cannot read the keeper's installation on {repository}")]
    InstallationRead {
        repository: String,
        source: TokenError,
    },
}

/// The repository reads of `repository` through GitHub at `source`.
fn reads(source: &MintSource, repository: &str) -> Result<GitHubReads, ForkError> {
    let (owner, name) = split(repository);
    GitHubReads::new(
        &source.api_base,
        owner,
        name,
        Kinds::issue_types([]),
        Vec::new(),
        Login(String::new()),
    )
    .map(|reads| reads.with_retry(source.retry))
    .map_err(|source| ForkError::Client {
        repository: repository.to_owned(),
        source,
    })
}

/// The [`ForkFacts`] of `repository`, read with the operator's `token`.
async fn read_facts(
    source: &MintSource,
    token: &Token,
    repository: &str,
) -> Result<ForkFacts, ForkError> {
    reads(source, repository)?
        .read_fork_facts(token)
        .await
        .map_err(|error| ForkError::ForkRead {
            repository: repository.to_owned(),
            source: error,
        })
}

/// The forks among `repositories`, in file order, each read once with the operator's `token`.
pub async fn read_forks(
    source: &MintSource,
    token: &Token,
    repositories: &[CodeRepository],
) -> Result<Vec<Fork>, ForkError> {
    let mut forks = Vec::new();
    for repository in repositories {
        let facts = read_facts(source, token, &repository.repository).await?;
        if let Some(parent) = facts.parent {
            forks.push(Fork {
                repository: repository.repository.clone(),
                work_branch: repository.setup.work_branch.clone(),
                parent,
                has_issues: facts.has_issues,
            });
        }
    }
    Ok(forks)
}

/// A keeper client that only reads, from the keeper's role config and the key store: it signs
/// App JWTs for installation reads and mints no token.
pub fn keeper_client(
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
) -> Result<TokenClient, ForkError> {
    let env = key_env.map_err(ForkError::KeyStore)?;
    let (_, config) = keeper_config(&lookup, &env.home).map_err(ForkError::KeeperConfig)?;
    TokenClient::with_app_config(
        &source.api_base,
        config,
        source.tools.clone(),
        env,
        Clock::system(),
        Sources::read_only_without_records(READ_ONLY),
    )
    .map_err(ForkError::KeeperClient)
}

/// The keeper's installation on `repository`, or `None` for a 404.
async fn read_installation(
    keeper: &TokenClient,
    repository: &str,
) -> Result<Option<RepoInstallation>, ForkError> {
    let (owner, name) = split(repository);
    match keeper.installation_permissions(owner, name).await {
        Ok(installation) => Ok(Some(installation)),
        Err(TokenError::Status { status, .. }) if status.as_u16() == 404 => Ok(None),
        Err(source) => Err(ForkError::InstallationRead {
            repository: repository.to_owned(),
            source,
        }),
    }
}

/// Each fork with its [`Judgement`], in order: for each fork, its parent read with the
/// operator's `token`, then the keeper's installation on the fork and on the parent.
pub async fn judge_forks(
    source: &MintSource,
    token: &Token,
    keeper: &TokenClient,
    forks: &[Fork],
) -> Result<Vec<Judgement>, ForkError> {
    let mut judgements = Vec::new();
    for fork in forks {
        let parent = read_facts(source, token, &fork.parent).await?;
        let fork_install = read_installation(keeper, &fork.repository).await?;
        let parent_install = read_installation(keeper, &fork.parent).await?;
        judgements.push(judge(
            fork,
            &parent,
            fork_install.as_ref(),
            parent_install.as_ref(),
        ));
    }
    Ok(judgements)
}

/// Why the keeper's `installation` cannot serve tracking, if it cannot: none, or without
/// `issues` at write.
fn installation_reason(installation: Option<&RepoInstallation>) -> Option<Reason> {
    match installation {
        None => Some(Reason::NotCovered),
        Some(installation) => match installation.level("issues") {
            Some("write" | "admin") => None,
            _ => Some(Reason::NoIssuesWrite),
        },
    }
}

/// The judgement of `fork`, from its parent's facts and the keeper's installations on each.
pub fn judge(
    fork: &Fork,
    parent: &ForkFacts,
    fork_install: Option<&RepoInstallation>,
    parent_install: Option<&RepoInstallation>,
) -> Judgement {
    let fork_reason = installation_reason(fork_install);
    let mut parent_why: Vec<Reason> = installation_reason(parent_install).into_iter().collect();
    if !parent.has_issues {
        parent_why.push(Reason::IssuesOff);
    }
    if parent_why.is_empty() {
        let mut fork_lacks = Vec::new();
        if !fork.has_issues {
            fork_lacks.push(Lack::IssuesOff);
        }
        if fork_reason.is_some() {
            fork_lacks.push(Lack::KeeperWrite);
        }
        let recommended = if parent.viewer.at_least(RepoRole::Maintain) {
            Recommended::Parent
        } else {
            Recommended::Fork
        };
        return Judgement::Offer {
            fork_lacks,
            recommended,
        };
    }
    match fork_reason {
        None => Judgement::Fixes {
            issues_off: !fork.has_issues,
        },
        Some(reason) => Judgement::Neither {
            fork_why: vec![reason],
            parent_why,
        },
    }
}

/// The finding's stdout lines for `fork` and its `judgement`.
pub fn finding_lines(fork: &Fork, judgement: &Judgement) -> Vec<String> {
    let (f, p) = (&fork.repository, &fork.parent);
    let mut lines = vec![format!(
        "finding fork {f}: a fork of {p}, and no tracker in the setup file has the tracking role"
    )];
    let source = format!("{p} as a source tracker whose target is {f}'s tracker");
    match judgement {
        Judgement::Fixes { issues_off } => {
            if *issues_off {
                lines.push(format!("fix: turn issues on in {f}"));
            }
            lines.push(format!(
                "fix: add {f} as a tracking tracker and as the decision tracker"
            ));
            lines.push(format!("fix: add {source}"));
        }
        Judgement::Offer {
            fork_lacks,
            recommended,
        } => {
            let needs: Vec<String> = fork_lacks
                .iter()
                .map(|lack| match lack {
                    Lack::IssuesOff => format!("turn issues on in {f}"),
                    Lack::KeeperWrite => format!("install the keeper on {f} with issues at write"),
                })
                .collect();
            let needs = if needs.is_empty() {
                String::new()
            } else {
                format!("; it needs: {}", needs.join(", "))
            };
            let (fork_mark, parent_mark) = match recommended {
                Recommended::Fork => (format!(" (recommended: you do not maintain {p})"), ""),
                Recommended::Parent => (String::new(), " (recommended: you maintain it)"),
            };
            lines.push(format!(
                "offer: {f} as the tracking tracker and the decision tracker, with {source}{needs}{fork_mark}"
            ));
            lines.push(format!(
                "offer: {p} as the tracking tracker and the decision tracker{parent_mark}"
            ));
        }
        Judgement::Neither {
            fork_why,
            parent_why,
        } => {
            for (repository, why) in [(f, fork_why), (p, parent_why)] {
                let why: Vec<&str> = why.iter().map(|reason| reason.text()).collect();
                lines.push(format!(
                    "cannot serve tracking: {repository}: {}",
                    why.join("; ")
                ));
            }
        }
    }
    lines
}

/// The advice for `what`, `settings` or `definitions`, on the work branch `branch` of
/// `repository`, a fork of `parent`.
pub fn upstream_advice(what: &str, repository: &str, parent: &str, branch: &str) -> String {
    format!(
        "{repository} is a fork of {parent} and holds the {what} on its work branch {branch}, so \
         every pull request from the work branch carries the {what} upstream to {parent}"
    )
}

/// The fork whose settings branch a setup file with no settings location gets: the first whose
/// own repository or parent is the definitions repository, otherwise the first, in file order.
pub fn settings_fork<'a>(forks: &'a [Fork], definitions: &Location) -> Option<&'a Fork> {
    let holds = |repository: &str| repository.eq_ignore_ascii_case(&definitions.repository);
    forks
        .iter()
        .find(|fork| holds(&fork.repository) || holds(&fork.parent))
        .or_else(|| forks.first())
}

/// The fork among `forks` that is `repository`, compared in ASCII lower case.
pub fn fork_of<'a>(forks: &'a [Fork], repository: &str) -> Option<&'a Fork> {
    forks
        .iter()
        .find(|fork| fork.repository.eq_ignore_ascii_case(repository))
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use mintswarm_domain::hosting::Host;
    use mintswarm_domain::ids::InstallationId;

    use super::*;

    fn fork(has_issues: bool) -> Fork {
        Fork {
            repository: "me/widgets".to_owned(),
            work_branch: BranchName("main".to_owned()),
            parent: "up/widgets".to_owned(),
            has_issues,
        }
    }

    fn parent(has_issues: bool, viewer: RepoRole) -> ForkFacts {
        ForkFacts {
            parent: None,
            has_issues,
            viewer,
        }
    }

    fn installation(issues: Option<&str>) -> RepoInstallation {
        let mut permissions = BTreeMap::from([("metadata".to_owned(), "read".to_owned())]);
        if let Some(level) = issues {
            permissions.insert("issues".to_owned(), level.to_owned());
        }
        RepoInstallation {
            id: InstallationId(7),
            permissions,
        }
    }

    #[test]
    fn the_judgement_table() {
        let write = installation(Some("write"));
        let admin = installation(Some("admin"));
        let read = installation(Some("read"));
        let none = installation(None);
        // (fork issues, fork install, parent issues, parent viewer, parent install, judgement)
        let cases = [
            (
                false,
                Some(&write),
                true,
                RepoRole::Write,
                None,
                Judgement::Fixes { issues_off: true },
            ),
            (
                true,
                Some(&admin),
                false,
                RepoRole::Admin,
                Some(&write),
                Judgement::Fixes { issues_off: false },
            ),
            (
                true,
                Some(&write),
                true,
                RepoRole::Write,
                Some(&write),
                Judgement::Offer {
                    fork_lacks: vec![],
                    recommended: Recommended::Fork,
                },
            ),
            (
                false,
                None,
                true,
                RepoRole::Read,
                Some(&admin),
                Judgement::Offer {
                    fork_lacks: vec![Lack::IssuesOff, Lack::KeeperWrite],
                    recommended: Recommended::Fork,
                },
            ),
            (
                true,
                Some(&read),
                true,
                RepoRole::Maintain,
                Some(&write),
                Judgement::Offer {
                    fork_lacks: vec![Lack::KeeperWrite],
                    recommended: Recommended::Parent,
                },
            ),
            (
                true,
                None,
                true,
                RepoRole::Admin,
                None,
                Judgement::Neither {
                    fork_why: vec![Reason::NotCovered],
                    parent_why: vec![Reason::NotCovered],
                },
            ),
            (
                true,
                Some(&none),
                false,
                RepoRole::Write,
                Some(&read),
                Judgement::Neither {
                    fork_why: vec![Reason::NoIssuesWrite],
                    parent_why: vec![Reason::NoIssuesWrite, Reason::IssuesOff],
                },
            ),
        ];
        for (i, (fork_issues, fork_install, parent_issues, viewer, parent_install, expected)) in
            cases.into_iter().enumerate()
        {
            assert_eq!(
                judge(
                    &fork(fork_issues),
                    &parent(parent_issues, viewer),
                    fork_install,
                    parent_install,
                ),
                expected,
                "case {i}"
            );
        }
    }

    #[test]
    fn the_offer_names_the_forks_lacks_and_one_recommendation() {
        let lines = finding_lines(
            &fork(false),
            &Judgement::Offer {
                fork_lacks: vec![Lack::IssuesOff, Lack::KeeperWrite],
                recommended: Recommended::Fork,
            },
        );
        assert_eq!(lines.len(), 3, "{lines:?}");
        assert!(lines[1].starts_with("offer: me/widgets "), "{lines:?}");
        assert!(lines[1].contains("turn issues on in me/widgets"));
        assert!(lines[1].contains("install the keeper on me/widgets with issues at write"));
        assert!(lines[1].ends_with("(recommended: you do not maintain up/widgets)"));
        assert!(lines[2].starts_with("offer: up/widgets "), "{lines:?}");
        assert!(!lines[2].contains("recommended"));
    }

    fn location(repository: &str) -> Location {
        Location {
            host: Host::Github,
            repository: repository.to_owned(),
            git_ref: BranchName("main".to_owned()),
            path: String::new(),
            installation_id: None,
        }
    }

    #[test]
    fn the_settings_fork_is_the_one_tied_to_the_definitions_else_the_first() {
        let first = Fork {
            repository: "me/a".to_owned(),
            parent: "up/a".to_owned(),
            ..fork(true)
        };
        let second = Fork {
            repository: "me/b".to_owned(),
            parent: "up/b".to_owned(),
            ..fork(true)
        };
        let forks = [first, second];
        assert_eq!(
            settings_fork(&forks, &location("UP/b")).map(|fork| fork.repository.as_str()),
            Some("me/b")
        );
        assert_eq!(
            settings_fork(&forks, &location("me/b")).map(|fork| fork.repository.as_str()),
            Some("me/b")
        );
        assert_eq!(
            settings_fork(&forks, &location("o/defs")).map(|fork| fork.repository.as_str()),
            Some("me/a")
        );
        assert_eq!(settings_fork(&[], &location("o/defs")), None);
    }

    #[test]
    fn the_advice_gives_the_upstream_reason() {
        assert_eq!(
            upstream_advice("definitions", "me/w", "up/w", "main"),
            "me/w is a fork of up/w and holds the definitions on its work branch main, so every \
             pull request from the work branch carries the definitions upstream to up/w"
        );
    }
}
