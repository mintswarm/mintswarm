//! The migration tree's check on in-memory fixture trees, the embedded list, and minting.

#![cfg(test)]

use std::fs;
use std::path::{Path, PathBuf};

use mintswarm_core::migrations::{
    Down, DownError, DownWarning, Drift, IrreversibleEnum, LedgerRow, MintError, TreeError,
    Warning, down_plan, embedded, embedded_tree, is_valid_version, mint, plan, read_tree, recorded,
    validate, version_of,
};

const DIR: &str = "mintswarm/migrations";

fn path(file_name: &str) -> String {
    format!("{DIR}/{file_name}")
}

fn check(files: &[(&str, &str)]) -> Result<mintswarm_core::migrations::Report, Vec<TreeError>> {
    let pairs: Vec<(&str, &[u8])> = files
        .iter()
        .map(|(file, text)| (*file, text.as_bytes()))
        .collect();
    validate(&pairs)
}

fn errors(files: &[(&str, &str)]) -> Vec<TreeError> {
    check(files).expect_err("the tree is refused")
}

#[test]
fn a_down_file_without_its_up_is_refused() {
    let down = path("20260101000000_a.down.sql");
    assert_eq!(
        errors(&[(&down, "")]),
        vec![TreeError::DownWithoutUp { file: down }]
    );
}

#[test]
fn a_down_file_with_another_name_than_its_up_is_refused() {
    let up = path("20260101000000_a.up.sql");
    let down = path("20260101000000_b.down.sql");
    assert_eq!(
        errors(&[(&up, ""), (&down, "")]),
        vec![TreeError::DownWithoutUp { file: down }]
    );
}

#[test]
fn a_name_with_another_character_is_refused() {
    for file_name in [
        "20260101000000_bad-name.up.sql",
        "20260101000000_bad.name.up.sql",
        "20260101000000_.up.sql",
        "20260101000000_späť.up.sql",
    ] {
        let file = path(file_name);
        assert_eq!(
            errors(&[(&file, "")]),
            vec![TreeError::BadName { file: file.clone() }],
            "{file}"
        );
    }
}

#[test]
fn a_version_that_is_not_14_digits_of_a_real_second_is_refused() {
    for version in [
        "2026010100000",
        "202601010000000",
        "2026010100000x",
        "20261301000000",
        "20250229000000",
        "20260431000000",
        "20260101240000",
        "20260101006000",
        "20260101000060",
        "20260100000000",
    ] {
        let file = path(&format!("{version}_a.up.sql"));
        assert_eq!(
            errors(&[(&file, "")]),
            vec![TreeError::BadVersion { file: file.clone() }],
            "{file}"
        );
    }
}

#[test]
fn leap_days_are_real_dates() {
    assert!(is_valid_version("20240229235959"));
    assert!(is_valid_version("20000229000000"));
    assert!(!is_valid_version("19000229000000"));
}

#[test]
fn two_files_with_one_version_are_refused() {
    let first = path("20260101000000_a.up.sql");
    let second = path("20260101000000_b.up.sql");
    assert_eq!(
        errors(&[(&second, ""), (&first, "")]),
        vec![TreeError::DuplicateVersion { file: second }]
    );
}

#[test]
fn a_file_name_without_a_separator_is_refused() {
    let file = path("20260101000000.up.sql");
    assert_eq!(
        errors(&[(&file, "")]),
        vec![TreeError::BadFileName { file }]
    );
}

#[test]
fn paths_outside_the_layout_are_refused() {
    for file in [
        "other/migrations/20260101000000_a.up.sql",
        "mintswarm/backfills/20260101000000_a.sql",
        "mintswarm/20260101000000_a.up.sql",
        "mintswarm/migrations/README.md",
        "mintswarm/migrations/20260101000000_a.sql",
        "mintswarm/migrations/nested/20260101000000_a.up.sql",
        ".DS_Store",
    ] {
        assert_eq!(
            errors(&[(file, "")]),
            vec![TreeError::UnexpectedPath {
                file: file.to_owned()
            }],
            "{file}"
        );
    }
}

#[test]
fn a_file_that_is_not_utf8_is_refused() {
    let file = path("20260101000000_a.up.sql");
    let bytes: &[u8] = &[0xff, 0xfe];
    assert_eq!(
        validate(&[(&file, bytes)]),
        Err(vec![TreeError::NotUtf8 { file }])
    );
}

#[test]
fn every_error_is_given_at_once() {
    let bad_name = path("20260101000000_bad-name.up.sql");
    let orphan = path("20260102000000_a.down.sql");
    assert_eq!(
        errors(&[(&orphan, ""), (&bad_name, "")]),
        vec![
            TreeError::BadName { file: bad_name },
            TreeError::DownWithoutUp { file: orphan },
        ]
    );
}

#[test]
fn a_migration_without_a_down_gives_exactly_one_warning() {
    let up = path("20260101000000_a.up.sql");
    let report = check(&[(&up, "CREATE TABLE a ();\n")]).expect("the tree is valid");
    assert_eq!(report.warnings, vec![Warning::MissingDown { file: up }]);
    assert_eq!(report.migrations.len(), 1);
}

#[test]
fn a_migration_with_its_down_gives_no_warning() {
    let up = path("20260101000000_a.up.sql");
    let down = path("20260101000000_a.down.sql");
    let report = check(&[(&down, "DROP TABLE a;\n"), (&up, "CREATE TABLE a ();\n")])
        .expect("the tree is valid");
    assert!(report.warnings.is_empty());
    let [migration] = report.migrations.as_slice() else {
        panic!("one migration: {:?}", report.migrations);
    };
    assert_eq!(migration.schema, "mintswarm");
    assert_eq!(migration.version, "20260101000000");
    assert_eq!(migration.name, "a");
    assert_eq!(migration.up, up);
    assert!(!migration.no_transaction);
    assert_eq!(
        migration.down,
        Some(Down {
            file: down,
            no_transaction: false
        })
    );
}

#[test]
fn migrations_are_sorted_by_version() {
    let later = path("20260102000000_z.up.sql");
    let earlier = path("20260101000000_y.up.sql");
    let report = check(&[(&later, ""), (&earlier, "")]).expect("the tree is valid");
    let ups: Vec<&str> = report.migrations.iter().map(|m| m.up.as_str()).collect();
    assert_eq!(ups, vec![earlier.as_str(), later.as_str()]);
}

#[test]
fn a_header_key_below_the_first_statement_is_refused() {
    let file = path("20260101000000_a.up.sql");
    let text = "-- A table.\n\nCREATE TABLE a ();\n  -- migrate: no-transaction\n";
    assert_eq!(
        errors(&[(&file, text)]),
        vec![TreeError::KeyBelowStatement {
            file,
            key: "no-transaction".to_owned()
        }]
    );
}

#[test]
fn a_header_key_below_the_first_statement_of_a_down_file_is_refused() {
    let up = path("20260101000000_a.up.sql");
    let down = path("20260101000000_a.down.sql");
    let text = "DROP TABLE a;\n-- migrate: depends-on 20250101000000_b\n";
    assert_eq!(
        errors(&[(&up, ""), (&down, text)]),
        vec![TreeError::KeyBelowStatement {
            file: down,
            key: "depends-on".to_owned()
        }]
    );
}

#[test]
fn keys_not_implemented_yet_are_refused_on_an_up_file() {
    for (key, line) in [
        (
            "depends-on",
            "-- migrate: depends-on mintswarm/20250101000000_b",
        ),
        ("replaces", "-- migrate: replaces 20250101000000"),
        ("pile-hash", "-- migrate: pile-hash abc"),
        ("pile-commit", "-- migrate: pile-commit abc"),
        ("declared-difference", "-- migrate: declared-difference x"),
    ] {
        let file = path("20260101000000_a.up.sql");
        let text = format!("-- A table.\n{line}\nCREATE TABLE a ();\n");
        assert_eq!(
            errors(&[(&file, &text)]),
            vec![TreeError::Unsupported {
                file,
                key: key.to_owned()
            }],
            "{key}"
        );
    }
}

#[test]
fn an_up_file_declares_its_irreversible_enum_value() {
    let file = path("20260101000000_a.up.sql");
    let text = "-- A value.\n-- migrate: irreversible-enum mintswarm.kind.new\nALTER TYPE kind ADD VALUE 'new';\n";
    let report = check(&[(&file, text)]).expect("the tree is valid");
    let [migration] = report.migrations.as_slice() else {
        panic!("one migration: {:?}", report.migrations);
    };
    assert_eq!(
        migration.irreversible_enum,
        Some(IrreversibleEnum {
            schema: "mintswarm".to_owned(),
            type_name: "kind".to_owned(),
            value: "new".to_owned(),
        })
    );
    assert!(!migration.no_transaction);
}

#[test]
fn an_up_file_without_the_header_declares_no_enum_value() {
    let file = path("20260101000000_a.up.sql");
    let report = check(&[(&file, "CREATE TABLE a ();\n")]).expect("the tree is valid");
    assert_eq!(report.migrations[0].irreversible_enum, None);
}

#[test]
fn an_irreversible_enum_header_without_one_schema_type_and_value_is_refused() {
    let file = path("20260101000000_a.up.sql");
    for value in [
        "mintswarm.kind",
        "kind",
        "a.b.c.d",
        "a..c",
        ".b.c",
        "a.b.c extra",
    ] {
        let text = format!("-- A value.\n-- migrate: irreversible-enum {value}\nSELECT 1;\n");
        assert_eq!(
            errors(&[(&file, &text)]),
            vec![TreeError::BadIrreversibleEnum {
                file: file.clone(),
                line: 2
            }],
            "{value:?}"
        );
    }
}

#[test]
fn an_irreversible_enum_header_without_a_value_or_repeated_is_malformed() {
    let file = path("20260101000000_a.up.sql");
    for (text, line) in [
        ("-- migrate: irreversible-enum\nSELECT 1;\n", 1),
        (
            "-- migrate: irreversible-enum a.b.c\n-- migrate: irreversible-enum a.b.d\nSELECT 1;\n",
            2,
        ),
    ] {
        assert_eq!(
            errors(&[(&file, text)]),
            vec![TreeError::MalformedHeader {
                file: file.clone(),
                line
            }],
            "{text:?}"
        );
    }
}

#[test]
fn an_irreversible_enum_header_on_a_down_file_is_refused() {
    let up = path("20260101000000_a.up.sql");
    let down = path("20260101000000_a.down.sql");
    let text = "-- migrate: irreversible-enum mintswarm.kind.new\nSELECT 1;\n";
    assert_eq!(
        errors(&[(&up, ""), (&down, text)]),
        vec![TreeError::NotOnDown {
            file: down,
            key: "irreversible-enum".to_owned()
        }]
    );
}

#[test]
fn a_code_floor_header_on_an_up_file_is_accepted_with_its_change() {
    let file = path("20260101000000_a.up.sql");
    let text = "-- A table.\n-- migrate: code-floor #450\nCREATE TABLE a ();\n";
    let report = check(&[(&file, text)]).expect("the tree is valid");
    let [migration] = report.migrations.as_slice() else {
        panic!("one migration: {:?}", report.migrations);
    };
    assert_eq!(migration.code_floor, Some(450));
}

#[test]
fn an_up_file_without_the_header_has_no_code_floor() {
    let file = path("20260101000000_a.up.sql");
    let report = check(&[(&file, "CREATE TABLE a ();\n")]).expect("the tree is valid");
    assert_eq!(report.migrations[0].code_floor, None);
}

#[test]
fn a_malformed_code_floor_value_is_a_tree_error_naming_the_file_and_line() {
    let file = path("20260101000000_a.up.sql");
    for value in [
        "450",
        "#0",
        "#007",
        "#",
        "#1 2",
        "#-3",
        "#x",
        "#9223372036854775808",
    ] {
        let text = format!("-- A table.\n-- migrate: code-floor {value}\nCREATE TABLE a ();\n");
        let refused = errors(&[(&file, &text)]);
        assert_eq!(
            refused,
            vec![TreeError::BadCodeFloor {
                file: file.clone(),
                line: 2
            }],
            "{value:?}"
        );
        assert!(
            refused[0].to_string().starts_with(&format!("{file}:2: ")),
            "{value:?}: {}",
            refused[0]
        );
    }
}

#[test]
fn the_largest_code_floor_is_accepted() {
    let file = path("20260101000000_a.up.sql");
    let text = "-- migrate: code-floor #9223372036854775807\nSELECT 1;\n";
    let report = check(&[(&file, text)]).expect("the tree is valid");
    assert_eq!(report.migrations[0].code_floor, Some(i64::MAX));
}

#[test]
fn a_code_floor_header_on_a_down_file_is_refused() {
    let up = path("20260101000000_a.up.sql");
    let down = path("20260101000000_a.down.sql");
    let text = "-- migrate: code-floor #450\nSELECT 1;\n";
    assert_eq!(
        errors(&[(&up, ""), (&down, text)]),
        vec![TreeError::NotOnDown {
            file: down,
            key: "code-floor".to_owned()
        }]
    );
}

#[test]
fn a_repeated_code_floor_header_is_malformed() {
    let file = path("20260101000000_a.up.sql");
    for (text, line) in [
        ("-- migrate: code-floor\nSELECT 1;\n", 1),
        (
            "-- migrate: code-floor #1\n-- migrate: code-floor #2\nSELECT 1;\n",
            2,
        ),
    ] {
        assert_eq!(
            errors(&[(&file, text)]),
            vec![TreeError::MalformedHeader {
                file: file.clone(),
                line
            }],
            "{text:?}"
        );
    }
}

#[test]
fn an_up_file_may_run_outside_a_transaction() {
    let file = path("20260101000000_a_idx.up.sql");
    let text = "-- migrate: no-transaction\nCREATE INDEX CONCURRENTLY a_idx ON a (id);\n";
    let report = check(&[(&file, text)]).expect("the tree is valid");
    let [migration] = report.migrations.as_slice() else {
        panic!("one migration: {:?}", report.migrations);
    };
    assert!(migration.no_transaction);
}

#[test]
fn a_down_file_carrying_another_key_than_no_transaction_is_refused() {
    let up = path("20260101000000_a.up.sql");
    let down = path("20260101000000_a.down.sql");
    let text = "-- migrate: depends-on mintswarm/20250101000000_b\nDROP TABLE a;\n";
    assert_eq!(
        errors(&[(&up, ""), (&down, text)]),
        vec![TreeError::NotOnDown {
            file: down,
            key: "depends-on".to_owned()
        }]
    );
}

#[test]
fn a_down_file_may_run_outside_a_transaction() {
    let up = path("20260101000000_a.up.sql");
    let down = path("20260101000000_a.down.sql");
    let text = "-- Concurrent.\n-- migrate: no-transaction\n\nDROP INDEX CONCURRENTLY a_idx;\n";
    let report = check(&[(&up, ""), (&down, text)]).expect("the tree is valid");
    let [migration] = report.migrations.as_slice() else {
        panic!("one migration: {:?}", report.migrations);
    };
    assert_eq!(
        migration.down,
        Some(Down {
            file: down,
            no_transaction: true
        })
    );
}

#[test]
fn an_unknown_key_is_refused() {
    let file = path("20260101000000_a.up.sql");
    assert_eq!(
        errors(&[(&file, "-- migrate: no-transactions\n")]),
        vec![TreeError::UnknownKey {
            file,
            key: "no-transactions".to_owned()
        }]
    );
}

#[test]
fn a_malformed_header_is_refused() {
    let up = path("20260101000000_a.up.sql");
    let down = path("20260101000000_a.down.sql");
    for (text, line) in [
        ("-- migrate:\n", 1),
        ("--migrate: no-transaction\n", 1),
        ("--  migrate: no-transaction\n", 1),
        ("-- Note.\n-- migrate: no-transaction yes\n", 2),
        (
            "-- migrate: no-transaction\n-- migrate: no-transaction\n",
            2,
        ),
    ] {
        assert_eq!(
            errors(&[(&up, ""), (&down, text)]),
            vec![TreeError::MalformedHeader {
                file: down.clone(),
                line
            }],
            "{text:?}"
        );
    }
}

#[test]
fn ordinary_comments_are_not_headers() {
    let up = path("20260101000000_a.up.sql");
    let text =
        "-- The migrate step creates a.\n-- migrate it later: no.\nCREATE TABLE a ();\n-- done\n";
    assert!(check(&[(&up, text)]).is_ok());
}

#[test]
fn a_missing_tree_reads_as_empty() {
    let root = scratch("a_missing_tree_reads_as_empty").join("absent");
    assert_eq!(read_tree(&root), Ok(Vec::new()));
}

#[test]
fn a_tree_reads_sorted_with_relative_paths() {
    let root = scratch("a_tree_reads_sorted_with_relative_paths");
    let dir = root.join("mintswarm/migrations");
    fs::create_dir_all(&dir).expect("the tree folder is created");
    fs::write(dir.join("20260102000000_b.up.sql"), "B").expect("a file is written");
    fs::write(dir.join("20260101000000_a.up.sql"), "A").expect("a file is written");
    assert_eq!(
        read_tree(&root),
        Ok(vec![
            (path("20260101000000_a.up.sql"), b"A".to_vec()),
            (path("20260102000000_b.up.sql"), b"B".to_vec()),
        ])
    );
}

#[test]
fn embedded_list_matches_the_directory() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("migrations");
    let on_disk = read_tree(&root).expect("the tree reads");
    let listed: Vec<(String, Vec<u8>)> = embedded()
        .iter()
        .map(|(file, bytes)| ((*file).to_owned(), bytes.to_vec()))
        .collect();
    println!("embedded entries: {}", listed.len());
    assert_eq!(listed, on_disk);
    if !root.exists() {
        assert!(embedded().is_empty(), "an absent tree embeds nothing");
    }
    assert!(embedded_tree().is_ok(), "the build refuses an invalid tree");
}

#[test]
fn versions_format_known_seconds() {
    assert_eq!(version_of(0), "19700101000000");
    assert_eq!(version_of(951_782_400), "20000229000000");
    assert_eq!(version_of(1_795_689_045), "20261126103045");
    assert_eq!(version_of(86_399), "19700101235959");
}

/// A fresh folder for one test under Cargo's per-target temporary folder, which is under
/// `build/`.
fn scratch(test: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("core-migrations")
        .join(test);
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("the scratch folder is created");
    dir
}

/// A fixed clock: 2026-11-26 10:30:45 UTC.
const NOW: u64 = 1_795_689_045;

fn minted_name(path: &Path) -> String {
    path.file_name()
        .and_then(|name| name.to_str())
        .expect("a minted file has a UTF-8 name")
        .to_owned()
}

#[test]
fn mint_names_the_file_for_a_free_second() {
    let root = scratch("mint_names_the_file_for_a_free_second");
    let created = mint(&root, "add_jobs", NOW).expect("the file is minted");
    assert_eq!(
        created.parent(),
        Some(root.join("mintswarm/migrations").as_path())
    );
    assert_eq!(
        minted_name(&created),
        format!("{}_add_jobs.up.sql", version_of(NOW))
    );
    assert_eq!(fs::read(&created).expect("the file reads"), b"");
}

#[test]
fn mint_moves_to_the_next_free_second() {
    let root = scratch("mint_moves_to_the_next_free_second");
    let first = mint(&root, "a", NOW).expect("the first file is minted");
    let second = mint(&root, "b", NOW).expect("the second file is minted");
    assert_eq!(minted_name(&first), format!("{}_a.up.sql", version_of(NOW)));
    assert_eq!(
        minted_name(&second),
        format!("{}_b.up.sql", version_of(NOW + 1))
    );
}

#[test]
fn mint_skips_every_taken_second() {
    let root = scratch("mint_skips_every_taken_second");
    let dir = root.join("mintswarm/migrations");
    fs::create_dir_all(&dir).expect("the tree folder is created");
    for (offset, file) in [(0, "x.up.sql"), (1, "y.down.sql"), (2, "z.up.sql")] {
        fs::write(dir.join(format!("{}_{file}", version_of(NOW + offset))), "")
            .expect("a taken file is written");
    }
    let created = mint(&root, "next", NOW).expect("the file is minted");
    assert_eq!(
        minted_name(&created),
        format!("{}_next.up.sql", version_of(NOW + 3))
    );
}

#[test]
fn mint_never_overwrites_a_file() {
    let root = scratch("mint_never_overwrites_a_file");
    let dir = root.join("mintswarm/migrations");
    fs::create_dir_all(&dir).expect("the tree folder is created");
    let existing = dir.join(format!("{}_a.up.sql", version_of(NOW)));
    fs::write(&existing, "CREATE TABLE a ();\n").expect("the existing file is written");
    let created = mint(&root, "a", NOW).expect("the file is minted");
    assert_ne!(created, existing);
    assert_eq!(
        fs::read(&existing).expect("the existing file reads"),
        b"CREATE TABLE a ();\n"
    );
}

#[test]
fn mint_refuses_an_invalid_name_and_creates_nothing() {
    let root = scratch("mint_refuses_an_invalid_name_and_creates_nothing");
    for name in ["bad-name", "", "a b", "../a"] {
        assert_eq!(
            mint(&root, name, NOW),
            Err(MintError::InvalidName {
                name: name.to_owned()
            })
        );
    }
    assert!(!root.join("mintswarm").exists(), "nothing is created");
}

#[test]
fn mint_refuses_a_tree_root_whose_parent_is_missing_and_creates_nothing() {
    let root = scratch("mint_refuses_a_tree_root_whose_parent_is_missing_and_creates_nothing");
    let parent = root.join("missing");
    assert_eq!(
        mint(&parent.join("migrations"), "a", NOW),
        Err(MintError::NoParent {
            path: parent.clone()
        })
    );
    assert!(!parent.exists(), "nothing is created");
}

#[test]
fn mint_creates_the_tree_root_below_an_existing_parent() {
    let root = scratch("mint_creates_the_tree_root_below_an_existing_parent");
    let tree = root.join("migrations");
    let created = mint(&tree, "a", NOW).expect("the file is minted");
    assert_eq!(
        created.parent(),
        Some(tree.join("mintswarm/migrations").as_path())
    );
}

/// The up files of a plan's pending migrations.
fn pending(plan: &mintswarm_core::migrations::Plan<'_>) -> Vec<String> {
    plan.pending
        .iter()
        .map(|migration| migration.up.clone())
        .collect()
}

/// A tree of `(path, text)` pairs as the planner takes it.
fn pairs<'a>(files: &'a [(String, &'a str)]) -> Vec<(&'a str, &'a [u8])> {
    files
        .iter()
        .map(|(file, text)| (file.as_str(), text.as_bytes()))
        .collect()
}

#[test]
fn the_plan_for_an_empty_database_lists_every_file() {
    let files = [
        (path("20260102000000_b.up.sql"), "CREATE TABLE b ();"),
        (path("20260101000000_a.up.sql"), "CREATE TABLE a ();"),
    ];
    let tree = pairs(&files);
    let report = validate(&tree).expect("the tree is valid");
    let plan = plan(&report, &tree, &[]).expect("nothing drifts");
    assert_eq!(pending(&plan), [files[1].0.clone(), files[0].0.clone()]);
    assert!(plan.orphans.is_empty());
}

#[test]
fn the_plan_against_a_merge_base_lists_the_remaining_files() {
    let files = [
        (path("20260101000000_v1.up.sql"), "CREATE TABLE v1 ();"),
        (path("20260102000000_v2.up.sql"), "CREATE TABLE v2 ();"),
        (path("20260103000000_v3.up.sql"), "CREATE TABLE v3 ();"),
        (path("20260104000000_v4.up.sql"), "CREATE TABLE v4 ();"),
    ];
    let base_files = [files[0].clone(), files[2].clone()];
    let base = pairs(&base_files);
    let head = pairs(&files);
    let base_report = validate(&base).expect("the base is valid");
    let report = validate(&head).expect("the head is valid");
    let plan = plan(&report, &head, &recorded(&base_report, &base)).expect("nothing drifts");
    assert_eq!(pending(&plan), [files[1].0.clone(), files[3].0.clone()]);
    assert!(plan.orphans.is_empty());
}

#[test]
fn the_plan_of_a_fully_applied_tree_is_empty() {
    let files = [
        (path("20260101000000_a.up.sql"), "CREATE TABLE a ();"),
        (path("20260102000000_b.up.sql"), "CREATE TABLE b ();"),
    ];
    let tree = pairs(&files);
    let report = validate(&tree).expect("the tree is valid");
    let plan = plan(&report, &tree, &recorded(&report, &tree)).expect("nothing drifts");
    assert!(plan.pending.is_empty());
    assert!(plan.orphans.is_empty());
}

const V1: &str = "20260101000000";
const V2: &str = "20260102000000";
const V3: &str = "20260103000000";
const V4: &str = "20260104000000";

/// Four migrations, each with its down file, as `(path, text)` pairs.
fn four() -> Vec<(String, &'static str)> {
    let mut files = Vec::new();
    for (version, name) in [(V1, "one"), (V2, "two"), (V3, "three"), (V4, "four")] {
        files.push((path(&format!("{version}_{name}.up.sql")), "SELECT 1;"));
        files.push((path(&format!("{version}_{name}.down.sql")), "SELECT 2;"));
    }
    files
}

/// The migration ledger rows of every migration of `files`, as apply records them.
fn rows_of(files: &[(String, &str)]) -> Vec<LedgerRow> {
    let tree = pairs(files);
    let report = validate(&tree).expect("the tree is valid");
    recorded(&report, &tree)
}

/// The down files a plan reverts, in order.
fn reverted(files: &[(String, &str)], rows: &[LedgerRow], to: &str) -> Vec<String> {
    let tree = pairs(files);
    let report = validate(&tree).expect("the tree is valid");
    let plan = down_plan(&report, &tree, rows, to).expect("the plan is made");
    plan.reverts
        .iter()
        .map(|(_, down)| down.file.clone())
        .collect()
}

/// The refusal of a plan.
fn refusal(files: &[(String, &str)], rows: &[LedgerRow], to: &str) -> DownError {
    let tree = pairs(files);
    let report = validate(&tree).expect("the tree is valid");
    down_plan(&report, &tree, rows, to).expect_err("the plan is refused")
}

#[test]
fn down_reverts_the_migrations_above_the_target_newest_first() {
    let files = four();
    let rows = rows_of(&files);
    assert_eq!(
        reverted(&files, &rows, V2),
        [
            path("20260104000000_four.down.sql"),
            path("20260103000000_three.down.sql")
        ]
    );
    assert!(
        reverted(&files, &rows, V4).is_empty(),
        "the target stays applied"
    );
}

#[test]
fn down_to_a_version_without_a_row_is_refused() {
    let files = four();
    let rows = rows_of(&files);
    for (rows, to) in [(rows.as_slice(), "20260105000000"), (&[][..], V1)] {
        let error = refusal(&files, rows, to);
        assert!(
            matches!(&error, DownError::NoTarget { version } if version == to),
            "{error:?}"
        );
    }
}

#[test]
fn down_across_a_code_floor_or_a_baseline_is_refused_with_the_rebuild_advice() {
    let files = four();
    let marks: [fn(&mut LedgerRow); 4] = [
        |row| row.floor_change = Some(455),
        |row| row.floor_commit = Some("abc".to_owned()),
        |row| row.floor_source = Some("main".to_owned()),
        |row| row.kind = "baseline".to_owned(),
    ];
    for mark in marks {
        let mut rows = rows_of(&files);
        mark(&mut rows[2]);
        let error = refusal(&files, &rows, V2);
        let DownError::Crossing { rows: crossed } = &error else {
            panic!("a crossing: {error:?}");
        };
        assert_eq!(crossed.len(), 1);
        assert_eq!(crossed[0].version, V3);
        assert!(
            error.to_string().contains("rebuild the database"),
            "{error}"
        );

        // The same row below the target, or on it, is not crossed.
        assert_eq!(
            reverted(&files, &rows, V3),
            [path("20260104000000_four.down.sql")]
        );
        let mut below = rows_of(&files);
        mark(&mut below[0]);
        assert_eq!(reverted(&files, &below, V2).len(), 2);
    }
}

#[test]
fn a_baseline_row_on_the_target_with_its_up_file_neither_drifts_nor_crosses() {
    let files = four();
    let mut rows = rows_of(&files);
    rows[1].kind = "baseline".to_owned();
    assert_eq!(reverted(&files, &rows, V2).len(), 2);
    let mut rows = rows_of(&files);
    rows[1].floor_change = Some(455);
    rows[1].floor_commit = Some("abc".to_owned());
    rows[1].floor_source = Some("main".to_owned());
    assert_eq!(reverted(&files, &rows, V2).len(), 2);
}

#[test]
fn a_crossing_is_reported_before_a_drift() {
    let mut files = four();
    let rows = rows_of(&files);
    files[6].1 = "SELECT 4;";
    let mut rows = rows;
    rows[2].floor_change = Some(455);
    let error = refusal(&files, &rows, V2);
    assert!(matches!(error, DownError::Crossing { .. }), "{error:?}");
}

#[test]
fn a_drift_of_a_migration_row_is_refused() {
    let mut files = four();
    let rows = rows_of(&files);
    files[0].1 = "SELECT 10;";
    let error = refusal(&files, &rows, V2);
    let DownError::Drift { drifts } = &error else {
        panic!("a drift: {error:?}");
    };
    assert_eq!(
        drifts,
        &[Drift::Edited {
            file: files[0].0.clone()
        }]
    );
}

#[test]
fn an_orphan_above_the_target_is_refused_and_one_below_it_warned() {
    let files = four();
    let rows = rows_of(&files);
    // V1 and V4 lose their files.
    let kept: Vec<(String, &str)> = files[2..6].to_vec();
    let error = refusal(&kept, &rows, V2);
    let DownError::Orphans { rows: orphans } = &error else {
        panic!("orphans: {error:?}");
    };
    let versions: Vec<&str> = orphans.iter().map(|row| row.version.as_str()).collect();
    assert_eq!(versions, [V4]);

    let tree = pairs(&kept);
    let report = validate(&tree).expect("the tree is valid");
    let plan = down_plan(&report, &tree, &rows[..3], V2).expect("the plan is made");
    assert_eq!(
        plan.warnings,
        [DownWarning::Orphan {
            schema: "mintswarm".to_owned(),
            version: V1.to_owned(),
            name: "one".to_owned(),
        }]
    );
    assert_eq!(plan.reverts.len(), 1);
}

#[test]
fn a_migration_without_a_down_is_warned_and_the_ones_below_it_reverted() {
    let files: Vec<(String, &str)> = four()
        .into_iter()
        .filter(|(file, _)| file != &path("20260103000000_three.down.sql"))
        .collect();
    let rows = rows_of(&files);
    let tree = pairs(&files);
    let report = validate(&tree).expect("the tree is valid");
    let plan = down_plan(&report, &tree, &rows, V1).expect("the plan is made");
    assert_eq!(
        plan.warnings,
        [DownWarning::MissingDown {
            file: path("20260103000000_three.up.sql")
        }]
    );
    let downs: Vec<&str> = plan
        .reverts
        .iter()
        .map(|(_, down)| down.file.as_str())
        .collect();
    assert_eq!(
        downs,
        [
            path("20260104000000_four.down.sql"),
            path("20260102000000_two.down.sql")
        ]
    );
}

#[test]
fn an_irreversible_enum_migration_in_the_range_warns_of_a_partial_revert() {
    let mut files = four();
    let header = "-- migrate: irreversible-enum mintswarm.kind.new\nSELECT 1;";
    files[2].1 = header;
    let rows = rows_of(&files);
    let tree = pairs(&files);
    let report = validate(&tree).expect("the tree is valid");
    let plan = down_plan(&report, &tree, &rows, V1).expect("the plan is made");
    assert_eq!(
        plan.warnings,
        [DownWarning::PartialEnum {
            file: path("20260102000000_two.up.sql"),
            schema: "mintswarm".to_owned(),
            type_name: "kind".to_owned(),
            value: "new".to_owned(),
        }]
    );
    let plan = down_plan(&report, &tree, &rows, V2).expect("the plan is made");
    assert!(plan.warnings.is_empty(), "{:?}", plan.warnings);
}

#[test]
fn a_row_above_the_target_of_another_kind_is_a_drift() {
    let files = four();
    let mut rows = rows_of(&files);
    rows[2].kind = "compaction".to_owned();
    let error = refusal(&files, &rows, V2);
    assert!(
        matches!(&error, DownError::Drift { drifts } if matches!(drifts.as_slice(), [Drift::Renamed { .. }])),
        "{error:?}"
    );
}
