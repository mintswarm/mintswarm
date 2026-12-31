//! The board's reads of GitHub: the four listings every refresh runs, and the per-item reads a
//! [`ReadPlan`] names. Every request is a GET, except the installation-token mint.
//!
//! The listings are the open `mintswarm`-labelled issues; the labelled issues of every state
//! updated since a day ago, rounded down to the hour so that their ETag holds, kept when closed
//! within the day; the open pull requests; and up to [`CLOSED_PULL_PAGES`] pages of closed pull
//! requests, kept when closed within the day. The per-item reads are an issue's `msw-state` and
//! `msw-short-title` values, its parent, its blockers when it has any, and a pull request's
//! reviews; and, when the plan asks for it, one unlabelled listing of the issues updated in the
//! last [`RECENT_SECS`], for the state of blockers that are no board items.
//!
//! Each refresh also reads the repository config, `.mintswarm/config.yaml` at the head of the
//! default branch, through [`load_admission`]: the repository, that branch and the file's
//! contents. Its merge row's `apps` and `required_checks` are the [`KeeperChecks`] the checks
//! count skips by, and its component labels and component names the [`ItemComponents`] items'
//! components are named by ([`RepoSettings`]).
//!
//! One [`Reader`] lives as long as the service, so its clients' ETag caches persist.

use std::collections::{BTreeMap, BTreeSet};

use futures_util::{StreamExt, stream};
use mintswarm_config::Action;
use mintswarm_core::watch::{LoadTrustError, load_admission};
use mintswarm_domain::field::FieldError;
use mintswarm_domain::hosting::RepoReads;
use mintswarm_domain::ids::{IssueNumber, PrNumber, RevId};
use mintswarm_domain::time::format_utc_seconds;
use mintswarm_domain::tracker::{CheckRun, Dependency, Direction, Login, skips_keeper_check};
use mintswarm_github::{
    ClientError, Clock, FieldClient, GitHubReads, IssueQuery, IssueState, IssueSummary, Kinds,
    MAX_PAGES, Permissions, PullState, PullSummary, ReadError, Sources, Token, TokenClient,
    TokenError,
};

use crate::config::Config;
use crate::view::{Checks, ItemComponents};

/// The label every work item carries.
pub const ITEM_LABEL: &str = "mintswarm";

/// Why the board's token client takes the read-only exemption,
/// [`Sources::read_only_without_records`].
pub const NO_RECORDS: &str =
    "the board reads one configured repository and holds no project records";

/// The field holding an item's state.
pub const STATE_FIELD: &str = "msw-state";

/// The field holding an item's short title.
pub const SHORT_TITLE_FIELD: &str = "msw-short-title";

pub use mintswarm_core::item_dag::sweep::{CLOSED_PULL_PAGES, CLOSED_WINDOW_SECS};

/// How many per-item reads run at once.
pub const CONCURRENCY: usize = 8;

/// How far back the unlabelled listing for blockers looks, in seconds.
pub const RECENT_SECS: u64 = 600;

/// What a refresh reads again: everything, the items that changed since they were read, or
/// the named issue and pull request numbers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    /// Every item: the periodic full re-read.
    All,
    /// The items and pull requests whose listing `updated_at` differs from the one last read,
    /// plus these numbers: the regular poll, and a delivery that names nothing to re-read.
    Changed(BTreeSet<u64>),
    /// The items and pull requests with these numbers.
    Named(BTreeSet<u64>),
}

impl Scope {
    /// The changed items alone.
    pub fn changed() -> Self {
        Self::Changed(BTreeSet::new())
    }

    /// One scope covering both: `All` absorbs everything, `Changed` absorbs `Named`, and the
    /// numbers are unioned.
    #[must_use]
    pub fn merge(self, other: Self) -> Self {
        match (self, other) {
            (Self::All, _) | (_, Self::All) => Self::All,
            (Self::Named(mut a), Self::Named(b)) => {
                a.extend(b);
                Self::Named(a)
            }
            (Self::Changed(mut a) | Self::Named(mut a), Self::Changed(b) | Self::Named(b)) => {
                a.extend(b);
                Self::Changed(a)
            }
        }
    }

    /// Whether the scope reads again the items whose `updated_at` changed.
    pub fn reads_changed(&self) -> bool {
        !matches!(self, Self::Named(_))
    }

    /// Whether the scope covers `number`.
    pub fn covers(&self, number: u64) -> bool {
        match self {
            Self::All => true,
            Self::Changed(numbers) | Self::Named(numbers) => numbers.contains(&number),
        }
    }
}

/// The keeper's checks as the repository config's merge row names them: the keeper App slugs,
/// `tracker.actions.merge.apps`, and the keeper check names that are required,
/// `tracker.actions.merge.required_checks`. The default, empty, skips no run.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct KeeperChecks {
    /// The keeper App slugs.
    pub apps: Vec<String>,
    /// The required keeper check names.
    pub required: Vec<String>,
}

/// What the board reads from the repository config.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RepoSettings {
    /// The keeper's checks.
    pub keeper: KeeperChecks,
    /// How items' components are named.
    pub components: ItemComponents,
}

/// What the listings found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Listings {
    /// The open labelled issues and the labelled issues closed within the day, by number.
    pub issues: Vec<IssueSummary>,
    /// The open pull requests and the pull requests closed within the day.
    pub pulls: Vec<PullSummary>,
    /// How many pull requests have been merged, all time; `None` when the count failed.
    pub merged_prs: Option<u64>,
}

/// The per-item reads a refresh makes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReadPlan {
    /// The issues to read, each with its blocked-by count from the listing.
    pub issues: BTreeMap<u64, u64>,
    /// The pull requests whose reviews to read.
    pub reviews: BTreeSet<u64>,
    /// The open pull requests whose head's checks to read, each with its head commit.
    pub checks: BTreeMap<u64, String>,
    /// The open pull requests whose mergeability to read: whether they conflict with their
    /// base changes without any change to the pull request, so a poll reads every open one.
    pub mergeable: BTreeSet<u64>,
    /// Whether to list the issues updated in the last [`RECENT_SECS`].
    pub recent: bool,
}

/// One issue's per-item reads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ItemRead {
    /// Its `msw-state` value.
    pub state: Option<String>,
    /// Its `msw-short-title` value, unfiltered.
    pub short_title: Option<String>,
    /// Its parent's number.
    pub parent: Option<u64>,
    /// The issues that block it.
    pub blockers: Vec<Dependency>,
}

/// What the per-item reads found.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reads {
    /// Each read issue's values.
    pub issues: BTreeMap<u64, ItemRead>,
    /// Each read pull request's submitted reviews' states, in lower case and in order.
    pub reviews: BTreeMap<u64, Vec<String>>,
    /// Each read pull request's head commit and its checks, counted; a pull request whose read
    /// failed is left out.
    pub checks: BTreeMap<u64, (String, Checks)>,
    /// Each read pull request's `mergeable`, `None` while GitHub computes it; a pull request
    /// whose read failed is left out.
    pub mergeable: BTreeMap<u64, Option<bool>>,
    /// The issues updated in the last [`RECENT_SECS`], and whether each is open.
    pub recent: BTreeMap<u64, bool>,
}

/// Everything one refresh read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// The listings.
    pub listings: Listings,
    /// The per-item reads.
    pub reads: Reads,
}

/// Why a refresh failed. No variant carries a credential or a response body.
#[derive(Debug, thiserror::Error)]
pub enum RefreshError {
    /// The installation token could not be had.
    #[error("token: {0}")]
    Token(#[from] TokenError),
    /// A read failed.
    #[error("read: {0}")]
    Read(#[from] ReadError),
    /// A field read failed.
    #[error("field: {0}")]
    Field(#[from] FieldError),
}

impl RefreshError {
    /// The error's class, for the log.
    pub fn class(&self) -> &'static str {
        match self {
            Self::Token(_) => "token",
            Self::Read(_) => "read",
            Self::Field(_) => "field",
        }
    }
}

/// The GitHub clients of one repository, kept for the service's life.
#[derive(Debug)]
pub struct Reader {
    owner: String,
    repo: String,
    tokens: TokenClient,
    reads: GitHubReads,
    fields: FieldClient,
    permissions: Permissions,
}

/// Why the clients could not be built.
#[derive(Debug, thiserror::Error)]
pub enum ReaderError {
    /// A read client could not be built.
    #[error("cannot build a GitHub client: {0}")]
    Client(#[from] ClientError),
    /// The token client could not be built.
    #[error("cannot build the token client: {0}")]
    Token(#[from] TokenError),
}

impl Reader {
    /// The clients for `config`'s repository on the API at `api_base`, acting as its App. Its
    /// token client takes the read-only exemption, [`NO_RECORDS`]: every write is refused.
    pub fn new(config: &Config, api_base: &str, clock: Clock) -> Result<Self, ReaderError> {
        let tokens = TokenClient::with_app_key(
            api_base,
            config.app_id,
            config.app_key.clone(),
            clock,
            Sources::read_only_without_records(NO_RECORDS),
        )?;
        let reads = GitHubReads::new(
            api_base,
            &config.owner,
            &config.repo,
            Kinds::labels([]),
            Vec::new(),
            Login(String::new()),
        )?;
        let fields = FieldClient::new(api_base, &config.owner, &config.repo)?;
        Ok(Self {
            owner: config.owner.clone(),
            repo: config.repo.clone(),
            tokens,
            reads,
            fields,
            permissions: Permissions::read(["contents", "issues", "pull_requests", "metadata"]),
        })
    }

    /// A read-only installation token, cached while it is fresh.
    pub async fn token(&self) -> Result<Token, RefreshError> {
        Ok(self
            .tokens
            .token(&self.owner, &self.repo, &self.permissions)
            .await?)
    }

    /// The merge row, component labels and component names of `.mintswarm/config.yaml` at the
    /// head of the repository's default branch, as [`RepoSettings`].
    pub async fn repo_settings(&self, token: &Token) -> Result<RepoSettings, LoadTrustError> {
        let repo = self.reads.repo_reads(token);
        let branch = repo.default_branch().await.map_err(LoadTrustError::Read)?;
        let settings = load_admission(&repo, &branch).await?;
        let merge = settings
            .actions
            .for_repository(&format!("{}/{}", self.owner, self.repo))
            .get(Action::Merge);
        let keeper = KeeperChecks {
            apps: merge.apps.clone(),
            required: merge.required_checks.clone(),
        };
        Ok(RepoSettings {
            keeper,
            components: ItemComponents {
                labels: settings.components,
                names: settings.component_names,
            },
        })
    }

    /// The four listings at `now`.
    pub async fn list(&self, token: &Token, now: u64) -> Result<Listings, RefreshError> {
        let open = self
            .reads
            .list_issue_summaries(token, &labelled(IssueState::Open, None))
            .await?;
        let since = now.saturating_sub(CLOSED_WINDOW_SECS) / 3600 * 3600;
        let recent = self
            .reads
            .list_issue_summaries(
                token,
                &labelled(IssueState::All, Some(format_utc_seconds(since))),
            )
            .await?;
        let mut issues = BTreeMap::new();
        for issue in recent {
            if !issue.open && closed_within(issue.closed_at.as_deref(), now) {
                issues.insert(issue.number.0, issue);
            }
        }
        for issue in open {
            issues.insert(issue.number.0, issue);
        }

        let mut pulls = self
            .reads
            .list_pulls(token, PullState::Open, MAX_PAGES)
            .await?;
        pulls.extend(
            self.reads
                .list_pulls(token, PullState::Closed, CLOSED_PULL_PAGES)
                .await?
                .into_iter()
                .filter(|pull| closed_within(pull.closed_at.as_deref(), now)),
        );
        // The count is for display only: when it fails, the board keeps the last one.
        let merged_prs = match self.reads.count_merged_pulls(token).await {
            Ok(count) => Some(count),
            Err(error) => {
                tracing::warn!(%error, "the merged pull request count failed");
                None
            }
        };
        Ok(Listings {
            issues: issues.into_values().collect(),
            pulls,
            merged_prs,
        })
    }

    /// The reads `plan` names, at `now`, counting checks without the runs `keeper` skips.
    pub async fn read(
        &self,
        token: &Token,
        plan: &ReadPlan,
        keeper: &KeeperChecks,
        now: u64,
    ) -> Result<Reads, RefreshError> {
        let pass = self.fields.pass(token);
        let pass = &pass;
        let mut reads = Reads::default();
        let wanted = plan
            .issues
            .iter()
            .map(|(&n, &b)| (n, b))
            .collect::<Vec<_>>();
        let issues = stream::iter(wanted.into_iter().map(|(number, blocked_by)| async move {
            let issue = IssueNumber(number);
            let state = pass.read_named(issue.clone(), STATE_FIELD).await?;
            let short_title = pass.read_named(issue.clone(), SHORT_TITLE_FIELD).await?;
            let parent = self
                .reads
                .read_parent(token, issue.clone())
                .await?
                .map(|parent| parent.number.0);
            let blockers = if blocked_by > 0 {
                self.reads
                    .read_dependencies(token, issue, Direction::BlockedBy)
                    .await?
            } else {
                Vec::new()
            };
            Ok::<_, RefreshError>((
                number,
                ItemRead {
                    state,
                    short_title,
                    parent,
                    blockers,
                },
            ))
        }))
        .buffer_unordered(CONCURRENCY)
        .collect::<Vec<_>>()
        .await;
        for read in issues {
            let (number, read) = read?;
            reads.issues.insert(number, read);
        }
        let pulls = plan.reviews.iter().copied().collect::<Vec<_>>();
        let reviews = stream::iter(pulls.into_iter().map(|number| async move {
            let outcomes = self
                .reads
                .read_reviews(token, PrNumber(number))
                .await?
                .into_iter()
                .filter(|review| review.state != "PENDING")
                .map(|review| review.state.to_ascii_lowercase())
                .collect::<Vec<_>>();
            Ok::<_, RefreshError>((number, outcomes))
        }))
        .buffer_unordered(CONCURRENCY)
        .collect::<Vec<_>>()
        .await;
        for review in reviews {
            let (number, outcomes) = review?;
            reads.reviews.insert(number, outcomes);
        }
        let heads = plan
            .checks
            .iter()
            .map(|(&number, sha)| (number, sha.clone()))
            .collect::<Vec<_>>();
        let checks = stream::iter(heads.into_iter().map(|(number, sha)| async move {
            let runs = self.reads.read_check_runs(token, &RevId(sha.clone())).await;
            (number, sha, runs)
        }))
        .buffer_unordered(CONCURRENCY)
        .collect::<Vec<_>>()
        .await;
        let pulls = plan.mergeable.iter().copied().collect::<Vec<_>>();
        let details = stream::iter(pulls.into_iter().map(|number| async move {
            (number, self.reads.read_pull(token, PrNumber(number)).await)
        }))
        .buffer_unordered(CONCURRENCY)
        .collect::<Vec<_>>()
        .await;
        for (number, detail) in details {
            // Shown, never acted on: a failed read keeps the last answer.
            match detail {
                Ok(detail) => {
                    reads.mergeable.insert(number, detail.mergeable);
                }
                Err(error) => {
                    tracing::warn!(pr = number, %error, "the pull request read failed");
                }
            }
        }
        for (number, sha, runs) in checks {
            // Checks are shown, never acted on: a failed read leaves the last count in place.
            match runs {
                Ok(runs) => {
                    reads
                        .checks
                        .insert(number, (sha, count_checks(&runs, keeper)));
                }
                Err(error) => {
                    tracing::warn!(pr = number, %error, "the checks read failed");
                }
            }
        }
        if plan.recent {
            let query = IssueQuery {
                state: IssueState::All,
                since: Some(format_utc_seconds(now.saturating_sub(RECENT_SECS))),
                labels: Vec::new(),
                creator: None,
            };
            for issue in self.reads.list_issue_summaries(token, &query).await? {
                reads.recent.insert(issue.number.0, issue.open);
            }
        }
        Ok(reads)
    }
}

fn labelled(state: IssueState, since: Option<String>) -> IssueQuery {
    IssueQuery {
        state,
        since,
        labels: vec![ITEM_LABEL.to_owned()],
        creator: None,
    }
}

/// `runs`, the latest check run of each name on a head, counted, without the runs
/// [`skips_keeper_check`] skips by `keeper`: keeper runs whose name is not required count in
/// none of the three numbers.
pub fn count_checks(runs: &[CheckRun], keeper: &KeeperChecks) -> Checks {
    let counted = runs.iter().filter(|run| {
        !skips_keeper_check(
            run.app.as_deref(),
            &run.name,
            &keeper.apps,
            &keeper.required,
        )
    });
    let completed = counted.clone().filter(|run| run.status == "completed");
    Checks {
        total: counted.count() as u64,
        completed: completed.clone().count() as u64,
        failed: completed
            .filter(|run| {
                matches!(
                    run.conclusion.as_deref(),
                    Some(
                        "failure"
                            | "timed_out"
                            | "cancelled"
                            | "action_required"
                            | "startup_failure"
                    )
                )
            })
            .count() as u64,
    }
}

/// Whether `closed_at` is at most [`CLOSED_WINDOW_SECS`] before `now`.
pub fn closed_within(closed_at: Option<&str>, now: u64) -> bool {
    closed_at
        .and_then(parse_utc)
        .is_some_and(|closed| now.saturating_sub(closed) <= CLOSED_WINDOW_SECS)
}

/// `YYYY-MM-DDTHH:MM:SSZ` as seconds after the epoch.
pub fn parse_utc(text: &str) -> Option<u64> {
    let b = text.as_bytes();
    let shape = b.len() == 20
        && b[4] == b'-'
        && b[7] == b'-'
        && b[10] == b'T'
        && b[13] == b':'
        && b[16] == b':'
        && b[19] == b'Z';
    if !shape {
        return None;
    }
    let number = |from: usize, to: usize| -> Option<u64> {
        let digits = text.get(from..to)?;
        digits
            .bytes()
            .all(|c| c.is_ascii_digit())
            .then(|| digits.parse().ok())
            .flatten()
    };
    let (year, month, day) = (number(0, 4)?, number(5, 7)?, number(8, 10)?);
    let (hour, minute, second) = (number(11, 13)?, number(14, 16)?, number(17, 19)?);
    if year < 1970 || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }
    if hour > 23 || minute > 59 || second > 60 {
        return None;
    }
    // Howard Hinnant's days_from_civil, for years from 1970.
    let shifted = if month <= 2 { year - 1 } else { year };
    let era = shifted / 400;
    let year_of_era = shifted - era * 400;
    let month_index = if month > 2 { month - 3 } else { month + 9 };
    let day_of_year = (153 * month_index + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    let days = (era * 146_097 + day_of_era).checked_sub(719_468)?;
    Some(days * 86_400 + hour * 3600 + minute * 60 + second)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_reader_is_read_only_and_refuses_issues_write_before_any_request() {
        let config = Config {
            owner: "acme".to_owned(),
            repo: "widgets".to_owned(),
            app_id: 1,
            app_key: mintswarm_github::SecretBytes::new(b"never parsed".to_vec()),
            webhook_secret: None,
            listen: "127.0.0.1:0".parse().expect("an address"),
            poll_secs: 1,
            full_secs: 1,
        };
        // Nothing listens on the API, so a request would end as `Exhausted`.
        let reader =
            Reader::new(&config, "http://127.0.0.1:9", Clock::system()).expect("the reader builds");
        let error = reader
            .tokens
            .token("acme", "widgets", &Permissions::write(["issues"]))
            .await
            .expect_err("issues write is refused");
        assert!(
            matches!(&error, TokenError::ReadOnly { name, reason }
                if name == "issues" && *reason == NO_RECORDS),
            "{error:?}"
        );
    }

    #[test]
    fn times_round_trip() {
        for secs in [0, 1_800_000_000, 1_700_000_000 + 86_399, 951_782_400] {
            assert_eq!(parse_utc(&format_utc_seconds(secs)), Some(secs));
        }
        assert_eq!(parse_utc("2027-01-15T08:00:00"), None);
        assert_eq!(parse_utc("2027-13-15T08:00:00Z"), None);
        assert_eq!(parse_utc("1969-12-31T23:59:59Z"), None);
    }

    #[test]
    fn closed_within_the_day() {
        let now = 1_800_000_000;
        let at = |ago: u64| format_utc_seconds(now - ago);
        assert!(closed_within(Some(&at(23 * 3600)), now));
        assert!(closed_within(Some(&at(86_400)), now));
        assert!(!closed_within(Some(&at(25 * 3600)), now));
        assert!(!closed_within(None, now));
    }

    #[test]
    fn scopes_merge() {
        let named = |numbers: &[u64]| Scope::Named(numbers.iter().copied().collect());
        assert_eq!(named(&[1]).merge(named(&[2, 3])), named(&[1, 2, 3]));
        assert_eq!(named(&[1]).merge(Scope::All), Scope::All);
        assert_eq!(Scope::All.merge(named(&[1])), Scope::All);
        assert!(Scope::All.covers(5));
        assert_eq!(
            named(&[1]).merge(Scope::Changed([2].into())),
            Scope::Changed([1, 2].into())
        );
        assert_eq!(Scope::changed().merge(Scope::All), Scope::All);
        assert!(Scope::Changed([4].into()).covers(4));
        assert!(!Scope::changed().covers(4));
        assert!(Scope::changed().reads_changed() && Scope::All.reads_changed());
        assert!(!named(&[1]).reads_changed());
        assert!(!named(&[1]).covers(5));
    }

    fn run(name: &str, app: &str, status: &str, conclusion: Option<&str>) -> CheckRun {
        CheckRun {
            id: 1,
            name: name.to_owned(),
            status: status.to_owned(),
            conclusion: conclusion.map(str::to_owned),
            app: Some(app.to_owned()),
            suite: None,
        }
    }

    fn keeper() -> KeeperChecks {
        KeeperChecks {
            apps: vec!["mintswarm-dev-keeper".to_owned()],
            required: vec!["mintswarm/cla".to_owned()],
        }
    }

    fn counts(total: u64, completed: u64, failed: u64) -> Checks {
        Checks {
            total,
            completed,
            failed,
        }
    }

    #[test]
    fn keeper_runs_outside_the_required_list_are_not_counted() {
        let runs = [
            run("build", "github-actions", "completed", Some("success")),
            run(
                "mintswarm/review",
                "mintswarm-dev-keeper",
                "completed",
                Some("failure"),
            ),
            run(
                "mintswarm/gates",
                "mintswarm-dev-keeper",
                "in_progress",
                None,
            ),
        ];
        assert_eq!(count_checks(&runs, &keeper()), counts(1, 1, 0));
    }

    #[test]
    fn a_required_keeper_run_counts() {
        let runs = [run(
            "mintswarm/cla",
            "mintswarm-dev-keeper",
            "completed",
            Some("failure"),
        )];
        assert_eq!(count_checks(&runs, &keeper()), counts(1, 1, 1));
    }

    #[test]
    fn other_apps_runs_are_unchanged() {
        let runs = [run(
            "mintswarm/review",
            "github-actions",
            "completed",
            Some("failure"),
        )];
        assert_eq!(count_checks(&runs, &keeper()), counts(1, 1, 1));
    }

    #[test]
    fn empty_lists_skip_nothing() {
        let runs = [
            run(
                "mintswarm/review",
                "mintswarm-dev-keeper",
                "completed",
                Some("failure"),
            ),
            run(
                "mintswarm/gates",
                "mintswarm-dev-keeper",
                "in_progress",
                None,
            ),
        ];
        assert_eq!(
            count_checks(&runs, &KeeperChecks::default()),
            counts(2, 1, 1)
        );
    }
}
