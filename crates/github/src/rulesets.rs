//! A repository's rulesets, listed, read by id and created, and the rules that apply to a
//! branch, with a token the caller passes in.
//!
//! [`Ruleset`] is both the body a create sends and what a read gives back, so a caller can
//! compare the two. Its parts cover the target, `conditions.ref_name`, the rules `creation`,
//! `update`, `deletion`, `non_fast_forward`, `pull_request` with its parameters and
//! `required_status_checks` with its checks (each a context and an optional integration id) and
//! its `strict_required_status_checks_policy` and `do_not_enforce_on_create` parameters, and
//! bypass actors with their type and mode. Reads are lenient where GitHub's documented shapes are: an
//! unknown rule type, target, enforcement, actor type or bypass mode keeps its name in an
//! `Other` variant; a null `actor_id`, missing conditions and missing bypass actors (GitHub
//! shows them only to those who may administer the ruleset) all parse; missing parameters of a
//! `required_status_checks` rule, or a missing list or boolean among them, read as empty or
//! false, and a check's missing `integration_id` as none; and fields GitHub adds are ignored.
//!
//! A create is not safe to repeat, since GitHub refuses a second ruleset of the same name, so it
//! is sent as [`Retrying::create`](crate::retry) with a probe that lists the rulesets, reads the
//! repository's own one of the same name and counts the create as landed only when it equals
//! the ruleset sent. Every create takes a grant of the [`ContentLimiter`] first.

use std::sync::Arc;

use reqwest::StatusCode;
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;

use mintswarm_domain::retry::RetryPolicy;
use mintswarm_domain::vcs::BranchName;

use crate::limit::ContentLimiter;
use crate::pull_writes::{PullWriteError, pull_write_success};
use crate::reads::{GitHubReads, ReadError, str_at, u64_at, unexpected};
use crate::repo::encode_segments;
use crate::rest::{ClientError, Reply};
use crate::retry::{Gate, Landing, Probe};
use crate::secret::Token;
use crate::token::Permissions;

/// The `source_type` of a ruleset the repository holds itself, rather than its organisation.
const REPOSITORY_SOURCE: &str = "Repository";

/// A ruleset as GitHub takes it on a create and gives it on a read by id, without its id or
/// source, which [`RulesetRead`] carries beside it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Ruleset {
    /// Its name, unique among the repository's rulesets.
    pub name: String,
    /// What its conditions match.
    pub target: RulesetTarget,
    /// Whether it is enforced.
    pub enforcement: Enforcement,
    /// The refs it applies to; missing or null reads as empty lists.
    #[serde(default, deserialize_with = "null_as_default")]
    pub conditions: Conditions,
    /// Its rules, in GitHub's order.
    #[serde(default, deserialize_with = "null_as_default")]
    pub rules: Vec<Rule>,
    /// Who may bypass it; missing or null, as GitHub gives it to a caller who may not administer
    /// the ruleset, reads as empty.
    #[serde(default, deserialize_with = "null_as_default")]
    pub bypass_actors: Vec<BypassActor>,
}

/// What a ruleset's conditions match.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RulesetTarget {
    /// Branches.
    Branch,
    /// Tags.
    Tag,
    /// Pushes, by the files they touch.
    Push,
    /// A target this crate does not know, by its name.
    #[serde(untagged)]
    Other(String),
}

/// Whether a ruleset is enforced.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Enforcement {
    /// Not enforced.
    Disabled,
    /// Enforced.
    Active,
    /// Evaluated and reported, not enforced.
    Evaluate,
    /// An enforcement this crate does not know, by its name.
    #[serde(untagged)]
    Other(String),
}

/// The refs a ruleset applies to.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conditions {
    /// The ref name patterns; missing or null reads as empty lists.
    #[serde(default, deserialize_with = "null_as_default")]
    pub ref_name: RefNameCondition,
}

/// The ref name patterns a ruleset includes and excludes, such as `refs/heads/main`,
/// `~DEFAULT_BRANCH` or `~ALL`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefNameCondition {
    /// The patterns it applies to.
    #[serde(default, deserialize_with = "null_as_default")]
    pub include: Vec<String>,
    /// The patterns it leaves out.
    #[serde(default, deserialize_with = "null_as_default")]
    pub exclude: Vec<String>,
}

/// One rule of a ruleset, by its `type`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "RawRule", into = "RawRule")]
pub enum Rule {
    /// Only bypass actors may create matching refs.
    Creation,
    /// Only bypass actors may update matching refs. A read drops the rule's
    /// `update_allows_fetch_and_merge` parameter, and a create sends the rule without
    /// parameters.
    Update,
    /// Only bypass actors may delete matching refs.
    Deletion,
    /// No one may force-push to matching refs.
    NonFastForward,
    /// Changes go through a pull request, with these review requirements.
    PullRequest(PullRequestRule),
    /// Merges need these status checks to pass. A read drops parameters this crate does not
    /// know, and reads missing or null parameters as [`RequiredStatusChecksRule::default`].
    RequiredStatusChecks(RequiredStatusChecksRule),
    /// A rule this crate has no typed form for, by its type name; its parameters are not kept,
    /// so a create holding one is refused before any request.
    Other(String),
}

/// The parameters of a `pull_request` rule this crate reads and writes. Others GitHub sends are
/// ignored.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PullRequestRule {
    /// How many approving reviews a pull request needs before it can merge.
    pub required_approving_review_count: u64,
    /// Whether a new push dismisses earlier approvals.
    pub dismiss_stale_reviews_on_push: bool,
    /// Whether a code owner must approve a change to the files they own.
    pub require_code_owner_review: bool,
    /// Whether someone other than the last pusher must approve.
    pub require_last_push_approval: bool,
    /// Whether every review thread must be resolved before merging.
    pub required_review_thread_resolution: bool,
}

/// The parameters of a `required_status_checks` rule this crate reads and writes. Others GitHub
/// sends are ignored; missing ones read as empty or false.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RequiredStatusChecksRule {
    /// The checks that must pass, in GitHub's order.
    #[serde(default)]
    pub required_status_checks: Vec<StatusCheck>,
    /// Whether a branch must be up to date with its base before merging.
    #[serde(default)]
    pub strict_required_status_checks_policy: bool,
    /// Whether a ref may be created even when its checks would fail.
    #[serde(default)]
    pub do_not_enforce_on_create: bool,
}

/// A status check a `required_status_checks` rule requires.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StatusCheck {
    /// The check's name, such as `gates`.
    pub context: String,
    /// The id of the App that must post it; none accepts it from any source, and a create
    /// leaves it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub integration_id: Option<u64>,
}

/// A rule's `type` and `parameters`, as GitHub writes them.
#[derive(Serialize, Deserialize)]
struct RawRule {
    #[serde(rename = "type")]
    rule_type: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parameters: Option<Value>,
}

impl TryFrom<RawRule> for Rule {
    type Error = serde_json::Error;

    fn try_from(raw: RawRule) -> Result<Self, Self::Error> {
        Ok(match raw.rule_type.as_str() {
            "creation" => Self::Creation,
            "update" => Self::Update,
            "deletion" => Self::Deletion,
            "non_fast_forward" => Self::NonFastForward,
            "pull_request" => Self::PullRequest(serde_json::from_value(
                raw.parameters.unwrap_or(Value::Null),
            )?),
            "required_status_checks" => Self::RequiredStatusChecks(
                raw.parameters
                    .filter(|parameters| !parameters.is_null())
                    .map(serde_json::from_value)
                    .transpose()?
                    .unwrap_or_default(),
            ),
            _ => Self::Other(raw.rule_type),
        })
    }
}

impl From<Rule> for RawRule {
    fn from(rule: Rule) -> Self {
        let bare = |name: &str| Self {
            rule_type: name.to_owned(),
            parameters: None,
        };
        match rule {
            Rule::Creation => bare("creation"),
            Rule::Update => bare("update"),
            Rule::Deletion => bare("deletion"),
            Rule::NonFastForward => bare("non_fast_forward"),
            Rule::PullRequest(parameters) => Self {
                rule_type: "pull_request".to_owned(),
                parameters: serde_json::to_value(parameters).ok(),
            },
            Rule::RequiredStatusChecks(parameters) => Self {
                rule_type: "required_status_checks".to_owned(),
                parameters: serde_json::to_value(parameters).ok(),
            },
            Rule::Other(name) => Self {
                rule_type: name,
                parameters: None,
            },
        }
    }
}

/// An actor that may bypass a ruleset.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct BypassActor {
    /// The actor's id: for an [`ActorType::Integration`] the App's id, not an installation's.
    /// GitHub gives `null` for a deploy key and ignores it for an organisation admin.
    pub actor_id: Option<u64>,
    /// What kind of actor it is.
    pub actor_type: ActorType,
    /// When it may bypass; missing reads as [`BypassMode::Always`], GitHub's default.
    #[serde(default)]
    pub bypass_mode: BypassMode,
}

/// The kind of a bypass actor.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ActorType {
    /// A GitHub App.
    Integration,
    /// The organisation's admins.
    OrganizationAdmin,
    /// A repository role.
    RepositoryRole,
    /// A team.
    Team,
    /// Deploy keys.
    DeployKey,
    /// An actor type this crate does not know, by its name.
    #[serde(untagged)]
    Other(String),
}

/// When a bypass actor may bypass a ruleset.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BypassMode {
    /// Always.
    #[default]
    Always,
    /// Only by merging a pull request.
    PullRequest,
    /// Exempt from the rules, without a bypass being recorded.
    Exempt,
    /// A bypass mode this crate does not know, by its name.
    #[serde(untagged)]
    Other(String),
}

/// A ruleset read by id, or made by a create: the ruleset and where it lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RulesetRead {
    /// Its id.
    pub id: u64,
    /// `Repository` for the repository's own, `Organization` for its organisation's.
    pub source_type: String,
    /// The repository's or organisation's name.
    pub source: String,
    /// The ruleset.
    pub ruleset: Ruleset,
}

/// A ruleset as GitHub lists it, with no conditions, rules or bypass actors.
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct RulesetSummary {
    /// Its id.
    pub id: u64,
    /// Its name.
    pub name: String,
    /// What its conditions match, when the listing gives it.
    #[serde(default)]
    pub target: Option<RulesetTarget>,
    /// `Repository` for the repository's own, `Organization` for its organisation's.
    pub source_type: String,
    /// The repository's or organisation's name.
    pub source: String,
    /// Whether it is enforced.
    pub enforcement: Enforcement,
}

/// A rule that applies to a branch, and the ruleset it comes from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BranchRule {
    /// The rule.
    pub rule: Rule,
    /// The id of the ruleset it comes from.
    pub ruleset_id: u64,
    /// That ruleset's source type: `Repository` or `Organization`.
    pub source_type: String,
    /// That ruleset's repository or organisation.
    pub source: String,
}

/// Why a ruleset call failed. No variant carries a token or a body.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum RulesetError {
    /// The branch name is not one git accepts, refused before any request.
    #[error("not a valid branch name")]
    InvalidBranch,
    /// The ruleset to create holds a rule this crate has no typed form for, refused before any
    /// request.
    #[error("rule type {rule_type:?} has no typed form to create")]
    UntypedRule {
        /// The rule's type name.
        rule_type: String,
    },
    /// A read failed.
    #[error(transparent)]
    Read(#[from] ReadError),
    /// GitHub refused or failed the create, by the classes of the crate's pull request writes.
    #[error(transparent)]
    Write(#[from] PullWriteError),
}

/// Lists, reads and creates the rulesets of one repository, and reads the rules on its branches.
#[derive(Debug)]
pub struct RulesetClient {
    reads: GitHubReads,
    limiter: Arc<ContentLimiter>,
}

impl RulesetClient {
    /// Calls on `owner/repo` on the API at `api_base` (normally
    /// [`GITHUB_API`](crate::GITHUB_API)), its creates budgeted by `limiter`. It retries with the
    /// default [`RetryPolicy`] and pauses every later call after a rate limit that names a wait.
    pub fn new(
        api_base: &str,
        owner: &str,
        repo: &str,
        limiter: Arc<ContentLimiter>,
    ) -> Result<Self, ClientError> {
        Ok(Self {
            reads: GitHubReads::plain(api_base, owner, repo)?,
            limiter,
        })
    }

    /// The calls retrying with `policy` in place of the default.
    #[must_use]
    pub fn with_retry(mut self, policy: RetryPolicy) -> Self {
        self.reads = self.reads.with_retry(policy);
        self
    }

    /// The permissions an installation token for the reads asks for: the repository's
    /// metadata.
    pub fn read_permissions() -> Permissions {
        Permissions::read(["metadata"])
    }

    /// The permissions an installation token for [`RulesetClient::create`] asks for: writing the
    /// repository's administration, and reading its metadata.
    pub fn create_permissions() -> Permissions {
        Permissions::write(["administration"]).and(Permissions::read(["metadata"]))
    }

    /// The rulesets that apply to the repository, its organisation's included, as GitHub lists
    /// them.
    pub async fn list(&self, token: &Token) -> Result<Vec<RulesetSummary>, RulesetError> {
        let path = self.rulesets_path();
        let items = self.reads.get_paged(token, &path, None).await?;
        let endpoint = format!("GET {path}");
        items
            .into_iter()
            .map(|item| parse(item, &endpoint))
            .collect()
    }

    /// The repository's ruleset `id`, whole.
    pub async fn read(&self, token: &Token, id: u64) -> Result<RulesetRead, RulesetError> {
        let path = format!("{}/{id}", self.rulesets_path());
        let body = self.reads.get(token, &path).await?;
        Ok(ruleset_read(&body, &format!("GET {path}"))?)
    }

    /// Creates `ruleset` on the repository and returns it as GitHub made it.
    ///
    /// A ruleset holding a [`Rule::Other`] is [`RulesetError::UntypedRule`] before any request.
    /// A create whose attempt may have landed is answered by the repository's own ruleset of the
    /// same name, only when it equals `ruleset`: a different ruleset of the name is never taken
    /// for this create's result, so the resend's refusal of the name comes back as
    /// [`PullWriteError::Unprocessable`].
    pub async fn create(
        &self,
        token: &Token,
        ruleset: &Ruleset,
    ) -> Result<RulesetRead, RulesetError> {
        if let Some(Rule::Other(rule_type)) = ruleset
            .rules
            .iter()
            .find(|rule| matches!(rule, Rule::Other(_)))
        {
            return Err(RulesetError::UntypedRule {
                rule_type: rule_type.clone(),
            });
        }
        let path = self.rulesets_path();
        let body = serde_json::to_value(ruleset).map_err(|_| PullWriteError::Unexpected {
            endpoint: format!("POST {path}"),
        })?;
        self.grant().await;
        let probe: Probe<'_> = Box::new(move || Box::pin(self.probe(token, ruleset)));
        let gate: Gate<'_> = Box::new(move || Box::pin(self.grant()));
        let created = self
            .reads
            .rest
            .create(&path, token, &body, probe, gate)
            .await;
        let reply = pull_write_success(&self.limiter, created)?;
        let unexpected_reply = || PullWriteError::Unexpected {
            endpoint: reply.endpoint.clone(),
        };
        let made = serde_json::from_slice::<Value>(&reply.body).map_err(|_| unexpected_reply())?;
        ruleset_read(&made, &reply.endpoint).map_err(|_| unexpected_reply().into())
    }

    /// The rules that apply to `branch`, from every ruleset that covers it, the organisation's
    /// included. A name git refuses is [`RulesetError::InvalidBranch`] before any request.
    pub async fn branch_rules(
        &self,
        token: &Token,
        branch: &BranchName,
    ) -> Result<Vec<BranchRule>, RulesetError> {
        if !BranchName::is_valid(&branch.0) {
            return Err(RulesetError::InvalidBranch);
        }
        let path = format!(
            "{}/rules/branches/{}",
            self.reads.repo_path(),
            encode_segments(&branch.0)
        );
        let items = self.reads.get_paged(token, &path, None).await?;
        let endpoint = format!("GET {path}");
        items
            .iter()
            .map(|item| branch_rule(item, &endpoint).map_err(RulesetError::from))
            .collect()
    }

    /// Whether an earlier attempt to create `ruleset` landed: the repository's own ruleset of its
    /// name, read by id, equal to it. None of the name, or one that differs, is
    /// [`Landing::NotLanded`]; any failed read [`Landing::Unknown`].
    async fn probe(&self, token: &Token, ruleset: &Ruleset) -> Landing {
        let Ok(listed) = self.list(token).await else {
            return Landing::Unknown;
        };
        let Some(own) = listed.iter().find(|summary| {
            summary.source_type == REPOSITORY_SOURCE && summary.name == ruleset.name
        }) else {
            return Landing::NotLanded;
        };
        let path = format!("{}/{}", self.rulesets_path(), own.id);
        let Ok(reply) = self.reads.rest.get(&path, token, None).await else {
            return Landing::Unknown;
        };
        if !reply.status.is_success() {
            return Landing::Unknown;
        }
        let Ok(body) = serde_json::from_slice::<Value>(&reply.body) else {
            return Landing::Unknown;
        };
        match ruleset_read(&body, &reply.endpoint) {
            Ok(found) if found.ruleset == *ruleset => Landing::Landed(Reply {
                status: StatusCode::CREATED,
                ..reply
            }),
            Ok(_) => Landing::NotLanded,
            Err(_) => Landing::Unknown,
        }
    }

    fn rulesets_path(&self) -> String {
        format!("{}/rulesets", self.reads.repo_path())
    }

    /// Waits until the limiter grants one request.
    async fn grant(&self) {
        while let Err(wait) = self.limiter.try_acquire() {
            tokio::time::sleep(wait).await;
        }
    }
}

/// A field that reads as its default when it is `null`, as when it is missing.
fn null_as_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: Deserializer<'de>,
    T: Default + Deserialize<'de>,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

/// `item` parsed as `T`, or [`ReadError::Unexpected`] at `endpoint`.
fn parse<T: for<'de> Deserialize<'de>>(item: Value, endpoint: &str) -> Result<T, RulesetError> {
    serde_json::from_value(item).map_err(|_| unexpected(endpoint).into())
}

/// A ruleset read by id, or a create's reply.
fn ruleset_read(body: &Value, endpoint: &str) -> Result<RulesetRead, ReadError> {
    Ok(RulesetRead {
        id: u64_at(body, "id", endpoint)?,
        source_type: str_at(body, "source_type", endpoint)?,
        source: str_at(body, "source", endpoint)?,
        ruleset: Ruleset::deserialize(body).map_err(|_| unexpected(endpoint))?,
    })
}

/// One rule of a branch's rules.
fn branch_rule(item: &Value, endpoint: &str) -> Result<BranchRule, ReadError> {
    Ok(BranchRule {
        rule: Rule::deserialize(item).map_err(|_| unexpected(endpoint))?,
        ruleset_id: u64_at(item, "ruleset_id", endpoint)?,
        source_type: str_at(item, "ruleset_source_type", endpoint)?,
        source: str_at(item, "ruleset_source", endpoint)?,
    })
}
