//! The commands: each builds one request, makes its one `ObserveService`, `IntakeService` or
//! `FactsService` call and prints the answer. The ticket commands are in [`crate::tickets`],
//! the facts command in [`crate::facts`], `login`, `logout`, `link` and `unlink` in
//! [`crate::auth`], and `session`, `admin-window open`, `accepted-state` and `accept-owners` in
//! [`crate::admin`].
//!
//! Every call carries the stored session, when there is one, as `authorization: Bearer`. A
//! command's first call is preceded by one `AuthService.GetSession` check of that session, so a
//! session that has ended, expired, revoked or no longer admitted, ends the command with
//! [`Error::SessionEnded`] before its own call is sent; the token stays stored. A command run
//! without a stored session runs without one.
//!
//! The `items` and `pulls` reads leave out each record's `hidden` actions before printing it,
//! and add one stderr line saying to link GitHub again when an action left is `link_broken`
//! (see [`crate::availability`]).

use std::io::Write as _;
use std::time::Duration;

use mintswarm_proto::auth::v1::GetSessionRequest;
use mintswarm_proto::auth::v1::auth_service_client::AuthServiceClient;
use mintswarm_proto::control::v1::observe_service_client::ObserveServiceClient;
use mintswarm_proto::control::v1::{
    GetItemRequest, GetJobRequest, GetPullRequest, ListItemsRequest, ListJobsRequest,
    ListProjectsRequest, ListPullsRequest, ListStageRunsRequest,
};
use prost::{Message, Name};
use prost_reflect::{DynamicMessage, SerializeOptions};
use tokio::sync::OnceCell;
use tonic::metadata::{Ascii, MetadataValue};
use tonic::service::Interceptor;
use tonic::service::interceptor::InterceptedService;
use tonic::transport::{Channel, Endpoint};
use tonic::{Code, Request, Response, Status};

use crate::config::Config;
use crate::error::Error;
use crate::store::{SessionToken, Store};
use crate::{
    AdminWindow, Cli, Command, Facts, Items, Jobs, Page, Projects, Pulls, Runs, admin, auth,
    availability, facts, tickets,
};

/// How long the connect to the plane may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Runs the command `cli` names.
///
/// # Errors
///
/// [`Error::Usage`] or [`Error::Config`] before any connect, [`Error::Unreachable`] when the
/// connect fails or no answer comes within the config's `timeout`, [`Error::SessionEnded`]
/// when the plane refuses the stored session, [`Error::Rpc`] when the plane refuses the call,
/// and [`Error::Internal`] when the answer cannot be written or is unusable. A ticket
/// write's failure after the config is read, of `tickets draft` or `tickets submit`, comes
/// wrapped in [`Error::Sent`] with the session and request id it sent (see
/// [`tickets::run`]).
pub async fn run(cli: Cli) -> Result<(), Error> {
    let config = Config::load(cli.config.as_deref())?;
    let project = cli.project.or(config.project.clone());
    let connection = Connection::new(config, Store::from_env());
    let project = || {
        project.clone().ok_or_else(|| {
            Error::Usage("no project: pass --project or set `project` in the config".to_owned())
        })
    };
    match cli.command {
        Command::Projects(Projects::List(page)) => {
            let (page_size, page_token) = paging(page);
            let request = ListProjectsRequest {
                page_size,
                page_token,
            };
            print(
                &call(
                    &connection,
                    ObserveServiceClient::new,
                    |mut client| async move { client.list_projects(request).await },
                )
                .await?,
            )
        }
        Command::Items(Items::List {
            states,
            waiting,
            page,
        }) => {
            let (page_size, page_token) = paging(page);
            let request = ListItemsRequest {
                project: project()?,
                states,
                waiting,
                page_size,
                page_token,
                ..ListItemsRequest::default()
            };
            let mut answer = call(
                &connection,
                ObserveServiceClient::new,
                |mut client| async move { client.list_items(request).await },
            )
            .await?;
            let mut broken = false;
            for item in &mut answer.items {
                broken |= availability::offered(&mut item.availability);
            }
            print_offered(&answer, broken)
        }
        Command::Items(Items::Get { number }) => {
            let request = GetItemRequest {
                project: project()?,
                number,
                ..GetItemRequest::default()
            };
            let mut item = call(
                &connection,
                ObserveServiceClient::new,
                |mut client| async move { client.get_item(request).await },
            )
            .await?;
            let broken = availability::offered(&mut item.availability);
            print_offered(&item, broken)
        }
        Command::Pulls(Pulls::List { linked, page }) => {
            let (page_size, page_token) = paging(page);
            let request = ListPullsRequest {
                project: project()?,
                linked,
                page_size,
                page_token,
                ..ListPullsRequest::default()
            };
            let mut answer = call(
                &connection,
                ObserveServiceClient::new,
                |mut client| async move { client.list_pulls(request).await },
            )
            .await?;
            let mut broken = false;
            for pull in &mut answer.pulls {
                broken |= availability::offered(&mut pull.availability);
            }
            print_offered(&answer, broken)
        }
        Command::Pulls(Pulls::Get { repository, number }) => {
            let (owner, repo) = split_repository(&repository)?;
            let request = GetPullRequest {
                project: project()?,
                owner,
                repo,
                number,
            };
            let mut pull = call(
                &connection,
                ObserveServiceClient::new,
                |mut client| async move { client.get_pull(request).await },
            )
            .await?;
            let broken = availability::offered(&mut pull.availability);
            print_offered(&pull, broken)
        }
        Command::Jobs(Jobs::List(page)) => {
            let (page_size, page_token) = paging(page);
            let request = ListJobsRequest {
                project: project()?,
                page_size,
                page_token,
                ..ListJobsRequest::default()
            };
            print(
                &call(
                    &connection,
                    ObserveServiceClient::new,
                    |mut client| async move { client.list_jobs(request).await },
                )
                .await?,
            )
        }
        Command::Jobs(Jobs::Get { id }) => {
            let request = GetJobRequest { job: id };
            print(
                &call(
                    &connection,
                    ObserveServiceClient::new,
                    |mut client| async move { client.get_job(request).await },
                )
                .await?,
            )
        }
        Command::Runs(Runs::List { item, page }) => {
            let (page_size, page_token) = paging(page);
            let request = ListStageRunsRequest {
                project: project()?,
                item: item.unwrap_or_default(),
                page_size,
                page_token,
                ..ListStageRunsRequest::default()
            };
            print(
                &call(
                    &connection,
                    ObserveServiceClient::new,
                    |mut client| async move { client.list_stage_runs(request).await },
                )
                .await?,
            )
        }
        Command::Tickets(command) => tickets::run(&connection, project, *command).await,
        Command::Facts(Facts::Report {
            window,
            by,
            format,
            at,
        }) => facts::report(&connection, window, by, format, at).await,
        Command::Login { provider } => auth::login(connection.without_session(), provider).await,
        Command::Logout => auth::logout(connection).await,
        Command::Link => auth::link(connection).await,
        Command::Unlink => auth::unlink(connection).await,
        Command::Session => admin::session(connection).await,
        Command::AdminWindow(AdminWindow::Open { purpose }) => {
            admin::open(connection, purpose).await
        }
        Command::AcceptedState { repository } => {
            admin::accepted_state(connection, repository).await
        }
        Command::AcceptOwners { repository, branch } => {
            admin::accept_owners(connection, repository, branch).await
        }
    }
}

/// The request's `page_size` and `page_token`, unset when the flags are absent.
pub(crate) fn paging(page: Page) -> (i32, String) {
    (
        page.page_size.unwrap_or_default(),
        page.page_token.unwrap_or_default(),
    )
}

/// Splits `OWNER/REPO` into its two non-empty halves.
pub(crate) fn split_repository(repository: &str) -> Result<(String, String), Error> {
    match repository.split_once('/') {
        Some((owner, repo)) if !owner.is_empty() && !repo.is_empty() && !repo.contains('/') => {
            Ok((owner.to_owned(), repo.to_owned()))
        }
        _ => Err(Error::Usage(format!(
            "repository {repository:?} is not OWNER/REPO"
        ))),
    }
}

/// The plane a command talks to, with the session its calls carry.
pub(crate) struct Connection {
    /// The CLI's settings.
    pub(crate) config: Config,
    /// Where the session token is stored.
    pub(crate) store: Store,
    /// The session the calls carry, `None` for none, set on the first call.
    session: OnceCell<Option<SessionToken>>,
    /// Whether the first call checks the stored session with `GetSession`.
    check: bool,
}

impl Connection {
    /// A connection whose first call reads the stored session for the config's origin and
    /// checks it; nothing is read or sent until then.
    pub(crate) fn new(config: Config, store: Store) -> Self {
        Self {
            config,
            store,
            session: OnceCell::new(),
            check: true,
        }
    }

    /// The connection with no session: its calls carry none, whatever is stored.
    pub(crate) fn without_session(self) -> Self {
        self.with_session(None)
    }

    /// The connection with `session` for every call, unchecked.
    pub(crate) fn with_session(self, session: Option<SessionToken>) -> Self {
        Self {
            session: OnceCell::new_with(Some(session)),
            check: false,
            ..self
        }
    }

    /// The session the calls carry: on the first call the stored one, checked with one
    /// `GetSession`, whose answer is dropped.
    async fn session(&self) -> Result<Option<&SessionToken>, Error> {
        let session = self
            .session
            .get_or_try_init(|| async {
                let Some(token) = self.store.read(&self.config.origin()).await else {
                    return Ok(None);
                };
                if self.check {
                    send(
                        &self.config,
                        Some(&token),
                        AuthServiceClient::new,
                        |mut client| async move { client.get_session(GetSessionRequest {}).await },
                    )
                    .await?;
                }
                Ok::<_, Error>(Some(token))
            })
            .await?;
        Ok(session.as_ref())
    }
}

/// The channel every client is built on: the plane's channel, with the session's
/// `authorization` added to each request.
pub(crate) type Session = InterceptedService<Channel, Authorize>;

/// Adds `authorization: Bearer <token>`, marked sensitive, to each request when a session is
/// held.
#[derive(Clone)]
pub(crate) struct Authorize(Option<MetadataValue<Ascii>>);

impl Interceptor for Authorize {
    fn call(&mut self, mut request: Request<()>) -> Result<Request<()>, Status> {
        if let Some(bearer) = &self.0 {
            request
                .metadata_mut()
                .insert("authorization", bearer.clone());
        }
        Ok(request)
    }
}

/// Makes the one call `rpc` makes on the client `client` builds, carrying the connection's
/// session, after the stored session's check on the command's first call (see [`send`]).
pub(crate) async fn call<C, Fut, M>(
    connection: &Connection,
    client: impl FnOnce(Session) -> C,
    rpc: impl FnOnce(C) -> Fut,
) -> Result<M, Error>
where
    Fut: Future<Output = Result<Response<M>, Status>>,
{
    let session = connection.session().await?;
    send(&connection.config, session, client, rpc).await
}

/// Connects to the plane at `config.address`, builds the service client with `client` over a
/// channel that adds `session` to every request, and makes the one call `rpc` makes on it, all
/// within `config.timeout`; expiry is [`Error::Unreachable`], since nothing answered. An
/// `UNAUTHENTICATED` answer to a call that carried a session is [`Error::SessionEnded`].
pub(crate) async fn send<C, Fut, M>(
    config: &Config,
    session: Option<&SessionToken>,
    client: impl FnOnce(Session) -> C,
    rpc: impl FnOnce(C) -> Fut,
) -> Result<M, Error>
where
    Fut: Future<Output = Result<Response<M>, Status>>,
{
    let authorize = Authorize(session.map(SessionToken::bearer));
    let answer = async {
        let channel = connect(&config.address).await?;
        rpc(client(InterceptedService::new(channel, authorize)))
            .await
            .map_err(|status| {
                if status.code() == Code::Unauthenticated && session.is_some() {
                    Error::SessionEnded {
                        origin: config.origin(),
                        status,
                    }
                } else {
                    Error::Rpc(status)
                }
            })
    };
    match tokio::time::timeout(config.timeout, answer).await {
        Ok(answer) => answer.map(Response::into_inner),
        Err(_) => Err(Error::Unreachable {
            address: config.address.clone(),
            reason: format!("no answer within {} s", config.timeout.as_secs()),
        }),
    }
}

/// Connects to the plane at `address`, eagerly, so a plane that does not answer is told apart
/// from one that refuses the call.
async fn connect(address: &str) -> Result<Channel, Error> {
    let unreachable = |reason: String| Error::Unreachable {
        address: address.to_owned(),
        reason,
    };
    Endpoint::from_shared(address.to_owned())
        .map_err(|error| unreachable(chain(&error)))?
        .connect_timeout(CONNECT_TIMEOUT)
        .connect()
        .await
        .map_err(|error| unreachable(chain(&error)))
}

/// `error` and its sources, joined by `: `.
fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(next) = source {
        text.push_str(": ");
        text.push_str(&next.to_string());
        source = next.source();
    }
    text
}

/// Prints `message`, whose `hidden` actions are left out, then, when `broken`, one stderr line
/// saying to link GitHub again.
fn print_offered<M: Message + Name>(message: &M, broken: bool) -> Result<(), Error> {
    print(message)?;
    if broken {
        eprintln!("mintswarm: {}", availability::READ_PROMPT);
    }
    Ok(())
}

/// Writes `message` on stdout as pretty ProtoJSON with default values written, as the HTTP
/// route writes it, followed by a newline.
pub(crate) fn print<M: Message + Name>(message: &M) -> Result<(), Error> {
    let pool = mintswarm_proto::descriptor_pool().map_err(Error::Internal)?;
    let name = M::full_name();
    let descriptor = pool
        .get_message_by_name(&name)
        .ok_or_else(|| Error::Internal(format!("no descriptor for {name}")))?;
    let dynamic = DynamicMessage::decode(descriptor, message.encode_to_vec().as_slice())
        .map_err(|error| Error::Internal(format!("cannot decode {name}: {error}")))?;
    let write = |error: std::io::Error| Error::Internal(format!("cannot write stdout: {error}"));
    let mut stdout = std::io::stdout().lock();
    let mut serializer = serde_json::Serializer::pretty(&mut stdout);
    dynamic
        .serialize_with_options(
            &mut serializer,
            &SerializeOptions::new().skip_default_fields(false),
        )
        .map_err(|error| Error::Internal(format!("cannot write {name}: {error}")))?;
    writeln!(stdout).map_err(write)?;
    stdout.flush().map_err(write)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repository_needs_exactly_one_slash() {
        assert_eq!(
            split_repository("acme/widgets").expect("a repository"),
            ("acme".to_owned(), "widgets".to_owned())
        );
        for bad in ["acme", "acme/", "/widgets", "acme/widgets/x", ""] {
            assert!(
                matches!(split_repository(bad), Err(Error::Usage(_))),
                "{bad:?}"
            );
        }
    }
}
