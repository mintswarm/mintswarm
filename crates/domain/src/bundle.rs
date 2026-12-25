//! A changes bundle's reader: the git bundle a push binds, which `changes_bundle_sha256` in the
//! runner writes as `refs/heads/<branch>` at the pushed commit less `^<base>`, and whether a path
//! prefix such as `.github/workflows/` differs between the bundle's commit and another commit.
//!
//! [`ChangesBundle::read`] reads a v2 bundle's header and its pack once, under fixed limits on
//! the input and on what inflation and delta resolution produce; every exceeded limit is
//! [`BundleError::TooLarge`]. It keeps commits, trees and deltas, hashes every object it resolves,
//! and measures blobs and tags without keeping them.
//!
//! Git writes a bundle as a thin pack, so an object may be a delta against an object of the base,
//! which the bundle leaves out. [`ChangesBundle::prefix_differs`] reads such a base from an
//! [`ObjectSource`] the caller supplies, only when its walk down the prefix needs a tree it does
//! not hold. A base the source does not give as a tree stays unread; a tree the walk still lacks
//! is [`BundleError::MissingObject`], never an answer of no difference.

use std::collections::HashSet;
use std::fmt;
use std::future::Future;

use sha1::{Digest as _, Sha1};

use crate::hosting::RepoReadError;

mod delta;
mod pack;
mod walk;

use pack::{Kind, Pack};

/// The largest object the reader builds or takes, in bytes: an entry's declared size, a delta's
/// declared result size, or a tree from an [`ObjectSource`]. It is GitHub's file size limit.
pub const OBJECT_LIMIT: u64 = 100 << 20;

/// A git object id: the SHA-1 of the object's header and body.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectId([u8; 20]);

impl ObjectId {
    /// The id of these 20 bytes.
    pub const fn new(bytes: [u8; 20]) -> Self {
        Self(bytes)
    }

    /// The id written as 40 lower-case hexadecimal characters, or `None` for any other text.
    pub fn from_hex(text: &str) -> Option<Self> {
        let text = text.as_bytes();
        if text.len() != 40 {
            return None;
        }
        let (pairs, _) = text.as_chunks::<2>();
        let mut bytes = [0; 20];
        for (byte, [high, low]) in bytes.iter_mut().zip(pairs) {
            *byte = (hex_digit(*high)? << 4) | hex_digit(*low)?;
        }
        Some(Self(bytes))
    }

    /// The id's 20 bytes.
    pub const fn as_bytes(&self) -> &[u8; 20] {
        &self.0
    }
}

/// The value of a lower-case hexadecimal digit.
fn hex_digit(digit: u8) -> Option<u8> {
    match digit {
        b'0'..=b'9' => Some(digit - b'0'),
        b'a'..=b'f' => Some(digit - b'a' + 10),
        _ => None,
    }
}

impl fmt::Display for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.iter().try_for_each(|byte| write!(f, "{byte:02x}"))
    }
}

impl fmt::Debug for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ObjectId({self})")
    }
}

/// The id of an object of `kind`, such as `tree`, with `body`: the SHA-1 of
/// `"<kind> <len>\0"` followed by the body.
pub fn object_id(kind: &str, body: &[u8]) -> ObjectId {
    let mut hasher = Sha1::new();
    hasher.update(format!("{kind} {}\0", body.len()).as_bytes());
    hasher.update(body);
    ObjectId(digest_bytes(&hasher.finalize()))
}

/// A SHA-1 digest's 20 bytes.
fn digest_bytes(digest: &[u8]) -> [u8; 20] {
    let mut bytes = [0; 20];
    bytes.copy_from_slice(digest);
    bytes
}

/// A path prefix the walk goes down, such as `.github/workflows/`: `/`-separated segments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathPrefix {
    segments: Vec<Vec<u8>>,
}

impl PathPrefix {
    /// The prefix of `text`: one or more non-empty segments separated by `/`, with an optional
    /// trailing `/`. `None` for an empty text, an empty, `.` or `..` segment, or a NUL.
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.strip_suffix('/').unwrap_or(text);
        if text.is_empty() || text.contains('\0') {
            return None;
        }
        let segments: Vec<Vec<u8>> = text.split('/').map(|s| s.as_bytes().to_vec()).collect();
        if segments
            .iter()
            .any(|segment| matches!(segment.as_slice(), b"" | b"." | b".."))
        {
            return None;
        }
        Some(Self { segments })
    }

    /// The prefix's segments, from the root down.
    pub fn segments(&self) -> impl Iterator<Item = &[u8]> {
        self.segments.iter().map(Vec::as_slice)
    }
}

/// A limit the reader keeps on untrusted bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Limit {
    /// The whole bundle's size.
    Bundle,
    /// The header's size, up to its blank line.
    Header,
    /// One object: an entry's declared size, a delta's declared result size or a source tree,
    /// [`OBJECT_LIMIT`].
    Object,
    /// The bytes inflated over every entry of the pack, blobs included.
    Inflated,
    /// The bytes kept: every delta, and every commit and tree resolved, with a fixed cost for
    /// every entry of the pack and every tree from the source.
    Kept,
    /// The length of a delta chain.
    Depth,
    /// The reads from the object source for one bundle.
    SourceReads,
}

impl fmt::Display for Limit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Bundle => "the bundle size",
            Self::Header => "the header size",
            Self::Object => "the object size",
            Self::Inflated => "the inflated size",
            Self::Kept => "the kept size",
            Self::Depth => "the delta chain depth",
            Self::SourceReads => "the object source reads",
        })
    }
}

/// Why a bundle could not be read, or a prefix not compared. None of these is ever read as an
/// answer of no difference.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BundleError {
    /// The bytes are not a well-formed bundle, pack, delta, commit or tree.
    Malformed,
    /// The bytes end before the header's blank line, the pack's least size, or the pack's last
    /// entry.
    Truncated,
    /// A bundle version other than 2, or a pack version other than 2.
    UnsupportedVersion,
    /// The pack's trailing SHA-1 is not the SHA-1 of the bytes before it.
    Checksum,
    /// A limit on the bytes read or produced was exceeded.
    TooLarge(Limit),
    /// An object the walk needs is neither in the bundle nor given by the source.
    MissingObject(ObjectId),
    /// The source gave a tree that does not hash to the id it was asked for.
    BadSourceObject(ObjectId),
    /// The source failed to read.
    Source(RepoReadError),
}

impl fmt::Display for BundleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed => f.write_str("the bundle is malformed"),
            Self::Truncated => f.write_str("the bundle is truncated"),
            Self::UnsupportedVersion => f.write_str("the bundle or pack version is not supported"),
            Self::Checksum => f.write_str("the pack's checksum does not match"),
            Self::TooLarge(limit) => write!(f, "the bundle exceeds {limit}"),
            Self::MissingObject(id) => write!(f, "object {id} is missing"),
            Self::BadSourceObject(id) => {
                write!(
                    f,
                    "the object source gave a tree that does not hash to {id}"
                )
            }
            Self::Source(error) => write!(f, "the object source failed: {error}"),
        }
    }
}

impl std::error::Error for BundleError {}

/// Where the objects a thin bundle leaves out come from, such as the hosted repository.
pub trait ObjectSource: Send + Sync {
    /// The tree id of commit `commit`, or `None` when the source holds no such commit.
    fn commit_tree(
        &self,
        commit: &ObjectId,
    ) -> impl Future<Output = Result<Option<ObjectId>, RepoReadError>> + Send;

    /// The raw body of tree `tree`, without its object header, or `None` when the source holds
    /// no tree of that id, such as for a blob's id.
    fn tree(
        &self,
        tree: &ObjectId,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, RepoReadError>> + Send;
}

/// The reader's limits on untrusted bytes; [`Limits::FIXED`] is the only value the public API
/// uses.
#[derive(Clone, Copy, Debug)]
struct Limits {
    bundle: u64,
    header: u64,
    object: u64,
    inflated: u64,
    kept: u64,
    depth: u32,
    source_reads: u32,
}

impl Limits {
    /// GitHub's and git's own bounds: GitHub's 2 GiB push and 100 MiB file limits, and git's
    /// largest `pack.depth`, 4095.
    const FIXED: Self = Self {
        bundle: 2 << 30,
        header: 1 << 20,
        object: OBJECT_LIMIT,
        inflated: 4 << 30,
        kept: 512 << 20,
        depth: 4095,
        source_reads: 1024,
    };
}

/// The header line of the only bundle version read.
const V2_SIGNATURE: &[u8] = b"# v2 git bundle";

/// A changes bundle, read: its prerequisites, its one ref and that ref's commit, and the objects
/// of its pack.
#[derive(Debug)]
pub struct ChangesBundle {
    prerequisites: Vec<ObjectId>,
    ref_name: String,
    commit: ObjectId,
    pack: Pack,
    limits: Limits,
    source_reads: u32,
    /// The trees asked for from a source, each asked once per bundle.
    tried: HashSet<ObjectId>,
    /// Where in the thin bases the search for the next one to ask for goes on.
    next_thin: usize,
}

impl ChangesBundle {
    /// Reads a v2 bundle's bytes: its header, then its pack, whose deltas are resolved as far as
    /// the pack goes. The ref's commit must be in the bundle.
    pub fn read(bytes: &[u8]) -> Result<Self, BundleError> {
        Self::read_with(bytes, Limits::FIXED)
    }

    fn read_with(bytes: &[u8], limits: Limits) -> Result<Self, BundleError> {
        if bytes.len() as u64 > limits.bundle {
            return Err(BundleError::TooLarge(Limit::Bundle));
        }
        let (header, pack_bytes) = split_header(bytes, limits.header)?;
        let (prerequisites, ref_name, commit) = read_header(header)?;
        let pack = Pack::read(pack_bytes, limits)?;
        if pack.kind(&commit) != Some(Kind::Commit) {
            return Err(BundleError::Malformed);
        }
        Ok(Self {
            prerequisites,
            ref_name,
            commit,
            pack,
            limits,
            source_reads: 0,
            tried: HashSet::new(),
            next_thin: 0,
        })
    }

    /// The commits the bundle needs and does not hold, in the header's order.
    pub fn prerequisites(&self) -> &[ObjectId] {
        &self.prerequisites
    }

    /// The bundle's one ref, such as `refs/heads/<branch>`.
    pub fn ref_name(&self) -> &str {
        &self.ref_name
    }

    /// The commit the ref points at.
    pub fn commit(&self) -> ObjectId {
        self.commit
    }

    /// The ids the pack's deltas are built on and the pack does not resolve, in pack order:
    /// objects of the base that the bundle leaves out.
    pub fn thin_bases(&self) -> &[ObjectId] {
        self.pack.thin_bases()
    }
}

/// The header's lines, up to its blank line, and the pack after it.
fn split_header(bytes: &[u8], limit: u64) -> Result<(&[u8], &[u8]), BundleError> {
    let mut start = 0;
    loop {
        let Some(len) = bytes[start..].iter().position(|&b| b == b'\n') else {
            return Err(if bytes.len() as u64 > limit {
                BundleError::TooLarge(Limit::Header)
            } else {
                BundleError::Truncated
            });
        };
        let end = start + len;
        if end as u64 >= limit {
            return Err(BundleError::TooLarge(Limit::Header));
        }
        if len == 0 {
            // The header's lines, without the newline that ends the last one.
            return Ok((&bytes[..start.saturating_sub(1)], &bytes[end + 1..]));
        }
        start = end + 1;
    }
}

/// The prerequisites, the one ref and its commit of a header without its blank line.
fn read_header(header: &[u8]) -> Result<(Vec<ObjectId>, String, ObjectId), BundleError> {
    let mut lines = header.split(|&b| b == b'\n');
    // `split_header` found a newline, so there is a first line.
    let signature = lines.next().unwrap_or_default();
    if signature != V2_SIGNATURE {
        return Err(if is_signature(signature) {
            BundleError::UnsupportedVersion
        } else {
            BundleError::Malformed
        });
    }
    let mut prerequisites = Vec::new();
    let mut refs = Vec::new();
    for line in lines {
        let line = std::str::from_utf8(line).map_err(|_| BundleError::Malformed)?;
        if let Some(rest) = line.strip_prefix('-') {
            let (hex, comment) = rest.split_at_checked(40).ok_or(BundleError::Malformed)?;
            if !(comment.is_empty() || comment.starts_with(' ')) {
                return Err(BundleError::Malformed);
            }
            prerequisites.push(ObjectId::from_hex(hex).ok_or(BundleError::Malformed)?);
        } else {
            let (hex, name) = line.split_once(' ').ok_or(BundleError::Malformed)?;
            let id = ObjectId::from_hex(hex).ok_or(BundleError::Malformed)?;
            refs.push((id, name.to_owned()));
        }
    }
    let [(commit, ref_name)] = <[_; 1]>::try_from(refs).map_err(|_| BundleError::Malformed)?;
    let branch = ref_name.strip_prefix("refs/heads/");
    if branch.is_none_or(str::is_empty) {
        return Err(BundleError::Malformed);
    }
    Ok((prerequisites, ref_name, commit))
}

/// Whether `line` is a bundle signature of any version, `# v<digits> git bundle`.
fn is_signature(line: &[u8]) -> bool {
    line.strip_prefix(b"# v")
        .and_then(|rest| rest.strip_suffix(b" git bundle"))
        .is_some_and(|digits| !digits.is_empty() && digits.iter().all(u8::is_ascii_digit))
}

#[cfg(test)]
mod tests {
    use super::{BundleError, ChangesBundle, ObjectId, PathPrefix, object_id};
    use crate::bundle::pack::testing::{Entry, bundle, pack};

    const ID: &str = "0123456789abcdef0123456789abcdef01234567";

    fn header(lines: &str) -> Vec<u8> {
        let mut bytes = lines.as_bytes().to_vec();
        bytes.extend(pack(&[Entry::Whole(1, b"tree x\n".to_vec())]));
        bytes
    }

    #[test]
    fn ids_read_and_write_lower_case_hex() {
        let id = ObjectId::from_hex(ID).unwrap();
        assert_eq!(id.to_string(), ID);
        assert_eq!(ObjectId::from_hex(&ID.to_uppercase()), None);
        assert_eq!(ObjectId::from_hex(&ID[1..]), None);
        assert_eq!(
            object_id("blob", b"").to_string(),
            "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"
        );
    }

    #[test]
    fn prefixes_refuse_unnameable_segments() {
        let prefix = PathPrefix::parse(".github/workflows/").unwrap();
        assert_eq!(
            prefix.segments().collect::<Vec<_>>(),
            [&b".github"[..], b"workflows"]
        );
        assert_eq!(PathPrefix::parse(".github/workflows"), Some(prefix));
        for text in ["", "/", "a//b", "/a", "./a", "a/..", "a\0b", "a//"] {
            assert_eq!(PathPrefix::parse(text), None, "{text:?}");
        }
    }

    #[test]
    fn a_header_gives_its_prerequisites_and_ref() {
        let commit = object_id("commit", b"tree x\n");
        let bytes = bundle(
            &format!("-{ID} a comment\n-{ID}\n{commit} refs/heads/job\n"),
            &[Entry::Whole(1, b"tree x\n".to_vec())],
        );
        let read = ChangesBundle::read(&bytes).unwrap();
        let prerequisite = ObjectId::from_hex(ID).unwrap();
        assert_eq!(read.prerequisites(), [prerequisite, prerequisite]);
        assert_eq!(read.ref_name(), "refs/heads/job");
        assert_eq!(read.commit(), commit);
        assert!(read.thin_bases().is_empty());
    }

    #[test]
    fn header_faults_are_classed() {
        let commit = object_id("commit", b"tree x\n");
        let cases = [
            ("# v2 git bundle\n".to_owned(), BundleError::Truncated),
            (
                format!("# v2 git bundle\n{commit} refs/heads/job\n"),
                BundleError::Truncated,
            ),
            (
                format!("# v3 git bundle\n@object-format=sha1\n{commit} refs/heads/job\n\n"),
                BundleError::UnsupportedVersion,
            ),
            (
                format!("# v12 git bundle\n{commit} refs/heads/job\n\n"),
                BundleError::UnsupportedVersion,
            ),
            (
                format!("# v2 git bundles\n{commit} refs/heads/job\n\n"),
                BundleError::Malformed,
            ),
            (
                format!("# v2 git bundle\n@object-format=sha1\n{commit} refs/heads/job\n\n"),
                BundleError::Malformed,
            ),
            (
                format!(
                    "# v2 git bundle\n-{}\n{commit} refs/heads/job\n\n",
                    &ID[..39]
                ),
                BundleError::Malformed,
            ),
            (
                format!("# v2 git bundle\n-{ID}x\n{commit} refs/heads/job\n\n"),
                BundleError::Malformed,
            ),
            ("# v2 git bundle\n\n".to_owned(), BundleError::Malformed),
            (
                format!("# v2 git bundle\n{commit} refs/heads/a\n{commit} refs/heads/b\n\n"),
                BundleError::Malformed,
            ),
            (
                format!("# v2 git bundle\n{commit} refs/tags/v1\n\n"),
                BundleError::Malformed,
            ),
            (
                format!("# v2 git bundle\n{commit} refs/heads/\n\n"),
                BundleError::Malformed,
            ),
            (
                format!("# v2 git bundle\n{ID} refs/heads/job\n\n"),
                BundleError::Malformed,
            ),
        ];
        for (lines, expected) in cases {
            let bytes = if lines.ends_with("\n\n") {
                header(&lines)
            } else {
                lines.as_bytes().to_vec()
            };
            assert_eq!(
                ChangesBundle::read(&bytes).unwrap_err(),
                expected,
                "{lines:?}"
            );
        }
    }

    #[test]
    fn a_header_past_its_limit_is_too_large() {
        let mut limits = super::Limits::FIXED;
        limits.header = 64;
        let commit = object_id("commit", b"tree x\n");
        let lines = format!("# v2 git bundle\n-{ID}\n{commit} refs/heads/job\n\n");
        assert_eq!(
            ChangesBundle::read_with(&header(&lines), limits).unwrap_err(),
            BundleError::TooLarge(super::Limit::Header)
        );
        limits.header = 1 << 20;
        limits.bundle = 16;
        assert_eq!(
            ChangesBundle::read_with(&header(&lines), limits).unwrap_err(),
            BundleError::TooLarge(super::Limit::Bundle)
        );
    }
}
