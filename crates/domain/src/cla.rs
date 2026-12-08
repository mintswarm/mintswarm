//! The CLA check's exchange shapes: the PR snapshot the keeper writes and the rule reads
//! ([`PrSnapshot`]), and the records the rule asks the plane to store, the signatures found
//! ([`ClaNewSignatures`]) and the commits first seen ([`ClaCommitsSeen`]), and the output of
//! `tool cla check`, the status with those two records ([`ClaCheckOutput`]).
//!
//! These shapes are serde-only exchange files between the keeper, `tool cla check` and the
//! plane's records; no proto message or generated schema describes them. Every struct refuses an
//! unknown key and a missing required one, and an optional field is an [`Option`] that is left
//! out when `None`. Times are UTC `YYYY-MM-DDTHH:MM:SSZ` text, which orders as text.

use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};

use crate::data_kinds::{ClaSignatureSource, ClaStatusData, PullRequestData};
use crate::tracker::Login;

/// A pull request as the keeper reads it for a CLA check: its `pull_request` data, its commits,
/// the edit history of its description, its comments and its timeline label events.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrSnapshot {
    /// The pull request as read at admission.
    pub pull_request: PullRequestData,
    /// The commits, in the order the code host lists them, at most 250.
    pub commits: Vec<PrCommit>,
    /// How many commits the pull request has, as the code host counts them.
    pub commits_total: u64,
    /// Whether the code host's list stopped before the last commit.
    pub commits_truncated: bool,
    /// The edit history of the description.
    pub body_history: EditHistory,
    /// The comments on the pull request, in the order the code host lists them.
    pub comments: Vec<PrComment>,
    /// The timeline's label events, oldest first.
    pub label_events: Vec<LabelEvent>,
}

/// One commit of a pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrCommit {
    /// The commit's SHA.
    pub sha: String,
    /// The author, as the commit claims it and the code host resolves it.
    pub author: CommitIdentity,
    /// The committer, as the commit claims it and the code host resolves it.
    pub committer: CommitIdentity,
    /// The full commit message, trailers included.
    pub message: String,
    /// Whether the code host verified the commit's signature.
    pub verified: bool,
}

/// A commit's author or committer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommitIdentity {
    /// The name the commit gives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// The e-mail the commit gives.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub email: Option<String>,
    /// The account the code host resolved the e-mail to; `None` when it resolved none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<Account>,
}

/// An account on the code host.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Account {
    /// The login.
    pub login: Login,
    /// The code host's numeric id of the account.
    pub id: NonZeroU64,
    /// The account type as the code host names it, for example `User` or `Bot`, when the read
    /// gives one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_type: Option<String>,
}

/// A comment on a pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PrComment {
    /// The code host's numeric id of the comment.
    pub id: NonZeroU64,
    /// The comment's web URL.
    pub url: String,
    /// Who posted it; `None` when the code host names nobody, as for a deleted account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<Account>,
    /// The text, as the code host serves it; it may span lines.
    pub body: String,
    /// The SHA-256 of `body`.
    pub sha256: String,
    /// When the comment was posted.
    pub created_at: String,
    /// The edit history of the text.
    pub history: EditHistory,
}

/// The edit history of a pull request's description or a comment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct EditHistory {
    /// The revisions, oldest first.
    pub edits: Vec<ContentEdit>,
    /// Whether every page was read, no revision was deleted and each carries its text.
    pub complete: bool,
    /// Whether the history holds the revision that created the text, as its first.
    pub includes_created_edit: bool,
    /// Who last edited the text; `None` when it never was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_edited_by: Option<Login>,
    /// When the text was last edited; `None` when it never was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_edited_at: Option<String>,
    /// When the text was created.
    pub created_at: String,
}

/// One revision of a text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContentEdit {
    /// Who made it; `None` when the code host names nobody.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub editor: Option<Login>,
    /// When it was made.
    pub edited_at: String,
    /// Whether the revision was deleted from the history.
    pub deleted: bool,
    /// The revision's full text; `None` when the code host gives none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

/// A label added to or removed from a pull request, from its timeline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LabelEvent {
    /// Whether the label was added or removed.
    pub kind: LabelEventKind,
    /// The label's name.
    pub label: String,
    /// Who added or removed it; `None` when the code host names nobody.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actor: Option<Login>,
    /// The slug of the App that acted, when one did.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app: Option<String>,
    /// When.
    pub created_at: String,
    /// The code host's numeric id of the event.
    pub id: NonZeroU64,
}

/// Whether a label event added or removed its label.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LabelEventKind {
    /// The label was added.
    Labeled,
    /// The label was removed.
    Unlabeled,
}

/// The CLA signatures a check found that are not recorded yet.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaNewSignatures {
    /// The signatures, in the order of the signers they count for.
    pub signatures: Vec<ClaNewSignature>,
}

/// One CLA signature to record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaNewSignature {
    /// The code host's numeric id of the signer's account.
    pub user_id: NonZeroU64,
    /// The signer's login.
    pub login: Login,
    /// The CLA version signed.
    pub version: String,
    /// Where it was signed.
    pub source: ClaSignatureSource,
    /// The code host's numeric id of the signing comment; `None` for the PR description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment_id: Option<NonZeroU64>,
    /// The web URL of the signing text.
    pub url: String,
    /// The SHA-256 of the signing text as the code host serves it.
    pub sha256: String,
    /// The login of the editor who added the sign-off line.
    pub editor_login: Login,
    /// When the signing text was last edited, or created when it never was.
    pub edited_at: String,
}

/// The commits of a pull request with the time the plane first saw each.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaCommitsSeen {
    /// The commits, in the order of the pull request's commit list.
    pub commits: Vec<ClaCommitSeen>,
}

/// One commit with the time the plane first saw it in a pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaCommitSeen {
    /// The commit's SHA.
    pub sha: String,
    /// When the plane first saw the commit in the pull request.
    pub first_seen_at: String,
}

/// What a CLA check gives, and what `tool cla check` prints: the pull request's CLA status, with
/// the signatures and commits the plane is to record.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaCheckOutput {
    /// The pull request's CLA status.
    pub cla_status: ClaStatusData,
    /// The signatures found that no recorded one covered, to record.
    pub signatures: ClaNewSignatures,
    /// The commits seen for the first time, at the check's time, to record.
    pub commits: ClaCommitsSeen,
}
