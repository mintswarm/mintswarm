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

/// One plan approval under `tests/fixtures/approval-record/`, the one example of an approval
/// record: the plane's test, `tool approval-record`'s test and the session's selftests
/// all approve [`PACKAGE`](approval_record::PACKAGE) with [`COMMAND`](approval_record::COMMAND)
/// and compare what code reads back from their record, its markers, its decision line and what it
/// binds, with [`RECORD`](approval_record::RECORD)'s, never its wording. Beside it, the two
/// judged-80 records, [`JUDGED_PLAN`](approval_record::JUDGED_PLAN) and
/// [`JUDGED_DECOMPOSITION`](approval_record::JUDGED_DECOMPOSITION), with the data `tool
/// approval-record --policy judged-80` renders them from: every test compares what code reads
/// back from them, never their wording.
pub mod approval_record {
    /// The repository, `owner/name`.
    pub const REPO: &str = "o/r";
    /// The issue's number.
    pub const ISSUE: u64 = 7;
    /// The plan approval package: a Mode line, and `plan`, `analysis` and `decision` entries.
    pub const PACKAGE: &str = include_str!("../tests/fixtures/approval-record/package.md");
    /// The package comment's id.
    pub const PACKAGE_ID: u64 = 70;
    /// The package comment's URL.
    pub const PACKAGE_URL: &str = "https://github.com/o/r/issues/7#issuecomment-70";
    /// When the package was posted.
    pub const PACKAGE_TIME: &str = "2026-12-08T09:00:00Z";
    /// The shadow record comment's id, which the package's Mode line links.
    pub const SHADOW_ID: u64 = 69;
    /// The plan, in canonical form.
    pub const PLAN: &str = include_str!("../tests/fixtures/approval-record/plan.md");
    /// The plan's artefact number.
    pub const PLAN_NUMBER: u64 = 2;
    /// The analysis, in canonical form.
    pub const ANALYSIS: &str = include_str!("../tests/fixtures/approval-record/analysis.md");
    /// The analysis's artefact number.
    pub const ANALYSIS_NUMBER: u64 = 1;
    /// The plan approval decision, in its disk form, which is also its canonical form.
    pub const DECISION: &str = include_str!("../tests/fixtures/approval-record/decision.json");
    /// The decision's artefact number.
    pub const DECISION_NUMBER: u64 = 3;
    /// The `approve` command comment, with a note line.
    pub const COMMAND: &str = include_str!("../tests/fixtures/approval-record/command.md");
    /// The command comment's id.
    pub const COMMAND_ID: u64 = 71;
    /// Who approved.
    pub const APPROVER: &str = "maintainer";
    /// When the command was posted.
    pub const TIME: &str = "2026-12-08T10:00:00Z";
    /// The record the plane posts and `tool approval-record` prints for this approval.
    pub const RECORD: &str = include_str!("../tests/fixtures/approval-record/record.md");
    /// A judged-80 plan record, with the experimental exemption, as the judged skills post it.
    pub const JUDGED_PLAN: &str = include_str!("../tests/fixtures/approval-record/judged-plan.md");
    /// The data of [`JUDGED_PLAN`], as the judged skills write it for `tool approval-record
    /// --policy judged-80 --data`.
    pub const JUDGED_PLAN_DATA: &str = r#"{"kind":"plan","keeper":"mintswarm-dev-keeper[bot]","time":"2026-12-08T11:00:00Z","package_url":"https://github.com/o/r/issues/7/artifacts/3","sha256":"21c9ac2594aab6153830248c432fe10ba1118825b4fc57ae409926989e043c58","confidence":"Confident · 92","assessment_url":"https://github.com/o/r/issues/7/artifacts/4","shadow_url":"https://github.com/o/r/issues/7#issuecomment-69","exemption":true}"#;
    /// A judged-80 decomposition record, as the judged skills post it.
    pub const JUDGED_DECOMPOSITION: &str =
        include_str!("../tests/fixtures/approval-record/judged-decomposition.md");
    /// The data of [`JUDGED_DECOMPOSITION`].
    pub const JUDGED_DECOMPOSITION_DATA: &str = r#"{"kind":"decomposition","keeper":"mintswarm-dev-keeper[bot]","time":"2026-12-08T11:00:00Z","package_url":"https://github.com/o/r/issues/8#issuecomment-80","sha256":"70277dc08e7f0f5e25192a9294bfa7b8119dc187a7be941de4465a17e2ad1257","confidence":"Confident · 88","assessment_url":"https://github.com/o/r/issues/8/artifacts/10","exemption":false}"#;
}
