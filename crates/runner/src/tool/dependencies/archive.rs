//! The bounded in-memory reader for crate and npm tarballs, the security core of prefetch.
//!
//! [`Archive::open`] checks the archive's digest against the lockfile's `checksum` (SHA-256) or
//! `integrity` (sha512) before anything else, gunzips one gzip stream into memory under
//! [`Limits::total`], and walks the tar members under the strict rules of `members.rs`.
//!
//! What is screened must be what is installed, so the reader accepts only an archive that pnpm
//! (for an npm package) and Cargo (for a crate) read as it does, and refuses one that can be read
//! in more than one way, even where the installer's own reading is known. The rules were compared
//! with pnpm 10.12.1 and with Cargo 1.99 and 1.87. Any of these fails the archive as a whole:
//!
//! - data after the gzip stream or after the tar end, or no tar end;
//! - an absolute member, or a `..` or empty component;
//! - a `.` component at the start of a name, or at the end of a file's name;
//! - a backslash;
//! - a link, or anything other than a regular file or a directory;
//! - two paths equal once case and Unicode normalisation are ignored, except a repeated directory
//!   spelled the same and a repeated file with the same path and the same bytes;
//! - more than [`Limits::count`] members;
//! - a member outside the single top directory;
//! - anything two readers could take differently, each kind an [`Ambiguity`].
//!
//! The lookups ([`Archive::has`], [`Archive::rust_under`]) refuse a looked-up path that matches a
//! member only when case is ignored, and [`Archive::read`] refuses a member over
//! [`Limits::member`]. Any other `.` component is dropped from a member's path, as both installers
//! drop it, so a member is known by its path without one. Files are served as slices of the one
//! decompressed buffer. Nothing is written to disk and nothing from the package is executed.

use std::collections::BTreeMap;
use std::fmt;
use std::io::Read;

use base64::Engine as _;
use base64::alphabet;
use base64::engine::{GeneralPurpose, GeneralPurposeConfig};
use sha2::{Digest as _, Sha256, Sha512};
use unicase::UniCase;
use unicode_normalization::UnicodeNormalization as _;

use self::members::{Paths, walk};

mod members;

/// One mebibyte.
const MIB: u64 = 1024 * 1024;
/// The most bytes one read from the gzip stream gives.
const CHUNK: usize = 64 * 1024;
/// The most characters of a member's name an error shows.
const NAME_SHOWN: usize = 200;

/// The bounds an archive is read under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// The most bytes the gzip stream may decompress to.
    pub total: u64,
    /// The most bytes one member may hold when it is read.
    pub member: u64,
    /// The most members the archive may have, pax global headers not counted.
    pub count: usize,
}

impl Default for Limits {
    /// The bounds of `prefetch.py`: `TOTAL_CAP`, `MEMBER_CAP` and `MEMBER_COUNT`.
    fn default() -> Self {
        Limits {
            total: 128 * MIB,
            member: 32 * MIB,
            count: 20_000,
        }
    }
}

/// The digest an archive must match, from the lockfile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Expected<'a> {
    /// A Cargo.lock `checksum`: the archive's SHA-256 in hex, of either case.
    Checksum(&'a str),
    /// A pnpm `integrity`: whitespace-separated tokens, of which only the `sha512-` ones count.
    Integrity(&'a str),
}

/// Why a member's name is unsafe.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Unsafety {
    /// A leading `/`, or a drive letter such as `C:`.
    Absolute,
    /// A backslash anywhere in the name.
    Backslash,
    /// An empty or `..` component.
    Component,
    /// A `.` component at the start of the name, or at the end of a file's name, where the
    /// installers would not install the member at the path the reader screens.
    Dot,
    /// A symlink or a hard link.
    Link,
    /// A type other than a regular file or a directory.
    Type,
}

impl fmt::Display for Unsafety {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Unsafety::Absolute => "an absolute path",
            Unsafety::Backslash => "a backslash",
            Unsafety::Component => "a '..' or empty component",
            Unsafety::Dot => "a '.' component at the start, or at the end of a file's name",
            Unsafety::Link => "a link",
            Unsafety::Type => "not a regular file or a directory",
        })
    }
}

/// Why a member can be read in more than one way, or not as the installers read it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ambiguity {
    /// The archive stops without the zero block that ends it.
    NoEnd,
    /// A header that starts with a NUL but is not the end.
    LeadingNul,
    /// A size, checksum or needed mode that is not plain octal.
    Number,
    /// A prefix field in a header other than ustar.
    Prefix,
    /// A NUL type whose name field ends in `/`, a directory to some readers only.
    NulDirectory,
    /// A GNU long link name, which pnpm does not read.
    LongLink,
    /// An extension header with neither the ustar nor the GNU magic.
    ExtensionMagic,
    /// An extension header with more data than its bound.
    ExtensionTooLong,
    /// More than one extension header before one member.
    TwoExtensions,
    /// An extension header with no member directly after it.
    Dangling,
    /// A pax global header in a crate, which Cargo refuses.
    GlobalInCrate,
    /// A pax record whose length does not fit it.
    PaxFrame,
    /// A pax record without a key and `=`.
    PaxKey,
    /// A pax record with a newline that could pass for the end of it.
    PaxNewline,
    /// A pax size that is not a plain number.
    PaxSize,
    /// More than one pax path for one member.
    RepeatedPath,
    /// More than one pax size for one member.
    RepeatedSize,
    /// A pax size other than the header's.
    SizeDiffers,
    /// A GNU long name that is empty or holds a NUL before its last byte.
    LongName,
    /// A name with a NUL in it.
    NulInName,
    /// A file whose name ends in `/`.
    FileSlash,
    /// A name over its bound.
    NameTooLong,
    /// A component over its bound.
    ComponentTooLong,
    /// A top-level file named `__proto__`, which pnpm does not install.
    Proto,
    /// A component Cargo takes for its own `.cargo-ok` marker, in a crate.
    CargoOk,
    /// A directory of a crate that its owner cannot write into.
    DirectoryMode,
    /// A file whose path is also a directory of another member.
    FileAndDirectory,
    /// A directory that another member spells in other case or normalisation.
    DirectorySpelling,
}

impl fmt::Display for Ambiguity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Ambiguity::NoEnd => "no end-of-archive block",
            Ambiguity::LeadingNul => "a header that starts with a NUL",
            Ambiguity::Number => "a header number that is not plain octal",
            Ambiguity::Prefix => "a name prefix without the ustar magic",
            Ambiguity::NulDirectory => "a directory written as a file",
            Ambiguity::LongLink => "a GNU long link name",
            Ambiguity::ExtensionMagic => "an extension header without a known magic",
            Ambiguity::ExtensionTooLong => "an extension header over its size bound",
            Ambiguity::TwoExtensions => "more than one extension header",
            Ambiguity::Dangling => "an extension header without a member",
            Ambiguity::GlobalInCrate => "a pax global header in a crate",
            Ambiguity::PaxFrame => "a pax record with a wrong length",
            Ambiguity::PaxKey => "a pax record without a key",
            Ambiguity::PaxNewline => "a newline inside a pax record",
            Ambiguity::PaxSize => "a pax size that is not a plain number",
            Ambiguity::RepeatedPath => "more than one pax path",
            Ambiguity::RepeatedSize => "more than one pax size",
            Ambiguity::SizeDiffers => "a pax size that differs from the header's",
            Ambiguity::LongName => "a GNU long name that is empty or holds a NUL",
            Ambiguity::NulInName => "a NUL in the name",
            Ambiguity::FileSlash => "a file name that ends in '/'",
            Ambiguity::NameTooLong => "a name over 512 bytes",
            Ambiguity::ComponentTooLong => "a name component over 255 bytes",
            Ambiguity::Proto => "a name that pnpm does not install",
            Ambiguity::CargoOk => "a name that Cargo keeps for itself",
            Ambiguity::DirectoryMode => "a directory its owner cannot use",
            Ambiguity::FileAndDirectory => "a path that is both a file and a directory",
            Ambiguity::DirectorySpelling => "a directory that another member spells differently",
        })
    }
}

/// Why an archive is refused; its `Display` is the one-line reason prefetch records. It shows at
/// most 200 characters of a name.
#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum ArchiveError {
    /// The SHA-256 differs from the `checksum`.
    #[error("the archive's SHA-256 differs from the Cargo.lock checksum")]
    ChecksumMismatch,
    /// No `sha512-` token of the `integrity` decodes.
    #[error("the lockfile integrity has no sha512 hash")]
    NoSha512,
    /// The SHA-512 matches no `sha512-` token of the `integrity`.
    #[error("the archive's SHA-512 differs from the lockfile integrity")]
    IntegrityMismatch,
    /// The gzip stream decompresses to more than the total bound.
    #[error("archive over {0} bytes decompressed")]
    OverTotal(u64),
    /// The data is not gzip, or the stream is corrupt.
    #[error("archive is not gzip: {0}")]
    NotGzip(String),
    /// The gzip stream ends early.
    #[error("archive gzip stream is truncated")]
    Truncated,
    /// Bytes follow the gzip stream, a second gzip member included.
    #[error("archive has data after its gzip stream")]
    DataAfterGzip,
    /// The tar stream cannot be parsed.
    #[error("archive cannot be read: {0}")]
    Unreadable(String),
    /// More members than the count bound.
    #[error("archive has over {0} members")]
    TooManyMembers(usize),
    /// A member's name is not UTF-8.
    #[error("archive member {:?} has a name that is not UTF-8", cut(.name))]
    NotUtf8 {
        /// The member's name, with the invalid bytes replaced.
        name: String,
    },
    /// A pax global header sets a record this reader does not apply.
    #[error("archive has a pax global header {:?} that sets {key:?}", cut(.name))]
    GlobalHeader {
        /// The header's own name, with any invalid bytes replaced, or its position without one.
        name: String,
        /// The record's key.
        key: String,
    },
    /// A member can be read in more than one way.
    #[error("ambiguous archive member {:?}: {why}", cut(.name))]
    Ambiguous {
        /// The member's name, with any invalid bytes replaced, or its position without one.
        name: String,
        /// The rule it breaks.
        why: Ambiguity,
    },
    /// A member is unsafe under the member rules.
    #[error("unsafe archive member {:?}: {why}", cut(.name))]
    Unsafe {
        /// The member's name.
        name: String,
        /// The rule it breaks.
        why: Unsafety,
    },
    /// A member lies outside the single top directory.
    #[error("archive member {:?} is outside {:?}", cut(.name), cut(.top))]
    OutsideTop {
        /// The member's name.
        name: String,
        /// The top directory, with its trailing `/`.
        top: String,
    },
    /// Two paths are equal once `.` components are dropped and case and Unicode normalisation are
    /// ignored, and they are not a repeated directory spelled the same or a repeated file with
    /// the same path and the same bytes.
    #[error("archive member {:?} collides with {:?}", cut(.name), cut(.other))]
    Collision {
        /// The later member's name, as the archive spells it.
        name: String,
        /// The earlier path, relative to the top directory and without its `.` components.
        other: String,
    },
    /// Bytes other than NUL follow the tar end.
    #[error("archive has data after its end")]
    DataAfterEnd,
    /// A looked-up path matches a member only when case is ignored.
    #[error(
        "archive member {:?} matches {:?} only when case is ignored",
        cut(.other),
        cut(.path)
    )]
    CaseOnly {
        /// The member's path, relative to the top directory.
        other: String,
        /// The looked-up path.
        path: String,
    },
    /// A read of a path that is not a file of the archive.
    #[error("archive has no file {:?}", cut(.0))]
    NoFile(String),
    /// A read of a member over the member bound.
    #[error("{} is over {cap} bytes", cut(.path))]
    OverMemberCap {
        /// The member's path, relative to the top directory.
        path: String,
        /// The member bound.
        cap: u64,
    },
}

/// `name` as an error shows it: its first [`NAME_SHOWN`] characters, then `…` when it has more.
fn cut(name: &str) -> String {
    match name.char_indices().nth(NAME_SHOWN) {
        Some((end, _)) => format!("{}…", &name[..end]),
        None => name.to_owned(),
    }
}

/// Checks `data` against the lockfile digest, before anything else reads it.
///
/// # Errors
/// [`ArchiveError::ChecksumMismatch`], [`ArchiveError::NoSha512`] or
/// [`ArchiveError::IntegrityMismatch`].
pub fn check_digest(data: &[u8], expected: &Expected<'_>) -> Result<(), ArchiveError> {
    match expected {
        Expected::Checksum(checksum) => {
            if hex(&Sha256::digest(data)) == checksum.to_ascii_lowercase() {
                Ok(())
            } else {
                Err(ArchiveError::ChecksumMismatch)
            }
        }
        Expected::Integrity(integrity) => {
            // The alphabet and padding are checked, the trailing bits are not, as Python's
            // `b64decode(..., validate=True)` does; a token that fails to decode is skipped.
            let engine = GeneralPurpose::new(
                &alphabet::STANDARD,
                GeneralPurposeConfig::new().with_decode_allow_trailing_bits(true),
            );
            let digests: Vec<Vec<u8>> = integrity
                .split_whitespace()
                .filter_map(|token| token.strip_prefix("sha512-"))
                .filter_map(|encoded| engine.decode(encoded).ok())
                .collect();
            if digests.is_empty() {
                return Err(ArchiveError::NoSha512);
            }
            let actual = Sha512::digest(data);
            if digests
                .iter()
                .any(|digest| digest.as_slice() == &actual[..])
            {
                Ok(())
            } else {
                Err(ArchiveError::IntegrityMismatch)
            }
        }
    }
}

/// `bytes` in lowercase hex.
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// `path` as a case-insensitive, normalisation-insensitive file system sees it: its canonical
/// caseless form, the full case folding of its NFD form, in NFC. Folding the NFD form, not the
/// NFC one, matters: folding a precomposed character can give a sequence that is not normalised.
fn fold(path: &str) -> String {
    UniCase::unicode(path.nfd().collect::<String>())
        .to_folded_case()
        .nfc()
        .collect()
}

/// `data`, one gzip member and nothing after it, decompressed to at most `total` bytes.
///
/// The `zlib-rs` backend refuses the damaged streams that zlib refuses.
fn gunzip(data: &[u8], total: u64) -> Result<Vec<u8>, ArchiveError> {
    if data.is_empty() {
        return Err(ArchiveError::Truncated);
    }
    let mut decoder = flate2::bufread::GzDecoder::new(data);
    // The buffer grows by doubling, but never past the bound, so its capacity stays within
    // `total` however large the stream claims to be.
    let cap = usize::try_from(total).unwrap_or(usize::MAX);
    let mut out: Vec<u8> = Vec::new();
    let mut chunk = vec![0u8; CHUNK];
    loop {
        let read = match decoder.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => {
                return Err(ArchiveError::Truncated);
            }
            Err(error) => return Err(ArchiveError::NotGzip(error.to_string())),
        };
        let needed = out.len() + read;
        if needed > cap {
            return Err(ArchiveError::OverTotal(total));
        }
        if needed > out.capacity() {
            let grown = out.capacity().saturating_mul(2).max(needed).min(cap);
            out.reserve_exact(grown - out.len());
        }
        out.extend_from_slice(&chunk[..read]);
    }
    if !decoder.into_inner().is_empty() {
        return Err(ArchiveError::DataAfterGzip);
    }
    Ok(out)
}

/// Why `name`, as the archive spells it and of the given raw type byte, is unsafe: an absolute
/// name, a backslash, a `..` or empty component, a misplaced `.` component, a link, then a type.
///
/// A `.` component is refused first in the name, where pnpm and Cargo do not read it alike, and
/// last in a file's name, which would make the name of a directory a file's. Only a directory's
/// name may end in one, which is then the directory before it.
fn unsafety(name: &str, kind: u8) -> Option<Unsafety> {
    let bytes = name.as_bytes();
    if bytes.first() == Some(&b'/')
        || (bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':')
    {
        return Some(Unsafety::Absolute);
    }
    if name.contains('\\') {
        return Some(Unsafety::Backslash);
    }
    if name.split('/').any(|part| matches!(part, "" | "..")) {
        return Some(Unsafety::Component);
    }
    if name.split('/').next() == Some(".") || (kind != b'5' && name.rsplit('/').next() == Some("."))
    {
        return Some(Unsafety::Dot);
    }
    if matches!(kind, b'1' | b'2') {
        return Some(Unsafety::Link);
    }
    if !matches!(kind, b'0' | 0 | b'5') {
        return Some(Unsafety::Type);
    }
    None
}

/// Where a regular file's data lies in the decompressed buffer.
#[derive(Clone, Copy, Debug)]
struct Span {
    offset: usize,
    size: usize,
}

impl Span {
    /// The bytes of the span in `raw`, or `None` when it does not lie wholly inside it.
    fn bytes(self, raw: &[u8]) -> Option<&[u8]> {
        raw.get(self.offset..self.offset.checked_add(self.size)?)
    }
}

/// What the walk finds in an archive.
#[derive(Debug)]
struct Index {
    /// The regular files, by path relative to the top directory.
    files: BTreeMap<String, Span>,
    /// Every member's path relative to the top directory.
    paths: Paths,
}

/// The files of a `.tar.gz` under its single top directory, read in memory.
#[derive(Debug)]
pub struct Archive {
    /// The decompressed tar stream.
    raw: Vec<u8>,
    /// The files and paths of the stream.
    index: Index,
    /// The member bound for [`Archive::read`].
    member: u64,
}

impl Archive {
    /// Checks `data` against `expected`, gunzips it and walks its members under every rule.
    ///
    /// `top` is the required top directory, or `None` for whatever single one the archive has. A
    /// required one means a crate: the archive is then also held to the rules only Cargo needs.
    /// Never give one for an npm package, which may break those rules and still install.
    ///
    /// # Errors
    /// An [`ArchiveError`] for the first rule the archive breaks; the digest is checked first.
    pub fn open(
        data: &[u8],
        expected: &Expected<'_>,
        top: Option<&str>,
        limits: &Limits,
    ) -> Result<Self, ArchiveError> {
        check_digest(data, expected)?;
        let raw = gunzip(data, limits.total)?;
        let index = walk(&raw, top, limits.count)?;
        Ok(Archive {
            raw,
            index,
            member: limits.member,
        })
    }

    /// Whether `path` is a file of the archive.
    ///
    /// # Errors
    /// [`ArchiveError::CaseOnly`] when `path` matches a member only under case or Unicode
    /// folding.
    pub fn has(&self, path: &str) -> Result<bool, ArchiveError> {
        if self.index.files.contains_key(path) {
            return Ok(true);
        }
        if path.is_empty() {
            return Ok(false);
        }
        match self.index.paths.find(path) {
            Some(other) if other != path => Err(ArchiveError::CaseOnly {
                other: other.to_owned(),
                path: path.to_owned(),
            }),
            _ => Ok(false),
        }
    }

    /// The `.rs` files under `dir` (`""` for all of them), sorted.
    ///
    /// # Errors
    /// [`ArchiveError::CaseOnly`] for a `.rs` file whose directory matches `dir` only when
    /// folded.
    pub fn rust_under(&self, dir: &str) -> Result<Vec<&str>, ArchiveError> {
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{dir}/")
        };
        let folded_prefix = fold(&prefix);
        let mut found = Vec::new();
        for path in self.index.files.keys().filter(|path| path.ends_with(".rs")) {
            if path.starts_with(&prefix) {
                found.push(path.as_str());
            } else if fold(path).starts_with(&folded_prefix) {
                return Err(ArchiveError::CaseOnly {
                    other: path.clone(),
                    path: prefix,
                });
            }
        }
        Ok(found)
    }

    /// The size of the file at `path`, or `None` when the archive has no such file.
    pub fn size(&self, path: &str) -> Option<u64> {
        self.index.files.get(path).map(|span| span.size as u64)
    }

    /// The bytes of the file at `path`.
    ///
    /// # Errors
    /// [`ArchiveError::NoFile`] for a path that is not a file of the archive, and
    /// [`ArchiveError::OverMemberCap`] for a file over the member bound.
    pub fn read(&self, path: &str) -> Result<&[u8], ArchiveError> {
        let span = self
            .index
            .files
            .get(path)
            .ok_or_else(|| ArchiveError::NoFile(path.to_owned()))?;
        if span.size as u64 > self.member {
            return Err(ArchiveError::OverMemberCap {
                path: path.to_owned(),
                cap: self.member,
            });
        }
        // `walk` checked that the span lies inside the buffer.
        span.bytes(&self.raw)
            .ok_or_else(|| ArchiveError::Unreadable(format!("{path} lies past the end")))
    }
}

#[cfg(test)]
mod tests;
