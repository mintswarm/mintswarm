//! `tenets`: the import configuration deserialises into `domain::tenets::Settings`, and this
//! repository's own tenet documents (its export manifest, local packs and tenets) parse into the
//! domain types.

#![cfg(test)]

use std::path::{Path, PathBuf};

use mintswarm_config::{load_repo_config, parse_yaml};
use mintswarm_domain::tenets::{
    FrontMatter, Intent, Manifest, Origin, Override, Pack, Pin, Precedence, Strength,
};
use serde_json::{Value, json};

const REPO_JSON: &str = include_str!("conformance/repo-config.json");

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn load_with(tenets: Value) -> Result<mintswarm_config::RepoConfig, mintswarm_config::Error> {
    let mut config: Value = serde_json::from_str(REPO_JSON).expect("repo-config.json is JSON");
    config
        .as_object_mut()
        .expect("the config is a mapping")
        .insert("tenets".to_owned(), tenets);
    let text = serde_json::to_string_pretty(&config).expect("a JSON value serialises");
    load_repo_config(&text)
}

fn refused_at(tenets: Value) -> String {
    match load_with(tenets) {
        Ok(_) => panic!("the config loads"),
        Err(error) => error.path().to_owned(),
    }
}

/// A YAML file of this repository, parsed as yq would.
fn yaml(path: &Path) -> Value {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    parse_yaml(&text).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
}

#[test]
fn the_live_section_loads_typed() {
    let text = std::fs::read_to_string(repo_root().join(".mintswarm/config.yaml"))
        .expect("the repository config is readable");
    let config = load_repo_config(&text).expect("the live config loads");
    let tenets = config.tenets();
    let conventions = tenets
        .conventions
        .as_ref()
        .expect("conventions are declared");
    assert_eq!(conventions.precedence, Precedence::Tenets);
    let rust = tenets
        .sources
        .iter()
        .find(|s| s.pack.as_str() == "@mintswarm/tenets:rust")
        .expect("the tenets Rust pack is imported");
    assert!(matches!(
        &rust.origin,
        Origin::External {
            pin: Pin::Tag(_),
            ..
        }
    ));
    assert!(rust.overrides.values().all(|o| matches!(
        o,
        Override::Strength {
            strength: Strength::Must,
            ..
        }
    )));
    assert!(
        tenets
            .sources
            .iter()
            .any(|s| s.pack.as_str() == "@mintswarm/mintswarm:web" && s.origin == Origin::SelfRepo)
    );
}

#[test]
fn every_local_tenet_document_parses() {
    let root = repo_root();
    let manifest: Manifest = serde_json::from_value(yaml(&root.join(".mintswarm/tenets.yaml")))
        .expect("the manifest parses");
    assert_eq!(manifest.namespace.as_str(), "@mintswarm/mintswarm");
    for (name, exported) in &manifest.packs {
        assert_eq!(exported.intent, Intent::Internal);
        let dir = root.join(&exported.path);
        let pack: Pack =
            serde_json::from_value(yaml(&dir.join("pack.yaml"))).expect("the pack parses");
        assert_eq!(&pack.id, name);
        let mut tenets = 0;
        for entry in std::fs::read_dir(dir.join("tenets")).expect("the pack has tenets") {
            let path = entry.expect("a directory entry").path();
            let text = std::fs::read_to_string(&path).expect("a tenet is readable");
            let front = text
                .strip_prefix("---\n")
                .and_then(|rest| rest.split_once("\n---\n"))
                .map(|(front, _)| front)
                .unwrap_or_else(|| panic!("{}: no front matter", path.display()));
            let value = parse_yaml(front).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let tenet: FrontMatter =
                serde_json::from_value(value).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            let stem = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            assert_eq!(
                tenet.id.as_str(),
                format!("{}:{name}/{stem}", manifest.namespace)
            );
            tenets += 1;
        }
        assert!(tenets > 0, "{name} has tenets");
    }
}

#[test]
fn absent_means_no_imports() {
    let mut config: Value = serde_json::from_str(REPO_JSON).expect("repo-config.json is JSON");
    config.as_object_mut().unwrap().remove("tenets");
    let text = serde_json::to_string_pretty(&config).unwrap();
    let loaded = load_repo_config(&text).expect("the config loads");
    assert!(loaded.tenets().sources.is_empty() && loaded.tenets().conventions.is_none());
}

#[test]
fn malformed_sections_are_refused_where_they_break() {
    let tenets = || json!({ "pack": "@mintswarm/tenets:rust", "from": "git+https://github.com/mintswarm/tenets", "tag": "rust/v0.1.4" });
    let with = |change: fn(&mut serde_json::Map<String, Value>)| {
        let mut source = tenets();
        change(source.as_object_mut().unwrap());
        json!({ "sources": [source] })
    };
    let cases: Vec<(Value, &str)> = vec![
        (json!([]), "tenets"),
        (json!({ "packs": [] }), "tenets.packs"),
        (json!({ "sources": {} }), "tenets.sources"),
        (
            json!({ "sources": [["@mintswarm/tenets:rust", "self"]] }),
            "tenets.sources[0]",
        ),
        (
            json!({ "conventions": [["AGENTS.md"], "tenets"] }),
            "tenets.conventions",
        ),
        (
            json!({ "conventions": { "paths": ["AGENTS.md"] } }),
            "tenets.conventions",
        ),
        (
            with(|s| {
                s.insert("pack".into(), json!("mintswarm/tenets:rust"));
            }),
            "tenets.sources[0]",
        ),
        (
            with(|s| {
                s.remove("tag");
            }),
            "tenets.sources[0]",
        ),
        (
            with(|s| {
                s.insert("hash".into(), json!("a".repeat(40)));
            }),
            "tenets.sources[0]",
        ),
        (
            with(|s| {
                s.insert("from".into(), json!("self"));
            }),
            "tenets.sources[0]",
        ),
        (
            with(|s| {
                s.insert("from".into(), json!("http://example.com"));
            }),
            "tenets.sources[0]",
        ),
        (
            with(|s| {
                s.insert("bias".into(), json!(1.5));
            }),
            "tenets.sources[0]",
        ),
        (
            with(|s| {
                s.insert("extra".into(), json!(1));
            }),
            "tenets.sources[0]",
        ),
        (
            with(|s| {
                s.insert("tenets".into(), json!({ "x": { "skip": true } }));
            }),
            "tenets.sources[0]",
        ),
        (
            with(|s| {
                s.insert(
                    "tenets".into(),
                    json!({ "x": { "skip": true, "strength": "may", "reason": "r" } }),
                );
            }),
            "tenets.sources[0]",
        ),
        (
            with(|s| {
                s.insert("tenets".into(), json!({ "x": {} }));
            }),
            "tenets.sources[0]",
        ),
        (
            with(|s| {
                s.insert("tenets".into(), json!({ "Bad": { "strength": "must" } }));
            }),
            "tenets.sources[0]",
        ),
    ];
    for (tenets, path) in cases {
        assert_eq!(refused_at(tenets.clone()), path, "{tenets}");
    }
}

#[test]
fn overrides_and_pins_load() {
    let config = load_with(json!({ "sources": [
        { "pack": "@acme/packs:misra-c", "from": "git+ssh://git.acme.internal/p.git", "hash": "0123456789abcdef0123456789abcdef01234567", "enabled": false, "reason": "we ship with acme" },
        { "pack": "@mintswarm/tenets:typescript", "from": "git+https://github.com/mintswarm/tenets", "tag": "typescript/v0.1.1",
          "tenets": { "readonly-data": { "strength": "should" }, "named-exports": { "skip": true, "reason": "routes need defaults" } } },
    ]}))
    .expect("the config loads");
    let [misra, ts] = config.tenets().sources.as_slice() else {
        panic!("two sources");
    };
    assert!(!misra.enabled && misra.reason.as_deref() == Some("we ship with acme"));
    assert!(matches!(
        &misra.origin,
        Origin::External {
            pin: Pin::Hash(_),
            ..
        }
    ));
    assert!(matches!(
        ts.overrides.values().find(|o| matches!(o, Override::Skip { .. })),
        Some(Override::Skip { reason }) if reason == "routes need defaults"
    ));
}

/// The snapshot with `system` and `domain` set on the `web` component.
fn load_with_web_profile(
    system: Value,
    domain: Value,
) -> Result<mintswarm_config::RepoConfig, mintswarm_config::Error> {
    let mut config: Value = serde_json::from_str(REPO_JSON).expect("repo-config.json is JSON");
    config["components"]["web"]["system"] = system;
    config["components"]["web"]["domain"] = domain;
    let text = serde_json::to_string_pretty(&config).expect("a JSON value serialises");
    load_repo_config(&text)
}

#[test]
fn a_components_system_and_domain_are_its_profile() {
    let config = load_with_web_profile(
        json!({ "lang": ["typescript"], "framework": ["react"] }),
        json!(["accessibility"]),
    )
    .expect("the config loads");
    let web = &config.components()["web"];
    assert_eq!(web.paths, ["web/**"]);
    let profile = serde_json::to_value(&web.profile).expect("a profile serialises");
    assert_eq!(
        profile,
        json!({ "system": { "framework": ["react"], "lang": ["typescript"] }, "domain": ["accessibility"] })
    );
    assert!(config.components()["docs"].profile.system.is_empty());
}

#[test]
fn a_malformed_profile_is_refused_at_its_component() {
    for (system, domain) in [
        (json!(["typescript"]), json!([])),
        (json!({ "lang": "typescript" }), json!([])),
        (json!({ "Lang": ["typescript"] }), json!([])),
        (json!({}), json!("accessibility")),
        (json!({ "lang": ["ts"] }), json!([])),
    ] {
        let error = load_with_web_profile(system.clone(), domain.clone())
            .expect_err(&format!("{system} {domain} is refused"));
        assert!(
            error.path().starts_with("components.web"),
            "{system} {domain}: {}",
            error.path()
        );
    }
}
