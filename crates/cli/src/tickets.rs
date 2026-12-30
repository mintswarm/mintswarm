//! The ticket commands: each builds one request, makes its one `IntakeService` call with the
//! header `x-mintswarm-client: cli`, and prints the answer.
//!
//! The writes, `draft` and `submit`, send a `session` and a `request_id`, each the flag's
//! UUID or a fresh UUIDv7. Every failure after the command line and config are read is
//! wrapped in [`Error::Sent`], so its line ends with the ids sent and a retry can send them
//! again. The CLI does not retry by itself.

use mintswarm_proto::control::v1::intake_service_client::IntakeServiceClient;
use mintswarm_proto::control::v1::{
    DraftTicketRequest, ItemKind, SearchTicketsRequest, SubmitTicketRequest, ValidateTicketRequest,
};
use tonic::metadata::MetadataValue;

use crate::commands::{Connection, call, paging, print};
use crate::error::Error;
use crate::{Content, Identity, TicketKind, Tickets};

/// The `x-mintswarm-client` value the CLI sends.
const CLIENT: &str = "cli";

/// Runs the ticket command `command`; `project` gives the project, or the usage error when
/// none is set.
///
/// # Errors
///
/// [`Error::Usage`] before any connect, and otherwise the errors of [`call`] and [`print`],
/// wrapped in [`Error::Sent`] for a write.
pub async fn run(
    connection: &Connection,
    project: impl Fn() -> Result<String, Error>,
    command: Tickets,
) -> Result<(), Error> {
    match command {
        Tickets::Draft {
            draft,
            etag,
            content,
            identity,
        } => {
            let (parent, name, etag) = match draft {
                Some(name) => (String::new(), name, etag.unwrap_or_default()),
                None => (
                    format!("projects/{}", project()?),
                    String::new(),
                    String::new(),
                ),
            };
            let (session, request_id) = resolve(&identity);
            let request = draft_request(parent, name, etag, content, &session, &request_id);
            sent(&session, &request_id, async {
                print(
                    &call(
                        connection,
                        IntakeServiceClient::new,
                        |mut client| async move { client.draft_ticket(with_client(request)).await },
                    )
                    .await?,
                )
            })
            .await
        }
        Tickets::Validate { name } => {
            let request = ValidateTicketRequest { name };
            print(
                &call(
                    connection,
                    IntakeServiceClient::new,
                    |mut client| async move { client.validate_ticket(with_client(request)).await },
                )
                .await?,
            )
        }
        Tickets::Search {
            query,
            kinds,
            states,
            open,
            components,
            page,
        } => {
            let (page_size, page_token) = paging(page);
            let request = SearchTicketsRequest {
                parent: format!("projects/{}", project()?),
                query: query.unwrap_or_default(),
                kinds: kinds
                    .into_iter()
                    .map(|kind| item_kind(kind) as i32)
                    .collect(),
                states,
                open,
                components,
                page_size,
                page_token,
            };
            print(
                &call(
                    connection,
                    IntakeServiceClient::new,
                    |mut client| async move { client.search_tickets(with_client(request)).await },
                )
                .await?,
            )
        }
        Tickets::Submit {
            name,
            etag,
            identity,
        } => {
            let (session, request_id) = resolve(&identity);
            let request = SubmitTicketRequest {
                name,
                etag,
                request_id: request_id.clone(),
                session: session.clone(),
            };
            sent(&session, &request_id, async {
                print(
                    &call(connection, IntakeServiceClient::new, |mut client| async move {
                        client.submit_ticket(with_client(request)).await
                    })
                    .await?,
                )
            })
            .await
        }
    }
}

/// The `DraftTicketRequest` of a create (`parent` set) or an update (`name` and `etag` set),
/// with the content field for field.
fn draft_request(
    parent: String,
    name: String,
    etag: String,
    content: Content,
    session: &str,
    request_id: &str,
) -> DraftTicketRequest {
    DraftTicketRequest {
        parent,
        name,
        etag,
        request_id: request_id.to_owned(),
        session: session.to_owned(),
        kind: content.kind.unwrap_or_default(),
        title: content.title.unwrap_or_default(),
        problem: content.problem.unwrap_or_default(),
        suggested_approach: content.suggested_approach.unwrap_or_default(),
        non_goals: content.non_goals.unwrap_or_default(),
        acceptance_criteria: content.criteria,
        components: content.components,
        parent_issue: content.parent_issue,
        blocked_by: content.blocked_by,
        labels: content.labels,
        mintswarm_label: content.mintswarm_label,
    }
}

/// The write's `session` and `request_id`: the flags' UUIDs, or fresh UUIDv7s, as hyphenated
/// lower-case text.
fn resolve(identity: &Identity) -> (String, String) {
    let id = |given: Option<uuid::Uuid>| given.unwrap_or_else(uuid::Uuid::now_v7).to_string();
    (id(identity.session), id(identity.request_id))
}

/// Awaits `write` and wraps its error in [`Error::Sent`] with the ids it sent.
async fn sent(
    session: &str,
    request_id: &str,
    write: impl Future<Output = Result<(), Error>>,
) -> Result<(), Error> {
    write.await.map_err(|error| Error::Sent {
        session: session.to_owned(),
        request_id: request_id.to_owned(),
        error: Box::new(error),
    })
}

/// `message` as a request with the header `x-mintswarm-client: cli`.
fn with_client<M>(message: M) -> tonic::Request<M> {
    let mut request = tonic::Request::new(message);
    request
        .metadata_mut()
        .insert("x-mintswarm-client", MetadataValue::from_static(CLIENT));
    request
}

/// The `ItemKind` a `--kind` value names.
fn item_kind(kind: TicketKind) -> ItemKind {
    match kind {
        TicketKind::Design => ItemKind::Design,
        TicketKind::Plan => ItemKind::Plan,
        TicketKind::Implementation => ItemKind::Implementation,
        TicketKind::Goal => ItemKind::Goal,
        TicketKind::Idea => ItemKind::Idea,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_kind_maps_to_its_item_kind() {
        let pairs = [
            (TicketKind::Design, ItemKind::Design),
            (TicketKind::Plan, ItemKind::Plan),
            (TicketKind::Implementation, ItemKind::Implementation),
            (TicketKind::Goal, ItemKind::Goal),
            (TicketKind::Idea, ItemKind::Idea),
        ];
        for (kind, expected) in pairs {
            assert_eq!(item_kind(kind), expected, "{kind:?}");
        }
    }
}
