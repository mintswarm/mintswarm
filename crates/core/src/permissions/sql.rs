//! Every SQL text [`PgItemRules`](super::PgItemRules) and the runner link's permission calls send
//! of their own, and nowhere else. The locked transaction's control is the job queue's, in
//! `crate::queue`.
//!
//! - A write stamps its time with the clock the locked transaction kept, read back as
//!   `clock!()`, never with a bound time, so a rule's `created_at` and the outcome of the
//!   interaction it answered are equal.
//! - Rules are read only by work item and agent, and matched only by digest and argv: no
//!   statement reads or writes a request's text into a rule.
//!
//! Every statement names its tables in full, since pool connections do not set `search_path`.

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

/// The unrevoked rules of work item `$1` for agent `$2`, in the order they were made.
pub(super) const RULES: &str = "SELECT r.rule_id, r.kind, r.matcher, r.digest, r.effect, \
     r.message, r.created_at \
     FROM mintswarm.item_permission_rules r \
     WHERE r.work_item_id = $1::bigint AND r.agent = $2::text AND r.revoked_at IS NULL \
     ORDER BY r.created_at, r.rule_id";

/// The newest rule's id; no row when there is none.
pub(super) const NEWEST_RULE: &str = "SELECT r.rule_id FROM mintswarm.item_permission_rules r \
     ORDER BY r.rule_id DESC LIMIT 1";

/// Inserts rule `$1` of work item `$2` for agent `$3`: its kind `$4`, matcher `$5` or digest
/// `$6`, effect `$7` and message `$8`, made by answering interaction `$9` as identity `$10` and
/// login `$11`, at the locked clock, which it returns.
pub(super) const INSERT_RULE: &str = concat!(
    "INSERT INTO mintswarm.item_permission_rules \
     (rule_id, work_item_id, agent, capability, kind, matcher, digest, effect, message, \
      interaction_id, identity, login, created_at) \
     VALUES ($1::uuid, $2::bigint, $3::text, 'shell', $4::text, $5::text, $6::text, $7::text, \
     $8::text, $9::uuid, $10::text, $11::text, ",
    clock!(),
    ") RETURNING created_at"
);

/// Revokes rule `$1` for login `$2` at the locked clock, once; returns its id when it did.
pub(super) const REVOKE_RULE: &str = concat!(
    "UPDATE mintswarm.item_permission_rules SET revoked_at = ",
    clock!(),
    ", revoked_login = $2::text WHERE rule_id = $1::uuid AND revoked_at IS NULL RETURNING rule_id"
);

/// Deletes every rule of work item `$1`.
pub(super) const END_ITEM: &str =
    "DELETE FROM mintswarm.item_permission_rules WHERE work_item_id = $1::bigint";

/// The pinned policy's sha256 of work item `$1`: no row without pins, a null without a policy.
pub(super) const PINNED_POLICY: &str = "SELECT p.policy_sha256 FROM mintswarm.work_item_pins p \
     WHERE p.work_item_id = $1::bigint";

/// The bytes the blob store holds under `$1`.
pub(super) const BLOB: &str = "SELECT b.content FROM mintswarm.blobs b WHERE b.sha256 = $1::text";

/// The ask of permission interaction `$1`: its agent, asking job, attempt, request and work item.
pub(super) const ASK_OF_INTERACTION: &str = "SELECT a.agent, a.job_id, a.request::text, w.id \
     FROM mintswarm.interactions i \
     JOIN mintswarm.asks a ON a.ask_id = i.ask_id \
     JOIN mintswarm.work_items w ON w.project_id = i.project_id AND w.issue = i.issue \
     WHERE i.interaction_id = $1::uuid";

/// The open permission interactions of work item `$1` that agent `$2` asked, but `$3`, with
/// their requests, oldest first.
pub(super) const OPEN_OF_AGENT: &str = "SELECT i.interaction_id, a.request::text \
     FROM mintswarm.interactions i \
     JOIN mintswarm.asks a ON a.ask_id = i.ask_id \
     JOIN mintswarm.jobs j ON j.id = i.job_id \
     JOIN mintswarm.work_items w ON w.project_id = i.project_id AND w.issue = i.issue \
     WHERE i.kind = 'INTERACTION_KIND_PERMISSION' AND w.id = $1::bigint \
     AND a.agent = $2::text AND i.interaction_id <> $3::uuid \
     ORDER BY i.interaction_id";

/// The open permission interaction that job `$1` asked under request id `$2`; no row when there
/// is none.
pub(super) const OPEN_OF_REQUEST: &str = "SELECT i.interaction_id \
     FROM mintswarm.asks a \
     JOIN mintswarm.interactions i ON i.ask_id = a.ask_id \
     JOIN mintswarm.jobs j ON j.id = i.job_id \
     WHERE a.job_id = $1::bigint AND a.request_id = $2::uuid \
     AND i.kind = 'INTERACTION_KIND_PERMISSION'";

/// The kind of work item `$1`.
pub(super) const ITEM_KIND: &str =
    "SELECT w.kind FROM mintswarm.work_items w WHERE w.id = $1::bigint";

/// Every text above, for the tests.
#[cfg(test)]
const ALL: &[&str] = &[
    RULES,
    NEWEST_RULE,
    INSERT_RULE,
    REVOKE_RULE,
    END_ITEM,
    PINNED_POLICY,
    BLOB,
    ASK_OF_INTERACTION,
    OPEN_OF_AGENT,
    OPEN_OF_REQUEST,
    ITEM_KIND,
];

#[cfg(test)]
mod tests {
    use super::ALL;

    #[test]
    fn every_statement_names_its_tables_in_full() {
        for text in ALL {
            for table in [
                "item_permission_rules",
                "work_item_pins",
                "work_items ",
                "blobs ",
                "interactions ",
                "asks ",
                "jobs ",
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
}
