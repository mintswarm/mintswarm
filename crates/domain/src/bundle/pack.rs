//! A v2 pack's index: every entry inflated once under the reader's limits, commits and trees kept
//! and hashed, blobs and tags measured and dropped, and deltas resolved by a worklist that applies
//! each delta at most once.
//!
//! A delta is indexed under its base: the base entry's offset for an OFS delta, the base id for a
//! REF delta. Resolving a commit or tree takes, once, the deltas indexed under its offset and its
//! id, applies each, and resolves their results in turn. A REF delta whose base the pack does not
//! resolve stays indexed under that id, a thin base, until [`Pack::add_tree`] gives the base.

use std::collections::{HashMap, HashSet};

use flate2::{Decompress, FlushDecompress, Status};
use sha1::{Digest as _, Sha1};

use super::{BundleError, Limit, Limits, ObjectId, delta, digest_bytes, object_id};

/// The kinds of object the pack keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Commit,
    Tree,
}

impl Kind {
    /// The kind's name in an object header.
    fn name(self) -> &'static str {
        match self {
            Self::Commit => "commit",
            Self::Tree => "tree",
        }
    }
}

/// A delta waiting for its base: its own entry's offset and its inflated bytes.
#[derive(Debug)]
struct Delta {
    offset: u64,
    data: Vec<u8>,
}

/// An object resolved and not yet searched for the deltas built on it.
struct Queued {
    /// Its entry's offset, or `None` for an object that came from the object source.
    offset: Option<u64>,
    id: ObjectId,
    depth: u32,
}

/// The pack's objects, resolved and waiting.
#[derive(Debug)]
pub(super) struct Pack {
    limits: Limits,
    objects: HashMap<ObjectId, (Kind, Vec<u8>)>,
    by_offset: HashMap<u64, Vec<Delta>>,
    by_id: HashMap<ObjectId, Vec<Delta>>,
    thin: Vec<ObjectId>,
    kept: u64,
    /// How many deltas were applied and objects popped, for the worklist's tests.
    #[cfg(test)]
    applied: usize,
    #[cfg(test)]
    popped: usize,
}

/// The pack entry types.
const COMMIT: u8 = 1;
const TREE: u8 = 2;
const BLOB: u8 = 3;
const TAG: u8 = 4;
const OFS_DELTA: u8 = 6;
const REF_DELTA: u8 = 7;

/// The size of an inflation chunk.
const CHUNK: usize = 64 << 10;

/// The bytes every entry, and every tree from the object source, counts toward the kept limit
/// besides its own bytes: more than the reader's bookkeeping for it (its offset, its queue slot
/// and its index or map slot), so that a pack of many tiny or empty entries reaches the limit as
/// a pack of large ones does.
pub(super) const ENTRY_COST: u64 = 64;

impl Pack {
    /// Reads and resolves the pack in `bytes`, which must be all of it, its trailer included.
    pub(super) fn read(bytes: &[u8], limits: Limits) -> Result<Self, BundleError> {
        if bytes.len() < 32 {
            return Err(BundleError::Truncated);
        }
        let (body, trailer) = bytes.split_at(bytes.len() - 20);
        if digest_bytes(&Sha1::digest(body)) != trailer {
            return Err(BundleError::Checksum);
        }
        if &body[..4] != b"PACK" {
            return Err(BundleError::Malformed);
        }
        if body[4..8] != [0, 0, 0, 2] {
            return Err(BundleError::UnsupportedVersion);
        }
        let count = u64::from(u32::from_be_bytes([body[8], body[9], body[10], body[11]]));
        if count > (body.len() - 12) as u64 {
            return Err(BundleError::Malformed);
        }
        let mut pack = Self {
            limits,
            objects: HashMap::new(),
            by_offset: HashMap::new(),
            by_id: HashMap::new(),
            thin: Vec::new(),
            kept: 0,
            #[cfg(test)]
            applied: 0,
            #[cfg(test)]
            popped: 0,
        };
        let mut reader = Reader {
            body,
            pos: 12,
            inflated: 0,
            limits,
        };
        let mut starts = HashSet::new();
        let mut dropped = Vec::new();
        let mut ref_bases = Vec::new();
        let mut queue = Vec::new();
        for _ in 0..count {
            pack.keep(ENTRY_COST)?;
            let offset = reader.pos as u64;
            starts.insert(offset);
            match reader.entry(&starts)? {
                Read::Whole(kind, data) => {
                    pack.keep(data.len() as u64)?;
                    let id = object_id(kind.name(), &data);
                    pack.objects.insert(id, (kind, data));
                    queue.push(Queued {
                        offset: Some(offset),
                        id,
                        depth: 0,
                    });
                }
                Read::Dropped => dropped.push(offset),
                Read::Ofs(base, data) => {
                    pack.keep(data.len() as u64)?;
                    let delta = Delta { offset, data };
                    pack.by_offset.entry(base).or_default().push(delta);
                }
                Read::Ref(base, data) => {
                    pack.keep(data.len() as u64)?;
                    ref_bases.push(base);
                    let delta = Delta { offset, data };
                    pack.by_id.entry(base).or_default().push(delta);
                }
            }
        }
        if reader.pos != body.len() {
            return Err(BundleError::Malformed);
        }
        for offset in dropped {
            pack.by_offset.remove(&offset);
        }
        pack.resolve(queue)?;
        let mut seen = HashSet::new();
        pack.thin = ref_bases
            .into_iter()
            .filter(|base| pack.by_id.contains_key(base) && seen.insert(*base))
            .collect();
        Ok(pack)
    }

    /// The kind of object `id`, when the pack holds it resolved.
    pub(super) fn kind(&self, id: &ObjectId) -> Option<Kind> {
        self.objects.get(id).map(|(kind, _)| *kind)
    }

    /// The kind and body of object `id`, when the pack holds it resolved.
    pub(super) fn get(&self, id: &ObjectId) -> Option<(Kind, &[u8])> {
        self.objects
            .get(id)
            .map(|(kind, body)| (*kind, body.as_slice()))
    }

    /// The thin bases, in pack order: the ids REF deltas were built on that the pack itself did
    /// not resolve.
    pub(super) fn thin_bases(&self) -> &[ObjectId] {
        &self.thin
    }

    /// Whether deltas still wait on base `id`.
    pub(super) fn waits_on(&self, id: &ObjectId) -> bool {
        self.by_id.contains_key(id)
    }

    /// Adds tree `id` with `body`, which hashes to it, from the object source, and resolves the
    /// deltas built on it.
    pub(super) fn add_tree(&mut self, id: ObjectId, body: Vec<u8>) -> Result<(), BundleError> {
        self.keep(ENTRY_COST + body.len() as u64)?;
        self.objects.insert(id, (Kind::Tree, body));
        self.resolve(vec![Queued {
            offset: None,
            id,
            depth: 0,
        }])
    }

    /// Counts `len` more kept bytes, or [`BundleError::TooLarge`] past the kept limit.
    fn keep(&mut self, len: u64) -> Result<(), BundleError> {
        self.kept += len;
        if self.kept > self.limits.kept {
            return Err(BundleError::TooLarge(Limit::Kept));
        }
        Ok(())
    }

    /// Resolves the objects in `queue` and every delta built on them, each delta once.
    fn resolve(&mut self, mut queue: Vec<Queued>) -> Result<(), BundleError> {
        while let Some(next) = queue.pop() {
            #[cfg(test)]
            {
                self.popped += 1;
            }
            let mut deltas = self.by_id.remove(&next.id).unwrap_or_default();
            if let Some(offset) = next.offset {
                deltas.extend(self.by_offset.remove(&offset).unwrap_or_default());
            }
            if deltas.is_empty() {
                continue;
            }
            let depth = next.depth + 1;
            if depth > self.limits.depth {
                return Err(BundleError::TooLarge(Limit::Depth));
            }
            let Some((kind, base)) = self.objects.get(&next.id) else {
                continue;
            };
            let kind = *kind;
            let mut results = Vec::with_capacity(deltas.len());
            let mut kept = self.kept;
            for delta in deltas {
                let left = self.limits.kept.saturating_sub(kept);
                let body = delta::apply(base, &delta.data, self.limits.object, left)?;
                kept += body.len() as u64;
                results.push((delta.offset, body));
            }
            self.kept = kept;
            for (offset, body) in results {
                #[cfg(test)]
                {
                    self.applied += 1;
                }
                let id = object_id(kind.name(), &body);
                self.objects.insert(id, (kind, body));
                queue.push(Queued {
                    offset: Some(offset),
                    id,
                    depth,
                });
            }
        }
        Ok(())
    }
}

/// An entry as read.
enum Read {
    /// A commit or tree, inflated.
    Whole(Kind, Vec<u8>),
    /// A blob or tag, measured and dropped.
    Dropped,
    /// An OFS delta: its base entry's offset and its bytes.
    Ofs(u64, Vec<u8>),
    /// A REF delta: its base id and its bytes.
    Ref(ObjectId, Vec<u8>),
}

/// The pack's entries, read in order.
struct Reader<'a> {
    /// The pack without its trailer.
    body: &'a [u8],
    pos: usize,
    inflated: u64,
    limits: Limits,
}

impl Reader<'_> {
    /// The next byte, or [`BundleError::Truncated`] at the end.
    fn byte(&mut self) -> Result<u8, BundleError> {
        let byte = *self.body.get(self.pos).ok_or(BundleError::Truncated)?;
        self.pos += 1;
        Ok(byte)
    }

    /// The entry at the reader's position; `starts` holds every entry's offset so far, its own
    /// included.
    fn entry(&mut self, starts: &HashSet<u64>) -> Result<Read, BundleError> {
        let offset = self.pos as u64;
        let mut byte = self.byte()?;
        let kind = (byte >> 4) & 7;
        let mut size = u64::from(byte & 0x0f);
        let mut shift = 4;
        while byte & 0x80 != 0 {
            byte = self.byte()?;
            if shift > 57 {
                return Err(BundleError::Malformed);
            }
            size |= u64::from(byte & 0x7f) << shift;
            shift += 7;
        }
        if size > self.limits.object {
            return Err(BundleError::TooLarge(Limit::Object));
        }
        match kind {
            COMMIT | TREE => {
                let kind = if kind == COMMIT {
                    Kind::Commit
                } else {
                    Kind::Tree
                };
                Ok(Read::Whole(kind, self.inflate(size, true)?))
            }
            BLOB | TAG => {
                self.inflate(size, false)?;
                Ok(Read::Dropped)
            }
            OFS_DELTA => {
                let mut byte = self.byte()?;
                let mut back = u64::from(byte & 0x7f);
                while byte & 0x80 != 0 {
                    byte = self.byte()?;
                    back = back
                        .checked_add(1)
                        .and_then(|back| back.checked_mul(128))
                        .ok_or(BundleError::Malformed)?
                        | u64::from(byte & 0x7f);
                }
                let base = offset.checked_sub(back).ok_or(BundleError::Malformed)?;
                if back == 0 || !starts.contains(&base) {
                    return Err(BundleError::Malformed);
                }
                Ok(Read::Ofs(base, self.delta(size)?))
            }
            REF_DELTA => {
                let end = self.pos + 20;
                let id = self.body.get(self.pos..end).ok_or(BundleError::Truncated)?;
                let id = ObjectId(digest_bytes(id));
                self.pos = end;
                Ok(Read::Ref(id, self.delta(size)?))
            }
            _ => Err(BundleError::Malformed),
        }
    }

    /// A delta of declared size `size`, inflated, with its declared result size checked.
    fn delta(&mut self, size: u64) -> Result<Vec<u8>, BundleError> {
        let data = self.inflate(size, true)?;
        let (_, result, _) = delta::sizes(&data)?;
        if result > self.limits.object {
            return Err(BundleError::TooLarge(Limit::Object));
        }
        Ok(data)
    }

    /// Inflates the zlib stream at the reader's position, which must give exactly `size` bytes;
    /// they are returned when `keep`, and only counted otherwise.
    fn inflate(&mut self, size: u64, keep: bool) -> Result<Vec<u8>, BundleError> {
        let mut stream = Decompress::new(true);
        let input = &self.body[self.pos..];
        let mut chunk = vec![0; CHUNK];
        let mut out = Vec::new();
        loop {
            let (before_in, before_out) = (stream.total_in(), stream.total_out());
            let consumed = usize::try_from(before_in).map_err(|_| BundleError::Malformed)?;
            let status = stream
                .decompress(&input[consumed..], &mut chunk, FlushDecompress::None)
                .map_err(|_| BundleError::Malformed)?;
            let produced = stream.total_out() - before_out;
            self.inflated += produced;
            if self.inflated > self.limits.inflated {
                return Err(BundleError::TooLarge(Limit::Inflated));
            }
            if stream.total_out() > size {
                return Err(BundleError::Malformed);
            }
            if keep {
                out.extend_from_slice(&chunk[..produced as usize]);
            }
            match status {
                Status::StreamEnd => break,
                Status::Ok | Status::BufError => {
                    if produced == 0 && stream.total_in() == before_in {
                        return Err(if consumed == input.len() {
                            BundleError::Truncated
                        } else {
                            BundleError::Malformed
                        });
                    }
                }
            }
        }
        if stream.total_out() != size {
            return Err(BundleError::Malformed);
        }
        self.pos += usize::try_from(stream.total_in()).map_err(|_| BundleError::Malformed)?;
        Ok(out)
    }
}

/// Packs built in memory, for the reader's unit tests.
#[cfg(test)]
pub(crate) mod testing {
    use std::io::Write as _;

    use flate2::Compression;
    use flate2::write::ZlibEncoder;
    use sha1::{Digest as _, Sha1};

    use crate::bundle::ObjectId;

    /// An entry to write.
    pub(crate) enum Entry {
        /// A whole object of a pack type, such as 1 for a commit, and its body.
        Whole(u8, Vec<u8>),
        /// An OFS delta against the entry at this index, and its bytes.
        Ofs(usize, Vec<u8>),
        /// A REF delta against this id, and its bytes.
        Ref(ObjectId, Vec<u8>),
    }

    /// An entry's type and size header.
    pub(crate) fn entry_header(kind: u8, size: usize) -> Vec<u8> {
        let mut size = size as u64;
        let mut byte = (kind << 4) | (size as u8 & 0x0f);
        size >>= 4;
        let mut out = Vec::new();
        while size != 0 {
            out.push(byte | 0x80);
            byte = size as u8 & 0x7f;
            size >>= 7;
        }
        out.push(byte);
        out
    }

    /// `bytes`, zlib-compressed.
    pub(crate) fn deflate(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    /// A v2 pack of `entries`, with its trailer.
    pub(crate) fn pack(entries: &[Entry]) -> Vec<u8> {
        let mut out = b"PACK\0\0\0\x02".to_vec();
        out.extend((entries.len() as u32).to_be_bytes());
        let mut offsets = Vec::new();
        for entry in entries {
            let offset = out.len();
            offsets.push(offset);
            match entry {
                Entry::Whole(kind, body) => {
                    out.extend(entry_header(*kind, body.len()));
                    out.extend(deflate(body));
                }
                Entry::Ofs(base, data) => {
                    out.extend(entry_header(6, data.len()));
                    let mut back = (offset - offsets[*base]) as u64;
                    let mut bytes = vec![(back & 0x7f) as u8];
                    back >>= 7;
                    while back != 0 {
                        back -= 1;
                        bytes.push(0x80 | (back & 0x7f) as u8);
                        back >>= 7;
                    }
                    bytes.reverse();
                    out.extend(bytes);
                    out.extend(deflate(data));
                }
                Entry::Ref(base, data) => {
                    out.extend(entry_header(7, data.len()));
                    out.extend(base.as_bytes());
                    out.extend(deflate(data));
                }
            }
        }
        let trailer = Sha1::digest(&out);
        out.extend(trailer.iter());
        out
    }

    /// A v2 bundle: the signature, the header `lines`, the blank line and a pack of `entries`.
    pub(crate) fn bundle(lines: &str, entries: &[Entry]) -> Vec<u8> {
        let mut out = format!("# v2 git bundle\n{lines}\n").into_bytes();
        out.extend(pack(entries));
        out
    }

    /// A varint of `value`.
    fn varint(mut value: usize, out: &mut Vec<u8>) {
        while value >= 0x80 {
            out.push((value as u8 & 0x7f) | 0x80);
            value >>= 7;
        }
        out.push(value as u8);
    }

    /// A delta from `base` to `result` made of inserts alone.
    pub(crate) fn delta(base: &[u8], result: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        varint(base.len(), &mut out);
        varint(result.len(), &mut out);
        for piece in result.chunks(127) {
            out.push(piece.len() as u8);
            out.extend(piece);
        }
        out
    }

    /// A tree body of `entries`: mode, name and id.
    pub(crate) fn tree(entries: &[(&str, &str, ObjectId)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (mode, name, id) in entries {
            out.extend(format!("{mode} {name}\0").as_bytes());
            out.extend(id.as_bytes());
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::testing::{Entry, delta, pack, tree};
    use super::{ENTRY_COST, Kind, Pack};
    use crate::bundle::{BundleError, Limit, Limits, object_id};

    fn blob_tree(content: &str) -> Vec<u8> {
        tree(&[("100644", "a", object_id("blob", content.as_bytes()))])
    }

    #[test]
    fn a_reverse_ordered_chain_applies_each_delta_once() {
        let trees: Vec<Vec<u8>> = (0..4).map(|n| blob_tree(&n.to_string())).collect();
        let ids: Vec<_> = trees.iter().map(|body| object_id("tree", body)).collect();
        let entries = [
            Entry::Ref(ids[2], delta(&trees[2], &trees[3])),
            Entry::Ref(ids[1], delta(&trees[1], &trees[2])),
            Entry::Ref(ids[0], delta(&trees[0], &trees[1])),
            Entry::Whole(2, trees[0].clone()),
        ];
        let pack = Pack::read(&pack(&entries), Limits::FIXED).unwrap();
        for id in &ids {
            assert_eq!(pack.kind(id), Some(Kind::Tree));
        }
        assert_eq!(pack.applied, 3);
        assert_eq!(pack.popped, 4);
        assert!(pack.thin_bases().is_empty());
    }

    #[test]
    fn ofs_deltas_build_on_resolved_deltas() {
        let trees: Vec<Vec<u8>> = (0..3).map(|n| blob_tree(&n.to_string())).collect();
        let thin = object_id("tree", &trees[0]);
        let entries = [
            Entry::Ref(thin, delta(&trees[0], &trees[1])),
            Entry::Ofs(0, delta(&trees[1], &trees[2])),
        ];
        let mut pack = Pack::read(&pack(&entries), Limits::FIXED).unwrap();
        assert_eq!(pack.thin_bases(), [thin]);
        assert!(pack.waits_on(&thin));
        pack.add_tree(thin, trees[0].clone()).unwrap();
        let last = object_id("tree", &trees[2]);
        assert_eq!(pack.get(&last), Some((Kind::Tree, trees[2].as_slice())));
        assert!(!pack.waits_on(&thin));
    }

    #[test]
    fn deltas_on_blobs_are_never_applied() {
        let blob = b"some blob".to_vec();
        let entries = [
            Entry::Whole(3, blob.clone()),
            Entry::Ofs(0, delta(&blob, b"another blob")),
        ];
        let pack = Pack::read(&pack(&entries), Limits::FIXED).unwrap();
        assert_eq!(pack.applied, 0);
        assert!(pack.objects.is_empty());
        assert!(pack.by_offset.is_empty());
    }

    #[test]
    fn the_total_inflation_cap_is_too_large() {
        let mut limits = Limits::FIXED;
        limits.inflated = 100;
        let entries: Vec<Entry> = (0..3).map(|_| Entry::Whole(3, vec![b'x'; 40])).collect();
        assert_eq!(
            Pack::read(&pack(&entries), limits).unwrap_err(),
            BundleError::TooLarge(Limit::Inflated)
        );
        limits.inflated = 120;
        Pack::read(&pack(&entries), limits).unwrap();
    }

    #[test]
    fn resolved_trees_count_toward_the_kept_cap() {
        let small = blob_tree("0");
        let large = tree(&[
            ("100644", "a", object_id("blob", b"0")),
            ("100644", "b", object_id("blob", b"1")),
            ("100644", "c", object_id("blob", b"2")),
        ]);
        let change = delta(&small, &large);
        let entries = [
            Entry::Whole(2, small.clone()),
            Entry::Ofs(0, change.clone()),
        ];
        let mut limits = Limits::FIXED;
        // Room for the two entries, the whole tree and the delta, but not for the delta's result.
        limits.kept = 2 * ENTRY_COST + (small.len() + change.len() + large.len() - 1) as u64;
        assert_eq!(
            Pack::read(&pack(&entries), limits).unwrap_err(),
            BundleError::TooLarge(Limit::Kept)
        );
        limits.kept += 1;
        Pack::read(&pack(&entries), limits).unwrap();
    }

    #[test]
    fn many_empty_entries_reach_the_kept_cap() {
        let mut limits = Limits::FIXED;
        limits.kept = 10 * ENTRY_COST;
        let empty_trees: Vec<Entry> = (0..11).map(|_| Entry::Whole(2, Vec::new())).collect();
        let empty_blobs: Vec<Entry> = (0..11).map(|_| Entry::Whole(3, Vec::new())).collect();
        for entries in [empty_trees, empty_blobs] {
            assert_eq!(
                Pack::read(&pack(&entries), limits).unwrap_err(),
                BundleError::TooLarge(Limit::Kept)
            );
            Pack::read(&pack(&entries[..10]), limits).unwrap();
        }
    }

    #[test]
    fn a_chain_past_the_depth_cap_is_too_large() {
        let trees: Vec<Vec<u8>> = (0..5).map(|n| blob_tree(&n.to_string())).collect();
        let mut entries = vec![Entry::Whole(2, trees[0].clone())];
        for n in 1..5 {
            entries.push(Entry::Ofs(n - 1, delta(&trees[n - 1], &trees[n])));
        }
        let mut limits = Limits::FIXED;
        limits.depth = 3;
        assert_eq!(
            Pack::read(&pack(&entries), limits).unwrap_err(),
            BundleError::TooLarge(Limit::Depth)
        );
        limits.depth = 4;
        Pack::read(&pack(&entries), limits).unwrap();
    }

    #[test]
    fn an_entry_above_the_object_cap_is_too_large() {
        let mut limits = Limits::FIXED;
        limits.object = 10;
        let entries = [Entry::Whole(3, vec![b'x'; 11])];
        assert_eq!(
            Pack::read(&pack(&entries), limits).unwrap_err(),
            BundleError::TooLarge(Limit::Object)
        );
    }
}
