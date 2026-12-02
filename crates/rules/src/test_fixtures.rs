//! The fixtures under `tests/fixtures/` that other crates' tests read, behind the
//! `test-fixtures` feature.

/// The owner cases of the [`approver`](crate::approver) walk, ported from
/// `assign-approvers.py`'s tests.
pub const ISSUE_OWNER: &str = include_str!("../tests/fixtures/issue_owner.json");

/// The head the saved landing pages name, forty `1` digits: a test that needs its repository's
/// head in the pages replaces it when copying them.
pub const LANDING_PLACEHOLDER_HEAD: &str = "1111111111111111111111111111111111111111";

/// The saved GitHub pages of a pull request in `collect-facts.py fetch`'s layout, as (file name,
/// text): `request.json` and `<name>.<K>.json`, the pages compact as GitHub sends them. Their
/// cases follow `facts-selftest.py`'s `build_responses`: PR 52 for issue 47, approved at
/// `2026-11-22T12:00:00Z` by the comment with id 9001, and a full first page of issue comments.
pub const LANDING_PAGES: &[(&str, &str)] = &[
    (
        "request.json",
        include_str!("../tests/fixtures/landing_facts/responses/request.json"),
    ),
    (
        "pull.1.json",
        include_str!("../tests/fixtures/landing_facts/responses/pull.1.json"),
    ),
    (
        "check-runs.1.json",
        include_str!("../tests/fixtures/landing_facts/responses/check-runs.1.json"),
    ),
    (
        "status.1.json",
        include_str!("../tests/fixtures/landing_facts/responses/status.1.json"),
    ),
    (
        "pr-comments.1.json",
        include_str!("../tests/fixtures/landing_facts/responses/pr-comments.1.json"),
    ),
    (
        "reviews.1.json",
        include_str!("../tests/fixtures/landing_facts/responses/reviews.1.json"),
    ),
    (
        "review-comments.1.json",
        include_str!("../tests/fixtures/landing_facts/responses/review-comments.1.json"),
    ),
    (
        "issue-comments.1.json",
        include_str!("../tests/fixtures/landing_facts/responses/issue-comments.1.json"),
    ),
    (
        "issue-comments.2.json",
        include_str!("../tests/fixtures/landing_facts/responses/issue-comments.2.json"),
    ),
];
