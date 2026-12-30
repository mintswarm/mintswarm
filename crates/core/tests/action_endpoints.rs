//! The action endpoint table: a row for every `ActionKind` value but `Unspecified` and the five
//! plane administration values of §10.1, which call no GitHub endpoint, no wildcard arm and no
//! spelled-out permission, each row's family permission set and least role, and R11 and N2,
//! which the checks of every row skip the rowless values for.

use mintswarm_core::action_endpoints::{Endpoint, endpoint};
use mintswarm_domain::tracker::RepoRole;
use mintswarm_github::{
    CommentClient, FieldClient, IssueWrites, LabelWrites, MergeClient, OrgAdmin, Permissions,
    RepoAdmin, ReviewWrites, SettingsWrites,
};
use mintswarm_proto::auth::v1::ActionKind;

/// The table module's source, the only file these tests read.
const SOURCE: &str = include_str!("../src/action_endpoints.rs");

/// Every `ActionKind` value the compiled descriptor holds, converted to the generated enum.
fn action_kinds() -> Vec<ActionKind> {
    let pool = mintswarm_proto::descriptor_pool().expect("the embedded descriptor set decodes");
    let descriptor = pool
        .get_enum_by_name("mintswarm.auth.v1.ActionKind")
        .expect("the descriptor holds ActionKind");
    descriptor
        .values()
        .map(|value| {
            ActionKind::try_from(value.number())
                .unwrap_or_else(|_| panic!("{} converts to ActionKind", value.name()))
        })
        .collect()
}

/// The plane administration values of design #634 §10.1, which call no GitHub endpoint.
const PLANE_ADMINISTRATION: [ActionKind; 5] = [
    ActionKind::AcceptOwners,
    ActionKind::RunnerRegistrationToken,
    ActionKind::LoginToken,
    ActionKind::RevokeAnySession,
    ActionKind::PlaneSettings,
];

/// Whether `kind` has no row: `Unspecified` and the plane administration values.
fn rowless(kind: ActionKind) -> bool {
    kind == ActionKind::Unspecified || PLANE_ADMINISTRATION.contains(&kind)
}

/// The row of `kind`, which must exist.
fn row(kind: ActionKind) -> Endpoint {
    endpoint(kind).unwrap_or_else(|| panic!("{kind:?} has a row"))
}

#[test]
fn every_action_kind_value_but_unspecified_has_a_row() {
    let kinds = action_kinds();
    assert!(kinds.len() >= 23, "only {} ActionKind values", kinds.len());
    for kind in PLANE_ADMINISTRATION {
        assert!(kinds.contains(&kind), "the descriptor holds {kind:?}");
    }
    for kind in kinds {
        if rowless(kind) {
            assert!(endpoint(kind).is_none(), "{kind:?} has no row");
        } else {
            assert!(endpoint(kind).is_some(), "{kind:?} has no row");
        }
    }
}

/// The arm lines of `endpoint`'s match: from `match kind {` to the function's closing brace.
fn match_lines() -> Vec<&'static str> {
    let start = SOURCE
        .find("match kind {")
        .expect("endpoint matches on kind");
    let body = &SOURCE[start + "match kind {".len()..];
    let end = body
        .find("\n    }\n}")
        .expect("the match ends the function");
    body[..end].lines().collect()
}

#[test]
fn the_table_has_no_wildcard_arm_and_spells_out_no_permission() {
    assert!(!SOURCE.contains("_ =>"), "the table has a wildcard arm");
    let mut arms = 0;
    for line in match_lines() {
        let Some((patterns, _)) = line.split_once(" => ") else {
            continue;
        };
        let pieces: Vec<&str> = patterns
            .split('|')
            .map(str::trim)
            .filter(|piece| !piece.is_empty())
            .collect();
        assert!(!pieces.is_empty(), "an arm without a pattern: {line}");
        for piece in pieces {
            assert!(
                piece.starts_with("ActionKind::"),
                "an arm pattern is not an ActionKind value: {piece}"
            );
        }
        arms += 1;
    }
    assert!(arms > 0, "no arm of the match was read");
    for spelled in [
        "Permissions::write",
        "Permissions::read",
        "Permissions::merge",
        "Permissions::from_json",
        "Access::",
    ] {
        assert!(!SOURCE.contains(spelled), "the table spells out {spelled}");
    }
}

#[test]
fn each_row_takes_its_family_permission_set() {
    let expected: [(ActionKind, fn() -> Permissions); 18] = [
        (ActionKind::Comment, CommentClient::permissions),
        (ActionKind::EditComment, IssueWrites::permissions),
        (ActionKind::React, IssueWrites::permissions),
        (ActionKind::UpdateArtefact, IssueWrites::permissions),
        (ActionKind::AddLabel, LabelWrites::permissions),
        (ActionKind::RemoveLabel, LabelWrites::permissions),
        (ActionKind::SetField, FieldClient::permissions),
        (ActionKind::Review, ReviewWrites::permissions),
        (ActionKind::ApproveDesign, CommentClient::permissions),
        (ActionKind::ApprovePlan, CommentClient::permissions),
        (ActionKind::ApproveDecomposition, CommentClient::permissions),
        (ActionKind::SettingsWrite, SettingsWrites::permissions),
        (ActionKind::BranchProtection, RepoAdmin::permissions),
        (ActionKind::Rulesets, RepoAdmin::permissions),
        (ActionKind::RepositorySettings, RepoAdmin::permissions),
        (ActionKind::IssueTypes, OrgAdmin::permissions),
        (ActionKind::IssueFields, OrgAdmin::permissions),
        (ActionKind::Merge, MergeClient::permissions),
    ];
    for (kind, family) in expected {
        assert_eq!((row(kind).permissions)(), family(), "{kind:?}");
    }
}

#[test]
fn each_row_takes_its_least_role() {
    let expected: [(ActionKind, RepoRole); 18] = [
        (ActionKind::Comment, RepoRole::Read),
        (ActionKind::EditComment, RepoRole::Read),
        (ActionKind::React, RepoRole::Read),
        (ActionKind::Review, RepoRole::Read),
        (ActionKind::ApproveDesign, RepoRole::Read),
        (ActionKind::ApprovePlan, RepoRole::Read),
        (ActionKind::ApproveDecomposition, RepoRole::Read),
        (ActionKind::AddLabel, RepoRole::Triage),
        (ActionKind::RemoveLabel, RepoRole::Triage),
        (ActionKind::SetField, RepoRole::Triage),
        (ActionKind::UpdateArtefact, RepoRole::Write),
        (ActionKind::SettingsWrite, RepoRole::Write),
        (ActionKind::Merge, RepoRole::Write),
        (ActionKind::BranchProtection, RepoRole::Admin),
        (ActionKind::Rulesets, RepoRole::Admin),
        (ActionKind::RepositorySettings, RepoRole::Admin),
        (ActionKind::IssueTypes, RepoRole::Admin),
        (ActionKind::IssueFields, RepoRole::Admin),
    ];
    for (kind, role) in expected {
        assert_eq!(row(kind).role, role, "{kind:?}");
    }
}

#[test]
fn each_row_states_user_token_acceptance_and_merge_is_never_offered() {
    for kind in action_kinds() {
        if rowless(kind) {
            continue;
        }
        let row = row(kind);
        assert!(row.user_token, "{kind:?} accepts a user token");
        assert_eq!(
            row.offered_to_person,
            kind != ActionKind::Merge,
            "{kind:?} offered to a person"
        );
    }
}
