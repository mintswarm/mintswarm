//! The root document, pipelines, triggers, import entries and `pack.yaml`: the document's
//! samples, unknown keys at each position, the malformed forms at each document-level
//! discriminated position, and the hand-written schemas branch by branch.

use std::collections::BTreeMap;

use schemars::JsonSchema;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::pipeline::{
    Actions, Author, Authors, CancelOn, Chain, ChainEntry, CheckAction, CommentEvent, CommentKind,
    CommentPr, CommentSubject, CommentTrigger, ConcurrencyPer, Document, Import, IssueTrigger,
    Limit, Name, Outcome, OutcomeMap, PackManifest, PackName, PackPath, PackUrl, PackWord, PrEvent,
    PrEventClass, PrSource, PrState, PrTrigger, SemVer, Sender, Tag, Trigger, TriggerOn, Trust,
};

fn read<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

fn refused<T: DeserializeOwned + std::fmt::Debug>(value: Value) {
    let result = serde_json::from_value::<T>(value.clone());
    assert!(result.is_err(), "{value} was accepted as {result:?}");
}

fn name(text: &str) -> Name {
    Name::parse(text).unwrap()
}

/// `value` with `key: true` added to the object at `at`, a path of object keys.
fn with_unknown(mut value: Value, at: &[&str]) -> Value {
    let mut cursor = &mut value;
    for key in at {
        cursor = cursor.get_mut(*key).unwrap();
    }
    cursor
        .as_object_mut()
        .unwrap()
        .insert("unknown".into(), json!(true));
    value
}

fn issue_trigger() -> Value {
    json!({ "issue": { "type": "Task", "labels": ["mintswarm"], "trust": "trusted" } })
}

fn comment_issue_trigger() -> Value {
    json!({
        "comment": {
            "issue": { "type": "Design", "labels": ["mintswarm"] },
            "kind": "review",
            "author": { "action": "approve_design" },
        },
        "concurrency": { "per": "work_item" },
    })
}

fn comment_pr_trigger() -> Value {
    json!({
        "comment": {
            "pr": { "source": "fork", "base": "master", "state": "closed", "labels": ["cla-signed"] },
            "kind": { "command": "reopen" },
            "events": ["created", "edited"],
            "author": ["pr_author", { "action": "merge" }],
        },
        "concurrency": { "per": "pr", "group": "external_pr" },
    })
}

fn pr_trigger() -> Value {
    json!({
        "pr": { "head": "mintswarm/*", "events": ["checks_failed"] },
        "limit": { "per": "pr", "group": "land_recovery", "max": 5, "exceeded": ["escalate"] },
        "concurrency": { "per": "work_item" },
    })
}

fn import() -> Value {
    json!({
        "pack": "@mintswarm/pipeline",
        "from": "git+https://github.com/mintswarm/pipelines",
        "tag": "pipeline/v0.1.0",
    })
}

fn pack_yaml() -> Value {
    json!({
        "name": "pipeline",
        "version": "0.1.0",
        "format": 1,
        "documents": ["definitions.yaml"],
        "files": ["agents/analyse.md", "templates/plan.md"],
    })
}

fn document() -> Value {
    json!({
        "version": 1,
        "agents": { "analyst": { "model": "opus" } },
        "artefacts": { "triage": { "format": "markdown" } },
        "actions": {
            "analyse": {
                "impl": { "kind": "agent", "agent": "analyst" },
                "inputs": { "issue": "issue" },
                "outputs": { "analysis": "analysis" },
            },
        },
        "pipelines": {
            "implementation": {
                "trigger": issue_trigger(),
                "calls": [{ "call": "analyse", "with": { "issue": { "provided": "issue" } } }],
                "state": "planning",
            },
        },
        "imports": [import()],
    })
}

#[test]
fn the_document_and_its_sections_deserialise() {
    let doc: Document = read(document());
    assert_eq!(doc.agents.len(), 1);
    assert_eq!(doc.artefacts.len(), 1);
    assert!(doc.actions.0.contains_key(&name("analyse")));
    let pipeline = &doc.pipelines[&name("implementation")];
    assert_eq!(pipeline.calls.len(), 1);
    assert!(pipeline.state.is_some());
    assert_eq!(doc.imports.len(), 1);

    let empty: Document = read(json!({ "version": 1 }));
    assert!(empty.agents.is_empty() && empty.actions.0.is_empty() && empty.imports.is_empty());
}

#[test]
fn the_version_is_one() {
    refused::<Document>(json!({ "version": 2 }));
    refused::<Document>(json!({ "version": "1" }));
    refused::<Document>(json!({ "agents": {} }));
    refused::<PackManifest>(json!({ "name": "pipeline", "version": "0.1.0", "format": 0 }));
}

#[test]
fn unknown_keys_are_refused_at_every_document_position() {
    refused::<Document>(with_unknown(document(), &[]));
    refused::<Document>(with_unknown(document(), &["pipelines", "implementation"]));
    for (trigger, subject) in [
        (issue_trigger(), vec!["issue"]),
        (comment_issue_trigger(), vec!["comment"]),
        (comment_issue_trigger(), vec!["comment", "issue"]),
        (comment_pr_trigger(), vec!["comment"]),
        (comment_pr_trigger(), vec!["comment", "pr"]),
        (pr_trigger(), vec!["pr"]),
        (pr_trigger(), vec!["limit"]),
        (pr_trigger(), vec!["concurrency"]),
        (pr_trigger(), vec![]),
    ] {
        read::<Trigger>(trigger.clone());
        refused::<Trigger>(with_unknown(trigger, &subject));
    }
    read::<Import>(import());
    refused::<Import>(with_unknown(import(), &[]));
    read::<PackManifest>(pack_yaml());
    refused::<PackManifest>(with_unknown(pack_yaml(), &[]));
}

#[test]
fn a_trigger_holds_exactly_one_subject() {
    refused::<Trigger>(json!({ "concurrency": { "per": "work_item" } }));
    refused::<Trigger>(json!({}));
    let mut two = issue_trigger();
    two.as_object_mut()
        .unwrap()
        .insert("pr".into(), json!({ "events": ["conflict"] }));
    refused::<Trigger>(two);

    let mut both = comment_issue_trigger();
    both["comment"]
        .as_object_mut()
        .unwrap()
        .insert("pr".into(), json!({ "state": "open" }));
    refused::<Trigger>(both);
    let mut neither = comment_issue_trigger();
    neither["comment"].as_object_mut().unwrap().remove("issue");
    refused::<Trigger>(neither);
}

#[test]
fn the_document_trigger_samples_read_as_their_forms() {
    let issue: Trigger = read(issue_trigger());
    let TriggerOn::Issue(IssueTrigger {
        type_,
        labels,
        trust,
    }) = issue.on
    else {
        panic!("an issue trigger");
    };
    assert_eq!(type_.as_str(), "Task");
    assert_eq!(labels.len(), 1);
    assert_eq!(trust, Some(Trust::Trusted));

    let comment: Trigger = read(comment_issue_trigger());
    let TriggerOn::Comment(CommentTrigger {
        subject: CommentSubject::Issue(_),
        kind: CommentKind::Review,
        events: None,
        author: Authors::One(Author::Action(action)),
    }) = comment.on
    else {
        panic!("a comment trigger on an issue");
    };
    assert_eq!(action, name("approve_design"));
    assert_eq!(
        comment.concurrency.map(|c| c.per),
        Some(ConcurrencyPer::WorkItem)
    );

    let on_pr: Trigger = read(comment_pr_trigger());
    let TriggerOn::Comment(CommentTrigger {
        subject: CommentSubject::Pr(subject),
        kind: CommentKind::Command(word),
        events: Some(events),
        author: Authors::Any(authors),
    }) = on_pr.on
    else {
        panic!("a comment trigger on a PR");
    };
    assert_eq!(subject.state, PrState::Closed);
    assert_eq!(subject.source, Some(PrSource::Fork));
    assert_eq!(word, name("reopen"));
    assert_eq!(events, vec![CommentEvent::Created, CommentEvent::Edited]);
    assert_eq!(
        authors,
        vec![Author::PrAuthor, Author::Action(name("merge"))]
    );

    let pr: Trigger = read(pr_trigger());
    let TriggerOn::Pr(PrTrigger { events, head, .. }) = pr.on else {
        panic!("a pr trigger");
    };
    assert_eq!(events, vec![PrEvent::ChecksFailed]);
    assert_eq!(head.map(|h| h.to_string()).as_deref(), Some("mintswarm/*"));
    let limit = pr.limit.expect("the limit");
    assert_eq!((limit.max, limit.group), (5, name("land_recovery")));
}

#[test]
fn the_planned_trigger_samples_deserialise() {
    let cla: Trigger = read(json!({
        "pr": { "events": ["opened", "reopened", "synchronize"], "source": "fork" },
        "concurrency": { "per": "pr", "group": "cla" },
    }));
    assert_eq!(cla.concurrency.unwrap().group, Some(name("cla")));
    let external: Trigger = read(json!({
        "pr": { "events": ["labeled"], "label": "cla-signed", "sender": ["keeper"], "source": "fork" },
        "concurrency": { "per": "pr", "group": "external_pr", "cancel_on": ["head_moved", "closed"] },
    }));
    let TriggerOn::Pr(pr) = external.on else {
        panic!("a pr trigger");
    };
    assert_eq!(pr.sender, Some(vec![Sender::Keeper]));
    assert_eq!(
        external.concurrency.unwrap().cancel_on,
        vec![CancelOn::HeadMoved, CancelOn::Closed]
    );
}

#[test]
fn check_event_triggers_read_and_round_trip() {
    let value = json!({
        "events": ["requested_action", "rerequested"],
        "check": "mintswarm/gates",
        "action": "rerun",
        "sender": [{ "action": "approve_pr" }],
    });
    let pr: PrTrigger = read(value.clone());
    assert_eq!(
        pr.events,
        vec![PrEvent::RequestedAction, PrEvent::Rerequested]
    );
    assert!(pr.events.iter().all(|e| e.class() == PrEventClass::Check));
    assert_eq!(
        pr.check.as_ref().map(|c| c.as_str()),
        Some("mintswarm/gates")
    );
    assert_eq!(pr.action, Some(CheckAction::Rerun));
    assert_eq!(pr.sender, Some(vec![Sender::Action(name("approve_pr"))]));
    let written = serde_json::to_value(&pr).unwrap();
    assert_eq!(read::<PrTrigger>(written), pr);

    for action in ["continue", "accept"] {
        let mut other = value.clone();
        other["action"] = json!(action);
        read::<PrTrigger>(other);
    }
    let mut retry = value.clone();
    retry["action"] = json!("retry");
    refused::<PrTrigger>(retry);
    let mut unprefixed = value;
    unprefixed["check"] = json!("gates");
    refused::<PrTrigger>(unprefixed);
}

#[test]
fn a_pr_trigger_without_check_events_writes_no_check_keys() {
    let pr: PrTrigger = read(json!({ "events": ["checks_failed"], "head": "mintswarm/*" }));
    let written = serde_json::to_value(&pr).unwrap();
    let object = written.as_object().unwrap();
    assert!(!object.contains_key("check"), "{written}");
    assert!(!object.contains_key("action"), "{written}");
}

#[test]
fn comment_subjects_need_their_keys() {
    refused::<CommentPr>(json!({ "source": "fork" }));
    let pr: CommentPr = read(json!({ "state": "open" }));
    assert!(pr.labels.is_empty() && pr.source.is_none() && pr.base.is_none());
    refused::<crate::pipeline::CommentIssue>(json!({ "labels": ["mintswarm"] }));
    let issue: crate::pipeline::CommentIssue = read(json!({ "type": "Design" }));
    assert!(issue.labels.is_empty());
    refused::<IssueTrigger>(json!({ "labels": ["mintswarm"] }));
    refused::<IssueTrigger>(json!({ "type": "" }));
}

#[test]
fn discriminated_forms_read_and_refuse() {
    assert_eq!(read::<CommentKind>(json!("any")), CommentKind::Any);
    assert_eq!(read::<CommentKind>(json!("review")), CommentKind::Review);
    refused::<CommentKind>(json!("command"));
    refused::<CommentKind>(json!({ "command": "re-open" }));
    refused::<CommentKind>(json!({ "command": "reopen", "kind": "review" }));

    assert_eq!(read::<Authors>(json!("any")), Authors::One(Author::Any));
    assert_eq!(
        read::<Authors>(json!("pr_author")),
        Authors::One(Author::PrAuthor)
    );
    assert_eq!(
        read::<Authors>(json!({ "action": "merge" })),
        Authors::One(Author::Action(name("merge")))
    );
    assert_eq!(
        read::<Authors>(json!(["any"])),
        Authors::Any(vec![Author::Any])
    );
    refused::<Authors>(json!([]));
    refused::<Authors>(json!("keeper"));
    refused::<Authors>(json!({ "action": "merge", "any": true }));

    assert_eq!(
        read::<Vec<Sender>>(json!(["keeper", { "action": "approve_pr" }])),
        vec![Sender::Keeper, Sender::Action(name("approve_pr"))]
    );
    refused::<Sender>(json!("any"));
    refused::<Sender>(json!({ "actions": "merge" }));

    refused::<PrTrigger>(json!({ "events": [] }));
    refused::<PrTrigger>(json!({ "head": "mintswarm/*" }));
    refused::<PrTrigger>(json!({ "events": ["closed"] }));
    refused::<IssueTrigger>(json!({ "type": "Task", "trust": "untrusted" }));
    refused::<Limit>(json!({ "per": "pr", "group": "g", "max": 0, "exceeded": [] }));
    refused::<Limit>(json!({ "per": "work_item", "group": "g", "max": 1, "exceeded": [] }));
    refused::<Limit>(json!({ "per": "pr", "group": "g", "max": 1 }));
    refused::<crate::pipeline::Concurrency>(json!({ "per": "pr", "cancel_on": ["merged"] }));
}

#[test]
fn serde_reads_a_reserved_action_name_the_loader_refuses() {
    let action = json!({ "impl": { "kind": "agent", "agent": "analyst" } });
    for word in crate::pipeline::CONTROL_WORDS {
        read::<Actions>(json!({ word: action.clone() }));
        read::<Document>(json!({ "version": 1, "actions": { word: action.clone() } }));
    }
    read::<Actions>(json!({ "analyse": action }));
}

#[test]
fn the_limit_exceeded_chain_is_an_outcome_map_chain() {
    let chain = json!(["escalate", { "call": "post_comment", "params": { "key": "limit" } }]);
    let limit: Limit = read(json!({ "per": "pr", "group": "g", "max": 1, "exceeded": chain }));
    let exceeded: Chain = limit.exceeded;
    let direct: Chain = read(chain.clone());
    let outcomes: OutcomeMap = read(json!({ "fail": chain }));
    assert_eq!(exceeded, direct);
    assert_eq!(exceeded, outcomes[&name("fail")]);
    assert_eq!(exceeded.0.len(), 2);
    assert!(matches!(exceeded.0[0], ChainEntry::Call(_)));
}

#[test]
fn imports_read_their_checked_forms() {
    let entry: Import = read(import());
    assert_eq!(entry.pack.to_string(), "@mintswarm/pipeline");
    assert_eq!(entry.tag.pack.as_str(), "pipeline");
    assert_eq!(
        entry.tag.version,
        SemVer {
            major: 0,
            minor: 1,
            patch: 0,
        }
    );
    for bad in [
        "mintswarm/pipeline",
        "@mintswarm",
        "@mintswarm/pipeline/agents",
        "@Mintswarm/pipeline",
    ] {
        assert!(PackName::parse(bad).is_err(), "{bad}");
    }
    for good in [
        "https://example.com/p",
        "git+https://github.com/o/p",
        "git+ssh://git@github.com/o/p",
    ] {
        assert!(PackUrl::parse(good).is_ok(), "{good}");
    }
    for bad in ["self", "http://example.com/p", "https://", "file:///p"] {
        assert!(PackUrl::parse(bad).is_err(), "{bad}");
    }
    for bad in [
        "pipeline/0.1.0",
        "pipeline/v0.1",
        "pipeline/v01.1.0",
        "/v0.1.0",
        "pipeline/v0.1.0.1",
    ] {
        assert!(Tag::parse(bad).is_err(), "{bad}");
    }
    let mut no_tag = import();
    no_tag.as_object_mut().unwrap().remove("tag");
    refused::<Import>(no_tag);
}

#[test]
fn pack_yaml_reads_its_checked_forms() {
    let manifest: PackManifest = read(pack_yaml());
    assert_eq!(manifest.name.as_str(), "pipeline");
    assert_eq!(manifest.documents.len(), 1);
    let bare: PackManifest = read(json!({ "name": "p", "version": "1.0.0", "format": 1 }));
    assert!(bare.documents.is_empty() && bare.files.is_empty());
    for bad in ["", "/abs", "a//b", "./a", "a/../b", "a\\b"] {
        assert!(PackPath::parse(bad).is_err(), "{bad:?}");
    }
    assert!(SemVer::parse("1.2").is_err() && SemVer::parse("1.02.3").is_err());
    refused::<PackManifest>(json!({ "name": "@p", "version": "1.0.0", "format": 1 }));
    refused::<PackManifest>(json!({ "name": "p", "version": "1.0.0" }));
}

/// The `$defs` entry a `$ref` names.
fn resolve<'a>(defs: &'a BTreeMap<String, Value>, schema: &'a Value) -> &'a Value {
    match schema.get("$ref").and_then(Value::as_str) {
        Some(reference) => {
            let key = reference.trim_start_matches("#/$defs/");
            resolve(defs, &defs[key])
        }
        None => schema,
    }
}

/// Whether `sample` fits a branch's outer shape: its `type`, `enum`, required keys and, when
/// unknown keys are refused, its listed keys. Enough to tell this module's branches apart.
fn fits(defs: &BTreeMap<String, Value>, branch: &Value, sample: &Value) -> bool {
    let branch = resolve(defs, branch);
    if let Some(branches) = branch.get("oneOf").and_then(Value::as_array) {
        return branches.iter().any(|b| fits(defs, b, sample));
    }
    if let Some(values) = branch.get("enum").and_then(Value::as_array) {
        return values.contains(sample);
    }
    match branch.get("type").and_then(Value::as_str) {
        Some("string") => sample.is_string(),
        Some("array") => sample.is_array(),
        Some("object") => {
            let Some(object) = sample.as_object() else {
                return false;
            };
            let required = branch["required"].as_array().cloned().unwrap_or_default();
            let has_required = required
                .iter()
                .all(|key| object.contains_key(key.as_str().unwrap()));
            let closed = branch.get("additionalProperties") == Some(&json!(false));
            let listed = object
                .keys()
                .all(|key| branch["properties"].get(key).is_some());
            has_required && (!closed || listed)
        }
        _ => true,
    }
}

/// Checks that each sample is read by the type, and fits exactly one of its schema's `oneOf`
/// branches, and that every branch has a sample.
fn one_branch_each<T: JsonSchema + DeserializeOwned + std::fmt::Debug>(samples: &[Value]) {
    let schema = schemars::schema_for!(T).to_value();
    let defs: BTreeMap<String, Value> = schema
        .get("$defs")
        .and_then(Value::as_object)
        .map(|defs| defs.clone().into_iter().collect())
        .unwrap_or_default();
    let branches = schema["oneOf"].as_array().expect("a oneOf schema");
    let mut hit = vec![false; branches.len()];
    for sample in samples {
        read::<T>(sample.clone());
        let fitting: Vec<usize> = branches
            .iter()
            .enumerate()
            .filter(|(_, branch)| fits(&defs, branch, sample))
            .map(|(index, _)| index)
            .collect();
        assert_eq!(fitting.len(), 1, "{sample} fits branches {fitting:?}");
        hit[fitting[0]] = true;
    }
    assert!(hit.iter().all(|h| *h), "a branch has no sample: {hit:?}");
}

#[test]
fn every_hand_written_branch_matches_its_reader() {
    one_branch_each::<Trigger>(&[issue_trigger(), comment_issue_trigger(), pr_trigger()]);
    one_branch_each::<CommentTrigger>(&[
        comment_issue_trigger()["comment"].clone(),
        comment_pr_trigger()["comment"].clone(),
    ]);
    one_branch_each::<CommentKind>(&[json!("review"), json!({ "command": "reopen" })]);
    one_branch_each::<Author>(&[json!("pr_author"), json!({ "action": "merge" })]);
    one_branch_each::<Authors>(&[json!("any"), json!(["any", { "action": "merge" }])]);
    one_branch_each::<Sender>(&[json!("keeper"), json!({ "action": "merge" })]);
}

/// Checks that `T`'s generated schema and its reader agree on each sample.
fn schema_and_reader_agree<T: JsonSchema + DeserializeOwned + std::fmt::Debug>(samples: &[&str]) {
    let schema = schemars::schema_for!(T).to_value();
    let validator = jsonschema::validator_for(&schema).expect("the schema compiles");
    for sample in samples {
        let value = json!(sample);
        let read = serde_json::from_value::<T>(value.clone()).is_ok();
        assert_eq!(validator.is_valid(&value), read, "{sample:?}");
    }
}

#[test]
fn a_name_s_schema_refuses_what_its_reader_refuses() {
    let longest = format!("a{}", "b".repeat(99));
    let longer = format!("{longest}c");
    let samples = [
        "a",
        "default",
        "true",
        "A",
        longest.as_str(),
        longer.as_str(),
    ];
    schema_and_reader_agree::<Name>(&samples);
    schema_and_reader_agree::<Outcome>(&samples);
    schema_and_reader_agree::<PackWord>(&samples);
    assert!(Name::parse(&longest).is_ok() && Name::parse(&longer).is_err());
}

#[test]
fn schemas_generate() {
    let document = schemars::schema_for!(Document).to_value();
    assert_eq!(document["additionalProperties"], json!(false));
    assert_eq!(document["required"], json!(["version"]));
    assert_eq!(
        document["properties"]["version"]["$ref"],
        json!("#/$defs/Version")
    );
    assert_eq!(document["$defs"]["Version"]["const"], json!(1));

    let actions = schemars::schema_for!(Actions).to_value();
    let excluded = actions["propertyNames"]["not"]["enum"].as_array().unwrap();
    for word in crate::pipeline::CONTROL_WORDS {
        assert!(excluded.contains(&json!(word)), "{word} is not excluded");
    }

    let manifest = schemars::schema_for!(PackManifest).to_value();
    assert_eq!(manifest["additionalProperties"], json!(false));
    assert_eq!(manifest["required"], json!(["name", "version", "format"]));
    let import = schemars::schema_for!(Import).to_value();
    assert_eq!(import["required"], json!(["pack", "from", "tag"]));
}
