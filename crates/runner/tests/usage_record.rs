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
use mintswarm_runner::harness::usage::{Outcome, Setup, report};
use recording::{check, record};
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
            r#"if [ "$1" = auth ]; then cat "$dir/claude.status"; else cat "$dir/claude.report"; fi"#,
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
                 "scope": {"model": {"display_name": "<name:1>"}, "surface": null}},
                {"kind": "<name:2>", "percent": 5, "scope": {}, "resets_at": time(5)},
                {"kind": "<name:3>", "resets_at": time(6)},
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
        "<key:1> string",
        "codex: recorded; 2 limits read, 0 rows not readable",
        "codex: MCP servers: ",
    ] {
        recorded.assert_printed(line);
    }
    assert!(!recorded.terminal.contains("extra_usage.currency"));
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
    recorded.assert_only_codex("claude: login by a key or with another provider");

    let turn = json!({"type": "assistant", "message": {"model": "claude-opus-4-5"}});
    world.claude(SIGNED_IN, &format!("{}{turn}\n", claude_report()));
    let recorded = world.record().await;
    recorded.assert_only_codex("claude: NOT RECORDED; the poll made a MODEL TURN");

    let moved = json!({"type": "assistant", "message": {"report_of_usage": {
        "windows": [{"used": 5, EMAIL: {"plan_name": ORGANISATION}}],
    }}});
    world.claude(SIGNED_IN, &lines(&[moved]));
    let recorded = world.record().await;
    recorded.assert_only_codex("claude: NOT RECORDED; no report found");
    recorded.assert_printed("message.report_of_usage.windows.used number");
    recorded.assert_printed("message.report_of_usage.windows.<key:1>.plan_name string");

    std::fs::remove_file(world.path("bin/claude")).unwrap();
    let recorded = world.record().await;
    recorded.assert_only_codex("claude: login unknown: the check found no such CLI on the PATH");
}

#[tokio::test]
async fn a_hanging_cli_gets_no_file() {
    let world = World::new();
    world.script(
        "claude",
        r#"if [ "$1" = auth ]; then cat "$dir/claude.status"; else exec sleep 300; fi"#,
    );
    let timed_out = "claude: NOT RECORDED; the poll timed out";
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
    recorded.assert_only_codex("claude: login not checked, because ANTHROPIC_API_KEY is set");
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
        "codex: login unknown: the wording is not the expected one",
        "codex: the status command ended with exit status 0",
        "codex: stdout has 0 lines",
        "codex: stderr has 2 lines",
        "codex: stderr line: signed in with ChatGPT as <word:1> <word:2> <word:3>",
        "codex: stderr line: <word:4> <word:4>",
        "claude: stdout line: loggedIn true authMethod <word:1> <word:2> <word:3>",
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
        r#"{"kind":"<name:123>"}"#,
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
