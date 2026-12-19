//! The commands: each builds one request, makes its one `ObserveService` or `IntakeService`
//! call and prints the answer. The ticket commands are in [`crate::tickets`].

use std::io::Write as _;
use std::time::Duration;

use mintswarm_proto::control::v1::observe_service_client::ObserveServiceClient;
use mintswarm_proto::control::v1::{
    GetItemRequest, GetJobRequest, GetPullRequest, ListItemsRequest, ListJobsRequest,
    ListProjectsRequest, ListPullsRequest, ListStageRunsRequest,
};
use prost::{Message, Name};
use prost_reflect::{DynamicMessage, SerializeOptions};
use tonic::transport::{Channel, Endpoint};
use tonic::{Response, Status};

use crate::config::Config;
use crate::error::Error;
use crate::{Cli, Command, Items, Jobs, Page, Projects, Pulls, Runs, tickets};

/// How long the connect to the plane may take.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

/// Runs the command `cli` names.
///
/// # Errors
///
/// [`Error::Usage`] or [`Error::Config`] before any connect, [`Error::Unreachable`] when the
/// connect fails or no answer comes within the config's `timeout`, [`Error::Rpc`] when the
/// plane refuses the call, and [`Error::Internal`] when the answer cannot be written. A ticket
/// write's failure after the config is read, of `tickets draft` or `tickets submit`, comes
/// wrapped in [`Error::Sent`] with the session and request id it sent (see
/// [`tickets::run`]).
pub async fn run(cli: Cli) -> Result<(), Error> {
    let config = Config::load(cli.config.as_deref())?;
    let project = cli.project.or(config.project.clone());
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
                    &config,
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
            print(
                &call(
                    &config,
                    ObserveServiceClient::new,
                    |mut client| async move { client.list_items(request).await },
                )
                .await?,
            )
        }
        Command::Items(Items::Get { number }) => {
            let request = GetItemRequest {
                project: project()?,
                number,
                ..GetItemRequest::default()
            };
            print(
                &call(
                    &config,
                    ObserveServiceClient::new,
                    |mut client| async move { client.get_item(request).await },
                )
                .await?,
            )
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
            print(
                &call(
                    &config,
                    ObserveServiceClient::new,
                    |mut client| async move { client.list_pulls(request).await },
                )
                .await?,
            )
        }
        Command::Pulls(Pulls::Get { repository, number }) => {
            let (owner, repo) = split_repository(&repository)?;
            let request = GetPullRequest {
                project: project()?,
                owner,
                repo,
                number,
            };
            print(
                &call(
                    &config,
                    ObserveServiceClient::new,
                    |mut client| async move { client.get_pull(request).await },
                )
                .await?,
            )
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
                    &config,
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
                    &config,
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
                    &config,
                    ObserveServiceClient::new,
                    |mut client| async move { client.list_stage_runs(request).await },
                )
                .await?,
            )
        }
        Command::Tickets(command) => tickets::run(&config, project, *command).await,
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
fn split_repository(repository: &str) -> Result<(String, String), Error> {
    match repository.split_once('/') {
        Some((owner, repo)) if !owner.is_empty() && !repo.is_empty() && !repo.contains('/') => {
            Ok((owner.to_owned(), repo.to_owned()))
        }
        _ => Err(Error::Usage(format!(
            "repository {repository:?} is not OWNER/REPO"
        ))),
    }
}

/// Connects to the plane at `config.address`, builds the service client with `client` and
/// makes the one call `rpc` makes on it, all within `config.timeout`; expiry is
/// [`Error::Unreachable`], since nothing answered.
pub(crate) async fn call<C, Fut, M>(
    config: &Config,
    client: impl FnOnce(Channel) -> C,
    rpc: impl FnOnce(C) -> Fut,
) -> Result<M, Error>
where
    Fut: Future<Output = Result<Response<M>, Status>>,
{
    let answer = async {
        let channel = connect(&config.address).await?;
        rpc(client(channel)).await.map_err(Error::Rpc)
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
