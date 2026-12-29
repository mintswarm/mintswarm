//! [`PgItemDag`], the work-item DAG in Postgres, its node rows, edges and pull rows. Its SQL
//! texts are all in `sql.rs`.
//!
//! - A locked transaction is a [`LockedTx`]: [`PgLockedItems`] owns one, and
//!   [`PgTrackedItems`] works over one its caller holds, so a caller can write the DAG and the
//!   job queue in one transaction under one lock. A write is possible only through a
//!   `LockedTx`, whose `begin` takes `JOB_QUEUE_LOCK_KEY` first.
//! - [`TrackedItems::append_events`] appends to the watch log on the `LockedTx`'s connection:
//!   `WATCH_LOG_LOCK_KEY` in a statement of its own, after the queue's lock and under its lock
//!   wait, then the latest-id read and the insert, held to the commit.
//! - The read functions run on a connection and serve both the locked reads, on the
//!   transaction's connection, and the lock-free reads, in a [`Snapshot`], the pooled
//!   read-only snapshot the job queue's lock-free reads share, which takes no lock. A snapshot
//!   dropped while open takes its connection out of the pool and closes it, so no transaction
//!   is left open on a pooled connection.
//! - A Control API read runs all its queries in one snapshot, the project query first: the
//!   page, the page's outgoing edges, its incoming edges when asked for, and its linked pull
//!   rows, or for a pull page the state and depth of the rows its pulls are linked to, each
//!   over the whole page at once.

use std::collections::{BTreeMap, BTreeSet};
use std::time::{Duration, SystemTime};

use deadpool_postgres::Pool;
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{IssueNumber, PrNumber, ProjectId};
use mintswarm_domain::item_dag::pull::{
    PullFacts, PullKey, PullPhase, PullRow, PullRowWrite, PullState, RequestedReviewer,
};
use mintswarm_domain::item_dag::{
    Depth, EdgeKind, ItemKey, ItemProvenance, ItemRow, ItemState, NodeKind, RowWrite, Surface,
    TrackerFields,
};
use mintswarm_domain::tracker::{Assignee, Login};
use mintswarm_proto::watch::v1::WatchEvent;
use tokio_postgres::Row;
use tokio_postgres::types::{FromSql, ToSql};

use super::sources::SourceItem;
use super::sql;
use super::{
    ActiveItem, ItemDag, ItemQuery, ItemSelect, ItemWrite, Listed, ListedItem, ListedPull,
    LockedItems, NodeRef, ProjectQuery, ProjectView, PullQuery, PullStamp, PullWrite, StoredItem,
    StoredPull, TrackedItems, TrackedItemsError, Written, check, check_against, check_pull,
    check_sources, check_sources_depth, issue_bigint, number_bigint, open_blockers_of,
    unread_integer, with_edges, written_pull,
};
use crate::queue::{
    LimitedClient, LockBounds, LockReport, LockedTx, Snapshot, StatementError, tx_error,
};
use crate::store::RowVersion;
use crate::trust_permissions::{permission_name, permission_named};
use crate::watch::PgWatchLogError;
use crate::watch::postgres::append_locked;

/// A statement's error, or a Postgres error, as a [`TrackedItemsError`]:
/// [`TrackedItemsError::Lock`] for a lock wait that ran out.
fn pg(error: impl Into<StatementError>) -> TrackedItemsError {
    tx_error(error).into()
}

/// Column `index` of `row`.
fn get<'a, T: FromSql<'a>>(row: &'a Row, index: usize) -> Result<T, TrackedItemsError> {
    row.try_get(index).map_err(pg)
}

/// The value of `all` whose name is `text`.
fn named<T: Copy>(
    all: &[T],
    name: fn(T) -> &'static str,
    text: &str,
    what: &str,
) -> Result<T, TrackedItemsError> {
    all.iter()
        .copied()
        .find(|value| name(*value) == text)
        .ok_or_else(|| TrackedItemsError::OutOfRange(format!("{what} {text:?}")))
}

/// A stored `bigint` issue number as an [`IssueNumber`].
fn issue_number(value: i64) -> Result<IssueNumber, TrackedItemsError> {
    u64::try_from(value)
        .map(IssueNumber)
        .map_err(|_| TrackedItemsError::OutOfRange(format!("issue {value}")))
}

/// The key of `repository` and `issue` in `project`.
fn key_of(
    project: &ProjectId,
    repository: String,
    issue: i64,
) -> Result<ItemKey, TrackedItemsError> {
    Ok(ItemKey::new(
        project.clone(),
        repository,
        issue_number(issue)?,
    ))
}

/// Runs `text` with `params` on `client`.
async fn query(
    client: &LimitedClient,
    text: &str,
    params: &[&(dyn ToSql + Sync)],
) -> Result<Vec<Row>, TrackedItemsError> {
    let statement = client.prepare_cached(text).await.map_err(pg)?;
    client.query(&statement, params).await.map_err(pg)
}

/// The stored row of `key` with its edges, read on `client`, in a transaction the caller
/// holds.
async fn read_item(
    client: &LimitedClient,
    key: &ItemKey,
) -> Result<Option<StoredItem>, TrackedItemsError> {
    let project = key.project();
    let repository = key.repository();
    let issue = issue_bigint(key)?;
    let params: [&(dyn ToSql + Sync); 3] = [&project.0, &repository, &issue];
    let Some(row) = query(client, sql::ROW, &params).await?.into_iter().next() else {
        return Ok(None);
    };
    let outgoing = query(client, sql::OUTGOING, &params)
        .await?
        .iter()
        .map(|edge| {
            Ok((
                named(EdgeKind::ALL, EdgeKind::as_str, get(edge, 0)?, "edge kind")?,
                key_of(project, get(edge, 1)?, get(edge, 2)?)?,
                named(ItemState::ALL, ItemState::as_str, get(edge, 3)?, "state")?,
                named(Depth::ALL, Depth::as_str, get(edge, 4)?, "depth")?,
            ))
        })
        .collect::<Result<Vec<_>, TrackedItemsError>>()?;
    let incoming = query(client, sql::INCOMING, &params)
        .await?
        .iter()
        .map(|edge| {
            Ok((
                named(EdgeKind::ALL, EdgeKind::as_str, get(edge, 0)?, "edge kind")?,
                key_of(project, get(edge, 1)?, get(edge, 2)?)?,
            ))
        })
        .collect::<Result<Vec<_>, TrackedItemsError>>()?;
    Ok(Some(stored_item(&row, key, outgoing, incoming)?))
}

/// The stored row of `key` from `row`, whose columns start with `sql::node_columns!`, with the
/// edges `outgoing` and `incoming`.
fn stored_item(
    row: &Row,
    key: &ItemKey,
    outgoing: impl IntoIterator<Item = (EdgeKind, ItemKey, ItemState, Depth)>,
    incoming: impl IntoIterator<Item = (EdgeKind, ItemKey)>,
) -> Result<StoredItem, TrackedItemsError> {
    let author: Option<String> = get(row, 5)?;
    let provenance = author
        .map(|author| {
            let author_is_bot: Option<bool> = get(row, 6)?;
            let surface: Option<&str> = get(row, 7)?;
            let owner: Option<String> = get(row, 8)?;
            let missing = |column: &str| {
                TrackedItemsError::OutOfRange(format!("{column} missing beside an author"))
            };
            Ok::<_, TrackedItemsError>(ItemProvenance {
                author: Login(author),
                author_is_bot: author_is_bot.ok_or_else(|| missing("author_is_bot"))?,
                surface: named(
                    Surface::ALL,
                    Surface::as_str,
                    surface.ok_or_else(|| missing("surface"))?,
                    "surface",
                )?,
                owner: owner.map(Login),
            })
        })
        .transpose()?;
    let title: Option<String> = get(row, 16)?;
    let tracker = title
        .map(|title| {
            let assignees: Option<&str> = get(row, 20)?;
            let assignees: Vec<Assignee> = match assignees {
                Some(text) => serde_json::from_str(text)
                    .map_err(|_| TrackedItemsError::OutOfRange(format!("assignees {text}")))?,
                None => Vec::new(),
            };
            Ok::<_, TrackedItemsError>(TrackerFields {
                title,
                short_title: get(row, 17)?,
                msw_state: get(row, 18)?,
                assignees,
                updated_at: get(row, 22)?,
                closed_at: get(row, 23)?,
            })
        })
        .transpose()?;
    let unread: i32 = get(row, 9)?;
    let item_row = ItemRow {
        key: key.clone(),
        depth: named(Depth::ALL, Depth::as_str, get(row, 0)?, "depth")?,
        state: named(ItemState::ALL, ItemState::as_str, get(row, 1)?, "state")?,
        kind: get::<Option<&str>>(row, 2)?
            .map(|kind| named(NodeKind::ALL, NodeKind::as_str, kind, "kind"))
            .transpose()?,
        issue_type: get(row, 3)?,
        labels: get(row, 4)?,
        provenance,
        unread_blockers: u64::try_from(unread)
            .map_err(|_| TrackedItemsError::OutOfRange(format!("unread_blockers {unread}")))?,
        admissible: get(row, 10)?,
        admitted: get(row, 11)?,
        tracker,
    };
    Ok(StoredItem {
        item: with_edges(item_row, outgoing, incoming),
        inadmissible_since: get(row, 12)?,
        msw_state_since: get(row, 19)?,
        waiting_since: get(row, 21)?,
        judged_with: get(row, 13)?,
        admitted_permission: get::<Option<&str>>(row, 24)?
            .map(|name| {
                permission_named(name).ok_or_else(|| {
                    TrackedItemsError::OutOfRange(format!("admitted_permission {name}"))
                })
            })
            .transpose()?,
        reconciled_at: get(row, 14)?,
        version: RowVersion(get(row, 15)?),
    })
}

/// The active set of `project`, read on `client`, sorted by key.
async fn read_active_set(
    client: &LimitedClient,
    project: &ProjectId,
) -> Result<Vec<ActiveItem>, TrackedItemsError> {
    let mut items = query(client, sql::ACTIVE_SET, &[&project.0])
        .await?
        .iter()
        .map(|row| {
            Ok(ActiveItem {
                key: key_of(project, get(row, 0)?, get(row, 1)?)?,
                full: named(Depth::ALL, Depth::as_str, get(row, 2)?, "depth")? == Depth::Full,
            })
        })
        .collect::<Result<Vec<_>, TrackedItemsError>>()?;
    items.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(items)
}

/// Every pull row's times and link in `project`, read on `client`, sorted by key.
async fn read_pull_stamps(
    client: &LimitedClient,
    project: &ProjectId,
) -> Result<Vec<PullStamp>, TrackedItemsError> {
    let mut stamps = query(client, sql::PULL_STAMPS, &[&project.0])
        .await?
        .iter()
        .map(|row| {
            let number: i64 = get(row, 1)?;
            let number = u64::try_from(number)
                .map_err(|_| TrackedItemsError::OutOfRange(format!("pull {number}")))?;
            Ok(PullStamp {
                key: PullKey::new(project.clone(), get::<String>(row, 0)?, PrNumber(number)),
                updated_at: get(row, 2)?,
                closed_at: get(row, 3)?,
                linked: get(row, 4)?,
            })
        })
        .collect::<Result<Vec<_>, TrackedItemsError>>()?;
    stamps.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(stamps)
}

/// The keys of the pull rows of `project` in `rows`, each `repository, number`.
fn pull_keys(project: &ProjectId, rows: Vec<Row>) -> Result<BTreeSet<PullKey>, TrackedItemsError> {
    rows.iter()
        .map(|row| {
            let number: i64 = get(row, 1)?;
            let number = u64::try_from(number)
                .map_err(|_| TrackedItemsError::OutOfRange(format!("pull {number}")))?;
            Ok(PullKey::new(
                project.clone(),
                get::<String>(row, 0)?,
                PrNumber(number),
            ))
        })
        .collect()
}

/// The `$1`–`$3` key parameters of a pull row.
fn pull_at(key: &PullKey) -> Result<(&str, &str, i64), TrackedItemsError> {
    Ok((
        key.project().0.as_str(),
        key.repository(),
        number_bigint("pull", key.number().0)?,
    ))
}

/// The stored pull row of `key`, read on `client`, in a transaction the caller holds.
async fn read_pull(
    client: &LimitedClient,
    key: &PullKey,
) -> Result<Option<StoredPull>, TrackedItemsError> {
    let (project, repository, number) = pull_at(key)?;
    let params: [&(dyn ToSql + Sync); 3] = [&project, &repository, &number];
    query(client, sql::PULL_ROW, &params)
        .await?
        .first()
        .map(|row| stored_pull(row, key))
        .transpose()
}

/// The stored pull row of `key` from `row`, whose columns start with those of
/// [`sql::PULL_ROW`].
fn stored_pull(row: &Row, key: &PullKey) -> Result<StoredPull, TrackedItemsError> {
    let reviewers: &str = get(row, 5)?;
    let requested_reviewers: Vec<RequestedReviewer> = serde_json::from_str(reviewers)
        .map_err(|_| TrackedItemsError::OutOfRange(format!("requested_reviewers {reviewers}")))?;
    let logins = |index| -> Result<Vec<Login>, TrackedItemsError> {
        Ok(get::<Vec<String>>(row, index)?
            .into_iter()
            .map(Login)
            .collect())
    };
    let facts = PullFacts {
        title: get(row, 0)?,
        head_branch: get(row, 1)?,
        head_sha: get(row, 2)?,
        state: named(
            PullState::ALL,
            PullState::as_str,
            get(row, 3)?,
            "pull state",
        )?,
        draft: get(row, 4)?,
        requested_reviewers,
        requested_teams: get(row, 6)?,
        approved_by: logins(7)?,
        changes_requested_by: logins(8)?,
        created_at: get(row, 9)?,
        updated_at: get(row, 10)?,
        merged_at: get(row, 11)?,
        closed_at: get(row, 12)?,
    };
    let head_item = get::<Option<i64>>(row, 13)?.map(issue_number).transpose()?;
    let item = match (
        get::<Option<String>>(row, 14)?,
        get::<Option<i64>>(row, 15)?,
    ) {
        (Some(repository), Some(issue)) => Some(key_of(key.project(), repository, issue)?),
        (None, None) => None,
        _ => {
            return Err(TrackedItemsError::OutOfRange(
                "half a pull row's link".to_owned(),
            ));
        }
    };
    Ok(StoredPull {
        row: PullRow {
            key: key.clone(),
            facts,
            head_item,
            item,
            phase: named(PullPhase::ALL, PullPhase::as_str, get(row, 16)?, "phase")?,
        },
        phase_since: get(row, 17)?,
        ready_at: get(row, 18)?,
        reconciled_at: get(row, 19)?,
        version: RowVersion(get(row, 20)?),
    })
}

/// A pull row of `project` read with the columns of [`sql::PULLS_PAGE`], its key from its last
/// two.
fn listed_pull(row: &Row, project: &ProjectId) -> Result<StoredPull, TrackedItemsError> {
    let number: i64 = get(row, 22)?;
    let number = u64::try_from(number)
        .map_err(|_| TrackedItemsError::OutOfRange(format!("pull {number}")))?;
    let key = PullKey::new(project.clone(), get::<String>(row, 21)?, PrNumber(number));
    stored_pull(row, &key)
}

/// The host named `text` in `project_repositories`.
fn host_named(text: &str) -> Result<Host, TrackedItemsError> {
    [Host::Github]
        .into_iter()
        .find(|host| host.name() == text)
        .ok_or_else(|| TrackedItemsError::OutOfRange(format!("host {text:?}")))
}

/// A project from a row of [`sql::PROJECT`] or [`sql::PROJECTS_PAGE`].
fn project_view(row: &Row) -> Result<ProjectView, TrackedItemsError> {
    let hosts: Vec<String> = get(row, 2)?;
    let repositories: Vec<String> = get(row, 3)?;
    Ok(ProjectView {
        project: ProjectId(get(row, 0)?),
        tracker_locator: get(row, 1)?,
        repositories: hosts
            .iter()
            .zip(repositories)
            .map(|(host, repository)| Ok((host_named(host)?, repository)))
            .collect::<Result<_, TrackedItemsError>>()?,
    })
}

/// The project `project`, read first in a Control API read.
async fn read_project(
    client: &LimitedClient,
    project: &ProjectId,
) -> Result<Option<ProjectView>, TrackedItemsError> {
    query(client, sql::PROJECT, &[&project.0])
        .await?
        .first()
        .map(project_view)
        .transpose()
}

/// A page limit, with the one row past it that tells whether more follow, as a `bigint`.
fn limit_bigint(limit: usize) -> i64 {
    i64::try_from(limit.saturating_add(1)).unwrap_or(i64::MAX)
}

async fn read_projects(
    client: &LimitedClient,
    page: &ProjectQuery,
) -> Result<Listed<ProjectView>, TrackedItemsError> {
    let after = page.after.as_ref().map(|after| after.0.as_str());
    let rows = query(
        client,
        sql::PROJECTS_PAGE,
        &[&after, &limit_bigint(page.limit)],
    )
    .await?
    .iter()
    .map(project_view)
    .collect::<Result<Vec<_>, _>>()?;
    Ok(Listed::page(None, rows, page.limit))
}

/// An edge of a page row: the row's issue, the edge's kind, and the far end with its state and
/// depth, from a row of [`sql::OUTGOING_OF`] or [`sql::INCOMING_OF`].
type PageEdge = (i64, EdgeKind, ItemKey, ItemState, Depth);

async fn page_edges(
    client: &LimitedClient,
    text: &str,
    project: &ProjectId,
    repository: &str,
    issues: &[i64],
) -> Result<BTreeMap<i64, Vec<PageEdge>>, TrackedItemsError> {
    let mut edges: BTreeMap<i64, Vec<PageEdge>> = BTreeMap::new();
    for edge in query(client, text, &[&project.0, &repository, &issues]).await? {
        let issue: i64 = get(&edge, 0)?;
        edges.entry(issue).or_default().push((
            issue,
            named(EdgeKind::ALL, EdgeKind::as_str, get(&edge, 1)?, "edge kind")?,
            key_of(project, get(&edge, 2)?, get(&edge, 3)?)?,
            named(ItemState::ALL, ItemState::as_str, get(&edge, 4)?, "state")?,
            named(Depth::ALL, Depth::as_str, get(&edge, 5)?, "depth")?,
        ));
    }
    Ok(edges)
}

/// The references of the edges of `kind` among `edges`, sorted by key.
fn refs_of(edges: &[PageEdge], kind: EdgeKind) -> Vec<NodeRef> {
    let mut refs: Vec<NodeRef> = edges
        .iter()
        .filter(|edge| edge.1 == kind)
        .map(|(_, _, key, state, depth)| NodeRef {
            key: key.clone(),
            state: *state,
            depth: *depth,
        })
        .collect();
    refs.sort_by(|a, b| a.key.cmp(&b.key));
    refs
}

/// The names of `values`, or NULL when there are none.
fn names_or_null<T: Copy>(values: &[T], name: fn(T) -> &'static str) -> Option<Vec<&'static str>> {
    (!values.is_empty()).then(|| values.iter().map(|value| name(*value)).collect())
}

async fn read_list(
    client: &LimitedClient,
    read: &ItemQuery,
) -> Result<Listed<ListedItem>, TrackedItemsError> {
    let Some(project) = read_project(client, &read.project).await? else {
        return Ok(Listed::unknown());
    };
    let repository = project.tracker_repository();
    if repository.is_empty() {
        return Ok(Listed::page(Some(project), Vec::new(), 0));
    }
    let id = &read.project.0;
    let (rows, limit) = match &read.select {
        ItemSelect::One(issue) => {
            let issue = number_bigint("issue", issue.0)?;
            let rows = query(client, sql::ITEM_ONE, &[id, &repository, &issue]).await?;
            (rows, 1)
        }
        ItemSelect::Page {
            filter,
            after,
            limit,
        } => {
            let states: Option<Vec<&str>> = (!filter.states.is_empty())
                .then(|| filter.states.iter().map(String::as_str).collect());
            let kinds = names_or_null(&filter.kinds, NodeKind::as_str);
            let parent = filter
                .parent
                .as_ref()
                .map(|parent| number_bigint("parent", parent.0))
                .transpose()?;
            let updated = after.as_ref().and_then(|after| after.updated_at);
            let issue = after
                .as_ref()
                .map(|after| number_bigint("issue", after.issue.0))
                .transpose()?;
            let rows = query(
                client,
                sql::ITEMS_PAGE,
                &[
                    id,
                    &repository,
                    &states,
                    &filter.open,
                    &kinds,
                    &filter.waiting_on,
                    &filter.waiting,
                    &filter.admitted,
                    &parent,
                    &filter.updated_after,
                    &updated,
                    &issue,
                    &limit_bigint(*limit),
                ],
            )
            .await?;
            (rows, *limit)
        }
    };
    let issues = rows
        .iter()
        .map(|row| get(row, 25))
        .collect::<Result<Vec<i64>, _>>()?;
    let mut outgoing = page_edges(
        client,
        sql::OUTGOING_OF,
        &read.project,
        &repository,
        &issues,
    )
    .await?;
    let mut incoming = if read.incoming {
        page_edges(
            client,
            sql::INCOMING_OF,
            &read.project,
            &repository,
            &issues,
        )
        .await?
    } else {
        BTreeMap::new()
    };
    let mut pulls: BTreeMap<i64, Vec<StoredPull>> = BTreeMap::new();
    for row in query(client, sql::PULLS_OF_ITEMS, &[id, &repository, &issues]).await? {
        let issue: i64 = get(&row, 15)?;
        pulls
            .entry(issue)
            .or_default()
            .push(listed_pull(&row, &read.project)?);
    }
    let listed = rows
        .iter()
        .zip(issues)
        .map(|(row, issue)| {
            let key = key_of(&read.project, repository.clone(), issue)?;
            let out = outgoing.remove(&issue).unwrap_or_default();
            let inc = incoming.remove(&issue).unwrap_or_default();
            let stored = stored_item(
                row,
                &key,
                out.iter()
                    .map(|(_, kind, key, state, depth)| (*kind, key.clone(), *state, *depth)),
                inc.iter().map(|(_, kind, key, _, _)| (*kind, key.clone())),
            )?;
            Ok(ListedItem {
                stored,
                parent: refs_of(&out, EdgeKind::Parent).into_iter().next(),
                children: refs_of(&inc, EdgeKind::Parent),
                blocking: refs_of(&inc, EdgeKind::BlockedBy),
                pulls: pulls.remove(&issue).unwrap_or_default(),
            })
        })
        .collect::<Result<Vec<_>, TrackedItemsError>>()?;
    Ok(Listed::page(Some(project), listed, limit))
}

/// `pulls` of `project`, each with the reference of its linked row, read on `client`.
async fn with_links(
    client: &LimitedClient,
    project: &ProjectId,
    pulls: Vec<StoredPull>,
) -> Result<Vec<ListedPull>, TrackedItemsError> {
    let (repositories, issues): (Vec<&str>, Vec<i64>) = pulls
        .iter()
        .filter_map(|pull| pull.row.item.as_ref())
        .map(|key| Ok((key.repository(), issue_bigint(key)?)))
        .collect::<Result<Vec<_>, TrackedItemsError>>()?
        .into_iter()
        .unzip();
    let mut nodes: BTreeMap<ItemKey, NodeRef> = BTreeMap::new();
    if !issues.is_empty() {
        for row in query(client, sql::NODES_OF, &[&project.0, &repositories, &issues]).await? {
            let key = key_of(project, get(&row, 0)?, get(&row, 1)?)?;
            let node = NodeRef {
                key: key.clone(),
                state: named(ItemState::ALL, ItemState::as_str, get(&row, 2)?, "state")?,
                depth: named(Depth::ALL, Depth::as_str, get(&row, 3)?, "depth")?,
            };
            nodes.insert(key, node);
        }
    }
    Ok(pulls
        .into_iter()
        .map(|stored| ListedPull {
            item: stored
                .row
                .item
                .as_ref()
                .and_then(|key| nodes.get(key).cloned()),
            stored,
        })
        .collect())
}

async fn read_pulls(
    client: &LimitedClient,
    read: &PullQuery,
) -> Result<Listed<ListedPull>, TrackedItemsError> {
    let Some(project) = read_project(client, &read.project).await? else {
        return Ok(Listed::unknown());
    };
    let filter = &read.filter;
    let tracker_repository = project.tracker_repository();
    let repositories: Option<Vec<&str>> = (!filter.repositories.is_empty())
        .then(|| filter.repositories.iter().map(String::as_str).collect());
    let phases = names_or_null(&filter.phases, PullPhase::as_str);
    let item = filter
        .item
        .as_ref()
        .map(|item| number_bigint("item", item.0))
        .transpose()?;
    let after = read.after.as_ref();
    let updated = after.and_then(|after| after.updated_at);
    let repository = after.map(|after| after.repository.as_str());
    let number = after
        .map(|after| number_bigint("pull", after.number.0))
        .transpose()?;
    let rows = query(
        client,
        sql::PULLS_PAGE,
        &[
            &read.project.0,
            &repositories,
            &phases,
            &item,
            &filter.linked,
            &filter.open,
            &filter.updated_after,
            &updated,
            &repository,
            &number,
            &limit_bigint(read.limit),
            &tracker_repository,
        ],
    )
    .await?
    .iter()
    .map(|row| listed_pull(row, &read.project))
    .collect::<Result<Vec<_>, _>>()?;
    let rows = with_links(client, &read.project, rows).await?;
    Ok(Listed::page(Some(project), rows, read.limit))
}

async fn read_pull_listed(
    client: &LimitedClient,
    key: &PullKey,
) -> Result<Listed<ListedPull>, TrackedItemsError> {
    let Some(project) = read_project(client, key.project()).await? else {
        return Ok(Listed::unknown());
    };
    let (id, repository, number) = pull_at(key)?;
    let rows = query(client, sql::PULL_ONE, &[&id, &repository, &number])
        .await?
        .iter()
        .map(|row| stored_pull(row, key))
        .collect::<Result<Vec<_>, _>>()?;
    let rows = with_links(client, key.project(), rows).await?;
    Ok(Listed::page(Some(project), rows, 1))
}

/// The column values of a pull row, from `title` to `phase`, as [`sql::INSERT_PULL`] and
/// [`sql::UPDATE_PULL`] bind them as `$4`–`$20`.
struct PullParams<'a> {
    facts: &'a PullFacts,
    state: &'static str,
    /// The requested reviewers as JSON text, bound as `$9::text::jsonb`.
    requested_reviewers: String,
    approved_by: Vec<&'a str>,
    changes_requested_by: Vec<&'a str>,
    head_item: Option<i64>,
    item_repository: Option<&'a str>,
    item_issue: Option<i64>,
    phase: &'static str,
}

impl<'a> PullParams<'a> {
    fn of(row: &'a PullRow) -> Result<Self, TrackedItemsError> {
        let facts = &row.facts;
        let logins = |logins: &'a [Login]| logins.iter().map(|login| login.0.as_str()).collect();
        Ok(Self {
            facts,
            state: facts.state.as_str(),
            requested_reviewers: serde_json::to_string(&facts.requested_reviewers).map_err(
                |error| TrackedItemsError::Invalid(format!("requested_reviewers: {error}")),
            )?,
            approved_by: logins(&facts.approved_by),
            changes_requested_by: logins(&facts.changes_requested_by),
            head_item: row
                .head_item
                .as_ref()
                .map(|issue| number_bigint("head_item", issue.0))
                .transpose()?,
            item_repository: row.item.as_ref().map(ItemKey::repository),
            item_issue: row.item.as_ref().map(issue_bigint).transpose()?,
            phase: row.phase.as_str(),
        })
    }

    /// The parameters `$4`–`$20`.
    fn columns(&self) -> [&(dyn ToSql + Sync); 17] {
        [
            &self.facts.title,
            &self.facts.head_branch,
            &self.facts.head_sha,
            &self.state,
            &self.facts.draft,
            &self.requested_reviewers,
            &self.facts.requested_teams,
            &self.approved_by,
            &self.changes_requested_by,
            &self.facts.created_at,
            &self.facts.updated_at,
            &self.facts.merged_at,
            &self.facts.closed_at,
            &self.head_item,
            &self.item_repository,
            &self.item_issue,
            &self.phase,
        ]
    }
}

/// The stored version a statement that returns `row_version` gave, or `None` when it matched
/// no row.
fn returned_version(rows: &[Row]) -> Result<Option<RowVersion>, TrackedItemsError> {
    rows.first()
        .map(|row| get(row, 0).map(RowVersion))
        .transpose()
}

/// The column values of `row`, from `depth` to `admitted`, as [`sql::INSERT_ROW`] and
/// [`sql::UPDATE_ROW`] bind them.
struct RowParams<'a> {
    depth: &'static str,
    state: &'static str,
    kind: Option<&'static str>,
    issue_type: Option<&'a str>,
    labels: &'a Vec<String>,
    author: Option<&'a str>,
    author_is_bot: Option<bool>,
    surface: Option<&'static str>,
    owner: Option<&'a str>,
    unread: i32,
    admissible: bool,
    admitted: bool,
    title: Option<&'a str>,
    short_title: Option<&'a str>,
    msw_state: Option<&'a str>,
    /// The assignees as JSON text, bound as `$21::text::jsonb`.
    assignees: Option<String>,
    updated_at: Option<SystemTime>,
    closed_at: Option<SystemTime>,
}

impl<'a> RowParams<'a> {
    fn of(row: &'a ItemRow) -> Result<Self, TrackedItemsError> {
        let provenance = row.provenance.as_ref();
        let tracker = row.tracker.as_ref();
        let assignees = tracker
            .map(|tracker| serde_json::to_string(&tracker.assignees))
            .transpose()
            .map_err(|error| TrackedItemsError::Invalid(format!("assignees: {error}")))?;
        Ok(Self {
            depth: row.depth.as_str(),
            state: row.state.as_str(),
            kind: row.kind.map(NodeKind::as_str),
            issue_type: row.issue_type.as_deref(),
            labels: &row.labels,
            author: provenance.map(|p| p.author.0.as_str()),
            author_is_bot: provenance.map(|p| p.author_is_bot),
            surface: provenance.map(|p| p.surface.as_str()),
            owner: provenance
                .and_then(|p| p.owner.as_ref())
                .map(|o| o.0.as_str()),
            unread: unread_integer(row.unread_blockers)?,
            admissible: row.admissible,
            admitted: row.admitted,
            title: tracker.map(|t| t.title.as_str()),
            short_title: tracker.and_then(|t| t.short_title.as_deref()),
            msw_state: tracker.and_then(|t| t.msw_state.as_deref()),
            assignees,
            updated_at: tracker.and_then(|t| t.updated_at),
            closed_at: tracker.and_then(|t| t.closed_at),
        })
    }
}

/// Reads and writes of the work-item DAG over a [`LockedTx`] the caller holds, so the caller
/// can write the DAG and the job queue in one transaction under one lock.
pub(crate) struct PgTrackedItems<'a> {
    tx: &'a LockedTx,
}

impl<'a> PgTrackedItems<'a> {
    /// The DAG over `tx`.
    pub(crate) fn new(tx: &'a LockedTx) -> Self {
        Self { tx }
    }

    async fn write_in(&self, write: ItemWrite) -> Result<Written, TrackedItemsError> {
        check(&write)?;
        let tx = self.tx;
        let key = write.key.clone();
        let project = key.project().0.as_str();
        let repository = key.repository();
        let issue = issue_bigint(&key)?;
        let at: [&(dyn ToSql + Sync); 3] = [&project, &repository, &issue];
        let mark = write.bookkeeping.inadmissible_since.as_str();
        let msw_state_mark = write.bookkeeping.msw_state_since.as_str();
        let waiting_mark = write.bookkeeping.waiting_since.as_str();
        let judged_with = &write.bookkeeping.judged_with;
        let admitted_permission = write.bookkeeping.admitted_permission.map(permission_name);

        let mut version = match &write.row {
            RowWrite::Insert(row) => {
                let p = RowParams::of(row)?;
                let rows = tx
                    .query(
                        sql::INSERT_ROW,
                        &[
                            &project,
                            &repository,
                            &issue,
                            &p.depth,
                            &p.state,
                            &p.kind,
                            &p.issue_type,
                            p.labels,
                            &p.author,
                            &p.author_is_bot,
                            &p.surface,
                            &p.owner,
                            &p.unread,
                            &p.admissible,
                            &p.admitted,
                            &mark,
                            judged_with,
                            &p.title,
                            &p.short_title,
                            &p.msw_state,
                            &p.assignees,
                            &p.updated_at,
                            &p.closed_at,
                            &msw_state_mark,
                            &waiting_mark,
                            &admitted_permission,
                        ],
                    )
                    .await?;
                Some(returned_version(&rows)?.ok_or(TrackedItemsError::Conflict)?)
            }
            RowWrite::Update(_) | RowWrite::Unchanged | RowWrite::Demote { .. } => {
                let current = tx
                    .query_opt(sql::CURRENT, &at)
                    .await?
                    .ok_or(TrackedItemsError::NotFound)?;
                let depth = named(Depth::ALL, Depth::as_str, get(&current, 0)?, "depth")?;
                let stored = RowVersion(get(&current, 1)?);
                let expected = write.expected.ok_or(TrackedItemsError::Conflict)?;
                if stored != expected {
                    return Err(TrackedItemsError::Conflict);
                }
                check_against(&write, depth)?;
                let rows = match &write.row {
                    RowWrite::Update(row) => {
                        let p = RowParams::of(row)?;
                        tx.query(
                            sql::UPDATE_ROW,
                            &[
                                &project,
                                &repository,
                                &issue,
                                &p.depth,
                                &p.state,
                                &p.kind,
                                &p.issue_type,
                                p.labels,
                                &p.author,
                                &p.author_is_bot,
                                &p.surface,
                                &p.owner,
                                &p.unread,
                                &p.admissible,
                                &p.admitted,
                                &mark,
                                judged_with,
                                &p.title,
                                &p.short_title,
                                &p.msw_state,
                                &p.assignees,
                                &p.updated_at,
                                &p.closed_at,
                                &msw_state_mark,
                                &waiting_mark,
                                &admitted_permission,
                                &expected.0,
                            ],
                        )
                        .await?
                    }
                    // A write of the edges raises the version; a write that changes nothing
                    // only stamps the row.
                    RowWrite::Unchanged => {
                        let statement = if write.edges.is_some() {
                            sql::BUMP
                        } else {
                            sql::STAMP
                        };
                        tx.query(
                            statement,
                            &[
                                &project,
                                &repository,
                                &issue,
                                &expected.0,
                                judged_with,
                                &admitted_permission,
                            ],
                        )
                        .await?
                    }
                    // A demotion writes the row below, once its edges are gone.
                    _ => return self.demote_in(&write, stored).await,
                };
                Some(returned_version(&rows)?.ok_or(TrackedItemsError::Conflict)?)
            }
        };

        let mut written = Written::default();
        if super::written_row(&write).is_some_and(|row| row.depth == Depth::Full) {
            written.linked = pull_keys(key.project(), tx.query(sql::LINK_PULLS, &at).await?)?;
        }

        let mut candidates = Vec::new();
        if let Some(edges) = &write.edges {
            candidates = self.take_outgoing(&at).await?;
            for edge in edges {
                let to_repository = edge.to.repository();
                let to_issue = issue_bigint(&edge.to)?;
                let state = write
                    .stub_states
                    .get(&edge.to)
                    .copied()
                    .unwrap_or(ItemState::Unknown)
                    .as_str();
                let created = tx
                    .query(
                        sql::INSERT_STUB,
                        &[&project, &to_repository, &to_issue, &state],
                    )
                    .await?;
                if !created.is_empty() {
                    written.created.insert(edge.to.clone());
                }
                tx.execute(
                    sql::INSERT_EDGE,
                    &[
                        &project,
                        &edge.kind.as_str(),
                        &repository,
                        &issue,
                        &to_repository,
                        &to_issue,
                    ],
                )
                .await?;
            }
        }
        candidates.push((repository.to_owned(), issue));
        written.deleted = self.delete_orphans(key.project(), candidates).await?;
        if written.deleted.contains(&key) {
            version = None;
        }
        written.version = version;
        Ok(written)
    }

    /// Demotes the row of `write`, at version `stored`: its outgoing edges go, and it becomes a
    /// stub when an edge still points at it, and is deleted otherwise. Stubs left with no edge
    /// pointing at them are deleted too.
    async fn demote_in(
        &self,
        write: &ItemWrite,
        stored: RowVersion,
    ) -> Result<Written, TrackedItemsError> {
        let RowWrite::Demote { state } = write.row else {
            return Err(TrackedItemsError::Invalid("not a demotion".to_owned()));
        };
        let tx = self.tx;
        let key = &write.key;
        let project = key.project().0.as_str();
        let repository = key.repository();
        let issue = issue_bigint(key)?;
        let at: [&(dyn ToSql + Sync); 3] = [&project, &repository, &issue];
        let mut written = Written {
            unlinked: pull_keys(key.project(), tx.query(sql::UNLINK_PULLS, &at).await?)?,
            ..Written::default()
        };
        let candidates = self.take_outgoing(&at).await?;
        let pointed_at: bool = get(&tx.query_one(sql::POINTED_AT, &at).await?, 0)?;
        if pointed_at {
            let rows = tx
                .query(
                    sql::DEMOTE,
                    &[&project, &repository, &issue, &state.as_str()],
                )
                .await?;
            written.version = Some(returned_version(&rows)?.unwrap_or(stored.next()));
        } else {
            tx.execute(sql::DELETE_ROW, &at).await?;
            written.deleted.insert(key.clone());
        }
        let orphans = self.delete_orphans(key.project(), candidates).await?;
        written.deleted.extend(orphans);
        Ok(written)
    }

    async fn write_pull_in(&self, write: PullWrite) -> Result<RowVersion, TrackedItemsError> {
        check_pull(&write)?;
        let tx = self.tx;
        if let Some(item) = written_pull(&write).and_then(|row| row.item.as_ref()) {
            let (project, repository, issue) = (
                item.project().0.as_str(),
                item.repository(),
                issue_bigint(item)?,
            );
            let full = match tx
                .query_opt(sql::CURRENT, &[&project, &repository, &issue])
                .await?
            {
                Some(current) => {
                    named(Depth::ALL, Depth::as_str, get(&current, 0)?, "depth")? == Depth::Full
                }
                None => false,
            };
            if !full {
                return Err(TrackedItemsError::Invalid(
                    "a pull row links only to a full row".to_owned(),
                ));
            }
        }
        let (project, repository, number) = pull_at(&write.key)?;
        let phase_since = write.phase_since.as_str();
        let ready_at = write.ready_at.as_str();
        let rows = match &write.row {
            PullRowWrite::Insert(row) => {
                let p = PullParams::of(row)?;
                let mut params: Vec<&(dyn ToSql + Sync)> = vec![&project, &repository, &number];
                params.extend(p.columns());
                params.push(&ready_at);
                let rows = tx.query(sql::INSERT_PULL, &params).await?;
                return returned_version(&rows)?.ok_or(TrackedItemsError::Conflict);
            }
            PullRowWrite::Update(row) => {
                let p = PullParams::of(row)?;
                let expected = write.expected.map(|version| version.0);
                let mut params: Vec<&(dyn ToSql + Sync)> = vec![&project, &repository, &number];
                params.extend(p.columns());
                params.extend([&phase_since as &(dyn ToSql + Sync), &ready_at, &expected]);
                tx.query(sql::UPDATE_PULL, &params).await?
            }
            PullRowWrite::Unchanged => {
                let expected = write.expected.map(|version| version.0);
                tx.query(
                    sql::STAMP_PULL,
                    &[&project, &repository, &number, &expected],
                )
                .await?
            }
        };
        match returned_version(&rows)? {
            Some(version) => Ok(version),
            None if read_pull(tx.client(), &write.key).await?.is_some() => {
                Err(TrackedItemsError::Conflict)
            }
            None => Err(TrackedItemsError::NotFound),
        }
    }

    /// The keys of the pull rows of `project` linked to `issue` whose number is `number`, by
    /// repository in byte order.
    #[cfg_attr(
        not(all(test, feature = "pg-tests")),
        expect(dead_code, reason = "only the tests call the writer until #1253 lands")
    )]
    pub(crate) async fn linked_pulls(
        &self,
        project: &ProjectId,
        issue: &IssueNumber,
        number: PrNumber,
    ) -> Result<Vec<PullKey>, TrackedItemsError> {
        let issue = number_bigint("issue", issue.0)?;
        let number = number_bigint("pull", number.0)?;
        let rows = self
            .tx
            .query(sql::PULLS_LINKED_TO_ITEM, &[&project.0, &issue, &number])
            .await?;
        Ok(pull_keys(project, rows)?.into_iter().collect())
    }

    async fn delete_pull_in(&self, key: &PullKey) -> Result<bool, TrackedItemsError> {
        let (project, repository, number) = pull_at(key)?;
        let rows = self
            .tx
            .query(sql::DELETE_PULL, &[&project, &repository, &number])
            .await?;
        Ok(!rows.is_empty())
    }

    async fn add_sources_in(
        &self,
        key: &ItemKey,
        sources: &BTreeSet<SourceItem>,
    ) -> Result<u64, TrackedItemsError> {
        check_sources(key, sources)?;
        let project = key.project().0.as_str();
        let repository = key.repository();
        let issue = issue_bigint(key)?;
        let current = self
            .tx
            .query_opt(sql::CURRENT, &[&project, &repository, &issue])
            .await?
            .ok_or(TrackedItemsError::NotFound)?;
        check_sources_depth(named(
            Depth::ALL,
            Depth::as_str,
            get(&current, 0)?,
            "depth",
        )?)?;
        let repositories: Vec<&str> = sources.iter().map(SourceItem::repository).collect();
        let issues = sources
            .iter()
            .map(|source| number_bigint("source issue", source.issue().0))
            .collect::<Result<Vec<i64>, _>>()?;
        let rows = self
            .tx
            .query(
                sql::INSERT_SOURCES,
                &[&project, &repository, &issue, &repositories, &issues],
            )
            .await?;
        Ok(u64::try_from(rows.len()).unwrap_or(u64::MAX))
    }

    async fn sources_in(&self, key: &ItemKey) -> Result<BTreeSet<SourceItem>, TrackedItemsError> {
        let project = key.project().0.as_str();
        let repository = key.repository();
        let issue = issue_bigint(key)?;
        self.tx
            .query(sql::SOURCES_OF, &[&project, &repository, &issue])
            .await?
            .iter()
            .map(|row| {
                let repository: String = get(row, 0)?;
                Ok(SourceItem::new(&repository, issue_number(get(row, 1)?)?))
            })
            .collect()
    }

    /// Deletes the outgoing edges of the key `at` and gives their targets.
    async fn take_outgoing(
        &self,
        at: &[&(dyn ToSql + Sync); 3],
    ) -> Result<Vec<(String, i64)>, TrackedItemsError> {
        self.tx
            .query(sql::DELETE_OUTGOING, at)
            .await?
            .iter()
            .map(|row| Ok((get(row, 0)?, get(row, 1)?)))
            .collect()
    }

    /// Deletes every stub of `project` among `candidates` that no edge points at, and gives
    /// their keys.
    async fn delete_orphans(
        &self,
        project: &ProjectId,
        candidates: Vec<(String, i64)>,
    ) -> Result<BTreeSet<ItemKey>, TrackedItemsError> {
        let (repositories, issues): (Vec<String>, Vec<i64>) = candidates.into_iter().unzip();
        self.tx
            .query(sql::DELETE_ORPHANS, &[&project.0, &repositories, &issues])
            .await?
            .iter()
            .map(|row| key_of(project, get(row, 0)?, get(row, 1)?))
            .collect()
    }
}

impl TrackedItems for PgTrackedItems<'_> {
    async fn item(&mut self, key: &ItemKey) -> Result<Option<StoredItem>, TrackedItemsError> {
        read_item(self.tx.client(), key).await
    }

    async fn open_blockers(&mut self, key: &ItemKey) -> Result<Option<u64>, TrackedItemsError> {
        Ok(read_item(self.tx.client(), key)
            .await?
            .map(|stored| open_blockers_of(&stored.item)))
    }

    async fn write(&mut self, write: ItemWrite) -> Result<Written, TrackedItemsError> {
        self.write_in(write).await
    }

    async fn pull(&mut self, key: &PullKey) -> Result<Option<StoredPull>, TrackedItemsError> {
        read_pull(self.tx.client(), key).await
    }

    async fn write_pull(&mut self, write: PullWrite) -> Result<RowVersion, TrackedItemsError> {
        self.write_pull_in(write).await
    }

    async fn delete_pull(&mut self, key: &PullKey) -> Result<bool, TrackedItemsError> {
        self.delete_pull_in(key).await
    }

    async fn append_events(
        &mut self,
        events: Vec<WatchEvent>,
        at: SystemTime,
    ) -> Result<(), TrackedItemsError> {
        for event in events {
            append_locked(self.tx.client(), event, Vec::new(), None, at)
                .await
                .map_err(watch_error)?;
        }
        Ok(())
    }

    async fn add_sources(
        &mut self,
        key: &ItemKey,
        sources: &BTreeSet<SourceItem>,
    ) -> Result<u64, TrackedItemsError> {
        self.add_sources_in(key, sources).await
    }

    async fn sources(&mut self, key: &ItemKey) -> Result<BTreeSet<SourceItem>, TrackedItemsError> {
        self.sources_in(key).await
    }
}

/// A watch log error of an append in a locked transaction as a [`TrackedItemsError`].
fn watch_error(error: PgWatchLogError) -> TrackedItemsError {
    match error {
        PgWatchLogError::Lock(error) => TrackedItemsError::Lock(error),
        PgWatchLogError::Postgres(error) => TrackedItemsError::Postgres(error),
        PgWatchLogError::Pool(error) => TrackedItemsError::Pool(error),
        PgWatchLogError::Unanswered(error) => TrackedItemsError::Unanswered(error),
        PgWatchLogError::Watch(error) => TrackedItemsError::OutOfRange(error.to_string()),
        error => TrackedItemsError::Invalid(error.to_string()),
    }
}

/// The work-item DAG in Postgres, taking a connection from its pool for each transaction or
/// lock-free read. Any number of plane instances can share it: its writes are serialised by
/// `JOB_QUEUE_LOCK_KEY`.
#[derive(Clone)]
pub struct PgItemDag {
    pool: Pool,
    bounds: LockBounds,
}

impl std::fmt::Debug for PgItemDag {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgItemDag")
            .field("pool", &self.pool.status())
            .field("lock_wait_ms", &self.bounds.lock_wait())
            .field("idle_ms", &self.bounds.idle())
            .field("lock_report", &self.bounds.report().is_some())
            .finish()
    }
}

impl PgItemDag {
    /// The DAG on `pool`, whose database holds the DAG's tables, with the job queue's default
    /// lock wait and idle limit.
    pub fn new(pool: Pool) -> Self {
        Self {
            pool,
            bounds: LockBounds::default(),
        }
    }

    /// The DAG on `pool` under `bounds`.
    pub(crate) fn with_bounds(pool: Pool, bounds: LockBounds) -> Self {
        Self { pool, bounds }
    }

    /// The DAG with a lock wait of `lock_wait` and an idle limit of `idle`, each rounded up to
    /// whole milliseconds, at least 1 and at most `i32::MAX`, keeping any lock report.
    #[must_use]
    pub fn with_lock_bounds(self, lock_wait: Duration, idle: Duration) -> Self {
        Self {
            bounds: self.bounds.with_limits(lock_wait, idle),
            ..self
        }
    }

    /// The DAG reporting the lock wait of each of its locked transactions to `report`, which
    /// runs under the lock and must not block.
    #[must_use]
    pub fn with_lock_report(self, report: LockReport) -> Self {
        Self {
            bounds: self.bounds.with_report(report),
            ..self
        }
    }

    /// The stored row of `key`, read in a snapshot of its own without the lock.
    async fn snapshot_item(&self, key: &ItemKey) -> Result<Option<StoredItem>, TrackedItemsError> {
        let snapshot = Snapshot::begin(&self.pool, &self.bounds).await?;
        let result = read_item(snapshot.client(), key).await;
        snapshot.end(result).await
    }
}

/// A locked transaction of a [`PgItemDag`], owning its [`LockedTx`]. A database error poisons
/// it: its [`commit`](LockedItems::commit) then rolls back and gives
/// [`TrackedItemsError::Aborted`].
pub struct PgLockedItems {
    tx: LockedTx,
    poisoned: bool,
}

impl std::fmt::Debug for PgLockedItems {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PgLockedItems")
            .field("poisoned", &self.poisoned)
            .finish_non_exhaustive()
    }
}

impl PgLockedItems {
    /// `result`, marking the transaction poisoned when it is an error that aborts it.
    fn noted<T>(&mut self, result: Result<T, TrackedItemsError>) -> Result<T, TrackedItemsError> {
        if let Err(error) = &result
            && error.poisons()
        {
            self.poisoned = true;
        }
        result
    }
}

impl TrackedItems for PgLockedItems {
    async fn item(&mut self, key: &ItemKey) -> Result<Option<StoredItem>, TrackedItemsError> {
        let result = PgTrackedItems::new(&self.tx).item(key).await;
        self.noted(result)
    }

    async fn open_blockers(&mut self, key: &ItemKey) -> Result<Option<u64>, TrackedItemsError> {
        let result = PgTrackedItems::new(&self.tx).open_blockers(key).await;
        self.noted(result)
    }

    async fn write(&mut self, write: ItemWrite) -> Result<Written, TrackedItemsError> {
        let result = PgTrackedItems::new(&self.tx).write(write).await;
        self.noted(result)
    }

    async fn pull(&mut self, key: &PullKey) -> Result<Option<StoredPull>, TrackedItemsError> {
        let result = PgTrackedItems::new(&self.tx).pull(key).await;
        self.noted(result)
    }

    async fn write_pull(&mut self, write: PullWrite) -> Result<RowVersion, TrackedItemsError> {
        let result = PgTrackedItems::new(&self.tx).write_pull(write).await;
        self.noted(result)
    }

    async fn delete_pull(&mut self, key: &PullKey) -> Result<bool, TrackedItemsError> {
        let result = PgTrackedItems::new(&self.tx).delete_pull(key).await;
        self.noted(result)
    }

    async fn append_events(
        &mut self,
        events: Vec<WatchEvent>,
        at: SystemTime,
    ) -> Result<(), TrackedItemsError> {
        let result = PgTrackedItems::new(&self.tx)
            .append_events(events, at)
            .await;
        self.noted(result)
    }

    async fn add_sources(
        &mut self,
        key: &ItemKey,
        sources: &BTreeSet<SourceItem>,
    ) -> Result<u64, TrackedItemsError> {
        let result = PgTrackedItems::new(&self.tx)
            .add_sources(key, sources)
            .await;
        self.noted(result)
    }

    async fn sources(&mut self, key: &ItemKey) -> Result<BTreeSet<SourceItem>, TrackedItemsError> {
        let result = PgTrackedItems::new(&self.tx).sources(key).await;
        self.noted(result)
    }
}

impl LockedItems for PgLockedItems {
    async fn commit(self) -> Result<(), TrackedItemsError> {
        if self.poisoned {
            // A failed rollback leaves the transaction open, and its drop closes the
            // connection, which rolls back too.
            let _ = self.tx.rollback().await;
            return Err(TrackedItemsError::Aborted);
        }
        Ok(self.tx.commit().await?)
    }

    async fn rollback(self) -> Result<(), TrackedItemsError> {
        Ok(self.tx.rollback().await?)
    }
}

impl ItemDag for PgItemDag {
    type Locked = PgLockedItems;

    async fn begin(&self) -> Result<PgLockedItems, TrackedItemsError> {
        Ok(PgLockedItems {
            tx: LockedTx::begin(&self.pool, &self.bounds).await?,
            poisoned: false,
        })
    }

    async fn item(&self, key: &ItemKey) -> Result<Option<StoredItem>, TrackedItemsError> {
        self.snapshot_item(key).await
    }

    async fn open_blockers(&self, key: &ItemKey) -> Result<Option<u64>, TrackedItemsError> {
        Ok(self
            .snapshot_item(key)
            .await?
            .map(|stored| open_blockers_of(&stored.item)))
    }

    async fn active_set(&self, project: &ProjectId) -> Result<Vec<ActiveItem>, TrackedItemsError> {
        let snapshot = Snapshot::begin(&self.pool, &self.bounds).await?;
        let result = read_active_set(snapshot.client(), project).await;
        snapshot.end(result).await
    }

    async fn pull_stamps(&self, project: &ProjectId) -> Result<Vec<PullStamp>, TrackedItemsError> {
        let snapshot = Snapshot::begin(&self.pool, &self.bounds).await?;
        let result = read_pull_stamps(snapshot.client(), project).await;
        snapshot.end(result).await
    }

    async fn projects(
        &self,
        query: &ProjectQuery,
    ) -> Result<Listed<ProjectView>, TrackedItemsError> {
        let snapshot = Snapshot::begin(&self.pool, &self.bounds).await?;
        let result = read_projects(snapshot.client(), query).await;
        snapshot.end(result).await
    }

    async fn list(&self, query: &ItemQuery) -> Result<Listed<ListedItem>, TrackedItemsError> {
        let snapshot = Snapshot::begin(&self.pool, &self.bounds).await?;
        let result = read_list(snapshot.client(), query).await;
        snapshot.end(result).await
    }

    async fn pulls(&self, query: &PullQuery) -> Result<Listed<ListedPull>, TrackedItemsError> {
        let snapshot = Snapshot::begin(&self.pool, &self.bounds).await?;
        let result = read_pulls(snapshot.client(), query).await;
        snapshot.end(result).await
    }

    async fn pull(&self, key: &PullKey) -> Result<Listed<ListedPull>, TrackedItemsError> {
        let snapshot = Snapshot::begin(&self.pool, &self.bounds).await?;
        let result = read_pull_listed(snapshot.client(), key).await;
        snapshot.end(result).await
    }
}

#[cfg(test)]
mod tests {
    use super::{issue_number, named};
    use mintswarm_domain::item_dag::{Depth, NodeKind};

    #[test]
    fn kinds_read_back() {
        for kind in NodeKind::ALL {
            assert_eq!(
                named(NodeKind::ALL, NodeKind::as_str, kind.as_str(), "kind").ok(),
                Some(*kind)
            );
        }
        assert!(named(NodeKind::ALL, NodeKind::as_str, "triage", "kind").is_err());
    }

    #[test]
    fn stored_values_out_of_range_are_errors() {
        assert!(issue_number(-1).is_err());
        assert!(named(Depth::ALL, Depth::as_str, "deep", "depth").is_err());
        assert_eq!(
            named(Depth::ALL, Depth::as_str, "stub", "depth").ok(),
            Some(Depth::Stub)
        );
    }
}
