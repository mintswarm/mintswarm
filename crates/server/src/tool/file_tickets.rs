//! `mintswarm-server tool file-tickets N --repo OWNER/NAME --setup FILE --base COMMIT --record-url
//! URL [--artefact NUMBER]`: the plane's built-in `file_tickets`
//! ([`mintswarm_core::file_tickets`]) for the parent issue N, as the keeper, with tokens minted in
//! process.
//!
//! The record URL must be `https://github.com/OWNER/NAME/issues/N#issuecomment-ID`. The project
//! record comes from the setup file, and the project config is loaded at `--base` through the
//! keeper; its intake trust gives the trusted labels (`tracker.ingest.trusted.labels`, from
//! `trust.yaml` or split from `config.yaml`), and the repository's view the kinds and the
//! component label pattern. The record is read from the parent's comments, the
//! decomposition artefact it binds is read from the parent, by the number its binding list names
//! or, for a record that binds only its digest, by `--artefact`, and held to the record's sha256;
//! then the built-in runs, reading its listing again after GitHub's listing lag with a real
//! pause.
//!
//! It prints one ``ticket <key> #<n> <url> filed|found|existing`` line per ticket, one
//! `fact <issue> <json>` line per link added, the `link_changed` fact the session records with
//! `tool fact append`, and last `outcome: done` or `outcome: partial`.
//!
//! Exit 0 for `done`. Exit 3 for `partial`, after its lines, with the tracker failure on one
//! stderr line: run it again. Exit 1 for a parent that is neither a plan nor a design issue, and
//! for a failure while reaching GitHub or answered by it before any write. Exit 2 for a bad
//! argument, an unusable setup or config, a refused artefact, record or decomposition, two issues
//! for one key, a found child whose type or labels differ, and a keeper refusal before any
//! request. Every failure writes one `mintswarm-server tool file-tickets: ` line on stderr.

use std::ffi::OsString;
use std::future::Future;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mintswarm_config::{Pins, ProjectConfigError, load_project_config, load_project_setup};
use mintswarm_core::file_tickets::{
    AddedLink, FileTickets, FileTicketsError, Filed, approved_decomposition,
    component_label_pattern, file_tickets,
};
use mintswarm_core::keeper_client::{KeeperError, KeeperLocations};
use mintswarm_core::mint::MintSource;
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::{IssueNumber, RevId};
use mintswarm_domain::project::{ProjectRecord, ProjectRecordError};
use mintswarm_domain::tracker::Issues;
use mintswarm_github::{KeyStoreEnv, KeyStoreError, is_commit_id};
use serde_json::json;

use crate::records::{HandleError, RecordArgs, RecordError};
use crate::token::{error_line, split_repo};

/// The exit code of a refusal before GitHub is reached, or of an unusable input.
pub const REFUSED: u8 = 2;
/// The exit code of a parent of another type, or a failure while reaching GitHub or answered by
/// it before any write.
pub const FAILED: u8 = 1;
/// The exit code of a round a tracker failure stopped part-way: run it again.
pub const PARTIAL: u8 = 3;

/// The command's name in its stderr lines.
const NAME: &str = "tool file-tickets";

/// What the command is given.
#[derive(Clone, Debug)]
pub struct Request {
    /// The repository, as `OWNER/NAME`.
    pub repo: String,
    /// The project setup file the record is read from.
    pub setup: PathBuf,
    /// The settings commit the config is read at, a full commit id.
    pub base: String,
    /// The parent issue's number.
    pub issue: u64,
    /// The approval record's URL.
    pub record_url: String,
    /// The decomposition artefact's number, needed for a record that binds only its digest.
    pub artefact: Option<u64>,
    /// Where the project records `repo` is resolved against come from.
    pub records: RecordArgs,
}

/// Why `tool file-tickets` did not finish.
#[derive(Debug, thiserror::Error)]
enum CommandError {
    #[error("--repo must be OWNER/NAME, not '{0}'")]
    Repo(String),
    #[error("--base must be a full commit id, not '{0}'")]
    Base(String),
    #[error(
        "--record-url must be https://github.com/{repo}/issues/{issue}#issuecomment-ID, not '{url}'"
    )]
    RecordUrl {
        repo: String,
        issue: u64,
        url: String,
    },
    #[error("cannot read the project setup {}", path.display())]
    ReadSetup {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("the project setup {}", path.display())]
    LoadSetup {
        path: PathBuf,
        #[source]
        source: mintswarm_config::Error,
    },
    #[error("the project setup {}", path.display())]
    Record {
        path: PathBuf,
        #[source]
        source: ProjectRecordError,
    },
    #[error("{repo} is no repository of the project")]
    NoRepository { repo: String },
    #[error("the project config at the base: {error}")]
    Config {
        error: Box<ProjectConfigError>,
        keeper: Option<Box<KeeperError>>,
    },
    #[error("the config at the base: {0}")]
    Labels(String),
    #[error("#{issue} has no comment {id}, the approval record")]
    NoRecord { issue: u64, id: u64 },
    #[error(transparent)]
    Records(#[from] RecordError),
    #[error(transparent)]
    Keeper(#[from] KeeperError),
    #[error(transparent)]
    Filing(#[from] FileTicketsError<KeeperError>),
    #[error("the round stopped part-way; run it again")]
    Partial(#[source] KeeperError),
    #[error("the lines could not be written to stdout")]
    Write,
}

impl CommandError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::Repo(_)
            | Self::Records(_)
            | Self::Base(_)
            | Self::RecordUrl { .. }
            | Self::ReadSetup { .. }
            | Self::LoadSetup { .. }
            | Self::Record { .. }
            | Self::NoRepository { .. }
            | Self::Labels(_)
            | Self::NoRecord { .. } => REFUSED,
            Self::Config {
                keeper: Some(error),
                ..
            } => keeper_code(error),
            Self::Config {
                error,
                keeper: None,
            } => match error.as_ref() {
                ProjectConfigError::Read { error, .. } => match error {
                    RepoReadError::OutOfRepository
                    | RepoReadError::InvalidRev
                    | RepoReadError::InvalidPath => REFUSED,
                    _ => FAILED,
                },
                _ => REFUSED,
            },
            Self::Keeper(error) | Self::Filing(FileTicketsError::Read(error)) => keeper_code(error),
            Self::Filing(FileTicketsError::ParentType { .. }) => FAILED,
            Self::Filing(FileTicketsError::InputUnusable(_)) => REFUSED,
            Self::Partial(_) => PARTIAL,
            Self::Write => FAILED,
        }
    }
}

/// [`REFUSED`] for a keeper error before any request, [`FAILED`] otherwise.
fn keeper_code(error: &KeeperError) -> u8 {
    if error.before_request() {
        REFUSED
    } else {
        FAILED
    }
}

/// Runs `request` on GitHub at `source` as the keeper, with `lookup` reading the environment,
/// `key_env` the key store's environment, and `pause` waiting between the listing's reads.
///
/// Writes the lines the module doc names to `stdout`, and gives 0 for `done`; for `partial` it
/// writes them too, then one line on `stderr`, and gives [`PARTIAL`]. Any other failure writes
/// nothing to `stdout`, one line to `stderr`, and gives [`REFUSED`] or [`FAILED`].
pub async fn run<P, F>(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    pause: P,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> u8
where
    P: Fn(Duration) -> F,
    F: Future<Output = ()>,
{
    let filed = match act(request, source, lookup, key_env, pause).await {
        Ok(filed) => filed,
        Err(error) => return fail(stderr, &error),
    };
    let lines = lines(request, &filed);
    if stdout
        .write_all(lines.as_bytes())
        .and_then(|()| stdout.flush())
        .is_err()
    {
        return fail(stderr, &CommandError::Write);
    }
    match filed.error {
        None => 0,
        Some(error) => fail(stderr, &CommandError::Partial(error)),
    }
}

fn fail(stderr: &mut impl Write, error: &CommandError) -> u8 {
    // Nothing more can be done when stderr fails too; the exit code still says it.
    let _ = writeln!(stderr, "{}", error_line(NAME, error));
    error.exit_code()
}

/// The comment id of `url` when it is `https://github.com/<repo>/issues/<issue>#issuecomment-ID`,
/// the repository compared ASCII case-insensitively.
fn record_id(url: &str, repo: &str, issue: u64) -> Option<u64> {
    let rest = url.strip_prefix("https://github.com/")?;
    let (path, fragment) = rest.split_once('#')?;
    let (named, number) = path.split_once("/issues/")?;
    if !named.eq_ignore_ascii_case(repo) || number != issue.to_string() {
        return None;
    }
    let id = fragment.strip_prefix("issuecomment-")?;
    if id.is_empty() || !id.bytes().all(|c| c.is_ascii_digit()) {
        return None;
    }
    id.parse().ok().filter(|id| *id > 0)
}

async fn act<P, F>(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    pause: P,
) -> Result<Filed<KeeperError>, CommandError>
where
    P: Fn(Duration) -> F,
    F: Future<Output = ()>,
{
    let (owner, repo) =
        split_repo(&request.repo).ok_or_else(|| CommandError::Repo(request.repo.clone()))?;
    if !is_commit_id(&request.base) {
        return Err(CommandError::Base(request.base.clone()));
    }
    let id = record_id(&request.record_url, &request.repo, request.issue).ok_or_else(|| {
        CommandError::RecordUrl {
            repo: request.repo.clone(),
            issue: request.issue,
            url: request.record_url.clone(),
        }
    })?;
    let base = RevId(request.base.clone());
    let parent = IssueNumber(request.issue);
    let record = project_record(&request.setup)?;
    let keeper = request
        .records
        .keeper_client(owner, repo, source, lookup, key_env)
        .await
        .map_err(HandleError::into_command::<CommandError>)?;
    let key = record
        .repositories()
        .iter()
        .find(|repository| repository.repository.eq_ignore_ascii_case(&request.repo))
        .map(|repository| repository.repo_key.clone())
        .ok_or_else(|| CommandError::NoRepository {
            repo: request.repo.clone(),
        })?;
    let pins = Pins {
        definitions: base.clone(),
        settings: base,
    };
    let reader = KeeperLocations::new(&keeper);
    let loaded = load_project_config(&reader, &record, &pins, None).await;
    let kept = reader.into_error();
    let config = loaded.map_err(|error| CommandError::Config {
        error: Box::new(error),
        keeper: kept.map(Box::new),
    })?;
    let view = config
        .view(&key)
        .ok_or_else(|| CommandError::NoRepository {
            repo: request.repo.clone(),
        })?
        .config();
    let trusted = config.intake_trust().labels.clone();
    let kinds = view.kinds().clone();
    let pattern = component_label_pattern(view).map_err(CommandError::Labels)?;
    let keeper = keeper.with_kinds(kinds)?;
    let read = Issues::read_issue(&keeper, parent.clone(), None).await?;
    let comment = read
        .comments
        .iter()
        .find(|comment| comment.id == id)
        .ok_or(CommandError::NoRecord {
            issue: request.issue,
            id,
        })?;
    let decomposition = approved_decomposition(
        &keeper,
        parent.clone(),
        &comment.body,
        &request.record_url,
        request.artefact,
    )
    .await?;
    let filer = keeper.bot().clone();
    let input = FileTickets {
        parent,
        decomposition: &decomposition,
        record_id: id,
        record_url: &request.record_url,
        filer: &filer,
        repository: &request.repo,
        trusted_labels: &trusted,
        component_label_pattern: &pattern,
    };
    Ok(file_tickets(&keeper, &input, pause, unix_nanos).await?)
}

/// Now, in Unix nanoseconds; 0 before the epoch.
fn unix_nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_nanos()).unwrap_or(u64::MAX)
        })
}

/// The `ticket`, `fact` and `outcome` lines of `filed`, each ending in LF.
fn lines(request: &Request, filed: &Filed<KeeperError>) -> String {
    let mut out = String::new();
    for ticket in &filed.tickets.tickets {
        let state = filed
            .children
            .iter()
            .find(|child| child.key == ticket.key)
            .map_or("filed", |child| child.state.as_str());
        out.push_str(&format!(
            "ticket {} #{} {} {state}\n",
            ticket.key, ticket.number, ticket.url
        ));
    }
    for link in &filed.links {
        out.push_str(&format!(
            "fact {} {}\n",
            link.issue.0,
            fact(&request.repo, link)
        ));
    }
    out.push_str(&format!("outcome: {}\n", filed.outcome.as_str()));
    out
}

/// The `link_changed` fact of `link`, as compact JSON.
fn fact(repo: &str, link: &AddedLink) -> String {
    json!({
        "kind": "link_changed",
        "time": link.time,
        "attributes": {
            "mintswarm.provenance": "live",
            "mintswarm.provenance.source": "tool",
            "mintswarm.link.kind": link.kind.as_str(),
            "mintswarm.link.target": format!("github.com/{}#{}", repo.to_ascii_lowercase(), link.target.0),
            "mintswarm.link.op": "added",
        },
    })
    .to_string()
}

/// The project record the setup file at `path` holds.
fn project_record(path: &PathBuf) -> Result<ProjectRecord, CommandError> {
    let text = std::fs::read_to_string(path).map_err(|source| CommandError::ReadSetup {
        path: path.clone(),
        source,
    })?;
    load_project_setup(&text)
        .map_err(|source| CommandError::LoadSetup {
            path: path.clone(),
            source,
        })?
        .into_record()
        .map_err(|source| CommandError::Record {
            path: path.clone(),
            source,
        })
}

#[cfg(test)]
mod tests {
    use mintswarm_core::file_tickets::FileTicketsError;
    use mintswarm_core::keeper_client::KeeperError;
    use mintswarm_github::ClientError;

    use super::{CommandError, FAILED, PARTIAL, REFUSED, record_id};

    #[test]
    fn a_record_url_names_a_comment_on_the_parent() {
        let url = "https://github.com/Octo/Widgets/issues/7#issuecomment-42";
        assert_eq!(record_id(url, "octo/widgets", 7), Some(42));
        assert_eq!(record_id(url, "octo/widgets", 8), None);
        assert_eq!(record_id(url, "octo/gadgets", 7), None);
        for bad in [
            "https://github.com/octo/widgets/issues/7",
            "https://github.com/octo/widgets/issues/7#issuecomment-",
            "https://github.com/octo/widgets/issues/7#issuecomment-x1",
            "https://github.com/octo/widgets/pull/7#issuecomment-42",
            "http://github.com/octo/widgets/issues/7#issuecomment-42",
        ] {
            assert_eq!(record_id(bad, "octo/widgets", 7), None, "{bad}");
        }
    }

    #[test]
    fn every_class_has_its_exit_code() {
        let cases = [
            (CommandError::Repo("x".to_owned()), REFUSED),
            (
                CommandError::Filing(FileTicketsError::InputUnusable("x".to_owned())),
                REFUSED,
            ),
            (
                CommandError::Filing(FileTicketsError::ParentType {
                    issue: 7,
                    found: None,
                }),
                FAILED,
            ),
            (
                CommandError::Keeper(KeeperError::Client(ClientError::Client)),
                REFUSED,
            ),
            (
                CommandError::Partial(KeeperError::Unexpected {
                    endpoint: "GET /x".to_owned(),
                }),
                PARTIAL,
            ),
            (CommandError::Write, FAILED),
        ];
        for (error, code) in cases {
            assert_eq!(error.exit_code(), code, "{error:?}");
        }
    }
}
