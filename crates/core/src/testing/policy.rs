//! Pinned permission policies for tests: a policy of named agents under a ceiling of shell
//! denies, and a pin of it on a work item, with its blob.

use std::collections::BTreeMap;

use mintswarm_domain::permissions::{
    Capability, Ceiling, CeilingFile, DeclaredCapabilities, Matcher, Policy, build_policy,
};
use tokio_postgres::Client;

/// The policy of `agents`, each declaring every capability, under a ceiling that denies each of
/// the shell prefixes `denies`.
pub fn policy(agents: &[&str], denies: &[&str]) -> Policy {
    let capabilities = agents
        .iter()
        .map(|agent| {
            let declared = DeclaredCapabilities {
                file: format!("stages/{agent}.md"),
                capabilities: Capability::ALL.iter().copied().collect(),
            };
            ((*agent).to_owned(), declared)
        })
        .collect::<BTreeMap<_, _>>();
    let mut limit = Ceiling::open();
    for text in denies {
        let matcher = Matcher::parse(Capability::Shell, text, false).expect("a shell prefix");
        limit
            .deny
            .entry(Capability::Shell)
            .or_default()
            .push(matcher);
    }
    let ceiling = CeilingFile {
        path: ".mintswarm/ceiling.yaml".into(),
        blob: "c".repeat(64),
        ceiling: limit,
    };
    let build = build_policy(&capabilities, Some(&ceiling), &BTreeMap::new());
    assert!(build.errors.is_empty(), "{:#?}", build.errors);
    build.policy
}

/// Pins work item `item` at made-up commits with `policy`, storing its blob, and returns the
/// policy's sha256.
pub async fn pin_policy(client: &Client, item: i64, policy: &Policy) -> String {
    let sha256 = policy.sha256();
    client
        .execute(
            "INSERT INTO mintswarm.blobs (sha256, content) VALUES ($1, $2) \
             ON CONFLICT (sha256) DO NOTHING",
            &[&sha256, &policy.canonical_bytes()],
        )
        .await
        .expect("the test database stores the blob");
    client
        .execute(
            "INSERT INTO mintswarm.work_item_pins \
             (work_item_id, definitions_commit, settings_commit, policy_sha256, pinned_at) \
             VALUES ($1, $2, $2, $3, now())",
            &[&item, &"d".repeat(40), &sha256],
        )
        .await
        .expect("the test database pins the item");
    sha256
}
