//! The descent gate's logic over ledger rows and scripted reads, without a database: each
//! refusal and its text, the re-resolution, and how many reads a start spends.

use mintswarm_domain::hosting::{Ancestry, RepoReadError};
use mintswarm_domain::ids::{PrNumber, RevId};

use super::{DescentReason, DescentRefusal, FloorRow, Resolved, check_ancestry, resolve_rows};
use crate::migrations::floors::{CodeFloors, UnresolvedReason};
use crate::migrations::{ApplyError, LedgerRow};
use crate::testing::merge_reads::{FAKE_SOURCE, FakeMergeReads};

fn rev(c: char) -> RevId {
    RevId(c.to_string().repeat(40))
}

/// A ledger row of `version`, with the code floor `(change, commit, source)` when one is given.
fn row(version: &str, floor: Option<(i64, Option<RevId>, &str)>) -> LedgerRow {
    LedgerRow {
        schema: "mintswarm".to_owned(),
        version: version.to_owned(),
        name: format!("m{version}"),
        kind: "migration".to_owned(),
        sha256: vec![0; 32],
        floor_change: floor.as_ref().map(|(change, _, _)| *change),
        floor_commit: floor
            .as_ref()
            .and_then(|(_, commit, _)| commit.as_ref().map(|commit| commit.0.clone())),
        floor_source: floor.map(|(_, _, source)| source.to_owned()),
    }
}

/// The gated floors of `reads`, for the build commit `build`.
fn gated(reads: FakeMergeReads, build: Option<RevId>) -> CodeFloors<FakeMergeReads> {
    reads.floors(false).with_gate(build)
}

/// The whole gate over `rows` on the memo of `floors`: resolve, then ancestry.
async fn check(
    floors: &CodeFloors<FakeMergeReads>,
    rows: &[LedgerRow],
) -> Result<Resolved, Box<DescentRefusal>> {
    let mut memo = floors.memo.lock().await;
    let resolved = resolve_rows(floors, &mut memo, rows).await?;
    check_ancestry(floors, &mut memo, &resolved.rows).await?;
    Ok(resolved)
}

fn floor_row(version: &str, change: i64, commit: &RevId) -> FloorRow {
    FloorRow {
        schema: "mintswarm".to_owned(),
        version: version.to_owned(),
        change,
        commit: commit.0.clone(),
        source: FAKE_SOURCE.to_owned(),
    }
}

#[tokio::test]
async fn no_code_floor_row_passes_without_a_build_commit_and_reads_nothing() {
    let floors = gated(FakeMergeReads::default(), None);
    let rows = [row("20260101000000", None), row("20260102000000", None)];
    assert_eq!(check(&floors, &rows).await, Ok(Resolved::default()));
    assert_eq!(check(&floors, &[]).await, Ok(Resolved::default()));
    assert_eq!(floors.reads().merge_commit_calls(), 0);
    assert_eq!(floors.reads().ancestry_calls(), 0);
}

#[tokio::test]
async fn no_build_commit_refuses_any_code_floor_row() {
    let floors = gated(FakeMergeReads::default(), None);
    let rows = [
        row("20260101000000", None),
        row("20260102000000", Some((7, Some(rev('a')), FAKE_SOURCE))),
    ];
    let refused = check(&floors, &rows).await.unwrap_err();
    assert_eq!(refused.reason, DescentReason::NoBuildCommit);
    assert_eq!(refused.version, "20260102000000");
    assert_eq!(floors.reads().merge_commit_calls(), 0);
    assert_eq!(floors.reads().ancestry_calls(), 0);
    let text = refused.to_string();
    for part in [
        "20260102000000",
        "#7",
        &rev('a').0,
        FAKE_SOURCE,
        "no build commit",
    ] {
        assert!(text.contains(part), "{part} in {text}");
    }
    assert_eq!(text.matches("no build commit").count(), 1, "{text}");
}

#[tokio::test]
async fn a_row_recorded_on_another_repository_refuses() {
    let floors = gated(FakeMergeReads::default(), Some(rev('b')));
    let rows = [row(
        "20260102000000",
        Some((7, Some(rev('a')), "acme/other")),
    )];
    let refused = check(&floors, &rows).await.unwrap_err();
    assert_eq!(refused.reason, DescentReason::OtherRepository);
    assert_eq!(refused.source, "acme/other");
    assert_eq!(refused.repository, FAKE_SOURCE);
    let text = refused.to_string();
    assert!(
        text.contains("acme/other") && text.contains(FAKE_SOURCE),
        "{text}"
    );
    assert_eq!(floors.reads().ancestry_calls(), 0);
}

#[tokio::test]
async fn an_unresolvable_empty_row_refuses() {
    for (reads, reason) in [
        (
            FakeMergeReads::default().not_merged(PrNumber(7)),
            UnresolvedReason::NotMerged,
        ),
        (
            FakeMergeReads::default(),
            UnresolvedReason::Read(RepoReadError::Inaccessible),
        ),
        (
            FakeMergeReads::default().failing_merge_commit(RepoReadError::Unexpected),
            UnresolvedReason::Read(RepoReadError::Unexpected),
        ),
    ] {
        let floors = gated(reads, Some(rev('b')));
        let rows = [row("20260102000000", Some((7, None, FAKE_SOURCE)))];
        let refused = check(&floors, &rows).await.unwrap_err();
        assert_eq!(
            refused.reason,
            DescentReason::Unresolved(reason.clone()),
            "{reason}"
        );
        assert_eq!(refused.commit, None, "{reason}");
        assert_eq!(floors.reads().merge_commit_calls(), 1, "{reason}");
        assert_eq!(floors.reads().ancestry_calls(), 0, "{reason}");
    }
}

#[tokio::test]
async fn an_empty_row_is_re_resolved_once_per_change_and_written_back() {
    let floors = gated(
        FakeMergeReads::default()
            .merged(PrNumber(7), rev('a'))
            .with_ancestry(rev('b'), rev('a'), Ancestry::Descends),
        Some(rev('b')),
    );
    let rows = [
        row("20260102000000", Some((7, None, FAKE_SOURCE))),
        row("20260103000000", Some((7, None, FAKE_SOURCE))),
    ];
    let resolved = check(&floors, &rows).await.expect("the gate passes");
    let expected = vec![
        floor_row("20260102000000", 7, &rev('a')),
        floor_row("20260103000000", 7, &rev('a')),
    ];
    assert_eq!(resolved.rows, expected);
    assert_eq!(resolved.writes, expected);
    assert_eq!(floors.reads().merge_commit_calls(), 1);
    assert_eq!(floors.reads().ancestry_calls(), 1);
}

#[tokio::test]
async fn a_non_descendant_build_refuses() {
    let floors = gated(
        FakeMergeReads::default().with_ancestry(rev('b'), rev('a'), Ancestry::DoesNotDescend),
        Some(rev('b')),
    );
    let rows = [row(
        "20260102000000",
        Some((7, Some(rev('a')), FAKE_SOURCE)),
    )];
    let refused = check(&floors, &rows).await.unwrap_err();
    assert_eq!(refused.reason, DescentReason::DoesNotDescend);
    assert_eq!(refused.build, Some(rev('b')));
    let text = refused.to_string();
    for part in [
        "20260102000000",
        "#7",
        &rev('a').0,
        &rev('b').0,
        FAKE_SOURCE,
        "descends",
        "restored access",
    ] {
        assert!(text.contains(part), "{part} in {text}");
    }
}

#[tokio::test]
async fn a_failed_ancestry_read_refuses() {
    let floors = gated(
        FakeMergeReads::default().failing_ancestry(RepoReadError::Unexpected),
        Some(rev('b')),
    );
    let rows = [row(
        "20260102000000",
        Some((7, Some(rev('a')), FAKE_SOURCE)),
    )];
    let refused = check(&floors, &rows).await.unwrap_err();
    assert_eq!(
        refused.reason,
        DescentReason::Ancestry(RepoReadError::Unexpected)
    );
    assert!(!refused.to_string().contains("rate limit"), "{refused}");
}

#[tokio::test]
async fn a_rate_limited_read_names_the_limit_and_the_token_variable() {
    let limited = RepoReadError::RateLimited { retry_after: None };
    for (reads, commit) in [
        (
            FakeMergeReads::default().failing_ancestry(limited.clone()),
            Some(rev('a')),
        ),
        (
            FakeMergeReads::default().failing_merge_commit(limited.clone()),
            None,
        ),
    ] {
        let floors = gated(reads, Some(rev('b')));
        let rows = [row("20260102000000", Some((7, commit, FAKE_SOURCE)))];
        let refused = check(&floors, &rows).await.unwrap_err();
        let text = ApplyError::Descent(refused).to_string();
        assert!(text.contains("descent gate"), "{text}");
        assert!(text.contains("rate limit"), "{text}");
        assert!(text.contains("MINTSWARM_SOURCE_TOKEN"), "{text}");
    }
}

#[tokio::test]
async fn repeated_checks_of_one_start_ask_each_commit_and_change_once() {
    let floors = gated(
        FakeMergeReads::default()
            .merged(PrNumber(9), rev('c'))
            .with_ancestry(rev('b'), rev('a'), Ancestry::Descends)
            .with_ancestry(rev('b'), rev('c'), Ancestry::Descends),
        Some(rev('b')),
    );
    let rows = [
        row("20260101000000", Some((7, Some(rev('a')), FAKE_SOURCE))),
        row("20260102000000", Some((8, Some(rev('a')), FAKE_SOURCE))),
        row("20260103000000", Some((9, None, FAKE_SOURCE))),
    ];
    check(&floors, &rows).await.expect("the first check passes");
    assert_eq!(floors.reads().merge_commit_calls(), 1);
    assert_eq!(floors.reads().ancestry_calls(), 2);
    check(&floors, &rows)
        .await
        .expect("the second check passes");
    assert_eq!(floors.reads().merge_commit_calls(), 1);
    assert_eq!(floors.reads().ancestry_calls(), 2);
}

#[tokio::test]
async fn a_failed_read_is_kept_for_the_rest_of_the_start() {
    let floors = gated(
        FakeMergeReads::default().failing_ancestry(RepoReadError::Unexpected),
        Some(rev('b')),
    );
    let rows = [row(
        "20260102000000",
        Some((7, Some(rev('a')), FAKE_SOURCE)),
    )];
    check(&floors, &rows).await.unwrap_err();
    check(&floors, &rows).await.unwrap_err();
    assert_eq!(floors.reads().ancestry_calls(), 1);
}
