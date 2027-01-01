//! The static check of a branch's migration tree against its merge base, on in-memory trees and
//! on the embedded tree.

#![cfg(test)]

use mintswarm_core::migrations::narrowing::{CodeFloorNarrowing, Name, Narrowing, Object};
use mintswarm_core::migrations::{
    BranchCheck, CheckError, CheckNotice, CheckWarning, TreeError, check_against_base, embedded,
};

const V1: &str = "20260101000000";
const V2: &str = "20260102000000";
const V3: &str = "20260103000000";

/// The path of an up file of the `mintswarm` schema.
fn up(version: &str, name: &str) -> String {
    format!("mintswarm/migrations/{version}_{name}.up.sql")
}

/// The path of a down file of the `mintswarm` schema.
fn down(version: &str, name: &str) -> String {
    format!("mintswarm/migrations/{version}_{name}.down.sql")
}

/// A tree of owned `(path, text)` pairs.
type Files = Vec<(String, String)>;

/// The base: `t1` at V1 and `t3` at V3, each with a down.
fn base() -> Files {
    vec![
        (up(V1, "t1"), "CREATE TABLE t1 (id int);".to_owned()),
        (down(V1, "t1"), "DROP TABLE t1;".to_owned()),
        (up(V3, "t3"), "CREATE TABLE t3 (id int);".to_owned()),
        (down(V3, "t3"), "DROP TABLE t3;".to_owned()),
    ]
}

/// `files` with more files added.
fn plus(mut files: Files, more: &[(String, &str)]) -> Files {
    files.extend(
        more.iter()
            .map(|(path, text)| (path.clone(), (*text).to_owned())),
    );
    files
}

/// `files` with the text of `path` replaced.
fn with(mut files: Files, path: &str, text: &str) -> Files {
    for file in &mut files {
        if file.0 == path {
            file.1 = text.to_owned();
        }
    }
    files
}

/// `files` without `path`.
fn without(mut files: Files, path: &str) -> Files {
    files.retain(|file| file.0 != path);
    files
}

fn tree(files: &Files) -> Vec<(&str, &[u8])> {
    files
        .iter()
        .map(|(path, text)| (path.as_str(), text.as_bytes()))
        .collect()
}

fn check(base: &Files, branch: &Files) -> BranchCheck {
    check_against_base(&tree(base), &tree(branch)).expect("the base tree is valid")
}

fn messages<T: ToString>(items: &[T]) -> Vec<String> {
    items.iter().map(ToString::to_string).collect()
}

// Append-only.

#[test]
fn an_edited_deleted_or_renamed_base_file_is_refused_naming_it() {
    let edited_up = with(base(), &up(V1, "t1"), "CREATE TABLE t1 (id bigint);");
    assert_eq!(
        check(&base(), &edited_up).errors,
        [CheckError::BaseChanged { file: up(V1, "t1") }]
    );
    let edited_down = with(base(), &down(V3, "t3"), "DROP TABLE IF EXISTS t3;");
    assert_eq!(
        check(&base(), &edited_down).errors,
        [CheckError::BaseChanged {
            file: down(V3, "t3")
        }]
    );
    let deleted = without(without(base(), &up(V3, "t3")), &down(V3, "t3"));
    assert_eq!(
        check(&base(), &deleted).errors,
        [
            CheckError::BaseMissing {
                file: down(V3, "t3")
            },
            CheckError::BaseMissing { file: up(V3, "t3") }
        ]
    );
    let renamed = plus(
        without(base(), &down(V1, "t1")),
        &[(down(V1, "renamed"), "DROP TABLE t1;")],
    );
    let refused = check(&base(), &renamed);
    assert_eq!(
        refused.errors[0],
        CheckError::BaseMissing {
            file: down(V1, "t1")
        }
    );
    assert!(!refused.is_accepted());
    assert!(messages(&refused.errors)[0].contains(&down(V1, "t1")));
    assert!(messages(&refused.errors)[0].contains("deleted or renamed"));
    assert!(refused.order.is_empty());
}

#[test]
fn a_new_down_for_a_base_migration_is_accepted() {
    let base = without(base(), &down(V1, "t1"));
    let branch = plus(base.clone(), &[(down(V1, "t1"), "DROP TABLE t1;")]);
    let checked = check(&base, &branch);
    assert!(checked.is_accepted(), "{:?}", checked.errors);
    assert!(checked.order.is_empty());
    assert!(checked.warnings.is_empty());
}

// The validation and the warnings.

#[test]
fn a_new_file_with_a_twelve_digit_version_is_refused() {
    let branch = plus(
        base(),
        &[(
            "mintswarm/migrations/202601020000_t2.up.sql".to_owned(),
            "SELECT 1;",
        )],
    );
    assert_eq!(
        check(&base(), &branch).errors,
        [CheckError::Tree(TreeError::BadVersion {
            file: "mintswarm/migrations/202601020000_t2.up.sql".to_owned()
        })]
    );
}

#[test]
fn a_new_migration_without_a_down_is_warned_and_a_base_one_is_not() {
    let base = without(base(), &down(V1, "t1"));
    let branch = plus(base.clone(), &[(up(V2, "t2"), "CREATE TABLE t2 (id int);")]);
    let checked = check(&base, &branch);
    assert!(checked.is_accepted(), "{:?}", checked.errors);
    assert_eq!(
        checked.warnings,
        [CheckWarning::MissingDown { file: up(V2, "t2") }]
    );
}

// Grants.

#[test]
fn a_grant_or_revoke_in_any_file_is_refused_naming_the_file_and_the_statement() {
    let new_up = plus(
        base(),
        &[
            (
                up(V2, "t2"),
                "CREATE TABLE t2 (id int);\nGRANT SELECT ON t2 TO reader;",
            ),
            (down(V2, "t2"), "DROP TABLE t2;"),
        ],
    );
    let refused = check(&base(), &new_up);
    assert_eq!(
        refused.errors,
        [CheckError::GrantOrRevoke {
            file: up(V2, "t2"),
            line: 2,
            statement: "GRANT SELECT ON t2 TO reader".to_owned()
        }]
    );
    let message = refused.errors[0].to_string();
    assert!(message.contains(&up(V2, "t2")), "{message}");
    assert!(
        message.contains("GRANT SELECT ON t2 TO reader"),
        "{message}"
    );

    let new_down = plus(
        base(),
        &[
            (up(V2, "t2"), "CREATE TABLE t2 (id int);"),
            (
                down(V2, "t2"),
                "REVOKE ALL ON t1 FROM PUBLIC; DROP TABLE t2;",
            ),
        ],
    );
    let refused = check(&base(), &new_down);
    assert_eq!(refused.errors.len(), 1);
    let message = refused.errors[0].to_string();
    assert!(message.contains(&down(V2, "t2")), "{message}");
    assert!(
        message.contains("REVOKE ALL ON t1 FROM PUBLIC"),
        "{message}"
    );

    let granting = with(
        base(),
        &up(V1, "t1"),
        "CREATE TABLE t1 (id int); GRANT SELECT ON t1 TO reader;",
    );
    let refused = check(&granting, &granting);
    assert_eq!(
        refused.errors,
        [CheckError::GrantOrRevoke {
            file: up(V1, "t1"),
            line: 1,
            statement: "GRANT SELECT ON t1 TO reader".to_owned()
        }]
    );
}

// Narrowings of base and new objects.

#[test]
fn a_narrowing_of_a_base_object_is_refused_and_of_a_new_one_accepted() {
    let on_base = plus(
        base(),
        &[
            (up(V2, "unique"), "CREATE UNIQUE INDEX t1_id ON t1 (id);"),
            (down(V2, "unique"), "DROP INDEX t1_id;"),
        ],
    );
    let refused = check(&base(), &on_base);
    let [CheckError::MissingCodeFloor(CodeFloorNarrowing { file, .. })] = refused.errors.as_slice()
    else {
        panic!("one missing code floor: {:?}", refused.errors);
    };
    assert_eq!(file, &up(V2, "unique"));

    let base = without(without(base(), &up(V3, "t3")), &down(V3, "t3"));
    let on_new = plus(
        base.clone(),
        &[
            (up(V2, "t2"), "CREATE TABLE t2 (id int);"),
            (down(V2, "t2"), "DROP TABLE t2;"),
            (up(V3, "unique"), "CREATE UNIQUE INDEX t2_id ON t2 (id);"),
            (down(V3, "unique"), "DROP INDEX t2_id;"),
        ],
    );
    let checked = check(&base, &on_new);
    assert!(checked.is_accepted(), "{:?}", checked.errors);
    assert_eq!(checked.order, [up(V2, "t2"), up(V3, "unique")]);
}

// The code floor rules.

/// The header naming change 450.
const FLOOR_450: &str = "-- migrate: code-floor #450\n";

fn t1() -> Object {
    Object::Relation(Name::unqualified("t1"))
}

/// The code floor narrowings the check found missing a header, by file and object.
fn missing_floors(checked: &BranchCheck) -> Vec<(String, Object)> {
    checked
        .errors
        .iter()
        .filter_map(|error| match error {
            CheckError::MissingCodeFloor(floor) => Some((floor.file.clone(), floor.object.clone())),
            _ => None,
        })
        .collect()
}

#[test]
fn a_narrowing_of_a_base_object_is_a_code_floor_narrowing() {
    let branch = plus(
        base(),
        &[(up(V2, "unique"), "CREATE UNIQUE INDEX t1_id ON t1 (id);")],
    );
    let checked = check(&base(), &branch);
    assert_eq!(missing_floors(&checked), [(up(V2, "unique"), t1())]);
    assert!(matches!(
        checked
            .errors
            .iter()
            .find(|error| matches!(error, CheckError::MissingCodeFloor(_))),
        Some(CheckError::MissingCodeFloor(CodeFloorNarrowing {
            narrowing: Narrowing::UniqueIndex,
            line: 1,
            ..
        }))
    ));
}

#[test]
fn a_base_object_dropped_and_created_again_is_still_a_code_floor_narrowing() {
    let branch = plus(
        base(),
        &[(up(V2, "again"), "DROP TABLE t1; CREATE TABLE t1 (id int);")],
    );
    assert_eq!(
        missing_floors(&check(&base(), &branch)),
        [(up(V2, "again"), t1())]
    );
}

#[test]
fn a_renamed_base_table_dropped_and_created_again_is_a_code_floor_narrowing() {
    let base = vec![
        (
            up(V1, "t"),
            "CREATE TABLE t_old (id int); ALTER TABLE t_old RENAME TO t_new;".to_owned(),
        ),
        (down(V1, "t"), "DROP TABLE t_new;".to_owned()),
    ];
    let branch = plus(
        base.clone(),
        &[(
            up(V2, "again"),
            "DROP TABLE t_new; CREATE TABLE t_new (id int);",
        )],
    );
    assert_eq!(
        missing_floors(&check(&base, &branch)),
        [(
            up(V2, "again"),
            Object::Relation(Name::unqualified("t_new"))
        )]
    );
}

#[test]
fn a_narrowing_of_an_object_the_change_creates_is_not_a_code_floor_narrowing_in_either_order() {
    let base = without(without(base(), &up(V3, "t3")), &down(V3, "t3"));
    let created_first = plus(
        base.clone(),
        &[
            (up(V2, "t2"), "CREATE TABLE t2 (id int);"),
            (up(V3, "unique"), "CREATE UNIQUE INDEX t2_id ON t2 (id);"),
        ],
    );
    let checked = check(&base, &created_first);
    assert!(missing_floors(&checked).is_empty(), "{:?}", checked.errors);
    assert!(checked.is_accepted(), "{:?}", checked.errors);

    let created_later = plus(
        base.clone(),
        &[
            (up(V2, "unique"), "CREATE UNIQUE INDEX t2_id ON t2 (id);"),
            (up(V3, "t2"), "CREATE TABLE t2 (id int);"),
        ],
    );
    let checked = check(&base, &created_later);
    assert!(missing_floors(&checked).is_empty(), "{:?}", checked.errors);
    assert!(checked.is_accepted(), "{:?}", checked.errors);
    assert_eq!(checked.order, [up(V2, "unique"), up(V3, "t2")]);
}

#[test]
fn a_code_floor_narrowing_without_a_header_names_the_file_the_object_and_the_header() {
    let branch = plus(
        base(),
        &[(up(V2, "unique"), "CREATE UNIQUE INDEX t1_id ON t1 (id);")],
    );
    let checked = check(&base(), &branch);
    assert!(!checked.is_accepted());
    let message = checked
        .errors
        .iter()
        .find(|error| matches!(error, CheckError::MissingCodeFloor(_)))
        .expect("a missing code floor")
        .to_string();
    assert!(message.starts_with(&up(V2, "unique")), "{message}");
    assert!(message.contains("relation mintswarm.t1"), "{message}");
    assert!(message.contains("-- migrate: code-floor #N"), "{message}");
}

#[test]
fn a_code_floor_header_without_a_code_floor_narrowing_fails() {
    for text in [
        "CREATE TABLE t2 (id int);",
        "CREATE TABLE t2 (id int); CREATE UNIQUE INDEX t2_id ON t2 (id);",
    ] {
        let branch = plus(base(), &[(up(V2, "t2"), &format!("{FLOOR_450}{text}"))]);
        let checked = check(&base(), &branch);
        assert_eq!(
            checked.errors,
            [CheckError::UnneededCodeFloor {
                file: up(V2, "t2"),
                change: 450
            }],
            "{text}"
        );
        let message = checked.errors[0].to_string();
        assert!(message.starts_with(&up(V2, "t2")), "{message}");
        assert!(message.contains("#450"), "{message}");
    }
}

#[test]
fn a_headered_new_file_that_cannot_be_split_has_no_unneeded_code_floor_error() {
    let branch = plus(
        base(),
        &[(
            up(V2, "t2"),
            &format!("{FLOOR_450}CREATE TABLE t2 (id int); SELECT 'open"),
        )],
    );
    let checked = check(&base(), &branch);
    assert!(
        checked.errors.iter().any(
            |error| matches!(error, CheckError::Unsplit { file, .. } if file == &up(V2, "t2"))
        ),
        "{:?}",
        checked.errors
    );
    assert!(
        !checked
            .errors
            .iter()
            .any(|error| matches!(error, CheckError::UnneededCodeFloor { .. })),
        "{:?}",
        checked.errors
    );
}

#[test]
fn a_headered_code_floor_narrowing_passes_the_check() {
    let branch = plus(
        base(),
        &[(
            up(V2, "unique"),
            &format!("{FLOOR_450}CREATE UNIQUE INDEX t1_id ON t1 (id);"),
        )],
    );
    let checked = check(&base(), &branch);
    assert!(checked.is_accepted(), "{:?}", checked.errors);
    assert!(checked.errors.is_empty());
    assert_eq!(checked.order, [up(V2, "unique")]);
}

#[test]
fn an_advisory_is_a_notice_on_a_base_table_and_none_on_a_new_one() {
    let on_base = plus(
        base(),
        &[(
            up(V2, "check"),
            "ALTER TABLE t1 ADD CONSTRAINT c CHECK (id > 0);",
        )],
    );
    let checked = check(&base(), &on_base);
    assert!(checked.is_accepted(), "{:?}", checked.errors);
    let [CheckNotice::Advisory(notice)] = checked.notices.as_slice() else {
        panic!("one advisory: {:?}", checked.notices);
    };
    assert_eq!(notice.file, up(V2, "check"));
    let message = notice.to_string();
    assert!(message.contains("relation mintswarm.t1"), "{message}");

    let on_new = plus(
        base(),
        &[(
            up(V2, "check"),
            "CREATE TABLE t2 (id int); ALTER TABLE t2 ADD CONSTRAINT c CHECK (id > 0);",
        )],
    );
    let checked = check(&base(), &on_new);
    assert!(checked.is_accepted(), "{:?}", checked.errors);
    assert!(checked.notices.is_empty(), "{:?}", checked.notices);
}

#[test]
fn a_drop_of_a_base_table_renamed_by_the_change_needs_a_header() {
    let branch = plus(
        base(),
        &[
            (
                up(V2, "rename"),
                &format!("{FLOOR_450}ALTER TABLE t1 RENAME TO u;"),
            ),
            (up("20260104000000", "drop"), "DROP TABLE u;"),
        ],
    );
    let checked = check(&base(), &branch);
    assert_eq!(
        missing_floors(&checked),
        [(up("20260104000000", "drop"), relation_of("mintswarm", "u"))],
        "{:?}",
        checked.errors
    );
}

#[test]
fn a_drop_in_a_schema_the_change_renames_needs_a_header() {
    let base = plus(
        base(),
        &[(
            up("20260101000001", "other"),
            "CREATE SCHEMA other; CREATE TABLE other.t (id int);",
        )],
    );
    let branch = plus(
        base.clone(),
        &[
            (
                up(V2, "move"),
                &format!("{FLOOR_450}ALTER SCHEMA other RENAME TO moved;"),
            ),
            (up("20260104000000", "drop"), "DROP TABLE moved.t;"),
        ],
    );
    let checked = check(&base, &branch);
    let missing = missing_floors(&checked);
    assert_eq!(
        missing,
        [(up("20260104000000", "drop"), relation_of("moved", "t"))],
        "{:?}",
        checked.errors
    );
    assert!(
        checked.errors[0].to_string().contains("relation moved.t"),
        "{:?}",
        checked.errors
    );
}

fn relation_of(schema: &str, name: &str) -> Object {
    Object::Relation(Name::new(schema, name))
}

// The enum rules.

/// A new migration at V2 with `text` as its up and a down that drops nothing.
fn enum_branch(text: &str, down_text: &str) -> Files {
    plus(
        base(),
        &[(up(V2, "mood"), text), (down(V2, "mood"), down_text)],
    )
}

#[test]
fn a_header_naming_a_value_the_file_does_not_add_is_an_error() {
    let branch = enum_branch(
        "-- migrate: irreversible-enum mintswarm.mood.happy\nALTER TYPE mood ADD VALUE 'sad';",
        "SELECT 1;",
    );
    let checked = check(&base(), &branch);
    let [CheckError::EnumNotAdded { file, declared }] = checked.errors.as_slice() else {
        panic!("one enum error: {:?}", checked.errors);
    };
    assert_eq!(file, &up(V2, "mood"));
    assert_eq!(declared.value, "happy");
    assert_eq!(checked.notices.len(), 1);

    let declared = enum_branch(
        "-- migrate: irreversible-enum mintswarm.mood.happy\nALTER TYPE mood ADD VALUE IF NOT EXISTS 'happy' AFTER 'sad';",
        "SELECT 1;",
    );
    let checked = check(&base(), &declared);
    assert!(checked.is_accepted(), "{:?}", checked.errors);
    assert!(checked.notices.is_empty(), "{:?}", checked.notices);
}

#[test]
fn an_undeclared_or_unreadable_added_value_gives_a_notice() {
    for text in [
        "ALTER TYPE mood ADD VALUE 'happy';",
        "ALTER TYPE mood ADD VALUE E'happy';",
    ] {
        let checked = check(&base(), &enum_branch(text, "SELECT 1;"));
        assert!(checked.is_accepted(), "{text}: {:?}", checked.errors);
        assert_eq!(
            checked.notices,
            [CheckNotice::UndeclaredEnumValue {
                file: up(V2, "mood"),
                line: 1,
                statement: text.trim_end_matches(';').to_owned()
            }],
            "{text}"
        );
    }
}

#[test]
fn a_value_split_across_two_literals_is_not_the_declared_one() {
    let branch = enum_branch(
        "-- migrate: irreversible-enum mintswarm.mood.a\nALTER TYPE mood ADD VALUE 'a'\n'b';",
        "SELECT 1;",
    );
    let checked = check(&base(), &branch);
    assert!(matches!(
        checked.errors.as_slice(),
        [CheckError::EnumNotAdded { .. }]
    ));
    assert!(matches!(
        checked.notices.as_slice(),
        [CheckNotice::UndeclaredEnumValue { .. }]
    ));
}

#[test]
fn a_down_deleting_rows_under_a_header_is_warned() {
    let branch = enum_branch(
        "-- migrate: irreversible-enum mintswarm.mood.happy\nALTER TYPE mood ADD VALUE 'happy';",
        "DELETE FROM t1 WHERE id = 1;\nTRUNCATE t3;\nWITH gone AS (DELETE FROM t1 RETURNING id) SELECT 1;\nMERGE INTO t1 USING t3 ON t1.id = t3.id WHEN MATCHED THEN DELETE;\nSELECT 1;",
    );
    let checked = check(&base(), &branch);
    assert!(checked.is_accepted(), "{:?}", checked.errors);
    assert_eq!(
        checked
            .warnings
            .iter()
            .map(|warning| match warning {
                CheckWarning::DownDeletesRows { file, line, .. } => (file.clone(), *line),
                other => panic!("a delete warning: {other:?}"),
            })
            .collect::<Vec<_>>(),
        [
            (down(V2, "mood"), 1),
            (down(V2, "mood"), 2),
            (down(V2, "mood"), 3),
            (down(V2, "mood"), 4)
        ]
    );
    let plain = enum_branch("ALTER TYPE mood ADD VALUE 'happy';", "DELETE FROM t1;");
    assert!(check(&base(), &plain).warnings.is_empty());
}

#[test]
fn a_new_down_deleting_rows_for_a_base_header_migration_is_warned() {
    let base = plus(
        base(),
        &[(
            up(V2, "mood"),
            "-- migrate: irreversible-enum mintswarm.mood.happy\nALTER TYPE mood ADD VALUE 'happy';",
        )],
    );
    let branch = plus(base.clone(), &[(down(V2, "mood"), "DELETE FROM t1;")]);
    let checked = check(&base, &branch);
    assert!(checked.is_accepted(), "{:?}", checked.errors);
    assert!(checked.order.is_empty());
    assert_eq!(
        checked.warnings,
        [CheckWarning::DownDeletesRows {
            file: down(V2, "mood"),
            line: 1,
            statement: "DELETE FROM t1".to_owned()
        }]
    );
    let shipped = check(&branch, &branch);
    assert!(shipped.warnings.is_empty(), "{:?}", shipped.warnings);
}

// The order.

#[test]
fn the_order_is_the_planners_with_a_new_file_older_than_a_base_file() {
    let branch = plus(
        base(),
        &[
            (
                "mintswarm/migrations/20260104000000_t4.up.sql".to_owned(),
                "CREATE TABLE t4 (id int);",
            ),
            (
                "mintswarm/migrations/20260104000000_t4.down.sql".to_owned(),
                "DROP TABLE t4;",
            ),
            (up(V2, "t2"), "CREATE TABLE t2 (id int);"),
            (down(V2, "t2"), "DROP TABLE t2;"),
        ],
    );
    let checked = check(&base(), &branch);
    assert!(checked.is_accepted(), "{:?}", checked.errors);
    assert_eq!(
        checked.order,
        [
            up(V2, "t2"),
            "mintswarm/migrations/20260104000000_t4.up.sql".to_owned()
        ]
    );
}

#[test]
fn a_refused_base_tree_is_a_run_error() {
    let bad = vec![(
        "mintswarm/migrations/1_bad.up.sql".to_owned(),
        "SELECT 1;".to_owned(),
    )];
    let refused = check_against_base(&tree(&bad), &tree(&base())).expect_err("the base is refused");
    assert_eq!(refused.errors.len(), 1);
}

// The embedded tree.

#[test]
fn the_embedded_tree_against_itself_is_accepted() {
    let checked = check_against_base(embedded(), embedded()).expect("the embedded tree is valid");
    assert!(checked.is_accepted(), "{:?}", messages(&checked.errors));
    assert!(checked.order.is_empty());
    assert!(checked.warnings.is_empty());
}

#[test]
fn the_user_action_echoes_migration_is_a_narrowing_of_a_base_table() {
    let base: Vec<(&str, &[u8])> = embedded()
        .iter()
        .copied()
        .filter(|(path, _)| {
            path.rsplit('/')
                .next()
                .is_some_and(|name| name < "20261229195848")
        })
        .collect();
    let checked = check_against_base(&base, embedded()).expect("the base is valid");
    let echoes = "mintswarm/migrations/20261229195848_user_action_echoes.up.sql";
    assert!(
        checked.errors.iter().any(|error| matches!(
            error,
            CheckError::MissingCodeFloor(CodeFloorNarrowing { file, .. }) if file == echoes
        )),
        "{:?}",
        messages(&checked.errors)
    );
    assert_eq!(checked.order.first().map(String::as_str), Some(echoes));
}

#[test]
fn a_table_a_change_creates_on_the_embedded_tree_is_not_a_code_floor_narrowing() {
    let file = "mintswarm/migrations/20991231235959_t2.up.sql";
    let text = b"CREATE TABLE t2 (id int); CREATE UNIQUE INDEX t2_id ON t2 (id);";
    let mut branch: Vec<(&str, &[u8])> = embedded().to_vec();
    branch.push((file, text));
    let checked = check_against_base(embedded(), &branch).expect("the embedded tree is valid");
    assert!(checked.is_accepted(), "{:?}", messages(&checked.errors));
    assert_eq!(checked.order, [file]);
}
