//! `mintswarm-server project setup memories`: the setup step that creates a project's memory
//! store branch as the bee and protects it with two rulesets made as the envoy's signed-in user.
//!
//! [`run`] reads `memories` (repository and branch) from a project setup file and every check
//! runs before the first write:
//!
//! 1. the bee's, the keeper's and the envoy's role configs load;
//! 2. the bee looks up its installation on the store's repository, mints a token there and reads
//!    the store branch's ref;
//! 3. the envoy's device flow runs: the verification URL and the user code go to stdout, and the
//!    user token it returns is held only for the run, never printed or stored;
//! 4. `GET /user/installations` must hold the envoy's installation, with `administration: write`,
//!    and its repositories must include the store's repository;
//! 5. a repository ruleset already named [`STORE_RULESET`] or [`CHANGE_RULESET`] must match the
//!    expected one ([`expected_store`], [`expected_change`]) by [`differences`].
//!
//! Then the branch is created as an orphan branch when it is missing, and left exactly as it is
//! otherwise, and each missing ruleset is created with the user token. A read-back checks the
//! rules on the store branch and on [`SAMPLE_CHANGE_BRANCH`], and reads each ruleset by id.
//!
//! The report goes to stdout as each step completes, one line each: `branch <name> <head>
//! created|already present`, `bee installation <id>` and `ruleset <name> <id> created|already
//! present`.
//!
//! Exit 0 when done. Exit [`REFUSED`] (2) when refused before anything is written: a setup or
//! config error, a mint refused before GitHub was reached, the device flow refused, a missing
//! envoy installation, administration write or repository, or a differing ruleset. Exit
//! [`FAILED`] (1) for any other failure, before or after the writes, with the stdout lines
//! already printed saying what was done. Every non-zero exit writes one
//! `mintswarm-server project setup memories: ` line on stderr.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mintswarm_config::load_project_setup;
use mintswarm_core::mint::{MintError, MintSource, bee_token_client};
use mintswarm_core::watch::{KeeperConfigError, keeper_config};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{
    ActorType, AppConfig, BotIdentity, BypassActor, BypassMode, ClientError, Clock, Conditions,
    ConfigError, ContentLimiter, Enforcement, EnvoyConfig, EnvoyConfigError, GitDataError,
    GitDataWrites, KeyStoreEnv, KeyStoreError, PullRequestRule, ReadError, RefNameCondition, Rule,
    Ruleset, RulesetClient, RulesetError, RulesetTarget, Token, UserInstallationReads,
    UserTokenClient, UserTokenError,
};
use serde::Serialize;

use crate::token::{error_line, split_repo};

/// The exit code of a refusal before anything is written.
pub const REFUSED: u8 = 2;

/// The exit code of any other failure, before or after the writes.
pub const FAILED: u8 = 1;

/// The name of the ruleset that protects the store branch.
pub const STORE_RULESET: &str = "mintswarm-memory-store";

/// The name of the ruleset that keeps the change branches to the bee.
pub const CHANGE_RULESET: &str = "mintswarm-memory-change-branches";

/// The prefix of every memory change branch. It repeats `BRANCH_PREFIX` of
/// `crates/runner/src/memory/save.rs`, which this crate cannot depend on; the two change
/// together.
pub const CHANGE_PREFIX: &str = "mintswarm-memory-change/";

/// The change branch name whose rules the read-back reads: the prefix and twelve hex digits, as
/// the runner names a change branch.
pub const SAMPLE_CHANGE_BRANCH: &str = "mintswarm-memory-change/000000000000";

/// The message of the store branch's first commit.
pub const ORPHAN_MESSAGE: &str = "Start the memory store";

/// The command's name in its stderr lines.
const COMMAND: &str = "project setup memories";

/// The `source_type` of a ruleset the repository holds itself.
const REPOSITORY_SOURCE: &str = "Repository";

/// The permission the envoy's installation must hold at write level to create rulesets.
const ADMINISTRATION: &str = "administration";

/// What the step works on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// The project setup file `memories` is read from.
    pub setup: PathBuf,
    /// GitHub's web host, which serves the device flow, normally
    /// [`GITHUB_WEB`](mintswarm_github::GITHUB_WEB).
    pub web_base: String,
}

/// Why the step stopped.
#[derive(Debug, thiserror::Error)]
enum StepError {
    #[error("cannot read the setup file {}", path.display())]
    ReadSetup { path: PathBuf, source: io::Error },
    #[error("the setup file {} does not load", path.display())]
    LoadSetup {
        path: PathBuf,
        source: mintswarm_config::Error,
    },
    #[error("the memory store's repository must be OWNER/NAME, not '{0}'")]
    Repository(String),
    #[error(transparent)]
    KeyEnv(#[from] KeyStoreError),
    #[error("the bee's App config {}", path.display())]
    BeeConfig { path: PathBuf, source: ConfigError },
    #[error(transparent)]
    Keeper(#[from] KeeperConfigError),
    #[error(transparent)]
    Envoy(#[from] EnvoyConfigError),
    #[error("cannot build a GitHub client")]
    Client(#[source] ClientError),
    #[error("the bee's token")]
    Mint(#[source] MintError),
    #[error("cannot read the store branch {branch}")]
    ReadBranch {
        branch: String,
        source: GitDataError,
    },
    #[error("the envoy's device flow was refused")]
    DeviceRefused(#[source] UserTokenError),
    #[error("the envoy's device flow failed")]
    Device(#[source] UserTokenError),
    #[error("cannot read the signed-in user's installations")]
    Installations(#[source] ReadError),
    #[error("{slug} is not installed for the signed-in user")]
    NotInstalled { slug: String },
    #[error("{slug} lacks administration: write")]
    NoAdministration { slug: String },
    #[error("{slug} does not cover {repository}")]
    NotCovered { slug: String, repository: String },
    #[error("cannot read the repository's rulesets")]
    Rulesets(#[source] RulesetError),
    #[error("ruleset {name} differs: {differences}")]
    Differs { name: String, differences: String },
    #[error("cannot create the store branch {branch}")]
    CreateBranch {
        branch: String,
        source: GitDataError,
    },
    #[error("cannot create ruleset {name}")]
    CreateRuleset { name: String, source: RulesetError },
    #[error("read-back: cannot read the rules")]
    ReadBackRead(#[source] RulesetError),
    #[error("read-back: {0}")]
    ReadBack(String),
    #[error("cannot write to stdout")]
    Output(#[source] io::Error),
}

impl StepError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::ReadSetup { .. }
            | Self::LoadSetup { .. }
            | Self::Repository(_)
            | Self::KeyEnv(_)
            | Self::BeeConfig { .. }
            | Self::Keeper(_)
            | Self::Envoy(_)
            | Self::Client(_)
            | Self::DeviceRefused(_)
            | Self::NotInstalled { .. }
            | Self::NoAdministration { .. }
            | Self::NotCovered { .. }
            | Self::Differs { .. } => REFUSED,
            Self::Mint(error) => {
                if error.before_request() {
                    REFUSED
                } else {
                    FAILED
                }
            }
            Self::ReadBranch { source, .. } => match source {
                GitDataError::InvalidBranch => REFUSED,
                GitDataError::Read(_) | GitDataError::Write(_) => FAILED,
            },
            Self::Device(_)
            | Self::Installations(_)
            | Self::Rulesets(_)
            | Self::CreateBranch { .. }
            | Self::CreateRuleset { .. }
            | Self::ReadBackRead(_)
            | Self::ReadBack(_)
            | Self::Output(_) => FAILED,
        }
    }
}

/// A device-flow error as a refusal when GitHub refused the sign-in, and as a failure otherwise.
fn device_error(error: UserTokenError) -> StepError {
    match error {
        UserTokenError::DeviceExpired
        | UserTokenError::AccessDenied
        | UserTokenError::DeviceFlowDisabled
        | UserTokenError::IncorrectClientCredentials
        | UserTokenError::IncorrectDeviceCode
        | UserTokenError::Refused { .. } => StepError::DeviceRefused(error),
        _ => StepError::Device(error),
    }
}

/// The ruleset that protects `branch`: no deletion, no force-push, no update and every change
/// through a pull request that needs no review, with the keeper App `keeper_app_id` bypassing
/// it only by merging a pull request.
pub fn expected_store(keeper_app_id: u64, branch: &BranchName) -> Ruleset {
    Ruleset {
        name: STORE_RULESET.to_owned(),
        target: RulesetTarget::Branch,
        enforcement: Enforcement::Active,
        conditions: conditions(format!("refs/heads/{}", branch.0)),
        rules: vec![
            Rule::Deletion,
            Rule::NonFastForward,
            Rule::Update,
            Rule::PullRequest(PullRequestRule {
                required_approving_review_count: 0,
                dismiss_stale_reviews_on_push: false,
                require_code_owner_review: false,
                require_last_push_approval: false,
                required_review_thread_resolution: false,
            }),
        ],
        bypass_actors: vec![BypassActor {
            actor_id: Some(keeper_app_id),
            actor_type: ActorType::Integration,
            bypass_mode: BypassMode::PullRequest,
        }],
    }
}

/// The ruleset that keeps the change branches under [`CHANGE_PREFIX`] to the bee App
/// `bee_app_id`: no creation, update or force-push by anyone else, and no deletion rule, so the
/// keeper can delete a merged change branch.
pub fn expected_change(bee_app_id: u64) -> Ruleset {
    Ruleset {
        name: CHANGE_RULESET.to_owned(),
        target: RulesetTarget::Branch,
        enforcement: Enforcement::Active,
        conditions: conditions(format!("refs/heads/{CHANGE_PREFIX}**")),
        rules: vec![Rule::Creation, Rule::Update, Rule::NonFastForward],
        bypass_actors: vec![BypassActor {
            actor_id: Some(bee_app_id),
            actor_type: ActorType::Integration,
            bypass_mode: BypassMode::Always,
        }],
    }
}

fn conditions(include: String) -> Conditions {
    Conditions {
        ref_name: RefNameCondition {
            include: vec![include],
            exclude: Vec::new(),
        },
    }
}

/// Each way `actual` differs from `expected`, named: the target, the enforcement, the include
/// and exclude patterns as sets, the rule types as a set, the `pull_request` parameters field by
/// field, and the bypass actors as a set of id, type and mode. The order of rules, patterns and
/// actors does not count, nor does the name, nor any parameter this crate does not read.
pub fn differences(expected: &Ruleset, actual: &Ruleset) -> Vec<String> {
    let mut found = Vec::new();
    if expected.target != actual.target {
        found.push(format!(
            "target: expected {}, found {}",
            name(&expected.target),
            name(&actual.target)
        ));
    }
    if expected.enforcement != actual.enforcement {
        found.push(format!(
            "enforcement: expected {}, found {}",
            name(&expected.enforcement),
            name(&actual.enforcement)
        ));
    }
    let (want, have) = (&expected.conditions.ref_name, &actual.conditions.ref_name);
    patterns("include", &want.include, &have.include, &mut found);
    patterns("exclude", &want.exclude, &have.exclude, &mut found);
    let want_rules: BTreeSet<String> = expected.rules.iter().map(rule_type).collect();
    let have_rules: BTreeSet<String> = actual.rules.iter().map(rule_type).collect();
    for missing in want_rules.difference(&have_rules) {
        found.push(format!("rule {missing}: missing"));
    }
    for extra in have_rules.difference(&want_rules) {
        found.push(format!("rule {extra}: unexpected"));
    }
    if let (Some(want), Some(have)) = (pull_request(expected), pull_request(actual)) {
        let fields = [
            (
                "required_approving_review_count",
                want.required_approving_review_count.to_string(),
                have.required_approving_review_count.to_string(),
            ),
            (
                "dismiss_stale_reviews_on_push",
                want.dismiss_stale_reviews_on_push.to_string(),
                have.dismiss_stale_reviews_on_push.to_string(),
            ),
            (
                "require_code_owner_review",
                want.require_code_owner_review.to_string(),
                have.require_code_owner_review.to_string(),
            ),
            (
                "require_last_push_approval",
                want.require_last_push_approval.to_string(),
                have.require_last_push_approval.to_string(),
            ),
            (
                "required_review_thread_resolution",
                want.required_review_thread_resolution.to_string(),
                have.required_review_thread_resolution.to_string(),
            ),
        ];
        for (field, want, have) in fields {
            if want != have {
                found.push(format!(
                    "pull_request.{field}: expected {want}, found {have}"
                ));
            }
        }
    }
    let want_actors: BTreeSet<String> = expected.bypass_actors.iter().map(actor).collect();
    let have_actors: BTreeSet<String> = actual.bypass_actors.iter().map(actor).collect();
    for missing in want_actors.difference(&have_actors) {
        found.push(format!("bypass actor {missing}: missing"));
    }
    for extra in have_actors.difference(&want_actors) {
        found.push(format!("bypass actor {extra}: unexpected"));
    }
    found
}

/// The patterns of `what` as sets: a difference names both lists.
fn patterns(what: &str, want: &[String], have: &[String], found: &mut Vec<String>) {
    let want_set: BTreeSet<&String> = want.iter().collect();
    let have_set: BTreeSet<&String> = have.iter().collect();
    if want_set != have_set {
        found.push(format!(
            "conditions.ref_name.{what}: expected {want_set:?}, found {have_set:?}"
        ));
    }
}

/// The first `pull_request` rule's parameters.
fn pull_request(ruleset: &Ruleset) -> Option<&PullRequestRule> {
    ruleset.rules.iter().find_map(|rule| match rule {
        Rule::PullRequest(parameters) => Some(parameters),
        _ => None,
    })
}

/// A rule's type, as GitHub names it.
fn rule_type(rule: &Rule) -> String {
    match rule {
        Rule::Creation => "creation".to_owned(),
        Rule::Update => "update".to_owned(),
        Rule::Deletion => "deletion".to_owned(),
        Rule::NonFastForward => "non_fast_forward".to_owned(),
        Rule::PullRequest(_) => "pull_request".to_owned(),
        Rule::RequiredStatusChecks(_) => "required_status_checks".to_owned(),
        Rule::Other(name) => name.clone(),
    }
}

/// A bypass actor as its type, id and mode, such as `Integration 2 (pull_request)`.
fn actor(actor: &BypassActor) -> String {
    let id = actor
        .actor_id
        .map_or_else(|| "null".to_owned(), |id| id.to_string());
    format!(
        "{} {id} ({})",
        name(&actor.actor_type),
        name(&actor.bypass_mode)
    )
}

/// A value's name as GitHub writes it, for a value that serialises to a string.
fn name(value: &impl Serialize) -> String {
    serde_json::to_value(value)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// Runs the step on GitHub at `source` and the web host in `request`, with `lookup` reading the
/// environment and `key_env` the key store's environment, whose home directory the default
/// config paths are below.
///
/// Writes the sign-in line and the report lines to `stdout` as the step goes and gives 0 when
/// done; otherwise writes one `mintswarm-server project setup memories: ` line to `stderr` and
/// gives [`REFUSED`] or [`FAILED`] as the module doc says.
pub async fn run(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> u8 {
    match settle(request, source, lookup, key_env, stdout).await {
        Ok(()) => 0,
        Err(error) => {
            // Nothing more can be done when stderr fails too; the exit code still says it.
            let _ = writeln!(stderr, "{}", error_line(COMMAND, &error));
            error.exit_code()
        }
    }
}

/// The store's repository and branch, from the setup file at `path`.
fn store(path: &Path) -> Result<(String, BranchName), StepError> {
    let text = std::fs::read_to_string(path).map_err(|source| StepError::ReadSetup {
        path: path.to_owned(),
        source,
    })?;
    let draft = load_project_setup(&text).map_err(|source| StepError::LoadSetup {
        path: path.to_owned(),
        source,
    })?;
    let memories = draft.memories();
    Ok((memories.repository.clone(), memories.branch.clone()))
}

/// Writes `line` and a line break to `stdout`, flushed so it shows at once.
fn say(stdout: &mut impl Write, line: &str) -> Result<(), StepError> {
    writeln!(stdout, "{line}")
        .and_then(|()| stdout.flush())
        .map_err(StepError::Output)
}

/// `created` or `already present`.
fn state(created: bool) -> &'static str {
    if created {
        "created"
    } else {
        "already present"
    }
}

async fn settle(
    request: &Request,
    source: &MintSource,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    stdout: &mut impl Write,
) -> Result<(), StepError> {
    let api = source.api_base.as_str();
    let (repository, branch) = store(&request.setup)?;
    let (owner, repo) =
        split_repo(&repository).ok_or_else(|| StepError::Repository(repository.clone()))?;

    // The role configs.
    let env = key_env?;
    let bee_path = BotIdentity::config_path(&lookup, &env.home);
    let bee = AppConfig::load(&bee_path).map_err(|source| StepError::BeeConfig {
        path: bee_path,
        source,
    })?;
    let (_, keeper) = keeper_config(&lookup, &env.home)?;
    let envoy = EnvoyConfig::resolve(&lookup, &env.home)?;

    // The bee: its installation, its token and the store branch's ref.
    let bee_client = bee_token_client(source, &lookup, Ok(env)).map_err(StepError::Mint)?;
    let mint = |error| StepError::Mint(MintError::Token(error));
    let installation = bee_client.installation(owner, repo).await.map_err(mint)?;
    let bee_token = bee_client
        .token_for_installation(&installation, owner, repo, &GitDataWrites::permissions())
        .await
        .map_err(mint)?;
    let limiter = Arc::new(ContentLimiter::new(Clock::system()));
    let git = GitDataWrites::new(api, owner, repo, Arc::clone(&limiter))
        .map_err(StepError::Client)?
        .with_retry(source.retry);
    let head = git
        .read_branch(&bee_token, &branch)
        .await
        .map_err(|source| StepError::ReadBranch {
            branch: branch.0.clone(),
            source,
        })?;

    // The envoy's device flow; the user token lives only in this function.
    let users = UserTokenClient::new(&request.web_base, api, &envoy.client_id)
        .map_err(StepError::Client)?
        .with_retry(source.retry);
    let device = users.start_device().await.map_err(device_error)?;
    say(
        stdout,
        &format!(
            "sign in: open {} and enter {}",
            device.verification_uri, device.user_code
        ),
    )?;
    let tokens = users.wait_for_device(&device).await.map_err(device_error)?;
    let user = tokens.access();

    // The envoy's installation.
    let reads = UserInstallationReads::new(api)
        .map_err(StepError::Client)?
        .with_retry(source.retry);
    let installations = reads.list(user).await.map_err(StepError::Installations)?;
    let envoy_installation = installations
        .iter()
        .find(|found| found.app_id == envoy.app_id)
        .ok_or_else(|| StepError::NotInstalled {
            slug: envoy.slug.clone(),
        })?;
    if envoy_installation.level(ADMINISTRATION) != Some("write") {
        return Err(StepError::NoAdministration { slug: envoy.slug });
    }
    let covered = reads
        .repositories(user, envoy_installation.id)
        .await
        .map_err(StepError::Installations)?;
    if !covered
        .iter()
        .any(|name| name.eq_ignore_ascii_case(&repository))
    {
        return Err(StepError::NotCovered {
            slug: envoy.slug,
            repository,
        });
    }

    // The rulesets already there must match.
    let rulesets = RulesetClient::new(api, owner, repo, limiter)
        .map_err(StepError::Client)?
        .with_retry(source.retry);
    let expected = [
        expected_store(keeper.app_id, &branch),
        expected_change(bee.app_id),
    ];
    let present = present(&rulesets, user, &expected).await?;

    // The writes.
    let (head, created) = match head {
        Some(head) => (head, false),
        None => {
            let head = git
                .create_orphan_branch(&bee_token, &branch, ORPHAN_MESSAGE)
                .await
                .map_err(|source| StepError::CreateBranch {
                    branch: branch.0.clone(),
                    source,
                })?;
            (head, true)
        }
    };
    let RevId(head) = head;
    say(
        stdout,
        &format!("branch {} {head} {}", branch.0, state(created)),
    )?;
    say(stdout, &format!("bee installation {}", installation.0))?;
    let mut ids = Vec::with_capacity(expected.len());
    for (ruleset, present) in expected.iter().zip(present) {
        let (id, created) = match present {
            Some(id) => (id, false),
            None => {
                let made = rulesets.create(user, ruleset).await.map_err(|source| {
                    StepError::CreateRuleset {
                        name: ruleset.name.clone(),
                        source,
                    }
                })?;
                (made.id, true)
            }
        };
        say(
            stdout,
            &format!("ruleset {} {id} {}", ruleset.name, state(created)),
        )?;
        ids.push(id);
    }

    read_back(&rulesets, user, &branch, &expected, &ids).await
}

/// The id of the repository's own ruleset of each expected name, `None` where there is none,
/// each read by id and refused as [`StepError::Differs`] when it differs.
async fn present(
    rulesets: &RulesetClient,
    user: &Token,
    expected: &[Ruleset],
) -> Result<Vec<Option<u64>>, StepError> {
    let listed = rulesets.list(user).await.map_err(StepError::Rulesets)?;
    let mut present = Vec::with_capacity(expected.len());
    for want in expected {
        let Some(summary) = listed
            .iter()
            .find(|summary| summary.source_type == REPOSITORY_SOURCE && summary.name == want.name)
        else {
            present.push(None);
            continue;
        };
        let read = rulesets
            .read(user, summary.id)
            .await
            .map_err(StepError::Rulesets)?;
        let found = differences(want, &read.ruleset);
        if !found.is_empty() {
            return Err(StepError::Differs {
                name: want.name.clone(),
                differences: found.join("; "),
            });
        }
        present.push(Some(read.id));
    }
    Ok(present)
}

/// Checks that the rules on `branch` come from the store ruleset and those on
/// [`SAMPLE_CHANGE_BRANCH`] from the change ruleset, and that each ruleset, read by id, still
/// matches what is expected.
async fn read_back(
    rulesets: &RulesetClient,
    user: &Token,
    branch: &BranchName,
    expected: &[Ruleset; 2],
    ids: &[u64],
) -> Result<(), StepError> {
    let sample = BranchName(SAMPLE_CHANGE_BRANCH.to_owned());
    for ((ruleset, id), on) in expected.iter().zip(ids).zip([branch, &sample]) {
        let rules = rulesets
            .branch_rules(user, on)
            .await
            .map_err(StepError::ReadBackRead)?;
        let found: BTreeSet<String> = rules
            .iter()
            .filter(|rule| rule.ruleset_id == *id)
            .map(|rule| rule_type(&rule.rule))
            .collect();
        let missing: Vec<String> = ruleset
            .rules
            .iter()
            .map(rule_type)
            .filter(|wanted| !found.contains(wanted))
            .collect();
        if !missing.is_empty() {
            return Err(StepError::ReadBack(format!(
                "the rules on {} lack {} from ruleset {} ({id})",
                on.0,
                missing.join(", "),
                ruleset.name
            )));
        }
    }
    for (ruleset, id) in expected.iter().zip(ids) {
        let read = rulesets
            .read(user, *id)
            .await
            .map_err(StepError::ReadBackRead)?;
        let found = differences(ruleset, &read.ruleset);
        if !found.is_empty() {
            return Err(StepError::ReadBack(format!(
                "ruleset {} ({id}) differs: {}",
                ruleset.name,
                found.join("; ")
            )));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use mintswarm_core::mint::MintError;
    use mintswarm_core::watch::KeeperConfigError;
    use mintswarm_domain::vcs::BranchName;
    use mintswarm_github::{
        ActorType, BypassActor, BypassMode, ClientError, GitDataError, PullRequestRule, ReadError,
        Rule, RulesetError, TokenError, UserTokenError,
    };

    use super::{
        FAILED, REFUSED, StepError, device_error, differences, expected_change, expected_store,
    };

    fn branch() -> BranchName {
        BranchName("mintswarm-memories".to_owned())
    }

    fn not_found() -> ReadError {
        ReadError::NotFound {
            endpoint: "GET /x".to_owned(),
        }
    }

    #[test]
    fn matching_rulesets_have_no_difference_whatever_the_order() {
        let expected = expected_store(2, &branch());
        let mut actual = expected.clone();
        actual.rules.reverse();
        actual.name = "renamed".to_owned();
        assert!(differences(&expected, &actual).is_empty());
        let change = expected_change(1);
        let mut actual = change.clone();
        actual.rules.rotate_left(1);
        assert!(differences(&change, &actual).is_empty());
    }

    #[test]
    fn extra_pull_request_parameters_from_github_are_ignored() {
        let expected = expected_store(2, &branch());
        let mut body = serde_json::to_value(&expected).unwrap();
        body["rules"][3]["parameters"]["automatic_copilot_code_review_enabled"] =
            serde_json::json!(false);
        body["rules"][2]["parameters"] =
            serde_json::json!({"update_allows_fetch_and_merge": false});
        let actual = serde_json::from_value(body).unwrap();
        assert!(differences(&expected, &actual).is_empty());
    }

    #[test]
    fn each_difference_is_named() {
        let expected = expected_store(2, &branch());

        let mut actual = expected.clone();
        actual.rules[3] = Rule::PullRequest(PullRequestRule {
            required_approving_review_count: 1,
            dismiss_stale_reviews_on_push: false,
            require_code_owner_review: false,
            require_last_push_approval: false,
            required_review_thread_resolution: false,
        });
        assert_eq!(
            differences(&expected, &actual),
            ["pull_request.required_approving_review_count: expected 0, found 1"]
        );

        let mut actual = expected.clone();
        actual.rules.retain(|rule| *rule != Rule::Update);
        assert_eq!(differences(&expected, &actual), ["rule update: missing"]);

        let mut actual = expected.clone();
        actual.bypass_actors[0].bypass_mode = BypassMode::Always;
        assert_eq!(
            differences(&expected, &actual),
            [
                "bypass actor Integration 2 (pull_request): missing",
                "bypass actor Integration 2 (always): unexpected",
            ]
        );

        let mut actual = expected.clone();
        actual.bypass_actors.clear();
        assert_eq!(
            differences(&expected, &actual),
            ["bypass actor Integration 2 (pull_request): missing"]
        );

        let mut actual = expected.clone();
        actual.conditions.ref_name.include = vec!["refs/heads/other".to_owned()];
        let found = differences(&expected, &actual);
        assert_eq!(found.len(), 1);
        assert!(
            found[0].starts_with("conditions.ref_name.include:"),
            "{found:?}"
        );

        let change = expected_change(1);
        let mut actual = change.clone();
        actual.rules.push(Rule::Deletion);
        assert_eq!(differences(&change, &actual), ["rule deletion: unexpected"]);
    }

    #[test]
    fn the_expected_rulesets_hold_what_the_issue_names() {
        let store = expected_store(2, &branch());
        assert_eq!(
            store.conditions.ref_name.include,
            ["refs/heads/mintswarm-memories"]
        );
        assert_eq!(
            store.bypass_actors,
            [BypassActor {
                actor_id: Some(2),
                actor_type: ActorType::Integration,
                bypass_mode: BypassMode::PullRequest,
            }]
        );
        let change = expected_change(1);
        assert_eq!(
            change.conditions.ref_name.include,
            ["refs/heads/mintswarm-memory-change/**"]
        );
        assert!(!change.rules.contains(&Rule::Deletion));
        assert_eq!(change.bypass_actors[0].bypass_mode, BypassMode::Always);
    }

    #[test]
    fn refusals_exit_2() {
        let refused = [
            StepError::Repository("nowhere".to_owned()),
            StepError::Keeper(KeeperConfigError::BeePath {
                path: PathBuf::from("/nowhere/keeper-app.json"),
            }),
            StepError::Client(ClientError::Client),
            StepError::Mint(MintError::Token(TokenError::NoPermissions)),
            device_error(UserTokenError::AccessDenied),
            device_error(UserTokenError::DeviceExpired),
            device_error(UserTokenError::Refused {
                code: "other".to_owned(),
            }),
            StepError::NotInstalled {
                slug: "acme-envoy".to_owned(),
            },
            StepError::NoAdministration {
                slug: "acme-envoy".to_owned(),
            },
            StepError::NotCovered {
                slug: "acme-envoy".to_owned(),
                repository: "acme/widgets".to_owned(),
            },
            StepError::Differs {
                name: "x".to_owned(),
                differences: "y".to_owned(),
            },
        ];
        for error in &refused {
            assert_eq!(error.exit_code(), REFUSED, "{error:?}");
        }
    }

    #[test]
    fn failures_exit_1() {
        let failed = [
            StepError::Mint(MintError::Token(TokenError::Status {
                endpoint: "GET /repos/acme/widgets/installation".to_owned(),
                status: 404.try_into().unwrap(),
            })),
            StepError::ReadBranch {
                branch: "b".to_owned(),
                source: GitDataError::Read(not_found()),
            },
            device_error(UserTokenError::Transport {
                endpoint: "POST /login/device/code".to_owned(),
            }),
            StepError::Installations(not_found()),
            StepError::Rulesets(RulesetError::Read(not_found())),
            StepError::CreateBranch {
                branch: "b".to_owned(),
                source: GitDataError::Read(not_found()),
            },
            StepError::CreateRuleset {
                name: "x".to_owned(),
                source: RulesetError::Read(not_found()),
            },
            StepError::ReadBackRead(RulesetError::Read(not_found())),
            StepError::ReadBack("missing".to_owned()),
        ];
        for error in &failed {
            assert_eq!(error.exit_code(), FAILED, "{error:?}");
        }
    }
}
