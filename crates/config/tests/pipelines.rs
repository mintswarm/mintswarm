//! `pipelines`: the worked example of the pipeline definition language, read through
//! `parse_yaml`, deserialises into `domain::pipeline` section by section and as a whole, and holds
//! the forms the language spells.

#![cfg(test)]

use std::collections::BTreeMap;

use mintswarm_config::parse_yaml;
use mintswarm_domain::pipeline::{
    Action, ActionImpl, Actions, Agent, CallSite, Chain, ChainEntry, CustomKind, Document,
    EvidenceDecl, EvidenceSubject, FrontmatterDecl, Import, Name, Outcome, PackManifest, ParamDecl,
    ParamValue, Pipeline,
};
use serde::de::DeserializeOwned;
use serde_json::Value;

const DEFINITIONS: &str = include_str!("fixtures/pipelines/definitions.yaml");
const PACK_YAML: &str = include_str!("fixtures/pipelines/pack.yaml");

fn fixture() -> Value {
    parse_yaml(DEFINITIONS).expect("the worked example is YAML")
}

fn section<T: DeserializeOwned>(key: &str) -> T {
    let value = fixture()
        .get(key)
        .unwrap_or_else(|| panic!("the fixture has `{key}`"))
        .clone();
    serde_json::from_value(value).unwrap_or_else(|e| panic!("`{key}` deserialises: {e}"))
}

fn document() -> Document {
    serde_json::from_value(fixture()).expect("the worked example deserialises")
}

#[test]
fn agents_deserialise() {
    let agents: BTreeMap<Name, Agent> = section("agents");
    assert_eq!(agents.len(), 8);
}

#[test]
fn artefacts_deserialise() {
    let artefacts: BTreeMap<Name, CustomKind> = section("artefacts");
    assert_eq!(artefacts.len(), 8);
}

#[test]
fn actions_deserialise() {
    let actions: Actions = section("actions");
    assert!(actions.0.len() > 20);
}

#[test]
fn pipelines_deserialise() {
    let pipelines: BTreeMap<Name, Pipeline> = section("pipelines");
    assert_eq!(pipelines.len(), 7);
}

#[test]
fn imports_deserialise() {
    let imports: Vec<Import> = section("imports");
    assert_eq!(imports.len(), 1);
}

#[test]
fn the_whole_document_deserialises() {
    let doc = document();
    assert_eq!(doc.pipelines.len(), 7);
}

#[test]
fn pack_yaml_deserialises() {
    let value = parse_yaml(PACK_YAML).expect("pack.yaml is YAML");
    let manifest: PackManifest =
        serde_json::from_value(value).expect("pack.yaml deserialises into PackManifest");
    assert_eq!(manifest.name.as_str(), "pipeline");
    assert_eq!(manifest.version.to_string(), "0.1.0");
    assert_eq!(
        manifest
            .documents
            .iter()
            .map(|d| d.as_str())
            .collect::<Vec<_>>(),
        ["definitions.yaml"]
    );
}

/// Every call site in a chain, nested ones included.
fn chain_calls<'a>(chain: &'a Chain, out: &mut Vec<&'a CallSite>) {
    for entry in &chain.0 {
        if let ChainEntry::Call(site) = entry {
            site_calls(site, out);
        }
    }
}

/// A call site and every call site in its chains.
fn site_calls<'a>(site: &'a CallSite, out: &mut Vec<&'a CallSite>) {
    out.push(site);
    for chain in site.outcome.values().chain(site.on_status.values()) {
        chain_calls(chain, out);
    }
    for entry in &site.rounds {
        chain_calls(&entry.exceeded, out);
    }
    for step in &site.timeouts {
        chain_calls(&step.then, out);
    }
    chain_calls(&site.before, out);
    chain_calls(&site.after, out);
}

/// Every call site in the document: in pipelines, in sequences and in actions' chains.
fn all_calls(doc: &Document) -> Vec<&CallSite> {
    let mut out = Vec::new();
    for pipeline in doc.pipelines.values() {
        pipeline.calls.iter().for_each(|s| site_calls(s, &mut out));
    }
    for action in doc.actions.0.values() {
        if let ActionImpl::Sequence { calls } = &action.impl_ {
            calls.iter().for_each(|s| site_calls(s, &mut out));
        }
        for chain in action.outcome.values().chain(action.on_status.values()) {
            chain_calls(chain, &mut out);
        }
        chain_calls(&action.before, &mut out);
        chain_calls(&action.after, &mut out);
        chain_calls(&action.rewind, &mut out);
    }
    out
}

fn action_of<'a>(doc: &'a Document, site: &CallSite) -> Option<&'a Action> {
    doc.actions.0.get(&site.call)
}

#[test]
fn fixture_holds_the_required_forms() {
    let doc = document();
    let calls = all_calls(&doc);

    assert!(!doc.imports.is_empty(), "an imports entry");

    assert!(
        calls.iter().any(|site| site.timeouts.len() >= 2
            && matches!(
                action_of(&doc, site).map(|a| &a.impl_),
                Some(ActionImpl::Human { .. })
            )),
        "a human call site with two or more timeouts steps"
    );

    assert!(
        calls.iter().any(|site| site.timeout.is_some()
            && matches!(
                action_of(&doc, site).map(|a| &a.impl_),
                Some(ActionImpl::Agent { .. })
            )),
        "an agent call site with a timeout"
    );

    assert!(
        doc.actions.0.values().any(|action| matches!(
            &action.impl_,
            ActionImpl::Command { exit_codes, .. } if !exit_codes.0.is_empty()
        )),
        "a command action with exit-code keys"
    );

    assert!(
        doc.actions.0.values().any(|action| {
            let ActionImpl::Human { who, .. } = &action.impl_ else {
                return false;
            };
            let ParamValue::Param(param) = &who.action else {
                return false;
            };
            param.0.as_str() == "action"
                && matches!(action.params.get(&param.0), Some(ParamDecl::String {}))
        }),
        "an action with a load-time parameter used as $param.action"
    );

    assert!(
        calls.iter().any(|site| !site.rounds.is_empty()),
        "a call site with rounds"
    );
}

fn name(text: &str) -> Name {
    Name::parse(text).unwrap()
}

#[test]
fn merge_triage_kind_and_evidence() {
    let doc = document();

    let kind = &doc.artefacts[&name("merge_triage")];
    assert!(matches!(kind.frontmatter, Some(FrontmatterDecl::Schema(_))));
    assert_eq!(kind.outcome, Some(name("verdict")));

    let evidence = |action: &str| -> &EvidenceDecl {
        doc.actions.0[&name(action)]
            .evidence
            .as_ref()
            .unwrap_or_else(|| panic!("`{action}` declares evidence"))
    };
    let pass = |evidence: &EvidenceDecl| -> Vec<String> {
        evidence.pass.iter().map(Outcome::to_string).collect()
    };

    let review = evidence("review");
    assert_eq!(review.subject, EvidenceSubject::Input(name("subject")));
    assert_eq!(pass(review), ["no_findings"]);

    let merge_triage = evidence("merge_triage");
    assert!(matches!(
        &merge_triage.subject,
        EvidenceSubject::Provider(provider) if provider.provided == name("pr_diff")
    ));
    assert_eq!(pass(merge_triage), ["clean"]);

    let review_cap = evidence("review_cap");
    assert_eq!(review_cap.subject, EvidenceSubject::Input(name("findings")));
    assert_eq!(pass(review_cap), ["accept"]);
}
