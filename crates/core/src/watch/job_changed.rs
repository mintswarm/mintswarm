//! The `plane.job_changed` plane event: the job log stored a row that names a plane job. The
//! event is a wake-up: a client re-reads the job through `ObserveService.ListJobs` or
//! `ObserveService.ListStageRuns`. The [`JobLogFollower`](super::JobLogFollower) appends one per
//! row.
//!
//! A runner's outbox row keeps its kind as the wire sent it, so a row's kind reaches the event
//! only through [`log_kind`]'s form check; a kind that fails it is left out everywhere.
//!
//! The event's delivery key is `plane.job_changed:<item_seq>`, so the watch log drops a repeated
//! append of a row's event while the first copy is stored.

use std::collections::HashMap;

use mintswarm_domain::hosting::GitHost;
use mintswarm_domain::ids::{IssueNumber, JobId, PrNumber};
use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::watch::v1;
use uuid::Uuid;

use super::github::identifier;
use super::merge_refused::PlaneEvent;

/// The kind of a job change's plane event.
pub const JOB_CHANGED_KIND: &str = "plane.job_changed";

/// The longest row kind the event carries, in bytes.
const LOG_KIND_MAX: usize = 64;

/// The number of the item a job is about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ItemNumber {
    /// An issue's, the job's work item.
    Issue(IssueNumber),
    /// A pull request's, which only an interaction's record names.
    PullRequest(PrNumber),
}

impl ItemNumber {
    /// The bare number.
    fn get(&self) -> u64 {
        match self {
            Self::Issue(number) => number.0,
            Self::PullRequest(number) => number.0,
        }
    }

    /// The item's kind in a subject, and the part of its web address before the number.
    fn kind(&self) -> (v1::ItemKind, &'static str) {
        match self {
            Self::Issue(_) => (v1::ItemKind::Issue, "issues"),
            Self::PullRequest(_) => (v1::ItemKind::PullRequest, "pull"),
        }
    }
}

/// A job-log row that names a plane job, with what the plane knows of the job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    /// The plane job the row names.
    pub job: JobId,
    /// The row's place in the job log.
    pub item_seq: Uuid,
    /// The row's kind as stored, unchecked.
    pub row_kind: String,
    /// The job's kind; `None` when the plane does not know it.
    pub job_kind: Option<Kind>,
    /// The job's work item, or the issue or pull request of an interaction's record, by its
    /// repository, `owner/name` in lower case, and its number; `None` when the job has none or the
    /// plane no longer knows it.
    pub item: Option<(String, ItemNumber)>,
}

/// `raw` when it matches `^[a-z0-9_.]{1,64}$`, and `None` otherwise.
pub fn log_kind(raw: &str) -> Option<&str> {
    let allowed = |byte: u8| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'_' | b'.');
    ((1..=LOG_KIND_MAX).contains(&raw.len()) && raw.bytes().all(allowed)).then_some(raw)
}

/// The `plane.job_changed` event of `change`, with the item's web address on the git host `git`:
///
/// - the subject is the job, and its item when it has one, `ITEM_KIND_ISSUE` or
///   `ITEM_KIND_PULL_REQUEST` with its repository, number and URL; without one it is `ITEM_KIND_NONE` and the job alone. An item
///   with an empty repository or number 0 counts as none;
/// - the actor is the plane, `ACTOR_TYPE_PLANE` and `ACTOR_CLASS_PLANE`, with no login;
/// - the attributes are `job_kind`, the kind's generated name, when it is known, and `log_kind`,
///   the row's kind, when it passes [`log_kind`];
/// - the summary is `plane.job_changed <owner/name>#<n> <job_kind> <log_kind>`, with the job's id
///   in the item's place when there is none, built from those fields only and without the ones
///   that are absent;
/// - the body carries the job's id, the row's `item_seq` and its checked kind.
pub fn event(git: &GitHost, change: &Change) -> PlaneEvent {
    let Change {
        job,
        item_seq,
        row_kind,
        job_kind,
        item,
    } = change;
    let job_kind = job_kind.map(Kind::as_str_name);
    let log_kind = log_kind(row_kind);
    let item = item
        .as_ref()
        .filter(|(repository, number)| !repository.is_empty() && number.get() != 0);
    let subject = match item {
        Some((repository, number)) => {
            let (item_kind, path) = number.kind();
            let number = number.get();
            v1::Subject {
                repository: repository.clone(),
                item_kind: item_kind.into(),
                number,
                url: format!("https://{git}/{repository}/{path}/{number}"),
                job_id: job.0.clone(),
                ..v1::Subject::default()
            }
        }
        None => v1::Subject {
            item_kind: v1::ItemKind::None.into(),
            job_id: job.0.clone(),
            ..v1::Subject::default()
        },
    };
    let place = match item {
        Some((repository, number)) => format!("{}#{}", identifier(repository), number.get()),
        None => job.0.clone(),
    };
    let mut summary = format!("{JOB_CHANGED_KIND} {place}");
    let mut attributes = HashMap::new();
    for (name, value) in [("job_kind", job_kind), ("log_kind", log_kind)] {
        if let Some(value) = value {
            summary.push(' ');
            summary.push_str(value);
            attributes.insert(name.to_owned(), value.to_owned());
        }
    }
    let event = v1::WatchEvent {
        kind: JOB_CHANGED_KIND.to_owned(),
        subject: Some(subject),
        actor: Some(v1::Actor {
            r#type: v1::ActorType::Plane.into(),
            class: v1::ActorClass::Plane.into(),
            ..v1::Actor::default()
        }),
        attributes,
        summary,
        body: Some(v1::watch_event::Body::PlaneJobChanged(
            v1::PlaneJobChanged {
                job_id: job.0.clone(),
                item_seq: item_seq.to_string(),
                log_kind: log_kind.map(str::to_owned),
            },
        )),
        ..v1::WatchEvent::default()
    };
    PlaneEvent {
        event,
        delivery: format!("{JOB_CHANGED_KIND}:{item_seq}"),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use mintswarm_domain::hosting::GitHost;
    use mintswarm_domain::ids::{IssueNumber, JobId, PrNumber};
    use mintswarm_proto::job::kind::Kind;
    use mintswarm_proto::job::v1::{InteractionKind, JobKind};
    use mintswarm_proto::watch::v1;
    use uuid::Uuid;

    use super::{Change, ItemNumber, event, log_kind};

    const ITEM_SEQ: Uuid = Uuid::from_u128(0x0193_a1b2_0000_7000_8000_0000_0000_0004);

    /// A change of the implement job 42 on `o/r#7`, by a `priority_changed` row.
    fn change() -> Change {
        Change {
            job: JobId("42".to_owned()),
            item_seq: ITEM_SEQ,
            row_kind: "priority_changed".to_owned(),
            job_kind: Some(Kind::Job(JobKind::Implement)),
            item: Some(("o/r".to_owned(), ItemNumber::Issue(IssueNumber(7)))),
        }
    }

    /// The whole event of job 42 with these parts.
    fn expected(
        subject: v1::Subject,
        attributes: &[(&str, &str)],
        summary: &str,
        log_kind: Option<&str>,
    ) -> v1::WatchEvent {
        v1::WatchEvent {
            kind: "plane.job_changed".to_owned(),
            subject: Some(subject),
            actor: Some(v1::Actor {
                r#type: v1::ActorType::Plane.into(),
                class: v1::ActorClass::Plane.into(),
                ..v1::Actor::default()
            }),
            attributes: attributes
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect::<HashMap<_, _>>(),
            summary: summary.to_owned(),
            body: Some(v1::watch_event::Body::PlaneJobChanged(
                v1::PlaneJobChanged {
                    job_id: "42".to_owned(),
                    item_seq: "0193a1b2-0000-7000-8000-000000000004".to_owned(),
                    log_kind: log_kind.map(str::to_owned),
                },
            )),
            ..v1::WatchEvent::default()
        }
    }

    fn item_subject() -> v1::Subject {
        v1::Subject {
            repository: "o/r".to_owned(),
            item_kind: v1::ItemKind::Issue.into(),
            number: 7,
            url: "https://github.com/o/r/issues/7".to_owned(),
            job_id: "42".to_owned(),
            ..v1::Subject::default()
        }
    }

    fn job_subject() -> v1::Subject {
        v1::Subject {
            item_kind: v1::ItemKind::None.into(),
            job_id: "42".to_owned(),
            ..v1::Subject::default()
        }
    }

    #[test]
    fn log_kind_takes_one_to_64_lower_case_digits_underscores_and_dots() {
        let longest = "a".repeat(64);
        for kind in ["a", "priority_changed", "stage.ended_2", &longest] {
            assert_eq!(log_kind(kind), Some(kind));
        }
        let too_long = "a".repeat(65);
        for kind in [
            "",
            &too_long,
            "Priority_changed",
            "priority changed",
            "priority_changed\n",
            "priorité",
            "priority-changed",
        ] {
            assert_eq!(log_kind(kind), None, "{kind:?}");
        }
    }

    #[test]
    fn a_job_with_an_item_names_it() {
        let got = event(&GitHost::default(), &change());
        assert_eq!(
            got.delivery,
            "plane.job_changed:0193a1b2-0000-7000-8000-000000000004"
        );
        assert_eq!(
            got.event,
            expected(
                item_subject(),
                &[
                    ("job_kind", "JOB_KIND_IMPLEMENT"),
                    ("log_kind", "priority_changed")
                ],
                "plane.job_changed o/r#7 JOB_KIND_IMPLEMENT priority_changed",
                Some("priority_changed"),
            )
        );
    }

    #[test]
    fn a_pull_request_is_the_item_of_its_interaction() {
        let got = event(
            &GitHost::default(),
            &Change {
                row_kind: "interaction_ended".to_owned(),
                job_kind: Some(Kind::Interaction(InteractionKind::ReviewPr)),
                item: Some(("o/code".to_owned(), ItemNumber::PullRequest(PrNumber(7)))),
                ..change()
            },
        );
        assert_eq!(
            got.event,
            expected(
                v1::Subject {
                    repository: "o/code".to_owned(),
                    item_kind: v1::ItemKind::PullRequest.into(),
                    url: "https://github.com/o/code/pull/7".to_owned(),
                    ..item_subject()
                },
                &[
                    ("job_kind", "INTERACTION_KIND_REVIEW_PR"),
                    ("log_kind", "interaction_ended")
                ],
                "plane.job_changed o/code#7 INTERACTION_KIND_REVIEW_PR interaction_ended",
                Some("interaction_ended"),
            )
        );
    }

    #[test]
    fn a_job_without_an_item_names_only_the_job() {
        for item in [
            None,
            Some((String::new(), ItemNumber::Issue(IssueNumber(7)))),
            Some(("o/r".to_owned(), ItemNumber::Issue(IssueNumber(0)))),
        ] {
            let got = event(
                &GitHost::default(),
                &Change {
                    job_kind: Some(Kind::Job(JobKind::Sweep)),
                    item,
                    ..change()
                },
            );
            assert_eq!(
                got.event,
                expected(
                    job_subject(),
                    &[
                        ("job_kind", "JOB_KIND_SWEEP"),
                        ("log_kind", "priority_changed")
                    ],
                    "plane.job_changed 42 JOB_KIND_SWEEP priority_changed",
                    Some("priority_changed"),
                )
            );
        }
    }

    #[test]
    fn a_job_of_no_known_kind_has_no_job_kind() {
        let got = event(
            &GitHost::default(),
            &Change {
                job_kind: None,
                item: None,
                ..change()
            },
        );
        assert_eq!(
            got.event,
            expected(
                job_subject(),
                &[("log_kind", "priority_changed")],
                "plane.job_changed 42 priority_changed",
                Some("priority_changed"),
            )
        );
    }

    #[test]
    fn a_row_kind_that_fails_the_check_is_left_out_everywhere() {
        let got = event(
            &GitHost::default(),
            &Change {
                row_kind: "Bad Kind".to_owned(),
                ..change()
            },
        );
        assert_eq!(
            got.event,
            expected(
                item_subject(),
                &[("job_kind", "JOB_KIND_IMPLEMENT")],
                "plane.job_changed o/r#7 JOB_KIND_IMPLEMENT",
                None,
            )
        );
    }

    #[test]
    fn a_repository_that_is_no_identifier_is_masked_in_the_summary() {
        let got = event(
            &GitHost::default(),
            &Change {
                item: Some(("o/r x".to_owned(), ItemNumber::Issue(IssueNumber(7)))),
                ..change()
            },
        );
        assert_eq!(
            got.event.summary,
            "plane.job_changed ?#7 JOB_KIND_IMPLEMENT priority_changed"
        );
    }
}
