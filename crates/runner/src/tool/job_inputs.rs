//! `mintswarm-runner tool job-inputs RECORD...`: hands upstream stages' saved documents to a new
//! job from their result records.
//!
//! Run at the root of the new job's worktree, it copies the one document each RECORD lists into
//! `.mintswarm/job/inputs/artefacts/`, with the record beside it, all or none. Each RECORD is a
//! `<name>.result.json` a saver wrote, read as a [`StageOutcome`]; a relative RECORD is taken
//! against the working directory. The document is found by the path its one output records: an
//! absolute path is used as it is, and a relative one, as ship and address record, is taken
//! against the upstream worktree root, the nearest ancestor of the record that holds
//! `.mintswarm/job`. The document's bytes must have the sha256 the record holds. The document
//! keeps its file name, and the record is written beside it under the name
//! [`save_output::record_path`] gives that file name, byte for byte as read, whatever the record
//! file was called.
//!
//! Every record and document is read and checked before anything is written. The refusals,
//! exit 1, are a record that does not list exactly one output, a relative recorded path with no
//! upstream root, bytes that do not match the recorded sha256, two files with one target name,
//! and a target named `parent` or `rounds`. Exit 2 is usage, a working directory without
//! `.mintswarm/job`, a record or document that cannot be read or does not decode, and a write
//! that fails. Neither writes anything: every file is staged beside its target first and then
//! renamed into place. A file of the same name from an earlier run is kept as a hard link until
//! every rename has succeeded, so a rename that fails puts the earlier files back and removes the
//! new ones that replaced nothing. A file of the same name is replaced only by a run that
//! succeeds; nothing else is removed. Should putting a file back fail too, its earlier copy is
//! kept beside it, and stderr names the target that holds the new bytes and where that copy is.
//!
//! The tool writes only the named files directly under `inputs/artefacts/`. It never writes under
//! `inputs/parent/`, `inputs/rounds/` or `inputs/artefacts/parent/`, nor `issue.md` or
//! `ancestors.md`, which keep their own steps. It has no Python counterpart and is checked by
//! `rust-test`.

use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use mintswarm_domain::work::StageOutcome;
use mintswarm_rules::binding::digest;
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::io_phrase;

use super::atomic_write;
use super::save_output::{normalised, record_path};

/// The usage line printed for operands the tool does not accept.
pub const USAGE: &str = "usage: mintswarm-runner tool job-inputs RECORD...";

/// A job's directory, relative to its worktree root.
const JOB: &str = ".mintswarm/job";

/// Where the tool writes, relative to the working directory.
const ARTEFACTS: &str = ".mintswarm/job/inputs/artefacts";

/// Target names the tool refuses, so that it never writes over the directories other steps own.
const RESERVED: &[&str] = &["parent", "rounds"];

/// One record's hand-over, checked and ready to write.
struct HandOver {
    document: (OsString, Vec<u8>),
    record: (OsString, Vec<u8>),
}

/// The RECORD operands, or `None` for none or one that looks like an option.
fn parse_operands(operands: &[OsString]) -> Option<&[OsString]> {
    if operands.is_empty()
        || operands
            .iter()
            .any(|operand| operand.as_encoded_bytes().starts_with(b"--"))
    {
        return None;
    }
    Some(operands)
}

/// Where the record `operand` is: taken against `cwd` when relative, and normalised.
fn record_location(cwd: &Path, operand: &OsStr) -> PathBuf {
    normalised(&cwd.join(operand))
}

/// The upstream worktree root of the record at `record`: its nearest ancestor holding
/// `.mintswarm/job`.
fn upstream_root(record: &Path) -> Option<&Path> {
    record
        .ancestors()
        .skip(1)
        .find(|dir| dir.join(JOB).is_dir())
}

/// Where the document `recorded` names is: an absolute path as it is, a relative one against the
/// upstream worktree root of the record at `record`, or `None` when it has none.
fn document_location(record: &Path, recorded: &str) -> Option<PathBuf> {
    let recorded = Path::new(recorded);
    if recorded.is_absolute() {
        return Some(normalised(recorded));
    }
    upstream_root(record).map(|root| normalised(&root.join(recorded)))
}

/// The target names of the document at `document` and its record, or why they are refused.
fn target_names(document: &Path) -> Result<(OsString, OsString), String> {
    let shown = document.to_string_lossy();
    let name = document
        .file_name()
        .ok_or_else(|| format!("{shown} names no file"))?;
    let record = record_path(Path::new(name))
        .ok_or_else(|| format!("{shown} names no file"))?
        .into_os_string();
    for target in [name, record.as_os_str()] {
        if RESERVED.iter().any(|reserved| target == *reserved) {
            return Err(format!(
                "{} is a reserved name in {ARTEFACTS}",
                target.to_string_lossy()
            ));
        }
    }
    Ok((name.to_os_string(), record))
}

/// The bytes of the file at `path`, or why they cannot be had, in [`io_phrase`]'s words.
fn read_bytes(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|error| {
        format!(
            "cannot read {}: {}",
            path.to_string_lossy(),
            io_phrase::read_phrase(error.kind())
        )
    })
}

/// What the check phase found for one record: its hand-over, a refusal (exit 1), or input it
/// cannot use (exit 2).
enum Checked {
    Ready(HandOver),
    Refused(String),
}

/// Reads and checks the record `operand`.
fn check_record(cwd: &Path, operand: &OsStr) -> Result<Checked, String> {
    let record = record_location(cwd, operand);
    let shown = operand.to_string_lossy();
    let record_bytes = read_bytes(&record)?;
    let text = std::str::from_utf8(&record_bytes)
        .map_err(|_| format!("cannot read {shown}: {}", io_phrase::NOT_UTF8))?;
    let outcome: StageOutcome =
        serde_json::from_str(text).map_err(|_| format!("{shown} is not a result record"))?;
    let [output] = outcome.outputs.as_slice() else {
        return Ok(Checked::Refused(format!(
            "{shown} lists {} outputs, not one",
            outcome.outputs.len()
        )));
    };
    let Some(document) = document_location(&record, &output.path) else {
        return Ok(Checked::Refused(format!(
            "{shown}: no ancestor of the record holds {JOB} to resolve {}",
            output.path
        )));
    };
    let (name, record_name) = match target_names(&document) {
        Ok(names) => names,
        Err(why) => return Ok(Checked::Refused(format!("{shown}: {why}"))),
    };
    let bytes = read_bytes(&document)?;
    if digest(&bytes) != output.sha256 {
        return Ok(Checked::Refused(format!(
            "{} does not match the sha256 {shown} records",
            document.to_string_lossy()
        )));
    }
    Ok(Checked::Ready(HandOver {
        document: (name, bytes),
        record: (record_name, record_bytes),
    }))
}

/// A hard link to the file a target held before it was replaced, named `.<name>.backup.` and a
/// random suffix beside it. Dropping it removes the link and leaves the target as it is.
fn back_up(path: &Path) -> std::io::Result<Option<tempfile::NamedTempFile<()>>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {}
        _ => return Ok(None),
    }
    let (Some(name), Some(dir)) = (path.file_name(), path.parent()) else {
        return Ok(None);
    };
    let mut prefix = OsString::from(".");
    prefix.push(name);
    prefix.push(".backup.");
    tempfile::Builder::new()
        .prefix(&prefix)
        .make_in(dir, |link| fs::hard_link(path, link))
        .map(Some)
}

/// Writes every `(path, bytes)` all or none: each staged beside its path first, then renamed into
/// place. A file a target held is kept as a hard link until every rename has succeeded; when a
/// rename fails, the targets already replaced get their earlier files back and those that held
/// none are removed.
///
/// On an error it gives the error and one line for each target it could not put back: which
/// target holds the new bytes, and where its earlier file was kept.
fn write_all(writes: &[(PathBuf, &[u8])]) -> Result<(), (std::io::Error, Vec<String>)> {
    // a staged temporary or a backup is removed when it is dropped, so an early return leaves
    // none behind
    let staged = writes
        .iter()
        .map(|(path, bytes)| atomic_write::stage(path, bytes))
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(|error| (error, Vec::new()))?;
    let backups = writes
        .iter()
        .map(|(path, _)| back_up(path))
        .collect::<std::io::Result<Vec<_>>>()
        .map_err(|error| (error, Vec::new()))?;
    let mut done = Vec::with_capacity(writes.len());
    for (((path, _), staged), backup) in writes.iter().zip(staged).zip(backups) {
        if let Err(error) = staged.persist() {
            let unrestored = done
                .into_iter()
                .rev()
                .filter_map(|(placed, backup)| restore(placed, backup))
                .collect();
            return Err((error, unrestored));
        }
        done.push((path.as_path(), backup));
    }
    Ok(())
}

/// Puts back the file `placed` held before this run, or removes `placed` when it held none. When
/// that fails, the backup is kept and the line saying so is given.
fn restore(placed: &Path, backup: Option<tempfile::NamedTempFile<()>>) -> Option<String> {
    let shown = placed.to_string_lossy();
    match backup {
        Some(backup) => {
            let failed = backup.persist(placed).err()?;
            Some(match failed.file.into_temp_path().keep() {
                Ok(kept) => format!(
                    "{shown} holds the new bytes; its earlier copy is kept at {}",
                    kept.to_string_lossy()
                ),
                Err(_) => format!("{shown} holds the new bytes; its earlier copy is lost"),
            })
        }
        None => fs::remove_file(placed)
            .err()
            .map(|_| format!("{shown} holds the new bytes and held nothing before; remove it")),
    }
}

/// Runs the tool on its operands, the arguments after `tool job-inputs` exactly as given, in the
/// working directory `cwd`, writing what it reports to `stdout` and `stderr`. Failures to write
/// either are ignored.
pub fn run(
    operands: &[OsString],
    cwd: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    let Some(records) = parse_operands(operands) else {
        return unusable(stderr, USAGE);
    };
    if !cwd.join(JOB).is_dir() {
        return unusable(
            stderr,
            &format!("job-inputs: the working directory holds no {JOB}"),
        );
    }

    let mut ready = Vec::with_capacity(records.len());
    let mut refused = Vec::new();
    for operand in records {
        match check_record(cwd, operand) {
            Ok(Checked::Ready(hand_over)) => ready.push(hand_over),
            Ok(Checked::Refused(why)) => refused.push(why),
            Err(why) => return unusable(stderr, &format!("job-inputs: {why}")),
        }
    }
    let mut names = BTreeSet::new();
    for hand_over in &ready {
        for (name, _) in [&hand_over.document, &hand_over.record] {
            if !names.insert(name.clone()) {
                refused.push(format!("two records name {}", name.to_string_lossy()));
            }
        }
    }
    if !refused.is_empty() {
        for why in &refused {
            let _ = writeln!(stderr, "job-inputs: {why}");
        }
        return Ok(Verdict::Hit);
    }

    let artefacts = cwd.join(ARTEFACTS);
    let writes: Vec<(PathBuf, &[u8])> = ready
        .iter()
        .flat_map(|hand_over| [&hand_over.document, &hand_over.record])
        .map(|(name, bytes)| (artefacts.join(name), bytes.as_slice()))
        .collect();
    if let Err((error, unrestored)) = write_all(&writes) {
        for line in &unrestored {
            let _ = writeln!(stderr, "job-inputs: {line}");
        }
        return unusable(
            stderr,
            &format!(
                "job-inputs: cannot write {ARTEFACTS}: {}",
                io_phrase::write_phrase(error.kind())
            ),
        );
    }
    for hand_over in &ready {
        let _ = writeln!(
            stdout,
            "laid out {ARTEFACTS}/{} and {}",
            hand_over.document.0.to_string_lossy(),
            hand_over.record.0.to_string_lossy()
        );
    }
    Ok(Verdict::Clean)
}

/// Reports `message` on `stderr` and gives it as the run's [`Unusable`] outcome.
fn unusable(stderr: &mut impl Write, message: &str) -> Outcome {
    let _ = writeln!(stderr, "{message}");
    Err(Unusable::new(message))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A target `a.md` that held `old` and now holds `new`, with its backup, in a directory made
    /// read-only so that neither a restore nor a removal can succeed there.
    fn unrestorable(dir: &Path) -> (PathBuf, tempfile::NamedTempFile<()>) {
        use std::os::unix::fs::PermissionsExt;
        let placed = dir.join("a.md");
        fs::write(&placed, "old\n").expect("the earlier file");
        let backup = back_up(&placed)
            .expect("the backup is made")
            .expect("a file is backed up");
        atomic_write::write(&placed, b"new\n").expect("the new bytes are placed");
        fs::set_permissions(dir, fs::Permissions::from_mode(0o555)).expect("read-only");
        (placed, backup)
    }

    /// Makes `dir` writable again, so the temporary directory can be removed.
    fn writable(dir: &Path) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o755)).expect("writable");
    }

    #[test]
    fn a_restore_that_fails_keeps_the_backup_and_says_where() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let sub = dir.path().join("artefacts");
        fs::create_dir(&sub).expect("a directory");
        let (placed, backup) = unrestorable(&sub);
        let kept = backup.path().to_owned();
        let line = restore(&placed, Some(backup));
        writable(&sub);
        let line = line.expect("the failed restore is reported");
        assert!(line.contains("holds the new bytes"), "{line}");
        assert!(line.contains(&*kept.to_string_lossy()), "{line}");
        assert_eq!(
            fs::read_to_string(&kept).expect("the backup is kept"),
            "old\n"
        );
        assert_eq!(fs::read_to_string(&placed).expect("the target"), "new\n");
    }

    #[test]
    fn a_removal_that_fails_is_reported() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let sub = dir.path().join("artefacts");
        fs::create_dir(&sub).expect("a directory");
        let (placed, backup) = unrestorable(&sub);
        drop(backup);
        let line = restore(&placed, None);
        writable(&sub);
        assert!(
            line.expect("the failed removal is reported")
                .contains("held nothing before")
        );
    }

    #[test]
    fn a_restore_puts_the_earlier_file_back() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let placed = dir.path().join("a.md");
        fs::write(&placed, "old\n").expect("the earlier file");
        let backup = back_up(&placed).expect("the backup is made");
        atomic_write::write(&placed, b"new\n").expect("the new bytes are placed");
        assert_eq!(restore(&placed, backup), None);
        assert_eq!(fs::read_to_string(&placed).expect("the target"), "old\n");
        assert_eq!(fs::read_dir(dir.path()).expect("the directory").count(), 1);
    }

    #[test]
    fn operands_are_one_or_more_records() {
        let parse = |operands: &[&str]| {
            let operands: Vec<OsString> = operands.iter().map(OsString::from).collect();
            parse_operands(&operands).map(<[OsString]>::len)
        };
        assert_eq!(parse(&[]), None);
        assert_eq!(parse(&["--help"]), None);
        assert_eq!(parse(&["a.result.json", "--"]), None);
        assert_eq!(parse(&["a.result.json"]), Some(1));
        assert_eq!(parse(&["a.result.json", "/b/b.result.json"]), Some(2));
    }

    #[test]
    fn an_absolute_record_is_used_as_it_is() {
        let cwd = Path::new("/work/job");
        assert_eq!(
            record_location(
                cwd,
                OsStr::new("/up/.mintswarm/job/outputs/plan.result.json")
            ),
            PathBuf::from("/up/.mintswarm/job/outputs/plan.result.json")
        );
    }

    #[test]
    fn a_relative_record_is_taken_against_the_working_directory() {
        let cwd = Path::new("/work/job");
        assert_eq!(
            record_location(cwd, OsStr::new("./up//plan.result.json")),
            PathBuf::from("/work/job/up/plan.result.json")
        );
    }

    #[test]
    fn an_absolute_recorded_path_is_used_as_it_is() {
        assert_eq!(
            document_location(
                Path::new("/nowhere/plan.result.json"),
                "/up/outputs/plan.md"
            ),
            Some(PathBuf::from("/up/outputs/plan.md"))
        );
    }

    #[test]
    fn a_relative_recorded_path_is_taken_against_the_upstream_root() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let root = dir.path().join("upstream");
        fs::create_dir_all(root.join(".mintswarm/job/outputs")).expect("a job directory");
        let record = root.join(".mintswarm/job/outputs/handoff.result.json");
        assert_eq!(upstream_root(&record), Some(root.as_path()));
        assert_eq!(
            document_location(&record, ".mintswarm/job/outputs/handoff.md"),
            Some(root.join(".mintswarm/job/outputs/handoff.md"))
        );
    }

    #[test]
    fn a_relative_recorded_path_without_an_upstream_root_is_unresolved() {
        let dir = tempfile::tempdir().expect("a temporary directory");
        let record = dir.path().join("loose/handoff.result.json");
        assert_eq!(
            document_location(&record, ".mintswarm/job/outputs/handoff.md"),
            None
        );
    }

    #[test]
    fn the_record_is_named_after_its_document() {
        assert_eq!(
            target_names(Path::new("/up/outputs/review.md")),
            Ok((
                OsString::from("review.md"),
                OsString::from("review.result.json")
            ))
        );
    }

    #[test]
    fn reserved_and_nameless_targets_are_refused() {
        for document in ["/up/parent", "/up/rounds", "/"] {
            assert!(target_names(Path::new(document)).is_err(), "{document}");
        }
        assert!(target_names(Path::new("/up/parent.md")).is_ok());
    }
}
