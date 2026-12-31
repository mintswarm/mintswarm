//! The admin window and the accepted states: `session`, `admin-window open`, `accepted-state`
//! and `accept-owners`, over `AuthService`.
//!
//! `session` prints the stored session's `GetSession` answer, with its admin window, and
//! `accepted-state` a repository's `GetAcceptedState` answer, with each branch's rules and
//! where their values come from.
//!
//! The admin window opens one of four ways, chosen in this order by the kind of the session's
//! `provider` in `ListProviders` and by the purpose (see [`open_window`]):
//! - a `PROVIDER_KIND_GITHUB` provider gets its own fresh sign-in: one `BeginFreshSignIn` with
//!   the session's own provider, whose device challenge is shown and polled with
//!   `PollFreshSignIn` as `login` polls its own (see [`crate::auth`]);
//! - any other kind asking for an endpoint admin row, such as `branch-protection`, makes one
//!   `GetLink`: with an `active` link it gets the GitHub fresh sign-in through the first github
//!   provider `ListProviders` lists, whose callback checks the linked account; without one it
//!   ends with `FAILED_PRECONDITION` saying to run `mintswarm link`, before any
//!   `BeginFreshSignIn` or `BeginHostConfirm`, since only a GitHub fresh sign-in's window holds
//!   those rows;
//! - a `PROVIDER_KIND_OIDC` provider asking for a plane administration value, or for no
//!   purpose, gets its own fresh sign-in: by the device grant as a github one, or, when its
//!   issuer offers none, by a browser sign-in to a listener on 127.0.0.1 whose redirect is sent
//!   with `CompleteFreshSignIn`, as `login` waits for its own;
//! - any other kind, a provider missing from the list included, gets a host confirmation: one
//!   `BeginHostConfirm` for the purpose, whose code is shown with the `mintswarm-server confirm`
//!   line to run on the plane's host, and `GetSession` is then polled every 2 seconds until the
//!   window opens for the purpose, or the code expires.
//!
//! `admin-window open` opens it ahead of an action, and `accept-owners` opens it when the
//! branch's `accept_owners` availability is `confirm`, or when `AcceptOwners` refuses with the
//! `confirm` state. `accept-owners` first shows the branch's pending change on stderr, the
//! diff or the resulting owners, escaped by [`shown`], and asks for `yes` on stdin; the write
//! then carries the commit shown, and a `confirm` refusal sends it once more, for the same
//! commit, after the window is opened.
//!
//! `session` and `admin-window open` send the stored session unchecked, since their own first
//! call is `GetSession`; `accept-owners` keeps the check before its first call. All three need
//! a stored session and end with a usage error before any call without one.

use std::io::{IsTerminal as _, Write as _};
use std::time::{Duration, SystemTime};

use mintswarm_proto::auth::v1::auth_service_client::AuthServiceClient;
use mintswarm_proto::auth::v1::begin_fresh_sign_in_response::Start;
use mintswarm_proto::auth::v1::pending_change::Change;
use mintswarm_proto::auth::v1::poll_fresh_sign_in_response::Result as FreshPoll;
use mintswarm_proto::auth::v1::{
    AcceptOwnersRequest, AcceptOwnersResponse, AcceptedBranch, AcceptedBranchState, ActionKind,
    AvailabilityState, BeginFreshSignInRequest, BeginHostConfirmRequest,
    CompleteFreshSignInRequest, GetAcceptedStateRequest, GetLinkRequest, GetSessionRequest,
    LinkState, ListProvidersRequest, LoopbackRedirect, PendingChange, PollFreshSignInRequest,
    ProviderKind, Session,
};
use mintswarm_proto::common::v1::Secret;
use tonic::{Code, Status};

use crate::commands::{Connection, call, print, split_repository};
use crate::error::{Error, needs_confirm};
use crate::loopback::Loopback;
use crate::{Branch, Purpose, auth, availability};

/// How often the host confirmation's wait asks `GetSession` whether the window is open.
const HOST_POLL: Duration = Duration::from_secs(2);

/// The endpoint table's admin rows: the admin-level GitHub actions, which only a window a GitHub
/// fresh sign-in opened holds. The plane's own list is `admin_window::ENDPOINT_ADMIN_ROWS` in
/// `mintswarm-core`, which a test compares this one with.
const ENDPOINT_ADMIN_ROWS: [ActionKind; 5] = [
    ActionKind::BranchProtection,
    ActionKind::Rulesets,
    ActionKind::RepositorySettings,
    ActionKind::IssueTypes,
    ActionKind::IssueFields,
];

/// Prints the stored session's `GetSession` answer, with its admin window.
///
/// # Errors
///
/// [`Error::Usage`] when no session is stored, and otherwise the errors of [`call`].
pub async fn session(connection: Connection) -> Result<(), Error> {
    let connection = auth::signed_in(connection).await?;
    let answer = call(
        &connection,
        AuthServiceClient::new,
        |mut client| async move { client.get_session(GetSessionRequest {}).await },
    )
    .await?;
    print(&answer)
}

/// Opens the stored session's admin window, for `purpose` when it opens by host confirmation,
/// and prints the session with its window open.
///
/// # Errors
///
/// [`Error::Usage`] when no session is stored, or when the window opens by host confirmation
/// and no purpose is given; and otherwise the errors of [`open_window`].
pub async fn open(connection: Connection, purpose: Option<Purpose>) -> Result<(), Error> {
    let connection = auth::signed_in(connection).await?;
    let session = open_window(&connection, purpose.map(action), "admin-window open").await?;
    print(&session)
}

/// Prints the `GetAcceptedState` answer of `repository`, `OWNER/REPO`.
///
/// # Errors
///
/// [`Error::Usage`] for a repository that is not `OWNER/REPO`, before any call, and otherwise
/// the errors of [`call`].
pub async fn accepted_state(connection: Connection, repository: String) -> Result<(), Error> {
    split_repository(&repository)?;
    let request = GetAcceptedStateRequest { repository };
    let answer = call(
        &connection,
        AuthServiceClient::new,
        |mut client| async move { client.get_accepted_state(request).await },
    )
    .await?;
    print(&answer)
}

/// Shows the pending change of `repository`'s `branch`, asks for `yes`, opens the admin window
/// when it is needed and accepts the owners at the commit shown, then prints the empty answer.
///
/// # Errors
///
/// [`Error::Usage`] for a repository that is not `OWNER/REPO` or when no session is stored;
/// [`Error::Rpc`] with `FAILED_PRECONDITION` for a branch the answer lacks or with nothing
/// pending, `CANCELLED` when the answer is not `yes`, and `PERMISSION_DENIED` when
/// `accept_owners` is neither `act` nor `confirm`, each before any `AcceptOwners`;
/// [`Error::Internal`] for a pending change with neither a diff nor owners; and otherwise the
/// errors of [`call`] and [`open_window`].
pub async fn accept_owners(
    connection: Connection,
    repository: String,
    branch: Branch,
) -> Result<(), Error> {
    split_repository(&repository)?;
    let connection = auth::stored(connection).await?;
    let request = GetAcceptedStateRequest {
        repository: repository.clone(),
    };
    let answer = call(
        &connection,
        AuthServiceClient::new,
        |mut client| async move { client.get_accepted_state(request).await },
    )
    .await?;
    let wanted = accepted_branch(branch);
    let name = branch_name(branch);
    let state = answer
        .branches
        .into_iter()
        .find(|state| state.branch == wanted as i32)
        .ok_or_else(|| {
            Error::Rpc(Status::failed_precondition(format!(
                "{repository} has no {name} branch state, so there are no owners to accept"
            )))
        })?;
    let Some(pending) = state.pending.clone() else {
        return Err(Error::Rpc(Status::failed_precondition(format!(
            "nothing is pending on the {name} branch of {repository}, so there are no owners \
             to accept"
        ))));
    };
    show(&repository, &state, &pending)?;
    let question = format!(
        "Accept these owners for {} {} at {}? Type yes to accept: ",
        shown(&repository),
        shown(&state.branch_name),
        shown(&pending.commit)
    );
    if !ask(&question).await? {
        return Err(Error::Rpc(Status::cancelled(
            "declined, so no owners were accepted",
        )));
    }
    let offered = state.accept_owners.unwrap_or_default();
    let mut opened = false;
    match AvailabilityState::try_from(offered.state) {
        Ok(AvailabilityState::Act) => {}
        Ok(AvailabilityState::Confirm) => {
            open_window(&connection, Some(ActionKind::AcceptOwners), "accept-owners").await?;
            opened = true;
        }
        state => {
            let state = state
                .map(|state| state.as_str_name().to_owned())
                .unwrap_or_else(|_| offered.state.to_string());
            let reason = availability::reason_name(offered.reason)
                .map(|reason| format!(", reason {reason}"))
                .unwrap_or_default();
            return Err(Error::Rpc(Status::permission_denied(format!(
                "accepting owners is not offered to this session ({state}{reason}), so no \
                 owners were accepted"
            ))));
        }
    }
    let request = AcceptOwnersRequest {
        repository,
        branch: wanted as i32,
        commit: pending.commit,
    };
    let answer = match send_accept(&connection, request.clone()).await {
        Err(error) if !opened && needs_confirm(&error) => {
            open_window(&connection, Some(ActionKind::AcceptOwners), "accept-owners").await?;
            send_accept(&connection, request).await?
        }
        answer => answer?,
    };
    print(&answer)
}

/// One `AcceptOwners` with `request`.
async fn send_accept(
    connection: &Connection,
    request: AcceptOwnersRequest,
) -> Result<AcceptOwnersResponse, Error> {
    call(
        connection,
        AuthServiceClient::new,
        |mut client| async move { client.accept_owners(request).await },
    )
    .await
}

/// Writes the pending change of `state` to stderr: the diff, with a line when it was cut
/// short, or the resulting owners, then the Code Owners review warning when the plane sets it.
fn show(
    repository: &str,
    state: &AcceptedBranchState,
    pending: &PendingChange,
) -> Result<(), Error> {
    let mut stderr = std::io::stderr().lock();
    let place = format!(
        "{} branch {} at {}",
        shown(repository),
        shown(&state.branch_name),
        shown(&pending.commit)
    );
    match &pending.change {
        Some(Change::Diff(diff)) => {
            let _ = writeln!(stderr, "The owners change of {place}:");
            let text = shown(&diff.text);
            let _ = write!(stderr, "{text}");
            if !text.is_empty() && !text.ends_with('\n') {
                let _ = writeln!(stderr);
            }
            if diff.truncated {
                let _ = writeln!(
                    stderr,
                    "The change is cut short: {} of its {} bytes are shown.",
                    diff.text.len(),
                    diff.original_length
                );
            }
        }
        Some(Change::ResultingOwners(owners)) => {
            let _ = writeln!(
                stderr,
                "No owners are accepted yet; the owners of {place} would be:"
            );
            for login in &owners.logins {
                let _ = writeln!(stderr, "  {}", shown(login));
            }
        }
        None => {
            return Err(Error::Internal(
                "the plane's pending change holds neither a diff nor owners".to_owned(),
            ));
        }
    }
    if state.code_owner_review_warning {
        let _ = writeln!(
            stderr,
            "mintswarm: warning: the branch {} does not require Code Owners review on GitHub, \
             so the owners accepted are not enforced there",
            shown(&state.branch_name)
        );
    }
    Ok(())
}

/// Writes `question` to stderr and reads one line from stdin, then ends the prompt's line
/// unless a terminal echoed the answer's newline: whether the answer is `yes`.
async fn ask(question: &str) -> Result<bool, Error> {
    let mut stderr = std::io::stderr().lock();
    let _ = write!(stderr, "{question}");
    let _ = stderr.flush();
    drop(stderr);
    let line = auth::read_line().await?;
    // A terminal echoes the answer's newline; a pipe does not, so the line is ended here.
    if !std::io::stdin().is_terminal() || !line.ends_with('\n') {
        eprintln!();
    }
    Ok(is_yes(&line))
}

/// Whether `line` is an explicit yes: `yes`, trimmed, in any ASCII case. An empty line and the
/// end of input decline.
fn is_yes(line: &str) -> bool {
    line.trim().eq_ignore_ascii_case("yes")
}

/// Opens the admin window of the connection's session and gives the session with it open, in
/// the module docs' order: a github session's own fresh sign-in; for an endpoint admin row on
/// any other session, the GitHub fresh sign-in through its active link; an oidc session's own
/// fresh sign-in; else a host confirmation for `purpose`. `command` is the command a person
/// runs again when a flow ends.
///
/// # Errors
///
/// [`Error::Usage`] when the window opens by host confirmation and `purpose` is `None`, before
/// `BeginHostConfirm`; [`Error::Rpc`] with `FAILED_PRECONDITION` for an endpoint admin row on a
/// session of another kind without an active GitHub link, or on a plane that lists no github
/// provider, before any `BeginFreshSignIn`; [`Error::Internal`] when the plane's answer is
/// unusable, such as a device challenge without a handle or a host code without an expiry; the
/// poll's `NOT_FOUND`, an expired code and a browser sign-in that does not come back as
/// [`Error::Rpc`], each saying to run `command` again; and otherwise the errors of [`call`].
pub(crate) async fn open_window(
    connection: &Connection,
    purpose: Option<ActionKind>,
    command: &str,
) -> Result<Session, Error> {
    let session = current(connection).await?;
    let providers = call(
        connection,
        AuthServiceClient::new,
        |mut client| async move { client.list_providers(ListProvidersRequest {}).await },
    )
    .await?
    .providers;
    let own = providers
        .iter()
        .find(|provider| provider.id == session.provider)
        .map(|provider| provider.kind);
    if own == Some(ProviderKind::Github as i32) {
        return fresh_sign_in(connection, session.provider, command).await;
    }
    if let Some(row) = purpose.filter(|purpose| ENDPOINT_ADMIN_ROWS.contains(purpose)) {
        if !linked(connection).await? {
            return Err(Error::Rpc(Status::failed_precondition(format!(
                "{} needs a fresh GitHub sign-in through a GitHub link, and this session has no \
                 active link: run mintswarm link, then mintswarm {command} again",
                purpose_name(row)
            ))));
        }
        let github = providers
            .iter()
            .find(|provider| provider.kind == ProviderKind::Github as i32)
            .ok_or_else(|| {
                Error::Rpc(Status::failed_precondition(format!(
                    "{} needs a fresh GitHub sign-in, and the plane lists no github provider",
                    purpose_name(row)
                )))
            })?;
        return fresh_sign_in(connection, github.id.clone(), command).await;
    }
    if own == Some(ProviderKind::Oidc as i32) {
        return fresh_sign_in(connection, session.provider, command).await;
    }
    let purpose = purpose.ok_or_else(|| {
        Error::Usage(format!(
            "the session's provider {} opens the admin window by host confirmation, which needs \
             --purpose P",
            shown(&session.provider)
        ))
    })?;
    host_confirm(connection, purpose, command).await
}

/// Whether the connection's identity has an `active` GitHub link, from one `GetLink`.
async fn linked(connection: &Connection) -> Result<bool, Error> {
    let link = call(
        connection,
        AuthServiceClient::new,
        |mut client| async move { client.get_link(GetLinkRequest {}).await },
    )
    .await?
    .link;
    Ok(link.is_some_and(|link| link.state == LinkState::Active as i32))
}

/// The connection's session, from one `GetSession`.
async fn current(connection: &Connection) -> Result<Session, Error> {
    call(
        connection,
        AuthServiceClient::new,
        |mut client| async move { client.get_session(GetSessionRequest {}).await },
    )
    .await?
    .session
    .ok_or_else(|| Error::Internal("the plane's GetSession answer has no session".to_owned()))
}

/// The fresh sign-in with `provider`, giving the session with its window open: by device flow,
/// or by a browser sign-in to a listener on 127.0.0.1 whose redirect is sent with
/// `CompleteFreshSignIn`. The listener is opened before `BeginFreshSignIn`, which names it, and
/// closed on any answer but a redirect.
async fn fresh_sign_in(
    connection: &Connection,
    provider: String,
    command: &str,
) -> Result<Session, Error> {
    let loopback = Loopback::open()
        .await
        .map_err(|error| Error::Internal(format!("cannot listen on 127.0.0.1: {error}")))?;
    let begin = BeginFreshSignInRequest {
        provider: provider.clone(),
        loopback_redirect_uri: loopback.uri().to_owned(),
    };
    let started = call(
        connection,
        AuthServiceClient::new,
        |mut client| async move { client.begin_fresh_sign_in(begin).await },
    )
    .await?;
    match started.start {
        Some(Start::Device(challenge)) => {
            drop(loopback);
            auth::device(
                challenge,
                command,
                "Waiting for the fresh sign-in to be approved...",
                |handle| poll_fresh(connection, handle, command),
            )
            .await
        }
        Some(Start::Redirect(redirect)) => {
            let (state, code) = auth::redirected(&loopback, &redirect, command).await?;
            drop(loopback);
            let complete = CompleteFreshSignInRequest {
                provider,
                redirect: Some(LoopbackRedirect {
                    code: Some(Secret { value: code }),
                    state,
                }),
            };
            call(
                connection,
                AuthServiceClient::new,
                |mut client| async move { client.complete_fresh_sign_in(complete).await },
            )
            .await?
            .session
            .ok_or_else(|| {
                Error::Internal("the plane's CompleteFreshSignIn answer has no session".to_owned())
            })
        }
        None => Err(Error::Internal(
            "the plane's BeginFreshSignIn answer starts no fresh sign-in".to_owned(),
        )),
    }
}

/// One `PollFreshSignIn` with `handle`: `None` while pending, else the session with its window
/// open. `NOT_FOUND` says to run `mintswarm <command>` again.
async fn poll_fresh(
    connection: &Connection,
    handle: Secret,
    command: &str,
) -> Result<Option<Session>, Error> {
    let poll = PollFreshSignInRequest {
        handle: Some(handle),
    };
    let answer = call(
        connection,
        AuthServiceClient::new,
        |mut client| async move { client.poll_fresh_sign_in(poll).await },
    )
    .await
    .map_err(|error| match error {
        Error::Rpc(status) if status.code() == Code::NotFound => {
            Error::Rpc(Status::not_found(format!(
                "the fresh sign-in request is unknown, expired or spent: run mintswarm {command} \
                 again"
            )))
        }
        error => error,
    })?;
    match answer.result {
        Some(FreshPoll::Pending(_)) => Ok(None),
        Some(FreshPoll::Session(session)) => Ok(Some(session)),
        None => Err(Error::Internal(
            "the plane's PollFreshSignIn answer is empty".to_owned(),
        )),
    }
}

/// The host confirmation for `purpose`: shows its code and the host command on stderr, then
/// polls `GetSession` every 2 seconds until the window is open for `purpose`, or for every
/// purpose, and gives the session.
async fn host_confirm(
    connection: &Connection,
    purpose: ActionKind,
    command: &str,
) -> Result<Session, Error> {
    let begin = BeginHostConfirmRequest {
        purpose: purpose as i32,
    };
    let started = call(
        connection,
        AuthServiceClient::new,
        |mut client| async move { client.begin_host_confirm(begin).await },
    )
    .await?;
    let expiry = started.expires_at.ok_or_else(|| {
        Error::Internal("the plane's host confirmation code has no expiry".to_owned())
    })?;
    let expires_at = SystemTime::try_from(expiry).map_err(|_| {
        Error::Internal("the plane's host confirmation expiry is out of range".to_owned())
    })?;
    let mut stderr = std::io::stderr().lock();
    let _ = writeln!(
        stderr,
        "To open the admin window for {}, run this on the plane's host before {expiry}",
        purpose_name(purpose)
    );
    let _ = writeln!(
        stderr,
        "    mintswarm-server confirm {}",
        shown(&started.code)
    );
    let _ = writeln!(stderr, "Waiting for the host confirmation...");
    drop(stderr);
    loop {
        tokio::time::sleep(HOST_POLL).await;
        if SystemTime::now() >= expires_at {
            return Err(Error::Rpc(Status::deadline_exceeded(format!(
                "the host confirmation code expired before it was entered: run mintswarm \
                 {command} again"
            ))));
        }
        match current(connection).await {
            Ok(session) if holds(&session, purpose) => return Ok(session),
            Ok(_) => {}
            Err(error) if auth::transient(&error) => {
                eprintln!(
                    "mintswarm: warning: the poll failed with {}, so it is tried again",
                    error.class()
                );
            }
            Err(error) => return Err(error),
        }
    }
}

/// Whether the session's admin window is open for `purpose`, or for every purpose.
fn holds(session: &Session, purpose: ActionKind) -> bool {
    session.admin_window.as_ref().is_some_and(|window| {
        window.open
            && (window.purpose == purpose as i32
                || window.purpose == ActionKind::Unspecified as i32)
    })
}

/// The action kind of a purpose.
fn action(purpose: Purpose) -> ActionKind {
    match purpose {
        Purpose::AcceptOwners => ActionKind::AcceptOwners,
        Purpose::RunnerRegistrationToken => ActionKind::RunnerRegistrationToken,
        Purpose::LoginToken => ActionKind::LoginToken,
        Purpose::RevokeAnySession => ActionKind::RevokeAnySession,
        Purpose::PlaneSettings => ActionKind::PlaneSettings,
        Purpose::BranchProtection => ActionKind::BranchProtection,
        Purpose::Rulesets => ActionKind::Rulesets,
        Purpose::RepositorySettings => ActionKind::RepositorySettings,
        Purpose::IssueTypes => ActionKind::IssueTypes,
        Purpose::IssueFields => ActionKind::IssueFields,
    }
}

/// The purpose's name as `--purpose` takes it, such as `accept-owners`.
fn purpose_name(purpose: ActionKind) -> String {
    purpose
        .as_str_name()
        .strip_prefix("ACTION_KIND_")
        .unwrap_or(purpose.as_str_name())
        .to_ascii_lowercase()
        .replace('_', "-")
}

/// The wire branch of `--branch`.
fn accepted_branch(branch: Branch) -> AcceptedBranch {
    match branch {
        Branch::Default => AcceptedBranch::Default,
        Branch::Settings => AcceptedBranch::Settings,
    }
}

/// The name of `--branch`'s value.
fn branch_name(branch: Branch) -> &'static str {
    match branch {
        Branch::Default => "default",
        Branch::Settings => "settings",
    }
}

/// `text` safe to write on a terminal: newline and tab kept, and every other control character
/// (C0, DEL and C1), every format character of Unicode category Cf as of Unicode 15.1 (U+00AD,
/// U+0600 to U+0605, U+061C, U+06DD, U+070F, U+0890 and U+0891, U+08E2, U+180E, U+200B to
/// U+200F, U+202A to U+202E, U+2060 to U+2064, U+2066 to U+206F, U+FEFF, U+FFF9 to U+FFFB,
/// U+110BD, U+110CD, U+13430 to U+1343F, U+1BCA0 to U+1BCA3, U+1D173 to U+1D17A, U+E0001 and
/// U+E0020 to U+E007F, the bidi controls among them) and the separators U+2028 and U+2029
/// written as `\u{..}`.
pub(crate) fn shown(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let escaped = match c {
            '\n' | '\t' => false,
            c if c.is_control() => true,
            '\u{00AD}'
            | '\u{0600}'..='\u{0605}'
            | '\u{061C}'
            | '\u{06DD}'
            | '\u{070F}'
            | '\u{0890}'..='\u{0891}'
            | '\u{08E2}'
            | '\u{180E}'
            | '\u{200B}'..='\u{200F}'
            | '\u{2028}'
            | '\u{2029}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2060}'..='\u{2064}'
            | '\u{2066}'..='\u{206F}'
            | '\u{FEFF}'
            | '\u{FFF9}'..='\u{FFFB}'
            | '\u{110BD}'
            | '\u{110CD}'
            | '\u{13430}'..='\u{1343F}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0001}'
            | '\u{E0020}'..='\u{E007F}' => true,
            _ => false,
        };
        if escaped {
            out.push_str(&format!("\\u{{{:x}}}", u32::from(c)));
        } else {
            out.push(c);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use clap::ValueEnum as _;

    use super::*;

    #[test]
    fn control_and_bidi_characters_are_escaped() {
        assert_eq!(
            shown("a\u{1b}[31mb\rc\0d\u{85}e\u{202e}f"),
            "a\\u{1b}[31mb\\u{d}c\\u{0}d\\u{85}e\\u{202e}f"
        );
        assert_eq!(shown("x\u{7f}y\u{2066}z"), "x\\u{7f}y\\u{2066}z");
    }

    #[test]
    fn invisible_format_characters_are_escaped() {
        assert_eq!(shown("@octo\u{200b}cat"), "@octo\\u{200b}cat");
        assert_eq!(shown("\u{feff}a\u{2028}b"), "\\u{feff}a\\u{2028}b");
        assert_eq!(shown("@octo\u{2060}cat"), "@octo\\u{2060}cat");
        assert_eq!(shown("@octo\u{1d173}cat"), "@octo\\u{1d173}cat");
        assert_eq!(shown("@octo\u{1bca0}cat"), "@octo\\u{1bca0}cat");
        assert_eq!(
            shown("a\u{e0001}b\u{e0041}c\u{e007f}d\u{ad}e"),
            "a\\u{e0001}b\\u{e0041}c\\u{e007f}d\\u{ad}e"
        );
    }

    #[test]
    fn newline_tab_and_text_are_kept() {
        let text = "-* @acme/core\n+*\t@octocat — ünïcode\n";
        assert_eq!(shown(text), text);
    }

    #[test]
    fn only_an_explicit_yes_goes_on() {
        for yes in ["yes", " YES\n", "Yes\r\n", "yEs"] {
            assert!(is_yes(yes), "{yes:?}");
        }
        for no in ["y", "no", "", "\n", "yes please", "ye s"] {
            assert!(!is_yes(no), "{no:?}");
        }
    }

    #[test]
    fn purposes_name_their_action_kinds() {
        for purpose in Purpose::value_variants() {
            let flag = purpose
                .to_possible_value()
                .expect("every purpose is offered");
            assert_eq!(purpose_name(action(*purpose)), flag.get_name());
            assert_ne!(action(*purpose), ActionKind::Unspecified);
        }
        assert_eq!(Purpose::value_variants().len(), 10);
    }

    #[test]
    fn the_endpoint_admin_rows_are_the_planes() {
        assert_eq!(
            ENDPOINT_ADMIN_ROWS,
            mintswarm_core::admin_window::ENDPOINT_ADMIN_ROWS
        );
        for purpose in Purpose::value_variants() {
            let kind = action(*purpose);
            assert_ne!(
                ENDPOINT_ADMIN_ROWS.contains(&kind),
                mintswarm_core::admin_window::is_plane_administration(kind),
                "{kind:?} is either an endpoint admin row or a plane administration value"
            );
        }
    }
}
