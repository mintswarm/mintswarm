//! `render`: a scratch repository importing one of its own packs and one from a local clone of
//! another repository, rendered for different selections.

#![cfg(test)]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;

use mintswarm_domain::tenets::{Kind, Scalar, Selection, Strength};
use mintswarm_tenets::render::{GitTree, Rendered, WorkTree, render};
use mintswarm_tenets::{import_urls, validate_imports};
use serde_json::{Value, json};

const REPO_JSON: &str = include_str!("fixtures/repo-config.json");
const EXT_URL: &str = "git+https://example.invalid/ext";

fn write(root: &Path, relative: &str, text: &str) {
    let path = root.join(relative);
    std::fs::create_dir_all(path.parent().expect("a file has a parent")).expect("mkdir");
    std::fs::write(path, text).expect("write");
}

fn git(dir: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
        .args(args)
        .output()
        .expect("git runs");
    assert!(out.status.success(), "git {args:?}: {out:?}");
    String::from_utf8(out.stdout).expect("UTF-8")
}

fn tenet(id: &str, strength: &str, statement: &str, applies: &str) -> String {
    let applies = if applies.is_empty() {
        String::new()
    } else {
        format!("applies: {applies}\n")
    };
    format!(
        "---\nid: \"{id}\"\nstatement: \"{statement}\"\nstrength: \"{strength}\"\n{applies}---\n## Rationale\nr\n## Compliant\n- c\n## Contradicting\n- x\n"
    )
}

/// The other repository: pack `p` for TypeScript, tagged `p/v1`, then changed after the tag.
fn external(root: &Path) -> String {
    git(root, &["init", "-q"]);
    write(
        root,
        ".mintswarm/tenets.yaml",
        "namespace: \"@acme/ext\"\npacks:\n  p: { path: \"p\", intent: \"public\" }\n",
    );
    write(
        root,
        "p/pack.yaml",
        r#"id: "p"
name: "Ext"
applies: { kind: ["plan", "code"], system: { lang: ["typescript"] } }
parameters:
  - name: "width"
    type: "integer"
    derive: [{ file: ".prettierrc.json", format: "json", key: "printWidth" }]
    default: 80
context: ["Lines wrap at {{ width }}."]
"#,
    );
    let t = |slug: &str, strength: &str, statement: &str, applies: &str| {
        tenet(&format!("@acme/ext:p/{slug}"), strength, statement, applies)
    };
    write(
        root,
        "p/tenets/wrap.md",
        &t("wrap", "should", "Wrap at {{ width }}.", ""),
    );
    write(
        root,
        "p/tenets/skipme.md",
        &t("skipme", "should", "Skipped.", ""),
    );
    write(
        root,
        "p/tenets/raised.md",
        &t("raised", "should", "Raised.", ""),
    );
    write(
        root,
        "p/tenets/styles.md",
        &t("styles", "may", "Styles.", "{ paths: [\"**/*.css\"] }"),
    );
    write(
        root,
        "p/tenets/plans.md",
        &t("plans", "should", "Plans only.", "{ kind: [\"plan\"] }"),
    );
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "p v1"]);
    git(root, &["tag", "p/v1"]);
    let tagged = git(root, &["rev-parse", "HEAD"]).trim().to_owned();
    write(
        root,
        "p/tenets/wrap.md",
        &t("wrap", "should", "CHANGED.", ""),
    );
    git(root, &["commit", "-q", "-am", "after the tag"]);
    tagged
}

/// The repository rendered for: the config snapshot with profiles on `web` and `runner`, one
/// pack of its own and `p` imported at `p/v1`.
fn repository(root: &Path) {
    git(root, &["init", "-q"]);
    let mut config: Value = serde_json::from_str(REPO_JSON).expect("repo-config.json is JSON");
    let components = config["components"]
        .as_object_mut()
        .expect("components is a mapping");
    components["web"]["system"] = json!({ "lang": ["typescript"], "framework": ["react"] });
    components["web"]["domain"] = json!(["accessibility"]);
    components["runner"]["system"] = json!({ "lang": ["rust"] });
    config["tenets"] = json!({
        "conventions": { "paths": ["AGENTS.md"], "precedence": "tenets" },
        "sources": [
            {
                "pack": "@acme/ext:p",
                "from": EXT_URL,
                "tag": "p/v1",
                "tenets": {
                    "skipme": { "skip": true, "reason": "not here" },
                    "raised": { "strength": "must" }
                }
            },
            { "pack": "@acme/repo:local", "from": "self" }
        ]
    });
    write(
        root,
        ".mintswarm/config.yaml",
        &serde_json::to_string_pretty(&config).expect("JSON"),
    );
    write(
        root,
        ".mintswarm/tenets.yaml",
        "namespace: \"@acme/repo\"\npacks:\n  local: { path: \"local\", intent: \"internal\" }\n",
    );
    write(root, "local/pack.yaml", "id: \"local\"\nname: \"Local\"\n");
    write(
        root,
        "local/tenets/everywhere.md",
        &tenet("@acme/repo:local/everywhere", "must", "Everywhere.", ""),
    );
    write(
        root,
        "local/tenets/accessible.md",
        &tenet(
            "@acme/repo:local/accessible",
            "should",
            "Accessible.",
            "{ domain: [\"accessibility\"] }",
        ),
    );
    write(root, ".prettierrc.json", "{ \"printWidth\": 90 }\n");
    write(root, "web/.prettierrc.json", "{ \"printWidth\": 120 }\n");
    write(root, "web/src/app.ts", "export {};\n");
    write(root, "web/src/app.css", "\n");
    git(root, &["add", "."]);
    git(root, &["commit", "-q", "-m", "repository"]);
}

struct Scratch {
    _dir: tempfile::TempDir,
    repo: PathBuf,
    clones: BTreeMap<String, PathBuf>,
    tagged: String,
}

fn scratch() -> Scratch {
    let dir = tempfile::tempdir().expect("a temporary directory");
    let repo = dir.path().join("repo");
    let ext = dir.path().join("ext");
    std::fs::create_dir_all(&repo).expect("mkdir");
    std::fs::create_dir_all(&ext).expect("mkdir");
    let tagged = external(&ext);
    repository(&repo);
    Scratch {
        _dir: dir,
        repo,
        clones: BTreeMap::from([(EXT_URL.to_owned(), ext)]),
        tagged,
    }
}

fn selection(kinds: &[Kind], components: &[&str], paths: &[&str]) -> Selection {
    Selection {
        kinds: kinds.iter().copied().collect(),
        components: components.iter().map(|c| (*c).to_owned()).collect(),
        paths: paths.iter().map(|p| (*p).to_owned()).collect(),
    }
}

fn rendered(s: &Scratch, selection: &Selection) -> Rendered {
    render(&WorkTree(s.repo.clone()), selection, &s.clones)
        .unwrap_or_else(|problems| panic!("{problems:#?}"))
}

fn ids(r: &Rendered) -> Vec<&str> {
    r.record.tenets.iter().map(|t| t.id.as_str()).collect()
}

#[test]
fn the_config_copy_loads_with_the_current_types() {
    if let Err(error) = mintswarm_config::load_repo_config(REPO_JSON) {
        panic!("the repository config copy does not load: {error}");
    }
}

#[test]
fn a_component_without_paths_gets_every_tenet_its_profile_and_kind_reach() {
    let s = scratch();
    let r = rendered(&s, &selection(&[Kind::Code], &["web"], &[]));
    assert_eq!(
        ids(&r),
        [
            "@acme/ext:p/raised",
            "@acme/ext:p/styles",
            "@acme/ext:p/wrap",
            "@acme/repo:local/accessible",
            "@acme/repo:local/everywhere",
        ]
    );
    assert!(r.index.contains("Wrap at 120."), "{}", r.index);
    assert!(r.index.contains("Lines wrap at 120."), "{}", r.index);
    assert!(!r.index.contains("CHANGED"), "read at the tag: {}", r.index);
    assert!(r.index.contains("follow the tenet over the convention"));
}

#[test]
fn the_record_shows_pins_parameters_overrides_and_skips() {
    let s = scratch();
    let r = rendered(&s, &selection(&[Kind::Code], &["web"], &[]));
    let ext = &r.record.packs[0];
    assert_eq!(ext.tag.as_deref(), Some("p/v1"));
    assert_eq!(ext.commit.as_deref(), Some(s.tagged.as_str()));
    assert_eq!(ext.parameters[0].from, "web/.prettierrc.json:printWidth");
    let raised = &r.record.tenets[0];
    assert_eq!(raised.strength, Strength::Must);
    assert_eq!(raised.declared, Some(Strength::Should));
    assert_eq!(r.record.skipped[0].id.as_str(), "@acme/ext:p/skipme");
    assert_eq!(r.record.skipped[0].reason, "not here");
    assert!(r.index.contains("**must** `@acme/ext:p/raised`"));
    assert!(!r.index.contains("skipme"));
    let yaml = r.record.yaml();
    assert!(yaml.contains("declared: should"), "{yaml}");
}

#[test]
fn paths_add_their_components_and_filter_tenets_with_globs() {
    let s = scratch();
    let r = rendered(&s, &selection(&[Kind::Code], &[], &["web/src/app.ts"]));
    assert_eq!(r.record.components, ["web"]);
    assert!(!ids(&r).contains(&"@acme/ext:p/styles"), "no CSS touched");
    let r = rendered(&s, &selection(&[Kind::Plan], &[], &["web/**"]));
    assert!(
        ids(&r).contains(&"@acme/ext:p/styles"),
        "web/** expands to the CSS file"
    );
    assert!(ids(&r).contains(&"@acme/ext:p/plans"));
}

#[test]
fn a_profile_without_the_dimension_or_domain_gets_no_such_tenet() {
    let s = scratch();
    let r = rendered(&s, &selection(&[Kind::Code], &["runner"], &[]));
    assert_eq!(ids(&r), ["@acme/repo:local/everywhere"]);
}

#[test]
fn self_is_read_at_a_commit() {
    let s = scratch();
    write(
        &s.repo,
        "local/tenets/everywhere.md",
        &tenet("@acme/repo:local/everywhere", "must", "UNCOMMITTED.", ""),
    );
    let tree = GitTree::at(&s.repo, "HEAD").expect("HEAD");
    let r = render(
        &tree,
        &selection(&[Kind::Code], &["runner"], &[]),
        &s.clones,
    )
    .unwrap_or_else(|p| panic!("{p:#?}"));
    assert!(r.index.contains("Everywhere."));
    assert!(!r.index.contains("UNCOMMITTED"));
}

#[test]
fn problems_stop_the_render() {
    let s = scratch();
    let problems = render(
        &WorkTree(s.repo.clone()),
        &selection(&[Kind::Code], &["nowhere"], &[]),
        &BTreeMap::new(),
    )
    .expect_err("problems");
    let text: Vec<String> = problems.iter().map(ToString::to_string).collect();
    assert!(
        text.iter().any(|p| p.contains("component nowhere")),
        "{text:#?}"
    );
    assert!(
        text.iter().any(|p| p.contains("has no local clone")),
        "{text:#?}"
    );
}

#[test]
fn components_that_disagree_on_a_parameter_are_a_problem() {
    let s = scratch();
    let mut config: Value = serde_json::from_str(
        &std::fs::read_to_string(s.repo.join(".mintswarm/config.yaml")).expect("config"),
    )
    .expect("JSON");
    config["components"]["docs"]["system"] = json!({ "lang": ["typescript"] });
    write(
        &s.repo,
        ".mintswarm/config.yaml",
        &serde_json::to_string_pretty(&config).expect("JSON"),
    );
    write(&s.repo, "docs/.prettierrc.json", "{ \"printWidth\": 70 }\n");
    let problems = render(
        &WorkTree(s.repo.clone()),
        &selection(&[Kind::Code], &["web", "docs"], &[]),
        &s.clones,
    )
    .expect_err("the widths disagree");
    assert!(
        problems.iter().any(|p| p.message.contains("disagree")),
        "{problems:#?}"
    );
}

/// Rewrites the scratch repository's config with `change`.
fn reconfigure(s: &Scratch, change: impl FnOnce(&mut Value)) {
    let path = s.repo.join(".mintswarm/config.yaml");
    let mut config: Value =
        serde_json::from_str(&std::fs::read_to_string(&path).expect("config")).expect("JSON");
    change(&mut config);
    std::fs::write(path, serde_json::to_string_pretty(&config).expect("JSON")).expect("write");
}

#[test]
fn no_tenet_for_the_selection_is_a_problem() {
    let s = scratch();
    reconfigure(&s, |c| c["tenets"]["sources"][1]["enabled"] = json!(false));
    let problems = render(
        &WorkTree(s.repo.clone()),
        &selection(&[Kind::Code], &["runner"], &[]),
        &s.clones,
    )
    .expect_err("runner gets no tenet");
    assert!(
        problems[0]
            .message
            .contains("no tenet applies to code work in runner"),
        "{problems:#?}"
    );
}

#[test]
fn a_repository_importing_nothing_renders_an_index_saying_so() {
    let s = scratch();
    reconfigure(&s, |c| {
        c.as_object_mut().expect("a mapping").remove("tenets");
    });
    let r = render(
        &WorkTree(s.repo.clone()),
        &selection(&[Kind::Code], &["runner"], &[]),
        &BTreeMap::new(),
    )
    .unwrap_or_else(|p| panic!("{p:#?}"));
    assert!(r.index.contains("imports no tenets"), "{}", r.index);
}

#[test]
fn a_broken_parameter_blocks_only_the_stages_its_pack_reaches() {
    let s = scratch();
    reconfigure(&s, |c| {
        c["tenets"]["sources"][0]["parameters"] = json!({ "width": "wide" });
        c["components"]["docs"]["system"] = json!({ "lang": ["typescript"] });
    });
    std::fs::remove_file(s.repo.join(".prettierrc.json")).expect("remove");
    let problems = render(
        &WorkTree(s.repo.clone()),
        &selection(&[Kind::Code], &["docs"], &[]),
        &s.clones,
    )
    .expect_err("docs gets ext's tenets, whose width is not an integer");
    assert!(
        problems
            .iter()
            .any(|p| p.message.contains("not of type integer")),
        "{problems:#?}"
    );
    let r = rendered(&s, &selection(&[Kind::Code], &["runner"], &[]));
    assert_eq!(ids(&r), ["@acme/repo:local/everywhere"]);
}

#[test]
fn a_stage_with_several_kinds_gets_the_tenets_of_each() {
    let s = scratch();
    let code = rendered(&s, &selection(&[Kind::Code], &["web"], &[]));
    assert!(!ids(&code).contains(&"@acme/ext:p/plans"));
    let both = rendered(&s, &selection(&[Kind::Code, Kind::Plan], &["web"], &[]));
    assert!(ids(&both).contains(&"@acme/ext:p/plans"));
    assert!(ids(&both).contains(&"@acme/ext:p/wrap"));
    assert!(
        both.index.contains("this work (plan, code)"),
        "{}",
        both.index
    );
}

#[test]
fn imports_are_validated_at_their_pin() {
    let s = scratch();
    let repo = WorkTree(s.repo.clone());
    assert_eq!(import_urls(&repo), [EXT_URL]);
    assert!(
        validate_imports(&repo, &s.clones).is_empty(),
        "{:#?}",
        validate_imports(&repo, &s.clones)
    );
    // Break the pack after the tag: the pinned commit still validates.
    let ext = &s.clones[EXT_URL];
    write(
        ext,
        "p/pack.yaml",
        "id: \"p\"\nname: \"Ext\"\napplies: { system: { lang: [\"ts\"] } }\n",
    );
    git(ext, &["commit", "-q", "-am", "abbreviated"]);
    assert!(validate_imports(&repo, &s.clones).is_empty());
    // Pin the broken commit: the problem is reported at the pin.
    git(ext, &["tag", "p/v2"]);
    reconfigure(&s, |c| c["tenets"]["sources"][0]["tag"] = json!("p/v2"));
    let problems = validate_imports(&repo, &s.clones);
    assert_eq!(problems.len(), 1, "{problems:#?}");
    assert_eq!(problems[0].path, format!("{EXT_URL}@p/v2: p/pack.yaml"));
    assert!(problems[0].message.contains("write \"typescript\""));
}

#[test]
fn an_import_without_a_clone_is_a_problem() {
    let s = scratch();
    let problems = validate_imports(&WorkTree(s.repo.clone()), &BTreeMap::new());
    assert!(
        problems[0].message.contains("has no local clone"),
        "{problems:#?}"
    );
}

/// Gives `local` the parameters `exceptions` (true) and `standard` (17), and conditioned
/// tenets, each written as `(slug, when)`.
fn conditioned_local(s: &Scratch, tenets: &[(&str, &str)]) {
    write(
        &s.repo,
        "local/pack.yaml",
        "id: \"local\"\nname: \"Local\"\nparameters:\n  - { name: \"exceptions\", type: \"boolean\", default: true }\n  - { name: \"standard\", type: \"integer\", default: 17 }\n",
    );
    for (slug, when) in tenets {
        write(
            &s.repo,
            &format!("local/tenets/{slug}.md"),
            &format!(
                "---\nid: \"@acme/repo:local/{slug}\"\nstatement: \"{slug}.\"\nstrength: \"should\"\nwhen: {when}\n---\n## Rationale\nr\n## Compliant\n- c\n## Contradicting\n- x\n"
            ),
        );
    }
}

/// The ids of `local`'s tenets rendered for the runner's code, by slug.
fn local_for_runner(s: &Scratch) -> Vec<String> {
    let r = rendered(s, &selection(&[Kind::Code], &["runner"], &[]));
    ids(&r)
        .into_iter()
        .filter_map(|id| id.strip_prefix("@acme/repo:local/"))
        .map(str::to_owned)
        .collect()
}

fn set_local_parameters(s: &Scratch, parameters: Value) {
    reconfigure(s, |c| c["tenets"]["sources"][1]["parameters"] = parameters);
}

#[test]
fn when_keeps_the_tenets_whose_conditions_hold_for_the_parameters() {
    let s = scratch();
    conditioned_local(
        &s,
        &[
            ("throws", "{ exceptions: true }"),
            ("returns", "{ exceptions: false }"),
            ("concepts", "{ standard: { min: 20 } }"),
            ("listed", "{ standard: [17, 23] }"),
            ("bounded", "{ standard: { min: 17, max: 23 } }"),
            ("both", "{ exceptions: true, standard: { min: 20 } }"),
        ],
    );
    assert_eq!(
        local_for_runner(&s),
        ["bounded", "everywhere", "listed", "throws"]
    );

    set_local_parameters(&s, json!({ "exceptions": false, "standard": 23 }));
    assert_eq!(
        local_for_runner(&s),
        ["bounded", "concepts", "everywhere", "listed", "returns"]
    );
    let r = rendered(&s, &selection(&[Kind::Code], &["runner"], &[]));
    assert!(!r.index.contains("throws."), "{}", r.index);
    let values: Vec<(&str, &Scalar)> = r.record.packs[1]
        .parameters
        .iter()
        .map(|p| (p.name.as_str(), &p.value))
        .collect();
    assert_eq!(
        values,
        [
            ("exceptions", &Scalar::Bool(false)),
            ("standard", &Scalar::Integer(23))
        ]
    );

    set_local_parameters(&s, json!({ "exceptions": true, "standard": 24 }));
    assert_eq!(
        local_for_runner(&s),
        ["both", "concepts", "everywhere", "throws"]
    );
}

#[test]
fn a_skipped_tenet_is_recorded_whatever_its_when_and_resolves_no_parameter() {
    let s = scratch();
    write(
        &s.repo,
        "local/pack.yaml",
        "id: \"local\"\nname: \"Local\"\nparameters:\n  - { name: \"needed\", type: \"string\" }\n",
    );
    std::fs::remove_file(s.repo.join("local/tenets/everywhere.md")).expect("remove");
    std::fs::remove_file(s.repo.join("local/tenets/accessible.md")).expect("remove");
    write(
        &s.repo,
        "local/tenets/gated.md",
        "---\nid: \"@acme/repo:local/gated\"\nstatement: \"Gated.\"\nstrength: \"should\"\nwhen: { needed: \"x\" }\n---\n## Rationale\nr\n## Compliant\n- c\n## Contradicting\n- x\n",
    );
    let web = selection(&[Kind::Code], &["web"], &[]);
    let problems = render(&WorkTree(s.repo.clone()), &web, &s.clones)
        .expect_err("needed has no value while gated reaches the stage");
    assert!(
        problems.iter().any(|p| p.message.contains("needed")),
        "{problems:#?}"
    );

    reconfigure(&s, |c| {
        c["tenets"]["sources"][1]["tenets"] =
            json!({ "gated": { "skip": true, "reason": "not ours" } });
    });
    let r = rendered(&s, &web);
    let skipped: Vec<&str> = r.record.skipped.iter().map(|k| k.id.as_str()).collect();
    assert!(skipped.contains(&"@acme/repo:local/gated"), "{skipped:?}");
    assert!(r.record.packs[1].parameters.is_empty());
}
