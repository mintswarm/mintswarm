//! Plane facts: the facts the control plane writes about its own acts on a work item, with
//! provenance `live` and source `plane`, as one-record OTLP export requests ready for
//! [`super::PgFacts`].
//!
//! - **Item.** [`plane_item`] keys the item `<host>/<owner>/<repo>#<number>` on the tracker the
//!   caller gives and the issue number the caller gives, with the kind and components the caller
//!   read from the ingested issue; it needs no job, so a one-shot plane tool uses it too.
//!   [`plane_item_at`] does the same from a tracker kind and a repository locator.
//!   [`plane_item_for_job`] takes the number from the caller when one is given, and otherwise
//!   the job's own number ([`job_issue`]).
//! - **Fact.** [`plane_fact`] has the caller make the fact from the item and
//!   [`plane_provenance`], checks that the item and the provenance's kind and source are kept,
//!   the caller free to add gaps, and encodes it with the caller's
//!   [`Origin`], such as one [`plane_origin`] per process, or for a one-shot plane tool one
//!   [`one_shot_origin`] per run, each run its own writer instance. The fact's time is the
//!   caller's: the builder reads no clock.

use mintswarm_domain::facts::catalogue::{Provenance, ProvenanceKind, ProvenanceSource};
use mintswarm_domain::facts::ids::{ItemKey, ItemKeyError};
use mintswarm_domain::facts::{Fact, Item};
use mintswarm_domain::hosting::{DEFAULT_GIT_HOST, Host};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_domain::project::Tracker;
use mintswarm_domain::tracker::IssueType;
use mintswarm_proto::job::queue::{Job, JobScope};
use mintswarm_proto::otlp::{self, Export, Origin};

/// The `service.name` of the facts the plane writes.
pub const PLANE_SERVICE_NAME: &str = "mintswarm-server";

/// Why a plane fact could not be built.
#[derive(Debug, thiserror::Error)]
pub enum PlaneFactError {
    /// No issue number was given, and the job is not a service job of one issue.
    #[error("no issue number names the fact's item")]
    NoIssue,
    /// The tracker's locator is not `owner/name` with exactly one `/`.
    #[error("the tracker locator `{0}` is not owner/name")]
    Locator(String),
    /// The parts do not make an item key.
    #[error("the item key is not valid")]
    Key(#[source] ItemKeyError),
    /// The fact made does not carry the plane's provenance kind and source.
    #[error("a plane fact must carry provenance live and source plane")]
    Provenance,
    /// The fact made is about another item than the one given.
    #[error("the fact is about another item than the one given")]
    Item,
    /// The fact has no OTLP encoding.
    #[error("the fact has no OTLP encoding")]
    Encode(#[source] otlp::Error),
}

/// The plane process as a writer: [`PLANE_SERVICE_NAME`], the crate's version, the process's
/// `instance_id` and the machine's `host_name`, both the caller's.
pub fn plane_origin(instance_id: impl Into<String>, host_name: impl Into<String>) -> Origin {
    Origin {
        service_name: PLANE_SERVICE_NAME.to_owned(),
        service_version: env!("CARGO_PKG_VERSION").to_owned(),
        instance_id: instance_id.into(),
        host_name: host_name.into(),
    }
}

/// A one-shot plane tool's run as a writer: [`plane_origin`] with a fresh UUIDv7 as its
/// instance id, so each call names a writer instance of its own, and the machine's `host_name`,
/// the caller's.
pub fn one_shot_origin(host_name: impl Into<String>) -> Origin {
    plane_origin(uuid::Uuid::now_v7().to_string(), host_name)
}

/// The provenance of every plane fact: `live`, from the `plane`, with no gaps.
pub fn plane_provenance() -> Provenance {
    Provenance {
        kind: ProvenanceKind::Live,
        source: ProvenanceSource::Plane,
        gaps: None,
    }
}

/// The issue number of a service job of one issue; `None` for any other job.
pub fn job_issue(job: &Job) -> Option<IssueNumber> {
    match &job.scope {
        JobScope::Service(scope) => scope.issue.clone(),
        JobScope::Item(_) | JobScope::Plane => None,
    }
}

/// The item `number` on `tracker`, of `kind`, with `components` in the issue's order:
/// [`plane_item_at`] with the tracker's kind and locator.
pub fn plane_item(
    tracker: &Tracker,
    number: IssueNumber,
    kind: IssueType,
    components: Vec<String>,
) -> Result<Item, PlaneFactError> {
    plane_item_at(tracker.kind, &tracker.locator, number, kind, components)
}

/// The item `number` in `repository`, an `owner/name` locator on a tracker of kind `host`, of
/// `kind`, with `components` in the issue's order. The key's host is the tracker kind's git
/// host, and its owner and repository are the locator's two halves.
pub fn plane_item_at(
    host: Host,
    repository: &str,
    number: IssueNumber,
    kind: IssueType,
    components: Vec<String>,
) -> Result<Item, PlaneFactError> {
    let git_host = match host {
        Host::Github => DEFAULT_GIT_HOST,
    };
    let (owner, name) = match repository.split_once('/') {
        Some((owner, name)) if !name.contains('/') => (owner, name),
        _ => return Err(PlaneFactError::Locator(repository.to_owned())),
    };
    let key = ItemKey::new(git_host, owner, name, number.0).map_err(PlaneFactError::Key)?;
    Ok(Item::new(key, kind, components))
}

/// The item [`plane_item`] makes for the number `issue` when one is given, and otherwise for
/// the number of `job`, a service job of one issue; [`PlaneFactError::NoIssue`] when neither
/// names one.
pub fn plane_item_for_job(
    tracker: &Tracker,
    job: &Job,
    issue: Option<IssueNumber>,
    kind: IssueType,
    components: Vec<String>,
) -> Result<Item, PlaneFactError> {
    let number = issue
        .or_else(|| job_issue(job))
        .ok_or(PlaneFactError::NoIssue)?;
    plane_item(tracker, number, kind, components)
}

/// The export request of the fact `make` builds from `item` and [`plane_provenance`], written
/// by `origin`. A fact whose provenance is not `live` from the `plane` is
/// [`PlaneFactError::Provenance`], whatever its gaps, and one about another item
/// [`PlaneFactError::Item`]. The fact's time is whatever `make` writes.
pub fn plane_fact(
    origin: &Origin,
    item: Item,
    make: impl FnOnce(Item, Provenance) -> Fact,
) -> Result<Export, PlaneFactError> {
    let fact = make(item.clone(), plane_provenance());
    let provenance = fact.provenance();
    if provenance.kind != ProvenanceKind::Live || provenance.source != ProvenanceSource::Plane {
        return Err(PlaneFactError::Provenance);
    }
    if *fact.item() != item {
        return Err(PlaneFactError::Item);
    }
    otlp::encode(&fact, origin).map_err(PlaneFactError::Encode)
}
