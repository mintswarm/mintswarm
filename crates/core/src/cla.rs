//! The plane's CLA records: the signatures found on a project's pull requests (`cla_signature`)
//! and the time the plane first saw each commit of a pull request (`cla_commit`), over one
//! connection to the plane's database.
//!
//! Both tables are insert-only, and the operations keep them so: an insert of a key that already
//! has a row changes nothing, and a signature's `evidence_url` is set only while it is null.
//! Signatures are on GitHub, the one host the keeper's subcommands serve. Times are stored as
//! `timestamptz` and read back as UTC `YYYY-MM-DDTHH:MM:SSZ` text, whole seconds, in the shapes
//! `tool cla check` reads.
//!
//! The connect, its startup exchange included, each read and each statement and commit of the two
//! writes wait for their answer no longer than the job queue's answer limit, 30 s. A missing
//! answer closes the connection, and every later call fails at once. Both writes run in a
//! [`LimitedTx`] with the queue's lock wait, 10 s, and both are safe to repeat.

use std::num::NonZeroU64;

use mintswarm_domain::cla::{ClaCommitSeen, ClaCommitsSeen, ClaNewSignatures};
use mintswarm_domain::data_kinds::{ClaSignatureRecord, ClaSignatureSource, ClaSignaturesData};
use mintswarm_domain::hosting::Host;
use mintswarm_domain::tracker::Login;
use tokio_postgres::{Config, Row};

use crate::limited::{
    AnswerLimit, Ending, LimitedClient, LimitedTx, SessionFailure, StatementError, Unanswered,
    answer_limit,
};
use crate::queue::LOCK_WAIT_DEFAULT;

#[cfg(all(test, feature = "pg-tests"))]
mod unanswered_test;

/// A time column as UTC `YYYY-MM-DDTHH:MM:SSZ` text.
macro_rules! utc {
    ($column:literal) => {
        concat!(
            "to_char(",
            $column,
            " AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')"
        )
    };
}

/// The columns of a signature row, read by [`signature_of`].
macro_rules! signature_columns {
    () => {
        concat!(
            "login, user_id, cla_version, source, url, body_sha256, ",
            utc!("edited_at"),
            ", ",
            utc!("recorded_at")
        )
    };
}

/// The order signature rows are listed in: the order recorded.
macro_rules! signature_order {
    () => {
        " ORDER BY recorded_at, user_id, cla_version"
    };
}

/// The project holding repository `$2` on host `$1`, compared in ASCII lower case, and the
/// repository as the project spells it.
const PROJECT_OF: &str = "SELECT project_id, repository FROM mintswarm.project_repositories \
     WHERE host = $1::text AND lower(repository) = lower($2::text)";

/// Inserts a signature recorded now, unless its key already has a row.
const INSERT_SIGNATURE: &str = "INSERT INTO mintswarm.cla_signature \
     (project_id, host, user_id, login, cla_version, source, repository, pr_number, comment_id, \
      url, body_sha256, editor_login, edited_at, recorded_at) \
     VALUES ($1::text, $2::text, $3::bigint, $4::text, $5::text, $6::text, $7::text, \
             $8::bigint, $9::bigint, $10::text, $11::text, $12::text, $13::text::timestamptz, \
             now()) \
     ON CONFLICT (project_id, host, user_id, cla_version) DO NOTHING";

/// Inserts a commit first seen now, unless it already has a row.
const INSERT_COMMIT: &str = "INSERT INTO mintswarm.cla_commit \
     (project_id, repository, pr_number, commit_sha, first_seen_at) \
     VALUES ($1::text, $2::text, $3::bigint, $4::text, now()) \
     ON CONFLICT (project_id, repository, pr_number, commit_sha) DO NOTHING";

/// The signatures of pull request `$4` of repository `$3` whose `evidence_url` is still null.
const UNMARKED: &str = concat!(
    "SELECT ",
    signature_columns!(),
    " FROM mintswarm.cla_signature \
     WHERE project_id = $1::text AND host = $2::text AND repository = $3::text \
       AND pr_number = $4::bigint AND evidence_url IS NULL",
    signature_order!()
);

/// Every signature of the project on the host.
const SIGNATURES: &str = concat!(
    "SELECT ",
    signature_columns!(),
    " FROM mintswarm.cla_signature WHERE project_id = $1::text AND host = $2::text",
    signature_order!()
);

/// The commits of pull request `$3` of repository `$2`, in the order first seen.
const COMMITS: &str = concat!(
    "SELECT commit_sha, ",
    utc!("first_seen_at"),
    " FROM mintswarm.cla_commit \
     WHERE project_id = $1::text AND repository = $2::text AND pr_number = $3::bigint \
     ORDER BY first_seen_at, commit_sha"
);

/// Sets `evidence_url` to `$5` on a signature whose `evidence_url` is still null.
const MARK_EVIDENCE: &str = "UPDATE mintswarm.cla_signature SET evidence_url = $5::text \
     WHERE project_id = $1::text AND host = $2::text AND user_id = $3::bigint \
       AND cla_version = $4::text AND evidence_url IS NULL";

/// Why a CLA record operation failed.
#[derive(Debug, thiserror::Error)]
pub enum ClaStoreError {
    /// No connection to the plane's database could be made.
    #[error("cannot connect to the plane's database")]
    Connect(#[source] tokio_postgres::Error),
    /// A statement failed.
    #[error("the plane's database failed")]
    Database(#[from] tokio_postgres::Error),
    /// An id or a number does not fit a `bigint`.
    #[error("{0} does not fit a bigint")]
    OutOfRange(u64),
    /// A stored row holds a value no record has.
    #[error("a stored CLA row holds {0}")]
    Stored(String),
    /// The database did not answer in time, and the connection is closed: every later call of
    /// the store fails at once. A write whose commit got no answer may have happened.
    #[error(transparent)]
    Unanswered(Unanswered),
}

impl ClaStoreError {
    /// Whether a write that failed this way may have happened all the same.
    pub fn may_have_committed(&self) -> bool {
        matches!(self, Self::Unanswered(error) if error.may_have_committed())
    }
}

impl From<StatementError> for ClaStoreError {
    fn from(error: StatementError) -> Self {
        match error {
            StatementError::Postgres(error) => Self::Database(error),
            StatementError::Unanswered(error) => Self::Unanswered(error),
        }
    }
}

impl SessionFailure for ClaStoreError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Connect(_) | Self::Unanswered(_) => false,
            Self::Database(error) => error.code().is_some(),
            Self::OutOfRange(_) | Self::Stored(_) => true,
        }
    }
}

/// A project's repository, as `project_repositories` spells it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ClaProject {
    /// The project's id.
    pub project_id: String,
    /// The repository, `owner/name`, as the project spells it.
    pub repository: String,
}

/// The CLA records over one connection to the plane's database.
pub struct ClaStore {
    client: LimitedClient,
}

impl ClaStore {
    /// Connects to the database `config` names, waiting at most 30 s for the connect, its
    /// startup exchange included.
    pub async fn connect(config: &Config) -> Result<Self, ClaStoreError> {
        Self::connect_within(config, AnswerLimit::new(answer_limit(LOCK_WAIT_DEFAULT))).await
    }

    /// Connects as [`ClaStore::connect`] does, waiting at most `limit` for the connect and for
    /// each answer.
    pub(crate) async fn connect_within(
        config: &Config,
        limit: AnswerLimit,
    ) -> Result<Self, ClaStoreError> {
        let client = LimitedClient::connect(config, limit.duration(), limit)
            .await
            .map_err(|error| match error {
                StatementError::Postgres(error) => ClaStoreError::Connect(error),
                StatementError::Unanswered(error) => ClaStoreError::Unanswered(error),
            })?;
        Ok(Self { client })
    }

    /// The project holding `repository` on GitHub, compared in ASCII lower case, or `None` when
    /// no project holds it.
    pub async fn project_of(&self, repository: &str) -> Result<Option<ClaProject>, ClaStoreError> {
        let row = self
            .client
            .query_opt(PROJECT_OF, &[&host(), &repository])
            .await?;
        Ok(row.map(|row| ClaProject {
            project_id: row.get(0),
            repository: row.get(1),
        }))
    }

    /// In one transaction, records each of `signatures` found on pull request `pr` of
    /// `project`'s repository and each of `commits` first seen in it, keeping any row already
    /// there, and gives the pull request's signatures whose `evidence_url` is still null.
    pub async fn record(
        &mut self,
        project: &ClaProject,
        pr: u64,
        signatures: &ClaNewSignatures,
        commits: &ClaCommitsSeen,
    ) -> Result<ClaSignaturesData, ClaStoreError> {
        let pr = bigint(pr)?;
        let tx = LimitedTx::begin_on(&mut self.client, LOCK_WAIT_DEFAULT).await?;
        let outcome = Self::write_record(&tx, project, pr, signatures, commits).await;
        tx.end(outcome).await
    }

    /// The statements of [`ClaStore::record`] in `tx`.
    async fn write_record(
        tx: &LimitedTx<&mut LimitedClient>,
        project: &ClaProject,
        pr: i64,
        signatures: &ClaNewSignatures,
        commits: &ClaCommitsSeen,
    ) -> Result<Ending<ClaSignaturesData>, ClaStoreError> {
        for signature in &signatures.signatures {
            let comment_id = signature.comment_id.map(id).transpose()?;
            tx.execute(
                INSERT_SIGNATURE,
                &[
                    &project.project_id,
                    &host(),
                    &id(signature.user_id)?,
                    &signature.login.0,
                    &signature.version,
                    &source_name(signature.source),
                    &project.repository,
                    &pr,
                    &comment_id,
                    &signature.url,
                    &signature.sha256,
                    &signature.editor_login.0,
                    &signature.edited_at,
                ],
            )
            .await?;
        }
        for commit in &commits.commits {
            tx.execute(
                INSERT_COMMIT,
                &[&project.project_id, &project.repository, &pr, &commit.sha],
            )
            .await?;
        }
        let rows = tx
            .query(
                UNMARKED,
                &[&project.project_id, &host(), &project.repository, &pr],
            )
            .await?;
        Ok(Ending::Commit(signatures_of(&rows)?))
    }

    /// Every signature of `project` on GitHub, in the order recorded.
    pub async fn signatures(
        &self,
        project: &ClaProject,
    ) -> Result<ClaSignaturesData, ClaStoreError> {
        let rows = self
            .client
            .query(SIGNATURES, &[&project.project_id, &host()])
            .await?;
        signatures_of(&rows)
    }

    /// The commits of pull request `pr` of `project`'s repository, in the order first seen.
    pub async fn commits(
        &self,
        project: &ClaProject,
        pr: u64,
    ) -> Result<ClaCommitsSeen, ClaStoreError> {
        let rows = self
            .client
            .query(
                COMMITS,
                &[&project.project_id, &project.repository, &bigint(pr)?],
            )
            .await?;
        let commits = rows
            .iter()
            .map(|row| ClaCommitSeen {
                sha: row.get(0),
                first_seen_at: row.get(1),
            })
            .collect();
        Ok(ClaCommitsSeen { commits })
    }

    /// In one transaction, sets `evidence_url` to `url` on each of `rows`' signatures of
    /// `project` on GitHub, by user id and version, where it is still null.
    pub async fn mark_evidence(
        &mut self,
        project: &ClaProject,
        rows: &ClaSignaturesData,
        url: &str,
    ) -> Result<(), ClaStoreError> {
        let tx = LimitedTx::begin_on(&mut self.client, LOCK_WAIT_DEFAULT).await?;
        let outcome = Self::write_evidence(&tx, project, rows, url).await;
        tx.end(outcome).await
    }

    /// The statements of [`ClaStore::mark_evidence`] in `tx`.
    async fn write_evidence(
        tx: &LimitedTx<&mut LimitedClient>,
        project: &ClaProject,
        rows: &ClaSignaturesData,
        url: &str,
    ) -> Result<Ending<()>, ClaStoreError> {
        for row in &rows.signatures {
            tx.execute(
                MARK_EVIDENCE,
                &[
                    &project.project_id,
                    &host(),
                    &id(row.user_id)?,
                    &row.version,
                    &url,
                ],
            )
            .await?;
        }
        Ok(Ending::Commit(()))
    }
}

/// The host every CLA record is on.
fn host() -> &'static str {
    Host::Github.name()
}

/// The signatures of `rows`, read from the columns of `signature_columns!`.
fn signatures_of(rows: &[Row]) -> Result<ClaSignaturesData, ClaStoreError> {
    let signatures = rows.iter().map(signature_of).collect::<Result<_, _>>()?;
    Ok(ClaSignaturesData { signatures })
}

/// A signature row, read from the columns of `signature_columns!`.
fn signature_of(row: &Row) -> Result<ClaSignatureRecord, ClaStoreError> {
    let user_id: i64 = row.get(1);
    let source: String = row.get(3);
    Ok(ClaSignatureRecord {
        login: Login(row.get(0)),
        user_id: u64::try_from(user_id)
            .ok()
            .and_then(NonZeroU64::new)
            .ok_or_else(|| ClaStoreError::Stored(format!("the user id {user_id}")))?,
        version: row.get(2),
        source: source_of(&source)
            .ok_or_else(|| ClaStoreError::Stored(format!("the source '{source}'")))?,
        url: row.get(4),
        sha256: row.get(5),
        edited_at: row.get(6),
        recorded_at: row.get(7),
    })
}

/// The stored name of `source`.
fn source_name(source: ClaSignatureSource) -> &'static str {
    match source {
        ClaSignatureSource::PrBody => "pr_body",
        ClaSignatureSource::Comment => "comment",
    }
}

/// The source stored as `name`, or `None` for a name no source has.
fn source_of(name: &str) -> Option<ClaSignatureSource> {
    match name {
        "pr_body" => Some(ClaSignatureSource::PrBody),
        "comment" => Some(ClaSignatureSource::Comment),
        _ => None,
    }
}

/// An id as a `bigint`.
fn id(id: NonZeroU64) -> Result<i64, ClaStoreError> {
    bigint(id.get())
}

/// A number as a `bigint`.
fn bigint(value: u64) -> Result<i64, ClaStoreError> {
    i64::try_from(value).map_err(|_| ClaStoreError::OutOfRange(value))
}

#[cfg(test)]
mod tests {
    use mintswarm_domain::data_kinds::ClaSignatureSource;

    use super::{bigint, source_name, source_of};

    #[test]
    fn every_source_reads_back_from_its_name() {
        for source in [ClaSignatureSource::PrBody, ClaSignatureSource::Comment] {
            assert_eq!(source_of(source_name(source)), Some(source));
        }
        assert_eq!(source_of("elsewhere"), None);
    }

    #[test]
    fn a_number_past_bigint_is_refused() {
        assert_eq!(bigint(7).ok(), Some(7));
        assert!(bigint(u64::MAX).is_err());
    }
}
