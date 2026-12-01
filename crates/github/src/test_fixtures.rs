//! The recorded and hand-written GitHub replies under `tests/fixtures/`, and the scripted
//! responder that serves them, for other crates' tests, behind the `test-fixtures` feature. Each
//! reply submodule mirrors one fixture directory, and each constant embeds the file it is named
//! after. [`responder`] is the github tests' own `tests/support/responder.rs`.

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
