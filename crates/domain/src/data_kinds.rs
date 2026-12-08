//! The data shapes the runner tools, the keeper and the plane exchange: a pull request as read
//! at admission ([`PullRequestData`]), a CLA status ([`ClaStatusData`]), the recorded CLA
//! signatures ([`ClaSignaturesData`]), a posted comment ([`CommentRefData`]), the approved
//! workflow runs ([`WorkflowRunsData`]), and formatted text, alone ([`TextData`]) or one per list
//! item ([`TextsData`]).
//!
//! The messages of `api/proto/mintswarm/runner/v1/data.proto` are the source of the generated
//! schemas under `api/schemas/runner/v1/data/`; these types read and write the same keys, with
//! the same names, and `crates/proto/tests/data_shapes.rs` keeps the two in agreement. Every
//! struct refuses an unknown key and a missing required one; an optional field is an [`Option`]
//! that is left out when `None`. A field the proto marks `positive` is a non-zero type, so both
//! sides refuse a 0.
//!
//! One divergence is kept: the schema refuses a line break in every string the proto does not
//! mark `multiline`, and these types do not. The producers are code, not agents.

use std::num::NonZeroU64;

use serde::{Deserialize, Serialize};

use crate::tracker::Login;

/// A pull request as the plane reads it when a run is admitted. A PR snapshot
/// ([`crate::cla::PrSnapshot`]) holds it beside the commits, comments and edit histories.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PullRequestData {
    /// The PR's number; `PrNumber(number.get())` reaches the id type.
    pub number: NonZeroU64,
    /// The PR's web URL.
    pub url: String,
    /// The title.
    pub title: String,
    /// The description, as written; it may span lines.
    pub body: String,
    /// The SHA-256 of `body`.
    pub body_sha256: String,
    /// When the description was last edited; `None` when it never was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub body_edited_at: Option<String>,
    /// Who opened the PR.
    pub author: PullRequestAuthor,
    /// The branch the PR merges from.
    pub head: PullRequestHead,
    /// The branch the PR merges into.
    pub base: PullRequestBase,
    /// Whether the PR is open.
    pub state: PullRequestState,
    /// The label names, in the order the code host lists them.
    pub labels: Vec<String>,
    /// Where the head branch lives.
    pub source: PullRequestSource,
}

/// The account that opened a pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PullRequestAuthor {
    /// The login.
    pub login: Login,
    /// The code host's numeric id of the account.
    pub id: NonZeroU64,
    /// The account type as the code host names it, for example `User` or `Bot`.
    pub r#type: String,
}

/// The branch a pull request merges from.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PullRequestHead {
    /// The head commit.
    pub sha: String,
    /// The branch name.
    pub r#ref: String,
    /// The full name of the repository holding the branch, `owner/name`; `None` when the fork
    /// has been deleted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository: Option<String>,
}

/// The branch a pull request merges into.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PullRequestBase {
    /// The branch name.
    pub r#ref: String,
}

/// Whether a pull request is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullRequestState {
    /// Open.
    Open,
    /// Closed, merged or not.
    Closed,
}

/// Where a pull request's head branch lives.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PullRequestSource {
    /// Any repository but the base one, a deleted fork included.
    Fork,
    /// The base repository itself.
    Repository,
}

/// The CLA status of a pull request's head: who has to sign which version, and who has.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaStatusData {
    /// The CLA version the status is checked against.
    pub version: String,
    /// The head commit the status is for.
    pub head: String,
    /// Whether every signer is signed or exempt.
    pub complete: bool,
    /// The people the head's commits and the PR name, in the order they are found.
    pub signers: Vec<ClaSigner>,
}

/// One person who has to sign the CLA for a pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaSigner {
    /// How the person is named in the commits or the PR.
    pub identity: String,
    /// The login, when the identity resolves to an account.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub login: Option<Login>,
    /// The code host's numeric id of the account, when it resolves to one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_id: Option<NonZeroU64>,
    /// Why the person has to sign.
    pub roles: Vec<ClaRole>,
    /// Where the person stands.
    pub state: ClaSignerState,
    /// The CLA version the person has to sign, when it is not the status's.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub required_version: Option<String>,
    /// The sign-off line of the version the person has to sign.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub line: Option<String>,
    /// Why the person is exempt or unresolved.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// The signature that counts; `None` for anyone not signed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<ClaSignature>,
}

/// Why a person has to sign the CLA for a pull request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaRole {
    /// The person opened the PR.
    PrAuthor,
    /// The person authored a commit, or a commit counts as theirs: a verified commit they
    /// committed, or one attributed to the PR author.
    Author,
    /// A commit names the person as a co-author.
    CoAuthor,
}

/// Where a person stands with the CLA.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaSignerState {
    /// A signature of the required version counts.
    Signed,
    /// No signature counts yet.
    Pending,
    /// The person need not sign.
    Exempt,
    /// The identity resolves to no account.
    Unresolved,
}

/// A signature that counts for a signer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaSignature {
    /// The CLA version signed.
    pub version: String,
    /// Where it was signed.
    pub source: ClaSignatureSource,
    /// The web URL of the signing text.
    pub url: String,
    /// The SHA-256 of the signing text.
    pub sha256: String,
    /// When the signing text was last edited.
    pub edited_at: String,
}

/// Where a CLA signature was given.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClaSignatureSource {
    /// In a pull request's description.
    PrBody,
    /// In a comment.
    Comment,
}

/// The recorded CLA signatures.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaSignaturesData {
    /// The signatures, in the order they were recorded.
    pub signatures: Vec<ClaSignatureRecord>,
}

/// One recorded CLA signature.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ClaSignatureRecord {
    /// The signer's login.
    pub login: Login,
    /// The code host's numeric id of the signer's account.
    pub user_id: NonZeroU64,
    /// The CLA version signed.
    pub version: String,
    /// Where it was signed.
    pub source: ClaSignatureSource,
    /// The web URL of the signing text.
    pub url: String,
    /// The SHA-256 of the signing text.
    pub sha256: String,
    /// When the signing text was last edited.
    pub edited_at: String,
    /// When the signature was recorded.
    pub recorded_at: String,
}

/// A comment the factory posted.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CommentRefData {
    /// The code host's numeric id of the comment.
    pub id: NonZeroU64,
    /// The comment's web URL.
    pub url: String,
}

/// The workflow runs approved for a pull request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowRunsData {
    /// The approved runs, in the order they were approved.
    pub approved: Vec<WorkflowRun>,
}

/// One workflow run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct WorkflowRun {
    /// The code host's numeric id of the run.
    pub id: NonZeroU64,
    /// The workflow's name.
    pub name: String,
    /// The run's web URL.
    pub url: String,
}

/// A formatted text, such as a rendered template.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextData {
    /// The text; it may span lines.
    pub body: String,
}

/// Formatted texts, each tied to the item of a list it was rendered for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TextsData {
    /// The texts, in the order they were rendered.
    pub texts: Vec<IndexedText>,
}

/// One formatted text of a list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct IndexedText {
    /// The zero-based index of the item the text was rendered for.
    pub index: u32,
    /// The text; it may span lines.
    pub body: String,
}
