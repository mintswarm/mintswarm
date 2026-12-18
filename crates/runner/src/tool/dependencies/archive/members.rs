//! The strict walk over an archive's members: the field grammars, what one block says, the state
//! between blocks and the collision check.
//!
//! The walk accepts one form of tar, the one pnpm and Cargo both read in the same way, and
//! refuses everything else. It was compared with pnpm 10.12.1, and with Cargo 1.99 and 1.87 and
//! the `tar` crate 0.4.46 they unpack with. The accepted form:
//!
//! - **Blocks:** whole 512-byte blocks, ended by an all-zero block with nothing but NULs after
//!   it. No other block starts with a NUL.
//! - **Numbers:** the size and the checksum are octal digits, after optional spaces and before at
//!   least one NUL or space; see [`octal`]. The checksum is right.
//! - **Magic:** the ustar magic with version `00`, the GNU magic, or anything else, which then
//!   has no meaning. Only a ustar header may use the prefix field, and only a ustar or GNU header
//!   may be an extension header.
//! - **Types:** `0` and NUL are a file, `5` is a directory without data, `x` and `L` describe the
//!   next member and `g` describes nothing the reader applies. A NUL type whose name field ends
//!   in `/`, which old archivers wrote for a directory, is refused.
//! - **Extension headers:** at most one before a member, of at most [`EXTENSION_CAP`] bytes, and
//!   none before a `g` or the end. [`records`] and [`long_name`] give the grammar of their data.
//! - **Names:** UTF-8 without a NUL, at most [`NAME_CAP`] bytes with components of at most
//!   [`COMPONENT_CAP`], safe under [`unsafety`]. Only a directory's name may end in `/`.
//! - **Dots:** once a name has passed the rules on names, its `.` components are dropped, as pnpm
//!   and Cargo drop them; see [`without_dots`]. The top directory, the path under it and every
//!   later rule, index and lookup use the name without them. Errors show the name as the archive
//!   spells it.
//! - **Paths:** [`Paths`] refuses two members that cannot both be installed as they are spelled,
//!   and accepts a repeated file only when its path and its bytes equal the first copy's.
//!
//! A required top directory means a crate, to which a few more rules apply; see
//! [`Walk::crate_rules`].
//!
//! A decision depends on one block, the data of the extension header before it and the paths so
//! far. Only a repeated file's depends on contents: its digest is compared with the first copy's.
//! The walk therefore reads the tar stream once, in order, and hashes the data of every file it
//! does not keep in place of keeping it.

use std::collections::BTreeMap;
use std::collections::btree_map::Entry;
use std::ops::Bound;

use super::{
    Ambiguity, ArchiveError, Index, Limits, MANIFESTS, Span, Tar, cut, fold, sha256, unsafety,
};

/// The size of a tar block.
const BLOCK: usize = 512;
/// The most bytes an extension header's data may have.
const EXTENSION_CAP: u64 = 1024 * 1024;
/// The most bytes a member's name may have, its top directory and any trailing `/` included.
const NAME_CAP: usize = 512;
/// The most bytes one component of a member's name may have.
const COMPONENT_CAP: usize = 255;
/// The magic and version of a ustar header.
const USTAR: &[u8] = b"ustar\x0000";
/// The magic and version of a GNU header.
const GNU: &[u8] = b"ustar  \0";
/// The mode bits Cargo needs on a directory to unpack the files in it.
const OWNER_ALL: u64 = 0o700;
/// The name of the file Cargo marks an unpacked crate with, which it skips in an archive.
const CARGO_OK: &str = ".cargo-ok";
/// The name pnpm loses: it keeps the files as the keys of a plain JavaScript object.
const PROTO: &str = "__proto__";

/// Walks the members of the tar stream `tar` under every rule, up to its end and the NULs after
/// it, and keeps the data of the files of [`MANIFESTS`] of at most [`Limits::member`] bytes.
///
/// A `top` is the required top directory of a crate; `None` is for an npm package.
/// [`Limits::count`] bounds the members, pax global headers not counted. A stream that ends or
/// fails early reads as ending there; its failure is the caller's to report.
pub(super) fn walk(
    tar: &mut Tar<'_>,
    top: Option<&str>,
    limits: &Limits,
) -> Result<Index, ArchiveError> {
    let mut walk = Walk {
        top: top.map(str::to_owned),
        crate_rules: top.is_some(),
        limit: limits.count,
        count: 0,
        pending: None,
        paths: Paths::default(),
    };
    let mut files = BTreeMap::new();
    let mut kept = BTreeMap::new();
    let mut at = 0usize;
    loop {
        let mut block = [0u8; BLOCK];
        if tar.fill(&mut block) < BLOCK {
            return Err(ambiguous(position(at), Ambiguity::NoEnd));
        }
        let Some(header) = walk.header(&Block(&block), at)? else {
            break;
        };
        let past = || {
            let name = cut(&header.name);
            ArchiveError::Unreadable(format!("member {name:?} lies past the end"))
        };
        // `at` lies a whole block before the end. pnpm computes a member's end in 32 bits, so a
        // member must also stay below 2 GiB; `Limits::total` keeps the whole stream below that.
        let offset = at + BLOCK;
        let size = usize::try_from(header.size).map_err(|_| past())?;
        let padded = size
            .checked_next_multiple_of(BLOCK)
            .and_then(|padded| offset.checked_add(padded))
            .ok_or_else(|| ArchiveError::Unreadable("member size overflows".to_owned()))?;
        // An extension header's data is at most `EXTENSION_CAP` bytes, and a directory has none.
        let keep = match &header.content {
            Content::Extension(_) => true,
            Content::File(path) => {
                MANIFESTS.contains(&path.as_str()) && header.size <= limits.member
            }
            Content::Directory(_) => false,
        };
        let is_file = matches!(header.content, Content::File(_));
        let (data, digest) = if keep {
            let mut data = vec![0u8; size];
            if tar.fill(&mut data) < size {
                return Err(past());
            }
            let digest = is_file.then(|| sha256(&data));
            (Some(data), digest)
        } else {
            let (skipped, digest) = tar.skip_hashing(size);
            if skipped < size {
                return Err(past());
            }
            (None, is_file.then_some(digest))
        };
        match header.content {
            Content::Extension(kind) => {
                walk.extension(kind, header.name, data.as_deref().unwrap_or_default())?;
            }
            Content::File(path) => {
                walk.paths.insert(&header.name, &path, digest)?;
                // A repeat has the first copy's bytes, which stay the ones served.
                if let Some(data) = data {
                    kept.entry(path.clone()).or_insert(data);
                }
                files.entry(path).or_insert(Span { offset, size });
            }
            // The top directory itself has no path to add.
            Content::Directory(path) if path.is_empty() => {}
            Content::Directory(path) => walk.paths.insert(&header.name, &path, None)?,
        }
        // A stream that ends inside the padding has no end block after the member.
        if tar.skip(padded - offset - size) < padded - offset - size {
            return Err(ambiguous(position(padded), Ambiguity::NoEnd));
        }
        at = padded;
    }
    // An archive without a counted member, pax global headers aside, has nothing to read.
    if walk.count == 0 {
        return Err(ArchiveError::Unreadable("empty file".to_owned()));
    }
    if !tar.only_nuls() {
        return Err(ArchiveError::DataAfterEnd);
    }
    Ok(Index {
        files,
        paths: walk.paths,
        kept,
    })
}

/// The refusal of the member `name` for `why`.
fn ambiguous(name: String, why: Ambiguity) -> ArchiveError {
    ArchiveError::Ambiguous { name, why }
}

/// What an error calls a member without a name whose header lies at byte `at`.
fn position(at: usize) -> String {
    format!("member at byte {at}")
}

/// `bytes` up to its first NUL.
fn until_nul(bytes: &[u8]) -> &[u8] {
    bytes
        .iter()
        .position(|byte| *byte == 0)
        .map_or(bytes, |end| &bytes[..end])
}

/// `name`, which [`unsafety`] passed, without its `.` components. Neither its first component nor
/// any other is empty, and its first is not `.`, so what is left is never empty and starts with
/// the same component.
fn without_dots(name: &str) -> String {
    name.split('/')
        .filter(|part| *part != ".")
        .collect::<Vec<_>>()
        .join("/")
}

/// Whether `name` is empty or nothing but slashes, so that it tells no reader which member is
/// meant.
fn is_blank(name: &[u8]) -> bool {
    name.iter().all(|byte| *byte == b'/')
}

/// The number in a header field: optional spaces, at least one octal digit, then at least one NUL
/// or space and nothing else to the field's end. Anything else is `None`.
fn octal(field: &[u8]) -> Option<u64> {
    let start = field.iter().position(|byte| *byte != b' ')?;
    let field = &field[start..];
    let end = field
        .iter()
        .position(|byte| !matches!(byte, b'0'..=b'7'))
        .filter(|end| *end > 0)?;
    let (digits, rest) = field.split_at(end);
    if rest.iter().any(|byte| !matches!(byte, 0 | b' ')) {
        return None;
    }
    digits.iter().try_fold(0u64, |value, digit| {
        value.checked_mul(8)?.checked_add(u64::from(digit - b'0'))
    })
}

/// The number of `digits`, at least one ASCII digit and nothing else.
fn decimal(digits: &[u8]) -> Option<u64> {
    if digits.is_empty() || !digits.iter().all(u8::is_ascii_digit) {
        return None;
    }
    std::str::from_utf8(digits).ok()?.parse().ok()
}

/// One header block, read field by field.
struct Block<'a>(&'a [u8; BLOCK]);

impl Block<'_> {
    /// The name field up to its first NUL.
    fn name(&self) -> &[u8] {
        until_nul(&self.0[..100])
    }

    /// The mode, when the field is a plain number.
    fn mode(&self) -> Option<u64> {
        octal(&self.0[100..108])
    }

    /// The size, when the field is a plain number.
    fn size(&self) -> Option<u64> {
        octal(&self.0[124..136])
    }

    /// The checksum, when the field is a plain number.
    fn checksum(&self) -> Option<u64> {
        octal(&self.0[148..156])
    }

    /// The sum of the block's bytes, with the checksum field read as spaces.
    fn sum(&self) -> u64 {
        let sum = |bytes: &[u8]| bytes.iter().map(|byte| u64::from(*byte)).sum::<u64>();
        sum(&self.0[..148]) + 8 * u64::from(b' ') + sum(&self.0[156..])
    }

    /// The type byte.
    fn kind(&self) -> u8 {
        self.0[156]
    }

    /// The magic and version.
    fn magic(&self) -> &[u8] {
        &self.0[257..265]
    }

    /// The prefix field up to its first NUL, whatever the magic.
    fn prefix(&self) -> &[u8] {
        until_nul(&self.0[345..500])
    }

    /// The name the block gives: its name field, after a ustar header's prefix.
    fn full_name(&self) -> Vec<u8> {
        match self.prefix() {
            prefix if self.magic() == USTAR && !prefix.is_empty() => {
                [prefix, b"/", self.name()].concat()
            }
            _ => self.name().to_vec(),
        }
    }
}

/// A pax record's key and value.
type Record<'a> = (&'a [u8], &'a [u8]);

/// The records of a pax header's data, as keys and values.
///
/// Each is a length in digits without a leading zero, a space, a key that is not empty, `=`, a
/// value and a newline, which is the last byte of that length. The last record ends with the
/// data.
///
/// A newline inside a record is part of it, but a reader that goes by lines would see a record
/// there. It is therefore refused anywhere in a `global` header's record, in a key, in the value
/// of `path` or `size`, and in any other value when the text after it is empty or holds `=`, so
/// could pass for the end of the records or for one of them. Binary attribute values, which hold
/// a newline by chance, are accepted.
fn records(data: &[u8], global: bool) -> Result<Vec<Record<'_>>, Ambiguity> {
    let mut found = Vec::new();
    let mut rest = data;
    while !rest.is_empty() {
        let digits = rest.iter().take_while(|byte| byte.is_ascii_digit()).count();
        let length = decimal(&rest[..digits])
            .filter(|_| rest[0] != b'0')
            .and_then(|length| usize::try_from(length).ok())
            .ok_or(Ambiguity::PaxFrame)?;
        let (record, after) = rest.split_at_checked(length).ok_or(Ambiguity::PaxFrame)?;
        let body = record
            .get(digits..)
            .and_then(|body| body.strip_prefix(b" "))
            .and_then(|body| body.strip_suffix(b"\n"))
            .ok_or(Ambiguity::PaxFrame)?;
        let equals = body
            .iter()
            .position(|byte| *byte == b'=')
            .filter(|equals| *equals > 0)
            .ok_or(Ambiguity::PaxKey)?;
        let (key, value) = (&body[..equals], &body[equals + 1..]);
        if body.contains(&b'\n')
            && (global
                || key.contains(&b'\n')
                || matches!(key, b"path" | b"size")
                || value
                    .split(|byte| *byte == b'\n')
                    .skip(1)
                    .any(|line| line.is_empty() || line.contains(&b'=')))
        {
            return Err(Ambiguity::PaxNewline);
        }
        found.push((key, value));
        rest = after;
    }
    Ok(found)
}

/// The path and the size that the data of an `x` header gives, each at most once.
fn described(data: &[u8]) -> Result<(Option<&[u8]>, Option<u64>), Ambiguity> {
    let (mut path, mut size) = (None, None);
    for (key, value) in records(data, false)? {
        if key == b"path" {
            if path.replace(value).is_some() {
                return Err(Ambiguity::RepeatedPath);
            }
        } else if key == b"size" {
            let value = decimal(value).ok_or(Ambiguity::PaxSize)?;
            if size.replace(value).is_some() {
                return Err(Ambiguity::RepeatedSize);
            }
        }
    }
    Ok((path, size))
}

/// The name in the data of an `L` header: not empty, and with no NUL but one as the last byte.
fn long_name(data: &[u8]) -> Result<&[u8], Ambiguity> {
    let name = data.strip_suffix(b"\0").unwrap_or(data);
    if name.is_empty() || name.contains(&0) {
        return Err(Ambiguity::LongName);
    }
    Ok(name)
}

/// A type of extension header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Extension {
    /// `x`, the pax records of the next member.
    Pax,
    /// `L`, the GNU long name of the next member.
    LongName,
    /// `g`, the pax records of every later member.
    Global,
}

/// An extension header waiting for the member it describes. Its data is read with that member's
/// header, so that an error can name the member.
struct Pending {
    /// Whether the data is pax records or a long name; never [`Extension::Global`].
    kind: Extension,
    /// The extension header's own name.
    name: String,
    /// Its data, at most [`EXTENSION_CAP`] bytes.
    data: Vec<u8>,
}

impl Pending {
    /// The name and the size the header gives the member.
    fn read(&self) -> Result<(Option<&[u8]>, Option<u64>), Ambiguity> {
        match self.kind {
            Extension::LongName => Ok((Some(long_name(&self.data)?), None)),
            _ => described(&self.data),
        }
    }
}

/// What a header stands for. A path is relative to the top directory and has no `.` component.
enum Content {
    /// An extension header, whose data goes to [`Walk::extension`].
    Extension(Extension),
    /// A file, by its path.
    File(String),
    /// A directory, by its path, which is empty for the top directory itself.
    Directory(String),
}

/// One accepted header.
struct Header {
    /// Its name as the archive spells it, for errors.
    name: String,
    /// The size of its data.
    size: u64,
    /// What it stands for.
    content: Content,
}

/// The state between blocks.
struct Walk {
    /// The top directory, once it is known.
    top: Option<String>,
    /// Whether the rules hold that only Cargo needs: no pax global header, which it refuses, no
    /// name with a `.cargo-ok` component, which it skips, and no directory without owner `rwx`,
    /// which it cannot unpack into. An npm package may have all three, and pnpm installs it.
    crate_rules: bool,
    /// The most members.
    limit: usize,
    /// The members so far.
    count: usize,
    /// The extension header before the current block.
    pending: Option<Pending>,
    /// The members' paths so far.
    paths: Paths,
}

impl Walk {
    /// Reads the header `block`, which lies at byte `at`; `None` is the end of the archive.
    fn header(&mut self, block: &Block<'_>, at: usize) -> Result<Option<Header>, ArchiveError> {
        let refuse = |why| Err(ambiguous(self.label(block, at), why));
        if block.0.iter().all(|byte| *byte == 0) {
            return match self.pending {
                Some(_) => refuse(Ambiguity::Dangling),
                None => Ok(None),
            };
        }
        if block.0[0] == 0 {
            return refuse(Ambiguity::LeadingNul);
        }
        let (Some(checksum), Some(size)) = (block.checksum(), block.size()) else {
            return refuse(Ambiguity::Number);
        };
        if checksum != block.sum() {
            return Err(ArchiveError::Unreadable(format!(
                "member {:?} has a wrong header checksum",
                cut(&self.label(block, at))
            )));
        }
        let ustar = block.magic() == USTAR;
        if !ustar && !block.prefix().is_empty() {
            return refuse(Ambiguity::Prefix);
        }
        let extension = match block.kind() {
            b'x' => Extension::Pax,
            b'L' => Extension::LongName,
            b'g' => Extension::Global,
            b'K' => return refuse(Ambiguity::LongLink),
            _ => return self.member(block, at, size).map(Some),
        };
        if !ustar && block.magic() != GNU {
            return refuse(Ambiguity::ExtensionMagic);
        }
        if self.pending.is_some() {
            return refuse(match extension {
                Extension::Global => Ambiguity::Dangling,
                _ => Ambiguity::TwoExtensions,
            });
        }
        if extension == Extension::Global && self.crate_rules {
            return refuse(Ambiguity::GlobalInCrate);
        }
        if size > EXTENSION_CAP {
            return refuse(Ambiguity::ExtensionTooLong);
        }
        Ok(Some(Header {
            name: self.label(block, at),
            size,
            content: Content::Extension(extension),
        }))
    }

    /// Takes the data of the extension header `name`: a global header is checked at once, and
    /// skipped unless it sets a record this reader would have to apply to later members.
    fn extension(
        &mut self,
        kind: Extension,
        name: String,
        data: &[u8],
    ) -> Result<(), ArchiveError> {
        if kind != Extension::Global {
            self.pending = Some(Pending {
                kind,
                name,
                data: data.to_vec(),
            });
            return Ok(());
        }
        let records = match records(data, true) {
            Ok(records) => records,
            Err(why) => return Err(ambiguous(name, why)),
        };
        for (key, _) in records {
            if matches!(key, b"path" | b"linkpath" | b"size") {
                let key = String::from_utf8_lossy(key).into_owned();
                return Err(ArchiveError::GlobalHeader { name, key });
            }
        }
        Ok(())
    }

    /// What an error calls the member whose header is `block`: the name the extension header
    /// before it gives, unless that is blank, else the one the block gives, else the extension
    /// header's own, else its position. Bytes that are not UTF-8 are replaced.
    fn label(&self, block: &Block<'_>, at: usize) -> String {
        let lossy = |bytes: &[u8]| String::from_utf8_lossy(bytes).into_owned();
        if let Some(pending) = &self.pending
            && let Ok((Some(name), _)) = pending.read()
            && !is_blank(name)
        {
            return lossy(name);
        }
        if !block.name().is_empty() {
            return lossy(&block.full_name());
        }
        match &self.pending {
            Some(pending) => pending.name.clone(),
            None => position(at),
        }
    }

    /// Reads a member's header, any but an extension's, under every rule on one member.
    fn member(&mut self, block: &Block<'_>, at: usize, size: u64) -> Result<Header, ArchiveError> {
        self.count += 1;
        if self.count > self.limit {
            return Err(ArchiveError::TooManyMembers(self.limit));
        }
        let label = self.label(block, at);
        let kind = block.kind();
        let is_dir = kind == b'5';
        // Only for this type: the name field of a member with an extension header is often the
        // real name cut short, and may end in `/` by chance.
        if kind == 0 && block.name().ends_with(b"/") {
            return Err(ambiguous(label, Ambiguity::NulDirectory));
        }
        let pending = self.pending.take();
        let (given, given_size) = match pending.as_ref().map(Pending::read) {
            Some(Ok(described)) => described,
            Some(Err(why)) => return Err(ambiguous(label, why)),
            None => (None, None),
        };
        if given_size.is_some_and(|given| given != size) {
            return Err(ambiguous(label, Ambiguity::SizeDiffers));
        }
        let extended = given.is_some();
        let name = given.map_or_else(|| block.full_name(), <[u8]>::to_vec);
        if name.len() > NAME_CAP {
            return Err(ambiguous(label, Ambiguity::NameTooLong));
        }
        let Ok(mut name) = String::from_utf8(name) else {
            return Err(ArchiveError::NotUtf8 { name: label });
        };
        if name.contains('\0') {
            return Err(ambiguous(name, Ambiguity::NulInName));
        }
        if is_dir && name.ends_with('/') {
            name.pop();
        }
        // A blank name says nothing in an error. It breaks one of the next two rules.
        let shown = if is_blank(name.as_bytes()) {
            &label
        } else {
            &name
        };
        // A plain header's name is left to `unsafety`, which refuses the empty component.
        if !is_dir && extended && name.ends_with('/') {
            return Err(ambiguous(shown.clone(), Ambiguity::FileSlash));
        }
        if let Some(why) = unsafety(&name, kind) {
            let name = shown.clone();
            return Err(ArchiveError::Unsafe { name, why });
        }
        if name.split('/').any(|part| part.len() > COMPONENT_CAP) {
            return Err(ambiguous(name, Ambiguity::ComponentTooLong));
        }
        let plain = without_dots(&name);
        let (first, path) = plain.split_once('/').unwrap_or((plain.as_str(), ""));
        let top = self.top.get_or_insert_with(|| first.to_owned());
        if first != top.as_str() || (path.is_empty() && !is_dir) {
            let top = format!("{top}/");
            return Err(ArchiveError::OutsideTop { name, top });
        }
        if is_dir && size != 0 {
            // Some readers skip a directory's data and others read it as the next header.
            return Err(ArchiveError::Unreadable(format!(
                "directory member {:?} has data",
                cut(&name)
            )));
        }
        if self.crate_rules {
            if name.split('/').any(|part| fold(part) == CARGO_OK) {
                return Err(ambiguous(name, Ambiguity::CargoOk));
            }
            if is_dir {
                let Some(mode) = block.mode() else {
                    return Err(ambiguous(name, Ambiguity::Number));
                };
                if mode & OWNER_ALL != OWNER_ALL {
                    return Err(ambiguous(name, Ambiguity::DirectoryMode));
                }
            }
        }
        if !is_dir && path == PROTO {
            return Err(ambiguous(name, Ambiguity::Proto));
        }
        // The path is added to `Paths` by `walk`, once the member's data has been read whole.
        let content = if is_dir {
            Content::Directory(path.to_owned())
        } else {
            Content::File(path.to_owned())
        };
        Ok(Header {
            name,
            size,
            content,
        })
    }
}

/// A member's path as it is spelled, without its `.` components, and the SHA-256 digest of the
/// first copy's bytes when it is a file; `None` is a directory.
#[derive(Debug)]
struct Spelled {
    path: String,
    file: Option<[u8; 32]>,
}

/// Every member's path under the top directory, without its `.` components, by its folded form.
/// A repeated file keeps the entry of its first copy.
///
/// The key is the folded path with `/` replaced by a NUL, which no name holds. A directory's
/// contents then sort directly after the directory; with the `/` kept, `f.js` and `f-a` would sort
/// between `f` and `f/a`.
#[derive(Debug, Default)]
pub(super) struct Paths(BTreeMap<String, Spelled>);

impl Paths {
    /// The key of `path`.
    fn key(path: &str) -> String {
        fold(path).replace('/', "\0")
    }

    /// The member path equal to `path` once case and Unicode normalisation are ignored.
    pub(super) fn find(&self, path: &str) -> Option<&str> {
        // No member has a NUL in its name, and in a key it would pass for a `/`.
        if path.contains('\0') {
            return None;
        }
        self.0
            .get(&Paths::key(path))
            .map(|found| found.path.as_str())
    }

    /// Adds `path`, the path without `.` components of the member `name`, unless it cannot be
    /// installed beside the others as it is spelled: the same path, except for a repeated
    /// directory spelled the same or a repeated file whose path and bytes equal the first copy's;
    /// a file that is also a directory of another member; or a directory that another member
    /// spells differently. `file` is the digest of a file's bytes, and `None` for a directory.
    /// A repeat leaves the map as it is.
    ///
    /// Beside the same key, only the two neighbours in key order are looked at, and they are
    /// enough. Keys that share a folded ancestor lie next to each other, so one neighbour shares
    /// the longest ancestor the new path has in common with any. And the map never holds a
    /// conflict, so a file in it has nothing under it: nothing lies between the file and a new
    /// path under it, nor between a new file and the first path under it. Directories that only
    /// the paths imply are not stored, so a member adds at most one entry.
    fn insert(
        &mut self,
        name: &str,
        path: &str,
        file: Option<[u8; 32]>,
    ) -> Result<(), ArchiveError> {
        let is_file = file.is_some();
        let key = Paths::key(path);
        let refuse = |why| Err(ambiguous(name.to_owned(), why));
        let below = self
            .0
            .range::<str, _>((Bound::Unbounded, Bound::Excluded(key.as_str())))
            .next_back();
        let above = self
            .0
            .range::<str, _>((Bound::Excluded(key.as_str()), Bound::Unbounded))
            .next();
        let under = |inner: &str, outer: &str| {
            inner
                .strip_prefix(outer)
                .is_some_and(|rest| rest.starts_with('\0'))
        };
        let file_below = below.is_some_and(|(other, it)| it.file.is_some() && under(&key, other));
        let file_above = is_file && above.is_some_and(|(other, _)| under(other, &key));
        let respelled = [below, above]
            .into_iter()
            .flatten()
            .any(|(_, other)| spelled_apart(path, &other.path));
        match self.0.entry(key) {
            Entry::Occupied(same) => {
                let same = same.get();
                let repeat = same.path == path
                    && match (same.file, file) {
                        (None, None) => true,
                        (Some(first), Some(copy)) => first == copy,
                        _ => false,
                    };
                if !repeat {
                    return Err(ArchiveError::Collision {
                        name: name.to_owned(),
                        other: same.path.clone(),
                    });
                }
            }
            Entry::Vacant(_) if file_below || file_above => {
                return refuse(Ambiguity::FileAndDirectory);
            }
            Entry::Vacant(_) if respelled => return refuse(Ambiguity::DirectorySpelling),
            Entry::Vacant(free) => {
                free.insert(Spelled {
                    path: path.to_owned(),
                    file,
                });
            }
        }
        Ok(())
    }
}

/// Whether `path` and `other` spell a directory they share, under folding, in different ways.
fn spelled_apart(path: &str, other: &str) -> bool {
    path.split('/')
        .zip(other.split('/'))
        .take_while(|(one, two)| one == two || fold(one) == fold(two))
        .any(|(one, two)| one != two)
}
