//! State-sync in `serve`: each project's evaluators, built once its settings load, the relay that
//! hands every ingested delivery to them off the ingest path, the sweeps, and the core of the
//! one-shot `state-sync` subcommand.
//!
//! - [`Tables`] holds what the `evaluate`, `effect`, `sweep` and `sweep_commit` handlers and the
//!   relay serve, by project, which projects are swept, and the appender of the keeper's plane events
//!   once the watch log opens. [`Tables::register`] puts the four
//!   handlers on an executor's table before any project has loaded, the sweep's over the
//!   work-item DAG, the code repositories' pull listing and the projects' admission settings; a
//!   job of a project not loaded yet fails its attempt and is retried.
//! - [`LoadedOnce`] announces a project to the loader once its trust has loaded and a probe run
//!   has passed, whichever comes last, and keeps a mark so the project is announced once. The
//!   loader keeps the mark of a project it builds, and releases the mark of one it finds held, so
//!   the project's next passing run announces it again.
//! - [`load_projects`] reads the id of each project whose trust loop has loaded its settings,
//!   builds the project's tracker, blobs and checkpoints with a [`ProjectBuilder`], and its
//!   handle registry ([`TrackerHandles`]) from its record's trackers: a handle for each GitHub
//!   tracker, the decision tracker's the one just built, a source whose record names no
//!   installation built with [`ProjectBuilder::build_source`] to read through its target
//!   tracker's repository, and every tracker's role kept whether
//!   or not its handle was built, a failed build of any other tracker leaving that handle out
//!   with a `handle_off` line. The evaluators and the effect entry take their write handle from
//!   the registry by the decision tracker's key on every run, and the sweep and the priority
//!   reads take it from [`TrackerHandles::tracking`] once. It sets its
//!   effect, sweep and commit entries in the tables, and, with `tracker.state`, its evaluators and
//!   hand-off, says so with a `loaded` line, and plans its start sweep. A project whose settings
//!   hold no `tracker.state` gets one `off` line and a reconcile-only hand-off
//!   ([`StateSync::reconcile_only`]), with no evaluator: its deliveries plan `reconcile` and
//!   `reconcile_pull` jobs, and it is still swept, its sweep planning `reconcile` and
//!   `reconcile_pull` jobs and no `evaluate`. A project whose builder fails gets one `off` line
//!   and a reconcile-only hand-off, and is not swept, as does a project whose sources were not
//!   resolved ([`ResolvedProjectSources`]), with one `sources_off` line. Either hand-off is given the project's
//!   GitHub code repositories ([`StateSync::with_code_repositories`]), whose pull requests'
//!   deliveries plan `reconcile_pull`. The full hand-off is also given the locators of the
//!   project's GitHub source trackers ([`StateSync::with_source_repositories`]), so a delivery
//!   on a source tracker's item plans no pick-up and no approvals cause; the reconcile-only
//!   hand-off plans neither anyway. Approvals and the keeper are on: the hand-off reduces
//!   deliveries for them ([`StateSync::with_approvals`]), the evaluators judge approval commands
//!   ([`Evaluator::with_approvals`]), reading an unowned issue's root code owners at the work
//!   branch's head ([`Evaluator::with_work_branch`]), and evaluate each pull request against
//!   the project's work branch ([`Evaluator::with_keeper`]), counting an approval at a head the
//!   project's recorded pushes kept the shape of ([`Evaluator::with_head_shapes`]): a pipeline
//!   pull request for a merge, each merge refusal posted appended as a `plane.merge_refused` plane event when
//!   [`Tables::plane_events`] is set ([`Evaluator::with_plane_events`]), and any other
//!   into the work branch for the skipped poster, which is off, with a `skipped_poster_off`
//!   line, when `apps` names no bee. They neither judge nor answer a comment created before
//!   `approvals.since`. [`keeper_tracker`] builds the
//!   tracker as the keeper, through the registry's
//!   [`github_tracker`](mintswarm_core::tracker::handles::github_tracker) with the project's
//!   resolved sources, which neutralises every text it writes, and the evaluators' settings carry
//!   the same sources for the blocker note's key: each decision write state-sync makes, the value, its status and the
//!   blocker note, mints the token of [`GitHubTracker::permissions`], the union of the
//!   permissions of the clients it serves: the decision-write set, `issues` and `pull_requests`
//!   write and `metadata` read, with `checks` and `statuses` read, for the project's repository
//!   only.
//! - [`DeliveryRelay`] is the ingest's hand-off: it only tries to put the delivery on a bounded
//!   channel, so an append never waits on the queue, still less on an evaluation. Its
//!   [`RelayDrain`] hands each delivery to the project's [`StateSync::on_delivery`], which plans
//!   a `reconcile` of every number it names, an evaluation as the `evaluate` that number's
//!   `reconcile` blocks, and a `reconcile_pull` of a pull request in a code repository. A full
//!   channel, a failed hand-off, a failed start sweep and a lost
//!   delivery mark the project, or for a lost delivery every loaded project, for a sweep; a mark
//!   is cleared once [`plan_sweep`] succeeds, or at once for a project that is not swept, one
//!   whose builder failed, and [`SWEEP_RETRY`] later the marks left are tried again. What the
//!   channel and the marks hold at a stop is dropped: the next start's sweep lists every issue
//!   updated since the last checkpoint.
//! - [`plan_issues`] plans each issue's pair, its `reconcile` and the `evaluate` it blocks, with
//!   the caller's entry at [`TRIGGERED_PRIORITY`], and [`plan_pulls`] each pull request's
//!   `evaluate` alone with the PR cause, for a running `serve` that has loaded the project to
//!   run them. [`run_one_shot`] is the `state-sync` subcommand around the first, with the sweep
//!   cause, and [`run_approvals`] the `approvals` subcommand around both, with the sweep's
//!   entry ([`Entry::swept`]) for an issue.

use std::collections::{BTreeSet, HashMap};
use std::future::Future;
use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use mintswarm_core::blob::{BlobStore, PgBlobs};
use mintswarm_core::executor::effect::{EffectHandler, EffectProject};
use mintswarm_core::executor::priority_read::{PriorityProject, plan_priority_read};
use mintswarm_core::executor::{Handlers, PlaneJobHandler};
use mintswarm_core::facts::PgFacts;
use mintswarm_core::item_dag::ItemDag;
use mintswarm_core::item_dag::sweep::{
    PullListing, SweepCommitHandler, SweepHandler, SweepProject, plan_sweep,
};
use mintswarm_core::keeper::land::MergeTokens;
use mintswarm_core::keeper::merge::MergeTracker;
use mintswarm_core::keeper::shape::PgHeadShapes;
use mintswarm_core::queue::{PgJobQueue, PgJobQueueError};
use mintswarm_core::state_sync::queue::{
    Entry, EvaluateHandler, Evaluator, FactWriter, Pair, Sink, StateSync, TRIGGERED_PRIORITY,
    evaluate_key, plan_evaluate, plan_pair,
};
use mintswarm_core::state_sync::rule::Cause;
use mintswarm_core::state_sync::store::{CheckpointStore, PgCheckpoints};
use mintswarm_core::state_sync::{Served, Settings};
use mintswarm_core::tracker::github::{GitHubClients, GitHubTracker, InstallationTokens};
use mintswarm_core::tracker::handles::{self, TrackerHandles};
use mintswarm_core::tracker::sources::ResolvedSources;
use mintswarm_core::tracker::{BlockersListing, CheckRunPosts, ReadFailure};
use mintswarm_core::watch::{
    AdmissionLookup, AdmissionSettings, HandOff, Normalised, PlaneEvents, ProjectAdmission,
    ProjectSenders, WatchLog, appender,
};
use mintswarm_domain::hosting::{Host, RepoReads};
use mintswarm_domain::ids::{IssueNumber, ProjectId, TrackerKey};
use mintswarm_domain::item_dag::{ItemKey, reconcile_key};
use mintswarm_domain::project::{ProjectRecord, Tracker, TrackerRole};
use mintswarm_domain::tracker::{
    ArtifactReads, Assignments, CodeOwners, Collaborators, CommentEdits, Comments, FieldHistory,
    Fields, IssueBodies, Issues, LabelHistory, Links, Login, Reactions, Statuses, TrackerBase,
};
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{
    CheckRunWrites, ClientError, Clock, CommentClient, ContentLimiter, FieldClient, GitHubReads,
    IssueWrites, MergeClient, PullWrites, RetryPolicy, ReviewWrites, StatusClient, TokenClient,
};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::queue::Coalesced;
use mintswarm_proto::job::v1::JobKind;
use mintswarm_proto::otlp::Origin;
use tokio::sync::{Notify, mpsc};

use crate::serve::Report;

/// How many deliveries the relay holds before a full channel marks a project for a sweep.
pub const RELAY_CAPACITY: usize = 1024;

/// How long after a sweep could not be planned the marks left are tried again.
pub const SWEEP_RETRY: Duration = Duration::from_secs(30);

/// What the state-sync handlers and the relay serve, by project, each table filled as projects
/// load. A clone is a handle on the same tables.
pub struct Tables<T, B, C> {
    /// Each project's evaluators, which the `evaluate` handler runs.
    pub evaluators: Served<Evaluator<T, B>>,
    /// Each project's tracker and `tracker.state`, which the `effect` handler acts on.
    pub effects: Served<EffectProject<T>>,
    /// Each project's sweep, which the `sweep` handler runs.
    pub sweeps: Served<SweepProject<T, C>>,
    /// Each project's repository and checkpoint store, which the `sweep_commit` handler writes.
    pub commits: Served<(String, Arc<C>)>,
    /// Each project's hand-off, which the relay gives deliveries to.
    pub hand_offs: Served<StateSync>,
    /// The projects that are swept, set beside their sweeps: the relay plans a sweep for their
    /// marks.
    pub swept: Served<()>,
    /// What the keeper's posted merge refusals are appended through, set once the watch log
    /// opens; a project loaded while it is unset appends none.
    pub plane_events: Arc<OnceLock<PlaneEvents>>,
}

impl<T, B, C> Clone for Tables<T, B, C> {
    fn clone(&self) -> Self {
        Self {
            evaluators: self.evaluators.clone(),
            effects: self.effects.clone(),
            sweeps: self.sweeps.clone(),
            commits: self.commits.clone(),
            hand_offs: self.hand_offs.clone(),
            swept: self.swept.clone(),
            plane_events: Arc::clone(&self.plane_events),
        }
    }
}

impl<T, B, C> Default for Tables<T, B, C> {
    fn default() -> Self {
        Self {
            evaluators: Served::default(),
            effects: Served::default(),
            sweeps: Served::default(),
            commits: Served::default(),
            hand_offs: Served::default(),
            swept: Served::default(),
            plane_events: Arc::default(),
        }
    }
}

impl<T, B, C> std::fmt::Debug for Tables<T, B, C> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Tables")
            .field("projects", &self.hand_offs.projects())
            .finish()
    }
}

impl<T, B, C> Tables<T, B, C>
where
    T: Issues
        + Links
        + Fields
        + Statuses
        + Comments
        + Collaborators
        + Assignments
        + Reactions
        + CommentEdits
        + IssueBodies
        + ArtifactReads
        + FieldHistory
        + LabelHistory
        + CodeOwners
        + RepoReads
        + BlockersListing
        + Send
        + Sync
        + 'static,
    <T as TrackerBase>::Error: ReadFailure,
    B: BlobStore + 'static,
    C: CheckpointStore + 'static,
{
    /// Puts the `evaluate`, `effect`, `sweep` and `sweep_commit` handlers over these tables in
    /// `handlers`, planning on `queue`; the sweep reads the work-item DAG `dag` and lists the
    /// code repositories' pull requests with `pulls`, under each project's settings in
    /// `admission`, classes issues' authors with `senders`, and gives its lines to `sink`.
    #[expect(
        clippy::too_many_arguments,
        reason = "each is one thing the handlers read, plan or report through"
    )]
    pub fn register<D, P>(
        &self,
        handlers: &mut Handlers,
        queue: &PgJobQueue,
        dag: D,
        pulls: Arc<P>,
        admission: ProjectAdmission,
        senders: ProjectSenders,
        sink: Sink,
    ) where
        D: ItemDag + 'static,
        P: PullListing + 'static,
    {
        handlers.insert(
            Kind::Job(JobKind::Evaluate),
            Arc::new(EvaluateHandler::shared(
                queue.clone(),
                self.evaluators.clone(),
            )) as Arc<dyn PlaneJobHandler>,
        );
        handlers.insert(
            Kind::Job(JobKind::Effect),
            Arc::new(EffectHandler::shared(queue.clone(), self.effects.clone())),
        );
        handlers.insert(
            Kind::Job(JobKind::Sweep),
            Arc::new(
                SweepHandler::shared(
                    queue.clone(),
                    dag,
                    pulls,
                    admission,
                    senders,
                    self.sweeps.clone(),
                )
                .with_sink(sink),
            ),
        );
        handlers.insert(
            Kind::Job(JobKind::SweepCommit),
            Arc::new(SweepCommitHandler::shared(self.commits.clone())),
        );
    }
}

/// What a [`ProjectBuilder`] gives for one project: the tracker it reads, lists and writes
/// through, the blob store, the checkpoint store, and the plane's logins.
pub struct Built<T, B, C> {
    /// The tracker of the project's repository.
    pub tracker: Arc<T>,
    /// Where an approval's listed artefacts are put.
    pub blobs: Arc<B>,
    /// Where the sweep's checkpoint is kept.
    pub store: Arc<C>,
    /// The keeper's login, which writes, and whose own writes to `queued` plan nothing.
    pub keeper: Login,
    /// The plane's other own logins.
    pub peers: Vec<Login>,
    /// The bee's bot logins, which the pipeline pull request rule reads; with none, the keeper's
    /// skipped poster is off.
    pub bees: Vec<Login>,
}

/// What [`ProjectBuilder::build`] gives for a builder `P`.
pub type BuiltBy<P> = Built<
    <P as ProjectBuilder>::Tracker,
    <P as ProjectBuilder>::Blobs,
    <P as ProjectBuilder>::Store,
>;

/// Builds what one project's state-sync reads and writes through, once its settings load.
pub trait ProjectBuilder: Send + Sync + 'static {
    /// The tracker.
    type Tracker;
    /// The blob store.
    type Blobs;
    /// The checkpoint store.
    type Store;

    /// What the project whose issues are in `repository` (`owner/name`) evaluates with, under
    /// its loaded `settings`, neutralising every text its tracker writes with the project's
    /// resolved `sources`, or why it cannot be built.
    fn build(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        sources: &ResolvedSources,
    ) -> Result<BuiltBy<Self>, String>;

    /// What [`build`](Self::build) gives for the public source tracker in `repository`
    /// (`owner/name`) whose record names no installation, its issue reads minted for `target`
    /// (`owner/name`), its target tracker's repository, with issues and metadata read only.
    fn build_source(
        &self,
        repository: &str,
        target: &str,
        settings: &AdmissionSettings,
        sources: &ResolvedSources,
    ) -> Result<BuiltBy<Self>, String>;
}

pub use mintswarm_core::tracker::sources::ResolvedProjectSources;

/// `serve`'s builder: a keeper [`GitHubTracker`] over the project's repository on the API at
/// `api_base`, built by [`keeper_tracker`], with one keeper token client for every project, and
/// the blobs and checkpoints in the queue's database. Its tokens are minted as
/// [`keeper_tracker`] says.
pub struct GitHubBuilder {
    api_base: String,
    tokens: Arc<TokenClient>,
    app_id: u64,
    keeper: Login,
    peers: Vec<Login>,
    bees: Vec<Login>,
    blobs: Arc<PgBlobs>,
    store: Arc<PgCheckpoints>,
}

impl std::fmt::Debug for GitHubBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GitHubBuilder")
            .field("api_base", &self.api_base)
            .field("keeper", &self.keeper)
            .finish()
    }
}

impl GitHubBuilder {
    /// The builder on the API at `api_base`, minting with `tokens` as the keeper `keeper`, the
    /// App `app_id`, with `bees` the bee's bot logins, `self_logins` the plane's own logins (the
    /// keeper's is dropped from its peers), and the queue's database.
    pub fn new(
        api_base: &str,
        tokens: Arc<TokenClient>,
        app_id: u64,
        keeper: Login,
        bees: Vec<Login>,
        self_logins: &[Login],
        queue: &PgJobQueue,
    ) -> Self {
        let peers = self_logins
            .iter()
            .filter(|login| !login.0.eq_ignore_ascii_case(&keeper.0))
            .cloned()
            .collect();
        Self {
            api_base: api_base.to_owned(),
            tokens,
            app_id,
            keeper,
            peers,
            bees,
            blobs: Arc::new(PgBlobs::new(queue.pool().clone())),
            store: Arc::new(PgCheckpoints::new(queue.pool().clone())),
        }
    }
}

/// The keeper's [`GitHubTracker`] over `repository` (`owner/name`) on the API at `api_base`,
/// under its loaded `settings`, minting with `tokens` as the keeper `keeper`, and trusting
/// `keeper` and `peers` as the plane's own logins. Every token is for `repository` only. Its
/// reads ask for read-only sets, and its decision writes, such as field values, statuses, notes,
/// records and assignees, for [`GitHubTracker::permissions`], the union of the permissions of the
/// clients that token serves, which holds the decision-write set
/// ([`mintswarm_github::Permissions::decision_write`]). An approving review asks for
/// [`mintswarm_github::ReviewWrites::permissions`], a review thread's reply or resolution for
/// [`GitHubTracker::thread_permissions`], a check run post for
/// [`mintswarm_github::CheckRunWrites::permissions`], written as the App `app_id`, and a merge
/// uses the token its caller passes in. It is built through the registry's
/// [`github_tracker`](handles::github_tracker), neutralising every text it writes with the
/// project's resolved `sources`.
#[expect(
    clippy::too_many_arguments,
    reason = "the API, the shared token client, the App's identity, the repository, its settings \
              and the project's sources are each given"
)]
pub fn keeper_tracker<T: InstallationTokens>(
    api_base: &str,
    tokens: Arc<T>,
    app_id: u64,
    keeper: &Login,
    peers: &[Login],
    repository: &str,
    settings: &AdmissionSettings,
    sources: &ResolvedSources,
) -> Result<GitHubTracker<Arc<T>>, String> {
    let (owner, repo) = repository
        .split_once('/')
        .ok_or_else(|| format!("the repository {repository:?} is not owner/name"))?;
    let clients = clients(api_base, app_id, keeper, owner, repo, settings)
        .map_err(|error| crate::serve::chain(&error))?;
    let own = std::iter::once(keeper.clone())
        .chain(peers.iter().cloned())
        .collect();
    let tracker = handles::github_tracker(owner, repo, tokens, clients, sources)
        .map_err(|error| crate::serve::chain(&error))?;
    Ok(tracker.with_own_logins(own))
}

/// The clients of the keeper's tracker over `owner/repo` on the API at `api`, as the App
/// `app_id`, under `settings`.
fn clients(
    api: &str,
    app_id: u64,
    keeper: &Login,
    owner: &str,
    repo: &str,
    settings: &AdmissionSettings,
) -> Result<GitHubClients, ClientError> {
    let retry = RetryPolicy::default();
    let clock = Clock::system();
    let limiter = Arc::new(ContentLimiter::new(clock.clone()));
    Ok(GitHubClients {
        reads: GitHubReads::new(
            api,
            owner,
            repo,
            settings.kinds.clone(),
            settings.trust.authors.clone(),
            keeper.clone(),
        )?
        .with_retry(retry),
        fields: FieldClient::new(api, owner, repo)?.with_retry(retry),
        statuses: StatusClient::new(api, owner, repo)?.with_retry(retry),
        comments: CommentClient::new(
            api,
            owner,
            repo,
            keeper.clone(),
            Arc::clone(&limiter),
            clock,
        )?
        .with_retry(retry),
        writes: IssueWrites::new(api, owner, repo, Arc::clone(&limiter))?.with_retry(retry),
        merges: MergeClient::new(api, owner, repo)?.with_retry(retry),
        pulls: PullWrites::new(api, owner, repo, Arc::clone(&limiter))?.with_retry(retry),
        reviews: ReviewWrites::new(api, owner, repo, Arc::clone(&limiter))?.with_retry(retry),
        checks: CheckRunWrites::new(api, owner, repo, app_id, limiter)?.with_retry(retry),
    })
}

impl ProjectBuilder for GitHubBuilder {
    type Tracker = GitHubTracker<Arc<TokenClient>>;
    type Blobs = PgBlobs;
    type Store = PgCheckpoints;

    fn build(
        &self,
        repository: &str,
        settings: &AdmissionSettings,
        sources: &ResolvedSources,
    ) -> Result<Built<Self::Tracker, PgBlobs, PgCheckpoints>, String> {
        let tracker = keeper_tracker(
            &self.api_base,
            Arc::clone(&self.tokens),
            self.app_id,
            &self.keeper,
            &self.peers,
            repository,
            settings,
            sources,
        )?;
        Ok(Built {
            tracker: Arc::new(tracker),
            blobs: Arc::clone(&self.blobs),
            store: Arc::clone(&self.store),
            keeper: self.keeper.clone(),
            peers: self.peers.clone(),
            bees: self.bees.clone(),
        })
    }

    fn build_source(
        &self,
        repository: &str,
        target: &str,
        settings: &AdmissionSettings,
        sources: &ResolvedSources,
    ) -> Result<Built<Self::Tracker, PgBlobs, PgCheckpoints>, String> {
        let (owner, repo) = target
            .split_once('/')
            .ok_or_else(|| format!("the target repository {target:?} is not owner/name"))?;
        let tracker = keeper_tracker(
            &self.api_base,
            Arc::clone(&self.tokens),
            self.app_id,
            &self.keeper,
            &self.peers,
            repository,
            settings,
            sources,
        )?
        .with_public_source_reads(owner, repo);
        Ok(Built {
            tracker: Arc::new(tracker),
            blobs: Arc::clone(&self.blobs),
            store: Arc::clone(&self.store),
            keeper: self.keeper.clone(),
            peers: self.peers.clone(),
            bees: self.bees.clone(),
        })
    }
}

/// The locator of the GitHub tracker among `trackers` that `source` names as its target, or
/// `None` when it names none or its target is not on GitHub.
fn public_source_target<'a>(trackers: &'a [Tracker], source: &Tracker) -> Option<&'a str> {
    let target = source.target.as_ref()?;
    trackers
        .iter()
        .find(|tracker| &tracker.tracker_key == target && tracker.kind == Host::Github)
        .map(|tracker| tracker.locator.as_str())
}

/// The repository a project tracks, the branch its factory pull requests merge into and the CI
/// checks they must pass, and its code repositories, whose pull requests deliveries reconcile
/// and the sweep lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tracked {
    /// The repository whose issues the project tracks, `owner/name`.
    pub repository: String,
    /// The work branch of the project's code repository.
    pub work_branch: BranchName,
    /// The required CI check names of the project's code repository, as
    /// [`ProjectSetup::required_ci`](mintswarm_domain::setup::ProjectSetup::required_ci) gives
    /// them, which the keeper's merge guard requires from `github-actions`.
    pub required_ci: Vec<String>,
    /// The project's code repositories hosted on GitHub, `owner/name`, as
    /// [`crate::serve::code_repositories`] gives them.
    pub code_repositories: Vec<String>,
    /// The key of the project's decision tracker, whose locator is `repository`.
    pub decision_tracker: TrackerKey,
    /// The project's trackers, each with its role, which its handle registry is built from.
    pub trackers: Vec<Tracker>,
}

/// The announcement of each project to the state-sync loader: the sender of the loaded-project
/// channel, the admission lookup it waits on, and the projects announced and not released. A
/// clone is a handle on the same marks.
#[derive(Clone, Debug)]
pub struct LoadedOnce {
    loaded: mpsc::UnboundedSender<ProjectId>,
    admission: ProjectAdmission,
    announced: Arc<Mutex<BTreeSet<ProjectId>>>,
}

impl LoadedOnce {
    /// Announces on `loaded` the projects `admission` finds loaded, its settings set and its
    /// latest probe verdict passed.
    pub fn new(loaded: mpsc::UnboundedSender<ProjectId>, admission: ProjectAdmission) -> Self {
        Self {
            loaded,
            admission,
            announced: Arc::default(),
        }
    }

    /// Sends `project`'s id and marks it, when the admission lookup finds it loaded and it is
    /// not marked; a trust loop offers it once its settings load, a probe loop after each run
    /// that passes.
    pub fn offer(&self, project: &ProjectId) {
        // A writer only inserts or removes one entry, so a poisoned set is still consistent.
        let mut announced = self
            .announced
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        self.announce(&mut announced, project);
    }

    /// Drops `project`'s mark, for a project the loader found not loaded, and then sends its id
    /// again and marks it when the lookup finds it loaded by then, so that a pass that landed
    /// while the mark was still set is never lost.
    pub fn release(&self, project: &ProjectId) {
        let mut announced = self
            .announced
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        announced.remove(project);
        self.announce(&mut announced, project);
    }

    /// Sends and marks `project` under the lock when it is loaded and not marked.
    fn announce(&self, announced: &mut BTreeSet<ProjectId>, project: &ProjectId) {
        if announced.contains(project)
            || !matches!(self.admission.get(project), AdmissionLookup::Loaded(_))
        {
            return;
        }
        announced.insert(project.clone());
        // A closed channel means nothing builds state-sync any more; the settings still hold.
        let _ = self.loaded.send(project.clone());
    }
}

/// What [`load_projects`] needs beside the loaded-project channel.
pub struct LoadSetup<P: ProjectBuilder> {
    /// Builds each project's tracker and stores.
    pub builder: P,
    /// The queue the hand-offs and the start sweeps plan on.
    pub queue: PgJobQueue,
    /// Each project's loaded admission settings, which hold `tracker.state` and the rest.
    pub admission: ProjectAdmission,
    /// The announcement of each project, whose mark the loader releases for a project it finds
    /// not loaded.
    pub announced: LoadedOnce,
    /// Each project's senders, which give where a tracker's setters' permissions are read.
    pub senders: ProjectSenders,
    /// The repository each project tracks, its work branch and required CI checks, and its code
    /// repositories.
    pub repositories: HashMap<ProjectId, Tracked>,
    /// Each project's resolved sources; a project with none, or whose resolution failed, gets a
    /// `sources_off` line and a reconcile-only hand-off.
    pub sources: ResolvedProjectSources,
    /// `approvals.since` of the plane's settings: no comment created before it counts, unless
    /// one of the plane's own logins wrote it; `None` counts every comment.
    pub commands_since: Option<String>,
    /// The tables to fill.
    pub tables: Tables<P::Tracker, P::Blobs, P::Store>,
    /// The relay, marked for a project whose start sweep cannot be planned.
    pub relay: DeliveryRelay,
    /// Where each evaluation's line goes; the sweeps' go to the one [`Tables::register`] takes.
    pub sink: Sink,
    /// The plane process as the writer of the facts the evaluators build.
    pub origin: Origin,
    /// The priority reads, when the plane runs `priority_read` jobs: each loaded project's
    /// entry goes in its table, with the project's own tracker, and its `priority_read` is
    /// planned.
    pub priority: Option<PrioritySetup<P::Tracker>>,
}

/// What the loader needs for the priority reads (#323): each project's record, whose decision
/// tracker's `priority` role is read, and the table the `priority_read` handler reads.
pub struct PrioritySetup<F> {
    /// The record of each project the plane serves.
    pub records: HashMap<ProjectId, ProjectRecord>,
    /// The `priority_read` handler's projects, which the loader fills.
    pub projects: Served<PriorityProject<F>>,
}

impl<F> std::fmt::Debug for PrioritySetup<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PrioritySetup")
            .field("records", &self.records.len())
            .field("projects", &self.projects.projects())
            .finish()
    }
}

/// Starts the priority reads of `project`, whose issues are in `repository`, as
/// [`LoadSetup::priority`] serves them: its entry, reading the field through `tracker`, the
/// project's shared keeper tracker, so its ETag cache outlives each run, and its
/// `priority_read` job, planned on the setup's queue. A loader with no priority setup, or a
/// project with no record, does nothing; a plan that fails gives a `priority_failed` line, and
/// the next load plans it again.
async fn start_priority_reads<P: ProjectBuilder>(
    setup: &LoadSetup<P>,
    project: &ProjectId,
    repository: &str,
    tracker: Arc<P::Tracker>,
    report: &impl Fn(&Report),
) {
    let Some(priority) = &setup.priority else {
        return;
    };
    let Some(record) = priority.records.get(project) else {
        return;
    };
    priority.projects.set(
        project,
        PriorityProject {
            record: record.clone(),
            tracker: record.decision_tracker().clone(),
            repository: repository.to_owned(),
            fields: tracker,
        },
    );
    if let Err(error) = plan_priority_read(&setup.queue, project).await {
        report(&Report::StateSync {
            project: project.0.clone(),
            event: "priority_failed",
            error: Some(crate::serve::chain(&error)),
        });
    }
}

/// [`load_projects`] once `watch_log`, when given, has opened: the tables' plane-event appender
/// ([`Tables::plane_events`]) is set over the store first, so every evaluator it builds appends
/// the keeper's posted merge refusals. With `None` it loads at once and appends nothing.
pub async fn load_projects_after<P, S>(
    watch_log: Option<impl Future<Output = Arc<S>>>,
    loaded: mpsc::UnboundedReceiver<ProjectId>,
    setup: LoadSetup<P>,
    report: impl Fn(&Report),
) where
    S: WatchLog + 'static,
    P: ProjectBuilder,
    P::Tracker: Issues
        + Links
        + Fields
        + Statuses
        + Comments
        + Collaborators
        + Assignments
        + Reactions
        + CommentEdits
        + ArtifactReads
        + FieldHistory
        + LabelHistory
        + BlockersListing
        + MergeTracker
        + MergeTokens<P::Tracker>
        + CheckRunPosts
        + Send
        + Sync
        + 'static,
    <P::Tracker as TrackerBase>::Error: ReadFailure,
    P::Blobs: BlobStore + 'static,
    P::Store: CheckpointStore + 'static,
{
    if let Some(open) = watch_log {
        let store = open.await;
        // The loader is the one setter, so the cell is still empty.
        let _ = setup.tables.plane_events.set(appender(store));
    }
    load_projects(loaded, setup, report).await;
}

/// Builds the state-sync of each project whose id `loaded` gives, until the channel closes.
///
/// For each it reads the project's loaded settings, builds its tracker and stores with the
/// builder, builds its handle registry from its trackers as the module says, and sets its effect
/// entry, sweep (over its code repositories), commit entry and swept entry in the tables. With `tracker.state` it also sets its evaluators (approvals and the keeper on, state-sync's
/// transitions and the keeper's merges written as facts by [`LoadSetup::origin`] on the decision
/// tracker's record, with the components the settings read from labels, the merges' decisions
/// read over the facts table ([`Evaluator::with_item_facts`]), the
/// keeper's skipped poster with the built bee logins, and a `skipped_poster_off` line when there
/// are none, and the keeper's plane events appended through [`Tables::plane_events`] when it is
/// set) and hand-off (approvals on, given the project's GitHub source trackers' locators, whose
/// items' deliveries plan no pick-up and no approvals cause), and reports a `loaded` [`Report::StateSync`] line; without it, it
/// reports one `off` line and sets a reconcile-only hand-off ([`StateSync::reconcile_only`]),
/// and its sweep plans no `evaluate`. Either hand-off plans `reconcile_pull` for the pull
/// requests of its code repositories. Either way it plans the start sweep with [`plan_sweep`],
/// marking the project on the relay when that fails, with a `sweep_failed` line. With
/// [`LoadSetup::priority`], it also sets the project's priority entry over its built tracker
/// and plans its `priority_read`, with `tracker.state` or without. A project whose builder
/// fails gets one `off` line and a reconcile-only hand-off, with no evaluator, effect entry, sweep, commit
/// entry, start sweep or priority read. A project whose [`LoadSetup::sources`] entry is missing
/// or failed gets one `sources_off` line and the same reconcile-only hand-off, and nothing is
/// built for it; otherwise every tracker of its registry is built with those sources, and its
/// evaluators' settings carry them. A project with no tracked GitHub repository, or whose
/// settings have not loaded, gets one `off` line and nothing else. A project the lookup finds
/// not loaded, its settings not loaded or its probe holding it, has its mark released in
/// [`LoadSetup::announced`], so its next passing probe run announces it again; a project that
/// tracks no GitHub repository keeps its mark.
pub async fn load_projects<P>(
    mut loaded: mpsc::UnboundedReceiver<ProjectId>,
    setup: LoadSetup<P>,
    report: impl Fn(&Report),
) where
    P: ProjectBuilder,
    P::Tracker: Issues
        + Links
        + Fields
        + Statuses
        + Comments
        + Collaborators
        + Assignments
        + Reactions
        + CommentEdits
        + ArtifactReads
        + FieldHistory
        + LabelHistory
        + BlockersListing
        + MergeTracker
        + MergeTokens<P::Tracker>
        + CheckRunPosts
        + Send
        + Sync
        + 'static,
    <P::Tracker as TrackerBase>::Error: ReadFailure,
    P::Blobs: BlobStore + 'static,
    P::Store: CheckpointStore + 'static,
{
    while let Some(project) = loaded.recv().await {
        let off = |error: String| {
            report(&Report::StateSync {
                project: project.0.clone(),
                event: "off",
                error: Some(error),
            });
        };
        let Some(Tracked {
            repository,
            work_branch,
            required_ci,
            code_repositories,
            decision_tracker,
            trackers,
        }) = setup.repositories.get(&project)
        else {
            off("the project tracks no GitHub repository".to_owned());
            continue;
        };
        let AdmissionLookup::Loaded(settings) = setup.admission.get(&project) else {
            off("the project's settings have not loaded or its probe has not passed".to_owned());
            // Announced again at its next passing probe run, or at once when one passed since.
            setup.announced.release(&project);
            continue;
        };
        let reconcile_only = |error: String| {
            off(error);
            setup.tables.hand_offs.set(
                &project,
                StateSync::reconcile_only(setup.queue.clone(), project.clone(), repository.clone())
                    .with_code_repositories(code_repositories.clone()),
            );
        };
        let sources = match setup.sources.get(&project) {
            Some(Ok(sources)) => sources.clone(),
            unresolved => {
                let error = match unresolved {
                    Some(Err(error)) => error.clone(),
                    _ => "the project's sources were not resolved".to_owned(),
                };
                report(&Report::StateSync {
                    project: project.0.clone(),
                    event: "sources_off",
                    error: Some(error),
                });
                setup.tables.hand_offs.set(
                    &project,
                    StateSync::reconcile_only(
                        setup.queue.clone(),
                        project.clone(),
                        repository.clone(),
                    )
                    .with_code_repositories(code_repositories.clone()),
                );
                continue;
            }
        };
        let built = match setup.builder.build(repository, &settings, &sources) {
            Ok(built) => built,
            Err(error) => {
                reconcile_only(error);
                continue;
            }
        };
        let handles = Arc::new(TrackerHandles::from_trackers(trackers, |tracker| {
            if &tracker.tracker_key == decision_tracker {
                return Some(Arc::clone(&built.tracker));
            }
            if tracker.kind != Host::Github {
                return None;
            }
            let other = if tracker.role == TrackerRole::Source && tracker.installation_id.is_none()
            {
                // A public source with no installation is read with tokens for its target
                // tracker's repository.
                match public_source_target(trackers, tracker) {
                    Some(target) => {
                        setup
                            .builder
                            .build_source(&tracker.locator, target, &settings, &sources)
                    }
                    None => Err(String::from(
                        "the source names no installation and no GitHub target tracker",
                    )),
                }
            } else {
                setup.builder.build(&tracker.locator, &settings, &sources)
            };
            match other {
                Ok(other) => Some(other.tracker),
                Err(error) => {
                    report(&Report::StateSync {
                        project: project.0.clone(),
                        event: "handle_off",
                        error: Some(format!("the tracker `{}`: {error}", tracker.tracker_key)),
                    });
                    None
                }
            }
        }));
        let decision = match handles.tracking(decision_tracker) {
            Ok(decision) => decision,
            Err(error) => {
                reconcile_only(error.to_string());
                continue;
            }
        };
        let tables = &setup.tables;
        tables.effects.set(
            &project,
            EffectProject {
                trackers: Arc::clone(&handles),
                tracker_key: decision_tracker.clone(),
                state: settings.state.clone(),
            },
        );
        tables.sweeps.set(
            &project,
            SweepProject {
                repository: repository.clone(),
                listing: Arc::clone(&decision),
                store: Arc::clone(&built.store),
                trust: settings.trust.clone(),
                code_repositories: code_repositories.clone(),
                evaluates: settings.state.is_some(),
            },
        );
        tables
            .commits
            .set(&project, (repository.clone(), Arc::clone(&built.store)));
        tables.swept.set(&project, ());
        start_priority_reads(&setup, &project, repository, decision, &report).await;
        let Some(state) = settings.state.clone() else {
            reconcile_only("tracker.state is absent".to_owned());
            start_sweep(&setup, &project, &report).await;
            continue;
        };
        let evaluator = Evaluator::new(
            handles,
            decision_tracker.clone(),
            built.blobs,
            Settings {
                repository: repository.clone(),
                bot: built.keeper.clone(),
                peer_logins: built.peers,
                trust: settings.rule(setup.senders.roles(repository)),
                state: state.clone(),
                actions: settings.actions.for_repository(repository).clone(),
                commands_since: setup.commands_since.clone(),
                sources: sources.shared(),
            },
        )
        .with_approvals()
        .with_work_branch(work_branch.clone())
        .with_keeper(work_branch.clone(), required_ci.clone(), built.bees.clone())
        .with_head_shapes(Arc::new(PgHeadShapes::new(
            setup.queue.clone(),
            project.clone(),
        )))
        .with_sink(Arc::clone(&setup.sink));
        let evaluator = match trackers
            .iter()
            .find(|tracker| &tracker.tracker_key == decision_tracker)
        {
            Some(record) => evaluator
                .with_facts(FactWriter {
                    origin: setup.origin.clone(),
                    tracker: record.clone(),
                    components: settings.components.clone(),
                    component_names: settings.component_names.clone(),
                })
                .with_item_facts(Arc::new(PgFacts::new(setup.queue.pool().clone()))),
            None => evaluator,
        };
        let evaluator = match tables.plane_events.get() {
            Some(plane_events) => evaluator.with_plane_events(Arc::clone(plane_events)),
            None => evaluator,
        };
        if built.bees.is_empty() {
            report(&Report::StateSync {
                project: project.0.clone(),
                event: "skipped_poster_off",
                error: Some(
                    "apps names no bee, so no pull request is known to be the pipeline's and \
                     the keeper posts no mintswarm/landing skipped"
                        .to_owned(),
                ),
            });
        }
        tables.evaluators.set(&project, evaluator);
        tables.hand_offs.set(
            &project,
            StateSync::new(
                setup.queue.clone(),
                project.clone(),
                repository.clone(),
                &state.source,
                built.keeper,
            )
            .with_approvals()
            .with_code_repositories(code_repositories.clone())
            .with_source_repositories(source_repositories(trackers)),
        );
        report(&Report::StateSync {
            project: project.0.clone(),
            event: "loaded",
            error: None,
        });
        start_sweep(&setup, &project, &report).await;
    }
}

/// The locators of the GitHub trackers among `trackers` whose role is source, `owner/name`.
fn source_repositories(trackers: &[Tracker]) -> Vec<String> {
    trackers
        .iter()
        .filter(|tracker| tracker.role == TrackerRole::Source && tracker.kind == Host::Github)
        .map(|tracker| tracker.locator.clone())
        .collect()
}

/// Plans the start sweep of `project` with [`plan_sweep`], marking the project on the relay
/// when that fails, with a `sweep_failed` line.
async fn start_sweep<P: ProjectBuilder>(
    setup: &LoadSetup<P>,
    project: &ProjectId,
    report: &impl Fn(&Report),
) {
    if let Err(error) = plan_sweep(&setup.queue, project).await {
        report(&Report::StateSync {
            project: project.0.clone(),
            event: "sweep_failed",
            error: Some(crate::serve::chain(&error)),
        });
        setup.relay.mark(project);
    }
}

/// The ingest's hand-off into each loaded project's [`StateSync`], through a bounded channel. A
/// clone is a handle on the same channel and marks.
#[derive(Clone)]
pub struct DeliveryRelay {
    sender: mpsc::Sender<(ProjectId, Normalised)>,
    hand_offs: Served<StateSync>,
    swept: Served<()>,
    marks: Arc<Mutex<BTreeSet<ProjectId>>>,
    wake: Arc<Notify>,
}

impl std::fmt::Debug for DeliveryRelay {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DeliveryRelay")
            .field("marks", &self.marked())
            .finish()
    }
}

/// The relay's receiving end, which [`RelayDrain::run`] drains.
#[derive(Debug)]
pub struct RelayDrain {
    receiver: mpsc::Receiver<(ProjectId, Normalised)>,
    relay: DeliveryRelay,
}

impl DeliveryRelay {
    /// A relay into the hand-offs of `hand_offs`, planning a sweep for a marked project of
    /// `swept`, holding up to `capacity` deliveries, and its drain.
    pub fn new(
        hand_offs: Served<StateSync>,
        swept: Served<()>,
        capacity: usize,
    ) -> (Self, RelayDrain) {
        let (sender, receiver) = mpsc::channel(capacity.max(1));
        let relay = Self {
            sender,
            hand_offs,
            swept,
            marks: Arc::default(),
            wake: Arc::new(Notify::new()),
        };
        let drain = RelayDrain {
            receiver,
            relay: relay.clone(),
        };
        (relay, drain)
    }

    /// The ingest hook: it puts each delivery on the channel without waiting, and marks the
    /// delivery's project for a sweep when the channel is full or closed.
    pub fn hand_off(&self) -> HandOff {
        let relay = self.clone();
        Arc::new(move |project: &ProjectId, delivery: &Normalised| {
            if relay
                .sender
                .try_send((project.clone(), delivery.clone()))
                .is_err()
            {
                relay.mark(project);
            }
        })
    }

    /// Marks `project` for a sweep, and wakes the drain to plan it.
    pub fn mark(&self, project: &ProjectId) {
        self.lock().insert(project.clone());
        self.wake.notify_one();
    }

    /// Marks every loaded project for a sweep, for a delivery lost before it was stored, whose
    /// project is unknown.
    pub fn mark_loaded(&self) {
        let loaded = self.hand_offs.projects();
        if loaded.is_empty() {
            return;
        }
        self.lock().extend(loaded);
        self.wake.notify_one();
    }

    /// The projects marked for a sweep.
    pub fn marked(&self) -> Vec<ProjectId> {
        self.lock().iter().cloned().collect()
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, BTreeSet<ProjectId>> {
        // The set holds plain values, so a panic elsewhere leaves nothing half-written.
        self.marks.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl RelayDrain {
    /// Hands each delivery to its project's [`StateSync::on_delivery`], skipping a project not
    /// loaded yet, whose start sweep will cover it; and plans a sweep for each marked project
    /// that is swept when woken and every [`SWEEP_RETRY`], clearing a mark once its sweep is
    /// planned. The mark of a loaded project that is not swept, one whose builder failed, is
    /// cleared with no sweep.
    /// A failed hand-off marks its project, with a `hand_off_failed` line, and a sweep that
    /// cannot be planned gives a `sweep_failed` line. It runs until dropped.
    pub async fn run(mut self, queue: PgJobQueue, report: impl Fn(&Report)) {
        let mut retry = tokio::time::interval(SWEEP_RETRY);
        retry.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut open = true;
        loop {
            tokio::select! {
                next = self.receiver.recv(), if open => match next {
                    Some((project, delivery)) => self.relay_one(&project, &delivery, &report).await,
                    None => open = false,
                },
                () = self.relay.wake.notified() => self.sweep_marked(&queue, &report).await,
                _ = retry.tick() => self.sweep_marked(&queue, &report).await,
            }
        }
    }

    async fn relay_one(
        &self,
        project: &ProjectId,
        delivery: &Normalised,
        report: &impl Fn(&Report),
    ) {
        let Some(hand_off) = self.relay.hand_offs.get(project) else {
            return;
        };
        if let Err(error) = hand_off.on_delivery(delivery).await {
            report(&Report::StateSync {
                project: project.0.clone(),
                event: "hand_off_failed",
                error: Some(crate::serve::chain(&error)),
            });
            self.relay.mark(project);
        }
    }

    async fn sweep_marked(&self, queue: &PgJobQueue, report: &impl Fn(&Report)) {
        for project in self.relay.marked() {
            if self.relay.swept.get(&project).is_none() {
                if self.relay.hand_offs.get(&project).is_some() {
                    self.relay.lock().remove(&project);
                }
                continue;
            }
            match plan_sweep(queue, &project).await {
                Ok(_) => {
                    self.relay.lock().remove(&project);
                }
                Err(error) => report(&Report::StateSync {
                    project: project.0.clone(),
                    event: "sweep_failed",
                    error: Some(crate::serve::chain(&error)),
                }),
            }
        }
    }
}

/// Plans the pair of each of `issues` of `project`, whose issues are in `repository`
/// (`owner/name`): its `reconcile` and the `evaluate` it blocks, with `entry` at
/// [`TRIGGERED_PRIORITY`] ([`plan_pair`]): one evaluation each, after the number's DAG row is
/// current, with no settle repeat and no blocker report for an entry with the sweep cause,
/// ahead of any sweep backlog. A running `serve` that has loaded the project runs them. Stops at
/// the first queue error.
pub async fn plan_issues(
    queue: &PgJobQueue,
    project: &ProjectId,
    repository: &str,
    issues: &[IssueNumber],
    entry: &Entry,
) -> Result<Vec<(ItemKey, Pair)>, PgJobQueueError> {
    let mut planned = Vec::with_capacity(issues.len());
    for issue in issues {
        let key = ItemKey::new(project.clone(), repository, issue.clone());
        let pair = plan_pair(queue, &key, Some(entry), TRIGGERED_PRIORITY).await?;
        planned.push((key, pair));
    }
    Ok(planned)
}

/// Plans the `evaluate` job of each of `pulls` of `project` alone, with the PR cause
/// ([`Entry::pull`]) at [`TRIGGERED_PRIORITY`] ([`plan_evaluate`]), as a delivery on a pull
/// request plans it, so the keeper evaluates it. A running `serve` that has loaded the project
/// runs them. Stops at the first queue error.
pub async fn plan_pulls(
    queue: &PgJobQueue,
    project: &ProjectId,
    pulls: &[IssueNumber],
) -> Result<Vec<(IssueNumber, Coalesced)>, PgJobQueueError> {
    let entry = Entry::pull();
    let mut planned = Vec::with_capacity(pulls.len());
    for pull in pulls {
        let job = plan_evaluate(queue, project, pull.clone(), &entry, TRIGGERED_PRIORITY).await?;
        planned.push((pull.clone(), job));
    }
    Ok(planned)
}

/// The `state-sync` and `approvals` subcommands' exit code for a refusal before the database: a
/// bad argument, unusable settings, a repository no project names, or a project that tracks no
/// GitHub repository.
pub const REFUSED: u8 = 2;

/// The `state-sync` and `approvals` subcommands' exit code for a database failure.
pub const FAILED: u8 = 1;

/// How often [`run_one_shot`] and [`run_approvals`] read whether the queue's schema is ready.
const OPEN_INTERVAL: Duration = Duration::from_millis(100);

/// The project of `config` that names `repo`, the repository whose issues it tracks, and its
/// database, with every refusal a one-shot subcommand makes before the database: a zero number
/// among `numbers`, a repository no project names, a project that tracks no GitHub repository,
/// and unusable database settings.
fn one_shot_target(
    config: &mintswarm_config::PlaneConfig,
    repo: &str,
    numbers: &[u64],
) -> Result<(ProjectId, String, mintswarm_core::plane::Config), String> {
    if numbers.contains(&0) {
        return Err("a number must be at least 1".to_owned());
    }
    let routes = mintswarm_core::projects::ProjectRoutes::new(&config.projects)
        .map_err(|error| error.to_string())?;
    let project = match routes.route(mintswarm_domain::hosting::Host::Github, repo) {
        mintswarm_core::projects::Route::Project(project) => project.clone(),
        _ => return Err(format!("no project names the repository {repo:?}")),
    };
    let repository = config
        .projects
        .iter()
        .find(|record| record.id() == &project)
        .and_then(crate::serve::tracked_repository)
        .ok_or_else(|| "the project tracks no GitHub repository".to_owned())?;
    let database =
        mintswarm_core::plane::database_config(&config.database).map_err(|e| e.to_string())?;
    Ok((project, repository, database))
}

/// The lines of the pairs `planned` of `project`: `planned reconcile:<project>:<repository>#<n>
/// <job id>`, then `planned evaluate:<project>:<n> <job id>`, per issue.
fn pair_lines(project: &ProjectId, planned: Vec<(ItemKey, Pair)>) -> Vec<String> {
    let mut lines = Vec::new();
    for (key, pair) in planned {
        lines.push(format!(
            "planned {} {}",
            reconcile_key(&key),
            pair.reconcile.job().0
        ));
        if let Some(evaluate) = &pair.evaluate {
            lines.push(format!(
                "planned {} {}",
                evaluate_key(project, key.issue()),
                evaluate.job().0
            ));
        }
    }
    lines
}

/// Writes `lines` to `stdout`, one per line; whether all were written.
fn write_lines(stdout: &mut impl Write, lines: &[String]) -> bool {
    lines.iter().all(|line| writeln!(stdout, "{line}").is_ok())
}

/// Runs `state-sync` for `issues` of the repository `repo` (`owner/name`) on the plane of
/// `config`: finds the project that names `repo` and the repository whose issues it tracks, opens
/// the job queue on its database and plans each issue's pair with [`plan_issues`] and the sweep
/// cause, writing `planned reconcile:<project>:<repository>#<n> <job id>`, then
/// `planned evaluate:<project>:<n> <job id>`, per issue to `stdout`. Gives 0 when done,
/// [`REFUSED`] for a refusal before the database and [`FAILED`] for a database failure, each
/// with one `mintswarm-server state-sync: ` line on `stderr`.
pub async fn run_one_shot(
    config: &mintswarm_config::PlaneConfig,
    repo: &str,
    issues: &[u64],
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> u8 {
    let mut fail = |code: u8, error: &str| {
        // Nothing more can be done when stderr fails too; the exit code still says it.
        let _ = writeln!(stderr, "mintswarm-server state-sync: {error}");
        code
    };
    let (project, repository, database) = match one_shot_target(config, repo, issues) {
        Ok(target) => target,
        Err(error) => return fail(REFUSED, &error),
    };
    let queue = match open_queue(&database).await {
        Ok(queue) => queue,
        Err(error) => return fail(FAILED, &error),
    };
    let issues: Vec<IssueNumber> = issues.iter().copied().map(IssueNumber).collect();
    let entry = Entry::of(Cause::Sweep);
    match plan_issues(&queue, &project, &repository, &issues, &entry).await {
        Ok(planned) => {
            if !write_lines(stdout, &pair_lines(&project, planned)) {
                return fail(FAILED, "stdout cannot be written");
            }
            0
        }
        Err(error) => fail(FAILED, &crate::serve::chain(&error)),
    }
}

/// Runs `approvals` for `issues` and the pull requests `pulls` of the repository `repo`
/// (`owner/name`) on the plane of `config`, as [`run_one_shot`] does: each issue's pair with
/// the sweep's entry ([`Entry::swept`]), state-sync's sweep cause and the approvals cause, through
/// [`plan_issues`], writing its two lines, then each pull request's `evaluate` alone with the PR
/// cause through [`plan_pulls`], writing `planned evaluate:<project>:<n> <job id>`. Gives 0 when
/// done, [`REFUSED`] for a refusal before the database and [`FAILED`] for a database failure,
/// each with one `mintswarm-server approvals: ` line on `stderr`.
pub async fn run_approvals(
    config: &mintswarm_config::PlaneConfig,
    repo: &str,
    issues: &[u64],
    pulls: &[u64],
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> u8 {
    let mut fail = |code: u8, error: &str| {
        // Nothing more can be done when stderr fails too; the exit code still says it.
        let _ = writeln!(stderr, "mintswarm-server approvals: {error}");
        code
    };
    let numbers: Vec<u64> = issues.iter().chain(pulls).copied().collect();
    let (project, repository, database) = match one_shot_target(config, repo, &numbers) {
        Ok(target) => target,
        Err(error) => return fail(REFUSED, &error),
    };
    let queue = match open_queue(&database).await {
        Ok(queue) => queue,
        Err(error) => return fail(FAILED, &error),
    };
    let issues: Vec<IssueNumber> = issues.iter().copied().map(IssueNumber).collect();
    let pulls: Vec<IssueNumber> = pulls.iter().copied().map(IssueNumber).collect();
    let mut lines = match plan_issues(&queue, &project, &repository, &issues, &Entry::swept()).await
    {
        Ok(planned) => pair_lines(&project, planned),
        Err(error) => return fail(FAILED, &crate::serve::chain(&error)),
    };
    match plan_pulls(&queue, &project, &pulls).await {
        Ok(planned) => lines.extend(planned.into_iter().map(|(pull, job)| {
            format!("planned {} {}", evaluate_key(&project, &pull), job.job().0)
        })),
        Err(error) => {
            // The issues planned before the failure still run; say what was planned.
            let _ = write_lines(stdout, &lines);
            return fail(FAILED, &crate::serve::chain(&error));
        }
    }
    if !write_lines(stdout, &lines) {
        return fail(FAILED, "stdout cannot be written");
    }
    0
}

/// The job queue on `database`, once its schema is ready, or the first reason it is not.
async fn open_queue(database: &mintswarm_core::plane::Config) -> Result<PgJobQueue, String> {
    let (failed, first) = tokio::sync::oneshot::channel();
    let failed = Mutex::new(Some(failed));
    let open = mintswarm_core::plane::open_job_queue(database, OPEN_INTERVAL, move |error| {
        if let Some(failed) = failed.lock().unwrap_or_else(PoisonError::into_inner).take() {
            let _ = failed.send(crate::serve::chain(error));
        }
    })
    .map_err(|error| crate::serve::chain(&error))?;
    tokio::select! {
        queue = open => Ok(queue),
        Ok(error) = first => Err(error),
    }
}
