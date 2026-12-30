//! The fact feed's pure helpers: the cursor, the limit, the next cursor and the store failures'
//! statuses.

use deadpool_postgres::PoolError;
use mintswarm_domain::facts::Signal;
use tonic::{Code, Status};
use tonic_types::StatusExt as _;
use uuid::Uuid;

use super::service::{after, limit, next, store_status};
use super::{PgFactsError, StoredFact};

const ID: &str = "0194f3a2-7b1c-7def-8abc-0123456789ab";

/// The `ErrorInfo` reason of `status`.
fn reason(status: &Status) -> String {
    status
        .get_details_error_info()
        .expect("an ErrorInfo")
        .reason
}

fn row(feed_id: Uuid) -> StoredFact {
    StoredFact {
        feed_id,
        signal: Signal::Log,
        bytes: Vec::new(),
    }
}

#[test]
fn an_empty_cursor_reads_from_the_oldest() {
    assert_eq!(after("").unwrap(), None);
}

#[test]
fn a_canonical_cursor_is_its_id() {
    assert_eq!(after(ID).unwrap(), Some(Uuid::parse_str(ID).unwrap()));
}

#[test]
fn every_form_of_one_id_is_that_id() {
    let id = Uuid::parse_str(ID).unwrap();
    let forms = [
        ID.to_uppercase(),
        id.simple().to_string(),
        id.braced().to_string(),
        id.urn().to_string(),
    ];
    for form in forms {
        assert_eq!(after(&form).unwrap(), Some(id), "{form}");
    }
}

#[test]
fn text_that_is_no_uuid_is_an_invalid_cursor() {
    for text in ["not-a-uuid".to_owned(), format!("{ID} ")] {
        let status = after(&text).expect_err("a malformed cursor");
        assert_eq!(status.code(), Code::InvalidArgument, "{text}");
        assert_eq!(reason(&status), "CURSOR_INVALID", "{text}");
    }
}

#[test]
fn the_limit_defaults_and_is_capped() {
    assert_eq!(limit(0).unwrap(), 50);
    for kept in [1, 7, 200] {
        assert_eq!(limit(kept).unwrap(), u32::try_from(kept).unwrap());
    }
    for capped in [201, i32::MAX] {
        assert_eq!(limit(capped).unwrap(), 200);
    }
}

#[test]
fn a_negative_limit_is_invalid() {
    for negative in [-1, i32::MIN] {
        let status = limit(negative).expect_err("a negative limit");
        assert_eq!(status.code(), Code::InvalidArgument);
        assert_eq!(reason(&status), "LIMIT_INVALID");
    }
}

#[test]
fn an_empty_page_carries_its_cursor_as_sent() {
    for sent in ["", ID, &ID.to_uppercase()] {
        assert_eq!(next(sent, &[]), sent);
    }
}

#[test]
fn a_page_with_rows_gives_its_last_feed_id() {
    let first = Uuid::from_u128(1);
    let last = Uuid::parse_str(ID).unwrap();
    assert_eq!(next("", &[row(first), row(last)]), ID);
}

#[test]
fn an_unknown_signal_is_a_failed_read() {
    let status = store_status(PgFactsError::Signal("metric".to_owned()));
    assert_eq!(status.code(), Code::Internal);
    assert_eq!(reason(&status), "DATABASE_FAILED");
}

#[test]
fn a_closed_pool_is_an_unavailable_database() {
    let status = store_status(PgFactsError::Pool(PoolError::Closed));
    assert_eq!(status.code(), Code::Unavailable);
    assert_eq!(reason(&status), "DATABASE_UNAVAILABLE");
}
