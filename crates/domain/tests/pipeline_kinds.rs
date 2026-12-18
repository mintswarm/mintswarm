//! Custom kinds in the pipeline loader: the pinned schema's compile and validation, phase 2's
//! kind schema checks, phase 4's outcome-field, evidence and approves rules, and the compiled program's
//! kind check for every output.

#![cfg(test)]

use std::collections::BTreeMap;

use mintswarm_domain::artefact::ArtefactKind;
use mintswarm_domain::digest::sha256_hex;
use mintswarm_domain::pipeline::load::{
    DataMessage, DocumentSet, EntryCategory, EntryRef, FrontmatterCheck, KindCheck, LoadContext,
    LoadError, LoadErrorCode, LoadInput, Origin, PackInput, Phase, Sha256, SourceFile, compile,
    load,
};
use mintswarm_domain::pipeline::{
    ActionImpl, CallPath, Name, Outcome, PackName, PackWord, PinnedSchema, SchemaReference, SemVer,
};
use serde_json::{Value, json};

const FILE: &str = "pipelines/a.yaml";

fn no_path() -> CallPath {
    CallPath(Vec::new())
}

fn kind(name: &str) -> Option<EntryRef> {
    Some(EntryRef::new(EntryCategory::Kind, name))
}

fn action(name: &str) -> Option<EntryRef> {
    Some(EntryRef::new(EntryCategory::Action, name))
}

/// The project document [`FILE`]: the agent `g`, the custom kinds `kinds` and `actions`, with
/// the import of `@acme/lib` when `import` is set.
fn document(kinds: Value, actions: Value, import: bool) -> Value {
    let mut document = json!({
        "version": 1,
        "agents": { "g": {} },
        "artefacts": kinds,
        "actions": actions,
    });
    if import {
        document["imports"] = json!([{
            "pack": "@acme/lib", "from": "https://example.com/lib", "tag": "lib/v1.0.0",
        }]);
    }
    document
}

/// `files` as a listing, each with the sha256 of its bytes, and as contents.
fn files(files: &[(&str, &[u8])]) -> (BTreeMap<String, String>, BTreeMap<String, Vec<u8>>) {
    let listing = files
        .iter()
        .map(|(path, bytes)| ((*path).to_owned(), sha256_hex(bytes)))
        .collect();
    let contents = files
        .iter()
        .map(|(path, bytes)| ((*path).to_owned(), bytes.to_vec()))
        .collect();
    (listing, contents)
}

/// The project of `document` at [`FILE`], listing and holding `extra`.
fn project(document: Value, extra: &[(&str, &[u8])]) -> DocumentSet {
    let (mut listing, contents) = files(extra);
    listing.insert(FILE.to_owned(), sha256_hex(FILE.as_bytes()));
    DocumentSet {
        documents: vec![(FILE.to_owned(), document)],
        listing,
        contents,
    }
}

/// The pack `@acme/lib` at 1.0.0 with `document` as `definitions.yaml`, listing and holding
/// `extra`.
fn lib(document: Value, extra: &[(&str, &[u8])]) -> PackInput {
    let (mut listing, contents) = files(extra);
    for path in ["pack.yaml", "definitions.yaml"] {
        listing.insert(path.to_owned(), sha256_hex(path.as_bytes()));
    }
    PackInput {
        owner: PackWord::parse("acme").unwrap(),
        manifest: json!({
            "name": "lib", "version": "1.0.0", "format": 1, "documents": ["definitions.yaml"],
        }),
        documents: vec![("definitions.yaml".to_owned(), document)],
        listing,
        contents,
    }
}

fn lib_file(path: &str) -> SourceFile {
    SourceFile {
        origin: Origin::Pack {
            name: PackName::parse("@acme/lib").unwrap(),
            version: SemVer::parse("1.0.0").unwrap(),
        },
        path: path.to_owned(),
    }
}

/// The context of every load here: the tracker action `approve_pr`, which human actions name.
fn context() -> LoadContext {
    LoadContext::default().with_tracker_actions(["approve_pr"])
}

/// The errors of loading `input`, which must stop in `phase`.
fn errors(input: LoadInput, phase: Phase) -> Vec<LoadError> {
    let failure = load(input, &context()).expect_err("the load fails");
    assert_eq!(failure.phase, phase, "{failure}");
    failure.errors
}

/// An error as its code, file, entry, call path, related places and reference.
type Class = (
    LoadErrorCode,
    SourceFile,
    Option<EntryRef>,
    CallPath,
    Vec<(SourceFile, CallPath)>,
    Option<SchemaReference>,
);

/// Each error's [`Class`], sorted.
fn classes(errors: &[LoadError]) -> Vec<Class> {
    let mut classes: Vec<Class> = errors
        .iter()
        .map(|error| {
            (
                error.code,
                error.file.clone(),
                error.entry.clone(),
                error.call_path.clone(),
                error.related.clone(),
                error.reference.clone(),
            )
        })
        .collect();
    classes.sort_by_key(|class| format!("{class:?}"));
    classes
}

/// An error of `code` on the schema `schema` of the kind `name`, defined in `defining`.
fn schema_error(
    code: LoadErrorCode,
    schema: SourceFile,
    name: &str,
    defining: SourceFile,
) -> Class {
    (
        code,
        schema,
        kind(name),
        no_path(),
        vec![(defining, no_path())],
        None,
    )
}

/// A project kind `note` whose schema is `schemas/note.json` with `bytes`.
fn project_schema(bytes: &[u8]) -> LoadInput {
    let kinds = json!({ "note": { "frontmatter": { "schema": "schemas/note.json" } } });
    LoadInput {
        project: project(
            document(kinds, json!({}), false),
            &[("schemas/note.json", bytes)],
        ),
        packs: Vec::new(),
    }
}

/// A pack kind `note` of `@acme/lib` whose schema is its `kinds/note.json` with `bytes`.
fn pack_schema(bytes: &[u8]) -> LoadInput {
    let pack = json!({
        "version": 1,
        "artefacts": { "note": { "frontmatter": { "schema": "kinds/note.json" } } },
    });
    LoadInput {
        project: project(document(json!({}), json!({}), true), &[]),
        packs: vec![lib(pack, &[("kinds/note.json", bytes)])],
    }
}

#[test]
fn an_invalid_schema_fails_naming_the_schema_file() {
    let invalid: [&[u8]; 3] = [
        b"{ not json",
        br##"{ "type": 12 }"##,
        br##"{ "$schema": "http://json-schema.org/draft-07/schema#", "type": "object" }"##,
    ];
    for bytes in invalid {
        let text = String::from_utf8_lossy(bytes);
        assert_eq!(
            classes(&errors(project_schema(bytes), Phase::RESOLVE)),
            vec![schema_error(
                LoadErrorCode::InvalidSchema,
                SourceFile::project("schemas/note.json"),
                "note",
                SourceFile::project(FILE),
            )],
            "{text}"
        );
        assert_eq!(
            classes(&errors(pack_schema(bytes), Phase::RESOLVE)),
            vec![schema_error(
                LoadErrorCode::InvalidSchema,
                lib_file("kinds/note.json"),
                "note",
                lib_file("definitions.yaml"),
            )],
            "{text}"
        );
    }
}

#[test]
fn a_build_failure_is_an_invalid_schema() {
    let bytes = br##"{
        "$ref": "#/definitions/x",
        "definitions": { "x": { "$ref": "https://example.com/a.json" } }
    }"##;
    assert_eq!(
        classes(&errors(project_schema(bytes), Phase::RESOLVE)),
        vec![schema_error(
            LoadErrorCode::InvalidSchema,
            SourceFile::project("schemas/note.json"),
            "note",
            SourceFile::project(FILE),
        )]
    );
}

#[test]
fn a_digest_mismatch_names_the_schema_file() {
    let mut input = project_schema(br##"{ "type": "object" }"##);
    input
        .project
        .listing
        .insert("schemas/note.json".to_owned(), sha256_hex(b"other bytes"));
    assert_eq!(
        classes(&errors(input, Phase::RESOLVE)),
        vec![schema_error(
            LoadErrorCode::DigestMismatch,
            SourceFile::project("schemas/note.json"),
            "note",
            SourceFile::project(FILE),
        )]
    );
}

#[test]
fn an_external_reference_fails_once_per_reference() {
    let bytes = br##"{
        "properties": {
            "a": { "$ref": "https://example.com/a.json" },
            "b": { "$ref": "other.json#/x" },
            "c": { "items": { "$ref": "file:///etc/hosts" } },
            "d": { "$dynamicRef": "https://example.com/m" },
            "e": { "$ref": "#/$defs/e" }
        },
        "$defs": { "e": { "type": "string" } }
    }"##;
    let found = errors(project_schema(bytes), Phase::RESOLVE);
    let mut references: Vec<SchemaReference> = Vec::new();
    for error in &found {
        assert_eq!(error.code, LoadErrorCode::ExternalRef);
        assert_eq!(error.file, SourceFile::project("schemas/note.json"));
        assert_eq!(error.entry, kind("note"));
        assert_eq!(error.related, vec![(SourceFile::project(FILE), no_path())]);
        references.extend(error.reference.clone());
    }
    references.sort();
    assert_eq!(
        references,
        vec![
            SchemaReference::new("/properties/a/$ref", "https://example.com/a.json"),
            SchemaReference::new("/properties/b/$ref", "other.json#/x"),
            SchemaReference::new("/properties/c/items/$ref", "file:///etc/hosts"),
            SchemaReference::new("/properties/d/$dynamicRef", "https://example.com/m"),
        ]
    );
    assert_eq!(found.len(), 4);
}

#[test]
fn a_ref_held_as_data_is_not_a_reference() {
    let bytes = br##"{
        "properties": { "$ref": { "type": "string" } },
        "enum": [{ "$ref": "https://example.com/a.json" }]
    }"##;
    let ir = load(project_schema(bytes), &context()).unwrap_or_else(|failure| panic!("{failure}"));
    assert!(
        ir.schemas
            .contains_key(&mintswarm_domain::pipeline::Name::parse("note").unwrap())
    );
}

#[test]
fn a_missing_schema_file_fails_naming_the_file_and_the_kind() {
    let kinds = json!({
        "local": { "frontmatter": { "schema": "schemas/gone.json" } },
        "packed": { "frontmatter": { "schema": "@acme/lib/kinds/gone.json" } },
    });
    let input = LoadInput {
        project: project(document(kinds, json!({}), true), &[]),
        packs: vec![lib(json!({ "version": 1 }), &[])],
    };
    let missing = |name: &str, file: SourceFile| {
        (
            LoadErrorCode::MissingFile,
            SourceFile::project(FILE),
            kind(name),
            no_path(),
            vec![(file, no_path())],
            None,
        )
    };
    let mut expected = vec![
        missing("local", SourceFile::project("schemas/gone.json")),
        missing("packed", lib_file("kinds/gone.json")),
    ];
    expected.sort_by_key(|class| format!("{class:?}"));
    assert_eq!(classes(&errors(input, Phase::RESOLVE)), expected);

    let mut unheld = project_schema(br##"{ "type": "object" }"##);
    unheld.project.contents.clear();
    assert_eq!(
        classes(&errors(unheld, Phase::RESOLVE)),
        vec![missing("note", SourceFile::project("schemas/note.json"))]
    );
}

/// The merge triage schema: a verdict of `clean` or `investigate`, and a list of points.
const MERGE_TRIAGE_SCHEMA: &str = r##"{
  "$schema": "https://json-schema.org/draft/2020-12/schema",
  "type": "object",
  "required": ["verdict", "points"],
  "properties": {
    "verdict": { "enum": ["clean", "investigate"] },
    "points": { "type": "array", "items": { "$ref": "#/$defs/point" } }
  },
  "$defs": {
    "point": {
      "type": "object",
      "required": ["id", "summary"],
      "properties": { "id": { "type": "string" }, "summary": { "type": "string" } }
    }
  }
}"##;

#[test]
fn a_pinned_schema_accepts_a_match_and_refuses_a_mismatch() {
    let schema =
        PinnedSchema::compile(MERGE_TRIAGE_SCHEMA.as_bytes()).expect("the schema compiles");
    assert_eq!(
        schema.validate(&json!({ "verdict": "clean", "points": [] })),
        Ok(())
    );
    for refused in [
        json!({ "verdict": "maybe", "points": [] }),
        json!({ "points": [] }),
        json!({ "verdict": "clean", "points": [{ "id": 1 }] }),
    ] {
        let violations = schema.validate(&refused).expect_err("the value is refused");
        assert!(!violations.is_empty(), "{refused}");
    }
}

/// A schema whose root gives `verdict` the enum `clean`, `investigate`.
const VERDICT_SCHEMA: &[u8] = br##"{
    "type": "object",
    "properties": { "verdict": { "enum": ["clean", "investigate"] } }
}"##;

/// The kind `triage`, its outcome field `verdict` checked by [`VERDICT_SCHEMA`] at
/// `schemas/triage.json`, beside `kinds`, with `actions`.
fn outcome_input(kinds: Value, actions: Value) -> LoadInput {
    let mut all = json!({
        "triage": {
            "frontmatter": { "schema": "schemas/triage.json" },
            "outcome": "verdict",
        },
    });
    for (name, value) in kinds.as_object().into_iter().flatten() {
        all[name] = value.clone();
    }
    LoadInput {
        project: project(
            document(all, actions, false),
            &[
                ("schemas/triage.json", VERDICT_SCHEMA),
                ("schemas/other.json", VERDICT_SCHEMA),
            ],
        ),
        packs: Vec::new(),
    }
}

/// The errors of [`outcome_input`], which must stop in phase 4, as their [`Class`]es.
fn phase_4(kinds: Value, actions: Value) -> Vec<Class> {
    classes(&errors(outcome_input(kinds, actions), Phase::TYPECHECK))
}

/// `outcome_input` of `kinds` and `actions`, which must load.
fn loads(kinds: Value, actions: Value) {
    load(outcome_input(kinds, actions), &context()).unwrap_or_else(|failure| panic!("{failure}"));
}

/// An error of `code` on the action `name` of [`FILE`], with `related` places.
fn on_action(code: LoadErrorCode, name: &str, related: Vec<(SourceFile, CallPath)>) -> Class {
    (
        code,
        SourceFile::project(FILE),
        action(name),
        no_path(),
        related,
        None,
    )
}

fn agent(outputs: Value, outcomes: Value) -> Value {
    json!({ "impl": { "kind": "agent", "agent": "g" }, "outputs": outputs, "outcomes": outcomes })
}

#[test]
fn an_outcome_field_without_an_enum_fails() {
    let no_enum = br##"{ "properties": { "verdict": { "type": "string" } } }"##;
    let numbers = br##"{ "properties": { "verdict": { "enum": [1, 2] } } }"##;
    for bytes in [&no_enum[..], &numbers[..]] {
        let mut input = outcome_input(json!({}), json!({}));
        input
            .project
            .listing
            .insert("schemas/triage.json".to_owned(), sha256_hex(bytes));
        input
            .project
            .contents
            .insert("schemas/triage.json".to_owned(), bytes.to_vec());
        assert_eq!(
            classes(&errors(input, Phase::TYPECHECK)),
            vec![schema_error(
                LoadErrorCode::OutcomeEnum,
                SourceFile::project("schemas/triage.json"),
                "triage",
                SourceFile::project(FILE),
            )]
        );
    }
    let builtin = json!({
        "planned": { "frontmatter": { "builtin": "plan_data" }, "outcome": "verdict" },
        "bare": { "outcome": "verdict" },
    });
    let on_kind = |name: &str| {
        (
            LoadErrorCode::OutcomeEnum,
            SourceFile::project(FILE),
            kind(name),
            no_path(),
            vec![],
            None,
        )
    };
    assert_eq!(
        phase_4(builtin, json!({})),
        vec![on_kind("bare"), on_kind("planned")]
    );
}

#[test]
fn an_enum_value_an_outputting_action_lacks_fails() {
    let actions = json!({
        "partial": agent(json!({ "triage": "triage" }), json!(["clean"])),
        "whole": agent(json!({ "triage": "triage" }), json!(["clean", "investigate"])),
        "run": {
            "impl": { "kind": "command", "argv": ["true"], "exit_codes": { "0": "clean" } },
            "outputs": { "triage": "triage" },
        },
        "wrapped": {
            "impl": { "kind": "sequence", "calls": [{ "call": "whole" }] },
            "outputs": { "triage": { "kind": "triage", "from": "whole:triage" } },
        },
        "ask": {
            "impl": { "kind": "human", "who": { "action": "approve_pr" }, "prompt": "Triage" },
            "outputs": { "triage": "triage" },
            "outcomes": ["clean"],
        },
        "asked": {
            "impl": { "kind": "human", "who": { "action": "approve_pr" }, "prompt": "Triage" },
            "outputs": { "triage": "triage" },
            "outcomes": ["clean", "investigate"],
        },
    });
    let schema = vec![(SourceFile::project("schemas/triage.json"), no_path())];
    assert_eq!(
        phase_4(json!({}), actions),
        vec![
            on_action(LoadErrorCode::UndeclaredOutcome, "ask", schema.clone()),
            on_action(LoadErrorCode::UndeclaredOutcome, "partial", schema.clone()),
            on_action(LoadErrorCode::UndeclaredOutcome, "run", schema),
        ]
    );
}

#[test]
fn two_required_outcome_outputs_fail() {
    let other = json!({
        "other": { "frontmatter": { "schema": "schemas/other.json" }, "outcome": "verdict" },
    });
    let both = json!(["clean", "investigate"]);
    let plain = json!({ "two": agent(json!({ "a": "triage", "b": "other" }), both.clone()) });
    assert_eq!(
        phase_4(other.clone(), plain),
        vec![on_action(LoadErrorCode::OutcomeOutputs, "two", vec![])]
    );
    let when = json!({
        "two": {
            "impl": { "kind": "agent", "agent": "g" },
            "inputs": { "x": { "kind": "triage", "optional": true } },
            "outputs": { "a": "triage", "b": { "kind": "other", "required_when": "x" } },
            "outcomes": both,
        },
    });
    assert_eq!(
        phase_4(other.clone(), when),
        vec![on_action(LoadErrorCode::OutcomeOutputs, "two", vec![])]
    );
    let optional = json!({ "two": agent(json!({ "a": "triage", "b": { "kind": "other", "optional": true } }), both) });
    loads(other, optional);
}

#[test]
fn an_output_of_a_provided_kind_fails() {
    let actions = json!({ "diff": agent(json!({ "d": "pr_diff" }), json!([])) });
    assert_eq!(
        phase_4(json!({}), actions),
        vec![on_action(LoadErrorCode::ProvidedOutput, "diff", vec![])]
    );
}

#[test]
fn an_evidence_declaration_names_a_bound_subject_and_declared_outcomes() {
    let judge = |subject: Value, pass: Value| {
        json!({
            "impl": { "kind": "agent", "agent": "g" },
            "inputs": {
                "issue": "issue",
                "subject": { "kind": ["plan", "pr_diff", "pr_delta"] },
                "findings": "review_result",
            },
            "outcomes": ["ok", "bad"],
            "evidence": { "subject": subject, "pass": pass },
        })
    };
    let kinds = json!({ "plan": {} });
    let actions = json!({
        "unknown_input": judge(json!("nonesuch"), json!(["ok"])),
        "unknown_provider": judge(json!({ "provided": "nonesuch" }), json!(["ok"])),
        "issue_input": judge(json!("issue"), json!(["ok"])),
        "delta_provider": judge(json!({ "provided": "pr_delta" }), json!(["ok"])),
        "previous": judge(
            json!({ "provided": "previous_run", "ref": "implementation/plan:plan" }),
            json!(["ok"]),
        ),
        "undeclared": judge(json!("subject"), json!(["ok", "maybe"])),
        "mixed_input": judge(json!("subject"), json!(["ok"])),
        "findings_input": judge(json!("findings"), json!(["bad"])),
        "diff_provider": judge(json!({ "provided": "pr_diff" }), json!(["ok"])),
        "comment_provider": judge(json!({ "provided": "comment" }), json!(["ok"])),
    });
    let mut expected = vec![
        on_action(LoadErrorCode::EvidenceSubject, "unknown_input", vec![]),
        on_action(LoadErrorCode::EvidenceSubject, "unknown_provider", vec![]),
        on_action(LoadErrorCode::EvidenceKind, "issue_input", vec![]),
        on_action(LoadErrorCode::EvidenceKind, "delta_provider", vec![]),
        on_action(LoadErrorCode::EvidenceKind, "previous", vec![]),
        on_action(LoadErrorCode::EvidenceOutcome, "undeclared", vec![]),
    ];
    expected.sort_by_key(|class| format!("{class:?}"));
    assert_eq!(phase_4(kinds, actions), expected);
}

/// An uncalled human action with `outcomes` and `approves`.
fn approving(outcomes: Value, approves: Value) -> Value {
    json!({
        "impl": {
            "kind": "human",
            "who": { "action": "approve_pr" },
            "prompt": "Approve?",
            "approves": approves,
        },
        "outcomes": outcomes,
    })
}

#[test]
fn approving_outcomes_reach_the_compiled_program() {
    let mut keyed = approving(json!([]), json!(["approve"]));
    keyed["outcomes"] = json!(["approve"]);
    keyed["outcome"] = json!({ "change": [] });
    let actions = json!({
        "ask": approving(json!(["approve", "change"]), json!(["approve"])),
        "keyed": keyed,
    });
    let input = LoadInput {
        project: project(document(json!({}), actions, false), &[]),
        packs: Vec::new(),
    };
    let program = compile(input, &context()).unwrap_or_else(|e| panic!("{e:#?}"));
    for action in ["ask", "keyed"] {
        let ActionImpl::Human { approves, .. } = &program.actions[&name(action)].impl_ else {
            panic!("{action} is not a human action");
        };
        assert_eq!(
            approves,
            &vec![Outcome::parse("approve").unwrap()],
            "{action}"
        );
    }
}

#[test]
fn an_approves_entry_the_action_lacks_fails() {
    let actions = json!({
        "ask": approving(json!(["approve", "change"]), json!(["approve", "aprove"])),
    });
    let failed = errors(outcome_input(json!({}), actions), Phase::TYPECHECK);
    assert_eq!(
        classes(&failed),
        vec![on_action(LoadErrorCode::ApprovesOutcome, "ask", vec![])]
    );
    assert!(
        failed[0].message.contains("aprove"),
        "{}",
        failed[0].message
    );

    let only = json!({ "ask": approving(json!(["approve"]), json!(["aprove"])) });
    assert_eq!(
        phase_4(json!({}), only),
        vec![on_action(LoadErrorCode::ApprovesOutcome, "ask", vec![])]
    );
}

#[test]
fn an_action_whose_every_outcome_approves_fails() {
    let actions = json!({
        "one": approving(json!(["approve"]), json!(["approve"])),
        "both": approving(json!(["approve", "merge"]), json!(["merge", "approve"])),
        "none": approving(json!([]), json!(["done"])),
    });
    assert_eq!(
        phase_4(json!({}), actions),
        vec![
            on_action(LoadErrorCode::ApprovesAll, "both", vec![]),
            on_action(LoadErrorCode::ApprovesAll, "none", vec![]),
            on_action(LoadErrorCode::ApprovesAll, "one", vec![]),
        ]
    );
}

fn name(text: &str) -> Name {
    Name::parse(text).unwrap()
}

#[test]
fn every_output_has_a_kind_check() {
    let schema = br##"{ "type": "object" }"##;
    let template = b"# {title}\n";
    let kinds = json!({
        "note": {
            "frontmatter": { "schema": "schemas/note.json" },
            "template": "templates/note.md",
        },
        "planned": { "frontmatter": { "builtin": "plan_data" } },
        "bare": {},
    });
    let actions = json!({
        "write": agent(
            json!({ "n": "note", "p": "planned", "b": "bare", "v": "verdict" }),
            json!([]),
        ),
        "idle": agent(json!({}), json!([])),
    });
    let mut document = document(kinds, actions, false);
    document["pipelines"] = json!({
        "p": {
            "trigger": { "issue": { "type": "Task" } },
            "state": "implementing",
            "calls": [{ "call": "write" }, { "call": "merge_work_branch" }],
        },
    });
    let input = LoadInput {
        project: project(
            document,
            &[
                ("schemas/note.json", schema),
                ("templates/note.md", template),
            ],
        ),
        packs: Vec::new(),
    };
    let program = compile(input, &context()).unwrap_or_else(|e| panic!("{e:#?}"));

    let pairs: Vec<(String, String)> = program
        .outputs
        .iter()
        .flat_map(|(action, outputs)| {
            outputs
                .keys()
                .map(move |output| (action.to_string(), output.to_string()))
        })
        .collect();
    let expected: Vec<(String, String)> = [
        ("merge_work_branch", "conflicts"),
        ("write", "b"),
        ("write", "n"),
        ("write", "p"),
        ("write", "v"),
    ]
    .map(|(a, o)| (a.to_owned(), o.to_owned()))
    .into();
    assert_eq!(pairs, expected);

    let write = &program.outputs[&name("write")];
    assert_eq!(
        write[&name("n")],
        KindCheck::Custom {
            frontmatter: FrontmatterCheck::Schema(Sha256(sha256_hex(schema))),
            template: Some(Sha256(sha256_hex(template))),
            outcome: None,
        }
    );
    let message = ArtefactKind::PlanData.data_message().unwrap().to_owned();
    assert_eq!(
        write[&name("p")],
        KindCheck::Custom {
            frontmatter: FrontmatterCheck::Builtin(DataMessage(message)),
            template: None,
            outcome: None,
        }
    );
    assert_eq!(
        write[&name("b")],
        KindCheck::Custom {
            frontmatter: FrontmatterCheck::Empty,
            template: None,
            outcome: None,
        }
    );
    assert_eq!(write[&name("v")], KindCheck::Builtin(ArtefactKind::Verdict));
    assert_eq!(
        program.outputs[&name("merge_work_branch")][&name("conflicts")],
        KindCheck::Builtin(ArtefactKind::Refusal)
    );
}
