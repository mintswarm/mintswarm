//! GitHub access as the App whose configuration or token its caller passes: the bee for the
//! runner, the keeper for the control plane. It acts with an RS256 App JWT and installation
//! tokens narrowed to one repository and the permissions each use asks for, each at read or
//! write level.
//! The App's private key is read from the key store its configuration names, for each JWT, and
//! dropped after signing; or [`TokenClient::with_app_key`] holds it in memory as
//! [`SecretBytes`], with the App id as the JWT's issuer. [`BotIdentity`] resolves the bee's bot
//! login and noreply e-mail from its role config, without its key or a token. [`EnvoyConfig`] is
//! the envoy's key-less role config, which the device flow's client id comes from.
//! [`convert_manifest`] converts a manifest flow's code into the created App's identifiers,
//! secrets, permissions and events, once and with no credential; [`public_app`] tells whether a
//! public App holds a slug, [`authenticated_app`] reads an App's own record under a JWT its
//! client id issues, and [`set_webhook_secret`] sets only its webhook secret, each once.
//! [`read_hook_config`] and [`update_hook_config`] read and change an App's own webhook
//! configuration with its JWT, once each, with no retry. [`app_creation`] is the one model of
//! the manifest flow's creation steps: each step's report, done, waiting or failed, with its
//! reason, what exists on GitHub and here, and the next safe action, in the same words for every
//! tool that creates or recovers an App. [`FieldClient`]
//! and [`GitHubFieldCatalogue`] read and write a role's issue field or labels with a token their
//! caller passes in, and [`FieldPass::read_named`] reads any field's raw value by its name.
//! [`IssueFieldWrites`] creates an organisation's issue fields and adds options to them with the
//! operator's token or a person's user token.
//!
//! [`GitHubReads`] is the read-only view of one repository, design §9 "Reads and writes":
//! issues with their comments since a cursor, an issue's parent and its sub-issue links, a
//! login's role on the repository as a [`RepoRole`](mintswarm_domain::tracker::RepoRole), the
//! issues that block an issue or that it blocks, a listing of issues since a time with GitHub's
//! clock at its first reply, issue artifacts, and pull requests with their reviews, review
//! comments, review threads (a read-only GraphQL query), requested reviewers and changed files,
//! the files a comparison of a branch with a commit changes as [`FilePatch`]es with their patches,
//! how a commit stands to a branch or commit as a [`Comparison`], and the check runs, check suites and statuses on a commit, paged, revalidated with ETags and
//! paused by `retry-after`. The raw-reply reads give an issue's parent, the issue, one page of
//! its comments, a login's permission and the body's `lastEditedAt` (a read-only GraphQL query)
//! as the JSON GitHub sent, for a caller that saves them. [`GitHubReads::list_issue_summaries`] and
//! [`GitHubReads::list_pulls`] list issues and pull requests as [`IssueSummary`] and
//! [`PullSummary`], which carry no title, body or login, and [`GitHubReads::list_pulls_into`]
//! those into one base branch. [`GitHubReads::read_timed_check_runs`] reads every check run on a
//! commit as a [`TimedCheckRun`], with its App's id and slug and when it completed.
//! [`GitHubReads::list_issue_blockers`] reads the blockers of the open issues that carry a
//! label, with who set that label, a hundred issues a page (a read-only GraphQL query), and
//! [`GitHubReads::read_label_setters`] who set the labels of one issue, from its label events.
//! [`GitHubReads::read_issue_text`] reads an issue's title, body and labels with the label events,
//! title changes and body edits that say who made them what they are, in the same query.
//! [`comment_mark`] tells steers and notes from other comments. For the tracker corpus, [`GitHubReads::list_corpus_items`] lists issues
//! and pull requests since a time, [`GitHubReads::list_corpus_comments`] the repository's
//! comments since a time, both on every page and outside the ETag cache, and
//! [`GitHubReads::read_corpus_item`] one item with its comments, as [`CorpusItem`] and
//! [`CorpusComment`] with each author's `author_association`, the milestone and `merged_at`.
//! [`GitHubRepoReads`] reads a branch's head, the default branch's name, a file's bytes or text
//! and the CODEOWNERS file in force at a commit through the same GET path, so the plane needs no
//! clone, and the history the accepted-state recompute walks: a branch head that tells a missing
//! branch apart, a commit's parents, tree and changed paths as a [`CommitChange`], and a
//! comparison's status, total and merge base as a [`CommitRange`] with its listed commits as
//! [`RangeCommit`]s.
//!
//! [`MergeClient`] squash-merges a pull request pinned to a head sha with a token its caller
//! passes in; its PUT is never sent again after an attempt that may have landed, and GitHub's
//! refusals come back as [`MergeError`] classes.
//!
//! [`StatusClient`] reads an issue's status name and sets it by name through GraphQL, querying
//! the repository's statuses once per [`StatusPass`]; a GraphQL reply with `errors` is a failure,
//! and one with a `RATE_LIMITED` error a rate limit. [`CommentClient`] posts keyed comments, notes
//! among them, once each: a create whose attempt may have landed is answered by a probe for the
//! comment's key line, whatever its mark, and [`ContentLimiter`] budgets every
//! [`CommentClient::post_keyed`]. [`IssueWrites`] reacts `+1` to a comment, edits a comment,
//! creates an artifact, updates one, publishes one by name with
//! [`IssueWrites::create_or_update_artifact`] (update the one artifact with the name, or create
//! it), creates an issue with its labels and optional type once, probing its creator's listing with
//! [`IssueWrites::create_issue`], reads an issue back as a create answers with
//! [`IssueWrites::read_issue`], adds and removes an issue's assignees, and adds a blocker or a
//! sub-issue to an issue,
//! answering a link already there as [`LinkWrite::Present`] and never reparenting a sub-issue,
//! each attempt budgeted by the same limiter. An
//! artifact name that is blank or holds a colon or a comma is [`WriteError::InvalidName`] before
//! any request, two artifacts with one name are [`WriteError::DuplicateName`] with nothing
//! written, and a 403 that is not a rate limit is [`WriteError::Refused`]. [`IssueFiling`] files
//! an issue once for an idempotency key over those writes and [`FieldClient`]: it finds an issue
//! that already carries the key, retries a create of unknown outcome only when none does, and
//! checks the type, labels, milestone, field values and close GitHub keeps.
//!
//! [`LabelWrites`] adds labels to an issue or a pull request and removes one, with a token its
//! caller passes per call, and returns the item's label names as GitHub answers, with no event
//! id. [`ReviewWrites`] submits a review pinned to a commit, with its [`LineComment`]s, with a
//! token its caller passes per call, once: an attempt that may have landed is answered by a probe of the pull request's
//! reviews, and the review GitHub made is returned with its id.
//!
//! [`PullStateWrites`] closes and reopens a pull request, a reopen GitHub refuses coming back as
//! [`ReopenOutcome::Refused`]. [`WorkflowRuns`] lists a head commit's workflow runs that wait for
//! approval as [`WaitingRun`]s and approves one. [`ReviewWrites::dismiss`] dismisses a review with
//! a message. An approval or a dismissal whose repeat GitHub refuses after an attempt that may
//! have landed reads the run or the review once to tell whether it is done.
//!
//! For a pull request's licence check, six clients each declare their own `permissions()`.
//! [`PullRequestReads`] reads the pull request as
//! [`PullRequestData`](mintswarm_domain::data_kinds::PullRequestData), and its comments, with
//! their edit histories, as [`PrComment`](mintswarm_domain::cla::PrComment)s.
//! [`PullCommitReads`] reads a pull request's commits, up to GitHub's [`MAX_PR_COMMITS`], with
//! each author's and committer's account, name and e-mail, the whole message and the
//! verification flag, and says when GitHub's list was cut. [`LabelEventReads`] reads its
//! timeline's `labeled` and `unlabeled` events in order, with their actor and App. Beside it,
//! [`GitHubReads::read_label_history`] reads an issue's changes of the labels of one pattern, and
//! [`GitHubReads::read_field_history`] its changes of one single-select issue field (a read-only
//! GraphQL query), each as [`FieldChange`](mintswarm_domain::field::FieldChange)s in timeline
//! order, and [`GitHubReads::read_review_timeline`] reads a pull request's review requests,
//! reviews and dismissals as
//! [`ReviewTimelineEvent`](mintswarm_domain::tracker::ReviewTimelineEvent)s, in timeline order
//! too. For the ownership rule (R20), [`GitHubReads::read_commit_pulls`] lists a commit's pull
//! requests as [`CommitPull`]s, [`GitHubReads::read_review_states`] reads a pull request's reviews
//! and dismissals with their ids and times, and [`GitHubReads::read_merged_change`] reads the
//! merged pull request a commit came from, with its opener, its merger and its reviews at the
//! merge, as a [`MergedChange`](mintswarm_domain::auth::MergedChange).
//! [`GitHubMergeReads`] answers [`MergeReads`](mintswarm_domain::hosting::MergeReads) for one
//! repository, the merge commit of a merged pull request and whether one commit descends from
//! another, with a token of its own or with no credential at all.
//! [`EditHistoryReads`] reads the edit history of its body or of a comment on it through
//! read-only GraphQL queries, as
//! [`EditHistory`](mintswarm_domain::cla::EditHistory): each edit's editor and time, whether the
//! history is complete, and the last editor, last edit time and creation time.
//! [`GitHubReads::read_team_members`] reads every member of a team of the repository's owner,
//! bots included, in the host's order, with [`GitHubReads::team_permissions`].
//! For the project probe, [`GitHubReads::read_has_issues`] reads whether the repository has
//! issues enabled, [`GitHubReads::read_issues_readable`] whether its issues can be listed, as
//! [`IssuesReadable`], and [`GitHubReads::read_issue_types`] and [`GitHubReads::read_labels`]
//! the names of its owner's issue types and of its labels, with
//! [`GitHubReads::project_permissions`] and [`GitHubReads::issue_type_permissions`].
//! [`GitHubReads::read_fork_facts`] reads a repository's parent, whether its issues are on and
//! the token owner's role on it as [`ForkFacts`], for setup's fork onboarding.
//! [`MembershipReads`] tells a member of the repository's owner from an external login, never
//! external for a bot, with the permissions its owner's kind needs. [`CheckRunWrites`] creates a
//! check run by name on a head commit with a [`CheckRunContent`], or updates the one the same App
//! made, writing nothing when it already holds the content, and sends its annotations in batches
//! that resume from the run's annotation count. A content may set the run's buttons from the
//! closed table [`CHECK_RUN_ACTIONS`]; one that does is always written, since GitHub does not
//! return a run's actions to compare.
//!
//! For the memory store's setup, three clients each declare what they need. [`GitDataWrites`]
//! reads a branch's commit, with an absent branch as `None`, and creates an orphan branch: a
//! commit with no parents on the [`EMPTY_TREE`], then its ref, probed by reading the ref back.
//! [`RulesetClient`] lists the repository's rulesets, reads one by id as a [`Ruleset`] that it
//! also creates, probed by reading back an equal ruleset of the name, and reads the
//! [`BranchRule`]s that apply to a branch with the id of the ruleset each comes from.
//! [`UserInstallationReads`] lists, with a person's user token, the installations it reaches as
//! [`UserInstallation`]s with each App's id and granted permissions, and each one's
//! repositories. For the keeper, [`GitDataWrites`] also reads a release tag, peeling an annotated
//! one to its commit, and creates an annotated release tag: the tag object, then its ref, probed
//! by reading the ref back.
//!
//! [`RepoAdmin`], [`OrgAdmin`] and [`SettingsWrites`] declare the permissions of repository
//! administration, organisation administration and the keeper's settings-branch write (R12).
//! The admin clients make the admin calls with a token their caller passes in, each but
//! [`IssueFieldWrites`] budgeted by a [`ContentLimiter`] and given the token per call:
//! [`BranchProtectionWrites`] sets a branch's whole protection with `PUT
//! /repos/{owner}/{repo}/branches/{branch}/protection`, always sending the four keys GitHub
//! requires; [`RulesetClient::create`] creates a ruleset; [`RepositorySettingsWrites`] sets the
//! repository settings it is given with `PATCH /repos/{owner}/{repo}`; [`IssueTypeWrites`]
//! creates an organisation's issue type with `POST /orgs/{org}/issue-types`, probed by listing
//! the types; and [`IssueFieldWrites::create_field`] creates an organisation's issue field, with
//! no content budget and the token [`IssueFieldWrites`] was built with. The
//! first three ask for [`RepoAdmin`]'s set, the last two for [`OrgAdmin`]'s.
//! [`plane_installation_permissions`] is the union of
//! the permissions of every client the plane's installation tokens serve, and
//! [`TokenClient::with_limit`] limits a client to it. [`TokenClient::installation_permissions`]
//! reads the permissions the App's installation on a repository was granted, as a
//! [`RepoInstallation`].
//!
//! [`GitHubReads::read_assignees`] and [`GitHubReads::read_assigned_events`] read an issue's
//! assignees and its [`AssignedEvent`]s, and [`releasable`] names the assignments the plane's own
//! logins, or the App one of them acts as, made, keeping those a person made.
//!
//! [`status_page`] reads GitHub's public status page, which is not its API: one GET with no token
//! and no retry, giving the status of each GitHub component the plane depends on.
//!
//! [`UserTokenClient`] holds the envoy's user tokens' calls: it starts and polls GitHub's device
//! flow with the client id alone, exchanges an authorisation code with the client secret,
//! refreshes a pair, reads the token's person with `GET /user` and their own membership of an
//! organisation, and revokes the envoy's grant. It returns tokens to its caller as
//! [`UserTokens`] and stores them nowhere.
//!
//! [`verify`] checks a webhook delivery's `X-Hub-Signature-256` against the [`WebhookSecret`]
//! in constant time, giving a [`Verdict`]; the `signature` module holds the check.
//!
//! Every request to GitHub's API goes through one retry layer: a transient failure is retried
//! within a [`RetryPolicy`], with bounded, jittered backoff and the waits a rate limit names, and
//! a call whose retries run out ends in [`Exhausted`]. The exceptions are
//! [`UserTokenClient`]'s grant revocation, sent once with the App's client credentials, since
//! a single-use credential must not be sent again, and the host commands' one-shot calls,
//! [`convert_manifest`], [`public_app`], [`authenticated_app`], [`set_webhook_secret`],
//! [`read_hook_config`] and [`update_hook_config`].
//!
//! A [`Meter`] counts the requests of the work run in its scope and keeps the quota GitHub says is
//! left, per resource, as [`Metered`].
//!
//! [`observe`] holds the request observer, called once per attempt by the retry layer and once
//! per status-page read with the request's operation class, outcome and elapsed time, and on a
//! rate limit the limit's resource; `serve` installs one over the plane's totals.
//!
//! `test_fixtures`, behind the `test-fixtures` feature: the recorded and hand-written GitHub
//! replies under `tests/fixtures/` that other crates' tests replay, the scripted responder
//! that serves them, and a stateful fake GitHub over a local bare repository that serves the
//! memory chain's REST calls, the device flow and git.

mod admin;
pub mod app_creation;
mod app_hook;
mod app_manifest;
mod assignees;
mod branch_protection;
mod catalogue;
mod check_runs;
mod comments;
mod config;
mod corpus_reads;
mod edit_history;
mod envoy;
mod etag;
mod field_history;
mod fields;
mod filing;
mod git_data;
mod identity;
mod installations;
mod issue_blockers;
mod issue_field_writes;
mod issue_text;
mod issue_types;
mod jwt;
mod key_store;
mod label_events;
mod label_setters;
mod labels;
mod limit;
mod membership;
mod merge_reads;
mod merged_change;
mod merges;
mod meter;
pub mod observe;
mod project_reads;
mod pull_commits;
mod pull_request;
mod pull_state;
mod pull_writes;
mod pulls;
mod reads;
mod repo;
mod repository_settings;
mod rest;
mod retry;
mod review_timeline;
mod reviews;
mod rulesets;
mod secret;
mod signature;
mod status;
pub mod status_page;
mod teams;
#[cfg(feature = "test-fixtures")]
pub mod test_fixtures;
mod token;
mod user_token;
mod workflow_runs;
mod writes;

pub use admin::{OrgAdmin, RepoAdmin, SettingsWrites};
pub use app_hook::{
    HOOK_CONFIG_READ, HOOK_CONFIG_UPDATE, HookConfig, HookConfigError, read_hook_config,
    update_hook_config,
};
pub use app_manifest::{
    APP_ENDPOINT, AppCallError, AppOwner, AppPermissions, AuthenticatedApp, CONVERSION_ENDPOINT,
    ConversionError, ConvertedApp, Grants, ManifestCode, PUBLIC_APP_ENDPOINT, PublicApp,
    authenticated_app, convert_manifest, public_app, set_webhook_secret,
};
pub use assignees::{AssignedEvent, releasable};
pub use branch_protection::{
    BranchProtection, BranchProtectionError, BranchProtectionWrites, ProtectionCheck,
    PushRestrictions, RequiredChecks, RequiredReviews,
};
pub use catalogue::GitHubFieldCatalogue;
pub use check_runs::{
    ANNOTATION_BATCH, Annotation, AnnotationLevel, CHECK_RUN_ACTIONS, CheckRunAction,
    CheckRunContent, CheckRunError, CheckRunOutcome, CheckRunState, CheckRunWrite, CheckRunWrites,
    MAX_ACTION_DESCRIPTION_CHARS, MAX_ACTION_IDENTIFIER_CHARS, MAX_ACTION_LABEL_CHARS,
    MAX_CHECK_RUN_ACTIONS, MAX_SUMMARY_CHARS,
};
pub use comments::{CommentClient, CommentError, PROBE_MARGIN, normalised_body};
pub use config::{AppConfig, ConfigError, KeyStore};
pub use corpus_reads::{
    CorpusComment, CorpusCommentList, CorpusItem, CorpusItemList, CorpusItemRead, CorpusPage,
    CorpusPull, corpus_comments_of,
};
pub use edit_history::EditHistoryReads;
pub use envoy::{ENVOY_CONFIG_VAR, EnvoyConfig, EnvoyConfigError};
pub use fields::{FieldClient, FieldPass, FieldRefusal};
pub use filing::{
    Closed, FieldIds, Filed, Filing, FilingError, IssueFiling, Outcome, ResolveFuture,
};
pub use git_data::{EMPTY_TREE, GitDataError, GitDataWrites};
pub use identity::{BEE_CONFIG_VAR, BotIdentity, BotIdentityError, valid_slug};
pub use installations::{UserInstallation, UserInstallationReads};
pub use issue_blockers::{
    BLOCKERS_PER_ISSUE, IssueBlockers, IssueFilter, LABEL_EVENTS_PER_ISSUE, OpenIssues,
};
pub use issue_field_writes::{
    FieldCreated, IssueField, IssueFieldWriteError, IssueFieldWrites, Written,
};
pub use issue_types::{IssueTypeCreate, IssueTypeMade, IssueTypeWrites};
pub use jwt::{JWT_BACKDATE_SECS, JWT_LIFETIME_SECS, JwtError, app_id_jwt, app_jwt};
pub use key_store::{DEFAULT_TIMEOUT, KeyStoreEnv, KeyStoreError, Tools, read_key};
pub use label_events::LabelEventReads;
pub use labels::LabelWrites;
pub use limit::{CONTENT_PER_HOUR, CONTENT_PER_MINUTE, ContentLimiter};
pub use membership::{Membership, MembershipReads};
pub use merge_reads::GitHubMergeReads;
pub use merged_change::CommitPull;
pub use merges::{MergeClient, MergeError};
pub use meter::{CORE_RESOURCE, GRAPHQL_RESOURCE, Meter, Metered, Quota};
pub use mintswarm_domain::retry::{Exhausted, Failure, RetryPolicy};
pub use mintswarm_domain::tracker::{KindSource, Kinds};
pub use project_reads::{ForkFacts, IssuesReadable};
pub use pull_commits::{MAX_PR_COMMITS, PullCommitReads, PullCommits};
pub use pull_request::PullRequestReads;
pub use pull_state::{PullStateWrites, ReopenOutcome};
pub use pull_writes::{OpenedPull, PullWriteError, PullWrites};
pub use pulls::{CompareStatus, Comparison, FilePatch, PullState, PullSummary, TimedCheckRun};
pub use reads::{
    GitHubReads, IssueDetails, IssueList, IssueQuery, IssueState, IssueSummary, MAX_PAGES,
    NOTE_MARKER, PER_PAGE, ReadError, STEER_MARKER, comment_mark,
};
pub use repo::{
    CommitChange, CommitRange, GitHubRepoReads, RangeCommit, is_commit_id, is_readable_path,
};
pub use repository_settings::{RepositorySettings, RepositorySettingsWrites};
pub use rest::ClientError;
pub use retry::SECONDARY_LIMIT_WAIT;
pub use reviews::{DiffSide, LineComment, ReviewEvent, ReviewWrites};
pub use rulesets::{
    ActorType, BranchRule, BypassActor, BypassMode, Conditions, Enforcement, PullRequestRule,
    RefNameCondition, RequiredStatusChecksRule, Rule, Ruleset, RulesetClient, RulesetError,
    RulesetRead, RulesetSummary, RulesetTarget, StatusCheck,
};
pub use secret::{SecretBytes, Token};
pub use signature::{Verdict, WebhookSecret, parse_signature, verify};
pub use status::{StatusClient, StatusError, StatusPass};
pub use token::{
    Access, CONNECT_TIMEOUT, Clock, GITHUB_API, Permissions, PermissionsError, REFRESH_MARGIN_SECS,
    REQUEST_TIMEOUT, RepoInstallation, SourceRepository, Sources, TokenClient, TokenError,
    Workflows, plane_installation_permissions,
};
pub use user_token::{
    DeviceAuthorisation, DevicePoll, GITHUB_WEB, GitHubUser, GrantRevocation, NEVER_EXPIRES,
    OwnMembership, PollSleep, REFRESH_TIMEOUT, UserTokenClient, UserTokenError, UserTokens,
};
pub use workflow_runs::{WaitingRun, WorkflowRuns};
pub use writes::{
    ClosedIssue, CreatedIssue, EditedIssue, IssueClose, IssueWrites, LISTING_WAITS, LinkWrite,
    NewIssue, RecentIssue, WriteError,
};
