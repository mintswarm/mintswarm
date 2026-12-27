//! The permission documents: what the ceiling, a rule file and the policy read and write, and
//! their schemas.

#![cfg(test)]

use std::collections::{BTreeMap, BTreeSet};

use mintswarm_domain::permissions::{
    AllowConflict, Capability, Ceiling, CeilingFile, CommandDigest, DeclaredCapabilities, DenyRule,
    Effect, GrantFile, ItemRule, ItemRuleTarget, Matcher, Policy, PolicyBuild, Rule, ShellMatcher,
    build_policy,
};
use mintswarm_domain::pipeline::Version;
use mintswarm_domain::pipeline::schema::PinnedSchema;
use schemars::{JsonSchema, schema_for};
use serde::de::DeserializeOwned;
use serde_json::{Value, json};

/// The example document of `docs/architecture/permissions.md`'s ceiling section.
fn ceiling_example() -> Value {
    json!({
        "version": 1,
        "capabilities": ["read", "search", "shell", "edit"],
        "deny": {
            "shell": ["git push", "ssh"],
            "edit": [".mintswarm/ceiling.yaml", ".mintswarm/permissions/**"],
            "read": ["**/.env"],
        },
        "credentials": [],
        "network": { "hosts": ["index.crates.io", "static.crates.io"] },
    })
}

/// The example document of its permission grants section.
fn rule_example() -> Value {
    json!({
        "version": 1,
        "effect": "allow",
        "match": "cargo test",
        "exact": false,
        "note": "gates run unit tests",
    })
}

fn shell(text: &str, exact: bool) -> ShellMatcher {
    ShellMatcher::parse(text, exact).expect("a shell matcher")
}

/// A policy for the agent `merge-triage` with the example ceiling and one grant of each effect.
fn policy() -> Policy {
    let capabilities = BTreeMap::from([(
        "merge-triage".to_owned(),
        DeclaredCapabilities {
            file: "pipelines/agents/merge-triage.md".into(),
            capabilities: Capability::ALL.iter().copied().collect(),
        },
    )]);
    let ceiling = CeilingFile {
        path: ".mintswarm/ceiling.yaml".into(),
        blob: "c".repeat(64),
        ceiling: Ceiling::load(Some(ceiling_example())).expect("the example ceiling"),
    };
    let grants = [("allow", "cargo test", false), ("deny", "rm 'a b'", true)]
        .into_iter()
        .map(|(effect, text, exact)| {
            let name = Matcher::Shell(shell(text, exact)).file_name();
            let document = json!({"version": 1, "effect": effect, "match": text, "exact": exact});
            (
                format!("permissions/merge-triage/shell/{name}"),
                GrantFile::from_value("a".repeat(64), document),
            )
        })
        .collect();
    let PolicyBuild { policy, errors, .. } = build_policy(&capabilities, Some(&ceiling), &grants);
    assert_eq!(errors, []);
    policy
}

#[test]
fn an_absent_ceiling_is_open() {
    for document in [None, Some(json!({}))] {
        let ceiling = Ceiling::load(document).expect("an open ceiling");
        assert_eq!(
            ceiling.capabilities,
            BTreeSet::from([
                Capability::Read,
                Capability::Search,
                Capability::Shell,
                Capability::Edit
            ])
        );
        assert!(ceiling.deny.is_empty());
        assert!(ceiling.credentials.is_empty());
        assert!(ceiling.network.hosts.is_empty());
        assert_eq!(ceiling, Ceiling::default());
    }
}

#[test]
fn an_empty_capability_list_allows_none() {
    let ceiling = Ceiling::load(Some(json!({"capabilities": []}))).expect("a ceiling");
    assert!(ceiling.capabilities.is_empty());
}

#[test]
fn the_examples_read_and_write_back() {
    let ceiling = Ceiling::load(Some(ceiling_example())).expect("the example ceiling");
    assert_eq!(ceiling.deny[&Capability::Shell].len(), 2);
    assert_eq!(serde_json::to_value(&ceiling).unwrap(), ceiling_example());

    let rule: Rule = serde_json::from_value(rule_example()).expect("the example rule");
    assert_eq!((rule.effect, rule.exact), (Effect::Allow, false));
    assert_eq!(serde_json::to_value(&rule).unwrap(), rule_example());
    assert_eq!(serde_json::to_value(Version).unwrap(), json!(1));
}

#[test]
fn a_ceiling_that_may_lose_a_limit_is_refused() {
    for document in [
        // An emptied file, and keys whose lists were commented out.
        json!(null),
        // Lists of the keys' values in order.
        json!([]),
        json!([1]),
        json!([1, ["read"]]),
        json!({"network": []}),
        json!({"network": [["a"]]}),
        json!({"capabilities": null}),
        json!({"deny": null}),
        json!({"deny": {"shell": null}}),
        json!({"network": null}),
        json!({"version": null}),
        json!({"version": 2}),
        json!({"denies": {"shell": ["git push"]}}),
        json!({"deny": {"bash": ["git push"]}}),
        json!({"network": {"host": ["a"]}}),
        json!({"capabilities": ["read", "read"]}),
        json!({"capabilities": ["write"]}),
        json!({"credentials": [""]}),
        json!({"network": {"hosts": [""]}}),
    ] {
        assert!(Ceiling::load(Some(document.clone())).is_err(), "{document}");
    }
}

#[test]
fn a_bad_ceiling_matcher_is_a_load_error_that_names_it() {
    for (capability, text) in [("shell", "git *"), ("read", "../x")] {
        let document = json!({"deny": {capability: [text]}});
        let error = Ceiling::load(Some(document)).unwrap_err().to_string();
        assert!(
            error.contains(capability) && error.contains(text),
            "{error}"
        );
    }
}

#[test]
fn a_rule_needs_its_keys_and_knows_no_others() {
    for key in ["version", "effect", "match"] {
        let mut document = rule_example();
        document.as_object_mut().unwrap().remove(key);
        assert!(serde_json::from_value::<Rule>(document).is_err(), "{key}");
    }
    for (key, value) in [
        ("version", json!(2)),
        ("effect", json!("ask")),
        ("matches", json!("git")),
        ("exact", json!("false")),
    ] {
        let mut document = rule_example();
        document[key] = value;
        assert!(serde_json::from_value::<Rule>(document).is_err(), "{key}");
    }
}

#[test]
fn an_unreadable_rule_keeps_a_readable_effect() {
    for (document, effect) in [
        (
            json!({"effect": "deny", "mtach": "git"}),
            Some(Effect::Deny),
        ),
        (
            json!({"version": 2, "effect": "allow", "match": "git"}),
            Some(Effect::Allow),
        ),
        (json!({"effect": "Deny", "match": "git"}), None),
        (json!({"match": "git"}), None),
        (json!("a readme"), None),
        (json!(null), None),
    ] {
        let grant = GrantFile::from_value("b".repeat(64), document.clone());
        let unreadable = grant.rule.expect_err("no rule");
        assert_eq!(unreadable.effect, effect, "{document}");
        assert!(!unreadable.reason.is_empty());
    }
}

#[test]
fn a_policy_reads_back_from_its_canonical_bytes() {
    let policy = policy();
    let bytes = policy.canonical_bytes();
    let back: Policy = serde_json::from_slice(&bytes).expect("a policy");
    assert_eq!(back, policy);
    assert_eq!(back.sha256(), policy.sha256());
    assert_eq!(
        policy.sha256(),
        mintswarm_domain::digest::sha256_hex(&bytes)
    );

    let agents: Vec<&str> = back.agents().map(|(name, _)| name).collect();
    assert_eq!(agents, ["merge-triage"]);
    let agent = back.agent("merge-triage").expect("the agent");
    assert_eq!(agent.network.hosts, ["index.crates.io", "static.crates.io"]);
    let exact = agent.deny.last().expect("the deny grant");
    assert!(exact.matcher.is_exact());
    assert_eq!(exact.matcher.to_string(), "rm 'a b'");
}

#[test]
fn a_policy_without_a_list_is_refused() {
    let whole = serde_json::to_value(policy()).unwrap();
    for key in ["capabilities", "deny", "allow", "credentials", "network"] {
        let mut document = whole.clone();
        let agent = document["agents"]["merge-triage"].as_object_mut();
        agent.unwrap().remove(key);
        assert!(serde_json::from_value::<Policy>(document).is_err(), "{key}");
    }
}

#[test]
fn an_allow_conflicts_with_the_policys_and_the_items_denies() {
    let policy = policy();
    let agent = policy.agent("merge-triage").expect("the agent");
    let Some(AllowConflict::Shadowed(DenyRule::Policy(deny))) =
        agent.allow_conflict(&shell("git push origin", false), &[])
    else {
        panic!("shadowed by the ceiling");
    };
    assert_eq!(deny.matcher.to_string(), "git push");
    assert!(matches!(
        agent.allow_conflict(&shell("git", false), &[]),
        Some(AllowConflict::Overlaps(DenyRule::Policy(_)))
    ));
    // An exact allow takes only itself, so it does not overlap a longer deny.
    assert_eq!(agent.allow_conflict(&shell("git", true), &[]), None);

    let rejected = ItemRule {
        effect: Effect::Deny,
        target: ItemRuleTarget::Matcher(shell("make clean", true)),
        message: None,
    };
    let raw = ItemRule {
        effect: Effect::Deny,
        target: ItemRuleTarget::Raw(CommandDigest::of("make all")),
        message: None,
    };
    let allowed = ItemRule {
        effect: Effect::Allow,
        ..rejected.clone()
    };
    let rules = [raw.clone(), allowed.clone(), rejected.clone()];
    assert_eq!(
        agent.allow_conflict(&shell("make", false), &rules),
        Some(AllowConflict::Overlaps(DenyRule::Item(rejected.clone())))
    );
    assert_eq!(
        agent.allow_conflict(&shell("make clean", true), &rules),
        Some(AllowConflict::Shadowed(DenyRule::Item(rejected)))
    );
    assert_eq!(
        agent.allow_conflict(&shell("make all", false), &[raw, allowed]),
        None
    );
}

/// Checks that the schema and the type of `T` both take `example` and both refuse each of
/// `refused`.
fn agree<T: JsonSchema + DeserializeOwned>(example: Value, refused: &[Value]) -> PinnedSchema {
    let schema = PinnedSchema::from_value(&schema_for!(T).to_value()).expect("a valid schema");
    assert_eq!(schema.validate(&example), Ok(()));
    assert!(serde_json::from_value::<T>(example).is_ok());
    for document in refused {
        assert!(schema.validate(document).is_err(), "schema: {document}");
        assert!(
            serde_json::from_value::<T>(document.clone()).is_err(),
            "type: {document}"
        );
    }
    schema
}

/// `document` with `value` at `key` of the object that `pointer` names.
fn with(document: &Value, pointer: &str, key: &str, value: Value) -> Value {
    let mut document = document.clone();
    document.pointer_mut(pointer).expect("an object")[key] = value;
    document
}

#[test]
fn the_derived_schemas_agree_with_the_types() {
    let example = ceiling_example();
    let ceiling = agree::<Ceiling>(
        example.clone(),
        &[
            json!(null),
            json!([]),
            json!([1, ["read"]]),
            with(&example, "", "network", json!([])),
            with(&example, "", "other", json!(1)),
            with(&example, "", "version", json!(2)),
            with(&example, "", "capabilities", json!(["read", "read"])),
            with(&example, "", "capabilities", json!(null)),
            with(&example, "", "credentials", json!([""])),
            with(&example, "/deny", "bash", json!([])),
            with(&example, "/network", "other", json!(1)),
        ],
    );
    let example = rule_example();
    agree::<Rule>(
        example.clone(),
        &[
            json!([1, "deny", "git push"]),
            with(&example, "", "other", json!(1)),
            with(&example, "", "version", json!(2)),
            with(&example, "", "effect", json!("ask")),
        ],
    );
    let example = serde_json::to_value(policy()).unwrap();
    let source = "/agents/merge-triage/allow/0/source";
    let policy = agree::<Policy>(
        example.clone(),
        &[
            with(&example, "", "other", json!(1)),
            with(&example, "", "version", json!(2)),
            json!([1, {}]),
            with(
                &example,
                "/agents",
                "merge-triage",
                json!([[], [], [], [], {}]),
            ),
            with(&example, "/agents/merge-triage", "network", json!([])),
            with(
                &example,
                "/agents/merge-triage",
                "deny",
                json!([["shell", "git", false, {"kind": "grant", "path": "p", "blob": "b"}]]),
            ),
            with(
                &example,
                "/agents/merge-triage/allow/0",
                "source",
                json!(["grant", "p", "b"]),
            ),
            with(&example, "/agents/merge-triage", "other", json!(1)),
            with(
                &example,
                "/agents/merge-triage/allow/0",
                "effect",
                json!("allow"),
            ),
            with(&example, source, "kind", json!("item")),
            with(&example, source, "other", json!(1)),
        ],
    );

    // Only the types know the matcher language.
    let bad = with(&ceiling_example(), "/deny", "shell", json!(["git *"]));
    assert_eq!(ceiling.validate(&bad), Ok(()));
    assert!(Ceiling::load(Some(bad)).is_err());
    let bad = with(
        &example,
        "/agents/merge-triage/allow/0",
        "match",
        json!("a *"),
    );
    assert_eq!(policy.validate(&bad), Ok(()));
    assert!(serde_json::from_value::<Policy>(bad).is_err());
}
