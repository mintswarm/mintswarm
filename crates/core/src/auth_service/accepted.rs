//! `GetAcceptedState` and `AcceptOwners` (design #634 §10.1, §13 and §14): a repository's
//! accepted states with their pending change, and the plane administration action that accepts
//! a branch's pending head.
//!
//! - **The reads.** [`AcceptedStates`] holds an [`AdminCheck`] built from the plane config and,
//!   per project, the ownership, branch rules and file reads of its placement
//!   ([`AcceptedReads`]). A served project with none, as without the keeper, gets reads that
//!   fail every read as unavailable.
//! - **`GetAcceptedState`.** Any admitted session may call it. It runs the admin check for
//!   `accept_owners` under [`Via::PlaneRecord`], which recomputes first, then reads the default
//!   branch's name, both rows in one read-only transaction, and each listed branch's head. It
//!   serves the default branch, and the settings branch when the settings location is not on
//!   the default branch, each with its accepted commit, drift and owners at the accepted commit,
//!   its pending change (the [`pending_diff`] of a row with drift, or the resulting owners at the
//!   head of a branch with no row), its rules, read or stated, the caller's availability, and
//!   the Code Owners review warning, set only for an installation administrator on rules read
//!   from GitHub that do not require Code Owners review. For the config repository's project, the
//!   entry that holds the settings location's state (the default entry when the settings location
//!   is on the default branch, else the settings entry) carries the provider conflict the caller
//!   passes in, the served providers' [`ProviderConflict`] as held, with its own commit; it is
//!   unset with no conflict and on every other entry. Any failing read answers `UNAVAILABLE`.
//! - **`AcceptOwners`.** The admin check runs first, under [`Via::PlaneRecord`]: a refusal is
//!   `PERMISSION_DENIED` with an `ActionRefusal` of `accept_owners`, an empty URL and a message
//!   naming a plane record; `confirm` is the same with reason unspecified and `ErrorInfo`
//!   metadata `state` = `confirm`; unavailable is `UNAVAILABLE`. Then one transaction takes the
//!   project's accepted-state advisory lock, reads the time, reads the row again and the branch
//!   head, refuses with `FAILED_PRECONDITION` a branch with no head, nothing pending or a commit
//!   other than the head, runs the window step, and on `Reset` records the head with origin
//!   `accept_owners` by the caller's identity, the policy in force and no drift.
//! - **Lock order.** The advisory lock always comes before the session's row lock, which the
//!   window step takes; the recompute takes only the advisory lock, so no cycle forms. The head
//!   read under the advisory lock is bounded by [`HEAD_READ_LIMIT`], below the transaction's
//!   lock wait, so a recompute waiting on the lock is not timed out by it: a read that runs out
//!   rolls back and answers `UNAVAILABLE`.
//!
//! A refusal, `confirm` and every `FAILED_PRECONDITION` record nothing.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use deadpool_postgres::Pool;
use mintswarm_config::{PlaneConfig, StatedRules};
use mintswarm_domain::auth::{
    AcceptanceOrigin, AcceptancePolicy, AcceptedBranch, AcceptedState, MergedChange,
    OwnershipChanges as DomainChanges,
};
use mintswarm_domain::hosting::CodeOwnersFile;
use mintswarm_domain::ids::{ProjectId, RevId};
use mintswarm_domain::tracker::{Login, RepoRole};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{BranchRule as GitHubRule, CommitRange, RangeCommit};
use mintswarm_proto::auth::v1::{
    AcceptOwnersRequest, AcceptOwnersResponse, AcceptedBranch as WireBranch, AcceptedBranchState,
    ActionKind, AvailabilityReason, BranchRule, BranchRuleKind, GetAcceptedStateRequest,
    GetAcceptedStateResponse, Owners, OwnershipChanges, OwnershipPolicy, PendingChange,
    ProviderConflict as WireConflict, RuleSource, pending_change,
};
use tonic::Status;

use super::Caller;
use super::check::{database_unavailable, store_status};
use super::providers::ProviderConflict;
use crate::accepted_states::{
    BranchRules, BranchRulesReads, CommitFacts, DefaultNames, FileList, FileReads, FileText,
    OwnershipRead, OwnershipReads, Placement, PlacementFiles, PlacementReads, PlacementRules,
    RuleFacts, Unavailable, branch_rules, owners_at, pending_diff,
};
use crate::admin_check::{AdminAnswer, AdminCheck, Checked, Via};
use crate::admin_window::{self, WindowStep};
use crate::auth_store::{AuthStoreError, accepted};
use crate::availability::ownership::CONFIG_PATH;
use crate::ext::PgTx;
use crate::user_writes::refusal_with;

/// How long `AcceptOwners` waits for the branch head it reads under the project's advisory
/// lock: below the transaction's 10-second lock wait, so a recompute waiting on the lock is not
/// timed out by this read alone. A read that runs out answers `UNAVAILABLE`.
pub const HEAD_READ_LIMIT: Duration = Duration::from_secs(5);

/// The `ErrorInfo` metadata key that names a refusal's state.
const STATE_KEY: &str = "state";

/// The policy with no record: changes count as GitHub counts them.
const GITHUB_POLICY: AcceptancePolicy = AcceptancePolicy {
    changes: DomainChanges::Github,
    bypass_by_owner: false,
};

/// The reads of one project's placement that the accepted-state RPCs need.
#[derive(Clone)]
pub struct AcceptedReads {
    /// The ownership reads of both repositories.
    pub ownership: PlacementReads,
    /// The branch rules reads of both repositories.
    pub rules: PlacementRules,
    /// The file reads of both repositories.
    pub files: PlacementFiles,
}

impl fmt::Debug for AcceptedReads {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AcceptedReads").finish_non_exhaustive()
    }
}

/// The accepted-state RPCs' admin check, reads and stated rules, over the plane's pool.
pub struct AcceptedStates {
    pool: Pool,
    check: AdminCheck,
    reads: BTreeMap<ProjectId, AcceptedReads>,
    /// The project of `installation.config_repository`, whose settings location's state carries
    /// the provider conflict.
    config_project: Option<ProjectId>,
    stated_default: Option<StatedRules>,
    stated_settings: Option<StatedRules>,
}

impl fmt::Debug for AcceptedStates {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AcceptedStates")
            .field("check", &self.check)
            .field("projects", &self.reads.keys().collect::<Vec<_>>())
            .finish_non_exhaustive()
    }
}

impl AcceptedStates {
    /// The RPCs over `pool`, from `config`, with the default branch names `names` and each
    /// project's `reads`; a served project missing from `reads` gets reads that fail every read
    /// as unavailable, and the admin check its own for it.
    pub fn new(
        pool: Pool,
        config: &PlaneConfig,
        names: DefaultNames,
        reads: BTreeMap<ProjectId, AcceptedReads>,
    ) -> Self {
        let ownership = reads
            .iter()
            .map(|(project, reads)| (project.clone(), reads.ownership.clone()))
            .collect();
        let check = AdminCheck::new(pool.clone(), config, names, ownership);
        let unread = Arc::new(Unread);
        let filled = config
            .projects
            .iter()
            .filter_map(Placement::of)
            .map(|placement| {
                let found =
                    reads
                        .get(&placement.project)
                        .cloned()
                        .unwrap_or_else(|| AcceptedReads {
                            ownership: PlacementReads {
                                default: unread.clone(),
                                settings: unread.clone(),
                            },
                            rules: PlacementRules {
                                default: unread.clone(),
                                settings: unread.clone(),
                            },
                            files: PlacementFiles {
                                default: unread.clone(),
                                settings: unread.clone(),
                            },
                        });
                (placement.project, found)
            })
            .collect();
        let stated = config.installation.ownership.as_ref();
        let config_project = config
            .installation
            .config_repository
            .as_deref()
            .and_then(|repository| check.project_of(repository));
        Self {
            pool,
            check,
            reads: filled,
            config_project,
            stated_default: stated.and_then(|ownership| ownership.default_branch),
            stated_settings: stated.and_then(|ownership| ownership.settings_branch),
        }
    }

    /// The served project of `repository` with its placement and reads.
    fn served(&self, repository: &str) -> Option<(&Placement, &AcceptedReads)> {
        let project = self.check.project_of(repository)?;
        Some((self.check.placement(&project)?, self.reads.get(&project)?))
    }

    /// The policy in force over `rows`: `installation.ownership`'s, or else the first row's
    /// recorded one, or else `github` with no bypass.
    fn policy<'a>(
        &self,
        rows: impl IntoIterator<Item = &'a Option<AcceptedState>>,
    ) -> AcceptancePolicy {
        self.check
            .policy()
            .or_else(|| rows.into_iter().flatten().map(|row| row.policy).next())
            .unwrap_or(GITHUB_POLICY)
    }

    /// `GetAcceptedState` for `caller`, with the served providers' `conflict`, at `now`, as the
    /// module docs say.
    pub(super) async fn get(
        &self,
        caller: &Caller,
        request: GetAcceptedStateRequest,
        conflict: Option<ProviderConflict>,
        now: SystemTime,
    ) -> Result<GetAcceptedStateResponse, Status> {
        let repository = request.repository;
        check_repository(&repository)?;
        let (placement, reads) = self.served(&repository).ok_or_else(not_served)?;
        let checked = self
            .check
            .check_with_role(
                &caller.session,
                ActionKind::AcceptOwners,
                &repository,
                Via::PlaneRecord,
                now,
            )
            .await
            .map_err(|error| store_status(&error))?;
        let availability = match &checked.answer {
            AdminAnswer::Unavailable(unavailable) => return Err(unavailable_status(unavailable)),
            answer => answer.availability(ActionKind::AcceptOwners),
        };
        let name = reads
            .ownership
            .default
            .default_name()
            .await
            .map_err(|unavailable| unavailable_status(&unavailable))?;
        let (default_row, settings_row) = self.rows(&placement.project).await?;
        let policy = self.policy([&default_row, &settings_row]);
        let conflict =
            conflict.filter(|_| self.config_project.as_ref() == Some(&placement.project));
        let on_default = placement.settings_on_default_branch(&name);
        let mut branches = vec![
            self.branch(
                Shown {
                    branch: AcceptedBranch::Default,
                    name: name.clone(),
                    row: default_row.as_ref(),
                    placement,
                    reads,
                    conflict: conflict.as_ref().filter(|_| on_default),
                },
                &checked,
                availability.clone(),
            )
            .await?,
        ];
        if !on_default {
            branches.push(
                self.branch(
                    Shown {
                        branch: AcceptedBranch::Settings,
                        name: placement.settings.git_ref.clone(),
                        row: settings_row.as_ref(),
                        placement,
                        reads,
                        conflict: conflict.as_ref(),
                    },
                    &checked,
                    availability,
                )
                .await?,
            );
        }
        Ok(GetAcceptedStateResponse {
            policy: Some(OwnershipPolicy {
                changes: wire_changes(policy.changes) as i32,
                bypass_by_owner: policy.bypass_by_owner,
            }),
            branches,
        })
    }

    /// Both rows of `project`, read in one read-only transaction.
    async fn rows(
        &self,
        project: &ProjectId,
    ) -> Result<(Option<AcceptedState>, Option<AcceptedState>), Status> {
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|_| database_unavailable())?;
        let default = accepted::find(&tx, project, AcceptedBranch::Default)
            .await
            .map_err(|error| store_status(&error))?;
        let settings = accepted::find(&tx, project, AcceptedBranch::Settings)
            .await
            .map_err(|error| store_status(&error))?;
        tx.commit().await.map_err(|_| database_unavailable())?;
        Ok((default, settings))
    }

    /// One branch's state, as the module docs say.
    async fn branch(
        &self,
        shown: Shown<'_>,
        checked: &Checked,
        availability: Option<mintswarm_proto::auth::v1::ActionAvailability>,
    ) -> Result<AcceptedBranchState, Status> {
        let unavailable = |unavailable: Unavailable| unavailable_status(&unavailable);
        let (ownership, rules_reads, files, path, stated, dir) = match shown.branch {
            AcceptedBranch::Default => (
                &*shown.reads.ownership.default,
                &*shown.reads.rules.default,
                &*shown.reads.files.default,
                CONFIG_PATH.to_owned(),
                self.stated_default,
                None,
            ),
            AcceptedBranch::Settings => (
                &*shown.reads.ownership.settings,
                &*shown.reads.rules.settings,
                &*shown.reads.files.settings,
                shown.placement.settings_path(),
                self.stated_settings,
                Some(shown.placement.settings.path.as_str()),
            ),
        };
        let head = ownership
            .branch_head(&shown.name)
            .await
            .map_err(unavailable)?;
        let owners = match shown.row {
            Some(row) => owners_at(ownership, &row.commit, &path)
                .await
                .map_err(unavailable)?,
            None => Vec::new(),
        };
        let pending = match (shown.row, &head) {
            (Some(row), Some(head)) if row.drift.is_some() => {
                let diff = pending_diff(files, &row.commit, head, dir)
                    .await
                    .map_err(unavailable)?;
                Some(PendingChange {
                    commit: head.0.clone(),
                    change: Some(pending_change::Change::Diff(diff)),
                })
            }
            (None, Some(head)) => {
                let resulting = owners_at(ownership, head, &path)
                    .await
                    .map_err(unavailable)?;
                Some(PendingChange {
                    commit: head.0.clone(),
                    change: Some(pending_change::Change::ResultingOwners(wire_owners(
                        &resulting,
                    ))),
                })
            }
            _ => None,
        };
        let read = branch_rules(rules_reads, &shown.name, stated).await;
        let (rules, warning) = match read {
            BranchRules::Read(facts) => (
                wire_rules(facts, RuleSource::Github),
                checked.installation_administrator && !facts.code_owner_review,
            ),
            BranchRules::Stated(facts) => (wire_rules(facts, RuleSource::Operator), false),
            BranchRules::Unreadable(_) => (Vec::new(), false),
        };
        Ok(AcceptedBranchState {
            branch: wire_branch(shown.branch) as i32,
            branch_name: shown.name.0,
            accepted_commit: shown
                .row
                .map(|row| row.commit.0.clone())
                .unwrap_or_default(),
            drift: shown
                .row
                .and_then(|row| row.drift.as_ref())
                .map(|drift| drift.0.clone())
                .unwrap_or_default(),
            owners: Some(wire_owners(&owners)),
            pending,
            rules,
            accept_owners: availability,
            code_owner_review_warning: warning,
            provider_conflict: shown.conflict.map(wire_conflict),
        })
    }

    /// `AcceptOwners` for `caller`, the admin check at `checked_at` and the write at the time
    /// `clock` gives once the advisory lock is held, as the module docs say.
    pub(super) async fn accept(
        &self,
        caller: &Caller,
        request: AcceptOwnersRequest,
        clock: &super::Clock,
    ) -> Result<AcceptOwnersResponse, Status> {
        let branch = check_request(&request)?;
        let AcceptOwnersRequest {
            repository, commit, ..
        } = request;
        let checked_at = clock();
        let answer = self
            .check
            .check(
                &caller.session,
                ActionKind::AcceptOwners,
                &repository,
                Via::PlaneRecord,
                checked_at,
            )
            .await
            .map_err(|error| store_status(&error))?;
        match answer {
            AdminAnswer::Allowed => {}
            AdminAnswer::Confirm => return Err(confirm()),
            AdminAnswer::Refused(refusal) => return Err(refused(refusal.reason())),
            AdminAnswer::Unavailable(unavailable) => return Err(unavailable_status(&unavailable)),
        }
        let Some((placement, reads)) = self.served(&repository) else {
            // The admin check refuses an unserved repository before this.
            return Err(refused(AvailabilityReason::InsufficientRole));
        };
        let default_name = reads
            .ownership
            .default
            .default_name()
            .await
            .map_err(|unavailable| unavailable_status(&unavailable))?;
        let (name, ownership) = match branch {
            AcceptedBranch::Default => (default_name, &*reads.ownership.default),
            AcceptedBranch::Settings if placement.settings_on_default_branch(&default_name) => {
                return Err(Status::failed_precondition(
                    "the settings location is on the default branch, which keeps its state",
                ));
            }
            AcceptedBranch::Settings => (
                placement.settings.git_ref.clone(),
                &*reads.ownership.settings,
            ),
        };
        let tx = PgTx::begin(&self.pool)
            .await
            .map_err(|_| database_unavailable())?;
        let written = self
            .record(
                &tx,
                caller,
                placement,
                branch,
                (&name, ownership),
                &commit,
                clock,
            )
            .await;
        match written {
            Ok(()) => {
                tx.commit().await.map_err(|_| database_unavailable())?;
                Ok(AcceptOwnersResponse {})
            }
            Err(status) => {
                let _ = tx.rollback().await;
                Err(status)
            }
        }
    }

    /// The transaction's steps under the project's advisory lock: the time, the row and the
    /// head, the refusals, the window step and the record.
    #[allow(clippy::too_many_arguments)]
    async fn record(
        &self,
        tx: &PgTx,
        caller: &Caller,
        placement: &Placement,
        branch: AcceptedBranch,
        (name, ownership): (&BranchName, &dyn OwnershipReads),
        commit: &str,
        clock: &super::Clock,
    ) -> Result<(), Status> {
        let project = &placement.project;
        accepted::lock(tx, project)
            .await
            .map_err(|error| store_status(&error))?;
        let written_at = clock();
        let row = accepted::find(tx, project, branch)
            .await
            .map_err(|error| store_status(&error))?;
        let default_row = match branch {
            AcceptedBranch::Default => row.clone(),
            AcceptedBranch::Settings => accepted::find(tx, project, AcceptedBranch::Default)
                .await
                .map_err(|error| store_status(&error))?,
        };
        let head = match tokio::time::timeout(HEAD_READ_LIMIT, ownership.branch_head(name)).await {
            Ok(Ok(head)) => head,
            Ok(Err(unavailable)) => return Err(unavailable_status(&unavailable)),
            Err(_) => {
                return Err(Status::unavailable(
                    "the branch head could not be read in time; try again",
                ));
            }
        };
        let Some(head) = head else {
            return Err(Status::failed_precondition("the branch has no head"));
        };
        if row.as_ref().is_some_and(|row| row.drift.is_none()) {
            return Err(Status::failed_precondition(
                "nothing is pending on the branch",
            ));
        }
        if head.0 != commit {
            return Err(Status::failed_precondition(
                "the commit is not the pending head; read the accepted state again",
            ));
        }
        let length = self.check.window_length();
        let step = admin_window::perform(
            tx,
            &caller.session.id,
            &admin_window::purpose(ActionKind::AcceptOwners),
            admin_window::scope(ActionKind::AcceptOwners),
            length,
            written_at,
        )
        .await
        .map_err(|error| store_status(&error))?;
        if step == WindowStep::Confirm {
            return Err(confirm());
        }
        let policy = self.policy([&row, &default_row]);
        accepted::upsert(
            tx,
            &AcceptedState {
                project: project.clone(),
                branch,
                commit: head,
                origin: AcceptanceOrigin::AcceptOwners {
                    by: caller.session.identity.clone(),
                },
                policy,
                drift: None,
            },
        )
        .await
        .map_err(|error: AuthStoreError| store_status(&error))
    }
}

/// What one branch of `GetAcceptedState` is read from.
struct Shown<'a> {
    branch: AcceptedBranch,
    name: BranchName,
    row: Option<&'a AcceptedState>,
    placement: &'a Placement,
    reads: &'a AcceptedReads,
    /// The provider conflict the branch carries, on the entry that holds the config repository's
    /// settings location state only.
    conflict: Option<&'a ProviderConflict>,
}

/// The branch of `request`, or `INVALID_ARGUMENT` for a malformed repository or an
/// unspecified branch.
pub(super) fn check_request(request: &AcceptOwnersRequest) -> Result<AcceptedBranch, Status> {
    check_repository(&request.repository)?;
    match WireBranch::try_from(request.branch) {
        Ok(WireBranch::Default) => Ok(AcceptedBranch::Default),
        Ok(WireBranch::Settings) => Ok(AcceptedBranch::Settings),
        Ok(WireBranch::Unspecified) | Err(_) => Err(Status::invalid_argument(
            "the branch must be default or settings",
        )),
    }
}

/// `INVALID_ARGUMENT` unless `repository` is `owner/name` with both parts non-empty.
pub(super) fn check_repository(repository: &str) -> Result<(), Status> {
    match repository.split_once('/') {
        Some((owner, name)) if !owner.is_empty() && !name.is_empty() && !name.contains('/') => {
            Ok(())
        }
        _ => Err(Status::invalid_argument(
            "the repository must be given as owner/name",
        )),
    }
}

/// `NOT_FOUND` for a repository no project serves, or a plane that serves no accepted states.
pub(super) fn not_served() -> Status {
    Status::not_found("the plane serves no accepted state for the repository")
}

/// `UNAVAILABLE` for a read the answer rests on.
fn unavailable_status(unavailable: &Unavailable) -> Status {
    Status::unavailable(format!(
        "a read the accepted state rests on is unavailable: {unavailable}"
    ))
}

/// The refusal of `accept_owners` for `reason`, which names a plane record and no GitHub page.
pub(super) fn refused(reason: AvailabilityReason) -> Status {
    refusal_with(
        ActionKind::AcceptOwners,
        reason,
        String::new(),
        "accepting owners is refused for this session",
        HashMap::new(),
    )
}

/// The `confirm` refusal of `accept_owners`: the caller's admin window does not hold it.
fn confirm() -> Status {
    refusal_with(
        ActionKind::AcceptOwners,
        AvailabilityReason::Unspecified,
        String::new(),
        "accepting owners needs an open admin window; a fresh sign-in or a host confirmation \
         opens it",
        HashMap::from([(STATE_KEY.to_owned(), "confirm".to_owned())]),
    )
}

fn wire_branch(branch: AcceptedBranch) -> WireBranch {
    match branch {
        AcceptedBranch::Default => WireBranch::Default,
        AcceptedBranch::Settings => WireBranch::Settings,
    }
}

fn wire_changes(changes: DomainChanges) -> OwnershipChanges {
    match changes {
        DomainChanges::Github => OwnershipChanges::Github,
        DomainChanges::Reviewed => OwnershipChanges::Reviewed,
    }
}

fn wire_conflict(conflict: &ProviderConflict) -> WireConflict {
    WireConflict {
        commit: conflict.commit.0.clone(),
        provider_ids: conflict.ids.iter().map(|id| id.0.clone()).collect(),
    }
}

fn wire_owners(logins: &[Login]) -> Owners {
    Owners {
        logins: logins.iter().map(|login| login.0.clone()).collect(),
    }
}

/// The two rules of `facts`, from `source`.
fn wire_rules(facts: RuleFacts, source: RuleSource) -> Vec<BranchRule> {
    [
        (BranchRuleKind::CodeOwnerReview, facts.code_owner_review),
        (
            BranchRuleKind::DismissStaleApprovals,
            facts.dismiss_stale_approvals,
        ),
    ]
    .into_iter()
    .map(|(rule, required)| BranchRule {
        rule: rule as i32,
        required,
        source: source as i32,
    })
    .collect()
}

/// The reads of a served project that has none, as without the keeper: every read fails as
/// unavailable.
#[derive(Debug)]
struct Unread;

impl Unread {
    fn fail<'a, T: Send + 'a>() -> OwnershipRead<'a, T> {
        Box::pin(async {
            Err(Unavailable {
                read: "ownership_reads",
                error: "the project has no ownership reads".to_owned(),
            })
        })
    }
}

impl OwnershipReads for Unread {
    fn default_name(&self) -> OwnershipRead<'_, BranchName> {
        Self::fail()
    }

    fn branch_head<'a>(&'a self, _: &'a BranchName) -> OwnershipRead<'a, Option<RevId>> {
        Self::fail()
    }

    fn commit<'a>(&'a self, _: &'a RevId) -> OwnershipRead<'a, CommitFacts> {
        Self::fail()
    }

    fn compare<'a>(&'a self, _: &'a RevId, _: &'a RevId) -> OwnershipRead<'a, Option<CommitRange>> {
        Self::fail()
    }

    fn range_commits<'a>(
        &'a self,
        _: &'a RevId,
        _: &'a RevId,
    ) -> OwnershipRead<'a, Vec<RangeCommit>> {
        Self::fail()
    }

    fn merged_change<'a>(&'a self, _: &'a RevId) -> OwnershipRead<'a, Option<MergedChange>> {
        Self::fail()
    }

    fn codeowners_at<'a>(&'a self, _: &'a RevId) -> OwnershipRead<'a, Option<CodeOwnersFile>> {
        Self::fail()
    }

    fn role<'a>(&'a self, _: &'a Login) -> OwnershipRead<'a, RepoRole> {
        Self::fail()
    }
}

impl BranchRulesReads for Unread {
    fn branch_rules<'a>(&'a self, _: &'a BranchName) -> OwnershipRead<'a, Vec<GitHubRule>> {
        Self::fail()
    }
}

impl FileReads for Unread {
    fn text_at<'a>(&'a self, _: &'a RevId, _: &'a str) -> OwnershipRead<'a, Option<FileText>> {
        Self::fail()
    }

    fn files_under<'a>(&'a self, _: &'a RevId, _: &'a str) -> OwnershipRead<'a, FileList> {
        Self::fail()
    }
}
