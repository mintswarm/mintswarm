//! The daemon's store task: it keeps the runner's stores under `repos/` in step with the
//! session's facts.
//!
//! On each change of the facts, each adoption of a `RegisterResponse` or a `HelloAccepted`, the
//! task runs [`RepoStores::ensure`] on a blocking thread with the facts' repositories and
//! locations. For each location that has a store, it then requests an unfenced fetch credential
//! for the location's role from the session and fetches the location's ref on a blocking
//! thread. A failure is logged as a `mintswarm-runner: stores:` line that names no token, and
//! the next adoption tries again. The set is then published on a watch channel,
//! [`StoreTask::stores`].

use std::io::Write;
use std::path::PathBuf;
use std::sync::Arc;

use mintswarm_domain::vcs::Token;
use mintswarm_proto::runner::v1::credential_request::Binding;
use mintswarm_proto::runner::v1::credential_target::Place;
use mintswarm_proto::runner::v1::{
    CredentialRequest, CredentialTarget, FetchBinding, LocationRole, LocationTarget, ProbeResult,
};
use tokio::sync::watch;
use tokio::task::JoinHandle;

use crate::daemon::SharedLog;
use crate::daemon::session::{Facts, Session};
use crate::exec::git::{GitHostSettings, RepoStores, role_name};

/// The running store task and the stores it last published; dropping it aborts the task.
#[derive(Debug)]
pub struct StoreTask {
    task: JoinHandle<()>,
    stores: watch::Receiver<Option<Arc<RepoStores>>>,
}

impl StoreTask {
    /// Starts the task on the current tokio runtime, for the runner directory `dir`, with the
    /// `tool.git` probe result `git` and the git host settings `host`, logging to `log`.
    pub fn spawn(
        dir: PathBuf,
        git: ProbeResult,
        host: GitHostSettings,
        session: Arc<Session>,
        log: SharedLog,
    ) -> StoreTask {
        let (publish, stores) = watch::channel(None);
        let task = tokio::spawn(run(dir, git, host, session, log, publish));
        StoreTask { task, stores }
    }

    /// A receiver of the stores the task publishes: `None` until the first set is built.
    pub fn stores(&self) -> watch::Receiver<Option<Arc<RepoStores>>> {
        self.stores.clone()
    }

    /// Aborts the task.
    pub fn abort(&self) {
        self.task.abort();
    }
}

impl Drop for StoreTask {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The task: rebuilds and publishes the set on each change of the facts, until the session's
/// status sender is gone.
async fn run(
    dir: PathBuf,
    git: ProbeResult,
    host: GitHostSettings,
    session: Arc<Session>,
    mut log: SharedLog,
    publish: watch::Sender<Option<Arc<RepoStores>>>,
) {
    let mut status = session.watch();
    let mut last: Option<Facts> = None;
    loop {
        let facts = status.borrow_and_update().facts.clone();
        if let Some(current) = facts
            && last.as_ref() != Some(&current)
        {
            if let Some(stores) = rebuild(&dir, &git, &host, &current, &session, &log).await {
                publish.send_replace(Some(stores));
            }
            last = Some(current);
        }
        if status.changed().await.is_err() {
            let _ = writeln!(log, "mintswarm-runner: stores: the session ended");
            return;
        }
    }
}

/// Builds the set for `facts` and fetches each served location's ref; `None` when the blocking
/// thread did not finish.
async fn rebuild(
    dir: &std::path::Path,
    git: &ProbeResult,
    host: &GitHostSettings,
    facts: &Facts,
    session: &Session,
    log: &SharedLog,
) -> Option<Arc<RepoStores>> {
    let (dir, git, host, facts_owned, mut thread_log) = (
        dir.to_owned(),
        git.clone(),
        host.clone(),
        facts.clone(),
        log.clone(),
    );
    let built = tokio::task::spawn_blocking(move || {
        RepoStores::ensure(
            &dir,
            &git,
            &host,
            &facts_owned.repositories,
            facts_owned.definitions.as_ref(),
            facts_owned.settings.as_ref(),
            &mut thread_log,
        )
    })
    .await;
    let mut log = log.clone();
    let stores = match built {
        Ok(stores) => Arc::new(stores),
        Err(error) => {
            let _ = writeln!(
                log,
                "mintswarm-runner: stores: the stores could not be built: {error}"
            );
            return None;
        }
    };
    for role in stores.served_roles() {
        fetch(&stores, role, session, &mut log).await;
    }
    Some(stores)
}

/// Fetches the ref of the location of `role`, logging any failure.
async fn fetch(
    stores: &Arc<RepoStores>,
    role: LocationRole,
    session: &Session,
    log: &mut SharedLog,
) {
    let name = role_name(role);
    let credential = match session.credential(&location_fetch_request(role)).await {
        Ok(credential) => credential,
        Err(error) => {
            let _ = writeln!(
                log,
                "mintswarm-runner: stores: no fetch credential for the {name} location: {error}"
            );
            return;
        }
    };
    let token = credential
        .token
        .map(|secret| secret.value)
        .unwrap_or_default();
    let set = Arc::clone(stores);
    let fetched = tokio::task::spawn_blocking(move || set.fetch(role, Token::new(&token))).await;
    match fetched {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => {
            let _ = writeln!(
                log,
                "mintswarm-runner: stores: the fetch of the {name} location failed: {error}"
            );
        }
        Err(error) => {
            let _ = writeln!(
                log,
                "mintswarm-runner: stores: the fetch of the {name} location did not finish: \
                 {error}"
            );
        }
    }
}

/// An unfenced fetch credential request for the location of `role`; the session numbers it.
fn location_fetch_request(role: LocationRole) -> CredentialRequest {
    CredentialRequest {
        request_id: String::new(),
        target: Some(CredentialTarget {
            place: Some(Place::Location(LocationTarget { role: role.into() })),
        }),
        fence: None,
        binding: Some(Binding::Fetch(FetchBinding {})),
    }
}
