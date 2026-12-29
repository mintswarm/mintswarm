//! The page tokens of the Control API's list reads (§11): an opaque keyset cursor, bound to the
//! read it came from.
//!
//! The same tokens page `IntakeService`'s `SearchTickets`, whose read is `SearchTickets` and
//! whose cursor is an item's.
//!
//! A token is the URL-safe base64, without padding, of a JSON record
//! `{ "v": 1, "rpc", "project", "filter", "after" }`:
//!
//! - `rpc` names the list read, and `project` the project it read (empty for `ListProjects`);
//! - `filter` is the hex SHA-256 of the read's canonical filter form ([`item_filter_form`],
//!   [`ticket_filter_form`], [`pull_filter_form`], [`job_filter_form`], [`run_filter_form`],
//!   [`directive_filter_form`], [`warning_filter_form`], [`review_log_filter_form`],
//!   [`attention_filter_form`], [`drafts_filter_form`]), so a token
//!   is refused under any other filter;
//! - `after` is the cursor: `{ "u", "i" }` for items and tickets, `{ "u", "r", "n" }` for pulls,
//!   `{ "p" }` for projects, `{ "j" }` for jobs, the job id, `{ "s", "a" }` for stage runs,
//!   the start in integer microseconds and the attempt id, `{ "r", "j" }` for directives,
//!   a pending directive's rank or 0 for a held one, and the job id, `{ "o", "w" }` for
//!   warnings, the opening in integer microseconds and the warning's id, and `{ "e" }` for the
//!   review log, the entry's id, and `{ "g", "o", "k" }` for the attention list, a row's group,
//!   its oldest entry's opening in integer microseconds and its row key, and `{ "d" }` for
//!   drafts, the issue number, `u` being integer
//!   microseconds or `null`. A number above a
//!   `bigint`, a time a `timestamptz` cannot hold, an empty attempt or warning id, or an entry id
//!   that is not a hyphenated lower-case UUID is refused, since no stored row has one. A
//!   warning's opening may be any `bigint`: the warnings are paged in memory.
//!
//! The page size and the view are not bound: a client may change them between pages. The
//! attention list's view is the exception: it is its filter form ([`attention_filter_form`]), as
//! the drafts' session is theirs ([`drafts_filter_form`]). The token
//! is not signed: it names only where a page starts, and a forged one reads nothing the caller
//! could not read with the first page.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use mintswarm_domain::ids::{IssueNumber, PrNumber, ProjectId};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use super::review_log::ReviewLogFilter;
use super::{DirectiveFilter, JobFilter, RunFilter, WarningFilter};
use crate::intake::TicketFilter;
use crate::item_dag::{ItemCursor, ItemFilter, PullCursor, PullFilter, micros};
use crate::queue::RunCursor;
use mintswarm_proto::control::v1 as pb;
use uuid::Uuid;

/// The record version this module writes and reads.
const VERSION: u64 = 1;

/// The earliest time a `timestamptz` holds, 4714-11-24 BC 00:00 UTC, in microseconds since the
/// Unix epoch.
pub const TIMESTAMPTZ_MIN_MICROS: i64 = -210_866_803_200_000_000;

/// The latest time the store's reads take, the last microsecond of 294246 UTC, in microseconds
/// since the Unix epoch. A `timestamptz` holds later times, but the Postgres store turns a
/// cursor into one as `bigint * interval '1 microsecond'`, a `float8` product that is refused
/// once it rounds to 2^63; every value up to this bound converts, and is a valid `timestamptz`.
pub const TIMESTAMPTZ_MAX_MICROS: i64 = 9_223_371_244_799_999_999;

/// Whether the store's reads take the time `micros` microseconds after the Unix epoch: from
/// [`TIMESTAMPTZ_MIN_MICROS`] to [`TIMESTAMPTZ_MAX_MICROS`]. `i64::MAX`, which
/// [`micros`](crate::item_dag::micros) saturates to, is beyond it.
pub(crate) fn timestamptz_holds(micros: i64) -> bool {
    (TIMESTAMPTZ_MIN_MICROS..=TIMESTAMPTZ_MAX_MICROS).contains(&micros)
}

/// The list read a token belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Rpc {
    Projects,
    Items,
    Tickets,
    Pulls,
    Jobs,
    StageRuns,
    Directives,
    Warnings,
    ReviewLog,
    Attention,
    Drafts,
}

impl Rpc {
    fn as_str(self) -> &'static str {
        match self {
            Self::Projects => "ListProjects",
            Self::Items => "ListItems",
            Self::Tickets => "SearchTickets",
            Self::Pulls => "ListPulls",
            Self::Jobs => "ListJobs",
            Self::StageRuns => "ListStageRuns",
            Self::Directives => "ListDirectives",
            Self::Warnings => "ListWarnings",
            Self::ReviewLog => "ListReviewLog",
            Self::Attention => "ListAttention",
            Self::Drafts => "ListDrafts",
        }
    }
}

/// Where the next page starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum After {
    Project(ProjectId),
    Item(ItemCursor),
    Pull(PullCursor),
    /// The id of the previous page's last job.
    Job(i64),
    Run(RunCursor),
    Directive(DirectiveCursor),
    Warning(WarningCursor),
    /// The id of the previous page's last review log entry.
    Entry(Uuid),
    Attention(AttentionCursor),
    /// The issue number of the previous page's last draft.
    Draft(IssueNumber),
}

/// Where a page of attention rows starts: after the row of this group, oldest entry and key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AttentionCursor {
    /// The previous page's last row's group, its `AttentionGroup` value.
    pub(crate) group: i32,
    /// When its oldest entry opened, in integer microseconds.
    pub(crate) oldest: i64,
    /// Its row key, never empty.
    pub(crate) row: String,
}

/// Where a page of directives starts: after the directive of this rank and job. A pending
/// directive's cursor has its 1-based rank, and a held one's rank 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DirectiveCursor {
    /// The previous page's last rank; 0 when it was a held directive.
    pub(crate) rank: u32,
    /// The previous page's last job id.
    pub(crate) job: i64,
}

/// Where a page of warnings starts: after the warning of this opening and id.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct WarningCursor {
    /// When the previous page's last warning opened, in integer microseconds.
    pub(crate) opened_at: i64,
    /// Its id, never empty.
    pub(crate) id: String,
}

/// A token that is malformed, of an unknown version, or of another read, project or filter.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct InvalidToken;

/// `values` sorted and each once, as JSON strings.
fn set<'a>(values: impl IntoIterator<Item = &'a str>) -> Value {
    let mut values: Vec<&str> = values.into_iter().collect();
    values.sort_unstable();
    values.dedup();
    Value::from(values)
}

/// `object` with its entries inserted in key order, whatever map order `serde_json` keeps.
fn sorted(mut entries: Vec<(&str, Value)>) -> Value {
    entries.sort_by_key(|(key, _)| *key);
    let mut map = Map::new();
    for (key, value) in entries {
        map.insert(key.to_owned(), value);
    }
    Value::Object(map)
}

/// The canonical form of an item filter: every field, repeated values sorted and once,
/// `waiting_on` in ASCII lower case, times in whole microseconds and unset fields `null`.
pub(crate) fn item_filter_form(filter: &ItemFilter) -> Value {
    sorted(vec![
        ("admitted", json!(filter.admitted)),
        ("kinds", set(filter.kinds.iter().map(|kind| kind.as_str()))),
        ("open", json!(filter.open)),
        (
            "parent",
            json!(filter.parent.as_ref().map(|parent| parent.0)),
        ),
        ("states", set(filter.states.iter().map(String::as_str))),
        ("updated_after", json!(filter.updated_after.map(micros))),
        ("waiting", json!(filter.waiting)),
        (
            "waiting_on",
            json!(
                filter
                    .waiting_on
                    .as_ref()
                    .map(|login| login.to_ascii_lowercase())
            ),
        ),
    ])
}

/// The canonical form of a ticket search's filter: every field, the kinds, states and
/// components sorted and once, and the query and `open` as given, `open` `null` when unset. The
/// query keeps its case, since the store folds it.
pub(crate) fn ticket_filter_form(filter: &TicketFilter) -> Value {
    sorted(vec![
        (
            "components",
            set(filter.components.iter().map(String::as_str)),
        ),
        ("kinds", set(filter.kinds.iter().map(|kind| kind.as_str()))),
        ("open", json!(filter.open)),
        ("query", Value::from(filter.query.as_str())),
        ("states", set(filter.states.iter().map(String::as_str))),
    ])
}

/// The canonical form of a pull filter: every field, repeated values sorted and once,
/// repositories in ASCII lower case, times in whole microseconds and unset fields `null`.
pub(crate) fn pull_filter_form(filter: &PullFilter) -> Value {
    let repositories: Vec<String> = filter
        .repositories
        .iter()
        .map(|repository| repository.to_ascii_lowercase())
        .collect();
    sorted(vec![
        ("item", json!(filter.item.as_ref().map(|item| item.0))),
        ("linked", json!(filter.linked)),
        ("open", json!(filter.open)),
        (
            "phases",
            set(filter.phases.iter().map(|phase| phase.as_str())),
        ),
        ("repositories", set(repositories.iter().map(String::as_str))),
        ("updated_after", json!(filter.updated_after.map(micros))),
    ])
}

/// The canonical form of a job filter: every field, repeated values sorted and once, the
/// repositories in ASCII lower case and unset fields `null`. The pull filter is `null` unless
/// both its parts are set, and a class of `JOB_CLASS_UNSPECIFIED`, every class, is `null` as
/// an unset class is.
pub(crate) fn job_filter_form(filter: &JobFilter) -> Value {
    let (pull_repository, pull_number) = match &filter.pull {
        Some((repository, number)) => (json!(repository.to_ascii_lowercase()), json!(number)),
        None => (Value::Null, Value::Null),
    };
    sorted(vec![
        (
            "class",
            json!(
                filter
                    .class
                    .filter(|class| *class != pb::JobClass::Unspecified)
                    .map(|class| class.as_str_name())
            ),
        ),
        (
            "executors",
            set(filter
                .executors
                .iter()
                .map(|executor| executor.as_str_name())),
        ),
        ("number", json!(filter.number)),
        ("pull_number", pull_number),
        ("pull_repository", pull_repository),
        ("ready", json!(filter.ready)),
        (
            "repository",
            json!(
                filter
                    .repository
                    .as_ref()
                    .map(|repository| repository.to_ascii_lowercase())
            ),
        ),
        (
            "statuses",
            set(filter.statuses.iter().map(|status| status.as_str_name())),
        ),
    ])
}

/// The canonical form of a stage-run filter: every field, the kinds sorted and once, times in
/// whole microseconds and unset fields `null`.
pub(crate) fn run_filter_form(filter: &RunFilter) -> Value {
    sorted(vec![
        ("ended_after", json!(filter.ended_after.map(micros))),
        ("item", json!(filter.item.as_ref().map(|item| item.0))),
        (
            "kinds",
            set(filter.kinds.iter().map(|kind| kind.as_str_name())),
        ),
        ("running", json!(filter.running)),
    ])
}

/// The canonical form of a directive filter: the session in its canonical text or `null`, and
/// the states sorted and once.
pub(crate) fn directive_filter_form(filter: &DirectiveFilter) -> Value {
    sorted(vec![
        ("session", json!(filter.session)),
        (
            "states",
            set(filter.states.iter().map(|state| state.as_str_name())),
        ),
    ])
}

/// The canonical form of a warning filter: the kinds sorted and once, and the unset plane-wide
/// filter `null`.
pub(crate) fn warning_filter_form(filter: &WarningFilter) -> Value {
    sorted(vec![
        (
            "kinds",
            set(filter.kinds.iter().map(|kind| kind.as_str_name())),
        ),
        ("plane_wide", json!(filter.plane_wide)),
    ])
}

/// The canonical form of a review log filter: every field, the kinds and judged kinds sorted and
/// once, the time in whole microseconds and unset fields `null`.
pub(crate) fn review_log_filter_form(filter: &ReviewLogFilter) -> Value {
    sorted(vec![
        ("item", json!(filter.item.as_ref().map(|item| item.0))),
        (
            "judged_kinds",
            set(filter.judged_kinds.iter().map(String::as_str)),
        ),
        (
            "kinds",
            set(filter.kinds.iter().map(|kind| kind.as_str_name())),
        ),
        ("passed", json!(filter.passed)),
        ("recorded_after", json!(filter.recorded_after.map(micros))),
    ])
}

/// The canonical form of an attention read's filter: its view, which binds the token, so a page
/// of one view never continues another.
pub(crate) fn attention_filter_form(full: bool) -> Value {
    sorted(vec![("view", json!(if full { "FULL" } else { "DEFAULT" }))])
}

/// The canonical form of a drafts read's filter: the session whose drafts it lists, in its
/// canonical text, which binds the token, so a page of one session's drafts never continues
/// another's.
pub(crate) fn drafts_filter_form(session: &str) -> Value {
    sorted(vec![("session", json!(session))])
}

/// The hex SHA-256 of `form`'s JSON text.
fn digest(form: &Value) -> String {
    Sha256::digest(form.to_string().as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The token of the page after `after`, of `rpc` over `project` under the filter `form`.
pub(crate) fn encode(rpc: Rpc, project: &str, form: &Value, after: &After) -> String {
    let after = match after {
        After::Project(project) => json!({ "p": project.0 }),
        After::Item(cursor) => json!({ "u": cursor.updated_at, "i": cursor.issue.0 }),
        After::Pull(cursor) => json!({
            "u": cursor.updated_at,
            "r": cursor.repository,
            "n": cursor.number.0,
        }),
        After::Job(id) => json!({ "j": id }),
        After::Run(cursor) => json!({ "s": cursor.started_at, "a": cursor.attempt }),
        After::Directive(cursor) => json!({ "r": cursor.rank, "j": cursor.job }),
        After::Warning(cursor) => json!({ "o": cursor.opened_at, "w": cursor.id }),
        After::Entry(id) => json!({ "e": id.hyphenated().to_string() }),
        After::Attention(cursor) => {
            json!({ "g": cursor.group, "o": cursor.oldest, "k": cursor.row })
        }
        After::Draft(issue) => json!({ "d": issue.0 }),
    };
    let record = sorted(vec![
        ("after", after),
        ("filter", Value::from(digest(form))),
        ("project", Value::from(project)),
        ("rpc", Value::from(rpc.as_str())),
        ("v", Value::from(VERSION)),
    ]);
    URL_SAFE_NO_PAD.encode(record.to_string())
}

/// The cursor `token` holds, when it is a token of `rpc` over `project` under the filter
/// `form`.
pub(crate) fn decode(
    token: &str,
    rpc: Rpc,
    project: &str,
    form: &Value,
) -> Result<After, InvalidToken> {
    let bytes = URL_SAFE_NO_PAD.decode(token).map_err(|_| InvalidToken)?;
    let record: Value = serde_json::from_slice(&bytes).map_err(|_| InvalidToken)?;
    let record = record.as_object().ok_or(InvalidToken)?;
    let text = |object: &Map<String, Value>, key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or(InvalidToken)
    };
    // A number is one a `bigint` holds, as every stored number is.
    let number = |object: &Map<String, Value>, key: &str| {
        object
            .get(key)
            .and_then(Value::as_i64)
            .and_then(|number| u64::try_from(number).ok())
            .ok_or(InvalidToken)
    };
    if record.get("v").and_then(Value::as_u64) != Some(VERSION)
        || text(record, "rpc")? != rpc.as_str()
        || text(record, "project")? != project
        || text(record, "filter")? != digest(form)
    {
        return Err(InvalidToken);
    }
    let after = record
        .get("after")
        .and_then(Value::as_object)
        .ok_or(InvalidToken)?;
    let updated = || match after.get("u") {
        Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_i64()
            .filter(|micros| timestamptz_holds(*micros))
            .map(Some)
            .ok_or(InvalidToken),
        None => Err(InvalidToken),
    };
    Ok(match rpc {
        Rpc::Projects => After::Project(ProjectId(text(after, "p")?)),
        Rpc::Items | Rpc::Tickets => After::Item(ItemCursor {
            updated_at: updated()?,
            issue: IssueNumber(number(after, "i")?),
        }),
        Rpc::Pulls => After::Pull(PullCursor {
            updated_at: updated()?,
            repository: text(after, "r")?,
            number: PrNumber(number(after, "n")?),
        }),
        Rpc::Jobs => After::Job(
            after
                .get("j")
                .and_then(Value::as_i64)
                .filter(|id| *id >= 0)
                .ok_or(InvalidToken)?,
        ),
        Rpc::StageRuns => After::Run(RunCursor {
            started_at: after
                .get("s")
                .and_then(Value::as_i64)
                .filter(|micros| timestamptz_holds(*micros))
                .ok_or(InvalidToken)?,
            attempt: Some(text(after, "a")?)
                .filter(|attempt| !attempt.is_empty())
                .ok_or(InvalidToken)?,
        }),
        Rpc::Directives => After::Directive(DirectiveCursor {
            rank: after
                .get("r")
                .and_then(Value::as_u64)
                .and_then(|rank| u32::try_from(rank).ok())
                .ok_or(InvalidToken)?,
            job: after
                .get("j")
                .and_then(Value::as_i64)
                .filter(|id| *id >= 0)
                .ok_or(InvalidToken)?,
        }),
        Rpc::Warnings => After::Warning(WarningCursor {
            opened_at: after.get("o").and_then(Value::as_i64).ok_or(InvalidToken)?,
            id: Some(text(after, "w")?)
                .filter(|id| !id.is_empty())
                .ok_or(InvalidToken)?,
        }),
        Rpc::Attention => After::Attention(AttentionCursor {
            group: after
                .get("g")
                .and_then(Value::as_i64)
                .and_then(|group| i32::try_from(group).ok())
                .ok_or(InvalidToken)?,
            oldest: after.get("o").and_then(Value::as_i64).ok_or(InvalidToken)?,
            row: Some(text(after, "k")?)
                .filter(|row| !row.is_empty())
                .ok_or(InvalidToken)?,
        }),
        Rpc::Drafts => After::Draft(IssueNumber(number(after, "d")?)),
        Rpc::ReviewLog => {
            let text = text(after, "e")?;
            After::Entry(
                Uuid::try_parse(&text)
                    .ok()
                    .filter(|id| id.hyphenated().to_string() == text)
                    .ok_or(InvalidToken)?,
            )
        }
    })
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use mintswarm_domain::item_dag::NodeKind;
    use mintswarm_domain::item_dag::pull::PullPhase;
    use mintswarm_proto::control::v1::{DirectiveState, JobClass, WarningKind};
    use mintswarm_proto::job::v1::{Executor, JobKind, JobStatus};

    use super::*;

    fn items() -> Value {
        item_filter_form(&ItemFilter::default())
    }

    #[test]
    fn a_round_trip_keeps_each_cursor() {
        let cursors = [
            (Rpc::Projects, "", After::Project(ProjectId("p".to_owned()))),
            (
                Rpc::Items,
                "p",
                After::Item(ItemCursor {
                    updated_at: Some(-5),
                    issue: IssueNumber(7),
                }),
            ),
            (
                Rpc::Items,
                "p",
                After::Item(ItemCursor {
                    updated_at: None,
                    issue: IssueNumber(1),
                }),
            ),
            (
                Rpc::Pulls,
                "p",
                After::Pull(PullCursor {
                    updated_at: Some(1_800_000_000_000_000),
                    repository: "o/r".to_owned(),
                    number: PrNumber(9),
                }),
            ),
            (
                Rpc::Pulls,
                "p",
                After::Pull(PullCursor {
                    updated_at: None,
                    repository: "o/r".to_owned(),
                    number: PrNumber(9),
                }),
            ),
        ];
        let cursors = cursors.into_iter().chain([
            (Rpc::Jobs, "p", After::Job(42)),
            (Rpc::Jobs, "p", After::Job(i64::MAX)),
            (
                Rpc::Directives,
                "p",
                After::Directive(DirectiveCursor { rank: 3, job: 12 }),
            ),
            (
                Rpc::Directives,
                "p",
                After::Directive(DirectiveCursor { rank: 0, job: 12 }),
            ),
            (
                Rpc::StageRuns,
                "p",
                After::Run(RunCursor {
                    started_at: -7,
                    attempt: "a-1".to_owned(),
                }),
            ),
            (
                Rpc::StageRuns,
                "p",
                After::Run(RunCursor {
                    started_at: TIMESTAMPTZ_MAX_MICROS,
                    attempt: "0f".to_owned(),
                }),
            ),
            (
                Rpc::Warnings,
                "p",
                After::Warning(WarningCursor {
                    opened_at: 5,
                    id: "github_outage:1".to_owned(),
                }),
            ),
            (
                Rpc::Warnings,
                "p",
                After::Warning(WarningCursor {
                    opened_at: i64::MAX,
                    id: "field_drift:0f".to_owned(),
                }),
            ),
            (
                Rpc::ReviewLog,
                "p",
                After::Entry(Uuid::from_u128(0x0192_3456_789a_7bcd_8ef0_1234_5678_9abc)),
            ),
            (Rpc::ReviewLog, "p", After::Entry(Uuid::nil())),
            (
                Rpc::Attention,
                "p",
                After::Attention(AttentionCursor {
                    group: 2,
                    oldest: -5,
                    row: "o/code#12".to_owned(),
                }),
            ),
        ]);
        for (rpc, project, after) in cursors {
            let token = encode(rpc, project, &items(), &after);
            assert!(
                token
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_'),
                "{token} is URL-safe base64 without padding"
            );
            assert_eq!(decode(&token, rpc, project, &items()), Ok(after));
        }
    }

    #[test]
    fn an_attention_token_is_bound_to_its_view_and_names_a_row() {
        let after = After::Attention(AttentionCursor {
            group: 1,
            oldest: 7,
            row: "12".to_owned(),
        });
        let full = attention_filter_form(true);
        let token = encode(Rpc::Attention, "p", &full, &after);
        assert_eq!(decode(&token, Rpc::Attention, "p", &full), Ok(after));
        let default = attention_filter_form(false);
        assert_eq!(
            decode(&token, Rpc::Attention, "p", &default),
            Err(InvalidToken)
        );
        let empty = After::Attention(AttentionCursor {
            group: 1,
            oldest: 7,
            row: String::new(),
        });
        let token = encode(Rpc::Attention, "p", &full, &empty);
        assert_eq!(
            decode(&token, Rpc::Attention, "p", &full),
            Err(InvalidToken)
        );
    }

    #[test]
    fn a_drafts_token_is_bound_to_its_session_and_names_an_issue() {
        let after = After::Draft(IssueNumber(12));
        let mine = drafts_filter_form("0190f1d2-0000-7000-8000-000000000001");
        let token = encode(Rpc::Drafts, "p", &mine, &after);
        assert_eq!(decode(&token, Rpc::Drafts, "p", &mine), Ok(after));
        let theirs = drafts_filter_form("0190f1d2-0000-7000-8000-000000000002");
        let record = |value: Value| URL_SAFE_NO_PAD.encode(value.to_string());
        let foreign = |after: Value| {
            record(json!({
                "v": 1, "rpc": "ListDrafts", "project": "p", "filter": digest(&mine),
                "after": after,
            }))
        };
        let refused = [
            ("another session", decode(&token, Rpc::Drafts, "p", &theirs)),
            ("another project", decode(&token, Rpc::Drafts, "q", &mine)),
            ("another RPC", decode(&token, Rpc::Attention, "p", &mine)),
            (
                "an item token",
                decode(
                    &encode(
                        Rpc::Items,
                        "p",
                        &mine,
                        &After::Item(ItemCursor {
                            updated_at: None,
                            issue: IssueNumber(12),
                        }),
                    ),
                    Rpc::Drafts,
                    "p",
                    &mine,
                ),
            ),
            (
                "a negative issue",
                decode(&foreign(json!({ "d": -1 })), Rpc::Drafts, "p", &mine),
            ),
            (
                "a huge issue",
                decode(&foreign(json!({ "d": u64::MAX })), Rpc::Drafts, "p", &mine),
            ),
            (
                "no issue",
                decode(&foreign(json!({ "i": 12 })), Rpc::Drafts, "p", &mine),
            ),
        ];
        for (what, result) in refused {
            assert_eq!(result, Err(InvalidToken), "{what}");
        }
    }

    #[test]
    fn filters_differing_in_order_duplicates_or_case_share_a_digest() {
        let at = Some(SystemTime::UNIX_EPOCH + Duration::from_nanos(1_500));
        let one = ItemFilter {
            states: vec!["queued".to_owned(), "done".to_owned()],
            kinds: vec![NodeKind::Plan, NodeKind::Design],
            waiting_on: Some("Alice".to_owned()),
            updated_after: at,
            ..ItemFilter::default()
        };
        let other = ItemFilter {
            states: vec!["done".to_owned(), "queued".to_owned(), "done".to_owned()],
            kinds: vec![NodeKind::Design, NodeKind::Plan, NodeKind::Plan],
            waiting_on: Some("alice".to_owned()),
            updated_after: Some(SystemTime::UNIX_EPOCH + Duration::from_micros(1)),
            ..ItemFilter::default()
        };
        assert_eq!(
            digest(&item_filter_form(&one)),
            digest(&item_filter_form(&other))
        );
        let pulls = |repositories: &[&str], phases: Vec<PullPhase>| {
            pull_filter_form(&PullFilter {
                repositories: repositories.iter().map(|r| (*r).to_owned()).collect(),
                phases,
                ..PullFilter::default()
            })
        };
        assert_eq!(
            digest(&pulls(
                &["o/r", "O/Code"],
                vec![PullPhase::Draft, PullPhase::Ready]
            )),
            digest(&pulls(
                &["o/code", "o/r", "o/R"],
                vec![PullPhase::Ready, PullPhase::Draft]
            ))
        );
        assert_ne!(
            digest(&item_filter_form(&one)),
            digest(&items()),
            "another filter has another digest"
        );
    }

    #[test]
    fn job_and_run_filters_differing_in_order_duplicates_or_case_share_a_digest() {
        let one = JobFilter {
            repository: Some("O/R".to_owned()),
            pull: Some(("O/Code".to_owned(), 5)),
            statuses: vec![JobStatus::Open, JobStatus::Failed],
            executors: vec![Executor::Runner, Executor::Plane],
            ..JobFilter::default()
        };
        let other = JobFilter {
            repository: Some("o/r".to_owned()),
            pull: Some(("o/code".to_owned(), 5)),
            statuses: vec![JobStatus::Failed, JobStatus::Open, JobStatus::Open],
            executors: vec![Executor::Plane, Executor::Runner],
            ..JobFilter::default()
        };
        assert_eq!(
            digest(&job_filter_form(&one)),
            digest(&job_filter_form(&other))
        );
        let unset = digest(&job_filter_form(&JobFilter::default()));
        let every = JobFilter {
            class: Some(JobClass::Unspecified),
            ..JobFilter::default()
        };
        assert_eq!(
            digest(&job_filter_form(&every)),
            unset,
            "every class is unset"
        );
        let staged = JobFilter {
            class: Some(JobClass::Stage),
            ..JobFilter::default()
        };
        assert_ne!(digest(&job_filter_form(&staged)), unset);
        let runs = |kinds: Vec<JobKind>| {
            digest(&run_filter_form(&RunFilter {
                kinds,
                ended_after: Some(SystemTime::UNIX_EPOCH + Duration::from_nanos(1_500)),
                ..RunFilter::default()
            }))
        };
        assert_eq!(
            runs(vec![JobKind::Plan, JobKind::Review]),
            runs(vec![JobKind::Review, JobKind::Plan, JobKind::Plan])
        );
        assert_ne!(runs(vec![JobKind::Plan]), runs(vec![JobKind::Review]));
        let directives = |session: Option<&str>, states: Vec<DirectiveState>| {
            digest(&directive_filter_form(&DirectiveFilter {
                session: session.map(str::to_owned),
                states,
            }))
        };
        assert_eq!(
            directives(
                None,
                vec![
                    DirectiveState::Held,
                    DirectiveState::Pending,
                    DirectiveState::Held
                ]
            ),
            directives(None, vec![DirectiveState::Pending, DirectiveState::Held])
        );
        assert_ne!(
            directives(Some("s"), Vec::new()),
            directives(None, Vec::new())
        );
    }

    #[test]
    fn malformed_job_and_run_cursors_are_refused() {
        let jobs = job_filter_form(&JobFilter::default());
        let runs = run_filter_form(&RunFilter::default());
        let record = |rpc: &str, form: &Value, after: Value| {
            URL_SAFE_NO_PAD.encode(
                json!({
                    "v": 1, "rpc": rpc, "project": "p", "filter": digest(form),
                    "after": after,
                })
                .to_string(),
            )
        };
        let job = |after: Value| decode(&record("ListJobs", &jobs, after), Rpc::Jobs, "p", &jobs);
        let run = |after: Value| {
            decode(
                &record("ListStageRuns", &runs, after),
                Rpc::StageRuns,
                "p",
                &runs,
            )
        };
        assert_eq!(job(json!({ "j": 3 })), Ok(After::Job(3)));
        assert_eq!(
            run(json!({ "s": 1, "a": "x" })),
            Ok(After::Run(RunCursor {
                started_at: 1,
                attempt: "x".to_owned(),
            }))
        );
        let refused = [
            ("negative job", job(json!({ "j": -1 }))),
            ("huge job", job(json!({ "j": u64::MAX }))),
            ("text job", job(json!({ "j": "3" }))),
            ("no job", job(json!({}))),
            ("empty attempt", run(json!({ "s": 1, "a": "" }))),
            ("no attempt", run(json!({ "s": 1 }))),
            ("null start", run(json!({ "s": null, "a": "x" }))),
            (
                "late start",
                run(json!({ "s": TIMESTAMPTZ_MAX_MICROS + 1, "a": "x" })),
            ),
            ("early start", run(json!({ "s": i64::MIN, "a": "x" }))),
        ];
        for (what, result) in refused {
            assert_eq!(result, Err(InvalidToken), "{what}");
        }
        let directives = directive_filter_form(&DirectiveFilter::default());
        let directive = |after: Value| {
            decode(
                &record("ListDirectives", &directives, after),
                Rpc::Directives,
                "p",
                &directives,
            )
        };
        assert_eq!(
            directive(json!({ "r": 2, "j": 9 })),
            Ok(After::Directive(DirectiveCursor { rank: 2, job: 9 }))
        );
        for (what, result) in [
            ("negative rank", directive(json!({ "r": -1, "j": 9 }))),
            ("huge rank", directive(json!({ "r": u64::MAX, "j": 9 }))),
            ("negative job", directive(json!({ "r": 0, "j": -1 }))),
            ("no job", directive(json!({ "r": 0 }))),
        ] {
            assert_eq!(result, Err(InvalidToken), "{what}");
        }
        let warnings = |kinds: Vec<WarningKind>, plane_wide| {
            warning_filter_form(&WarningFilter { kinds, plane_wide })
        };
        let unfiltered = warnings(Vec::new(), None);
        let warning = |after: Value| {
            decode(
                &record("ListWarnings", &unfiltered, after),
                Rpc::Warnings,
                "p",
                &unfiltered,
            )
        };
        assert!(warning(json!({ "o": 1, "w": "x" })).is_ok());
        for (what, result) in [
            ("no opening", warning(json!({ "w": "x" }))),
            ("null opening", warning(json!({ "o": null, "w": "x" }))),
            ("empty id", warning(json!({ "o": 1, "w": "" }))),
            ("no id", warning(json!({ "o": 1 }))),
        ] {
            assert_eq!(result, Err(InvalidToken), "{what}");
        }
        use WarningKind::{FieldDrift, GithubOutage};
        assert_eq!(
            digest(&warnings(
                vec![GithubOutage, FieldDrift, GithubOutage],
                None
            )),
            digest(&warnings(vec![FieldDrift, GithubOutage], None))
        );
        assert_ne!(
            digest(&warnings(Vec::new(), Some(false))),
            digest(&unfiltered)
        );
        let token = encode(Rpc::Jobs, "p", &jobs, &After::Job(3));
        assert_eq!(
            decode(&token, Rpc::StageRuns, "p", &jobs),
            Err(InvalidToken),
            "another RPC"
        );
        assert_eq!(
            decode(&token, Rpc::Jobs, "q", &jobs),
            Err(InvalidToken),
            "another project"
        );
        let ready = job_filter_form(&JobFilter {
            ready: Some(true),
            ..JobFilter::default()
        });
        assert_eq!(
            decode(&token, Rpc::Jobs, "p", &ready),
            Err(InvalidToken),
            "another filter"
        );
    }

    #[test]
    fn review_log_cursors_are_hyphenated_lower_case_uuids() {
        use mintswarm_proto::control::v1::ReviewLogEntryKind::{CapDecision, Gates, Review};
        let form = review_log_filter_form(&ReviewLogFilter::default());
        let entry = |after: Value| {
            let token = URL_SAFE_NO_PAD.encode(
                json!({
                    "v": 1, "rpc": "ListReviewLog", "project": "p", "filter": digest(&form),
                    "after": after,
                })
                .to_string(),
            );
            decode(&token, Rpc::ReviewLog, "p", &form)
        };
        let id = "01923456-789a-7bcd-8ef0-123456789abc";
        assert_eq!(
            entry(json!({ "e": id })),
            Ok(After::Entry(Uuid::parse_str(id).expect("a UUID")))
        );
        for (what, result) in [
            ("upper case", entry(json!({ "e": id.to_uppercase() }))),
            ("simple", entry(json!({ "e": id.replace('-', "") }))),
            ("braced", entry(json!({ "e": format!("{{{id}}}") }))),
            ("urn", entry(json!({ "e": format!("urn:uuid:{id}") }))),
            ("empty", entry(json!({ "e": "" }))),
            ("not text", entry(json!({ "e": 7 }))),
            ("no entry", entry(json!({}))),
        ] {
            assert_eq!(result, Err(InvalidToken), "{what}");
        }

        let filter = |kinds: Vec<_>, judged: &[&str]| {
            digest(&review_log_filter_form(&ReviewLogFilter {
                kinds,
                judged_kinds: judged.iter().map(|kind| (*kind).to_owned()).collect(),
                recorded_after: Some(SystemTime::UNIX_EPOCH + Duration::from_nanos(1_500)),
                ..ReviewLogFilter::default()
            }))
        };
        assert_eq!(
            filter(vec![Gates, Review, Gates], &["plan", "pr_diff", "plan"]),
            filter(vec![Review, Gates], &["pr_diff", "plan"])
        );
        assert_ne!(filter(vec![Review], &[]), filter(vec![CapDecision], &[]));
        assert_ne!(filter(Vec::new(), &["plan"]), filter(Vec::new(), &["Plan"]));
        let passed = review_log_filter_form(&ReviewLogFilter {
            passed: Some(false),
            ..ReviewLogFilter::default()
        });
        assert_ne!(digest(&passed), digest(&form));
        let item = review_log_filter_form(&ReviewLogFilter {
            item: Some(IssueNumber(3)),
            ..ReviewLogFilter::default()
        });
        assert_ne!(digest(&item), digest(&form));
        let token = encode(Rpc::ReviewLog, "p", &form, &After::Entry(Uuid::nil()));
        assert_eq!(
            decode(&token, Rpc::ReviewLog, "p", &item),
            Err(InvalidToken)
        );
        assert_eq!(decode(&token, Rpc::Warnings, "p", &form), Err(InvalidToken));
    }

    #[test]
    fn malformed_and_foreign_tokens_are_refused() {
        let after = After::Item(ItemCursor {
            updated_at: Some(1),
            issue: IssueNumber(2),
        });
        let token = encode(Rpc::Items, "p", &items(), &after);
        let record = |value: Value| URL_SAFE_NO_PAD.encode(value.to_string());
        let unknown_version = record(json!({
            "v": 2, "rpc": "ListItems", "project": "p", "filter": digest(&items()),
            "after": { "u": 1, "i": 2 },
        }));
        let bad_cursor = record(json!({
            "v": 1, "rpc": "ListItems", "project": "p", "filter": digest(&items()),
            "after": { "u": "soon", "i": 2 },
        }));
        let out_of_range = |after: Value| {
            record(json!({
                "v": 1, "rpc": "ListItems", "project": "p", "filter": digest(&items()),
                "after": after,
            }))
        };
        let huge_issue = out_of_range(json!({ "u": 1, "i": u64::MAX }));
        let negative_issue = out_of_range(json!({ "u": 1, "i": -1 }));
        let early = out_of_range(json!({ "u": i64::MIN, "i": 2 }));
        let late = out_of_range(json!({ "u": TIMESTAMPTZ_MAX_MICROS + 1, "i": 2 }));
        let narrowed = item_filter_form(&ItemFilter {
            open: Some(true),
            ..ItemFilter::default()
        });
        let refused = [
            (
                "bad base64",
                decode("not base64!", Rpc::Items, "p", &items()),
            ),
            (
                "bad JSON",
                decode(&URL_SAFE_NO_PAD.encode("{"), Rpc::Items, "p", &items()),
            ),
            (
                "not a record",
                decode(&record(json!([1])), Rpc::Items, "p", &items()),
            ),
            (
                "unknown version",
                decode(&unknown_version, Rpc::Items, "p", &items()),
            ),
            ("bad cursor", decode(&bad_cursor, Rpc::Items, "p", &items())),
            ("huge issue", decode(&huge_issue, Rpc::Items, "p", &items())),
            (
                "negative issue",
                decode(&negative_issue, Rpc::Items, "p", &items()),
            ),
            ("too early", decode(&early, Rpc::Items, "p", &items())),
            ("too late", decode(&late, Rpc::Items, "p", &items())),
            ("another RPC", decode(&token, Rpc::Pulls, "p", &items())),
            ("another project", decode(&token, Rpc::Items, "q", &items())),
            ("another filter", decode(&token, Rpc::Items, "p", &narrowed)),
        ];
        for (what, result) in refused {
            assert_eq!(result, Err(InvalidToken), "{what}");
        }
    }

    #[test]
    fn ticket_tokens_page_items_and_only_their_own_search() {
        let ticket = |query: &str, kinds: Vec<NodeKind>, states: &[&str], components: &[&str]| {
            ticket_filter_form(&TicketFilter {
                query: query.to_owned(),
                kinds,
                states: states.iter().map(|state| (*state).to_owned()).collect(),
                open: None,
                components: components
                    .iter()
                    .map(|component| (*component).to_owned())
                    .collect(),
            })
        };
        let form = ticket("Ticket", Vec::new(), &[], &[]);
        for cursor in [
            ItemCursor {
                updated_at: Some(1_800_000_000_000_000),
                issue: IssueNumber(7),
            },
            ItemCursor {
                updated_at: None,
                issue: IssueNumber(1),
            },
        ] {
            let after = After::Item(cursor);
            let token = encode(Rpc::Tickets, "p", &form, &after);
            assert_eq!(decode(&token, Rpc::Tickets, "p", &form), Ok(after));
        }
        let after = After::Item(ItemCursor {
            updated_at: Some(1),
            issue: IssueNumber(2),
        });
        let searched = encode(Rpc::Tickets, "p", &items(), &after);
        assert_eq!(
            decode(&searched, Rpc::Items, "p", &items()),
            Err(InvalidToken),
            "a SearchTickets token is no ListItems token"
        );
        let listed = encode(Rpc::Items, "p", &items(), &after);
        assert_eq!(
            decode(&listed, Rpc::Tickets, "p", &items()),
            Err(InvalidToken),
            "a ListItems token is no SearchTickets token"
        );

        assert_ne!(
            digest(&ticket("ticket", Vec::new(), &[], &[])),
            digest(&form),
            "the query keeps its case"
        );
        assert_ne!(
            digest(&ticket("", Vec::new(), &[], &[])),
            digest(&form),
            "another query"
        );
        assert_eq!(
            digest(&ticket(
                "q",
                vec![NodeKind::Plan, NodeKind::Design, NodeKind::Plan],
                &["queued", "done", "queued"],
                &["docs", "core", "docs"],
            )),
            digest(&ticket(
                "q",
                vec![NodeKind::Design, NodeKind::Plan],
                &["done", "queued"],
                &["core", "docs"],
            )),
            "reordered or repeated values share a digest"
        );
        assert_ne!(
            digest(&ticket("q", Vec::new(), &[], &["core"])),
            digest(&ticket("q", Vec::new(), &[], &["Core"])),
            "components keep their case"
        );
        let open = ticket_filter_form(&TicketFilter {
            open: Some(true),
            ..TicketFilter::default()
        });
        assert_ne!(
            digest(&open),
            digest(&ticket_filter_form(&TicketFilter::default()))
        );
    }
}
