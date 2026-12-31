//! `mintswarm-server project setup landing`: the setup step that requires `mintswarm/landing`
//! and the repository's always-run CI checks on its work branch, through a ruleset made as the
//! envoy's signed-in user.
//!
//! [`run`] reads the `--repo` entry of a project setup file, for its work branch and its
//! `required_ci`, and every check runs before the first write:
//!
//! 1. the keeper's and the envoy's role configs load;
//! 2. the bootstrap check: with a keeper read token, the pull requests into the work branch
//!    updated within the last [`BOOTSTRAP_WINDOW`] are read, at most [`BOOTSTRAP_PAGES`] pages
//!    of them, newest first, and the check runs on their heads until [`bootstrap`] passes. It
//!    needs a [`LANDING_CHECK`] by the keeper App, and a run of each `required_ci` name by
//!    github-actions, completed within the window. The `app.id` of the most recent
//!    github-actions run of each name is that name's integration id in the ruleset. A failed
//!    check refuses before anyone is asked to sign in, whether or not the ruleset exists;
//! 3. the envoy's device flow runs and its installation must hold `administration: write` over
//!    the repository, as `project setup memories` checks them;
//! 4. a repository ruleset already named [`LANDING_RULESET`] must match [`expected_landing`] by
//!    [`differences`].
//!
//! Then the ruleset is created when it is missing, and a read-back checks that the rules on the
//! work branch hold its `required_status_checks` rule and that it still matches by id.
//!
//! The report goes to stdout as each step completes: one `bootstrap <check> <integration id>
//! <completed_at>` line per check, the sign-in line, and `ruleset mintswarm-landing <id>
//! created|already present`.
//!
//! Exit 0 when done. Exit [`REFUSED`] (2) when refused before anything is written: a setup or
//! config error, an unknown `--repo`, a mint refused before GitHub was reached, a failed
//! bootstrap check, the device flow refused, a missing envoy installation, administration write
//! or repository, or a differing ruleset. Exit [`FAILED`] (1) for any other failure. Every
//! non-zero exit writes one `mintswarm-server project setup landing: ` line on stderr.
//!
//! The step cannot tell whether the plane's skipped poster is running; without it every
//! person's pull request into the work branch stays pending once the ruleset is made.

use std::collections::BTreeSet;
use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use mintswarm_config::load_project_setup;
use mintswarm_core::keeper::checks::ACTIONS_APP;
use mintswarm_core::keeper::skipped::LANDING_CHECK;
use mintswarm_core::mint::{MintError, MintSource, Role, mint_token};
use mintswarm_core::tracker::sources::RecordSources;
use mintswarm_core::watch::{KeeperConfigError, keeper_config};
use mintswarm_domain::ids::RevId;
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_domain::tracker::Login;
use mintswarm_domain::vcs::BranchName;
use mintswarm_github::{
    ActorType, BypassActor, BypassMode, ClientError, Clock, Conditions, ContentLimiter,
    Enforcement, EnvoyConfig, EnvoyConfigError, GitHubReads, KeyStoreEnv, KeyStoreError, Kinds,
    Permissions, ReadError, RefNameCondition, RequiredStatusChecksRule, Rule, Ruleset,
    RulesetClient, RulesetError, RulesetTarget, StatusCheck, TimedCheckRun, Token,
};

use crate::setup_envoy::{EnvoyError, present, say, sign_in, state};
use crate::setup_memories::rule_type;
pub use crate::setup_memories::{FAILED, REFUSED, differences};
use crate::token::{error_line, split_repo};

/// The name of the ruleset that requires the landing check on the work branch.
pub const LANDING_RULESET: &str = "mintswarm-landing";

/// How recently, in seconds, each check must have completed for the bootstrap check: seven
/// days, within which GitHub offers a check tied to the App that posted it.
pub const BOOTSTRAP_WINDOW: u64 = 7 * 24 * 60 * 60;

/// The most pages of pull requests into the work branch the bootstrap check reads.
pub const BOOTSTRAP_PAGES: u32 = 3;

/// The command's name in its stderr lines.
const COMMAND: &str = "project setup landing";

/// The rule type the read-back looks for on the work branch.
const STATUS_CHECKS_RULE: &str = "required_status_checks";

/// What the step works on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Request {
    /// The project setup file the repository's entry is read from.
    pub setup: PathBuf,
    /// The repository, `OWNER/NAME`, as its setup entry names it, matched ignoring ASCII case.
    pub repo: String,
    /// GitHub's web host, which serves the device flow, normally
    /// [`GITHUB_WEB`](mintswarm_github::GITHUB_WEB).
    pub web_base: String,
}

/// A check the bootstrap check found a recent run of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Passed {
    /// The check's name.
    pub check: String,
    /// The id of the App that posted it, which the ruleset ties it to.
    pub integration_id: u64,
    /// When that run completed, as `YYYY-MM-DDTHH:MM:SSZ`.
    pub completed_at: String,
}

/// A check the bootstrap check found no recent run of.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Missing {
    /// The check's name.
    pub check: String,
    /// The App that must post it: the keeper's slug, or `github-actions`.
    pub app: String,
    /// When the latest run of the right name and App outside the window completed, if any.
    pub latest: Option<String>,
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
    #[error("the setup file {} has no repository {repo}", path.display())]
    UnknownRepository { path: PathBuf, repo: String },
    #[error("the repository must be OWNER/NAME, not '{0}'")]
    Repository(String),
    #[error(transparent)]
    KeyEnv(#[from] KeyStoreError),
    #[error(transparent)]
    Keeper(#[from] KeeperConfigError),
    #[error(transparent)]
    Envoy(#[from] EnvoyConfigError),
    #[error("cannot build a GitHub client")]
    Client(#[source] ClientError),
    #[error("the keeper's token")]
    Mint(#[source] MintError),
    #[error("cannot list the pull requests into {branch}")]
    Pulls { branch: String, source: ReadError },
    #[error("cannot read the check runs on {head}")]
    Runs { head: String, source: ReadError },
    #[error("{}", refusal(missing, branch, keeper))]
    Bootstrap {
        missing: Vec<Missing>,
        branch: String,
        keeper: String,
    },
    #[error(transparent)]
    SignIn(#[from] EnvoyError),
    #[error("cannot create ruleset {name}")]
    CreateRuleset { name: String, source: RulesetError },
    #[error("read-back: cannot read the rules")]
    ReadBackRead(#[source] RulesetError),
    #[error("read-back: {0}")]
    ReadBack(String),
}

impl StepError {
    fn exit_code(&self) -> u8 {
        match self {
            Self::ReadSetup { .. }
            | Self::LoadSetup { .. }
            | Self::UnknownRepository { .. }
            | Self::Repository(_)
            | Self::KeyEnv(_)
            | Self::Keeper(_)
            | Self::Envoy(_)
            | Self::Client(_)
            | Self::Bootstrap { .. } => REFUSED,
            Self::Mint(error) => {
                if error.before_request() {
                    REFUSED
                } else {
                    FAILED
                }
            }
            Self::SignIn(error) => error.exit_code(),
            Self::Pulls { .. }
            | Self::Runs { .. }
            | Self::CreateRuleset { .. }
            | Self::ReadBackRead(_)
            | Self::ReadBack(_) => FAILED,
        }
    }
}

/// The bootstrap refusal: each missing check with its App and its latest older run, the
/// condition the step needs, and when it can run.
fn refusal(missing: &[Missing], branch: &str, keeper: &str) -> String {
    let checks: Vec<String> = missing
        .iter()
        .map(|missing| {
            let latest = missing.latest.as_ref().map_or_else(
                || "none found".to_owned(),
                |latest| format!("latest completed {latest}"),
            );
            format!("{} by {} ({latest})", missing.check, missing.app)
        })
        .collect();
    format!(
        "the bootstrap check found no recent run of {}; the step needs a run of each check \
         completed within the last seven days on a pull request into {branch}, and can run once \
         {keeper} has completed a {LANDING_CHECK} there",
        checks.join(", ")
    )
}

/// The ruleset that requires, on `work_branch`, [`LANDING_CHECK`] from the keeper App
/// `keeper_app_id` and each CI check of `ci` from the App whose id it is paired with, with the
/// keeper App bypassing it only by merging a pull request.
pub fn expected_landing(
    keeper_app_id: u64,
    work_branch: &BranchName,
    ci: &[(String, u64)],
) -> Ruleset {
    let mut checks = vec![StatusCheck {
        context: LANDING_CHECK.to_owned(),
        integration_id: Some(keeper_app_id),
    }];
    checks.extend(ci.iter().map(|(context, id)| StatusCheck {
        context: context.clone(),
        integration_id: Some(*id),
    }));
    Ruleset {
        name: LANDING_RULESET.to_owned(),
        target: RulesetTarget::Branch,
        enforcement: Enforcement::Active,
        conditions: Conditions {
            ref_name: RefNameCondition {
                include: vec![format!("refs/heads/{}", work_branch.0)],
                exclude: Vec::new(),
            },
        },
        rules: vec![Rule::RequiredStatusChecks(RequiredStatusChecksRule {
            required_status_checks: checks,
            strict_required_status_checks_policy: false,
            do_not_enforce_on_create: false,
        })],
        bypass_actors: vec![BypassActor {
            actor_id: Some(keeper_app_id),
            actor_type: ActorType::Integration,
            bypass_mode: BypassMode::PullRequest,
        }],
    }
}

/// Whether `time`, `YYYY-MM-DDTHH:MM:SSZ`, is within [`BOOTSTRAP_WINDOW`] of `now`. A time that
/// does not parse is not.
fn in_window(now: u64, time: &str) -> bool {
    parse_utc_seconds(time).is_some_and(|at| now.saturating_sub(at) <= BOOTSTRAP_WINDOW)
}

/// The bootstrap check over `runs`, the check runs of the heads read so far, at Unix time
/// `now`.
///
/// [`LANDING_CHECK`] passes with a run by the keeper App `keeper_app_id`, and each name of
/// `required_ci` with a run by [`ACTIONS_APP`] that has an App id, each completed within
/// [`BOOTSTRAP_WINDOW`]. A passed check carries the most recent such run's App id and time, in
/// the order [`LANDING_CHECK`] then `required_ci`. Otherwise each missing check comes back with
/// the latest run of its name and App outside the window, if any.
pub fn bootstrap(
    now: u64,
    keeper_app_id: u64,
    keeper_slug: &str,
    required_ci: &[String],
    runs: &[TimedCheckRun],
) -> Result<Vec<Passed>, Vec<Missing>> {
    // Each check with the App that must post it, and whether that is the keeper (matched by
    // its id) rather than github-actions (matched by its slug).
    let wanted = std::iter::once((LANDING_CHECK, keeper_slug, true)).chain(
        required_ci
            .iter()
            .map(|name| (name.as_str(), ACTIONS_APP, false)),
    );
    let by = |run: &TimedCheckRun, keeper: bool| {
        if keeper {
            run.app_id == Some(keeper_app_id)
        } else {
            run.app_id.is_some() && run.app_slug.as_deref() == Some(ACTIONS_APP)
        }
    };

    let mut passed = Vec::new();
    let mut missing = Vec::new();
    for (check, app, keeper) in wanted {
        // Every completed run of this name by the right App, with its time in seconds.
        let timed: Vec<(u64, &TimedCheckRun, &str)> = runs
            .iter()
            .filter(|run| run.name == check && by(run, keeper))
            .filter_map(|run| {
                let at = run.completed_at.as_deref()?;
                Some((parse_utc_seconds(at)?, run, at))
            })
            .collect();
        let recent = timed
            .iter()
            .filter(|(_, _, at)| in_window(now, at))
            .max_by_key(|(seconds, _, _)| *seconds);
        match recent.and_then(|(_, run, at)| Some((run.app_id?, *at))) {
            Some((integration_id, at)) => passed.push(Passed {
                check: check.to_owned(),
                integration_id,
                completed_at: at.to_owned(),
            }),
            None => missing.push(Missing {
                check: check.to_owned(),
                app: app.to_owned(),
                latest: timed
                    .iter()
                    .max_by_key(|(seconds, _, _)| *seconds)
                    .map(|(_, _, at)| (*at).to_owned()),
            }),
        }
    }
    if missing.is_empty() {
        Ok(passed)
    } else {
        Err(missing)
    }
}

/// Runs the step on GitHub at `source` and the web host in `request`, at the time `clock` gives,
/// with `lookup` reading the environment and `key_env` the key store's environment, whose home
/// directory the default config paths are below.
///
/// Writes the report lines to `stdout` as the step goes and gives 0 when done; otherwise writes
/// one `mintswarm-server project setup landing: ` line to `stderr` and gives [`REFUSED`] or
/// [`FAILED`] as the module doc says.
pub async fn run(
    request: &Request,
    source: &MintSource,
    clock: &Clock,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> u8 {
    match settle(request, source, clock, lookup, key_env, stdout).await {
        Ok(()) => 0,
        Err(error) => {
            // Nothing more can be done when stderr fails too; the exit code still says it.
            let _ = writeln!(stderr, "{}", error_line(COMMAND, &error));
            error.exit_code()
        }
    }
}

/// The repository's locator as its entry names it, its work branch and its required CI
/// checks, from the setup file at `path`.
fn entry(path: &Path, repo: &str) -> Result<(String, BranchName, Vec<String>), StepError> {
    let text = std::fs::read_to_string(path).map_err(|source| StepError::ReadSetup {
        path: path.to_owned(),
        source,
    })?;
    let draft = load_project_setup(&text).map_err(|source| StepError::LoadSetup {
        path: path.to_owned(),
        source,
    })?;
    let found = draft
        .repositories()
        .iter()
        .find(|found| found.repository.eq_ignore_ascii_case(repo))
        .ok_or_else(|| StepError::UnknownRepository {
            path: path.to_owned(),
            repo: repo.to_owned(),
        })?;
    Ok((
        found.repository.clone(),
        found.setup.work_branch.clone(),
        found.setup.required_ci(),
    ))
}

/// The token sources the project setup file at `path` names: its source trackers, each marked
/// as a code repository where the file also names it as one. The file is read as a draft, as a
/// setup step's project may have no settings location yet.
fn setup_sources(path: &std::path::Path) -> Result<mintswarm_github::Sources, StepError> {
    let text = std::fs::read_to_string(path).map_err(|source| StepError::ReadSetup {
        path: path.to_owned(),
        source,
    })?;
    let draft = load_project_setup(&text).map_err(|source| StepError::LoadSetup {
        path: path.to_owned(),
        source,
    })?;
    Ok(RecordSources::of_draft(&draft).token_sources())
}

async fn settle(
    request: &Request,
    source: &MintSource,
    clock: &Clock,
    lookup: impl Fn(&str) -> Option<OsString>,
    key_env: Result<KeyStoreEnv, KeyStoreError>,
    stdout: &mut impl Write,
) -> Result<(), StepError> {
    let api = source.api_base.as_str();
    let (repository, branch, required_ci) = entry(&request.setup, &request.repo)?;
    let (owner, repo) =
        split_repo(&repository).ok_or_else(|| StepError::Repository(repository.clone()))?;

    // The role configs.
    let env = key_env?;
    let (_, keeper) = keeper_config(&lookup, &env.home)?;
    let envoy = EnvoyConfig::resolve(&lookup, &env.home)?;

    // The bootstrap check, as the keeper, minted with the setup record's token sources.
    let sources = setup_sources(&request.setup)?;
    let keeper_token = mint_token(
        Role::Keeper,
        owner,
        repo,
        &Permissions::read(["checks", "pull_requests", "metadata"]),
        source,
        &lookup,
        Ok(env),
        sources,
    )
    .await
    .map_err(StepError::Mint)?;
    let reads = GitHubReads::new(
        api,
        owner,
        repo,
        Kinds::issue_types([]),
        Vec::new(),
        Login(format!("{}[bot]", keeper.slug)),
    )
    .map_err(StepError::Client)?
    .with_retry(source.retry);
    let passed = bootstrap_check(
        &reads,
        &keeper_token,
        clock.now(),
        (keeper.app_id, &keeper.slug),
        &branch,
        &required_ci,
    )
    .await?;
    for found in &passed {
        say(
            stdout,
            &format!(
                "bootstrap {} {} {}",
                found.check, found.integration_id, found.completed_at
            ),
        )?;
    }
    let ci: Vec<(String, u64)> = passed
        .iter()
        .filter(|found| found.check != LANDING_CHECK)
        .map(|found| (found.check.clone(), found.integration_id))
        .collect();
    let expected = [expected_landing(keeper.app_id, &branch, &ci)];

    // The envoy's sign-in; the user token lives only in this function.
    let tokens = sign_in(
        &request.web_base,
        api,
        source.retry,
        &envoy,
        &repository,
        stdout,
    )
    .await?;
    let user = tokens.access();

    // The ruleset already there must match.
    let limiter = Arc::new(ContentLimiter::new(Clock::system()));
    let rulesets = RulesetClient::new(api, owner, repo, limiter)
        .map_err(StepError::Client)?
        .with_retry(source.retry);
    let present = present(&rulesets, user, &expected).await?;

    // The write.
    let [ruleset] = &expected;
    let (id, created) = match present.first().copied().flatten() {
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

    read_back(&rulesets, user, &branch, ruleset, id).await
}

/// The bootstrap check against GitHub: the pull requests into `branch` updated within the
/// window, newest first, and the check runs on each distinct head until [`bootstrap`] passes.
async fn bootstrap_check(
    reads: &GitHubReads,
    token: &Token,
    now: u64,
    (keeper_app_id, keeper_slug): (u64, &str),
    branch: &BranchName,
    required_ci: &[String],
) -> Result<Vec<Passed>, StepError> {
    let pulls = reads
        .list_pulls_into(token, branch, BOOTSTRAP_PAGES)
        .await
        .map_err(|source| StepError::Pulls {
            branch: branch.0.clone(),
            source,
        })?;
    let mut runs = Vec::new();
    let mut heads = BTreeSet::new();
    let mut outcome = bootstrap(now, keeper_app_id, keeper_slug, required_ci, &runs);
    for pull in pulls.iter().filter(|pull| in_window(now, &pull.updated_at)) {
        if outcome.is_ok() {
            break;
        }
        if !heads.insert(pull.head_sha.as_str()) {
            continue;
        }
        let head = RevId(pull.head_sha.clone());
        let read = reads
            .read_timed_check_runs(token, &head)
            .await
            .map_err(|source| StepError::Runs {
                head: head.0.clone(),
                source,
            })?;
        runs.extend(read);
        outcome = bootstrap(now, keeper_app_id, keeper_slug, required_ci, &runs);
    }
    outcome.map_err(|missing| StepError::Bootstrap {
        missing,
        branch: branch.0.clone(),
        keeper: keeper_slug.to_owned(),
    })
}

/// Checks that the rules on `branch` hold the `required_status_checks` rule of ruleset `id`,
/// and that the ruleset, read by id, still matches `expected`.
async fn read_back(
    rulesets: &RulesetClient,
    user: &Token,
    branch: &BranchName,
    expected: &Ruleset,
    id: u64,
) -> Result<(), StepError> {
    let rules = rulesets
        .branch_rules(user, branch)
        .await
        .map_err(StepError::ReadBackRead)?;
    if !rules
        .iter()
        .any(|rule| rule.ruleset_id == id && rule_type(&rule.rule) == STATUS_CHECKS_RULE)
    {
        return Err(StepError::ReadBack(format!(
            "the rules on {} lack {STATUS_CHECKS_RULE} from ruleset {} ({id})",
            branch.0, expected.name
        )));
    }
    let read = rulesets
        .read(user, id)
        .await
        .map_err(StepError::ReadBackRead)?;
    let found = differences(expected, &read.ruleset);
    if !found.is_empty() {
        return Err(StepError::ReadBack(format!(
            "ruleset {} ({id}) differs: {}",
            expected.name,
            found.join("; ")
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use mintswarm_core::mint::MintError;
    use mintswarm_domain::time::format_utc_seconds;
    use mintswarm_domain::vcs::BranchName;
    use mintswarm_github::{
        ActorType, BypassActor, BypassMode, ReadError, RequiredStatusChecksRule, Rule,
        RulesetError, StatusCheck, TimedCheckRun, TokenError, UserTokenError,
    };

    use super::{
        BOOTSTRAP_WINDOW, FAILED, LANDING_RULESET, Missing, Passed, REFUSED, StepError, bootstrap,
        expected_landing,
    };
    use crate::setup_envoy::{EnvoyError, device_error};

    const KEEPER: u64 = 2;
    const ACTIONS: u64 = 15368;
    /// 2026-12-14T12:00:00Z.
    const NOW: u64 = 1_797_249_600;

    fn not_found() -> ReadError {
        ReadError::NotFound {
            endpoint: "GET /x".to_owned(),
        }
    }

    /// The UTC time `seconds` before [`NOW`], as GitHub writes it.
    fn ago(seconds: u64) -> String {
        format_utc_seconds(NOW - seconds)
    }

    fn run(name: &str, app_id: u64, slug: &str, seconds_ago: u64) -> TimedCheckRun {
        TimedCheckRun {
            name: name.to_owned(),
            app_id: Some(app_id),
            app_slug: Some(slug.to_owned()),
            completed_at: Some(ago(seconds_ago)),
        }
    }

    fn landing(seconds_ago: u64) -> TimedCheckRun {
        run("mintswarm/landing", KEEPER, "acme-keeper", seconds_ago)
    }

    fn gates(app_id: u64, seconds_ago: u64) -> TimedCheckRun {
        run("gates", app_id, "github-actions", seconds_ago)
    }

    fn ci() -> Vec<String> {
        vec!["gates".to_owned()]
    }

    fn check(required_ci: &[String], runs: &[TimedCheckRun]) -> Result<Vec<Passed>, Vec<Missing>> {
        bootstrap(NOW, KEEPER, "acme-keeper", required_ci, runs)
    }

    fn missing_checks(outcome: Result<Vec<Passed>, Vec<Missing>>) -> Vec<String> {
        outcome
            .unwrap_err()
            .into_iter()
            .map(|missing| missing.check)
            .collect()
    }

    #[test]
    fn the_clock_helper_writes_github_times() {
        assert_eq!(ago(0), "2026-12-14T12:00:00Z");
        assert_eq!(ago(86_400 * 14), "2026-11-30T12:00:00Z");
    }

    #[test]
    fn recent_runs_by_the_right_apps_pass_with_their_ids() {
        let passed = check(&ci(), &[landing(3600), gates(ACTIONS, 60)]).unwrap();
        assert_eq!(
            passed,
            [
                Passed {
                    check: "mintswarm/landing".to_owned(),
                    integration_id: KEEPER,
                    completed_at: ago(3600),
                },
                Passed {
                    check: "gates".to_owned(),
                    integration_id: ACTIONS,
                    completed_at: ago(60),
                },
            ]
        );
    }

    #[test]
    fn the_most_recent_github_actions_run_gives_the_integration_id() {
        let passed = check(
            &ci(),
            &[
                landing(60),
                gates(1111, 7200),
                gates(ACTIONS, 30),
                gates(2222, 600),
            ],
        )
        .unwrap();
        assert_eq!(passed[1].integration_id, ACTIONS);
    }

    #[test]
    fn no_runs_leave_every_check_missing_with_none_found() {
        assert_eq!(
            check(&ci(), &[]).unwrap_err(),
            [
                Missing {
                    check: "mintswarm/landing".to_owned(),
                    app: "acme-keeper".to_owned(),
                    latest: None,
                },
                Missing {
                    check: "gates".to_owned(),
                    app: "github-actions".to_owned(),
                    latest: None,
                },
            ]
        );
    }

    #[test]
    fn an_old_landing_run_is_missing_with_its_date() {
        let old = BOOTSTRAP_WINDOW + 86_400;
        let missing = check(&[], &[landing(old)]).unwrap_err();
        assert_eq!(
            missing,
            [Missing {
                check: "mintswarm/landing".to_owned(),
                app: "acme-keeper".to_owned(),
                latest: Some(ago(old)),
            }]
        );
    }

    #[test]
    fn a_run_one_second_outside_the_window_does_not_count_and_one_at_its_edge_does() {
        let outside = BOOTSTRAP_WINDOW + 1;
        assert_eq!(
            missing_checks(check(&ci(), &[landing(outside), gates(ACTIONS, 60)])),
            ["mintswarm/landing"]
        );
        assert_eq!(
            missing_checks(check(&ci(), &[landing(60), gates(ACTIONS, outside)])),
            ["gates"]
        );
        assert!(check(&ci(), &[landing(BOOTSTRAP_WINDOW), gates(ACTIONS, 60)]).is_ok());
    }

    #[test]
    fn a_check_of_the_same_name_by_another_app_does_not_count() {
        let other_landing = run("mintswarm/landing", 99, "someone-else", 60);
        assert_eq!(
            missing_checks(check(&ci(), &[other_landing, gates(ACTIONS, 60)])),
            ["mintswarm/landing"]
        );
        let other_gates = run("gates", 99, "other-ci", 60);
        assert_eq!(
            missing_checks(check(&ci(), &[landing(60), other_gates])),
            ["gates"]
        );
        let no_app = TimedCheckRun {
            app_id: None,
            app_slug: None,
            ..gates(ACTIONS, 60)
        };
        assert_eq!(
            missing_checks(check(&ci(), &[landing(60), no_app])),
            ["gates"]
        );
    }

    #[test]
    fn a_run_not_yet_completed_does_not_count() {
        let running = TimedCheckRun {
            completed_at: None,
            ..landing(0)
        };
        assert_eq!(
            missing_checks(check(&[], &[running])),
            ["mintswarm/landing"]
        );
    }

    #[test]
    fn an_empty_required_ci_needs_only_the_landing_check() {
        let passed = check(&[], &[landing(60)]).unwrap();
        assert_eq!(passed.len(), 1);
    }

    #[test]
    fn the_expected_ruleset_requires_the_landing_check_and_each_ci_check() {
        let branch = BranchName("main".to_owned());
        let ruleset = expected_landing(KEEPER, &branch, &[("gates".to_owned(), ACTIONS)]);
        assert_eq!(ruleset.name, LANDING_RULESET);
        assert_eq!(ruleset.conditions.ref_name.include, ["refs/heads/main"]);
        assert!(ruleset.conditions.ref_name.exclude.is_empty());
        assert_eq!(
            ruleset.rules,
            [Rule::RequiredStatusChecks(RequiredStatusChecksRule {
                required_status_checks: vec![
                    StatusCheck {
                        context: "mintswarm/landing".to_owned(),
                        integration_id: Some(KEEPER),
                    },
                    StatusCheck {
                        context: "gates".to_owned(),
                        integration_id: Some(ACTIONS),
                    },
                ],
                strict_required_status_checks_policy: false,
                do_not_enforce_on_create: false,
            })]
        );
        assert_eq!(
            ruleset.bypass_actors,
            [BypassActor {
                actor_id: Some(KEEPER),
                actor_type: ActorType::Integration,
                bypass_mode: BypassMode::PullRequest,
            }]
        );
        let only = expected_landing(KEEPER, &branch, &[]);
        let Rule::RequiredStatusChecks(rule) = &only.rules[0] else {
            unreachable!("expected_landing holds one required_status_checks rule");
        };
        assert_eq!(rule.required_status_checks.len(), 1);
        assert_eq!(rule.required_status_checks[0].context, "mintswarm/landing");
    }

    #[test]
    fn refusals_exit_2() {
        let refused = [
            StepError::UnknownRepository {
                path: PathBuf::from("/setup.yaml"),
                repo: "acme/none".to_owned(),
            },
            StepError::Repository("nowhere".to_owned()),
            StepError::Mint(MintError::Token(TokenError::NoPermissions)),
            StepError::Bootstrap {
                missing: Vec::new(),
                branch: "main".to_owned(),
                keeper: "acme-keeper".to_owned(),
            },
            StepError::SignIn(device_error(UserTokenError::AccessDenied)),
            StepError::SignIn(EnvoyError::Differs {
                name: "x".to_owned(),
                differences: "y".to_owned(),
            }),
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
            StepError::Pulls {
                branch: "main".to_owned(),
                source: not_found(),
            },
            StepError::Runs {
                head: "abc".to_owned(),
                source: not_found(),
            },
            StepError::SignIn(EnvoyError::Rulesets(RulesetError::Read(not_found()))),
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
