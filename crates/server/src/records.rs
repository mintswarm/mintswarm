//! The record options every keeper command takes: `--config` or `--project-setup`, exactly one
//! of them, give the project records a command resolves its `--repo` against before anything is
//! sent.
//!
//! - `--config PATH` reads the `projects` of the plane's `mintswarm.yaml` at PATH, and the
//!   trackers the store at its `database` holds in `project_trackers`; a store that cannot be
//!   reached refuses.
//! - `--project-setup PATH` reads one project setup file and its record.
//! - With neither, every request is refused.
//!
//! `mintswarm-server token` takes the same options, and mints with the records' token sources,
//! [`Records::token_sources`].
//!
//! [`Records::keeper_handle`] matches `--repo` to a tracker's locator, ignoring ASCII case, and
//! takes the write handle from that project's [`TrackerHandles`] by the tracker's key, so a
//! source tracker is refused with [`SourceWriteRefused`] naming the key. When the config and the
//! store name one locator with different roles, it is read as a source. A repository the
//! records name only as a code repository is written as one, and any other repository is
//! refused. Every error here is a refusal before GitHub is reached.
//!
//! The handle is built from the matched project's [`RecordSources`], its sources and code
//! repositories, which the registry's builders resolve, so every text the handle writes is
//! neutralised for that project.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::Args;
use mintswarm_config::{load_plane_config, load_project_setup};
use mintswarm_core::keeper::land::{self, KeeperIssueTracker, KeeperTracker, KeeperTrackerError};
use mintswarm_core::keeper_client::{KeeperClient, KeeperError};
use mintswarm_core::mint::MintSource;
use mintswarm_core::plane::{DatabaseConfigError, database_config};
use mintswarm_core::projects::{StoredTrackersError, stored_trackers};
use mintswarm_core::tracker::handles::{self, TrackerHandles, TrackingError};
use mintswarm_core::tracker::sources::RecordSources;
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{ProjectId, TrackerKey};
use mintswarm_domain::project::{ProjectRecord, ProjectRecordError, TrackerRole};
use mintswarm_domain::tracker::SourceWriteRefused;
use mintswarm_github::{KeyStoreEnv, KeyStoreError, SourceRepository, Sources};

/// The record options: where the project records come from.
#[derive(Clone, Debug, Default, Args)]
pub struct RecordArgs {
    /// The plane's mintswarm.yaml: its projects, and the trackers its database holds
    #[arg(long, value_name = "PATH", conflicts_with = "project_setup")]
    pub config: Option<PathBuf>,
    /// One project setup file, such as .mintswarm/dogfood/project-setup.yaml
    #[arg(long, value_name = "PATH", conflicts_with = "config")]
    pub project_setup: Option<PathBuf>,
}

/// Why no records were loaded, or no write handle was given for a repository. Every one is a
/// refusal before GitHub is reached.
#[derive(Debug, thiserror::Error)]
pub enum RecordError {
    /// Neither record option was given.
    #[error("give --config or --project-setup, so the repository is checked against its records")]
    Missing,
    /// A file could not be read.
    #[error("cannot read {}", path.display())]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    /// The plane's config did not load.
    #[error("the config {}", path.display())]
    Config {
        path: PathBuf,
        #[source]
        source: mintswarm_config::Error,
    },
    /// The project setup file did not load.
    #[error("the project setup {}", path.display())]
    Setup {
        path: PathBuf,
        #[source]
        source: mintswarm_config::Error,
    },
    /// The project setup file's record is not valid.
    #[error("the project setup {}", path.display())]
    Record {
        path: PathBuf,
        #[source]
        source: ProjectRecordError,
    },
    /// The config's database settings give no connection.
    #[error(transparent)]
    Database(#[from] DatabaseConfigError),
    /// The store's trackers could not be read.
    #[error(
        "the stored trackers could not be read, so the repository is not checked; nothing was sent"
    )]
    Store(#[source] StoredTrackersError),
    /// The records name no tracker or code repository at the repository.
    #[error("no project record names {0}; nothing was sent")]
    Unnamed(String),
    /// The repository is a source tracker's.
    #[error("{0}; nothing was sent")]
    Refused(SourceWriteRefused),
    /// The registry holds no write handle for the key.
    #[error("no write handle for the tracker `{0}`; nothing was sent")]
    Unknown(TrackerKey),
}

impl From<TrackingError> for RecordError {
    fn from(error: TrackingError) -> Self {
        match error {
            TrackingError::Refused(refused) => Self::Refused(refused),
            TrackingError::Unknown(key) => Self::Unknown(key),
        }
    }
}

/// Why [`Records::keeper_handle`] gave no handle: the records refused the repository, or the
/// handle could not be built.
#[derive(Debug)]
pub enum HandleError<E> {
    /// The records refused the repository.
    Record(RecordError),
    /// The handle could not be built.
    Build(E),
}

impl<E> HandleError<E> {
    /// The error as a command's own: a refusal through `From<RecordError>`, a build failure
    /// through `From<E>`.
    pub fn into_command<C: From<RecordError> + From<E>>(self) -> C {
        match self {
            Self::Record(error) => error.into(),
            Self::Build(error) => error.into(),
        }
    }
}

/// One tracker as the records name it.
#[derive(Clone, Debug)]
struct Named {
    project: ProjectId,
    key: TrackerKey,
    kind: Host,
    locator: String,
    role: TrackerRole,
}

/// The project records a keeper command resolves its repository against, with the trackers the
/// store holds under `--config`.
#[derive(Clone, Debug, Default)]
pub struct Records {
    projects: Vec<ProjectRecord>,
    trackers: Vec<Named>,
}

impl RecordArgs {
    /// The records the options name, reading the config's values from the environment through
    /// `lookup`. With neither option, [`RecordError::Missing`].
    pub async fn load(
        &self,
        lookup: impl Fn(&str) -> Option<OsString>,
    ) -> Result<Records, RecordError> {
        match (&self.config, &self.project_setup) {
            (_, Some(path)) => Ok(Records::of(vec![setup_record(path)?])),
            (Some(path), None) => {
                let text = read(path)?;
                let config =
                    load_plane_config(&text, lookup).map_err(|source| RecordError::Config {
                        path: path.clone(),
                        source,
                    })?;
                let database = database_config(&config.database)?;
                let stored = stored_trackers(&database)
                    .await
                    .map_err(RecordError::Store)?;
                let mut records = Records::of(config.projects);
                records
                    .trackers
                    .extend(stored.into_iter().map(|tracker| Named {
                        project: tracker.project_id,
                        key: tracker.tracker_key,
                        kind: tracker.kind,
                        locator: tracker.locator,
                        role: tracker.role,
                    }));
                Ok(records)
            }
            (None, None) => Err(RecordError::Missing),
        }
    }
}

impl RecordArgs {
    /// The keeper's client for `owner/name` on GitHub at `source`, once the records the options
    /// name resolve the repository: built by the registry's
    /// [`keeper_client_from_config`](handles::keeper_client_from_config) with the matched
    /// project's sources, `lookup` reading the environment and `key_env` the key store's.
    pub async fn keeper_client(
        &self,
        owner: &str,
        name: &str,
        source: &MintSource,
        lookup: impl Fn(&str) -> Option<OsString>,
        key_env: Result<KeyStoreEnv, KeyStoreError>,
    ) -> Result<KeeperClient, HandleError<KeeperError>> {
        let records = self.load(&lookup).await.map_err(HandleError::Record)?;
        records
            .keeper_handle(&format!("{owner}/{name}"), |sources| async move {
                handles::keeper_client_from_config(owner, name, source, lookup, key_env, &sources)
                    .await
            })
            .await
    }

    /// The keeper's tracker for `owner/name` on GitHub at `source`, as [`land::keeper_tracker`]
    /// builds it, once the records the options name resolve the repository, with the matched
    /// project's sources.
    pub async fn keeper_tracker(
        &self,
        owner: &str,
        name: &str,
        source: &MintSource,
        lookup: impl Fn(&str) -> Option<OsString>,
        key_env: Result<KeyStoreEnv, KeyStoreError>,
    ) -> Result<KeeperTracker, HandleError<KeeperTrackerError>> {
        let records = self.load(&lookup).await.map_err(HandleError::Record)?;
        records
            .keeper_handle(&format!("{owner}/{name}"), |sources| async move {
                land::keeper_tracker(owner, name, source, lookup, key_env, &sources).await
            })
            .await
    }

    /// The keeper's tracker for `owner/name` for a glossary landing (`tool land --glossary`):
    /// as [`RecordArgs::keeper_tracker`], except that a repository the records name as a source
    /// tracker is built when the same project's record also names it as a code repository, as
    /// [`Records::glossary_handle`] says.
    pub async fn glossary_tracker(
        &self,
        owner: &str,
        name: &str,
        source: &MintSource,
        lookup: impl Fn(&str) -> Option<OsString>,
        key_env: Result<KeyStoreEnv, KeyStoreError>,
    ) -> Result<KeeperTracker, HandleError<KeeperTrackerError>> {
        let records = self.load(&lookup).await.map_err(HandleError::Record)?;
        records
            .glossary_handle(&format!("{owner}/{name}"), |sources| async move {
                land::keeper_tracker(owner, name, source, lookup, key_env, &sources).await
            })
            .await
    }

    /// The keeper's issue tracker for `owner/name` on GitHub at `source`, as
    /// [`land::keeper_issue_tracker`] builds it, once the records the options name resolve the
    /// repository, with the matched project's sources.
    pub async fn keeper_issue_tracker(
        &self,
        owner: &str,
        name: &str,
        source: &MintSource,
        lookup: impl Fn(&str) -> Option<OsString>,
        key_env: Result<KeyStoreEnv, KeyStoreError>,
    ) -> Result<KeeperIssueTracker, HandleError<KeeperTrackerError>> {
        let records = self.load(&lookup).await.map_err(HandleError::Record)?;
        records
            .keeper_handle(&format!("{owner}/{name}"), |sources| async move {
                land::keeper_issue_tracker(owner, name, source, lookup, key_env, &sources).await
            })
            .await
    }
}

impl Records {
    /// The records of `projects`, with no stored trackers.
    pub fn of(projects: Vec<ProjectRecord>) -> Self {
        let trackers = projects
            .iter()
            .flat_map(|project| {
                project.trackers().iter().map(|tracker| Named {
                    project: project.id().clone(),
                    key: tracker.tracker_key.clone(),
                    kind: tracker.kind,
                    locator: tracker.locator.clone(),
                    role: tracker.role,
                })
            })
            .collect();
        Self { projects, trackers }
    }

    /// The write handle for the GitHub repository `repo` (`owner/name`), which `build` makes
    /// from the matched project's [`RecordSources`].
    ///
    /// A repository a tracker's locator names, in any case, is resolved through that project's
    /// [`TrackerHandles::tracking`] by the tracker's key: a source tracker's is refused with
    /// [`SourceWriteRefused`], and is never built. A locator named both as a source and as a
    /// tracking tracker is a source. A repository named only as a code repository is built as
    /// one of the first project that names it, and any other repository is refused. The sources
    /// `build` is given are the project's GitHub trackers the same rule reads as sources, and its
    /// record's GitHub code repositories.
    pub async fn keeper_handle<T, E, F, Fut>(
        &self,
        repo: &str,
        build: F,
    ) -> Result<T, HandleError<E>>
    where
        F: FnOnce(RecordSources) -> Fut,
        Fut: Future<Output = Result<T, E>>,
    {
        let at =
            |named: &&Named| named.kind == Host::Github && named.locator.eq_ignore_ascii_case(repo);
        let matched: Vec<&Named> = self.trackers.iter().filter(at).collect();
        let Some(first) = matched
            .iter()
            .find(|named| named.role == TrackerRole::Source)
            .or_else(|| matched.first())
        else {
            return match self.code_repository_project(repo) {
                Some(project) => build(self.sources_of(project))
                    .await
                    .map_err(HandleError::Build),
                None => Err(HandleError::Record(RecordError::Unnamed(repo.to_owned()))),
            };
        };
        let mut roles: BTreeMap<TrackerKey, TrackerRole> = BTreeMap::new();
        for named in self
            .trackers
            .iter()
            .filter(|named| named.project == first.project)
        {
            let role = if self.is_source(named) {
                TrackerRole::Source
            } else {
                TrackerRole::Tracking
            };
            roles
                .entry(named.key.clone())
                .and_modify(|held| {
                    if role == TrackerRole::Source {
                        *held = role;
                    }
                })
                .or_insert(role);
        }
        let key = &first.key;
        // The registry decides before anything is built: only a tracking tracker's key gives a
        // handle, which is then built.
        let handles = TrackerHandles::new(roles.into_iter().map(|(entry, role)| {
            let built = (&entry == key && role == TrackerRole::Tracking).then(|| Arc::new(()));
            (entry, role, built)
        }));
        handles
            .tracking(key)
            .map_err(|error| HandleError::Record(error.into()))?;
        build(self.sources_of(&first.project))
            .await
            .map_err(HandleError::Build)
    }

    /// The write handle for a glossary landing on `repo`: a repository that a source tracker's
    /// locator names, in any case, and that the same project's record names as a GitHub code
    /// repository is built as that code repository, with the project's sources, since a glossary
    /// landing reads its source from the pull request and writes only to the code repository's
    /// pull request. Any other repository is resolved as [`Records::keeper_handle`] resolves it.
    pub async fn glossary_handle<T, E, F, Fut>(
        &self,
        repo: &str,
        build: F,
    ) -> Result<T, HandleError<E>>
    where
        F: FnOnce(RecordSources) -> Fut,
        Fut: Future<Output = Result<T, E>>,
    {
        let code_project = self
            .trackers
            .iter()
            .filter(|named| {
                named.kind == Host::Github
                    && named.role == TrackerRole::Source
                    && named.locator.eq_ignore_ascii_case(repo)
            })
            .map(|named| &named.project)
            .find(|project| self.names_code_repository(project, repo));
        match code_project {
            Some(project) => build(self.sources_of(project))
                .await
                .map_err(HandleError::Build),
            None => self.keeper_handle(repo, build).await,
        }
    }

    /// Whether the record of `project` names `repo` among its GitHub code repositories, in any
    /// case.
    fn names_code_repository(&self, project: &ProjectId, repo: &str) -> bool {
        self.projects
            .iter()
            .filter(|record| record.id() == project)
            .flat_map(|record| record.repositories())
            .any(|code| code.host == Host::Github && code.repository.eq_ignore_ascii_case(repo))
    }

    /// Whether `named` is read as a source: some tracker of the records at its locator, in any
    /// case, is one.
    fn is_source(&self, named: &Named) -> bool {
        self.trackers.iter().any(|other| {
            other.role == TrackerRole::Source
                && other.kind == named.kind
                && other.locator.eq_ignore_ascii_case(&named.locator)
        })
    }

    /// The sources of `project`: the locators of its GitHub trackers read as sources, and its
    /// record's GitHub code repositories.
    fn sources_of(&self, project: &ProjectId) -> RecordSources {
        let sources = self
            .trackers
            .iter()
            .filter(|named| {
                &named.project == project && named.kind == Host::Github && self.is_source(named)
            })
            .map(|named| named.locator.clone());
        let code = self
            .projects
            .iter()
            .filter(|record| record.id() == project)
            .flat_map(|record| record.repositories())
            .filter(|code| code.host == Host::Github)
            .map(|code| code.repository.clone())
            .collect();
        RecordSources::new(Vec::new(), code).with_sources(sources)
    }

    /// The token sources of the records: every GitHub tracker they read as a source, the
    /// trackers the store holds among them whatever their project, each kept as a code
    /// repository only when its own project names it as one, and when every entry for it does.
    pub fn token_sources(&self) -> Sources {
        Sources::from_records(
            self.trackers
                .iter()
                .filter(|named| named.kind == Host::Github && self.is_source(named))
                .map(|named| SourceRepository {
                    repository: named.locator.clone(),
                    also_code: self.names_code_repository(&named.project, &named.locator),
                }),
        )
    }

    /// The first project whose record names `repo` among its GitHub code repositories, in any
    /// case.
    fn code_repository_project(&self, repo: &str) -> Option<&ProjectId> {
        self.projects
            .iter()
            .find(|project| {
                project.repositories().iter().any(|code| {
                    code.host == Host::Github && code.repository.eq_ignore_ascii_case(repo)
                })
            })
            .map(ProjectRecord::id)
    }
}

/// The text of the file at `path`.
fn read(path: &Path) -> Result<String, RecordError> {
    std::fs::read_to_string(path).map_err(|source| RecordError::Read {
        path: path.to_owned(),
        source,
    })
}

/// The record of the project setup file at `path`.
fn setup_record(path: &Path) -> Result<ProjectRecord, RecordError> {
    let text = read(path)?;
    load_project_setup(&text)
        .map_err(|source| RecordError::Setup {
            path: path.to_owned(),
            source,
        })?
        .into_record()
        .map_err(|source| RecordError::Record {
            path: path.to_owned(),
            source,
        })
}

#[cfg(test)]
mod tests {
    use mintswarm_core::testing::project::record;
    use mintswarm_domain::hosting::Host;
    use mintswarm_domain::ids::{ProjectId, TrackerKey};
    use mintswarm_domain::project::{ProjectRecord, TrackerRole};

    use mintswarm_core::tracker::sources::RecordSources;

    use super::{HandleError, Named, RecordError, Records};

    /// A record of `widgets` with the code repository `octo/code` and the tracking tracker
    /// `octo/widgets`, its decision tracker.
    fn widgets() -> ProjectRecord {
        record("widgets", &[("octo/code", "main")], "octo/widgets")
    }

    /// A build that must not run.
    async fn never_built(_: RecordSources) -> Result<(), ()> {
        panic!("a refused repository is never built")
    }

    async fn built(records: &Records, repo: &str) -> Result<(String, RecordSources), String> {
        records
            .keeper_handle(repo, |sources| async move {
                Ok::<_, ()>((repo.to_owned(), sources))
            })
            .await
            .map_err(|error| match error {
                HandleError::Record(error) => error.to_string(),
                HandleError::Build(()) => "build".to_owned(),
            })
    }

    #[tokio::test]
    async fn a_tracking_tracker_and_a_code_repository_are_built_in_any_case() {
        let records = Records::of(vec![widgets()]);
        let no_sources = RecordSources::new(Vec::new(), vec!["octo/code".to_owned()]);
        assert_eq!(
            built(&records, "Octo/Widgets").await,
            Ok(("Octo/Widgets".to_owned(), no_sources.clone()))
        );
        assert_eq!(
            built(&records, "octo/code").await,
            Ok(("octo/code".to_owned(), no_sources))
        );
    }

    #[tokio::test]
    async fn the_build_is_given_the_projects_sources_and_code_repositories() {
        let mut records = Records::of(vec![
            widgets(),
            record("gadgets", &[("octo/gadget-code", "main")], "octo/gadgets"),
        ]);
        records.trackers.push(Named {
            project: ProjectId("widgets".to_owned()),
            key: TrackerKey::new("upstream--widgets").expect("a tracker key"),
            kind: Host::Github,
            locator: "upstream/widgets".to_owned(),
            role: TrackerRole::Source,
        });
        records.trackers.push(Named {
            project: ProjectId("gadgets".to_owned()),
            key: TrackerKey::new("upstream--gadgets").expect("a tracker key"),
            kind: Host::Github,
            locator: "upstream/gadgets".to_owned(),
            role: TrackerRole::Source,
        });
        let widgets_sources = RecordSources::new(
            vec!["upstream/widgets".to_owned()],
            vec!["octo/code".to_owned()],
        );
        assert_eq!(
            built(&records, "octo/widgets")
                .await
                .map(|(_, sources)| sources),
            Ok(widgets_sources.clone())
        );
        assert_eq!(
            built(&records, "OCTO/code")
                .await
                .map(|(_, sources)| sources),
            Ok(widgets_sources)
        );
        assert_eq!(
            built(&records, "octo/gadget-code")
                .await
                .map(|(_, sources)| sources),
            Ok(RecordSources::new(
                vec!["upstream/gadgets".to_owned()],
                vec!["octo/gadget-code".to_owned()],
            ))
        );
    }

    #[tokio::test]
    async fn an_unnamed_repository_is_refused_and_not_built() {
        let records = Records::of(vec![record("widgets", &[], "octo/widgets")]);
        let refused = records
            .keeper_handle("octo/other", never_built)
            .await
            .expect_err("refused");
        assert!(matches!(
            refused,
            HandleError::Record(RecordError::Unnamed(_))
        ));
    }

    #[tokio::test]
    async fn a_locator_the_store_names_as_a_source_is_refused_and_not_built() {
        let mut records = Records::of(vec![widgets()]);
        records.trackers.push(Named {
            project: ProjectId("widgets".to_owned()),
            key: TrackerKey::new("octo--widgets").expect("a tracker key"),
            kind: Host::Github,
            locator: "OCTO/widgets".to_owned(),
            role: TrackerRole::Source,
        });
        let refused = records
            .keeper_handle("octo/widgets", never_built)
            .await
            .expect_err("refused");
        match refused {
            HandleError::Record(RecordError::Refused(refused)) => {
                assert_eq!(refused.key().as_str(), "octo--widgets");
            }
            other => panic!("expected a source refusal, got {other:?}"),
        }
    }
}
