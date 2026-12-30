//! The recompute of a project's accepted states: [`compute`] gives the rows' next state from the
//! ownership reads, and [`recompute`] writes it under the project's advisory lock.

use std::collections::HashMap;

use deadpool_postgres::Pool;
use mintswarm_domain::auth::{
    AcceptancePolicy, AcceptedBranch, AcceptedState, Advance, BranchCommit, OwnershipChanges,
    advance,
};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::tracker::Login;
use mintswarm_github::{CompareStatus, RangeCommit};

use super::{
    CommitFacts, DefaultNames, OwnershipReads, Placement, PlacementReads, Unavailable, owners_at,
};
use crate::auth_store::{AuthStoreError, accepted};
use crate::availability::ownership::CONFIG_PATH;
use crate::ext::PgTx;

/// The most commits a recompute walks after an accepted commit or a base, the commits one
/// comparison lists; more is an unavailable read.
pub const MAX_RANGE_COMMITS: u64 = 250;

/// How many times [`recompute`] computes when other writers keep changing the rows.
pub const RECOMPUTE_ATTEMPTS: usize = 3;

/// A project's two accepted-state rows.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Rows {
    pub default: Option<AcceptedState>,
    pub settings: Option<AcceptedState>,
}

/// What [`recompute`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Recomputed {
    /// It wrote a row, or removed one.
    Moved,
    /// The rows stay as they were.
    Unchanged,
}

/// Why [`recompute`] wrote nothing.
#[derive(Debug, thiserror::Error)]
pub enum RecomputeError {
    /// An ownership read is unavailable; every row stays where it is.
    #[error(transparent)]
    Unavailable(Unavailable),
    /// The store failed.
    #[error("the accepted states could not be read or written")]
    Store(#[source] AuthStoreError),
    /// Other writers changed the rows on each of the [`RECOMPUTE_ATTEMPTS`] tries.
    #[error("the accepted states kept changing while they were recomputed")]
    Contended,
}

impl From<AuthStoreError> for RecomputeError {
    fn from(error: AuthStoreError) -> Self {
        Self::Store(error)
    }
}

impl From<crate::ext::PgTxError> for RecomputeError {
    fn from(error: crate::ext::PgTxError) -> Self {
        Self::Store(AuthStoreError::Tx(error))
    }
}

/// Recomputes `placement`'s accepted states over `reads`, under `policy`, the
/// `installation.ownership` policy when it is set: it reads the rows, computes them with
/// [`compute`], and when they change writes them in one transaction that holds the project's
/// advisory lock and finds the rows still as they were read. Otherwise it computes again, at
/// most [`RECOMPUTE_ATTEMPTS`] times. It keeps the default branch's name in `names`.
///
/// # Errors
///
/// [`RecomputeError`], with no row changed.
pub async fn recompute(
    pool: &Pool,
    reads: &PlacementReads,
    placement: &Placement,
    policy: Option<AcceptancePolicy>,
    names: &DefaultNames,
) -> Result<Recomputed, RecomputeError> {
    let project = &placement.project;
    for _ in 0..RECOMPUTE_ATTEMPTS {
        let tx = PgTx::begin(pool).await?;
        let stored = rows(&tx, placement).await?;
        tx.commit().await?;
        let computed = compute(&stored, reads, placement, policy, names)
            .await
            .map_err(RecomputeError::Unavailable)?;
        if computed == stored {
            return Ok(Recomputed::Unchanged);
        }
        let tx = PgTx::begin(pool).await?;
        accepted::lock(&tx, project).await?;
        if rows(&tx, placement).await? != stored {
            tx.rollback().await?;
            continue;
        }
        for (branch, old, new) in [
            (AcceptedBranch::Default, &stored.default, &computed.default),
            (
                AcceptedBranch::Settings,
                &stored.settings,
                &computed.settings,
            ),
        ] {
            match new {
                Some(state) if old.as_ref() != Some(state) => accepted::upsert(&tx, state).await?,
                Some(_) => {}
                None if old.is_some() => {
                    accepted::remove(&tx, project, branch).await?;
                }
                None => {}
            }
        }
        tx.commit().await?;
        return Ok(Recomputed::Moved);
    }
    Err(RecomputeError::Contended)
}

/// The project's two rows, in `tx`.
async fn rows(tx: &PgTx, placement: &Placement) -> Result<Rows, AuthStoreError> {
    let project = &placement.project;
    Ok(Rows {
        default: accepted::find(tx, project, AcceptedBranch::Default).await?,
        settings: accepted::find(tx, project, AcceptedBranch::Settings).await?,
    })
}

/// The next state of `stored`, `placement`'s rows, from `reads`, under `policy` when it is set
/// and otherwise each row's own; the default branch's name is kept in `names`.
///
/// Without a default row nothing is read and nothing changes. The default row follows the
/// default branch; a settings location on the default branch has no row, and a separate one is
/// computed from the new default row as the module docs describe.
///
/// # Errors
///
/// [`Unavailable`] when a read fails, the default branch has no head, a comparison of a known
/// commit is refused, or more than [`MAX_RANGE_COMMITS`] commits would be walked.
pub async fn compute(
    stored: &Rows,
    reads: &PlacementReads,
    placement: &Placement,
    policy: Option<AcceptancePolicy>,
    names: &DefaultNames,
) -> Result<Rows, Unavailable> {
    let Some(default_row) = &stored.default else {
        return Ok(stored.clone());
    };
    let name = reads.default.default_name().await?;
    names.set(&placement.project, name.clone());
    let head = reads
        .default
        .branch_head(&name)
        .await?
        .ok_or_else(|| Unavailable {
            read: "branch_head",
            error: "the default branch has no head".to_owned(),
        })?;
    let owners = Owners::default_branch(&*reads.default, &default_row.commit);
    let default = follow(
        default_row,
        &head,
        &*reads.default,
        policy.unwrap_or(default_row.policy),
        owners,
    )
    .await?;
    let settings = if placement.settings_on_default_branch(&name) {
        None
    } else {
        settings(stored.settings.as_ref(), &default, reads, placement, policy).await?
    };
    Ok(Rows {
        default: Some(default),
        settings,
    })
}

/// The owners that the CODEOWNERS file at a commit names for a path, read through a
/// repository's reads only when they are needed.
struct Named<'a> {
    reads: &'a dyn OwnershipReads,
    path: String,
    at: RevId,
    read: Option<Vec<Login>>,
}

impl<'a> Named<'a> {
    fn new(reads: &'a dyn OwnershipReads, path: &str, at: &RevId) -> Self {
        Self {
            reads,
            path: path.to_owned(),
            at: at.clone(),
            read: None,
        }
    }

    /// The owners, read the first time they are needed.
    async fn get(&mut self) -> Result<Vec<Login>, Unavailable> {
        if let Some(owners) = &self.read {
            return Ok(owners.clone());
        }
        let owners = owners_at(self.reads, &self.at, &self.path).await?;
        self.read = Some(owners.clone());
        Ok(owners)
    }
}

/// The config owners the rule judges a commit with: those that the branch's own CODEOWNERS rule
/// names for its path under the state before the commit, and, for a separate settings location
/// whose rule names no owner with write access, the default branch's config owners at its
/// accepted commit.
struct Owners<'a> {
    own: Named<'a>,
    fallback: Option<Named<'a>>,
}

impl<'a> Owners<'a> {
    /// The default branch's config owners, from the state `at`.
    fn default_branch(reads: &'a dyn OwnershipReads, at: &RevId) -> Self {
        Self {
            own: Named::new(reads, CONFIG_PATH, at),
            fallback: None,
        }
    }

    /// A separate settings location's config owners, from the state `at`, read through `own`
    /// for `path`, falling back to those of `default`, the default branch's accepted state, read
    /// through `default_reads`.
    fn settings(
        own: &'a dyn OwnershipReads,
        path: &str,
        at: &RevId,
        default_reads: &'a dyn OwnershipReads,
        default: &RevId,
    ) -> Self {
        Self {
            own: Named::new(own, path, at),
            fallback: Some(Named::new(default_reads, CONFIG_PATH, default)),
        }
    }

    /// The owners, read the first time they are needed.
    async fn get(&mut self) -> Result<Vec<Login>, Unavailable> {
        let owners = self.own.get().await?;
        match &mut self.fallback {
            Some(fallback) if owners.is_empty() => fallback.get().await,
            _ => Ok(owners),
        }
    }

    /// The owners after a counted CODEOWNERS change: the own rule read again at `state`.
    fn moved_to(&mut self, state: &RevId) {
        self.own.at = state.clone();
        self.own.read = None;
    }
}

/// `row` moved toward `head`, its branch's head, under `policy`, in the repository of `reads`,
/// with `owners` the config owners at its commit.
async fn follow(
    row: &AcceptedState,
    head: &RevId,
    reads: &dyn OwnershipReads,
    policy: AcceptancePolicy,
    owners: Owners<'_>,
) -> Result<AcceptedState, Unavailable> {
    if policy.changes == OwnershipChanges::Github {
        return Ok(AcceptedState {
            commit: head.clone(),
            policy,
            drift: None,
            ..row.clone()
        });
    }
    if row.drift.is_some() {
        return Ok(row.clone());
    }
    let rewrite = || AcceptedState {
        drift: Some(head.clone()),
        ..row.clone()
    };
    let Some(range) = reads.compare(&row.commit, head).await? else {
        return Ok(rewrite());
    };
    match range.status {
        CompareStatus::Identical => Ok(row.clone()),
        CompareStatus::Behind | CompareStatus::Diverged => Ok(rewrite()),
        CompareStatus::Ahead => {
            capped(range.total_commits, "compare")?;
            let listed = reads.range_commits(&row.commit, head).await?;
            let chain = first_parent_chain(head, &listed)
                .into_iter()
                .map(|commit| (commit, None))
                .collect();
            let moved = walk(&row.commit, chain, row.branch, policy, reads, owners).await?;
            Ok(moved_to(row, moved, policy))
        }
    }
}

/// `row` after `moved`: at its commit, under `policy` when the commit moved, with its drift.
fn moved_to(row: &AcceptedState, moved: Advance, policy: AcceptancePolicy) -> AcceptedState {
    let policy = if moved.commit == row.commit {
        row.policy
    } else {
        policy
    };
    AcceptedState {
        commit: moved.commit,
        policy,
        drift: moved.drift,
        ..row.clone()
    }
}

/// The separate settings location's next row, from the new `default` row.
async fn settings(
    stored: Option<&AcceptedState>,
    default: &AcceptedState,
    reads: &PlacementReads,
    placement: &Placement,
    policy: Option<AcceptancePolicy>,
) -> Result<Option<AcceptedState>, Unavailable> {
    let own = &*reads.settings;
    if !placement.settings_in_default_repository() {
        // A 404 on the branch means a missing branch only once the repository answered.
        own.default_name().await?;
    }
    let Some(head) = own.branch_head(&placement.settings.git_ref).await? else {
        return Ok(None);
    };
    let path = placement.settings_path();
    let owners = |at: &RevId| Owners::settings(own, &path, at, &*reads.default, &default.commit);
    if let Some(row) = stored {
        let owners = owners(&row.commit);
        let policy = policy.unwrap_or(row.policy);
        return follow(row, &head, own, policy, owners).await.map(Some);
    }
    let policy = policy.unwrap_or(default.policy);
    let fresh = |commit: RevId, drift: Option<RevId>| AcceptedState {
        project: placement.project.clone(),
        branch: AcceptedBranch::Settings,
        commit,
        origin: default.origin.clone(),
        policy,
        drift,
    };
    if policy.changes == OwnershipChanges::Github {
        return Ok(Some(fresh(head, None)));
    }
    let Some((base, chain)) = settings_base(default, &head, own, placement).await? else {
        return Ok(None);
    };
    let empty = chain.is_empty();
    let moved = walk(
        &base,
        chain,
        AcceptedBranch::Settings,
        policy,
        own,
        owners(&base),
    )
    .await?;
    if !empty && moved.drift.is_some() && moved.commit == base {
        // The first change after the base does not count: no accepted head.
        return Ok(None);
    }
    Ok(Some(fresh(moved.commit, moved.drift)))
}

/// A new settings branch's base, and the commits after it on its first-parent line, oldest
/// first, each with what is already read of it.
type Walk = (RevId, Vec<(RevId, Option<CommitFacts>)>);

/// The base of a settings branch at `head` with no row yet, read through `own`, its repository's
/// reads, and the commits after it on its first-parent line. In the default repository, a
/// comparison with the default row's accepted commit that the head descends from, or that
/// contains it, gives the fork point; with no shared history, as for an orphan or a location in
/// another repository, the base is the root commit, which must hold the empty tree.
async fn settings_base(
    default: &AcceptedState,
    head: &RevId,
    own: &dyn OwnershipReads,
    placement: &Placement,
) -> Result<Option<Walk>, Unavailable> {
    if placement.settings_in_default_repository()
        && let Some(range) = own.compare(&default.commit, head).await?
    {
        if matches!(
            range.status,
            CompareStatus::Identical | CompareStatus::Behind
        ) {
            // The accepted default commit holds the head: no commit follows the base.
            return Ok(Some((head.clone(), Vec::new())));
        }
        capped(range.total_commits, "compare")?;
        let listed = own.range_commits(&default.commit, head).await?;
        let mut chain = first_parent_chain(head, &listed);
        let Some(first) = chain.first() else {
            return Ok(Some((head.clone(), Vec::new())));
        };
        let fork = listed
            .iter()
            .find(|listed| listed.commit == *first)
            .and_then(|listed| listed.parents.first().cloned());
        let base = match fork {
            Some(fork) => fork,
            // The first-parent line ends at a root the accepted commit does not hold.
            None => {
                let root = chain.remove(0);
                if !own.commit(&root).await?.empty_tree {
                    return Ok(None);
                }
                root
            }
        };
        return Ok(Some((
            base,
            chain.into_iter().map(|commit| (commit, None)).collect(),
        )));
    }
    let mut chain = Vec::new();
    let mut at = head.clone();
    loop {
        let facts = own.commit(&at).await?;
        match facts.first_parent.clone() {
            Some(parent) => {
                chain.push((at, Some(facts)));
                capped(chain.len() as u64, "commit")?;
                at = parent;
            }
            None if facts.empty_tree => break,
            // A root that holds files never counts.
            None => return Ok(None),
        }
    }
    chain.reverse();
    Ok(Some((at, chain)))
}

/// Refuses `count` commits to walk when they are more than [`MAX_RANGE_COMMITS`], as the
/// unavailable `read`.
fn capped(count: u64, read: &'static str) -> Result<(), Unavailable> {
    if count > MAX_RANGE_COMMITS {
        return Err(Unavailable {
            read,
            error: format!("more than {MAX_RANGE_COMMITS} commits to walk"),
        });
    }
    Ok(())
}

/// The commits of `head`'s first-parent line that `listed` holds, oldest first: the walk stops
/// at the first commit outside it, the base or the fork point.
fn first_parent_chain(head: &RevId, listed: &[RangeCommit]) -> Vec<RevId> {
    let parents: HashMap<&RevId, Option<&RevId>> = listed
        .iter()
        .map(|listed| (&listed.commit, listed.parents.first()))
        .collect();
    let mut chain = Vec::new();
    let mut at = Some(head);
    while let Some(commit) = at
        && let Some(parent) = parents.get(commit)
        && chain.len() < listed.len()
    {
        chain.push(commit.clone());
        at = *parent;
    }
    chain.reverse();
    chain
}

/// Folds `chain`, the commits after `start`, oldest first, into `branch`'s state with
/// [`advance`] one commit at a time, under `policy`, reading each commit and its merged change
/// through `reads`. `owners` are the config owners before the first commit; after a counted
/// CODEOWNERS change the branch's own rule is read again at that commit. It stops at the first
/// commit that does not count.
async fn walk(
    start: &RevId,
    chain: Vec<(RevId, Option<CommitFacts>)>,
    branch: AcceptedBranch,
    policy: AcceptancePolicy,
    reads: &dyn OwnershipReads,
    mut owners: Owners<'_>,
) -> Result<Advance, Unavailable> {
    let mut state = start.clone();
    for (commit, facts) in chain {
        let facts = match facts {
            Some(facts) => facts,
            None => reads.commit(&commit).await?,
        };
        let needs_sign_off = branch == AcceptedBranch::Settings || facts.codeowners_change;
        let (change, signers) = if needs_sign_off && policy.changes == OwnershipChanges::Reviewed {
            (reads.merged_change(&commit).await?, owners.get().await?)
        } else {
            (None, Vec::new())
        };
        let step = advance(
            &state,
            branch,
            policy,
            &[BranchCommit {
                commit: commit.clone(),
                codeowners_change: facts.codeowners_change,
                change,
                owners: signers,
            }],
        );
        if step.drift.is_some() {
            return Ok(step);
        }
        state = step.commit;
        if facts.codeowners_change {
            owners.moved_to(&state);
        }
    }
    Ok(Advance {
        commit: state,
        drift: None,
    })
}
