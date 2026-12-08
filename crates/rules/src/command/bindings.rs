//! The binding list of an approval package: one entry per artefact the approval binds, each its
//! artefact kind, sha256 and artefact number, in a hidden block that starts on the package's third
//! line, directly after its digest line:
//!
//! ```text
//! <!-- mintswarm: bindings
//! plan <sha256> <number>
//! analysis <sha256> <number>
//! decision <sha256> <number>
//! -->
//! ```
//!
//! Each entry is the publish helper's binding line without its URL. [`binding_list`] renders the
//! block and [`bindings`] reads it back; a package without a block reads as an empty list.

use std::fmt;

use mintswarm_domain::artefact::ArtefactKind;

use super::{DIGEST_LEN, PackageRead, package};
use crate::markdown::{is_py_space, py_strip, scan_fences};

/// The line that opens the block.
pub const BINDINGS_OPEN: &str = "<!-- mintswarm: bindings";

/// The line that closes the block.
pub const BINDINGS_CLOSE: &str = "-->";

/// The index of the line the block opens on: the package's third line.
const BLOCK_LINE: usize = 2;

/// One artefact an approval binds.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BindingEntry {
    /// The artefact's kind.
    pub kind: ArtefactKind,
    /// The artefact's canonical sha256, as 64 lowercase hexadecimal characters.
    pub sha256: String,
    /// The artefact's number on the issue.
    pub number: u64,
}

impl BindingEntry {
    /// Whether the approval approves this artefact, rather than citing it as evidence: its kind's
    /// class.
    pub const fn is_approved(&self) -> bool {
        self.kind.is_approvable()
    }
}

/// Why [`bindings`] refuses a package's binding list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BindingsError {
    /// The body is no approval package.
    NotAPackage,
    /// An opener stands outside fenced code somewhere other than the package's third line.
    MisplacedBlock {
        /// The opener's line, counted from 1.
        line: usize,
    },
    /// The package's third line starts with the opener but holds more than the opener, such as
    /// `<!-- mintswarm: bindings -->`.
    MalformedOpener,
    /// The block stands under a second line that is no well-formed digest line.
    NoDigestLine,
    /// The block has no closing line.
    Unclosed,
    /// An entry line does not hold exactly three whitespace-separated fields.
    MalformedEntry {
        /// The entry's line, counted from 1.
        line: usize,
    },
    /// An entry's kind is no artefact kind.
    UnknownKind {
        /// The entry's line, counted from 1.
        line: usize,
    },
    /// An entry's sha256 is not 64 lowercase hexadecimal characters.
    MalformedSha256 {
        /// The entry's line, counted from 1.
        line: usize,
    },
    /// An entry's artefact number is not ASCII digits that fit in a `u64`.
    BadNumber {
        /// The entry's line, counted from 1.
        line: usize,
    },
    /// Two entries have this kind.
    DuplicateKind(ArtefactKind),
    /// A non-empty list holds no entry of the package's own kind.
    NoMainEntry(ArtefactKind),
    /// The main entry's sha256 differs from the digest on the package's second line.
    MainDigestMismatch,
}

impl fmt::Display for BindingsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BindingsError::NotAPackage => f.write_str("the comment is no approval package"),
            BindingsError::MisplacedBlock { line } => write!(
                f,
                "line {line} opens a binding list that does not start on the package's third line"
            ),
            BindingsError::MalformedOpener => f.write_str(
                "the package's third line opens a binding list but holds more than its opener",
            ),
            BindingsError::NoDigestLine => {
                f.write_str("the binding list stands under no well-formed digest line")
            }
            BindingsError::Unclosed => f.write_str("the binding list is not closed"),
            BindingsError::MalformedEntry { line } => write!(
                f,
                "line {line} is no binding entry of a kind, a sha256 and an artefact number"
            ),
            BindingsError::UnknownKind { line } => {
                write!(f, "line {line} names no artefact kind")
            }
            BindingsError::MalformedSha256 { line } => write!(
                f,
                "line {line} holds no sha256 of 64 lowercase hexadecimal characters"
            ),
            BindingsError::BadNumber { line } => {
                write!(f, "line {line} holds no artefact number")
            }
            BindingsError::DuplicateKind(kind) => {
                write!(
                    f,
                    "the binding list has more than one `{}` entry",
                    kind.as_str()
                )
            }
            BindingsError::NoMainEntry(kind) => {
                write!(f, "the binding list has no `{}` entry", kind.as_str())
            }
            BindingsError::MainDigestMismatch => f.write_str(
                "the main entry's sha256 differs from the digest on the package's second line",
            ),
        }
    }
}

impl std::error::Error for BindingsError {}

/// The binding list of `entries` as a package holds it from its third line: the opener, one
/// `<kind> <sha256> <number>` line per entry and the closer, each ending in LF; an empty string
/// for no entries.
pub fn binding_list(entries: &[BindingEntry]) -> String {
    if entries.is_empty() {
        return String::new();
    }
    let mut out = format!("{BINDINGS_OPEN}\n");
    for entry in entries {
        out.push_str(&format!(
            "{} {} {}\n",
            entry.kind.as_str(),
            entry.sha256,
            entry.number
        ));
    }
    out.push_str(BINDINGS_CLOSE);
    out.push('\n');
    out
}

/// The binding list of the approval package `body`, or why it is refused.
///
/// CRLF becomes LF and each line is stripped, as [`package`] reads the package. A package with no
/// opener on its third line has an empty list, whether or not its digest line is well formed, but
/// an opener anywhere else outside fenced code is refused, and so is a third line that starts with
/// the opener and holds more. A block holds entries up to its
/// closer; each entry is a kind of [`ArtefactKind::ALL`], 64 lowercase hexadecimal characters and
/// an artefact number. A non-empty list holds at most one entry per kind, exactly one of the
/// package's own kind, and that entry's sha256 is the one the second line binds.
pub fn bindings(body: &str) -> Result<Vec<BindingEntry>, BindingsError> {
    let read = package(body).ok_or(BindingsError::NotAPackage)?;
    let text = body.replace("\r\n", "\n");
    let lines: Vec<&str> = text.split('\n').collect();
    let opens = |line: &str| py_strip(line).starts_with(BINDINGS_OPEN);
    let at_line_three = lines
        .get(BLOCK_LINE)
        .is_some_and(|line| py_strip(line) == BINDINGS_OPEN);
    if !at_line_three && lines.get(BLOCK_LINE).is_some_and(|line| opens(line)) {
        return Err(BindingsError::MalformedOpener);
    }
    if !at_line_three {
        let misplaced = openers(&lines, BLOCK_LINE, &opens);
        return match misplaced {
            Some(index) => Err(BindingsError::MisplacedBlock { line: index + 1 }),
            None => Ok(Vec::new()),
        };
    }
    let (kind, digest) = match read {
        PackageRead::Current { kind, sha256 } => (kind, sha256),
        PackageRead::NotCurrent(_) => return Err(BindingsError::NoDigestLine),
    };
    let close = (BLOCK_LINE + 1..lines.len())
        .find(|&index| py_strip(lines[index]) == BINDINGS_CLOSE)
        .ok_or(BindingsError::Unclosed)?;
    if let Some(index) = openers(&lines, close + 1, &opens) {
        return Err(BindingsError::MisplacedBlock { line: index + 1 });
    }
    let mut entries: Vec<BindingEntry> = Vec::new();
    for (index, line) in lines.iter().enumerate().take(close).skip(BLOCK_LINE + 1) {
        let entry = entry(py_strip(line), index + 1)?;
        entries.push(entry);
    }
    for (at, entry) in entries.iter().enumerate() {
        if entries[..at].iter().any(|other| other.kind == entry.kind) {
            return Err(BindingsError::DuplicateKind(entry.kind));
        }
    }
    if entries.is_empty() {
        return Ok(entries);
    }
    let main = kind.artefact_kind();
    let entry = entries
        .iter()
        .find(|entry| entry.kind == main)
        .ok_or(BindingsError::NoMainEntry(main))?;
    if entry.sha256 != digest {
        return Err(BindingsError::MainDigestMismatch);
    }
    Ok(entries)
}

/// The index of the first line from `from` on, outside fenced code, that opens a block.
fn openers(lines: &[&str], from: usize, opens: &impl Fn(&str) -> bool) -> Option<usize> {
    scan_fences(lines)
        .outside
        .into_iter()
        .find(|(index, line)| *index >= from && opens(line))
        .map(|(index, _)| index)
}

/// The entry the stripped line `line`, line number `number`, holds.
pub(crate) fn entry(line: &str, number: usize) -> Result<BindingEntry, BindingsError> {
    let fields: Vec<&str> = line.split(is_py_space).filter(|f| !f.is_empty()).collect();
    let [kind, sha256, artefact] = fields.as_slice() else {
        return Err(BindingsError::MalformedEntry { line: number });
    };
    let kind = ArtefactKind::ALL
        .into_iter()
        .find(|known| known.as_str() == *kind)
        .ok_or(BindingsError::UnknownKind { line: number })?;
    let hex = sha256.len() == DIGEST_LEN
        && sha256
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c));
    if !hex {
        return Err(BindingsError::MalformedSha256 { line: number });
    }
    let number_ok = !artefact.is_empty() && artefact.bytes().all(|c| c.is_ascii_digit());
    let artefact = number_ok
        .then(|| artefact.parse::<u64>().ok())
        .flatten()
        .ok_or(BindingsError::BadNumber { line: number })?;
    Ok(BindingEntry {
        kind,
        sha256: (*sha256).to_owned(),
        number: artefact,
    })
}
