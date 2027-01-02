//! The recorded and hand-written GitHub replies under `tests/fixtures/`, the scripted responder
//! that serves them, and the fake GitHub, for other crates' tests, behind the `test-fixtures`
//! feature. Each reply submodule mirrors one fixture directory, and each constant embeds the file
//! it is named after. [`responder`] is the github tests' own `tests/support/responder.rs`, and
//! [`fake_github`] their `tests/support/fake_github/`.

#[path = "../tests/support/fake_github/mod.rs"]
pub mod fake_github;
#[path = "../tests/support/responder.rs"]
pub mod responder;

/// Replies to writes, under `tests/fixtures/writes/`.
pub mod writes {
    /// A `+1` reaction created on a comment.
    pub const REACTION: &str = include_str!("../tests/fixtures/writes/reaction.json");
    /// A comment after an edit.
    pub const COMMENT_EDITED: &str = include_str!("../tests/fixtures/writes/comment-edited.json");
    /// An issue artifact as created.
    pub const ARTIFACT_CREATED: &str =
        include_str!("../tests/fixtures/writes/artifact-created.json");
    /// An issue artifact after an update.
    pub const ARTIFACT_UPDATED: &str =
        include_str!("../tests/fixtures/writes/artifact-updated.json");
    /// A 403 refusal that is not a rate limit.
    pub const REFUSED: &str = include_str!("../tests/fixtures/writes/refused.json");
}

/// Replies to reads, under `tests/fixtures/reads/`.
pub mod reads {
    /// A login's permission on the repository.
    pub const PERMISSION: &str = include_str!("../tests/fixtures/reads/permission.json");
    /// A login with no permission on the repository.
    pub const PERMISSION_NONE: &str = include_str!("../tests/fixtures/reads/permission-none.json");
    /// An issue without a parent.
    pub const PARENT_NONE: &str = include_str!("../tests/fixtures/reads/parent-none.json");
    /// One issue artifact.
    pub const ARTIFACT: &str = include_str!("../tests/fixtures/reads/artifact.json");
    /// An issue's text with its label events, title change and body edits, the text at creation
    /// among them.
    pub const ISSUE_TEXT: &str = include_str!("../tests/fixtures/reads/issue-text.json");
    /// A merged pull request with its merge commit.
    pub const PULL_MERGED: &str = include_str!("../tests/fixtures/reads/pull-merged.json");
}

/// Keyed comment records, under `tests/fixtures/comments/`.
pub mod comments {
    /// A keyed record as created.
    pub const CREATED_RECORD: &str = include_str!("../tests/fixtures/comments/created-record.json");
    /// The comments since a cursor, holding a keyed record.
    pub const SINCE_RECORD: &str = include_str!("../tests/fixtures/comments/since-record.json");
}

/// Assignees and assignment events, under `tests/fixtures/assignees/`.
pub mod assignees {
    /// An issue with its assignees.
    pub const ISSUE: &str = include_str!("../tests/fixtures/assignees/issue.json");
    /// An issue's assignment events.
    pub const EVENTS: &str = include_str!("../tests/fixtures/assignees/events.json");
    /// The issue after an assignment.
    pub const ASSIGNED: &str = include_str!("../tests/fixtures/assignees/assigned.json");
    /// The issue after an assignment that left the login unassigned.
    pub const ASSIGN_DROPPED: &str =
        include_str!("../tests/fixtures/assignees/assign-dropped.json");
    /// The issue after a release.
    pub const RELEASED: &str = include_str!("../tests/fixtures/assignees/released.json");
    /// The issue after a release that left a released login assigned.
    pub const RELEASE_KEPT: &str = include_str!("../tests/fixtures/assignees/release-kept.json");
}

/// Pull requests, under `tests/fixtures/pulls/`.
pub mod pulls {
    /// Pull request 400, every reply under its own key.
    pub const PR_400: &str = include_str!("../tests/fixtures/pulls/pr-400.json");
}

/// Replies to the licence check's calls, under `tests/fixtures/cla/`.
pub mod cla {
    /// A pull request's commits: a resolved author, an unresolved one and a verified bot commit.
    pub const PULL_COMMITS: &str = include_str!("../tests/fixtures/cla/pull-commits.json");
    /// The pull request those commits belong to, with its `commits` count.
    pub const PULL_COMMITS_PULL: &str =
        include_str!("../tests/fixtures/cla/pull-commits-pull.json");
    /// A pull request's timeline, mixing label events with other entries.
    pub const TIMELINE: &str = include_str!("../tests/fixtures/cla/timeline.json");
    /// The first page of a pull request body's edits, with a next page.
    pub const PULL_BODY_EDITS_1: &str =
        include_str!("../tests/fixtures/cla/pull-body-edits-1.json");
    /// The last page of a pull request body's edits.
    pub const PULL_BODY_EDITS_2: &str =
        include_str!("../tests/fixtures/cla/pull-body-edits-2.json");
    /// A comment's edits, one of them deleted.
    pub const COMMENT_EDITS: &str = include_str!("../tests/fixtures/cla/comment-edits.json");
    /// A comment's edits on a pull request of another repository.
    pub const COMMENT_OTHER_REPO: &str =
        include_str!("../tests/fixtures/cla/comment-other-repo.json");
    /// A comment's edits on a plain issue.
    pub const COMMENT_ON_ISSUE: &str = include_str!("../tests/fixtures/cla/comment-on-issue.json");
    /// A comment's edits on another pull request of the repository.
    pub const COMMENT_OTHER_PULL: &str =
        include_str!("../tests/fixtures/cla/comment-other-pull.json");
    /// A GraphQL reply with a `null` node.
    pub const NODE_NULL: &str = include_str!("../tests/fixtures/cla/node-null.json");
    /// A GraphQL reply whose node is not an issue comment.
    pub const NODE_OTHER_TYPE: &str = include_str!("../tests/fixtures/cla/node-other-type.json");
    /// A GraphQL reply with a `null` pull request and a `NOT_FOUND` error.
    pub const PULL_NULL: &str = include_str!("../tests/fixtures/cla/pull-null.json");
    /// A repository an organisation owns.
    pub const REPOSITORY_ORG: &str = include_str!("../tests/fixtures/cla/repository-org.json");
    /// A repository a person owns.
    pub const REPOSITORY_USER: &str = include_str!("../tests/fixtures/cla/repository-user.json");
    /// An active organisation membership.
    pub const ORG_MEMBERSHIP_ACTIVE: &str =
        include_str!("../tests/fixtures/cla/org-membership-active.json");
    /// A pending organisation membership.
    pub const ORG_MEMBERSHIP_PENDING: &str =
        include_str!("../tests/fixtures/cla/org-membership-pending.json");
    /// A login's write permission on the repository.
    pub const PERMISSION_WRITE: &str = include_str!("../tests/fixtures/cla/permission-write.json");
    /// A check-run lookup that finds none.
    pub const CHECK_RUNS_NONE: &str = include_str!("../tests/fixtures/cla/check-runs-none.json");
    /// A check-run lookup that finds the App's own run.
    pub const CHECK_RUNS_OWN: &str = include_str!("../tests/fixtures/cla/check-runs-own.json");
    /// A check run as created.
    pub const CHECK_RUN_CREATED: &str =
        include_str!("../tests/fixtures/cla/check-run-created.json");
    /// A check run after an update.
    pub const CHECK_RUN_UPDATED: &str =
        include_str!("../tests/fixtures/cla/check-run-updated.json");
}

/// The envoy's user-token replies, under `tests/fixtures/user-token/`.
pub mod user_token {
    /// A device flow as started: its device code, user code, verification URI, lifetime and
    /// interval.
    pub const DEVICE_CODE: &str = include_str!("../tests/fixtures/user-token/device-code.json");
    /// An expiring token pair, as a granted poll or a code exchange returns it.
    pub const ACCESS_TOKEN: &str = include_str!("../tests/fixtures/user-token/access-token.json");
    /// An access token with no expiry and no refresh token.
    pub const ACCESS_TOKEN_NO_EXPIRY: &str =
        include_str!("../tests/fixtures/user-token/access-token-no-expiry.json");
    /// The new pair a refresh returns.
    pub const REFRESHED_TOKEN: &str =
        include_str!("../tests/fixtures/user-token/refreshed-token.json");
    /// The person behind a user token, from `GET /user`.
    pub const USER: &str = include_str!("../tests/fixtures/user-token/user.json");
}

/// The manifest flow's answers, under `tests/fixtures/app-manifests/`: the conversion, the public
/// App read `GET /apps/{app_slug}`, the App's own read `GET /app` and its webhook configuration
/// `PATCH /app/hook/config`. `conversion.json` and `conversion-no-webhook-secret.json` are shaped
/// after GitHub's documented response. Every `documented-*` file is written from GitHub's REST
/// documentation of its endpoint, not captured from GitHub, and has its HTTP status in its name.
/// Their `pem` is placeholder text, not a key.
pub mod app_manifests {
    /// A created App with its webhook secret, and the sign-in spec's permissions and events.
    pub const CONVERSION: &str = include_str!("../tests/fixtures/app-manifests/conversion.json");
    /// A created App whose `webhook_secret` is `null`.
    pub const CONVERSION_NO_WEBHOOK_SECRET: &str =
        include_str!("../tests/fixtures/app-manifests/conversion-no-webhook-secret.json");
    /// The keeper's App, `mintswarm-acme-keeper`, with its webhook secret.
    pub const CONVERSION_KEEPER: &str =
        include_str!("../tests/fixtures/app-manifests/conversion-keeper.json");
    /// The bee's App, `mintswarm-acme-bee`, with its webhook secret.
    pub const CONVERSION_BEE: &str =
        include_str!("../tests/fixtures/app-manifests/conversion-bee.json");
    /// A 201 conversion whose permissions and events are narrower than the sign-in spec's.
    pub const CONVERSION_201_DIFFERS: &str =
        include_str!("../tests/fixtures/app-manifests/documented-conversion-201-differs.json");
    /// The conversion's 404, for a code that is spent, expired or unknown.
    pub const CONVERSION_404: &str =
        include_str!("../tests/fixtures/app-manifests/documented-conversion-404.json");
    /// The conversion's 422, a validation failure.
    pub const CONVERSION_422: &str =
        include_str!("../tests/fixtures/app-manifests/documented-conversion-422.json");
    /// `GET /apps/{app_slug}`'s 200: a public App holds the slug.
    pub const APPS_SLUG_200: &str =
        include_str!("../tests/fixtures/app-manifests/documented-apps-slug-200.json");
    /// `GET /apps/{app_slug}`'s 404: no public App holds the slug.
    pub const APPS_SLUG_404: &str =
        include_str!("../tests/fixtures/app-manifests/documented-apps-slug-404.json");
    /// `GET /app`'s 200 under the App's JWT: the App `mintswarm-acme` of the conversion.
    pub const APP_200: &str =
        include_str!("../tests/fixtures/app-manifests/documented-app-200.json");
    /// `GET /app`'s 401: the JWT was not signed by one of the App's keys.
    pub const APP_401: &str =
        include_str!("../tests/fixtures/app-manifests/documented-app-401.json");
    /// `PATCH /app/hook/config`'s 200, with the secret masked as GitHub masks it.
    pub const HOOK_CONFIG_200: &str =
        include_str!("../tests/fixtures/app-manifests/documented-hook-config-200.json");
}
