//! Tests of the Claude Code adapter: the corrective turn resumes the first run's session, the
//! interrupt cancels a run, and availability is read from the probe result without running the
//! CLI.

use std::time::Duration;

use mintswarm_proto::runner::v1::{AttemptOutcomeKind, ProbeResult, probe_result};
use rustix::process::{Pid, Signal};
use tokio::io::{AsyncBufReadExt, BufReader};

use super::claude_launch::World;
use crate::harness::adapter::{Availability, HarnessAdapter, Launch, Transcript, Unavailable};
use crate::harness::claude::adapter::{ClaudeAdapter, PROBE};
use crate::harness::claude::pins::Pins;
use crate::probe::Capabilities;
use crate::probe::harness::{CREDENTIAL_MODE, LOGGED_IN};

/// The longest a stand-in run may take.
const RUN_LIMIT: Duration = Duration::from_secs(30);

/// Runs `launch` to its end, reading its output through `adapter`'s reader.
async fn run(adapter: &ClaudeAdapter, launch: &Launch) -> Transcript {
    let output = tokio::time::timeout(RUN_LIMIT, launch.command().output())
        .await
        .expect("the stand-in ends")
        .unwrap();
    assert!(output.status.success());
    let mut reader = adapter.reader();
    for line in String::from_utf8(output.stdout).unwrap().lines() {
        reader.line(line);
    }
    reader.finish()
}

/// The arguments in a NUL-separated log.
fn logged(log: &[u8]) -> Vec<String> {
    let text = String::from_utf8(log.to_vec()).unwrap();
    let text = text.strip_suffix('\0').unwrap();
    text.split('\0').map(str::to_owned).collect()
}

#[tokio::test]
async fn the_corrective_turn_resumes_the_first_session() {
    let world = World::new();
    let log = world.path("args");
    world.claude(&format!(
        "printf '%s\\0' \"$@\" >> '{}'\n\
         printf '%s\\n' '{{\"type\":\"system\",\"subtype\":\"init\",\"session_id\":\"s-first\"}}'\n\
         printf '%s\\n' '{{\"type\":\"result\",\"subtype\":\"success\",\"result\":\"done\"}}'\n",
        log.display()
    ));
    let adapter = world.adapter();
    let first = world.launch();
    let transcript = run(&adapter, &first).await;
    assert_eq!(transcript.session_id.as_deref(), Some("s-first"));
    assert_eq!(transcript.outcome, AttemptOutcomeKind::Succeeded);
    let first_run = std::fs::read(&log).unwrap().len();

    let corrective = adapter.correct(&first, "s-first", "Give the result block.");
    assert_eq!(corrective.env, first.env);
    run(&adapter, &corrective).await;
    let args = logged(&std::fs::read(&log).unwrap()[first_run..]);
    let resume = &Pins::get().newest().resume;
    let at = args
        .iter()
        .position(|arg| *arg == resume[resume.len() - 1])
        .expect("the corrective run resumes");
    assert_eq!(args[at + 1], "s-first");
    assert_eq!(args.last().unwrap(), "Give the result block.");
    assert!(!args.iter().any(|arg| arg == "Plan the issue."));
    let first_args = logged(&std::fs::read(&log).unwrap()[..first_run]);
    assert_eq!(first_args.len() + resume.len() + 1, args.len());
}

#[tokio::test]
async fn the_interrupt_cancels_a_run() {
    let world = World::new();
    world.claude(
        r#"trap 'kill $sleeper 2>/dev/null; wait $sleeper; printf "%s\n" "$aborted"; exit 0' INT
aborted='{"type":"result","subtype":"error_during_execution","terminal_reason":"aborted_streaming","is_error":true}'
sleep 20 > /dev/null 2>&1 &
sleeper=$!
printf '%s\n' '{"type":"system","subtype":"init","session_id":"s-int"}'
wait $sleeper
"#,
    );
    let adapter = world.adapter();
    assert_eq!(adapter.interrupt_signal(), Signal::INT);
    let mut child = world.launch().command().spawn().unwrap();
    let pid = Pid::from_raw(child.id().unwrap() as i32).unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let mut reader = adapter.reader();
    let read = async {
        let init = lines.next_line().await.unwrap().unwrap();
        reader.line(&init);
        adapter.interrupt(pid).unwrap();
        while let Some(line) = lines.next_line().await.unwrap() {
            reader.line(&line);
        }
        child.wait().await.unwrap()
    };
    let status = tokio::time::timeout(RUN_LIMIT, read)
        .await
        .expect("the stand-in ends after the interrupt");
    assert!(status.success());
    let transcript = reader.finish();
    assert_eq!(transcript.session_id.as_deref(), Some("s-int"));
    assert_eq!(transcript.outcome, AttemptOutcomeKind::Cancelled);
}

/// A `harness.claude` result of `result`.
fn probes(result: Option<probe_result::Result>) -> Capabilities {
    Capabilities {
        results: vec![ProbeResult {
            id: PROBE.to_owned(),
            source: "builtin".to_owned(),
            observed_at: None,
            result,
        }],
        harnesses: Vec::new(),
    }
}

/// A known result of `version` with `facts`.
fn known(version: Option<&str>, facts: &[(&str, probe_result::fact::Value)]) -> Capabilities {
    probes(Some(probe_result::Result::Known(probe_result::Known {
        version: version.map(str::to_owned),
        facts: facts
            .iter()
            .map(|(name, value)| {
                (
                    (*name).to_owned(),
                    probe_result::Fact {
                        value: Some(value.clone()),
                    },
                )
            })
            .collect(),
    })))
}

#[test]
fn availability_is_read_from_the_probe_result_alone() {
    let world = World::new();
    let marker = world.path("ran");
    world.claude(&format!("touch '{}'\n", marker.display()));
    let adapter = world.adapter_with(world.path("bin").into_os_string());
    let logged_in = |flag| (LOGGED_IN, probe_result::fact::Value::Flag(flag));
    let mode = (
        CREDENTIAL_MODE,
        probe_result::fact::Value::Text("subscription".to_owned()),
    );
    let cases = [
        (
            known(Some("9.9.9"), &[logged_in(true), mode.clone()]),
            Availability::Available {
                version: Some("9.9.9".to_owned()),
                validated: false,
                logged_in: Some(true),
                credential_mode: Some("subscription".to_owned()),
            },
        ),
        (
            known(Some("2.1.330"), &[]),
            Availability::Available {
                version: Some("2.1.330".to_owned()),
                validated: true,
                logged_in: None,
                credential_mode: None,
            },
        ),
        (
            known(None, &[]),
            Availability::Available {
                version: None,
                validated: false,
                logged_in: None,
                credential_mode: None,
            },
        ),
        (
            probes(Some(probe_result::Result::Unknown(
                probe_result::Unknown {},
            ))),
            Availability::Unavailable {
                reason: Unavailable::Unknown,
            },
        ),
        (
            known(Some("2.1.330"), &[logged_in(false), mode]),
            Availability::Unavailable {
                reason: Unavailable::LoggedOut,
            },
        ),
        (
            Capabilities::default(),
            Availability::Unavailable {
                reason: Unavailable::NoResult,
            },
        ),
    ];
    for (capabilities, expected) in cases {
        assert_eq!(adapter.availability(&capabilities), expected);
        assert!(!marker.exists(), "the adapter ran the CLI");
    }
}
