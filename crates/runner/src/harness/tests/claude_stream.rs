//! Tests of the stream-json reader: each recorded transcript replays to its final reply, usage
//! and rate-limit signal, and a throttle signal gives a throttled transcript.

use std::path::PathBuf;
use std::time::{Duration, UNIX_EPOCH};

use mintswarm_domain::facts::catalogue::Tokens;
use mintswarm_proto::runner::v1::AttemptOutcomeKind;

use crate::harness::adapter::{StreamReader, Transcript};
use crate::harness::claude::stream::ClaudeReader;

/// The directory of the recorded transcripts.
fn fixtures() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/harness/claude")
}

/// What one recorded transcript holds.
struct Recorded {
    file: &'static str,
    reply: Option<&'static str>,
    /// The result's `input_tokens`, `cache_creation_input_tokens`, `cache_read_input_tokens` and
    /// `output_tokens`.
    usage: (u64, u64, u64, u64),
    cost: f64,
    outcome: AttemptOutcomeKind,
}

const RECORDED: [Recorded; 10] = [
    Recorded {
        file: "complete.jsonl",
        reply: Some("<text:75>"),
        usage: (2, 4195, 14351, 38),
        cost: 0.00100171,
        outcome: AttemptOutcomeKind::Succeeded,
    },
    Recorded {
        file: "corrective.jsonl",
        reply: Some("<text:58>"),
        usage: (2, 4319, 14305, 26),
        cost: 0.0020062,
        outcome: AttemptOutcomeKind::Succeeded,
    },
    Recorded {
        file: "effort-low.jsonl",
        reply: Some("<text:13>"),
        usage: (2, 4176, 13503, 7),
        cost: 0.0181283,
        outcome: AttemptOutcomeKind::Succeeded,
    },
    Recorded {
        file: "interrupt.jsonl",
        reply: None,
        usage: (0, 0, 0, 0),
        cost: 0.0,
        outcome: AttemptOutcomeKind::Cancelled,
    },
    Recorded {
        file: "max-turns.jsonl",
        reply: None,
        usage: (2, 398, 3775, 108),
        cost: 0.00017155,
        outcome: AttemptOutcomeKind::Failed,
    },
    Recorded {
        file: "missing-result.jsonl",
        reply: Some("<text:14>"),
        usage: (2, 4197, 14305, 7),
        cost: 0.00098615,
        outcome: AttemptOutcomeKind::Succeeded,
    },
    Recorded {
        file: "needs-input.jsonl",
        reply: Some("<text:130>"),
        usage: (2, 4197, 14369, 54),
        cost: 0.00101029,
        outcome: AttemptOutcomeKind::Succeeded,
    },
    Recorded {
        file: "options.jsonl",
        reply: Some("<text:35>"),
        usage: (4, 504, 6530, 130),
        cost: 0.007954,
        outcome: AttemptOutcomeKind::Succeeded,
    },
    Recorded {
        file: "permission-allowed.jsonl",
        reply: Some("<text:4>"),
        usage: (4, 656, 7004, 143),
        cost: 0.00027314,
        outcome: AttemptOutcomeKind::Succeeded,
    },
    Recorded {
        file: "permission-denied.jsonl",
        reply: Some("<text:241>"),
        usage: (4, 658, 7001, 393),
        cost: 0.00039851,
        outcome: AttemptOutcomeKind::Succeeded,
    },
];

/// `lines` read through a fresh reader.
fn replay<'a>(lines: impl IntoIterator<Item = &'a str>) -> Transcript {
    let mut reader: Box<dyn StreamReader> = Box::new(ClaudeReader::new());
    for line in lines {
        reader.line(line);
    }
    reader.finish()
}

/// The fixtures `versions.toml` lists under `rate_limit_event`, by file name.
fn rate_limited() -> Vec<String> {
    let text = std::fs::read_to_string(fixtures().join("versions.toml")).unwrap();
    let table: toml::Table = toml::from_str(&text).unwrap();
    table["claude"]["2.1.330"]["rate_limit_event"]
        .as_array()
        .unwrap()
        .iter()
        .map(|path| {
            let path = path.as_str().unwrap();
            path.strip_prefix("fixtures/").unwrap().to_owned()
        })
        .collect()
}

#[test]
fn each_recorded_transcript_replays_to_its_reply_usage_and_signal() {
    let rate_limited = rate_limited();
    assert_eq!(rate_limited.len(), 9);
    for recorded in &RECORDED {
        let file = recorded.file;
        let text = std::fs::read_to_string(fixtures().join("fixtures").join(file)).unwrap();
        let transcript = replay(text.lines());
        assert_eq!(transcript.final_reply.as_deref(), recorded.reply, "{file}");
        assert_eq!(transcript.outcome, recorded.outcome, "{file}");
        assert_eq!(transcript.version.as_deref(), Some("2.1.330"), "{file}");
        assert!(transcript.session_id.is_some(), "{file}");
        let (input, cache_creation, cache_read, output) = recorded.usage;
        let usage = transcript.usage.unwrap();
        assert_eq!(
            usage.tokens,
            Tokens {
                input: input + cache_creation + cache_read,
                output,
                cache_read,
                cache_creation,
            },
            "{file}"
        );
        assert!((usage.cost_usd - recorded.cost).abs() < 1e-12, "{file}");
        if rate_limited.iter().any(|name| name == file) {
            let limit = transcript.rate_limit.unwrap();
            assert_eq!(limit.status, "allowed", "{file}");
            assert_eq!(limit.limit_type.as_deref(), Some("seven_day"), "{file}");
            assert_eq!(limit.resets_at, None, "{file}");
            assert!(!limit.throttled, "{file}");
        } else {
            assert_eq!(transcript.rate_limit, None, "{file}");
        }
    }
}

#[test]
fn the_table_covers_every_recorded_transcript() {
    let mut files: Vec<String> = std::fs::read_dir(fixtures().join("fixtures"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".jsonl"))
        .collect();
    files.sort();
    let mut table: Vec<&str> = RECORDED.iter().map(|recorded| recorded.file).collect();
    table.sort();
    assert_eq!(files, table);
}

#[test]
fn the_result_usage_wins_over_the_message_usage() {
    let text = std::fs::read_to_string(fixtures().join("fixtures/complete.jsonl")).unwrap();
    assert!(text.contains("\"output_tokens\": 8,"));
    let transcript = replay(text.lines());
    assert_eq!(transcript.usage.unwrap().tokens.output, 38);
}

#[test]
fn a_rejected_signal_gives_a_throttled_transcript() {
    let transcript = replay([
        r#"{"type":"system","subtype":"init","session_id":"s","claude_code_version":"2.1.330"}"#,
        r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1767225600,"rateLimitType":"five_hour"}}"#,
        r#"{"type":"result","subtype":"error_during_execution","is_error":true,"terminal_reason":"rate_limited"}"#,
    ]);
    assert_eq!(transcript.outcome, AttemptOutcomeKind::Throttled);
    let limit = transcript.rate_limit.unwrap();
    assert!(limit.throttled);
    assert_eq!(limit.limit_type.as_deref(), Some("five_hour"));
    assert_eq!(
        limit.resets_at,
        Some(UNIX_EPOCH + Duration::from_secs(1767225600))
    );
    assert_eq!(transcript.final_reply, None);
}

#[test]
fn unreadable_and_unknown_lines_are_counted_and_a_missing_result_fails() {
    let transcript = replay([
        "not json",
        r#"{"type":"system","subtype":"init","session_id":"s"}"#,
        r#"{"type":"system","subtype":"hook_started"}"#,
        r#"{"type":"user","message":{}}"#,
        r#"{"type":"assistant","message":{}}"#,
    ]);
    assert_eq!(transcript.other_events, 3);
    assert_eq!(transcript.session_id.as_deref(), Some("s"));
    assert_eq!(transcript.outcome, AttemptOutcomeKind::Failed);
    assert_eq!(transcript.usage, None);
}

#[test]
fn a_success_with_an_error_and_a_rejected_signal_is_throttled() {
    let transcript = replay([
        r#"{"type":"system","subtype":"init","session_id":"s"}"#,
        r#"{"type":"rate_limit_event","rate_limit_info":{"status":"rejected","resetsAt":1767225600}}"#,
        r#"{"type":"result","subtype":"success","is_error":true,"result":"Usage limit reached"}"#,
    ]);
    assert_eq!(transcript.outcome, AttemptOutcomeKind::Throttled);
    assert_eq!(transcript.final_reply, None);
}

#[test]
fn a_success_with_an_error_alone_failed() {
    let transcript = replay([
        r#"{"type":"system","subtype":"init","session_id":"s"}"#,
        r#"{"type":"rate_limit_event","rate_limit_info":{"status":"allowed","resetsAt":0}}"#,
        r#"{"type":"result","subtype":"success","is_error":true,"result":"API Error: 500"}"#,
    ]);
    assert_eq!(transcript.outcome, AttemptOutcomeKind::Failed);
    assert_eq!(transcript.final_reply, None);
}
