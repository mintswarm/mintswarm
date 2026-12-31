//! The admission settings read and the trust loop: a `LocationTrustSource` reading a project's
//! settings location and its definitions location over a scripted host, the settings it reads, a
//! trusted author classed MAINTAINER through `Ingest` in every repository of the project, the
//! re-read on a settings push and on the periodic head check, the cache that serves an unchanged
//! head with no settings read, the loop's waits and reports under paused tokio time, one project's
//! failure leaving the others' deliveries ingested, the not-loaded lookup, the count of each
//! head check as a poll by its result, and the item-less counts of its transient retries and its
//! rate-limited requests.
//!
//! The project names two code repositories, `acme/widgets` and `acme/gadgets`, its settings
//! location in `acme/settings` and its definitions location in `acme/defs`, so each read's
//! commit and repository can be told apart.

#![cfg(test)]

use std::collections::{BTreeSet, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, SystemTime};

use mintswarm_config::{Action, People, Trust, TrustPermission};
use mintswarm_core::pins::{HostedLocations, HostedRepo, PinHost};
use mintswarm_core::probe::ProbeVerdict;
use mintswarm_core::projects::ProjectRoutes;
use mintswarm_core::testing::host::FakeHost;
use mintswarm_core::testing::project::{parts, record};
use mintswarm_core::totals::{
    OPERATIONAL, POLLS, PollResult, PollSource, Polls, SeriesValue, Totals, TotalsObserver,
};
use mintswarm_core::watch::{
    AdmissionLookup, AdmissionSettings, ComponentLabels, ComponentNames, Filter, Ingest,
    LocationTrustSource, MemoryWatchLog, Normalised, PERMANENT_RETRY, ProjectActions,
    ProjectAdmission, ProjectSenders, ReadTrustError, SETTINGS_CHECK, SenderClasses, Senders,
    SettingsAdmission, SettingsMarks, TRANSIENT_RETRY_MIN, TrustError, TrustReport, TrustSource,
    WEBHOOK_KIND, WatchLog, read_admission_settings, read_error, settings_push, trust_loop,
};
use mintswarm_domain::field::FieldSource;
use mintswarm_domain::hosting::{Host, RepoReadError};
use mintswarm_domain::ids::{InstallationId, MappingName, ProjectId, RevId, TrackerKey};
use mintswarm_domain::project::{
    AppRole, Installation, Location, ProjectRecord, Tracker, TrackerRole,
};
use mintswarm_domain::tracker::{IssueType, Kinds, Login};
use mintswarm_domain::vcs::{BranchName, Listing, RepoPath};
use mintswarm_github::observe::{Observed, Operation, Outcome, RateResource, RequestObserver};
use mintswarm_proto::watch::v1::{ActorClass, WatchFilter};
use serde_json::json;
use tokio::sync::{Notify, mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::Instant;

const WIDGETS: &str = "acme/widgets";
const GADGETS: &str = "acme/gadgets";
const SETTINGS_REPO: &str = "acme/settings";
const SETTINGS_REF: &str = "mintswarm-settings";
/// The settings location's directory in its repository.
const SETTINGS_DIR: &str = "factory";
const DEFINITIONS_REPO: &str = "acme/defs";
const DEFINITIONS_REF: &str = "main";
const WORK_BRANCH: &str = "trunk";
const SETTINGS_HEAD: &str = "1111111111111111111111111111111111111111";
const NEXT_HEAD: &str = "2222222222222222222222222222222222222222";
const DEFINITIONS_HEAD: &str = "3333333333333333333333333333333333333333";
const WORK_HEAD: &str = "4444444444444444444444444444444444444444";
const HEAD: &str = "0123456789abcdef0123456789abcdef01234567";
const PLANE: &str = "mintswarm-dev-keeper[bot]";
const BEE: &str = "mintswarm-dev-bee[bot]";
const KEEPER_SLUG: &str = "mintswarm-dev-keeper";

/// The smallest `settings.yaml` the read accepts, with a 45-second de-admission grace.
const SETTINGS: &str = "pipeline:
  deadmission_grace_seconds: 45
  plan:
    approval:
      mode: human
  plan-review: { max_rounds: 3 }
  design-review: { max_rounds: 3 }
  decomposition-review: { max_rounds: 3 }
  review: { max_rounds: 5 }
  landing:
    mode: human
    footprint: { lines_factor: 1.5 }
actions:
  approve_plan: { people: issue_owner, apps: [] }
";

/// The mapping `default`: kinds from issue types, the state in labels mode, the short title in
/// field mode and components in labels mode.
const MAPPING: &str = "kinds:
  source: issue_types
  design:         { issue_type: Design }
  plan:           { issue_type: Plan }
  implementation: { issue_type: Task }
components:
  source: labels
  label: \"component:{name}\"
state:
  source: labels
  label: \"s:{option}\"
  status: off
  options:
    - { name: none }
    - { name: queued }
    - { name: blocked }
    - { name: planning }
    - { name: awaiting approval }
    - { name: implementing }
    - { name: in review }
    - { name: awaiting merge }
    - { name: escalated }
    - { name: done }
short_title:
  source: field
  field: msw-short-title
  label: \"t:{option}\"
";

/// The repository settings of `acme/widgets`: the keeper may merge.
const WIDGETS_SETTINGS: &str = "actions:\n  merge: { people: none, apps: [keeper] }\n";

fn login(name: &str) -> Login {
    Login(name.to_owned())
}

/// `trust.yaml` trusting `authors` to set `mintswarm`.
fn trust_yaml(authors: &[&str]) -> String {
    format!(
        "ingest:\n  trusted:\n    labels: [mintswarm]\n    authors: [{}]\n",
        authors.join(", ")
    )
}

/// The project `widgets`: code repositories `acme/widgets` and `acme/gadgets` on `trunk`, the
/// tracker `acme/widgets`, settings at `factory` of `acme/settings` on `mintswarm-settings` and
/// definitions at `.mintswarm` of `acme/defs` on `main`, with no installations.
fn widgets() -> ProjectRecord {
    project_of(&[WIDGETS, GADGETS], Vec::new())
}

/// The project [`widgets`] describes, with `repositories` as its code repositories, on `trunk`,
/// and `installations` as its installations.
fn project_of(repositories: &[&str], installations: Vec<Installation>) -> ProjectRecord {
    let repositories: Vec<(&str, &str)> = repositories
        .iter()
        .map(|repository| (*repository, WORK_BRANCH))
        .collect();
    let mut parts = parts("widgets", &repositories, WIDGETS);
    parts.settings = Some(Location {
        host: Host::Github,
        repository: SETTINGS_REPO.to_owned(),
        git_ref: BranchName(SETTINGS_REF.to_owned()),
        path: SETTINGS_DIR.to_owned(),
        installation_id: None,
    });
    parts.definitions = Location {
        host: Host::Github,
        repository: DEFINITIONS_REPO.to_owned(),
        git_ref: BranchName(DEFINITIONS_REF.to_owned()),
        path: ".mintswarm".to_owned(),
        installation_id: None,
    };
    parts.installations = installations;
    ProjectRecord::new(parts).expect("a valid project record")
}

/// The GitHub installation `id` on `account`, playing `role`, if any.
fn installation(id: i64, account: &str, role: Option<AppRole>) -> Installation {
    Installation {
        host: Host::Github,
        id: InstallationId(id),
        account: login(account),
        role,
    }
}

/// The id of [`widgets`].
fn project() -> ProjectId {
    widgets().id().clone()
}

/// Puts the settings documents at `commit` of the settings location, with `mapping` as the
/// mapping `default` and `trust` as `trust.yaml`.
fn put_settings(host: &FakeHost, commit: &str, mapping: &str, trust: &str) {
    let put = |name: &str, text: &str| {
        host.put_file(
            SETTINGS_REPO,
            commit,
            &format!("{SETTINGS_DIR}/{name}"),
            text,
        );
    };
    put("settings.yaml", SETTINGS);
    put("mappings/default.yaml", mapping);
    put("trust.yaml", trust);
    put("repository-settings/acme--widgets.yaml", WIDGETS_SETTINGS);
}

/// Puts the definitions at `commit` of the definitions location: `acme/widgets` declares
/// `core` and `acme/gadgets` declares `docs`.
fn put_definitions(host: &FakeHost, commit: &str) {
    let put = |name: &str, text: &str| {
        host.put_file(
            DEFINITIONS_REPO,
            commit,
            &format!(".mintswarm/{name}"),
            text,
        );
    };
    put("definitions.yaml", "{}\n");
    put(
        "repositories/acme--widgets.yaml",
        "components:\n  core:\n    paths: [\"core/**\"]\n",
    );
    put(
        "repositories/acme--gadgets.yaml",
        "components:\n  docs:\n    paths: [\"docs/**\"]\n",
    );
}

/// A host whose settings location's head is `SETTINGS_HEAD`, trusting `alice`, whose
/// definitions location's head is `DEFINITIONS_HEAD`, and whose code repositories' work branches
/// are at `WORK_HEAD`.
fn scripted_host() -> Arc<CountingHost> {
    let host = CountingHost::default();
    host.inner
        .set_head(SETTINGS_REPO, SETTINGS_REF, SETTINGS_HEAD);
    put_settings(&host.inner, SETTINGS_HEAD, MAPPING, &trust_yaml(&["alice"]));
    host.inner
        .set_head(DEFINITIONS_REPO, DEFINITIONS_REF, DEFINITIONS_HEAD);
    put_definitions(&host.inner, DEFINITIONS_HEAD);
    host.inner.set_head(WIDGETS, WORK_BRANCH, WORK_HEAD);
    host.inner.set_head(GADGETS, WORK_BRANCH, WORK_HEAD);
    Arc::new(host)
}

/// Moves the settings location's head to `NEXT_HEAD`, which trusts `authors`.
fn push_settings(host: &CountingHost, authors: &[&str]) {
    put_settings(&host.inner, NEXT_HEAD, MAPPING, &trust_yaml(authors));
    host.inner.set_head(SETTINGS_REPO, SETTINGS_REF, NEXT_HEAD);
}

/// A [`FakeHost`] that counts the files it reads and the heads it resolves, and when strict
/// fails every read outside the settings location, its repository, its ref's head and its
/// directory, with [`RepoReadError::Unexpected`].
#[derive(Debug, Default)]
struct CountingHost {
    inner: FakeHost,
    reads: AtomicUsize,
    heads: AtomicUsize,
    strict: AtomicBool,
}

impl CountingHost {
    /// The files read so far.
    fn reads(&self) -> usize {
        self.reads.load(Ordering::SeqCst)
    }

    /// The heads resolved so far.
    fn heads(&self) -> usize {
        self.heads.load(Ordering::SeqCst)
    }

    /// Fails every read outside the settings location from now on.
    fn strict(&self) {
        self.strict.store(true, Ordering::SeqCst);
    }

    fn is_strict(&self) -> bool {
        self.strict.load(Ordering::SeqCst)
    }

    /// Whether a read of `path` at `rev` of `repo` is inside the settings location: its
    /// repository, the head of its ref and its directory.
    async fn inside(&self, repo: &HostedRepo, rev: &RevId, path: &[u8]) -> bool {
        let settings = HostedRepo {
            host: Host::Github,
            repository: SETTINGS_REPO.to_owned(),
        };
        let head = self
            .inner
            .branch_head(&settings, &BranchName(SETTINGS_REF.to_owned()))
            .await;
        let under = path == SETTINGS_DIR.as_bytes()
            || path.starts_with(format!("{SETTINGS_DIR}/").as_bytes());
        repo.repository.eq_ignore_ascii_case(SETTINGS_REPO) && head.as_ref() == Ok(rev) && under
    }
}

impl PinHost for CountingHost {
    async fn branch_head(
        &self,
        repo: &HostedRepo,
        branch: &BranchName,
    ) -> Result<RevId, RepoReadError> {
        self.heads.fetch_add(1, Ordering::SeqCst);
        let inside =
            repo.repository.eq_ignore_ascii_case(SETTINGS_REPO) && branch.0 == SETTINGS_REF;
        if self.is_strict() && !inside {
            return Err(RepoReadError::Unexpected);
        }
        self.inner.branch_head(repo, branch).await
    }

    async fn read_file(
        &self,
        repo: &HostedRepo,
        rev: &RevId,
        path: &RepoPath,
    ) -> Result<Option<Vec<u8>>, RepoReadError> {
        self.reads.fetch_add(1, Ordering::SeqCst);
        if self.is_strict() && !self.inside(repo, rev, &path.0).await {
            return Err(RepoReadError::Unexpected);
        }
        self.inner.read_file(repo, rev, path).await
    }

    async fn list_files(
        &self,
        repo: &HostedRepo,
        rev: &RevId,
        dir: &str,
    ) -> Result<Listing, RepoReadError> {
        if self.is_strict() && !self.inside(repo, rev, dir.as_bytes()).await {
            return Err(RepoReadError::Unexpected);
        }
        self.inner.list_files(repo, rev, dir).await
    }
}

/// The plane's slug-to-role pairs: the keeper only.
fn pairs() -> Vec<(String, AppRole)> {
    vec![(KEEPER_SLUG.to_owned(), AppRole::Keeper)]
}

/// The source of [`widgets`] over `host`, as the keeper with the bee.
fn source(host: &Arc<CountingHost>) -> LocationTrustSource<CountingHost> {
    LocationTrustSource::new(
        Arc::clone(host),
        widgets(),
        pairs(),
        login(PLANE),
        &[login(BEE)],
    )
}

fn base() -> Senders {
    Senders::new(&Trust::default(), vec![login(PLANE)])
}

/// Senders over the routes of `records`, classing with [`base`] until a project loads.
fn senders(records: &[ProjectRecord]) -> ProjectSenders {
    ProjectSenders::new(
        base(),
        ProjectRoutes::new(records).expect("no repository is shared"),
    )
}

/// Ingest over a fresh memory store, classing with `senders`.
fn ingest(senders: &ProjectSenders) -> (Arc<MemoryWatchLog>, Ingest<MemoryWatchLog>) {
    let store = Arc::new(MemoryWatchLog::new());
    let (head, _) = watch::channel(None);
    let ingest = Ingest::new(Arc::clone(&store), Arc::new(head), senders.clone());
    (store, ingest)
}

/// An `issue_comment` body on `repository` sent by the user `sender`.
fn body(repository: &str, sender: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "action": "created",
        "sender": { "login": sender, "type": "User" },
        "repository": { "full_name": repository },
    }))
    .expect("the body serialises")
}

/// A `push` body moving `branch` of `repository`.
fn push_body(repository: &str, branch: &str) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "ref": format!("refs/heads/{branch}"),
        "before": WORK_HEAD,
        "after": NEXT_HEAD,
        "sender": { "login": "alice", "type": "User" },
        "repository": { "full_name": repository },
    }))
    .expect("the body serialises")
}

/// The classes of the stored webhook events, in order, by repository.
async fn classes(store: &MemoryWatchLog) -> Vec<(String, ActorClass)> {
    let filter = Filter::new(WatchFilter {
        kinds: vec![WEBHOOK_KIND.to_owned()],
        ..WatchFilter::default()
    })
    .expect("a valid filter");
    let page = store
        .read_after(None, &filter, 100, false)
        .await
        .expect("the store reads");
    page.events
        .iter()
        .filter(|event| event.attributes.get("event").map(String::as_str) != Some("push"))
        .map(|event| {
            let repository = event
                .subject
                .as_ref()
                .map(|subject| subject.repository.clone())
                .unwrap_or_default();
            let class = event.actor.as_ref().expect("an actor").class();
            (repository, class)
        })
        .collect()
}

/// Ingests one comment by `sender` on each of `repositories`, numbering the deliveries from
/// `first`.
async fn comment_on(ingest: &Ingest<MemoryWatchLog>, first: usize, deliveries: &[(&str, &str)]) {
    for (n, (repository, sender)) in deliveries.iter().enumerate() {
        ingest
            .ingest(
                &format!("d-{}", first + n),
                "issue_comment",
                body(repository, sender),
                SystemTime::now(),
                None,
            )
            .await
            .expect("the delivery is stored");
    }
}

/// One running trust loop: its reports, its wake and its task, aborted on drop.
struct Running {
    reports: mpsc::UnboundedReceiver<TrustReport>,
    seen: Vec<TrustReport>,
    /// The totals the loop counts its head checks in.
    totals: Arc<Totals>,
    task: JoinHandle<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl Running {
    /// Starts `source`'s loop for `project`, woken by `wake`.
    fn start(
        source: impl TrustSource + 'static,
        project: ProjectId,
        senders: &ProjectSenders,
        admission: &ProjectAdmission,
        wake: Arc<Notify>,
    ) -> Self {
        Self::start_counting(
            source,
            project,
            senders,
            admission,
            wake,
            Arc::new(Totals::new()),
        )
    }

    /// [`Running::start`], counting into `totals`.
    fn start_counting(
        source: impl TrustSource + 'static,
        project: ProjectId,
        senders: &ProjectSenders,
        admission: &ProjectAdmission,
        wake: Arc<Notify>,
        totals: Arc<Totals>,
    ) -> Self {
        let (sent, reports) = mpsc::unbounded_channel();
        let senders = senders.clone();
        let admission = admission.clone();
        let polls = Polls::new(Arc::clone(&totals));
        let task = tokio::spawn(async move {
            trust_loop(
                source,
                &project,
                &senders,
                &admission,
                &wake,
                &polls,
                |report| {
                    let _ = sent.send(report);
                },
            )
            .await;
        });
        Self {
            reports,
            seen: Vec::new(),
            totals,
            task,
        }
    }

    /// The head checks counted so far, as changed, unchanged and failed.
    fn polls(&self) -> (u64, u64, u64) {
        let count = |result: PollResult| {
            self.totals
                .points()
                .into_iter()
                .filter(|point| {
                    point.name == POLLS.name
                        && point.labels.iter().eq([
                            ("result", result.as_str()),
                            ("source", PollSource::TrustLoop.as_str()),
                        ])
                })
                .map(|point| match point.value {
                    SeriesValue::Counter(value) => value,
                    other => panic!("not a counter: {other:?}"),
                })
                .sum::<u64>()
        };
        (
            count(PollResult::Changed),
            count(PollResult::Unchanged),
            count(PollResult::Failed),
        )
    }

    /// The loop's item-less counts, as `(kind, class, value)`, sorted.
    fn operational(&self) -> Vec<(String, String, u64)> {
        let mut series: Vec<_> = self
            .totals
            .points()
            .into_iter()
            .filter(|point| point.name == OPERATIONAL.name)
            .map(|point| {
                let labels = point.labels.to_owned_map();
                assert_eq!(labels["source"], "trust_loop", "{labels:?}");
                let SeriesValue::Counter(value) = point.value else {
                    panic!("not a counter");
                };
                (
                    labels["kind"].clone(),
                    labels.get("class").cloned().unwrap_or_default(),
                    value,
                )
            })
            .collect();
        series.sort();
        series
    }

    /// Waits for the next report that `until` accepts, keeping every report seen.
    async fn until(&mut self, until: impl Fn(&TrustReport) -> bool) {
        loop {
            // A day of the paused clock bounds the wait, so a report that never comes fails the
            // test rather than advancing the clock for ever.
            let report = tokio::time::timeout(Duration::from_secs(86_400), self.reports.recv())
                .await
                .unwrap_or_else(|_| panic!("no awaited report came; seen {:?}", self.seen))
                .expect("the loop runs");
            let done = until(&report);
            self.seen.push(report);
            if done {
                return;
            }
        }
    }

    /// Waits for [`TrustReport::Ready`].
    async fn ready(&mut self) {
        self.until(|report| *report == TrustReport::Ready).await;
    }
}

/// Lets the spawned loops run what they can without moving the paused clock.
async fn settle() {
    for _ in 0..200 {
        tokio::task::yield_now().await;
    }
}

/// The admission entry of [`widgets`].
/// An admission table in which the project `widgets` has passed its probe, so its lookup waits on
/// its settings alone.
fn probed() -> ProjectAdmission {
    let admission = ProjectAdmission::default();
    admission.record_verdict(&project(), ProbeVerdict::Passed);
    admission
}

fn entry(admission: &ProjectAdmission) -> Arc<AdmissionSettings> {
    match admission.get(&project()) {
        AdmissionLookup::Loaded(settings) => settings,
        AdmissionLookup::NotLoaded => panic!("the admission settings have not loaded"),
    }
}

/// The settings-push hook `serve` gives its ingest, over `marks`.
fn marking(marks: &SettingsMarks) -> mintswarm_core::watch::HandOff {
    let marks = marks.clone();
    Arc::new(move |project: &ProjectId, normalised: &Normalised| {
        if let Some((repository, branch)) = settings_push(normalised) {
            marks.pushed(project, &repository, &branch);
        }
    })
}

#[tokio::test(start_paused = true)]
async fn a_trusted_author_at_the_settings_location_is_a_maintainer_in_every_repository() {
    let host = scripted_host();
    let senders = senders(&[widgets()]);
    let admission = probed();
    let marks = SettingsMarks::default();
    let wake = marks.register(&widgets());
    let mut running = Running::start(source(&host), project(), &senders, &admission, wake);
    running.ready().await;
    assert_eq!(
        running.seen,
        [TrustReport::Loaded { authors: 1 }, TrustReport::Ready]
    );
    let settings = entry(&admission);
    assert_eq!(settings.trust.authors, [login("alice")]);
    assert_eq!(settings.trust.labels, ["mintswarm"]);
    // The Apps mintswarm works as are trusted without a settings entry.
    assert_eq!(settings.trust.own, [login(PLANE), login(BEE)]);

    let (store, ingest) = ingest(&senders);
    comment_on(
        &ingest,
        0,
        &[
            (WIDGETS, "alice"),
            (GADGETS, "alice"),
            (SETTINGS_REPO, "alice"),
            (WIDGETS, "bob"),
        ],
    )
    .await;
    assert_eq!(
        classes(&store).await,
        [
            (WIDGETS.to_owned(), ActorClass::Maintainer),
            (GADGETS.to_owned(), ActorClass::Maintainer),
            (SETTINGS_REPO.to_owned(), ActorClass::Maintainer),
            (WIDGETS.to_owned(), ActorClass::Person),
        ]
    );
    // The repository resolves to its project in any ASCII case, as GitHub compares it.
    let resolved = senders
        .routes()
        .project_of(Host::Github, "ACME/Gadgets")
        .expect("the repository routes to its project");
    assert_eq!(admission.get(resolved), AdmissionLookup::Loaded(settings));
}

#[tokio::test]
async fn the_settings_hold_trust_kinds_grace_state_short_title_actions_and_their_commit() {
    let host = scripted_host();
    let reads = HostedLocations::new(&*host);
    let settings = read_admission_settings(
        &reads,
        &widgets(),
        &RevId(SETTINGS_HEAD.to_owned()),
        &pairs(),
    )
    .await
    .expect("the settings read");
    assert_eq!(settings.trust.authors, [login("alice")]);
    assert!(settings.trust.own.is_empty(), "the read names no App");
    assert_eq!(
        settings.kinds,
        Kinds::issue_types([
            (IssueType::Design, "Design".to_owned()),
            (IssueType::Plan, "Plan".to_owned()),
            (IssueType::Implementation, "Task".to_owned()),
        ])
    );
    assert_eq!(settings.grace, Duration::from_secs(45));
    let state = settings
        .state
        .as_ref()
        .expect("the mapping's state is read");
    assert_eq!(
        state.source,
        FieldSource::Labels {
            label: "s:{option}".to_owned()
        }
    );
    assert!(state.option("queued").is_some());
    assert_eq!(
        settings.short_title,
        Some(FieldSource::Field {
            name: "msw-short-title".to_owned()
        })
    );
    let components = settings
        .components
        .as_ref()
        .expect("the mapping's components resolve");
    assert!(components.reads_labels());
    assert_eq!(components.label("core"), "component:core");
    let actions = settings.actions.for_repository(WIDGETS);
    assert_eq!(actions.get(Action::ApprovePlan).people, People::IssueOwner);
    // The record has no installation of the keeper role on `acme`, so `merge: apps: [keeper]`
    // trusts no App there.
    assert!(actions.get(Action::Merge).apps.is_empty());
    assert_eq!(settings.commit, RevId(SETTINGS_HEAD.to_owned()));
}

/// The actions `project` reads at [`SETTINGS_HEAD`] of [`scripted_host`] with `apps` as the
/// slug-to-role pairs, after `put` adds its files at that commit.
async fn actions_read(
    project: &ProjectRecord,
    apps: &[(String, AppRole)],
    put: impl FnOnce(&FakeHost),
) -> ProjectActions {
    let host = scripted_host();
    put(&host.inner);
    let reads = HostedLocations::new(&*host);
    read_admission_settings(&reads, project, &RevId(SETTINGS_HEAD.to_owned()), apps)
        .await
        .expect("the settings read")
        .actions
}

/// The App slugs `actions` trusts with `merge` on `repository`.
fn merge_apps(actions: &ProjectActions, repository: &str) -> Vec<String> {
    actions
        .for_repository(repository)
        .get(Action::Merge)
        .apps
        .clone()
}

#[tokio::test]
async fn an_installation_without_a_role_resolves_no_keeper() {
    let project = project_of(&[WIDGETS, GADGETS], vec![installation(1, "acme", None)]);
    let actions = actions_read(&project, &pairs(), |_| {}).await;
    assert!(merge_apps(&actions, WIDGETS).is_empty());
}

#[tokio::test]
async fn a_keeper_installation_on_the_account_trusts_the_keepers_merge() {
    let project = project_of(
        &[WIDGETS, GADGETS],
        vec![installation(1, "acme", Some(AppRole::Keeper))],
    );
    let actions = actions_read(&project, &pairs(), |_| {}).await;
    assert_eq!(merge_apps(&actions, WIDGETS), [KEEPER_SLUG]);
    // The repository is looked up in any ASCII case.
    assert_eq!(merge_apps(&actions, "ACME/Widgets"), [KEEPER_SLUG]);
    // A role no pair names trusts no App, even with its installation.
    let unpaired = actions_read(&project, &[], |_| {}).await;
    assert!(merge_apps(&unpaired, WIDGETS).is_empty());
}

/// The code repository of [`project_of`] on another account.
const OTHER_GADGETS: &str = "other/gadgets";

/// Puts the repository settings of [`OTHER_GADGETS`], `text`, at [`SETTINGS_HEAD`].
fn put_other_gadgets(host: &FakeHost, text: &str) {
    host.put_file(
        SETTINGS_REPO,
        SETTINGS_HEAD,
        &format!("{SETTINGS_DIR}/repository-settings/other--gadgets.yaml"),
        text,
    );
}

#[tokio::test]
async fn each_repository_resolves_the_keeper_through_its_own_account() {
    let project = project_of(
        &[WIDGETS, OTHER_GADGETS],
        vec![
            installation(1, "acme", Some(AppRole::Keeper)),
            installation(2, "other", None),
        ],
    );
    let actions = actions_read(&project, &pairs(), |host| {
        put_other_gadgets(host, WIDGETS_SETTINGS);
    })
    .await;
    assert_eq!(merge_apps(&actions, WIDGETS), [KEEPER_SLUG]);
    assert!(merge_apps(&actions, OTHER_GADGETS).is_empty());
}

#[tokio::test]
async fn repository_rows_come_from_each_repositorys_document_and_project_rows_are_shared() {
    let project = project_of(
        &[WIDGETS, OTHER_GADGETS],
        vec![
            installation(1, "acme", Some(AppRole::Keeper)),
            installation(2, "other", Some(AppRole::Keeper)),
        ],
    );
    let actions = actions_read(&project, &pairs(), |host| {
        put_other_gadgets(
            host,
            "actions:\n  approve_pr: { people: codeowners, apps: [] }\n  \
             merge: { people: none, apps: [] }\n",
        );
    })
    .await;
    let widgets = actions.for_repository(WIDGETS);
    let gadgets = actions.for_repository(OTHER_GADGETS);
    assert_eq!(widgets.get(Action::ApprovePr).people, People::None);
    assert_eq!(widgets.get(Action::Merge).apps, [KEEPER_SLUG]);
    assert_eq!(gadgets.get(Action::ApprovePr).people, People::Codeowners);
    assert!(gadgets.get(Action::Merge).apps.is_empty());
    // `settings.yaml` decides the project's approvals, for every repository, a code repository
    // or not; a repository that is not a code repository trusts no one with `approve_pr` and
    // `merge`.
    let elsewhere = actions.for_repository(SETTINGS_REPO);
    for table in [widgets, gadgets, elsewhere] {
        assert_eq!(table.get(Action::ApprovePlan).people, People::IssueOwner);
    }
    assert_eq!(elsewhere.get(Action::ApprovePr), &Default::default());
    assert_eq!(elsewhere.get(Action::Merge), &Default::default());
}

/// A `config.yaml` the settings location holds alone: a 45-second de-admission grace, kinds in
/// labels mode, trusting the label `mintswarm`, and a row for every action, the keeper's slug
/// trusted with `merge`.
const CONFIG_ONLY: &str = "pipeline:
  deadmission_grace_seconds: 45
tracker:
  kinds:
    source: labels
  ingest:
    trusted:
      labels: [mintswarm]
  actions:
    approve_plan: { people: issue_owner, apps: [] }
    approve_design: { people: issue_owner, apps: [] }
    approve_decomposition: { people: issue_owner, apps: [] }
    approve_pr: { people: codeowners, apps: [] }
    merge: { people: none, apps: [mintswarm-dev-keeper] }
";

#[tokio::test]
async fn a_config_yaml_alone_loads_its_slugs_through_the_pairs() {
    let project = project_of(
        &[WIDGETS],
        vec![installation(1, "acme", Some(AppRole::Keeper))],
    );
    let host = FakeHost::new();
    host.put_file(
        SETTINGS_REPO,
        SETTINGS_HEAD,
        &format!("{SETTINGS_DIR}/config.yaml"),
        CONFIG_ONLY,
    );
    let reads = HostedLocations::new(&host);
    let settings =
        read_admission_settings(&reads, &project, &RevId(SETTINGS_HEAD.to_owned()), &pairs())
            .await
            .expect("the settings read");
    assert_eq!(merge_apps(&settings.actions, WIDGETS), [KEEPER_SLUG]);
}

#[tokio::test]
async fn the_settings_hold_the_trust_permission_of_trust_yaml() {
    let host = scripted_host();
    put_settings(
        &host.inner,
        NEXT_HEAD,
        MAPPING,
        "ingest:\n  trusted:\n    labels: [mintswarm]\n    permission: maintain\n",
    );
    let reads = HostedLocations::new(&*host);
    let settings = read_admission_settings(&reads, &widgets(), &RevId(NEXT_HEAD.to_owned()), &[])
        .await
        .expect("the settings read");
    assert!(settings.trust.authors.is_empty());
    assert_eq!(settings.permission, TrustPermission::Maintain);
    let listed = read_admission_settings(&reads, &widgets(), &RevId(SETTINGS_HEAD.to_owned()), &[])
        .await
        .expect("the settings read");
    assert_eq!(listed.permission, TrustPermission::Write);
}

/// The component labels read from a mapping whose `components` block is `block`, or that has
/// none when `block` is empty; `None` when the block does not resolve.
async fn components_read(block: &str) -> Option<ComponentLabels> {
    let host = FakeHost::new();
    let mapping = format!("kinds:\n  source: labels\n{block}");
    put_settings(&host, SETTINGS_HEAD, &mapping, &trust_yaml(&["alice"]));
    let reads = HostedLocations::new(&host);
    read_admission_settings(
        &reads,
        &widgets(),
        &RevId(SETTINGS_HEAD.to_owned()),
        &pairs(),
    )
    .await
    .expect("the settings read")
    .components
}

/// The settings with the components `components` and the component names `names`.
fn with_components(components: Option<ComponentLabels>, names: &[&str]) -> AdmissionSettings {
    AdmissionSettings::of(
        SettingsAdmission {
            trust: Trust::default(),
            permission: TrustPermission::Off,
            kinds: Kinds::issue_types([]),
            item_kinds: Default::default(),
            grace: Duration::ZERO,
            state: None,
            short_title: None,
            actions: Default::default(),
            components,
            commit: RevId(SETTINGS_HEAD.to_owned()),
        },
        ComponentNames {
            names: names.iter().map(|name| (*name).to_owned()).collect(),
            commit: RevId(SETTINGS_HEAD.to_owned()),
        },
    )
}

#[tokio::test]
async fn component_label_follows_the_template_in_either_mode() {
    let labels =
        components_read("components:\n  source: labels\n  label: \"component:{name}\"\n").await;
    assert_eq!(labels.expect("resolves").label("core"), "component:core");
    let custom =
        components_read("components:\n  source: labels\n  label: \"area/{name}-x\"\n").await;
    assert_eq!(custom.expect("resolves").label("core"), "area/core-x");
    let bare = components_read(
        "components:\n  source: labels\n  label: \"{name}\"\n  labels:\n    station: \"svc:station\"\n",
    )
    .await
    .expect("resolves");
    assert_eq!(bare.label("core"), "core");
    assert_eq!(bare.label("station"), "svc:station");
    let field = components_read("components:\n  source: field\n  field: Component\n")
        .await
        .expect("resolves");
    assert!(!field.reads_labels());
    assert_eq!(
        field.label("core"),
        "component:core",
        "field mode builds the default template"
    );
}

#[tokio::test]
async fn components_that_do_not_resolve_read_as_none() {
    let absent = components_read("").await.expect("no block is field mode");
    assert!(!absent.reads_labels());
    for label in ["component", "{name}:{name}"] {
        let block = format!("components:\n  source: labels\n  label: \"{label}\"\n");
        assert_eq!(
            components_read(&block).await,
            None,
            "{label:?} holds `{{name}}` other than once"
        );
    }
}

#[test]
fn component_labels_name_the_declared_components_in_label_order_once() {
    let block = json!({ "source": "labels", "label": "component:{name}" });
    let settings = with_components(
        ComponentLabels::from_block(Some(&block)).ok(),
        &["core", "docs"],
    );
    let labels = [
        "mintswarm",
        "component:docs",
        "Component:Core",
        "component:",
        "component:gone",
        "component:docs",
        "msw-state:queued",
    ]
    .map(str::to_owned);
    assert_eq!(settings.components_of(&labels), ["docs", "core"]);

    let block = json!({
        "source": "labels",
        "label": "{name}",
        "labels": { "station": "svc:station" },
    });
    let settings = with_components(
        ComponentLabels::from_block(Some(&block)).ok(),
        &["station", "infra"],
    );
    let labels = ["bug", "infra", "svc:station", "station"].map(str::to_owned);
    assert_eq!(settings.components_of(&labels), ["infra", "station"]);

    let field = with_components(Some(ComponentLabels::default()), &["core"]);
    assert!(
        field
            .components_of(&["component:core".to_owned()])
            .is_empty()
    );
    let unresolved = with_components(None, &["core"]);
    assert!(
        unresolved
            .components_of(&["component:core".to_owned()])
            .is_empty()
    );
}

#[tokio::test(start_paused = true)]
async fn a_settings_push_reads_the_new_commits_trust() {
    let host = scripted_host();
    let senders = senders(&[widgets()]);
    let admission = probed();
    let marks = SettingsMarks::default();
    let wake = marks.register(&widgets());
    let mut running = Running::start(source(&host), project(), &senders, &admission, wake);
    running.ready().await;
    assert_eq!(
        senders.class_of(WIDGETS, "carol", false),
        ActorClass::Person
    );

    push_settings(&host, &["carol"]);
    // The push goes through the ingest's settings-push hook, as `serve` wires it.
    let (store, ingest) = ingest(&senders);
    let ingest = ingest.with_settings_pushes(marking(&marks));
    ingest
        .ingest(
            "push-1",
            "push",
            push_body(SETTINGS_REPO, SETTINGS_REF),
            SystemTime::now(),
            None,
        )
        .await
        .expect("the push is stored");
    running
        .until(|report| *report == TrustReport::Loaded { authors: 1 })
        .await;
    comment_on(&ingest, 0, &[(GADGETS, "carol"), (GADGETS, "alice")]).await;
    assert_eq!(
        classes(&store).await,
        [
            (GADGETS.to_owned(), ActorClass::Maintainer),
            (GADGETS.to_owned(), ActorClass::Person),
        ]
    );
    let settings = entry(&admission);
    assert_eq!(settings.settings_commit, RevId(NEXT_HEAD.to_owned()));
    assert_eq!(settings.trust.authors, [login("carol")]);
}

#[tokio::test(start_paused = true)]
async fn the_head_check_reads_a_new_commit_after_five_minutes() {
    assert_eq!(SETTINGS_CHECK, Duration::from_secs(300));
    let host = scripted_host();
    let senders = senders(&[widgets()]);
    let admission = probed();
    let mut running = Running::start(
        source(&host),
        project(),
        &senders,
        &admission,
        Arc::new(Notify::new()),
    );
    running.ready().await;
    let loaded_at = Instant::now();

    // No push reaches this instance: only the head check sees the new commit.
    push_settings(&host, &["carol"]);
    tokio::time::advance(SETTINGS_CHECK - Duration::from_secs(1)).await;
    settle().await;
    assert_eq!(
        senders.class_of(WIDGETS, "carol", false),
        ActorClass::Person,
        "nothing is read before the check"
    );
    running
        .until(|report| *report == TrustReport::Loaded { authors: 1 })
        .await;
    assert_eq!(loaded_at.elapsed(), SETTINGS_CHECK);
    assert_eq!(
        senders.class_of(WIDGETS, "carol", false),
        ActorClass::Maintainer
    );
    assert_eq!(
        entry(&admission).settings_commit,
        RevId(NEXT_HEAD.to_owned())
    );
}

#[tokio::test(start_paused = true)]
async fn an_unchanged_head_reads_no_settings_file() {
    let host = scripted_host();
    let senders = senders(&[widgets()]);
    let admission = probed();
    let marks = SettingsMarks::default();
    let wake = marks.register(&widgets());
    let mut running = Running::start(source(&host), project(), &senders, &admission, wake);
    running.ready().await;
    let (reads, heads) = (host.reads(), host.heads());
    assert!(reads > 0, "the first load reads the documents");

    // A mark for the settings location re-checks the head and reads nothing more.
    assert!(marks.pushed(&project(), "ACME/Settings", SETTINGS_REF));
    settle().await;
    assert_eq!(host.heads(), heads + 1, "the mark reads the head");
    // A push to another ref, or of another repository, marks nothing.
    assert!(!marks.pushed(&project(), SETTINGS_REPO, "main"));
    assert!(!marks.pushed(&project(), WIDGETS, SETTINGS_REF));
    settle().await;
    assert_eq!(host.heads(), heads + 1);
    // The head check reads the head again, and still no file.
    tokio::time::advance(SETTINGS_CHECK).await;
    settle().await;
    assert_eq!(host.heads(), heads + 2, "the check reads the head");
    assert_eq!(
        host.reads(),
        reads,
        "an unchanged head reads no settings file"
    );
    assert_eq!(
        running.seen,
        [TrustReport::Loaded { authors: 1 }, TrustReport::Ready]
    );
    assert!(
        running.reports.try_recv().is_err(),
        "nothing more is reported"
    );
}

#[tokio::test(start_paused = true)]
async fn the_trust_read_reads_nothing_outside_the_settings_location() {
    let host = scripted_host();
    host.strict();
    let senders = senders(&[widgets()]);
    let admission = probed();
    let mut running = Running::start(
        source(&host),
        project(),
        &senders,
        &admission,
        Arc::new(Notify::new()),
    );
    running
        .until(|report| *report == TrustReport::Loaded { authors: 1 })
        .await;
    running
        .until(|report| matches!(report, TrustReport::Failing { .. }))
        .await;
    let unexpected = read_error(&ReadTrustError::Head(RepoReadError::Unexpected));
    assert_eq!(
        running.seen.last(),
        Some(&TrustReport::Failing {
            class: unexpected.class(),
            error: unexpected.to_string(),
        }),
        "only the component names, read at the definitions location, fail"
    );
    assert_eq!(
        senders.class_of(GADGETS, "alice", false),
        ActorClass::Maintainer
    );
    assert_eq!(
        admission.get(&project()),
        AdmissionLookup::NotLoaded,
        "admission waits for the names"
    );
}

#[tokio::test(start_paused = true)]
async fn the_admission_entry_records_the_settings_head() {
    let host = scripted_host();
    let senders = senders(&[widgets()]);
    let admission = probed();
    let mut running = Running::start(
        source(&host),
        project(),
        &senders,
        &admission,
        Arc::new(Notify::new()),
    );
    running.ready().await;
    let settings = entry(&admission);
    assert_eq!(settings.settings_commit, RevId(SETTINGS_HEAD.to_owned()));
    assert_ne!(settings.settings_commit, RevId(WORK_HEAD.to_owned()));
    assert_ne!(settings.settings_commit, RevId(DEFINITIONS_HEAD.to_owned()));
}

#[tokio::test(start_paused = true)]
async fn component_names_come_from_the_definitions_head() {
    let host = scripted_host();
    let senders = senders(&[widgets()]);
    let admission = probed();
    let marks = SettingsMarks::default();
    let wake = marks.register(&widgets());
    let mut running = Running::start(source(&host), project(), &senders, &admission, wake);
    running.ready().await;
    let settings = entry(&admission);
    assert_eq!(
        settings.component_names,
        BTreeSet::from(["core".to_owned(), "docs".to_owned()])
    );
    assert_eq!(
        settings.definitions_commit,
        RevId(DEFINITIONS_HEAD.to_owned())
    );
    assert_eq!(settings.settings_commit, RevId(SETTINGS_HEAD.to_owned()));

    // A settings push that changes nothing at the definitions location keeps the names and
    // their commit.
    push_settings(&host, &["alice"]);
    assert!(marks.pushed(&project(), SETTINGS_REPO, SETTINGS_REF));
    running
        .until(|report| matches!(report, TrustReport::Loaded { .. }))
        .await;
    let settings = entry(&admission);
    assert_eq!(settings.settings_commit, RevId(NEXT_HEAD.to_owned()));
    assert_eq!(
        settings.definitions_commit,
        RevId(DEFINITIONS_HEAD.to_owned())
    );
    assert_eq!(
        settings.component_names,
        BTreeSet::from(["core".to_owned(), "docs".to_owned()])
    );
}

#[tokio::test(start_paused = true)]
async fn a_failed_re_read_keeps_the_previous_senders_and_admission_entry() {
    let host = scripted_host();
    let senders = senders(&[widgets()]);
    let admission = probed();
    let marks = SettingsMarks::default();
    let wake = marks.register(&widgets());
    let mut running = Running::start(source(&host), project(), &senders, &admission, wake);
    running.ready().await;
    let loaded = entry(&admission);

    // A new head whose trust is refused.
    put_settings(
        &host.inner,
        NEXT_HEAD,
        MAPPING,
        "ingest:\n  trusted:\n    permission: owner\n",
    );
    host.inner.set_head(SETTINGS_REPO, SETTINGS_REF, NEXT_HEAD);
    assert!(marks.pushed(&project(), SETTINGS_REPO, SETTINGS_REF));
    running
        .until(|report| matches!(report, TrustReport::Failing { .. }))
        .await;
    assert!(
        matches!(
            running.seen.last(),
            Some(TrustReport::Failing {
                class: "settings_invalid",
                ..
            })
        ),
        "{:?}",
        running.seen
    );
    assert_eq!(
        senders.class_of(WIDGETS, "alice", false),
        ActorClass::Maintainer
    );
    assert_eq!(
        admission.get(&project()),
        AdmissionLookup::Loaded(Arc::clone(&loaded))
    );

    // A head that cannot be read keeps them too.
    host.inner.rate_limit(None);
    assert!(marks.pushed(&project(), SETTINGS_REPO, SETTINGS_REF));
    running
        .until(|report| matches!(report, TrustReport::Failing { .. }))
        .await;
    assert!(
        matches!(
            running.seen.last(),
            Some(TrustReport::Failing {
                class: "read_rate_limited",
                ..
            })
        ),
        "{:?}",
        running.seen
    );
    assert_eq!(
        senders.class_of(WIDGETS, "alice", false),
        ActorClass::Maintainer
    );
    assert_eq!(admission.get(&project()), AdmissionLookup::Loaded(loaded));
}

#[test]
fn a_settings_push_names_its_repository_and_branch() {
    let senders = senders(&[widgets()]);
    let normalised = |event: &str, body: Vec<u8>| {
        mintswarm_core::watch::normalise("d-1", event, body, &senders).expect("it normalises")
    };
    assert_eq!(
        settings_push(&normalised("push", push_body(SETTINGS_REPO, SETTINGS_REF))),
        Some((SETTINGS_REPO.to_owned(), SETTINGS_REF.to_owned()))
    );
    assert_eq!(
        settings_push(&normalised("issue_comment", body(SETTINGS_REPO, "alice"))),
        None
    );
    let tag = serde_json::to_vec(&json!({
        "ref": "refs/tags/v1",
        "sender": { "login": "alice", "type": "User" },
        "repository": { "full_name": SETTINGS_REPO },
    }))
    .expect("the body serialises");
    assert_eq!(settings_push(&normalised("push", tag)), None);
}

#[test]
fn the_lookup_waits_on_the_probe_verdict() {
    let admission = ProjectAdmission::default();
    let settings = AdmissionSettings::of(trusting("alice", &RevId(HEAD.to_owned())), names());
    admission.set(&project(), settings);
    assert_eq!(
        admission.get(&project()),
        AdmissionLookup::NotLoaded,
        "no verdict yet"
    );
    admission.record_verdict(&project(), ProbeVerdict::Held);
    assert_eq!(
        admission.get(&project()),
        AdmissionLookup::NotLoaded,
        "held"
    );
    admission.record_verdict(&project(), ProbeVerdict::Passed);
    assert!(
        matches!(admission.get(&project()), AdmissionLookup::Loaded(_)),
        "passed"
    );
    admission.record_verdict(&project(), ProbeVerdict::Held);
    assert_eq!(
        admission.get(&project()),
        AdmissionLookup::NotLoaded,
        "held again"
    );
    assert_eq!(
        admission.verdicts().get(&project()),
        Some(ProbeVerdict::Held)
    );
}

#[test]
fn an_unknown_project_is_not_loaded() {
    let admission = ProjectAdmission::default();
    assert_eq!(
        admission.get(&ProjectId("unknown".to_owned())),
        AdmissionLookup::NotLoaded
    );
}

/// A source whose settings head answers from a script, recording the instant of each call, and
/// whose settings at that head trust `alice`; once the script is used up the head fails with a
/// missing mapping.
struct Scripted {
    script: Mutex<VecDeque<Result<(), TrustError>>>,
    calls: Arc<Mutex<Vec<Instant>>>,
}

impl Scripted {
    fn new(script: Vec<Result<(), TrustError>>) -> (Self, Arc<Mutex<Vec<Instant>>>) {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let source = Self {
            script: Mutex::new(script.into()),
            calls: Arc::clone(&calls),
        };
        (source, calls)
    }
}

impl TrustSource for Scripted {
    async fn settings_head(&self) -> Result<RevId, TrustError> {
        self.calls
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(Instant::now());
        self.script
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pop_front()
            .unwrap_or_else(|| Err(missing()))
            .map(|()| RevId(HEAD.to_owned()))
    }

    async fn read_settings(&self, commit: &RevId) -> Result<SettingsAdmission, TrustError> {
        Ok(trusting("alice", commit))
    }

    async fn read_components(&self) -> Result<ComponentNames, TrustError> {
        Ok(names())
    }
}

fn read(error: RepoReadError) -> TrustError {
    read_error(&ReadTrustError::Head(error))
}

fn rate_limited(seconds: Option<u64>) -> TrustError {
    read(RepoReadError::RateLimited {
        retry_after: seconds.map(Duration::from_secs),
    })
}

fn missing() -> TrustError {
    read_error(&ReadTrustError::NoMapping)
}

/// Settings that trust `name`, read at `commit`.
fn trusting(name: &str, commit: &RevId) -> SettingsAdmission {
    SettingsAdmission {
        trust: Trust {
            authors: vec![login(name)],
            ..Trust::default()
        },
        permission: TrustPermission::Off,
        kinds: Kinds::issue_types([]),
        item_kinds: Default::default(),
        grace: Duration::from_secs(600),
        state: None,
        actions: ProjectActions::default(),
        components: None,
        commit: commit.clone(),
        short_title: None,
    }
}

/// No component names, read at `DEFINITIONS_HEAD`.
fn names() -> ComponentNames {
    ComponentNames {
        names: BTreeSet::new(),
        commit: RevId(DEFINITIONS_HEAD.to_owned()),
    }
}

/// The gaps between successive calls.
fn gaps(calls: &Mutex<Vec<Instant>>) -> Vec<Duration> {
    let calls = calls.lock().unwrap_or_else(PoisonError::into_inner);
    calls.windows(2).map(|pair| pair[1] - pair[0]).collect()
}

/// Runs `source`'s loop for the project `widgets` until it is ready, and gives its reports.
async fn until_ready(source: Scripted, senders: &ProjectSenders) -> Vec<TrustReport> {
    let mut running = Running::start(
        source,
        project(),
        senders,
        &probed(),
        Arc::new(Notify::new()),
    );
    running.ready().await;
    std::mem::take(&mut running.seen)
}

#[tokio::test(start_paused = true)]
async fn a_transient_error_waits_the_larger_of_its_delay_and_the_floor() {
    let cases = [
        (rate_limited(Some(45)), Duration::from_secs(45)),
        (rate_limited(Some(10)), TRANSIENT_RETRY_MIN),
        (rate_limited(None), TRANSIENT_RETRY_MIN),
        (
            read(RepoReadError::Transport("reset".to_owned())),
            TRANSIENT_RETRY_MIN,
        ),
    ];
    assert_eq!(TRANSIENT_RETRY_MIN, Duration::from_secs(30));
    for (error, wait) in cases {
        let (source, calls) = Scripted::new(vec![Err(error.clone()), Ok(())]);
        until_ready(source, &senders(&[widgets()])).await;
        assert_eq!(gaps(&calls), [wait], "{error:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_permanent_error_waits_ten_minutes() {
    assert_eq!(PERMANENT_RETRY, Duration::from_secs(600));
    let (source, calls) = Scripted::new(vec![Err(missing()), Ok(())]);
    until_ready(source, &senders(&[widgets()])).await;
    assert_eq!(gaps(&calls), [PERMANENT_RETRY]);
}

#[tokio::test(start_paused = true)]
async fn each_change_of_class_is_reported_once_and_a_success_sets_the_senders() {
    let transport = read(RepoReadError::Transport("reset".to_owned()));
    let (source, calls) = Scripted::new(vec![
        Err(transport.clone()),
        Err(read(RepoReadError::Transport("timeout".to_owned()))),
        Err(missing()),
        Err(missing()),
        Err(rate_limited(Some(5))),
        Err(rate_limited(Some(40))),
        Ok(()),
    ]);
    let senders = senders(&[widgets()]);
    assert_eq!(
        senders.class_of(WIDGETS, "alice", false),
        ActorClass::Person
    );
    let reports = until_ready(source, &senders).await;
    let classes: Vec<&str> = reports
        .iter()
        .map(|report| match report {
            TrustReport::Failing { class, .. } => *class,
            TrustReport::Loaded { .. } => "loaded",
            TrustReport::Ready => "ready",
        })
        .collect();
    assert_eq!(
        classes,
        [
            transport.class(),
            missing().class(),
            rate_limited(None).class(),
            "loaded",
            "ready",
        ]
    );
    assert_eq!(
        reports.first(),
        Some(&TrustReport::Failing {
            class: transport.class(),
            error: transport.to_string(),
        })
    );
    assert_eq!(
        calls.lock().unwrap_or_else(PoisonError::into_inner).len(),
        7
    );
    assert_eq!(
        senders.class_of(WIDGETS, "alice", false),
        ActorClass::Maintainer
    );
    assert_eq!(senders.class_of(WIDGETS, PLANE, true), ActorClass::Self_);
}

#[tokio::test(start_paused = true)]
async fn a_failing_project_stays_self_only_and_holds_back_no_other() {
    let failing = "acme/failing";
    let loaded = "acme/loaded";
    let failing_project = record("failing", &[(failing, "main")], failing);
    let loaded_project = record("loaded", &[(loaded, "trunk")], loaded);
    let senders = senders(&[failing_project.clone(), loaded_project.clone()]);
    let (failing_id, loaded_id) = (failing_project.id().clone(), loaded_project.id().clone());
    let admission = ProjectAdmission::default();
    admission.record_verdict(&failing_id, ProbeVerdict::Passed);
    admission.record_verdict(&loaded_id, ProbeVerdict::Passed);
    assert_eq!(admission.get(&failing_id), AdmissionLookup::NotLoaded);
    assert_eq!(admission.get(&loaded_id), AdmissionLookup::NotLoaded);
    let (failing_source, _) = Scripted::new(Vec::new());
    let (loaded_source, _) = Scripted::new(vec![Ok(())]);
    let mut failing_loop = Running::start(
        failing_source,
        failing_id.clone(),
        &senders,
        &admission,
        Arc::new(Notify::new()),
    );
    let mut loaded_loop = Running::start(
        loaded_source,
        loaded_id.clone(),
        &senders,
        &admission,
        Arc::new(Notify::new()),
    );
    loaded_loop.ready().await;
    // The failing loop has tried once and now waits ten minutes.
    failing_loop
        .until(|report| matches!(report, TrustReport::Failing { .. }))
        .await;

    let (store, ingest) = ingest(&senders);
    comment_on(
        &ingest,
        0,
        &[
            (failing, "alice"),
            (failing, PLANE),
            (loaded, "alice"),
            (loaded, "someone"),
        ],
    )
    .await;
    assert!(
        !failing_loop.task.is_finished(),
        "the failing loop still runs"
    );
    assert_eq!(admission.get(&failing_id), AdmissionLookup::NotLoaded);
    assert_eq!(
        admission.get(&loaded_id),
        AdmissionLookup::Loaded(Arc::new(AdmissionSettings::of(
            trusting("alice", &RevId(HEAD.to_owned())),
            names()
        )))
    );
    assert_eq!(
        classes(&store).await,
        [
            (failing.to_owned(), ActorClass::Person),
            (failing.to_owned(), ActorClass::Self_),
            (loaded.to_owned(), ActorClass::Maintainer),
            (loaded.to_owned(), ActorClass::Person),
        ]
    );
}

#[tokio::test]
async fn each_tracking_tracker_s_mapping_gives_its_repository_s_kinds() {
    let host = FakeHost::new();
    put_settings(&host, SETTINGS_HEAD, MAPPING, &trust_yaml(&["alice"]));
    let put = |name: &str, text: &str| {
        host.put_file(
            SETTINGS_REPO,
            SETTINGS_HEAD,
            &format!("{SETTINGS_DIR}/mappings/{name}.yaml"),
            text,
        );
    };
    put("a", MAPPING);
    put(
        "b",
        "kinds:\n  source: issue_types\n  design: { issue_type: Design }\n",
    );
    let mut parts = parts(
        "widgets",
        &[(WIDGETS, WORK_BRANCH), (GADGETS, WORK_BRANCH)],
        WIDGETS,
    );
    parts.settings = Some(Location {
        host: Host::Github,
        repository: SETTINGS_REPO.to_owned(),
        git_ref: BranchName(SETTINGS_REF.to_owned()),
        path: SETTINGS_DIR.to_owned(),
        installation_id: None,
    });
    let widgets_tracker = parts.trackers[0].clone();
    let tracker = |key: &str, locator: &str, mapping: &str| Tracker {
        tracker_key: TrackerKey::new(key).expect("a tracker key"),
        locator: locator.to_owned(),
        mapping: MappingName::new(mapping).expect("a mapping name"),
        ..widgets_tracker.clone()
    };
    parts.trackers = vec![
        tracker(widgets_tracker.tracker_key.as_str(), WIDGETS, "a"),
        tracker("gadgets", GADGETS, "b"),
        Tracker {
            role: TrackerRole::Source,
            target: Some(widgets_tracker.tracker_key.clone()),
            ..tracker("upstream", "upstream/widgets", "a")
        },
    ];
    let project = ProjectRecord::new(parts).expect("a valid project record");
    let reads = HostedLocations::new(&host);
    let settings =
        read_admission_settings(&reads, &project, &RevId(SETTINGS_HEAD.to_owned()), &pairs())
            .await
            .expect("the settings read");
    let admission = AdmissionSettings::of(
        settings,
        ComponentNames {
            names: BTreeSet::new(),
            commit: RevId(DEFINITIONS_HEAD.to_owned()),
        },
    );
    let task = |repository: &str| {
        admission
            .kinds_of(repository)
            .map(|kinds| kinds.resolve(Some("Task"), &[]))
    };
    assert_eq!(task(WIDGETS), Some(Some(IssueType::Implementation)));
    assert_eq!(task("ACME/Widgets"), Some(Some(IssueType::Implementation)));
    assert_eq!(task(GADGETS), Some(None), "mapping b maps no Task");
    assert_eq!(
        admission
            .kinds_of(GADGETS)
            .map(|kinds| kinds.resolve(Some("Design"), &[])),
        Some(Some(IssueType::Design))
    );
    assert_eq!(
        task("upstream/widgets"),
        None,
        "a source tracker has no kinds"
    );
}

#[tokio::test(start_paused = true)]
async fn each_head_check_counts_one_poll_and_a_new_commit_counts_changed() {
    let host = scripted_host();
    let senders = senders(&[widgets()]);
    let admission = probed();
    let marks = SettingsMarks::default();
    let wake = marks.register(&widgets());
    let mut running = Running::start(source(&host), project(), &senders, &admission, wake);
    running.ready().await;
    assert_eq!(
        running.polls(),
        (1, 0, 0),
        "the first check reads the settings"
    );

    // A wake checks the head too.
    assert!(marks.pushed(&project(), SETTINGS_REPO, SETTINGS_REF));
    settle().await;
    assert_eq!(running.polls(), (1, 1, 0), "the same head again");

    tokio::time::advance(SETTINGS_CHECK).await;
    settle().await;
    assert_eq!(
        running.polls(),
        (1, 2, 0),
        "the timed check of the same head"
    );

    push_settings(&host, &["carol"]);
    tokio::time::advance(SETTINGS_CHECK).await;
    running
        .until(|report| *report == TrustReport::Loaded { authors: 1 })
        .await;
    assert_eq!(running.polls(), (2, 2, 0), "a new commit");
}

#[tokio::test(start_paused = true)]
async fn a_failing_head_read_counts_failed_on_every_try() {
    let (source, calls) =
        Scripted::new(vec![Err(missing()), Err(missing()), Err(missing()), Ok(())]);
    let mut running = Running::start(
        source,
        project(),
        &senders(&[widgets()]),
        &probed(),
        Arc::new(Notify::new()),
    );
    running.ready().await;
    assert_eq!(
        calls.lock().unwrap_or_else(PoisonError::into_inner).len(),
        4
    );
    let failing = running
        .seen
        .iter()
        .filter(|report| matches!(report, TrustReport::Failing { .. }))
        .count();
    assert_eq!(failing, 1, "the class is reported once");
    assert_eq!(running.polls(), (1, 0, 3));
}

#[tokio::test(start_paused = true)]
async fn each_transient_failure_counts_one_retry_under_its_class() {
    let transport = read(RepoReadError::Transport("reset".to_owned()));
    let (source, _) = Scripted::new(vec![Err(transport.clone()), Err(transport), Ok(())]);
    let mut running = Running::start(
        source,
        project(),
        &senders(&[widgets()]),
        &probed(),
        Arc::new(Notify::new()),
    );
    running.ready().await;
    assert_eq!(
        running.operational(),
        [("retry".to_owned(), "read_transport".to_owned(), 2)]
    );
}

#[tokio::test(start_paused = true)]
async fn a_permanent_failure_counts_no_retry() {
    let (source, _) = Scripted::new(vec![Err(missing()), Ok(())]);
    let mut running = Running::start(
        source,
        project(),
        &senders(&[widgets()]),
        &probed(),
        Arc::new(Notify::new()),
    );
    running.ready().await;
    assert_eq!(running.operational(), []);
}

/// A source whose every head check first reports a rate-limited request on the `core`
/// resource to its observer, as the GitHub client's retry layer would, and then reads the head.
struct Limited {
    inner: Scripted,
    observer: TotalsObserver,
}

impl TrustSource for Limited {
    async fn settings_head(&self) -> Result<RevId, TrustError> {
        self.observer.observe(&Observed {
            operation: Operation::Rest,
            outcome: Outcome::RateLimited,
            elapsed: Duration::from_millis(5),
            resource: Some(RateResource::Core),
        });
        self.inner.settings_head().await
    }

    async fn read_settings(&self, commit: &RevId) -> Result<SettingsAdmission, TrustError> {
        self.inner.read_settings(commit).await
    }

    async fn read_components(&self) -> Result<ComponentNames, TrustError> {
        self.inner.read_components().await
    }
}

#[tokio::test(start_paused = true)]
async fn a_rate_limited_request_of_the_loop_counts_under_its_resource() {
    let totals = Arc::new(Totals::new());
    let (inner, _) = Scripted::new(vec![Ok(())]);
    let source = Limited {
        inner,
        observer: TotalsObserver::new(Arc::clone(&totals)),
    };
    let mut running = Running::start_counting(
        source,
        project(),
        &senders(&[widgets()]),
        &probed(),
        Arc::new(Notify::new()),
        totals,
    );
    running.ready().await;
    assert_eq!(
        running.operational(),
        [("rate_limited".to_owned(), "core".to_owned(), 1)]
    );
}
