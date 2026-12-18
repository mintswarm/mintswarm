//! The recorder behind the example `record_usage`, run against stand-in CLIs: what it writes and
//! prints holds nothing of the account, and it writes nothing for a CLI whose report it did not
//! get.
//!
//! The stand-ins are alone on the setup's `PATH`, with a temporary `HOME`, so no test reaches a
//! real CLI or login.

#![cfg(test)]

#[path = "harness/usage/recording.rs"]
mod recording;

use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::time::Duration;

use mintswarm_domain::facts::catalogue::Harness;
use mintswarm_runner::harness::usage::{Exit, Outcome, Raw, Report, Setup, read, report};
use recording::{Masks, check, record, sift, stop_on_signals};
use serde_json::{Value, json};
use tempfile::TempDir;

/// The planted values, which neither a file nor the terminal may show.
const EMAIL: &str = "someone@example.com";
const ORGANISATION: &str = "Planted Organisation 7";
const DIRECTORY: &str = "/planted/projects/secret-7";
const ID: &str = "0199aaaa-bbbb-7ccc-8ddd-eeeeffff0001";
const UNKNOWN_MODEL: &str = "Planted Model 7";
const HOST: &str = "planted-host-7.example";
const USER: &str = "planteduser";

/// Parts of the planted values that show a leak, in lower case.
const TRACES: [&str; 6] = [
    "someone",
    "example",
    "planted",
    "organisation",
    "secret",
    "0199",
];

/// The deadlines, in seconds, to try against a stand-in that hangs, until the machine is fast
/// enough to have it answer for its login first.
const DEADLINES: [u64; 4] = [2, 8, 32, 128];

/// How long a test waits for what must come.
const BOUND: Duration = Duration::from_secs(240);

const SIGNED_IN: &str = r#"{"loggedIn":true,"authMethod":"claude.ai","apiProvider":"firstParty","email":"someone@example.com","orgName":"Planted Organisation 7"}"#;

/// What the stand-in `codex` does as an app server without a login, where `$dir` is its
/// directory, `$CODEX_HOME` the temporary home and `answer` prints an error for an answer.
const LEAVES_SERVERS: &str = "answer";

struct World {
    tmp: TempDir,
}

/// What a recording did.
struct Recorded {
    complete: bool,
    terminal: String,
    claude: Option<String>,
    codex: Option<String>,
}

impl World {
    /// A world whose `claude` and `codex` are signed in and give a report with planted values in
    /// every place.
    fn new() -> World {
        let tmp = TempDir::new().unwrap();
        for name in ["bin", "home", "out"] {
            std::fs::create_dir(tmp.path().join(name)).unwrap();
        }
        let world = World { tmp };
        world.claude(SIGNED_IN, &claude_report());
        world.codex("Logged in using ChatGPT", &codex_report(), LEAVES_SERVERS);
        world
    }

    fn path(&self, name: &str) -> PathBuf {
        self.tmp.path().join(name)
    }

    fn script(&self, name: &str, body: &str) {
        let file = self.path("bin").join(name);
        let text = format!("#!/bin/sh\nPATH=/usr/bin:/bin\ndir=${{0%/*}}\n{body}\n");
        std::fs::write(&file, text).unwrap();
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn claude(&self, status: &str, report: &str) {
        std::fs::write(self.path("bin/claude.status"), status).unwrap();
        std::fs::write(self.path("bin/claude.report"), report).unwrap();
        self.script(
            "claude",
            r#"case $1 in
                --version) echo "someone@example.com 2.1.349 (Planted)" ;;
                auth) cat "$dir/claude.status" ;;
                *) cat "$dir/claude.report" ;;
            esac"#,
        );
    }

    /// The stand-in `codex`: with the home's login, it tells `status` and answers with `report`.
    /// In a `CODEX_HOME`, which has none, it lists the config's servers and, once asked as an
    /// app server, does `without_login`.
    fn codex(&self, status: &str, report: &str, without_login: &str) {
        std::fs::write(self.path("bin/codex.status"), status).unwrap();
        std::fs::write(self.path("bin/codex.report"), report).unwrap();
        self.script(
            "codex",
            &format!(
                r#"
                server() {{ sed -n 's/^command = "\(.*\)"$/\1/p' "$CODEX_HOME/config.toml"; }}
                answer() {{ echo '{{"id":1,"error":{{"code":-32600,"message":"{EMAIL}"}}}}'; }}
                case $* in
                    --version) echo "codex-cli 0.172.0" ; exit 0 ;;
                    "login status") cat "$dir/codex.status" >&2; exit 0 ;;
                    "mcp list")
                        echo "Name  Command"
                        sed -n 's/^\[mcp_servers\.\(.*\)\]$/\1/p' "$CODEX_HOME/config.toml"
                        exit 0 ;;
                    app-server) ;;
                    *) exit 9 ;;
                esac
                read -r line
                echo '{{"id":0,"result":{{"userAgent":"{EMAIL}","codexHome":"{DIRECTORY}"}}}}'
                read -r line; read -r line
                if [ -z "$CODEX_HOME" ]; then cat "$dir/codex.report"; else {without_login}; fi
                while read -r line; do :; done"#
            ),
        );
    }

    fn setup(&self) -> Setup {
        let environment = [
            ("PATH", self.path("bin").into_os_string()),
            ("HOME", self.path("home").into_os_string()),
            ("USER", USER.into()),
        ];
        let environment: BTreeMap<_, _> = environment
            .into_iter()
            .map(|(name, value)| (name.into(), value))
            .collect();
        Setup::new(environment)
    }

    async fn record(&self) -> Recorded {
        self.record_with(&self.setup()).await
    }

    async fn record_with(&self, setup: &Setup) -> Recorded {
        let mut terminal = Vec::new();
        let complete = record(setup, HOST, &self.path("out"), &mut terminal)
            .await
            .unwrap();
        let read = |name: &str| std::fs::read_to_string(self.path("out").join(name)).ok();
        let recorded = Recorded {
            complete,
            terminal: String::from_utf8(terminal).unwrap(),
            claude: read("claude.jsonl"),
            codex: read("codex.jsonl"),
        };
        // Nothing but the two files is left in the directory, whatever happened.
        let files = std::fs::read_dir(self.path("out")).unwrap().count();
        let expected = [&recorded.claude, &recorded.codex];
        assert_eq!(files, expected.into_iter().flatten().count());
        recorded.assert_clean(&self.path("home").to_string_lossy());
        recorded
    }
}

impl Recorded {
    /// No planted value is in the files or on the terminal.
    fn assert_clean(&self, home: &str) {
        for text in [
            Some(&self.terminal),
            self.claude.as_ref(),
            self.codex.as_ref(),
        ] {
            let text = text.map(|text| text.to_lowercase()).unwrap_or_default();
            assert!(!text.contains(&home.to_lowercase()), "{text}");
            for trace in TRACES {
                assert!(!text.contains(trace), "{trace}: {text}");
            }
        }
    }

    fn assert_printed(&self, line: &str) {
        assert!(
            self.terminal.contains(line),
            "no {line:?} in {}",
            self.terminal
        );
    }

    /// Nothing is written for Claude Code, and Codex is recorded all the same.
    fn assert_only_codex(&self, line: &str) {
        self.assert_printed(line);
        assert!(!self.complete);
        assert_eq!(self.claude, None, "{}", self.terminal);
        assert!(self.codex.is_some(), "{}", self.terminal);
    }
}

/// Lines of JSON.
fn lines(values: &[Value]) -> String {
    values.iter().map(|value| format!("{value}\n")).collect()
}

/// Claude Code's stream with a planted value in every place.
fn claude_report() -> String {
    let row = |kind: &str, percent: Value, scope: Value| {
        json!({
            "kind": kind, "percent": percent, "scope": scope, "severity": EMAIL,
            "resets_at": "2026-12-17T05:06:07.123456+02:00", "owner": ORGANISATION,
            EMAIL: ID,
        })
    };
    let model = |name: &str| json!({"model": {"display_name": name, "id": ID}, "surface": null});
    let report = json!({
        "session": {"id": ID},
        "rate_limits": {
            "limits": [
                row("session", json!(12.5), Value::Null),
                row("weekly_all", json!(0), Value::Null),
                row("weekly_scoped", json!(3), model("Opus")),
                row("weekly_scoped", json!(4), model(UNKNOWN_MODEL)),
                row(ORGANISATION, json!(5), json!({EMAIL: DIRECTORY})),
                row(EMAIL, json!(EMAIL), json!(DIRECTORY)),
                EMAIL,
            ],
            "extra_usage": {"currency": ORGANISATION, EMAIL: EMAIL},
            "holder": ORGANISATION,
        },
        EMAIL: {"path": DIRECTORY},
    });
    let init = json!({
        "type": "system", "subtype": "init", "cwd": DIRECTORY, "session_id": ID,
        "model": UNKNOWN_MODEL, "mcp_servers": [{"name": ORGANISATION}], EMAIL: EMAIL,
    });
    let message = json!({
        "type": "assistant", "uuid": ID, "id": ID,
        "message": {
            "model": "<synthetic>", "role": "assistant", "id": ID,
            "content": [{"type": "text", "text": EMAIL}],
            "usage": {"output_tokens": 0, "input_tokens": 99, EMAIL: 1},
            "usage_report": report,
        },
    });
    let result = json!({
        "type": "result", "subtype": ORGANISATION, "is_error": false, "result": EMAIL,
    });
    format!(
        "{EMAIL}\n{}",
        lines(&[init, message, json!({"type": EMAIL, "subtype": ID}), result])
    )
}

/// The app server's answer with a planted value in every place.
fn codex_report() -> String {
    lines(&[
        json!({"method": "account/updated", "params": {"email": EMAIL}, "id": 1}),
        json!({"id": 1, "jsonrpc": EMAIL, "result": {
            "account": {"email": EMAIL, "holder": ORGANISATION},
            "rateLimits": {
                "limitName": UNKNOWN_MODEL, "planType": ORGANISATION, EMAIL: DIRECTORY,
                "primary": {
                    "usedPercent": 42, "windowDurationMins": 300, "resetsAt": 1_797_500_001,
                    "owner": EMAIL,
                },
                "secondary": {
                    "usedPercent": 7.5, "windowDurationMins": 10080,
                    "resetsAt": 1_797_500_002_000_u64, "id": ID,
                },
            },
        }}),
    ])
}

#[tokio::test]
async fn a_recording_keeps_names_percentages_lengths_and_fixed_times_only() {
    let world = World::new();
    let recorded = world.record().await;
    assert!(recorded.complete, "{}", recorded.terminal);
    let time = |day| format!("2030-01-{day:02}T00:00:00.000000+00:00");
    let claude = lines(&[
        json!({"type": "system", "subtype": "init"}),
        json!({"type": "assistant", "message": {
            "model": "<synthetic>", "role": "assistant", "usage": {"output_tokens": 0},
            "usage_report": {"rate_limits": {"limits": [
                {"kind": "session", "percent": 12.5, "scope": null, "resets_at": time(1)},
                {"kind": "weekly_all", "percent": 0, "scope": null, "resets_at": time(2)},
                {"kind": "weekly_scoped", "percent": 3, "resets_at": time(3),
                 "scope": {"model": {"display_name": "Opus"}, "surface": null}},
                {"kind": "weekly_scoped", "percent": 4, "resets_at": time(4),
                 "scope": {"model": {"display_name": "<name:4>"}, "surface": null}},
                {"kind": "<name:7>", "percent": 5, "scope": {}, "resets_at": time(5)},
                {"kind": "<name:1>", "resets_at": time(6)},
                null,
            ]}},
        }}),
        json!({"type": "result", "is_error": false}),
    ]);
    let codex = lines(&[
        json!({"id": 0, "result": {}}),
        json!({"id": 1, "result": {"rateLimits": {
            "primary": {"usedPercent": 42, "windowDurationMins": 300, "resetsAt": 1_893_456_000},
            "secondary": {"usedPercent": 7.5, "windowDurationMins": 10080,
                          "resetsAt": 1_893_542_400_000_u64},
        }}}),
    ]);
    let values = |text: &str| -> Vec<Value> {
        text.lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    };
    let (written, other) = (recorded.claude.as_deref(), recorded.codex.as_deref());
    assert_eq!(values(written.unwrap()), values(&claude));
    assert_eq!(values(other.unwrap()), values(&codex));
    for line in [
        "== claude.jsonl\n",
        written.unwrap(),
        "== codex.jsonl\n",
        other.unwrap(),
        "claude: recorded; 5 limits read, 2 rows not readable",
        "claude: login by a subscription; the provider and the wording are the expected ones",
        "claude: the login check took ",
        "claude: MCP servers reported: 1",
        "message.usage_report.rate_limits.extra_usage object",
        "message.usage_report.rate_limits.extra_usage.currency text",
        "not in the file: <key:1> text",
        "codex: recorded; 2 limits read, 0 rows not readable",
        "codex: MCP servers: ",
    ] {
        recorded.assert_printed(line);
    }
}

/// The parser reads a recording as it read the CLI.
#[tokio::test]
async fn a_recording_reads_as_the_report_it_was_made_from() {
    let world = World::new();
    let figures = async |harness| {
        let Outcome::Read { limits, .. } = report(harness, &world.setup()).await.outcome else {
            panic!("{harness:?} gives a report");
        };
        let used: Vec<f64> = limits.iter().map(|limit| limit.used_percent).collect();
        let timed = limits.iter().all(|limit| limit.resets_at.is_some());
        (used, timed)
    };
    let before = (
        figures(Harness::Claude).await,
        figures(Harness::Codex).await,
    );
    let recorded = world.record().await;
    world.claude(SIGNED_IN, &recorded.claude.unwrap());
    let answer = recorded.codex.unwrap();
    let answer = answer.lines().last().unwrap();
    world.codex("Logged in using ChatGPT", &format!("{answer}\n"), "answer");
    let after = (
        figures(Harness::Claude).await,
        figures(Harness::Codex).await,
    );
    // The time in milliseconds is one the parser does not read, before and after.
    assert_eq!(after, before);
}

#[tokio::test]
async fn a_cli_without_a_readable_report_gets_no_file() {
    let world = World::new();
    // Codex gives no answer without a login, so the check of the MCP servers ends at once.
    world.codex("Logged in using ChatGPT", &codex_report(), "exit 1");
    assert!(world.record().await.complete, "a first recording");

    let key = r#"{"loggedIn":true,"authMethod":"api_key","apiProvider":"firstParty"}"#;
    world.claude(key, &claude_report());
    let recorded = world.record().await;
    recorded.assert_only_codex("claude: NOT RECORDED; login by a key or with another provider");

    let turn = json!({"type": "assistant", "message": {"model": "claude-opus-4-5"}});
    world.claude(SIGNED_IN, &format!("{}{turn}\n", claude_report()));
    let recorded = world.record().await;
    recorded.assert_only_codex(
        "claude: NOT RECORDED, there is no report to record; the poll made a MODEL TURN",
    );

    let moved = json!({"type": "assistant", "message": {"report_of_usage": {
        "windows": [{"used": 5, EMAIL: {"plan_name": ORGANISATION}}],
    }}});
    world.claude(SIGNED_IN, &lines(&[moved]));
    let recorded = world.record().await;
    recorded
        .assert_only_codex("claude: NOT RECORDED, there is no report to record; no report found");
    recorded.assert_printed("message.report_of_usage.windows[].used whole number, 1 digits");
    recorded.assert_printed("message.report_of_usage.windows[].<key:1>.plan_name text");

    std::fs::remove_file(world.path("bin/claude")).unwrap();
    let recorded = world.record().await;
    recorded.assert_only_codex(
        "claude: NOT RECORDED; login unknown: the check found no such CLI on the PATH",
    );
}

#[tokio::test]
async fn a_hanging_cli_gets_no_file() {
    let world = World::new();
    world.script(
        "claude",
        r#"case $1 in
            auth) cat "$dir/claude.status" ;;
            -p) exec sleep 300 ;;
        esac"#,
    );
    let timed_out = "claude: NOT RECORDED, there is no report to record; the poll timed out";
    for deadline in DEADLINES.map(Duration::from_secs) {
        let setup = Setup {
            deadline,
            ..world.setup()
        };
        let recorded = world.record_with(&setup).await;
        assert_eq!(recorded.claude, None);
        if recorded.terminal.contains(timed_out) {
            return;
        }
    }
    panic!("the stand-in never answered for its login");
}

#[tokio::test]
async fn a_variable_with_a_key_is_named_and_its_value_is_not() {
    let world = World::new();
    let mut setup = world.setup();
    setup
        .environment
        .insert("ANTHROPIC_API_KEY".into(), EMAIL.into());
    let recorded = world.record_with(&setup).await;
    recorded.assert_only_codex(
        "claude: NOT RECORDED; login not checked, because ANTHROPIC_API_KEY is set",
    );
}

/// A login status in other words is shown by its shape: the known words, and numbers for others.
#[tokio::test]
async fn another_login_wording_is_shown_without_its_content() {
    let world = World::new();
    world.codex(
        &format!("Signed in with ChatGPT as {EMAIL}\n{USER} {USER}\n"),
        &codex_report(),
        "answer",
    );
    world.claude(
        &format!(r#"{{"loggedIn": true, "authMethod": "{ORGANISATION}"}}"#),
        "",
    );
    let recorded = world.record().await;
    assert!(!recorded.complete);
    assert_eq!((&recorded.claude, &recorded.codex), (&None, &None));
    for line in [
        "codex: NOT RECORDED; login unknown: the wording is not the expected one",
        "codex: WARNING: not the expected login; the status command ended with exit status 0",
        "codex: stdout has 0 such lines",
        "codex: stderr has 2 such lines",
        "codex: stderr line: Signed in with ChatGPT as <word:4>\n",
        "codex: stderr line: <word:5> <word:5>\n",
        "claude: loggedIn true",
        "claude: authMethod text: <word:1> <word:2> <word:3>",
    ] {
        recorded.assert_printed(line);
    }
}

/// Records with a `codex` that does `without_login` in the check of the MCP servers, and gives
/// the check's result.
async fn mcp_check(without_login: &str) -> String {
    let world = World::new();
    world.codex("Logged in using ChatGPT", &codex_report(), without_login);
    let recorded = world.record().await;
    assert!(recorded.complete, "{}", recorded.terminal);
    let (_, result) = recorded
        .terminal
        .trim_end()
        .rsplit_once("codex: MCP servers: ")
        .expect("the result is the last line");
    result.to_owned()
}

#[tokio::test]
async fn an_mcp_server_started_at_once_is_seen() {
    assert_eq!(mcp_check(r#""$(server)"; answer"#).await, "started");
}

#[tokio::test]
async fn an_mcp_server_started_after_the_answer_is_seen() {
    let later = r#"started=$(server); answer; sleep 1; "$started""#;
    assert_eq!(mcp_check(later).await, "started");
}

#[tokio::test]
async fn an_mcp_server_that_is_not_started_is_told_for_this_case_only() {
    let result = mcp_check("answer").await;
    assert_eq!(result, "not started without a login");
}

#[tokio::test]
async fn a_check_of_the_mcp_servers_that_proves_nothing_says_so() {
    assert_eq!(mcp_check("exit 1").await, "not shown", "no answer");
    // A Codex without the list command may not have read the config.
    let world = World::new();
    let script = std::fs::read_to_string(world.path("bin/codex")).unwrap();
    let script = script.replace("\"mcp list\")", "\"no such command\")");
    std::fs::write(world.path("bin/codex"), script).unwrap();
    world
        .record()
        .await
        .assert_printed("MCP servers: not shown");
}

#[test]
fn the_check_refuses_whatever_is_outside_the_closed_set() {
    let private = [USER.to_owned(), "/home/x".to_owned()];
    let good = r#"{"type":"system","subtype":"init"}"#;
    assert_eq!(check(&format!("{good}\n"), &private), Ok(()));
    for line in [
        r#"{"kind":"<name:12>","percent":1.5,"resets_at":"2030-01-28T00:00:00Z"}"#,
        r#"{"result":{"rateLimits":{"primary":{"resetsAt":1893456000}},"scope":null},"id":1}"#,
    ] {
        assert_eq!(check(line, &private), Ok(()), "{line}");
    }
    for line in [
        "",
        "text",
        "[]",
        r#""system""#,
        r#"{"type":"other"}"#,
        r#"{"other":null}"#,
        r#"{"cwd":"system"}"#,
        r#"{"kind":"Acme"}"#,
        r#"{"kind":"<name:acme>"}"#,
        r#"{"kind":"<name:12345>"}"#,
        r#"{"display_name":"session"}"#,
        r#"{"percent":1001}"#,
        r#"{"percent":-1}"#,
        r#"{"percent":"1"}"#,
        r#"{"id":2}"#,
        r#"{"id":"a"}"#,
        r#"{"output_tokens":1}"#,
        r#"{"windowDurationMins":300.5}"#,
        r#"{"resetsAt":1797500001}"#,
        r#"{"resets_at":"2026-12-17T05:06:07Z"}"#,
        r#"{"resets_at":"2030-01-29T00:00:00Z"}"#,
        r#"{"resets_at":"2030-01-01T00:00:00.001Z"}"#,
        r#"{"resets_at":"2030-01-01T00:00:00+02:00"}"#,
        r#"{"limits":["session"]}"#,
        r#"{"limits":[{"kind":"Acme"}]}"#,
        r#"{"scope":{"acme":{}}}"#,
        r#"{"type":"Acme","type":"system"}"#,
        r#"{"kind":"someone@example.com"}"#,
        r#"{"kind":"planteduser"}"#,
    ] {
        assert!(check(line, &private).is_err(), "{line}");
        assert!(check(&format!("{good}\n{line}\n"), &private).is_err() || line.is_empty());
    }
    // The user's name counts as a word of its own, in any case, though the closed set holds it.
    assert!(check(good, &["SYSTEM".to_owned()]).is_err());
    assert_eq!(check(good, &["sys".to_owned()]), Ok(()));
}

/// What the recorder makes of `stdout` after a run that ended well: the file's text, and the
/// summary.
fn sifted(harness: Harness, stdout: &str) -> (Option<String>, String) {
    sifted_as(harness, stdout, "", read(harness, stdout.as_bytes()))
}

fn sifted_as(
    harness: Harness,
    stdout: &str,
    stderr: &str,
    outcome: Outcome,
) -> (Option<String>, String) {
    let raw = Raw {
        stdout: stdout.into(),
        stderr: stderr.into(),
    };
    let mut masks = Masks {
        private: vec![USER.to_owned()],
        seen: Vec::new(),
    };
    let (text, lines) = sift(harness, &Report { outcome, raw }, &mut masks);
    if let Some(text) = &text {
        assert_eq!(check(text, &masks.private), Ok(()), "{text}");
    }
    (text, lines.join("\n"))
}

/// Claude Code's stream with the report's `limits`.
fn claude_limits(limits: &Value) -> String {
    lines(&[json!({"type": "result", "usage_report": {"rate_limits": {"limits": limits}}})])
}

fn assert_tells(summary: &str, told: &[&str]) {
    for line in told {
        assert!(summary.contains(line), "no {line:?} in {summary}");
    }
}

#[test]
fn keys_of_a_map_are_masked_and_its_shape_is_told() {
    let projects: Value = (b'a'..=b'z')
        .map(|letter| {
            (
                format!("project{}", char::from(letter)),
                json!({"share": 1}),
            )
        })
        .collect::<serde_json::Map<_, _>>()
        .into();
    let stream = lines(&[json!({"type": "system", "usage_report": {
        "rate_limits": null,
        "behaviors": {
            "mcp_servers": {"acmepayroll": {"share": 3}, "session": {"share": 3}},
            "skills": {"secretproject": 0.25, "acmepayroll": 1234},
            "projects": projects,
        },
    }})]);
    let (text, summary) = sifted(Harness::Claude, &stream);
    assert_eq!(text, None);
    for private in ["acme", "secret", "projecta", "projectz"] {
        assert!(!summary.contains(private), "{private}: {summary}");
    }
    assert_tells(
        &summary,
        &[
            "usage_report.rate_limits null",
            "usage_report.behaviors.mcp_servers object of 2",
            "usage_report.behaviors.mcp_servers.<key:1>.share whole number, 1 digits",
            "usage_report.behaviors.projects object of 26",
            "usage_report.behaviors.projects.<key> 18 more",
            "usage_report.behaviors.skills.<key:1> whole number, 4 digits",
            "fractional number, 0 digits",
        ],
    );
}

#[test]
fn a_report_under_any_parent_is_in_the_file() {
    let report = json!({"rate_limits": {"limits": [{"kind": "session", "percent": 12}]}});
    for parent in [
        json!({"data": {"usage_report": report}}),
        json!({"acmepayroll": {"usage_report": report}}),
        json!({"acmepayroll": [[1, {"limits": [{"usage_report": report}]}]]}),
    ] {
        let (text, summary) = sifted(Harness::Claude, &lines(&[parent]));
        let text = text.expect(&summary);
        assert!(text.contains(r#""percent":12"#), "{text}");
        assert!(!text.contains("acme"), "{text}");
        assert!(summary.starts_with("recorded; 1 limits read"), "{summary}");
    }
}

#[test]
fn a_file_that_would_not_read_as_the_report_is_not_recorded() {
    let stream = claude_limits(&json!([
        {"kind": "session", "percent": 12},
        {"kind": "weekly_all", "percent": 2500},
    ]));
    let (text, summary) = sifted(Harness::Claude, &stream);
    assert_eq!(text, None);
    assert_tells(
        &summary,
        &[
            "NOT RECORDED, the file would not read as the report does; 2 limits read",
            "limits[].percent whole number, 4 digits",
        ],
    );
}

#[test]
fn the_limits_by_their_ids_are_in_the_file_with_masked_keys() {
    let window = |used: u64| json!({"usedPercent": used, "windowDurationMins": 300, "resetsAt": 1_797_500_001});
    let stream = lines(&[
        json!({"id": 0, "result": {}}),
        json!({"id": 1, "result": {
            "rateLimits": {"primary": window(1), "limitId": "codex"},
            "rateLimitsByLimitId": {
                "codex": {"primary": window(1), "secondary": null, "limitId": "codex"},
                "acmepayroll": {"primary": window(7), "credits": {"balance": "12"}},
            },
        }}),
    ]);
    let (text, summary) = sifted(Harness::Codex, &stream);
    let text = text.expect(&summary);
    assert!(!format!("{text}{summary}").contains("acme"));
    let answer: Value = serde_json::from_str(text.lines().last().unwrap()).unwrap();
    let kept = answer["result"]["rateLimitsByLimitId"].as_object().unwrap();
    let used: Vec<_> = kept
        .iter()
        .map(|(key, limits)| (key.as_str(), limits["primary"]["usedPercent"].as_u64()))
        .collect();
    assert_eq!(used, [("<key:1>", Some(7)), ("<key:2>", Some(1))]);
    assert_tells(
        &summary,
        &["result.rateLimitsByLimitId.<key:1>.credits.balance text"],
    );
}

#[test]
fn unknown_names_units_and_times_are_told_by_their_shape() {
    let limits = json!([
        {"kind": "five_hour", "percent": 12, "resets_at": "Dec 17 at 5pm (Europe/Berlin)"},
        {"kind": "monthly_acme", "percent": 3, "resets_in_seconds": 12345, "used": 0.42},
        {"kind": "weekly_opus", "percent": 4, "order_id": 1234, "owner": "Suite 7",
         "reset_at": "1797500001"},
    ]);
    let (text, summary) = sifted(Harness::Claude, &claude_limits(&limits));
    let text = text.expect(&summary);
    for kept in ["five_hour", "weekly_opus", "<name:"] {
        assert!(text.contains(kept), "{text}");
    }
    assert_tells(
        &summary,
        &[
            "WARNING: 3 limits have no readable reset time",
            "is an unknown name: monthly_<word:",
            "limits[].resets_at text like a time: aaa 99 aa 9aa (<word>/<word>)",
            "limits[].resets_in_seconds whole number, 5 digits before the point",
            "limits[].used fractional number, 0 digits before the point",
            "limits[].reset_at text like a time: 9999999999",
            "limits[].<key:3> number\n",
            "limits[].<key:4> text",
        ],
    );
    assert!(!summary.contains("acme"), "{summary}");
}

#[test]
fn only_a_time_is_told_by_its_pattern() {
    let limits = |text: &str| json!([{"kind": "session", "percent": 1, "end_time": text}]);
    for (text, pattern) in [
        ("17:30", "99:99"),
        ("2026/12/17 5 PM", "9999/99/99 9 aa"),
        ("in 3h 12m", "aa 9a 99a"),
        (
            "2026-12-17T05:06:07.123456789Z",
            "9999-99-99a99:99:99.999999999a",
        ),
    ] {
        let (_, summary) = sifted(Harness::Claude, &claude_limits(&limits(text)));
        let told = format!("end_time text like a time: {pattern}");
        assert!(summary.ends_with(&told), "{text}: {summary}");
    }
    for text in [
        "0199aaaa-bbbb-7ccc-8ddd-eeeeffff0001",
        "4915112345678",
        "mon7@example.com",
        "Acme 7",
        "at 12345 Acme Street",
        "a b c e Monday 7",
    ] {
        let (_, summary) = sifted(Harness::Claude, &claude_limits(&limits(text)));
        assert!(summary.ends_with("end_time text"), "{text}: {summary}");
    }
}

#[test]
fn a_fixed_time_keeps_the_spelling_of_the_real_one() {
    for (real, fixed) in [
        ("2026-12-17T05:06:07Z", Some("2030-01-01T00:00:00Z")),
        ("2026-12-17t05:06:07.120z", Some("2030-01-01t00:00:00.000z")),
        ("2026-12-17 05:06:07", Some("2030-01-01 00:00:00")),
        (
            "2026-12-17T05:06:07-08:00",
            Some("2030-01-01T00:00:00+00:00"),
        ),
        ("2026-12-17", Some("2030-01-01")),
        ("2026-12-17T05:06:07 Acme", None),
        ("12026-12-17", None),
        ("Dec 17", None),
    ] {
        let limits = json!([{"kind": "session", "percent": 1, "resets_at": real}]);
        let (text, summary) = sifted(Harness::Claude, &claude_limits(&limits));
        let line: Value = serde_json::from_str(&text.expect(&summary)).unwrap();
        let time = &line["usage_report"]["rate_limits"]["limits"][0]["resets_at"];
        assert_eq!(time.as_str(), fixed, "{real}");
    }
}

#[test]
fn an_empty_report_is_not_recorded_and_unreadable_rows_are_a_warning() {
    let (text, summary) = sifted(Harness::Claude, &claude_limits(&json!([])));
    assert_eq!(text, None);
    assert!(
        summary.starts_with("NOT RECORDED, the report is empty"),
        "{summary}"
    );
    let windows = json!({"primary": null, "secondary": null});
    let answer = json!({"id": 1, "result": {"rateLimits": windows}});
    let (text, _) = sifted(
        Harness::Codex,
        &lines(&[json!({"id": 0, "result": {}}), answer]),
    );
    assert_eq!(text, None);

    let rows = json!([{"kind": "session", "percent": 1}, {"kind": "daily"}, 7]);
    let (text, summary) = sifted(Harness::Claude, &claude_limits(&rows));
    assert!(text.is_some(), "{summary}");
    assert_tells(&summary, &["WARNING: 2 rows are not readable"]);
}

#[test]
fn a_refused_request_is_told_by_its_code() {
    let stream = lines(&[
        json!({"id": 0, "result": {}}),
        json!({"method": "mcpServer/startupStatus/updated", "params": {"name": "acmepayroll"}}),
        json!({"id": 1, "error": {"code": -32601, "message": "unknown method for someone@example.com"}}),
    ]);
    let (text, summary) = sifted(Harness::Codex, &stream);
    assert_eq!(text, None);
    assert_tells(
        &summary,
        &[
            "the question was refused",
            "error.code number -32601",
            "error.message text: unknown method for <word:",
            "method text: mcpServer/startupStatus/updated",
            "params.name text",
        ],
    );
    assert!(
        !summary.contains("acme") && !summary.contains("someone"),
        "{summary}"
    );
}

#[tokio::test]
async fn a_refused_flag_is_told_by_the_words_of_the_refusal() {
    let world = World::new();
    world.codex("Logged in using ChatGPT", &codex_report(), "exit 1");
    world.script(
        "claude",
        r#"case $1 in
            --version) echo "v2 10.0.0.1 2.1.349-planted 2.1.349" ;;
            auth) cat "$dir/claude.status" ;;
            -p) echo "Error: do not trust /planted/key"
                echo "error: unknown option '--safe-mode' for planteduser" >&2
                exit 1 ;;
        esac"#,
    );
    let recorded = world.record().await;
    recorded.assert_only_codex("the poll ended with exit status 1");
    for line in [
        "claude: version 2.1.349\n",
        "claude: WARNING: 1 lines are no JSON object",
        "claude: stdout line: Error: <word:",
        "claude: stderr line: error: unknown option '--safe-mode' for <word:",
        "codex: version 0.172.0\n",
    ] {
        recorded.assert_printed(line);
    }
}

#[tokio::test]
async fn a_login_that_is_not_the_expected_one_shows_its_answer() {
    let world = World::new();
    world.codex("Logged in using an API key - sk-planted-1234", "", "exit 1");
    world.claude(
        r#"{"loggedIn": true, "authMethod": "claude_ai", "apiProvider": "bedrock",
            "orgName": "The Key Project", "email": "someone@example.com"}"#,
        "",
    );
    let recorded = world.record().await;
    for line in [
        "claude: NOT RECORDED; login by a key or with another provider",
        "claude: authMethod text: claude_ai\n",
        "claude: apiProvider text: bedrock\n",
        "claude: email text\n",
        "codex: NOT RECORDED; login by a key or with another provider",
        "codex: stderr line: Logged in using an API key - <word:",
    ] {
        recorded.assert_printed(line);
    }
    assert!(!recorded.terminal.contains("Key Project"));

    world.claude(r#"{"loggedIn": false, "authMethod": "none"}"#, "");
    let recorded = world.record().await;
    recorded.assert_printed("claude: NOT RECORDED; login missing: logged out");
    recorded.assert_printed("claude: loggedIn false\n");
}

/// Runs the test `records_for_another_test` in a process of its own over `world`, with nothing
/// of this process's environment, and gives what it wrote to both its streams.
fn in_a_process(world: &World, more: &[(&str, &str)]) -> std::process::Command {
    let mut command = std::process::Command::new(std::env::current_exe().unwrap());
    command
        .args([
            "--ignored",
            "--exact",
            "records_for_another_test",
            "--nocapture",
        ])
        .env_clear()
        .env("PATH", world.path("bin"))
        .env("HOME", world.path("home"))
        .env("USER", USER)
        .env("RECORD_INTO", world.path("out"))
        .envs(more.iter().copied())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped());
    command
}

/// The recorder as the example runs it, for [`in_a_process`] only, which runs it with
/// `--ignored`. It records only when the stand-ins' directory beside `RECORD_INTO` is the whole
/// `PATH`, so it cannot reach a real CLI.
#[tokio::test]
#[ignore = "run by in_a_process, over the stand-ins"]
async fn records_for_another_test() {
    let Some(out) = std::env::var_os("RECORD_INTO").map(PathBuf::from) else {
        return;
    };
    let stand_ins = out.parent().map(|world| world.join("bin").into_os_string());
    assert_eq!(
        std::env::var_os("PATH"),
        stand_ins,
        "PATH is not the stand-ins'"
    );
    let mut setup = Setup::new(std::env::vars_os().collect());
    setup.stop = Some(stop_on_signals().unwrap());
    if let Some(seconds) = std::env::var_os("RECORD_DEADLINE") {
        setup.deadline = Duration::from_secs(seconds.to_str().unwrap().parse().unwrap());
    }
    let recorded = record(&setup, HOST, &out, &mut std::io::stdout()).await;
    println!("recorded: {:?}", recorded.map_err(|error| error.kind()));
}

#[test]
fn a_signal_ends_the_cli_and_the_recorder() {
    let world = World::new();
    world.script(
        "claude",
        r#"case $1 in
            auth) cat "$dir/claude.status" ;;
            -p) echo $$ > "$HOME/new" && mv "$HOME/new" "$HOME/pid"; exec sleep 300 ;;
        esac"#,
    );
    let child = in_a_process(&world, &[]).spawn().unwrap();
    let pid = world.path("home/pid");
    let end = std::time::Instant::now() + BOUND;
    while !pid.exists() {
        assert!(std::time::Instant::now() < end, "the CLI never ran");
        std::thread::sleep(Duration::from_millis(50));
    }
    let recorder = rustix::process::Pid::from_raw(child.id().try_into().unwrap()).unwrap();
    rustix::process::kill_process(recorder, rustix::process::Signal::INT).unwrap();
    let output = child.wait_with_output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("claude: NOT RECORDED"), "{text}");
    assert!(text.contains("the poll was stopped"), "{text}");
    assert!(text.contains("recorded: Ok(false)"), "{text}");
    let pid = std::fs::read_to_string(pid)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let cli = rustix::process::Pid::from_raw(pid).unwrap();
    assert!(
        rustix::process::test_kill_process(cli).is_err(),
        "the CLI still runs"
    );
}

/// The check of the MCP servers cannot make its directory, and nothing told before it is lost.
#[test]
fn a_failed_mcp_check_loses_nothing() {
    let world = World::new();
    let nowhere = [("TMPDIR", "/planted/nowhere")];
    let output = in_a_process(&world, &nowhere).output().unwrap();
    let text = String::from_utf8(output.stdout).unwrap();
    for line in [
        "claude: recorded; ",
        "codex: recorded; ",
        "codex: MCP servers: not shown\n",
        "recorded: Ok(true)",
    ] {
        assert!(text.contains(line), "no {line:?} in {text}");
    }
}

/// Gives marks, each another word, in forms that a report's names and texts take.
#[derive(Default)]
struct Marks(usize);

/// What every mark holds, in lower case, and no word of the recorder's.
const MARK: &str = "zqx";

impl Marks {
    fn next(&mut self) -> String {
        self.0 += 1;
        let letter = |n: usize| char::from(b'a' + u8::try_from(n % 26).unwrap());
        let mark: String = [self.0 / 676, self.0 / 26, self.0]
            .map(letter)
            .iter()
            .collect();
        let mark = format!("{MARK}{mark}");
        match self.0 % 9 {
            0 => format!("{mark}@{mark}.com"),
            1 => format!("/Users/{mark}/key"),
            2 => format!("session_{mark}"),
            3 => format!("Z{} Key Project", &mark[1..]),
            4 => format!("{mark} at 17:30"),
            5 => format!("{mark}-1234-56-78"),
            6 => format!("usage {mark}"),
            _ => mark,
        }
    }

    /// `value` with marks added wherever there is room: as keys, with every type of value, and
    /// as rows.
    fn added(&mut self, value: &Value) -> Value {
        match value {
            Value::Object(fields) => {
                let mut marked: serde_json::Map<_, _> = fields
                    .iter()
                    .map(|(name, value)| (name.clone(), self.added(value)))
                    .collect();
                marked.insert(self.next(), self.next().into());
                marked.insert(self.next(), json!([self.next(), {self.next(): 7}]));
                marked.insert(
                    self.next(),
                    json!({self.next(): {self.next(): self.next()}}),
                );
                for name in ["message", "resets_at", "type", "kind", "email", "data"] {
                    marked.entry(name).or_insert_with(|| self.next().into());
                }
                marked.into()
            }
            Value::Array(rows) => {
                let mut marked: Vec<Value> = rows.iter().map(|row| self.added(row)).collect();
                marked.push(self.next().into());
                marked.push(json!({self.next(): self.next()}));
                marked.into()
            }
            _ => value.clone(),
        }
    }

    /// `value` once for each of its positions, with a mark in that one's place.
    fn replaced(&mut self, value: &Value) -> Vec<Value> {
        let mut all = vec![Value::from(self.next())];
        match value {
            Value::Object(fields) => {
                for (name, value) in fields {
                    let mut renamed = fields.clone();
                    renamed.remove(name);
                    renamed.insert(self.next(), value.clone());
                    all.push(renamed.into());
                    for other in self.replaced(value) {
                        let mut changed = fields.clone();
                        changed.insert(name.clone(), other);
                        all.push(changed.into());
                    }
                }
            }
            Value::Array(rows) => {
                for (at, row) in rows.iter().enumerate() {
                    for other in self.replaced(row) {
                        let mut changed = rows.clone();
                        changed[at] = other;
                        all.push(changed.into());
                    }
                }
            }
            _ => {}
        }
        all
    }
}

/// The plain reports of both harnesses, line by line.
fn plain_reports() -> [(Harness, Vec<Value>); 2] {
    let model = json!({"model": {"display_name": "Opus"}, "surface": null});
    let time = "2026-12-17T05:06:07.123456+00:00";
    let limits = json!([
        {"kind": "session", "percent": 12.5, "scope": null, "resets_at": time},
        {"kind": "weekly_scoped", "percent": 3, "scope": model, "resets_at": time},
    ]);
    let window = |used: u64, length: u64| json!({"usedPercent": used, "windowDurationMins": length, "resetsAt": 1_797_500_001});
    let limit =
        json!({"primary": window(42, 300), "secondary": window(7, 10080), "planType": "pro"});
    [
        (
            Harness::Claude,
            vec![
                json!({"type": "system", "subtype": "init", "cwd": "/", "mcp_servers": []}),
                json!({"type": "assistant", "message": {
                    "model": "<synthetic>", "role": "assistant", "usage": {"output_tokens": 0},
                    "content": [{"type": "text", "text": "usage"}],
                    "usage_report": {"rate_limits": {"limits": limits}},
                }}),
                json!({"type": "result", "subtype": "success", "is_error": false, "result": "ok"}),
            ],
        ),
        (
            Harness::Codex,
            vec![
                json!({"id": 0, "result": {"userAgent": "codex"}}),
                json!({"method": "account/updated", "params": {"authMode": "chatgpt"}}),
                json!({"id": 1, "result": {
                    "rateLimits": limit, "rateLimitsByLimitId": {"codex": limit},
                }}),
            ],
        ),
    ]
}

/// A mark in any one place of either report, instead of a name or of a value, shows nowhere,
/// whether the report can still be read or not, and however the run ended.
#[test]
fn a_mark_in_any_place_is_neither_written_nor_told() {
    for (harness, records) in plain_reports() {
        let mut marks = Marks::default();
        let (text, summary) = sifted(harness, &lines(&records));
        assert!(text.is_some(), "the plain report: {summary}");
        let mut recorded = 0;
        for at in 0..records.len() {
            for other in marks.replaced(&records[at]) {
                let mut records = records.clone();
                records[at] = other;
                let stream = lines(&records);
                let refusal = format!("error: unknown option {} {}", marks.next(), marks.next());
                for outcome in [
                    read(harness, stream.as_bytes()),
                    Outcome::Ended(Exit::Status(Some(1))),
                    Outcome::Ended(Exit::TimedOut),
                ] {
                    let (text, summary) = sifted_as(harness, &stream, &refusal, outcome);
                    recorded += usize::from(text.is_some());
                    let all = format!("{summary}{}", text.unwrap_or_default()).to_lowercase();
                    assert!(!all.contains(MARK), "{stream}\n{all}");
                }
            }
        }
        assert!(recorded > 10 && marks.0 > 100, "{recorded} of {}", marks.0);
    }
}

/// Marks in every place at once, through the whole recorder in a process of its own: none is in
/// a file, on stdout or on stderr.
#[test]
fn marks_in_every_place_are_neither_written_nor_printed() {
    let streams = plain_reports().map(|(_, records)| {
        let mut marks = Marks::default();
        let marked: Vec<Value> = records.iter().map(|line| marks.added(line)).collect();
        format!("{}\n{}", marks.next(), lines(&marked))
    });
    let [claude, codex] = &streams;
    let unreadable = streams
        .clone()
        .map(|stream| stream.replace("ercent\"", "ortion\""));
    // Without the last line, Codex has not answered.
    let silent = codex.lines().take(2).collect::<Vec<_>>().join("\n");
    let end = "echo \"error: zqxerr /zqxpath/key zqx@zqx.com\" >&2";
    for (what, [claude, codex], end, is_recorded) in [
        ("good", [claude, codex], "", true),
        ("unreadable", [&unreadable[0], &unreadable[1]], end, false),
        (
            "failing",
            [claude, &silent],
            &*format!("{end}; exit 1"),
            false,
        ),
        (
            "timing out",
            [claude, &silent],
            &*format!("{end}; exec sleep 300"),
            false,
        ),
    ] {
        let world = World::new();
        std::fs::write(world.path("bin/claude.report"), claude).unwrap();
        std::fs::write(world.path("bin/codex.report"), codex).unwrap();
        world.script(
            "claude",
            &format!(
                r#"case $1 in
                    --version) echo "zqxversion 1.2.3" ;;
                    auth) cat "$dir/claude.status" ;;
                    -p) cat "$dir/claude.report"; {end} ;;
                esac"#
            ),
        );
        world.script(
            "codex",
            &format!(
                r#"case $1 in
                    --version) echo "zqxversion 1.2.3"; exit 0 ;;
                    login) echo "Logged in using ChatGPT"; exit 0 ;;
                    mcp) echo "zqxserver"; exit 0 ;;
                esac
                read -r line; echo '{{"id":0,"result":{{"zqxkey":"zqxvalue"}}}}'
                read -r line; read -r line
                cat "$dir/codex.report"; {end}
                while read -r line; do :; done"#
            ),
        );
        let deadline = if what == "timing out" { "8" } else { "240" };
        let output = in_a_process(&world, &[("RECORD_DEADLINE", deadline)])
            .output()
            .unwrap();
        let stdout = String::from_utf8(output.stdout).unwrap();
        let end = format!("recorded: Ok({is_recorded})");
        assert!(stdout.contains(&end), "{what}: {stdout}");
        let mut all = format!("{stdout}{}", String::from_utf8(output.stderr).unwrap());
        let files = std::fs::read_dir(world.path("out")).unwrap();
        let mut count = 0;
        for file in files {
            all.push_str(&std::fs::read_to_string(file.unwrap().path()).unwrap());
            count += 1;
        }
        assert_eq!(count, if is_recorded { 2 } else { 0 }, "{what}: {stdout}");
        let all = all.to_lowercase();
        assert!(!all.contains(MARK), "{what}: {all}");
    }
}

/// What `/usage` may say to a person: the plan, and the names of skills, plugins and servers.
const PROSE: &str = "You use your Claude Max plan (Team workspace). Current session: 12% \
    used, resets 5pm (Europe/Berlin). Top skills: code-review 40%, data-agent 9%. \
    MCP servers: console 12%, zqxserver 3%. ClaudeMax, Pro, plus, BUSINESS, enterprise, edu, \
    free, personal, individual: for zqx@zqx.com at 17:30";

/// The words of [`PROSE`] that tell the plan.
const PLAN_WORDS: [&str; 10] = [
    "max",
    "pro",
    "plus",
    "team",
    "business",
    "enterprise",
    "edu",
    "free",
    "personal",
    "individual",
];

/// The plain reports with [`PROSE`] in every free text.
fn reports_with_prose() -> [(Harness, Vec<Value>); 2] {
    plain_reports().map(|(harness, mut records)| {
        for record in &mut records {
            record["result_text"] = json!({
                "text": PROSE, "error": PROSE, "reason": PROSE, "message": PROSE, "result": PROSE,
            });
        }
        if harness == Harness::Claude {
            records[1]["message"]["content"][0]["text"] = PROSE.into();
            records[2]["result"] = PROSE.into();
        }
        (harness, records)
    })
}

/// Asserts that `told` holds no mark and no plan as a word of its own.
fn assert_no_plan(told: &str) {
    let told = told.to_lowercase();
    assert!(!told.contains(MARK), "{told}");
    for word in told.split(|c: char| !c.is_alphanumeric()) {
        assert!(
            !PLAN_WORDS.contains(&word) && word != "claudemax",
            "{word}: {told}"
        );
    }
}

#[test]
fn a_recorded_harness_tells_only_the_length_of_its_prose() {
    for (harness, records) in reports_with_prose() {
        let (text, summary) = sifted(harness, &lines(&records));
        assert!(text.is_some(), "{summary}");
        let length = PROSE.split_whitespace().count();
        for field in ["text", "error", "reason", "message", "result"] {
            let told = format!("result_text.{field} text of {length} words");
            assert!(summary.contains(&told), "no {told:?} in {summary}");
        }
        assert_no_plan(&summary);
        for word in ["your", "workspace", "skills", "console"] {
            assert!(!summary.contains(word), "{word}: {summary}");
        }
    }
}

/// Without a record the known words of the same texts are told, on every way out of the CLI, but
/// never those of the plan.
#[test]
fn a_harness_that_is_not_recorded_tells_words_but_no_plan() {
    for (harness, records) in reports_with_prose() {
        let stream = format!("{PROSE}\n{}", lines(&records));
        let outcome = Outcome::Ended(Exit::Status(Some(1)));
        let (text, summary) = sifted_as(harness, &stream, PROSE, outcome);
        assert_eq!(text, None);
        for told in [
            "result_text.message text: You use your Claude <word:",
            "stdout line: You use your Claude <word:",
            "stderr line: You use your Claude <word:",
        ] {
            assert!(summary.contains(told), "no {told:?} in {summary}");
        }
        assert_no_plan(&summary);
    }
}

#[tokio::test]
async fn a_login_answer_tells_words_but_no_plan() {
    let world = World::new();
    world.codex(PROSE, "", "exit 1");
    let status = json!({"loggedIn": true, "authMethod": PROSE, "message": PROSE});
    world.claude(&status.to_string(), "");
    let terminal = world.record().await.terminal;
    for told in [
        "codex: stderr line: You use your Claude <word:",
        "claude: authMethod text: You use your Claude <word:",
        "claude: message text: You use your Claude <word:",
    ] {
        assert!(terminal.contains(told), "no {told:?} in {terminal}");
    }
    assert_no_plan(&terminal);

    world.claude(PROSE, "");
    assert_no_plan(&world.record().await.terminal);
}

#[test]
fn a_plan_word_is_still_shown_in_a_field_name_and_a_kind() {
    let limits = json!([{"kind": "team_yearly", "percent": 1, "team_percent": 2}]);
    let (_, summary) = sifted(Harness::Claude, &claude_limits(&limits));
    assert_tells(
        &summary,
        &[
            "is an unknown name: team_<word:",
            "limits[].team_percent whole number, 1 digits",
        ],
    );
}

#[test]
fn no_amount_of_money_is_told_by_its_size() {
    let mut records = plain_reports()[0].1.clone();
    records[0]["extra_usage"] = json!({"is_enabled": true, "used": 123_456, "items": [-1.5]});
    records[0]["spend"] = json!({"limit": {"value": 123_456}});
    records[0]["credits"] = json!({"left": 123_456});
    for name in [
        "totalCost",
        "used_credits",
        "balance",
        "amount",
        "spent",
        "acme_cost",
        "monthly_limit_cents",
        "unit_price",
        "total_usd",
        "dollars",
        "currency",
    ] {
        records[0][name] = 123_456.into();
    }
    records[0]["duration"] = 1234.into();
    let (_, summary) = sifted(Harness::Claude, &lines(&records));
    assert_tells(
        &summary,
        &[
            "extra_usage.used number\n",
            "extra_usage.items[] number\n",
            "spend.limit.value number\n",
            "credits.left number\n",
            "totalCost number\n",
            "used_credits number\n",
            "balance number\n",
            "amount number\n",
            "spent number\n",
            "monthly_limit_cents number\n",
            "currency number\n",
            "> number\n",
            "duration whole number, 4 digits before the point",
        ],
    );
    assert!(!summary.contains("6 digits"), "{summary}");
}

#[tokio::test]
async fn a_version_may_be_that_of_a_pre_release() {
    for (told, version) in [
        ("codex-cli 0.172.0-alpha.1", "0.172.0-alpha.1"),
        ("codex-cli 0.172.0-rc2", "0.172.0-rc2"),
        ("codex-cli 0.172.0-beta", "0.172.0-beta"),
        ("codex-cli 0.172.0-planted.1 0.172.0-rc.planted", "not told"),
    ] {
        let world = World::new();
        world.script("claude", "exit 1");
        world.script("codex", &format!("echo '{told}'"));
        let recorded = world.record().await;
        recorded.assert_printed(&format!("codex: version {version}\n"));
    }
}

/// The maintainer's recordings, which the parser tests and the poll's tests replay.
#[test]
fn the_recordings_pass_the_check_and_read_as_reports() {
    for (harness, recording, limits) in [
        (
            Harness::Claude,
            include_str!("harness/usage/fixtures/claude.jsonl"),
            2,
        ),
        (
            Harness::Codex,
            include_str!("harness/usage/fixtures/codex.jsonl"),
            2,
        ),
    ] {
        assert_eq!(check(recording, &[]), Ok(()), "{harness:?}");
        let Outcome::Read {
            limits: read,
            unreadable,
        } = read(harness, recording.as_bytes())
        else {
            panic!("{harness:?} is no report");
        };
        assert_eq!((read.len(), unreadable), (limits, 0), "{harness:?}");
        assert!(
            read.iter().all(|limit| limit.resets_at.is_some()),
            "{harness:?}"
        );
    }
}
