//! The permission policy document: what each agent of a project may do, as it is pinned.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use super::ceiling::{distinct_capabilities, non_empty_strings};
use super::{
    BadMatcher, Capability, Effect, ItemRule, ItemRuleTarget, Matcher, Network, RuleSource,
    ShellMatcher,
};
use crate::digest::{canonical_json, sha256_hex};
use crate::pipeline::Version;

/// What each pipeline agent of a project may do, built from the agents' capabilities, the ceiling
/// and the permission grants.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct Policy {
    /// The format version, `1`.
    version: Version,
    /// The agents, by name.
    agents: BTreeMap<String, AgentPolicy>,
}

read_from_mapping!(Policy);

impl Policy {
    /// The policy of `agents`, by name.
    pub(super) fn new(agents: BTreeMap<String, AgentPolicy>) -> Policy {
        Policy {
            version: Version,
            agents,
        }
    }

    /// The agent's part, or `None` for an agent the policy does not hold.
    pub fn agent(&self, name: &str) -> Option<&AgentPolicy> {
        self.agents.get(name)
    }

    /// Every agent with its part, by name.
    pub fn agents(&self) -> impl Iterator<Item = (&str, &AgentPolicy)> {
        self.agents
            .iter()
            .map(|(name, agent)| (name.as_str(), agent))
    }

    /// The policy's bytes as they are stored and hashed, in canonical JSON.
    pub fn canonical_bytes(&self) -> Vec<u8> {
        let value = serde_json::to_value(self)
            .expect("a policy holds only strings, booleans, lists and maps with string keys");
        canonical_json(&value)
    }

    /// The lower-case hex sha256 of [`canonical_bytes`](Policy::canonical_bytes).
    pub fn sha256(&self) -> String {
        sha256_hex(&self.canonical_bytes())
    }
}

/// What one agent may do.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
pub struct AgentPolicy {
    /// The capabilities the agent declares, within the ceiling.
    #[serde(deserialize_with = "distinct_capabilities")]
    pub capabilities: BTreeSet<Capability>,
    /// The denies: the ceiling's in its order, then the grants' by path. They may name a
    /// capability the agent lacks: a read deny also guards search roots.
    pub deny: Vec<PolicyRule>,
    /// The allow grants, by path.
    pub allow: Vec<PolicyRule>,
    /// The ceiling's credential targets.
    #[serde(deserialize_with = "non_empty_strings")]
    #[schemars(inner(length(min = 1)))]
    pub credentials: Vec<String>,
    /// The ceiling's network grant.
    pub network: Network,
}

read_from_mapping!(AgentPolicy);

impl AgentPolicy {
    /// The shell deny that gets in the way of `allow`, among the policy's denies and the prefix
    /// and exact deny item rules. A raw deny holds only a digest and is compared with nothing.
    pub fn allow_conflict(
        &self,
        allow: &ShellMatcher,
        item_rules: &[ItemRule],
    ) -> Option<AllowConflict> {
        let policy = self.deny.iter().filter_map(|rule| match &rule.matcher {
            Matcher::Shell(matcher) => Some((matcher, DenyRule::Policy(rule.clone()))),
            Matcher::Path(_) => None,
        });
        let items = item_rules
            .iter()
            .filter_map(|rule| match (rule.effect, &rule.target) {
                (Effect::Deny, ItemRuleTarget::Matcher(matcher)) => {
                    Some((matcher, DenyRule::Item(rule.clone())))
                }
                _ => None,
            });
        let mut overlap = None;
        for (deny, rule) in policy.chain(items) {
            if deny.covers(allow) {
                return Some(AllowConflict::Shadowed(rule));
            }
            if overlap.is_none() && deny.overlaps(allow) {
                overlap = Some(AllowConflict::Overlaps(rule));
            }
        }
        overlap
    }
}

/// A deny that is compared with an allow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DenyRule {
    /// A ceiling deny or a deny grant.
    Policy(PolicyRule),
    /// A deny item rule.
    Item(ItemRule),
}

/// How a deny gets in the way of an allow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AllowConflict {
    /// The deny covers the allow, which so never allows anything.
    Shadowed(DenyRule),
    /// The deny takes some of what the allow matches.
    Overlaps(DenyRule),
}

/// One rule of a policy. The list that holds it says whether it allows or denies.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "PolicyRuleDocument", into = "PolicyRuleDocument")]
#[schemars(with = "PolicyRuleDocument")]
pub struct PolicyRule {
    /// The capability whose uses the matcher covers.
    pub capability: Capability,
    /// The matcher, in the capability's language.
    pub matcher: Matcher,
    /// The file the rule came from.
    pub source: RuleSource,
}

/// One rule of a policy.
#[derive(Serialize, Deserialize, JsonSchema)]
#[serde(remote = "Self", deny_unknown_fields)]
#[schemars(rename = "PolicyRule")]
struct PolicyRuleDocument {
    /// The capability whose uses the matcher covers.
    capability: Capability,
    /// The matcher in canonical form, in the capability's language.
    #[serde(rename = "match")]
    matcher: String,
    /// Whether the matcher takes the whole command instead of a prefix.
    exact: bool,
    /// The file the rule came from.
    source: RuleSource,
}

read_from_mapping!(PolicyRuleDocument);

impl TryFrom<PolicyRuleDocument> for PolicyRule {
    type Error = BadMatcher;

    fn try_from(document: PolicyRuleDocument) -> Result<PolicyRule, BadMatcher> {
        Ok(PolicyRule {
            capability: document.capability,
            matcher: Matcher::parse(document.capability, &document.matcher, document.exact)?,
            source: document.source,
        })
    }
}

impl From<PolicyRule> for PolicyRuleDocument {
    fn from(rule: PolicyRule) -> PolicyRuleDocument {
        PolicyRuleDocument {
            capability: rule.capability,
            matcher: rule.matcher.to_string(),
            exact: rule.matcher.is_exact(),
            source: rule.source,
        }
    }
}
