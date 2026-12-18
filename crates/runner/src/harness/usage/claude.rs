//! Claude Code: its login status, its `/usage` report and the guard against a model turn.
//!
//! Claude Code calls the report experimental, so it is read leniently: it may sit anywhere in a
//! line of the stream, and a row of an unknown kind keeps its own name.

use std::time::SystemTime;

use mintswarm_proto::prost_types::Timestamp;
use serde_json::Value;

use super::{Exit, LoginClass, Outcome, Raw, Row, Run, read_rows};

/// The variables that give Claude Code a key, a token, an endpoint or another provider.
pub(super) const VARIABLES: [&str; 7] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_BASE_URL",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_USE_BEDROCK",
    "CLAUDE_CODE_USE_VERTEX",
    "CLAUDE_CODE_USE_FOUNDRY",
];

/// The arguments that ask for the login status.
pub(super) const STATUS: &[&str] = &["auth", "status", "--json"];

/// The arguments that ask for the usage report, without hooks, plugins, skills, memory, the
/// user's settings or MCP servers, and without keeping the session.
pub(super) const USAGE: &[&str] = &[
    "-p",
    "/usage",
    "--safe-mode",
    "--setting-sources",
    "project,local",
    "--strict-mcp-config",
    "--mcp-config",
    r#"{"mcpServers":{}}"#,
    "--no-session-persistence",
    "--output-format",
    "stream-json",
    "--verbose",
];

/// The model name of a message that Claude Code wrote itself.
const SYNTHETIC: &str = "<synthetic>";

/// The field the report is in.
const REPORT: &str = "usage_report";

/// The login `claude auth status --json` tells; `None` when it tells none.
pub(super) fn login(raw: &Raw) -> Option<LoginClass> {
    let status: Value = serde_json::from_slice(&raw.stdout).ok()?;
    if !status.get("loggedIn")?.as_bool()? {
        return Some(LoginClass::LoggedOut);
    }
    let method = status.get("authMethod")?.as_str()?;
    let provider = status.get("apiProvider")?.as_str()?;
    Some(if (method, provider) == ("claude.ai", "firstParty") {
        LoginClass::Subscription
    } else {
        LoginClass::Other
    })
}

/// What came of a `/usage` run. The guard judges whatever was written, however the run ended.
pub(super) fn outcome(run: &Run) -> Outcome {
    let records: Vec<Value> = run
        .raw
        .stdout
        .split(|&byte| byte == b'\n')
        .filter_map(|line| serde_json::from_slice(line).ok())
        .collect();
    if run.exit == Exit::Stopped {
        return Outcome::Ended(run.exit);
    }
    if records
        .iter()
        .any(|record| is_model_message(record) || has_output_tokens(record))
    {
        return Outcome::ModelTurn;
    }
    if run.exit != Exit::Status(Some(0)) {
        return Outcome::Ended(run.exit);
    }
    let Some(rows) = records
        .iter()
        .find_map(find_report)
        .and_then(|report| report.get("rate_limits")?.get("limits")?.as_array())
    else {
        return Outcome::NoReport;
    };
    read_rows(rows.iter().map(row).collect(), SystemTime::now())
}

/// Whether `record` is an assistant message from a real model.
fn is_model_message(record: &Value) -> bool {
    record["type"] == "assistant"
        && record["message"]["model"]
            .as_str()
            .is_some_and(|model| model != SYNTHETIC)
}

/// Whether `value` counts any output token. The report's own figures are of earlier sessions.
fn has_output_tokens(value: &Value) -> bool {
    match value {
        Value::Object(fields) => fields.iter().any(|(name, value)| match name.as_str() {
            REPORT => false,
            "output_tokens" | "outputTokens" => value.as_f64().is_some_and(|count| count != 0.0),
            _ => has_output_tokens(value),
        }),
        Value::Array(items) => items.iter().any(has_output_tokens),
        _ => false,
    }
}

/// The first report in `value`.
fn find_report(value: &Value) -> Option<&Value> {
    match value {
        Value::Object(fields) => fields
            .get(REPORT)
            .filter(|report| report.is_object())
            .or_else(|| fields.values().find_map(find_report)),
        Value::Array(items) => items.iter().find_map(find_report),
        _ => None,
    }
}

/// One row of the report, under the names the recorded stream uses.
fn row(row: &Value) -> Row {
    let shown = |scope: &str| {
        let name = row["scope"][scope]["display_name"].as_str()?;
        super::is_usable(name).then(|| format!("seven_day_{name}"))
    };
    let name = match row["kind"].as_str() {
        Some("session") => Some("five_hour".to_owned()),
        Some("weekly_all") => Some("seven_day".to_owned()),
        Some("weekly_scoped") => shown("model").or_else(|| shown("surface")),
        other => other.map(str::to_owned),
    };
    Row {
        name,
        used_percent: row["percent"].as_f64(),
        resets_at: row["resets_at"]
            .as_str()
            .and_then(|time| time.parse::<Timestamp>().ok()),
    }
}
