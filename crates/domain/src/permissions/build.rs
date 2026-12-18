//! The policy build: the policy of a project's agents, with everything wrong in its sources.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use super::{
    AgentPolicy, AllowConflict, BadMatcher, Capability, Ceiling, CeilingFile, DenyRule, Effect,
    GrantFile, Matcher, Policy, PolicyRule, RuleSource, WorktreePath,
};

/// The directory every grant path starts with, relative to the settings location.
const PERMISSIONS: &str = "permissions/";

/// The capabilities an agent declares.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeclaredCapabilities {
    /// The file that declares them, for errors.
    pub file: String,
    /// The capabilities.
    pub capabilities: BTreeSet<Capability>,
}

/// A policy with the errors found while building it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PolicyBuild {
    /// The policy. It is fit for use only when every error [is
    /// tolerated](BuildError::is_tolerated).
    pub policy: Policy,
    /// The errors: the agents' by name, then the grants' by path.
    pub errors: Vec<BuildError>,
    /// The paths of the grants that only tolerated errors keep out of the policy, sorted.
    pub dropped: Vec<String>,
}

/// One thing wrong in the sources of a policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BuildError {
    /// The file it is in.
    pub file: String,
    /// The agent the file is for, unless its path names none.
    pub agent: Option<String>,
    /// The grant's effect, when it is a grant and the effect can be read.
    pub effect: Option<Effect>,
    /// What is wrong.
    pub problem: BuildProblem,
}

/// What is wrong in a source of a policy.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BuildProblem {
    /// An agent declares a capability the ceiling does not allow.
    CapabilityBeyondCeiling(Capability),
    /// A file that is no rule, or whose path is not `permissions/<agent>/<capability>/<name>`,
    /// with the reason.
    UnreadableRule(String),
    /// A grant for an agent that does not exist.
    UnknownAgent,
    /// A grant for a capability that does not exist, with its name.
    UnknownCapability(String),
    /// A grant for a capability its agent does not declare.
    UndeclaredCapability(Capability),
    /// A matcher that does not parse.
    BadMatcher(BadMatcher),
    /// A file name that does not match the rule's matcher.
    MisnamedRule {
        /// The name the file should have.
        expected: String,
    },
    /// An allow for a path capability.
    PathAllow(Capability),
    /// An allow covered by this deny.
    DenyShadowed(PolicyRule),
    /// An allow that this deny overlaps without covering it.
    DenyOverlap(PolicyRule),
    /// An allow covered by this allow, or a deny covered by this ceiling deny.
    Redundant(PolicyRule),
}

impl BuildError {
    /// The error's stable name.
    pub fn code(&self) -> &'static str {
        match self.problem {
            BuildProblem::CapabilityBeyondCeiling(_) => "CapabilityBeyondCeiling",
            BuildProblem::UnreadableRule(_) => "UnreadableRule",
            BuildProblem::UnknownAgent => "UnknownAgent",
            BuildProblem::UnknownCapability(_) => "UnknownCapability",
            BuildProblem::UndeclaredCapability(_) => "UndeclaredCapability",
            BuildProblem::BadMatcher(_) => "BadMatcher",
            BuildProblem::MisnamedRule { .. } => "MisnamedRule",
            BuildProblem::PathAllow(_) => "PathAllow",
            BuildProblem::DenyShadowed(_) => "DenyShadowed",
            BuildProblem::DenyOverlap(_) => "DenyOverlap",
            BuildProblem::Redundant(_) => "Redundant",
        }
    }

    /// Whether the policy may be used despite the error. It may not when an agent goes beyond the
    /// ceiling, or when a deny that guards something may be lost.
    pub fn is_tolerated(&self) -> bool {
        match &self.problem {
            BuildProblem::CapabilityBeyondCeiling(_) => false,
            BuildProblem::UnreadableRule(_) if self.agent.is_none() => {
                matches!(GrantPath::read(&self.file), GrantPath::Stray)
            }
            BuildProblem::UnreadableRule(_) | BuildProblem::BadMatcher(_) => {
                self.effect == Some(Effect::Allow)
            }
            BuildProblem::UnknownAgent
            | BuildProblem::UnknownCapability(_)
            | BuildProblem::UndeclaredCapability(_)
            | BuildProblem::MisnamedRule { .. }
            | BuildProblem::PathAllow(_)
            | BuildProblem::DenyShadowed(_)
            | BuildProblem::DenyOverlap(_)
            | BuildProblem::Redundant(_) => true,
        }
    }
}

impl std::error::Error for BuildError {}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.file, self.code())?;
        if let Some(agent) = &self.agent {
            write!(f, ": agent `{agent}`")?;
        }
        match &self.problem {
            BuildProblem::CapabilityBeyondCeiling(capability)
            | BuildProblem::UndeclaredCapability(capability)
            | BuildProblem::PathAllow(capability) => write!(f, ": `{capability}`"),
            BuildProblem::UnreadableRule(reason) => write!(f, ": {reason}"),
            BuildProblem::UnknownAgent => Ok(()),
            BuildProblem::UnknownCapability(name) => write!(f, ": `{name}`"),
            BuildProblem::BadMatcher(reason) => write!(f, ": {reason}"),
            BuildProblem::MisnamedRule { expected } => write!(f, ": expected `{expected}`"),
            BuildProblem::DenyShadowed(rule)
            | BuildProblem::DenyOverlap(rule)
            | BuildProblem::Redundant(rule) => {
                write!(f, ": `{}` in {}", rule.matcher, rule.source.path())
            }
        }
    }
}

/// Builds the policy of the agents in `capabilities`, by name. Without a `ceiling`, the open one
/// holds. `grants` are the files of the permission tree by their path relative to the settings
/// location, `permissions/<agent>/<capability>/<name>.yaml`: a caller that reads paths from a
/// repository's root strips the location's prefix first.
///
/// The policy is returned whatever the errors are, and the caller gives them their severity.
pub fn build_policy(
    capabilities: &BTreeMap<String, DeclaredCapabilities>,
    ceiling: Option<&CeilingFile>,
    grants: &BTreeMap<String, GrantFile>,
) -> PolicyBuild {
    let open = Ceiling::open();
    let limit = ceiling.map_or(&open, |file| &file.ceiling);
    let ceiling_denies = ceiling.map(ceiling_rules).unwrap_or_default();

    let mut errors = Vec::new();
    let mut agents = BTreeMap::new();
    for (name, declared) in capabilities {
        let beyond = declared.capabilities.difference(&limit.capabilities);
        errors.extend(beyond.map(|&capability| BuildError {
            file: declared.file.clone(),
            agent: Some(name.clone()),
            effect: None,
            problem: BuildProblem::CapabilityBeyondCeiling(capability),
        }));
        let within = declared.capabilities.intersection(&limit.capabilities);
        let policy = AgentPolicy {
            capabilities: within.copied().collect(),
            deny: ceiling_denies.clone(),
            allow: Vec::new(),
            credentials: limit.credentials.clone(),
            network: limit.network.clone(),
        };
        agents.insert(name.clone(), policy);
    }

    // Every deny is in its agent's policy before an allow is compared with the denies.
    let mut checks: Vec<GrantCheck<'_>> = grants
        .iter()
        .map(|(path, file)| check_grant(path, file, capabilities, &ceiling_denies))
        .collect();
    for check in &mut checks {
        if check.effect == Some(Effect::Deny)
            && let Some((agent, rule)) = &check.rule
            && let Some(policy) = agents.get_mut(*agent)
        {
            policy.deny.push(rule.clone());
            check.kept = true;
        }
    }
    for check in &mut checks {
        if check.effect == Some(Effect::Allow)
            && let Some((agent, rule)) = &check.rule
            && let Matcher::Shell(allow) = &rule.matcher
            && let Some(policy) = agents.get(*agent)
        {
            check
                .problems
                .extend(
                    policy
                        .allow_conflict(allow, &[])
                        .and_then(|conflict| match conflict {
                            AllowConflict::Shadowed(DenyRule::Policy(deny)) => {
                                Some(BuildProblem::DenyShadowed(deny))
                            }
                            AllowConflict::Overlaps(DenyRule::Policy(deny)) => {
                                Some(BuildProblem::DenyOverlap(deny))
                            }
                            // No item rule is given, so none can be returned.
                            _ => None,
                        }),
                );
        }
    }

    // Only the allows without an error so far are compared with each other, all of them before
    // any is dropped, so a chain of covering allows leaves the widest.
    let allows: Vec<(usize, &str, PolicyRule)> = checks
        .iter()
        .enumerate()
        .filter(|(_, check)| check.effect == Some(Effect::Allow) && check.problems.is_empty())
        .filter_map(|(index, check)| {
            let (agent, rule) = check.rule.as_ref()?;
            Some((index, *agent, rule.clone()))
        })
        .collect();
    for (index, agent, rule) in &allows {
        let wider = allows.iter().find(|(other, of, wider)| {
            other != index && of == agent && wider.matcher.covers(&rule.matcher)
        });
        if let Some((_, _, wider)) = wider {
            let problem = BuildProblem::Redundant(wider.clone());
            checks[*index].problems.push(problem);
        } else if let Some(policy) = agents.get_mut(*agent) {
            policy.allow.push(rule.clone());
            checks[*index].kept = true;
        }
    }

    let mut dropped = Vec::new();
    for check in checks {
        let first = errors.len();
        let (path, agent, effect) = (check.path, check.agent, check.effect);
        errors.extend(check.problems.into_iter().map(|problem| BuildError {
            file: path.to_owned(),
            agent: agent.map(str::to_owned),
            effect,
            problem,
        }));
        if !check.kept && errors[first..].iter().all(BuildError::is_tolerated) {
            dropped.push(path.to_owned());
        }
    }
    PolicyBuild {
        policy: Policy::new(agents),
        errors,
        dropped,
    }
}

/// The ceiling's denies as rules, in its order.
fn ceiling_rules(file: &CeilingFile) -> Vec<PolicyRule> {
    let rule = |capability: Capability, matcher: &Matcher| PolicyRule {
        capability,
        matcher: matcher.clone(),
        source: RuleSource::Ceiling {
            path: file.path.clone(),
            blob: file.blob.clone(),
        },
    };
    let denies = file.ceiling.deny.iter();
    denies
        .flat_map(|(&capability, matchers)| matchers.iter().map(move |m| rule(capability, m)))
        .collect()
}

/// What a grant file's path says.
enum GrantPath<'a> {
    /// Not a normalised path under `permissions/`: the caller passed a wrong one.
    Outside,
    /// A file directly in `permissions/`.
    Stray,
    /// A file in an agent's directory, with the rest of its segments.
    Agent(&'a str, Vec<&'a str>),
}

impl GrantPath<'_> {
    fn read(path: &str) -> GrantPath<'_> {
        let Some(rest) = path.strip_prefix(PERMISSIONS) else {
            return GrantPath::Outside;
        };
        if rest.is_empty() || WorktreePath::parse(rest).is_none() {
            return GrantPath::Outside;
        }
        match rest.split_once('/') {
            None => GrantPath::Stray,
            Some((agent, rest)) => GrantPath::Agent(agent, rest.split('/').collect()),
        }
    }
}

/// What is known about one grant file.
struct GrantCheck<'a> {
    path: &'a str,
    agent: Option<&'a str>,
    effect: Option<Effect>,
    problems: Vec<BuildProblem>,
    /// The agent and the rule, when the checks reached the matcher and it parses.
    rule: Option<(&'a str, PolicyRule)>,
    /// Whether the policy holds the rule.
    kept: bool,
}

/// The checks of a grant that need no other grant, in the order their errors are reported.
fn check_grant<'a>(
    path: &'a str,
    file: &'a GrantFile,
    agents: &BTreeMap<String, DeclaredCapabilities>,
    ceiling_denies: &[PolicyRule],
) -> GrantCheck<'a> {
    let effect = match &file.rule {
        Ok(rule) => Some(rule.effect),
        Err(unreadable) => unreadable.effect,
    };
    let mut check = GrantCheck {
        path,
        agent: None,
        effect,
        problems: Vec::new(),
        rule: None,
        kept: false,
    };
    let unreadable = |reason: &str| BuildProblem::UnreadableRule(reason.to_owned());

    let (agent, rest) = match GrantPath::read(path) {
        GrantPath::Outside => {
            let reason = "the path is not one below `permissions/` at the settings location";
            check.problems.push(unreadable(reason));
            return check;
        }
        GrantPath::Stray => {
            let reason = "the file is in no agent's directory";
            check.problems.push(unreadable(reason));
            return check;
        }
        GrantPath::Agent(agent, rest) => (agent, rest),
    };
    check.agent = Some(agent);

    let declared = agents.get(agent);
    if declared.is_none() {
        check.problems.push(BuildProblem::UnknownAgent);
    }
    let directory = (rest.len() > 1).then(|| rest[0]);
    let capability = directory.and_then(Capability::from_name);
    if let (Some(directory), None) = (directory, capability) {
        let problem = BuildProblem::UnknownCapability(directory.to_owned());
        check.problems.push(problem);
    }
    let (Some(declared), true) = (declared, check.problems.is_empty()) else {
        return check;
    };

    let (Some(capability), [_, name]) = (capability, rest.as_slice()) else {
        let reason = "the path is not `permissions/<agent>/<capability>/<name>.yaml`";
        check.problems.push(unreadable(reason));
        return check;
    };
    let rule = match &file.rule {
        Ok(rule) => rule,
        Err(file) => {
            check.problems.push(unreadable(&file.reason));
            return check;
        }
    };
    if !declared.capabilities.contains(&capability) {
        let problem = BuildProblem::UndeclaredCapability(capability);
        check.problems.push(problem);
        if rule.effect == Effect::Allow {
            return check;
        }
    }
    if rule.effect == Effect::Allow && capability != Capability::Shell {
        check.problems.push(BuildProblem::PathAllow(capability));
        return check;
    }
    let matcher = match Matcher::parse(capability, &rule.matcher, rule.exact) {
        Ok(matcher) => matcher,
        Err(reason) => {
            check.problems.push(BuildProblem::BadMatcher(reason));
            return check;
        }
    };
    let expected = matcher.file_name();
    if *name != expected {
        check.problems.push(BuildProblem::MisnamedRule { expected });
    }
    if rule.effect == Effect::Deny {
        let wider = ceiling_denies
            .iter()
            .find(|deny| deny.capability == capability && deny.matcher.covers(&matcher));
        let redundant = wider.cloned().map(BuildProblem::Redundant);
        check.problems.extend(redundant);
    }
    let source = RuleSource::Grant {
        path: path.to_owned(),
        blob: file.blob.clone(),
    };
    let rule = PolicyRule {
        capability,
        matcher,
        source,
    };
    check.rule = Some((agent, rule));
    check
}
