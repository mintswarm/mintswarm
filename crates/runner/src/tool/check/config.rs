//! `mintswarm-runner tool check config --config FILE --setup FILE`: checks a repository config
//! and a project setup file, and prints what it resolved from them. It reads the two files it is
//! given and, when the config sets `contributions.cla`, the document that key names, resolved
//! against the working directory. It holds no project's own values: a gate compares its output
//! with the values the repository expects.
//!
//! # Output
//!
//! The output is stable; gates diff it. On stdout come first the findings, one line each as
//! `<condition>: <text>`, in this order of conditions:
//!
//! - `config:` the config is not UTF-8, not valid YAML, or does not load (the loader's key path
//!   and wording);
//! - `labels:` `tracker.state.label`, `tracker.plan_verdict.label` or
//!   `tracker.decomp_verdict.label` is missing, is not a label pattern as written, or does not
//!   give back the option `queued` from the label it makes of it;
//! - `activity:` `pipeline.gates.run` holds no gates, or the runner's default activity rules
//!   give a gate's command no base activity other than `other`; the finding names the gate;
//! - `cla:` the document `contributions.cla` names cannot be read, is not UTF-8, or does not
//!   hold the newest version's sign-off line as a line of its own; the finding names the
//!   document;
//! - `setup:` the setup is not UTF-8, not valid YAML, or does not load.
//!
//! Then come the resolved lines, those of the config when it loads and then those of the setup
//! when it loads:
//!
//! - `action <action> people <rule> apps <slug>,<slug>…`, one per action of `tracker.actions`
//!   in the table's order, with `-` for no Apps;
//! - `cla <document> <newest version> logins <login>,<login>… trailers <e-mail>,<e-mail>…`,
//!   when the config sets `contributions.cla`, with `-` for an empty list;
//! - `work_branch <repo_key> <branch>`, one per repository in the file's order;
//! - `definitions_in_tree yes`, or `no`;
//! - `decision_tracker <tracker_key>`;
//! - `memories_branch <branch>`.
//!
//! It exits 1 with any finding and 0 with none. A missing, repeated or unknown argument, or a
//! `--config` or `--setup` file it cannot read, is one `check config: ` line on stderr, exit 2
//! and nothing on stdout.

use std::ffi::OsString;
use std::io::Write;
use std::path::Path;

use mintswarm_config::{
    Action, Cla, Error as ConfigError, People, document_holds_line, load_project_setup,
    load_repo_config, parse_yaml,
};
use mintswarm_domain::facts::catalogue::{ActivitySource, Harness};
use mintswarm_domain::field::LabelPattern;
use mintswarm_rules::activity::{BASE_ACTIVITIES, Call, OTHER, Rules};
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use serde_json::Value;

use super::{file_flags, read};
use crate::activity::default_activity_rules;

/// The usage line, appended to the argument refusals.
pub const USAGE: &str = "usage: mintswarm-runner tool check config --config FILE --setup FILE";

/// The tracker fields whose `label` must be a label pattern.
const LABELLED: [&str; 3] = ["state", "plan_verdict", "decomp_verdict"];

/// The option a label pattern must give back from its own label.
const ROUND_TRIP: &str = "queued";

/// What the check found and resolved.
#[derive(Debug, Default)]
struct Report {
    findings: Vec<String>,
    resolved: Vec<String>,
}

/// Runs the check on `argv`, the arguments after `tool check config` exactly as given, in the
/// working directory `cwd`. Failures to write either stream are ignored.
pub fn run(
    argv: &[OsString],
    cwd: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match check(argv, cwd) {
        Ok(report) => {
            for line in report.findings.iter().chain(&report.resolved) {
                let _ = writeln!(stdout, "{line}");
            }
            let _ = stdout.flush();
            Ok(if report.findings.is_empty() {
                Verdict::Clean
            } else {
                Verdict::Hit
            })
        }
        Err(unusable) => {
            let _ = writeln!(stderr, "check config: {unusable}");
            Err(unusable)
        }
    }
}

fn check(argv: &[OsString], cwd: &Path) -> Result<Report, Unusable> {
    let [config_path, setup_path] = file_flags(argv, ["--config", "--setup"], cwd, USAGE)?;
    let config = read(&config_path)?;
    let setup = read(&setup_path)?;
    let rules = default_activity_rules().map_err(|error| {
        Unusable::new(format!("the default activity rules do not load: {error}"))
    })?;
    let rules = Rules::new(&rules, &[]);

    let mut report = Report::default();
    check_config(&config, &config_path, cwd, &rules, &mut report);
    check_setup(&setup, &setup_path, &mut report);
    Ok(report)
}

/// The `config:`, `labels:`, `activity:` and `cla:` findings of the config `bytes` read from
/// `path`, and its trust rows and `cla` line when it loads; the `cla` document is read from
/// `cwd`.
fn check_config(bytes: &[u8], path: &Path, cwd: &Path, rules: &Rules, report: &mut Report) {
    let Ok(text) = std::str::from_utf8(bytes) else {
        report
            .findings
            .push(format!("config: {} is not UTF-8", path.display()));
        return;
    };
    let Ok(value) = parse_yaml(text) else {
        report
            .findings
            .push(format!("config: {} is not valid YAML", path.display()));
        return;
    };
    let loaded = load_repo_config(text);
    if let Err(error) = &loaded {
        report.findings.push(loader_finding("config", path, error));
    }
    labels(&value, &mut report.findings);
    activity(&value, rules, &mut report.findings);
    if let Ok(config) = loaded {
        for action in Action::ALL {
            let row = config.actions().get(action);
            let apps = if row.apps.is_empty() {
                "-".to_owned()
            } else {
                row.apps.join(",")
            };
            report.resolved.push(format!(
                "action {} people {} apps {apps}",
                action.as_str(),
                people_name(row.people)
            ));
        }
        if let Some(cla) = config.cla() {
            check_cla(cla, cwd, report);
        }
    }
}

/// The `cla:` finding of the document `cla` names, read from `cwd`, and the `cla` line.
fn check_cla(cla: &Cla, cwd: &Path, report: &mut Report) {
    let document = cla.document();
    let newest = cla.newest();
    match std::fs::read(cwd.join(document)) {
        Err(_) => report
            .findings
            .push(format!("cla: {document} cannot be read")),
        Ok(bytes) => match std::str::from_utf8(&bytes) {
            Err(_) => report
                .findings
                .push(format!("cla: {document} is not UTF-8")),
            Ok(text) if !document_holds_line(text, newest.line()) => {
                report.findings.push(format!(
                    "cla: {document} does not hold the sign-off line of version {}",
                    newest.version()
                ));
            }
            Ok(_) => {}
        },
    }
    report.resolved.push(format!(
        "cla {document} {} logins {} trailers {}",
        newest.version(),
        listed(cla.exempt_logins()),
        listed(cla.exempt_trailers())
    ));
}

/// `items` joined by `,`, or `-` when there are none.
fn listed(items: &[String]) -> String {
    if items.is_empty() {
        "-".to_owned()
    } else {
        items.join(",")
    }
}

/// The `setup:` finding of the setup `bytes` read from `path`, or what it resolves.
fn check_setup(bytes: &[u8], path: &Path, report: &mut Report) {
    let Ok(text) = std::str::from_utf8(bytes) else {
        report
            .findings
            .push(format!("setup: {} is not UTF-8", path.display()));
        return;
    };
    let record = match load_project_setup(text) {
        Ok(record) => record,
        Err(error) => {
            report.findings.push(loader_finding("setup", path, &error));
            return;
        }
    };
    for repository in record.repositories() {
        report.resolved.push(format!(
            "work_branch {} {}",
            repository.repo_key, repository.setup.work_branch.0
        ));
    }
    let in_tree = if record.in_tree(record.definitions()) {
        "yes"
    } else {
        "no"
    };
    report
        .resolved
        .push(format!("definitions_in_tree {in_tree}"));
    report
        .resolved
        .push(format!("decision_tracker {}", record.decision_tracker()));
    report
        .resolved
        .push(format!("memories_branch {}", record.memories().branch.0));
}

/// A loader's refusal as a `condition` finding: a YAML failure by its class alone, a schema
/// failure with the loader's key path and wording.
fn loader_finding(condition: &str, path: &Path, error: &ConfigError) -> String {
    match error {
        ConfigError::Yaml { .. } => format!("{condition}: {} is not valid YAML", path.display()),
        ConfigError::Schema { .. } => format!("{condition}: {error}"),
    }
}

/// The `labels:` findings of the parsed config `value`.
fn labels(value: &Value, findings: &mut Vec<String>) {
    for key in LABELLED {
        let Some(label) = value["tracker"][key]["label"].as_str() else {
            findings.push(format!("labels: tracker.{key}.label is missing"));
            continue;
        };
        let Some(pattern) = LabelPattern::new(label) else {
            findings.push(format!(
                "labels: tracker.{key}.label {label:?} is not a label pattern"
            ));
            continue;
        };
        if pattern.option_of(&pattern.label(ROUND_TRIP)) != Some(ROUND_TRIP) {
            findings.push(format!(
                "labels: tracker.{key}.label {label:?} does not give back {ROUND_TRIP:?}"
            ));
        }
    }
}

/// The `activity:` findings of the parsed config `value`, by the default activity `rules`.
fn activity(value: &Value, rules: &Rules, findings: &mut Vec<String>) {
    let gates = match value["pipeline"]["gates"]["run"].as_array() {
        Some(gates) if !gates.is_empty() => gates,
        _ => {
            findings.push("activity: pipeline.gates.run holds no gates".to_owned());
            return;
        }
    };
    for (index, gate) in gates.iter().enumerate() {
        let name = gate["name"]
            .as_str()
            .map_or_else(|| format!("pipeline.gates.run[{index}]"), str::to_owned);
        let Some(command) = gate["command"].as_str() else {
            findings.push(format!("activity: {name}: the command is not a string"));
            continue;
        };
        let call = Call::from_harness(Harness::Claude, "Bash", Some(command));
        let classification = rules.classify(Harness::Claude, &call);
        if classification.source != ActivitySource::Default
            || classification.activity == OTHER
            || !BASE_ACTIVITIES.contains(&classification.activity.as_str())
        {
            findings.push(format!(
                "activity: {name}: the default rules give its command no base activity"
            ));
        }
    }
}

/// The name of `people` in `tracker.actions`.
///
/// The match names every variant, so a new one fails to compile here until `People::NAMES`
/// is checked to list it: the trust output never prints a name the file does not hold.
fn people_name(people: People) -> &'static str {
    match people {
        People::IssueOwner | People::Codeowners | People::None => {}
    }
    People::NAMES
        .iter()
        .find(|(_, known)| *known == people)
        .map(|(name, _)| *name)
        .expect("People::NAMES lists every variant")
}
