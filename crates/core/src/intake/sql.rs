//! Every SQL text the ticket drafts' store, `intake/drafts.rs`, and the ticket search's reads,
//! `intake/search.rs`, send of their own, and nowhere else. The locked transaction's control (`BEGIN`, the lock, the clock reading, `NOTIFY`,
//! `COMMIT` and `ROLLBACK`), the snapshot's and the action records' statements are the job
//! queue's, in `crate::queue`.
//!
//! A write stamps `created_at` and `updated_at` with the clock the locked transaction kept, read
//! back as `clock!()`, never with a bound time. Outside a locked transaction the setting is unset
//! or empty, so a stamping statement sent there fails.
//!
//! The search compares titles under the ICU collation `und-x-icu`, whatever the database's
//! locale, so it needs a server built with ICU. Its keyset compares the previous page's served
//! `tracker_updated_at`, bound as whole microseconds, which only sets where a page starts.
//!
//! Every statement names its tables in full, since pool connections do not set `search_path`.

use crate::queue::tracker_repository;

/// The clock a locked transaction keeps, as `crate::queue`'s `CLOCK` statement writes it: whole
/// microseconds since the Unix epoch.
macro_rules! clock {
    () => {
        concat!(
            "(timestamptz 'epoch' + ",
            "current_setting('mintswarm.clock')::bigint * interval '1 microsecond')"
        )
    };
}

/// A time bound as integer microseconds since the Unix epoch, `$n::bigint`, as a `timestamptz`:
/// a keyset's bound, never a stamp.
macro_rules! micros {
    ($param:literal) => {
        concat!(
            "(timestamptz 'epoch' + ",
            $param,
            "::bigint * interval '1 microsecond')"
        )
    };
}

/// Whether the row `n`'s `title` or `short_title` contains the query `$3`, case folded by
/// Unicode's full upper-case mapping under the ICU collation, whatever the database's locale.
/// `upper` maps both small sigmas to one capital, where ICU's `lower` depends on the context,
/// and `strpos` takes `%`, `_` and `\` literally. An empty or NULL query matches every row; a
/// NULL title matches no other.
macro_rules! title_match {
    () => {
        "($3::text IS NULL OR $3::text = '' \
         OR strpos(upper(n.title COLLATE \"und-x-icu\"), upper($3::text COLLATE \"und-x-icu\")) > 0 \
         OR strpos(upper(n.short_title COLLATE \"und-x-icu\"), \
         upper($3::text COLLATE \"und-x-icu\")) > 0)"
    };
}

/// The columns of a draft, read by `drafts::draft`, with the draft aliased `d`: its content and
/// stamps, then its submit claim, `claim_identity`, `claim_request_id`, `claimed_at`,
/// `claim_since` and `orphans`.
macro_rules! draft_columns {
    () => {
        "d.project_id, d.draft_id, d.version, d.state, d.requester, d.kind, d.title, d.problem, \
         d.suggested_approach, d.non_goals, d.acceptance_criteria, d.components, d.parent, \
         d.blocked_by, d.labels, d.mintswarm_label, d.issue, d.created_at, d.updated_at, \
         d.claim_identity, d.claim_request_id, d.claimed_at, d.claim_since, d.orphans"
    };
}

/// Whether project `$1` exists.
pub(super) const PROJECT_EXISTS: &str =
    "SELECT EXISTS (SELECT 1 FROM mintswarm.projects WHERE project_id = $1::text)";

/// Inserts draft `$2` of project `$1` at version 1 with the content `$3` to `$13`, as requester
/// `$14`, and returns the row.
pub(super) const INSERT: &str = concat!(
    "INSERT INTO mintswarm.ticket_drafts AS d (project_id, draft_id, kind, title, problem, \
     suggested_approach, non_goals, acceptance_criteria, components, parent, blocked_by, labels, \
     mintswarm_label, requester, version, state, created_at, updated_at) \
     VALUES ($1::text, $2::uuid, $3::text, $4::text, $5::text, $6::text, $7::text, $8::text[], \
     $9::text[], $10::bigint, $11::bigint[], $12::text[], $13::boolean, $14::text, 1, 'draft', ",
    clock!(),
    ", ",
    clock!(),
    ") RETURNING ",
    draft_columns!()
);

/// Replaces the content of draft `$2` of project `$1` with `$3` to `$13`, raises its version and
/// returns the row. The caller has checked the draft's state and version under the lock.
pub(super) const UPDATE: &str = concat!(
    "UPDATE mintswarm.ticket_drafts AS d SET kind = $3::text, title = $4::text, \
     problem = $5::text, suggested_approach = $6::text, non_goals = $7::text, \
     acceptance_criteria = $8::text[], components = $9::text[], parent = $10::bigint, \
     blocked_by = $11::bigint[], labels = $12::text[], mintswarm_label = $13::boolean, \
     version = d.version + 1, updated_at = ",
    clock!(),
    " WHERE d.project_id = $1::text AND d.draft_id = $2::uuid RETURNING ",
    draft_columns!()
);

/// Claims draft `$2` of project `$1` for a submit: the draft becomes `submitting`, with the
/// claimer's identity `$4`, its request id `$5`, `claimed_at` at the kept clock, the lookup's
/// `since` `$6` and no orphans. Fence: the draft is a `draft` at version `$3`. The version is
/// kept.
pub(super) const CLAIM: &str = concat!(
    "UPDATE mintswarm.ticket_drafts AS d SET state = 'submitting', claim_identity = $4::text, \
     claim_request_id = $5::text, claimed_at = ",
    clock!(),
    ", claim_since = $6::text, orphans = '{}', updated_at = ",
    clock!(),
    " WHERE d.project_id = $1::text AND d.draft_id = $2::uuid AND d.state = 'draft' \
     AND d.version = $3::bigint"
);

/// Takes over the claim on draft `$2` of project `$1`: the identity `$5` and the request id `$6`
/// replace the held ones, and `claimed_at` restarts at the kept clock. Fence: the draft is
/// `submitting`, held by identity `$3` with request id `$4`, and its claim is at least
/// `CLAIM_STALE`, 15 minutes, old. The version, `claim_since` and `orphans` are kept.
pub(super) const TAKEOVER: &str = concat!(
    "UPDATE mintswarm.ticket_drafts AS d SET claim_identity = $5::text, \
     claim_request_id = $6::text, claimed_at = ",
    clock!(),
    ", updated_at = ",
    clock!(),
    " WHERE d.project_id = $1::text AND d.draft_id = $2::uuid AND d.state = 'submitting' \
     AND d.claim_identity = $3::text AND d.claim_request_id = $4::text AND d.claimed_at <= ",
    clock!(),
    " - interval '15 minutes'"
);

/// Appends issue number `$3` to the orphans of draft `$2` of project `$1`. Fence: the draft is
/// `submitting`.
pub(super) const APPEND_ORPHANS: &str = concat!(
    "UPDATE mintswarm.ticket_drafts AS d SET orphans = array_append(d.orphans, $3::bigint), \
     updated_at = ",
    clock!(),
    " WHERE d.project_id = $1::text AND d.draft_id = $2::uuid AND d.state = 'submitting'"
);

/// Releases the claim on draft `$2` of project `$1`: the draft goes back to `draft` with every
/// claim column cleared. Fence: the draft is `submitting`, held by identity `$3` with request id
/// `$4`, and has no orphans. The version is kept.
pub(super) const RELEASE: &str = concat!(
    "UPDATE mintswarm.ticket_drafts AS d SET state = 'draft', claim_identity = NULL, \
     claim_request_id = NULL, claimed_at = NULL, claim_since = NULL, orphans = NULL, \
     updated_at = ",
    clock!(),
    " WHERE d.project_id = $1::text AND d.draft_id = $2::uuid AND d.state = 'submitting' \
     AND d.claim_identity = $3::text AND d.claim_request_id = $4::text AND d.orphans = '{}'"
);

/// Commits the submit of draft `$2` of project `$1`: the draft becomes `submitted` with the filed
/// issue number `$6`, and keeps its claim. Fence: the draft is `submitting`, held by identity `$3`
/// with request id `$4`, and its orphans are exactly `$5`. The version is kept.
pub(super) const COMMIT: &str = concat!(
    "UPDATE mintswarm.ticket_drafts AS d SET state = 'submitted', issue = $6::bigint, \
     updated_at = ",
    clock!(),
    " WHERE d.project_id = $1::text AND d.draft_id = $2::uuid AND d.state = 'submitting' \
     AND d.claim_identity = $3::text AND d.claim_request_id = $4::text \
     AND d.orphans = $5::bigint[]"
);

/// Whether the claim on draft `$2` of project `$1` is at least `CLAIM_STALE`, 15 minutes, old
/// by the kept clock, worded as `TAKEOVER`'s fence words it; no row when the draft is not
/// `submitting`.
pub(super) const STALE_CLAIM: &str = concat!(
    "SELECT d.claimed_at <= ",
    clock!(),
    " - interval '15 minutes' FROM mintswarm.ticket_drafts d \
     WHERE d.project_id = $1::text AND d.draft_id = $2::uuid AND d.state = 'submitting'"
);

/// Draft `$2` of project `$1`.
pub(super) const DRAFT: &str = concat!(
    "SELECT ",
    draft_columns!(),
    " FROM mintswarm.ticket_drafts d WHERE d.project_id = $1::text AND d.draft_id = $2::uuid"
);

/// Those of the issue numbers `$2` that have a full row in project `$1`'s tracker repository.
pub(super) const KNOWN_ISSUES: &str = concat!(
    "SELECT n.issue FROM mintswarm.projects p \
     JOIN mintswarm.item_dag_nodes n ON n.project_id = p.project_id AND n.repository = ",
    tracker_repository!(),
    " WHERE p.project_id = $1::text AND n.depth = 'full' AND n.issue = ANY ($2::bigint[])"
);

/// The tracker repository of project `$1`, in ASCII lower case, empty when it has none; no row
/// when there is no such project.
pub(super) const SEARCH_PROJECT: &str = concat!(
    "SELECT ",
    tracker_repository!(),
    " FROM mintswarm.projects p WHERE p.project_id = $1::text"
);

/// A page of the full rows of project `$1` in repository `$2` whose title or short title holds
/// the query `$3` (`title_match!()`), in the order of the DAG's `ITEMS_PAGE`: newest
/// `tracker_updated_at` first, rows without one last, then by issue, highest first; at most
/// `$10`. The filters are `$4` kinds, `$5` `msw_state` values, `$6` whether the state counts as
/// open and `$7` labels, any of which the row carries, each ignored when NULL. `$8`
/// (microseconds, NULL for no time) and `$9` (the issue, NULL for the first page) are the
/// cursor. Each row is its issue, kind, state, `msw_state` and `msw_state_since`, title, short
/// title, labels and `tracker_updated_at`.
pub(super) const SEARCH_PAGE: &str = concat!(
    "SELECT n.issue, n.kind, n.state, n.msw_state, n.msw_state_since, n.title, n.short_title, \
     n.labels, n.tracker_updated_at FROM mintswarm.item_dag_nodes n \
     WHERE n.project_id = $1::text AND n.repository = $2::text AND n.depth = 'full' AND ",
    title_match!(),
    " AND ($4::text[] IS NULL OR n.kind = ANY ($4::text[])) \
     AND ($5::text[] IS NULL OR n.msw_state = ANY ($5::text[])) \
     AND ($6::boolean IS NULL OR (n.state IN ('open', 'unknown')) = $6::boolean) \
     AND ($7::text[] IS NULL OR n.labels && $7::text[]) \
     AND ($9::bigint IS NULL OR CASE WHEN $8::bigint IS NULL \
     THEN n.tracker_updated_at IS NULL AND n.issue < $9::bigint \
     ELSE n.tracker_updated_at < ",
    micros!("$8"),
    " OR (n.tracker_updated_at = ",
    micros!("$8"),
    " AND n.issue < $9::bigint) OR n.tracker_updated_at IS NULL END) \
     ORDER BY n.tracker_updated_at DESC NULLS LAST, n.issue DESC LIMIT $10::bigint"
);

/// Every text above, for the tests below.
#[cfg(test)]
const ALL: &[&str] = &[
    PROJECT_EXISTS,
    INSERT,
    UPDATE,
    CLAIM,
    TAKEOVER,
    APPEND_ORPHANS,
    RELEASE,
    COMMIT,
    STALE_CLAIM,
    DRAFT,
    KNOWN_ISSUES,
    SEARCH_PROJECT,
    SEARCH_PAGE,
];

#[cfg(test)]
mod tests {
    use super::{
        ALL, APPEND_ORPHANS, CLAIM, COMMIT, INSERT, RELEASE, STALE_CLAIM, TAKEOVER, UPDATE,
    };

    #[test]
    fn every_stamp_is_the_kept_clock() {
        assert_eq!(INSERT.matches(clock!()).count(), 2, "{INSERT}");
        for text in [UPDATE, CLAIM, TAKEOVER, APPEND_ORPHANS, RELEASE, COMMIT] {
            assert!(text.contains(concat!("updated_at = ", clock!())), "{text}");
            assert!(
                !text.contains("created_at ="),
                "an update keeps created_at: {text}"
            );
        }
        for text in [CLAIM, TAKEOVER] {
            assert!(text.contains(concat!("claimed_at = ", clock!())), "{text}");
        }
        // Compares with the kept clock, and stamps nothing.
        assert!(
            STALE_CLAIM.contains(concat!("d.claimed_at <= ", clock!())),
            "{STALE_CLAIM}"
        );
        assert!(
            STALE_CLAIM.starts_with("SELECT ") && !STALE_CLAIM.contains("updated_at"),
            "{STALE_CLAIM} stamps nothing"
        );
        let stamping = [
            INSERT,
            UPDATE,
            CLAIM,
            TAKEOVER,
            APPEND_ORPHANS,
            RELEASE,
            COMMIT,
        ];
        for text in ALL {
            assert!(!text.contains("::timestamptz"), "{text} binds a time");
            let reads_clock = stamping.contains(text) || *text == STALE_CLAIM;
            assert_eq!(text.contains(clock!()), reads_clock, "{text}");
            let lower = text.to_ascii_lowercase();
            for other in ["now()", "statement_timestamp()", "clock_timestamp()"] {
                assert!(!lower.contains(other), "{text} reads {other}");
            }
        }
    }

    #[test]
    fn every_statement_names_its_tables_in_full() {
        for text in ALL {
            for table in [
                "ticket_drafts",
                "projects",
                "item_dag_nodes",
                "project_trackers",
            ] {
                for (at, _) in text.match_indices(table) {
                    assert!(
                        text[..at].ends_with("mintswarm."),
                        "{text} names {table} without its schema"
                    );
                }
            }
        }
    }
}

#[cfg(all(test, feature = "pg-tests"))]
mod prepare_tests {
    use tokio_postgres::NoTls;

    use super::ALL;
    use crate::migrations;
    use crate::testing::pg;

    /// Every text prepares on a migrated database: its tables, columns and parameter types all
    /// resolve.
    #[tokio::test]
    async fn every_text_prepares() {
        let (db, _) = pg::migrated_database(migrations::embedded())
            .await
            .expect("the test database is migrated");
        let (client, connection) = db
            .config()
            .connect(NoTls)
            .await
            .expect("the test database accepts connections");
        tokio::spawn(connection);
        for sql in ALL {
            if let Err(error) = client.prepare(sql).await {
                panic!("{sql} does not prepare: {error:?}");
            }
        }
    }

    /// The title match folds case in a database whose own locale is C, where the database's own
    /// `lower` leaves non-ASCII letters as they are, takes `%` and `_` literally, and lets an
    /// empty or NULL query match a NULL title.
    #[tokio::test]
    async fn the_title_match_folds_case_under_the_c_locale() {
        let (db, _) = pg::migrated_database(migrations::embedded())
            .await
            .expect("the test database is migrated");
        let (admin, connection) = db
            .config()
            .connect(NoTls)
            .await
            .expect("the test database accepts connections");
        tokio::spawn(connection);
        let name = format!("{}_c", db.name());
        admin
            .batch_execute(&format!(
                "CREATE DATABASE \"{name}\" TEMPLATE template0 ENCODING 'UTF8' LOCALE 'C'"
            ))
            .await
            .expect("a C-locale database is created");
        let mut config = db.config().clone();
        config.dbname(&name);
        let (client, connection) = config
            .connect(NoTls)
            .await
            .expect("the C-locale database accepts connections");
        let connected = tokio::spawn(connection);

        let lowered: String = client
            .query_one("SELECT lower('Ä')", &[])
            .await
            .expect("lower answers")
            .get(0);
        assert_eq!(lowered, "Ä", "the database's own lower leaves Ä as it is");

        let text = concat!(
            "SELECT ",
            title_match!(),
            " FROM (VALUES ($1::text, $2::text)) AS n (title, short_title)"
        );
        let statement = client.prepare(text).await.expect("the match prepares");
        let matches = async |title: Option<&str>, short: Option<&str>, query: Option<&str>| {
            client
                .query_one(&statement, &[&title, &short, &query])
                .await
                .expect("the match answers")
                .get::<_, Option<bool>>(0)
                .unwrap_or(false)
        };
        for (title, query) in [
            ("Привет, мир", "ПРИВЕТ"),
            ("ПРИВЕТ, МИР", "привет"),
            ("Größe der Äpfel", "GRÖSSE DER äPFEL"),
            ("Straße", "strasse"),
            ("ΣΑΣ ΣΑΣΑ", "σας"),
            ("σασα", "ΣΑΣ"),
            ("feat(core): Search", "CORE): s"),
            ("100% done_now", "% DONE_"),
        ] {
            assert!(
                matches(Some(title), None, Some(query)).await,
                "{title} holds {query}"
            );
            assert!(
                matches(None, Some(title), Some(query)).await,
                "short {title} holds {query}"
            );
        }
        for (title, query) in [
            ("100 percent done", "%"),
            ("done now", "done_now"),
            ("Привет", "мир"),
            ("search", "searches"),
        ] {
            assert!(
                !matches(Some(title), Some(title), Some(query)).await,
                "{title} lacks {query}"
            );
        }
        assert!(
            matches(None, None, Some("")).await,
            "an empty query matches a NULL title"
        );
        assert!(
            matches(None, None, None).await,
            "a NULL query matches a NULL title"
        );
        assert!(
            !matches(None, None, Some("a")).await,
            "a NULL title matches no query"
        );

        drop(client);
        connected
            .await
            .expect("the connection task ends")
            .expect("the connection closes cleanly");
        admin
            .batch_execute(&format!("DROP DATABASE \"{name}\""))
            .await
            .expect("the C-locale database is dropped");
    }
}
