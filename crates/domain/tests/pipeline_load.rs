//! The pipeline loader's front end: the phase driver, phase 1's entry-by-entry parse, phase 2's
//! reserved names, namespace and resolution, the document set and the reserved-words list.

#![cfg(test)]

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex};

use mintswarm_domain::pipeline::load::{
    Check, DocumentSet, Driver, Ir, LoadContext, LoadError, LoadErrorCode, LoadFailure, LoadInput,
    Origin, PackInput, Phase, SourceFile, Target, document_set, load,
};
use mintswarm_domain::pipeline::reserved::{
    self, BUILTIN_ACTIONS, CONTROL_WORDS, PROVIDERS, Reserved,
};
use mintswarm_domain::pipeline::{CallPath, Name, PackWord};
use serde_json::{Value, json};

fn name(text: &str) -> Name {
    Name::parse(text).unwrap()
}

fn empty_path() -> CallPath {
    CallPath(Vec::new())
}

fn trigger() -> Value {
    json!({ "issue": { "type": "Task" } })
}

fn sequence(calls: Value) -> Value {
    json!({ "impl": { "kind": "sequence", "calls": calls } })
}

fn project(documents: Vec<(&str, Value)>, listing: &[&str]) -> DocumentSet {
    let mut all: Vec<String> = listing.iter().map(|file| (*file).to_owned()).collect();
    all.extend(documents.iter().map(|(path, _)| (*path).to_owned()));
    DocumentSet {
        documents: documents
            .into_iter()
            .map(|(path, value)| (path.to_owned(), value))
            .collect(),
        listing: all,
    }
}

/// A pack `@<owner>/<pack>` at `version` with one document, `definitions.yaml`.
fn pack(owner: &str, pack: &str, version: &str, document: Value) -> PackInput {
    PackInput {
        owner: PackWord::parse(owner).unwrap(),
        manifest: json!({
            "name": pack, "version": version, "format": 1, "documents": ["definitions.yaml"],
        }),
        documents: vec![("definitions.yaml".to_owned(), document)],
        listing: vec!["pack.yaml".to_owned(), "definitions.yaml".to_owned()],
    }
}

fn import(pack: &str, tag: &str) -> Value {
    json!({ "pack": pack, "from": "https://example.com/packs", "tag": tag })
}

fn run(project: DocumentSet, packs: Vec<PackInput>) -> Result<Ir, LoadFailure> {
    load(LoadInput { project, packs }, &LoadContext::default())
}

fn fail(project: DocumentSet, packs: Vec<PackInput>) -> LoadFailure {
    run(project, packs).expect_err("the load fails")
}

fn pack_file(owner: &str, pack: &str, version: &str, path: &str) -> SourceFile {
    SourceFile {
        origin: Origin::Pack {
            name: mintswarm_domain::pipeline::PackName::parse(&format!("@{owner}/{pack}")).unwrap(),
            version: mintswarm_domain::pipeline::SemVer::parse(version).unwrap(),
        },
        path: path.to_owned(),
    }
}

/// An error as `(code, file, entry category and name, call path)`.
type Summary = (String, String, Option<(String, String)>, String);

/// An expected error, written as a [`Summary`] of string slices.
type Expected<'a> = (&'a str, &'a str, Option<(&'a str, &'a str)>, &'a str);

/// Each error as a [`Summary`].
fn summary(errors: &[LoadError]) -> BTreeSet<Summary> {
    errors
        .iter()
        .map(|error| {
            (
                error.code.as_str().to_owned(),
                error.file.to_string(),
                error
                    .entry
                    .as_ref()
                    .map(|entry| (entry.category.as_str().to_owned(), entry.name.clone())),
                error.call_path.to_string(),
            )
        })
        .collect()
}

fn expected(items: &[Expected<'_>]) -> BTreeSet<Summary> {
    items
        .iter()
        .map(|(code, file, entry, path)| {
            (
                (*code).to_owned(),
                (*file).to_owned(),
                entry.map(|(category, name)| (category.to_owned(), name.to_owned())),
                (*path).to_owned(),
            )
        })
        .collect()
}

#[test]
fn an_unknown_key_fails_phase_1_naming_file_and_entry() {
    let document = json!({
        "version": 1,
        "extra": {},
        "agents": [],
        "actions": { "x": { "impl": { "kind": "agent", "agent": "a", "bogus": 1 } } },
        "pipelines": {
            "p": { "trigger": trigger(), "calls": [{ "call": "y", "bogus": 1 }] },
        },
    });
    let failure = fail(project(vec![("pipelines/a.yaml", document)], &[]), vec![]);
    assert_eq!(failure.phase, Phase::PARSE);
    assert_eq!(
        summary(&failure.errors),
        expected(&[
            (
                "unknown_key",
                "pipelines/a.yaml",
                Some(("section", "extra")),
                ""
            ),
            (
                "invalid_entry",
                "pipelines/a.yaml",
                Some(("section", "agents")),
                ""
            ),
            (
                "invalid_entry",
                "pipelines/a.yaml",
                Some(("action", "x")),
                ""
            ),
            (
                "invalid_entry",
                "pipelines/a.yaml",
                Some(("pipeline", "p")),
                ""
            ),
        ])
    );
}

#[test]
fn a_derived_state_fails_phase_1_naming_file_and_entry() {
    for state in ["queued", "blocked", "done", "none"] {
        let mut action = sequence(json!([]));
        action["state"] = json!(state);
        let document = json!({ "version": 1, "actions": { "x": action } });
        let failure = fail(project(vec![("pipelines/a.yaml", document)], &[]), vec![]);
        assert_eq!(failure.phase, Phase::PARSE, "{state}");
        assert_eq!(
            summary(&failure.errors),
            expected(&[(
                "invalid_entry",
                "pipelines/a.yaml",
                Some(("action", "x")),
                ""
            )]),
            "{state}"
        );
    }
}

#[test]
fn a_name_defined_twice_fails_phase_2_once_per_definition() {
    let document = json!({ "version": 1, "actions": { "x": sequence(json!([])) } });
    let failure = fail(
        project(
            vec![
                ("pipelines/a.yaml", document.clone()),
                ("pipelines/b.yaml", document),
            ],
            &[],
        ),
        vec![],
    );
    assert_eq!(failure.phase, Phase::RESOLVE);
    assert_eq!(
        summary(&failure.errors),
        expected(&[
            (
                "duplicate_name",
                "pipelines/a.yaml",
                Some(("action", "x")),
                ""
            ),
            (
                "duplicate_name",
                "pipelines/b.yaml",
                Some(("action", "x")),
                ""
            ),
        ])
    );
    for error in &failure.errors {
        let other = if error.file.path == "pipelines/a.yaml" {
            "pipelines/b.yaml"
        } else {
            "pipelines/a.yaml"
        };
        assert_eq!(
            error.related,
            vec![(SourceFile::project(other), empty_path())]
        );
    }
}

#[test]
fn a_project_entry_replaces_a_pack_entry_at_every_call_site() {
    let limited = json!({
        "issue": { "type": "Task" },
        "limit": { "per": "pr", "group": "g", "max": 1, "exceeded": ["a"] },
    });
    let mut holder = sequence(json!([]));
    holder["params"] = json!({ "step": { "type": "action", "outputs": {} } });
    let base = json!({
        "version": 1,
        "actions": {
            "a": sequence(json!([])),
            "first": sequence(json!([{ "call": "a" }])),
            "second": sequence(json!([{ "call": "a" }])),
            "holder": holder,
            "passer": sequence(json!([{ "call": "holder", "params": { "step": "a" } }])),
        },
        "pipelines": { "q": { "trigger": limited, "calls": [] } },
    });
    let own = json!({
        "version": 1,
        "imports": [import("@acme/base", "base/v1.0.0")],
        "actions": { "a": sequence(json!([])) },
    });
    let ir = run(
        project(vec![("pipelines/a.yaml", own)], &[]),
        vec![pack("acme", "base", "1.0.0", base)],
    )
    .expect("the load succeeds");
    let own_file = SourceFile::project("pipelines/a.yaml");
    assert_eq!(ir.namespace.actions[&name("a")].file, own_file);
    let calls_of_a: Vec<_> = ir
        .calls
        .iter()
        .filter(|call| call.call == name("a"))
        .collect();
    assert_eq!(calls_of_a.len(), 4, "{calls_of_a:?}");
    for call in calls_of_a {
        assert!(matches!(call.file.origin, Origin::Pack { .. }));
        assert_eq!(call.target, Target::Defined(own_file.clone()));
    }
}

#[test]
fn a_missing_name_file_or_pack_fails_phase_2_with_file_entry_and_call_path() {
    let limited = json!({
        "issue": { "type": "Task" },
        "limit": { "per": "pr", "group": "g", "max": 1, "exceeded": ["nope"] },
    });
    let document = json!({
        "version": 1,
        "imports": [import("@acme/none", "none/v1.0.0")],
        "agents": { "g": { "fragments": ["agents/g.md"] } },
        "pipelines": {
            "p": { "trigger": trigger(), "calls": [{ "call": "nope" }] },
            "q": { "trigger": limited, "calls": [] },
        },
    });
    let failure = fail(project(vec![("pipelines/a.yaml", document)], &[]), vec![]);
    assert_eq!(failure.phase, Phase::RESOLVE);
    assert_eq!(
        summary(&failure.errors),
        expected(&[
            (
                "missing_name",
                "pipelines/a.yaml",
                Some(("pipeline", "p")),
                "p/nope"
            ),
            (
                "missing_name",
                "pipelines/a.yaml",
                Some(("pipeline", "q")),
                "q/nope"
            ),
            ("missing_file", "pipelines/a.yaml", Some(("agent", "g")), ""),
            (
                "missing_pack",
                "pipelines/a.yaml",
                Some(("import", "@acme/none")),
                ""
            ),
        ])
    );
}

#[test]
fn phase_1_errors_stop_the_load_before_phase_2() {
    let first = json!({
        "version": 1,
        "actions": {
            "x": sequence(json!([])),
            "y": { "impl": { "kind": "bogus" } },
        },
    });
    let second = json!({
        "version": 1,
        "agents": { "k": { "bogus": 1 } },
        "actions": { "x": sequence(json!([])) },
        "pipelines": { "p": { "calls": [] } },
    });
    let failure = fail(
        project(
            vec![("pipelines/a.yaml", first), ("pipelines/b.yaml", second)],
            &[],
        ),
        vec![],
    );
    assert_eq!(failure.phase, Phase::PARSE);
    assert_eq!(failure.errors.len(), 3);
    assert!(
        failure
            .errors
            .iter()
            .all(|error| error.code == LoadErrorCode::InvalidEntry)
    );
}

#[test]
fn built_in_names_are_refused_as_entry_names() {
    let own = json!({
        "version": 1,
        "imports": [import("@acme/base", "base/v1.0.0")],
        "agents": { "issue": {} },
        "artefacts": { "verdict": {} },
        "actions": { "merge": sequence(json!([])) },
        "pipelines": { "skip": { "trigger": trigger(), "calls": [] } },
    });
    let base = json!({ "version": 1, "actions": { "push": sequence(json!([])) } });
    let failure = fail(
        project(vec![("pipelines/a.yaml", own)], &[]),
        vec![pack("acme", "base", "1.0.0", base)],
    );
    assert_eq!(failure.phase, Phase::RESOLVE);
    assert_eq!(
        summary(&failure.errors),
        expected(&[
            (
                "reserved_name",
                "pipelines/a.yaml",
                Some(("action", "merge")),
                ""
            ),
            (
                "reserved_name",
                "@acme/base@1.0.0/definitions.yaml",
                Some(("action", "push")),
                ""
            ),
            (
                "reserved_name",
                "pipelines/a.yaml",
                Some(("kind", "verdict")),
                ""
            ),
            (
                "reserved_name",
                "pipelines/a.yaml",
                Some(("agent", "issue")),
                ""
            ),
            (
                "reserved_name",
                "pipelines/a.yaml",
                Some(("pipeline", "skip")),
                ""
            ),
        ])
    );
}

#[test]
fn a_reserved_as_name_fails_phase_2() {
    let document = json!({
        "version": 1,
        "actions": { "x": sequence(json!([])) },
        "pipelines": {
            "p": { "trigger": trigger(), "calls": [{ "call": "x", "as": "restart" }] },
        },
    });
    let failure = fail(project(vec![("pipelines/a.yaml", document)], &[]), vec![]);
    assert_eq!(failure.phase, Phase::RESOLVE);
    assert_eq!(
        summary(&failure.errors),
        expected(&[(
            "reserved_name",
            "pipelines/a.yaml",
            Some(("pipeline", "p")),
            "p/restart"
        )])
    );
}

#[test]
fn an_undefined_action_valued_parameter_fails_phase_2() {
    let mut holder = sequence(json!([]));
    holder["params"] = json!({ "step": { "type": "action", "outputs": {} } });
    let document = json!({
        "version": 1,
        "actions": { "holder": holder },
        "pipelines": {
            "p": {
                "trigger": trigger(),
                "calls": [{ "call": "holder", "params": { "step": "nope" } }],
            },
        },
    });
    let failure = fail(project(vec![("pipelines/a.yaml", document)], &[]), vec![]);
    assert_eq!(failure.phase, Phase::RESOLVE);
    assert_eq!(
        summary(&failure.errors),
        expected(&[(
            "missing_name",
            "pipelines/a.yaml",
            Some(("pipeline", "p")),
            "p/holder"
        )])
    );
}

#[test]
fn document_set_selects_every_yaml_file_under_pipelines() {
    let listing: Vec<String> = [
        "pipelines/sub/b.yaml",
        "pipelines/a.yaml",
        "pipelines/c.yml",
        "pipelines/readme.md",
        "other/d.yaml",
        "pipelines.yaml",
        "x/pipelines/e.yaml",
    ]
    .iter()
    .map(|file| (*file).to_owned())
    .collect();
    assert_eq!(
        document_set(&listing),
        ["pipelines/a.yaml", "pipelines/sub/b.yaml"]
    );
}

fn logging(log: &Arc<Mutex<Vec<u32>>>, number: u32) -> Check {
    let log = Arc::clone(log);
    Box::new(move |_: &mut Ir, _: &LoadContext| {
        log.lock().unwrap().push(number);
        Vec::new()
    })
}

#[test]
fn the_report_phase_runs_after_a_phase_numbered_11() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut driver = Driver::new();
    driver.add_check(Phase(9), logging(&log, 9));
    driver.add_check(Phase::REPORT, logging(&log, 10));
    driver.add_check(Phase(11), logging(&log, 11));
    driver
        .run(LoadInput::default(), &LoadContext::default())
        .expect("the load succeeds");
    assert_eq!(*log.lock().unwrap(), [9, 11, 10]);
}

#[test]
fn a_check_added_to_phase_9_after_build_runs_before_the_report() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let mut driver = Driver::standard();
    driver.add_check(Phase::REPORT, logging(&log, 10));
    driver.add_check(Phase(9), logging(&log, 9));
    driver
        .run(LoadInput::default(), &LoadContext::default())
        .expect("the load succeeds");
    assert_eq!(*log.lock().unwrap(), [9, 10]);

    let log = Arc::new(Mutex::new(Vec::new()));
    let mut driver = Driver::standard();
    driver.add_check(Phase::REPORT, logging(&log, 10));
    driver.add_check(
        Phase(9),
        Box::new(|_: &mut Ir, _: &LoadContext| {
            vec![LoadError::new(
                LoadErrorCode::MissingName,
                SourceFile::project("pipelines/a.yaml"),
                "phase 9 found an error",
            )]
        }),
    );
    let failure = driver
        .run(LoadInput::default(), &LoadContext::default())
        .expect_err("phase 9 fails");
    assert_eq!(failure.phase, Phase(9));
    assert_eq!(failure.errors.len(), 1);
    assert!(log.lock().unwrap().is_empty());
}

#[test]
fn two_identical_pack_inputs_give_duplicate_pack() {
    let own = json!({ "version": 1, "imports": [import("@acme/base", "base/v1.0.0")] });
    let base = json!({ "version": 1 });
    let failure = fail(
        project(vec![("pipelines/a.yaml", own)], &[]),
        vec![
            pack("acme", "base", "1.0.0", base.clone()),
            pack("acme", "base", "1.0.0", base),
        ],
    );
    assert_eq!(failure.phase, Phase::RESOLVE);
    assert_eq!(
        summary(&failure.errors),
        expected(&[(
            "duplicate_pack",
            "pipelines/a.yaml",
            Some(("import", "@acme/base")),
            ""
        )])
    );
}

#[test]
fn two_imports_of_one_pack_with_different_tags_give_duplicate_pack() {
    let first = json!({ "version": 1, "imports": [import("@acme/base", "base/v1.0.0")] });
    let second = json!({ "version": 1, "imports": [import("@acme/base", "base/v2.0.0")] });
    let failure = fail(
        project(
            vec![("pipelines/a.yaml", first), ("pipelines/b.yaml", second)],
            &[],
        ),
        vec![
            pack("acme", "base", "1.0.0", json!({ "version": 1 })),
            pack("acme", "base", "2.0.0", json!({ "version": 1 })),
        ],
    );
    assert_eq!(failure.phase, Phase::RESOLVE);
    assert_eq!(
        summary(&failure.errors),
        expected(&[
            (
                "duplicate_pack",
                "pipelines/a.yaml",
                Some(("import", "@acme/base")),
                ""
            ),
            (
                "duplicate_pack",
                "pipelines/b.yaml",
                Some(("import", "@acme/base")),
                ""
            ),
        ])
    );
}

#[test]
fn the_import_tag_picks_one_of_two_pack_versions() {
    let own = json!({ "version": 1, "imports": [import("@acme/base", "base/v2.0.0")] });
    let old = json!({ "version": 1, "actions": { "old_step": sequence(json!([])) } });
    let new = json!({ "version": 1, "actions": { "new_step": sequence(json!([])) } });
    let ir = run(
        project(vec![("pipelines/a.yaml", own)], &[]),
        vec![
            pack("acme", "base", "1.0.0", old),
            pack("acme", "base", "2.0.0", new),
        ],
    )
    .expect("the load succeeds");
    assert!(!ir.namespace.actions.contains_key(&name("old_step")));
    let new_step = &ir.namespace.actions[&name("new_step")];
    assert_eq!(
        new_step.file.to_string(),
        "@acme/base@2.0.0/definitions.yaml"
    );
    assert_eq!(ir.packs.len(), 2);
}

#[test]
fn pack_and_import_cross_field_rules_fail_phase_2() {
    let own = json!({
        "version": 1,
        "imports": [import("@acme/base", "other/v1.0.0"), import("@acme/lib", "lib/v1.0.0")],
    });
    let mut lib = pack(
        "acme",
        "lib",
        "1.0.0",
        json!({ "version": 1, "imports": [import("@acme/more", "more/v1.0.0")] }),
    );
    lib.manifest["documents"] = json!(["definitions.yaml", "notes.md", "missing.yaml"]);
    lib.listing.push("notes.md".to_owned());
    let failure = fail(project(vec![("pipelines/a.yaml", own)], &[]), vec![lib]);
    assert_eq!(failure.phase, Phase::RESOLVE);
    let manifest = pack_file("acme", "lib", "1.0.0", "pack.yaml").to_string();
    assert_eq!(
        summary(&failure.errors),
        expected(&[
            (
                "tag_mismatch",
                "pipelines/a.yaml",
                Some(("import", "@acme/base")),
                ""
            ),
            (
                "pack_import",
                "@acme/lib@1.0.0/definitions.yaml",
                Some(("import", "@acme/more")),
                ""
            ),
            (
                "missing_file",
                &manifest,
                Some(("manifest", "notes.md")),
                ""
            ),
            (
                "missing_file",
                &manifest,
                Some(("manifest", "missing.yaml")),
                ""
            ),
        ])
    );
}

#[test]
fn reserved_words_yield_each_name_once() {
    let words: Vec<&str> = reserved::reserved_words().collect();
    let mut sorted = words.clone();
    sorted.sort_unstable();
    sorted.dedup();
    assert_eq!(words, sorted);
    for word in CONTROL_WORDS
        .iter()
        .chain(BUILTIN_ACTIONS.iter())
        .chain(PROVIDERS.iter())
    {
        assert!(words.contains(word), "{word}");
    }
    for kind in reserved::builtin_kinds() {
        assert!(words.contains(&kind.as_str()), "{}", kind.as_str());
    }
    assert_eq!(reserved::reserved("refusal"), Some(Reserved::BuiltinKind));
    assert_eq!(reserved::reserved("merge"), Some(Reserved::BuiltinAction));
    assert_eq!(reserved::reserved("skip"), Some(Reserved::Control));
    assert_eq!(reserved::reserved("pr_diff"), Some(Reserved::Provider));
    assert_eq!(reserved::reserved("verdict"), Some(Reserved::BuiltinKind));
    assert!(!reserved::is_reserved("analyse"));
}

#[test]
fn a_pack_no_import_matches_is_ignored_by_phase_2() {
    let own = json!({ "version": 1, "actions": { "own": sequence(json!([])) } });
    let stray = json!({
        "version": 1,
        "imports": [import("@acme/more", "more/v1.0.0")],
        "actions": { "push": sequence(json!([{ "call": "nope" }])) },
    });
    let ir = run(
        project(vec![("pipelines/a.yaml", own)], &[]),
        vec![pack("acme", "stray", "1.0.0", stray)],
    )
    .expect("the unimported pack is not checked");
    assert!(!ir.namespace.actions.contains_key(&name("push")));
    assert!(ir.namespace.actions.contains_key(&name("own")));
}
