//! The pipeline loader's front end: the phase driver, phase 1's entry-by-entry parse, phase 2's
//! reserved names, namespace and resolution, phase 3's load-time parameters, sequence-nesting
//! cycles and call-path table, the program manifest, the document set and the reserved-words
//! list. The loads here run through phase 3 only ([`Driver::through`]), but for one compile of a
//! program without pipelines; `pipeline_typecheck.rs` covers phase 4.

#![cfg(test)]

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};

use mintswarm_domain::digest::{canonical_json, sha256_hex};
use mintswarm_domain::pipeline::load::{
    CallPlace, Check, CompiledProgram, DocumentSet, Driver, ExpandedCall, FileOrigin, Ir,
    LoadContext, LoadError, LoadErrorCode, LoadFailure, LoadInput, Origin, PackInput, Phase,
    PlaceChain, PlaceError, PlaceStep, ProgramFile, ProgramReadError, SourceFile, Target, compile,
    cycles, document_set,
};
use mintswarm_domain::pipeline::reserved::{
    self, BUILTIN_ACTIONS, CONTROL_WORDS, PROVIDERS, Reserved,
};
use mintswarm_domain::pipeline::{
    Action, ActionImpl, ArtefactRef, CallPath, InputBinding, Interpolated, Name, Outcome, PackName,
    PackWord, ParamArg, ParamValue, Segment, SemVer, StatusKey,
};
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

/// A listing entry for `path`, with a sha256 that names the path.
fn listed(path: &str) -> (String, String) {
    (path.to_owned(), sha256_hex(path.as_bytes()))
}

fn project(documents: Vec<(&str, Value)>, listing: &[&str]) -> DocumentSet {
    let mut all: BTreeMap<String, String> = listing.iter().map(|file| listed(file)).collect();
    all.extend(documents.iter().map(|(path, _)| listed(path)));
    DocumentSet {
        documents: documents
            .into_iter()
            .map(|(path, value)| (path.to_owned(), value))
            .collect(),
        listing: all,
        contents: Default::default(),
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
        listing: ["pack.yaml", "definitions.yaml"].map(listed).into(),
        contents: Default::default(),
    }
}

fn import(pack: &str, tag: &str) -> Value {
    json!({ "pack": pack, "from": "https://example.com/packs", "tag": tag })
}

/// Loads `project` with `packs` through phase 3.
fn run(project: DocumentSet, packs: Vec<PackInput>) -> Result<Ir, LoadFailure> {
    Driver::through(Phase::EXPAND).run(LoadInput { project, packs }, &LoadContext::default())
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

/// Each error as a [`Summary`]; two errors with one summary fail the test.
fn summary(errors: &[LoadError]) -> BTreeSet<Summary> {
    let summaries: BTreeSet<Summary> = errors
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
        .collect();
    assert_eq!(
        summaries.len(),
        errors.len(),
        "an error is reported more than once: {errors:#?}"
    );
    summaries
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
        "agents": { "g": { "fragments": ["agents/g.md", "@acme/none/agents/h.md"] } },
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
            ("missing_pack", "pipelines/a.yaml", Some(("agent", "g")), ""),
            (
                "missing_pack",
                "pipelines/a.yaml",
                Some(("import", "@acme/none")),
                ""
            ),
        ])
    );
}

/// A file of the project's definitions location, with the sha256 [`listed`] gives it.
fn project_file(path: &str) -> ProgramFile {
    ProgramFile::new(FileOrigin::Project, path, listed(path).1)
}

/// A file of the pack `@acme/lib` at 1.0.0, with the sha256 [`listed`] gives it.
fn lib_file(path: &str) -> ProgramFile {
    let origin = FileOrigin::Pack {
        name: PackName::parse("@acme/lib").unwrap(),
        version: SemVer::parse("1.0.0").unwrap(),
    };
    ProgramFile::new(origin, path, listed(path).1)
}

/// The pack `@acme/lib` at 1.0.0 with `document`, listing `files` besides its documents.
fn lib(document: Value, files: &[&str]) -> PackInput {
    let mut lib = pack("acme", "lib", "1.0.0", document);
    lib.listing.extend(files.iter().map(|file| listed(file)));
    lib
}

#[test]
fn the_manifest_holds_each_file_position() {
    let own = json!({
        "version": 1,
        "imports": [import("@acme/lib", "lib/v1.0.0")],
        "agents": { "w": { "fragments": ["agents/w.md", "@acme/lib/agents/shared.md"] } },
        "actions": {
            "act": { "impl": { "kind": "agent", "agent": "w", "fragments": ["agents/act.md"] } },
        },
        "artefacts": {
            "note": {
                "frontmatter": { "schema": "schemas/note.json" },
                "template": "templates/note.md",
                "instructions": "@acme/lib/kinds/note.md",
            },
        },
    });
    let base = json!({
        "version": 1,
        "agents": { "libagent": { "fragments": ["agents/lib.md", "agents/over.md"] } },
    });
    let overrides = [
        "pipelines/overrides/acme/lib/kinds/note.md",
        "pipelines/overrides/acme/lib/agents/over.md",
    ];
    let mut listing = vec!["agents/w.md", "agents/act.md", "schemas/note.json"];
    listing.extend(["templates/note.md", "pipelines/unused.md"]);
    listing.extend(overrides);
    let packed = ["agents/shared.md", "agents/lib.md", "agents/over.md"];
    let schema = br#"{ "type": "object" }"#;
    let mut definitions = project(vec![("pipelines/a.yaml", own)], &listing);
    definitions
        .listing
        .insert("schemas/note.json".to_owned(), sha256_hex(schema));
    definitions
        .contents
        .insert("schemas/note.json".to_owned(), schema.to_vec());
    let ir = run(
        definitions,
        vec![lib(base, &[&packed[..], &["kinds/note.md"]].concat())],
    )
    .unwrap_or_else(|failure| panic!("{failure}"));
    let schema_file =
        ProgramFile::new(FileOrigin::Project, "schemas/note.json", sha256_hex(schema));
    let expected: BTreeMap<String, ProgramFile> = [
        ("agents/w.md", project_file("agents/w.md")),
        ("@acme/lib/agents/shared.md", lib_file("agents/shared.md")),
        ("agents/act.md", project_file("agents/act.md")),
        ("schemas/note.json", schema_file),
        ("templates/note.md", project_file("templates/note.md")),
        ("@acme/lib/kinds/note.md", project_file(overrides[0])),
        ("@acme/lib/agents/lib.md", lib_file("agents/lib.md")),
        ("@acme/lib/agents/over.md", project_file(overrides[1])),
    ]
    .map(|(reference, file)| (reference.to_owned(), file))
    .into();
    assert_eq!(ir.files, expected);
    let program = CompiledProgram::from_ir(&ir);
    assert_eq!(program.manifest, expected);
}

#[test]
fn a_pack_local_reference_is_found_through_the_program() {
    let own = json!({ "version": 1, "imports": [import("@acme/lib", "lib/v1.0.0")] });
    let base =
        json!({ "version": 1, "agents": { "libagent": { "fragments": ["agents/lib.md"] } } });
    let program = compile(
        LoadInput {
            project: project(vec![("pipelines/a.yaml", own)], &[]),
            packs: vec![lib(base, &["agents/lib.md"])],
        },
        &LoadContext::default(),
    )
    .unwrap_or_else(|errors| panic!("{errors:#?}"));
    let fragments = &program.agents[&name("libagent")].fragments;
    assert_eq!(fragments.len(), 1);
    assert_eq!(fragments[0].to_string(), "@acme/lib/agents/lib.md");
    assert_eq!(
        program.manifest.get(&fragments[0].to_string()),
        Some(&lib_file("agents/lib.md"))
    );
}

#[test]
fn a_replaced_pack_entrys_files_are_not_in_the_manifest() {
    let own = json!({
        "version": 1,
        "imports": [import("@acme/lib", "lib/v1.0.0")],
        "agents": { "shared": { "fragments": ["agents/own.md"] } },
    });
    let base = json!({ "version": 1, "agents": { "shared": { "fragments": ["agents/lib.md"] } } });
    let ir = run(
        project(vec![("pipelines/a.yaml", own)], &["agents/own.md"]),
        vec![lib(base, &["agents/lib.md"])],
    )
    .unwrap_or_else(|failure| panic!("{failure}"));
    assert_eq!(
        ir.files.keys().collect::<Vec<_>>(),
        ["agents/own.md"],
        "the replaced pack agent's fragment is left out"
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
fn a_provided_kind_is_refused_as_a_kind_and_an_action_name() {
    let document = json!({
        "version": 1,
        "artefacts": { "decisions": {} },
        "actions": { "decisions": sequence(json!([])) },
    });
    let failure = fail(project(vec![("pipelines/a.yaml", document)], &[]), vec![]);
    assert_eq!(failure.phase, Phase::RESOLVE);
    assert_eq!(
        summary(&failure.errors),
        expected(&[
            (
                "reserved_name",
                "pipelines/a.yaml",
                Some(("kind", "decisions")),
                ""
            ),
            (
                "reserved_name",
                "pipelines/a.yaml",
                Some(("action", "decisions")),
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
    let listing: BTreeMap<String, String> = [
        "pipelines/sub/b.yaml",
        "pipelines/a.yaml",
        "pipelines/c.yml",
        "pipelines/readme.md",
        "other/d.yaml",
        "pipelines.yaml",
        "x/pipelines/e.yaml",
    ]
    .map(listed)
    .into();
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
    lib.listing.extend([listed("notes.md")]);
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
    assert_eq!(
        reserved::reserved("decisions"),
        Some(Reserved::ProvidedKind)
    );
    assert_eq!(
        reserved::reserved("design_data"),
        Some(Reserved::BuiltinKind)
    );
    assert!(words.contains(&"decisions"));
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

/// A one-document project, `pipelines/a.yaml`, with the agent `g`, `actions` and `pipelines`.
fn definitions(actions: Value, pipelines: Value) -> DocumentSet {
    let document = json!({
        "version": 1,
        "agents": { "g": {} },
        "actions": actions,
        "pipelines": pipelines,
    });
    project(vec![("pipelines/a.yaml", document)], &[])
}

/// A pipeline triggered by a Task, running `calls`.
fn pipeline(calls: Value) -> Value {
    json!({ "trigger": trigger(), "calls": calls })
}

/// An agent action running `g`.
fn worker() -> Value {
    json!({ "impl": { "kind": "agent", "agent": "g" } })
}

/// A human action asking `who` with `prompt`.
fn human(who: &str, prompt: &str) -> Value {
    json!({ "impl": { "kind": "human", "who": { "action": who }, "prompt": prompt } })
}

/// `action` with the load-time parameters `params` declared.
fn declaring(mut action: Value, params: Value) -> Value {
    action["params"] = params;
    action
}

/// The failure of a load of `actions` and `pipelines`, which must stop in phase 3.
fn phase_3_failure(actions: Value, pipelines: Value) -> LoadFailure {
    let failure = fail(definitions(actions, pipelines), vec![]);
    assert_eq!(failure.phase, Phase::EXPAND, "{failure}");
    failure
}

fn path(text: &str) -> CallPath {
    CallPath::parse(text).unwrap()
}

const FILE: &str = "pipelines/a.yaml";

#[test]
fn no_param_reference_remains_after_phase_3() {
    let string = json!({ "type": "string" });
    let mut inner = declaring(
        sequence(json!([
            { "call": "work", "with": { "subject": "$param.source" } },
            { "call": "ask", "params": { "who": "approve_plan", "topic": "$param.topic" } },
            { "call": "work", "as": "composer", "with": { "text": { "template": "About {$param.topic}" } } },
        ])),
        json!({ "source": string, "topic": string }),
    );
    inner["after"] = json!([{ "call": "assign", "params": { "reason": "$param.topic" } }]);
    let actions = json!({
        "work": worker(),
        "ask": declaring(
            human("$param.who", "Look at {$param.topic} now"),
            json!({ "who": string, "topic": string }),
        ),
        "inner": inner,
    });
    let pipelines = json!({
        "p": pipeline(json!([
            { "call": "inner", "params": { "source": "first:out", "topic": "plans" } },
        ])),
    });
    let ir = run(definitions(actions, pipelines), vec![]).unwrap_or_else(|f| panic!("{f}"));
    let table = format!("{:?}", ir.table);
    assert!(!table.contains("ParamRef("), "{table}");
    assert!(!table.contains("$param."), "{table}");
    let rows: Vec<String> = ir.table.rows.keys().map(ToString::to_string).collect();
    assert_eq!(
        rows,
        ["p/inner", "p/inner/ask", "p/inner/composer", "p/inner/work"]
    );
    let ask = ir.table.rows[&path("p/inner/ask")].action.as_ref().unwrap();
    let ActionImpl::Human { who, prompt, .. } = &ask.impl_ else {
        panic!("`ask` is a human action");
    };
    assert_eq!(who.action, ParamValue::Value("approve_plan".to_owned()));
    assert_eq!(
        prompt,
        &Interpolated(vec![Segment::Text("Look at plans now".to_owned())])
    );
    let work = &ir.table.rows[&path("p/inner/work")];
    assert_eq!(
        work.site.with[&name("subject")],
        InputBinding::Artefact(ArtefactRef::parse("first:out").unwrap())
    );
    let composer = &ir.table.rows[&path("p/inner/composer")];
    assert_eq!(
        composer.site.with[&name("text")],
        InputBinding::Template(Interpolated(vec![Segment::Text("About plans".to_owned())]))
    );
}

/// The prompt of the human action instance `action`.
fn prompt_of(action: &mut Action) -> &mut Interpolated {
    let ActionImpl::Human { prompt, .. } = &mut action.impl_ else {
        panic!("the prompt of a human action");
    };
    prompt
}

/// A program whose calls `p/only` and `p/leading` give `""` for the parameter of their prompts,
/// `{$param.extra}` and `{$param.extra}{$in.subject}`.
fn empty_parameter_program() -> CompiledProgram {
    let string = json!({ "extra": { "type": "string" } });
    let mut work = worker();
    work["outputs"] = json!({ "out": "plan" });
    let mut leading = declaring(
        human("approve_plan", "{$param.extra}{$in.subject}"),
        string.clone(),
    );
    leading["inputs"] = json!({ "subject": "plan" });
    let document = json!({
        "version": 1,
        "agents": { "g": {} },
        "artefacts": { "plan": {} },
        "actions": {
            "work": work,
            "only": declaring(human("approve_plan", "{$param.extra}"), string),
            "leading": leading,
        },
        "pipelines": {
            "p": {
                "trigger": trigger(),
                "state": "implementing",
                "calls": [
                    { "call": "work" },
                    { "call": "only", "params": { "extra": "" } },
                    {
                        "call": "leading",
                        "params": { "extra": "" },
                        "with": { "subject": "work:out" },
                    },
                ],
            },
        },
    });
    let input = LoadInput {
        project: project(vec![(FILE, document)], &[]),
        packs: vec![],
    };
    let context = LoadContext::default().with_tracker_actions(["approve_plan"]);
    compile(input, &context).unwrap_or_else(|errors| panic!("{errors:#?}"))
}

#[test]
fn an_empty_parameter_value_leaves_no_segment_and_the_bytes_as_they_were() {
    let program = empty_parameter_program();
    let mut with_empty_segments = program.clone();
    for (at, written) in [("p/only", ""), ("p/leading", "{$in.subject}")] {
        let entry = with_empty_segments.calls.get_mut(&path(at)).unwrap();
        let action = entry.occurrences[0].action.as_mut().unwrap();
        let prompt = prompt_of(action);
        assert_eq!(prompt.to_string(), written, "{at}");
        assert_eq!(*prompt, Interpolated::parse(written).unwrap(), "{at}");
        prompt.0.insert(0, Segment::Text(String::new()));
    }
    assert_ne!(with_empty_segments, program);
    assert_eq!(
        with_empty_segments.canonical_bytes(),
        program.canonical_bytes(),
        "a segment of empty text is nowhere in the bytes"
    );
    assert_eq!(with_empty_segments.sha256(), program.sha256());
}

#[test]
fn a_program_with_empty_parameter_values_reads_back_equal() {
    let program = empty_parameter_program();
    let read = CompiledProgram::from_canonical_bytes(&program.canonical_bytes()).unwrap();
    assert_eq!(read, program);
}

#[test]
fn bytes_that_are_no_program_give_a_json_error() {
    let bytes = empty_parameter_program().canonical_bytes();
    let cases: [&[u8]; 6] = [
        b"",
        b"\xff\xfe",
        b"null",
        b"[]",
        b"{}",
        &bytes[..bytes.len() - 1],
    ];
    for case in cases {
        assert!(
            matches!(
                CompiledProgram::from_canonical_bytes(case),
                Err(ProgramReadError::Json(_))
            ),
            "{}",
            String::from_utf8_lossy(case)
        );
    }
}

#[test]
fn a_program_in_another_form_is_not_canonical() {
    let bytes = empty_parameter_program().canonical_bytes();
    let refused = |what: &str, changed: &[u8]| {
        assert!(
            matches!(
                CompiledProgram::from_canonical_bytes(changed),
                Err(ProgramReadError::NotCanonical)
            ),
            "{what}"
        );
    };
    let whole: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(canonical_json(&whole), bytes);
    let change = |what: &str, edit: &dyn Fn(&mut Value)| {
        let mut changed = whole.clone();
        edit(&mut changed);
        assert_ne!(changed, whole, "{what}");
        refused(what, &canonical_json(&changed));
    };
    change("a list for a struct", &|program| {
        let entry = &mut program["calls"]["p/only"];
        *entry = json!([entry["occurrences"].clone()]);
    });
    change("an unknown key", &|program| {
        program["extra"] = json!(1);
    });
    change("a null written for a key that is left out", &|program| {
        program["settings"]["agent"] = Value::Null;
    });
    change("a missing optional key", &|program| {
        let frame = program["frames"]["p"][0].as_object_mut().unwrap();
        assert_eq!(frame.remove("call"), Some(Value::Null));
    });
    let mut spaced = bytes.clone();
    spaced.push(b' ');
    refused("an added space", &spaced);
}

#[test]
fn a_wrong_form_or_missing_parameter_fails_phase_3_naming_the_call_path() {
    let actions = json!({
        "w": declaring(worker(), json!({ "topic": { "type": "string" } })),
        "seq": sequence(json!([{ "call": "w" }])),
    });
    let pipelines = json!({
        "p": pipeline(json!([
            { "call": "w", "params": { "topic": { "x": "y" } } },
            { "call": "seq" },
        ])),
    });
    let failure = phase_3_failure(actions, pipelines);
    assert_eq!(
        summary(&failure.errors),
        expected(&[
            ("param_form", FILE, Some(("pipeline", "p")), "p/w"),
            ("missing_param", FILE, Some(("action", "seq")), "seq/w"),
        ])
    );
}

#[test]
fn a_sequence_nesting_cycle_fails_phase_3_listing_its_call_paths() {
    let actions = json!({ "a": sequence(json!([{ "call": "a", "as": "again" }])) });
    let pipelines = json!({ "p": pipeline(json!([{ "call": "a" }])) });
    let failure = phase_3_failure(actions, pipelines);
    assert_eq!(
        summary(&failure.errors),
        expected(&[("sequence_cycle", FILE, Some(("action", "a")), "a/again")])
    );
    assert_eq!(
        failure.errors[0].related,
        vec![(SourceFile::project(FILE), path("a/again"))]
    );

    let actions = json!({
        "a": sequence(json!([{ "call": "b", "as": "to_b" }])),
        "b": sequence(json!([{ "call": "a", "as": "to_a" }])),
    });
    let failure = phase_3_failure(actions, json!({}));
    assert_eq!(
        summary(&failure.errors),
        expected(&[("sequence_cycle", FILE, Some(("action", "a")), "a/to_b/to_a")])
    );
    let error = &failure.errors[0];
    assert_eq!(
        error.related,
        vec![
            (SourceFile::project(FILE), path("a/to_b")),
            (SourceFile::project(FILE), path("a/to_b/to_a")),
        ]
    );
    assert!(error.message.contains("a/to_b, a/to_b/to_a"), "{error}");
}

#[test]
fn an_action_called_from_two_sites_has_two_call_paths() {
    let actions = json!({ "w": worker(), "s": sequence(json!([{ "call": "w" }])) });
    let pipelines = json!({
        "p": pipeline(json!([
            { "call": "s", "as": "first" },
            { "call": "s", "as": "second" },
        ])),
    });
    let ir = run(definitions(actions, pipelines), vec![]).unwrap_or_else(|f| panic!("{f}"));
    let rows: Vec<String> = ir.table.rows.keys().map(ToString::to_string).collect();
    assert_eq!(rows, ["p/first", "p/first/w", "p/second", "p/second/w"]);
    for (key, row) in &ir.table.rows {
        assert_eq!(&row.path, key);
    }
    assert_eq!(
        ir.table.rows[&path("p/second/w")].entry.name,
        "s",
        "the site is written in `s`"
    );
}

#[test]
fn two_sites_of_one_name_fail_phase_3() {
    let actions = json!({
        "w": worker(),
        "s": sequence(json!([{ "call": "w" }, { "call": "w", "as": "x" }, { "call": "w" }])),
    });
    let pipelines = json!({ "p": pipeline(json!([{ "call": "w" }, { "call": "w" }])) });
    let failure = phase_3_failure(actions, pipelines);
    assert_eq!(
        summary(&failure.errors),
        expected(&[
            ("duplicate_call_path", FILE, Some(("pipeline", "p")), "p/w"),
            ("duplicate_call_path", FILE, Some(("action", "s")), "s/w"),
        ])
    );
}

#[test]
fn a_value_for_an_undeclared_parameter_fails_phase_3() {
    let actions = json!({ "w": worker() });
    let pipelines = json!({
        "p": pipeline(json!([{ "call": "w", "params": { "nope": "x" } }])),
    });
    let failure = phase_3_failure(actions, pipelines);
    assert_eq!(
        summary(&failure.errors),
        expected(&[("unknown_param", FILE, Some(("pipeline", "p")), "p/w")])
    );
}

#[test]
fn an_undeclared_param_reference_fails_phase_3() {
    let actions = json!({
        "w": worker(),
        "s": sequence(json!([{ "call": "w", "with": { "i": "$param.missing" } }])),
    });
    let pipelines = json!({
        "p": pipeline(json!([{ "call": "assign", "params": { "reason": "$param.x" } }])),
    });
    let failure = phase_3_failure(actions, pipelines);
    assert_eq!(
        summary(&failure.errors),
        expected(&[
            ("unknown_param", FILE, Some(("action", "s")), "s/w"),
            ("unknown_param", FILE, Some(("pipeline", "p")), "p/assign"),
        ])
    );
}

#[test]
fn a_non_string_value_at_a_built_in_call_fails_phase_3() {
    let pipelines = json!({
        "p": pipeline(json!([{ "call": "assign", "params": { "reason": { "x": "y" } } }])),
    });
    let failure = phase_3_failure(json!({}), pipelines);
    assert_eq!(
        summary(&failure.errors),
        expected(&[("param_form", FILE, Some(("pipeline", "p")), "p/assign")])
    );
}

#[test]
fn a_param_in_an_action_valued_position_outside_a_built_in_argument_fails_phase_3() {
    let step = json!({ "step": { "type": "action", "outputs": {} } });
    let fine = declaring(
        sequence(json!([{ "call": "check_verdict", "params": { "assessment": "$param.step" } }])),
        step.clone(),
    );
    let actions = json!({
        "w": worker(),
        "holder": declaring(sequence(json!([])), step.clone()),
        "asks": declaring(human("$param.step", "Look"), step.clone()),
        "binds": declaring(
            sequence(json!([{ "call": "w", "with": { "i": "$param.step" } }])),
            step.clone(),
        ),
        "prompts": declaring(human("approve_plan", "Look at {$param.step}"), step.clone()),
        "passes": declaring(
            sequence(json!([{ "call": "holder", "params": { "step": "$param.step" } }])),
            step.clone(),
        ),
        "strings": declaring(
            sequence(json!([{ "call": "holder", "params": { "step": "$param.name" } }])),
            json!({ "name": { "type": "string" } }),
        ),
        "fine": fine.clone(),
    });
    let failure = phase_3_failure(actions, json!({}));
    assert_eq!(
        summary(&failure.errors),
        expected(&[
            ("param_form", FILE, Some(("action", "asks")), ""),
            ("param_form", FILE, Some(("action", "binds")), "binds/w"),
            ("param_form", FILE, Some(("action", "prompts")), ""),
            (
                "param_form",
                FILE,
                Some(("action", "passes")),
                "passes/holder"
            ),
            (
                "param_form",
                FILE,
                Some(("action", "strings")),
                "strings/holder"
            ),
        ])
    );

    let actions = json!({ "w": worker(), "fine": fine });
    let pipelines = json!({
        "p": pipeline(json!([{ "call": "fine", "params": { "step": "w" } }])),
    });
    let ir = run(definitions(actions, pipelines), vec![]).unwrap_or_else(|f| panic!("{f}"));
    let verdict = &ir.table.rows[&path("p/fine/check_verdict")];
    assert_eq!(verdict.target, Target::Builtin);
    assert_eq!(
        verdict.site.params[&name("assessment")],
        ParamArg::Text(ParamValue::Value("w".to_owned()))
    );
}

#[test]
fn a_substituted_with_value_that_does_not_parse_fails_phase_3() {
    let actions = json!({
        "w": worker(),
        "s": declaring(
            sequence(json!([{ "call": "w", "with": { "i": "$param.source" } }])),
            json!({ "source": { "type": "string" } }),
        ),
    });
    let pipelines = json!({
        "p": pipeline(json!([{ "call": "s", "params": { "source": "not a binding" } }])),
    });
    let failure = phase_3_failure(actions, pipelines);
    assert_eq!(
        summary(&failure.errors),
        expected(&[("param_form", FILE, Some(("action", "s")), "p/s/w")])
    );
}

#[test]
fn cycles_finds_one_witness_per_component() {
    let edges = |node: &u32| -> Vec<(&str, u32)> {
        match node {
            1 => vec![("self", 1)],
            2 => vec![("two_three", 3)],
            3 => vec![("three_two", 2), ("three_four", 4)],
            4 => vec![("four_five", 5)],
            5 => vec![("outside", 99)],
            _ => vec![],
        }
    };
    assert_eq!(
        cycles(1..=6, edges),
        vec![vec![(1, "self")], vec![(2, "two_three"), (3, "three_two")],]
    );

    const LENGTH: u32 = 10_000;
    let chain = |node: &u32| vec![((), node + 1)];
    assert!(cycles(0..LENGTH, chain).is_empty());
    let ring = |node: &u32| vec![((), (node + 1) % LENGTH)];
    let found = cycles(0..LENGTH, ring);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].len(), LENGTH as usize);
    assert_eq!(found[0][0].0, 0);
}

#[test]
fn chain_calls_are_held_substituted_or_cut() {
    let string = json!({ "type": "string" });
    let mut s = declaring(sequence(json!([{ "call": "w" }])), json!({ "who": string }));
    s["after"] = json!([{ "call": "ask", "params": { "who": "$param.who" } }]);
    let mut w = worker();
    w["after"] = json!([{ "call": "s", "params": { "who": "approve_plan" } }]);
    let actions = json!({
        "w": w,
        "s": s,
        "ask": declaring(human("$param.who", "Look"), json!({ "who": string })),
    });
    let limited = json!({
        "issue": { "type": "Task" },
        "limit": {
            "per": "pr",
            "group": "g",
            "max": 1,
            "exceeded": [{ "call": "ask", "params": { "who": "escalation" } }],
        },
    });
    let pipelines = json!({
        "p": {
            "trigger": limited,
            "calls": [{ "call": "s", "params": { "who": "approve_design" } }],
        },
    });
    let ir = run(definitions(actions, pipelines), vec![]).unwrap_or_else(|f| panic!("{f}"));
    let who_of = |call: &ExpandedCall| match &call.action {
        Some(action) => match &action.impl_ {
            ActionImpl::Human { who, .. } => who.action.clone(),
            other => panic!("`{}` is a human action: {other:?}", call.path),
        },
        None => panic!("`{}` holds an instance", call.path),
    };

    // An action's `after` chain calling a namespace action: held, substituted.
    let row = &ir.table.rows[&path("p/s")];
    assert_eq!(row.held.len(), 1, "{:?}", row.held);
    assert_eq!(row.held[0].path, path("p/s/ask"));
    assert_eq!(row.held[0].entry.name, "s");
    assert_eq!(
        who_of(&row.held[0]),
        ParamValue::Value("approve_design".to_owned())
    );

    // A chain calling back into the enclosing `s`: held, cut.
    let inner = &ir.table.rows[&path("p/s/w")];
    assert_eq!(inner.held.len(), 1, "{:?}", inner.held);
    assert_eq!(inner.held[0].path, path("p/s/w/s"));
    assert!(matches!(inner.held[0].target, Target::Defined(_)));
    assert_eq!(inner.held[0].action, None);
    assert!(inner.held[0].held.is_empty());

    // The trigger's `limit.exceeded` chain: held under the pipeline.
    let exceeded = &ir.table.held[&name("p")];
    assert_eq!(exceeded.len(), 1, "{exceeded:?}");
    assert_eq!(exceeded[0].path, path("p/ask"));
    assert_eq!(
        who_of(&exceeded[0]),
        ParamValue::Value("escalation".to_owned())
    );
    assert_eq!(ir.table.held.len(), 1);
}

#[test]
fn calls_in_a_built_in_chain_call_s_chains_are_held_substituted_or_cut() {
    let string = json!({ "type": "string" });
    let mut seq = declaring(
        sequence(json!([{ "call": "ask", "params": { "who": "$param.who" } }])),
        json!({ "who": string }),
    );
    seq["inputs"] = json!({});
    let mut w = worker();
    w["after"] = json!([{
        "call": "publish",
        "with": { "artefact": { "template": "Done" } },
        "outcome": { "default": [{ "call": "seq", "params": { "who": "approve_plan" } }] },
    }]);
    let mut a = worker();
    a["after"] = json!([{
        "call": "publish",
        "with": { "artefact": { "template": "Again" } },
        "outcome": { "default": [{ "call": "a" }] },
    }]);
    let actions = json!({
        "w": w,
        "a": a,
        "seq": seq,
        "ask": declaring(human("$param.who", "Look"), json!({ "who": string })),
    });
    let pipelines = json!({ "p": pipeline(json!([{ "call": "w" }, { "call": "a" }])) });
    let ir = run(definitions(actions, pipelines), vec![]).unwrap_or_else(|f| panic!("{f}"));

    // A built-in hook routing to a sequence: held below the built-in, substituted.
    let row = &ir.table.rows[&path("p/w")];
    assert_eq!(row.held.len(), 1, "{:?}", row.held);
    let held = &row.held[0];
    assert_eq!(held.path, path("p/w/publish/seq"));
    assert!(held.action.is_some(), "{held:?}");
    assert_eq!(held.held.len(), 1, "{:?}", held.held);
    let ask = &held.held[0];
    assert_eq!(ask.path, path("p/w/publish/seq/ask"));
    let Some(ActionImpl::Human { who, .. }) = ask.action.as_ref().map(|a| &a.impl_) else {
        panic!("`ask` holds a human instance: {ask:?}");
    };
    assert_eq!(who.action, ParamValue::Value("approve_plan".to_owned()));

    // A built-in in `a`'s own hook calling `a` again: held, cut.
    let row = &ir.table.rows[&path("p/a")];
    assert_eq!(row.held.len(), 1, "{:?}", row.held);
    assert_eq!(row.held[0].path, path("p/a/publish/a"));
    assert_eq!(row.held[0].action, None);
    assert!(row.held[0].held.is_empty());
}

/// The place of the call at index 0 of each of `chains`, below the site `b` in the first pass.
fn place(chains: Vec<PlaceChain>) -> CallPlace {
    CallPlace {
        pass: 1,
        site: name("b"),
        steps: chains
            .into_iter()
            .map(|chain| PlaceStep { chain, index: 0 })
            .collect(),
    }
}

/// Each chain a step can name, with its JSON.
fn chain_forms() -> Vec<(PlaceChain, Value)> {
    let outcome = Outcome::parse("done").unwrap();
    vec![
        (
            PlaceChain::SiteOutcome(name("x")),
            json!({ "site_outcome": "x" }),
        ),
        (
            PlaceChain::SiteStatus(StatusKey::Failed),
            json!({ "site_status": "failed" }),
        ),
        (PlaceChain::SiteBefore, json!("site_before")),
        (
            PlaceChain::SiteAfter {
                outcome: outcome.clone(),
            },
            json!({ "site_after": { "outcome": "done" } }),
        ),
        (PlaceChain::Timeout(0), json!({ "timeout": 0 })),
        (
            PlaceChain::Exceeded {
                guarded: name("a"),
                rounds: 1,
            },
            json!({ "exceeded": { "guarded": "a", "rounds": 1 } }),
        ),
        (
            PlaceChain::ActionOutcome(name("x")),
            json!({ "action_outcome": "x" }),
        ),
        (
            PlaceChain::ActionStatus(StatusKey::CannotProceed),
            json!({ "action_status": "cannot_proceed" }),
        ),
        (PlaceChain::ActionBefore, json!("action_before")),
        (
            PlaceChain::ActionAfter { outcome },
            json!({ "action_after": { "outcome": "done" } }),
        ),
        (
            PlaceChain::Rewind { run: 1 },
            json!({ "rewind": { "run": 1 } }),
        ),
    ]
}

#[test]
fn a_call_place_has_one_json_form_per_chain() {
    let written = |place: &CallPlace| serde_json::to_string(place).unwrap();
    let root = place(Vec::new());
    assert_eq!(written(&root), r#"{"pass":1,"site":"b","steps":[]}"#);
    assert_eq!(
        serde_json::from_str::<CallPlace>(&written(&root)).unwrap(),
        root
    );
    for (chain, form) in chain_forms() {
        let place = place(vec![chain]);
        assert_eq!(
            written(&place),
            format!(r#"{{"pass":1,"site":"b","steps":[{{"chain":{form},"index":0}}]}}"#)
        );
        assert_eq!(
            serde_json::from_str::<CallPlace>(&written(&place)).unwrap(),
            place
        );
    }
    let reordered = r#"{ "steps": [], "site": "b", "pass": 1 }"#;
    assert_eq!(serde_json::from_str::<CallPlace>(reordered).unwrap(), root);
}

#[test]
fn a_call_place_in_another_form_is_refused() {
    let step = json!({ "chain": "site_before", "index": 0 });
    let after = json!({ "chain": { "site_after": { "outcome": "done" } }, "index": 0 });
    let place = |step: Value| json!({ "pass": 1, "site": "b", "steps": [step] });
    for valid in [&step, &after] {
        serde_json::from_value::<CallPlace>(place(valid.clone())).unwrap();
    }
    let refused = [
        json!([1, "b", []]),
        json!({ "pass": 1, "site": "b", "steps": [], "extra": 1 }),
        json!({ "site": "b", "steps": [] }),
        json!({ "pass": 1, "steps": [] }),
        json!({ "pass": 1, "site": "b" }),
        place(json!(["site_before", 0])),
        place(json!({ "chain": "site_before", "index": 0, "extra": 1 })),
        place(json!({ "chain": "site_before" })),
        place(json!({ "index": 0 })),
        place(json!({ "chain": { "site_before": null }, "index": 0 })),
        place(json!({ "chain": { "site_after": ["done"] }, "index": 0 })),
        place(json!({ "chain": { "site_after": {} }, "index": 0 })),
        place(json!({ "chain": { "exceeded": ["a", 0] }, "index": 0 })),
        place(json!({ "chain": { "rewind": { "run": 1, "extra": 1 } }, "index": 0 })),
        place(json!({ "chain": "limit", "index": 0 })),
    ];
    for value in refused {
        assert!(
            serde_json::from_value::<CallPlace>(value.clone()).is_err(),
            "{value}"
        );
    }
}

/// Read from text, since a `Value` holds no repeated key.
#[test]
fn a_call_place_with_a_repeated_key_is_refused() {
    let place =
        |pass: &str, step: &str| format!(r#"{{{pass},"site":"b","steps":[{{"chain":{step}}}]}}"#);
    let (pass, step) = (r#""pass":1"#, r#"{"rewind":{"run":1}},"index":0"#);
    serde_json::from_str::<CallPlace>(&place(pass, step)).unwrap();
    for text in [
        place(r#""pass":2,"pass":1"#, step),
        place(r#""pass":1,"pass":1"#, step),
        place(pass, r#"{"rewind":{"run":1}},"index":4,"index":0"#),
        place(pass, r#"{"rewind":{"run":2,"run":1}},"index":0"#),
        place(pass, r#"{"rewind":{"run":2},"rewind":{"run":1}},"index":0"#),
    ] {
        let error = serde_json::from_str::<CallPlace>(&text).expect_err(&text);
        assert!(error.to_string().contains("is repeated"), "{text}: {error}");
    }
}

#[test]
fn same_call_leaves_out_the_pass_and_an_after_step_s_outcome_only() {
    let after = |text: &str| Outcome::parse(text).unwrap();
    let hooks = |text: &str| {
        place(vec![
            PlaceChain::SiteAfter {
                outcome: after(text),
            },
            PlaceChain::ActionAfter {
                outcome: after(text),
            },
        ])
    };
    let mut later = hooks("again");
    later.pass = 2;
    assert_ne!(hooks("done"), later);
    assert!(hooks("done").same_call(&later));

    let differ = |a: &CallPlace, b: &CallPlace| assert!(!a.same_call(b), "{a:?} and {b:?}");
    let chains: Vec<CallPlace> = chain_forms()
        .into_iter()
        .map(|(chain, _)| place(vec![chain]))
        .collect();
    for (i, a) in chains.iter().enumerate() {
        for (j, b) in chains.iter().enumerate() {
            assert_eq!(a.same_call(b), i == j, "{a:?} and {b:?}");
        }
    }
    let root = place(Vec::new());
    let mut other_site = root.clone();
    other_site.site = name("c");
    differ(&root, &other_site);
    differ(&root, &chains[0]);
    let mut other_index = chains[0].clone();
    other_index.steps[0].index = 1;
    differ(&chains[0], &other_index);
    differ(
        &place(vec![PlaceChain::Rewind { run: 1 }]),
        &place(vec![PlaceChain::Rewind { run: 2 }]),
    );
    differ(
        &place(vec![PlaceChain::Exceeded {
            guarded: name("a"),
            rounds: 0,
        }]),
        &place(vec![PlaceChain::Exceeded {
            guarded: name("a"),
            rounds: 1,
        }]),
    );
}

#[test]
fn a_place_that_leads_to_no_call_is_an_error() {
    let mut a = worker();
    a["outcomes"] = json!(["done", "again"]);
    let document = json!({
        "version": 1,
        "agents": { "g": {} },
        "actions": { "a": a, "fix": worker() },
        "pipelines": { "p": {
            "trigger": trigger(),
            "state": "implementing",
            "calls": [
                { "call": "a", "rounds": [{ "from": "b", "max": 1, "exceeded": ["fix", "stop"] }] },
                { "call": "a", "as": "b", "outcome": { "again": ["fix", { "restart": "a" }] } },
            ],
        } },
    });
    let input = LoadInput {
        project: project(vec![(FILE, document)], &[]),
        packs: vec![],
    };
    let mut program = compile(input, &LoadContext::default()).unwrap_or_else(|e| panic!("{e:#?}"));
    let root = program.root_frame(&name("p")).unwrap();
    assert_eq!(program.root_frame(&name("q")), None);
    let again = || PlaceChain::SiteOutcome(name("again"));
    let exceeded = |guarded: &str, rounds| PlaceChain::Exceeded {
        guarded: name(guarded),
        rounds,
    };
    let found = program
        .resolve_place(&root, &place(vec![exceeded("a", 0)]))
        .unwrap();
    assert_eq!(found.path, path("p/a/fix"));

    let mut nowhere = root.clone();
    nowhere.path = path("p/a");
    let error = |key, place: &CallPlace| program.resolve_place(key, place).unwrap_err();
    assert_eq!(error(&nowhere, &place(vec![])), PlaceError::UnknownFrame);
    let mut other_site = place(vec![]);
    other_site.site = name("c");
    assert_eq!(
        error(&root, &other_site),
        PlaceError::UnknownSite(name("c"))
    );

    let mut control = place(vec![again()]);
    control.steps[0].index = 1;
    let mut past_the_end = control.clone();
    past_the_end.steps[0].index = 2;
    let mut wrong_from = place(vec![exceeded("a", 0)]);
    wrong_from.site = name("a");
    let mut past_a_default_rewind = place(vec![PlaceChain::Rewind { run: 1 }]);
    past_a_default_rewind.steps[0].index = 1;
    for first in [
        control,
        past_the_end,
        wrong_from,
        place(vec![PlaceChain::SiteOutcome(name("done"))]),
        past_a_default_rewind,
        place(vec![exceeded("c", 0)]),
        place(vec![exceeded("a", 1)]),
    ] {
        assert_eq!(
            error(&root, &first),
            PlaceError::UnknownStep(0),
            "{first:?}"
        );
    }
    let second = place(vec![again(), PlaceChain::SiteBefore]);
    assert_eq!(error(&root, &second), PlaceError::UnknownStep(1));
    let below_a_default_rewind = place(vec![PlaceChain::Rewind { run: 1 }, again()]);
    assert_eq!(
        error(&root, &below_a_default_rewind),
        PlaceError::UnknownStep(0)
    );

    program.calls.remove(&path("p/b/fix"));
    assert_eq!(
        program.resolve_place(&root, &place(vec![again()])),
        Err(PlaceError::NoOccurrence(path("p/b/fix")))
    );
}

#[test]
fn a_default_rewind_place_leads_to_its_built_in() {
    let mut undone = worker();
    undone["rewind"] = json!([{ "call": "fix" }]);
    let document = json!({
        "version": 1,
        "agents": { "g": {} },
        "actions": { "undone": undone, "fix": worker() },
        "pipelines": { "p": {
            "trigger": trigger(),
            "state": "implementing",
            "calls": [
                { "call": "open_draft_pr", "as": "b", "with": { "body": { "template": "A change" } } },
                { "call": "undone" },
            ],
        } },
    });
    let input = LoadInput {
        project: project(vec![(FILE, document)], &[]),
        packs: vec![],
    };
    let program = compile(input, &LoadContext::default()).unwrap_or_else(|e| panic!("{e:#?}"));
    let root = program.root_frame(&name("p")).unwrap();
    let rewind = |site: &str, run: u32, index: usize| CallPlace {
        pass: 1,
        site: name(site),
        steps: vec![PlaceStep {
            chain: PlaceChain::Rewind { run },
            index,
        }],
    };

    // The built-in's default rewind, in whatever run, leads to the built-in itself.
    for run in [1, 2] {
        let found = program.resolve_place(&root, &rewind("b", run, 0)).unwrap();
        assert_eq!(found.path, path("p/b"));
        assert!(found.occurrence.action.is_none());
        assert_eq!(found.site.call, name("open_draft_pr"));
    }
    // A default rewind has one entry only.
    assert_eq!(
        program.resolve_place(&root, &rewind("b", 1, 1)),
        Err(PlaceError::UnknownStep(0))
    );
    // An action with a `rewind` chain leads to the chain's entry, and past its end nowhere.
    let entry = program
        .resolve_place(&root, &rewind("undone", 1, 0))
        .unwrap();
    assert_eq!(entry.path, path("p/undone/fix"));
    assert_eq!(
        program.resolve_place(&root, &rewind("undone", 1, 1)),
        Err(PlaceError::UnknownStep(0))
    );
}
