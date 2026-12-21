//! Identifiers shared by jobs, records and the runner's traits.
//!
//! Each is a newtype that serialises as its inner value.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

macro_rules! id {
    ($(#[$doc:meta])* $name:ident($inner:ty)) => {
        $(#[$doc])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
        #[serde(transparent)]
        pub struct $name(pub $inner);
    };
}

id!(
    /// A job of the job queue: one unit of the pipeline model (a stage run, a step, a wait), and
    /// the job id the runner protocol carries.
    JobId(String)
);
id!(
    /// One attempt at a stage or step of a job.
    AttemptId(String)
);
id!(
    /// A project the plane serves: one or more code repositories, trackers and locations under
    /// one record (design #892 §4).
    ProjectId(String)
);
id!(
    /// A runner daemon.
    RunnerId(String)
);
id!(
    /// The position of an event or record in a runner's outbox.
    Seq(u64)
);
id!(
    /// A full hexadecimal commit id, never revision syntax.
    RevId(String)
);
id!(
    /// An issue number on the tracker.
    IssueNumber(u64)
);
id!(
    /// A pull request number on the code host.
    PrNumber(u64)
);
id!(
    /// A harness account, by the nickname the runner config gives it.
    AccountNickname(String)
);
id!(
    /// The fence of an attempt's lease: the plane raises it on every reassignment, so writes
    /// from an older holder are refused.
    LeaseEpoch(u64)
);
id!(
    /// A directive, so the runner can acknowledge it with a receipt.
    DirectiveId(String)
);
id!(
    /// A person's account in mintswarm, the identity work items are owned by.
    UserId(String)
);
id!(
    /// A work item: an issue, a plan, a decomposition or a pull request mintswarm tracks.
    WorkItemId(String)
);
id!(
    /// A person's identity in the plane, which login bindings, sessions and links point to.
    IdentityId(String)
);
id!(
    /// A signed-in session of an identity.
    SessionId(String)
);
id!(
    /// A console MCP's identity as a lease holder: a UUIDv7 the console MCP keeps per parent
    /// process (design #577, §8), written `session:<uuid>` as a job's holder. It is asserted by
    /// the console MCP itself and is not a [`SessionId`], a signed-in session of an identity; no
    /// conversion exists between the two.
    ///
    /// A `ConsoleSessionId` is not a `SessionId`:
    ///
    /// ```
    /// use mintswarm_domain::ids::{ConsoleSessionId, SessionId};
    /// let id = ConsoleSessionId("0193b6f0-7c3e-7a52-9c1d-2f4e8a6b5c3d".to_owned());
    /// let _same: ConsoleSessionId = id;
    /// ```
    ///
    /// ```compile_fail
    /// use mintswarm_domain::ids::{ConsoleSessionId, SessionId};
    /// let id = ConsoleSessionId("0193b6f0-7c3e-7a52-9c1d-2f4e8a6b5c3d".to_owned());
    /// let _same: SessionId = id.into();
    /// ```
    ///
    /// and a `SessionId` is not a `ConsoleSessionId`:
    ///
    /// ```
    /// use mintswarm_domain::ids::{ConsoleSessionId, SessionId};
    /// let id = SessionId("s-1".to_owned());
    /// let _same: SessionId = id;
    /// ```
    ///
    /// ```compile_fail
    /// use mintswarm_domain::ids::{ConsoleSessionId, SessionId};
    /// let id = SessionId("s-1".to_owned());
    /// let _same: ConsoleSessionId = id.into();
    /// ```
    ConsoleSessionId(String)
);
id!(
    /// One write action an identity asked the plane to perform on the code host.
    ActionId(String)
);
id!(
    /// A run of a pipeline: a UUIDv7 that the plane mints when it admits the run, as its text.
    RunId(String)
);
id!(
    /// A frame of a run, one entry into a pipeline's or a sequence's call list: a UUIDv7 that the
    /// plane mints when the frame is entered, as its text.
    FrameId(String)
);
id!(
    /// A resource of a run, the record of one effect that a rewind can undo: a UUIDv7 that the
    /// plane mints when it records the resource, as its text.
    ResourceId(String)
);
id!(
    /// An interaction, by its permanent record: a UUIDv7 that the plane mints when the interaction
    /// opens, as its text. It names the interaction also after its job has gone.
    InteractionId(String)
);
id!(
    /// One request an attempt made of a person: a UUIDv7 that the plane mints with the first
    /// interaction of the request, as its text.
    AskId(String)
);
id!(
    /// A login provider, by the id the server config gives it.
    ProviderId(String)
);
id!(
    /// A GitHub user's numeric id; `i64`, as auth.v1's `int64 github_user_id` and Postgres
    /// `bigint` hold it.
    GitHubUserId(i64)
);
id!(
    /// A hosting App installation, such as a GitHub App installation on an account, by the id
    /// the host gives it; `i64`, as Postgres `bigint` holds it.
    InstallationId(i64)
);

/// What makes `key` not one path component, or `None` when it is one: never empty, never
/// starting with `.`, and with no `/` or NUL. Repo keys, tracker keys and mapping names share
/// this rule.
fn path_component_problem(key: &str) -> Option<&'static str> {
    if key.is_empty() {
        Some("the key is empty")
    } else if key.starts_with('.') {
        Some("the key starts with `.`")
    } else if key.contains('/') {
        Some("the key holds `/`")
    } else if key.contains('\0') {
        Some("the key holds NUL")
    } else {
        None
    }
}

/// The attempt and lease epoch a write is fenced by.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Fence {
    pub attempt: AttemptId,
    pub lease_epoch: LeaseEpoch,
}

/// The key a runner names a repository's store, snapshots and job refs by, such as
/// `mintswarm--mintswarm`.
///
/// It is one path component: never empty, never starting with `.`, and with no `/` or NUL. The
/// field is private, so every key held has been checked.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RepoKey(String);

impl RepoKey {
    /// The key `key`; one that is not a single path component is rejected.
    pub fn new(key: impl Into<String>) -> Result<Self, RepoKeyError> {
        let key = key.into();
        match path_component_problem(&key) {
            None => Ok(RepoKey(key)),
            Some(message) => Err(RepoKeyError {
                key,
                message: message.to_owned(),
            }),
        }
    }

    /// The key as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for RepoKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A string that is not a repo key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoKeyError {
    /// The string as given.
    pub key: String,
    /// What is wrong.
    pub message: String,
}

impl fmt::Display for RepoKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} is not a repo key: {}", self.key, self.message)
    }
}

impl std::error::Error for RepoKeyError {}

impl FromStr for RepoKey {
    type Err = RepoKeyError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        RepoKey::new(text)
    }
}

impl TryFrom<String> for RepoKey {
    type Error = RepoKeyError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        RepoKey::new(text)
    }
}

impl From<RepoKey> for String {
    fn from(key: RepoKey) -> Self {
        key.0
    }
}

/// The key a project names one of its trackers by, such as `mintswarm--mintswarm`: it names the
/// tracker's settings file and the project's decision tracker (design #892 §4.3).
///
/// It is one path component under the same rule as [`RepoKey`]: never empty, never starting
/// with `.`, and with no `/` or NUL. The field is private, so every key held has been checked.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct TrackerKey(String);

impl TrackerKey {
    /// The key `key`; one that is not a single path component is rejected.
    pub fn new(key: impl Into<String>) -> Result<Self, TrackerKeyError> {
        let key = key.into();
        match path_component_problem(&key) {
            None => Ok(TrackerKey(key)),
            Some(message) => Err(TrackerKeyError {
                key,
                message: message.to_owned(),
            }),
        }
    }

    /// The key as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for TrackerKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A string that is not a tracker key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TrackerKeyError {
    /// The string as given.
    pub key: String,
    /// What is wrong.
    pub message: String,
}

impl fmt::Display for TrackerKeyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} is not a tracker key: {}", self.key, self.message)
    }
}

impl std::error::Error for TrackerKeyError {}

impl FromStr for TrackerKey {
    type Err = TrackerKeyError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        TrackerKey::new(text)
    }
}

impl TryFrom<String> for TrackerKey {
    type Error = TrackerKeyError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        TrackerKey::new(text)
    }
}

impl From<TrackerKey> for String {
    fn from(key: TrackerKey) -> Self {
        key.0
    }
}

/// The name a tracker gives the tracker mapping it uses, such as `default`: a factory setting
/// shared by the trackers that name it.
///
/// It is one path component under the same rule as [`TrackerKey`]: never empty, never starting
/// with `.`, and with no `/` or NUL. The field is private, so every name held has been checked.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct MappingName(String);

impl MappingName {
    /// The name `name`; one that is not a single path component is rejected.
    pub fn new(name: impl Into<String>) -> Result<Self, MappingNameError> {
        let name = name.into();
        match path_component_problem(&name) {
            None => Ok(MappingName(name)),
            Some(message) => Err(MappingNameError {
                name,
                message: message.to_owned(),
            }),
        }
    }

    /// The name as text.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for MappingName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// A string that is not a mapping name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MappingNameError {
    /// The string as given.
    pub name: String,
    /// What is wrong.
    pub message: String,
}

impl fmt::Display for MappingNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:?} is not a mapping name: {}", self.name, self.message)
    }
}

impl std::error::Error for MappingNameError {}

impl FromStr for MappingName {
    type Err = MappingNameError;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        MappingName::new(text)
    }
}

impl TryFrom<String> for MappingName {
    type Error = MappingNameError;

    fn try_from(text: String) -> Result<Self, Self::Error> {
        MappingName::new(text)
    }
}

impl From<MappingName> for String {
    fn from(name: MappingName) -> Self {
        name.0
    }
}
