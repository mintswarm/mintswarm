//! The page tokens of the Control API's list reads (§11): an opaque keyset cursor, bound to the
//! read it came from.
//!
//! A token is the URL-safe base64, without padding, of a JSON record
//! `{ "v": 1, "rpc", "project", "filter", "after" }`:
//!
//! - `rpc` names the list read, and `project` the project it read (empty for `ListProjects`);
//! - `filter` is the hex SHA-256 of the read's canonical filter form ([`item_filter_form`],
//!   [`pull_filter_form`]), so a token is refused under any other filter;
//! - `after` is the cursor: `{ "u", "i" }` for items, `{ "u", "r", "n" }` for pulls and
//!   `{ "p" }` for projects, `u` being integer microseconds or `null`. A number above a
//!   `bigint`, or a time a `timestamptz` cannot hold, is refused, since no stored row has one.
//!
//! The page size and the view are not bound: a client may change them between pages. The token
//! is not signed: it names only where a page starts, and a forged one reads nothing the caller
//! could not read with the first page.

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use mintswarm_domain::ids::{IssueNumber, PrNumber, ProjectId};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

use crate::item_dag::{ItemCursor, ItemFilter, PullCursor, PullFilter, micros};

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
    Pulls,
}

impl Rpc {
    fn as_str(self) -> &'static str {
        match self {
            Self::Projects => "ListProjects",
            Self::Items => "ListItems",
            Self::Pulls => "ListPulls",
        }
    }
}

/// Where the next page starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum After {
    Project(ProjectId),
    Item(ItemCursor),
    Pull(PullCursor),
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
        Rpc::Items => After::Item(ItemCursor {
            updated_at: updated()?,
            issue: IssueNumber(number(after, "i")?),
        }),
        Rpc::Pulls => After::Pull(PullCursor {
            updated_at: updated()?,
            repository: text(after, "r")?,
            number: PrNumber(number(after, "n")?),
        }),
    })
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, SystemTime};

    use mintswarm_domain::item_dag::NodeKind;
    use mintswarm_domain::item_dag::pull::PullPhase;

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
}
