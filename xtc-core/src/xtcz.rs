use std::fmt;

/// Magic bytes at the start of an XTCZ file.
pub const XTCZ_MAGIC: [u8; 4] = *b"XTZ4";
/// Uncompressed block size used by the XTCZ framing.
pub const BLOCK_SIZE: usize = 4096;

/// Errors returned by [`unwrap`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum XtczError {
    /// The input does not start with the `XTZ4` magic.
    BadMagic,
    /// The input ends before the declared data is complete.
    Truncated,
    /// An LZ4 block could not be decompressed.
    Lz4,
}

impl fmt::Display for XtczError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            XtczError::BadMagic => write!(f, "not an XTCZ file (no XTZ4 header)"),
            XtczError::Truncated => write!(f, "XTCZ: truncated"),
            XtczError::Lz4 => write!(f, "XTCZ: LZ4 decompression failed"),
        }
    }
}

impl std::error::Error for XtczError {}

/// Wrap `data` (an XTC/XTCH file) as XTCZ: `XTZ4` magic, u32 LE total
/// size, u32 LE block size (4096), then per block a u32 LE descriptor
/// (bit 31 = stored raw, low 31 bits = payload length) followed by the
/// payload. A block is stored raw when its compressed form is not smaller.
pub fn wrap(data: &[u8]) -> Vec<u8> {
    let blocks = data.len().div_ceil(BLOCK_SIZE);
    let mut out = Vec::with_capacity(12 + data.len() + blocks * 4);
    out.extend_from_slice(&XTCZ_MAGIC);
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out.extend_from_slice(&(BLOCK_SIZE as u32).to_le_bytes());
    for chunk in data.chunks(BLOCK_SIZE) {
        let compressed = lz4_flex::block::compress(chunk);
        if !compressed.is_empty() && compressed.len() < chunk.len() {
            out.extend_from_slice(&(compressed.len() as u32).to_le_bytes());
            out.extend_from_slice(&compressed);
        } else {
            out.extend_from_slice(&(0x8000_0000u32 | chunk.len() as u32).to_le_bytes());
            out.extend_from_slice(chunk);
        }
    }
    out
}

/// Unwrap an XTCZ file back to the original XTC/XTCH bytes.
pub fn unwrap(data: &[u8]) -> Result<Vec<u8>, XtczError> {
    if data.len() < 4 || &data[0..4] != XTCZ_MAGIC.as_slice() {
        return Err(XtczError::BadMagic);
    }
    if data.len() < 12 {
        return Err(XtczError::Truncated);
    }
    let total = u32::from_le_bytes(data[4..8].try_into().unwrap()) as usize;
    let block_size = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;
    if block_size == 0 {
        return Err(XtczError::Lz4);
    }
    let mut out = vec![0u8; total];
    let mut ip = 12usize;
    let mut op = 0usize;
    while op < total {
        if ip + 4 > data.len() {
            return Err(XtczError::Truncated);
        }
        let desc = u32::from_le_bytes(data[ip..ip + 4].try_into().unwrap());
        ip += 4;
        let size = (desc & 0x7FFF_FFFF) as usize;
        if size > data.len() - ip {
            return Err(XtczError::Truncated);
        }
        if desc >> 31 == 1 {
            if size > total - op {
                return Err(XtczError::Lz4);
            }
            out[op..op + size].copy_from_slice(&data[ip..ip + size]);
            op += size;
        } else {
            let expected = block_size.min(total - op);
            let decoded = lz4_flex::block::decompress(&data[ip..ip + size], expected)
                .map_err(|_| XtczError::Lz4)?;
            if decoded.len() != expected {
                return Err(XtczError::Lz4);
            }
            out[op..op + expected].copy_from_slice(&decoded);
            op += expected;
        }
        ip += size;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pseudo_random(n: usize) -> Vec<u8> {
        let mut x = 0x1234_5678u32;
        (0..n).map(|_| { x = x.wrapping_mul(1664525).wrapping_add(1013904223); (x >> 24) as u8 }).collect()
    }

    #[test]
    fn header_fields() {
        let out = wrap(&vec![7u8; 5000]);
        assert_eq!(&out[0..4], b"XTZ4");
        assert_eq!(u32::from_le_bytes(out[4..8].try_into().unwrap()), 5000);
        assert_eq!(u32::from_le_bytes(out[8..12].try_into().unwrap()), 4096);
    }

    #[test]
    fn roundtrip_various_sizes() {
        for n in [0usize, 1, 100, 4096, 4097, 100_000] {
            let data = pseudo_random(n);
            assert_eq!(unwrap(&wrap(&data)).unwrap(), data, "n={n}");
        }
    }

    #[test]
    fn repeating_data_compresses() {
        let data = vec![0u8; 10_000];
        let wrapped = wrap(&data);
        assert!(wrapped.len() < data.len());
        let desc = u32::from_le_bytes(wrapped[12..16].try_into().unwrap());
        assert_eq!(desc >> 31, 0); // compressed block
    }

    #[test]
    fn incompressible_block_is_stored_raw() {
        let data = pseudo_random(4096);
        let wrapped = wrap(&data);
        let desc = u32::from_le_bytes(wrapped[12..16].try_into().unwrap());
        assert_eq!(desc >> 31, 1);
        assert_eq!(desc & 0x7FFF_FFFF, 4096);
    }

    #[test]
    fn unwrap_rejects_bad_input() {
        assert_eq!(unwrap(b"nope"), Err(XtczError::BadMagic));
        let full = wrap(&vec![1u8; 100]);
        assert_eq!(unwrap(&full[..20]), Err(XtczError::Truncated));
    }
}
