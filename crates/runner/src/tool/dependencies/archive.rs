//! The bounded in-memory reader for crate and npm tarballs, the security core of prefetch.
//!
//! [`Archive::open`] checks the archive's digest against the lockfile's `checksum` (SHA-256) or
//! `integrity` (sha512) before anything else, gunzips one gzip stream into memory under
//! [`Limits::total`], and walks the tar members under the member rules of `prefetch.py`. Any of
//! these fails the archive as a whole:
//!
//! - data after the gzip stream or after the tar end;
//! - an absolute member, or a `..`, `.` or empty component;
//! - a backslash;
//! - a link, or anything other than a regular file or a directory;
//! - two paths equal once case and Unicode normalisation are ignored;
//! - more than [`Limits::count`] members;
//! - a member outside the single top directory.
//!
//! The lookups ([`Archive::has`], [`Archive::rust_under`]) refuse a looked-up path that matches a
//! member only when case is ignored, and [`Archive::read`] refuses a member over
//! [`Limits::member`]. Files are served as slices of the one decompressed buffer. Nothing is
//! written to disk and nothing from the package is executed.

use std::collections::{BTreeMap, HashMap};
use std::fmt;
use std::io::{Cursor, Read};

use base64::Engine as _;
use base64::alphabet;
use base64::engine::{GeneralPurpose, GeneralPurposeConfig};
use sha2::{Digest as _, Sha256, Sha512};
use unicase::UniCase;
use unicode_normalization::UnicodeNormalization as _;

/// One mebibyte.
const MIB: u64 = 1024 * 1024;
/// The most bytes one read from the gzip stream gives.
const CHUNK: usize = 64 * 1024;
/// The size of a tar block.
const BLOCK: u64 = 512;
/// The offset of the type byte in a tar header.
const TYPE_OFFSET: usize = 156;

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
    /// An empty, `.` or `..` component.
    Component,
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
            Unsafety::Component => "a '..', '.' or empty component",
            Unsafety::Link => "a link",
            Unsafety::Type => "not a regular file or a directory",
        })
    }
}

/// Why an archive is refused; its `Display` is the one-line reason prefetch records.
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
    #[error("archive member name is not UTF-8")]
    NotUtf8,
    /// A pax global header sets a record this reader does not apply.
    #[error("archive has a pax global header that sets {0:?}")]
    GlobalHeader(String),
    /// A member is unsafe under the member rules.
    #[error("unsafe archive member {name:?}: {why}")]
    Unsafe {
        /// The member's name.
        name: String,
        /// The rule it breaks.
        why: Unsafety,
    },
    /// A member lies outside the single top directory.
    #[error("archive member {name:?} is outside {top:?}")]
    OutsideTop {
        /// The member's name.
        name: String,
        /// The top directory, with its trailing `/`.
        top: String,
    },
    /// Two paths are equal once case and Unicode normalisation are ignored.
    #[error("archive member {name:?} collides with {other:?}")]
    Collision {
        /// The later member's name.
        name: String,
        /// The earlier path, relative to the top directory.
        other: String,
    },
    /// Bytes other than NUL follow the tar end.
    #[error("archive has data after its end")]
    DataAfterEnd,
    /// A looked-up path matches a member only when case is ignored.
    #[error("archive member {other:?} matches {path:?} only when case is ignored")]
    CaseOnly {
        /// The member's path, relative to the top directory.
        other: String,
        /// The looked-up path.
        path: String,
    },
    /// A read of a path that is not a file of the archive.
    #[error("archive has no file {0:?}")]
    NoFile(String),
    /// A read of a member over the member bound.
    #[error("{path} is over {cap} bytes")]
    OverMemberCap {
        /// The member's path, relative to the top directory.
        path: String,
        /// The member bound.
        cap: u64,
    },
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

/// `bytes` up to its first NUL.
fn until_nul(bytes: &[u8]) -> &[u8] {
    bytes
        .iter()
        .position(|byte| *byte == 0)
        .map_or(bytes, |end| &bytes[..end])
}

/// `bytes` with every trailing `/` removed.
fn strip_slashes(mut bytes: &[u8]) -> &[u8] {
    while let [rest @ .., b'/'] = bytes {
        bytes = rest;
    }
    bytes
}

/// Why `name`, of the given raw type byte, is unsafe, in the order `prefetch.py` checks.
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
    if name.split('/').any(|part| matches!(part, "" | "." | "..")) {
        return Some(Unsafety::Component);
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
    size: u64,
}

/// The files of a `.tar.gz` under its single top directory, read in memory.
#[derive(Debug)]
pub struct Archive {
    /// The decompressed tar stream.
    raw: Vec<u8>,
    /// The regular files, by path relative to the top directory.
    files: BTreeMap<String, Span>,
    /// Every member's path relative to the top directory, by its folded form.
    folded: HashMap<String, String>,
    /// The member bound for [`Archive::read`].
    member: u64,
}

impl Archive {
    /// Checks `data` against `expected`, gunzips it and walks its members under every rule.
    ///
    /// `top` is the required top directory, or `None` for whatever single one the archive has.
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
        let (files, folded) = walk(&raw, top, limits.count)?;
        Ok(Archive {
            raw,
            files,
            folded,
            member: limits.member,
        })
    }

    /// Whether `path` is a file of the archive.
    ///
    /// # Errors
    /// [`ArchiveError::CaseOnly`] when `path` matches a member only under case or Unicode
    /// folding.
    pub fn has(&self, path: &str) -> Result<bool, ArchiveError> {
        if self.files.contains_key(path) {
            return Ok(true);
        }
        if path.is_empty() {
            return Ok(false);
        }
        match self.folded.get(&fold(path)) {
            Some(other) if other != path => Err(ArchiveError::CaseOnly {
                other: other.clone(),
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
        for path in self.files.keys().filter(|path| path.ends_with(".rs")) {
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
        self.files.get(path).map(|span| span.size)
    }

    /// The bytes of the file at `path`.
    ///
    /// # Errors
    /// [`ArchiveError::NoFile`] for a path that is not a file of the archive, and
    /// [`ArchiveError::OverMemberCap`] for a file over the member bound.
    pub fn read(&self, path: &str) -> Result<&[u8], ArchiveError> {
        let span = self
            .files
            .get(path)
            .ok_or_else(|| ArchiveError::NoFile(path.to_owned()))?;
        if span.size > self.member {
            return Err(ArchiveError::OverMemberCap {
                path: path.to_owned(),
                cap: self.member,
            });
        }
        // `walk` checked that the span lies inside the buffer.
        let end = span.offset + span.size as usize;
        self.raw
            .get(span.offset..end)
            .ok_or_else(|| ArchiveError::Unreadable(format!("{path} lies past the end")))
    }
}

/// The regular files and the folded paths of `raw`'s members.
type Index = (BTreeMap<String, Span>, HashMap<String, String>);

/// Walks the members of the tar stream `raw` under every member rule.
fn walk(raw: &[u8], top: Option<&str>, limit: usize) -> Result<Index, ArchiveError> {
    let unreadable = |error: std::io::Error| ArchiveError::Unreadable(error.to_string());
    let mut top = top.map(str::to_owned);
    let mut files = BTreeMap::new();
    let mut folded: HashMap<String, String> = HashMap::new();
    let mut count = 0usize;
    // Where the next header lies when no extension header precedes it.
    let mut next_header = 0u64;
    let mut archive = tar::Archive::new(Cursor::new(raw));
    for entry in archive.entries_with_seek().map_err(unreadable)? {
        let mut entry = entry.map_err(unreadable)?;
        let extended = entry.raw_header_position() != next_header;
        next_header = entry
            .raw_file_position()
            .checked_add(entry.size().div_ceil(BLOCK) * BLOCK)
            .ok_or_else(|| ArchiveError::Unreadable("member size overflows".to_owned()))?;
        let kind = entry.header().as_bytes()[TYPE_OFFSET];
        if kind == b'g' {
            global_header(&mut entry, extended)?;
            continue;
        }
        count += 1;
        if count > limit {
            return Err(ArchiveError::TooManyMembers(limit));
        }
        let old_name = until_nul(&entry.header().as_old().name);
        let is_dir = kind == b'5' || (kind == 0 && old_name.ends_with(b"/"));
        let name = member_name(&mut entry, is_dir)?;
        if let Some(why) = unsafety(&name, kind) {
            return Err(ArchiveError::Unsafe { name, why });
        }
        let (first, rest) = name.split_once('/').unwrap_or((name.as_str(), ""));
        let top = top.get_or_insert_with(|| first.to_owned());
        if first != top.as_str() || (rest.is_empty() && !is_dir) {
            return Err(ArchiveError::OutsideTop {
                name: name.clone(),
                top: format!("{top}/"),
            });
        }
        let size = entry.size();
        if is_dir && size != 0 {
            // `tarfile` reads a directory's data as the next header, this crate skips it: refuse
            // rather than read the archive differently.
            return Err(ArchiveError::Unreadable(format!(
                "directory member {name:?} has data"
            )));
        }
        if rest.is_empty() {
            continue;
        }
        let key = fold(rest);
        if let Some(other) = folded.get(&key)
            && (other != rest || !is_dir)
        {
            return Err(ArchiveError::Collision {
                name: name.clone(),
                other: other.clone(),
            });
        }
        folded.insert(key, rest.to_owned());
        if !is_dir {
            let offset = entry.raw_file_position();
            let end = offset.checked_add(size);
            if end.is_none_or(|end| end > raw.len() as u64) {
                return Err(ArchiveError::Unreadable(format!(
                    "member {name:?} lies past the end"
                )));
            }
            let offset = usize::try_from(offset)
                .map_err(|_| ArchiveError::Unreadable(format!("member {name:?} is too far")))?;
            files.insert(rest.to_owned(), Span { offset, size });
        }
    }
    // An archive without a counted member, pax global headers aside, has nothing to read.
    if count == 0 {
        return Err(ArchiveError::Unreadable("empty file".to_owned()));
    }
    let end = usize::try_from(archive.into_inner().position())
        .map_or(raw.len(), |end| end.min(raw.len()));
    if raw[end..].iter().any(|byte| *byte != 0) {
        return Err(ArchiveError::DataAfterEnd);
    }
    Ok((files, folded))
}

/// Checks a pax global header, which is skipped unless it sets a record this reader would have
/// to apply to later members.
fn global_header<R: Read>(
    entry: &mut tar::Entry<'_, R>,
    extended: bool,
) -> Result<(), ArchiveError> {
    if extended {
        return Err(ArchiveError::Unreadable(
            "a pax global header has extension headers".to_owned(),
        ));
    }
    let mut records = Vec::new();
    entry
        .read_to_end(&mut records)
        .map_err(|error| ArchiveError::Unreadable(error.to_string()))?;
    for record in tar::PaxExtensions::new(&records) {
        let record = record.map_err(|error| ArchiveError::Unreadable(error.to_string()))?;
        let key = String::from_utf8_lossy(record.key_bytes());
        if matches!(key.as_ref(), "path" | "linkpath" | "size") {
            return Err(ArchiveError::GlobalHeader(key.into_owned()));
        }
    }
    Ok(())
}

/// The member's name normalised as `tarfile` does, by the name's source.
fn member_name<R: Read>(
    entry: &mut tar::Entry<'_, R>,
    is_dir: bool,
) -> Result<String, ArchiveError> {
    let pax_path = match entry
        .pax_extensions()
        .map_err(|error| ArchiveError::Unreadable(error.to_string()))?
    {
        Some(records) => records
            .filter_map(Result::ok)
            .find(|record| record.key_bytes() == b"path")
            .map(|record| record.value_bytes().to_vec()),
        None => None,
    };
    let path = entry.path_bytes();
    let header = entry.header();
    let name: Vec<u8> = match pax_path {
        // A GNU long name wins over a pax `path` in this crate, while `tarfile` applies whichever
        // comes first: refuse rather than read the name differently.
        Some(pax) if *path != *pax => {
            return Err(ArchiveError::Unreadable(
                "a member has both a GNU long name and a pax path".to_owned(),
            ));
        }
        Some(pax) => strip_slashes(&pax).to_vec(),
        None if *path != *header.path_bytes() => {
            let long = until_nul(&path);
            match long {
                [rest @ .., b'/'] if is_dir => rest.to_vec(),
                _ => long.to_vec(),
            }
        }
        None => {
            let field = until_nul(&header.as_old().name);
            let field = if is_dir { strip_slashes(field) } else { field };
            match header.as_ustar().map(|ustar| until_nul(&ustar.prefix)) {
                Some(prefix) if !prefix.is_empty() => [prefix, b"/", field].concat(),
                _ => field.to_vec(),
            }
        }
    };
    String::from_utf8(name).map_err(|_| ArchiveError::NotUtf8)
}

#[cfg(test)]
mod tests;
