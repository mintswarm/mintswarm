//! The record options the keeper's `assign`, `release` and `comment` take, shared for any
//! keeper command that writes: `--config` or `--project-setup`, exactly one of them, give the
//! project records a command resolves its `--repo` against before anything is sent.
//!
//! - `--config PATH` reads the `projects` of the plane's `mintswarm.yaml` at PATH, and the
//!   trackers the store at its `database` holds in `project_trackers`; a store that cannot be
//!   reached refuses.
//! - `--project-setup PATH` reads one project setup file and its record.
//! - With neither, every request is refused.
//!
//! [`Records::keeper_handle`] matches `--repo` to a tracker's locator, ignoring ASCII case, and
//! takes the write handle from that project's [`TrackerHandles`] by the tracker's key, so a
//! source tracker is refused with [`SourceWriteRefused`] naming the key. When the config and the
//! store name one locator with different roles, it is read as a source. A repository the
//! records name only as a code repository is written as one, and any other repository is
//! refused. Every error here is a refusal before GitHub is reached.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use clap::Args;
use mintswarm_config::{load_plane_config, load_project_setup};
use mintswarm_core::plane::{DatabaseConfigError, database_config};
use mintswarm_core::projects::{StoredTrackersError, stored_trackers};
use mintswarm_core::tracker::handles::{TrackerHandles, TrackingError};
use mintswarm_domain::hosting::Host;
use mintswarm_domain::ids::{ProjectId, TrackerKey};
use mintswarm_domain::project::{ProjectRecord, ProjectRecordError, TrackerRole};
use mintswarm_domain::tracker::SourceWriteRefused;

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

    /// The write handle for the GitHub repository `repo` (`owner/name`), which `build` makes.
    ///
    /// A repository a tracker's locator names, in any case, is resolved through that project's
    /// [`TrackerHandles::tracking`] by the tracker's key: a source tracker's is refused with
    /// [`SourceWriteRefused`], and is never built. A locator named both as a source and as a
    /// tracking tracker is a source. A repository named only as a code repository is built as
    /// one, and any other repository is refused.
    pub fn keeper_handle<T, E>(
        &self,
        repo: &str,
        build: impl FnOnce() -> Result<T, E>,
    ) -> Result<Arc<T>, HandleError<E>> {
        let at =
            |named: &&Named| named.kind == Host::Github && named.locator.eq_ignore_ascii_case(repo);
        let matched: Vec<&Named> = self.trackers.iter().filter(at).collect();
        let Some(first) = matched
            .iter()
            .find(|named| named.role == TrackerRole::Source)
            .or_else(|| matched.first())
        else {
            return if self.names_code_repository(repo) {
                build().map(Arc::new).map_err(HandleError::Build)
            } else {
                Err(HandleError::Record(RecordError::Unnamed(repo.to_owned())))
            };
        };
        let is_source = |named: &Named| {
            self.trackers.iter().any(|other| {
                other.role == TrackerRole::Source
                    && other.kind == named.kind
                    && other.locator.eq_ignore_ascii_case(&named.locator)
            })
        };
        let mut roles: BTreeMap<TrackerKey, TrackerRole> = BTreeMap::new();
        for named in self
            .trackers
            .iter()
            .filter(|named| named.project == first.project)
        {
            let role = if is_source(named) {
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
        let handle = match roles.get(key) {
            Some(TrackerRole::Tracking) => Some(Arc::new(build().map_err(HandleError::Build)?)),
            _ => None,
        };
        let handles = TrackerHandles::new(roles.into_iter().map(|(entry, role)| {
            let built = if &entry == key { handle.clone() } else { None };
            (entry, role, built)
        }));
        handles
            .tracking(key)
            .map_err(|error| HandleError::Record(error.into()))
    }

    /// Whether a record names `repo` among its GitHub code repositories, in any case.
    fn names_code_repository(&self, repo: &str) -> bool {
        self.projects.iter().any(|project| {
            project
                .repositories()
                .iter()
                .any(|code| code.host == Host::Github && code.repository.eq_ignore_ascii_case(repo))
        })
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

    use super::{HandleError, Named, RecordError, Records};

    /// A record of `widgets` with the code repository `octo/code` and the tracking tracker
    /// `octo/widgets`, its decision tracker.
    fn widgets() -> ProjectRecord {
        record("widgets", &[("octo/code", "main")], "octo/widgets")
    }

    fn built(records: &Records, repo: &str) -> Result<String, String> {
        records
            .keeper_handle(repo, || Ok::<_, ()>(repo.to_owned()))
            .map(|handle| (*handle).clone())
            .map_err(|error| match error {
                HandleError::Record(error) => error.to_string(),
                HandleError::Build(()) => "build".to_owned(),
            })
    }

    #[test]
    fn a_tracking_tracker_and_a_code_repository_are_built_in_any_case() {
        let records = Records::of(vec![widgets()]);
        assert_eq!(
            built(&records, "Octo/Widgets").as_deref(),
            Ok("Octo/Widgets")
        );
        assert_eq!(built(&records, "octo/code").as_deref(), Ok("octo/code"));
    }

    #[test]
    fn an_unnamed_repository_is_refused_and_not_built() {
        let records = Records::of(vec![record("widgets", &[], "octo/widgets")]);
        let refused = records
            .keeper_handle("octo/other", || -> Result<(), ()> {
                panic!("an unnamed repository is never built")
            })
            .expect_err("refused");
        assert!(matches!(
            refused,
            HandleError::Record(RecordError::Unnamed(_))
        ));
    }

    #[test]
    fn a_locator_the_store_names_as_a_source_is_refused_and_not_built() {
        let mut records = Records::of(vec![widgets()]);
        records.trackers.push(Named {
            project: ProjectId("widgets".to_owned()),
            key: TrackerKey::new("octo--widgets").expect("a tracker key"),
            kind: Host::Github,
            locator: "OCTO/widgets".to_owned(),
            role: TrackerRole::Source,
        });
        let refused = records
            .keeper_handle("octo/widgets", || -> Result<(), ()> {
                panic!("a source is never built")
            })
            .expect_err("refused");
        match refused {
            HandleError::Record(RecordError::Refused(refused)) => {
                assert_eq!(refused.key().as_str(), "octo--widgets");
            }
            other => panic!("expected a source refusal, got {other:?}"),
        }
    }
}
