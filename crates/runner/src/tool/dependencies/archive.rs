//! The bounded streaming reader for crate and npm tarballs, the security core of prefetch.
//!
//! [`Archive::open`] reads a packed archive from a seekable source in passes. The first hashes it
//! and checks the digest against the lockfile's `checksum` (SHA-256) or `integrity` (sha512);
//! nothing is unpacked before it matches. The second unpacks the one gzip stream in chunks under
//! [`Limits::total`], walks the tar members under the strict rules of `members.rs` and reads the
//! stream to its end, hashing the packed bytes again as it reads them; the archive is refused
//! unless that digest is the first pass's. [`Archive::load`] makes a third pass, only when
//! asked, for the files to be copied, under the same check. The memory a pass holds does not
//! grow with the size of the archive: the walk keeps every member's path and the top-level
//! `Cargo.toml` and `package.json`, and skips the data of every other file.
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
//! The digest is checked first. A failure of the gzip stream (over the total bound, corrupt,
//! truncated, or followed by data) comes next, wherever in the stream it lies, then the first
//! member rule the tar breaks, then an archive without a member, then data after the tar end.
//! [`Archive::open`] returns an archive only once the whole stream has been read.
//!
//! The lookups ([`Archive::has`], [`Archive::rust_under`]) refuse a looked-up path that matches a
//! member only when case is ignored, and [`Archive::read`] refuses a member over
//! [`Limits::member`] and a file that was not loaded. Any other `.` component is dropped from a
//! member's path, as both installers drop it, so a member is known by its path without one.
//! Nothing is written to disk and nothing from the package is executed.

use std::collections::BTreeMap;
use std::fmt;
use std::io::{BufRead as _, BufReader, ErrorKind, Read, Seek};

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
/// The most bytes one read from the gzip stream, or from the packed archive, gives.
const CHUNK: usize = 64 * 1024;
/// The default bound on the unpacked stream.
const TOTAL: u64 = 1024 * MIB;
// pnpm computes a member's end in 32 bits, so every member must stay below 2 GiB; no member is
// larger than the stream that holds it.
const _: () = assert!(
    TOTAL < 2048 * MIB,
    "the unpacked bound must stay below 2 GiB"
);
/// The files the walk keeps as it reads them, by path relative to the top directory: the
/// manifests the selection reads before it chooses what to copy.
const MANIFESTS: [&str; 2] = ["Cargo.toml", "package.json"];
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
    /// The bounds prefetch reads under: 1 GiB unpacked, which keeps every member below 2 GiB;
    /// `prefetch.py`'s `MEMBER_CAP` for a member that is read, and its `MEMBER_COUNT`.
    fn default() -> Self {
        Limits {
            total: TOTAL,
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
    /// The packed archive cannot be read from its source.
    #[error("the packed archive cannot be read: {0}")]
    Packed(String),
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
    /// A read of a file that was neither kept by the walk nor loaded.
    #[error("archive file {:?} was not loaded", cut(.0))]
    NotLoaded(String),
}

/// `name` as an error shows it: its first [`NAME_SHOWN`] characters, then `…` when it has more.
fn cut(name: &str) -> String {
    match name.char_indices().nth(NAME_SHOWN) {
        Some((end, _)) => format!("{}…", &name[..end]),
        None => name.to_owned(),
    }
}

/// Checks the bytes `data` gives against the lockfile digest, before anything else reads them.
///
/// # Errors
/// [`ArchiveError::ChecksumMismatch`], [`ArchiveError::NoSha512`] or
/// [`ArchiveError::IntegrityMismatch`], and [`ArchiveError::Packed`] when `data` cannot be read.
pub fn check_digest(data: impl Read, expected: &Expected<'_>) -> Result<(), ArchiveError> {
    digest(data, expected).map(|_| ())
}

/// A running hash of the packed bytes, of the algorithm the lockfile digest names.
enum Hasher {
    Sha256(Sha256),
    Sha512(Sha512),
}

impl Hasher {
    fn update(&mut self, bytes: &[u8]) {
        match self {
            Hasher::Sha256(hasher) => hasher.update(bytes),
            Hasher::Sha512(hasher) => hasher.update(bytes),
        }
    }

    fn finish(self) -> Vec<u8> {
        match self {
            Hasher::Sha256(hasher) => hasher.finalize().to_vec(),
            Hasher::Sha512(hasher) => hasher.finalize().to_vec(),
        }
    }
}

/// The digest of the packed bytes that matched the lockfile, which every later pass over them
/// must give again.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Fingerprint {
    /// Whether it is a SHA-512, of an `integrity`, rather than the SHA-256 of a `checksum`.
    sha512: bool,
    /// The digest.
    digest: Vec<u8>,
}

impl Fingerprint {
    /// A new hasher of the same algorithm.
    fn hasher(&self) -> Hasher {
        if self.sha512 {
            Hasher::Sha512(Sha512::new())
        } else {
            Hasher::Sha256(Sha256::new())
        }
    }

    /// The refusal of bytes that hash to another digest.
    fn mismatch(&self) -> ArchiveError {
        if self.sha512 {
            ArchiveError::IntegrityMismatch
        } else {
            ArchiveError::ChecksumMismatch
        }
    }
}

/// Checks the bytes `data` gives against `expected`, reading them in chunks, and gives how many
/// there were and their digest.
fn digest(
    mut data: impl Read,
    expected: &Expected<'_>,
) -> Result<(u64, Fingerprint), ArchiveError> {
    match expected {
        Expected::Checksum(checksum) => {
            let mut hasher = Sha256::new();
            let length = hash(&mut data, |chunk| hasher.update(chunk))?;
            let actual = hasher.finalize().to_vec();
            if hex(&actual) == checksum.to_ascii_lowercase() {
                Ok((
                    length,
                    Fingerprint {
                        sha512: false,
                        digest: actual,
                    },
                ))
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
            let mut hasher = Sha512::new();
            let length = hash(&mut data, |chunk| hasher.update(chunk))?;
            let actual = hasher.finalize().to_vec();
            if digests.contains(&actual) {
                Ok((
                    length,
                    Fingerprint {
                        sha512: true,
                        digest: actual,
                    },
                ))
            } else {
                Err(ArchiveError::IntegrityMismatch)
            }
        }
    }
}

/// Hands every byte `data` gives to `update`, in chunks, and gives how many there were.
fn hash(data: &mut impl Read, mut update: impl FnMut(&[u8])) -> Result<u64, ArchiveError> {
    let mut chunk = vec![0u8; CHUNK];
    let mut length = 0u64;
    loop {
        match data.read(&mut chunk) {
            Ok(0) => return Ok(length),
            Ok(read) => {
                update(&chunk[..read]);
                length += read as u64;
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(packed(&error)),
        }
    }
}

/// A pass over the packed archive that hashes every byte it reads, so that the pass can be
/// checked against the [`Fingerprint`] of the first.
struct Hashing<'a> {
    source: &'a mut dyn Read,
    hasher: Hasher,
}

impl<'a> Hashing<'a> {
    /// A pass over `source`, from where it stands, hashed as `fingerprint` was.
    fn new(source: &'a mut dyn Read, fingerprint: &Fingerprint) -> Self {
        Hashing {
            source,
            hasher: fingerprint.hasher(),
        }
    }

    /// Reads the rest of the source and checks that the whole pass gave `fingerprint`'s digest.
    ///
    /// # Errors
    /// [`Fingerprint::mismatch`] when it did not, and [`ArchiveError::Packed`] when the source
    /// cannot be read.
    fn verify(mut self, fingerprint: &Fingerprint) -> Result<(), ArchiveError> {
        let hasher = &mut self.hasher;
        hash(&mut self.source, |chunk| hasher.update(chunk))?;
        if self.hasher.finish() == fingerprint.digest {
            Ok(())
        } else {
            Err(fingerprint.mismatch())
        }
    }
}

impl Read for Hashing<'_> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let read = self.source.read(out)?;
        self.hasher.update(&out[..read]);
        Ok(read)
    }
}

/// The SHA-256 digest of `bytes`.
fn sha256(bytes: &[u8]) -> [u8; 32] {
    Sha256::digest(bytes).into()
}

/// The refusal of a packed archive that `error` stopped reading.
fn packed(error: &std::io::Error) -> ArchiveError {
    ArchiveError::Packed(error.to_string())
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

/// The tar stream of a packed archive: one gzip member and nothing after it, unpacked in chunks
/// to at most `total` bytes.
///
/// The first failure of the gzip stream is kept: from then on the stream gives no more data, and
/// [`Tar::finish`] returns that failure. The `zlib-rs` backend refuses the damaged streams that
/// zlib refuses.
pub(super) struct Tar<'a> {
    decoder: flate2::bufread::GzDecoder<BufReader<&'a mut dyn Read>>,
    /// The bound on the unpacked bytes.
    total: u64,
    /// The bytes unpacked so far.
    unpacked: u64,
    /// The latest chunk unpacked, of which `buffer[start..end]` is not yet taken.
    buffer: Vec<u8>,
    start: usize,
    end: usize,
    /// Whether the gzip stream has ended or failed.
    done: bool,
    /// The first failure of the gzip stream.
    failure: Option<ArchiveError>,
}

impl<'a> Tar<'a> {
    /// The tar stream of the packed archive `packed`, from where it stands, unpacked to at most
    /// `total` bytes.
    fn new(packed: &'a mut dyn Read, total: u64) -> Self {
        Tar {
            decoder: flate2::bufread::GzDecoder::new(BufReader::with_capacity(CHUNK, packed)),
            total,
            unpacked: 0,
            buffer: vec![0u8; CHUNK],
            start: 0,
            end: 0,
            done: false,
            failure: None,
        }
    }

    /// Unpacks the next chunk into the buffer; `false` when the stream has ended or failed.
    fn pull(&mut self) -> bool {
        while !self.done {
            match self.decoder.read(&mut self.buffer) {
                Ok(0) => {
                    self.done = true;
                    match self.decoder.get_mut().fill_buf() {
                        Ok([]) => {}
                        Ok(_) => self.failure = Some(ArchiveError::DataAfterGzip),
                        Err(error) => self.failure = Some(packed(&error)),
                    }
                }
                Ok(read) => {
                    self.unpacked += read as u64;
                    if self.unpacked > self.total {
                        self.fail(ArchiveError::OverTotal(self.total));
                    } else {
                        (self.start, self.end) = (0, read);
                        return true;
                    }
                }
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) if error.kind() == ErrorKind::UnexpectedEof => {
                    self.fail(ArchiveError::Truncated);
                }
                // An error with an OS code comes from the source, not from the stream's content.
                Err(error) if error.raw_os_error().is_some() => self.fail(packed(&error)),
                Err(error) => self.fail(ArchiveError::NotGzip(error.to_string())),
            }
        }
        false
    }

    /// Keeps `failure` and ends the stream.
    fn fail(&mut self, failure: ArchiveError) {
        self.done = true;
        self.failure = Some(failure);
    }

    /// Takes up to `wanted` of the bytes not yet taken, unpacking more when none are left;
    /// `None` at the end of the stream.
    fn take(&mut self, wanted: usize) -> Option<&[u8]> {
        if self.start == self.end && !self.pull() {
            return None;
        }
        let end = self.end.min(self.start.saturating_add(wanted));
        let taken = &self.buffer[self.start..end];
        self.start = end;
        Some(taken)
    }

    /// Fills `out` from the stream; gives how many bytes it filled, fewer than `out` holds only
    /// at the end of the stream.
    pub(super) fn fill(&mut self, out: &mut [u8]) -> usize {
        let mut filled = 0;
        while filled < out.len() {
            let Some(taken) = self.take(out.len() - filled) else {
                break;
            };
            out[filled..filled + taken.len()].copy_from_slice(taken);
            filled += taken.len();
        }
        filled
    }

    /// Skips `count` bytes of the stream; gives how many it skipped, fewer than `count` only at
    /// the end of the stream.
    pub(super) fn skip(&mut self, count: usize) -> usize {
        let mut skipped = 0;
        while skipped < count {
            let Some(taken) = self.take(count - skipped) else {
                break;
            };
            skipped += taken.len();
        }
        skipped
    }

    /// Skips `count` bytes of the stream, hashing them; gives how many it skipped, fewer than
    /// `count` only at the end of the stream, and the SHA-256 digest of those bytes.
    pub(super) fn skip_hashing(&mut self, count: usize) -> (usize, [u8; 32]) {
        let mut hasher = Sha256::new();
        let mut skipped = 0;
        while skipped < count {
            let Some(taken) = self.take(count - skipped) else {
                break;
            };
            hasher.update(taken);
            skipped += taken.len();
        }
        (skipped, hasher.finalize().into())
    }

    /// Whether every byte left in the stream is a NUL. It reads up to the first byte that is
    /// not.
    pub(super) fn only_nuls(&mut self) -> bool {
        while let Some(taken) = self.take(usize::MAX) {
            if taken.iter().any(|byte| *byte != 0) {
                return false;
            }
        }
        true
    }

    /// Reads the stream to its end, and gives its first failure.
    ///
    /// # Errors
    /// The first failure of the gzip stream.
    fn finish(mut self) -> Result<(), ArchiveError> {
        while self.take(usize::MAX).is_some() {}
        self.failure.map_or(Ok(()), Err)
    }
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

/// Where a regular file's data lies in the tar stream.
#[derive(Clone, Copy, Debug)]
struct Span {
    offset: usize,
    size: usize,
}

/// What the walk finds in an archive.
#[derive(Debug)]
struct Index {
    /// The regular files, by path relative to the top directory.
    files: BTreeMap<String, Span>,
    /// Every member's path relative to the top directory.
    paths: Paths,
    /// The data of the files kept so far, by path relative to the top directory.
    kept: BTreeMap<String, Vec<u8>>,
}

/// A packed archive's source: a reader that can go back to its start.
trait Packed: Read + Seek {}

impl<T: Read + Seek> Packed for T {}

/// The files of a `.tar.gz` under its single top directory, read from its packed source.
pub struct Archive {
    /// The packed archive, read again by [`Archive::load`].
    source: Box<dyn Packed>,
    /// The files and paths of the stream, and the data kept.
    index: Index,
    /// The bounds the archive is read under.
    limits: Limits,
    /// The digest every pass over `source` must give.
    fingerprint: Fingerprint,
}

impl fmt::Debug for Archive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Archive")
            .field("index", &self.index)
            .field("limits", &self.limits)
            .finish_non_exhaustive()
    }
}

impl Archive {
    /// Checks the packed archive `source` against `expected`, then unpacks it and walks its
    /// members under every rule, reading the stream to its end. `source` is read from its
    /// start, and kept for [`Archive::load`].
    ///
    /// `source` must give the same bytes on every pass. The walk's pass hashes every byte it
    /// reads, reads the source to its end and is checked against the digest of the first pass,
    /// so a source that changed in between is refused as a mismatch before any index is
    /// returned.
    ///
    /// `top` is the required top directory, or `None` for whatever single one the archive has. A
    /// required one means a crate: the archive is then also held to the rules only Cargo needs.
    /// Never give one for an npm package, which may break those rules and still install.
    ///
    /// # Errors
    /// An [`ArchiveError`]: the digest's, of either pass, else the gzip stream's first failure,
    /// else the first rule the tar breaks.
    pub fn open(
        source: impl Read + Seek + 'static,
        expected: &Expected<'_>,
        top: Option<&str>,
        limits: &Limits,
    ) -> Result<Self, ArchiveError> {
        let mut source: Box<dyn Packed> = Box::new(source);
        source.rewind().map_err(|error| packed(&error))?;
        let (length, fingerprint) = digest(&mut source, expected)?;
        if length == 0 {
            return Err(ArchiveError::Truncated);
        }
        source.rewind().map_err(|error| packed(&error))?;
        let mut hashing = Hashing::new(&mut *source, &fingerprint);
        let mut tar = Tar::new(&mut hashing, limits.total);
        let walked = walk(&mut tar, top, limits);
        let finished = tar.finish();
        hashing.verify(&fingerprint)?;
        finished?;
        Ok(Archive {
            index: walked?,
            source,
            limits: *limits,
            fingerprint,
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

    /// The span of the file at `path`.
    fn span(&self, path: &str) -> Result<Span, ArchiveError> {
        let span = *self
            .index
            .files
            .get(path)
            .ok_or_else(|| ArchiveError::NoFile(path.to_owned()))?;
        if span.size as u64 > self.limits.member {
            return Err(ArchiveError::OverMemberCap {
                path: path.to_owned(),
                cap: self.limits.member,
            });
        }
        Ok(span)
    }

    /// Loads the files at `paths`, so that [`Archive::read`] serves them. The files not kept yet
    /// are read in one more pass over the packed archive, in the order they lie in the stream;
    /// when every one is kept already, no pass is made.
    ///
    /// The pass finds each file at the offset the walk recorded, so the source must give the
    /// bytes it gave [`Archive::open`]. The pass hashes every byte it reads and then the rest of
    /// the source, and keeps the files only when the digest is the one `open` checked.
    ///
    /// # Errors
    /// [`ArchiveError::NoFile`] and [`ArchiveError::OverMemberCap`] for a path as
    /// [`Archive::read`] gives them, before any pass. A pass whose digest differs fails with the
    /// digest's mismatch. Otherwise a file the pass cannot read whole fails the load with the
    /// gzip stream's failure, or [`ArchiveError::Unreadable`] without one. On any failure none
    /// of the files the pass was reading is kept.
    pub fn load(&mut self, paths: &[String]) -> Result<(), ArchiveError> {
        let mut wanted: Vec<(Span, &str)> = Vec::new();
        for path in paths {
            let span = self.span(path)?;
            if !self.index.kept.contains_key(path.as_str()) {
                wanted.push((span, path));
            }
        }
        if wanted.is_empty() {
            return Ok(());
        }
        wanted.sort_by_key(|(span, _)| span.offset);
        wanted.dedup_by_key(|(span, _)| span.offset);
        self.source.rewind().map_err(|error| packed(&error))?;
        let mut hashing = Hashing::new(&mut *self.source, &self.fingerprint);
        let mut tar = Tar::new(&mut hashing, self.limits.total);
        let mut loaded = Vec::with_capacity(wanted.len());
        let mut short = None;
        let mut at = 0usize;
        for (span, path) in wanted {
            let gap = span.offset - at;
            let mut data = vec![0u8; span.size];
            if tar.skip(gap) < gap || tar.fill(&mut data) < span.size {
                short = Some(tar.failure.take().unwrap_or_else(|| {
                    ArchiveError::Unreadable(format!("{} lies past the end", cut(path)))
                }));
                break;
            }
            at = span.offset + span.size;
            loaded.push((path.to_owned(), data));
        }
        drop(tar);
        hashing.verify(&self.fingerprint)?;
        if let Some(failure) = short {
            return Err(failure);
        }
        self.index.kept.extend(loaded);
        Ok(())
    }

    /// The bytes of the file at `path`, which the walk kept or [`Archive::load`] loaded.
    ///
    /// # Errors
    /// [`ArchiveError::NoFile`] for a path that is not a file of the archive,
    /// [`ArchiveError::OverMemberCap`] for a file over the member bound, and
    /// [`ArchiveError::NotLoaded`] for a file that was not loaded.
    pub fn read(&self, path: &str) -> Result<&[u8], ArchiveError> {
        self.span(path)?;
        self.index
            .kept
            .get(path)
            .map(Vec::as_slice)
            .ok_or_else(|| ArchiveError::NotLoaded(path.to_owned()))
    }
}

#[cfg(test)]
mod tests;
