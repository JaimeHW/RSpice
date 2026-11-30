//! Block codecs: `XOR+shuffle+LZ4` for float columns, `LZ4` for byte columns, `plain` when LZ4 does
//! not shrink a block.
//!
//! `XOR+shuffle` XORs each value's bits with the previous value's (the first with zero), then writes
//! byte 0 of every value, then byte 1, and so on. Neighbouring samples share their sign, exponent and
//! leading mantissa bits, so the high byte planes become long runs LZ4 compresses well. `plain` is
//! the raw little-endian values, so a reader never pays a transform for incompressible data.
//!
//! A float column every value of which a single-precision float holds exactly (a run kept in
//! single precision, a constant or integral column) is written as f32 values, through the same
//! two codecs at half the width; a reader widens them back to the very same f64 values.

use crate::StoreError;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum Codec {
    Plain = 0,
    XorShuffleLz4 = 1,
    Lz4 = 2,
    /// `plain` over f32 values.
    PlainF32 = 3,
    /// `XOR+shuffle+LZ4` over f32 values.
    XorShuffleLz4F32 = 4,
}

impl Codec {
    pub(crate) fn from_u8(value: u8) -> Option<Self> {
        Some(match value {
            0 => Self::Plain,
            1 => Self::XorShuffleLz4,
            2 => Self::Lz4,
            3 => Self::PlainF32,
            4 => Self::XorShuffleLz4F32,
            _ => return None,
        })
    }
}

/// Largest encoded size of a block of `raw_len` bytes, whichever codec wins.
pub(crate) fn max_encoded_len(raw_len: usize) -> usize {
    lz4_flex::block::get_maximum_output_size(raw_len).max(raw_len)
}

/// XOR each value with its predecessor and split the result into eight byte planes.
fn xor_shuffle(values: &[f64], planes: &mut [u8]) {
    let n = values.len();
    let planes = &mut planes[..n * 8];
    let (p0, rest) = planes.split_at_mut(n);
    let (p1, rest) = rest.split_at_mut(n);
    let (p2, rest) = rest.split_at_mut(n);
    let (p3, rest) = rest.split_at_mut(n);
    let (p4, rest) = rest.split_at_mut(n);
    let (p5, rest) = rest.split_at_mut(n);
    let (p6, p7) = rest.split_at_mut(n);
    let mut previous = 0u64;
    for (i, value) in values.iter().enumerate() {
        let bits = value.to_bits();
        let delta = (bits ^ previous).to_le_bytes();
        previous = bits;
        p0[i] = delta[0];
        p1[i] = delta[1];
        p2[i] = delta[2];
        p3[i] = delta[3];
        p4[i] = delta[4];
        p5[i] = delta[5];
        p6[i] = delta[6];
        p7[i] = delta[7];
    }
}

fn xor_unshuffle(planes: &[u8], out: &mut [f64]) {
    let n = out.len();
    let planes = &planes[..n * 8];
    let (p0, rest) = planes.split_at(n);
    let (p1, rest) = rest.split_at(n);
    let (p2, rest) = rest.split_at(n);
    let (p3, rest) = rest.split_at(n);
    let (p4, rest) = rest.split_at(n);
    let (p5, rest) = rest.split_at(n);
    let (p6, p7) = rest.split_at(n);
    let mut previous = 0u64;
    for (i, value) in out.iter_mut().enumerate() {
        let delta = u64::from_le_bytes([p0[i], p1[i], p2[i], p3[i], p4[i], p5[i], p6[i], p7[i]]);
        previous ^= delta;
        *value = f64::from_bits(previous);
    }
}

/// [`xor_shuffle`] of f32 values: four byte planes.
fn xor_shuffle_f32(values: &[f64], planes: &mut [u8]) {
    let n = values.len();
    let planes = &mut planes[..n * 4];
    let (p0, rest) = planes.split_at_mut(n);
    let (p1, rest) = rest.split_at_mut(n);
    let (p2, p3) = rest.split_at_mut(n);
    let mut previous = 0u32;
    for (i, value) in values.iter().enumerate() {
        let bits = (*value as f32).to_bits();
        let delta = (bits ^ previous).to_le_bytes();
        previous = bits;
        p0[i] = delta[0];
        p1[i] = delta[1];
        p2[i] = delta[2];
        p3[i] = delta[3];
    }
}

fn xor_unshuffle_f32(planes: &[u8], out: &mut [f64]) {
    let n = out.len();
    let planes = &planes[..n * 4];
    let (p0, rest) = planes.split_at(n);
    let (p1, rest) = rest.split_at(n);
    let (p2, p3) = rest.split_at(n);
    let mut previous = 0u32;
    for (i, value) in out.iter_mut().enumerate() {
        previous ^= u32::from_le_bytes([p0[i], p1[i], p2[i], p3[i]]);
        *value = f64::from(f32::from_bits(previous));
    }
}

/// Whether every value is a single-precision float, bit for bit once widened.
fn holds_single(values: &[f64]) -> bool {
    values
        .iter()
        .all(|value| f64::from(*value as f32).to_bits() == value.to_bits())
}

fn write_plain(values: &[f64], out: &mut [u8]) {
    for (chunk, value) in out.chunks_exact_mut(8).zip(values) {
        chunk.copy_from_slice(&value.to_le_bytes());
    }
}

/// Encode a float column into `out` (at least [`max_encoded_len`] bytes); returns the codec chosen
/// and the bytes used. `planes` is scratch of at least `values.len() * 8` bytes. Without
/// `compress` the block is always `plain`.
pub(crate) fn encode_f64(
    values: &[f64],
    planes: &mut [u8],
    out: &mut [u8],
    compress: bool,
) -> (Codec, usize) {
    if holds_single(values) {
        return encode_f32(values, planes, out, compress);
    }
    let raw_len = values.len() * 8;
    let compressed = compress.then(|| {
        xor_shuffle(values, planes);
        lz4_flex::block::compress_into(&planes[..raw_len], out)
    });
    match compressed {
        Some(Ok(len)) if len < raw_len => (Codec::XorShuffleLz4, len),
        _ => {
            write_plain(values, &mut out[..raw_len]);
            (Codec::Plain, raw_len)
        }
    }
}

/// [`encode_f64`] of a column every value of which is a single-precision float.
fn encode_f32(values: &[f64], planes: &mut [u8], out: &mut [u8], compress: bool) -> (Codec, usize) {
    let raw_len = values.len() * 4;
    let compressed = compress.then(|| {
        xor_shuffle_f32(values, planes);
        lz4_flex::block::compress_into(&planes[..raw_len], out)
    });
    match compressed {
        Some(Ok(len)) if len < raw_len => (Codec::XorShuffleLz4F32, len),
        _ => {
            for (chunk, value) in out[..raw_len].chunks_exact_mut(4).zip(values) {
                chunk.copy_from_slice(&(*value as f32).to_le_bytes());
            }
            (Codec::PlainF32, raw_len)
        }
    }
}

/// Encode a byte column into `out` (at least [`max_encoded_len`] bytes).
pub(crate) fn encode_bytes(raw: &[u8], out: &mut [u8], compress: bool) -> (Codec, usize) {
    match compress.then(|| lz4_flex::block::compress_into(raw, out)) {
        Some(Ok(len)) if len < raw.len() => (Codec::Lz4, len),
        _ => {
            out[..raw.len()].copy_from_slice(raw);
            (Codec::Plain, raw.len())
        }
    }
}

/// Decode a float column of `out.len()` values. `planes` is reusable scratch.
pub(crate) fn decode_f64(
    codec: Codec,
    encoded: &[u8],
    out: &mut [f64],
    planes: &mut Vec<u8>,
    offset: u64,
) -> Result<(), StoreError> {
    let raw_len = out.len() * 8;
    match codec {
        Codec::Plain => {
            if encoded.len() != raw_len {
                return Err(StoreError::corrupt(
                    offset,
                    "a plain float block has the wrong length",
                ));
            }
            for (value, chunk) in out.iter_mut().zip(encoded.chunks_exact(8)) {
                *value = f64::from_le_bytes(chunk.try_into().unwrap_or_default());
            }
        }
        Codec::XorShuffleLz4 => {
            if planes.len() < raw_len {
                planes.resize(raw_len, 0);
            }
            let used = lz4_flex::block::decompress_into(encoded, &mut planes[..raw_len])
                .map_err(|_| StoreError::corrupt(offset, "a float block does not decompress"))?;
            if used != raw_len {
                return Err(StoreError::corrupt(
                    offset,
                    "a float block decompresses to the wrong length",
                ));
            }
            xor_unshuffle(&planes[..raw_len], out);
        }
        Codec::PlainF32 => {
            if encoded.len() != out.len() * 4 {
                return Err(StoreError::corrupt(
                    offset,
                    "a plain single-precision block has the wrong length",
                ));
            }
            for (value, chunk) in out.iter_mut().zip(encoded.chunks_exact(4)) {
                *value = f64::from(f32::from_le_bytes(chunk.try_into().unwrap_or_default()));
            }
        }
        Codec::XorShuffleLz4F32 => {
            let raw_len = out.len() * 4;
            if planes.len() < raw_len {
                planes.resize(raw_len, 0);
            }
            let used = lz4_flex::block::decompress_into(encoded, &mut planes[..raw_len])
                .map_err(|_| StoreError::corrupt(offset, "a float block does not decompress"))?;
            if used != raw_len {
                return Err(StoreError::corrupt(
                    offset,
                    "a float block decompresses to the wrong length",
                ));
            }
            xor_unshuffle_f32(&planes[..raw_len], out);
        }
        Codec::Lz4 => {
            return Err(StoreError::corrupt(
                offset,
                "a float block names the byte codec",
            ));
        }
    }
    Ok(())
}

/// Decode a byte column of `out.len()` bytes.
pub(crate) fn decode_bytes(
    codec: Codec,
    encoded: &[u8],
    out: &mut [u8],
    offset: u64,
) -> Result<(), StoreError> {
    match codec {
        Codec::Plain if encoded.len() == out.len() => out.copy_from_slice(encoded),
        Codec::Lz4 => {
            let used = lz4_flex::block::decompress_into(encoded, out)
                .map_err(|_| StoreError::corrupt(offset, "a byte block does not decompress"))?;
            if used != out.len() {
                return Err(StoreError::corrupt(
                    offset,
                    "a byte block decompresses to the wrong length",
                ));
            }
        }
        _ => {
            return Err(StoreError::corrupt(
                offset,
                "a byte block has the wrong codec or length",
            ));
        }
    }
    Ok(())
}
