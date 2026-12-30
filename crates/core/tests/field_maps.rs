//! The field maps' pure evaluator, without Postgres: fallback scopes, the report identity, both
//! shapes of an unmapped option, clearing under the ordering rule, the check rule, transport
//! errors, the operator check's findings and its failing write, and the plane listing no field
//! options.

use std::path::Path;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use mintswarm_core::field_maps::{
    FieldMapRow, FieldReading, MapState, Observation, OperatorFinding, Outcome, ValueSource,
    covering, evaluate, fail_check, operator_findings, pass_check,
};
use mintswarm_domain::field::{
    FieldError, FieldFinding, FieldMap, FieldMapSpec, FieldRead, FieldValue, SourceSpec,
};
use mintswarm_domain::ids::{IssueNumber, RevId};
use mintswarm_domain::role::{Role, SizeRole};
use mintswarm_domain::scale::Size;
use mintswarm_rules::field::FallbackScope;

const SHA: &str = "1111111111111111111111111111111111111111111111111111111111111111";

/// The canonical size map on the field `Effort`, default `M`.
fn map() -> FieldMap<Size> {
    let preset = SizeRole::PRESETS[0];
    FieldMap::new(FieldMapSpec {
        source: SourceSpec::Field {
            name: "Effort".into(),
        },
        default: preset.default.into(),
        options: preset.option_specs(),
    })
    .expect("the canonical preset is a valid map")
}

fn row() -> FieldMapRow {
    FieldMapRow::fresh(
        SHA.into(),
        "o/a::mappings/default".into(),
        RevId("a".repeat(40)),
        UNIX_EPOCH,
    )
}

fn at(seconds: u64) -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(seconds)
}

fn value(name: &str, option_id: Option<u64>) -> FieldRead {
    FieldRead::Value(FieldValue {
        field_id: Some(1),
        option_id,
        name: name.into(),
    })
}

fn read(issue: u64, result: Result<FieldRead, FieldError>) -> Observation {
    Observation::Read {
        issue: IssueNumber(issue),
        result,
    }
}

fn write(issue: u64, option: &str, result: Result<(), FieldError>) -> Observation {
    Observation::Write {
        issue: IssueNumber(issue),
        option: Some(option.into()),
        result,
    }
}

/// Evaluates `observation` against `row` with the row's own revision read, at `now`.
fn step(row: &FieldMapRow, observation: &Observation, now: u64) -> Outcome<Size> {
    evaluate(row, &map(), observation, row.revision, at(now), None)
}

fn fallback(source: ValueSource, finding: FieldFinding) -> FieldReading<Size> {
    FieldReading::Fallback {
        value: Size::M,
        source,
        finding: Some(finding),
    }
}

fn mapped(name: &str) -> FieldReading<Size> {
    FieldReading::Mapped(map().option(name).expect("the option is mapped").clone())
}

fn active(row: &FieldMapRow) -> Vec<(FieldFinding, Option<String>)> {
    row.drift
        .iter()
        .filter(|entry| entry.is_active())
        .map(|entry| (entry.finding, entry.option.clone()))
        .collect()
}

#[test]
fn a_missing_field_puts_the_whole_role_in_fallback_and_is_reported_once() {
    let missing = read(7, Err(FieldError::Field(FieldFinding::FieldMissing)));
    let first = step(&row(), &missing, 1);
    assert_eq!(first.row.state, MapState::Drifted);
    assert_eq!(first.reported.len(), 1);
    assert_eq!(
        first.reading,
        fallback(ValueSource::Default, FieldFinding::FieldMissing)
    );
    let again = step(&first.row, &missing, 2);
    assert!(again.is_clean());
    assert!(again.reported.is_empty());
    assert_eq!(
        again.reading,
        fallback(ValueSource::Default, FieldFinding::FieldMissing)
    );
    assert_eq!(
        covering(&first.row.drift, &IssueNumber(9), Some("L"), false),
        Some((FieldFinding::FieldMissing, FallbackScope::Role))
    );
    // A successful read of another issue ends the role's fallback.
    let ok = step(&first.row, &read(8, Ok(value("L", None))), 3);
    assert_eq!(ok.reading, mapped("L"));
    assert_eq!(ok.row.state, MapState::Unverified);
    assert!(active(&ok.row).is_empty());
}

#[test]
fn an_unmapped_option_falls_back_alone_in_both_shapes() {
    // As the adapters return it: an error that names no option.
    let nameless = step(
        &row(),
        &read(7, Err(FieldError::Field(FieldFinding::OptionUnmapped))),
        1,
    );
    assert_eq!(
        nameless.reading,
        fallback(ValueSource::Unreadable, FieldFinding::OptionUnmapped)
    );
    assert_eq!(nameless.reported.len(), 1);
    assert_eq!(nameless.reported[0].option, None);
    let other = step(&nameless.row, &read(8, Ok(value("L", None))), 2);
    assert_eq!(other.reading, mapped("L"));
    // As a value whose name the map does not list.
    let named = step(&row(), &read(7, Ok(value("Huge", None))), 1);
    assert_eq!(
        named.reading,
        fallback(ValueSource::Unreadable, FieldFinding::OptionUnmapped)
    );
    assert_eq!(named.reported[0].option.as_deref(), Some("Huge"));
    assert_eq!(named.row.state, MapState::Drifted);
    let other = step(&named.row, &read(8, Ok(value("L", None))), 2);
    assert_eq!(other.reading, mapped("L"));
}

#[test]
fn the_nameless_entry_is_reported_once_and_clears_with_its_last_issue() {
    let unmapped = |issue| read(issue, Err(FieldError::Field(FieldFinding::OptionUnmapped)));
    let first = step(&row(), &unmapped(7), 1);
    let second = step(&first.row, &unmapped(8), 2);
    assert!(
        second.reported.is_empty(),
        "one report per finding and option"
    );
    assert!(second.changed, "issue 8 joins the entry");
    assert_eq!(second.row.drift.len(), 1);
    assert_eq!(second.row.drift[0].issues.len(), 2);
    let seven = step(&second.row, &read(7, Ok(value("M", None))), 3);
    assert_eq!(seven.row.state, MapState::Drifted);
    assert_eq!(seven.row.drift[0].issues.len(), 1);
    let eight = step(&seven.row, &read(8, Ok(FieldRead::Unset)), 4);
    assert_eq!(eight.row.state, MapState::Unverified);
    assert!(active(&eight.row).is_empty());
    // It comes back silently under the same sha256.
    let back = step(&eight.row, &unmapped(9), 5);
    assert!(back.reported.is_empty());
    assert_eq!(back.row.state, MapState::Drifted);
}

#[test]
fn an_entry_opens_when_it_is_added_and_again_when_it_comes_back() {
    let missing = read(7, Err(FieldError::Field(FieldFinding::FieldMissing)));
    let times = |row: &FieldMapRow| (row.drift[0].reported_at, row.drift[0].opened_at);
    let added = step(&row(), &missing, 1);
    assert_eq!(times(&added.row), (at(1), at(1)));
    // Seen again while active, it stays open since it was added.
    let again = step(&added.row, &missing, 2);
    assert_eq!(times(&again.row), (at(1), at(1)));
    let cleared = step(&again.row, &read(7, Ok(FieldRead::Unset)), 3);
    assert!(active(&cleared.row).is_empty());
    assert_eq!(times(&cleared.row), (at(1), at(1)));
    let revived = step(&cleared.row, &missing, 4);
    assert_eq!(times(&revived.row), (at(1), at(4)));
    assert!(revived.row.drift[0].since_revision > added.row.drift[0].since_revision);
}

#[test]
fn a_labels_conflict_falls_back_for_that_issue_only() {
    let conflict = FieldRead::Conflict(vec![
        FieldValue {
            field_id: None,
            option_id: None,
            name: "S".into(),
        },
        FieldValue {
            field_id: None,
            option_id: None,
            name: "L".into(),
        },
    ]);
    let first = step(&row(), &read(7, Ok(conflict)), 1);
    assert_eq!(
        first.reading,
        fallback(ValueSource::Unreadable, FieldFinding::LabelsConflict)
    );
    assert_eq!(first.row.state, MapState::Unverified);
    assert_eq!(first.reported.len(), 1);
    assert_eq!(first.reported[0].issue, IssueNumber(7));
    let other = step(&first.row, &read(8, Ok(value("L", None))), 2);
    assert_eq!(other.reading, mapped("L"));
    let resolved = step(&first.row, &read(7, Ok(value("L", None))), 3);
    assert!(active(&resolved.row).is_empty());
}

#[test]
fn a_transport_error_is_no_drift() {
    for error in [
        FieldError::Transport("GET /x: 502".into()),
        FieldError::Exhausted(mintswarm_domain::retry::Exhausted {
            endpoint: "GET /x".into(),
            attempts: 4,
            last: mintswarm_domain::retry::Failure::Status(502),
        }),
    ] {
        let observation = read(7, Err(error));
        let outcome = step(&row(), &observation, 1);
        assert!(!outcome.records);
        assert_eq!(outcome.row, row());
        assert!(outcome.reported.is_empty());
        assert_eq!(
            outcome.reading,
            FieldReading::Fallback {
                value: Size::M,
                source: ValueSource::Default,
                finding: None
            }
        );
        let kept = evaluate(&row(), &map(), &observation, 0, at(1), Some(Size::Xl));
        assert_eq!(kept.reading, FieldReading::LastGood { value: Size::Xl });
    }
}

#[test]
fn a_later_successful_read_clears_the_option() {
    let refused = step(
        &row(),
        &write(7, "XL", Err(FieldError::Field(FieldFinding::OptionMissing))),
        1,
    );
    assert_eq!(refused.row.state, MapState::Drifted);
    assert_eq!(
        active(&refused.row),
        [(FieldFinding::OptionMissing, Some("XL".to_owned()))]
    );
    // Another option still reads through.
    assert_eq!(
        step(&refused.row, &read(8, Ok(value("L", None))), 2).reading,
        mapped("L")
    );
    let cleared = step(&refused.row, &read(9, Ok(value("XL", None))), 3);
    assert_eq!(cleared.reading, mapped("XL"));
    assert_eq!(cleared.row.state, MapState::Unverified);
    assert_eq!(cleared.row.drift[0].cleared_at, Some(at(3)));
    assert!(cleared.changed);
}

#[test]
fn a_known_option_id_under_another_name_is_renamed() {
    let seen = step(&row(), &read(7, Ok(value("L", Some(42)))), 1);
    assert!(seen.changed, "the option id is recorded");
    assert_eq!(seen.row.options.get("L"), Some(&42));
    let renamed = step(&seen.row, &read(8, Ok(value("Large", Some(42)))), 2);
    assert_eq!(
        active(&renamed.row),
        [(FieldFinding::OptionRenamed, Some("L".to_owned()))]
    );
    assert_eq!(
        renamed.reading,
        fallback(ValueSource::Unreadable, FieldFinding::OptionRenamed)
    );
    // A read of the option as mapped now falls back too.
    assert_eq!(
        evaluate(
            &renamed.row,
            &map(),
            &read(9, Ok(value("L", Some(42)))),
            0,
            at(3),
            None
        )
        .reading,
        fallback(ValueSource::Unreadable, FieldFinding::OptionRenamed)
    );
}

#[test]
fn a_success_clears_only_what_it_saw() {
    let missing = read(7, Err(FieldError::Field(FieldFinding::FieldMissing)));
    let drifted = step(&row(), &missing, 1);
    let since = drifted.row.drift[0].since_revision;
    // A read made before the finding was committed keeps it.
    let before = evaluate(
        &drifted.row,
        &map(),
        &read(8, Ok(FieldRead::Unset)),
        since - 1,
        at(2),
        None,
    );
    assert_eq!(before.row.state, MapState::Drifted);
    assert_eq!(
        before.reading,
        fallback(ValueSource::Default, FieldFinding::FieldMissing)
    );
    // One made at or after it clears it.
    let after = evaluate(
        &drifted.row,
        &map(),
        &read(8, Ok(FieldRead::Unset)),
        since,
        at(2),
        None,
    );
    assert_eq!(after.row.state, MapState::Unverified);
    assert_eq!(after.reading, FieldReading::Unset);
}

#[test]
fn an_observation_older_than_the_last_check_records_nothing() {
    let checked = pass_check(&row(), Default::default(), at(1));
    assert_eq!(checked.state, MapState::Ok);
    let late = evaluate(
        &checked,
        &map(),
        &read(7, Err(FieldError::Field(FieldFinding::FieldMissing))),
        checked.revision - 1,
        at(2),
        None,
    );
    assert!(!late.records);
    assert_eq!(late.row, checked);
    assert!(late.reported.is_empty());
    let current = step(
        &checked,
        &read(7, Err(FieldError::Field(FieldFinding::FieldMissing))),
        3,
    );
    assert!(current.records);
    assert_eq!(current.row.state, MapState::Drifted);
}

#[test]
fn a_passing_check_clears_mapping_findings() {
    let missing = step(
        &row(),
        &write(7, "XL", Err(FieldError::Field(FieldFinding::WriteRejected))),
        1,
    );
    let checked = pass_check(&missing.row, [("XL".to_owned(), 5)].into(), at(2));
    assert_eq!(checked.state, MapState::Ok);
    assert!(active(&checked).is_empty());
    assert_eq!(checked.checked_revision, Some(checked.revision));
    assert_eq!(checked.full_checked_at, Some(at(2)));
}

/// The options a listing of the field gives: each mapped option of `map` but `left_out`, with
/// ids from 10 up, and `extra` after them.
fn listing(left_out: &[&str], extra: &[(&str, u64)]) -> Vec<FieldValue> {
    let mut listed: Vec<FieldValue> = map()
        .options()
        .iter()
        .zip(10..)
        .filter(|(option, _)| !left_out.contains(&option.name.as_str()))
        .map(|(option, id)| FieldValue {
            field_id: Some(1),
            option_id: Some(id),
            name: option.name.clone(),
        })
        .collect();
    listed.extend(extra.iter().map(|(name, id)| FieldValue {
        field_id: Some(1),
        option_id: Some(*id),
        name: (*name).to_owned(),
    }));
    listed
}

/// The listed names and ids, as a check records them.
fn ids(listed: &[FieldValue]) -> std::collections::BTreeMap<String, u64> {
    listed
        .iter()
        .filter_map(|value| Some((value.name.clone(), value.option_id?)))
        .collect()
}

fn found(finding: FieldFinding, option: Option<&str>) -> OperatorFinding {
    OperatorFinding {
        finding,
        option: option.map(str::to_owned),
    }
}

/// The id `listing` gives the mapped option `name`.
fn id_of(name: &str) -> u64 {
    map()
        .options()
        .iter()
        .zip(10..)
        .find(|(option, _)| option.name == name)
        .map(|(_, id)| id)
        .expect("the option is mapped")
}

#[test]
fn a_full_listing_of_the_mapped_options_finds_nothing() {
    assert!(operator_findings(&map(), Some(&listing(&[], &[])), Some(&row())).is_empty());
    assert!(operator_findings(&map(), Some(&listing(&[], &[])), None).is_empty());
}

#[test]
fn a_field_that_is_not_there_is_field_missing_alone() {
    assert_eq!(
        operator_findings(&map(), None, Some(&row())),
        vec![found(FieldFinding::FieldMissing, None)]
    );
}

#[test]
fn a_renamed_option_is_missing_unmapped_and_renamed_when_its_id_was_recorded() {
    let listed = listing(&["L"], &[("Large", id_of("L"))]);
    // With no id recorded, only the names tell.
    assert_eq!(
        operator_findings(&map(), Some(&listed), Some(&row())),
        vec![
            found(FieldFinding::OptionMissing, Some("L")),
            found(FieldFinding::OptionUnmapped, Some("Large")),
        ]
    );
    let mut recorded = row();
    recorded.options = ids(&listing(&[], &[]));
    assert_eq!(
        operator_findings(&map(), Some(&listed), Some(&recorded)),
        vec![
            found(FieldFinding::OptionMissing, Some("L")),
            found(FieldFinding::OptionRenamed, Some("L")),
            found(FieldFinding::OptionUnmapped, Some("Large")),
        ]
    );
}

#[test]
fn a_failing_check_records_its_findings_and_finds_a_rename_again() {
    // Passive reads left a nameless option_unmapped and a labels conflict.
    let nameless = step(
        &row(),
        &read(7, Err(FieldError::Field(FieldFinding::OptionUnmapped))),
        1,
    );
    let conflicted = step(
        &nameless.row,
        &read(8, Ok(FieldRead::Conflict(Vec::new()))),
        2,
    );
    let mut before = conflicted.row.clone();
    before.options = ids(&listing(&[], &[]));
    let listed = listing(&["L"], &[("Large", id_of("L"))]);
    let findings = operator_findings(&map(), Some(&listed), Some(&before));
    let failed = fail_check(&before, &findings, ids(&listed), at(3));
    assert_eq!(failed.state, MapState::Drifted);
    assert_eq!(failed.revision, before.revision + 1);
    assert_eq!(failed.checked_revision, Some(failed.revision));
    assert_eq!(failed.full_checked_at, None);
    assert_eq!(failed.checked_at, Some(at(3)));
    let mut active_now = active(&failed);
    active_now.sort_by(|one, other| (one.0.as_str(), &one.1).cmp(&(other.0.as_str(), &other.1)));
    assert_eq!(
        active_now,
        vec![
            (FieldFinding::LabelsConflict, None),
            (FieldFinding::OptionMissing, Some("L".to_owned())),
            (FieldFinding::OptionRenamed, Some("L".to_owned())),
            (FieldFinding::OptionUnmapped, Some("Large".to_owned())),
        ]
    );
    // The nameless entry cleared: the full listing replaces it.
    assert!(
        failed
            .drift
            .iter()
            .any(|entry| entry.is_nameless() && !entry.is_active()),
        "{:?}",
        failed.drift
    );
    // The id recorded under the missing name is kept beside the listed ones.
    assert_eq!(failed.options.get("L"), Some(&id_of("L")));
    assert_eq!(failed.options.get("Large"), Some(&id_of("L")));

    // A second check after the rename finds the same three, and clears none.
    let again = operator_findings(&map(), Some(&listed), Some(&failed));
    assert_eq!(again, findings);
    let second = fail_check(&failed, &again, ids(&listed), at(4));
    assert_eq!(second.drift, failed.drift);
    assert_eq!(second.checked_revision, Some(second.revision));

    // An observation read before the check records nothing.
    let late = evaluate(
        &failed,
        &map(),
        &read(9, Err(FieldError::Field(FieldFinding::FieldMissing))),
        before.revision,
        at(5),
        None,
    );
    assert!(!late.records);
    assert_eq!(late.row, failed);

    // A passing check after it clears every mapping finding and sets ok.
    let passed = pass_check(&second, ids(&listing(&[], &[])), at(6));
    assert_eq!(passed.state, MapState::Ok);
    assert_eq!(active(&passed), vec![(FieldFinding::LabelsConflict, None)]);
}

#[test]
fn a_failing_check_revives_a_cleared_finding_and_keeps_full_checked_at() {
    let passed = pass_check(&row(), Default::default(), at(1));
    let missing = [found(FieldFinding::FieldMissing, None)];
    let failed = fail_check(&passed, &missing, Default::default(), at(2));
    assert_eq!(failed.full_checked_at, Some(at(1)));
    assert_eq!(active(&failed), vec![(FieldFinding::FieldMissing, None)]);
    let back = fail_check(
        &pass_check(&failed, Default::default(), at(3)),
        &missing,
        Default::default(),
        at(4),
    );
    let entries: Vec<_> = back
        .drift
        .iter()
        .filter(|entry| entry.finding == FieldFinding::FieldMissing)
        .collect();
    assert_eq!(entries.len(), 1, "{entries:?}");
    assert!(entries[0].is_active());
    assert_eq!(entries[0].opened_at, at(4));
    assert_eq!(entries[0].reported_at, at(2));
    assert_eq!(entries[0].since_revision, back.revision);
}

/// Whether `line` names `word` as a whole identifier.
fn names(line: &str, word: &str) -> bool {
    line.match_indices(word).any(|(at, _)| {
        let before = line[..at].chars().next_back();
        let after = line[at + word.len()..].chars().next();
        !before.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            && !after.is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// Whether a non-comment `line` names a field option lister, or imports every name of the
/// domain's field module, the trait included.
fn lists_options(line: &str) -> bool {
    !line.trim_start().starts_with("//")
        && (["FieldCatalogue", "field_options", "label_options"]
            .iter()
            .any(|word| names(line, word))
            || line.contains("mintswarm_domain::field::*"))
}

/// The lines under `dir` that [`lists_options`] flags, as `path:line`.
fn option_listers(dir: &Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).expect("the source directory reads") {
            let path = entry.expect("the directory entry reads").path();
            if path.is_dir() {
                pending.push(path);
                continue;
            }
            if path.extension().is_none_or(|ext| ext != "rs") {
                continue;
            }
            let text = std::fs::read_to_string(&path).expect("the source file reads");
            for (number, line) in text.lines().enumerate() {
                if lists_options(line) {
                    found.push(format!("{}:{}", path.display(), number + 1));
                }
            }
        }
    }
    found
}

/// The plane's code lists no field options, as `#299` Decision 7 rereads #312's criterion;
/// resolving a field's id by its name stays in the tracker adapter. The server's code has its own
/// scan, since a crate's tests read only inside their crate.
#[test]
fn no_plane_code_lists_field_options() {
    let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let found = option_listers(&src);
    assert!(found.is_empty(), "{found:#?}");
}

#[test]
fn the_lister_scan_finds_a_lister() {
    assert!(lists_options(
        "use mintswarm_domain::field::FieldCatalogue;"
    ));
    assert!(lists_options("use mintswarm_domain::field::*;"));
    assert!(lists_options("client.field_options(&field)"));
    assert!(!lists_options("GitHubFieldCatalogue::new("));
    assert!(!lists_options("// FieldCatalogue in a comment"));
}
