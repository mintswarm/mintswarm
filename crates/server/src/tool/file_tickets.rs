//! `mintswarm-server tool file-tickets N --repo OWNER/NAME --setup FILE --base COMMIT --record-url
//! URL --config PATH [--artefact NUMBER]`: the plane's built-in `file_tickets`
//! ([`mintswarm_core::file_tickets`]) for the parent issue N, as the keeper, with tokens minted in
//! process, and the `link_changed` plane fact of every link it adds appended to the plane's facts
//! table.
//!
//! `--config` is the plane's settings file: its projects and the trackers its database holds
//! resolve `--repo`, and the same database stores the facts. `--project-setup`, the other record
//! option, is refused, as is a run with neither, before any request.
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
//! Once the round has returned, whatever its outcome, every link it added gets one
//! `link_changed` fact, provenance `live` from the `plane`, op `added`, at the time the round
//! stamped it: a sub-issue link on the parent, a blocked-by link on the blocked issue, the other
//! issue its target. The item's kind and components come from the issue as the round read or
//! filed it, and an issue that maps to no kind gets no fact. The facts are appended with one
//! [`PgFacts::append`], a transaction of its own that takes no lock but `facts_head`, written by
//! [`one_shot_origin`]; a link that was already there records nothing. A failed append never
//! undoes a link.
//!
//! It prints one ``ticket <key> #<n> <url> filed|found|existing`` line per ticket, and last
//! `outcome: done` or `outcome: partial`.
//!
//! Exit 0 for `done` with every fact stored. Exit 3 for `partial`, after its lines, with the
//! tracker failure on one stderr line: run it again. Exit 5
//! ([`PARTIAL_FACT_NOT_RECORDED`]) for `partial` when a fact was also not recorded, after its
//! lines, with the tracker failure and the lost facts on one stderr line: run it again, and report
//! the lost facts, which no later round records. Exit 4
//! ([`FACT_NOT_RECORDED`]) for `done` when a fact was not recorded, after its lines, with one
//! stderr line naming how many facts were lost and why: the filing stands. Exit 1 for a parent
//! that is neither a plan nor a design issue, and for a failure while reaching GitHub or
//! answered by it before any write. Exit 2 for a bad argument, a missing `--config` or a
//! `--project-setup`, unusable settings, setup or config, a refused artefact, record or
//! decomposition, two issues for one key, a found child whose type or labels differ, and a
//! keeper refusal before any request. Every failure writes one `mintswarm-server tool
//! file-tickets: ` line on stderr.

use std::collections::BTreeSet;
use std::error::Error;
use std::ffi::OsString;
use std::fmt;
use std::future::Future;
use std::io::Write;
use std::path::PathBuf;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mintswarm_config::{
    Pins, ProjectConfigError, load_plane_config, load_project_config, load_project_setup,
};
use mintswarm_core::facts::PgFacts;
use mintswarm_core::facts::plane::{one_shot_origin, plane_fact, plane_item_at};
use mintswarm_core::file_tickets::{
    AddedLink, FileTickets, FileTicketsError, Filed, LinkAdded, approved_decomposition,
    component_labels, file_tickets,
};
use mintswarm_core::keeper_client::{KeeperError, KeeperLocations};
use mintswarm_core::mint::MintSource;
use mintswarm_core::plane::{self, DatabaseConfigError};
use mintswarm_core::watch::label_components;
use mintswarm_domain::component_label::ComponentLabels;
use mintswarm_domain::facts::catalogue::{LinkKind, LinkOp, Linked};
use mintswarm_domain::facts::ids::ItemKey;
use mintswarm_domain::facts::{Fact, LogFact, kinds};
use mintswarm_domain::hosting::{DEFAULT_GIT_HOST, Host, RepoReadError};
use mintswarm_domain::ids::{IssueNumber, RevId};
use mintswarm_domain::project::{ProjectRecord, ProjectRecordError};
use mintswarm_domain::tracker::{IssueType, Issues};
use mintswarm_github::{KeyStoreEnv, KeyStoreError, is_commit_id};
use mintswarm_proto::otlp::{Export, Origin};

use crate::records::{HandleError, RecordArgs, RecordError};
use crate::token::{error_line, split_repo};

/// The exit code of a refusal before GitHub is reached, or of an unusable input.
pub const REFUSED: u8 = 2;
/// The exit code of a parent of another type, or a failure while reaching GitHub or answered by
/// it before any write.
pub const FAILED: u8 = 1;
/// The exit code of a round a tracker failure stopped part-way: run it again.
pub const PARTIAL: u8 = 3;
/// The exit code of a `done` round with a `link_changed` fact not recorded: the filing stands.
pub const FACT_NOT_RECORDED: u8 = 4;
/// The exit code of a round a tracker failure stopped part-way that also lost a `link_changed`
/// fact: run it again, and report the lost facts, which no later round records.
pub const PARTIAL_FACT_NOT_RECORDED: u8 = 5;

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
    /// Where the project records `repo` is resolved against come from: `--config` alone, whose
    /// database also stores the facts.
    pub records: RecordArgs,
    /// How long the facts' append waits at most for the `facts_head` lock.
    pub fact_lock_wait: Duration,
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
    #[error(
        "tool file-tickets takes --config, the plane's settings, whose database stores its facts, \
         and not --project-setup"
    )]
    NeedsConfig,
    #[error("cannot read the settings {}", path.display())]
    ReadSettings {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("the settings {}", path.display())]
    LoadSettings {
        path: PathBuf,
        #[source]
        source: mintswarm_config::Error,
    },
    #[error(transparent)]
    Database(#[from] DatabaseConfigError),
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
    #[error(
        "the round stopped part-way; run it again{}",
        facts.as_ref().map(|facts| format!(" ({facts})")).unwrap_or_default()
    )]
    Partial {
        #[source]
        error: KeeperError,
        facts: Option<Box<Unrecorded>>,
    },
    #[error("{0}")]
    FactNotRecorded(Unrecorded),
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
            | Self::NoRecord { .. }
            | Self::NeedsConfig
            | Self::ReadSettings { .. }
            | Self::LoadSettings { .. }
            | Self::Database(_) => REFUSED,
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
            Self::Partial { facts: None, .. } => PARTIAL,
            Self::Partial { facts: Some(_), .. } => PARTIAL_FACT_NOT_RECORDED,
            Self::FactNotRecorded(_) => FACT_NOT_RECORDED,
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

/// What the facts of a round's links are built from and stored in, read before any write.
#[derive(Clone, Debug)]
struct FactContext {
    /// The database the `--config` settings name.
    database: plane::Config,
    /// The parent's type and labels, as the tool read it.
    parent: (IssueNumber, Option<IssueType>, Vec<String>),
    /// How the issues' components are read from their labels.
    components: ComponentLabels,
    /// The project's component names.
    names: BTreeSet<String>,
}

/// The `link_changed` facts of a round that were not recorded: how many of how many, and why.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Unrecorded {
    lost: usize,
    total: usize,
    reasons: Vec<String>,
    /// Whether an append that got no answer may have stored them all the same.
    may_have_been_recorded: bool,
}

impl fmt::Display for Unrecorded {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self {
            lost,
            total,
            reasons,
            may_have_been_recorded,
        } = self;
        if *may_have_been_recorded {
            write!(
                f,
                "{lost} of {total} link_changed facts may have been recorded or not: "
            )?;
        } else {
            write!(
                f,
                "{lost} of {total} link_changed facts were not recorded: "
            )?;
        }
        f.write_str(&reasons.join("; "))
    }
}

/// Runs `request` on GitHub at `source` as the keeper, with `lookup` reading the environment,
/// `key_env` the key store's environment, and `pause` waiting between the listing's reads, then
/// appends the facts of the links it added to the facts table of `--config`'s database.
///
/// Writes the lines the module doc names to `stdout`, and gives 0 for `done` with every fact
/// stored; for `partial` it writes them too, then one line on `stderr`, and gives [`PARTIAL`], or
/// [`PARTIAL_FACT_NOT_RECORDED`] when a fact was also not recorded;
/// for `done` with a fact not recorded it writes them, then one line on `stderr`, and gives
/// [`FACT_NOT_RECORDED`]. Any other failure writes nothing to `stdout`, one line to `stderr`,
/// and gives [`REFUSED`] or [`FAILED`].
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
    let (filed, context) = match act(request, source, lookup, key_env, pause).await {
        Ok(acted) => acted,
        Err(error) => return fail(stderr, &error),
    };
    let origin = one_shot_origin(host_name());
    let unrecorded = record(request, &context, &filed, &origin).await;
    let lines = lines(&filed);
    if stdout
        .write_all(lines.as_bytes())
        .and_then(|()| stdout.flush())
        .is_err()
    {
        return fail(stderr, &CommandError::Write);
    }
    match (filed.error, unrecorded) {
        (None, None) => 0,
        (None, Some(facts)) => fail(stderr, &CommandError::FactNotRecorded(facts)),
        (Some(error), facts) => fail(
            stderr,
            &CommandError::Partial {
                error,
                facts: facts.map(Box::new),
            },
        ),
    }
}

/// The machine's `uname` node name, as serve names its writer's host.
fn host_name() -> String {
    rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .into_owned()
}

/// Builds the `link_changed` fact of every link `filed` added and appends them in one
/// [`PgFacts::append`] on `context`'s database, waiting at most the request's lock wait for
/// `facts_head`; what was not recorded, or `None` when every fact was stored or already there.
async fn record(
    request: &Request,
    context: &FactContext,
    filed: &Filed<KeeperError>,
    origin: &Origin,
) -> Option<Unrecorded> {
    let total = filed.links.len();
    let (exports, mut reasons) = link_facts(&request.repo, context, filed, origin);
    let mut lost = reasons.len();
    let mut may_have_been_recorded = false;
    if !exports.is_empty() {
        match plane::open_pool(&context.database) {
            Err(error) => {
                lost += exports.len();
                reasons.push(format!("cannot open a connection pool: {}", chain(&error)));
            }
            Ok(pool) => {
                let store = PgFacts::new(pool).with_lock_wait(request.fact_lock_wait);
                match store.append(&exports).await {
                    Ok(appended) if appended.refused.is_empty() => {}
                    Ok(appended) => {
                        lost += appended.refused.len();
                        for refusal in &appended.refused {
                            reasons.push(format!("the store refused one: {}", refusal.error));
                        }
                    }
                    Err(error) => {
                        lost += exports.len();
                        may_have_been_recorded = error.may_have_committed();
                        reasons.push(chain(&error));
                    }
                }
            }
        }
    }
    (lost > 0).then_some(Unrecorded {
        lost,
        total,
        reasons,
        may_have_been_recorded,
    })
}

/// `error` with its sources, `: `-separated.
fn chain(error: &(dyn Error + 'static)) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        let cause_text = cause.to_string();
        if !text.ends_with(&cause_text) {
            text.push_str(": ");
            text.push_str(&cause_text);
        }
        source = cause.source();
    }
    text
}

/// The export request of each link `filed` added in `repo`, in order, written by `origin`, and
/// the reason of each link whose fact was not built.
fn link_facts(
    repo: &str,
    context: &FactContext,
    filed: &Filed<KeeperError>,
    origin: &Origin,
) -> (Vec<Export>, Vec<String>) {
    let mut exports = Vec::new();
    let mut reasons = Vec::new();
    for link in &filed.links {
        match link_fact(repo, context, filed, origin, link) {
            Ok(export) => exports.push(export),
            Err(reason) => reasons.push(format!(
                "the {} link #{} -> #{}: {reason}",
                link.kind.as_str(),
                link.issue.0,
                link.target.0
            )),
        }
    }
    (exports, reasons)
}

/// The `link_changed` fact of `link`, on the issue it is recorded on, with the other issue as
/// its target; why it is not built otherwise.
fn link_fact(
    repo: &str,
    context: &FactContext,
    filed: &Filed<KeeperError>,
    origin: &Origin,
    link: &AddedLink,
) -> Result<Export, String> {
    let (parent, parent_type, parent_labels) = &context.parent;
    let (issue_type, labels) = if link.issue == *parent {
        (*parent_type, parent_labels.as_slice())
    } else {
        let child = filed
            .children
            .iter()
            .find(|child| child.child.issue == link.issue)
            .ok_or_else(|| format!("#{} is neither the parent nor a child", link.issue.0))?;
        (child.issue_type, child.labels.as_slice())
    };
    let kind = issue_type.ok_or_else(|| format!("#{} has no mapped kind", link.issue.0))?;
    let components = label_components(Some(&context.components), &context.names, labels);
    let item = plane_item_at(Host::Github, repo, link.issue.clone(), kind, components)
        .map_err(|error| chain(&error))?;
    let (owner, name) = repo
        .split_once('/')
        .ok_or_else(|| format!("{repo} is not OWNER/NAME"))?;
    let target = ItemKey::new(DEFAULT_GIT_HOST, owner, name, link.target.0)
        .map_err(|error| chain(&error))?;
    let linked = Linked {
        kind: match link.kind {
            LinkAdded::SubIssue => LinkKind::SubIssue,
            LinkAdded::BlockedBy => LinkKind::BlockedBy,
        },
    };
    plane_fact(origin, item, |item, provenance| {
        Fact::LinkChanged(LogFact {
            item,
            time: link.time,
            concerns: None,
            attributes: kinds::LinkChanged {
                provenance,
                linked,
                target,
                op: LinkOp::Added,
            },
        })
    })
    .map_err(|error| chain(&error))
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
) -> Result<(Filed<KeeperError>, FactContext), CommandError>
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
    let database = settings_database(&request.records, &lookup)?;
    let base = RevId(request.base.clone());
    let parent = IssueNumber(request.issue);
    let record = project_record(&request.setup)?;
    let keeper = request
        .records
        .keeper_client(owner, repo, source, &lookup, key_env)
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
    let labels = component_labels(view).map_err(CommandError::Labels)?;
    let names: BTreeSet<String> = view.components().keys().cloned().collect();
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
        component_labels: &labels,
    };
    let filed = file_tickets(&keeper, &input, pause, unix_nanos).await?;
    let context = FactContext {
        database,
        parent: (
            read.issue.number.clone(),
            read.issue.issue_type,
            read.issue.labels.clone(),
        ),
        components: labels,
        names,
    };
    Ok((filed, context))
}

/// The database of the plane's settings at `--config`, with `lookup` reading the environment;
/// [`CommandError::NeedsConfig`] for a run without `--config` or with `--project-setup`.
fn settings_database(
    records: &RecordArgs,
    lookup: impl Fn(&str) -> Option<OsString>,
) -> Result<plane::Config, CommandError> {
    let (Some(path), None) = (&records.config, &records.project_setup) else {
        return Err(CommandError::NeedsConfig);
    };
    let text = std::fs::read_to_string(path).map_err(|source| CommandError::ReadSettings {
        path: path.clone(),
        source,
    })?;
    let settings =
        load_plane_config(&text, lookup).map_err(|source| CommandError::LoadSettings {
            path: path.clone(),
            source,
        })?;
    Ok(plane::database_config(&settings.database)?)
}

/// Now, in Unix nanoseconds; 0 before the epoch.
fn unix_nanos() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_nanos()).unwrap_or(u64::MAX)
        })
}

/// The `ticket` and `outcome` lines of `filed`, each ending in LF.
fn lines(filed: &Filed<KeeperError>) -> String {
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
    out.push_str(&format!("outcome: {}\n", filed.outcome.as_str()));
    out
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
    use std::collections::BTreeSet;

    use mintswarm_core::facts::plane::plane_origin;
    use mintswarm_core::file_tickets::{
        AddedLink, ChildTicket, FileTicketsError, FileTicketsOutcome, Filed, LinkAdded, TicketState,
    };
    use mintswarm_core::keeper_client::KeeperError;
    use mintswarm_domain::component_label::ComponentLabels;
    use mintswarm_domain::facts::Fact;
    use mintswarm_domain::facts::catalogue::{LinkKind, LinkOp, ProvenanceSource};
    use mintswarm_domain::ids::IssueNumber;
    use mintswarm_domain::record_kinds::TicketRefsData;
    use mintswarm_domain::tracker::IssueType;
    use mintswarm_github::ClientError;
    use mintswarm_proto::job::planner::FiledChild;
    use mintswarm_proto::job::v1::WorkItemKind;
    use mintswarm_proto::otlp;

    use super::{
        CommandError, FACT_NOT_RECORDED, FAILED, FactContext, PARTIAL, PARTIAL_FACT_NOT_RECORDED,
        REFUSED, Unrecorded, link_facts, record_id,
    };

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

    fn unrecorded() -> Unrecorded {
        Unrecorded {
            lost: 1,
            total: 3,
            reasons: vec!["no connection".to_owned()],
            may_have_been_recorded: false,
        }
    }

    #[test]
    fn every_class_has_its_exit_code() {
        let cases = [
            (CommandError::Repo("x".to_owned()), REFUSED),
            (CommandError::NeedsConfig, REFUSED),
            (
                CommandError::ReadSettings {
                    path: "x".into(),
                    source: std::io::Error::other("x"),
                },
                REFUSED,
            ),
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
                CommandError::Partial {
                    error: KeeperError::Unexpected {
                        endpoint: "GET /x".to_owned(),
                    },
                    facts: None,
                },
                PARTIAL,
            ),
            (
                CommandError::Partial {
                    error: KeeperError::Unexpected {
                        endpoint: "GET /x".to_owned(),
                    },
                    facts: Some(Box::new(unrecorded())),
                },
                PARTIAL_FACT_NOT_RECORDED,
            ),
            (
                CommandError::FactNotRecorded(unrecorded()),
                FACT_NOT_RECORDED,
            ),
            (CommandError::Write, FAILED),
        ];
        for (error, code) in cases {
            assert_eq!(error.exit_code(), code, "{error:?}");
        }
    }

    #[test]
    fn the_unrecorded_line_names_the_count_and_whether_they_may_be_stored() {
        assert_eq!(
            unrecorded().to_string(),
            "1 of 3 link_changed facts were not recorded: no connection"
        );
        let unanswered = Unrecorded {
            may_have_been_recorded: true,
            ..unrecorded()
        };
        assert_eq!(
            unanswered.to_string(),
            "1 of 3 link_changed facts may have been recorded or not: no connection"
        );
    }

    fn child(key: &str, issue: u64, issue_type: Option<IssueType>, labels: &[&str]) -> ChildTicket {
        ChildTicket {
            key: key.to_owned(),
            state: TicketState::Filed,
            child: FiledChild {
                issue: IssueNumber(issue),
                kind: WorkItemKind::Implementation,
                blocked_by: Vec::new(),
            },
            issue_type,
            labels: labels.iter().map(|label| (*label).to_owned()).collect(),
        }
    }

    fn link(issue: u64, kind: LinkAdded, target: u64) -> AddedLink {
        AddedLink {
            issue: IssueNumber(issue),
            kind,
            target: IssueNumber(target),
            time: 1_767_000_000_000_000_000,
        }
    }

    fn context() -> FactContext {
        FactContext {
            database: mintswarm_core::plane::Config::new(),
            parent: (
                IssueNumber(7),
                Some(IssueType::Plan),
                vec!["component:core".to_owned()],
            ),
            components: ComponentLabels::from_block(Some(&serde_json::json!({
                "source": "labels",
                "label": "component:{name}",
            })))
            .expect("a labels block"),
            names: BTreeSet::from(["core".to_owned(), "docs".to_owned()]),
        }
    }

    fn filed(children: Vec<ChildTicket>, links: Vec<AddedLink>) -> Filed<KeeperError> {
        Filed {
            outcome: FileTicketsOutcome::Done,
            tickets: TicketRefsData {
                tickets: Vec::new(),
                partial: false,
            },
            children,
            links,
            error: None,
        }
    }

    #[test]
    fn each_link_kind_puts_its_fact_on_the_right_issue() {
        let filed = filed(
            vec![
                child(
                    "a",
                    101,
                    Some(IssueType::Implementation),
                    &["component:core"],
                ),
                child("b", 102, Some(IssueType::Plan), &["component:docs"]),
            ],
            vec![
                link(7, LinkAdded::SubIssue, 101),
                link(102, LinkAdded::BlockedBy, 101),
            ],
        );
        let origin = plane_origin("id", "host");
        let (exports, reasons) = link_facts("Octo/Widgets", &context(), &filed, &origin);
        assert!(reasons.is_empty(), "{reasons:?}");
        let facts: Vec<Fact> = exports
            .iter()
            .map(|export| otlp::decode(export).expect("a fact"))
            .collect();
        let read = |fact: &Fact| match fact {
            Fact::LinkChanged(log) => (
                log.item.key().to_string(),
                log.item.kind(),
                log.item.components().to_vec(),
                log.attributes.linked.kind,
                log.attributes.target.to_string(),
                log.attributes.op,
                log.attributes.provenance.source,
                log.time,
            ),
            other => panic!("not a link_changed: {other:?}"),
        };
        assert_eq!(
            facts.iter().map(read).collect::<Vec<_>>(),
            [
                (
                    "github.com/octo/widgets#7".to_owned(),
                    IssueType::Plan,
                    vec!["core".to_owned()],
                    LinkKind::SubIssue,
                    "github.com/octo/widgets#101".to_owned(),
                    LinkOp::Added,
                    ProvenanceSource::Plane,
                    1_767_000_000_000_000_000,
                ),
                (
                    "github.com/octo/widgets#102".to_owned(),
                    IssueType::Plan,
                    vec!["docs".to_owned()],
                    LinkKind::BlockedBy,
                    "github.com/octo/widgets#101".to_owned(),
                    LinkOp::Added,
                    ProvenanceSource::Plane,
                    1_767_000_000_000_000_000,
                ),
            ]
        );
    }

    #[test]
    fn an_issue_with_no_mapped_kind_gets_no_fact() {
        let filed = filed(
            vec![child("a", 101, None, &[])],
            vec![
                link(7, LinkAdded::SubIssue, 101),
                link(101, LinkAdded::BlockedBy, 100),
            ],
        );
        let origin = plane_origin("id", "host");
        let (exports, reasons) = link_facts("octo/widgets", &context(), &filed, &origin);
        assert_eq!(exports.len(), 1);
        assert_eq!(
            reasons,
            ["the blocked_by link #101 -> #100: #101 has no mapped kind"]
        );
    }
}
