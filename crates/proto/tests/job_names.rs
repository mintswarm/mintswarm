//! The stored names of `Executor`, `JobStatus`, `BlockReason` and `WorkItemKind`: every value
//! of each, read from the embedded descriptor set through `mintswarm_proto::descriptor_pool`,
//! round-trips through `as_str_name()` and `from_str_name()`, `Display` writes the same name,
//! and `job::specified` walks exactly the values other than `*_UNSPECIFIED`, in number order.

use mintswarm_proto::job::specified;
use mintswarm_proto::job::v1::{BlockReason, Executor, JobStatus, WorkItemKind};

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
                let value = $name::try_from(*number)
                    .unwrap_or_else(|_| panic!("{name} = {number} converts"));
                assert_eq!(value.as_str_name(), name);
                assert_eq!($name::from_str_name(name), Some(value), "{name}");
                assert_eq!(value.to_string(), *name);
                if *number == 0 {
                    assert!(name.ends_with("_UNSPECIFIED"), "{name} is numbered 0");
                } else {
                    expected.push(value);
                }
            }

            let walked: Vec<$name> = specified::<$name>().collect();
            assert_eq!(walked, expected);
        }
    };
}

round_trip!(executor_round_trips, Executor);
round_trip!(job_status_round_trips, JobStatus);
round_trip!(block_reason_round_trips, BlockReason);
round_trip!(work_item_kind_round_trips, WorkItemKind);
