//! The pending change's line diff and its limits, over a scripted `FakeOwnership`: added,
//! changed and removed CODEOWNERS files with unchanged ones left out, a settings file under the
//! location's directory, a CODEOWNERS change on a settings branch, the line cap, a file that is
//! not text, a file too large to read, a listing too large to read, a failing read, the 50-file
//! cap with its read count, and the stop at 64 KiB with the note of unread paths, one or many.
//! No network is used.

use mintswarm_core::accepted_states::{
    FileText, MAX_DIFF_FILES, MAX_DIFF_LINES, line_diff, pending_diff,
};
use mintswarm_core::testing::ownership::FakeOwnership;
use mintswarm_core::watch::BODY_LIMIT;
use mintswarm_domain::ids::RevId;

/// Commit `n`.
fn c(n: u32) -> RevId {
    RevId(format!("{n:040x}"))
}

/// A repository with the accepted commit `c(1)` and its child, the head `c(2)`.
fn repo() -> FakeOwnership {
    let repo = FakeOwnership::new("main");
    repo.line(None, &[c(1), c(2)]);
    repo
}

fn text(value: &str) -> FileText {
    FileText::Text(value.to_owned())
}

#[test]
fn a_changed_line_is_one_hunk_with_three_lines_of_context() {
    let old = text("a\nb\nc\nd\ne\nf\ng\n");
    let new = text("a\nb\nc\nD\ne\nf\ng\n");
    assert_eq!(
        line_diff("CODEOWNERS", Some(&old), Some(&new)),
        "--- a/CODEOWNERS\n+++ b/CODEOWNERS\n@@ -1,7 +1,7 @@\n a\n b\n c\n-d\n+D\n e\n f\n g\n"
    );
}

#[test]
fn distant_changes_are_separate_hunks() {
    let old: String = (1..=20).map(|n| format!("{n}\n")).collect();
    let new: String = (1..=20)
        .map(|n| match n {
            2 => "two\n".to_owned(),
            19 => "nineteen\n".to_owned(),
            n => format!("{n}\n"),
        })
        .collect();
    let diff = line_diff("f", Some(&text(&old)), Some(&text(&new)));
    assert_eq!(diff.matches("\n@@ ").count(), 2, "{diff}");
    assert!(
        diff.contains("@@ -1,5 +1,5 @@\n 1\n-2\n+two\n 3\n"),
        "{diff}"
    );
    assert!(
        diff.contains("@@ -16,5 +16,5 @@\n 16\n 17\n 18\n-19\n+nineteen\n 20\n"),
        "{diff}"
    );
}

#[test]
fn identical_sides_and_two_missing_sides_give_nothing() {
    let same = text("* @alice\n");
    assert_eq!(line_diff("CODEOWNERS", Some(&same), Some(&same)), "");
    assert_eq!(line_diff("CODEOWNERS", None, None), "");
}

#[test]
fn a_missing_side_is_dev_null() {
    let added = line_diff("CODEOWNERS", None, Some(&text("* @alice\n")));
    assert_eq!(
        added,
        "--- /dev/null\n+++ b/CODEOWNERS\n@@ -0,0 +1 @@\n+* @alice\n"
    );
    let removed = line_diff("CODEOWNERS", Some(&text("* @alice\n")), None);
    assert_eq!(
        removed,
        "--- a/CODEOWNERS\n+++ /dev/null\n@@ -1 +0,0 @@\n-* @alice\n"
    );
}

#[test]
fn a_missing_final_newline_is_marked() {
    let diff = line_diff("f", Some(&text("a\n")), Some(&text("a\nb")));
    assert_eq!(
        diff,
        "--- a/f\n+++ b/f\n@@ -1 +1,2 @@\n a\n+b\n\\ No newline at end of file\n"
    );
}

#[test]
fn a_side_over_the_line_cap_is_wholly_removed_and_added() {
    let old: String = (0..=MAX_DIFF_LINES).map(|n| format!("{n}\n")).collect();
    let new = old.replacen("0\n", "zero\n", 1);
    let diff = line_diff("f", Some(&text(&old)), Some(&text(&new)));
    let removed = diff.lines().filter(|line| line.starts_with('-')).count();
    let added = diff.lines().filter(|line| line.starts_with('+')).count();
    // Each count includes its header line.
    assert_eq!(removed, MAX_DIFF_LINES + 2, "every old line is removed");
    assert_eq!(added, MAX_DIFF_LINES + 2, "every new line is added");
    assert!(
        !diff.lines().any(|line| line.starts_with(' ')),
        "no context"
    );
}

#[test]
fn a_side_that_is_not_text_is_one_line() {
    let diff = line_diff("logo.png", Some(&text("a\n")), Some(&FileText::NotText));
    assert_eq!(
        diff,
        "--- a/logo.png\n+++ b/logo.png\n@@ -1 +1 @@\n-a\n+(the file is not UTF-8 text)\n"
    );
}

#[test]
fn a_side_too_large_to_read_is_one_line() {
    let diff = line_diff("big.yaml", Some(&text("a\n")), Some(&FileText::TooLarge));
    assert_eq!(
        diff,
        "--- a/big.yaml\n+++ b/big.yaml\n@@ -1 +1 @@\n-a\n+(the file is too large to show)\n"
    );
    let both = line_diff(
        "big.yaml",
        Some(&FileText::TooLarge),
        Some(&FileText::TooLarge),
    );
    assert!(
        both.contains("-(the file is too large to show)\n"),
        "{both}"
    );
    assert!(
        both.contains("+(the file is too large to show)\n"),
        "{both}"
    );
}

#[tokio::test]
async fn codeowners_files_added_changed_and_removed_are_shown_in_path_order() {
    let repo = repo();
    repo.file(&c(1), "CODEOWNERS", "* @alice\n")
        .file(&c(2), "CODEOWNERS", "* @alice @bob\n")
        .file(&c(2), ".github/CODEOWNERS", "* @carol\n")
        .file(&c(1), "docs/CODEOWNERS", "* @dave\n")
        .remove_file(&c(2), "docs/CODEOWNERS");
    let shown = pending_diff(&repo, &c(1), &c(2), None)
        .await
        .expect("the reads succeed");
    assert!(!shown.truncated);
    let added = shown.text.find("+++ b/.github/CODEOWNERS").expect("added");
    let changed = shown.text.find("--- a/CODEOWNERS").expect("changed");
    let removed = shown.text.find("--- a/docs/CODEOWNERS").expect("removed");
    assert!(added < changed && changed < removed, "{}", shown.text);
    assert!(shown.text.contains("-* @alice\n+* @alice @bob\n"));
    assert!(
        shown
            .text
            .contains("+++ /dev/null\n@@ -1 +0,0 @@\n-* @dave\n")
    );
}

#[tokio::test]
async fn an_unchanged_codeowners_file_is_left_out() {
    let repo = repo();
    repo.file(&c(1), "CODEOWNERS", "* @alice\n")
        .file(&c(1), ".github/CODEOWNERS", "* @carol\n")
        .file(&c(2), ".github/CODEOWNERS", "* @carol @erin\n");
    let shown = pending_diff(&repo, &c(1), &c(2), None)
        .await
        .expect("the reads succeed");
    assert!(shown.text.contains(".github/CODEOWNERS"));
    assert!(!shown.text.contains("--- a/CODEOWNERS"), "{}", shown.text);
    assert!(!shown.text.contains("+++ b/CODEOWNERS"), "{}", shown.text);
}

#[tokio::test]
async fn a_settings_file_under_the_location_is_shown_and_others_are_not() {
    let repo = repo();
    repo.file(&c(1), ".mintswarm/installation.yaml", "a: 1\n")
        .file(&c(2), ".mintswarm/installation.yaml", "a: 2\n")
        .file(&c(2), "src/main.rs", "fn main() {}\n");
    let shown = pending_diff(&repo, &c(1), &c(2), Some(".mintswarm"))
        .await
        .expect("the reads succeed");
    assert!(
        shown
            .text
            .contains("--- a/.mintswarm/installation.yaml\n+++ b/.mintswarm/installation.yaml\n"),
        "{}",
        shown.text
    );
    assert!(shown.text.contains("-a: 1\n+a: 2\n"));
    assert!(!shown.text.contains("src/main.rs"));
}

#[tokio::test]
async fn a_settings_branch_shows_a_codeowners_change_outside_the_location() {
    let repo = repo();
    repo.file(&c(1), ".github/CODEOWNERS", "* @alice\n")
        .file(&c(2), ".github/CODEOWNERS", "* @bob\n")
        .file(&c(1), ".mintswarm/installation.yaml", "a: 1\n")
        .file(&c(2), ".mintswarm/installation.yaml", "a: 2\n");
    let shown = pending_diff(&repo, &c(1), &c(2), Some(".mintswarm"))
        .await
        .expect("the reads succeed");
    assert!(!shown.truncated);
    let owners = shown
        .text
        .find("--- a/.github/CODEOWNERS\n+++ b/.github/CODEOWNERS\n")
        .expect("the CODEOWNERS change is shown");
    let settings = shown
        .text
        .find("--- a/.mintswarm/installation.yaml")
        .expect("the settings change is shown");
    assert!(owners < settings, "path order: {}", shown.text);
    assert!(
        shown.text.contains("-* @alice\n+* @bob\n"),
        "{}",
        shown.text
    );
    assert_eq!(
        shown.text.matches("+++ b/.github/CODEOWNERS").count(),
        1,
        "each path once"
    );
}

#[tokio::test]
async fn a_settings_branch_at_the_root_reads_each_codeowners_path_once() {
    let repo = repo();
    repo.file(&c(1), ".github/CODEOWNERS", "* @alice\n").file(
        &c(2),
        ".github/CODEOWNERS",
        "* @bob\n",
    );
    let shown = pending_diff(&repo, &c(1), &c(2), Some(""))
        .await
        .expect("the reads succeed");
    assert_eq!(shown.text.matches("+++ b/.github/CODEOWNERS").count(), 1);
    let reads = repo
        .calls()
        .iter()
        .filter(|call| call.starts_with("file_text") && call.ends_with(" .github/CODEOWNERS"))
        .count();
    assert_eq!(reads, 2, "one read at each commit");
}

#[tokio::test]
async fn a_file_too_large_to_read_is_shown_as_one_line() {
    let repo = repo();
    repo.file(&c(1), ".mintswarm/big.yaml", "a: 1\n")
        .too_large_file(&c(2), ".mintswarm/big.yaml");
    let shown = pending_diff(&repo, &c(1), &c(2), Some(".mintswarm"))
        .await
        .expect("a file too large to read does not fail the call");
    assert!(
        shown
            .text
            .contains("-a: 1\n+(the file is too large to show)\n"),
        "{}",
        shown.text
    );
    assert!(!shown.truncated);
}

#[tokio::test]
async fn a_listing_too_large_to_read_is_named_in_the_note() {
    let repo = repo();
    repo.file(&c(1), ".github/CODEOWNERS", "* @alice\n")
        .file(&c(2), ".github/CODEOWNERS", "* @bob\n")
        .file(&c(1), ".mintswarm/installation.yaml", "a: 1\n")
        .file(&c(2), ".mintswarm/installation.yaml", "a: 2\n")
        .too_large_dir(".mintswarm");
    let shown = pending_diff(&repo, &c(1), &c(2), Some(".mintswarm"))
        .await
        .expect("a listing too large to read does not fail the call");
    let note = shown.text.lines().next().expect("a note opens the text");
    assert_eq!(
        note,
        "The files under .mintswarm are too many to list, so their changes are not shown."
    );
    assert!(
        shown.text.contains("-* @alice\n+* @bob\n"),
        "{}",
        shown.text
    );
    assert!(!shown.text.contains("installation.yaml"), "{}", shown.text);
    assert!(shown.truncated);
}

#[tokio::test]
async fn a_failing_read_is_unavailable() {
    let repo = repo();
    repo.file(&c(2), "CODEOWNERS", "* @alice\n");
    repo.fail(Some("file_text"));
    let failed = pending_diff(&repo, &c(1), &c(2), None)
        .await
        .expect_err("the read fails");
    assert_eq!(failed.read, "file_text");
    repo.fail(Some("file_list"));
    let failed = pending_diff(&repo, &c(1), &c(2), Some(".mintswarm"))
        .await
        .expect_err("the read fails");
    assert_eq!(failed.read, "file_list");
}

#[tokio::test]
async fn the_file_cap_reads_fifty_paths_and_names_the_rest() {
    let repo = repo();
    let count = MAX_DIFF_FILES + 1;
    for n in 0..count {
        let path = format!(".mintswarm/f{n:02}.yaml");
        repo.file(&c(1), &path, "old\n").file(&c(2), &path, "new\n");
    }
    let shown = pending_diff(&repo, &c(1), &c(2), Some(".mintswarm"))
        .await
        .expect("the reads succeed");
    // `.github/CODEOWNERS` sorts first and is read, unchanged, so one fewer file is shown.
    assert_eq!(shown.text.matches("\n+++ b/").count(), MAX_DIFF_FILES - 1);
    let calls = repo.calls();
    let lists = calls
        .iter()
        .filter(|call| call.starts_with("file_list"))
        .count();
    let texts = calls
        .iter()
        .filter(|call| call.starts_with("file_text"))
        .count();
    assert_eq!(lists, 2);
    assert_eq!(texts, 2 * MAX_DIFF_FILES);
    let note = shown.text.lines().next().expect("a note opens the text");
    assert!(note.starts_with("4 paths were not read"), "{note}");
    assert!(note.contains(".mintswarm/f49.yaml"), "{note}");
    assert!(note.contains(".mintswarm/f50.yaml"), "{note}");
    assert!(note.contains("docs/CODEOWNERS"), "{note}");
    assert!(!note.contains(".mintswarm/f48.yaml"), "{note}");
    assert!(shown.truncated);
    assert_eq!(shown.original_length as usize, shown.text.len());
}

#[tokio::test]
async fn the_byte_stop_reads_nothing_after_64_kib_and_names_what_is_left() {
    let repo = repo();
    let big: String = (0..MAX_DIFF_LINES).map(|n| format!("{n:0>40}\n")).collect();
    assert!(big.len() > BODY_LIMIT);
    repo.file(&c(2), ".mintswarm/a-big.yaml", &big)
        .file(&c(1), ".mintswarm/b.yaml", "old\n")
        .file(&c(2), ".mintswarm/b.yaml", "new\n")
        .file(&c(2), ".mintswarm/c.yaml", "new\n");
    let shown = pending_diff(&repo, &c(1), &c(2), Some(".mintswarm"))
        .await
        .expect("the reads succeed");
    let calls = repo.calls();
    assert!(
        !calls
            .iter()
            .any(|call| call.contains("b.yaml") || call.contains("c.yaml")),
        "{calls:?}"
    );
    let note = shown.text.lines().next().expect("a note opens the text");
    assert!(note.contains(".mintswarm/b.yaml"), "{note}");
    assert!(note.contains(".mintswarm/c.yaml"), "{note}");
    assert!(shown.text.len() <= BODY_LIMIT);
    assert!(shown.truncated);
    assert!(shown.original_length as usize > BODY_LIMIT);
}

#[tokio::test]
async fn one_unread_path_is_named_in_the_singular() {
    let repo = repo();
    // With the three CODEOWNERS paths, 48 settings files make 51 paths, one past the cap.
    for n in 0..MAX_DIFF_FILES - 2 {
        let path = format!(".mintswarm/f{n:02}.yaml");
        repo.file(&c(1), &path, "old\n").file(&c(2), &path, "new\n");
    }
    let shown = pending_diff(&repo, &c(1), &c(2), Some(".mintswarm"))
        .await
        .expect("the reads succeed");
    let note = shown.text.lines().next().expect("a note opens the text");
    assert_eq!(
        note,
        "1 path was not read, so its changes are not shown: docs/CODEOWNERS"
    );
    assert!(shown.truncated);
}
