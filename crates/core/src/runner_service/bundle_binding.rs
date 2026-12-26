//! The authenticated push check: a fenced push to a code repository or a location is bound to
//! the changes bundle the fenced attempt put, and is found to change `.github/workflows/` or not
//! from that bundle and, under a lease, from the branch's old head on the hosted repository.
//!
//! [`BundleBinding`] looks up the `bundle` record of the project that the fence's attempt put
//! under the push's `changes_bundle_sha256` ([`BundleRecords`]), reads its bytes from the
//! [`BlobStore`], and reads them as a [`ChangesBundle`], whose ref and commit must be the push's
//! branch and commit. A bundle with no prerequisites, pushed with no `expected_remote_head`, has
//! nothing to compare with and changes nothing, with no token minted. Otherwise the check mints
//! a keeper token for the target repository with [`GitHubRepoReads::permissions`] only, and
//! compares `.github/workflows/` at the bundle's commit with each of the bundle's prerequisites,
//! then with the push's `expected_remote_head`, reading the objects the bundle lacks from
//! GitHub. The first difference ends the check.
//!
//! Anything the check finds against the push, a mint the keeper cannot make and an object it
//! cannot read included, refuses the push with `NOT_BOUND`; a records or blob store that fails to
//! answer refuses it with `UNAVAILABLE`.

use std::collections::HashSet;
use std::convert::Infallible;
use std::future::Future;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use deadpool_postgres::{Pool, PoolError};
use mintswarm_domain::bundle::{ChangesBundle, ObjectId, PathPrefix};
use mintswarm_domain::ids::ProjectId;
use mintswarm_domain::tracker::Login;
use mintswarm_github::{GitHubReads, GitHubRepoReads, Kinds, RetryPolicy, TokenClient, Workflows};
use mintswarm_proto::runner::v1::{CredentialDenialReason, CredentialFence, PushBinding};

use super::credential::{PushCheck, Refusal, sealed};
use crate::blob::BlobStore;
use crate::limited::{AnswerLimit, LimitedClient, StatementError, Unanswered};
use crate::queue::LockBounds;

/// The path prefix whose change grants a push `workflows: write`.
pub const WORKFLOWS_PREFIX: &str = ".github/workflows/";

/// The records a push binding is checked against: whether a `bundle` record exists.
pub trait BundleRecords: Send + Sync {
    /// Why a lookup failed.
    type Error: std::error::Error + Send + Sync + 'static;

    /// Whether a `bundle` record of project `project`, whose bytes have the sha256 `sha256`,
    /// was put by the attempt `attempt`.
    fn put_by(
        &self,
        project: &ProjectId,
        sha256: &str,
        attempt: &str,
    ) -> impl Future<Output = Result<bool, Self::Error>> + Send;
}

/// The `records` table's lookup of a project's `bundle` record by sha256 and attempt. The lease
/// epoch is not compared.
const PUT_BY: &str = "SELECT EXISTS (SELECT 1 FROM mintswarm.records \
     WHERE project_id = $1::text AND kind = 'bundle' AND sha256 = $2::text \
       AND attempt = $3::text)";

/// Why a [`PgBundleRecords`] lookup failed.
#[derive(Debug, thiserror::Error)]
pub enum PgBundleRecordsError {
    /// No connection could be taken from the pool.
    #[error("no connection to the records' database")]
    Pool(#[source] PoolError),
    /// The database refused the statement, or the connection failed.
    #[error("the records' database failed")]
    Query(#[source] tokio_postgres::Error),
    /// The database did not answer in time, and the connection is closed.
    #[error(transparent)]
    Unanswered(Unanswered),
}

impl From<StatementError> for PgBundleRecordsError {
    fn from(error: StatementError) -> Self {
        match error {
            StatementError::Postgres(error) => Self::Query(error),
            StatementError::Unanswered(error) => Self::Unanswered(error),
        }
    }
}

/// The `bundle` records in the `records` table, which the embedded migration tree creates.
#[derive(Clone, Debug)]
pub struct PgBundleRecords {
    pool: Pool,
    bounds: LockBounds,
}

impl PgBundleRecords {
    /// The records over `pool`'s database, each lookup waiting the default statement limit.
    pub fn new(pool: Pool) -> Self {
        Self {
            pool,
            bounds: LockBounds::default(),
        }
    }

    async fn client(&self, limit: AnswerLimit) -> Result<LimitedClient, PgBundleRecordsError> {
        let object = self.pool.get().await.map_err(PgBundleRecordsError::Pool)?;
        Ok(LimitedClient::new(object, limit))
    }
}

impl BundleRecords for PgBundleRecords {
    type Error = PgBundleRecordsError;

    async fn put_by(
        &self,
        project: &ProjectId,
        sha256: &str,
        attempt: &str,
    ) -> Result<bool, Self::Error> {
        let client = self.client(self.bounds.statement_limit()).await?;
        let statement = client.prepare_cached(PUT_BY).await?;
        let row = client
            .query_one(&statement, &[&project.0, &sha256, &attempt])
            .await?;
        Ok(row.get(0))
    }
}

/// `bundle` records in memory, for tests, counting the lookups made.
#[derive(Debug, Default)]
pub struct MemoryBundleRecords {
    records: Mutex<HashSet<(String, String, String)>>,
    lookups: AtomicUsize,
}

impl MemoryBundleRecords {
    /// No records.
    pub fn new() -> Self {
        Self::default()
    }

    /// Records that the attempt `attempt` put a `bundle` record of project `project` under
    /// `sha256`.
    pub fn insert(&self, project: &ProjectId, sha256: &str, attempt: &str) {
        self.records()
            .insert((project.0.clone(), sha256.to_owned(), attempt.to_owned()));
    }

    /// How many lookups were made.
    pub fn lookups(&self) -> usize {
        self.lookups.load(Ordering::Relaxed)
    }

    fn records(&self) -> MutexGuard<'_, HashSet<(String, String, String)>> {
        // The set holds plain values, so a panic elsewhere leaves nothing half-written.
        self.records.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl BundleRecords for MemoryBundleRecords {
    type Error = Infallible;

    async fn put_by(
        &self,
        project: &ProjectId,
        sha256: &str,
        attempt: &str,
    ) -> Result<bool, Self::Error> {
        self.lookups.fetch_add(1, Ordering::Relaxed);
        Ok(self
            .records()
            .contains(&(project.0.clone(), sha256.to_owned(), attempt.to_owned())))
    }
}

/// The authenticated push check; see the module doc.
#[derive(Debug)]
pub struct BundleBinding<R, B> {
    keeper: Arc<TokenClient>,
    api_base: String,
    records: R,
    blobs: B,
    retry: Option<RetryPolicy>,
}

impl<R: BundleRecords, B: BlobStore> BundleBinding<R, B> {
    /// The check reading records from `records` and bytes from `blobs`, and the hosted
    /// repository through the REST API at `api_base` with tokens the keeper's client `keeper`
    /// mints.
    pub fn new(keeper: Arc<TokenClient>, api_base: &str, records: R, blobs: B) -> Self {
        Self {
            keeper,
            api_base: api_base.to_owned(),
            records,
            blobs,
            retry: None,
        }
    }

    /// The check retrying each read of the hosted repository under `policy`.
    #[must_use]
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.retry = Some(policy);
        self
    }

    /// Whether the push `push` under `fence`, to the code repository or location repository
    /// `owner/name` of project `project`, changes `.github/workflows/`, or why it is refused.
    async fn check(
        &self,
        project: &ProjectId,
        fence: &CredentialFence,
        push: &PushBinding,
        owner: &str,
        name: &str,
    ) -> Result<Workflows, Refusal> {
        let not_bound = |detail: String| (CredentialDenialReason::NotBound, detail);
        let unavailable = |detail: String| (CredentialDenialReason::Unavailable, detail);
        let sha256 = push.changes_bundle_sha256.as_str();
        let put = self
            .records
            .put_by(project, sha256, &fence.attempt_id)
            .await
            .map_err(|error| unavailable(format!("the plane cannot read its records: {error}")))?;
        if !put {
            return Err(not_bound(
                "the changes bundle is no bundle record of the project put by the fenced attempt"
                    .to_owned(),
            ));
        }
        let bytes = self
            .blobs
            .get(sha256)
            .await
            .map_err(|error| unavailable(format!("the plane cannot read its blobs: {error}")))?
            .ok_or_else(|| {
                not_bound("the plane holds no bytes of the changes bundle".to_owned())
            })?;
        let mut bundle = tokio::task::spawn_blocking(move || ChangesBundle::read(&bytes))
            .await
            .map_err(|_| unavailable("the plane could not read the changes bundle".to_owned()))?
            .map_err(|error| not_bound(format!("the changes bundle cannot be read: {error}")))?;
        if bundle.ref_name() != format!("refs/heads/{}", push.branch) {
            return Err(not_bound(
                "the changes bundle's ref is not the pushed branch".to_owned(),
            ));
        }
        if ObjectId::from_hex(&push.commit) != Some(bundle.commit()) {
            return Err(not_bound(
                "the changes bundle's commit is not the pushed commit".to_owned(),
            ));
        }
        let Some(prefix) = PathPrefix::parse(WORKFLOWS_PREFIX) else {
            return Err(unavailable(
                "the plane cannot name the workflows path".to_owned(),
            ));
        };
        if bundle.prerequisites().is_empty() && push.expected_remote_head.is_none() {
            // Nothing to compare with: no read, so no keeper token either.
            return Ok(Workflows::Unchanged);
        }
        let token = self
            .keeper
            .token(owner, name, &GitHubRepoReads::permissions())
            .await
            .map_err(|error| {
                not_bound(format!(
                    "the keeper cannot mint a token to read the repository: {error}"
                ))
            })?;
        let mut reads = GitHubReads::new(
            &self.api_base,
            owner,
            name,
            Kinds::issue_types([]),
            Vec::new(),
            Login(String::new()),
        )
        .map_err(|error| not_bound(format!("the repository cannot be read: {error}")))?;
        if let Some(retry) = self.retry {
            reads = reads.with_retry(retry);
        }
        let source = reads.repo_reads(&token);
        let compare_failed =
            |error| not_bound(format!("the push's workflows cannot be compared: {error}"));
        let prerequisites = bundle.prerequisites().to_vec();
        for prerequisite in &prerequisites {
            if bundle
                .prefix_differs(prerequisite, &prefix, &source)
                .await
                .map_err(compare_failed)?
            {
                return Ok(Workflows::Changed);
            }
        }
        if let Some(old_head) = &push.expected_remote_head {
            let old_head = ObjectId::from_hex(old_head).ok_or_else(|| {
                not_bound("the expected remote head is not a full commit id".to_owned())
            })?;
            if bundle
                .prefix_differs(&old_head, &prefix, &source)
                .await
                .map_err(compare_failed)?
            {
                return Ok(Workflows::Changed);
            }
        }
        Ok(Workflows::Unchanged)
    }
}

impl<R, B> sealed::Sealed for BundleBinding<R, B> {}

impl<R: BundleRecords, B: BlobStore> PushCheck for BundleBinding<R, B> {
    fn workflows(
        &self,
        project: &ProjectId,
        fence: &CredentialFence,
        push: &PushBinding,
        owner: &str,
        name: &str,
    ) -> impl Future<Output = Result<Workflows, Refusal>> + Send {
        self.check(project, fence, push, owner, name)
    }
}
