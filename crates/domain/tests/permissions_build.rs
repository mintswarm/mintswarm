//! The policy build: each of its errors, and what the policy holds despite them.

#![cfg(test)]

use std::collections::BTreeMap;

use mintswarm_domain::permissions::{
    AgentPolicy, BadMatcher, BuildError, BuildProblem, Capability, Ceiling, CeilingFile,
    DeclaredCapabilities, Effect, GrantFile, Matcher, PolicyBuild, RuleSource, UnreadableFile,
    build_policy,
};
use serde_json::json;

const CEILING: &str = ".mintswarm/ceiling.yaml";

/// The sources of a policy, with the agent `implementer`.
struct Sources {
    capabilities: BTreeMap<String, DeclaredCapabilities>,
    ceiling: Option<CeilingFile>,
    grants: BTreeMap<String, GrantFile>,
}

impl Sources {
    fn new(capabilities: &[Capability]) -> Sources {
        let sources = Sources {
            capabilities: BTreeMap::new(),
            ceiling: None,
            grants: BTreeMap::new(),
        };
        sources.agent("implementer", capabilities)
    }

    fn agent(mut self, name: &str, capabilities: &[Capability]) -> Sources {
        let declared = DeclaredCapabilities {
            file: format!("stages/{name}.md"),
            capabilities: capabilities.iter().copied().collect(),
        };
        self.capabilities.insert(name.into(), declared);
        self
    }

    fn ceiling(mut self, document: serde_json::Value) -> Sources {
        self.ceiling = Some(CeilingFile {
            path: CEILING.into(),
            blob: "c".repeat(64),
            ceiling: Ceiling::load(Some(document)).expect("a ceiling"),
        });
        self
    }

    /// Adds a rule of `implementer` under the name its matcher asks for.
    fn rule(self, effect: Effect, capability: Capability, text: &str) -> Sources {
        let path = path("implementer", capability, text);
        self.file(&path, effect, text)
    }

    /// Adds a rule file at `path`.
    fn file(mut self, path: &str, effect: Effect, text: &str) -> Sources {
        let document = json!({"version": 1, "effect": effect, "match": text});
        let grant = GrantFile::from_value("a".repeat(64), document);
        assert!(grant.rule.is_ok());
        self.grants.insert(path.into(), grant);
        self
    }

    /// Adds a file at `path` that does not read as a rule.
    fn unreadable(mut self, path: &str, effect: Option<Effect>) -> Sources {
        let rule = Err(UnreadableFile {
            effect,
            reason: "no rule".into(),
        });
        let blob = "b".repeat(64);
        self.grants.insert(path.into(), GrantFile { blob, rule });
        self
    }

    fn build(&self) -> PolicyBuild {
        build_policy(&self.capabilities, self.ceiling.as_ref(), &self.grants)
    }
}

fn path(agent: &str, capability: Capability, text: &str) -> String {
    let name = Matcher::parse(capability, text, false)
        .expect("a matcher")
        .file_name();
    format!("permissions/{agent}/{capability}/{name}")
}

/// Checks the only error of `build`: its code, file, agent and tolerance, and that its text names
/// the file. Returns it.
fn only<'a>(
    build: &'a PolicyBuild,
    code: &str,
    file: &str,
    agent: Option<&str>,
    tolerated: bool,
) -> &'a BuildError {
    let [error] = build.errors.as_slice() else {
        panic!("one error, not {:#?}", build.errors);
    };
    assert_eq!(error.code(), code);
    assert_eq!(error.file, file);
    assert_eq!(error.agent.as_deref(), agent);
    assert_eq!(error.is_tolerated(), tolerated);
    let text = error.to_string();
    assert!(text.starts_with(&format!("{file}: {code}")), "{text}");
    error
}

fn implementer(build: &PolicyBuild) -> &AgentPolicy {
    build.policy.agent("implementer").expect("the agent")
}

/// The matchers of the allow or deny grants in the policy, by path.
fn held(build: &PolicyBuild, effect: Effect) -> Vec<String> {
    let agent = implementer(build);
    let rules = match effect {
        Effect::Allow => &agent.allow,
        Effect::Deny => &agent.deny,
    };
    rules
        .iter()
        .filter(|rule| matches!(rule.source, RuleSource::Grant { .. }))
        .map(|rule| rule.matcher.to_string())
        .collect()
}

#[test]
fn a_build_without_a_ceiling_is_open() {
    let build = Sources::new(Capability::ALL).build();
    assert_eq!((build.errors, build.dropped), (vec![], vec![]));
    let agent = build.policy.agent("implementer").expect("the agent");
    assert_eq!(agent.capabilities.len(), 4);
    assert!(agent.deny.is_empty() && agent.allow.is_empty());
    assert!(agent.credentials.is_empty() && agent.network.hosts.is_empty());
}

#[test]
fn a_policy_holds_the_ceiling_and_the_grants_with_their_sources() {
    let build = Sources::new(&[Capability::Shell])
        .ceiling(json!({
            "deny": {"edit": ["docs/**"], "shell": ["ssh", "git push"]},
            "credentials": ["registry"],
            "network": {"hosts": ["index.crates.io"]},
        }))
        .rule(Effect::Deny, Capability::Shell, "rm")
        .rule(Effect::Allow, Capability::Shell, "cargo test")
        .build();
    assert_eq!((&build.errors, &build.dropped), (&vec![], &vec![]));
    let agent = implementer(&build);
    let denies: Vec<_> = agent
        .deny
        .iter()
        .map(|rule| (rule.matcher.to_string(), rule.source.path().to_owned()))
        .collect();
    let rm = path("implementer", Capability::Shell, "rm");
    let expected = [
        ("ssh", CEILING),
        ("git push", CEILING),
        ("docs/**", CEILING),
        ("rm", rm.as_str()),
    ];
    assert_eq!(denies, expected.map(|(m, p)| (m.to_owned(), p.to_owned())));
    assert_eq!(
        agent.allow[0].source,
        RuleSource::Grant {
            path: path("implementer", Capability::Shell, "cargo test"),
            blob: "a".repeat(64),
        }
    );
    assert_eq!(agent.credentials, ["registry"]);
    assert_eq!(agent.network.hosts, ["index.crates.io"]);
}

#[test]
fn capability_beyond_ceiling() {
    let build = Sources::new(&[Capability::Read, Capability::Shell])
        .ceiling(json!({"capabilities": ["read"]}))
        .rule(Effect::Allow, Capability::Shell, "cargo test")
        .build();
    // The grant's capability is declared, so it is no error of its own.
    let error = only(
        &build,
        "CapabilityBeyondCeiling",
        "stages/implementer.md",
        Some("implementer"),
        false,
    );
    assert_eq!(
        error.problem,
        BuildProblem::CapabilityBeyondCeiling(Capability::Shell)
    );
    let capabilities: Vec<_> = implementer(&build).capabilities.iter().collect();
    assert_eq!(capabilities, [&Capability::Read]);
}

#[test]
fn unknown_agent() {
    for effect in [Effect::Allow, Effect::Deny] {
        let path = path("reviewer", Capability::Shell, "git push");
        let build = Sources::new(Capability::ALL)
            .file(&path, effect, "git push")
            .build();
        let error = only(&build, "UnknownAgent", &path, Some("reviewer"), true);
        assert_eq!(error.effect, Some(effect));
        assert_eq!(build.dropped, [path]);
        assert!(build.policy.agent("reviewer").is_none());
    }
}

#[test]
fn unknown_capability() {
    for effect in [Effect::Allow, Effect::Deny] {
        let path = "permissions/implementer/bash/x.yaml";
        let build = Sources::new(Capability::ALL)
            .file(path, effect, "git push")
            .build();
        let error = only(&build, "UnknownCapability", path, Some("implementer"), true);
        assert_eq!(
            error.problem,
            BuildProblem::UnknownCapability("bash".into())
        );
        assert_eq!(build.dropped, [path]);
        assert!(held(&build, effect).is_empty());
    }

    let path = "permissions/reviewer/bash/x.yaml";
    let build = Sources::new(&[]).file(path, Effect::Deny, "git").build();
    let codes: Vec<_> = build.errors.iter().map(BuildError::code).collect();
    assert_eq!(codes, ["UnknownAgent", "UnknownCapability"]);
    assert_eq!(build.dropped, [path]);
}

#[test]
fn undeclared_capability() {
    let file = path("implementer", Capability::Shell, "git push");
    for effect in [Effect::Allow, Effect::Deny] {
        let build = Sources::new(&[Capability::Read])
            .rule(effect, Capability::Shell, "git push")
            .build();
        let code = "UndeclaredCapability";
        only(&build, code, &file, Some("implementer"), true);
        if effect == Effect::Allow {
            assert_eq!(build.dropped, [file.as_str()]);
            assert!(held(&build, effect).is_empty());
        } else {
            assert!(build.dropped.is_empty());
            assert_eq!(held(&build, effect), ["git push"]);
        }
    }
}

#[test]
fn bad_matcher() {
    for (effect, tolerated) in [(Effect::Allow, true), (Effect::Deny, false)] {
        let path = "permissions/implementer/shell/x.yaml";
        let build = Sources::new(Capability::ALL)
            .file(path, effect, "git *")
            .build();
        let error = only(&build, "BadMatcher", path, Some("implementer"), tolerated);
        assert_eq!(error.problem, BuildProblem::BadMatcher(BadMatcher::Glob));
        assert_eq!(build.dropped.len(), usize::from(tolerated));
        assert!(held(&build, effect).is_empty());
    }
}

#[test]
fn misnamed_rule() {
    for effect in [Effect::Allow, Effect::Deny] {
        let path = "permissions/implementer/shell/git-push.yaml";
        let build = Sources::new(Capability::ALL)
            .file(path, effect, "git push")
            .build();
        let error = only(&build, "MisnamedRule", path, Some("implementer"), true);
        let expected = "git-push--c32f2b1a66f8.yaml".to_owned();
        assert_eq!(error.problem, BuildProblem::MisnamedRule { expected });
        let kept = effect == Effect::Deny;
        assert_eq!(build.dropped.is_empty(), kept);
        assert_eq!(held(&build, effect).len(), usize::from(kept));
    }
}

#[test]
fn path_allow() {
    for capability in [Capability::Read, Capability::Search, Capability::Edit] {
        let path = path("implementer", capability, "src/**");
        let build = Sources::new(Capability::ALL)
            .rule(Effect::Allow, capability, "src/**")
            .build();
        let error = only(&build, "PathAllow", &path, Some("implementer"), true);
        assert_eq!(error.problem, BuildProblem::PathAllow(capability));
        assert_eq!(build.dropped, [path]);
        assert!(held(&build, Effect::Allow).is_empty());
    }
}

#[test]
fn deny_shadowed() {
    let file = path("implementer", Capability::Shell, "git push origin");
    let by_ceiling =
        Sources::new(Capability::ALL).ceiling(json!({"deny": {"shell": ["git push"]}}));
    let by_grant = Sources::new(Capability::ALL).rule(Effect::Deny, Capability::Shell, "git push");
    for (sources, source) in [
        (by_ceiling, CEILING.to_owned()),
        (by_grant, path("implementer", Capability::Shell, "git push")),
    ] {
        let build = sources
            .rule(Effect::Allow, Capability::Shell, "git push origin")
            .build();
        let error = only(&build, "DenyShadowed", &file, Some("implementer"), true);
        let BuildProblem::DenyShadowed(deny) = &error.problem else {
            panic!("{error}");
        };
        assert_eq!(deny.source.path(), source);
        assert_eq!(build.dropped, [file.as_str()]);
        assert!(held(&build, Effect::Allow).is_empty());
    }
}

#[test]
fn deny_overlap() {
    let file = path("implementer", Capability::Shell, "git");
    let by_ceiling =
        Sources::new(Capability::ALL).ceiling(json!({"deny": {"shell": ["git push"]}}));
    let by_grant = Sources::new(Capability::ALL).rule(Effect::Deny, Capability::Shell, "git push");
    for (sources, source) in [
        (by_ceiling, CEILING.to_owned()),
        (by_grant, path("implementer", Capability::Shell, "git push")),
    ] {
        let build = sources
            .rule(Effect::Allow, Capability::Shell, "git")
            .build();
        let error = only(&build, "DenyOverlap", &file, Some("implementer"), true);
        let BuildProblem::DenyOverlap(deny) = &error.problem else {
            panic!("{error}");
        };
        assert_eq!(deny.source.path(), source);
        assert_eq!(build.dropped, [file.as_str()]);
        assert!(held(&build, Effect::Allow).is_empty());
    }
}

#[test]
fn redundant_allow() {
    let build = Sources::new(Capability::ALL)
        .rule(Effect::Allow, Capability::Shell, "cargo")
        .rule(Effect::Allow, Capability::Shell, "cargo test")
        .build();
    let file = path("implementer", Capability::Shell, "cargo test");
    let error = only(&build, "Redundant", &file, Some("implementer"), true);
    let BuildProblem::Redundant(wider) = &error.problem else {
        panic!("{error}");
    };
    assert_eq!(wider.matcher.to_string(), "cargo");
    assert_eq!(build.dropped, [file]);
    assert_eq!(held(&build, Effect::Allow), ["cargo"]);
}

#[test]
fn redundant_deny() {
    let build = Sources::new(Capability::ALL)
        .ceiling(json!({"deny": {"read": ["**/.env"], "edit": ["**"]}}))
        .rule(Effect::Deny, Capability::Read, "src/.env")
        .build();
    let file = path("implementer", Capability::Read, "src/.env");
    let error = only(&build, "Redundant", &file, Some("implementer"), true);
    let BuildProblem::Redundant(wider) = &error.problem else {
        panic!("{error}");
    };
    assert_eq!(wider.matcher.to_string(), "**/.env");
    assert!(build.dropped.is_empty());
    assert_eq!(held(&build, Effect::Deny), ["src/.env"]);
}

#[test]
fn an_unreadable_possible_deny_is_not_tolerated() {
    let agent = Some("implementer");
    for effect in [Some(Effect::Deny), None] {
        for path in [
            "permissions/implementer/shell/x.yaml",
            "permissions/implementer/README.md",
        ] {
            let build = Sources::new(Capability::ALL)
                .unreadable(path, effect)
                .build();
            let error = only(&build, "UnreadableRule", path, agent, false);
            assert_eq!(error.effect, effect);
            assert!(build.dropped.is_empty());
        }
    }
    for path in [
        "permissions/implementer/x.yaml",
        "permissions/implementer/shell/deep/x.yaml",
    ] {
        let build = Sources::new(Capability::ALL)
            .file(path, Effect::Deny, "git push")
            .build();
        only(&build, "UnreadableRule", path, agent, false);
        assert!(build.dropped.is_empty());
    }
}

#[test]
fn an_unreadable_allow_is_tolerated() {
    let agent = Some("implementer");
    let path = "permissions/implementer/shell/x.yaml";
    let build = Sources::new(Capability::ALL)
        .unreadable(path, Some(Effect::Allow))
        .build();
    only(&build, "UnreadableRule", path, agent, true);
    assert_eq!(build.dropped, [path]);

    let path = "permissions/implementer/shell/deep/x.yaml";
    let build = Sources::new(Capability::ALL)
        .file(path, Effect::Allow, "git push")
        .build();
    only(&build, "UnreadableRule", path, agent, true);
    assert_eq!(build.dropped, [path]);
}

#[test]
fn an_unreadable_file_of_an_unknown_agent_is_tolerated() {
    for path in [
        "permissions/reviewer/shell/x.yaml",
        "permissions/reviewer/README.md",
    ] {
        let build = Sources::new(Capability::ALL).unreadable(path, None).build();
        only(&build, "UnknownAgent", path, Some("reviewer"), true);
        assert_eq!(build.dropped, [path]);
    }
}

#[test]
fn a_file_outside_any_agent_is_tolerated() {
    let path = "permissions/README.md";
    let build = Sources::new(Capability::ALL).unreadable(path, None).build();
    only(&build, "UnreadableRule", path, None, true);
    assert_eq!(build.dropped, [path]);
}

/// Such a deny names no agent that it could guard, so it is reported and does not fail the pin.
#[test]
fn a_readable_deny_outside_any_agent_is_dropped_with_a_report() {
    let path = "permissions/git-push--c32f2b1a66f8.yaml";
    let build = Sources::new(Capability::ALL)
        .file(path, Effect::Deny, "git push")
        .build();
    let error = only(&build, "UnreadableRule", path, None, true);
    assert_eq!(error.effect, Some(Effect::Deny));
    assert_eq!(build.dropped, [path]);
    assert!(held(&build, Effect::Deny).is_empty());
}

#[test]
fn a_grant_path_outside_permissions_is_never_tolerated() {
    for effect in [Effect::Deny, Effect::Allow] {
        for path in [
            ".mintswarm/permissions/implementer/shell/x.yaml",
            "implementer/shell/x.yaml",
            "/permissions/implementer/shell/x.yaml",
            // Below `permissions/`, but not normalised.
            "permissions//implementer/shell/x.yaml",
            "permissions/./implementer/shell/x.yaml",
            "permissions/",
        ] {
            let build = Sources::new(Capability::ALL)
                .file(path, effect, "git push")
                .build();
            only(&build, "UnreadableRule", path, None, false);
            assert!(build.dropped.is_empty());
            assert!(held(&build, effect).is_empty());
        }
    }
}

#[test]
fn a_chain_of_covering_allows_leaves_the_widest() {
    let build = Sources::new(Capability::ALL)
        .rule(Effect::Allow, Capability::Shell, "cargo")
        .rule(Effect::Allow, Capability::Shell, "cargo test")
        .rule(Effect::Allow, Capability::Shell, "cargo test --doc")
        .build();
    let codes: Vec<_> = build.errors.iter().map(BuildError::code).collect();
    assert_eq!(codes, ["Redundant", "Redundant"]);
    assert_eq!(held(&build, Effect::Allow), ["cargo"]);
}

#[test]
fn a_misnamed_copy_does_not_take_the_well_named_allow_away() {
    let copy = "permissions/implementer/shell/a-copy.yaml";
    let build = Sources::new(Capability::ALL)
        .file(copy, Effect::Allow, "cargo test")
        .rule(Effect::Allow, Capability::Shell, "cargo test")
        .build();
    only(&build, "MisnamedRule", copy, Some("implementer"), true);
    assert_eq!(build.dropped, [copy]);
    assert_eq!(held(&build, Effect::Allow), ["cargo test"]);
}

#[test]
fn an_allow_stays_when_the_allow_that_covers_it_is_dropped() {
    let build = Sources::new(Capability::ALL)
        .ceiling(json!({"deny": {"shell": ["git push"]}}))
        .rule(Effect::Allow, Capability::Shell, "git")
        .rule(Effect::Allow, Capability::Shell, "git status")
        .build();
    let file = path("implementer", Capability::Shell, "git");
    only(&build, "DenyOverlap", &file, Some("implementer"), true);
    assert_eq!(held(&build, Effect::Allow), ["git status"]);
}

#[test]
fn rules_are_compared_within_one_agent() {
    let deny = path("merge-triage", Capability::Shell, "git push");
    let build = Sources::new(Capability::ALL)
        .agent("merge-triage", &[Capability::Shell])
        .file(&deny, Effect::Deny, "git push")
        .rule(Effect::Allow, Capability::Shell, "git push")
        .build();
    assert_eq!(build.errors, []);
    assert_eq!(held(&build, Effect::Allow), ["git push"]);
    let triage = build.policy.agent("merge-triage").expect("the agent");
    assert_eq!((triage.deny.len(), triage.allow.len()), (1, 0));
}

#[test]
fn the_order_of_the_files_does_not_matter() {
    let rules = [
        (Effect::Allow, "git"),
        (Effect::Deny, "git push"),
        (Effect::Allow, "cargo"),
        (Effect::Allow, "cargo test"),
        (Effect::Allow, "make"),
    ];
    let build = |rules: &mut dyn Iterator<Item = &(Effect, &str)>| {
        rules
            .fold(Sources::new(Capability::ALL), |sources, (effect, text)| {
                sources.rule(*effect, Capability::Shell, text)
            })
            .build()
    };
    let (one, other) = (build(&mut rules.iter()), build(&mut rules.iter().rev()));
    assert_eq!(one, other);
    assert_eq!(one.policy.sha256(), other.policy.sha256());
    let files: Vec<_> = one.errors.iter().map(|error| error.file.clone()).collect();
    assert_eq!(files.len(), 2);
    assert!(files.is_sorted());
    assert_eq!(one.dropped, files);
}
