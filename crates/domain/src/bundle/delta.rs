//! Git's delta format: the base's size and the result's size as varints, then copy opcodes, which
//! copy a range of the base, and insert opcodes, which carry their bytes.

use super::{BundleError, Limit};

/// A delta's declared base size and result size, and the bytes those two varints take.
pub(super) fn sizes(delta: &[u8]) -> Result<(u64, u64, usize), BundleError> {
    let (base, used) = varint(delta)?;
    let (result, more) = varint(&delta[used..])?;
    Ok((base, result, used + more))
}

/// The little-endian base-128 varint at the start of `bytes`, and the bytes it takes.
fn varint(bytes: &[u8]) -> Result<(u64, usize), BundleError> {
    let mut value = 0u64;
    for (index, &byte) in bytes.iter().enumerate() {
        let shift = 7 * index;
        if shift >= 64 {
            return Err(BundleError::Malformed);
        }
        value |= u64::from(byte & 0x7f) << shift;
        if byte & 0x80 == 0 {
            return Ok((value, index + 1));
        }
    }
    Err(BundleError::Malformed)
}

/// The result of applying `delta` to `base`. A declared result size above `object_limit` or
/// `kept_left` is [`BundleError::TooLarge`] before any output is built; a base of another size,
/// a copy outside the base, opcode 0 or a result of another size is [`BundleError::Malformed`].
pub(super) fn apply(
    base: &[u8],
    delta: &[u8],
    object_limit: u64,
    kept_left: u64,
) -> Result<Vec<u8>, BundleError> {
    let (base_size, result_size, used) = sizes(delta)?;
    if result_size > object_limit {
        return Err(BundleError::TooLarge(Limit::Object));
    }
    if result_size > kept_left {
        return Err(BundleError::TooLarge(Limit::Kept));
    }
    if base_size != base.len() as u64 {
        return Err(BundleError::Malformed);
    }
    let result_size = usize::try_from(result_size).map_err(|_| BundleError::Malformed)?;
    let mut out = Vec::with_capacity(result_size);
    let mut ops = delta[used..].iter();
    while let Some(&op) = ops.next() {
        let piece = if op & 0x80 != 0 {
            let mut field = |bits: u8, from: u32| -> Result<usize, BundleError> {
                let mut value = 0usize;
                for bit in 0..u32::from(bits) {
                    if op & (1 << (from + bit)) != 0 {
                        let byte = *ops.next().ok_or(BundleError::Malformed)?;
                        value |= usize::from(byte) << (8 * bit);
                    }
                }
                Ok(value)
            };
            let offset = field(4, 0)?;
            let size = match field(3, 4)? {
                0 => 0x10000,
                size => size,
            };
            let end = offset.checked_add(size).ok_or(BundleError::Malformed)?;
            base.get(offset..end).ok_or(BundleError::Malformed)?
        } else if op != 0 {
            let len = usize::from(op);
            let piece = ops.as_slice().get(..len).ok_or(BundleError::Malformed)?;
            ops = ops.as_slice()[len..].iter();
            piece
        } else {
            return Err(BundleError::Malformed);
        };
        if out.len() + piece.len() > result_size {
            return Err(BundleError::Malformed);
        }
        out.extend_from_slice(piece);
    }
    if out.len() != result_size {
        return Err(BundleError::Malformed);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::{apply, sizes};
    use crate::bundle::{BundleError, Limit};

    const BASE: &[u8] = b"0123456789abcdef";
    const LIMIT: u64 = 1 << 20;

    /// A delta of `base` to `0123` + `xyz` + `cdef`: a copy, an insert and a copy.
    fn delta() -> Vec<u8> {
        vec![16, 11, 0x90, 4, 3, b'x', b'y', b'z', 0x91, 12, 4]
    }

    #[test]
    fn a_delta_copies_and_inserts() {
        assert_eq!(sizes(&delta()).unwrap(), (16, 11, 2));
        assert_eq!(apply(BASE, &delta(), LIMIT, LIMIT).unwrap(), b"0123xyzcdef");
    }

    #[test]
    fn a_copy_of_size_zero_copies_64_kib() {
        let base = vec![7u8; 0x10000];
        let delta = [0x80, 0x80, 0x04, 0x80, 0x80, 0x04, 0x80];
        assert_eq!(apply(&base, &delta, LIMIT, LIMIT).unwrap(), base);
    }

    #[test]
    fn faults_are_malformed() {
        let cases: [&[u8]; 8] = [
            // A base of another size.
            &[15, 3, 3, b'a', b'b', b'c'],
            // A copy past the base's end.
            &[16, 4, 0x91, 14, 4],
            // Opcode 0.
            &[16, 1, 0, 1, b'a'],
            // An insert past the delta's end.
            &[16, 3, 3, b'a'],
            // A result shorter than declared.
            &[16, 4, 3, b'a', b'b', b'c'],
            // A result longer than declared.
            &[16, 2, 3, b'a', b'b', b'c'],
            // A copy whose argument bytes are missing.
            &[16, 4, 0x91, 14],
            // A varint that never ends.
            &[0x80, 0x80],
        ];
        for delta in cases {
            assert_eq!(
                apply(BASE, delta, LIMIT, LIMIT).unwrap_err(),
                BundleError::Malformed,
                "{delta:?}"
            );
        }
        assert_eq!(
            sizes(&[0xff; 11]).unwrap_err(),
            BundleError::Malformed,
            "a varint past 64 bits"
        );
    }

    #[test]
    fn a_huge_declared_result_is_too_large_before_it_is_built() {
        // A few bytes declaring a 200 MiB result.
        let mut huge = vec![16];
        let mut size = 200u64 << 20;
        while size >= 0x80 {
            huge.push((size as u8 & 0x7f) | 0x80);
            size >>= 7;
        }
        huge.push(size as u8);
        huge.extend([0x90, 1]);
        assert_eq!(
            apply(BASE, &huge, 100 << 20, u64::MAX).unwrap_err(),
            BundleError::TooLarge(Limit::Object)
        );
        assert_eq!(
            apply(BASE, &delta(), LIMIT, 10).unwrap_err(),
            BundleError::TooLarge(Limit::Kept)
        );
    }
}
