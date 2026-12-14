//! The `plane.item_changed` and `plane.pull_changed` plane events: the work-item DAG's own state
//! of an item or a pull request changed. [`item_changed`] and [`pull_changed`] build them, and
//! `Changes` collects, over one locked transaction's writes, the rows whose version rose or that
//! were inserted, so the reconcile handlers append one event per row in that transaction.
//!
//! An event carries only its subject, and the pull event its linked item; a client re-reads the
//! row through `ObserveService`. It has no delivery key and no project attribute, and its actor
//! is the plane.

use std::collections::{BTreeMap, BTreeSet};

use mintswarm_domain::item_dag::ItemKey;
use mintswarm_domain::item_dag::pull::PullKey;
use mintswarm_proto::watch::v1;

use super::github::identifier;
use crate::item_dag::Written;
use crate::store::RowVersion;

/// The kind of an item row's plane event.
pub const ITEM_CHANGED_KIND: &str = "plane.item_changed";

/// The kind of a pull row's plane event.
pub const PULL_CHANGED_KIND: &str = "plane.pull_changed";

/// The plane as an event's actor.
fn plane_actor() -> v1::Actor {
    v1::Actor {
        r#type: v1::ActorType::Plane.into(),
        class: v1::ActorClass::Plane.into(),
        ..v1::Actor::default()
    }
}

/// The plane event of `kind` whose subject is `number` of `kind`'s item kind in `repository`.
fn plane_event(
    kind: &str,
    item_kind: v1::ItemKind,
    repository: &str,
    number: u64,
    body: v1::watch_event::Body,
) -> v1::WatchEvent {
    v1::WatchEvent {
        kind: kind.to_owned(),
        subject: Some(v1::Subject {
            repository: repository.to_owned(),
            item_kind: item_kind.into(),
            number,
            ..v1::Subject::default()
        }),
        actor: Some(plane_actor()),
        summary: format!("{kind} {}#{number}", identifier(repository)),
        body: Some(body),
        ..v1::WatchEvent::default()
    }
}

/// The `plane.item_changed` event of the item row `key`: its subject is the key's repository,
/// `ITEM_KIND_ISSUE` and the issue number, and its summary is
/// `plane.item_changed <owner/name>#<n>`.
pub fn item_changed(key: &ItemKey) -> v1::WatchEvent {
    plane_event(
        ITEM_CHANGED_KIND,
        v1::ItemKind::Issue,
        key.repository(),
        key.issue().0,
        v1::watch_event::Body::PlaneItemChanged(v1::PlaneItemChanged {}),
    )
}

/// The `plane.pull_changed` event of the pull row `key`, linked to `item`: its subject is the
/// key's repository, `ITEM_KIND_PULL_REQUEST` and the pull number, its body names the linked
/// item, unset when there is none, and its summary is `plane.pull_changed <owner/name>#<n>`.
pub fn pull_changed(key: &PullKey, item: Option<&ItemKey>) -> v1::WatchEvent {
    let item = item.map(|item| v1::ItemRef {
        repository: item.repository().to_owned(),
        number: item.issue().0,
    });
    plane_event(
        PULL_CHANGED_KIND,
        v1::ItemKind::PullRequest,
        key.repository(),
        key.number().0,
        v1::watch_event::Body::PlanePullChanged(v1::PlanePullChanged { item }),
    )
}

/// The rows one locked transaction changed: each item row and each pull row whose version rose
/// or that was inserted, once, a pull with the link its last write left.
#[derive(Debug, Default)]
pub(crate) struct Changes {
    items: BTreeSet<ItemKey>,
    pulls: BTreeMap<PullKey, Option<ItemKey>>,
}

impl Changes {
    /// Records the item write of `key`, expected at `expected`, that did `written`: the row
    /// when its version is set and differs from `expected`, every stub it created, every pull
    /// it linked, to `key`, and every pull it unlinked, to nothing. A row it deleted is dropped.
    pub(crate) fn item_written(
        &mut self,
        key: &ItemKey,
        expected: Option<RowVersion>,
        written: &Written,
    ) {
        if written.version.is_some() && written.version != expected {
            self.items.insert(key.clone());
        }
        self.items.extend(written.created.iter().cloned());
        for pull in &written.linked {
            self.pulls.insert(pull.clone(), Some(key.clone()));
        }
        for pull in &written.unlinked {
            self.pulls.insert(pull.clone(), None);
        }
        for deleted in &written.deleted {
            self.items.remove(deleted);
        }
    }

    /// Records the pull write of `key`, expected at `expected`, that left it at `version`,
    /// linked to `item`: the pull when `version` differs from `expected`.
    pub(crate) fn pull_written(
        &mut self,
        key: &PullKey,
        expected: Option<RowVersion>,
        version: RowVersion,
        item: Option<&ItemKey>,
    ) {
        if Some(version) != expected {
            self.pulls.insert(key.clone(), item.cloned());
        }
    }

    /// The events: the item events in key order, then the pull events in key order, one per
    /// row.
    pub(crate) fn events(&self) -> Vec<v1::WatchEvent> {
        self.items
            .iter()
            .map(item_changed)
            .chain(
                self.pulls
                    .iter()
                    .map(|(pull, item)| pull_changed(pull, item.as_ref())),
            )
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use mintswarm_domain::ids::{IssueNumber, PrNumber, ProjectId};
    use mintswarm_domain::item_dag::ItemKey;
    use mintswarm_domain::item_dag::pull::PullKey;
    use mintswarm_proto::watch::v1;

    use super::{Changes, ITEM_CHANGED_KIND, PULL_CHANGED_KIND, item_changed, pull_changed};
    use crate::item_dag::Written;
    use crate::store::RowVersion;

    fn key(issue: u64) -> ItemKey {
        ItemKey::new(ProjectId("p".to_owned()), "O/R", IssueNumber(issue))
    }

    fn pull(number: u64) -> PullKey {
        PullKey::new(ProjectId("p".to_owned()), "o/r", PrNumber(number))
    }

    fn subjects(events: &[v1::WatchEvent]) -> Vec<(String, u64)> {
        events
            .iter()
            .map(|event| {
                let subject = event.subject.clone().unwrap_or_default();
                (event.kind.clone(), subject.number)
            })
            .collect()
    }

    #[test]
    fn events_name_their_subject_and_the_plane() {
        let event = item_changed(&key(7));
        assert_eq!(event.kind, ITEM_CHANGED_KIND);
        let subject = event.subject.clone().unwrap_or_default();
        assert_eq!(subject.repository, "o/r");
        assert_eq!(subject.item_kind(), v1::ItemKind::Issue);
        assert_eq!(subject.number, 7);
        let actor = event.actor.clone().unwrap_or_default();
        assert_eq!(actor.r#type(), v1::ActorType::Plane);
        assert_eq!(actor.class(), v1::ActorClass::Plane);
        assert_eq!(event.summary, "plane.item_changed o/r#7");
        assert!(event.attributes.is_empty());

        let event = pull_changed(&pull(9), Some(&key(7)));
        assert_eq!(event.kind, PULL_CHANGED_KIND);
        let subject = event.subject.clone().unwrap_or_default();
        assert_eq!(subject.item_kind(), v1::ItemKind::PullRequest);
        assert_eq!(subject.number, 9);
        assert_eq!(event.summary, "plane.pull_changed o/r#9");
        let Some(v1::watch_event::Body::PlanePullChanged(body)) = event.body else {
            panic!("the body is a pull change");
        };
        assert_eq!(
            body.item,
            Some(v1::ItemRef {
                repository: "o/r".to_owned(),
                number: 7,
            })
        );
        let Some(v1::watch_event::Body::PlanePullChanged(body)) = pull_changed(&pull(9), None).body
        else {
            panic!("the body is a pull change");
        };
        assert_eq!(body.item, None);
    }

    #[test]
    fn changes_record_raised_inserted_and_linked_rows_once() {
        let mut changes = Changes::default();
        let stamped = Written {
            version: Some(RowVersion(3)),
            ..Written::default()
        };
        changes.item_written(&key(1), Some(RowVersion(3)), &stamped);
        changes.pull_written(&pull(5), Some(RowVersion(2)), RowVersion(2), None);
        assert!(changes.events().is_empty());

        let inserted = Written {
            version: Some(RowVersion(1)),
            created: BTreeSet::from([key(2), key(3)]),
            linked: BTreeSet::from([pull(4)]),
            ..Written::default()
        };
        changes.item_written(&key(1), None, &inserted);
        let raised = Written {
            version: Some(RowVersion(2)),
            deleted: BTreeSet::from([key(3)]),
            unlinked: BTreeSet::from([pull(6)]),
            ..Written::default()
        };
        changes.item_written(&key(1), Some(RowVersion(1)), &raised);
        changes.pull_written(&pull(5), Some(RowVersion(2)), RowVersion(3), Some(&key(1)));
        let events = changes.events();
        assert_eq!(
            subjects(&events),
            [
                (ITEM_CHANGED_KIND.to_owned(), 1),
                (ITEM_CHANGED_KIND.to_owned(), 2),
                (PULL_CHANGED_KIND.to_owned(), 4),
                (PULL_CHANGED_KIND.to_owned(), 5),
                (PULL_CHANGED_KIND.to_owned(), 6),
            ]
        );
        let deleted = Written {
            version: None,
            deleted: BTreeSet::from([key(1)]),
            ..Written::default()
        };
        changes.item_written(&key(1), Some(RowVersion(2)), &deleted);
        assert_eq!(
            subjects(&changes.events())[0],
            (ITEM_CHANGED_KIND.to_owned(), 2)
        );
    }
}
