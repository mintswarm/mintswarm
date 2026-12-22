//! The runner registry (design §7.1 and §8 of #892, #234): registration tokens, registered
//! runners, the remote rule and each runner's capability history, in the `registration_tokens`,
//! `runners` and `runner_capabilities` tables the embedded migration tree creates.
//!
//! - **Tokens.** A registration token is stored only as the sha256 hex of its plaintext, with
//!   its project, the tags it gives a runner, an expiry, a use limit and an optional revocation.
//!   [`PgRegistry::use_token_in`] uses one with a single conditional `UPDATE`, so two uses of
//!   a token with one use left never both succeed, and a missing, expired, revoked or used-up
//!   token is one error class, [`RegistryError::InvalidToken`].
//! - **Registration.** [`PgRegistry::register`] uses the token, checks every remote the runner
//!   lists against the project's repositories and inserts the runner's row, in one READ
//!   COMMITTED transaction: a refused registration uses up nothing and stores nothing.
//! - **Remotes.** A remote matches when [`RemoteRepository`] reads it on the registry's git host
//!   ([`PgRegistry::with_git_host`], `github.com` by default) and it names one of the project's
//!   repositories, the repository compared in ASCII lower case. The rule holds at
//!   registration and at every `Hello` ([`PgRegistry::check_remotes`]).
//! - **Capabilities.** [`PgRegistry::record_capabilities`] adds a `runner_capabilities` row and
//!   a `capabilities_changed` runner event in the job log only when the capabilities' sha256
//!   differs from the latest row's.
//! - **Revocation.** [`PgRegistry::revoke_runner`] sets `revoked_at`, clears the instance
//!   holding the runner's stream and logs a `runner_revoked` event. A revoked runner is refused
//!   at every call of the runner link, its presence is never written again, and it is never
//!   cleaned up, so the revocation sticks and its id is never registered again.
//! - **Cleanup.** [`PgRegistry::prune_offline`] deletes the runners not seen within the
//!   retention that no job is assigned to and that are not revoked, with their capability
//!   history, and logs one `runner_removed` event for each.
//!
//! Every write that also appends to the job log takes its row locks first and appends last, as
//! `PgJobLog::append_in` requires. Every time is the plane's clock, `statement_timestamp()`.
//!
//! - **Limits.** Every transaction waits for a row lock as long as the job queue's lock wait,
//!   and for each answer that lock wait and the queue's answer margin; [`PgRegistry::prune_offline`]
//!   waits the longer limit. A long wait for a runner's row is the server's lock error,
//!   [`RegistryError::Query`] with SQLSTATE `55P03`. A single call waits the same answer limit,
//!   with no lock wait of its own, so a write's long wait for a row reads as a missing answer.
//! - **Missing answers.** A missing answer is [`RegistryError::Unanswered`] and closes the
//!   connection. A commit, or a single write, that got no answer may have happened
//!   ([`RegistryError::may_have_committed`]).
//! - **Refusals.** A refusal inside a transaction rolls it back and returns the connection to the
//!   pool, as does a write that changes nothing.

use std::fmt;
use std::time::Duration;

use deadpool_postgres::{Pool, PoolError};
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::hosting::{GitHost, Host, RemoteRepository};
use mintswarm_domain::ids::{ProjectId, RunnerId};
use mintswarm_proto::job::queue::Holder;
use serde_json::{Value, json};

use crate::job_log::{NewEvent, PgJobLog, PgJobLogError, Source};
use crate::limited::{AnswerLimit, Ending, LimitedClient, LimitedTx, SessionFailure};
use crate::queue::{DELAY_MAX, LockBounds, StatementError, Unanswered, holder_text};

/// The length of a runner's Ed25519 public key, in bytes.
pub const PUBLIC_KEY_LEN: usize = 32;

/// The job-log kind of a runner's registration.
pub const RUNNER_REGISTERED: &str = "runner_registered";

/// The job-log kind of a change of a runner's capabilities.
pub const CAPABILITIES_CHANGED: &str = "capabilities_changed";

/// The job-log kind of a runner's removal by the cleanup.
pub const RUNNER_REMOVED: &str = "runner_removed";

/// The job-log kind of a runner's revocation.
pub const RUNNER_REVOKED: &str = "runner_revoked";

/// Stores token `$2` for project `$1` with tags `$3`, expiring `$4` seconds after the plane's
/// clock, usable `$5` times; gives its id.
const CREATE_TOKEN: &str = "INSERT INTO mintswarm.registration_tokens \
     (project_id, token_sha256, tags, expires_at, max_uses) \
     VALUES ($1::text, $2::text, $3::text[], \
             statement_timestamp() + make_interval(secs => $4::double precision), $5::integer) \
     RETURNING token_id";

/// Revokes token `$1` unless it is revoked already; gives a row when it revoked it.
const REVOKE_TOKEN: &str = "UPDATE mintswarm.registration_tokens \
     SET revoked_at = statement_timestamp() \
     WHERE token_id = $1::bigint AND revoked_at IS NULL \
     RETURNING token_id";

/// Uses the token whose sha256 is `$1` once, when it is not revoked, not expired and below its
/// use limit; gives its id, project and tags.
const USE_TOKEN: &str = "UPDATE mintswarm.registration_tokens SET uses = uses + 1 \
     WHERE token_sha256 = $1::text AND revoked_at IS NULL \
       AND expires_at > statement_timestamp() AND uses < max_uses \
     RETURNING token_id, project_id, tags";

/// Whether runner `$1` is stored.
const RUNNER_EXISTS: &str =
    "SELECT EXISTS (SELECT 1 FROM mintswarm.runners WHERE runner_id = $1::text)";

/// The project of runner `$1`.
const RUNNER_PROJECT: &str = "SELECT project_id FROM mintswarm.runners WHERE runner_id = $1::text";

/// The project of runner `$1` and whether it is revoked.
const RUNNER_REGISTRATION: &str = "SELECT project_id, revoked_at IS NOT NULL \
     FROM mintswarm.runners WHERE runner_id = $1::text";

/// Revokes the locked runner `$1` unless it is revoked already, and clears the instance holding
/// its stream; gives a row when it revoked it.
const REVOKE_RUNNER: &str = "UPDATE mintswarm.runners \
     SET revoked_at = statement_timestamp(), connected_instance = NULL \
     WHERE runner_id = $1::text AND revoked_at IS NULL \
     RETURNING runner_id";

/// The repositories of project `$1`: each one's host name and `owner/name`.
const PROJECT_REPOSITORIES: &str = "SELECT host, repository FROM mintswarm.project_repositories \
     WHERE project_id = $1::text";

/// Inserts registered runner `$1` of project `$2`, with public key `$3`, host `$4`, protocol
/// minor `$5` and tags `$6`: `online`, with no workers and no instance holding its stream.
const INSERT_RUNNER: &str = "INSERT INTO mintswarm.runners \
     (runner_id, connected_instance, last_seen, state, project_id, public_key, registered_at, \
      host, protocol_minor, tags) \
     VALUES ($1::text, NULL, statement_timestamp(), 'online', $2::text, $3::bytea, \
             statement_timestamp(), $4::text, $5::integer, $6::text[]) \
     ON CONFLICT (runner_id) DO NOTHING \
     RETURNING runner_id";

/// Locks the row of runner `$1` and gives its project and whether it is revoked.
const LOCK_RUNNER: &str = "SELECT project_id, revoked_at IS NOT NULL FROM mintswarm.runners \
     WHERE runner_id = $1::text FOR UPDATE";

/// Adds a capabilities row for runner `$1` with capabilities `$2`, as JSON text, when their
/// sha256 differs from the runner's latest row's; gives the sha256 when it added one.
const RECORD_CAPABILITIES: &str = "WITH observed AS (\
         SELECT $2::text::jsonb AS capabilities, \
                encode(sha256(convert_to($2::text::jsonb::text, 'UTF8')), 'hex') AS sha), \
     latest AS (\
         SELECT hello_sha256 FROM mintswarm.runner_capabilities \
         WHERE runner_id = $1::text ORDER BY id DESC LIMIT 1) \
     INSERT INTO mintswarm.runner_capabilities (runner_id, hello_sha256, capabilities) \
     SELECT $1::text, o.sha, o.capabilities FROM observed o \
     WHERE o.sha IS DISTINCT FROM (SELECT hello_sha256 FROM latest) \
     RETURNING hello_sha256";

/// Deletes every runner last seen more than `$1` seconds before the plane's clock that no job
/// is assigned to and that is not revoked; gives each one's id and project.
const PRUNE_OFFLINE: &str = "DELETE FROM mintswarm.runners r \
     WHERE r.last_seen < statement_timestamp() + make_interval(secs => -$1::double precision) \
       AND r.revoked_at IS NULL \
       AND NOT EXISTS (SELECT 1 FROM mintswarm.jobs j WHERE j.assigned_runner = r.runner_id) \
     RETURNING r.runner_id, r.project_id";

/// Why a [`PgRegistry`] call failed.
#[derive(Debug, thiserror::Error)]
pub enum RegistryError {
    /// No connection could be taken from the pool.
    #[error("no connection to the registry database")]
    Pool(#[source] PoolError),
    /// The database refused a statement, or the connection failed; a lock wait that ran out
    /// too (SQLSTATE `55P03`).
    #[error("the registry database failed")]
    Query(#[source] tokio_postgres::Error),
    /// The database did not answer in time, and the connection is closed. A commit, or a single
    /// write, may have happened all the same ([`RegistryError::may_have_committed`]).
    #[error("the registry database did not answer")]
    Unanswered(#[source] Unanswered),
    /// Appending to the job log failed.
    #[error("the job log failed")]
    Log(#[source] PgJobLogError),
    /// The registration token is unknown, expired, revoked or used up.
    #[error("the registration token is not valid")]
    InvalidToken,
    /// A remote the runner lists is not among its project's repositories.
    #[error("remote `{remote}` is not among the project's repositories")]
    RepositoryMismatch {
        /// The remote, as the runner gave it.
        remote: String,
    },
    /// The runner is not registered.
    #[error("runner {} is not registered", .0.0)]
    UnknownRunner(RunnerId),
    /// The runner is revoked.
    #[error("runner {} is revoked", .0.0)]
    Revoked(RunnerId),
    /// The runner id is taken by a registered runner.
    #[error("runner {} is registered already", .0.0)]
    RunnerExists(RunnerId),
    /// The runner id would read back as a plane instance's or a console session's holder.
    #[error("runner id {} is not valid", .0.0)]
    InvalidRunnerId(RunnerId),
    /// The public key is not 32 bytes.
    #[error("a runner's public key must be {PUBLIC_KEY_LEN} bytes, not {0}")]
    InvalidKey(usize),
    /// A value the registry cannot store, such as a use limit of 0 or one above `i32::MAX`.
    /// Refused before any statement runs.
    #[error("{0} cannot be stored in the registry")]
    OutOfRange(&'static str),
}

impl RegistryError {
    /// Whether what the call sent may have been committed all the same: a commit, or a single
    /// write, that got no answer.
    pub fn may_have_committed(&self) -> bool {
        match self {
            Self::Unanswered(error) => error.may_have_committed(),
            Self::Log(error) => error.may_have_committed(),
            _ => false,
        }
    }
}

impl From<StatementError> for RegistryError {
    fn from(error: StatementError) -> Self {
        match error {
            StatementError::Postgres(error) => Self::Query(error),
            StatementError::Unanswered(error) => Self::Unanswered(error),
        }
    }
}

impl SessionFailure for RegistryError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Query(error) => error.code().is_some(),
            Self::Log(error) => error.keeps_session(),
            Self::Pool(_) | Self::Unanswered(_) => false,
            _ => true,
        }
    }
}

/// A registration token's id.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TokenId(pub i64);

/// What a used registration token grants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TokenGrant {
    /// The token.
    pub token: TokenId,
    /// The project it registers runners to.
    pub project: ProjectId,
    /// The tags it gives a runner.
    pub tags: Vec<String>,
}

/// A runner's registration request, as the registry stores it. Its `Debug` never prints the
/// token.
#[derive(Clone, PartialEq, Eq)]
pub struct Registration {
    /// The id the runner is given; the caller chooses it.
    pub runner: RunnerId,
    /// The registration token's plaintext.
    pub token: String,
    /// The runner's Ed25519 public key, the raw 32 bytes.
    pub public_key: Vec<u8>,
    /// The runner's host name.
    pub host: String,
    /// The protocol minor version the runner speaks.
    pub protocol_minor: u32,
    /// The remotes of the stores the runner holds, possibly none.
    pub remotes: Vec<String>,
}

impl fmt::Debug for Registration {
    /// Every field as written, the token as `[redacted]`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Registration")
            .field("runner", &self.runner)
            .field("token", &"[redacted]")
            .field("public_key", &self.public_key)
            .field("host", &self.host)
            .field("protocol_minor", &self.protocol_minor)
            .field("remotes", &self.remotes)
            .finish()
    }
}

/// A stored registration.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Registered {
    /// The runner.
    pub runner: RunnerId,
    /// Its project.
    pub project: ProjectId,
    /// The tags the token gave it.
    pub tags: Vec<String>,
}

/// A registered runner's project and whether it is revoked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunnerRegistration {
    /// The project it registered to.
    pub project: ProjectId,
    /// Whether it is revoked.
    pub revoked: bool,
}

/// `duration` in seconds, as a statement binds a window, capped at [`DELAY_MAX`].
fn seconds(duration: Duration) -> f64 {
    duration.min(DELAY_MAX).as_secs_f64()
}

/// Fails with [`RegistryError::RepositoryMismatch`] for the first of `remotes` that is not one
/// of `repositories`, each a host name and an `owner/name`, on the git host `git`.
fn check_against(
    git: &GitHost,
    repositories: &[(String, String)],
    remotes: &[String],
) -> Result<(), RegistryError> {
    for remote in remotes {
        let matched = RemoteRepository::parse(remote, git).is_some_and(|parsed| {
            repositories.iter().any(|(host, repository)| {
                host_named(host).is_some_and(|host| parsed.matches(host, repository))
            })
        });
        if !matched {
            return Err(RegistryError::RepositoryMismatch {
                remote: remote.clone(),
            });
        }
    }
    Ok(())
}

/// The host whose name is `name`, as `project_repositories.host` holds it.
fn host_named(name: &str) -> Option<Host> {
    [Host::Github].into_iter().find(|host| host.name() == name)
}

/// A plane event of `kind` about `runner` of `project`, with `body` as its JSON body.
fn runner_event(
    runner: &RunnerId,
    project: Option<ProjectId>,
    kind: &str,
    body: &Value,
) -> NewEvent {
    NewEvent {
        job_id: None,
        project_id: project,
        issue: None,
        attempt: None,
        lease_epoch: None,
        source: Source::Plane {
            runner: Some(runner.clone()),
        },
        at: None,
        kind: kind.to_owned(),
        body: body.to_string().into_bytes(),
        runner_job: None,
    }
}

/// The runner registry over one database.
#[derive(Clone, Debug)]
pub struct PgRegistry {
    pool: Pool,
    git: GitHost,
    /// The lock wait and the answer limits of every call.
    bounds: LockBounds,
}

impl PgRegistry {
    /// The registry over `pool`'s database, reading remotes on `github.com`, with the job
    /// queue's default lock wait and answer limits: those of a [`PgJobQueue`](crate::queue::PgJobQueue)
    /// whose bounds were never set.
    pub fn new(pool: Pool) -> Self {
        Self {
            pool,
            git: GitHost::default(),
            bounds: LockBounds::default(),
        }
    }

    /// This registry, reading runners' remotes on the git host `git` in place of `github.com`.
    pub fn with_git_host(mut self, git: GitHost) -> Self {
        self.git = git;
        self
    }

    /// This registry under `bounds`: the job queue's, for the runner link on its database.
    pub(crate) fn with_bounds(self, bounds: LockBounds) -> Self {
        Self { bounds, ..self }
    }

    /// A pooled connection that waits for each answer no longer than `limit`.
    async fn client(&self, limit: AnswerLimit) -> Result<LimitedClient, RegistryError> {
        let object = self.pool.get().await.map_err(RegistryError::Pool)?;
        Ok(LimitedClient::new(object, limit))
    }

    /// Begins a READ COMMITTED transaction under the registry's lock wait, with the longer limit
    /// when `long` is true.
    async fn begin(&self, long: bool) -> Result<LimitedTx, RegistryError> {
        let object = self.pool.get().await.map_err(RegistryError::Pool)?;
        Ok(LimitedTx::begin(object, &self.bounds.tx_limits(long)).await?)
    }

    /// Stores a registration token for `project` whose plaintext is `plaintext`, as its sha256
    /// only, expiring `ttl` after the plane's clock, usable `max_uses` times, giving each runner
    /// it registers `tags`. With no answer the token may be stored.
    pub async fn create_token(
        &self,
        project: &ProjectId,
        plaintext: &str,
        ttl: Duration,
        max_uses: u32,
        tags: &[String],
    ) -> Result<TokenId, RegistryError> {
        let max_uses = i32::try_from(max_uses)
            .ok()
            .filter(|uses| *uses > 0)
            .ok_or(RegistryError::OutOfRange("a use limit"))?;
        let sha = sha256_hex(plaintext.as_bytes());
        let client = self.client(self.bounds.statement_limit()).await?;
        let row = client
            .autocommit(client.query_one(
                CREATE_TOKEN,
                &[&project.0, &sha, &tags, &seconds(ttl), &max_uses],
            ))
            .await?;
        Ok(TokenId(row.get(0)))
    }

    /// Revokes token `token`; true when it was not revoked before. With no answer the token may
    /// be revoked.
    pub async fn revoke_token(&self, token: TokenId) -> Result<bool, RegistryError> {
        let client = self.client(self.bounds.statement_limit()).await?;
        let row = client
            .autocommit(client.query_opt(REVOKE_TOKEN, &[&token.0]))
            .await?;
        Ok(row.is_some())
    }

    /// Uses the token whose plaintext is `plaintext` once, in the caller's transaction `tx`,
    /// with one statement. A missing, expired, revoked or used-up token is
    /// [`RegistryError::InvalidToken`]. A rollback of `tx` gives the use back.
    pub(crate) async fn use_token_in(
        tx: &LimitedTx,
        plaintext: &str,
    ) -> Result<TokenGrant, RegistryError> {
        let sha = sha256_hex(plaintext.as_bytes());
        let row = tx
            .query_opt(USE_TOKEN, &[&sha])
            .await?
            .ok_or(RegistryError::InvalidToken)?;
        Ok(TokenGrant {
            token: TokenId(row.get(0)),
            project: ProjectId(row.get(1)),
            tags: row.get(2),
        })
    }

    /// Registers `registration`'s runner, in one READ COMMITTED transaction: refuses an id a
    /// plane instance's holder would read as, an id already stored and a key that is not 32
    /// bytes; uses the token; checks every remote against the project's repositories; inserts
    /// the runner's row, `online` with no workers and no instance; and appends a
    /// `runner_registered` event about it to the job log. Any refusal rolls everything back.
    ///
    /// A commit that got no answer may have happened ([`RegistryError::may_have_committed`]),
    /// so the same registration tried again blindly may be refused with
    /// [`RegistryError::RunnerExists`]: the runner is registered already, by the first try.
    pub async fn register(&self, registration: Registration) -> Result<Registered, RegistryError> {
        let Registration {
            runner,
            token,
            public_key,
            host,
            protocol_minor,
            remotes,
        } = registration;
        if holder_text(&Holder::Runner(runner.clone())).is_err() {
            return Err(RegistryError::InvalidRunnerId(runner));
        }
        if public_key.len() != PUBLIC_KEY_LEN {
            return Err(RegistryError::InvalidKey(public_key.len()));
        }
        let protocol_minor = i32::try_from(protocol_minor)
            .map_err(|_| RegistryError::OutOfRange("a protocol minor version"))?;
        let tx = self.begin(false).await?;
        let registered = async {
            let exists: bool = tx.query_one(RUNNER_EXISTS, &[&runner.0]).await?.get(0);
            if exists {
                return Err(RegistryError::RunnerExists(runner.clone()));
            }
            let grant = Self::use_token_in(&tx, &token).await?;
            let repositories = repositories_in(&tx, &grant.project).await?;
            check_against(&self.git, &repositories, &remotes)?;
            let inserted = tx
                .query_opt(
                    INSERT_RUNNER,
                    &[
                        &runner.0,
                        &grant.project.0,
                        &public_key,
                        &host,
                        &protocol_minor,
                        &grant.tags,
                    ],
                )
                .await?;
            if inserted.is_none() {
                return Err(RegistryError::RunnerExists(runner.clone()));
            }
            let body = json!({
                "token": grant.token.0,
                "host": host,
                "protocol_minor": protocol_minor,
                "tags": grant.tags,
            });
            PgJobLog::append_in(
                &tx,
                runner_event(
                    &runner,
                    Some(grant.project.clone()),
                    RUNNER_REGISTERED,
                    &body,
                ),
            )
            .await
            .map_err(RegistryError::Log)?;
            Ok(Ending::Commit(Registered {
                runner: runner.clone(),
                project: grant.project,
                tags: grant.tags,
            }))
        }
        .await;
        tx.end(registered).await
    }

    /// Checks every one of `remotes` against the repositories of `runner`'s project, as a
    /// `Hello` lists them, and gives the project. [`RegistryError::UnknownRunner`] for a runner
    /// that is not registered, [`RegistryError::RepositoryMismatch`] for the first remote that
    /// does not match.
    pub async fn check_remotes(
        &self,
        runner: &RunnerId,
        remotes: &[String],
    ) -> Result<ProjectId, RegistryError> {
        let client = self.client(self.bounds.statement_limit()).await?;
        let project: Option<String> = client
            .query_opt(RUNNER_PROJECT, &[&runner.0])
            .await?
            .map(|row| row.get(0));
        let Some(project) = project.map(ProjectId) else {
            return Err(RegistryError::UnknownRunner(runner.clone()));
        };
        let repositories: Vec<(String, String)> = client
            .query(PROJECT_REPOSITORIES, &[&project.0])
            .await?
            .iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect();
        check_against(&self.git, &repositories, remotes)?;
        Ok(project)
    }

    /// The project of `runner` and whether it is revoked, or `None` when it is not registered.
    pub async fn runner_registration(
        &self,
        runner: &RunnerId,
    ) -> Result<Option<RunnerRegistration>, RegistryError> {
        let client = self.client(self.bounds.statement_limit()).await?;
        let row = client.query_opt(RUNNER_REGISTRATION, &[&runner.0]).await?;
        Ok(row.map(|row| RunnerRegistration {
            project: ProjectId(row.get(0)),
            revoked: row.get(1),
        }))
    }

    /// Revokes `runner` for good, in one READ COMMITTED transaction under the runner row's
    /// lock: sets `revoked_at` by the plane's clock, clears the instance holding its stream and
    /// appends a `runner_revoked` event about it to the job log, last. True when it revoked the
    /// runner; false, having written nothing, when it was revoked already.
    /// [`RegistryError::UnknownRunner`] for a runner that is not registered.
    pub async fn revoke_runner(&self, runner: &RunnerId) -> Result<bool, RegistryError> {
        let tx = self.begin(false).await?;
        let revoked = async {
            let project: Option<String> = tx
                .query_opt(LOCK_RUNNER, &[&runner.0])
                .await?
                .ok_or_else(|| RegistryError::UnknownRunner(runner.clone()))?
                .get(0);
            if tx.query_opt(REVOKE_RUNNER, &[&runner.0]).await?.is_none() {
                return Ok(Ending::Rollback(false));
            }
            PgJobLog::append_in(
                &tx,
                runner_event(runner, project.map(ProjectId), RUNNER_REVOKED, &json!({})),
            )
            .await
            .map_err(RegistryError::Log)?;
            Ok(Ending::Commit(true))
        }
        .await;
        tx.end(revoked).await
    }

    /// Records `capabilities` as `runner`'s latest, in one transaction under the runner row's
    /// lock: when their sha256 differs from the latest stored row's, adds a
    /// `runner_capabilities` row and appends a `capabilities_changed` event about the runner,
    /// with the sha256 and the capabilities, to the job log. True when it added them; false,
    /// having written nothing, for capabilities equal to the latest.
    /// [`RegistryError::Revoked`], having written nothing, for a revoked runner, read under the
    /// lock, so a revocation that commits first is always seen.
    pub async fn record_capabilities(
        &self,
        runner: &RunnerId,
        capabilities: &Value,
    ) -> Result<bool, RegistryError> {
        let text = capabilities.to_string();
        let tx = self.begin(false).await?;
        let recorded = async {
            let row = tx
                .query_opt(LOCK_RUNNER, &[&runner.0])
                .await?
                .ok_or_else(|| RegistryError::UnknownRunner(runner.clone()))?;
            if row.get::<_, bool>(1) {
                return Err(RegistryError::Revoked(runner.clone()));
            }
            let project: Option<String> = row.get(0);
            let Some(row) = tx
                .query_opt(RECORD_CAPABILITIES, &[&runner.0, &text])
                .await?
            else {
                return Ok(Ending::Rollback(false));
            };
            let sha: String = row.get(0);
            let body = json!({ "hello_sha256": sha, "capabilities": capabilities });
            PgJobLog::append_in(
                &tx,
                runner_event(runner, project.map(ProjectId), CAPABILITIES_CHANGED, &body),
            )
            .await
            .map_err(RegistryError::Log)?;
            Ok(Ending::Commit(true))
        }
        .await;
        tx.end(recorded).await
    }

    /// Deletes every runner last seen more than `retention` before the plane's clock that no
    /// job is assigned to and that is not revoked, with its capability history, and appends
    /// one `runner_removed` event for each to the job log, after the delete, in one
    /// transaction. Gives how many it deleted. The job log's acknowledgement watermarks are
    /// left as they are. A revoked runner is kept, so its revocation is never undone and its id
    /// is never registered again. Each answer is waited for no longer than the longer limit.
    pub async fn prune_offline(&self, retention: Duration) -> Result<u64, RegistryError> {
        let tx = self.begin(true).await?;
        let pruned = async {
            let mut removed: Vec<(String, Option<String>)> = tx
                .query(PRUNE_OFFLINE, &[&seconds(retention)])
                .await?
                .iter()
                .map(|row| (row.get(0), row.get(1)))
                .collect();
            removed.sort();
            for (runner, project) in &removed {
                PgJobLog::append_in(
                    &tx,
                    runner_event(
                        &RunnerId(runner.clone()),
                        project.clone().map(ProjectId),
                        RUNNER_REMOVED,
                        &json!({ "reason": "offline" }),
                    ),
                )
                .await
                .map_err(RegistryError::Log)?;
            }
            Ok(Ending::Commit(removed.len() as u64))
        }
        .await;
        tx.end(pruned).await
    }
}

/// The repositories of `project`, read in `tx`.
async fn repositories_in(
    tx: &LimitedTx,
    project: &ProjectId,
) -> Result<Vec<(String, String)>, RegistryError> {
    Ok(tx
        .query(PROJECT_REPOSITORIES, &[&project.0])
        .await?
        .iter()
        .map(|row| (row.get(0), row.get(1)))
        .collect())
}

#[cfg(all(test, feature = "pg-tests"))]
mod unanswered_test;

#[cfg(test)]
mod tests {
    use super::{
        CREATE_TOKEN, INSERT_RUNNER, LOCK_RUNNER, PROJECT_REPOSITORIES, PRUNE_OFFLINE, PgRegistry,
        RECORD_CAPABILITIES, REVOKE_RUNNER, REVOKE_TOKEN, RUNNER_EXISTS, RUNNER_PROJECT,
        RUNNER_REGISTRATION, Registration, RegistryError, USE_TOKEN, check_against,
    };
    use std::collections::BTreeMap;

    use deadpool_postgres::{Manager, Pool};
    use tokio_postgres::NoTls;

    use crate::queue::{LockReport, PgJobQueue};
    use mintswarm_domain::hosting::GitHost;
    use mintswarm_domain::ids::RunnerId;

    /// `serve` builds its registry with [`PgRegistry::new`] and its queue with
    /// `PgJobQueue::new`, adding only priority settings and a lock report, so the registry's
    /// transactions take the same limits as the queue's, as the runner link's registry does.
    #[test]
    fn a_new_registry_has_the_limits_of_the_queue_serve_builds() {
        let pool = Pool::builder(Manager::new(tokio_postgres::Config::new(), NoTls))
            .build()
            .expect("the pool settings are valid");
        let registry = PgRegistry::new(pool.clone());
        let queue = PgJobQueue::new(pool)
            .with_priority(BTreeMap::new())
            .with_lock_report(LockReport::new(|_| {}));
        for long in [false, true] {
            let ours = registry.bounds.tx_limits(long);
            let its = queue.bounds().tx_limits(long);
            assert_eq!(ours.lock_wait(), its.lock_wait(), "long {long}");
            assert_eq!(ours.answer(), its.answer(), "long {long}");
        }
        assert_eq!(
            registry.bounds.statement_limit().duration(),
            queue.bounds().statement_limit().duration()
        );
    }

    #[test]
    fn a_registration_never_prints_its_token() {
        let registration = Registration {
            runner: RunnerId("r".into()),
            token: "msw-live-token-0123456789".into(),
            public_key: vec![1; 32],
            host: "host".into(),
            protocol_minor: 3,
            remotes: vec!["git@github.com:o/r.git".into()],
        };
        let printed = format!("{registration:?}");
        assert!(!printed.contains("msw-live-token-0123456789"), "{printed}");
        assert!(printed.contains("[redacted]"), "{printed}");
        assert!(printed.contains("git@github.com:o/r.git"), "{printed}");
    }

    const ALL: &[&str] = &[
        CREATE_TOKEN,
        REVOKE_TOKEN,
        USE_TOKEN,
        RUNNER_EXISTS,
        RUNNER_PROJECT,
        RUNNER_REGISTRATION,
        REVOKE_RUNNER,
        PROJECT_REPOSITORIES,
        INSERT_RUNNER,
        LOCK_RUNNER,
        RECORD_CAPABILITIES,
        PRUNE_OFFLINE,
    ];

    /// The tables the registry's statements read and write.
    const TABLES: &[&str] = &[
        "registration_tokens",
        "runners",
        "runner_capabilities",
        "project_repositories",
        "jobs",
    ];

    #[test]
    fn every_table_is_named_in_full() {
        for text in ALL {
            for keyword in ["FROM ", "INTO ", "UPDATE ", "JOIN ", "USING "] {
                for (at, _) in text.match_indices(keyword) {
                    let rest = &text[at + keyword.len()..];
                    for table in TABLES {
                        assert!(!rest.starts_with(table), "{keyword}in {text}");
                    }
                }
            }
        }
    }

    #[test]
    fn the_store_reads_only_the_statement_clock() {
        for text in ALL {
            let lower = text.to_ascii_lowercase();
            for clock in [
                "now()",
                "current_timestamp",
                "transaction_timestamp",
                "clock_timestamp",
            ] {
                assert!(!lower.contains(clock), "{text}");
            }
        }
    }

    fn repositories() -> Vec<(String, String)> {
        vec![("github".to_owned(), "Owner/Repo".to_owned())]
    }

    #[test]
    fn remotes_of_the_project_pass_in_any_form() {
        let remotes = [
            "https://github.com/owner/repo".to_owned(),
            "git@github.com:OWNER/repo.git".to_owned(),
        ];
        assert!(check_against(&GitHost::default(), &repositories(), &remotes).is_ok());
        assert!(check_against(&GitHost::default(), &repositories(), &[]).is_ok());
    }

    #[test]
    fn the_first_foreign_remote_is_named() {
        let remotes = [
            "https://github.com/owner/repo".to_owned(),
            "https://github.com/owner/other".to_owned(),
            "not a remote".to_owned(),
        ];
        assert!(matches!(
            check_against(&GitHost::default(), &repositories(), &remotes),
            Err(RegistryError::RepositoryMismatch { remote }) if remote == remotes[1]
        ));
        let unread = ["not a remote".to_owned()];
        assert!(matches!(
            check_against(&GitHost::default(), &repositories(), &unread),
            Err(RegistryError::RepositoryMismatch { .. })
        ));
    }

    #[test]
    fn remotes_on_the_configured_host_pass_in_any_letter_case() {
        let git = GitHost::parse("git.example.test:8443").unwrap();
        let remotes = [
            "https://Git.Example.TEST:8443/owner/repo".to_owned(),
            "https://git.example.test:8443/OWNER/repo.git".to_owned(),
            "git@GIT.example.test:owner/repo.git".to_owned(),
        ];
        assert!(check_against(&git, &repositories(), &remotes).is_ok());
    }

    #[test]
    fn remotes_on_another_host_are_refused_on_the_configured_host() {
        let git = GitHost::parse("git.example.test:8443").unwrap();
        for remote in [
            "https://github.com/owner/repo",
            "git@github.com:owner/repo.git",
            "https://git.example.test/owner/repo",
            "https://other.example.test:8443/owner/repo",
        ] {
            assert!(
                matches!(
                    check_against(&git, &repositories(), &[remote.to_owned()]),
                    Err(RegistryError::RepositoryMismatch { .. })
                ),
                "{remote}"
            );
        }
    }
}
