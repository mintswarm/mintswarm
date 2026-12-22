//! [`PgStore`], the [`Store`] on a deadpool-postgres pool.
//!
//! A [`PgTransaction`] owns its pooled connection and issues `BEGIN`, `COMMIT` and `ROLLBACK`
//! itself. It counts as open from before anything is sent on the connection until a `COMMIT`
//! or `ROLLBACK` succeeds. Dropped while open, it takes the connection out of the pool and
//! closes it, so the server rolls the transaction back and the pool opens a fresh connection:
//! an open transaction never goes back to the pool.
//!
//! Conflicts raise no server error: an insert runs `ON CONFLICT DO NOTHING` and a stale update
//! matches no row, so both leave the transaction usable. Any error of the client or the server
//! poisons it, and so does a call whose future is dropped before it finishes.
//!
//! Every answer waits no longer than the statement limit, 30 s at the default. The transaction
//! sets no lock wait, so a wait for another transaction's row past that limit reads as a missing
//! answer, [`StoreError::Unanswered`]: it poisons the transaction, whose connection is closed. A
//! commit with no answer may have happened ([`StoreError::may_have_committed`]).
//!
//! A project's stride schedule is kept in `priority_share`, one row per level keyed by
//! `(project_id, level)`, with SQL of its own under the same rules.

use deadpool_postgres::Pool;
use tokio_postgres::Row;
use tokio_postgres::types::{FromSql, ToSql, Type};

use mintswarm_domain::ids::ProjectId;
use mintswarm_domain::priority::{ClassState, Priority, ShareState};

use super::{
    RowVersion, Store, StoreError, Stored, StoredShare, Transaction, Versioned, share_passes,
    share_with,
};
use crate::limited::LimitedClient;
use crate::queue::LockBounds;

#[cfg(all(test, feature = "pg-tests"))]
mod unanswered_test;

/// The schema every [`Versioned`] table is in.
const SCHEMA: &str = "mintswarm";

/// Every stored level of project `$1`'s stride schedule: up to four rows.
const LOAD_SHARE: &str = "SELECT level, pass, active, row_version FROM mintswarm.priority_share \
     WHERE project_id = $1";

/// Inserts level `$2` of project `$1` with pass `$3` and active flag `$4`, unless it is stored.
const INSERT_SHARE: &str = "INSERT INTO mintswarm.priority_share \
     (project_id, level, pass, active, row_version) VALUES ($1, $2, $3, $4, 1) \
     ON CONFLICT (project_id, level) DO NOTHING RETURNING row_version";

/// Replaces level `$2` of project `$1` with pass `$3` and active flag `$4`, if it is at version
/// `$5`.
const UPDATE_SHARE: &str = "UPDATE mintswarm.priority_share \
     SET pass = $3, active = $4, row_version = row_version + 1, \
         updated_at = statement_timestamp() \
     WHERE project_id = $1 AND level = $2 AND row_version = $5 RETURNING row_version";

/// Whether level `$2` of project `$1` is stored.
const SHARE_EXISTS: &str =
    "SELECT 1 FROM mintswarm.priority_share WHERE project_id = $1 AND level = $2";

/// A [`Store`] in Postgres, taking a connection from `pool` for each transaction.
#[derive(Clone)]
pub struct PgStore {
    pool: Pool,
    bounds: LockBounds,
}

impl PgStore {
    /// A store on `pool`, whose database holds the tables of the records it keeps, waiting for
    /// each answer no longer than the job queue's default statement limit.
    pub fn new(pool: Pool) -> Self {
        Self {
            pool,
            bounds: LockBounds::default(),
        }
    }

    /// The store waiting as `bounds` say.
    #[cfg(all(test, feature = "pg-tests"))]
    #[must_use]
    pub(crate) fn with_bounds(self, bounds: LockBounds) -> Self {
        Self { bounds, ..self }
    }
}

impl std::fmt::Debug for PgStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgStore")
            .field("pool", &self.pool.status())
            .finish()
    }
}

impl Store for PgStore {
    type Transaction = PgTransaction;

    async fn begin(&self) -> Result<PgTransaction, StoreError> {
        let object = self.pool.get().await.map_err(StoreError::Pool)?;
        // Open before `BEGIN` is sent: a failed or cancelled begin detaches the connection.
        let mut transaction = PgTransaction {
            client: LimitedClient::new(object, self.bounds.statement_limit()),
            open: true,
            poisoned: false,
        };
        transaction.statement("BEGIN").await?;
        Ok(transaction)
    }
}

/// A transaction of a [`PgStore`], owning its pooled connection.
pub struct PgTransaction {
    client: LimitedClient,
    /// Set from before `BEGIN` is sent until `COMMIT` or `ROLLBACK` succeeds.
    open: bool,
    /// Set while a call runs, and kept when it fails or its future is dropped.
    poisoned: bool,
}

impl std::fmt::Debug for PgTransaction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgTransaction")
            .field("open", &self.open)
            .field("poisoned", &self.poisoned)
            .finish_non_exhaustive()
    }
}

impl Drop for PgTransaction {
    fn drop(&mut self) {
        if self.open {
            // Out of the pool for good: the server sees the disconnect and rolls back, and the
            // pool gets its permit back.
            self.client.close();
        }
    }
}

impl PgTransaction {
    /// Marks a call as running, or returns [`StoreError::Aborted`] once poisoned.
    fn enter(&mut self) -> Result<(), StoreError> {
        if self.poisoned {
            return Err(StoreError::Aborted);
        }
        self.poisoned = true;
        Ok(())
    }

    /// Runs `sql` with `params` and returns the row it gives, if any; an error poisons the
    /// transaction.
    async fn query_opt(
        &mut self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Option<Row>, StoreError> {
        self.enter()?;
        let statement = self.client.prepare_cached(sql).await?;
        let row = self.client.query_opt(&statement, params).await?;
        self.poisoned = false;
        Ok(row)
    }

    /// Runs `sql` with `params` and returns every row it gives; an error poisons the
    /// transaction.
    async fn query(
        &mut self,
        sql: &str,
        params: &[&(dyn ToSql + Sync)],
    ) -> Result<Vec<Row>, StoreError> {
        self.enter()?;
        let statement = self.client.prepare_cached(sql).await?;
        let rows = self.client.query(&statement, params).await?;
        self.poisoned = false;
        Ok(rows)
    }

    /// Sends a statement without parameters; an error poisons the transaction.
    async fn statement(&mut self, sql: &str) -> Result<(), StoreError> {
        self.enter()?;
        self.client.batch_execute(sql).await?;
        self.poisoned = false;
        Ok(())
    }

    /// Sends `COMMIT`, or `ROLLBACK` when `commit` is false, and, once it succeeds, closes the
    /// transaction so that dropping it returns the connection to the pool. A commit with no
    /// answer is [`StoreError::Unanswered`], which may have happened.
    async fn finish(&mut self, commit: bool) -> Result<(), StoreError> {
        if commit {
            self.client.commit().await?;
        } else {
            self.client.batch_execute("ROLLBACK").await?;
        }
        self.open = false;
        Ok(())
    }
}

impl Transaction for PgTransaction {
    async fn get<R: Versioned>(&mut self, key: &R::Key) -> Result<Option<Stored<R>>, StoreError> {
        let sql = select_sql::<R>();
        let row = self.query_opt(&sql, &[key]).await?;
        row.map(|row| read_stored(&row))
            .transpose()
            .map_err(|error| {
                self.poisoned = true;
                StoreError::Postgres(error)
            })
    }

    async fn insert<R: Versioned>(&mut self, record: &R) -> Result<RowVersion, StoreError> {
        let sql = insert_sql::<R>();
        let key = record.key();
        let mut params: Vec<&(dyn ToSql + Sync)> = vec![&key];
        params.extend(record.values());
        match self.query_opt(&sql, &params).await? {
            Some(row) => self.version(&row),
            None => Err(StoreError::Conflict),
        }
    }

    async fn update<R: Versioned>(
        &mut self,
        record: &R,
        expected: RowVersion,
    ) -> Result<RowVersion, StoreError> {
        let sql = update_sql::<R>();
        let key = record.key();
        let expected = expected.0;
        let mut params: Vec<&(dyn ToSql + Sync)> = vec![&key];
        params.extend(record.values());
        params.push(&expected);
        if let Some(row) = self.query_opt(&sql, &params).await? {
            return self.version(&row);
        }
        let exists = self.query_opt(&exists_sql::<R>(), &[&key]).await?;
        Err(if exists.is_some() {
            StoreError::Conflict
        } else {
            StoreError::NotFound
        })
    }

    async fn load_share(
        &mut self,
        project: &ProjectId,
        base: &ShareState,
    ) -> Result<StoredShare, StoreError> {
        let rows = self.query(LOAD_SHARE, &[&project.0]).await?;
        let mut classes = [ClassState::default(); 4];
        for (class, &level) in classes.iter_mut().zip(Priority::ALL) {
            *class = base.class(level);
        }
        let mut versions = [None; 4];
        for row in &rows {
            let (level, class, version) = read_share(row).map_err(|error| {
                self.poisoned = true;
                StoreError::Postgres(error)
            })?;
            let i = Priority::ALL
                .iter()
                .position(|&known| known == level)
                .expect("a level is one of Priority::ALL");
            classes[i] = class;
            versions[i] = Some(version);
        }
        Ok(StoredShare {
            state: share_with(base, classes),
            versions,
        })
    }

    async fn save_share(
        &mut self,
        project: &ProjectId,
        state: &ShareState,
        expected: &[Option<RowVersion>; 4],
    ) -> Result<[RowVersion; 4], StoreError> {
        let passes = share_passes(state)?;
        let mut versions = [RowVersion::FIRST; 4];
        for (i, &level) in Priority::ALL.iter().enumerate() {
            let name = level.as_str();
            let active = state.class(level).active;
            versions[i] = match expected[i] {
                None => match self
                    .query_opt(INSERT_SHARE, &[&project.0, &name, &passes[i], &active])
                    .await?
                {
                    Some(row) => self.version(&row)?,
                    None => return Err(StoreError::Conflict),
                },
                Some(version) => {
                    let params: [&(dyn ToSql + Sync); 5] =
                        [&project.0, &name, &passes[i], &active, &version.0];
                    if let Some(row) = self.query_opt(UPDATE_SHARE, &params).await? {
                        self.version(&row)?
                    } else {
                        let exists = self.query_opt(SHARE_EXISTS, &[&project.0, &name]).await?;
                        return Err(if exists.is_some() {
                            StoreError::Conflict
                        } else {
                            StoreError::NotFound
                        });
                    }
                }
            };
        }
        Ok(versions)
    }

    async fn commit(mut self) -> Result<(), StoreError> {
        if self.poisoned {
            // The server may have aborted the transaction already, and would answer `COMMIT`
            // with a rollback. If the `ROLLBACK` fails, the drop closes the connection.
            let _ = self.finish(false).await;
            return Err(StoreError::Aborted);
        }
        self.finish(true).await
    }

    async fn rollback(mut self) -> Result<(), StoreError> {
        self.finish(false).await
    }
}

impl PgTransaction {
    /// The `row_version` of `row`; a failure to read it poisons the transaction.
    fn version(&mut self, row: &Row) -> Result<RowVersion, StoreError> {
        row.try_get::<_, i64>("row_version")
            .map(RowVersion)
            .map_err(|error| {
                self.poisoned = true;
                StoreError::Postgres(error)
            })
    }
}

/// A `priority_share.level` value: a [`Priority`] by name. An unknown name fails to read.
struct LevelColumn(Priority);

impl<'a> FromSql<'a> for LevelColumn {
    fn from_sql(
        ty: &Type,
        raw: &'a [u8],
    ) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        let name = <&str as FromSql>::from_sql(ty, raw)?;
        Priority::ALL
            .iter()
            .copied()
            .find(|level| level.as_str() == name)
            .map(Self)
            .ok_or_else(|| format!("unknown priority level {name:?}").into())
    }

    fn accepts(ty: &Type) -> bool {
        <&str as FromSql>::accepts(ty)
    }
}

/// A `priority_share.pass` value: a `bigint` that is never negative. A negative one fails to
/// read.
struct PassColumn(u64);

impl<'a> FromSql<'a> for PassColumn {
    fn from_sql(
        ty: &Type,
        raw: &'a [u8],
    ) -> Result<Self, Box<dyn std::error::Error + Sync + Send>> {
        let pass = i64::from_sql(ty, raw)?;
        Ok(Self(u64::try_from(pass)?))
    }

    fn accepts(ty: &Type) -> bool {
        <i64 as FromSql>::accepts(ty)
    }
}

/// The level, its state and its version, read from a [`LOAD_SHARE`] row. An unknown level or a
/// negative pass, which the table's CHECKs rule out, fails to read.
fn read_share(row: &Row) -> Result<(Priority, ClassState, RowVersion), tokio_postgres::Error> {
    let LevelColumn(level) = row.try_get("level")?;
    let PassColumn(pass) = row.try_get("pass")?;
    let active = row.try_get("active")?;
    let version = RowVersion(row.try_get("row_version")?);
    Ok((level, ClassState { pass, active }, version))
}

fn read_stored<R: Versioned>(row: &Row) -> Result<Stored<R>, tokio_postgres::Error> {
    Ok(Stored {
        record: R::from_row(row)?,
        version: RowVersion(row.try_get("row_version")?),
    })
}

/// Whether `name` is a plain identifier: lowercase ASCII letters, digits and underscores, not
/// starting with a digit.
fn is_plain_identifier(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_lowercase() || first == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
}

/// `name` as a quoted identifier, with any `"` in it doubled. A `Versioned` identifier is
/// plain, which the debug assertion checks, so the escape only guards the quoting.
fn quoted(name: &str) -> String {
    debug_assert!(
        is_plain_identifier(name),
        "a Versioned identifier is plain: {name:?}"
    );
    format!("\"{}\"", name.replace('"', "\"\""))
}

/// The schema-qualified, quoted table of `R`.
fn table<R: Versioned>() -> String {
    format!("{SCHEMA}.{}", quoted(R::TABLE))
}

fn select_sql<R: Versioned>() -> String {
    let columns: Vec<String> = std::iter::once(R::KEY_COLUMN)
        .chain(R::COLUMNS.iter().copied())
        .map(quoted)
        .collect();
    format!(
        "SELECT {}, row_version FROM {} WHERE {} = $1",
        columns.join(", "),
        table::<R>(),
        quoted(R::KEY_COLUMN)
    )
}

fn insert_sql<R: Versioned>() -> String {
    let key = quoted(R::KEY_COLUMN);
    let mut columns = vec![key.clone()];
    columns.extend(R::COLUMNS.iter().copied().map(quoted));
    let values: Vec<String> = (1..=columns.len()).map(|n| format!("${n}")).collect();
    format!(
        "INSERT INTO {} ({}, row_version) VALUES ({}, 1) ON CONFLICT ({key}) DO NOTHING \
         RETURNING row_version",
        table::<R>(),
        columns.join(", "),
        values.join(", ")
    )
}

fn update_sql<R: Versioned>() -> String {
    let mut sets: Vec<String> = R::COLUMNS
        .iter()
        .enumerate()
        .map(|(i, column)| format!("{} = ${}", quoted(column), i + 2))
        .collect();
    sets.push("row_version = row_version + 1".to_owned());
    format!(
        "UPDATE {} SET {} WHERE {} = $1 AND row_version = ${} RETURNING row_version",
        table::<R>(),
        sets.join(", "),
        quoted(R::KEY_COLUMN),
        R::COLUMNS.len() + 2
    )
}

fn exists_sql<R: Versioned>() -> String {
    format!(
        "SELECT 1 FROM {} WHERE {} = $1",
        table::<R>(),
        quoted(R::KEY_COLUMN)
    )
}

#[cfg(test)]
mod tests {
    use super::is_plain_identifier;

    #[test]
    fn plain_identifiers_are_lowercase_words() {
        assert!(is_plain_identifier("store_fixture"));
        assert!(is_plain_identifier("_a1"));
        assert!(!is_plain_identifier(""));
        assert!(!is_plain_identifier("1a"));
        assert!(!is_plain_identifier("Body"));
        assert!(!is_plain_identifier("a\"b"));
    }
}
