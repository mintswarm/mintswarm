//! [`reconcile`]: the project records of `mintswarm.yaml` written into `projects`,
//! `installations`, `project_repositories`, `project_trackers` and `project_locations`, in one
//! transaction, writing only what differs.
//!
//! The transaction is a [`LimitedTx`] with the job queue's lock wait, 10 s, and answer limit,
//! 30 s: a lock wait that runs out, or a missing answer, fails the reconciliation and closes its
//! connection. A commit that got no answer may have happened; a reconciliation is safe to repeat.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;

use deadpool_postgres::Pool;
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{InstallationId, ProjectId};
use mintswarm_domain::project::{AppRole, ProjectMode, ProjectRecord};
use mintswarm_domain::tracker::Login;
use tokio_postgres::types::ToSql;

use super::{ProjectRoutes, SharedRepository};
use crate::limited::{
    AnswerLimit, Ending, LimitedTx, SessionFailure, StatementError, TxLimits, Unanswered,
    answer_limit,
};
use crate::queue::LOCK_WAIT_DEFAULT;

#[cfg(all(test, feature = "pg-tests"))]
mod unanswered_test;

/// What a reconciliation changed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Reconciled {
    /// The projects that had no row.
    pub inserted: usize,
    /// The projects that had a row and of which anything changed: a column of their row, or a
    /// repository, tracker or location.
    pub changed: usize,
}

/// Why the projects could not be reconciled.
#[derive(Debug, thiserror::Error)]
pub enum ReconcileError {
    /// Two projects name one repository: two of the file's, or one of the file's and a stored
    /// project the file does not name.
    #[error("the projects of mintswarm.yaml cannot be reconciled: {0}")]
    Shared(SharedRepository),
    /// Two of the file's projects give one installation two accounts.
    #[error(
        "the projects of mintswarm.yaml cannot be reconciled: the {host} installation {id} is on \
         the account {first:?} in project {first_project:?} and on {second:?} in project \
         {second_project:?}",
        host = host.name(),
        id = id.0,
        first = first.0,
        second = second.0,
        first_project = first_project.0,
        second_project = second_project.0
    )]
    InstallationAccount {
        /// The installation's host.
        host: Host,
        /// The installation's id.
        id: InstallationId,
        /// The account the first project gives it.
        first: Login,
        /// The project that gives it first.
        first_project: ProjectId,
        /// The account the second project gives it.
        second: Login,
        /// The project that gives it second.
        second_project: ProjectId,
    },
    /// Two of the file's projects give one installation two App roles, absence counting as a
    /// role.
    #[error(
        "the projects of mintswarm.yaml cannot be reconciled: the {host} installation {id} has \
         {first} in project {first_project:?} and {second} in project {second_project:?}",
        host = host.name(),
        id = id.0,
        first = role_text(*first),
        second = role_text(*second),
        first_project = first_project.0,
        second_project = second_project.0
    )]
    InstallationRole {
        /// The installation's host.
        host: Host,
        /// The installation's id.
        id: InstallationId,
        /// The role the first project gives it, if any.
        first: Option<AppRole>,
        /// The project that gives it first.
        first_project: ProjectId,
        /// The role the second project gives it, if any.
        second: Option<AppRole>,
        /// The project that gives it second.
        second_project: ProjectId,
    },
    /// No connection could be taken from the pool.
    #[error("the projects of mintswarm.yaml could not be reconciled: no database connection")]
    Pool(#[source] deadpool_postgres::PoolError),
    /// Postgres or its client failed; a lock wait that ran out (SQLSTATE `55P03`) too.
    #[error("the projects of mintswarm.yaml could not be reconciled: the database failed")]
    Postgres(#[source] tokio_postgres::Error),
    /// The database did not answer in time, and the connection is closed. A commit with no
    /// answer may have written the projects all the same.
    #[error("the projects of mintswarm.yaml could not be reconciled: the database did not answer")]
    Unanswered(#[source] Unanswered),
}

impl ReconcileError {
    /// Whether a reconciliation that failed this way may have been committed all the same.
    pub fn may_have_committed(&self) -> bool {
        matches!(self, Self::Unanswered(error) if error.may_have_committed())
    }
}

impl From<StatementError> for ReconcileError {
    fn from(error: StatementError) -> Self {
        match error {
            StatementError::Postgres(error) => Self::Postgres(error),
            StatementError::Unanswered(error) => Self::Unanswered(error),
        }
    }
}

impl SessionFailure for ReconcileError {
    fn keeps_session(&self) -> bool {
        match self {
            Self::Postgres(error) => error.code().is_some(),
            Self::Pool(_) | Self::Unanswered(_) => false,
            Self::Shared(_) | Self::InstallationAccount { .. } | Self::InstallationRole { .. } => {
                true
            }
        }
    }
}

/// An installation's role as [`ReconcileError::InstallationRole`] names it.
fn role_text(role: Option<AppRole>) -> String {
    match role {
        Some(role) => format!("the App role {role}"),
        None => "no App role".to_owned(),
    }
}

impl From<tokio_postgres::Error> for ReconcileError {
    fn from(error: tokio_postgres::Error) -> Self {
        Self::Postgres(error)
    }
}

/// Makes the tables match `records`, in one transaction, writing only what differs.
///
/// Before writing anything it refuses two records that name one repository in any roles, as
/// [`ProjectRoutes::new`] does, a record that names a repository a stored project outside
/// `records` names, in any role, two records that give one installation different accounts, and
/// two that give it different App roles, a role given in one and absent in the other counting as
/// different; each error names both projects. It then upserts `installations` by host and id, a
/// stored account and role taking the file's, and writes the row only when either differs. A
/// project with no row is inserted as [`ProjectMode::Observed`]; a stored project's mode is never
/// changed. Its name, owner, weight and decision tracker are updated only when they differ, and its
/// repositories by repo key, trackers by tracker key and locations by kind are inserted, updated
/// and deleted only where they differ; an updated child row is deleted and written again, after
/// every project's deletions, so a repository may move between keys or projects in one run. A
/// stored project's `row_version` rises by one when anything of it changed. Projects the file does
/// not name are left as they are.
///
/// The transaction waits at most 10 s for a row lock and 30 s for each answer; either failure
/// closes its connection, and a commit with no answer may have happened.
pub async fn reconcile(
    pool: &Pool,
    records: &[ProjectRecord],
) -> Result<Reconciled, ReconcileError> {
    let limits = TxLimits::new(
        LOCK_WAIT_DEFAULT,
        AnswerLimit::new(answer_limit(LOCK_WAIT_DEFAULT)),
    );
    reconcile_within(pool, records, &limits).await
}

/// [`reconcile`], in a transaction under `limits`.
pub(crate) async fn reconcile_within(
    pool: &Pool,
    records: &[ProjectRecord],
    limits: &TxLimits,
) -> Result<Reconciled, ReconcileError> {
    let routes = ProjectRoutes::new(records).map_err(ReconcileError::Shared)?;
    let installations = installations(records)?;
    let object = pool.get().await.map_err(ReconcileError::Pool)?;
    let tx = LimitedTx::begin(object, limits).await?;
    let outcome = write(&tx, records, &routes, &installations).await;
    tx.end(outcome).await
}

/// The statements of [`reconcile`] in `transaction`.
async fn write(
    transaction: &LimitedTx,
    records: &[ProjectRecord],
    routes: &ProjectRoutes,
    installations: &Installations,
) -> Result<Ending<Reconciled>, ReconcileError> {
    refuse_stored(transaction, records, routes).await?;
    for ((host, id), (account, role, _)) in installations {
        let role = role.map(AppRole::as_str);
        transaction
            .execute(
                "INSERT INTO mintswarm.installations AS stored \
                 (host, installation_id, account, role) VALUES ($1, $2, $3, $4) \
                 ON CONFLICT (host, installation_id) DO UPDATE \
                 SET account = EXCLUDED.account, role = EXCLUDED.role \
                 WHERE stored.account <> EXCLUDED.account \
                 OR stored.role IS DISTINCT FROM EXCLUDED.role",
                &[host, id, &account.0, &role],
            )
            .await?;
    }
    let mut states = Vec::with_capacity(records.len());
    for record in records {
        states.push(project(transaction, record).await?);
    }
    // Every removed or changed child row of every project goes before any is written, so a
    // repository moving between keys or projects never meets itself in a unique index.
    let mut plans = Vec::with_capacity(records.len());
    for record in records {
        let plan = Children::wanted(record)
            .against(transaction, record.id())
            .await?;
        plan.delete(transaction, record.id()).await?;
        plans.push(plan);
    }
    let mut reconciled = Reconciled::default();
    for ((record, state), plan) in records.iter().zip(states).zip(plans) {
        plan.write(transaction, record.id()).await?;
        match state {
            State::Inserted => reconciled.inserted += 1,
            State::Stored { changed } if changed || plan.changes() => {
                let row = ProjectRow::of(record);
                transaction
                    .execute(
                        "UPDATE mintswarm.projects SET name = $2, owner_kind = $3, \
                         owner_id = $4, weight = $5, decision_tracker = $6, \
                         row_version = row_version + 1 WHERE project_id = $1",
                        &[
                            &record.id().0,
                            &row.name,
                            &row.owner_kind,
                            &row.owner_id,
                            &row.weight,
                            &row.decision_tracker,
                        ],
                    )
                    .await?;
                reconciled.changed += 1;
            }
            State::Stored { .. } => {}
        }
    }
    Ok(Ending::Commit(reconciled))
}

/// Installations by host name and id, each with its account, its App role and the project that
/// first gives it.
type Installations = BTreeMap<(&'static str, i64), (Login, Option<AppRole>, ProjectId)>;

/// Every installation the records name; refused when two records give one installation
/// different accounts, or the same account and different App roles.
fn installations(records: &[ProjectRecord]) -> Result<Installations, ReconcileError> {
    let mut found = Installations::new();
    for record in records {
        for installation in record.installations() {
            match found.entry((installation.host.name(), installation.id.0)) {
                Entry::Vacant(vacant) => {
                    vacant.insert((
                        installation.account.clone(),
                        installation.role,
                        record.id().clone(),
                    ));
                }
                Entry::Occupied(occupied) => {
                    let (account, role, first_project) = occupied.get();
                    if account != &installation.account {
                        return Err(ReconcileError::InstallationAccount {
                            host: installation.host,
                            id: installation.id.clone(),
                            first: account.clone(),
                            first_project: first_project.clone(),
                            second: installation.account.clone(),
                            second_project: record.id().clone(),
                        });
                    }
                    if role != &installation.role {
                        return Err(ReconcileError::InstallationRole {
                            host: installation.host,
                            id: installation.id.clone(),
                            first: *role,
                            first_project: first_project.clone(),
                            second: installation.role,
                            second_project: record.id().clone(),
                        });
                    }
                }
            }
        }
    }
    Ok(found)
}

/// Refuses a repository that a stored project outside `records` names in any role and that
/// `routes` maps to one of the records.
async fn refuse_stored(
    transaction: &LimitedTx,
    records: &[ProjectRecord],
    routes: &ProjectRoutes,
) -> Result<(), ReconcileError> {
    let ids: Vec<&str> = records
        .iter()
        .map(|record| record.id().0.as_str())
        .collect();
    let rows = transaction
        .query(
            "SELECT project_id, host, repository FROM mintswarm.project_repositories \
             WHERE NOT (project_id = ANY($1)) \
             UNION ALL SELECT project_id, kind, locator FROM mintswarm.project_trackers \
             WHERE NOT (project_id = ANY($1)) \
             UNION ALL SELECT project_id, host, repository FROM mintswarm.project_locations \
             WHERE NOT (project_id = ANY($1)) \
             ORDER BY 1, 2, 3",
            &[&ids],
        )
        .await?;
    for row in rows {
        let stored: String = row.try_get(0)?;
        let host: String = row.try_get(1)?;
        let repository: String = row.try_get(2)?;
        let Some(host) = host_named(&host) else {
            continue;
        };
        if let Some(project) = routes.project_of(host, &repository) {
            return Err(ReconcileError::Shared(SharedRepository {
                host,
                repository,
                first: ProjectId(stored),
                second: project.clone(),
            }));
        }
    }
    Ok(())
}

/// The host whose name is `name`.
fn host_named(name: &str) -> Option<Host> {
    [Host::Github].into_iter().find(|host| host.name() == name)
}

/// Whether a record's `projects` row was there before.
enum State {
    /// The row was inserted now.
    Inserted,
    /// The row was stored; `changed` when one of its reconciled columns differs.
    Stored {
        /// Whether a reconciled column differs.
        changed: bool,
    },
}

/// The reconciled columns of a `projects` row.
#[derive(Debug, PartialEq, Eq)]
struct ProjectRow {
    name: String,
    owner_kind: Option<String>,
    owner_id: Option<i64>,
    weight: i32,
    decision_tracker: Option<String>,
}

impl ProjectRow {
    /// The columns `record` gives.
    fn of(record: &ProjectRecord) -> Self {
        Self {
            name: record.name().to_owned(),
            owner_kind: record.owner().map(|owner| owner.kind.as_str().to_owned()),
            owner_id: record.owner().map(|owner| owner.id.0),
            weight: record.weight(),
            decision_tracker: Some(record.decision_tracker().as_str().to_owned()),
        }
    }
}

/// Inserts `record`'s `projects` row when it has none, and otherwise says whether a reconciled
/// column differs.
async fn project(transaction: &LimitedTx, record: &ProjectRecord) -> Result<State, ReconcileError> {
    let row = ProjectRow::of(record);
    let found = transaction
        .query_opt(
            "SELECT name, owner_kind, owner_id, weight, decision_tracker \
             FROM mintswarm.projects WHERE project_id = $1",
            &[&record.id().0],
        )
        .await?;
    let Some(found) = found else {
        transaction
            .execute(
                "INSERT INTO mintswarm.projects (project_id, name, owner_kind, owner_id, mode, \
                 weight, decision_tracker, row_version) VALUES ($1, $2, $3, $4, $5, $6, $7, 1)",
                &[
                    &record.id().0,
                    &row.name,
                    &row.owner_kind,
                    &row.owner_id,
                    &ProjectMode::Observed.as_str(),
                    &row.weight,
                    &row.decision_tracker,
                ],
            )
            .await?;
        return Ok(State::Inserted);
    };
    let stored = ProjectRow {
        name: found.try_get(0)?,
        owner_kind: found.try_get(1)?,
        owner_id: found.try_get(2)?,
        weight: found.try_get(3)?,
        decision_tracker: found.try_get(4)?,
    };
    Ok(State::Stored {
        changed: stored != row,
    })
}

/// One child table's rows of a project, by key, each row's other columns as SQL values.
type Rows = BTreeMap<String, Vec<Value>>;

/// A child column's value, as the tables hold it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Value {
    Text(Option<String>),
    Number(Option<i64>),
    List(Option<Vec<String>>),
}

impl Value {
    fn text(text: &str) -> Self {
        Self::Text(Some(text.to_owned()))
    }

    fn sql(&self) -> &(dyn ToSql + Sync) {
        match self {
            Self::Text(text) => text,
            Self::Number(number) => number,
            Self::List(list) => list,
        }
    }
}

/// One of the three child tables: its name, its key column and its other columns, in the order
/// of each row's values.
struct Table {
    name: &'static str,
    key: &'static str,
    columns: &'static [&'static str],
    numbers: &'static [&'static str],
    lists: &'static [&'static str],
}

const REPOSITORIES: Table = Table {
    name: "project_repositories",
    key: "repo_key",
    columns: &[
        "host",
        "repository",
        "installation_id",
        "work_branch",
        "required_ci",
    ],
    numbers: &["installation_id"],
    lists: &["required_ci"],
};

const TRACKERS: Table = Table {
    name: "project_trackers",
    key: "tracker_key",
    columns: &[
        "kind",
        "locator",
        "field_account",
        "installation_id",
        "role",
        "mapping",
        "target_tracker_key",
    ],
    numbers: &["installation_id"],
    lists: &[],
};

const LOCATIONS: Table = Table {
    name: "project_locations",
    key: "kind",
    columns: &[
        "host",
        "repository",
        "installation_id",
        "ref",
        "path",
        "backend",
    ],
    numbers: &["installation_id"],
    lists: &[],
};

const TABLES: [&Table; 3] = [&REPOSITORIES, &TRACKERS, &LOCATIONS];

impl Table {
    /// The project's stored rows.
    async fn stored(
        &self,
        transaction: &LimitedTx,
        project: &ProjectId,
    ) -> Result<Rows, ReconcileError> {
        let query = format!(
            "SELECT {key}, {columns} FROM mintswarm.{name} WHERE project_id = $1",
            key = self.key,
            columns = self.columns.join(", "),
            name = self.name,
        );
        let mut rows = Rows::new();
        for row in transaction.query(&query, &[&project.0]).await? {
            let mut values = Vec::with_capacity(self.columns.len());
            for (index, column) in self.columns.iter().enumerate() {
                values.push(if self.numbers.contains(column) {
                    Value::Number(row.try_get(index + 1)?)
                } else if self.lists.contains(column) {
                    Value::List(row.try_get(index + 1)?)
                } else {
                    Value::Text(row.try_get(index + 1)?)
                });
            }
            rows.insert(row.try_get(0)?, values);
        }
        Ok(rows)
    }

    async fn delete(
        &self,
        transaction: &LimitedTx,
        project: &ProjectId,
        keys: &[&String],
    ) -> Result<(), ReconcileError> {
        if keys.is_empty() {
            return Ok(());
        }
        let query = format!(
            "DELETE FROM mintswarm.{name} WHERE project_id = $1 AND {key} = ANY($2)",
            name = self.name,
            key = self.key,
        );
        transaction.execute(&query, &[&project.0, &keys]).await?;
        Ok(())
    }

    async fn insert(
        &self,
        transaction: &LimitedTx,
        project: &ProjectId,
        key: &String,
        values: &[Value],
    ) -> Result<(), ReconcileError> {
        let placeholders: Vec<String> = (0..self.columns.len())
            .map(|index| format!("${}", index + 3))
            .collect();
        let query = format!(
            "INSERT INTO mintswarm.{name} (project_id, {key}, {columns}) VALUES ($1, $2, {values})",
            name = self.name,
            key = self.key,
            columns = self.columns.join(", "),
            values = placeholders.join(", "),
        );
        let mut parameters: Vec<&(dyn ToSql + Sync)> = vec![&project.0, key];
        parameters.extend(values.iter().map(Value::sql));
        transaction.execute(&query, &parameters).await?;
        Ok(())
    }
}

/// A project's child rows, as the record wants them, in [`TABLES`] order.
struct Children([Rows; 3]);

impl Children {
    fn wanted(record: &ProjectRecord) -> Self {
        let installation = |id: &Option<InstallationId>| Value::Number(id.as_ref().map(|id| id.0));
        let repositories = record
            .repositories()
            .iter()
            .map(|repository| {
                (
                    repository.repo_key.as_str().to_owned(),
                    vec![
                        Value::text(repository.host.name()),
                        Value::text(&repository.repository),
                        installation(&repository.installation_id),
                        Value::text(&repository.setup.work_branch.0),
                        Value::List(repository.setup.required_ci.clone()),
                    ],
                )
            })
            .collect();
        let trackers = record
            .trackers()
            .iter()
            .map(|tracker| {
                (
                    tracker.tracker_key.as_str().to_owned(),
                    vec![
                        Value::text(tracker.kind.name()),
                        Value::text(&tracker.locator),
                        Value::Text(tracker.field_account.as_ref().map(|login| login.0.clone())),
                        installation(&tracker.installation_id),
                        Value::text(tracker.role.as_str()),
                        Value::text(tracker.mapping.as_str()),
                        Value::Text(tracker.target.as_ref().map(|key| key.as_str().to_owned())),
                    ],
                )
            })
            .collect();
        let location = |kind: &str, location: &mintswarm_domain::project::Location| {
            (
                kind.to_owned(),
                vec![
                    Value::text(location.host.name()),
                    Value::text(&location.repository),
                    installation(&location.installation_id),
                    Value::text(&location.git_ref.0),
                    Value::text(&location.path),
                    Value::Text(None),
                ],
            )
        };
        let memories = record.memories();
        let locations = [
            location("definitions", record.definitions()),
            location("settings", record.settings()),
            (
                "memories".to_owned(),
                vec![
                    Value::text(memories.host.name()),
                    Value::text(&memories.repository),
                    installation(&memories.installation_id),
                    Value::text(&memories.branch.0),
                    Value::Text(None),
                    Value::text(memories.backend.as_str()),
                ],
            ),
        ]
        .into_iter()
        .collect();
        Self([repositories, trackers, locations])
    }

    /// The plan that turns the project's stored rows into these.
    async fn against(
        self,
        transaction: &LimitedTx,
        project: &ProjectId,
    ) -> Result<Plan, ReconcileError> {
        let mut stored = Vec::with_capacity(TABLES.len());
        for table in TABLES {
            stored.push(table.stored(transaction, project).await?);
        }
        let mut tables = Vec::with_capacity(TABLES.len());
        for (wanted, stored) in self.0.into_iter().zip(stored) {
            let removed = stored
                .iter()
                .filter(|(key, values)| wanted.get(*key) != Some(values))
                .map(|(key, _)| key.clone())
                .collect();
            let written = wanted
                .into_iter()
                .filter(|(key, values)| stored.get(key) != Some(values))
                .collect();
            tables.push(TablePlan { removed, written });
        }
        Ok(Plan(tables))
    }
}

/// What changes in one child table: the keys whose rows go, gone or changed, and the rows
/// written, new or changed.
struct TablePlan {
    removed: Vec<String>,
    written: Rows,
}

/// What changes in each child table of a project, in [`TABLES`] order.
struct Plan(Vec<TablePlan>);

impl Plan {
    /// Whether any child row changes.
    fn changes(&self) -> bool {
        self.0
            .iter()
            .any(|table| !table.removed.is_empty() || !table.written.is_empty())
    }

    async fn delete(
        &self,
        transaction: &LimitedTx,
        project: &ProjectId,
    ) -> Result<(), ReconcileError> {
        for (table, plan) in TABLES.iter().zip(&self.0) {
            let keys: Vec<&String> = plan.removed.iter().collect();
            table.delete(transaction, project, &keys).await?;
        }
        Ok(())
    }

    async fn write(
        &self,
        transaction: &LimitedTx,
        project: &ProjectId,
    ) -> Result<(), ReconcileError> {
        for (table, plan) in TABLES.iter().zip(&self.0) {
            for (key, values) in &plan.written {
                table.insert(transaction, project, key, values).await?;
            }
        }
        Ok(())
    }
}
