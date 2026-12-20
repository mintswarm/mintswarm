//! The 24 static signals of the readiness check, each over a [`Context`].
//!
//! Each signal gives its reasons, and fails exactly when it has one, except agents-drift, which
//! passes with a note when it is not applicable. Five signals delegate their validity to
//! `mintswarm_config`'s public section checks: `plan-approval-config` to [`check_plan_approval`],
//! `landing-config` to [`check_landing`], `report-formats` to [`check_report`], `review-config`
//! to [`check_review`] and `trusted-ingest` to [`check_ingest`]. A failing check's error becomes
//! one reason, `<path>: <message>` and the consequence. trusted-ingest and plan-approval-config
//! then add readiness's own conditions: no trusted label and no trusted author, empty strings
//! dropped, or one empty list under `match: all`; and `components` not a non-empty mapping.

use std::collections::{BTreeMap, BTreeSet};

use mintswarm_config::{
    TrustMatch, check_ingest, check_landing, check_plan_approval, check_report, check_review,
};
use serde_json::{Map, Value};

use super::grammar::{self, ALLOWED_BUILTINS, CD, INTERPRETERS, read_gate, resolved};
use super::{
    ARCHITECTURE, CODEOWNERS, Context, DOCS, Drift, RENDERED_AGENTS, RENDERER, STAGE_FRAGMENTS,
    STAGE_SOURCES, SYMLINK, brief, dig, gate_commands, gate_list, gate_words, get, star_match,
    string_list, text,
};
use crate::exit::Unusable;
use crate::glob::Glob;
use crate::plan_floor::config::expected_judge;

/// What a signal comes to: whether it passes, and its reasons or notes.
pub type Found = (bool, Vec<String>);

/// The signal `name` over `context`.
pub fn check(name: &str, context: &Context<'_>) -> Result<Found, Unusable> {
    let reasons = match name {
        "tracker-kinds" => tracker_kinds(context),
        "trusted-ingest" => trusted_ingest(context),
        "components-cover" => components_cover(context),
        "codeowners" => codeowners(context)?,
        "reviewers" => reviewers(context),
        "review-config" => review_config(context),
        "agents-md" => agents_md(context),
        "claude-md" => claude_md(context)?,
        "contributing" => contributing(context),
        "architecture-docs" => architecture_docs(context),
        "agents-drift" => return agents_drift(context),
        "gates-run" => gates_run(context),
        "gate-scripts-named" => gate_scripts_named(context),
        "gate-tools" => gate_tools(context),
        "tests-gated" => tests_gated(context),
        "report-formats" => report_formats(context),
        "plan-approval-config" => plan_approval_config(context),
        "docs-component" => docs_component(context),
        "tests-exist" => tests_exist(context),
        "tests-declared" => tests_declared(context),
        "require-human-plan" => require_human_plan(context),
        "assess-model" => assess_model(context),
        "landing-config" => landing_config(context),
        "require-human-landing" => require_human_landing(context),
        other => return Err(Unusable::new(format!("unknown signal {other}"))),
    };
    Ok((reasons.is_empty(), reasons))
}

/// The issue-kind keys under `tracker.kinds.<kind>`, by source.
fn kind_key(source: &str) -> Option<&'static str> {
    match source {
        "issue_types" => Some("issue_type"),
        "labels" => Some("label"),
        _ => None,
    }
}

fn tracker_kinds(context: &Context<'_>) -> Vec<String> {
    let tracker = get(context.config, "tracker");
    let Some(tracker) = tracker.filter(|t| t.is_object()) else {
        return vec![format!(
            "tracker is {}, not a mapping, so no issue can be read from a tracker",
            brief(tracker)
        )];
    };
    let mut reasons = Vec::new();
    if text(get(tracker, "kind")).is_none() {
        reasons.push("tracker.kind is not a non-empty string, so no tracker is chosen".to_owned());
    }
    match get(tracker, "kinds").filter(|k| k.is_object()) {
        None => reasons.push(
            "tracker.kinds is not a mapping, so design, plan and implementation issues cannot be \
             told apart"
                .to_owned(),
        ),
        Some(kinds) => {
            let source = get(kinds, "source");
            match source.and_then(Value::as_str).and_then(kind_key) {
                None => reasons.push(format!(
                    "tracker.kinds.source is {}, not issue_types or labels, so issue kinds cannot \
                     be read",
                    brief(source)
                )),
                Some(key) => {
                    for kind in ["design", "plan", "implementation"] {
                        if text(dig(kinds, &[kind, key])).is_none() {
                            reasons.push(format!(
                                "tracker.kinds.{kind}.{key} is not set, so {kind} issues cannot \
                                 be recognised"
                            ));
                        }
                    }
                }
            }
        }
    }
    match get(tracker, "components").filter(|c| c.is_object()) {
        None => reasons.push(
            "tracker.components is not a mapping, so an issue's components cannot be read"
                .to_owned(),
        ),
        Some(components) => {
            let source = get(components, "source");
            match source.and_then(Value::as_str) {
                Some("labels") => {
                    let label = get(components, "label").and_then(Value::as_str);
                    if !label.is_some_and(|label| label.contains("{name}")) {
                        reasons.push(
                            "tracker.components.label has no {name}, so component labels cannot \
                             be matched"
                                .to_owned(),
                        );
                    }
                }
                Some("field") => {}
                _ => reasons.push(format!(
                    "tracker.components.source is {}, not labels or field, so an issue's \
                     components cannot be read",
                    brief(source)
                )),
            }
        }
    }
    reasons
}

fn trusted_ingest(context: &Context<'_>) -> Vec<String> {
    let trust = match check_ingest(context.config) {
        Ok(trust) => trust,
        Err(error) => return vec![format!("{error}, so no issue is trusted to start a job")],
    };
    let labels = trust.labels.iter().any(|label| !label.is_empty());
    let authors = trust.authors.iter().any(|author| !author.0.is_empty());
    if !labels && !authors {
        return vec![
            "tracker.ingest.trusted lists no labels and no authors, so no issue is trusted to \
             start a job"
                .to_owned(),
        ];
    }
    if trust.r#match == TrustMatch::All && !(labels && authors) {
        let empty = if labels { "authors" } else { "labels" };
        return vec![format!(
            "tracker.ingest.match is all but trusted.{empty} is empty, so no issue is trusted"
        )];
    }
    Vec::new()
}

/// The well-formed components' globs by name, with the reasons the others are not.
fn component_globs(config: &Value) -> (BTreeMap<String, Vec<String>>, Vec<String>) {
    let components = get(config, "components");
    let Some(map) = components
        .and_then(Value::as_object)
        .filter(|map| !map.is_empty())
    else {
        return (
            BTreeMap::new(),
            vec![format!(
                "components is {}, not a mapping of components",
                brief(components)
            )],
        );
    };
    let mut globs = BTreeMap::new();
    let mut reasons = Vec::new();
    for (name, spec) in map {
        if !spec.is_object() {
            reasons.push(format!("components.{name} is not a mapping"));
            continue;
        }
        match get(spec, "paths") {
            None => {
                globs.insert(name.clone(), Vec::new());
            }
            Some(paths) => match string_list(paths) {
                Some(paths) => {
                    globs.insert(name.clone(), paths.into_iter().map(str::to_owned).collect());
                }
                None => reasons.push(format!("components.{name}.paths is not a list of globs")),
            },
        }
    }
    (globs, reasons)
}

fn compile<S: AsRef<str>>(globs: &[S]) -> Vec<Glob> {
    globs.iter().map(|glob| Glob::new(glob.as_ref())).collect()
}

fn matches(globs: &[Glob], path: &str) -> bool {
    globs.iter().any(|glob| glob.matches(path))
}

fn matches_ci(globs: &[Glob], path: &str) -> bool {
    globs.iter().any(|glob| glob.matches_ci(path))
}

fn components_cover(context: &Context<'_>) -> Vec<String> {
    let (globs, mut reasons) = component_globs(context.config);
    let shared = match get(context.config, "shared") {
        None => Vec::new(),
        Some(shared) => string_list(shared).unwrap_or_else(|| {
            reasons.push("shared is not a list of globs".to_owned());
            Vec::new()
        }),
    };
    let compiled: Vec<(&String, Vec<Glob>)> = globs
        .iter()
        .map(|(name, paths)| (name, compile(paths)))
        .collect();
    let shared = compile(&shared);
    for path in &context.tree.paths {
        let owners: Vec<&str> = compiled
            .iter()
            .filter(|(_, globs)| matches(globs, path))
            .map(|(name, _)| name.as_str())
            .collect();
        let in_shared = matches(&shared, path);
        if owners.is_empty() && !in_shared {
            reasons.push(format!(
                "{path} is in no component and not in shared, so no issue can change it"
            ));
        } else if owners.len() > 1 || (!owners.is_empty() && in_shared) {
            let place = format!(
                "{}{}",
                owners.join(", "),
                if in_shared { " and shared" } else { "" }
            );
            reasons.push(format!(
                "{path} is in more than one of components {place}, so its owner is ambiguous"
            ));
        }
    }
    reasons
}

/// Whether a CODEOWNERS word names an owner: `@` and a name, or an email address.
fn is_owner(word: &str) -> bool {
    if let Some(rest) = word.strip_prefix('@') {
        return !rest.is_empty();
    }
    let mut parts = word.split('@');
    matches!(
        (parts.next(), parts.next(), parts.next()),
        (Some(user), Some(host), None) if !user.is_empty() && !host.is_empty()
    )
}

fn codeowners(context: &Context<'_>) -> Result<Vec<String>, Unusable> {
    let Some(found) = CODEOWNERS
        .iter()
        .find(|path| context.tree.modes.contains_key(**path))
    else {
        return Ok(vec![format!(
            "no CODEOWNERS file ({}), so no code owner is asked to review",
            CODEOWNERS.join(", ")
        )]);
    };
    if !context.tree.regular(found) {
        return Ok(vec![format!(
            "{found} is not a regular file, so GitHub reads no code owners"
        )]);
    }
    let bytes = context.reads.blob(found)?;
    for line in String::from_utf8_lossy(&bytes).split('\n') {
        let words: Vec<&str> = line.split_whitespace().collect();
        let Some(first) = words.first() else {
            continue;
        };
        if first.starts_with('#') {
            continue;
        }
        let owners = words[1..].iter().take_while(|word| !word.starts_with('#'));
        if owners.into_iter().any(|word| is_owner(word)) {
            return Ok(Vec::new());
        }
    }
    Ok(vec![format!(
        "{found} has no rule naming an owner, so no code owner is asked to review"
    )])
}

fn is_login(login: &str) -> bool {
    !login.is_empty()
        && login
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

fn reviewer_logins(value: Option<&Value>, place: &str, reasons: &mut Vec<String>) -> Vec<String> {
    let Some(value) = value else {
        return Vec::new();
    };
    let Some(items) = value.as_array() else {
        reasons.push(format!("{place} is not a list of logins"));
        return Vec::new();
    };
    let mut logins = Vec::new();
    for item in items {
        let login = item
            .as_str()
            .map(|login| login.strip_prefix('@').unwrap_or(login));
        match login.filter(|login| is_login(login)) {
            Some(login) => logins.push(login.to_owned()),
            None => reasons.push(format!(
                "{place}: {} is not a valid login, so its reviews cannot be requested",
                brief(Some(item))
            )),
        }
    }
    logins
}

fn reviewers(context: &Context<'_>) -> Vec<String> {
    let config = context.config;
    let (globs, mut reasons) = component_globs(config);
    let mut per_component = Vec::new();
    for (name, paths) in &globs {
        let value = dig(config, &["components", name, "reviewers"]);
        let logins = reviewer_logins(value, &format!("components.{name}.reviewers"), &mut reasons);
        per_component.push((compile(paths), logins));
    }
    let default = reviewer_logins(
        dig(config, &["pipeline", "reviewers"]),
        "pipeline.reviewers",
        &mut reasons,
    );
    for path in &context.tree.paths {
        let found = per_component
            .iter()
            .any(|(globs, logins)| !logins.is_empty() && matches(globs, path));
        if !found && default.is_empty() {
            reasons.push(format!(
                "{path} has no reviewer: none of its components lists reviewers and \
                 pipeline.reviewers is empty, so a PR changing it requests no review"
            ));
        }
    }
    reasons
}

fn review_config(context: &Context<'_>) -> Vec<String> {
    match check_review(context.config) {
        Ok(_) => Vec::new(),
        Err(error) => vec![format!(
            "{error}, so the review stages cannot read their settings"
        )],
    }
}

fn agents_md(context: &Context<'_>) -> Vec<String> {
    if context.tree.regular("AGENTS.md") {
        return Vec::new();
    }
    vec![
        "AGENTS.md is not a regular file at the ref, so agents get no repository instructions"
            .to_owned(),
    ]
}

fn claude_md(context: &Context<'_>) -> Result<Vec<String>, Unusable> {
    let tree = context.tree;
    match tree.modes.get("CLAUDE.md") {
        Some(&SYMLINK) if context.reads.blob("CLAUDE.md")? == b"AGENTS.md" => {
            return Ok(Vec::new());
        }
        Some(_) if tree.regular("CLAUDE.md") => {
            let bytes = context.reads.blob("CLAUDE.md")?;
            let text = String::from_utf8_lossy(&bytes);
            if text
                .split('\n')
                .any(|line| line.trim_end_matches('\r') == "@AGENTS.md")
            {
                return Ok(Vec::new());
            }
        }
        _ => {}
    }
    Ok(vec![
        "CLAUDE.md is neither a symbolic link to AGENTS.md nor a file with a line @AGENTS.md, so \
         Claude Code does not read AGENTS.md"
            .to_owned(),
    ])
}

fn contributing(context: &Context<'_>) -> Vec<String> {
    if context.tree.regular("CONTRIBUTING.md") {
        return Vec::new();
    }
    vec![
        "CONTRIBUTING.md is not a regular file at the ref, so agents get no contribution rules"
            .to_owned(),
    ]
}

fn architecture_docs(context: &Context<'_>) -> Vec<String> {
    if context
        .tree
        .paths
        .iter()
        .any(|path| path.starts_with(ARCHITECTURE))
    {
        return Vec::new();
    }
    vec![format!(
        "nothing is tracked under {ARCHITECTURE}, so agents get no description of the architecture"
    )]
}

/// Whether the renderer reads or owns `path`: `.mintswarm/pipelines/agents/*.md`,
/// `.mintswarm/pipelines/fragments/*.md` or `.claude/agents/msw-*.md`.
pub fn drift_scope(path: &str) -> bool {
    if let Some(rest) = path.strip_prefix(STAGE_FRAGMENTS) {
        return !rest.contains('/') && star_match("*.md", rest);
    }
    if let Some(rest) = path.strip_prefix(STAGE_SOURCES) {
        return !rest.contains('/') && star_match("*.md", rest);
    }
    if let Some(rest) = path.strip_prefix(RENDERED_AGENTS) {
        return !rest.contains('/') && star_match("msw-*.md", rest);
    }
    false
}

/// The directories in the renderer's scope, which it would read as files, in tree order.
fn shadowed_directories(paths: &[String]) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for path in paths {
        for prefix in [STAGE_SOURCES, STAGE_FRAGMENTS, RENDERED_AGENTS] {
            let Some((head, _)) = path
                .strip_prefix(prefix)
                .and_then(|rest| rest.split_once('/'))
            else {
                continue;
            };
            let directory = format!("{prefix}{head}");
            if drift_scope(&directory) && !found.contains(&directory) {
                found.push(directory);
            }
        }
    }
    found
}

fn agents_drift(context: &Context<'_>) -> Result<Found, Unusable> {
    let tree = context.tree;
    if !tree.modes.contains_key(RENDERER) {
        return Ok((
            true,
            vec![format!("not applicable: the ref has no {RENDERER}")],
        ));
    }
    let selected: Vec<String> = tree
        .paths
        .iter()
        .filter(|path| drift_scope(path))
        .cloned()
        .collect();
    let mut reasons: Vec<String> = selected
        .iter()
        .filter(|path| !tree.regular(path))
        .map(|path| {
            format!(
                "{path} is not a regular file (mode {:06o}), so the renderer cannot read it",
                tree.modes.get(path).copied().unwrap_or_default()
            )
        })
        .collect();
    reasons.extend(
        shadowed_directories(&tree.paths)
            .into_iter()
            .map(|path| format!("{path} is a directory, so the renderer cannot read it")),
    );
    if reasons.is_empty() {
        reasons = match context.reads.render(&selected)? {
            Drift::Lines(mut lines) => {
                lines.sort();
                lines
            }
            Drift::SourceError(message) => {
                vec![format!("{message}, so the stage agents cannot be rendered")]
            }
        };
    }
    Ok((reasons.is_empty(), reasons))
}

fn gates_run(context: &Context<'_>) -> Vec<String> {
    let run = match gate_list(context.config) {
        Ok(run) => run,
        Err(error) => return vec![format!("{error}, so no gate runs")],
    };
    if run.is_empty() {
        return vec![
            "pipeline.gates.run is empty, so no change is checked before review".to_owned(),
        ];
    }
    let mut reasons = Vec::new();
    let mut seen = BTreeSet::new();
    for (index, gate) in run.iter().enumerate() {
        if !gate.is_object() {
            reasons.push(format!(
                "pipeline.gates.run[{index}] is not a mapping, so it cannot run"
            ));
            continue;
        }
        match text(get(gate, "name")) {
            None => reasons.push(format!(
                "pipeline.gates.run[{index}] has no name, so its result cannot be reported"
            )),
            Some(name) if !seen.insert(name) => reasons.push(format!(
                "pipeline.gates.run[{index}]: the name {name} is used twice, so its results \
                 cannot be told apart"
            )),
            Some(_) => {}
        }
        if text(get(gate, "command")).is_none() {
            reasons.push(format!(
                "pipeline.gates.run[{index}] has no command, so it cannot run"
            ));
        }
    }
    reasons
}

fn gate_scripts_named(context: &Context<'_>) -> Vec<String> {
    let tree = context.tree;
    let commands = match gate_commands(context.config) {
        Ok(commands) => commands,
        Err(error) => return vec![format!("{error}, so the gates cannot be read")],
    };
    let mut reasons = Vec::new();
    for (label, command) in commands {
        let simple = match read_gate(command, &tree.directories) {
            Ok(simple) => simple,
            Err(error) => {
                reasons.push(format!(
                    "gate {label}: {error}, so the floors cannot see what it runs"
                ));
                continue;
            }
        };
        for (cwd, words) in simple {
            if let Some(problem) = grammar::script_problem(
                &words,
                &tree.regular_files,
                &tree.blobs,
                &cwd,
                &tree.directories,
            ) {
                reasons.push(format!(
                    "gate {label}: {problem}, so the floors cannot protect what it runs"
                ));
            }
        }
    }
    reasons
}

/// `tool` added to `tools` unless it is there.
fn add(tools: &mut Vec<String>, tool: &str) {
    if !tools.iter().any(|known| known == tool) {
        tools.push(tool.to_owned());
    }
}

fn gate_tools(context: &Context<'_>) -> Vec<String> {
    let commands = match gate_commands(context.config) {
        Ok(commands) => commands,
        Err(error) => return vec![format!("{error}, so the tools of the gates are unknown")],
    };
    let mut reasons = Vec::new();
    let mut tools: Vec<String> = vec!["bash".to_owned()];
    for (label, command) in commands {
        let simple = match read_gate(command, &context.tree.directories) {
            Ok(simple) => simple,
            Err(error) => {
                reasons.push(format!("gate {label}: {error}, so its tools are unknown"));
                continue;
            }
        };
        for (cwd, words) in simple {
            let Some(first) = words.first().map(String::as_str) else {
                continue;
            };
            if INTERPRETERS.contains(&first)
                && let Some(script) = words.get(1)
            {
                for tool in grammar::script_tools(&resolved(script, &cwd)) {
                    add(&mut tools, tool);
                }
            }
            if let Some(file) = grammar::make_file(&words) {
                for tool in grammar::script_tools(&resolved(file, &cwd)) {
                    add(&mut tools, tool);
                }
            }
            if first.contains('/') {
                for tool in grammar::script_tools(&resolved(first, &cwd)) {
                    add(&mut tools, tool);
                }
                continue;
            }
            if ALLOWED_BUILTINS.contains(&first) || matches!(first, "source" | "." | CD) {
                continue;
            }
            add(&mut tools, first);
        }
    }
    for tool in &tools {
        if !context.reads.on_path(tool) {
            let what = if tool == "bash" {
                "no gate can run here"
            } else {
                "the gates that call it cannot run here"
            };
            reasons.push(format!("{tool} is not on PATH, so {what}"));
        }
    }
    reasons
}

fn tests_gated(context: &Context<'_>) -> Vec<String> {
    let words: BTreeSet<String> = gate_words(context.config).into_iter().collect();
    context
        .tree
        .tests
        .iter()
        .filter(|path| !words.contains(*path))
        .map(|path| format!("test {path} is named by no gate command, so the gates never run it"))
        .collect()
}

fn report_formats(context: &Context<'_>) -> Vec<String> {
    match check_report(context.config) {
        Ok(()) => Vec::new(),
        Err(error) => vec![format!(
            "{error}, so the runner stops every job before its gates"
        )],
    }
}

fn plan_approval_config(context: &Context<'_>) -> Vec<String> {
    let components = get(context.config, "components");
    if components
        .and_then(Value::as_object)
        .is_none_or(Map::is_empty)
    {
        return vec![format!(
            "components is {}, not a mapping of components, so plan approval cannot run",
            brief(components)
        )];
    }
    match check_plan_approval(context.config) {
        Ok(_) => Vec::new(),
        Err(error) => vec![format!("{error}, so the plan floor cannot run")],
    }
}

fn docs_component(context: &Context<'_>) -> Vec<String> {
    let paths = dig(context.config, &["components", DOCS, "paths"]);
    if paths
        .and_then(string_list)
        .is_some_and(|paths| !paths.is_empty())
    {
        return Vec::new();
    }
    vec![format!(
        "components.{DOCS} has no paths, so the plan floor's tests-none rule has no component \
         that needs no tests"
    )]
}

fn tests_exist(context: &Context<'_>) -> Vec<String> {
    if !context.tree.tests.is_empty() {
        return Vec::new();
    }
    vec![
        "no test file is tracked (*selftest*, test_*.py, *_test.*, *.test.*, *.spec.* or under \
         tests/), so no change is verified by tests"
            .to_owned(),
    ]
}

fn tests_declared(context: &Context<'_>) -> Vec<String> {
    let gates = dig(context.config, &["pipeline", "gates"]);
    if let Some(gates) = gates.filter(|g| !g.is_object()) {
        return vec![format!(
            "pipeline.gates is {}, not a mapping, so pipeline.gates.tests cannot be read",
            brief(Some(gates))
        )];
    }
    let tests = gates.and_then(|gates| get(gates, "tests"));
    match tests {
        Some(tests) if !tests.is_string() => {
            vec![format!(
                "pipeline.gates.tests is {}, not a string",
                brief(Some(tests))
            )]
        }
        Some(Value::String(none)) if none == "none" && !context.tree.tests.is_empty() => {
            let count = context.tree.tests.len();
            let files = if count == 1 {
                "1 test file exists".to_owned()
            } else {
                format!("{count} test files exist")
            };
            vec![format!(
                "pipeline.gates.tests: none while {files}, so every plan outside the {DOCS} \
                 component goes to a human"
            )]
        }
        _ => Vec::new(),
    }
}

/// The case-insensitive globs of `pipeline.<section>.require_human`, with the reasons it cannot
/// be read; `section` is the keys under `pipeline`.
fn require_human(
    config: &Value,
    section: &[&str],
    globs: &BTreeMap<String, Vec<String>>,
) -> (Vec<Glob>, Vec<String>) {
    let block_path = std::iter::once("pipeline")
        .chain(section.iter().copied())
        .collect::<Vec<_>>()
        .join(".");
    let place = format!("{block_path}.require_human");
    let keys: Vec<&str> = std::iter::once("pipeline")
        .chain(section.iter().copied())
        .collect();
    let block = dig(config, &keys);
    let Some(block) = block.filter(|b| b.is_object()) else {
        return (
            Vec::new(),
            vec![format!("{block_path} is {}, not a mapping", brief(block))],
        );
    };
    let rh = get(block, "require_human");
    if let Some(rh) = rh.filter(|rh| !rh.is_object()) {
        return (
            Vec::new(),
            vec![format!("{place} is {}, not a mapping", brief(Some(rh)))],
        );
    }
    let mut reasons = Vec::new();
    let mut compiled = Vec::new();
    match rh.and_then(|rh| get(rh, "paths")) {
        None => {}
        Some(paths) => match string_list(paths) {
            Some(paths) => compiled.extend(compile(&paths)),
            None => reasons.push(format!("{place}.paths is not a list of globs")),
        },
    }
    match rh.and_then(|rh| get(rh, "components")) {
        None => {}
        Some(components) => match string_list(components) {
            Some(names) => {
                for name in names {
                    match globs.get(name) {
                        Some(paths) => compiled.extend(compile(paths)),
                        None => reasons.push(format!(
                            "{place}.components names {name}, which is not a well-formed component"
                        )),
                    }
                }
            }
            None => reasons.push(format!(
                "{place}.components is not a list of component names"
            )),
        },
    }
    (compiled, reasons)
}

/// The paths, each once in first-seen order, that no glob matches case-insensitively.
fn uncovered(paths: &[String], globs: &[Glob]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    paths
        .iter()
        .filter(|path| seen.insert(path.as_str()) && !matches_ci(globs, path))
        .cloned()
        .collect()
}

fn require_human_plan(context: &Context<'_>) -> Vec<String> {
    let config = context.config;
    let (globs, _) = component_globs(config);
    let (compiled, mut reasons) = require_human(config, &["plan", "approval"], &globs);
    let mut protected = vec![context.config_path.to_owned()];
    protected.extend(
        gate_words(config)
            .into_iter()
            .filter(|word| context.tree.blobs.contains(word)),
    );
    protected.extend(context.tree.instructions());
    reasons.extend(uncovered(&protected, &compiled).into_iter().map(|path| {
        format!(
            "{path} is not covered by pipeline.plan.approval.require_human, so a plan that \
             changes it can be approved without a human"
        )
    }));
    reasons
}

fn assess_model(context: &Context<'_>) -> Vec<String> {
    let config = context.config;
    let assess = expected_judge(config).model;
    let default = dig(config, &["pipeline", "agent"]).filter(|v| v.is_object());
    let plan = dig(config, &["pipeline", "plan", "agent"]).filter(|v| v.is_object());
    let model = match plan.and_then(|plan| plan.as_object()?.get("model")) {
        Some(model) => Some(model),
        None => default.and_then(|default| default.as_object()?.get("model")),
    }
    .and_then(Value::as_str);
    let mut reasons = Vec::new();
    if assess.is_none() {
        reasons.push(
            "no model is set for the assess stage (pipeline.assess.agent or pipeline.agent)"
                .to_owned(),
        );
    }
    if model.is_none() {
        reasons.push(
            "no model is set for the plan stage (pipeline.plan.agent or pipeline.agent)".to_owned(),
        );
    }
    if let (Some(assess), Some(model)) = (assess.as_deref(), model)
        && assess == model
    {
        reasons.push(format!(
            "the assess and plan stages both run on {model}, so a plan is judged by the model \
             that wrote it"
        ));
    }
    reasons
}

fn landing_config(context: &Context<'_>) -> Vec<String> {
    match check_landing(context.config) {
        Ok(_) => Vec::new(),
        Err(error) => vec![format!("{error}, so the landing floor cannot run")],
    }
}

fn require_human_landing(context: &Context<'_>) -> Vec<String> {
    let (globs, _) = component_globs(context.config);
    let (compiled, mut reasons) = require_human(context.config, &["landing"], &globs);
    reasons.extend(
        uncovered(&context.tree.instructions(), &compiled)
            .into_iter()
            .map(|path| {
                format!(
                    "{path} is not covered by pipeline.landing.require_human, so a change to it \
                     can land without a human"
                )
            }),
    );
    reasons
}
