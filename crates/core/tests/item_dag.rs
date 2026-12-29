//! The work-item DAG specification, `mintswarm_core::testing::item_dag`, run against
//! `MemoryItemDag`, and the memory store's own guarantees.

#![cfg(test)]

use std::sync::Arc;
use std::time::Duration;

use mintswarm_core::item_dag::{ItemDag, LockedItems, MemoryItemDag};
use mintswarm_core::testing::item_dag::{self as spec};
use mintswarm_core::watch::MemoryWatchLog;

/// An empty store holding the specification's project.
async fn memory() -> MemoryItemDag {
    MemoryItemDag::new().with_project(spec::project_view())
}

#[tokio::test]
async fn item_reads_fields_and_edges() {
    spec::item_reads_fields_and_edges(memory).await;
}

#[tokio::test]
async fn item_reads_a_stub() {
    spec::item_reads_a_stub(memory).await;
}

#[tokio::test]
async fn node_kinds_and_issue_type_read_back() {
    spec::node_kinds_and_issue_type_read_back(memory).await;
}

#[tokio::test]
async fn stubs_and_demoted_rows_hold_no_issue_type() {
    spec::stubs_and_demoted_rows_hold_no_issue_type(memory).await;
}

#[tokio::test]
async fn tracker_fields_read_back() {
    spec::tracker_fields_read_back(memory).await;
}

#[tokio::test]
async fn tracker_marks_stamp_keep_and_clear() {
    spec::tracker_marks_stamp_keep_and_clear(memory).await;
}

#[tokio::test]
async fn stubs_and_demoted_rows_hold_no_tracker_fields() {
    spec::stubs_and_demoted_rows_hold_no_tracker_fields(memory).await;
}

#[tokio::test]
async fn a_tracker_only_update_raises_row_version() {
    spec::a_tracker_only_update_raises_row_version(memory).await;
}

#[tokio::test]
async fn item_of_an_absent_key_is_none() {
    spec::item_of_an_absent_key_is_none(memory).await;
}

#[tokio::test]
async fn open_blockers_counts_open_and_unknown_plus_unread() {
    spec::open_blockers_counts_open_and_unknown_plus_unread(memory).await;
}

#[tokio::test]
async fn lock_free_reads_see_committed_state_only() {
    spec::lock_free_reads_see_committed_state_only(memory).await;
}

#[tokio::test]
async fn full_row_write_creates_stubs_for_absent_targets() {
    spec::full_row_write_creates_stubs_for_absent_targets(memory).await;
}

#[tokio::test]
async fn stub_no_edge_points_at_is_deleted() {
    spec::stub_no_edge_points_at_is_deleted(memory).await;
}

#[tokio::test]
async fn demoted_row_pointed_at_becomes_a_stub() {
    spec::demoted_row_pointed_at_becomes_a_stub(memory).await;
}

#[tokio::test]
async fn demoted_row_nobody_points_at_is_deleted() {
    spec::demoted_row_nobody_points_at_is_deleted(memory).await;
}

#[tokio::test]
async fn update_upgrades_a_stub_in_place() {
    spec::update_upgrades_a_stub_in_place(memory).await;
}

#[tokio::test]
async fn update_writes_bookkeeping_by_its_mark() {
    spec::update_writes_bookkeeping_by_its_mark(memory).await;
}

#[tokio::test]
async fn admitted_permission_is_kept_beside_judged_with_and_cleared_on_demotion() {
    spec::admitted_permission_is_kept_beside_judged_with_and_cleared_on_demotion(memory).await;
}

#[tokio::test]
async fn unchanged_write_stamps_the_row() {
    spec::unchanged_write_stamps_the_row(memory).await;
}

#[tokio::test]
async fn stale_row_version_conflicts_and_leaves_the_row() {
    spec::stale_row_version_conflicts_and_leaves_the_row(memory).await;
}

#[tokio::test]
async fn insert_of_a_taken_key_conflicts() {
    spec::insert_of_a_taken_key_conflicts(memory).await;
}

#[tokio::test]
async fn update_of_a_missing_row_is_not_found() {
    spec::update_of_a_missing_row_is_not_found(memory).await;
}

#[tokio::test]
async fn conflict_leaves_the_transaction_usable() {
    spec::conflict_leaves_the_transaction_usable(memory).await;
}

#[tokio::test]
async fn dropped_transaction_leaves_nothing() {
    spec::dropped_transaction_leaves_nothing(memory).await;
}

#[tokio::test]
async fn sources_add_once_and_read_back() {
    spec::sources_add_once_and_read_back(memory).await;
}

#[tokio::test]
async fn sources_need_a_full_row() {
    spec::sources_need_a_full_row(memory).await;
}

#[tokio::test]
async fn sources_survive_a_demotion_and_go_with_the_row() {
    spec::sources_survive_a_demotion_and_go_with_the_row(memory).await;
}

#[tokio::test]
async fn dropped_transaction_leaves_no_sources() {
    spec::dropped_transaction_leaves_no_sources(memory).await;
}

#[tokio::test]
async fn malformed_writes_are_invalid() {
    spec::malformed_writes_are_invalid(memory).await;
}

#[tokio::test]
async fn pull_rows_read_back_and_write_by_version() {
    spec::pull_rows_read_back_and_write_by_version(memory).await;
}

#[tokio::test]
async fn pull_marks_stamp_and_keep() {
    spec::pull_marks_stamp_and_keep(memory).await;
}

#[tokio::test]
async fn a_full_row_insert_links_pulls_naming_it() {
    spec::a_full_row_insert_links_pulls_naming_it(memory).await;
}

#[tokio::test]
async fn a_stub_promoted_to_full_links_pulls_naming_it() {
    spec::a_stub_promoted_to_full_links_pulls_naming_it(memory).await;
}

#[tokio::test]
async fn a_demotion_to_a_stub_clears_pull_links() {
    spec::a_demotion_to_a_stub_clears_pull_links(memory).await;
}

#[tokio::test]
async fn a_demotion_that_deletes_the_row_clears_pull_links() {
    spec::a_demotion_that_deletes_the_row_clears_pull_links(memory).await;
}

#[tokio::test]
async fn a_link_to_no_full_row_is_invalid_and_delete_pull_reports_the_row() {
    spec::a_link_to_no_full_row_is_invalid_and_delete_pull_reports_the_row(memory).await;
}

#[tokio::test]
async fn item_writes_report_the_pull_rows_they_link_and_unlink() {
    spec::item_writes_report_the_pull_rows_they_link_and_unlink(memory).await;
}

/// The store of [`memory`] with a watch log attached.
async fn memory_with_watch_log() -> (MemoryItemDag, Arc<MemoryWatchLog>) {
    let log = Arc::new(MemoryWatchLog::new());
    (memory().await.with_watch_log(Arc::clone(&log)), log)
}

#[tokio::test]
async fn appended_events_reach_the_watch_log_on_commit_only() {
    spec::appended_events_reach_the_watch_log_on_commit_only(memory_with_watch_log).await;
}

#[tokio::test]
async fn projects_list_and_page() {
    spec::projects_list_and_page(memory).await;
}

#[tokio::test]
async fn list_returns_full_rows_newest_first_with_edges_and_pulls() {
    spec::list_returns_full_rows_newest_first_with_edges_and_pulls(memory).await;
}

#[tokio::test]
async fn list_refs_carry_state_and_depth() {
    spec::list_refs_carry_state_and_depth(memory).await;
}

#[tokio::test]
async fn list_filters_narrow_and_combine() {
    spec::list_filters_narrow_and_combine(memory).await;
}

#[tokio::test]
async fn list_pages_repeat_no_row_under_inserts() {
    spec::list_pages_repeat_no_row_under_inserts(memory).await;
}

#[tokio::test]
async fn pulls_filter_order_and_page() {
    spec::pulls_filter_order_and_page(memory).await;
}

#[tokio::test]
async fn lock_free_pull_matches_the_locked_read() {
    spec::lock_free_pull_matches_the_locked_read(memory).await;
}

#[tokio::test]
async fn reads_of_an_unknown_project_or_key_find_nothing() {
    spec::reads_of_an_unknown_project_or_key_find_nothing(memory).await;
}

#[tokio::test]
async fn a_second_writer_waits_for_the_first() {
    let dag = MemoryItemDag::new();
    let first = dag.begin().await.unwrap();
    let waiting = tokio::time::timeout(Duration::from_millis(50), dag.begin()).await;
    assert!(
        waiting.is_err(),
        "a second transaction began beside the first"
    );
    first.commit().await.unwrap();
    let second = tokio::time::timeout(Duration::from_secs(5), dag.begin())
        .await
        .expect("the second transaction begins once the first ends")
        .unwrap();
    second.rollback().await.unwrap();
}

#[tokio::test]
async fn active_set_holds_admitted_admissible_and_blocking_stubs() {
    spec::active_set_holds_admitted_admissible_and_blocking_stubs(memory).await;
}

#[tokio::test]
async fn pull_stamps_give_each_pull_row_with_its_times_and_link() {
    spec::pull_stamps_give_each_pull_row_with_its_times_and_link(memory).await;
}

#[tokio::test]
async fn with_project_folds_sorts_and_dedupes_repositories() {
    use mintswarm_core::item_dag::{ProjectQuery, ProjectView};
    use mintswarm_domain::hosting::Host;
    use mintswarm_domain::ids::ProjectId;
    let dag = MemoryItemDag::new().with_project(ProjectView {
        project: ProjectId("p".to_owned()),
        tracker_locator: "o/r".to_owned(),
        repositories: ["O/R", "a/b", "o/r"]
            .map(|repository| (Host::Github, repository.to_owned()))
            .into(),
    });
    let listed = dag
        .projects(&ProjectQuery {
            after: None,
            limit: 10,
        })
        .await
        .unwrap();
    assert_eq!(
        listed.rows[0].repositories,
        [
            (Host::Github, "a/b".to_owned()),
            (Host::Github, "o/r".to_owned())
        ]
    );
}
