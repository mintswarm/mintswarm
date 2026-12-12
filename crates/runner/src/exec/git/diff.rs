//! `diff` between two commits' trees, with the landing floor's options, and the landing floor's
//! `--unified=0` hunks of each changed path.

use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;

use mintswarm_domain::ids::RevId;
use mintswarm_domain::vcs::{ChangeKind, ChangeSet, DiffOpts, FileChange, RepoPath};
use mintswarm_rules::landing_floor::Hunk;

use super::read::{id_text, path_args, resolve};
use super::{GitError, GitStore};

/// The landing floor's diff options (`landing/floor.py` `DIFF_OPTIONS`), exactly.
pub const DIFF_OPTIONS: [&str; 8] = [
    "--no-renames",
    "-z",
    "--ignore-submodules=none",
    "--diff-algorithm=myers",
    "--no-ext-diff",
    "--no-textconv",
    "--no-relative",
    "--no-color",
];

/// What the store's config could otherwise change in any form of the output (`msw-vcs`).
pub const PINNED_OPTIONS: [&str; 3] = ["--full-index", "--no-abbrev", "-O/dev/null"];

/// The same for the patch only (`msw-vcs`).
pub const PATCH_OPTIONS: [&str; 7] = [
    "--patch",
    "--src-prefix=a/",
    "--dst-prefix=b/",
    "--unified=3",
    "--inter-hunk-context=0",
    "--indent-heuristic",
    "--submodule=short",
];

/// The landing floor's patch options: the hunks without context, so each hunk is exactly the
/// lines it changes ([`Hunk`]).
pub const HUNK_OPTIONS: [&str; 7] = [
    "--patch",
    "--src-prefix=a/",
    "--dst-prefix=b/",
    "--unified=0",
    "--inter-hunk-context=0",
    "--indent-heuristic",
    "--submodule=short",
];

/// The changes from `base`'s tree to `head`'s, limited to `paths` unless it is empty.
pub(super) fn diff(
    store: &GitStore,
    base: &RevId,
    head: &RevId,
    opts: &DiffOpts,
    paths: &[RepoPath],
) -> Result<ChangeSet, GitError> {
    let base = resolve(store, store.checked_id(base)?)?.0;
    let head = resolve(store, store.checked_id(head)?)?.0;
    let paths = path_args(paths, "diff")?;
    let run = |form: &[&str], options: &[&str]| {
        let args = std::iter::once("diff")
            .chain(form.iter().copied())
            .chain(options.iter().copied())
            .chain(PINNED_OPTIONS)
            .chain([base.as_str(), head.as_str(), "--"])
            .map(OsStr::new)
            .chain(paths.iter().copied());
        store.git(args)
    };

    let raw = run(&["--raw", "--no-abbrev"], &DIFF_OPTIONS)?;
    let mut files = raw_changes(store, "diff", &z_records(&raw).collect::<Vec<_>>())?;
    if !opts.raw {
        for file in &mut files {
            file.old_mode = None;
            file.new_mode = None;
            file.old_blob = None;
            file.new_blob = None;
        }
    }
    if opts.numstat {
        let mut lines = numstat(&run(&["--numstat"], &DIFF_OPTIONS)?)?;
        let paths: BTreeSet<&RepoPath> = files.iter().map(|file| &file.path).collect();
        if !lines.keys().eq(paths.iter().copied()) {
            return Err(parse("--numstat and --raw disagree on the changed paths"));
        }
        for file in &mut files {
            file.lines = lines.remove(&file.path).flatten();
        }
    }
    if opts.added {
        let out = run(&["--name-only", "--diff-filter=A"], &DIFF_OPTIONS)?;
        let named: BTreeSet<RepoPath> = z_records(&out)
            .map(|path| RepoPath(path.to_vec()))
            .collect();
        let added: BTreeSet<RepoPath> = files
            .iter()
            .filter(|file| file.kind == ChangeKind::Added)
            .map(|file| file.path.clone())
            .collect();
        if named != added {
            return Err(parse(
                "--diff-filter=A and --raw disagree on the added paths",
            ));
        }
    }
    let patch = if opts.patch {
        let options: Vec<&str> = DIFF_OPTIONS
            .into_iter()
            .filter(|option| *option != "-z")
            .collect();
        Some(run(&PATCH_OPTIONS, &options)?)
    } else {
        None
    };
    Ok(ChangeSet { files, patch })
}

fn parse(detail: &str) -> GitError {
    parse_in("diff", detail)
}

fn parse_in(command: &str, detail: &str) -> GitError {
    GitError::Parse {
        command: command.to_owned(),
        detail: detail.to_owned(),
    }
}

/// The NUL-terminated records of `-z` output.
pub(super) fn z_records(out: &[u8]) -> impl Iterator<Item = &[u8]> {
    let out = out.strip_suffix(b"\0").unwrap_or(out);
    out.split(|&byte| byte == 0).filter(|_| !out.is_empty())
}

/// The changes the `--raw -z` records of `command` list: a header record then a path record for
/// each, with the modes and blob ids always set where a side exists.
pub(super) fn raw_changes(
    store: &GitStore,
    command: &str,
    records: &[&[u8]],
) -> Result<Vec<FileChange>, GitError> {
    if !records.len().is_multiple_of(2) {
        return Err(parse_in(command, "a --raw header without a path"));
    }
    records
        .chunks(2)
        .map(|pair| {
            let (header, path) = (pair[0], pair[1]);
            let bad = || {
                parse_in(
                    command,
                    &format!("--raw header {:?}", String::from_utf8_lossy(header)),
                )
            };
            let fields: Vec<&[u8]> = header
                .strip_prefix(b":")
                .ok_or_else(bad)?
                .split(|&byte| byte == b' ')
                .collect();
            let [old_mode, new_mode, old_blob, new_blob, status] = fields.as_slice() else {
                return Err(bad());
            };
            let mode = |field: &[u8]| {
                std::str::from_utf8(field)
                    .ok()
                    .filter(|text| text.len() == 6)
                    .and_then(|text| u32::from_str_radix(text, 8).ok())
                    .ok_or_else(bad)
            };
            let kind = match *status {
                b"A" => ChangeKind::Added,
                b"M" => ChangeKind::Modified,
                b"D" => ChangeKind::Deleted,
                b"T" => ChangeKind::TypeChanged,
                _ => return Err(bad()),
            };
            if path.is_empty() {
                return Err(bad());
            }
            let present = |mode: u32| (mode != 0).then_some(mode);
            let blob = |field: &[u8]| {
                if field.len() == store.id_len && field.iter().all(|&byte| byte == b'0') {
                    Ok(None)
                } else {
                    id_text(store, field, command).map(|id| Some(RevId(id)))
                }
            };
            Ok(FileChange {
                path: RepoPath(path.to_vec()),
                old_path: None,
                kind,
                old_mode: present(mode(old_mode)?),
                new_mode: present(mode(new_mode)?),
                old_blob: blob(old_blob)?,
                new_blob: blob(new_blob)?,
                lines: None,
            })
        })
        .collect()
}

/// `--numstat -z` records by path: the added and deleted lines, `None` for a binary file.
fn numstat(out: &[u8]) -> Result<BTreeMap<RepoPath, Option<(u64, u64)>>, GitError> {
    let mut lines = BTreeMap::new();
    for record in z_records(out) {
        let bad = || {
            parse(&format!(
                "--numstat record {:?}",
                String::from_utf8_lossy(record)
            ))
        };
        let mut parts = record.splitn(3, |&byte| byte == b'\t');
        let (Some(added), Some(deleted), Some(path)) = (parts.next(), parts.next(), parts.next())
        else {
            return Err(bad());
        };
        if path.is_empty() {
            return Err(bad());
        }
        let count = |field: &[u8]| {
            std::str::from_utf8(field)
                .ok()
                .filter(|text| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit()))
                .and_then(|text| text.parse::<u64>().ok())
        };
        let counts = match (added, deleted) {
            (b"-", b"-") => None,
            _ => Some((
                count(added).ok_or_else(bad)?,
                count(deleted).ok_or_else(bad)?,
            )),
        };
        if lines.insert(RepoPath(path.to_vec()), counts).is_some() {
            return Err(bad());
        }
    }
    Ok(lines)
}

/// The hunks of each of `changes`, the `--raw` changes from `from`'s tree to `to`'s in their
/// order, with numstat's counts: one `git diff` with [`DIFF_OPTIONS`] without `-z`,
/// [`PINNED_OPTIONS`] and [`HUNK_OPTIONS`], whose `diff --git` blocks are mapped to the changes in
/// order ([`map_blocks`]). An entry that numstat does not measure gets `None`.
pub(super) fn hunks(
    store: &GitStore,
    from: &RevId,
    to: &RevId,
    changes: &[FileChange],
) -> Result<Vec<Option<Vec<Hunk>>>, GitError> {
    let from = resolve(store, store.checked_id(from)?)?.0;
    let to = resolve(store, store.checked_id(to)?)?.0;
    let args = std::iter::once("diff")
        .chain(DIFF_OPTIONS.into_iter().filter(|option| *option != "-z"))
        .chain(PINNED_OPTIONS)
        .chain(HUNK_OPTIONS)
        .chain([from.as_str(), to.as_str(), "--"]);
    let out = store.git(args)?;
    let zero = "0".repeat(store.id_len);
    map_blocks(changes, parse_patch(&out)?, &zero)
}

/// One `diff --git` block of a patch: the ids of its `index` line, when it has one, and its
/// hunks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Block {
    /// The old and the new id of the `index <old>..<new>` line.
    pub index: Option<(Vec<u8>, Vec<u8>)>,
    /// The hunks, in order.
    pub hunks: Vec<Hunk>,
}

/// The header lines a block may have before its first hunk, besides `index`.
const HEADER_LINES: [&[u8]; 7] = [
    b"old mode ",
    b"new mode ",
    b"deleted file mode ",
    b"new file mode ",
    b"--- ",
    b"+++ ",
    b"Binary files ",
];

/// The blocks of a `--unified=0` patch. Each hunk header is followed by exactly the `-` and `+`
/// lines its counts name, with `\ No newline at end of file` lines skipped, so a content line
/// that looks like a header is never read as one; anything else is [`GitError::Parse`].
pub(super) fn parse_patch(out: &[u8]) -> Result<Vec<Block>, GitError> {
    let bad = |detail: &str, line: &[u8]| {
        parse_in(
            "diff",
            &format!("{detail}: {:?}", String::from_utf8_lossy(line)),
        )
    };
    let body = out.strip_suffix(b"\n").unwrap_or(out);
    let lines: Vec<&[u8]> = if body.is_empty() {
        Vec::new()
    } else {
        body.split(|&byte| byte == b'\n').collect()
    };
    let mut blocks: Vec<Block> = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        i += 1;
        if line.starts_with(b"diff --git ") {
            blocks.push(Block {
                index: None,
                hunks: Vec::new(),
            });
            continue;
        }
        let Some(block) = blocks.last_mut() else {
            return Err(bad("a line before the first diff --git line", line));
        };
        if line.starts_with(b"@@ ") {
            let hunk = hunk_header(line).ok_or_else(|| bad("a hunk header", line))?;
            let (mut deleted, mut added) = (hunk.old_lines, hunk.new_lines);
            while deleted > 0 || added > 0 {
                let Some(&content) = lines.get(i) else {
                    return Err(bad("a hunk that ends early", line));
                };
                i += 1;
                match content.first() {
                    Some(b'\\') => {}
                    Some(b'-') if deleted > 0 => deleted -= 1,
                    Some(b'+') if added > 0 => added -= 1,
                    _ => return Err(bad("a line that does not fit its hunk", content)),
                }
            }
            while lines.get(i).is_some_and(|next| next.starts_with(b"\\")) {
                i += 1;
            }
            block.hunks.push(hunk);
        } else if !block.hunks.is_empty() {
            return Err(bad("a line after a hunk", line));
        } else if let Some(rest) = line.strip_prefix(b"index ") {
            if block.index.is_some() {
                return Err(bad("a second index line", line));
            }
            let ids = rest.split(|&byte| byte == b' ').next().unwrap_or(rest);
            let dots = ids
                .windows(2)
                .position(|pair| pair == b"..")
                .ok_or_else(|| bad("an index line", line))?;
            block.index = Some((ids[..dots].to_vec(), ids[dots + 2..].to_vec()));
        } else if !HEADER_LINES.iter().any(|prefix| line.starts_with(prefix)) {
            return Err(bad("an unknown header line", line));
        }
    }
    Ok(blocks)
}

/// The hunk a header `@@ -a[,b] +c[,d] @@` names, optionally followed by a space and a section
/// heading, which is ignored; an omitted count is 1.
fn hunk_header(line: &[u8]) -> Option<Hunk> {
    let rest = line.strip_prefix(b"@@ -")?;
    let space = rest.iter().position(|&byte| byte == b' ')?;
    let (old, rest) = (&rest[..space], &rest[space + 1..]);
    let rest = rest.strip_prefix(b"+")?;
    let space = rest.iter().position(|&byte| byte == b' ')?;
    let (new, rest) = (&rest[..space], &rest[space + 1..]);
    let rest = rest.strip_prefix(b"@@")?;
    if !(rest.is_empty() || rest.starts_with(b" ")) {
        return None;
    }
    let number = |field: &[u8]| {
        (!field.is_empty() && field.iter().all(u8::is_ascii_digit))
            .then(|| std::str::from_utf8(field).ok()?.parse::<u64>().ok())
            .flatten()
    };
    let range = |field: &[u8]| match field.iter().position(|&byte| byte == b',') {
        Some(comma) => Some((number(&field[..comma])?, number(&field[comma + 1..])?)),
        None => Some((number(field)?, 1)),
    };
    let (old_start, old_lines) = range(old)?;
    let (new_start, new_lines) = range(new)?;
    Some(Hunk {
        old_start,
        old_lines,
        new_start,
        new_lines,
    })
}

/// The hunks of each change, from the patch's blocks in order: a type change takes two blocks, a
/// deletion of the old side then an addition of the new, and any other change one. Each block's
/// `index` ids must be the change's blobs, `zero` for an absent side (a type change's first block
/// gives the old id, its second the new one), or, for a block without an `index` line, the two
/// blobs must be equal, as for a mode-only change, so no path in a header is ever parsed. A
/// change numstat measures gets its blocks' hunks, a type change's two merged into one spanning
/// both blobs whole; any other gets `None`. Blocks left over, or too few, are
/// [`GitError::Parse`].
pub(super) fn map_blocks(
    changes: &[FileChange],
    blocks: Vec<Block>,
    zero: &str,
) -> Result<Vec<Option<Vec<Hunk>>>, GitError> {
    let mut blocks = blocks.into_iter();
    let mut out = Vec::with_capacity(changes.len());
    for change in changes {
        let shown = String::from_utf8_lossy(&change.path.0).into_owned();
        let bad = |detail: &str| parse_in("diff", &format!("{detail} for {shown:?}"));
        let old = change
            .old_blob
            .as_ref()
            .map_or(zero, |blob| blob.0.as_str());
        let new = change
            .new_blob
            .as_ref()
            .map_or(zero, |blob| blob.0.as_str());
        let matches = |block: &Block, want_old: &str, want_new: &str| match &block.index {
            Some((got_old, got_new)) => {
                got_old.as_slice() == want_old.as_bytes()
                    && got_new.as_slice() == want_new.as_bytes()
            }
            None => want_old == want_new,
        };
        let hunks = if change.kind == ChangeKind::TypeChanged {
            let (Some(first), Some(second)) = (blocks.next(), blocks.next()) else {
                return Err(bad("the patch has fewer blocks than the type change needs"));
            };
            if first.index.is_none()
                || second.index.is_none()
                || !matches(&first, old, zero)
                || !matches(&second, zero, new)
            {
                return Err(bad(
                    "the patch's index lines are not the type change's blobs",
                ));
            }
            match (first.hunks.as_slice(), second.hunks.as_slice()) {
                ([deleted], [added]) => vec![Hunk {
                    old_start: deleted.old_start,
                    old_lines: deleted.old_lines,
                    new_start: added.new_start,
                    new_lines: added.new_lines,
                }],
                ([], []) => Vec::new(),
                ([one], []) | ([], [one]) => vec![*one],
                _ => {
                    return Err(bad(
                        "a type change whose blocks hold more than one hunk each",
                    ));
                }
            }
        } else {
            let Some(block) = blocks.next() else {
                return Err(bad("the patch has no block"));
            };
            if !matches(&block, old, new) {
                return Err(bad("the patch's index line is not the change's blobs"));
            }
            block.hunks
        };
        out.push(change.lines.is_some().then_some(hunks));
    }
    if blocks.next().is_some() {
        return Err(parse_in(
            "diff",
            "the patch has more blocks than --raw has changes",
        ));
    }
    Ok(out)
}
