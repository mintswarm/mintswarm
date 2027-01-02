//! The stored names of `job.proto`'s ten vocabulary enums, `Executor`, `JobStatus`, `BlockReason`,
//! `WorkItemKind`, `JobKind`, `InteractionKind`, `EscalationCause`, `JobState`, `Event` and
//! `AssignReason`: every value of each, read from the embedded descriptor set through
//! `mintswarm_proto::descriptor_pool`, round-trips through `as_str_name()` and `from_str_name()`,
//! `Display` writes the same name, and `job::specified` walks exactly the values other than
//! `*_UNSPECIFIED`, in number order. A job's stored `Kind` reads back every job and interaction
//! kind name, and no other. `job.proto` holds exactly these ten enums and no message.

use std::collections::{BTreeSet, HashSet};

use mintswarm_proto::job::kind::Kind;
use mintswarm_proto::job::specified;
use mintswarm_proto::job::v1;
use mintswarm_proto::job::v1::{InteractionKind, JobKind};
use mintswarm_proto::prost_types::EnumDescriptorProto;

/// The vocabulary file, its name in the descriptor set.
const JOB_PROTO: &str = "mintswarm/job/v1/job.proto";

/// `job.proto`'s ten vocabulary enums.
const VOCABULARY: [&str; 10] = [
    "WorkItemKind",
    "JobState",
    "Event",
    "EscalationCause",
    "AssignReason",
    "JobKind",
    "InteractionKind",
    "Executor",
    "JobStatus",
    "BlockReason",
];

/// `job.proto`'s message count and enum descriptors, from the embedded descriptor set.
fn job_file() -> (usize, Vec<EnumDescriptorProto>) {
    let file = mintswarm_proto::descriptor_pool()
        .expect("the embedded descriptor set decodes")
        .get_file_by_name(JOB_PROTO)
        .expect("the descriptor set holds job.proto");
    let file = file.file_descriptor_proto();
    (file.message_type.len(), file.enum_type.clone())
}

/// A test that every value of `mintswarm_proto::job::v1::$name` in the descriptor pool
/// round-trips through its names and is walked by `specified`.
macro_rules! round_trip {
    ($test:ident, $name:ident) => {
        #[test]
        fn $test() {
            let full_name = concat!("mintswarm.job.v1.", stringify!($name));
            let descriptor = mintswarm_proto::descriptor_pool()
                .expect("the embedded descriptor set decodes")
                .get_enum_by_name(full_name)
                .unwrap_or_else(|| panic!("the descriptor set holds {full_name}"));

            let mut values: Vec<(i32, String)> = descriptor
                .values()
                .map(|value| (value.number(), value.name().to_owned()))
                .collect();
            values.sort();
            assert!(!values.is_empty(), "{full_name} has values");

            let mut expected = Vec::new();
            for (number, name) in &values {
                let value = v1::$name::try_from(*number)
                    .unwrap_or_else(|_| panic!("{name} = {number} converts"));
                assert_eq!(value.as_str_name(), name);
                assert_eq!(v1::$name::from_str_name(name), Some(value), "{name}");
                assert_eq!(value.to_string(), *name);
                if *number == 0 {
                    assert!(name.ends_with("_UNSPECIFIED"), "{name} is numbered 0");
                } else {
                    expected.push(value);
                }
            }

            let walked: Vec<v1::$name> = specified::<v1::$name>().collect();
            assert_eq!(walked, expected);
        }
    };
}

round_trip!(executor_round_trips, Executor);
round_trip!(job_status_round_trips, JobStatus);
round_trip!(block_reason_round_trips, BlockReason);
round_trip!(work_item_kind_round_trips, WorkItemKind);
round_trip!(job_kind_round_trips, JobKind);
round_trip!(interaction_kind_round_trips, InteractionKind);
round_trip!(escalation_cause_round_trips, EscalationCause);
round_trip!(job_state_round_trips, JobState);
round_trip!(event_round_trips, Event);
round_trip!(assign_reason_round_trips, AssignReason);

#[test]
fn kind_reads_back_every_stored_name() {
    let kinds: Vec<Kind> = specified::<JobKind>()
        .map(Kind::Job)
        .chain(specified::<InteractionKind>().map(Kind::Interaction))
        .collect();
    let mut names = HashSet::new();
    for kind in &kinds {
        let name = kind.as_str_name();
        assert_eq!(Kind::from_str_name(name), Some(*kind), "{name}");
        assert_eq!(kind.to_string(), name);
        assert!(names.insert(name), "{name} names two kinds");
    }
    assert_eq!(names.len(), kinds.len());
    assert_eq!(
        Kind::from_str_name("INTERACTION_KIND_PERMISSION"),
        Some(Kind::Interaction(InteractionKind::Permission))
    );
    for refused in [
        JobKind::Unspecified.as_str_name(),
        InteractionKind::Unspecified.as_str_name(),
        "plan",
        "review_pr",
        "JOB_KIND_QUEUED",
    ] {
        assert_eq!(Kind::from_str_name(refused), None, "{refused}");
    }
}

#[test]
fn the_call_kinds_read_back_by_name() {
    for (name, kind) in [
        ("JOB_KIND_AGENT_CALL", Kind::Job(JobKind::AgentCall)),
        ("JOB_KIND_COMMAND_CALL", Kind::Job(JobKind::CommandCall)),
        ("JOB_KIND_BUILTIN_CALL", Kind::Job(JobKind::BuiltinCall)),
        ("JOB_KIND_CANCEL_PATH", Kind::Job(JobKind::CancelPath)),
        ("JOB_KIND_EVENT_WAIT", Kind::Job(JobKind::EventWait)),
        (
            "INTERACTION_KIND_HUMAN_CALL",
            Kind::Interaction(InteractionKind::HumanCall),
        ),
    ] {
        assert_eq!(Kind::from_str_name(name), Some(kind), "{name}");
    }
}

#[test]
fn the_interaction_deadline_kind_reads_back_by_name_and_keeps_every_number() {
    let kind = Kind::Job(JobKind::InteractionDeadline);
    assert_eq!(
        Kind::from_str_name("JOB_KIND_INTERACTION_DEADLINE"),
        Some(kind)
    );
    assert_eq!(kind.as_str_name(), "JOB_KIND_INTERACTION_DEADLINE");
    assert_eq!(JobKind::InteractionDeadline as i32, 46);
    assert_eq!(JobKind::EventWait as i32, 45);
}

#[test]
fn the_assumption_review_request_and_notice_kinds_read_back_by_name() {
    for (name, kind) in [
        (
            "INTERACTION_KIND_ASSUMPTION",
            Kind::Interaction(InteractionKind::Assumption),
        ),
        (
            "INTERACTION_KIND_REVIEW_REQUEST",
            Kind::Interaction(InteractionKind::ReviewRequest),
        ),
        (
            "INTERACTION_KIND_NOTICE",
            Kind::Interaction(InteractionKind::Notice),
        ),
    ] {
        assert_eq!(Kind::from_str_name(name), Some(kind), "{name}");
        assert_eq!(kind.as_str_name(), name);
    }
}

#[test]
fn package_holds_only_the_vocabulary() {
    let (messages, enums) = job_file();
    assert_eq!(messages, 0, "job.proto defines no messages");

    let names: BTreeSet<&str> = enums.iter().map(EnumDescriptorProto::name).collect();
    assert_eq!(names, BTreeSet::from(VOCABULARY));
    assert!(
        names.iter().all(|name| !name.contains("AttemptOutcome")),
        "the attempt outcome is runner.v1's AttemptOutcomeKind"
    );
}
