//! [`FactsServiceImpl`], the RPCs of `mintswarm.facts.v1.FactsService` over the facts table: the
//! fact feed's `ListFacts`, and `GetReport`, which answers `UNIMPLEMENTED` until the plane serves
//! its reports (#2500).
//!
//! - **Cursor.** A page's `next` is its last row's feed id as hyphenated UUID text, and `after`
//!   on an empty page. An `after` that does not parse as a UUID is `INVALID_ARGUMENT`
//!   `CURSOR_INVALID`; any text that parses is a position in the feed.
//! - **Limit.** Zero reads as [`PAGE_SIZE_DEFAULT`], a larger limit is capped at
//!   [`PAGE_SIZE_MAX`], and a negative one is `INVALID_ARGUMENT` `LIMIT_INVALID`.
//! - **Failures.** No connection, a closed one or no answer in time is `UNAVAILABLE`
//!   `DATABASE_UNAVAILABLE`; any other failure, a stored row that does not decode included, is
//!   `INTERNAL` `DATABASE_FAILED`. Each failure is logged.
//! - **Sessions.** With [`FactsServiceImpl::with_sessions`], both RPCs call the session check
//!   first.
//!
//! The rows' bytes go to [`otlp::list_facts_page`], so this module names no OTLP type.

use mintswarm_proto::facts::v1::facts_service_server::FactsService;
use mintswarm_proto::facts::v1::{
    GetReportRequest, GetReportResponse, ListFactsRequest, ListFactsResponse,
};
use mintswarm_proto::otlp;
use tonic::{Code, Request, Response, Status};
use uuid::Uuid;

use super::{PgFacts, PgFactsError, StoredFact};
use crate::auth_service::SessionCheck;
use crate::observe::{PAGE_SIZE_DEFAULT, PAGE_SIZE_MAX, error};

/// The fact feed's `FactsService` over a [`PgFacts`] store.
#[derive(Clone, Debug)]
pub struct FactsServiceImpl {
    store: PgFacts,
    sessions: Option<SessionCheck>,
}

impl FactsServiceImpl {
    /// The service over `store`, answering without a session.
    pub fn new(store: PgFacts) -> Self {
        Self {
            store,
            sessions: None,
        }
    }

    /// The service requiring a session on both RPCs through `check`: a refused session is
    /// `UNAUTHENTICATED`, before the request is read.
    #[must_use]
    pub fn with_sessions(mut self, check: SessionCheck) -> Self {
        self.sessions = Some(check);
        self
    }

    /// Checks the session of `request`, when the service requires one.
    async fn authenticate<T>(&self, request: &Request<T>) -> Result<(), Status> {
        if let Some(check) = &self.sessions {
            check.authenticate(request.metadata()).await?;
        }
        Ok(())
    }
}

/// The feed id `text` reads after: `None` for empty text, and `INVALID_ARGUMENT`
/// `CURSOR_INVALID` for text that does not parse as a UUID.
pub(crate) fn after(text: &str) -> Result<Option<Uuid>, Status> {
    if text.is_empty() {
        return Ok(None);
    }
    Uuid::try_parse(text).map(Some).map_err(|_| {
        error(
            Code::InvalidArgument,
            "CURSOR_INVALID",
            "the cursor is not one the feed gave",
            &[],
        )
    })
}

/// The number of rows a `limit` asks for: [`PAGE_SIZE_DEFAULT`] for zero, at most
/// [`PAGE_SIZE_MAX`], and `INVALID_ARGUMENT` `LIMIT_INVALID` for a negative one.
pub(crate) fn limit(limit: i32) -> Result<u32, Status> {
    let rows = match usize::try_from(limit) {
        Ok(0) => PAGE_SIZE_DEFAULT,
        Ok(rows) => rows.min(PAGE_SIZE_MAX),
        Err(_) => {
            return Err(error(
                Code::InvalidArgument,
                "LIMIT_INVALID",
                "the limit is negative",
                &[],
            ));
        }
    };
    Ok(u32::try_from(rows).unwrap_or(u32::MAX))
}

/// The page's `next`: the last row's feed id as hyphenated text, or `after` as it was sent when
/// there is no row.
pub(crate) fn next(after: &str, rows: &[StoredFact]) -> String {
    match rows.last() {
        Some(row) => row.feed_id.hyphenated().to_string(),
        None => after.to_owned(),
    }
}

/// The status of a store failure, logged: `UNAVAILABLE` `DATABASE_UNAVAILABLE` when no connection
/// could be had, it closed or the database did not answer in time, and `INTERNAL`
/// `DATABASE_FAILED` for any other.
pub(crate) fn store_status(failure: PgFactsError) -> Status {
    tracing::warn!(error = %failure, "a fact feed read failed");
    let unreachable = match &failure {
        PgFactsError::Pool(_) | PgFactsError::Unanswered(_) => true,
        PgFactsError::Query(error) => error.is_closed(),
        _ => false,
    };
    if unreachable {
        error(
            Code::Unavailable,
            "DATABASE_UNAVAILABLE",
            "the database is unreachable",
            &[],
        )
    } else {
        failed()
    }
}

/// `INTERNAL` `DATABASE_FAILED`.
fn failed() -> Status {
    error(Code::Internal, "DATABASE_FAILED", "the read failed", &[])
}

#[tonic::async_trait]
impl FactsService for FactsServiceImpl {
    async fn list_facts(
        &self,
        request: Request<ListFactsRequest>,
    ) -> Result<Response<ListFactsResponse>, Status> {
        self.authenticate(&request).await?;
        let request = request.into_inner();
        let from = after(&request.after)?;
        let rows = limit(request.limit)?;
        let page = self.store.page(from, rows).await.map_err(store_status)?;
        let next = next(&request.after, &page);
        let response = otlp::list_facts_page(
            page.iter().map(|row| (row.signal, row.bytes.as_slice())),
            next,
        )
        .map_err(|failure| {
            tracing::warn!(error = %failure, "a stored fact does not decode");
            failed()
        })?;
        Ok(Response::new(response))
    }

    async fn get_report(
        &self,
        request: Request<GetReportRequest>,
    ) -> Result<Response<GetReportResponse>, Status> {
        self.authenticate(&request).await?;
        Err(Status::unimplemented(
            "the plane does not serve fact reports yet (#2500)",
        ))
    }
}
