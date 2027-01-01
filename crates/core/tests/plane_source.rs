//! The plane source repository's reader built from plane settings with no `secret_store` and no
//! `apps` keys, against a scripted local GitHub: it reads `source_repository.repo` at
//! `github.api`, without an `Authorization` header when no token is given, and with the token
//! from `MINTSWARM_SOURCE_TOKEN`, its `_FILE` form or `source_repository.token`, the variable
//! winning over the key.
// Not redundant: clippy's `allow-unwrap-in-tests` covers a `tests/` crate only under `cfg(test)`.
#![cfg(test)]

use std::collections::BTreeMap;
use std::ffi::OsString;

use mintswarm_config::{SECRET_STORE_KEY_ENV, SOURCE_TOKEN_ENV, load_plane_config};
use mintswarm_core::plane_source::plane_source_reads;
use mintswarm_domain::hosting::{MergeCommit, MergeReads};
use mintswarm_domain::ids::{PrNumber, RevId};
use mintswarm_github::test_fixtures::reads::PULL_MERGED;
use mintswarm_github::test_fixtures::responder::Responder;

const ENV_TOKEN: &str = "ghp_s0urceFr0mTheEnv";
const FILE_TOKEN: &str = "ghp_s0urceFr0mAF1le";
const KEY_TOKEN: &str = "ghp_s0urceFr0mTheKey";

/// A plane config at the responder's base, naming `acme/fork` as the source repository, with
/// `token_line` appended under `source_repository`, and no `secret_store` or `apps` keys.
fn config_text(base: &str, token_line: &str) -> String {
    format!(
        "listen: 127.0.0.1:8080\n\
         database:\n  url: postgres://db/mintswarm\n\
         github:\n  api: {base}\n\
         source_repository:\n  repo: acme/fork\n{token_line}"
    )
}

/// A lookup with the SecretStore key, as load requires, and `vars`.
fn lookup(vars: &[(&str, &str)]) -> impl Fn(&str) -> Option<OsString> + use<> {
    let mut all: BTreeMap<String, OsString> = vars
        .iter()
        .map(|(name, value)| ((*name).to_owned(), OsString::from(value)))
        .collect();
    all.insert(SECRET_STORE_KEY_ENV.to_owned(), OsString::from("k3y"));
    move |name| all.get(name).cloned()
}

/// The `authorization` header of the one request a merge commit read of change 7 sends, built
/// from the config `token_line` and `vars` give.
async fn authorization(token_line: &str, vars: &[(&str, &str)]) -> Option<String> {
    let responder = Responder::start().await;
    responder.reply(200, PULL_MERGED);
    let config = load_plane_config(&config_text(&responder.base, token_line), lookup(vars))
        .expect("the config loads");
    let reads = plane_source_reads(&config).expect("the reader is built");
    let merged = reads.merge_commit(PrNumber(7)).await.expect("the read");
    let sha = serde_json::from_str::<serde_json::Value>(PULL_MERGED).unwrap()["merge_commit_sha"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(merged, MergeCommit::Merged(RevId(sha)));
    let requests = responder.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].path, "/repos/acme/fork/pulls/7");
    requests[0].header("authorization").map(str::to_owned)
}

#[tokio::test]
async fn without_a_token_no_authorization_is_sent() {
    assert_eq!(authorization("", &[]).await, None);
}

#[tokio::test]
async fn the_variable_the_file_and_the_key_each_send_their_token() {
    assert_eq!(
        authorization("", &[(SOURCE_TOKEN_ENV, ENV_TOKEN)]).await,
        Some(format!("Bearer {ENV_TOKEN}"))
    );

    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("token");
    std::fs::write(&file, format!("{FILE_TOKEN}\n")).unwrap();
    let file = file.display().to_string();
    let file_env = format!("{SOURCE_TOKEN_ENV}_FILE");
    assert_eq!(
        authorization("", &[(&file_env, &file)]).await,
        Some(format!("Bearer {FILE_TOKEN}"))
    );

    assert_eq!(
        authorization(&format!("  token: {KEY_TOKEN}\n"), &[]).await,
        Some(format!("Bearer {KEY_TOKEN}"))
    );
}

#[tokio::test]
async fn the_variable_wins_over_the_key() {
    assert_eq!(
        authorization(
            &format!("  token: {KEY_TOKEN}\n"),
            &[(SOURCE_TOKEN_ENV, ENV_TOKEN)]
        )
        .await,
        Some(format!("Bearer {ENV_TOKEN}"))
    );
}

/// What bare `migrate` records, with the code floors it builds from the settings alone.
#[cfg(feature = "pg-tests")]
mod pg_tests {
    use mintswarm_core::migrations::{self, LEDGER_SCHEMA, LEDGER_TABLE};
    use mintswarm_core::plane_source::code_floors;
    use mintswarm_core::testing::pg;
    use tokio_postgres::NoTls;

    use super::{PULL_MERGED, Responder, config_text, lookup};

    #[tokio::test]
    async fn bare_migrate_code_floors_record_a_code_floor() {
        let responder = Responder::start().await;
        responder.reply(200, PULL_MERGED);
        let config =
            mintswarm_config::load_plane_config(&config_text(&responder.base, ""), lookup(&[]))
                .expect(
                    "the config loads with only listen, database, github and source_repository",
                );
        assert!(config.apps.is_empty());
        let floors = code_floors(&config, true).expect("the code floors are built");

        let db = pg::database().await.expect("a test database");
        let file = "mintswarm/migrations/20260101000000_floored.up.sql";
        let text = b"-- migrate: code-floor #7\nCREATE TABLE floored (id int);\n";
        let outcome = migrations::apply(db.config(), &[(file, text.as_slice())], &floors)
            .await
            .expect("the file is applied");
        assert_eq!(outcome.applied.len(), 1);

        let (client, connection) = db.config().connect(NoTls).await.expect("connects");
        tokio::spawn(connection);
        let row = client
            .query_one(
                &format!(
                    "SELECT floor_change, floor_commit, floor_source \
                     FROM {LEDGER_SCHEMA}.{LEDGER_TABLE}"
                ),
                &[],
            )
            .await
            .expect("the row is readable");
        let sha =
            serde_json::from_str::<serde_json::Value>(PULL_MERGED).unwrap()["merge_commit_sha"]
                .as_str()
                .unwrap()
                .to_owned();
        let recorded: (Option<i64>, Option<String>, Option<String>) =
            (row.get(0), row.get(1), row.get(2));
        assert_eq!(recorded, (Some(7), Some(sha), Some("acme/fork".to_owned())));

        let requests = responder.requests();
        assert_eq!(requests.len(), 1);
        assert_eq!(requests[0].method, "GET");
        assert_eq!(requests[0].path, "/repos/acme/fork/pulls/7");
    }
}
