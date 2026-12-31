//! `pipelines`: the worked example of the pipeline definition language, read through
//! `parse_yaml`, deserialises into `domain::pipeline` section by section and as a whole, holds
//! the forms the language spells, and carries the pack's four checks on its six check sites. `read_definitions` and `read_packs` read directories into the
//! loader's input, `read_load_context` reads a settings directory's `settings.yaml` and repository
//! settings documents, or else splits its `config.yaml`, App slugs unmapped, preferring the
//! former and refusing a directory with neither, `read_ceiling` reads a definitions directory's
//! `ceiling.yaml`, an absent one open and one that is no ceiling or no plain file refused, and the worked example passes every phase the loader builds under the tracker
//! action names of the conformance config, its `origin_run` refs read in the `implementation`
//! pipeline, the one candidate origin, and its load report lists the safeguards each pipeline
//! leaves out and a state for every non-sequence call path. Under a ceiling without `shell` it
//! fails phase 9, an assessor's error naming every `check_verdict` call that uses it. The adversarial fixtures under
//! `fixtures/pipelines/adversarial/` each fail the phase they were written for, and the §6.4
//! four-call construction passes phases 6, 8 and 9. The counter simulation of
//! `pipeline::testing` shows that the four-call construction exits after `max` restarts of B,
//! and that the worked example's held resets apply on a person's `do_step` and are dropped on
//! `accept` and `stop`. It shows too that an unsafe safety verdict returns a plan to `write_plan`,
//! a decomposition to `decompose` and a change to each pipeline's implement call three times, and that the fourth reaches a
//! person; the loaded program binds the verdict to each maker, and `land_stage` hands it over on
//! its exit `unsafe` although it is not assigned on every path to it.
//! And it shows that in each pipeline that implements, `write_code`'s `agents_component_missing`
//! adds the label of the conformance config's `agents` component and runs `write_code` once more,
//! that a second one escalates and stops, and that the implement calls route their statuses as
//! before.
//!
//! Through `compile`, the worked example compiles, keeping the approving outcomes of `approve` and
//! `approve_pr`; the four-call construction compiles, its view
//! from the compiled program equals the IR's, and its simulation exits after `m` restarts of B;
//! the worked example split over two documents in either order, and `verdict-settings.yaml` and
//! its reordered copy against one settings tree in two key orders, give identical bytes and
//! sha256, while another threshold, agent model or assessment agent changes the sha256; every
//! adversarial fixture fails naming its file, entry and call path; the worked example's program
//! has one entry per call path with each occurrence's routing, guards, bindings, timeouts, state
//! and action, `check_verdict` entries hold their resolved mode and threshold, and a sequence
//! called from a chain has its frame, its guarded site's counter and rank, and the IR's view,
//! also where a row and a hook call of different sequences meet at one call path, and where those
//! sequences share a guarded site, which keeps each call list's guard and state, or hold
//! different sites under one name, which stay two occurrences, each from its own definition.
//! The worked example's manifest lists each referenced pack file with its origin, path and
//! sha256; the program holds the context's resolved settings; a file nothing references stays
//! out of the manifest; and rewriting a referenced file changes its manifest sha256 and the
//! program's, while rewriting an unreferenced one changes neither.
//!
//! The canonical bytes of the worked example, of the four-call construction and of programs with
//! an empty parameter value or long floats in their settings read back as equal programs, and
//! those of a program whose settings nest too deeply give a typed error; the worked example
//! compiles to the length and sha256 pinned in its test. Calls nested in a file are refused
//! by the guard they reach first: the expansion's depth, the entry's nesting, or the YAML
//! reader's own limit. Where one path expands two call lists,
//! each frame and each occurrence's place in it is found by its key. For every call of a run that
//! the loader's walk finds in the worked example, the four-call construction and the fixtures of
//! two sequences, of chains, of a call of an action in a chain of its own call, and of two calls
//! with one site that meet at one path, each of its call places, written and read back,
//! resolves to it, and every occurrence of a call of a defined action holds that action; a call
//! of an action in a chain of its own call is loaded in full, with the calls of its chains.
//!
//! The engine's guard, hold and pass rules agree with the counter simulation on every frame of
//! the worked example, the four-call construction and a call list whose inner `exceeded` chain
//! restarts an outer loop, under generated and scripted outcomes, with the frame's state used as
//! it is and written and read back after every rule.
//!
//! For every binding that the loader's definite-assignment check reads, in the worked example, the
//! chain fixtures and a fixture that binds in every chain, the read scope of the reader's place
//! gives the direction the loader recorded.

#![cfg(test)]

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use mintswarm_config::{
    PipelinesReadError, parse_yaml, read_ceiling, read_definitions, read_load_context, read_packs,
};
use mintswarm_domain::artefact::ArtefactKind;
use mintswarm_domain::digest::{canonical_json, sha256_hex};
use mintswarm_domain::permissions::{Capability, Ceiling};
use mintswarm_domain::pipeline::load::{
    CallPlace, CompiledProgram, ContextCeiling, Direction, DocumentSet, Driver, EntryCategory,
    EntryRef, ExpandedCall, FileOrigin, FrontmatterCheck, Holder, Ir, KindCheck, LimitLevel,
    LoadContext, LoadError, LoadErrorCode, LoadFailure, LoadInput, PackInput, Phase, PlaceChain,
    PlaceStep, PlacedCall, ProgramCall, ProgramFile, ProgramFrameKey, ProgramReadError, Reach,
    RepositorySettings, ResolvedSettings, RouteSource, Safeguard, Sha256, Slot, SourceFile, Target,
    compile, load, walked_calls,
};
use mintswarm_domain::pipeline::testing::{Ending, EventKind, FrameView, Run, Script, simulate};
use mintswarm_domain::pipeline::{
    Action, ActionImpl, Actions, Agent, ArtefactRef, CallPath, CallSite, Chain, ChainEntry,
    CheckConclusion, CustomKind, Document, EvidenceDecl, EvidenceSubject, FrontmatterDecl, Import,
    InputBinding, Name, Outcome, PackManifest, PackName, PackWord, ParamDecl, ParamValue, Pipeline,
    PlaceholderRef, Segment, SemVer, SettingRef, StatusKey,
};
use mintswarm_domain::records::Mode;
use serde::de::DeserializeOwned;
use serde_json::Value;

const DEFINITIONS: &str = include_str!("fixtures/pipelines/definitions.yaml");
const PACK_YAML: &str = include_str!("fixtures/pipelines/pack.yaml");
const DO_STEP_OUTSIDE_HUMAN: &str =
    include_str!("fixtures/pipelines/adversarial/do-step-outside-human.yaml");
const UNGUARDED_RESTART: &str =
    include_str!("fixtures/pipelines/adversarial/unguarded-restart.yaml");
const RESET_OUTRANKS_TRANSFER: &str =
    include_str!("fixtures/pipelines/adversarial/reset-outranks-transfer.yaml");
const EXCEEDED_REENTERS_LOOP: &str =
    include_str!("fixtures/pipelines/adversarial/exceeded-reenters-loop.yaml");
const STALE_AFTER_RESTART: &str =
    include_str!("fixtures/pipelines/adversarial/stale-after-restart.yaml");
const STALE_AFTER_SKIP_TO: &str =
    include_str!("fixtures/pipelines/adversarial/stale-after-skip-to.yaml");
const STALE_AFTER_FAILOVER: &str =
    include_str!("fixtures/pipelines/adversarial/stale-after-failover.yaml");
const CROSS_RUN_ABSENT_IN_OLDER_ORIGIN: &str =
    include_str!("fixtures/pipelines/adversarial/cross-run-absent-in-older-origin.yaml");
const FOUR_CALL: &str = include_str!("fixtures/pipelines/four-call.yaml");
const VERDICT_SETTINGS: &str = include_str!("fixtures/pipelines/verdict-settings.yaml");
const VERDICT_SETTINGS_REORDERED: &str =
    include_str!("fixtures/pipelines/verdict-settings-reordered.yaml");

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
    use Capability::{Edit, Read, Search, Shell};

    let agents: BTreeMap<Name, Agent> = section("agents");
    assert_eq!(agents.len(), 8);
    for (agent, definition) in &agents {
        let mut expected = BTreeSet::from([Read, Search, Shell]);
        if agent.as_str() == "coder" {
            expected.insert(Edit);
        }
        assert_eq!(definition.capabilities, expected, "{agent}");
    }
}

#[test]
fn artefacts_deserialise() {
    let artefacts: BTreeMap<Name, CustomKind> = section("artefacts");
    assert_eq!(artefacts.len(), 10);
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

/// A check key as the fixture test compares it: its site, name, conclusions, `from` and
/// `annotations`.
#[derive(Debug, PartialEq)]
struct SiteCheck {
    site: String,
    name: String,
    conclusions: Vec<(String, CheckConclusion)>,
    from: Option<Name>,
    annotations: Option<Name>,
}

impl SiteCheck {
    fn new(site: &str, name: &str, conclusions: &[(&str, CheckConclusion)]) -> SiteCheck {
        SiteCheck {
            site: site.to_owned(),
            name: name.to_owned(),
            conclusions: conclusions
                .iter()
                .map(|(outcome, conclusion)| ((*outcome).to_owned(), *conclusion))
                .collect(),
            from: None,
            annotations: None,
        }
    }
}

#[test]
fn fixture_carries_the_pack_checks() {
    use CheckConclusion::{ActionRequired, Failure, InProgress, Neutral, Success};

    let doc = document();
    let mut checks: Vec<SiteCheck> = all_calls(&doc)
        .into_iter()
        .filter_map(|site| {
            let check = site.check.as_ref()?;
            Some(SiteCheck {
                site: site.as_.as_ref().unwrap_or(&site.call).to_string(),
                name: check.name.to_string(),
                conclusions: check
                    .conclusions
                    .iter()
                    .map(|(outcome, conclusion)| (outcome.to_string(), *conclusion))
                    .collect(),
                from: check.from.clone(),
                annotations: check.annotations.clone(),
            })
        })
        .collect();
    checks.sort_by(|a, b| a.site.cmp(&b.site));

    let review = SiteCheck {
        annotations: Some(name("findings")),
        ..SiteCheck::new(
            "review_code",
            "mintswarm/review",
            &[("change_request", Failure), ("no_findings", Success)],
        )
    };
    let address = SiteCheck {
        from: Some(name("review_code")),
        ..SiteCheck::new(
            "write_code",
            "mintswarm/address",
            &[("agents_component_missing", Neutral), ("done", Success)],
        )
    };
    assert_eq!(
        checks,
        vec![
            SiteCheck::new(
                "approve_pr",
                "mintswarm/landing",
                &[("approve", Success), ("change_request", Failure)],
            ),
            SiteCheck::new(
                "check_verdict",
                "mintswarm/landing",
                &[
                    ("above_threshold", Success),
                    ("default", ActionRequired),
                    ("unsafe", Failure),
                ],
            ),
            SiteCheck::new(
                "landing_floor",
                "mintswarm/landing",
                &[("default", InProgress), ("hit", Failure)],
            ),
            review,
            SiteCheck::new(
                "run_gates",
                "mintswarm/gates",
                &[("fail", Failure), ("pass", Success)],
            ),
            address,
        ]
    );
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

/// A fresh directory for `test` under the test target's temporary directory.
fn scratch(test: &str) -> PathBuf {
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join("pipelines")
        .join(test);
    if dir.exists() {
        fs::remove_dir_all(&dir).unwrap();
    }
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn write(root: &Path, path: &str, text: &str) {
    let file = root.join(path);
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, text).unwrap();
}

#[test]
fn read_definitions_selects_the_document_set() {
    let dir = scratch("read_definitions");
    write(&dir, "pipelines/a.yaml", "version: 1\n");
    write(
        &dir,
        "pipelines/sub/b.yaml",
        "version: 1\nagents: { analyst: {} }\n",
    );
    write(&dir, "pipelines/c.yml", "version: 1\n");
    write(&dir, "pipelines/readme.md", "# Pipelines\n");
    write(&dir, "other/d.yaml", "version: 1\n");
    write(&dir, "pipelines.yaml", "version: 1\n");

    let set = read_definitions(&dir).unwrap();
    let paths: Vec<&str> = set
        .documents
        .iter()
        .map(|(path, _)| path.as_str())
        .collect();
    assert_eq!(paths, ["pipelines/a.yaml", "pipelines/sub/b.yaml"]);
    assert_eq!(
        set.documents[1].1["agents"]["analyst"],
        serde_json::json!({})
    );
    assert_eq!(
        set.listing.keys().collect::<Vec<_>>(),
        [
            "other/d.yaml",
            "pipelines.yaml",
            "pipelines/a.yaml",
            "pipelines/c.yml",
            "pipelines/readme.md",
            "pipelines/sub/b.yaml",
        ]
    );
    assert_eq!(
        set.contents.keys().collect::<Vec<_>>(),
        set.listing.keys().collect::<Vec<_>>()
    );
    assert_eq!(set.contents["pipelines/readme.md"], b"# Pipelines\n");
    for (path, bytes) in &set.contents {
        assert_eq!(set.listing[path], sha256_hex(bytes), "{path}");
    }
}

#[test]
fn read_packs_reads_the_listed_documents() {
    let dir = scratch("read_packs");
    let pack = "acme/base";
    write(
        &dir,
        &format!("{pack}/pack.yaml"),
        "name: base\nversion: 1.0.0\nformat: 1\ndocuments: [definitions.yaml, gone.yaml, notes.md]\n",
    );
    write(&dir, &format!("{pack}/definitions.yaml"), "version: 1\n");
    write(&dir, &format!("{pack}/extra.yaml"), "version: 1\n");
    write(&dir, &format!("{pack}/notes.md"), "notes\n");
    write(&dir, &format!("{pack}/agents/a.md"), "agent\n");

    let packs = read_packs(&dir).unwrap();
    assert_eq!(packs.len(), 1);
    let read = &packs[0];
    assert_eq!(read.owner, PackWord::parse("acme").unwrap());
    assert_eq!(read.manifest["name"], "base");
    let documents: Vec<&str> = read
        .documents
        .iter()
        .map(|(path, _)| path.as_str())
        .collect();
    assert_eq!(documents, ["definitions.yaml"]);
    assert_eq!(
        read.listing.keys().collect::<Vec<_>>(),
        [
            "agents/a.md",
            "definitions.yaml",
            "extra.yaml",
            "notes.md",
            "pack.yaml"
        ]
    );
    assert_eq!(
        read.contents.keys().collect::<Vec<_>>(),
        read.listing.keys().collect::<Vec<_>>()
    );
    assert_eq!(read.contents["agents/a.md"], b"agent\n");
    for (path, bytes) in &read.contents {
        assert_eq!(read.listing[path], sha256_hex(bytes), "{path}");
    }

    let project = DocumentSet {
        documents: vec![(
            "pipelines/a.yaml".to_owned(),
            parse_yaml(
                "version: 1\nimports:\n  - { pack: \"@acme/base\", from: \"https://example.com/base\", tag: \"base/v1.0.0\" }\n",
            )
            .unwrap(),
        )],
        listing: [listed("pipelines/a.yaml")].into(),
        contents: Default::default(),
    };
    let failure = load(
        LoadInput {
            project,
            packs: packs.clone(),
        },
        &LoadContext::default(),
    )
    .expect_err("the missing documents fail the load");
    assert_eq!(failure.phase, Phase::RESOLVE);
    let missing: Vec<(&str, &str)> = failure
        .errors
        .iter()
        .map(|error| {
            assert_eq!(error.code, LoadErrorCode::MissingFile);
            let entry = error.entry.as_ref().unwrap();
            assert_eq!(entry.category, EntryCategory::Manifest);
            (error.file.path.as_str(), entry.name.as_str())
        })
        .collect();
    assert_eq!(
        missing,
        [("pack.yaml", "gone.yaml"), ("pack.yaml", "notes.md")]
    );
}

#[cfg(unix)]
#[test]
fn the_walk_skips_symbolic_links_and_nested_repositories() {
    use std::os::unix::fs::symlink;

    let dir = scratch("walk");
    let root = dir.join("root");
    write(&root, "pipelines/a.yaml", "version: 1\n");
    write(&root, ".git/HEAD", "ref: refs/heads/master\n");
    write(&root, "nested/.git", "gitdir: elsewhere\n");
    write(&root, "nested/pipelines/b.yaml", "version: 1\n");
    write(&root, "worktree/.git/HEAD", "ref: refs/heads/master\n");
    write(&root, "worktree/c.yaml", "version: 1\n");
    write(&dir, "outside/pipelines/d.yaml", "version: 1\n");
    write(&dir, "outside.yaml", "version: 1\n");
    symlink(dir.join("outside"), root.join("linked")).unwrap();
    symlink(dir.join("outside.yaml"), root.join("pipelines/e.yaml")).unwrap();

    let set = read_definitions(&root).unwrap();
    assert_eq!(set.listing.keys().collect::<Vec<_>>(), ["pipelines/a.yaml"]);
    let paths: Vec<&str> = set
        .documents
        .iter()
        .map(|(path, _)| path.as_str())
        .collect();
    assert_eq!(paths, ["pipelines/a.yaml"]);
}

/// A listing entry for `path`, with a sha256 that names the path.
fn listed(path: &str) -> (String, String) {
    (path.to_owned(), sha256_hex(path.as_bytes()))
}

const APPROVAL_PLAN: &str = "approval:\n  plan:\n    mode: judged\n    threshold: 80\n";

/// `names` as a set of tracker action names.
fn names(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn read_load_context_reads_the_settings_documents() {
    let dir = scratch("load_context_documents");
    write(
        &dir,
        "settings.yaml",
        &format!(
            "{APPROVAL_PLAN}actions:\n  approve_plan: {{ people: issue_owner }}\npipeline:\n  agent: {{ model: opus }}\n  non_production: [\"x/**\"]\n"
        ),
    );
    write(
        &dir,
        "repository-settings/a.yaml",
        "actions:\n  merge: { people: none, apps: [keeper] }\n",
    );
    write(&dir, "repository-settings/notes.md", "# Notes\n");
    let context = read_load_context(&dir, None).expect("the documents are read");
    assert_eq!(context.tracker_actions, names(&["approve_plan", "merge"]));
    assert_eq!(
        context.settings["approval"]["plan"],
        serde_json::json!({ "mode": "judged", "threshold": 80 })
    );
    let mut resolved = ResolvedSettings::default();
    resolved.agent = Some(serde_json::json!({ "model": "opus" }));
    assert_eq!(
        context.resolved, resolved,
        "a key homed elsewhere is left out"
    );
}

/// A config whose `tracker.actions` names an App slug no pair maps, with an `approval` knob.
const SPLIT_CONFIG: &str = "\
tracker:
  actions:
    approve_plan: { people: issue_owner, apps: [] }
    approve_design: { people: issue_owner, apps: [] }
    approve_decomposition: { people: issue_owner, apps: [] }
    approve_pr: { people: codeowners, apps: [] }
    merge: { people: none, apps: [acme-merger] }
approval:
  plan:
    mode: judged
    threshold: 80
";

/// The action names [`SPLIT_CONFIG`] writes.
const SPLIT_ACTIONS: [&str; 5] = [
    "approve_decomposition",
    "approve_design",
    "approve_plan",
    "approve_pr",
    "merge",
];

#[test]
fn read_load_context_splits_a_config_with_unmapped_slugs() {
    let dir = scratch("load_context_config");
    write(&dir, "config.yaml", SPLIT_CONFIG);
    let context = read_load_context(&dir, None).expect("the config splits");
    assert_eq!(context.tracker_actions, names(&SPLIT_ACTIONS));
    assert_eq!(context.settings["approval"]["plan"]["threshold"], 80);

    let given = parse_yaml(SPLIT_CONFIG).unwrap();
    let empty = scratch("load_context_given");
    assert_eq!(read_load_context(&empty, Some(&given)).unwrap(), context);
}

#[test]
fn read_load_context_prefers_settings_yaml_over_config_yaml() {
    let dir = scratch("load_context_both");
    write(&dir, "config.yaml", SPLIT_CONFIG);
    write(
        &dir,
        "settings.yaml",
        "approval:\n  plan:\n    mode: human\n",
    );
    let context = read_load_context(&dir, None).expect("the documents are read");
    assert!(context.tracker_actions.is_empty());
    assert_eq!(context.settings["approval"]["plan"]["mode"], "human");
}

#[test]
fn read_load_context_refuses_a_directory_without_settings() {
    let dir = scratch("load_context_empty");
    let error = read_load_context(&dir, None).expect_err("nothing to read");
    assert!(
        matches!(&error, PipelinesReadError::NoSettings { dir: named } if *named == dir),
        "{error:?}"
    );
    write(&dir, "config.yaml", "unknown_key: 1\n");
    let error = read_load_context(&dir, None).expect_err("the config does not split");
    assert!(
        matches!(error, PipelinesReadError::Split { .. }),
        "{error:?}"
    );
}

#[test]
fn read_ceiling_reads_a_plain_file_and_an_absent_one_is_open() {
    let dir = scratch("ceiling_read");
    let open = ContextCeiling::Read(Ceiling::open());
    assert_eq!(read_ceiling(&dir).unwrap(), open);

    write(&dir, "ceiling.yaml", "capabilities: [read]\n");
    let ContextCeiling::Read(ceiling) = read_ceiling(&dir).unwrap() else {
        panic!("the ceiling is read");
    };
    assert_eq!(ceiling.capabilities, BTreeSet::from([Capability::Read]));
}

#[test]
fn read_ceiling_refuses_what_is_no_ceiling() {
    let refused = |dir: &Path, what: &str| {
        let ceiling = read_ceiling(dir).unwrap_or_else(|error| panic!("{what}: {error}"));
        assert!(
            matches!(ceiling, ContextCeiling::Refused(_)),
            "{what}: {ceiling:?}"
        );
    };
    let dir = scratch("ceiling_refused");
    for text in [
        "",
        "# capabilities: []\n",
        "---\n",
        "bogus: 1\n",
        "capabilities: [write]\n",
        "[]\n",
    ] {
        write(&dir, "ceiling.yaml", text);
        refused(&dir, text);
    }
    write(&dir, "ceiling.yaml", "capabilities: [unclosed\n");
    let error = read_ceiling(&dir).expect_err("it is not YAML");
    assert!(
        matches!(&error, PipelinesReadError::Yaml { path, .. } if *path == dir.join("ceiling.yaml")),
        "{error:?}"
    );

    let directory = scratch("ceiling_directory");
    fs::create_dir(directory.join("ceiling.yaml")).unwrap();
    refused(&directory, "a directory");
}

#[cfg(unix)]
#[test]
fn read_ceiling_refuses_a_symbolic_link() {
    use std::os::unix::fs::symlink;

    let dir = scratch("ceiling_linked");
    write(&dir, "elsewhere.yaml", "capabilities: [read]\n");
    for target in ["elsewhere.yaml", "nowhere.yaml"] {
        let link = dir.join("ceiling.yaml");
        symlink(dir.join(target), &link).unwrap();
        assert!(
            matches!(read_ceiling(&dir).unwrap(), ContextCeiling::Refused(_)),
            "{target}"
        );
        fs::remove_file(link).unwrap();
    }
}

/// Every `@mintswarm/pipeline/<path>` reference in the worked example, as a pack path.
fn pack_paths(text: &str) -> Vec<String> {
    const PREFIX: &str = "\"@mintswarm/pipeline/";
    text.match_indices(PREFIX)
        .map(|(at, _)| {
            let rest = &text[at + PREFIX.len()..];
            rest[..rest.find('"').unwrap()].to_owned()
        })
        .collect()
}

/// Today's `.mintswarm/config.yaml`, as the conformance snapshot holds it.
const CONFIG_YAML: &str = include_str!("conformance/repo-config.yaml");

/// The context of the worked example: the tracker action names the conformance config writes
/// under `tracker.actions`, as `LoadContext::from_config` yields them from it.
fn worked_example_context() -> LoadContext {
    let config = parse_yaml(CONFIG_YAML).expect("the conformance config is YAML");
    let actions = config["tracker"]["actions"]
        .as_object()
        .expect("the config writes tracker.actions");
    LoadContext::default().with_tracker_actions(actions.keys().cloned())
}

/// The merge triage kind's schema, which the worked example's pack serves.
const MERGE_TRIAGE_SCHEMA: &str = include_str!("fixtures/pipelines/merge_triage.schema.json");

/// The pack path of [`MERGE_TRIAGE_SCHEMA`].
const MERGE_TRIAGE_SCHEMA_PATH: &str = "kinds/merge_triage.schema.json";

/// The input of the worked example `definitions`, with a pack `@mintswarm/pipeline` that holds
/// every file it references, the merge triage schema with its real bytes, and an empty document.
fn worked_example_input(definitions: &str) -> LoadInput {
    let project = DocumentSet {
        documents: vec![(
            "pipelines/definitions.yaml".to_owned(),
            parse_yaml(definitions).expect("the worked example is YAML"),
        )],
        listing: [listed("pipelines/definitions.yaml")].into(),
        contents: Default::default(),
    };
    let mut listing: BTreeMap<String, String> =
        ["pack.yaml", "definitions.yaml"].map(listed).into();
    listing.extend(pack_paths(definitions).iter().map(|path| listed(path)));
    listing.insert(
        MERGE_TRIAGE_SCHEMA_PATH.to_owned(),
        sha256_hex(MERGE_TRIAGE_SCHEMA.as_bytes()),
    );
    let contents = [(
        MERGE_TRIAGE_SCHEMA_PATH.to_owned(),
        MERGE_TRIAGE_SCHEMA.as_bytes().to_vec(),
    )]
    .into();
    let pack = PackInput {
        owner: PackWord::parse("mintswarm").unwrap(),
        manifest: parse_yaml(PACK_YAML).unwrap(),
        documents: vec![(
            "definitions.yaml".to_owned(),
            serde_json::json!({ "version": 1 }),
        )],
        listing,
        contents,
    };
    LoadInput {
        project,
        packs: vec![pack],
    }
}

/// Loads the worked example `definitions` ([`worked_example_input`]).
fn load_worked_example(definitions: &str) -> Result<Ir, LoadFailure> {
    load(worked_example_input(definitions), &worked_example_context())
}

#[test]
fn the_worked_example_loads_and_reports() {
    let result = load_worked_example(DEFINITIONS);
    let ir = result.unwrap_or_else(|failure| panic!("{failure}"));
    assert_eq!(ir.namespace.pipelines.len(), 7);
    assert!(
        ir.calls
            .iter()
            .any(|call| call.target == Target::Builtin && call.call == name("merge"))
    );
    let table = format!("{:?}", ir.table);
    assert!(!table.contains("ParamRef("), "{table}");
    assert!(!table.contains("$param."), "{table}");
    let approve = &ir.table.rows[&CallPath::parse("implementation/plan/approve_plan").unwrap()];
    let Some(Action {
        impl_: ActionImpl::Human { who, .. },
        ..
    }) = &approve.action
    else {
        panic!("`approve_plan` holds a human instance: {approve:?}");
    };
    assert_eq!(who.action, ParamValue::Value("approve_plan".to_owned()));

    let review_cap = CallPath::parse("implementation/implement/write_code/review_cap").unwrap();
    let [cap] = ir.routing.calls[&review_cap].as_slice() else {
        panic!(
            "one `review_cap` entry: {:?}",
            ir.routing.calls[&review_cap]
        );
    };
    assert_eq!(cap.reach, Reach::Exceeded);
    assert_eq!(cap.limit, LimitLevel::Outside);
    let continues = &cap.routing.outcomes[&Outcome::parse("continue").unwrap()];
    assert_eq!(continues.source, RouteSource::Action);
    assert_eq!(continues.chain, Chain(vec![ChainEntry::DoStep]));

    let draft = CallPath::parse("implementation/implement/push/open_draft_pr").unwrap();
    let branch_gone = Outcome::parse("branch_gone").unwrap();
    for call in &ir.routing.calls[&draft] {
        let route = &call.routing.outcomes[&branch_gone];
        assert_eq!(route.source, RouteSource::Site);
        assert_eq!(route.chain, Chain(vec![ChainEntry::Stop]));
    }

    let implement = &ir.loops.lists[&EntryRef::new(EntryCategory::Action, "implement_stage")];
    let counters: Vec<(String, String, usize)> = implement
        .counters
        .iter()
        .map(|c| (c.guarded.to_string(), c.from.to_string(), c.rank))
        .collect();
    assert_eq!(
        counters,
        [
            ("write_code".to_owned(), "review_code".to_owned(), 0),
            ("write_code".to_owned(), "run_gates".to_owned(), 1),
            ("write_code".to_owned(), "write_code".to_owned(), 2),
        ]
    );

    let plan_stage = &ir.assignment.frames[&CallPath::parse("implementation/plan").unwrap()];
    let verdict = plan_stage
        .reads
        .iter()
        .find(|read| {
            read.reader == CallPath::parse("implementation/plan/plan_package").unwrap()
                && read.input == name("verdict")
        })
        .unwrap_or_else(|| panic!("`plan_package` reads `verdict`: {:?}", plan_stage.reads));
    assert_eq!(
        verdict.reference,
        ArtefactRef::parse("check_verdict:verdict").unwrap()
    );
    assert_eq!(verdict.direction, Direction::Forward);
    let implementation = &ir.assignment.frames[&CallPath::parse("implementation").unwrap()];
    assert!(implementation.reaches_open_draft_pr, "through `implement`");
    assert!(
        implementation.reaches_rematch,
        "through `analyse`'s `split`"
    );

    let report = |pipeline: &str| &ir.reports[&name(pipeline)];
    let reached = |pipeline: &str, safeguard: Safeguard| -> Option<Vec<String>> {
        report(pipeline)
            .left_out
            .iter()
            .find(|left| left.safeguard == safeguard)
            .map(|left| left.reached.iter().map(ToString::to_string).collect())
    };
    assert_eq!(
        reached("resolve_conflict", Safeguard::ReviewBeforeMerge),
        Some(vec!["resolve_conflict/land/merge".to_owned()]),
        "the `clean` skip and the `landing_floor` hit reach `merge` unreviewed"
    );
    for pipeline in [
        "implementation",
        "fix_checks",
        "address_changes",
        "design",
        "plan",
    ] {
        assert_eq!(
            reached(pipeline, Safeguard::ReviewBeforeMerge),
            None,
            "{pipeline}"
        );
    }
    for pipeline in [
        "implementation",
        "plan",
        "fix_checks",
        "resolve_conflict",
        "address_changes",
    ] {
        assert!(
            reached(pipeline, Safeguard::ApprovalBeforeImplementation).is_some(),
            "{pipeline}"
        );
    }
    for pipeline in ["design", "external_review"] {
        assert_eq!(
            reached(pipeline, Safeguard::ApprovalBeforeImplementation),
            None,
            "{pipeline}"
        );
    }
    assert!(ir.reports.values().all(|r| r.dangerously_auto.is_empty()));

    let state_at = |at: &str| -> Vec<&'static str> {
        let at = CallPath::parse(at).unwrap();
        report(at.0[0].as_str())
            .states
            .iter()
            .filter(|call| call.path == at)
            .map(|call| call.state.state().as_str())
            .collect()
    };
    assert_eq!(state_at("implementation/land/merge"), ["awaiting merge"]);
    assert_eq!(
        state_at("implementation/plan/approve_plan"),
        ["awaiting approval"]
    );
    assert_eq!(
        state_at("implementation/implement/write_code"),
        ["implementing"]
    );

    let stated: BTreeSet<CallPath> = ir
        .reports
        .values()
        .flat_map(|r| r.states.iter().map(|call| call.path.clone()))
        .collect();
    let sequence = |path: &CallPath| {
        ir.routing.calls[path].iter().all(|call| {
            ir.namespace
                .actions
                .get(&call.site.call)
                .is_some_and(|defined| matches!(defined.value.impl_, ActionImpl::Sequence { .. }))
        })
    };
    let routed: BTreeSet<CallPath> = ir
        .routing
        .calls
        .keys()
        .filter(|path| !sequence(path))
        .cloned()
        .collect();
    assert_eq!(stated, routed);
}

/// Loads the one-document fixture `text` as `pipelines/<file>` through phase 7.
fn load_fixture(file: &str, text: &str) -> Result<Ir, LoadFailure> {
    let path = format!("pipelines/{file}");
    let project = DocumentSet {
        documents: vec![(path.clone(), parse_yaml(text).expect("the fixture is YAML"))],
        listing: [listed(&path)].into(),
        contents: Default::default(),
    };
    Driver::through(Phase::ASSIGNMENT).run(
        LoadInput {
            project,
            packs: Vec::new(),
        },
        &LoadContext::default(),
    )
}

/// Loads the adversarial fixture `text` as `pipelines/<file>`, which must fail `phase` with one
/// error of `code` in pipeline `p` at `path`.
fn fails_with(file: &str, text: &str, phase: Phase, code: LoadErrorCode, path: &str) {
    let failure = load_fixture(file, text).expect_err("the fixture fails the load");
    assert_eq!(failure.phase, phase, "{failure}");
    assert_eq!(failure.errors.len(), 1, "{failure}");
    let error = &failure.errors[0];
    assert_eq!(error.code, code, "{error}");
    assert_eq!(error.file, SourceFile::project(format!("pipelines/{file}")));
    let entry = error.entry.as_ref().expect("the error names its entry");
    assert_eq!(entry.to_string(), "pipeline p");
    assert_eq!(error.call_path, CallPath::parse(path).unwrap());
}

#[test]
fn the_do_step_outside_human_fixture_fails_phase_5() {
    fails_with(
        "do-step-outside-human.yaml",
        DO_STEP_OUTSIDE_HUMAN,
        Phase::ROUTING,
        LoadErrorCode::MisplacedDoStep,
        "p/write/retry",
    );
}

#[test]
fn the_unguarded_restart_fixture_fails_phase_6() {
    fails_with(
        "unguarded-restart.yaml",
        UNGUARDED_RESTART,
        Phase::TERMINATION,
        LoadErrorCode::UnguardedTransfer,
        "p/check",
    );
}

#[test]
fn the_counter_example_fixture_fails_phase_6() {
    fails_with(
        "reset-outranks-transfer.yaml",
        RESET_OUTRANKS_TRANSFER,
        Phase::TERMINATION,
        LoadErrorCode::ResetRank,
        "p/run_gates",
    );
}

#[test]
fn the_exceeded_reentry_fixture_fails_phase_6() {
    fails_with(
        "exceeded-reenters-loop.yaml",
        EXCEEDED_REENTERS_LOOP,
        Phase::TERMINATION,
        LoadErrorCode::ExceededReentry,
        "p/write",
    );
}

#[test]
fn the_stale_after_restart_fixture_fails_phase_7() {
    fails_with(
        "stale-after-restart.yaml",
        STALE_AFTER_RESTART,
        Phase::ASSIGNMENT,
        LoadErrorCode::UnassignedInput,
        "p/read",
    );
}

#[test]
fn the_stale_after_skip_to_fixture_fails_phase_7() {
    fails_with(
        "stale-after-skip-to.yaml",
        STALE_AFTER_SKIP_TO,
        Phase::ASSIGNMENT,
        LoadErrorCode::UnassignedInput,
        "p/read",
    );
}

#[test]
fn the_stale_after_failover_fixture_fails_phase_7() {
    fails_with(
        "stale-after-failover.yaml",
        STALE_AFTER_FAILOVER,
        Phase::ASSIGNMENT,
        LoadErrorCode::UnassignedInput,
        "p/read",
    );
}

#[test]
fn the_cross_run_absent_in_older_origin_fixture_fails_phase_7_naming_older() {
    let file = "cross-run-absent-in-older-origin.yaml";
    fails_with(
        file,
        CROSS_RUN_ABSENT_IN_OLDER_ORIGIN,
        Phase::ASSIGNMENT,
        LoadErrorCode::CrossRunUnassigned,
        "p/use",
    );
    let failure = load_fixture(file, CROSS_RUN_ABSENT_IN_OLDER_ORIGIN).unwrap_err();
    let error = &failure.errors[0];
    assert!(error.message.contains("`older`"), "{error}");
    assert!(!error.message.contains("`current`"), "{error}");
    assert_eq!(
        error.related,
        [(
            SourceFile::project(format!("pipelines/{file}")),
            CallPath::parse("older").unwrap()
        )],
        "{error}"
    );
}

fn path(text: &str) -> CallPath {
    CallPath::parse(text).unwrap()
}

fn outcome(text: &str) -> Outcome {
    Outcome::parse(text).unwrap()
}

/// The index in `view` of the counter `(guarded, from)`.
fn counter(view: &FrameView, guarded: &str, from: &str) -> usize {
    view.counters
        .iter()
        .position(|c| c.guarded.as_str() == guarded && c.from.as_str() == from)
        .unwrap_or_else(|| panic!("no counter ({guarded}, {from}): {view:#?}"))
}

#[test]
fn the_four_call_construction_passes_phases_8_and_9() {
    let path = "pipelines/four-call.yaml".to_owned();
    let project = DocumentSet {
        documents: vec![(
            path.clone(),
            parse_yaml(FOUR_CALL).expect("the fixture is YAML"),
        )],
        listing: [listed(&path)].into(),
        contents: Default::default(),
    };
    Driver::through(Phase::SECURITY)
        .run(
            LoadInput {
                project,
                packs: Vec::new(),
            },
            &LoadContext::default(),
        )
        .unwrap_or_else(|failure| panic!("{failure}"));
}

#[test]
fn the_four_call_construction_terminates_after_m_restarts_of_b() {
    for m in 1..=4u32 {
        let text = FOUR_CALL.replace("max: 2", &format!("max: {m}"));
        let ir = load_fixture("four-call.yaml", &text).unwrap_or_else(|f| panic!("{f}"));
        let view = FrameView::from_ir(&ir, &path("p")).unwrap_or_else(|e| panic!("{e}"));
        let script = ["a", "b", "c", "d"]
            .into_iter()
            .fold(Script::new(), |script, call| {
                script.with_default(path(&format!("p/{call}")), outcome("done"))
            });
        let run = simulate(&view, &script, 1000).unwrap_or_else(|e| panic!("{e}"));
        let ac = counter(&view, "a", "c");
        let bd = counter(&view, "b", "d");
        assert_eq!(run.ending, Ending::Exit(outcome("x")), "m = {m}: {run:#?}");
        assert_eq!(run.transfers[bd], m, "m = {m}");
        assert_eq!(run.transfers[ac], 3, "m = {m}");
        let cancelled_ac = run
            .trace
            .iter()
            .filter(|e| e.kind == EventKind::TransferCancelled(ac))
            .count();
        let dropped = run
            .trace
            .iter()
            .filter(|e| e.kind == EventKind::HeldDropped(vec![bd]))
            .count();
        assert!(cancelled_ac > 0, "m = {m}");
        assert_eq!(dropped, cancelled_ac, "m = {m}: {run:#?}");
        assert!(
            !run.trace
                .iter()
                .any(|e| matches!(e.kind, EventKind::HeldApplied(_))),
            "m = {m}"
        );
    }
}

/// Runs the worked example's `implementation/implement` with `review_cap` answering `choice` at
/// `review_code`'s bound, and returns the view and the run.
fn review_cap_run(choice: &str) -> (FrameView, Run) {
    let ir = load_worked_example(DEFINITIONS).unwrap_or_else(|failure| panic!("{failure}"));
    let at = path("implementation/implement");
    let view = FrameView::from_ir(&ir, &at).unwrap_or_else(|e| panic!("{e}"));
    let under = |name: &str| path(&format!("implementation/implement/{name}"));
    let mut script = Script::new()
        .with_default(under("write_code"), outcome("done"))
        .with_default(under("run_gates"), outcome("pass"))
        .with_default(under("push"), outcome("done"))
        .with_default(under("check_review"), outcome("stale"))
        .with_default(under("review_code"), outcome("change_request"))
        // After `review_code`'s five change requests, a gate failure raises the gate counter.
        .with_override(under("run_gates"), 6, outcome("fail"))
        .with_override(under("write_code/review_cap"), 1, outcome(choice));
    if choice == "continue" {
        script = script.with_override(under("check_review"), 7, outcome("current"));
    }
    let run = simulate(&view, &script, 1000).unwrap_or_else(|e| panic!("{e}"));
    (view, run)
}

#[test]
fn held_resets_apply_on_do_step_and_drop_on_accept_and_stop() {
    let (view, run) = review_cap_run("continue");
    let gates = counter(&view, "write_code", "run_gates");
    let review = counter(&view, "write_code", "review_code");
    assert_eq!(run.ending, Ending::Exit(outcome("done")), "{run:#?}");
    assert_eq!(run.transfers[review], 5);
    let cancelled = run
        .trace
        .iter()
        .position(|e| e.kind == EventKind::TransferCancelled(review))
        .expect("the sixth change request is cancelled");
    assert_eq!(run.trace[cancelled].counters[gates], 1, "{run:#?}");
    let applied = run
        .trace
        .iter()
        .position(|e| e.kind == EventKind::HeldApplied(vec![gates]))
        .expect("`continue` applies the held reset");
    let step = &run.trace[applied + 1];
    assert_eq!(step.kind, EventKind::DoStep(name("write_code")));
    assert_eq!(step.counters[gates], 0, "{run:#?}");
    assert_eq!(step.counters[review], 5, "{run:#?}");

    for (choice, ending) in [("accept", Ending::Done), ("stop", Ending::Stop)] {
        let (_, run) = review_cap_run(choice);
        assert_eq!(run.ending, ending, "{choice}: {run:#?}");
        let dropped = run
            .trace
            .iter()
            .find(|e| e.kind == EventKind::HeldDropped(vec![gates]))
            .unwrap_or_else(|| panic!("{choice} drops the held reset: {run:#?}"));
        assert_eq!(dropped.counters[gates], 1, "{choice}");
        assert_eq!(run.counters[gates], 1, "{choice}");
        assert!(
            !run.trace
                .iter()
                .any(|e| matches!(e.kind, EventKind::HeldApplied(_))),
            "{choice}"
        );
    }
}

/// The pipelines that land, each with its implement and its land call.
const LANDINGS: [(&str, &str, &str); 4] = [
    ("implementation", "implement", "land"),
    ("fix_checks", "implement", "land_stage"),
    ("resolve_conflict", "implement_stage", "land"),
    ("address_changes", "implement_stage", "land_stage"),
];

/// The reason each landing's escalation gives.
const UNSAFE_LANDING: &str = "Unsafe safety verdict on the landing after the third return";

/// The number of visits `run` made to `at`.
fn visits(run: &Run, at: &CallPath) -> usize {
    run.trace
        .iter()
        .filter(|e| matches!(&e.kind, EventKind::Visit { path, .. } if path == at))
        .count()
}

/// The calls `run` visited once it had cancelled a transfer at the bound of `counter`, in order.
fn visits_after_cancelled(run: &Run, counter: usize) -> Vec<&CallPath> {
    run.trace
        .iter()
        .skip_while(|e| e.kind != EventKind::TransferCancelled(counter))
        .filter_map(|e| match &e.kind {
            EventKind::Visit { path, .. } => Some(path),
            _ => None,
        })
        .collect()
}

/// Runs the worked example's `implementation/plan` with two review rounds per plan, a person who
/// approves, and the `check_verdict` outcomes `verdicts`, then `above_threshold`.
fn plan_stage_run(verdicts: &[&str]) -> (FrameView, Run) {
    let ir = load_worked_example(DEFINITIONS).unwrap_or_else(|failure| panic!("{failure}"));
    let view =
        FrameView::from_ir(&ir, &path("implementation/plan")).unwrap_or_else(|e| panic!("{e}"));
    let under = |name: &str| path(&format!("implementation/plan/{name}"));
    let mut script = Script::new()
        .with_default(under("write_plan"), outcome("done"))
        .with_default(under("review_plan"), outcome("no_findings"))
        .with_default(under("plan_floor"), outcome("clean"))
        .with_default(under("check_verdict"), outcome("above_threshold"))
        .with_default(under("plan_package"), outcome("done"))
        .with_default(under("approve_plan"), outcome("approve"))
        .with_default(under("plan_glossary"), outcome("done"))
        .with_default(under("land_glossary"), outcome("done"));
    for (index, verdict) in verdicts.iter().enumerate() {
        let visit = u32::try_from(index).unwrap() + 1;
        script = script
            .with_override(
                under("review_plan"),
                2 * visit - 1,
                outcome("change_request"),
            )
            .with_override(under("check_verdict"), visit, outcome(verdict));
    }
    let run = simulate(&view, &script, 1000).unwrap_or_else(|e| panic!("{e}"));
    (view, run)
}

#[test]
fn an_unsafe_plan_returns_to_its_maker_three_times_and_then_a_person_decides() {
    let (view, run) = plan_stage_run(&["unsafe"; 4]);
    let under = |name: &str| path(&format!("implementation/plan/{name}"));
    let returns = counter(&view, "write_plan", "check_verdict");
    let reviews = counter(&view, "write_plan", "review_plan");
    let changes = counter(&view, "write_plan", "approve_plan");
    assert!(
        changes < returns && returns < reviews,
        "{:?}",
        view.counters
    );
    assert_eq!(view.counters[returns].max, 3);
    assert_eq!(run.ending, Ending::Done, "{run:#?}");
    assert_eq!(run.transfers[returns], 3, "{run:#?}");
    assert_eq!(run.transfers[reviews], 4, "one review round per plan");
    let ahead: Vec<_> = run
        .trace
        .iter()
        .filter(|e| e.kind == EventKind::TransferAhead(returns))
        .collect();
    assert_eq!(ahead.len(), 3);
    for event in ahead {
        assert_eq!(event.counters[reviews], 0, "fresh review rounds: {run:#?}");
    }
    assert_eq!(
        visits_after_cancelled(&run, returns)[..2],
        [&under("plan_package"), &under("approve_plan")],
        "{run:#?}"
    );
    assert_eq!(visits(&run, &under("approve_plan")), 1);
}

#[test]
fn a_plan_judged_safe_after_one_return_skips_the_person() {
    let (view, run) = plan_stage_run(&["unsafe"]);
    let returns = counter(&view, "write_plan", "check_verdict");
    assert_eq!(run.ending, Ending::Done, "{run:#?}");
    assert_eq!(run.transfers[returns], 1);
    assert_eq!(visits(&run, &path("implementation/plan/approve_plan")), 0);
}

/// The decompose stage of each pipeline that has one.
const DECOMPOSE_STAGES: [&str; 2] = ["plan/decompose_stage", "design/decompose_stage"];

/// Runs the worked example's decompose stage at `stage` with a person who approves and the first
/// `returns` verdicts `unsafe`, then `above_threshold`.
fn decompose_stage_run(stage: &str, returns: u32) -> (FrameView, Run) {
    let ir = load_worked_example(DEFINITIONS).unwrap_or_else(|failure| panic!("{failure}"));
    let view = FrameView::from_ir(&ir, &path(stage)).unwrap_or_else(|e| panic!("{e}"));
    let under = |name: &str| path(&format!("{stage}/{name}"));
    let mut script = Script::new()
        .with_default(under("decompose"), outcome("done"))
        .with_default(under("decomposition_floor"), outcome("clean"))
        .with_default(under("check_verdict"), outcome("above_threshold"))
        .with_default(under("decomposition_package"), outcome("done"))
        .with_default(under("approve_decomposition"), outcome("approve"))
        .with_default(under("file_tickets"), outcome("done"))
        .with_default(under("await_children"), outcome("done"))
        .with_default(under("close_issue"), outcome("done"));
    for visit in 1..=returns {
        script = script.with_override(under("check_verdict"), visit, outcome("unsafe"));
    }
    let run = simulate(&view, &script, 1000).unwrap_or_else(|e| panic!("{e}"));
    (view, run)
}

#[test]
fn an_unsafe_decomposition_returns_to_its_maker_three_times_and_then_a_person_decides() {
    for stage in DECOMPOSE_STAGES {
        let (view, run) = decompose_stage_run(stage, 4);
        let under = |name: &str| path(&format!("{stage}/{name}"));
        let returns = counter(&view, "decompose", "check_verdict");
        let changes = counter(&view, "decompose", "approve_decomposition");
        assert!(changes < returns, "{stage}: {:?}", view.counters);
        assert_eq!(view.counters[returns].max, 3, "{stage}");
        assert_eq!(run.ending, Ending::Done, "{stage}: {run:#?}");
        assert_eq!(run.transfers[returns], 3, "{stage}");
        assert_eq!(visits(&run, &under("decompose")), 4, "{stage}");
        assert_eq!(
            visits_after_cancelled(&run, returns)[..2],
            [
                &under("decomposition_package"),
                &under("approve_decomposition")
            ],
            "{stage}: {run:#?}"
        );
    }
}

#[test]
fn a_decomposition_judged_safe_after_one_return_skips_the_person() {
    for stage in DECOMPOSE_STAGES {
        let (view, run) = decompose_stage_run(stage, 1);
        let returns = counter(&view, "decompose", "check_verdict");
        assert_eq!(run.ending, Ending::Done, "{stage}: {run:#?}");
        assert_eq!(run.transfers[returns], 1, "{stage}");
        let person = path(&format!("{stage}/approve_decomposition"));
        assert_eq!(visits(&run, &person), 0, "{stage}");
    }
}

/// Runs the worked example's `pipeline` from its first call with `land` returning `unsafe` on its
/// first `returns` visits, then `done`.
fn landing_run(pipeline: &str, implement: &str, land: &str, returns: u32) -> (FrameView, Run) {
    let ir = load_worked_example(DEFINITIONS).unwrap_or_else(|failure| panic!("{failure}"));
    let view = FrameView::from_ir(&ir, &path(pipeline)).unwrap_or_else(|e| panic!("{e}"));
    let under = |name: &str| path(&format!("{pipeline}/{name}"));
    let mut script = Script::new()
        .with_default(under("analyse"), outcome("done"))
        .with_default(under("plan"), outcome("done"))
        .with_default(under("merge_work_branch"), outcome("conflicts"))
        .with_default(under(implement), outcome("done"))
        .with_default(under(land), outcome("done"))
        .with_default(under(&format!("{implement}/escalate")), outcome("done"));
    for visit in 1..=returns {
        script = script.with_override(under(land), visit, outcome("unsafe"));
    }
    let run = simulate(&view, &script, 1000).unwrap_or_else(|e| panic!("{e}"));
    (view, run)
}

#[test]
fn an_unsafe_landing_returns_to_its_maker_three_times_and_then_escalates() {
    for (pipeline, implement, land) in LANDINGS {
        let (view, run) = landing_run(pipeline, implement, land, 4);
        let returns = counter(&view, implement, land);
        assert_eq!(view.counters[returns].max, 3, "{pipeline}");
        assert_eq!(run.ending, Ending::Stop, "{pipeline}: {run:#?}");
        assert_eq!(run.transfers[returns], 3, "{pipeline}");
        let implement = path(&format!("{pipeline}/{implement}"));
        assert_eq!(visits(&run, &implement), 4, "{pipeline}");
        let last = run
            .trace
            .iter()
            .rev()
            .take(2)
            .map(|e| e.kind.clone())
            .collect::<Vec<_>>();
        assert_eq!(
            last,
            [
                EventKind::Visit {
                    path: path(&format!("{implement}/escalate")),
                    outcome: outcome("done"),
                },
                EventKind::TransferCancelled(returns),
            ],
            "{pipeline}"
        );
    }
}

#[test]
fn a_landing_judged_safe_after_one_return_ends_as_before() {
    for (pipeline, implement, land) in LANDINGS {
        let (view, run) = landing_run(pipeline, implement, land, 1);
        assert_eq!(run.ending, Ending::Done, "{pipeline}: {run:#?}");
        assert_eq!(
            run.transfers[counter(&view, implement, land)],
            1,
            "{pipeline}"
        );
        assert_eq!(
            visits(&run, &path(&format!("{pipeline}/{implement}/escalate"))),
            0,
            "{pipeline}"
        );
    }
}

#[test]
fn the_verdict_reaches_each_maker_of_the_worked_example() {
    let ir = load_worked_example(DEFINITIONS).unwrap_or_else(|failure| panic!("{failure}"));
    let program = compile_worked_example(DEFINITIONS);
    let bound = |at: &str| -> Vec<Value> {
        program.calls[&path(at)]
            .occurrences
            .iter()
            .map(|o| serde_json::to_value(&o.site.with[&name("verdict")]).unwrap())
            .collect()
    };
    let read = |frame: &str, reader: &str| {
        ir.assignment.frames[&path(frame)]
            .reads
            .iter()
            .find(|read| read.reader == path(reader) && read.input == name("verdict"))
            .map(|read| (read.reference.to_string(), read.direction))
            .unwrap_or_else(|| panic!("`{reader}` reads a verdict"))
    };
    let check = "check_verdict:verdict";
    for (stage, maker, package) in [
        ("implementation/plan", "write_plan", "plan_package"),
        (DECOMPOSE_STAGES[0], "decompose", "decomposition_package"),
        (DECOMPOSE_STAGES[1], "decompose", "decomposition_package"),
    ] {
        let maker = format!("{stage}/{maker}");
        assert_eq!(bound(&maker), [check], "{stage}");
        for (reader, direction) in [
            (maker, Direction::Backward),
            (format!("{stage}/{package}"), Direction::Forward),
        ] {
            assert_eq!(
                read(stage, &reader),
                (check.to_owned(), direction),
                "{reader}"
            );
        }
    }
    for (pipeline, implement, land) in LANDINGS {
        let maker = format!("{pipeline}/{implement}");
        let verdict = format!("{land}:verdict");
        assert_eq!(bound(&maker), [verdict.as_str()], "{pipeline}");
        assert_eq!(
            read(pipeline, &maker),
            (verdict, Direction::Backward),
            "{pipeline}"
        );
        assert_eq!(
            bound(&format!("{maker}/write_code")),
            ["$in.verdict"],
            "{pipeline}"
        );
        let land = &ir.assignment.frames[&path(&format!("{pipeline}/{land}"))];
        let exit = &land.exits[&outcome("unsafe")];
        assert!(
            !exit.declared.contains(&name("verdict")),
            "{pipeline}: {exit:?}"
        );
    }
}

#[test]
fn each_landing_escalates_its_fourth_unsafe_verdict_with_the_reason() {
    let program = compile_worked_example(DEFINITIONS);
    for (pipeline, implement, _) in LANDINGS {
        let escalate = format!("{pipeline}/{implement}/escalate");
        let reasons: Vec<_> = program.calls[&path(&escalate)]
            .occurrences
            .iter()
            .filter_map(|o| o.site.params.get(&name("reason")))
            .map(|reason| serde_json::to_value(reason).unwrap())
            .collect();
        assert_eq!(reasons, [UNSAFE_LANDING], "{pipeline}");
    }
}

/// Runs the implement call at `at` with `write_code` returning `agents_component_missing` on
/// `stops`, its other visits `done`, the first gate run failing and nothing to review.
fn missing_component_run(at: &str, stops: &[u32]) -> (FrameView, Run) {
    let ir = load_worked_example(DEFINITIONS).unwrap_or_else(|failure| panic!("{failure}"));
    let view = FrameView::from_ir(&ir, &path(at)).unwrap_or_else(|e| panic!("{e}"));
    let under = |name: &str| path(&format!("{at}/{name}"));
    let mut script = Script::new()
        .with_default(under("write_code"), outcome("done"))
        .with_default(under("write_code/add_label"), outcome("done"))
        .with_default(under("write_code/escalate"), outcome("done"))
        .with_default(under("run_gates"), outcome("pass"))
        .with_override(under("run_gates"), 1, outcome("fail"))
        .with_default(under("push"), outcome("done"))
        .with_default(under("check_review"), outcome("current"));
    for visit in stops {
        script = script.with_override(
            under("write_code"),
            *visit,
            outcome("agents_component_missing"),
        );
    }
    let run = simulate(&view, &script, 1000).unwrap_or_else(|e| panic!("{e}"));
    (view, run)
}

/// The calls `run` visited, in order, by their paths below `at`.
fn visited(run: &Run, at: &str) -> Vec<String> {
    run.trace
        .iter()
        .filter_map(|e| match &e.kind {
            EventKind::Visit { path, .. } => Some(path.to_string()),
            _ => None,
        })
        .map(|visit| visit[at.len() + 1..].to_owned())
        .collect()
}

#[test]
fn a_missing_agents_component_gets_its_label_and_implement_runs_again() {
    for (pipeline, implement, _) in LANDINGS {
        let at = format!("{pipeline}/{implement}");
        let (view, run) = missing_component_run(&at, &[2]);
        let reruns = counter(&view, "write_code", "write_code");
        let gates = counter(&view, "write_code", "run_gates");
        assert_eq!(view.counters[reruns].max, 1, "{at}");
        assert_eq!(run.ending, Ending::Exit(outcome("done")), "{at}: {run:#?}");
        assert_eq!(run.transfers[reruns], 1, "{at}");
        assert_eq!(run.counters[gates], 1, "{at}: the gate count is kept");
        assert_eq!(
            visited(&run, &at),
            [
                "write_code",
                "run_gates",
                "write_code",
                "write_code/add_label",
                "write_code",
                "run_gates",
                "push",
                "check_review",
            ],
            "{at}"
        );
    }
}

#[test]
fn a_second_stop_for_the_agents_component_escalates_and_stops() {
    for (pipeline, implement, _) in LANDINGS {
        let at = format!("{pipeline}/{implement}");
        let (view, run) = missing_component_run(&at, &[1, 2]);
        let reruns = counter(&view, "write_code", "write_code");
        assert_eq!(run.ending, Ending::Stop, "{at}: {run:#?}");
        assert_eq!(run.transfers[reruns], 1, "{at}");
        assert_eq!(
            visits_after_cancelled(&run, reruns),
            [&path(&format!("{at}/write_code/escalate"))],
            "{at}"
        );
        assert_eq!(
            visited(&run, &at),
            [
                "write_code",
                "write_code/add_label",
                "write_code",
                "write_code/add_label",
                "write_code/escalate",
            ],
            "{at}: the gates never run"
        );
    }
}

#[test]
fn the_label_added_is_the_agents_components_label() {
    let config = parse_yaml(CONFIG_YAML).expect("the conformance config is YAML");
    assert!(
        config["components"].get("agents").is_some(),
        "`agents` is a component"
    );
    let program = compile_worked_example(DEFINITIONS);
    for (pipeline, implement, _) in LANDINGS {
        let at = format!("{pipeline}/{implement}/write_code/add_label");
        let occurrences = &program.calls[&path(&at)].occurrences;
        let components: Vec<Value> = occurrences
            .iter()
            .map(|o| serde_json::to_value(&o.site.params[&name("component")]).unwrap())
            .collect();
        assert_eq!(components, ["agents"], "{at}");
        assert!(
            occurrences
                .iter()
                .all(|o| !o.site.params.contains_key(&name("label"))),
            "{at} names the component, not its label"
        );
    }
}

#[test]
fn the_implement_calls_route_their_statuses_as_before() {
    let ir = load_worked_example(DEFINITIONS).unwrap_or_else(|failure| panic!("{failure}"));
    let caught = |at: &str| -> Vec<(StatusKey, Chain)> {
        ir.routing.calls[&path(at)]
            .iter()
            .flat_map(|call| &call.routing.statuses)
            .filter(|(_, route)| route.source != RouteSource::Unrouted)
            .map(|(status, route)| (*status, route.chain.clone()))
            .collect()
    };
    for (pipeline, implement, _) in LANDINGS {
        let at = format!("{pipeline}/{implement}");
        assert_eq!(caught(&format!("{at}/write_code")), [], "{at}");
        let expected = if pipeline == "implementation" {
            vec![(
                StatusKey::CannotProceed,
                Chain(vec![ChainEntry::Restart(name("plan"))]),
            )]
        } else {
            Vec::new()
        };
        assert_eq!(caught(&at), expected, "{at}");
    }
}

#[test]
fn a_replan_keeps_the_count_of_landing_returns() {
    let pipelines: BTreeMap<Name, Pipeline> = section("pipelines");
    let implement = pipelines[&name("implementation")]
        .calls
        .iter()
        .find(|site| site.as_ == Some(name("implement")))
        .expect("the implementation pipeline implements");
    assert_eq!(
        implement.on_status[&StatusKey::CannotProceed],
        Chain(vec![ChainEntry::Restart(name("plan"))]),
        "no reset"
    );
}

#[test]
fn the_implementation_pipeline_is_the_origin_run_candidate_through_push_after_hook() {
    const FROM: &str = "plan: { provided: origin_run, ref: plan:plan }";
    let first = DEFINITIONS
        .find(FROM)
        .expect("the worked example binds an origin_run ref");
    let mut changed = DEFINITIONS.to_owned();
    changed.replace_range(
        first..first + FROM.len(),
        "plan: { provided: origin_run, ref: plan:nope }",
    );
    let failure = load_worked_example(&changed).expect_err("the ref names no output");
    assert_eq!(failure.phase, Phase(4), "{failure}");
    assert_eq!(failure.errors.len(), 1, "{failure}");
    let error = &failure.errors[0];
    assert_eq!(error.code, LoadErrorCode::CrossRunRef);
    assert_eq!(
        error.call_path,
        CallPath::parse("fix_checks/implement").unwrap()
    );
    assert!(error.message.contains("`implementation`"), "{error}");
}

/// The one-document input of the fixture `text` as `pipelines/<file>`.
fn fixture_input(file: &str, text: &str) -> LoadInput {
    let path = format!("pipelines/{file}");
    LoadInput {
        project: DocumentSet {
            documents: vec![(path.clone(), parse_yaml(text).expect("the fixture is YAML"))],
            listing: [listed(&path)].into(),
            contents: Default::default(),
        },
        packs: Vec::new(),
    }
}

/// Compiles the one-document fixture `text` as `pipelines/<file>` with the default context.
fn compile_fixture(file: &str, text: &str) -> Result<CompiledProgram, Vec<LoadError>> {
    compile(fixture_input(file, text), &LoadContext::default())
}

/// Compiles the worked example `definitions` ([`worked_example_input`]).
fn compile_worked_example(definitions: &str) -> CompiledProgram {
    compile(worked_example_input(definitions), &worked_example_context())
        .unwrap_or_else(|errors| panic!("the worked example compiles: {errors:#?}"))
}

#[test]
fn the_worked_example_compiles() {
    let program = compile_worked_example(DEFINITIONS);
    // A deliberate change of the program's form updates these two values.
    assert_eq!(
        (program.canonical_bytes().len(), program.sha256()),
        (
            358_970,
            "6cd5f7ae9270f76f08cc4583b0a4eb34f6da5e56a6bf8e0e2abd25cf096414e0".to_owned()
        ),
        "the worked example compiles to the same bytes"
    );
    assert_eq!(program.pipelines.len(), 7);
}

/// Every call path `error` names, its own first.
fn named_paths(error: &LoadError) -> BTreeSet<String> {
    std::iter::once(&error.call_path)
        .chain(error.related.iter().map(|(_, path)| path))
        .map(ToString::to_string)
        .collect()
}

#[test]
fn the_worked_example_fails_under_a_ceiling_without_shell() {
    let mut ceiling = Ceiling::open();
    ceiling.capabilities.remove(&Capability::Shell);
    let context = worked_example_context().with_ceiling(ContextCeiling::Read(ceiling));
    let failure = load(worked_example_input(DEFINITIONS), &context).expect_err("the load fails");
    assert_eq!(failure.phase, Phase::SECURITY, "{failure}");
    assert_eq!(failure.errors.len(), 8, "{failure}");
    assert!(
        failure
            .errors
            .iter()
            .all(|error| error.code == LoadErrorCode::CapabilityBeyondCeiling),
        "{failure}"
    );

    let assessor = EntryRef::new(EntryCategory::Agent, "assessor");
    let error = failure
        .errors
        .iter()
        .find(|error| error.entry.as_ref() == Some(&assessor))
        .expect("the assessor's error");
    assert_eq!(
        error.file,
        SourceFile::project("pipelines/definitions.yaml")
    );
    // Every assessment of the example is an agent action of the assessor.
    let verdicts: BTreeSet<String> = load_worked_example(DEFINITIONS)
        .unwrap_or_else(|failure| panic!("{failure}"))
        .verdicts
        .iter()
        .map(|verdict| verdict.path.to_string())
        .collect();
    assert!(verdicts.len() > 1, "{verdicts:?}");
    assert_eq!(named_paths(error), verdicts);
    for path in &verdicts {
        assert!(error.message.contains(path), "{path}: {error}");
    }
}

#[test]
fn the_worked_example_keeps_its_approving_outcomes() {
    let program = compile_worked_example(DEFINITIONS);
    let approves = |action: &str| -> Vec<String> {
        let ActionImpl::Human { approves, .. } = &program.actions[&name(action)].impl_ else {
            panic!("`{action}` is a human action");
        };
        approves.iter().map(Outcome::to_string).collect()
    };
    assert_eq!(approves("approve"), ["approve"]);
    assert_eq!(approves("approve_pr"), ["approve"]);
    assert!(approves("review_cap").is_empty());
    assert!(approves("external_steps").is_empty());
}

#[test]
fn the_worked_example_gives_each_output_its_kind_check() {
    let program = compile_worked_example(DEFINITIONS);
    let template = &program.manifest["@mintswarm/pipeline/templates/merge_triage.md"];
    assert_eq!(
        program.outputs[&name("merge_triage")][&name("triage")],
        KindCheck::Custom {
            frontmatter: FrontmatterCheck::Schema(Sha256(sha256_hex(
                MERGE_TRIAGE_SCHEMA.as_bytes()
            ))),
            template: Some(Sha256(template.sha256.clone())),
            outcome: Some(name("verdict")),
        }
    );
    assert_eq!(
        program.outputs[&name("review")][&name("findings")],
        KindCheck::Builtin(ArtefactKind::ReviewResult)
    );
    for (action, defined) in &program.actions {
        for output in defined.outputs.keys() {
            assert!(
                program
                    .outputs
                    .get(action)
                    .is_some_and(|checks| checks.contains_key(output)),
                "{action}:{output}"
            );
        }
    }
}

#[test]
fn the_four_call_construction_compiles_and_terminates_after_m_restarts_of_b() {
    for m in 1..=4u32 {
        let text = FOUR_CALL.replace("max: 2", &format!("max: {m}"));
        let program = compile_fixture("four-call.yaml", &text)
            .unwrap_or_else(|errors| panic!("m = {m}: {errors:#?}"));
        let view = FrameView::from_program(&program, &path("p")).unwrap_or_else(|e| panic!("{e}"));
        let ir = load_fixture("four-call.yaml", &text).unwrap_or_else(|f| panic!("{f}"));
        assert_eq!(
            view,
            FrameView::from_ir(&ir, &path("p")).unwrap_or_else(|e| panic!("{e}")),
            "m = {m}"
        );
        let script = ["a", "b", "c", "d"]
            .into_iter()
            .fold(Script::new(), |script, call| {
                script.with_default(path(&format!("p/{call}")), outcome("done"))
            });
        let run = simulate(&view, &script, 1000).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(run.ending, Ending::Exit(outcome("x")), "m = {m}: {run:#?}");
        assert_eq!(run.transfers[counter(&view, "b", "d")], m, "m = {m}");
    }
}

/// The worked example `definitions` split over two project documents, each with `version: 1`:
/// the second holds the pipelines from `split` on, the first everything else.
fn split_worked_example(definitions: &str, split: usize) -> (Value, Value) {
    let mut first = parse_yaml(definitions).expect("the worked example is YAML");
    let pipelines = first["pipelines"]
        .as_object_mut()
        .expect("the worked example has pipelines");
    let names: Vec<String> = pipelines.keys().skip(split).cloned().collect();
    let mut moved = serde_json::Map::new();
    for name in names {
        let pipeline = pipelines.remove(&name).expect("the name is a key");
        moved.insert(name, pipeline);
    }
    let second = serde_json::json!({ "version": 1, "pipelines": moved });
    (first, second)
}

/// Compiles the worked example from `documents`, listed in `listing`'s order.
fn compile_documents(documents: Vec<(String, Value)>, listing: Vec<String>) -> CompiledProgram {
    let mut input = worked_example_input(DEFINITIONS);
    let listing = listing.iter().map(|path| listed(path)).collect();
    input.project = DocumentSet {
        documents,
        listing,
        contents: Default::default(),
    };
    compile(input, &worked_example_context())
        .unwrap_or_else(|errors| panic!("the split worked example compiles: {errors:#?}"))
}

/// The settings tree of the verdict fixture, its keys written in the order `yaml` gives.
fn verdict_context(yaml: &str) -> LoadContext {
    LoadContext::default().with_settings(parse_yaml(yaml).expect("the settings are YAML"))
}

#[test]
fn compiling_in_other_orders_gives_the_same_bytes_and_sha256() {
    let whole = compile_worked_example(DEFINITIONS);
    let (first, second) = split_worked_example(DEFINITIONS, 3);
    let a = ("pipelines/a.yaml".to_owned(), first);
    let b = ("pipelines/b.yaml".to_owned(), second);
    let forwards = compile_documents(vec![a.clone(), b.clone()], vec![a.0.clone(), b.0.clone()]);
    let backwards = compile_documents(vec![b.clone(), a.clone()], vec![b.0, a.0]);
    assert_eq!(forwards.canonical_bytes(), backwards.canonical_bytes());
    assert_eq!(forwards.canonical_bytes(), whole.canonical_bytes());
    assert_eq!(forwards.sha256(), whole.sha256());
    assert_eq!(backwards.sha256(), whole.sha256());
    for program in [&forwards, &backwards] {
        assert_eq!(program.settings, whole.settings);
        assert_eq!(program.manifest, whole.manifest);
    }

    let settings = "approval: { plan: { mode: judged, threshold: 80 } }";
    let reordered = "approval: { plan: { threshold: 80, mode: judged } }";
    let compiled: Vec<CompiledProgram> = [VERDICT_SETTINGS, VERDICT_SETTINGS_REORDERED]
        .into_iter()
        .flat_map(|text| {
            [settings, reordered].map(|tree| {
                compile(fixture_input("v.yaml", text), &verdict_context(tree))
                    .unwrap_or_else(|errors| panic!("the verdict fixture compiles: {errors:#?}"))
            })
        })
        .collect();
    for program in &compiled[1..] {
        assert_eq!(program.canonical_bytes(), compiled[0].canonical_bytes());
        assert_eq!(program.sha256(), compiled[0].sha256());
    }

    let other_threshold = compile(
        fixture_input("v.yaml", VERDICT_SETTINGS),
        &verdict_context("approval: { plan: { mode: judged, threshold: 81 } }"),
    )
    .unwrap_or_else(|errors| panic!("{errors:#?}"));
    assert_ne!(other_threshold.sha256(), compiled[0].sha256());

    let anchor = "merge_triager: { model: haiku";
    assert!(DEFINITIONS.contains(anchor));
    let other_model = DEFINITIONS.replace(anchor, "merge_triager: { model: sonnet");
    assert_ne!(
        compile_worked_example(&other_model).sha256(),
        whole.sha256()
    );

    let anchor = "  assess_plan:\n    impl: { kind: agent, agent: assessor }";
    assert!(DEFINITIONS.contains(anchor));
    let other_agent = DEFINITIONS.replace(
        anchor,
        "  assess_plan:\n    impl: { kind: agent, agent: reviewer }",
    );
    assert_ne!(
        compile_worked_example(&other_agent).sha256(),
        whole.sha256(),
        "an action named only through an action-valued parameter is in the bytes"
    );
}

#[test]
fn every_section_16_fixture_fails_compile_naming_file_entry_and_call_path() {
    let fixtures = [
        (
            "do-step-outside-human.yaml",
            DO_STEP_OUTSIDE_HUMAN,
            LoadErrorCode::MisplacedDoStep,
            "p/write/retry",
        ),
        (
            "unguarded-restart.yaml",
            UNGUARDED_RESTART,
            LoadErrorCode::UnguardedTransfer,
            "p/check",
        ),
        (
            "reset-outranks-transfer.yaml",
            RESET_OUTRANKS_TRANSFER,
            LoadErrorCode::ResetRank,
            "p/run_gates",
        ),
        (
            "exceeded-reenters-loop.yaml",
            EXCEEDED_REENTERS_LOOP,
            LoadErrorCode::ExceededReentry,
            "p/write",
        ),
        (
            "stale-after-restart.yaml",
            STALE_AFTER_RESTART,
            LoadErrorCode::UnassignedInput,
            "p/read",
        ),
        (
            "stale-after-skip-to.yaml",
            STALE_AFTER_SKIP_TO,
            LoadErrorCode::UnassignedInput,
            "p/read",
        ),
        (
            "stale-after-failover.yaml",
            STALE_AFTER_FAILOVER,
            LoadErrorCode::UnassignedInput,
            "p/read",
        ),
        (
            "cross-run-absent-in-older-origin.yaml",
            CROSS_RUN_ABSENT_IN_OLDER_ORIGIN,
            LoadErrorCode::CrossRunUnassigned,
            "p/use",
        ),
    ];
    for (file, text, code, at) in fixtures {
        let errors = compile_fixture(file, text).expect_err("the fixture fails compile");
        assert_eq!(errors.len(), 1, "{file}: {errors:#?}");
        let error = &errors[0];
        assert_eq!(error.code, code, "{file}: {error}");
        assert_eq!(
            error.file,
            SourceFile::project(format!("pipelines/{file}")),
            "{file}"
        );
        let entry = error.entry.as_ref().expect("the error names its entry");
        assert_eq!(entry.to_string(), "pipeline p", "{file}");
        assert_eq!(error.call_path, path(at), "{file}");
    }
}

#[test]
fn every_call_path_has_one_entry_with_its_routing_guards_bindings_timeouts_and_state() {
    let ir = load_worked_example(DEFINITIONS).unwrap_or_else(|failure| panic!("{failure}"));
    let program = CompiledProgram::from_ir(&ir);
    assert_eq!(program, compile_worked_example(DEFINITIONS));
    assert!(
        program.calls.keys().eq(ir.routing.calls.keys()),
        "one entry per call path of the routing table"
    );
    assert!(
        ir.table
            .rows
            .keys()
            .all(|row| program.calls.contains_key(row))
    );
    for (at, routed) in &ir.routing.calls {
        let entry = &program.calls[at];
        assert_eq!(entry.occurrences.len(), routed.len(), "{at}");
        for call in routed {
            let found: Vec<_> = entry
                .occurrences
                .iter()
                .filter(|o| o.site == call.site && o.reach == call.reach && o.limit == call.limit)
                .collect();
            assert_eq!(found.len(), 1, "{at}");
            assert_eq!(found[0].routing, call.routing, "{at}");
            assert_eq!(found[0].site.with, call.site.with, "{at}");
            assert_eq!(found[0].site.timeouts, call.site.timeouts, "{at}");
            assert_eq!(found[0].site.timeout, call.site.timeout, "{at}");
        }
    }
    let mut guarded = 0;
    for (at, row) in &ir.table.rows {
        let loops = ir.loops.get(&row.entry).expect("every call list has loops");
        let name = row.site.as_.as_ref().unwrap_or(&row.site.call);
        let (_, parent) = at.0.split_last().expect("a row's path has its pipeline");
        let parent = CallPath(parent.to_vec());
        let holding = (parent.0.len() > 1).then(|| &ir.table.rows[&parent].site);
        for occurrence in program.calls[at]
            .occurrences
            .iter()
            .filter(|o| o.site == row.site)
        {
            assert_eq!(occurrence.action, row.action, "{at}");
            let expected: Vec<(Name, u32, usize, usize)> = row
                .site
                .rounds
                .iter()
                .filter_map(|rounds| {
                    let index = loops.counter(name, &rounds.from)?;
                    Some((
                        rounds.from.clone(),
                        rounds.max,
                        index,
                        loops.counters[index].rank,
                    ))
                })
                .collect();
            let got = guards_in(occurrence, &parent, holding);
            assert_eq!(got, expected, "{at}");
            guarded += got.len();
            if matches!(
                row.action.as_ref().map(|a| &a.impl_),
                Some(ActionImpl::Sequence { .. })
            ) {
                assert!(
                    occurrence.places.iter().all(|place| place.state.is_none()),
                    "a sequence call has no state: {at}"
                );
            }
        }
    }
    assert!(guarded > 0, "the worked example has guards");
    for (pipeline, report) in &ir.reports {
        for stated in &report.states {
            let matching = program.calls[&stated.path]
                .occurrences
                .iter()
                .filter(|o| {
                    o.site == stated.site
                        && o.reach == stated.reach
                        && o.limit == stated.limit
                        && o.places.iter().any(|p| p.state == Some(stated.state))
                })
                .count();
            assert_eq!(matching, 1, "{pipeline}: {}", stated.path);
        }
    }
    every_place_names_a_frame(&program);
    let verdicts: Vec<_> = program
        .calls
        .values()
        .flat_map(|entry| &entry.occurrences)
        .filter(|o| o.site.call == name("check_verdict"))
        .collect();
    let sites: Vec<&CallSite> = verdicts.iter().fold(Vec::new(), |mut sites, o| {
        if !sites.contains(&&o.site) {
            sites.push(&o.site);
        }
        sites
    });
    assert_eq!(
        sites.len(),
        3,
        "the worked example's three check_verdict sites"
    );
    for occurrence in verdicts {
        let verdict = occurrence
            .verdict
            .as_ref()
            .expect("a check_verdict call has a verdict");
        assert_eq!((&verdict.mode, &verdict.threshold), (&None, &None));
    }
}

#[test]
fn check_verdict_entries_hold_their_resolved_mode_and_threshold() {
    let input = fixture_input("v.yaml", VERDICT_SETTINGS);
    let context = verdict_context("approval: { plan: { mode: judged, threshold: 80 } }");
    let program = compile(input.clone(), &context).unwrap_or_else(|errors| panic!("{errors:#?}"));
    let ir = load(input, &context).unwrap_or_else(|failure| panic!("{failure}"));
    assert_eq!(ir.verdicts.len(), 3);
    let reference = |text: &str| SettingRef::parse(text).unwrap();
    for verdict in &ir.verdicts {
        let occurrences: Vec<_> = program.calls[&verdict.path]
            .occurrences
            .iter()
            .filter(|o| o.site == verdict.site)
            .collect();
        assert!(!occurrences.is_empty(), "{}", verdict.path);
        for occurrence in occurrences {
            let resolved = occurrence.verdict.as_ref().expect("the call has a verdict");
            assert_eq!(resolved.mode, verdict.mode, "{}", verdict.path);
            assert_eq!(resolved.threshold, verdict.threshold, "{}", verdict.path);
        }
        let mode = verdict.mode.as_ref().expect("every site gives a mode");
        let threshold = verdict
            .threshold
            .as_ref()
            .expect("every site gives a threshold");
        if verdict.path == path("p/third") {
            assert_eq!((mode.value, mode.setting.clone()), (Mode::Judged, None));
            assert_eq!((threshold.value, threshold.setting.clone()), (70, None));
        } else {
            assert_eq!(
                (mode.value, mode.setting.clone()),
                (Mode::Judged, Some(reference("$setting.approval.plan.mode")))
            );
            assert_eq!(
                (threshold.value, threshold.setting.clone()),
                (80, Some(reference("$setting.approval.plan.threshold")))
            );
        }
    }
}

/// A pipeline whose call `a` routes `again` to the sequence `s`, called from a chain, whose site
/// `y` is guarded from `z`.
const CHAIN_CALLED_SEQUENCE: &str = r#"
version: 1
agents:
  w: {}
actions:
  a: { impl: { kind: agent, agent: w }, outcomes: [done, again] }
  s:
    impl:
      kind: sequence
      calls:
        - { call: a, as: x }
        - { call: a, as: y, rounds: [{ from: z, max: 2, exceeded: [skip] }] }
        - { call: a, as: z, outcome: { again: [{ restart: y }] } }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - { call: a, outcome: { again: [s] } }
"#;

#[test]
fn a_chain_called_sequence_has_its_frame_and_guards() {
    let program = compile_fixture("chain.yaml", CHAIN_CALLED_SEQUENCE)
        .unwrap_or_else(|errors| panic!("{errors:#?}"));
    let ir = load(
        fixture_input("chain.yaml", CHAIN_CALLED_SEQUENCE),
        &LoadContext::default(),
    )
    .unwrap_or_else(|failure| panic!("{failure}"));
    let at = path("p/a/s");
    let frame = program
        .frames
        .get(&at)
        .and_then(|frames| frames.first())
        .unwrap_or_else(|| panic!("no frame at p/a/s: {:?}", program.frames.keys()));
    assert_eq!(program.frames[&at].len(), 1);
    let names: Vec<&Name> = frame
        .sites
        .iter()
        .map(|site| site.as_.as_ref().unwrap_or(&site.call))
        .collect();
    assert_eq!(names, [&name("x"), &name("y"), &name("z")]);
    let loops = ir
        .loops
        .get(&EntryRef::new(EntryCategory::Action, "s"))
        .expect("the sequence has loops");
    assert_eq!(frame.counters, loops.counters);
    let index = loops
        .counter(&name("y"), &name("z"))
        .expect("the counter (y, z)");
    every_place_names_a_frame(&program);
    let call = frame
        .call
        .as_ref()
        .expect("the sequence frame has its call");
    let guarded: Vec<_> = program.calls[&path("p/a/s/y")]
        .occurrences
        .iter()
        .map(|o| guards_in(o, &at, Some(call)))
        .collect();
    assert!(!guarded.is_empty());
    for guards in guarded {
        assert_eq!(
            guards,
            [(name("z"), 2, index, loops.counters[index].rank)],
            "the guarded site carries its counter and rank"
        );
    }
    assert_eq!(
        FrameView::from_program(&program, &at).unwrap_or_else(|e| panic!("{e}")),
        FrameView::from_ir(&ir, &at).unwrap_or_else(|e| panic!("{e}"))
    );
}

/// A row `p/outer/s` calling `inner1` and an `after` hook call `{ call: inner2, as: s }` at the
/// same call path, each sequence with one guarded site.
const COLLIDING_SEQUENCES: &str = r#"
version: 1
agents:
  w: {}
actions:
  a: { impl: { kind: agent, agent: w }, outcomes: [done, again] }
  inner1:
    impl:
      kind: sequence
      calls:
        - { call: a, as: x }
        - { call: a, as: y, rounds: [{ from: z, max: 2, exceeded: [skip] }] }
        - { call: a, as: z, outcome: { again: [{ restart: y }] } }
  inner2:
    impl:
      kind: sequence
      calls:
        - { call: a, as: q }
        - { call: a, as: r, rounds: [{ from: t, max: 3, exceeded: [skip] }] }
        - { call: a, as: t, outcome: { again: [{ restart: r }] } }
  outer:
    impl: { kind: sequence, calls: [{ call: inner1, as: s }] }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: outer
        after: [{ call: inner2, as: s }]
"#;

#[test]
fn a_row_and_a_hook_call_of_different_sequences_at_one_path_keep_both_frames() {
    let program = compile_fixture("collide.yaml", COLLIDING_SEQUENCES)
        .unwrap_or_else(|errors| panic!("{errors:#?}"));
    let ir = load(
        fixture_input("collide.yaml", COLLIDING_SEQUENCES),
        &LoadContext::default(),
    )
    .unwrap_or_else(|failure| panic!("{failure}"));
    let at = path("p/outer/s");
    let frames = &program.frames[&at];
    let called: BTreeSet<&Name> = frames
        .iter()
        .map(|frame| {
            &frame
                .call
                .as_ref()
                .expect("a sequence frame has its call")
                .call
        })
        .collect();
    assert_eq!(called, BTreeSet::from([&name("inner1"), &name("inner2")]));
    for (sequence, guarded, from, max) in [("inner1", "y", "z", 2), ("inner2", "r", "t", 3)] {
        let loops = ir
            .loops
            .get(&EntryRef::new(EntryCategory::Action, sequence))
            .expect("the sequence has loops");
        let index = loops
            .counter(&name(guarded), &name(from))
            .expect("the guarded site has a counter");
        let frame = frames
            .iter()
            .find(|frame| {
                frame
                    .call
                    .as_ref()
                    .is_some_and(|call| call.call == name(sequence))
            })
            .expect("the frame of the sequence");
        assert_eq!(frame.counters, loops.counters, "{sequence}");
        let call = frame.call.as_ref().expect("its call");
        let occurrences = &program.calls[&below(&at, guarded)].occurrences;
        assert!(!occurrences.is_empty(), "{sequence}");
        for occurrence in occurrences {
            assert_eq!(
                guards_in(occurrence, &at, Some(call)),
                [(name(from), max, index, loops.counters[index].rank)],
                "{sequence}'s guarded site {guarded}"
            );
        }
        assert_eq!(
            FrameView::from_program_at(&program, &at, call).unwrap_or_else(|e| panic!("{e}")),
            FrameView::from_ir_at(&ir, &at, call).unwrap_or_else(|e| panic!("{e}")),
            "{sequence}"
        );
    }
    assert_eq!(
        FrameView::from_program(&program, &at).unwrap_or_else(|e| panic!("{e}")),
        FrameView::from_ir(&ir, &at).unwrap_or_else(|e| panic!("{e}")),
        "both pick the row's call list"
    );
    assert_eq!(
        FrameView::from_ir(&ir, &at)
            .unwrap_or_else(|e| panic!("{e}"))
            .sites[1]
            .name,
        name("y")
    );
}

/// `path`, then `name`.
fn below(path: &CallPath, name: &str) -> CallPath {
    let mut path = path.clone();
    path.0.push(Name::parse(name).unwrap());
    path
}

/// The guards of `occurrence` in the frame at `frame` expanded by `call`, as (from, max, counter,
/// rank); a missing place fails.
fn guards_in(
    occurrence: &ProgramCall,
    frame: &CallPath,
    call: Option<&CallSite>,
) -> Vec<(Name, u32, usize, usize)> {
    let place = occurrence
        .places
        .iter()
        .find(|place| {
            place
                .frame
                .as_ref()
                .is_some_and(|key| key.path == *frame && key.call.as_ref() == call)
        })
        .unwrap_or_else(|| panic!("no place in the frame at {frame}: {:#?}", occurrence.places));
    place
        .guards
        .iter()
        .map(|g| (g.from.clone(), g.max, g.counter, g.rank))
        .collect()
}

/// Every place of every occurrence names a frame the program holds.
fn every_place_names_a_frame(program: &CompiledProgram) {
    for (at, entry) in &program.calls {
        for occurrence in &entry.occurrences {
            for key in occurrence
                .places
                .iter()
                .filter_map(|place| place.frame.as_ref())
            {
                assert!(
                    program
                        .frames
                        .get(&key.path)
                        .into_iter()
                        .flatten()
                        .any(|frame| frame.call == key.call),
                    "{at}: no frame at {} for {:?}",
                    key.path,
                    key.call
                );
            }
        }
    }
}

/// [`COLLIDING_SEQUENCES`]' shape, with `inner3` in place of `inner2`: it holds `inner1`'s
/// guarded site `y` unchanged behind another guarded site, so `y`'s counter has another index
/// and rank there, and it declares its own state.
const SHARED_GUARDED_SITE: &str = r#"
version: 1
agents:
  w: {}
actions:
  a: { impl: { kind: agent, agent: w }, outcomes: [done, again] }
  inner1:
    impl:
      kind: sequence
      calls:
        - { call: a, as: x }
        - { call: a, as: y, rounds: [{ from: z, max: 2, exceeded: [skip] }] }
        - { call: a, as: z, outcome: { again: [{ restart: y }] } }
  inner3:
    state: in review
    impl:
      kind: sequence
      calls:
        - { call: a, as: w, rounds: [{ from: v, max: 1, exceeded: [skip] }] }
        - { call: a, as: v, outcome: { again: [{ restart: w }] } }
        - { call: a, as: y, rounds: [{ from: z, max: 2, exceeded: [skip] }] }
        - { call: a, as: z, outcome: { again: [{ restart: y }] } }
  outer:
    impl: { kind: sequence, calls: [{ call: inner1, as: s }] }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: outer
        after: [{ call: inner3, as: s }]
"#;

#[test]
fn a_site_shared_by_two_sequences_at_one_path_keeps_each_frames_guard_and_state() {
    let program = compile_fixture("shared.yaml", SHARED_GUARDED_SITE)
        .unwrap_or_else(|errors| panic!("{errors:#?}"));
    let ir = load(
        fixture_input("shared.yaml", SHARED_GUARDED_SITE),
        &LoadContext::default(),
    )
    .unwrap_or_else(|failure| panic!("{failure}"));
    every_place_names_a_frame(&program);
    let at = path("p/outer/s");
    let y = &program.calls[&below(&at, "y")].occurrences;
    assert_eq!(y.len(), 1, "the shared site is one occurrence: {y:#?}");
    let occurrence = &y[0];
    assert_eq!(occurrence.places.len(), 2, "{:#?}", occurrence.places);
    let mut indices = Vec::new();
    for (sequence, state) in [("inner1", "implementing"), ("inner3", "in review")] {
        let loops = ir
            .loops
            .get(&EntryRef::new(EntryCategory::Action, sequence))
            .expect("the sequence has loops");
        let index = loops
            .counter(&name("y"), &name("z"))
            .expect("the counter (y, z)");
        indices.push(index);
        let call = program.frames[&at]
            .iter()
            .filter_map(|frame| frame.call.as_ref())
            .find(|call| call.call == name(sequence))
            .expect("the sequence's frame");
        assert_eq!(
            guards_in(occurrence, &at, Some(call)),
            [(name("z"), 2, index, loops.counters[index].rank)],
            "{sequence}"
        );
        let place = occurrence
            .places
            .iter()
            .find(|place| {
                place
                    .frame
                    .as_ref()
                    .is_some_and(|key| key.call.as_ref() == Some(call))
            })
            .expect("the place");
        assert_eq!(
            place.state.map(|s| s.state().as_str()),
            Some(state),
            "{sequence}"
        );
        assert_eq!(
            FrameView::from_program_at(&program, &at, call).unwrap_or_else(|e| panic!("{e}")),
            FrameView::from_ir_at(&ir, &at, call).unwrap_or_else(|e| panic!("{e}")),
            "{sequence}"
        );
    }
    assert_ne!(
        indices[0], indices[1],
        "the two frames rank y's counter differently"
    );
}

/// [`SHARED_GUARDED_SITE`] with `inner3`'s `y` at `max: 5`, so the row's sequence and the hook's
/// hold different sites under one name at `p/outer/s/y`.
fn different_sites_under_one_name() -> String {
    let text = SHARED_GUARDED_SITE.replacen(
        "- { call: a, as: y, rounds: [{ from: z, max: 2, exceeded: [skip] }] }\n        - { call: a, as: z, outcome: { again: [{ restart: y }] } }\n  outer:",
        "- { call: a, as: y, rounds: [{ from: z, max: 5, exceeded: [skip] }] }\n        - { call: a, as: z, outcome: { again: [{ restart: y }] } }\n  outer:",
        1,
    );
    assert_ne!(text, SHARED_GUARDED_SITE, "inner3's y is rewritten");
    text
}

#[test]
fn different_sites_under_one_name_at_one_path_stay_two_occurrences() {
    let text = different_sites_under_one_name();
    let program = compile_fixture("h2.yaml", &text).unwrap_or_else(|errors| panic!("{errors:#?}"));
    let ir = load(fixture_input("h2.yaml", &text), &LoadContext::default())
        .unwrap_or_else(|failure| panic!("{failure}"));
    every_place_names_a_frame(&program);
    let at = path("p/outer/s");
    let y = below(&at, "y");
    let maxes = |sites: Vec<&CallSite>| -> BTreeSet<u32> {
        sites
            .into_iter()
            .flat_map(|site| site.rounds.iter().map(|rounds| rounds.max))
            .collect()
    };
    assert_eq!(
        maxes(ir.routing.calls[&y].iter().map(|call| &call.site).collect()),
        BTreeSet::from([2, 5]),
        "the routing table holds both sites"
    );
    let occurrences = &program.calls[&y].occurrences;
    assert_eq!(
        maxes(occurrences.iter().map(|o| &o.site).collect()),
        BTreeSet::from([2, 5]),
        "the program holds both sites"
    );
    for (sequence, max) in [("inner1", 2), ("inner3", 5)] {
        let loops = ir
            .loops
            .get(&EntryRef::new(EntryCategory::Action, sequence))
            .expect("the sequence has loops");
        let index = loops
            .counter(&name("y"), &name("z"))
            .expect("the counter (y, z)");
        let call = program.frames[&at]
            .iter()
            .filter_map(|frame| frame.call.as_ref())
            .find(|call| call.call == name(sequence))
            .expect("the sequence's frame");
        let occurrence = occurrences
            .iter()
            .find(|o| o.site.rounds.iter().any(|rounds| rounds.max == max))
            .expect("the sequence's site");
        assert_eq!(
            guards_in(occurrence, &at, Some(call)),
            [(name("z"), max, index, loops.counters[index].rank)],
            "{sequence}"
        );
        assert_eq!(
            occurrence.places.len(),
            1,
            "{sequence}: {:#?}",
            occurrence.places
        );
        assert_eq!(
            FrameView::from_program_at(&program, &at, call).unwrap_or_else(|e| panic!("{e}")),
            FrameView::from_ir_at(&ir, &at, call).unwrap_or_else(|e| panic!("{e}")),
            "{sequence}"
        );
    }

    // inner3 in a document of its own, with no state for its sites to resolve to: the pipeline
    // declares none, and only `outer`, around the row's inner1, does.
    let mut first = parse_yaml(&text).expect("the fixture is YAML");
    let inner3 = first["actions"]
        .as_object_mut()
        .expect("the fixture has actions")
        .remove("inner3")
        .expect("inner3 is an action");
    let mut inner3 = inner3;
    inner3
        .as_object_mut()
        .expect("inner3 is a mapping")
        .remove("state");
    first["pipelines"]["p"]
        .as_object_mut()
        .expect("p is a mapping")
        .remove("state");
    first["actions"]["outer"]["state"] = serde_json::json!("implementing");
    let second = serde_json::json!({ "version": 1, "actions": { "inner3": inner3 } });
    let (a, b) = ("pipelines/a.yaml".to_owned(), "pipelines/b.yaml".to_owned());
    let input = LoadInput {
        project: DocumentSet {
            documents: vec![(a.clone(), first), (b.clone(), second)],
            listing: [listed(&a), listed(&b)].into(),
            contents: Default::default(),
        },
        packs: Vec::new(),
    };
    let errors = compile(input, &LoadContext::default()).expect_err("inner3's sites have no state");
    assert!(
        errors
            .iter()
            .all(|error| error.code == LoadErrorCode::NoState),
        "{errors:#?}"
    );
    let at_y: Vec<_> = errors.iter().filter(|error| error.call_path == y).collect();
    assert_eq!(at_y.len(), 1, "{errors:#?}");
    assert_eq!(at_y[0].file, SourceFile::project(b), "{}", at_y[0]);
    assert_eq!(
        at_y[0].entry.as_ref().map(ToString::to_string).as_deref(),
        Some("action inner3"),
        "{}",
        at_y[0]
    );
}

#[test]
fn the_manifest_lists_every_referenced_file() {
    let program = compile_worked_example(DEFINITIONS);
    let manifest = parse_yaml(PACK_YAML).unwrap();
    let origin = FileOrigin::Pack {
        name: PackName::parse("@mintswarm/pipeline").unwrap(),
        version: SemVer::parse(manifest["version"].as_str().unwrap()).unwrap(),
    };
    // A call site's `check` title and summary are no file position phase 2 resolves yet, so
    // they stay out of the manifest, as `format_template`'s template does until #1441.
    let checks: BTreeSet<String> = DEFINITIONS
        .lines()
        .filter(|line| {
            let line = line.trim_start();
            line.starts_with("title:") || line.starts_with("summary:")
        })
        .flat_map(pack_paths)
        .collect();
    assert!(!checks.is_empty());
    let expected: BTreeMap<String, ProgramFile> = pack_paths(DEFINITIONS)
        .into_iter()
        .filter(|path| !checks.contains(path))
        .map(|path| {
            let sha256 = if path == MERGE_TRIAGE_SCHEMA_PATH {
                sha256_hex(MERGE_TRIAGE_SCHEMA.as_bytes())
            } else {
                listed(&path).1
            };
            let file = ProgramFile::new(origin.clone(), path.as_str(), sha256);
            (format!("@mintswarm/pipeline/{path}"), file)
        })
        .collect();
    assert!(!expected.is_empty());
    assert_eq!(program.manifest, expected);
}

#[test]
fn the_same_definitions_and_settings_compile_to_the_same_bytes() {
    let mut resolved = ResolvedSettings::default();
    resolved.agent = Some(serde_json::json!({ "model": "opus" }));
    resolved
        .gates
        .insert("summary".to_owned(), serde_json::json!("agent"));
    let mut repository = RepositorySettings::default();
    repository.non_production = Some(serde_json::json!(["**/tests/**"]));
    resolved.repositories.insert(
        mintswarm_domain::ids::RepoKey::new("a").unwrap(),
        repository,
    );
    let context = worked_example_context().with_resolved_settings(resolved.clone());
    let first = compile(worked_example_input(DEFINITIONS), &context)
        .unwrap_or_else(|errors| panic!("{errors:#?}"));
    let second = compile(worked_example_input(DEFINITIONS), &context)
        .unwrap_or_else(|errors| panic!("{errors:#?}"));
    assert_eq!(first.settings, resolved);
    assert_eq!(first.canonical_bytes(), second.canonical_bytes());
    let without = compile_worked_example(DEFINITIONS);
    assert_ne!(first.sha256(), without.sha256());
}

/// Writes the two-directory fixture of the manifest tests under `test`: a definitions directory
/// whose agent references `pipelines/fragments/a.md` and which imports `@acme/lib`, beside an
/// unreferenced `pipelines/templates/notes.md`, and a packs directory with `acme/lib`, whose agent
/// references its local `fragments/b.md`. Returns both directories.
fn manifest_fixture(test: &str) -> (PathBuf, PathBuf) {
    let dir = scratch(test);
    let (definitions, packs) = (dir.join("definitions"), dir.join("packs"));
    write(
        &definitions,
        "pipelines/definitions.yaml",
        "version: 1\nimports:\n  - { pack: \"@acme/lib\", from: \"https://example.com/lib\", tag: \"lib/v1.0.0\" }\nagents:\n  a: { fragments: [pipelines/fragments/a.md] }\n",
    );
    write(&definitions, "pipelines/fragments/a.md", "Fragment a.\n");
    write(&definitions, "pipelines/templates/notes.md", "Notes.\n");
    write(
        &packs,
        "acme/lib/pack.yaml",
        "name: lib\nversion: 1.0.0\nformat: 1\ndocuments: [definitions.yaml]\n",
    );
    write(
        &packs,
        "acme/lib/definitions.yaml",
        "version: 1\nagents:\n  b: { fragments: [fragments/b.md] }\n",
    );
    write(&packs, "acme/lib/fragments/b.md", "Fragment b.\n");
    (definitions, packs)
}

/// Reads and compiles the fixture of [`manifest_fixture`].
fn compile_dirs(definitions: &Path, packs: &Path) -> CompiledProgram {
    let input = LoadInput {
        project: read_definitions(definitions).unwrap(),
        packs: read_packs(packs).unwrap(),
    };
    compile(input, &LoadContext::default()).unwrap_or_else(|errors| panic!("{errors:#?}"))
}

#[test]
fn an_unreferenced_file_is_not_in_the_manifest() {
    let (definitions, packs) = manifest_fixture("unreferenced_file");
    let program = compile_dirs(&definitions, &packs);
    assert_eq!(
        program.manifest.keys().collect::<Vec<_>>(),
        ["@acme/lib/fragments/b.md", "pipelines/fragments/a.md"]
    );
    assert!(!program.manifest.keys().any(|key| key.contains("notes.md")));
    assert_eq!(
        program.manifest["pipelines/fragments/a.md"].sha256,
        sha256_hex(b"Fragment a.\n")
    );
}

#[test]
fn changing_a_referenced_file_changes_the_sha256() {
    let (definitions, packs) = manifest_fixture("changed_file");
    let before = compile_dirs(&definitions, &packs);
    let rewrites = [
        (
            &definitions,
            "pipelines/fragments/a.md",
            "pipelines/fragments/a.md",
        ),
        (
            &packs,
            "acme/lib/fragments/b.md",
            "@acme/lib/fragments/b.md",
        ),
    ];
    let mut last = before;
    for (root, path, key) in rewrites {
        write(root, path, "Changed.\n");
        let after = compile_dirs(&definitions, &packs);
        assert_ne!(
            after.manifest[key].sha256, last.manifest[key].sha256,
            "{key}"
        );
        assert_eq!(
            after.manifest[key].sha256,
            sha256_hex(b"Changed.\n"),
            "{key}"
        );
        assert_ne!(after.sha256(), last.sha256(), "{key}");
        last = after;
    }
    write(
        &definitions,
        "pipelines/templates/notes.md",
        "Other notes.\n",
    );
    assert_eq!(compile_dirs(&definitions, &packs).sha256(), last.sha256());
}

/// Reads `program` back from its canonical bytes and compares it, its bytes and its sha256.
fn read_back(program: &CompiledProgram) -> CompiledProgram {
    let bytes = program.canonical_bytes();
    let read = CompiledProgram::from_canonical_bytes(&bytes).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(read, *program);
    assert_eq!(read.canonical_bytes(), bytes);
    assert_eq!(read.sha256(), program.sha256());
    read
}

#[test]
fn compiled_programs_read_back_from_their_canonical_bytes() {
    read_back(&compile_worked_example(DEFINITIONS));
    read_back(&compile_fixture("four-call.yaml", FOUR_CALL).unwrap_or_else(|e| panic!("{e:#?}")));
}

/// A human call whose prompt is one placeholder, given an empty value.
const EMPTY_PARAMETER: &str = r#"
version: 1
actions:
  ask:
    impl: { kind: human, who: { action: approve_plan }, prompt: "{$param.extra}" }
    params: { extra: { type: string } }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: awaiting approval
    calls: [{ call: ask, params: { extra: "" } }]
"#;

#[test]
fn a_program_with_an_empty_parameter_value_reads_back() {
    let context = LoadContext::default().with_tracker_actions(["approve_plan"]);
    let program = compile(fixture_input("empty.yaml", EMPTY_PARAMETER), &context)
        .unwrap_or_else(|errors| panic!("{errors:#?}"));
    read_back(&program);
}

#[test]
fn a_float_of_17_digits_in_the_settings_reads_back() {
    let mut resolved = ResolvedSettings::default();
    resolved.agent = Some(serde_json::json!([
        0.30000000000000004,
        1.2345678901234567e-7,
        2.2250738585072014e-308,
        1.7976931348623157e308,
        89255.07522351744,
    ]));
    let context = LoadContext::default().with_resolved_settings(resolved);
    let program = compile(fixture_input("four-call.yaml", FOUR_CALL), &context)
        .unwrap_or_else(|errors| panic!("{errors:#?}"));
    read_back(&program);
}

#[test]
fn a_program_nested_deeper_than_the_json_reader_allows_gives_a_typed_error() {
    // No chain nests this deep any more; a settings value still can.
    let nested = (0..130).fold(serde_json::json!([]), |below, _| serde_json::json!([below]));
    let mut resolved = ResolvedSettings::default();
    resolved.agent = Some(nested);
    let context = LoadContext::default().with_resolved_settings(resolved);
    let program = compile(fixture_input("four-call.yaml", FOUR_CALL), &context)
        .unwrap_or_else(|errors| panic!("{errors:#?}"));
    assert!(matches!(
        CompiledProgram::from_canonical_bytes(&program.canonical_bytes()),
        Err(ProgramReadError::Json(_))
    ));
}

/// Runs `test` on a thread with a stack of 2 MB.
fn on_small_stack<T: Send + 'static>(test: impl FnOnce() -> T + Send + 'static) -> T {
    std::thread::Builder::new()
        .stack_size(2 * 1024 * 1024)
        .spawn(test)
        .expect("the thread starts")
        .join()
        .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
}

/// A definitions file whose pipeline `p` calls `a` with `hooks` built-in `commit` calls nested
/// in one another's `after` hook below it, written as YAML.
fn nested_hooks(hooks: usize) -> String {
    let mut chain = String::from("{ call: commit }");
    for _ in 1..hooks {
        chain = format!("{{ call: commit, after: [{chain}] }}");
    }
    format!(
        "version: 1\n\
         agents: {{ w: {{}} }}\n\
         actions: {{ a: {{ impl: {{ kind: agent, agent: w }} }} }}\n\
         pipelines:\n  p:\n    trigger: {{ issue: {{ type: Task }} }}\n    \
         state: implementing\n    calls: [{{ call: a, after: [{chain}] }}]\n"
    )
}

#[test]
fn nesting_in_a_file_is_refused_by_the_guard_it_reaches_first() {
    let refused = |hooks: usize| -> LoadFailure {
        let text = nested_hooks(hooks);
        on_small_stack(move || {
            load(fixture_input("nested.yaml", &text), &LoadContext::default())
                .expect_err("the load fails")
        })
    };
    let at = |failure: &LoadFailure, phase: Phase, path: String| {
        assert_eq!(failure.phase, phase, "{failure}");
        assert_eq!(failure.errors.len(), 1, "{failure}");
        let error = &failure.errors[0];
        assert_eq!(error.code, LoadErrorCode::NestedTooDeep, "{error}");
        assert_eq!(error.file, SourceFile::project("pipelines/nested.yaml"));
        assert_eq!(
            error.entry,
            Some(EntryRef::new(EntryCategory::Pipeline, "p"))
        );
        assert_eq!(error.call_path.to_string(), path, "{error}");
    };
    // 24 hooks below `a` are 25 calls deep: the expansion's limit.
    let failure = refused(24);
    let path = format!("p/a/{}", vec!["commit"; 24].join("/"));
    at(&failure, Phase::EXPAND, path);
    // 54 hooks nest the entry past 110 levels.
    let failure = refused(54);
    // The path ends at the mapping that holds the 111th level.
    let path = format!("p/a/{}", vec!["commit"; 53].join("/"));
    at(&failure, Phase::PARSE, path);
    // 800 hooks, 1,600 levels, are past the YAML reader's own limit.
    let text = nested_hooks(800);
    let result = on_small_stack(move || parse_yaml(&text).map(|_| ()).map_err(|e| e.to_string()));
    assert!(result.is_err());
}

/// Every list of the program `program`, as JSON, that the program writes in an order of its own:
/// what it lists, and its JSON pointer.
fn sorted_lists(program: &Value) -> Vec<(&'static str, String)> {
    let keys = |pointer: &str| -> Vec<String> {
        let map = program.pointer(pointer).and_then(Value::as_object);
        map.expect("a mapping")
            .keys()
            .map(|key| format!("{pointer}/{}", key.replace('~', "~0").replace('/', "~1")))
            .collect()
    };
    let items = |pointer: &str| -> Vec<String> {
        let list = program.pointer(pointer).and_then(Value::as_array);
        (0..list.expect("a list").len())
            .map(|index| format!("{pointer}/{index}"))
            .collect()
    };
    let mut lists = Vec::new();
    for frames in keys("/frames") {
        for frame in items(&frames) {
            lists.push(("counters", format!("{frame}/counters")));
        }
        lists.push(("frames", frames));
    }
    for entry in keys("/calls") {
        let occurrences = format!("{entry}/occurrences");
        for call in items(&occurrences) {
            lists.push(("places", format!("{call}/places")));
        }
        lists.push(("occurrences", occurrences));
    }
    for report in keys("/reports") {
        lists.push(("states", format!("{report}/states")));
        lists.push(("dangerously_auto", format!("{report}/dangerously_auto")));
        let left_out = format!("{report}/left_out");
        for left in items(&left_out) {
            lists.push(("reached", format!("{left}/reached")));
        }
        lists.push(("left_out", left_out));
    }
    lists
}

#[test]
fn a_program_with_a_sorted_list_in_another_order_or_with_a_repeat_is_refused() {
    let auto = "approval: { plan: { mode: dangerously-auto, threshold: 80 } }";
    let auto = compile(
        fixture_input("v.yaml", VERDICT_SETTINGS),
        &verdict_context(auto),
    )
    .unwrap_or_else(|errors| panic!("{errors:#?}"));
    let fixture = |text: &str| compile_fixture("f.yaml", text).unwrap_or_else(|e| panic!("{e:#?}"));
    let programs = [
        compile_worked_example(DEFINITIONS),
        fixture(COLLIDING_SEQUENCES),
        fixture(SHARED_GUARDED_SITE),
        auto,
    ];
    let mut reversed = BTreeSet::new();
    let mut repeated = BTreeSet::new();
    for program in &programs {
        read_back(program);
        let whole: Value = serde_json::from_slice(&program.canonical_bytes()).unwrap();
        for (what, pointer) in sorted_lists(&whole) {
            let length = whole.pointer(&pointer).unwrap().as_array().unwrap().len();
            let refused = |edit: &dyn Fn(&mut Vec<Value>)| {
                let mut changed = whole.clone();
                edit(
                    changed
                        .pointer_mut(&pointer)
                        .unwrap()
                        .as_array_mut()
                        .unwrap(),
                );
                assert!(
                    matches!(
                        CompiledProgram::from_canonical_bytes(&canonical_json(&changed)),
                        Err(ProgramReadError::NotCanonical)
                    ),
                    "{what} at {pointer}"
                );
            };
            // One list of each kind is enough: the worked example has hundreds.
            if length > 1 && reversed.insert(what) {
                refused(&|items| items.reverse());
            }
            if length > 0 && repeated.insert(what) {
                refused(&|items| items.push(items[items.len() - 1].clone()));
            }
        }
    }
    let every = BTreeSet::from([
        "counters",
        "dangerously_auto",
        "frames",
        "left_out",
        "occurrences",
        "places",
        "reached",
        "states",
    ]);
    assert_eq!(reversed, every);
    assert_eq!(repeated, every);
}

/// The place of the call that `steps` lead to from the call-list site `site`, in the first pass.
fn place(site: &str, steps: Vec<(PlaceChain, usize)>) -> CallPlace {
    CallPlace {
        pass: 1,
        site: name(site),
        steps: steps
            .into_iter()
            .map(|(chain, index)| PlaceStep { chain, index })
            .collect(),
    }
}

/// The call at `place` in the frame `key`, the place written as JSON and read back first.
fn resolve<'p>(
    program: &'p CompiledProgram,
    key: &ProgramFrameKey,
    place: &CallPlace,
) -> PlacedCall<'p> {
    let written = serde_json::to_string(place).unwrap();
    let read: CallPlace = serde_json::from_str(&written).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(read, *place, "{written}");
    program
        .resolve_place(key, &read)
        .unwrap_or_else(|error| panic!("{written}: {error}"))
}

fn site_outcome(key: &str) -> PlaceChain {
    PlaceChain::SiteOutcome(name(key))
}

fn exceeded(guarded: &str, rounds: usize) -> PlaceChain {
    PlaceChain::Exceeded {
        guarded: name(guarded),
        rounds,
    }
}

fn site_after() -> PlaceChain {
    PlaceChain::SiteAfter {
        outcome: outcome("done"),
    }
}

#[test]
fn two_call_lists_of_one_path_are_found_by_their_keys() {
    for (text, hooked) in [
        (COLLIDING_SEQUENCES, "inner2"),
        (SHARED_GUARDED_SITE, "inner3"),
    ] {
        let program = compile_fixture("two.yaml", text).unwrap_or_else(|e| panic!("{e:#?}"));
        let root = program.root_frame(&name("p")).unwrap();
        let outer = resolve(&program, &root, &place("outer", vec![]));
        let row = resolve(&program, &outer.expands.unwrap(), &place("s", vec![]));
        let hook = resolve(&program, &root, &place("outer", vec![(site_after(), 0)]));
        for (call, sequence) in [(row, "inner1"), (hook, hooked)] {
            let key = call.expands.expect("a sequence call expands to a frame");
            assert_eq!(key.path, path("p/outer/s"));
            let frame = program.frame(&key).expect("the frame of the key");
            assert_eq!(frame.call.as_ref().unwrap().call, name(sequence));
            let ActionImpl::Sequence { calls } = &program.actions[&name(sequence)].impl_ else {
                panic!("`{sequence}` is a sequence");
            };
            assert_eq!(frame.sites, *calls, "{sequence}");
        }
    }

    let program = compile_fixture("shared.yaml", SHARED_GUARDED_SITE)
        .unwrap_or_else(|errors| panic!("{errors:#?}"));
    let ActionImpl::Sequence { calls } = &program.actions[&name("inner1")].impl_ else {
        panic!("`inner1` is a sequence");
    };
    let (at, outside) = (path("p/outer/s/y"), LimitLevel::Outside);
    let shared = program
        .occurrence(&at, &calls[1], Reach::Ordinary, outside)
        .expect("the shared site's occurrence");
    assert!(
        program
            .occurrence(&at, &calls[1], Reach::Exceeded, outside)
            .is_none()
    );
    assert!(
        program
            .occurrence(&at, &calls[1], Reach::Ordinary, LimitLevel::Chain)
            .is_none()
    );
    assert!(
        program
            .occurrence(&at, &calls[0], Reach::Ordinary, outside)
            .is_none()
    );
    assert_eq!(shared.place_in(None), None);
    let held: BTreeMap<&str, (usize, &str)> = shared
        .places
        .iter()
        .map(|listed| {
            let key = listed.frame.as_ref().unwrap();
            let place = shared.place_in(Some(key)).expect("its place in the frame");
            assert_eq!(place, listed);
            let state = place.state.unwrap().state().as_str();
            let called = key.call.as_ref().unwrap().call.as_str();
            (called, (place.guards[0].counter, state))
        })
        .collect();
    assert_eq!(
        held,
        BTreeMap::from([
            ("inner1", (0, "implementing")),
            ("inner3", (1, "in review"))
        ])
    );
}

/// A chain of a call as the test reads it from the definition types: the step that names it, the
/// walk's slot for it, and the chain.
type OwnChain<'c> = (PlaceChain, Slot, &'c Chain);

/// Every chain of `site` and of its action instance, `rounds` left out. Both types are taken apart
/// field by field, so a chain field they gain stops this test from compiling.
fn own_chains<'c>(site: &'c CallSite, action: Option<&'c Action>) -> Vec<OwnChain<'c>> {
    let CallSite {
        call: _,
        as_: _,
        with: _,
        params: _,
        outcome,
        on_status,
        rounds: _,
        timeouts,
        timeout: _,
        check: _,
        before,
        after,
    } = site;
    let done = self::outcome("done");
    let mut chains: Vec<OwnChain<'c>> = Vec::new();
    for (key, chain) in outcome {
        let slot = Slot::SiteOutcome(key.clone());
        chains.push((PlaceChain::SiteOutcome(key.clone()), slot, chain));
    }
    for (status, chain) in on_status {
        chains.push((
            PlaceChain::SiteStatus(*status),
            Slot::SiteStatus(*status),
            chain,
        ));
    }
    for (at, step) in timeouts.iter().enumerate() {
        chains.push((PlaceChain::Timeout(at), Slot::Timeout(at), &step.then));
    }
    chains.push((PlaceChain::SiteBefore, Slot::SiteBefore, before));
    let hook = PlaceChain::SiteAfter {
        outcome: done.clone(),
    };
    chains.push((hook, Slot::SiteAfter, after));
    let Some(Action {
        impl_: _,
        inputs: _,
        outputs: _,
        outcomes: _,
        evidence: _,
        params: _,
        outcome,
        on_status,
        before,
        after,
        rewind,
        state: _,
    }) = action
    else {
        return chains;
    };
    for (key, chain) in outcome {
        let slot = Slot::ActionOutcome(key.clone());
        chains.push((PlaceChain::ActionOutcome(key.clone()), slot, chain));
    }
    for (status, chain) in on_status {
        chains.push((
            PlaceChain::ActionStatus(*status),
            Slot::ActionStatus(*status),
            chain,
        ));
    }
    chains.push((PlaceChain::ActionBefore, Slot::ActionBefore, before));
    chains.push((
        PlaceChain::ActionAfter { outcome: done },
        Slot::ActionAfter,
        after,
    ));
    chains.push((PlaceChain::Rewind { run: 1 }, Slot::Rewind, rewind));
    chains
}

/// Where a call is written in a frame: the call-list site whose chains hold it, and the slot and
/// index of each chain down to it. An `exceeded` chain is the guarded site's, whoever issues the
/// transfer.
type Written = (Name, Vec<(Slot, usize)>);

/// A call of a frame as the test lists it.
#[derive(Debug)]
struct ListedCall {
    path: CallPath,
    site: CallSite,
    action: Option<Action>,
    reach: Reach,
    following: Vec<ChainEntry>,
    places: Vec<CallPlace>,
}

/// The test's own listing of the calls of one frame, from the definition types alone, with every
/// place each has: one, or for a call of an `exceeded` chain one per call that can issue the
/// transfer.
struct Lister<'i> {
    /// Every expanded call of the IR that is no limit chain's, for the substituted actions.
    expanded: &'i [&'i ExpandedCall],
    frame: &'i CallPath,
    sites: &'i [CallSite],
    found: HashMap<Written, ListedCall>,
}

fn name_of(site: &CallSite) -> &Name {
    site.as_.as_ref().unwrap_or(&site.call)
}

/// A call that holds chains: its path, its reach, where it is written and its place.
#[derive(Clone)]
struct HeldAt {
    path: CallPath,
    reach: Reach,
    written: Written,
    place: CallPlace,
}

impl Lister<'_> {
    fn list(mut self) -> HashMap<Written, ListedCall> {
        for site in self.sites {
            let at = HeldAt {
                path: below(self.frame, name_of(site).as_str()),
                reach: Reach::Ordinary,
                written: (name_of(site).clone(), Vec::new()),
                place: place(name_of(site).as_str(), Vec::new()),
            };
            self.call(at, site, &[]);
        }
        self.found
    }

    /// Lists the call of `site` at `at` and everything in its chains.
    fn call(&mut self, at: HeldAt, site: &CallSite, following: &[ChainEntry]) {
        let action = self
            .expanded
            .iter()
            .find(|call| call.path == at.path && call.site == *site)
            .and_then(|call| call.action.clone());
        let listed = self
            .found
            .entry(at.written.clone())
            .or_insert_with(|| ListedCall {
                path: at.path.clone(),
                site: site.clone(),
                action: action.clone(),
                reach: at.reach,
                following: following.to_vec(),
                places: Vec::new(),
            });
        if !listed.places.contains(&at.place) {
            listed.places.push(at.place.clone());
        }
        for (step, slot, chain) in own_chains(site, action.as_ref()) {
            self.chain(&at, &at.place, step, slot, chain);
        }
    }

    /// Lists the calls of `chain`, held at `holder`, below the call at `issuer`: the holder
    /// itself, or for an `exceeded` chain the call that issued the transfer.
    fn chain(
        &mut self,
        holder: &HeldAt,
        issuer: &CallPlace,
        step: PlaceChain,
        slot: Slot,
        chain: &Chain,
    ) {
        for (index, entry) in chain.0.iter().enumerate() {
            match entry {
                ChainEntry::Call(site) => {
                    let mut at = holder.clone();
                    at.path = below(&holder.path, name_of(site).as_str());
                    at.written.1.push((slot.clone(), index));
                    at.place = issuer.clone();
                    at.place.steps.push(PlaceStep {
                        chain: step.clone(),
                        index,
                    });
                    self.call(at, site, &chain.0[index + 1..]);
                }
                ChainEntry::Restart(guarded) => self.transfer(guarded, issuer),
                _ => {}
            }
        }
    }

    /// Lists the `exceeded` chains that run when the `restart` of `guarded`, issued by the call at
    /// `issuer`, is exhausted. A `restart` written directly in such a chain keeps the issuer, so
    /// its step replaces that chain's.
    fn transfer(&mut self, guarded: &Name, issuer: &CallPlace) {
        let sites = self.sites;
        let site = sites
            .iter()
            .find(|site| name_of(site) == guarded)
            .expect("a restart names a site of the call list");
        let holder = HeldAt {
            path: below(self.frame, guarded.as_str()),
            reach: Reach::Exceeded,
            written: (guarded.clone(), Vec::new()),
            place: issuer.clone(),
        };
        for (rounds, entry) in site.rounds.iter().enumerate() {
            if entry.from == issuer.site {
                let step = exceeded(guarded.as_str(), rounds);
                self.chain(&holder, issuer, step, Slot::Rounds(rounds), &entry.exceeded);
            }
        }
    }
}

/// `call` and every call it holds.
fn expanded_calls<'i>(call: &'i ExpandedCall, out: &mut Vec<&'i ExpandedCall>) {
    out.push(call);
    call.held.iter().for_each(|held| expanded_calls(held, out));
}

/// A frame as a map key: its path and its sequence call site's JSON.
fn frame_id(path: &CallPath, call: Option<&CallSite>) -> (CallPath, String) {
    (path.clone(), serde_json::to_string(&call).unwrap())
}

/// Checks `program`, read back, against the loader's walk of `ir`. The test lists every call of a
/// run itself and compares the list with the walk's in both directions; each call has a place, no
/// two calls of one frame share one, and each place, written and read back, resolves to its call.
/// Returns the number of calls the walk finds in a run.
fn every_call_resolves_from_its_places(compiled: &CompiledProgram, ir: &Ir) -> usize {
    let program = &read_back(compiled);
    let walked = walked_calls(ir);
    type Found<'w> = (&'w CallPath, &'w CallSite, &'w Option<Action>, Reach);
    let mut remaining: HashMap<((CallPath, String), Written), Found<'_>> = HashMap::new();
    let mut in_a_run = 0;
    for call in walked
        .iter()
        .filter(|call| call.limit == LimitLevel::Outside)
    {
        in_a_run += 1;
        let mut chains = Vec::new();
        let mut top = call;
        while top.slot != Slot::CallList {
            chains.push((top.slot.clone(), top.index));
            top = &walked[top.holder.expect("a call in a chain has a holder")];
        }
        chains.reverse();
        let parent = CallPath(top.path.0[..top.path.0.len() - 1].to_vec());
        let frame = frame_id(&parent, top.holder.map(|holder| &walked[holder].site));
        let found = (&call.path, &call.site, &call.action, call.reach);
        // A sequence called from two chains of one call is walked twice and is one frame.
        let before = remaining.insert((frame, (name_of(&top.site).clone(), chains)), found);
        assert!(before.is_none_or(|before| before == found), "{}", call.path);
    }

    let mut expanded = Vec::new();
    ir.table
        .rows
        .values()
        .for_each(|row| expanded_calls(row, &mut expanded));
    let mut frames: Vec<(ProgramFrameKey, Vec<CallSite>)> = ir
        .namespace
        .pipelines
        .iter()
        .map(|(name, defined)| {
            (
                program.root_frame(name).unwrap(),
                defined.value.calls.clone(),
            )
        })
        .collect();
    let mut seen = BTreeSet::new();
    while let Some((key, sites)) = frames.pop() {
        let frame = frame_id(&key.path, key.call.as_ref());
        if !seen.insert(frame.clone()) {
            continue;
        }
        assert_eq!(program.frame(&key).expect("the frame").sites, sites);
        let lister = Lister {
            expanded: &expanded,
            frame: &key.path,
            sites: &sites,
            found: HashMap::new(),
        };
        let mut places: BTreeMap<CallPlace, Written> = BTreeMap::new();
        for (written, call) in lister.list() {
            let at = &call.path;
            assert_eq!(
                remaining.remove(&(frame.clone(), written.clone())),
                Some((at, &call.site, &call.action, call.reach)),
                "the walk finds {at} as the test lists it, {written:?}"
            );
            assert!(!call.places.is_empty(), "{at} has a place");
            let occurrence = program
                .occurrence(at, &call.site, call.reach, LimitLevel::Outside)
                .unwrap_or_else(|| panic!("no occurrence for {at}"));
            for place in &call.places {
                let found = resolve(program, &key, place);
                assert_eq!((&found.path, found.site), (at, &call.site));
                assert!(std::ptr::eq(found.occurrence, occurrence), "{at}");
                assert_eq!(found.occurrence.reach, call.reach, "{at}");
                assert_eq!(found.occurrence.action, call.action, "{at}");
                assert_eq!(found.place.frame.as_ref(), Some(&key), "{at}");
                assert_eq!(found.following, call.following, "{at}");
                let expands = found.expands.map(|key| (key.path, key.call));
                match call.action.as_ref().map(|action| &action.impl_) {
                    Some(ActionImpl::Sequence { calls }) => {
                        assert_eq!(expands, Some((at.clone(), Some(call.site.clone()))));
                        let key = program.resolve_place(&key, place).unwrap().expands.unwrap();
                        frames.push((key, calls.clone()));
                    }
                    _ => assert_eq!(expands, None, "{at}"),
                }
                let other = places.insert(place.clone(), written.clone());
                assert_eq!(
                    other, None,
                    "two calls of one frame have the place {place:?}"
                );
            }
        }
    }
    assert!(
        remaining.is_empty(),
        "the walk finds more calls: {remaining:#?}"
    );
    in_a_run
}

#[test]
fn every_call_of_a_run_resolves_from_its_places() {
    let ir = load_worked_example(DEFINITIONS).unwrap_or_else(|failure| panic!("{failure}"));
    let program = compile_worked_example(DEFINITIONS);
    every_defined_call_has_its_action(&program);
    let calls = every_call_resolves_from_its_places(&program, &ir);
    assert!(calls > 100, "the worked example has many calls: {calls}");

    let shared = [
        (SHARED_WITH_A_SEQUENCE_SITE.to_owned(), "p/outer/s/x"),
        (SHARED_WITH_A_HOOK_CHAIN.to_owned(), "p/outer/s/x"),
        (shared_below_two_hooks("a", "b"), "p/o/s/x"),
        (shared_below_two_hooks("b", "a"), "p/o/s/x"),
    ];
    let fixtures = [
        FOUR_CALL,
        COLLIDING_SEQUENCES,
        SHARED_GUARDED_SITE,
        CHAINS,
        ONE_OCCURRENCE,
        NESTED_CALL,
        CHAIN_CALLED_SEQUENCE,
    ]
    .into_iter()
    .map(|text| (text, None))
    .chain(shared.iter().map(|(text, at)| (text.as_str(), Some(*at))));
    for (text, shared) in fixtures {
        let program = compile_fixture("calls.yaml", text).unwrap_or_else(|e| panic!("{e:#?}"));
        every_defined_call_has_its_action(&program);
        if let Some(at) = shared {
            assert_eq!(program.calls[&path(at)].occurrences.len(), 1, "{at}");
        }
        let ir = load(fixture_input("calls.yaml", text), &LoadContext::default())
            .unwrap_or_else(|failure| panic!("{failure}"));
        assert!(every_call_resolves_from_its_places(&program, &ir) > 0);
    }
}

/// A call in both `on_status` chains, in `rewind`, in an `exceeded` chain issued by a chain call,
/// `judge`, and in both cases of a nested `exceeded` chain: the `restart` written directly in
/// `second`'s, and the one that its call `inner` issues.
const CHAINS: &str = r#"
version: 1
agents: { w: {} }
actions:
  a: { impl: { kind: agent, agent: w }, outcomes: [done, again] }
  b: { impl: { kind: agent, agent: w }, outcomes: [done, again] }
  fix: { impl: { kind: agent, agent: w } }
  made:
    impl: { kind: agent, agent: w }
    on_status: { cannot_proceed: [{ call: fix, as: handled }, stop] }
    rewind: [{ call: fix, as: undo }, { call: fix, as: undone }]
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
        as: first
        rounds: [{ from: last, max: 1, exceeded: [{ call: fix, as: outer }, stop] }]
      - call: a
        as: second
        rounds:
          - from: last
            max: 2
            exceeded:
              - { call: b, as: inner, outcome: { again: [{ restart: first }] } }
              - { restart: first }
      - call: made
        on_status: { failed: [{ call: fix, as: caught }, stop] }
      - call: a
        as: last
        outcome:
          again:
            - call: b
              as: judge
              outcome: { again: [{ call: fix, as: prepare }, { restart: second }] }
            - stop
"#;

#[test]
fn each_chain_of_the_chains_fixture_resolves_to_its_call_and_what_follows() {
    use PlaceChain::{ActionStatus, Rewind, SiteStatus};
    let program = compile_fixture("chains.yaml", CHAINS).unwrap_or_else(|e| panic!("{e:#?}"));
    let root = program.root_frame(&name("p")).unwrap();
    let again = || (site_outcome("again"), 0);
    let restart = |call: &str| ChainEntry::Restart(name(call));
    let undone = ChainEntry::Call(CallSite {
        as_: Some(name("undone")),
        ..CallSite::bare(name("fix"))
    });
    let (ordinary, beyond) = (Reach::Ordinary, Reach::Exceeded);
    let stop = || vec![ChainEntry::Stop];
    let expected = [
        ("p/first", place("first", vec![]), ordinary, vec![]),
        ("p/second", place("second", vec![]), ordinary, vec![]),
        ("p/made", place("made", vec![]), ordinary, vec![]),
        ("p/last", place("last", vec![]), ordinary, vec![]),
        (
            "p/made/caught",
            place("made", vec![(SiteStatus(StatusKey::Failed), 0)]),
            ordinary,
            stop(),
        ),
        (
            "p/made/handled",
            place("made", vec![(ActionStatus(StatusKey::CannotProceed), 0)]),
            ordinary,
            stop(),
        ),
        (
            "p/made/undo",
            place("made", vec![(Rewind { run: 1 }, 0)]),
            ordinary,
            vec![undone],
        ),
        (
            "p/made/undone",
            place("made", vec![(Rewind { run: 1 }, 1)]),
            ordinary,
            vec![],
        ),
        (
            "p/last/judge",
            place("last", vec![again()]),
            ordinary,
            stop(),
        ),
        (
            "p/last/judge/prepare",
            place("last", vec![again(), again()]),
            ordinary,
            vec![restart("second")],
        ),
        (
            "p/second/inner",
            place("last", vec![again(), (exceeded("second", 0), 0)]),
            beyond,
            vec![restart("first")],
        ),
        (
            "p/first/outer",
            place("last", vec![again(), (exceeded("first", 0), 0)]),
            beyond,
            stop(),
        ),
        (
            "p/first/outer",
            place(
                "last",
                vec![
                    again(),
                    (exceeded("second", 0), 0),
                    (exceeded("first", 0), 0),
                ],
            ),
            beyond,
            stop(),
        ),
    ];
    for (at, place, reach, following) in &expected {
        let found = resolve(&program, &root, place);
        assert_eq!(found.path, path(at));
        assert_eq!(found.occurrence.reach, *reach, "{at}");
        assert_eq!(found.following, following, "{at}");
    }

    // The test's own listing gives these thirteen places and no other.
    let ir = load(
        fixture_input("chains.yaml", CHAINS),
        &LoadContext::default(),
    )
    .unwrap_or_else(|failure| panic!("{failure}"));
    let mut expanded = Vec::new();
    ir.table
        .rows
        .values()
        .for_each(|row| expanded_calls(row, &mut expanded));
    let listed = Lister {
        expanded: &expanded,
        frame: &root.path,
        sites: &program.frame(&root).unwrap().sites,
        found: HashMap::new(),
    }
    .list();
    assert_eq!(listed.len(), 12);
    let places = |calls: Vec<(String, CallPlace)>| calls.into_iter().collect::<BTreeSet<_>>();
    assert_eq!(
        places(
            listed
                .values()
                .flat_map(|call| {
                    let at = call.path.to_string();
                    call.places
                        .iter()
                        .map(move |place| (at.clone(), place.clone()))
                })
                .collect()
        ),
        places(
            expected
                .iter()
                .map(|(at, place, _, _)| ((*at).to_owned(), place.clone()))
                .collect()
        )
    );
}

/// Every chain of a call site, of a sequence action and of the calls in them, each with a call that
/// binds an output of the list it reads.
const BOUND_CHAINS: &str = r#"
version: 1
agents: { w: {} }
artefacts: { note: {} }
actions:
  a: { impl: { kind: agent, agent: w }, outputs: { note: note }, outcomes: [done, again] }
  r:
    impl: { kind: agent, agent: w }
    inputs: { x: { kind: note, optional: true }, y: { kind: note, optional: true } }
    outcomes: [done, again]
  ask:
    impl: { kind: human, who: { action: approve }, prompt: Well? }
    outputs: { note: note }
    outcomes: [done, again]
  s:
    impl:
      kind: sequence
      calls:
        - { call: a, as: first, rounds: [{ from: last, max: 1, exceeded: [skip] }] }
        - { call: r, as: last, with: { x: first:note }, outcome: { again: [{ restart: first }] } }
    after:
      - call: r
        as: left
        with: { x: first:note }
        before: [{ call: r, as: deeper, with: { x: first:note } }]
    outcome: { done: [{ call: r, as: routed, with: { x: first:note } }] }
    on_status: { failed: [{ call: r, as: handled, with: { x: first:note } }, stop] }
    rewind: [{ call: r, as: undo, with: { x: first:note } }]
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - { call: r, as: top, with: { x: mid:note, y: end:note }, rounds: [{ from: end, max: 1, exceeded: [skip] }] }
      - call: ask
        as: mid
        rounds:
          - { from: mid, max: 1, exceeded: [{ call: r, as: cap, with: { x: mid:note, y: end:note } }, skip] }
        before:
          - call: r
            as: early
            with: { x: mid:note }
            after: [{ call: r, as: deeper, with: { x: mid:note } }]
        after:
          - call: r
            as: late
            with: { x: mid:note, y: end:note }
            before: [{ call: r, as: deeper, with: { x: mid:note } }]
        on_status: { failed: [{ call: r, as: caught, with: { x: mid:note } }, stop] }
        timeouts: [{ after: 1d, then: [{ call: r, as: waited, with: { x: mid:note } }] }]
        outcome: { again: [{ call: r, as: routed, with: { x: mid:note } }, { restart: mid }] }
      - { call: s }
      - { call: a, as: end, outcome: { again: [{ restart: top }] } }
"#;

/// A read as the loader records it: the frame's path, the reader, its input, the reference, and
/// whether it is forward.
type Read = (CallPath, CallPath, Name, ArtefactRef, bool);

/// Every artefact reference that a call of a run of `program` binds, directly or in a template,
/// with the direction its place's read scope gives.
fn scoped_reads(program: &CompiledProgram, ir: &Ir) -> BTreeSet<Read> {
    let mut expanded = Vec::new();
    ir.table
        .rows
        .values()
        .for_each(|row| expanded_calls(row, &mut expanded));
    let mut frames: Vec<ProgramFrameKey> = ir
        .namespace
        .pipelines
        .keys()
        .map(|name| program.root_frame(name).unwrap())
        .collect();
    let mut seen = BTreeSet::new();
    let mut reads = BTreeSet::new();
    while let Some(key) = frames.pop() {
        if !seen.insert(frame_id(&key.path, key.call.as_ref())) {
            continue;
        }
        let sites = &program.frame(&key).unwrap().sites;
        let lister = Lister {
            expanded: &expanded,
            frame: &key.path,
            sites,
            found: HashMap::new(),
        };
        for place in lister.list().into_values().flat_map(|call| call.places) {
            let call = program.resolve_place(&key, &place).unwrap();
            let scope = program.read_scope(&key, &place).unwrap();
            let list: &[CallSite] = match scope.holder {
                Holder::Frame => sites,
                Holder::Call { steps } => {
                    let mut holder = place.clone();
                    holder.steps.truncate(steps);
                    let holder = program.resolve_place(&key, &holder).unwrap();
                    match holder
                        .occurrence
                        .action
                        .as_ref()
                        .map(|action| &action.impl_)
                    {
                        Some(ActionImpl::Sequence { calls }) => calls,
                        _ => &[],
                    }
                }
            };
            for (input, binding) in &call.site.with {
                let references: Vec<&ArtefactRef> = match binding {
                    InputBinding::Artefact(reference) => vec![reference],
                    InputBinding::Template(template) => template
                        .0
                        .iter()
                        .filter_map(|segment| match segment {
                            Segment::Placeholder(PlaceholderRef::Artefact(reference)) => {
                                Some(reference)
                            }
                            _ => None,
                        })
                        .collect(),
                    _ => Vec::new(),
                };
                for reference in references {
                    let producer = list
                        .iter()
                        .position(|site| *name_of(site) == reference.call)
                        .unwrap_or_else(|| panic!("{place:?} reads `{reference}` in no list"));
                    let forward = scope.direction(producer) == Direction::Forward;
                    let reader = call.path.clone();
                    let read = (
                        key.path.clone(),
                        reader,
                        input.clone(),
                        reference.clone(),
                        forward,
                    );
                    reads.insert(read);
                }
            }
            frames.extend(call.expands);
        }
    }
    reads
}

#[test]
fn the_read_scope_agrees_with_the_loader() {
    let worked = (
        compile_worked_example(DEFINITIONS),
        load_worked_example(DEFINITIONS).unwrap_or_else(|failure| panic!("{failure}")),
    );
    let context = LoadContext::default().with_tracker_actions(["approve"]);
    let fixtures = [
        FOUR_CALL,
        COLLIDING_SEQUENCES,
        SHARED_GUARDED_SITE,
        CHAINS,
        ONE_OCCURRENCE,
        NESTED_CALL,
        CHAIN_CALLED_SEQUENCE,
        BOUND_CHAINS,
    ]
    .map(|text| {
        let input = || fixture_input("calls.yaml", text);
        (
            compile(input(), &context).unwrap_or_else(|errors| panic!("{errors:#?}")),
            load(input(), &context).unwrap_or_else(|failure| panic!("{failure}")),
        )
    });
    let mut compared = Vec::new();
    for (program, ir) in [worked].into_iter().chain(fixtures) {
        let recorded: BTreeSet<Read> = ir
            .assignment
            .frames
            .iter()
            .flat_map(|(frame, assignment)| {
                assignment.reads.iter().map(|read| {
                    (
                        frame.clone(),
                        read.reader.clone(),
                        read.input.clone(),
                        read.reference.clone(),
                        read.direction == Direction::Forward,
                    )
                })
            })
            .collect();
        let scoped = scoped_reads(&program, &ir);
        assert_eq!(
            recorded.difference(&scoped).next(),
            None,
            "a read of the loader that no place gives"
        );
        let opposite = |read: &Read| {
            (
                read.0.clone(),
                read.1.clone(),
                read.2.clone(),
                read.3.clone(),
                !read.4,
            )
        };
        // The loader walks no chain of an action that its call site overrides, so it may have no
        // read for a place, but never only the opposite one.
        for read in scoped {
            assert!(
                recorded.contains(&read) || !recorded.contains(&opposite(&read)),
                "the loader reads the other way: {read:?}"
            );
        }
        compared.push(recorded);
    }
    let count =
        |reads: &BTreeSet<Read>, forward: bool| reads.iter().filter(|r| r.4 == forward).count();
    for at in [0, compared.len() - 1] {
        for forward in [true, false] {
            assert!(count(&compared[at], forward) > 3, "{at} {forward}");
        }
    }
}

/// `fix` in two outcome chains of one call site, each going on differently, and in two `exceeded`
/// chains of `rounds` entries with one `from`; and a sequence in both hooks of another call site.
const ONE_OCCURRENCE: &str = r#"
version: 1
agents: { w: {} }
actions:
  a: { impl: { kind: agent, agent: w }, outcomes: [done, x, y] }
  b: { impl: { kind: agent, agent: w } }
  fix: { impl: { kind: agent, agent: w } }
  hook: { impl: { kind: sequence, calls: [{ call: fix }] } }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
        rounds:
          - { from: a, max: 1, exceeded: [fix, stop] }
          - { from: a, max: 1, exceeded: [fix, skip] }
        outcome: { x: [fix, { restart: a }], y: [fix, stop] }
      - { call: b, before: [hook], after: [hook] }
"#;

#[test]
fn calls_that_share_an_occurrence_have_places_of_their_own() {
    let program =
        compile_fixture("one.yaml", ONE_OCCURRENCE).unwrap_or_else(|errors| panic!("{errors:#?}"));
    let root = program.root_frame(&name("p")).unwrap();
    let at =
        |site: &str, chain: PlaceChain| resolve(&program, &root, &place(site, vec![(chain, 0)]));
    let pairs = [
        (
            "p/a/fix",
            at("a", site_outcome("x")),
            at("a", site_outcome("y")),
            [vec![ChainEntry::Restart(name("a"))], vec![ChainEntry::Stop]],
        ),
        (
            "p/a/fix",
            at("a", exceeded("a", 0)),
            at("a", exceeded("a", 1)),
            [vec![ChainEntry::Stop], vec![ChainEntry::Skip]],
        ),
        (
            "p/b/hook",
            at("b", PlaceChain::SiteBefore),
            at("b", site_after()),
            [vec![], vec![]],
        ),
    ];
    for (shared, first, second, [after_first, after_second]) in &pairs {
        assert_eq!((&first.path, &second.path), (&path(shared), &path(shared)));
        assert!(
            std::ptr::eq(first.occurrence, second.occurrence),
            "{shared}"
        );
        assert_eq!(
            (first.following, second.following),
            (&after_first[..], &after_second[..])
        );
    }
    let hook = pairs[2].1.expands.as_ref().expect("the hook is a sequence");
    assert_eq!(pairs[2].2.expands.as_ref(), Some(hook));
    assert_eq!(
        resolve(&program, hook, &place("fix", vec![])).path,
        path("p/b/hook/fix")
    );
}

/// A call of `a` in an outcome chain of another call of `a`, written on the pipeline's call site.
const NESTED_CALL: &str = r#"
version: 1
agents: { w: {} }
actions:
  a: { impl: { kind: agent, agent: w }, outcomes: [done, again] }
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: a
        outcome: { again: [{ call: a, as: retry, outcome: { again: [escalate] } }] }
"#;

#[test]
fn a_call_of_an_action_in_a_chain_of_its_own_call_is_loaded_in_full() {
    let program =
        compile_fixture("nested.yaml", NESTED_CALL).unwrap_or_else(|errors| panic!("{errors:#?}"));
    let retry = path("p/a/retry");
    let escalate = below(&retry, "escalate");
    assert_eq!(program.calls[&retry].occurrences.len(), 1);
    assert_eq!(
        program.calls[&retry].occurrences[0].action.as_ref(),
        Some(&program.actions[&name("a")])
    );
    assert!(program.calls.contains_key(&escalate));
    let root = program.root_frame(&name("p")).unwrap();
    let again = || (site_outcome("again"), 0);
    assert_eq!(
        resolve(&program, &root, &place("a", vec![again()])).path,
        retry
    );
    assert_eq!(
        resolve(&program, &root, &place("a", vec![again(), again()])).path,
        escalate
    );
}

/// The row `p/outer/s` calls the sequence `inner`, whose site `x` calls `c`, and `outer`'s
/// `after` hook calls `c` as `s` with that same site in its outcome chain, so both calls meet at
/// `p/outer/s/x` and share one occurrence there, which holds the action whichever call is
/// expanded first.
const SHARED_WITH_A_SEQUENCE_SITE: &str = r#"
version: 1
agents: { w: {} }
actions:
  c: { impl: { kind: agent, agent: w }, outcomes: [done, again] }
  inner: { impl: { kind: sequence, calls: [{ call: c, as: x }] } }
  outer:
    impl: { kind: sequence, calls: [{ call: inner, as: s }] }
    after: [{ call: c, as: s, outcome: { again: [{ call: c, as: x }] } }]
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls: [{ call: outer }]
"#;

/// The row `p/outer/s` calls `c` with `{ call: c, as: x }` in its outcome chain, and `outer`'s
/// `after` hook calls `b` as `s` with the same chain, so both meet at `p/outer/s/x` and share one
/// occurrence there, which holds the action whichever call is expanded first.
const SHARED_WITH_A_HOOK_CHAIN: &str = r#"
version: 1
agents: { w: {} }
actions:
  b: { impl: { kind: agent, agent: w }, outcomes: [done, again] }
  c: { impl: { kind: agent, agent: w }, outcomes: [done, again] }
  outer:
    impl:
      kind: sequence
      calls: [{ call: c, as: s, outcome: { again: [{ call: c, as: x }] } }]
    after: [{ call: b, as: s, outcome: { again: [{ call: c, as: x }] } }]
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls: [{ call: outer }]
"#;

/// The action `o`'s `after` hook calls `own` as `s`, and its call site in `p` has an `after`
/// hook calling `site` as `s`; below both stands `{ call: a, as: x, outcome: { again:
/// [escalate] } }`, so the two calls meet at `p/o/s/x` and share one occurrence there, which
/// holds the action whichever call is expanded first.
fn shared_below_two_hooks(own: &str, site: &str) -> String {
    format!(
        r#"
version: 1
agents: {{ w: {{}} }}
actions:
  a: {{ impl: {{ kind: agent, agent: w }}, outcomes: [done, again] }}
  b: {{ impl: {{ kind: agent, agent: w }}, outcomes: [done, again] }}
  o:
    impl: {{ kind: agent, agent: w }}
    after:
      - {{ call: {own}, as: s, outcome: {{ again: [{{ call: a, as: x, outcome: {{ again: [escalate] }} }}] }} }}
pipelines:
  p:
    trigger: {{ issue: {{ type: Task }} }}
    state: implementing
    calls:
      - call: o
        after:
          - {{ call: {site}, as: s, outcome: {{ again: [{{ call: a, as: x, outcome: {{ again: [escalate] }} }}] }} }}
"#
    )
}

/// Every occurrence in `program` of a call of one of its actions holds that action.
fn every_defined_call_has_its_action(program: &CompiledProgram) {
    for (at, entry) in &program.calls {
        for occurrence in &entry.occurrences {
            if program.actions.contains_key(&occurrence.site.call) {
                assert!(occurrence.action.is_some(), "{at} has no action");
            }
        }
    }
}

/// The engine's rules of one frame against the counter simulation: a driver walks a frame's
/// routes as `simulate` does, and asks `FrameState::transfer` and `FrameState::end_exceeded` at
/// each guarded transfer and each end of an `exceeded` chain.
mod against_the_simulation {
    use std::collections::BTreeMap;

    use mintswarm_domain::engine::{CounterKey, ExceededEnd, FrameState, Guarded, Transfer};
    use mintswarm_domain::pipeline::load::ProgramFrame;
    use mintswarm_domain::pipeline::load::{CallPlace, CompiledProgram, PlaceChain, PlaceStep};
    use mintswarm_domain::pipeline::testing::{
        CallView, Control, Ending, EventKind, FrameView, Route, Script, Step, simulate,
    };
    use mintswarm_domain::pipeline::{CallPath, Name, Outcome};

    use super::{DEFINITIONS, FOUR_CALL, compile_fixture, compile_worked_example, outcome, path};

    /// The calls and transfers after which both stop.
    pub(super) const LIMIT: usize = 60;

    /// The scripts generated for each frame.
    const SCRIPTS: u64 = 24;

    /// The outcome of each visit of each call, for both the simulation and the driver.
    #[derive(Debug, Clone, Default)]
    pub(super) struct Visits {
        pub(super) defaults: BTreeMap<CallPath, Outcome>,
        pub(super) overrides: BTreeMap<(CallPath, u32), Outcome>,
    }

    impl Visits {
        pub(super) fn outcome(&self, path: &CallPath, visit: u32) -> Option<&Outcome> {
            self.overrides
                .get(&(path.clone(), visit))
                .or_else(|| self.defaults.get(path))
        }

        pub(super) fn script(&self) -> Script {
            let script = self
                .defaults
                .iter()
                .fold(Script::new(), |script, (path, outcome)| {
                    script.with_default(path.clone(), outcome.clone())
                });
            self.overrides
                .iter()
                .fold(script, |script, ((path, visit), outcome)| {
                    script.with_override(path.clone(), *visit, outcome.clone())
                })
        }
    }

    /// A fixed generator: a linear congruential one, so every run of the test sees the same
    /// scripts.
    #[derive(Debug, Clone)]
    pub(super) struct Lcg(pub(super) u64);

    impl Lcg {
        pub(super) fn next(&mut self, below: usize) -> usize {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let below = u64::try_from(below).unwrap();
            usize::try_from((self.0 >> 33) % below).unwrap()
        }
    }

    /// Every call of `route`, at any depth.
    fn route_calls<'v>(route: &'v Route, out: &mut Vec<&'v CallView>) {
        for step in &route.0 {
            if let Step::Call(call) = step {
                calls_of(call, out);
            }
        }
    }

    fn calls_of<'v>(call: &'v CallView, out: &mut Vec<&'v CallView>) {
        out.push(call);
        for route in call.outcomes.values() {
            route_calls(route, out);
        }
    }

    /// Every call of `view`: its sites, the calls of their routes and of their `exceeded` chains.
    fn every_call(view: &FrameView) -> Vec<&CallView> {
        let mut out = Vec::new();
        for site in &view.sites {
            calls_of(&site.call, &mut out);
            for guard in &site.guards {
                route_calls(&guard.exceeded, &mut out);
            }
        }
        out
    }

    /// A script that gives every visit of every call of `view` an outcome the generator seeded
    /// with `seed` chooses.
    pub(super) fn generated(view: &FrameView, seed: u64) -> Visits {
        let mut rng = Lcg(seed);
        let mut visits = Visits::default();
        for call in every_call(view) {
            let outcomes: Vec<&Outcome> = call.outcomes.keys().collect();
            if outcomes.is_empty() || visits.defaults.contains_key(&call.path) {
                continue;
            }
            visits
                .defaults
                .insert(call.path.clone(), outcomes[0].clone());
            for visit in 1..=u32::try_from(LIMIT).unwrap() {
                let chosen = outcomes[rng.next(outcomes.len())].clone();
                visits.overrides.insert((call.path.clone(), visit), chosen);
            }
        }
        visits
    }

    /// What the driver and the simulation are compared on, beside the ending.
    #[derive(Debug, Clone, PartialEq, Eq)]
    enum Ruled {
        Ahead(usize),
        Cancelled(usize),
        DoStep(Name),
    }

    /// A driven run.
    #[derive(Debug, Default)]
    struct Driven {
        ending: Option<Ending>,
        transfers: Vec<u32>,
        counters: Vec<u32>,
        events: Vec<(Ruled, Vec<u32>)>,
        /// A `do_step` applied a hold whose reset named a counter above 0.
        applied_raised: bool,
        /// An end dropped a hold whose reset named a counter above 0.
        dropped_raised: bool,
        /// A transfer out of an `exceeded` chain went ahead.
        exceeded_ahead: bool,
        /// A transfer out of an `exceeded` chain was cancelled.
        exceeded_cancelled: bool,
    }

    /// Why a drive stopped short of an ending.
    enum Halt {
        Limit,
        Fail,
    }

    enum Next {
        At(usize),
        End(Ending),
    }

    type Ended = Option<(Control, Vec<usize>)>;

    struct Drive<'a> {
        view: &'a FrameView,
        list: &'a ProgramFrame,
        visits: &'a Visits,
        read_back: bool,
        state: FrameState,
        seen: BTreeMap<CallPath, u32>,
        steps: usize,
        driven: Driven,
    }

    impl Drive<'_> {
        fn key(&self, counter: usize) -> CounterKey {
            let view = &self.view.counters[counter];
            CounterKey {
                guarded: view.guarded.clone(),
                from: view.from.clone(),
            }
        }

        fn counters(&self) -> Vec<u32> {
            (0..self.view.counters.len())
                .map(|counter| self.state.counters.get(&self.key(counter)))
                .collect()
        }

        /// Takes `state`, written and read back first when the drive asks for it.
        fn take(&mut self, state: FrameState) {
            self.state = if self.read_back {
                let text = serde_json::to_string(&state).unwrap();
                let back: FrameState = serde_json::from_str(&text).unwrap();
                assert_eq!(back, state);
                back
            } else {
                state
            };
        }

        fn event(&mut self, ruled: Ruled) {
            let counters = self.counters();
            self.driven.events.push((ruled, counters));
        }

        /// Whether the hold in place names a counter above 0 among its resets.
        fn hold_raised(&self) -> bool {
            self.state.hold.as_ref().is_some_and(|hold| {
                hold.resets
                    .iter()
                    .any(|reset| self.state.counters.get(reset) > 0)
            })
        }

        fn tick(&mut self) -> Result<(), Halt> {
            self.steps += 1;
            if self.steps > LIMIT {
                Err(Halt::Limit)
            } else {
                Ok(())
            }
        }

        fn call(&mut self, call: &CallView) -> Result<Ended, Halt> {
            self.tick()?;
            let visit = {
                let count = self.seen.entry(call.path.clone()).or_default();
                *count += 1;
                *count
            };
            let outcome = self.visits.outcome(&call.path, visit).ok_or(Halt::Fail)?;
            let route = call.outcomes.get(outcome).ok_or(Halt::Fail)?;
            self.route(route)
        }

        fn route(&mut self, route: &Route) -> Result<Ended, Halt> {
            let mut resets = Vec::new();
            for step in &route.0 {
                match step {
                    Step::Reset(counter) => resets.push(*counter),
                    Step::Call(call) => {
                        if let Some(ended) = self.call(call)? {
                            return Ok(Some(ended));
                        }
                    }
                    Step::Control(control) => return Ok(Some((control.clone(), resets))),
                }
            }
            Ok(None)
        }

        fn index(&self, name: &Name) -> usize {
            self.view
                .sites
                .iter()
                .position(|site| site.name == *name)
                .unwrap()
        }

        fn control(
            &mut self,
            root: usize,
            control: Control,
            resets: Vec<usize>,
        ) -> Result<Next, Halt> {
            Ok(match control {
                Control::Skip => Next::At(root + 1),
                Control::SkipTo(target) => Next::At(self.index(&target)),
                Control::Restart(target) => return self.transfer(root, target, resets),
                Control::Exit(outcome) => Next::End(Ending::Exit(outcome)),
                Control::Stop => Next::End(Ending::Stop),
                Control::Rematch => Next::End(Ending::Rematch),
                Control::DoStep => return Err(Halt::Fail),
            })
        }

        /// Ends the `exceeded` chain the frame runs with `end`.
        fn end(&mut self, end: ExceededEnd) {
            if end == ExceededEnd::DoStep {
                self.driven.applied_raised |= self.hold_raised();
            } else {
                self.driven.dropped_raised |= self.hold_raised();
            }
            let state = self.state.end_exceeded(self.list, end).unwrap();
            self.take(state);
        }

        fn transfer(
            &mut self,
            root: usize,
            mut target: Name,
            mut resets: Vec<usize>,
        ) -> Result<Next, Halt> {
            let from = self.view.sites[root].name.clone();
            let mut exceeded: Option<PlaceStep> = None;
            loop {
                self.tick()?;
                let at = self.index(&target);
                // The issuer's place is exact only in its site, the chain's root, which is all
                // that `transfer` reads; its steps are a stand-in, since the view holds no
                // chain indexes.
                let issuer = CallPlace {
                    pass: self.state.pass(),
                    site: from.clone(),
                    steps: exceeded.iter().cloned().collect(),
                };
                let transfer = Transfer {
                    guarded: target.clone(),
                    issuer,
                    resets: resets.iter().map(|reset| self.key(*reset)).collect(),
                };
                let guard = self.view.sites[at]
                    .guards
                    .iter()
                    .find(|guard| guard.from == from)
                    .unwrap();
                let counter = guard.counter;
                // A transfer out of an `exceeded` chain drops its hold.
                self.driven.dropped_raised |= self.hold_raised();
                match self.state.transfer(self.list, &transfer).unwrap() {
                    Guarded::Ahead(state) => {
                        assert_eq!(state.position, u32::try_from(at).unwrap());
                        self.take(state);
                        self.driven.transfers[counter] += 1;
                        self.driven.exceeded_ahead |= exceeded.is_some();
                        self.event(Ruled::Ahead(counter));
                        return Ok(Next::At(at));
                    }
                    Guarded::Cancelled {
                        state,
                        guarded,
                        rounds,
                    } => {
                        assert_eq!(guarded, target);
                        self.take(state);
                        self.driven.exceeded_cancelled |= exceeded.is_some();
                        self.event(Ruled::Cancelled(counter));
                        let next = match self.route(&guard.exceeded)? {
                            None => {
                                self.end(ExceededEnd::FallThrough);
                                Next::At(root + 1)
                            }
                            Some((Control::Skip, _)) => {
                                self.end(ExceededEnd::Skip);
                                Next::At(root + 1)
                            }
                            Some((Control::DoStep, _)) => {
                                self.end(ExceededEnd::DoStep);
                                assert_eq!(self.state.position, u32::try_from(at).unwrap());
                                self.event(Ruled::DoStep(target.clone()));
                                Next::At(at)
                            }
                            Some((Control::Restart(next), next_resets)) => {
                                exceeded = Some(PlaceStep {
                                    chain: PlaceChain::Exceeded { guarded, rounds },
                                    index: 0,
                                });
                                target = next;
                                resets = next_resets;
                                continue;
                            }
                            Some((Control::SkipTo(next), _)) => {
                                self.end(ExceededEnd::SkipTo);
                                Next::At(self.index(&next))
                            }
                            Some((Control::Exit(outcome), _)) => {
                                self.end(ExceededEnd::Exit);
                                Next::End(Ending::Exit(outcome))
                            }
                            Some((Control::Stop, _)) => {
                                self.end(ExceededEnd::Stop);
                                Next::End(Ending::Stop)
                            }
                            Some((Control::Rematch, _)) => {
                                self.end(ExceededEnd::Rematch);
                                Next::End(Ending::Rematch)
                            }
                        };
                        return Ok(next);
                    }
                }
            }
        }

        fn run(&mut self) -> Result<Ending, Halt> {
            let mut at = 0;
            loop {
                let Some(site) = self.view.sites.get(at) else {
                    return Ok(Ending::Done);
                };
                at = match self.call(&site.call)? {
                    None => at + 1,
                    Some((control, resets)) => match self.control(at, control, resets)? {
                        Next::At(next) => next,
                        Next::End(ending) => return Ok(ending),
                    },
                };
            }
        }
    }

    /// Drives `view`, whose call list is `list`, under `visits`, the state written and read back
    /// after every rule when `read_back` holds; `None` when a call is unscripted or cannot
    /// return its scripted outcome.
    fn drive(
        view: &FrameView,
        list: &ProgramFrame,
        visits: &Visits,
        read_back: bool,
    ) -> Option<Driven> {
        let mut drive = Drive {
            view,
            list,
            visits,
            read_back,
            state: FrameState::entered(),
            seen: BTreeMap::new(),
            steps: 0,
            driven: Driven {
                transfers: vec![0; view.counters.len()],
                ..Driven::default()
            },
        };
        let ending = match drive.run() {
            Ok(ending) => ending,
            Err(Halt::Limit) => Ending::StepLimit,
            Err(Halt::Fail) => return None,
        };
        let applied = drive
            .driven
            .events
            .iter()
            .filter(|(ruled, _)| !matches!(ruled, Ruled::Cancelled(_)))
            .count();
        assert_eq!(
            drive.state.pass(),
            u32::try_from(applied + 1).unwrap(),
            "each transfer ahead and each do_step starts a pass"
        );
        drive.driven.counters = drive.counters();
        drive.driven.ending = Some(ending);
        Some(drive.driven)
    }

    /// Runs `visits` on `view` through the simulation and the driver, plainly and with the state
    /// read back after every rule, asserts that they agree, and gives the plain drive.
    fn agree(view: &FrameView, list: &ProgramFrame, visits: &Visits, what: &str) -> Option<Driven> {
        let run = simulate(view, &visits.script(), LIMIT);
        let plain = drive(view, list, visits, false);
        let read_back = drive(view, list, visits, true);
        let (run, plain, read_back) = match (run, plain, read_back) {
            (Ok(run), Some(plain), Some(read_back)) => (run, plain, read_back),
            (Err(_), None, None) => return None,
            (run, plain, _) => panic!("{what}: only one fails: {run:#?} {plain:#?}"),
        };
        let events: Vec<(Ruled, Vec<u32>)> = run
            .trace
            .iter()
            .filter_map(|event| {
                let ruled = match &event.kind {
                    EventKind::TransferAhead(counter) => Ruled::Ahead(*counter),
                    EventKind::TransferCancelled(counter) => Ruled::Cancelled(*counter),
                    EventKind::DoStep(guarded) => Ruled::DoStep(guarded.clone()),
                    _ => return None,
                };
                Some((ruled, event.counters.clone()))
            })
            .collect();
        for driven in [&plain, &read_back] {
            assert_eq!(driven.ending.as_ref(), Some(&run.ending), "{what}");
            assert_eq!(driven.transfers, run.transfers, "{what}");
            assert_eq!(driven.events, events, "{what}");
            assert_eq!(driven.counters, run.counters, "{what}");
        }
        Some(plain)
    }

    /// Every frame of `program`, with its view.
    fn frames(program: &CompiledProgram) -> Vec<(FrameView, ProgramFrame)> {
        let mut out = Vec::new();
        for (at, frames) in &program.frames {
            for frame in frames {
                let view = match &frame.call {
                    Some(call) => FrameView::from_program_at(program, at, call),
                    None => FrameView::from_program(program, at),
                };
                out.push((view.unwrap_or_else(|e| panic!("{at}: {e}")), frame.clone()));
            }
        }
        out
    }

    /// What the runs of a test saw, across its scripts.
    #[derive(Default)]
    struct Seen {
        runs: usize,
        transfers: u32,
        applied_raised: bool,
        dropped_raised: bool,
        exceeded_ahead: bool,
        exceeded_cancelled: bool,
    }

    impl Seen {
        fn add(&mut self, driven: Option<Driven>) {
            let Some(driven) = driven else {
                return;
            };
            self.runs += 1;
            self.transfers += driven.transfers.iter().sum::<u32>();
            self.applied_raised |= driven.applied_raised;
            self.dropped_raised |= driven.dropped_raised;
            self.exceeded_ahead |= driven.exceeded_ahead;
            self.exceeded_cancelled |= driven.exceeded_cancelled;
        }
    }

    /// The scripted `review_cap` runs on `implementation/implement`: `run_gates` fails once
    /// after `review_code`'s counter has reached its `max`, and before the transfer that is
    /// cancelled, then `review_cap` answers `choice`.
    fn review_cap_visits(choice: &str) -> Visits {
        let under = |name: &str| path(&format!("implementation/implement/{name}"));
        let mut visits = Visits::default();
        for (call, done) in [
            ("write_code", "done"),
            ("run_gates", "pass"),
            ("push", "done"),
            ("check_review", "stale"),
            ("review_code", "change_request"),
        ] {
            visits.defaults.insert(under(call), outcome(done));
        }
        visits
            .overrides
            .insert((under("run_gates"), 6), outcome("fail"));
        visits
            .overrides
            .insert((under("write_code/review_cap"), 1), outcome(choice));
        if choice == "continue" {
            visits
                .overrides
                .insert((under("check_review"), 7), outcome("current"));
        }
        visits
    }

    #[test]
    fn the_engine_rules_agree_with_the_simulation() {
        let mut seen = Seen::default();
        let program = compile_worked_example(DEFINITIONS);
        let frames = frames(&program);
        assert!(frames.len() > 1);
        for (view, list) in &frames {
            for seed in 0..SCRIPTS {
                let what = format!("{} with script {seed}", view.path);
                let driven = agree(view, list, &generated(view, seed), &what);
                assert!(driven.is_some(), "{what}");
                seen.add(driven);
            }
        }
        let implement = path("implementation/implement");
        let view = FrameView::from_program(&program, &implement).unwrap();
        let (_, list) = frames
            .iter()
            .find(|(candidate, _)| *candidate == view)
            .unwrap();
        for choice in ["continue", "accept", "stop"] {
            let driven = agree(&view, list, &review_cap_visits(choice), choice);
            assert!(driven.is_some(), "{choice}");
            seen.add(driven);
        }

        for m in 1..=4u32 {
            let text = FOUR_CALL.replace("max: 2", &format!("max: {m}"));
            let program = compile_fixture("four-call.yaml", &text).unwrap();
            let view = FrameView::from_program(&program, &path("p")).unwrap();
            let list = &program.frames[&path("p")][0];
            for seed in 0..SCRIPTS {
                let driven = agree(&view, list, &generated(&view, seed), &format!("m = {m}"));
                assert!(driven.is_some(), "m = {m}");
                seen.add(driven);
            }
        }

        assert!(seen.runs > 0 && seen.transfers > 0);
        assert!(
            seen.applied_raised,
            "a do_step applies a raised counter's reset"
        );
        assert!(seen.dropped_raised, "an end drops a raised counter's reset");
    }

    /// A call list modelled on `an_inner_exceeded_chain_restarting_an_outer_loop_passes`, with a
    /// third, lowest counter `(c, r)` that `b`'s `exceeded` chain resets before it restarts `a`.
    const INNER_RESTARTS_OUTER: &str = r#"
version: 1
agents:
  coder: {}
actions:
  w:
    impl: { kind: agent, agent: coder }
  q:
    impl: { kind: agent, agent: coder }
    outcomes: [done, again]
pipelines:
  p:
    trigger: { issue: { type: Task } }
    state: implementing
    calls:
      - call: w
        as: a
        rounds: [{ from: r, max: 2, exceeded: [skip] }]
      - call: w
        as: b
        rounds:
          - from: r
            max: 1
            exceeded: [{ reset: { call: c, rounds: r } }, { restart: a }]
      - call: w
        as: c
        rounds: [{ from: r, max: 1, exceeded: [skip] }]
      - call: q
        as: r
        outcome: { done: [{ restart: b }], again: [{ restart: c }] }
"#;

    #[test]
    fn a_restart_out_of_an_exceeded_chain_agrees_with_the_simulation() {
        let program = compile_fixture("inner-restarts-outer.yaml", INNER_RESTARTS_OUTER)
            .unwrap_or_else(|errors| panic!("{errors:#?}"));
        let view = FrameView::from_program(&program, &path("p")).unwrap();
        let list = &program.frames[&path("p")][0];
        assert_eq!(view.counters.len(), 3);
        let mut seen = Seen::default();
        for seed in 0..SCRIPTS * 4 {
            let driven = agree(
                &view,
                list,
                &generated(&view, seed),
                &format!("script {seed}"),
            );
            assert!(driven.is_some(), "script {seed}");
            seen.add(driven);
        }
        assert!(seen.exceeded_ahead, "a restart out of the chain goes ahead");
        assert!(
            seen.exceeded_cancelled,
            "a restart out of the chain is cancelled"
        );
        assert!(seen.dropped_raised, "an end drops a raised counter's reset");
    }
}

#[path = "pipelines/engine_cancel.rs"]
mod engine_cancel;
#[path = "pipelines/engine_drive.rs"]
mod engine_drive;
#[path = "pipelines/engine_event_waits.rs"]
mod engine_event_waits;
#[path = "pipelines/engine_failover.rs"]
mod engine_failover;
#[path = "pipelines/engine_rewinds.rs"]
mod engine_rewinds;
#[path = "pipelines/engine_step.rs"]
mod engine_step;
#[path = "pipelines/engine_timeouts.rs"]
mod engine_timeouts;
