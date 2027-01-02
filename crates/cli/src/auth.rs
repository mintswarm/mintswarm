//! `login`, `logout`, `link` and `unlink`, over `AuthService`.
//!
//! `login` picks the provider, the one the plane offers or `--provider`, opens a listener on
//! `127.0.0.1` (see [`crate::loopback`]) and makes one `BeginLogin` with `CLIENT_KIND_CLI`, the
//! host's name and the listener's URI. A device or credentials answer, or a refused
//! `BeginLogin`, closes the listener. A device challenge is shown on stderr, the plane's request
//! description first, and polled until it grants a session or expires; a poll is tried again
//! only after a failure that may clear. A credentials answer reads the login token from stdin,
//! with echo off at a terminal, and sends it in `CompleteLogin`. A redirect answer, an oidc
//! provider's when its issuer offers no device grant, is shown on stderr as the URL to open in a
//! browser; the listener then waits up to 600 seconds for the issuer's redirect with the flow's
//! `state`, and its `code` goes to the plane in `CompleteLogin` as a loopback redirect, while
//! its `error` ends the login. The CLI opens no browser itself. The granted session is stored
//! for the plane's origin (see [`crate::store`]), and stdout gets the grant without its token.
//!
//! `logout` makes one `Logout` with the stored session and removes it once the plane has ended
//! it, or had already.
//!
//! `link` and `unlink` need a stored session, which they send unchecked, as `logout` does;
//! with none stored they end with a usage error before any call. `link` makes one `BeginLink`
//! with `CLIENT_KIND_CLI` and the host's name, shows the device challenge and polls it with
//! `PollDeviceLink` as `login` does, and prints the `Link`; a poll answered `NOT_FOUND`, the
//! handle unknown, expired or spent, says to run `mintswarm link` again. `unlink` makes one
//! `Unlink` and prints its empty answer.
//!
//! The admin window's fresh sign-in (see [`crate::admin`]) shows and polls its device challenge
//! through the same [`device`] helper, waits for its browser sign-in's redirect through the same
//! [`redirected`] helper, and reads the yes of `accept-owners` with [`read_line`].

use std::io::{BufRead as _, IsTerminal as _, Write as _};
use std::time::{Duration, SystemTime};

use mintswarm_proto::auth::v1::auth_service_client::AuthServiceClient;
use mintswarm_proto::auth::v1::begin_link_response::Start as LinkStart;
use mintswarm_proto::auth::v1::begin_login_response::Start;
use mintswarm_proto::auth::v1::complete_login_request::Credentials;
use mintswarm_proto::auth::v1::poll_device_link_response::Result as LinkPoll;
use mintswarm_proto::auth::v1::poll_device_login_response::Result as Poll;
use mintswarm_proto::auth::v1::{
    BeginLinkRequest, BeginLoginRequest, ClientKind, CompleteLoginRequest, DeviceChallenge, Link,
    ListProvidersRequest, LogoutRequest, LogoutResponse, LoopbackRedirect, PollDeviceLinkRequest,
    PollDeviceLoginRequest, Redirect, SessionGrant, UnlinkRequest,
};
use mintswarm_proto::common::v1::Secret;
use rustix::termios::{LocalModes, OptionalActions, Termios, tcgetattr, tcsetattr};
use tokio::signal::unix::{SignalKind, signal};
use tonic::{Code, Status};

use crate::commands::{Connection, call, print, send};
use crate::error::Error;
use crate::loopback::{Callback, Loopback, Wait, state_of};
use crate::store::SessionToken;

/// How long a browser sign-in may take to come back to the listener: a loopback pre-session's
/// lifetime.
const REDIRECT_WAIT: Duration = Duration::from_secs(600);

/// The poll interval when the challenge gives none.
const DEFAULT_INTERVAL: Duration = Duration::from_secs(5);

/// The shortest poll interval.
const MIN_INTERVAL: Duration = Duration::from_secs(1);

/// The signals that end the login at the token prompt, after the terminal is restored, with
/// the exit code 128 plus the signal's number.
const ENDING: [fn() -> SignalKind; 3] = [
    SignalKind::interrupt,
    SignalKind::quit,
    SignalKind::terminate,
];

/// Signs in to the plane with `provider`, or the one provider it offers, and stores the
/// session granted. `connection` carries no session.
///
/// # Errors
///
/// [`Error::Usage`] when no provider is given and the plane offers none or several, or when
/// the login token read is empty; [`Error::Internal`] when the plane's answer is unusable, such
/// as a device challenge without a handle or an authorise URL without a `state`, or when the
/// listener fails; [`Error::Config`] when the session cannot be stored; and otherwise the
/// errors of [`call`], the expired device code and a browser sign-in that does not come back
/// within 600 seconds as [`Error::Rpc`] with `DEADLINE_EXCEEDED`, and an issuer's `error` as
/// [`Error::Rpc`] with `PERMISSION_DENIED`.
pub async fn login(connection: Connection, provider: Option<String>) -> Result<(), Error> {
    let provider = match provider {
        Some(provider) => provider,
        None => only_provider(&connection).await?,
    };
    let host = host();
    let loopback = Loopback::open()
        .await
        .map_err(|error| Error::Internal(format!("cannot listen on 127.0.0.1: {error}")))?;
    let begin = BeginLoginRequest {
        provider: provider.clone(),
        client_kind: ClientKind::Cli as i32,
        host: host.clone(),
        loopback_redirect_uri: loopback.uri().to_owned(),
    };
    let started = call(
        &connection,
        AuthServiceClient::new,
        |mut client| async move { client.begin_login(begin).await },
    )
    .await?;
    let redirect = match started.start {
        Some(Start::Redirect(redirect)) => redirect,
        start => {
            drop(loopback);
            return finish(&connection, provider, host, start).await;
        }
    };
    let grant = browser(&connection, provider, host, &loopback, &redirect).await?;
    drop(loopback);
    keep(&connection, grant).await
}

/// Goes on with a device or credentials answer, or refuses an answer that starts nothing.
async fn finish(
    connection: &Connection,
    provider: String,
    host: String,
    start: Option<Start>,
) -> Result<(), Error> {
    let grant = match start {
        Some(Start::Device(challenge)) => {
            device(
                challenge,
                "login",
                "Waiting for the sign-in to be approved...",
                |handle| poll_login(connection, handle),
            )
            .await?
        }
        Some(Start::Credentials(_)) => {
            let token = read_token().await?;
            let complete = CompleteLoginRequest {
                provider,
                client_kind: ClientKind::Cli as i32,
                host,
                credentials: Some(Credentials::Token(Secret { value: token })),
            };
            complete_login(connection, complete).await?
        }
        Some(Start::Redirect(_)) | None => {
            return Err(Error::Internal(
                "the plane's BeginLogin answer starts no login".to_owned(),
            ));
        }
    };
    keep(connection, grant).await
}

/// Shows the authorise URL on stderr, waits on `loopback` for the issuer's redirect with its
/// `state`, and completes the login with its code.
async fn browser(
    connection: &Connection,
    provider: String,
    host: String,
    loopback: &Loopback,
    redirect: &Redirect,
) -> Result<SessionGrant, Error> {
    let (state, code) = redirected(loopback, redirect, "login").await?;
    let complete = CompleteLoginRequest {
        provider,
        client_kind: ClientKind::Cli as i32,
        host,
        credentials: Some(Credentials::Redirect(LoopbackRedirect {
            code: Some(Secret { value: code }),
            state,
        })),
    };
    complete_login(connection, complete).await
}

/// Shows the authorise URL of `redirect` on stderr and waits on `loopback`, for up to 600
/// seconds, for the issuer's redirect with its `state`: the state and the code. A login and the
/// admin window's fresh sign-in (see [`crate::admin`]) share it; `command` is the command a
/// person runs again when the issuer refuses or the wait ends.
///
/// # Errors
///
/// [`Error::Internal`] for an authorise URL without a `state` or a failed listener; an
/// issuer's `error` as [`Error::Rpc`] with `PERMISSION_DENIED`, and a wait that ends as
/// [`Error::Rpc`] with `DEADLINE_EXCEEDED`, each saying to run `command` again.
pub(crate) async fn redirected(
    loopback: &Loopback,
    redirect: &Redirect,
    command: &str,
) -> Result<(String, String), Error> {
    let state = state_of(&redirect.url)
        .ok_or_else(|| Error::Internal("the plane's authorise URL carries no state".to_owned()))?;
    eprintln!("Open {} in a browser to sign in", redirect.url);
    match loopback.wait(&state, REDIRECT_WAIT).await {
        Ok(Callback::Code(code)) => Ok((state, code)),
        Ok(Callback::Error(error)) => Err(Error::Rpc(Status::permission_denied(format!(
            "the issuer did not authorise the sign-in ({}): run mintswarm {command} again",
            error.escape_debug()
        )))),
        Err(Wait::TimedOut) => Err(Error::Rpc(Status::deadline_exceeded(format!(
            "the browser sign-in did not come back within 600 seconds: run mintswarm {command} \
             again"
        )))),
        Err(Wait::Failed(error)) => Err(Error::Internal(format!(
            "the listener on 127.0.0.1 failed: {error}"
        ))),
    }
}

/// Sends `complete` and gives the session it grants.
async fn complete_login(
    connection: &Connection,
    complete: CompleteLoginRequest,
) -> Result<SessionGrant, Error> {
    call(
        connection,
        AuthServiceClient::new,
        |mut client| async move { client.complete_login(complete).await },
    )
    .await?
    .session
    .ok_or_else(|| Error::Internal("the plane granted no session".to_owned()))
}

/// Ends the stored session with one `Logout` and removes it; with none stored, says so and
/// makes no call.
///
/// # Errors
///
/// The errors of [`call`] but [`Error::SessionEnded`], which still removes the token, and
/// [`Error::Config`] when the token cannot be removed.
pub async fn logout(connection: Connection) -> Result<(), Error> {
    let origin = connection.config.origin();
    let Some(token) = connection.store.read(&origin).await else {
        eprintln!("mintswarm: no session is stored for {origin}, so there is none to end");
        return Ok(());
    };
    let connection = connection.with_session(Some(token));
    let answer = match call(
        &connection,
        AuthServiceClient::new,
        |mut client| async move { client.logout(LogoutRequest {}).await },
    )
    .await
    {
        Ok(answer) => answer,
        Err(Error::SessionEnded { .. }) => LogoutResponse {},
        Err(error) => return Err(error),
    };
    connection.store.remove(&origin).await?;
    print(&answer)
}

/// Links the signed-in identity to a GitHub account by device flow and prints the `Link`.
///
/// # Errors
///
/// [`Error::Usage`] when no session is stored; [`Error::Internal`] when the plane's answer is
/// unusable, such as a `redirect` start or a device challenge without a handle; the poll's
/// `NOT_FOUND` and the expired device code as [`Error::Rpc`], each saying to run
/// `mintswarm link` again; and otherwise the errors of [`call`], an account linked to another
/// identity as [`Error::Rpc`] with `ALREADY_EXISTS`.
pub async fn link(connection: Connection) -> Result<(), Error> {
    let connection = signed_in(connection).await?;
    let begin = BeginLinkRequest {
        client_kind: ClientKind::Cli as i32,
        host: host(),
    };
    let started = call(
        &connection,
        AuthServiceClient::new,
        |mut client| async move { client.begin_link(begin).await },
    )
    .await?;
    let link = match started.start {
        Some(LinkStart::Device(challenge)) => {
            device(
                challenge,
                "link",
                "Waiting for the link to be approved...",
                |handle| poll_link(&connection, handle),
            )
            .await?
        }
        Some(LinkStart::Redirect(_)) => {
            return Err(Error::Internal(
                "the plane's BeginLink answer is a redirect, which the CLI does not follow"
                    .to_owned(),
            ));
        }
        None => {
            return Err(Error::Internal(
                "the plane's BeginLink answer starts no link".to_owned(),
            ));
        }
    };
    print(&link)
}

/// Drops the GitHub link with one `Unlink` and prints its empty answer.
///
/// # Errors
///
/// [`Error::Usage`] when no session is stored, and otherwise the errors of [`call`].
pub async fn unlink(connection: Connection) -> Result<(), Error> {
    let connection = signed_in(connection).await?;
    let answer = call(
        &connection,
        AuthServiceClient::new,
        |mut client| async move { client.unlink(UnlinkRequest {}).await },
    )
    .await?;
    print(&answer)
}

/// The connection with the stored session, sent unchecked; [`Error::Usage`] when none is
/// stored.
pub(crate) async fn signed_in(connection: Connection) -> Result<Connection, Error> {
    let (connection, token) = stored_token(connection).await?;
    Ok(connection.with_session(Some(token)))
}

/// The connection unchanged, its first call still checking the stored session with
/// `GetSession`; [`Error::Usage`] when none is stored, as for [`signed_in`].
pub(crate) async fn stored(connection: Connection) -> Result<Connection, Error> {
    Ok(stored_token(connection).await?.0)
}

/// The connection and the session stored for its origin; [`Error::Usage`] when none is.
async fn stored_token(connection: Connection) -> Result<(Connection, SessionToken), Error> {
    let origin = connection.config.origin();
    let Some(token) = connection.store.read(&origin).await else {
        return Err(Error::Usage(format!(
            "no session is stored for {origin}, so run mintswarm login first"
        )));
    };
    Ok((connection, token))
}

/// One `PollDeviceLink` with `handle`: `None` while pending, else the new link. `NOT_FOUND`
/// says to run `mintswarm link` again.
async fn poll_link(connection: &Connection, handle: Secret) -> Result<Option<Link>, Error> {
    let poll = PollDeviceLinkRequest {
        handle: Some(handle),
    };
    let answer = call(
        connection,
        AuthServiceClient::new,
        |mut client| async move { client.poll_device_link(poll).await },
    )
    .await
    .map_err(|error| match error {
        Error::Rpc(status) if status.code() == Code::NotFound => Error::Rpc(Status::not_found(
            "the link request is unknown, expired or spent: run mintswarm link again",
        )),
        error => error,
    })?;
    match answer.result {
        Some(LinkPoll::Pending(_)) => Ok(None),
        Some(LinkPoll::Link(link)) => Ok(Some(link)),
        None => Err(Error::Internal(
            "the plane's PollDeviceLink answer is empty".to_owned(),
        )),
    }
}

/// The host's name, sent with a login or link.
fn host() -> String {
    rustix::system::uname()
        .nodename()
        .to_string_lossy()
        .into_owned()
}

/// The one provider the plane offers.
async fn only_provider(connection: &Connection) -> Result<String, Error> {
    let providers = call(
        connection,
        AuthServiceClient::new,
        |mut client| async move { client.list_providers(ListProvidersRequest {}).await },
    )
    .await?
    .providers;
    match providers.as_slice() {
        [only] => Ok(only.id.clone()),
        [] => Err(Error::Usage(
            "the plane offers no login provider".to_owned(),
        )),
        several => Err(Error::Usage(format!(
            "the plane offers several login providers, {}: pass --provider ID",
            several
                .iter()
                .map(|provider| provider.id.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ))),
    }
}

/// Shows the device challenge on stderr, the plane's request description first, then
/// `waiting`, and polls it with `poll` until `poll` answers a result: `Ok(None)` is pending,
/// and an error ends the flow unless it may clear. `command` is the command a person runs again
/// once the challenge has expired.
pub(crate) async fn device<T, Fut>(
    challenge: DeviceChallenge,
    command: &str,
    waiting: &str,
    mut poll: impl FnMut(Secret) -> Fut,
) -> Result<T, Error>
where
    Fut: Future<Output = Result<Option<T>, Error>>,
{
    let handle = challenge
        .handle
        .filter(|handle| !handle.value.is_empty())
        .ok_or_else(|| Error::Internal("the plane's device challenge has no handle".to_owned()))?;
    let mut stderr = std::io::stderr().lock();
    if !challenge.description.is_empty() {
        let _ = writeln!(stderr, "{}", challenge.description);
    }
    let _ = writeln!(
        stderr,
        "Open {} and enter the code {}",
        challenge.verification_url, challenge.user_code
    );
    let _ = writeln!(stderr, "{waiting}");
    drop(stderr);
    let interval = challenge
        .interval
        .and_then(|interval| Duration::try_from(interval).ok())
        .filter(|interval| !interval.is_zero())
        .unwrap_or(DEFAULT_INTERVAL)
        .max(MIN_INTERVAL);
    let expires_at = challenge
        .expires_at
        .and_then(|expires_at| SystemTime::try_from(expires_at).ok());
    loop {
        tokio::time::sleep(interval).await;
        if expires_at.is_some_and(|expires_at| SystemTime::now() >= expires_at) {
            return Err(Error::Rpc(Status::deadline_exceeded(format!(
                "the device code expired before it was approved: run mintswarm {command} again"
            ))));
        }
        match poll(handle.clone()).await {
            Ok(Some(result)) => return Ok(result),
            Ok(None) => {}
            Err(error) if transient(&error) => {
                eprintln!(
                    "mintswarm: warning: the poll failed with {}, so it is tried again",
                    error.class()
                );
            }
            Err(error) => return Err(error),
        }
    }
}

/// One `PollDeviceLogin` with `handle`: `None` while pending, else the session granted.
async fn poll_login(
    connection: &Connection,
    handle: Secret,
) -> Result<Option<SessionGrant>, Error> {
    let poll = PollDeviceLoginRequest {
        handle: Some(handle),
    };
    let answer = call(
        connection,
        AuthServiceClient::new,
        |mut client| async move { client.poll_device_login(poll).await },
    )
    .await?;
    match answer.result {
        Some(Poll::Pending(_)) => Ok(None),
        Some(Poll::Session(grant)) => Ok(Some(grant)),
        None => Err(Error::Internal(
            "the plane's PollDeviceLogin answer is empty".to_owned(),
        )),
    }
}

/// Whether a failed poll may clear: `UNAVAILABLE` from the plane, no answer at its address, or
/// a `DEADLINE_EXCEEDED` the transport raised, which carries its cause.
pub(crate) fn transient(error: &Error) -> bool {
    match error {
        Error::Unreachable { .. } => true,
        Error::Rpc(status) => {
            status.code() == Code::Unavailable
                || (status.code() == Code::DeadlineExceeded
                    && std::error::Error::source(status).is_some())
        }
        _ => false,
    }
}

/// Stores the grant's token for the plane's origin and prints the grant without it; when the
/// store cannot keep it, ends the new session with a best-effort `Logout`.
async fn keep(connection: &Connection, mut grant: SessionGrant) -> Result<(), Error> {
    let token = grant
        .token
        .take()
        .and_then(|token| SessionToken::new(token.value))
        .ok_or_else(|| Error::Internal("the plane's session token is unusable".to_owned()))?;
    let origin = connection.config.origin();
    if let Err(error) = connection.store.write(&origin, &token).await {
        let _ = send(
            &connection.config,
            Some(&token),
            AuthServiceClient::new,
            |mut client| async move { client.logout(LogoutRequest {}).await },
        )
        .await;
        return Err(error);
    }
    print(&grant)
}

/// Reads the login token: at a terminal with echo off behind the prompt `Login token: `, else
/// one line from stdin. Ctrl-C, `Ctrl-\` or SIGTERM at the prompt restores the terminal and
/// exits with 128 plus the signal's number.
async fn read_token() -> Result<String, Error> {
    let line = if std::io::stdin().is_terminal() {
        prompt().await?
    } else {
        read_line().await?
    };
    let token = line
        .strip_suffix('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .unwrap_or(&line)
        .to_owned();
    if token.is_empty() {
        return Err(Error::Usage("no login token was given on stdin".to_owned()));
    }
    Ok(token)
}

/// The terminal settings to restore once the token is read.
struct Restore(Termios);

impl Drop for Restore {
    fn drop(&mut self) {
        let _ = tcsetattr(std::io::stdin(), OptionalActions::Now, &self.0);
    }
}

/// Clears `ECHO` on the terminal, dropping input typed ahead, then writes the prompt and reads
/// one line; the settings are restored on every return, and by the handler of SIGINT
/// (Ctrl-C), SIGQUIT (`Ctrl-\`) or SIGTERM before it exits with 128 plus the signal's number.
async fn prompt() -> Result<String, Error> {
    let terminal = |error: rustix::io::Errno| {
        Error::Internal(format!("cannot turn the terminal's echo off: {error}"))
    };
    let saved = tcgetattr(std::io::stdin()).map_err(terminal)?;
    let mut handlers = Vec::with_capacity(ENDING.len());
    for kind in ENDING.map(|kind| kind()) {
        let handler = signal(kind).map_err(|error| {
            Error::Internal(format!(
                "cannot handle signal {}: {error}",
                kind.as_raw_value()
            ))
        })?;
        handlers.push((kind.as_raw_value(), handler));
    }
    let mut quiet = saved.clone();
    quiet.local_modes.remove(LocalModes::ECHO);
    tcsetattr(std::io::stdin(), OptionalActions::Flush, &quiet).map_err(terminal)?;
    let restore = Restore(saved.clone());
    // The handlers stay for the rest of the login, so the signals still end it; restoring
    // the saved settings again then changes nothing.
    for (number, mut handler) in handlers {
        let saved = saved.clone();
        tokio::spawn(async move {
            if handler.recv().await.is_some() {
                let _ = tcsetattr(std::io::stdin(), OptionalActions::Now, &saved);
                eprintln!();
                std::process::exit(128 + number);
            }
        });
    }
    let mut stderr = std::io::stderr().lock();
    let _ = write!(stderr, "Login token: ");
    let _ = stderr.flush();
    drop(stderr);
    let line = read_line().await;
    drop(restore);
    eprintln!();
    line
}

/// One line from stdin, read on a blocking thread.
pub(crate) async fn read_line() -> Result<String, Error> {
    let failed = |error: String| Error::Internal(format!("cannot read stdin: {error}"));
    tokio::task::spawn_blocking(|| {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line).map(|_| line)
    })
    .await
    .map_err(|error| failed(error.to_string()))?
    .map_err(|error| failed(error.to_string()))
}
