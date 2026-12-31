//! A stub `ObserveService`, `IntakeService`, `AuthService` and `FactsService` on loopback, which log every
//! request with its `x-mintswarm-client` and `authorization` values and answer fixed responses,
//! and a temporary home to run the built `mintswarm` binary in, with fake keychain tools.
//!
//! `GetItem` for [`MISSING_ITEM`] answers `NOT_FOUND` with the `ErrorInfo` reason
//! `ITEM_NOT_FOUND`, and `GetJob` for [`BAD_JOB`] answers `INVALID_ARGUMENT` with no details.
//!
//! `DraftTicket` answers a draft built from its request, and refuses a name ending in
//! [`STALE_DRAFT`] with `ABORTED` and `ETAG_STALE`. `ValidateTicket` answers one fixed finding
//! and the draft, and refuses a name ending in [`MISSING_DRAFT`] with `NOT_FOUND` and
//! `DRAFT_NOT_FOUND`. `SearchTickets` answers one fixed ticket. `SubmitTicket` answers the draft
//! submitted, with an issue number kept per `(session, request_id)`: a new pair gets the next
//! number from 100 up, and a pair seen before gets its own number again.
//!
//! `ListProviders` answers the providers [`Stub::set_providers`] set, `github` alone by default.
//! `BeginLogin` answers a device challenge for `github`, `slow`, `flaky` and `refused`, one
//! without a handle for `nohandle`, `credentials` for `token`, and for `oidc` a `redirect` to an
//! authorise URL carrying [`OIDC_STATE`] and the request's loopback URI. A challenge has
//! [`USER_CODE`], [`VERIFY_URL`] and [`DESCRIPTION`], an interval of 1 s and expires in 60 s, or
//! in 1 s for `slow`. `PollDeviceLogin` answers `pending` once and then a grant for `github`,
//! `UNAVAILABLE` once and then a grant for `flaky`, `INVALID_ARGUMENT` for `refused`, and
//! `pending` always for `slow`. `CompleteLogin` grants a session for [`LOGIN_TOKEN`], and for a
//! loopback redirect with [`OIDC_CODE`] and [`OIDC_STATE`], and
//! answers `UNAUTHENTICATED` otherwise. Every grant carries [`SESSION_TOKEN`]. `GetSession`
//! answers a session for the bearer [`SESSION_TOKEN`], and `UNAUTHENTICATED` otherwise.
//! `Logout` answers `OK` for [`SESSION_TOKEN`], `UNAVAILABLE` for [`FAILING_TOKEN`] and
//! `UNAUTHENTICATED` otherwise, [`EXPIRED_TOKEN`] included.
//!
//! `BeginLink` and `Unlink` answer `UNAUTHENTICATED` for any bearer but [`SESSION_TOKEN`].
//! `BeginLink` answers a device challenge with the handle [`LINK_HANDLE`], [`USER_CODE`] and
//! [`VERIFY_URL`], no description, an interval of 1 s, and an expiry of 60 s, or 1 s in
//! [`LinkMode::Slow`]. `PollDeviceLink` answers as [`Stub::set_link_mode`] set, and `NOT_FOUND`
//! for any other handle: [`LinkMode::Granted`], the default, answers `pending` and then the
//! link of `octocat`; [`LinkMode::Taken`] `pending` and then `ALREADY_EXISTS`;
//! [`LinkMode::Spent`] `UNAVAILABLE` and then `NOT_FOUND`, as when a grant spends the handle
//! before the poll is tried again; and [`LinkMode::Slow`] `pending` always. `Unlink` answers
//! `{}`.
//!
//! The items and pull requests `GetItem`, `ListItems`, `GetPull` and `ListPulls` answer carry
//! the availability [`Stub::set_availability`] set, none by default. `SubmitTicket` refuses a
//! name ending in [`REFUSED_DRAFT`] as the plane refuses a person's write, with
//! `PERMISSION_DENIED`, `ACTION_REFUSED` and an `ActionRefusal` of `comment`, `link_broken` and
//! [`REFUSED_URL`].
//!
//! `ListProviders` gives each provider the kind its id names: `github` is
//! `PROVIDER_KIND_GITHUB`, `oidc` is `PROVIDER_KIND_OIDC`, and any other is
//! `PROVIDER_KIND_TOKEN`. `GetSession`'s session has the provider [`Stub::set_session_provider`]
//! set, `github` by default, and the admin window [`Stub::set_admin_window`] set, closed by
//! default.
//!
//! `BeginFreshSignIn` answers, for [`SESSION_TOKEN`] alone, a device challenge as the plane's
//! builds it: the handle `fresh-<provider>`, [`USER_CODE`] and [`VERIFY_URL`], no description,
//! an interval of 1 s and an expiry of 60 s; for `oidc` after [`Stub::set_fresh_redirect`], a
//! `redirect` to an authorise URL carrying [`OIDC_STATE`] and the request's loopback URI
//! instead. `PollFreshSignIn` answers a `fresh-<provider>` handle `pending` once, then the
//! session with its window open for every purpose, closing at [`CLOSES_AT`], and `NOT_FOUND`
//! for any other. `CompleteFreshSignIn` answers that session for a loopback redirect with
//! [`OIDC_CODE`] and [`OIDC_STATE`], and `UNAUTHENTICATED` otherwise. `GetLink` answers the
//! link of `octocat` in the state [`Stub::set_link_state`] set, and no link by default. `BeginHostConfirm` answers [`HOST_CODE`] expiring as
//! [`Stub::set_host_confirm`] set, 600 s by default, and the window then opens, for the purpose
//! asked, at the `GetSession` that set allows after it, the first by default.
//!
//! `GetAcceptedState` answers one default branch `main` with two rules, Code Owners review read
//! from GitHub and dismiss stale approvals stated by the operator, the Code Owners review
//! warning, the `accept_owners` availability [`Stub::set_accept_availability`] set, `act` by
//! default, and the pending change [`Stub::set_accepted`] set: by default the cut diff
//! [`DIFF`], which holds an ESC sequence, at [`PENDING_COMMIT`]. `AcceptOwners` answers `{}`
//! while the window is open for `accept_owners` or every purpose, and otherwise the plane's
//! `confirm` refusal: `PERMISSION_DENIED` with the `ErrorInfo` reason `ACTION_REFUSED` and
//! metadata `state` `confirm`, and an `ActionRefusal` of `accept_owners` with no reason or URL.
//! Each logs its request.
//!
//! `GetReport` answers [`REPORT_TEXT`], a text with a CRLF, a non-ASCII character and no final
//! newline. It refuses the window [`REFUSE_INVALID`] with `INVALID_ARGUMENT` and the
//! `ErrorInfo` reason `WINDOW_INVALID`, [`REFUSE_UNAUTHENTICATED`] with `UNAUTHENTICATED`,
//! [`REFUSE_DENIED`] with `PERMISSION_DENIED` and [`REFUSE_UNAVAILABLE`] with `UNAVAILABLE`, each
//! with no details but the first's. `ListFacts` and `GetTotals` answer `UNIMPLEMENTED`.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::{Arc, Mutex};

use mintswarm_proto::auth::v1::auth_service_server::{AuthService, AuthServiceServer};
use mintswarm_proto::auth::v1::{
    AcceptOwnersRequest, AcceptOwnersResponse, AcceptedBranch, AcceptedBranchState,
    ActionAvailability, ActionKind, ActionRefusal, AdminWindow, AvailabilityReason,
    AvailabilityState, BeginFreshSignInRequest, BeginFreshSignInResponse, BeginHostConfirmRequest,
    BeginHostConfirmResponse, BeginLinkRequest, BeginLinkResponse, BeginLoginRequest,
    BeginLoginResponse, BranchRule, BranchRuleKind, CompleteFreshSignInRequest,
    CompleteFreshSignInResponse, CompleteLinkRequest, CompleteLinkResponse, CompleteLoginRequest,
    CompleteLoginResponse, CredentialsExpected, DeviceChallenge, DevicePending,
    GetAcceptedStateRequest, GetAcceptedStateResponse, GetLinkRequest, GetLinkResponse,
    GetSessionRequest, GetSessionResponse, Link, LinkState, ListProvidersRequest,
    ListProvidersResponse, ListSessionsRequest, ListSessionsResponse, LogoutRequest,
    LogoutResponse, Owners, OwnershipChanges, OwnershipPolicy, PendingChange,
    PollDeviceLinkRequest, PollDeviceLinkResponse, PollDeviceLoginRequest, PollDeviceLoginResponse,
    PollFreshSignInRequest, PollFreshSignInResponse, Provider, ProviderKind as WireKind, Redirect,
    RevokeSessionRequest, RevokeSessionResponse, RuleSource, Session, SessionGrant, UnlinkRequest,
    UnlinkResponse, begin_fresh_sign_in_response, begin_link_response, begin_login_response,
    complete_login_request, pending_change, poll_device_link_response, poll_device_login_response,
    poll_fresh_sign_in_response,
};
use mintswarm_proto::common::v1::Secret;
use mintswarm_proto::control::v1::intake_service_server::{IntakeService, IntakeServiceServer};
use mintswarm_proto::control::v1::observe_service_server::{ObserveService, ObserveServiceServer};
use mintswarm_proto::control::v1::{
    Budget, DraftTicketRequest, GetBudgetRequest, GetItemRequest, GetJobRequest, GetPullRequest,
    Item, ItemKind, Job, ListDirectivesRequest, ListDirectivesResponse, ListItemsRequest,
    ListItemsResponse, ListJobsRequest, ListJobsResponse, ListProjectsRequest,
    ListProjectsResponse, ListPullsRequest, ListPullsResponse, ListReviewLogRequest,
    ListReviewLogResponse, ListStageRunsRequest, ListStageRunsResponse, ListWarningsRequest,
    ListWarningsResponse, Project, Pull, SearchTicketsRequest, SearchTicketsResponse, StageRun,
    SubmitTicketRequest, Ticket, TicketDraft, TicketDraftState, TicketFinding,
    ValidateTicketRequest, ValidateTicketResponse,
};
use mintswarm_proto::facts::v1::facts_service_server::{FactsService, FactsServiceServer};
use mintswarm_proto::facts::v1::{
    GetReportRequest, GetReportResponse, GetTotalsRequest, GetTotalsResponse, ListFactsRequest,
    ListFactsResponse,
};
use mintswarm_proto::prost_types;
use mintswarm_proto::watch::v1::UntrustedText;
use prost::{Message, Name as _};
use tokio::io::AsyncWriteExt as _;
use tokio::net::TcpListener;
use tokio::sync::oneshot;
use tokio_stream::wrappers::TcpListenerStream;
use tonic::transport::Server;
use tonic::{Code, Request, Response, Status};
use tonic_types::{ErrorDetails, StatusExt as _};

/// The item number `GetItem` refuses with `NOT_FOUND` and `ITEM_NOT_FOUND`.
pub const MISSING_ITEM: u64 = 404;

/// The job id `GetJob` refuses with `INVALID_ARGUMENT` and no details.
pub const BAD_JOB: &str = "bad";

/// The name suffix `DraftTicket` refuses with `ABORTED` and `ETAG_STALE`.
pub const STALE_DRAFT: &str = "/stale";

/// The name suffix `ValidateTicket` refuses with `NOT_FOUND` and `DRAFT_NOT_FOUND`.
pub const MISSING_DRAFT: &str = "/missing";

/// The name suffix `SubmitTicket` refuses with `PERMISSION_DENIED` and `ACTION_REFUSED`.
#[allow(dead_code, reason = "tests/availability.rs alone uses it")]
pub const REFUSED_DRAFT: &str = "/refused";

/// The fallback URL of the refused `SubmitTicket`.
pub const REFUSED_URL: &str = "https://github.com/acme/widgets/issues/42#new_comment_field";

/// The text `GetReport` answers: a CRLF, a non-ASCII character and no final newline.
#[allow(dead_code, reason = "tests/facts.rs alone uses it")]
pub const REPORT_TEXT: &str = "| item | landed |\r\n| #7 — the widget | yes |";

/// The window `GetReport` refuses with `INVALID_ARGUMENT` and `WINDOW_INVALID`.
#[allow(dead_code, reason = "tests/facts.rs alone uses it")]
pub const REFUSE_INVALID: &str = "refuse-invalid";

/// The window `GetReport` refuses with `UNAUTHENTICATED`.
#[allow(dead_code, reason = "tests/facts.rs alone uses it")]
pub const REFUSE_UNAUTHENTICATED: &str = "refuse-unauthenticated";

/// The window `GetReport` refuses with `PERMISSION_DENIED`.
#[allow(dead_code, reason = "tests/facts.rs alone uses it")]
pub const REFUSE_DENIED: &str = "refuse-denied";

/// The window `GetReport` refuses with `UNAVAILABLE`.
#[allow(dead_code, reason = "tests/facts.rs alone uses it")]
pub const REFUSE_UNAVAILABLE: &str = "refuse-unavailable";

/// The handle of the link's device challenge.
pub const LINK_HANDLE: &str = "link-handle";

/// The first issue number `SubmitTicket` answers.
const FIRST_ISSUE: u64 = 100;

/// The session token every grant carries, which `GetSession` and `Logout` accept.
pub const SESSION_TOKEN: &str = "c2Vzc2lvbi10b2tlbg";

/// A token whose session has ended: `GetSession` and `Logout` answer `UNAUTHENTICATED`.
#[allow(dead_code, reason = "tests/login.rs and tests/admin.rs alone use it")]
pub const EXPIRED_TOKEN: &str = "ZXhwaXJlZC10b2tlbg";

/// A token `Logout` answers `UNAVAILABLE` for.
pub const FAILING_TOKEN: &str = "ZmFpbGluZy10b2tlbg";

/// The login token `CompleteLogin` grants a session for.
pub const LOGIN_TOKEN: &str = "bG9naW4tdG9rZW4";

/// The `state` of the `oidc` provider's authorise URL.
#[allow(dead_code, reason = "tests/login.rs alone uses it")]
pub const OIDC_STATE: &str = "c3RhdGUtb2YtdGhlLWZsb3c";

/// The authorisation code the `oidc` provider's `CompleteLogin` grants a session for.
#[allow(dead_code, reason = "tests/login.rs alone uses it")]
pub const OIDC_CODE: &str = "b2lkYy1jb2Rl";

/// The device challenge's user code.
pub const USER_CODE: &str = "WDJB-MJHT";

/// The device challenge's verification URL.
pub const VERIFY_URL: &str = "https://github.com/login/device";

/// The device challenge's request description.
pub const DESCRIPTION: &str = "Sign-in request from the mintswarm CLI on testhost at 12:00 UTC";

/// The host confirmation code `BeginHostConfirm` answers.
#[allow(dead_code, reason = "tests/admin.rs alone uses it")]
pub const HOST_CODE: &str = "aG9zdC1jb25maXJtLWNvZGU";

/// The pending head commit of `GetAcceptedState`'s default branch.
#[allow(dead_code, reason = "tests/admin.rs alone uses it")]
pub const PENDING_COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";

/// The pending diff of `GetAcceptedState`'s default branch, cut short: an ESC sequence on its
/// second line.
#[allow(dead_code, reason = "tests/admin.rs alone uses it")]
pub const DIFF: &str = "-* @acme/core\n+* @acme/core \u{1b}[8m@mallory\n";

/// The original length, in bytes, of the cut diff.
#[allow(dead_code, reason = "tests/admin.rs alone uses it")]
pub const DIFF_LENGTH: u32 = 4096;

/// The resulting owners of [`AcceptedMode::Owners`].
#[allow(dead_code, reason = "tests/admin.rs alone uses it")]
pub const RESULTING_OWNERS: [&str; 2] = ["octocat", "acme/core"];

/// When an opened admin window closes, in seconds since the epoch: 2027-01-01T02:00:00Z.
#[allow(dead_code, reason = "tests/admin.rs alone uses it")]
pub const CLOSES_AT: i64 = 1_798_768_800;

/// One request the stub received, by its RPC.
#[derive(Debug)]
pub enum Logged {
    ListProjects(ListProjectsRequest),
    ListItems(ListItemsRequest),
    GetItem(GetItemRequest),
    ListPulls(ListPullsRequest),
    GetPull(GetPullRequest),
    ListJobs(ListJobsRequest),
    GetJob(GetJobRequest),
    ListStageRuns(ListStageRunsRequest),
    DraftTicket(DraftTicketRequest),
    ValidateTicket(ValidateTicketRequest),
    SearchTickets(SearchTicketsRequest),
    SubmitTicket(SubmitTicketRequest),
    ListProviders(ListProvidersRequest),
    BeginLogin(BeginLoginRequest),
    PollDeviceLogin(PollDeviceLoginRequest),
    CompleteLogin(CompleteLoginRequest),
    GetSession(GetSessionRequest),
    Logout(LogoutRequest),
    BeginLink(BeginLinkRequest),
    PollDeviceLink(PollDeviceLinkRequest),
    Unlink(UnlinkRequest),
    BeginFreshSignIn(BeginFreshSignInRequest),
    PollFreshSignIn(PollFreshSignInRequest),
    CompleteFreshSignIn(CompleteFreshSignInRequest),
    GetLink(GetLinkRequest),
    BeginHostConfirm(BeginHostConfirmRequest),
    GetAcceptedState(GetAcceptedStateRequest),
    AcceptOwners(AcceptOwnersRequest),
    GetReport(GetReportRequest),
}

/// What `GetAcceptedState`'s default branch holds pending.
#[allow(dead_code, reason = "tests/admin.rs alone uses it")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AcceptedMode {
    /// The cut diff [`DIFF`].
    #[default]
    Diff,
    /// The [`RESULTING_OWNERS`], for a branch with no accepted state yet.
    Owners,
    /// Nothing.
    Nothing,
}

/// The stub's admin window and accepted state.
#[derive(Debug, Clone)]
struct Admin {
    /// The provider of `GetSession`'s session.
    provider: String,
    /// The open window's purpose, `None` while it is closed.
    window: Option<ActionKind>,
    /// The `GetSession` after `BeginHostConfirm` that opens the window, and the code's expiry
    /// in seconds from its `BeginHostConfirm`.
    host: (u32, i64),
    /// The purpose of the host confirmation begun, and the `GetSession` calls since.
    confirming: Option<(ActionKind, u32)>,
    /// What the default branch holds pending.
    accepted: AcceptedMode,
    /// The default branch's `accept_owners` availability.
    availability: AvailabilityState,
    /// Whether an `oidc` `BeginFreshSignIn` answers a redirect, not a device challenge.
    fresh_redirect: bool,
    /// The state of the link `GetLink` answers, `None` for no link.
    link: Option<LinkState>,
}

impl Default for Admin {
    fn default() -> Self {
        Self {
            provider: "github".to_owned(),
            window: None,
            host: (1, 600),
            confirming: None,
            accepted: AcceptedMode::default(),
            availability: AvailabilityState::Act,
            fresh_redirect: false,
            link: None,
        }
    }
}

/// How the stub's link flow answers.
#[allow(dead_code, reason = "tests/link.rs alone uses it")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LinkMode {
    /// `pending`, then the link of `octocat`.
    #[default]
    Granted,
    /// `pending`, then `ALREADY_EXISTS`: the account is linked to another identity.
    Taken,
    /// `UNAVAILABLE`, then `NOT_FOUND`: a grant spent the handle.
    Spent,
    /// A challenge that expires in 1 s, `pending` always.
    Slow,
}

impl Logged {
    /// The RPC's name and the request's binary encoding.
    fn parts(&self) -> (&'static str, Vec<u8>) {
        match self {
            Self::ListProjects(request) => ("ListProjects", request.encode_to_vec()),
            Self::ListItems(request) => ("ListItems", request.encode_to_vec()),
            Self::GetItem(request) => ("GetItem", request.encode_to_vec()),
            Self::ListPulls(request) => ("ListPulls", request.encode_to_vec()),
            Self::GetPull(request) => ("GetPull", request.encode_to_vec()),
            Self::ListJobs(request) => ("ListJobs", request.encode_to_vec()),
            Self::GetJob(request) => ("GetJob", request.encode_to_vec()),
            Self::ListStageRuns(request) => ("ListStageRuns", request.encode_to_vec()),
            Self::DraftTicket(request) => ("DraftTicket", request.encode_to_vec()),
            Self::ValidateTicket(request) => ("ValidateTicket", request.encode_to_vec()),
            Self::SearchTickets(request) => ("SearchTickets", request.encode_to_vec()),
            Self::SubmitTicket(request) => ("SubmitTicket", request.encode_to_vec()),
            Self::ListProviders(request) => ("ListProviders", request.encode_to_vec()),
            Self::BeginLogin(request) => ("BeginLogin", request.encode_to_vec()),
            Self::PollDeviceLogin(request) => ("PollDeviceLogin", request.encode_to_vec()),
            Self::CompleteLogin(request) => ("CompleteLogin", request.encode_to_vec()),
            Self::GetSession(request) => ("GetSession", request.encode_to_vec()),
            Self::Logout(request) => ("Logout", request.encode_to_vec()),
            Self::BeginLink(request) => ("BeginLink", request.encode_to_vec()),
            Self::PollDeviceLink(request) => ("PollDeviceLink", request.encode_to_vec()),
            Self::Unlink(request) => ("Unlink", request.encode_to_vec()),
            Self::BeginFreshSignIn(request) => ("BeginFreshSignIn", request.encode_to_vec()),
            Self::PollFreshSignIn(request) => ("PollFreshSignIn", request.encode_to_vec()),
            Self::CompleteFreshSignIn(request) => ("CompleteFreshSignIn", request.encode_to_vec()),
            Self::GetLink(request) => ("GetLink", request.encode_to_vec()),
            Self::BeginHostConfirm(request) => ("BeginHostConfirm", request.encode_to_vec()),
            Self::GetAcceptedState(request) => ("GetAcceptedState", request.encode_to_vec()),
            Self::AcceptOwners(request) => ("AcceptOwners", request.encode_to_vec()),
            Self::GetReport(request) => ("GetReport", request.encode_to_vec()),
        }
    }
}

/// The stub's `ListProjects` answer; `next_page_token` stays empty.
pub fn projects() -> ListProjectsResponse {
    ListProjectsResponse {
        projects: vec![Project {
            project: "widgets".to_owned(),
            tracker_repository: "acme/widgets".to_owned(),
            ..Project::default()
        }],
        next_page_token: String::new(),
    }
}

/// The stub's `GetItem` answer; `admitted` stays false.
pub fn item() -> Item {
    Item {
        project: "widgets".to_owned(),
        repository: "acme/widgets".to_owned(),
        number: 42,
        short_title: "the item".to_owned(),
        ..Item::default()
    }
}

/// The stub's `ListItems` answer; `next_page_token` stays empty.
pub fn items() -> ListItemsResponse {
    ListItemsResponse {
        items: vec![item()],
        next_page_token: String::new(),
    }
}

/// The stub's `GetPull` answer; `draft` stays false.
pub fn pull() -> Pull {
    Pull {
        project: "widgets".to_owned(),
        repository: "acme/widgets".to_owned(),
        number: 7,
        head_branch: "feat/7-thing".to_owned(),
        ..Pull::default()
    }
}

/// The stub's `ListPulls` answer; `next_page_token` is set.
pub fn pulls() -> ListPullsResponse {
    ListPullsResponse {
        pulls: vec![pull()],
        next_page_token: "next".to_owned(),
    }
}

/// The stub's `GetJob` answer; `ready` stays false.
pub fn job() -> Job {
    Job {
        job: "job-1".to_owned(),
        project: "widgets".to_owned(),
        repository: "acme/widgets".to_owned(),
        ..Job::default()
    }
}

/// The stub's `ListJobs` answer; `next_page_token` stays empty.
pub fn jobs() -> ListJobsResponse {
    ListJobsResponse {
        jobs: vec![job()],
        next_page_token: String::new(),
    }
}

/// The stub's `ListStageRuns` answer; `next_page_token` stays empty.
pub fn runs() -> ListStageRunsResponse {
    ListStageRunsResponse {
        stage_runs: vec![StageRun {
            attempt: "attempt-1".to_owned(),
            job: "job-1".to_owned(),
            project: "widgets".to_owned(),
            ..StageRun::default()
        }],
        next_page_token: String::new(),
    }
}

/// One logged request, with its `x-mintswarm-client` and `authorization` values.
struct Entry {
    logged: Logged,
    client: Option<String>,
    #[allow(dead_code, reason = "tests/login.rs and tests/link.rs alone read it")]
    authorization: Option<String>,
}

/// Every request the stub received, in order.
type Log = Arc<Mutex<Vec<Entry>>>;

/// The text as an untruncated `UntrustedText`.
fn untrusted(text: &str) -> UntrustedText {
    UntrustedText {
        text: text.to_owned(),
        truncated: false,
        original_length: u32::try_from(text.len()).expect("a short text"),
    }
}

/// The stub's draft of `name`, in `state`, with `issue`.
fn draft_of(name: &str, state: TicketDraftState, issue: u64) -> TicketDraft {
    TicketDraft {
        name: name.to_owned(),
        etag: "e2".to_owned(),
        kind: "implementation".to_owned(),
        title: Some(untrusted("the ticket")),
        state: state as i32,
        issue,
        ..TicketDraft::default()
    }
}

/// The stub's `DraftTicket` answer to `request`: the draft it names, or `{parent}/ticketDrafts/d1`
/// on a create, with the request's content; `issue` stays 0.
pub fn drafted(request: &DraftTicketRequest) -> TicketDraft {
    let name = if request.name.is_empty() {
        format!("{}/ticketDrafts/d1", request.parent)
    } else {
        request.name.clone()
    };
    TicketDraft {
        name,
        etag: "e2".to_owned(),
        kind: request.kind.clone(),
        title: Some(untrusted(&request.title)),
        problem: Some(untrusted(&request.problem)),
        suggested_approach: Some(untrusted(&request.suggested_approach)),
        non_goals: Some(untrusted(&request.non_goals)),
        acceptance_criteria: request
            .acceptance_criteria
            .iter()
            .map(|text| untrusted(text))
            .collect(),
        components: request.components.clone(),
        parent: request.parent_issue,
        blocked_by: request.blocked_by.clone(),
        labels: request.labels.clone(),
        mintswarm_label: request.mintswarm_label,
        state: TicketDraftState::Draft as i32,
        ..TicketDraft::default()
    }
}

/// The stub's `ValidateTicket` answer for `name`: one finding and the draft.
pub fn validated(name: &str) -> ValidateTicketResponse {
    ValidateTicketResponse {
        findings: vec![TicketFinding {
            field: "problem".to_owned(),
            reason: "FIELD_EMPTY".to_owned(),
            message: "the problem is empty".to_owned(),
        }],
        draft: Some(draft_of(name, TicketDraftState::Draft, 0)),
    }
}

/// The stub's `SearchTickets` answer; `next_page_token` stays empty.
pub fn tickets() -> SearchTicketsResponse {
    SearchTicketsResponse {
        tickets: vec![Ticket {
            number: 12,
            kind: ItemKind::Plan as i32,
            title: Some(untrusted("a ticket")),
            short_title: "a ticket".to_owned(),
            url: "https://github.com/acme/widgets/issues/12".to_owned(),
            ..Ticket::default()
        }],
        next_page_token: String::new(),
    }
}

/// The stub's `SubmitTicket` answer for `name`: the draft submitted, filed as `issue`.
pub fn submitted(name: &str, issue: u64) -> TicketDraft {
    draft_of(name, TicketDraftState::Submitted, issue)
}

/// A refusal with `code`, `message` and the `ErrorInfo` reason `reason`.
fn refusal(code: Code, message: &str, reason: &str) -> Status {
    Status::with_error_details(
        code,
        message,
        ErrorDetails::with_error_info(reason, "mintswarm.dev", HashMap::new()),
    )
}

/// The refusal of a person's write, as the plane's `user_writes::refusal` builds it: an
/// `ActionRefusal` of `comment`, `link_broken` and [`REFUSED_URL`].
fn refused_write() -> Status {
    let message = "the write is refused; perform it on GitHub";
    let info = tonic_types::pb::ErrorInfo {
        reason: "ACTION_REFUSED".to_owned(),
        domain: "mintswarm.dev".to_owned(),
        metadata: HashMap::new(),
    };
    let detail = ActionRefusal {
        action: ActionKind::Comment as i32,
        reason: AvailabilityReason::LinkBroken as i32,
        url: REFUSED_URL.to_owned(),
    };
    let status = tonic_types::pb::Status {
        code: Code::PermissionDenied.into(),
        message: message.to_owned(),
        details: vec![
            prost_types::Any {
                type_url: "type.googleapis.com/google.rpc.ErrorInfo".to_owned(),
                value: info.encode_to_vec(),
            },
            prost_types::Any {
                type_url: format!("type.googleapis.com/{}", ActionRefusal::full_name()),
                value: detail.encode_to_vec(),
            },
        ],
    };
    Status::with_details(
        Code::PermissionDenied,
        message,
        status.encode_to_vec().into(),
    )
}

/// The plane's `confirm` refusal of `accept_owners`, as `accepted::confirm` builds it: an
/// `ErrorInfo` of `ACTION_REFUSED` with metadata `state` `confirm`, and an `ActionRefusal` of
/// `accept_owners` with no reason and no URL.
fn confirm_refusal() -> Status {
    let message = "accepting owners needs an open admin window; a fresh sign-in or a host \
                   confirmation opens it";
    let info = tonic_types::pb::ErrorInfo {
        reason: "ACTION_REFUSED".to_owned(),
        domain: "mintswarm.dev".to_owned(),
        metadata: HashMap::from([("state".to_owned(), "confirm".to_owned())]),
    };
    let detail = ActionRefusal {
        action: ActionKind::AcceptOwners as i32,
        reason: AvailabilityReason::Unspecified as i32,
        url: String::new(),
    };
    let status = tonic_types::pb::Status {
        code: Code::PermissionDenied.into(),
        message: message.to_owned(),
        details: vec![
            prost_types::Any {
                type_url: "type.googleapis.com/google.rpc.ErrorInfo".to_owned(),
                value: info.encode_to_vec(),
            },
            prost_types::Any {
                type_url: format!("type.googleapis.com/{}", ActionRefusal::full_name()),
                value: detail.encode_to_vec(),
            },
        ],
    };
    Status::with_details(
        Code::PermissionDenied,
        message,
        status.encode_to_vec().into(),
    )
}

/// The stub's admin window: open for `purpose` until [`CLOSES_AT`], or closed.
fn window(purpose: Option<ActionKind>) -> AdminWindow {
    match purpose {
        Some(purpose) => AdminWindow {
            open: true,
            purpose: purpose as i32,
            closes_at: Some(prost_types::Timestamp {
                seconds: CLOSES_AT,
                nanos: 0,
            }),
        },
        None => AdminWindow {
            open: false,
            purpose: ActionKind::Unspecified as i32,
            closes_at: None,
        },
    }
}

/// The stub's `GetAcceptedState` answer, its default branch holding `accepted` with the
/// `accept_owners` availability `availability`.
fn accepted_state(
    accepted: AcceptedMode,
    availability: AvailabilityState,
) -> GetAcceptedStateResponse {
    let change = match accepted {
        AcceptedMode::Diff => Some(pending_change::Change::Diff(UntrustedText {
            text: DIFF.to_owned(),
            truncated: true,
            original_length: DIFF_LENGTH,
        })),
        AcceptedMode::Owners => Some(pending_change::Change::ResultingOwners(Owners {
            logins: RESULTING_OWNERS
                .iter()
                .map(|&login| login.to_owned())
                .collect(),
        })),
        AcceptedMode::Nothing => None,
    };
    let reason = if availability == AvailabilityState::Hidden {
        AvailabilityReason::InsufficientRole
    } else {
        AvailabilityReason::Unspecified
    };
    GetAcceptedStateResponse {
        policy: Some(OwnershipPolicy {
            changes: OwnershipChanges::Reviewed as i32,
            bypass_by_owner: false,
        }),
        branches: vec![AcceptedBranchState {
            branch: AcceptedBranch::Default as i32,
            branch_name: "main".to_owned(),
            accepted_commit: "fedcba9876543210fedcba9876543210fedcba98".to_owned(),
            drift: String::new(),
            owners: Some(Owners {
                logins: vec!["acme/core".to_owned()],
            }),
            pending: change.map(|change| PendingChange {
                commit: PENDING_COMMIT.to_owned(),
                change: Some(change),
            }),
            rules: vec![
                BranchRule {
                    rule: BranchRuleKind::CodeOwnerReview as i32,
                    required: false,
                    source: RuleSource::Github as i32,
                },
                BranchRule {
                    rule: BranchRuleKind::DismissStaleApprovals as i32,
                    required: true,
                    source: RuleSource::Operator as i32,
                },
            ],
            accept_owners: Some(ActionAvailability {
                action: ActionKind::AcceptOwners as i32,
                state: availability as i32,
                url: String::new(),
                reason: reason as i32,
            }),
            code_owner_review_warning: true,
            provider_conflict: None,
        }],
    }
}

/// The service: logs the request with its `x-mintswarm-client` and `authorization` values,
/// then answers.
#[derive(Clone)]
struct Service {
    log: Log,
    issues: Arc<Mutex<HashMap<(String, String), u64>>>,
    providers: Arc<Mutex<Vec<String>>>,
    polls: Arc<Mutex<HashMap<String, u32>>>,
    link_mode: Arc<Mutex<LinkMode>>,
    availability: Arc<Mutex<Vec<ActionAvailability>>>,
    admin: Arc<Mutex<Admin>>,
}

impl Service {
    /// The stub's admin window and accepted state, to read or change.
    fn admin(&self) -> std::sync::MutexGuard<'_, Admin> {
        self.admin.lock().expect("the admin state is not poisoned")
    }

    /// The availability every item and pull request carries.
    fn availability(&self) -> Vec<ActionAvailability> {
        self.availability
            .lock()
            .expect("the availability is not poisoned")
            .clone()
    }

    /// The number of polls of `handle` so far, this one included.
    fn count_poll(&self, handle: &str) -> u32 {
        let mut polls = self.polls.lock().expect("the polls are not poisoned");
        let count = polls.entry(handle.to_owned()).or_insert(0);
        *count += 1;
        *count
    }

    /// Logs `request` as `wrap` makes it, with its client and authorization values, and
    /// returns its message and authorization value.
    fn logged<M: Clone>(
        &self,
        request: Request<M>,
        wrap: impl FnOnce(M) -> Logged,
    ) -> (M, Option<String>) {
        let value = |name: &str| {
            request
                .metadata()
                .get(name)
                .map(|value| value.to_str().expect("an ASCII value").to_owned())
        };
        let client = value("x-mintswarm-client");
        let authorization = value("authorization");
        let message = request.into_inner();
        self.log
            .lock()
            .expect("the log is not poisoned")
            .push(Entry {
                logged: wrap(message.clone()),
                client,
                authorization: authorization.clone(),
            });
        (message, authorization)
    }

    /// Logs `request` as `wrap` makes it, with its client value, and returns its message.
    /// Opens the window for every purpose and gives the session with it open.
    fn window_opened(&self) -> Session {
        let mut admin = self.admin();
        admin.window = Some(ActionKind::Unspecified);
        Session {
            id: "session-1".to_owned(),
            provider: admin.provider.clone(),
            current: true,
            interactive: true,
            admin_window: Some(window(admin.window)),
            ..Session::default()
        }
    }

    fn record<M: Clone>(&self, request: Request<M>, wrap: impl FnOnce(M) -> Logged) -> M {
        self.logged(request, wrap).0
    }
}

#[tonic::async_trait]
impl ObserveService for Service {
    async fn list_projects(
        &self,
        request: Request<ListProjectsRequest>,
    ) -> Result<Response<ListProjectsResponse>, Status> {
        self.record(request, Logged::ListProjects);
        Ok(Response::new(projects()))
    }

    async fn list_items(
        &self,
        request: Request<ListItemsRequest>,
    ) -> Result<Response<ListItemsResponse>, Status> {
        self.record(request, Logged::ListItems);
        let mut answer = items();
        for item in &mut answer.items {
            item.availability = self.availability();
        }
        Ok(Response::new(answer))
    }

    async fn get_item(&self, request: Request<GetItemRequest>) -> Result<Response<Item>, Status> {
        let request = self.record(request, Logged::GetItem);
        if request.number == MISSING_ITEM {
            return Err(refusal(Code::NotFound, "no such item", "ITEM_NOT_FOUND"));
        }
        Ok(Response::new(Item {
            availability: self.availability(),
            ..item()
        }))
    }

    async fn list_pulls(
        &self,
        request: Request<ListPullsRequest>,
    ) -> Result<Response<ListPullsResponse>, Status> {
        self.record(request, Logged::ListPulls);
        let mut answer = pulls();
        for pull in &mut answer.pulls {
            pull.availability = self.availability();
        }
        Ok(Response::new(answer))
    }

    async fn get_pull(&self, request: Request<GetPullRequest>) -> Result<Response<Pull>, Status> {
        self.record(request, Logged::GetPull);
        Ok(Response::new(Pull {
            availability: self.availability(),
            ..pull()
        }))
    }

    async fn list_jobs(
        &self,
        request: Request<ListJobsRequest>,
    ) -> Result<Response<ListJobsResponse>, Status> {
        self.record(request, Logged::ListJobs);
        Ok(Response::new(jobs()))
    }

    async fn get_job(&self, request: Request<GetJobRequest>) -> Result<Response<Job>, Status> {
        let request = self.record(request, Logged::GetJob);
        if request.job == BAD_JOB {
            return Err(Status::invalid_argument("bad job id"));
        }
        Ok(Response::new(job()))
    }

    async fn list_stage_runs(
        &self,
        request: Request<ListStageRunsRequest>,
    ) -> Result<Response<ListStageRunsResponse>, Status> {
        self.record(request, Logged::ListStageRuns);
        Ok(Response::new(runs()))
    }

    async fn get_budget(
        &self,
        _request: Request<GetBudgetRequest>,
    ) -> Result<Response<Budget>, Status> {
        Err(Status::unimplemented("the CLI has no budget command"))
    }

    async fn list_directives(
        &self,
        _request: Request<ListDirectivesRequest>,
    ) -> Result<Response<ListDirectivesResponse>, Status> {
        Err(Status::unimplemented("the CLI has no directive command"))
    }

    async fn list_warnings(
        &self,
        _request: Request<ListWarningsRequest>,
    ) -> Result<Response<ListWarningsResponse>, Status> {
        Err(Status::unimplemented("the CLI has no warning command"))
    }

    async fn list_review_log(
        &self,
        _request: Request<ListReviewLogRequest>,
    ) -> Result<Response<ListReviewLogResponse>, Status> {
        Err(Status::unimplemented("the CLI has no review log command"))
    }
}

#[tonic::async_trait]
impl IntakeService for Service {
    async fn draft_ticket(
        &self,
        request: Request<DraftTicketRequest>,
    ) -> Result<Response<TicketDraft>, Status> {
        let request = self.record(request, Logged::DraftTicket);
        if request.name.ends_with(STALE_DRAFT) {
            return Err(refusal(Code::Aborted, "the etag is stale", "ETAG_STALE"));
        }
        Ok(Response::new(drafted(&request)))
    }

    async fn validate_ticket(
        &self,
        request: Request<ValidateTicketRequest>,
    ) -> Result<Response<ValidateTicketResponse>, Status> {
        let request = self.record(request, Logged::ValidateTicket);
        if request.name.ends_with(MISSING_DRAFT) {
            return Err(refusal(Code::NotFound, "no such draft", "DRAFT_NOT_FOUND"));
        }
        Ok(Response::new(validated(&request.name)))
    }

    async fn search_tickets(
        &self,
        request: Request<SearchTicketsRequest>,
    ) -> Result<Response<SearchTicketsResponse>, Status> {
        self.record(request, Logged::SearchTickets);
        Ok(Response::new(tickets()))
    }

    async fn submit_ticket(
        &self,
        request: Request<SubmitTicketRequest>,
    ) -> Result<Response<TicketDraft>, Status> {
        let request = self.record(request, Logged::SubmitTicket);
        if request.name.ends_with(REFUSED_DRAFT) {
            return Err(refused_write());
        }
        let issue = {
            let mut issues = self.issues.lock().expect("the issues are not poisoned");
            let next = FIRST_ISSUE + u64::try_from(issues.len()).expect("a few issues");
            *issues
                .entry((request.session.clone(), request.request_id.clone()))
                .or_insert(next)
        };
        Ok(Response::new(submitted(&request.name, issue)))
    }
}

/// A session grant carrying [`SESSION_TOKEN`].
fn grant() -> SessionGrant {
    SessionGrant {
        session_id: "session-1".to_owned(),
        token: Some(Secret {
            value: SESSION_TOKEN.to_owned(),
        }),
        expires_at: Some(in_seconds(3600)),
        idle_limit: Some(prost_types::Duration {
            seconds: 600,
            nanos: 0,
        }),
    }
}

/// The time `seconds` from now.
fn in_seconds(seconds: i64) -> prost_types::Timestamp {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("the clock is past the epoch");
    prost_types::Timestamp {
        seconds: i64::try_from(now.as_secs()).expect("a recent time") + seconds,
        nanos: 0,
    }
}

/// The bearer value of `token`.
fn bearer(token: &str) -> String {
    format!("Bearer {token}")
}

#[tonic::async_trait]
impl AuthService for Service {
    async fn list_providers(
        &self,
        request: Request<ListProvidersRequest>,
    ) -> Result<Response<ListProvidersResponse>, Status> {
        self.record(request, Logged::ListProviders);
        let providers = self
            .providers
            .lock()
            .expect("the providers are not poisoned")
            .iter()
            .map(|id| Provider {
                id: id.clone(),
                display_name: id.clone(),
                kind: match id.as_str() {
                    "github" => WireKind::Github,
                    "oidc" => WireKind::Oidc,
                    _ => WireKind::Token,
                } as i32,
            })
            .collect();
        Ok(Response::new(ListProvidersResponse { providers }))
    }

    async fn begin_login(
        &self,
        request: Request<BeginLoginRequest>,
    ) -> Result<Response<BeginLoginResponse>, Status> {
        let request = self.record(request, Logged::BeginLogin);
        let challenge = |handle: bool, expires: i64| {
            begin_login_response::Start::Device(DeviceChallenge {
                user_code: USER_CODE.to_owned(),
                verification_url: VERIFY_URL.to_owned(),
                interval: Some(prost_types::Duration {
                    seconds: 1,
                    nanos: 0,
                }),
                expires_at: Some(in_seconds(expires)),
                handle: handle.then(|| Secret {
                    value: format!("handle-{}", request.provider),
                }),
                description: DESCRIPTION.to_owned(),
            })
        };
        let start = match request.provider.as_str() {
            "github" | "flaky" | "refused" => challenge(true, 60),
            "slow" => challenge(true, 1),
            "nohandle" => challenge(false, 60),
            "token" => begin_login_response::Start::Credentials(CredentialsExpected {}),
            "oidc" => begin_login_response::Start::Redirect(Redirect {
                url: format!(
                    "https://id.example.test/authorize?client_id=mintswarm&state={OIDC_STATE}&redirect_uri={}",
                    request.loopback_redirect_uri
                ),
            }),
            _ => return Err(Status::invalid_argument("no such provider")),
        };
        Ok(Response::new(BeginLoginResponse { start: Some(start) }))
    }

    async fn poll_device_login(
        &self,
        request: Request<PollDeviceLoginRequest>,
    ) -> Result<Response<PollDeviceLoginResponse>, Status> {
        let request = self.record(request, Logged::PollDeviceLogin);
        let handle = request
            .handle
            .map(|handle| handle.value)
            .unwrap_or_default();
        let count = self.count_poll(&handle);
        let pending = || poll_device_login_response::Result::Pending(DevicePending {});
        let granted = || poll_device_login_response::Result::Session(grant());
        let result = match (handle.as_str(), count) {
            ("handle-github", 1) | ("handle-slow", _) => pending(),
            ("handle-flaky", 1) => return Err(Status::unavailable("try again")),
            ("handle-github" | "handle-flaky", _) => granted(),
            ("handle-refused", _) => return Err(Status::invalid_argument("refused")),
            _ => return Err(Status::not_found("no such login")),
        };
        Ok(Response::new(PollDeviceLoginResponse {
            result: Some(result),
        }))
    }

    async fn complete_login(
        &self,
        request: Request<CompleteLoginRequest>,
    ) -> Result<Response<CompleteLoginResponse>, Status> {
        let request = self.record(request, Logged::CompleteLogin);
        match request.credentials {
            Some(complete_login_request::Credentials::Token(token))
                if token.value == LOGIN_TOKEN =>
            {
                Ok(Response::new(CompleteLoginResponse {
                    session: Some(grant()),
                }))
            }
            Some(complete_login_request::Credentials::Redirect(redirect))
                if redirect
                    .code
                    .as_ref()
                    .is_some_and(|code| code.value == OIDC_CODE)
                    && redirect.state == OIDC_STATE =>
            {
                Ok(Response::new(CompleteLoginResponse {
                    session: Some(grant()),
                }))
            }
            _ => Err(Status::unauthenticated("the login token is not valid")),
        }
    }

    async fn get_session(
        &self,
        request: Request<GetSessionRequest>,
    ) -> Result<Response<GetSessionResponse>, Status> {
        let (_, authorization) = self.logged(request, Logged::GetSession);
        if authorization != Some(bearer(SESSION_TOKEN)) {
            return Err(Status::unauthenticated("no session"));
        }
        let mut admin = self.admin();
        if let Some((purpose, polls)) = admin.confirming {
            let polls = polls + 1;
            if polls >= admin.host.0 {
                admin.window = Some(purpose);
                admin.confirming = None;
            } else {
                admin.confirming = Some((purpose, polls));
            }
        }
        Ok(Response::new(GetSessionResponse {
            session: Some(Session {
                id: "session-1".to_owned(),
                provider: admin.provider.clone(),
                current: true,
                interactive: true,
                admin_window: Some(window(admin.window)),
                ..Session::default()
            }),
        }))
    }

    async fn list_sessions(
        &self,
        _request: Request<ListSessionsRequest>,
    ) -> Result<Response<ListSessionsResponse>, Status> {
        Err(Status::unimplemented("the CLI lists no sessions"))
    }

    async fn revoke_session(
        &self,
        _request: Request<RevokeSessionRequest>,
    ) -> Result<Response<RevokeSessionResponse>, Status> {
        Err(Status::unimplemented("the CLI revokes no sessions"))
    }

    async fn logout(
        &self,
        request: Request<LogoutRequest>,
    ) -> Result<Response<LogoutResponse>, Status> {
        let (_, authorization) = self.logged(request, Logged::Logout);
        match authorization {
            Some(value) if value == bearer(SESSION_TOKEN) => Ok(Response::new(LogoutResponse {})),
            Some(value) if value == bearer(FAILING_TOKEN) => {
                Err(Status::unavailable("the database is unreachable"))
            }
            _ => Err(Status::unauthenticated("no session")),
        }
    }

    async fn begin_link(
        &self,
        request: Request<BeginLinkRequest>,
    ) -> Result<Response<BeginLinkResponse>, Status> {
        let (_, authorization) = self.logged(request, Logged::BeginLink);
        if authorization != Some(bearer(SESSION_TOKEN)) {
            return Err(Status::unauthenticated("no session"));
        }
        let mode = *self.link_mode.lock().expect("the mode is not poisoned");
        let expires = if mode == LinkMode::Slow { 1 } else { 60 };
        let challenge = DeviceChallenge {
            user_code: USER_CODE.to_owned(),
            verification_url: VERIFY_URL.to_owned(),
            interval: Some(prost_types::Duration {
                seconds: 1,
                nanos: 0,
            }),
            expires_at: Some(in_seconds(expires)),
            handle: Some(Secret {
                value: LINK_HANDLE.to_owned(),
            }),
            description: String::new(),
        };
        Ok(Response::new(BeginLinkResponse {
            start: Some(begin_link_response::Start::Device(challenge)),
        }))
    }

    async fn poll_device_link(
        &self,
        request: Request<PollDeviceLinkRequest>,
    ) -> Result<Response<PollDeviceLinkResponse>, Status> {
        let request = self.record(request, Logged::PollDeviceLink);
        let handle = request
            .handle
            .map(|handle| handle.value)
            .unwrap_or_default();
        if handle != LINK_HANDLE {
            return Err(Status::not_found("no such link"));
        }
        let count = self.count_poll(&handle);
        let mode = *self.link_mode.lock().expect("the mode is not poisoned");
        let pending = poll_device_link_response::Result::Pending(DevicePending {});
        let result = match (mode, count) {
            (LinkMode::Granted | LinkMode::Taken, 1) | (LinkMode::Slow, _) => pending,
            (LinkMode::Granted, _) => poll_device_link_response::Result::Link(Link {
                state: LinkState::Active as i32,
                login: "octocat".to_owned(),
                github_user_id: 1,
            }),
            (LinkMode::Taken, _) => {
                return Err(Status::already_exists(
                    "the GitHub account is linked to another identity",
                ));
            }
            (LinkMode::Spent, 1) => return Err(Status::unavailable("try again")),
            (LinkMode::Spent, _) => return Err(Status::not_found("no such link")),
        };
        Ok(Response::new(PollDeviceLinkResponse {
            result: Some(result),
        }))
    }

    async fn complete_link(
        &self,
        _request: Request<CompleteLinkRequest>,
    ) -> Result<Response<CompleteLinkResponse>, Status> {
        Err(Status::unimplemented("the CLI does not link"))
    }

    async fn unlink(
        &self,
        request: Request<UnlinkRequest>,
    ) -> Result<Response<UnlinkResponse>, Status> {
        let (_, authorization) = self.logged(request, Logged::Unlink);
        if authorization != Some(bearer(SESSION_TOKEN)) {
            return Err(Status::unauthenticated("no session"));
        }
        Ok(Response::new(UnlinkResponse {}))
    }

    async fn get_link(
        &self,
        request: Request<GetLinkRequest>,
    ) -> Result<Response<GetLinkResponse>, Status> {
        let (_, authorization) = self.logged(request, Logged::GetLink);
        if authorization != Some(bearer(SESSION_TOKEN)) {
            return Err(Status::unauthenticated("no session"));
        }
        let link = self.admin().link.map(|state| Link {
            state: state as i32,
            login: "octocat".to_owned(),
            github_user_id: 1,
        });
        Ok(Response::new(GetLinkResponse { link }))
    }

    async fn begin_fresh_sign_in(
        &self,
        request: Request<BeginFreshSignInRequest>,
    ) -> Result<Response<BeginFreshSignInResponse>, Status> {
        let (request, authorization) = self.logged(request, Logged::BeginFreshSignIn);
        if authorization != Some(bearer(SESSION_TOKEN)) {
            return Err(Status::unauthenticated("no session"));
        }
        if request.provider == "oidc" && self.admin().fresh_redirect {
            return Ok(Response::new(BeginFreshSignInResponse {
                start: Some(begin_fresh_sign_in_response::Start::Redirect(Redirect {
                    url: format!(
                        "https://id.example.test/authorize?client_id=mintswarm&prompt=login&max_age=0&state={OIDC_STATE}&redirect_uri={}",
                        request.loopback_redirect_uri
                    ),
                })),
            }));
        }
        let challenge = DeviceChallenge {
            user_code: USER_CODE.to_owned(),
            verification_url: VERIFY_URL.to_owned(),
            interval: Some(prost_types::Duration {
                seconds: 1,
                nanos: 0,
            }),
            expires_at: Some(in_seconds(60)),
            handle: Some(Secret {
                value: format!("fresh-{}", request.provider),
            }),
            description: String::new(),
        };
        Ok(Response::new(BeginFreshSignInResponse {
            start: Some(begin_fresh_sign_in_response::Start::Device(challenge)),
        }))
    }

    async fn poll_fresh_sign_in(
        &self,
        request: Request<PollFreshSignInRequest>,
    ) -> Result<Response<PollFreshSignInResponse>, Status> {
        let request = self.record(request, Logged::PollFreshSignIn);
        let handle = request
            .handle
            .map(|handle| handle.value)
            .unwrap_or_default();
        if !handle.starts_with("fresh-") {
            return Err(Status::not_found("no such fresh sign-in"));
        }
        if self.count_poll(&handle) == 1 {
            return Ok(Response::new(PollFreshSignInResponse {
                result: Some(poll_fresh_sign_in_response::Result::Pending(
                    DevicePending {},
                )),
            }));
        }
        Ok(Response::new(PollFreshSignInResponse {
            result: Some(poll_fresh_sign_in_response::Result::Session(
                self.window_opened(),
            )),
        }))
    }

    async fn complete_fresh_sign_in(
        &self,
        request: Request<CompleteFreshSignInRequest>,
    ) -> Result<Response<CompleteFreshSignInResponse>, Status> {
        let (request, authorization) = self.logged(request, Logged::CompleteFreshSignIn);
        let redirected = request.redirect.is_some_and(|redirect| {
            redirect
                .code
                .as_ref()
                .is_some_and(|code| code.value == OIDC_CODE)
                && redirect.state == OIDC_STATE
        });
        if authorization != Some(bearer(SESSION_TOKEN)) || !redirected {
            return Err(Status::unauthenticated("the fresh sign-in is not valid"));
        }
        Ok(Response::new(CompleteFreshSignInResponse {
            session: Some(self.window_opened()),
        }))
    }

    async fn begin_host_confirm(
        &self,
        request: Request<BeginHostConfirmRequest>,
    ) -> Result<Response<BeginHostConfirmResponse>, Status> {
        let request = self.record(request, Logged::BeginHostConfirm);
        let purpose = ActionKind::try_from(request.purpose)
            .map_err(|_| Status::invalid_argument("no such purpose"))?;
        let mut admin = self.admin();
        admin.confirming = Some((purpose, 0));
        Ok(Response::new(BeginHostConfirmResponse {
            code: HOST_CODE.to_owned(),
            expires_at: Some(in_seconds(admin.host.1)),
        }))
    }

    async fn get_accepted_state(
        &self,
        request: Request<GetAcceptedStateRequest>,
    ) -> Result<Response<GetAcceptedStateResponse>, Status> {
        self.record(request, Logged::GetAcceptedState);
        let admin = self.admin();
        Ok(Response::new(accepted_state(
            admin.accepted,
            admin.availability,
        )))
    }

    async fn accept_owners(
        &self,
        request: Request<AcceptOwnersRequest>,
    ) -> Result<Response<AcceptOwnersResponse>, Status> {
        self.record(request, Logged::AcceptOwners);
        match self.admin().window {
            Some(ActionKind::AcceptOwners | ActionKind::Unspecified) => {
                Ok(Response::new(AcceptOwnersResponse {}))
            }
            _ => Err(confirm_refusal()),
        }
    }
}

#[tonic::async_trait]
impl FactsService for Service {
    async fn list_facts(
        &self,
        _request: Request<ListFactsRequest>,
    ) -> Result<Response<ListFactsResponse>, Status> {
        Err(Status::unimplemented("the CLI has no facts list command"))
    }

    async fn get_totals(
        &self,
        _request: Request<GetTotalsRequest>,
    ) -> Result<Response<GetTotalsResponse>, Status> {
        Err(Status::unimplemented("the CLI has no totals command"))
    }

    async fn get_report(
        &self,
        request: Request<GetReportRequest>,
    ) -> Result<Response<GetReportResponse>, Status> {
        let request = self.record(request, Logged::GetReport);
        match request.window.as_str() {
            REFUSE_INVALID => Err(refusal(
                Code::InvalidArgument,
                "the window is malformed",
                "WINDOW_INVALID",
            )),
            REFUSE_UNAUTHENTICATED => Err(Status::unauthenticated("a session is needed")),
            REFUSE_DENIED => Err(Status::permission_denied("the report is not yours")),
            REFUSE_UNAVAILABLE => Err(Status::unavailable("the facts table is down")),
            _ => Ok(Response::new(GetReportResponse {
                text: REPORT_TEXT.to_owned(),
            })),
        }
    }
}

/// A served stub; stops when dropped.
pub struct Stub {
    addr: SocketAddr,
    log: Log,
    #[allow(dead_code, reason = "tests/login.rs alone sets it")]
    providers: Arc<Mutex<Vec<String>>>,
    #[allow(dead_code, reason = "tests/link.rs alone sets it")]
    link_mode: Arc<Mutex<LinkMode>>,
    #[allow(dead_code, reason = "tests/availability.rs alone sets it")]
    availability: Arc<Mutex<Vec<ActionAvailability>>>,
    #[allow(dead_code, reason = "tests/admin.rs alone sets it")]
    admin: Arc<Mutex<Admin>>,
    _stop: oneshot::Sender<()>,
}

impl Stub {
    /// Serves the stub on `127.0.0.1:0`.
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("a loopback port is free");
        let addr = listener.local_addr().expect("the listener has an address");
        let log = Arc::new(Mutex::new(Vec::new()));
        let providers = Arc::new(Mutex::new(vec!["github".to_owned()]));
        let link_mode = Arc::new(Mutex::new(LinkMode::default()));
        let availability = Arc::new(Mutex::new(Vec::new()));
        let admin = Arc::new(Mutex::new(Admin::default()));
        let service = Service {
            log: Arc::clone(&log),
            issues: Arc::new(Mutex::new(HashMap::new())),
            providers: Arc::clone(&providers),
            polls: Arc::new(Mutex::new(HashMap::new())),
            link_mode: Arc::clone(&link_mode),
            availability: Arc::clone(&availability),
            admin: Arc::clone(&admin),
        };
        let (stop, stopped) = oneshot::channel::<()>();
        tokio::spawn(
            Server::builder()
                .add_service(ObserveServiceServer::new(service.clone()))
                .add_service(IntakeServiceServer::new(service.clone()))
                .add_service(AuthServiceServer::new(service.clone()))
                .add_service(FactsServiceServer::new(service))
                .serve_with_incoming_shutdown(TcpListenerStream::new(listener), async {
                    let _ = stopped.await;
                }),
        );
        Self {
            addr,
            log,
            providers,
            link_mode,
            availability,
            admin,
            _stop: stop,
        }
    }

    /// The stub's address as the config's `address`.
    pub fn address(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// Every request of `rpc` the stub received, in order, each with its
    /// `x-mintswarm-client` value.
    pub fn requests<M: Message + Default>(&self, rpc: &str) -> Vec<(M, Option<String>)> {
        let log = self.log.lock().expect("the log is not poisoned");
        log.iter()
            .filter_map(|entry| {
                let (name, bytes) = entry.logged.parts();
                (name == rpc).then(|| {
                    let message =
                        M::decode(bytes.as_slice()).expect("the request decodes as its own type");
                    (message, entry.client.clone())
                })
            })
            .collect()
    }

    /// The one request the stub received, which must be of `rpc`, with its
    /// `x-mintswarm-client` value.
    pub fn single_with_client<M: Message + Default>(&self, rpc: &str) -> (M, Option<String>) {
        let total = self.log.lock().expect("the log is not poisoned").len();
        let mut requests = self.requests(rpc);
        assert_eq!(total, 1, "exactly one request");
        assert_eq!(requests.len(), 1, "the request's RPC is {rpc}");
        requests.remove(0)
    }

    /// The one request the stub received, which must be of `rpc`.
    pub fn single<M: Message + Default>(&self, rpc: &str) -> M {
        self.single_with_client(rpc).0
    }
}

#[allow(
    dead_code,
    reason = "some test files alone use them, and every test crate compiles the whole stub"
)]
impl Stub {
    /// Sets how the link flow answers.
    pub fn set_link_mode(&self, mode: LinkMode) {
        *self.link_mode.lock().expect("the mode is not poisoned") = mode;
    }

    /// Sets the availability every item and pull request carries.
    pub fn set_availability(&self, entries: Vec<ActionAvailability>) {
        *self
            .availability
            .lock()
            .expect("the availability is not poisoned") = entries;
    }

    /// Sets the providers `ListProviders` answers.
    pub fn set_providers(&self, ids: &[&str]) {
        *self
            .providers
            .lock()
            .expect("the providers are not poisoned") =
            ids.iter().map(|&id| id.to_owned()).collect();
    }

    /// The stub's admin window and accepted state, to change.
    fn admin(&self) -> std::sync::MutexGuard<'_, Admin> {
        self.admin.lock().expect("the admin state is not poisoned")
    }

    /// Sets the provider of `GetSession`'s session.
    pub fn set_session_provider(&self, provider: &str) {
        provider.clone_into(&mut self.admin().provider);
    }

    /// Opens the admin window for `purpose`, `ACTION_KIND_UNSPECIFIED` for every purpose, or
    /// closes it with `None`.
    pub fn set_admin_window(&self, purpose: Option<ActionKind>) {
        self.admin().window = purpose;
    }

    /// Sets the `GetSession` after `BeginHostConfirm` that opens the window, from 1, and the
    /// code's expiry in seconds.
    pub fn set_host_confirm(&self, after_polls: u32, expires_in: i64) {
        self.admin().host = (after_polls, expires_in);
    }

    /// Sets what `GetAcceptedState`'s default branch holds pending.
    pub fn set_accepted(&self, mode: AcceptedMode) {
        self.admin().accepted = mode;
    }

    /// Sets the default branch's `accept_owners` availability.
    pub fn set_accept_availability(&self, state: AvailabilityState) {
        self.admin().availability = state;
    }

    /// Makes an `oidc` `BeginFreshSignIn` answer a redirect, as for an issuer with no device
    /// grant.
    pub fn set_fresh_redirect(&self) {
        self.admin().fresh_redirect = true;
    }

    /// Sets the state of the link `GetLink` answers, `None` for no link.
    pub fn set_link_state(&self, state: Option<LinkState>) {
        self.admin().link = state;
    }

    /// The stub's origin, which keys the CLI's stored session.
    pub fn origin(&self) -> String {
        self.address()
    }

    /// The number of requests the stub received, of any RPC.
    pub fn total(&self) -> usize {
        self.log.lock().expect("the log is not poisoned").len()
    }

    /// The RPC names of every request the stub received, in order.
    pub fn rpcs(&self) -> Vec<&'static str> {
        let log = self.log.lock().expect("the log is not poisoned");
        log.iter().map(|entry| entry.logged.parts().0).collect()
    }

    /// The `authorization` value of every request of `rpc` the stub received, in order.
    pub fn authorizations(&self, rpc: &str) -> Vec<Option<String>> {
        let log = self.log.lock().expect("the log is not poisoned");
        log.iter()
            .filter(|entry| entry.logged.parts().0 == rpc)
            .map(|entry| entry.authorization.clone())
            .collect()
    }
}

/// The fake keychain tool, `security` and `secret-tool` alike: it logs its argv, keeps one
/// entry in a state file, takes a token on stdin as each tool does, and prints the entry and a
/// newline on a read, as `security -w` does.
#[allow(dead_code, reason = "tests/login.rs alone uses it")]
const FAKE_TOOL: &str = r#"#!/bin/sh
PATH=/usr/bin:/bin
echo "$*" >> 'ARGV'
case "$1" in
  -i) read -r line; printf '%s' "${line##* }" > 'STATE' ;;
  store) cat > 'STATE' ;;
  find-generic-password|lookup) [ -s 'STATE' ] || exit 44; cat 'STATE'; echo ;;
  delete-generic-password|clear) [ -e 'STATE' ] || exit 44; rm -f 'STATE' ;;
  *) exit 2 ;;
esac
"#;

/// A temporary `HOME` and `XDG_CONFIG_HOME` for the binary, so a developer's own config is
/// never read, and a `PATH` of its own `bin` directory, empty unless [`Home::fake_keychain`]
/// fills it, so no test reaches the developer's keychain.
pub struct Home {
    dir: tempfile::TempDir,
}

impl Home {
    /// A new, empty home.
    pub fn new() -> Self {
        let home = Self {
            dir: tempfile::tempdir().expect("a temporary directory"),
        };
        std::fs::create_dir_all(home.bin()).expect("the bin directory is created");
        home
    }

    /// The only directory on the binary's `PATH`.
    fn bin(&self) -> PathBuf {
        self.dir.path().join("bin")
    }

    /// The `HOME` the binary runs with.
    pub fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    /// The `XDG_CONFIG_HOME` the binary runs with.
    fn xdg(&self) -> PathBuf {
        self.dir.path().join("xdg")
    }

    /// Writes `contents` at `path`, creating its directories, and returns `path`.
    pub fn write(&self, path: &Path, contents: &str) -> PathBuf {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).expect("the config directory is created");
        }
        std::fs::write(path, contents).expect("the config file is written");
        path.to_owned()
    }

    /// Writes `contents` as the config at the default path under `XDG_CONFIG_HOME`.
    pub fn write_default(&self, contents: &str) -> PathBuf {
        self.write(&self.xdg().join("mintswarm/cli.toml"), contents)
    }

    /// The binary with `args`, `PATH` and `HOME` set, and `XDG_CONFIG_HOME` set when `xdg`.
    fn command_with(&self, xdg: bool, args: &[&str]) -> tokio::process::Command {
        let mut command = tokio::process::Command::new(env!("CARGO_BIN_EXE_mintswarm"));
        command
            .args(args)
            .env("HOME", self.home())
            .env("PATH", self.bin());
        if xdg {
            command.env("XDG_CONFIG_HOME", self.xdg());
        } else {
            command.env_remove("XDG_CONFIG_HOME");
        }
        command
    }

    /// Runs the binary with `args`, with `HOME` set and `XDG_CONFIG_HOME` set when `xdg`.
    pub async fn run_with(&self, xdg: bool, args: &[&str]) -> Output {
        self.command_with(xdg, args)
            .output()
            .await
            .expect("the binary runs")
    }

    /// Runs the binary with `args`, with `HOME` and `XDG_CONFIG_HOME` set.
    pub async fn run(&self, args: &[&str]) -> Output {
        self.run_with(true, args).await
    }
}

#[allow(
    dead_code,
    reason = "tests/login.rs alone uses them, and every test crate compiles the whole stub"
)]
impl Home {
    /// Writes the fake `security` and `secret-tool` on the binary's `PATH`.
    pub fn fake_keychain(&self) {
        let script = FAKE_TOOL
            .replace("ARGV", &self.dir.path().join("argv").display().to_string())
            .replace(
                "STATE",
                &self.dir.path().join("keychain").display().to_string(),
            );
        for name in ["security", "secret-tool"] {
            let tool = self.bin().join(name);
            std::fs::write(&tool, &script).expect("the fake tool is written");
            std::fs::set_permissions(&tool, std::fs::Permissions::from_mode(0o755))
                .expect("the fake tool is executable");
        }
    }

    /// The fake keychain's entry, `None` when it holds none.
    pub fn keychain_entry(&self) -> Option<String> {
        std::fs::read_to_string(self.dir.path().join("keychain")).ok()
    }

    /// Every argv the fake tools ran with, one per line.
    pub fn tool_argv(&self) -> String {
        std::fs::read_to_string(self.dir.path().join("argv")).unwrap_or_default()
    }

    /// The CLI's tokens file under `XDG_CONFIG_HOME`.
    pub fn tokens_file(&self) -> PathBuf {
        self.xdg().join("mintswarm/cli/tokens.json")
    }

    /// Stores `token` for `origin` in the tokens file, as a write without a keychain does.
    pub fn store_token(&self, origin: &str, token: &str) {
        let entries = serde_json::json!({ origin: token });
        self.write(&self.tokens_file(), &entries.to_string());
    }

    /// The tokens file's entry for `origin`, `None` when there is none.
    pub fn stored_token(&self, origin: &str) -> Option<String> {
        let text = std::fs::read_to_string(self.tokens_file()).ok()?;
        let entries: HashMap<String, String> =
            serde_json::from_str(&text).expect("the tokens file parses");
        entries.get(origin).cloned()
    }

    /// The binary with `args`, with `PATH`, `HOME` and `XDG_CONFIG_HOME` set, to run as the
    /// caller wishes.
    pub fn command(&self, args: &[&str]) -> tokio::process::Command {
        self.command_with(true, args)
    }

    /// Runs the binary with `args` and `stdin` on its stdin.
    pub async fn run_stdin(&self, args: &[&str], stdin: &[u8]) -> Output {
        let mut child = self
            .command(args)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("the binary starts");
        let mut input = child.stdin.take().expect("the stdin is piped");
        input.write_all(stdin).await.expect("the stdin is written");
        drop(input);
        child.wait_with_output().await.expect("the binary runs")
    }
}

/// The class of the error line on `output`'s stderr, `mintswarm: CLASS: message`: the last
/// line that starts with `mintswarm: ` and is no `mintswarm: warning:` line.
pub fn class(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr);
    let rest = stderr
        .lines()
        .rev()
        .find(|line| line.starts_with("mintswarm: ") && !line.starts_with("mintswarm: warning:"))
        .and_then(|line| line.strip_prefix("mintswarm: "))
        .expect("stderr holds the error line");
    rest.split_once(": ")
        .map(|(class, _)| class)
        .unwrap_or(rest)
        .to_owned()
}
