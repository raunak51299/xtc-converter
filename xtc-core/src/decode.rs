use std::fmt;

use crate::encode::PAGE_HEADER_SIZE;

/// A decoded page image: row-major luma values, 0 (black) ..= 255 (white).
#[derive(Debug, PartialEq)]
pub struct GrayImage {
    pub width: u16,
    pub height: u16,
    pub pixels: Vec<u8>,
}

/// Errors returned by [`decode_page`].
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum DecodeError {
    /// Fewer bytes than a magic (4) or a full header (22).
    TooShort,
    /// Magic is neither `XTG\0` nor `XTH\0`.
    BadMagic,
    /// Declared dataSize disagrees with width/height, or the payload is
    /// shorter than the declared size.
    BadSize,
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            DecodeError::TooShort => write!(f, "page data too short"),
            DecodeError::BadMagic => write!(f, "bad page magic"),
            DecodeError::BadSize => write!(f, "bad page data size"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Decode an XTG (1-bit) or XTH (2-bit) page into luma pixels.
/// XTG bit 1 -> 255, 0 -> 0. XTH levels: 0 -> 255 (white), 1 -> 85
/// (dark grey), 2 -> 170 (light grey), 3 -> 0 (black); the high-bit plane
/// is stored first and columns run right-to-left. Padding bits are ignored.
pub fn decode_page(data: &[u8]) -> Result<GrayImage, DecodeError> {
    if data.len() < 4 {
        return Err(DecodeError::TooShort);
    }
    let is_xtg = &data[0..4] == b"XTG\0";
    let is_xth = &data[0..4] == b"XTH\0";
    if !is_xtg && !is_xth {
        return Err(DecodeError::BadMagic);
    }
    if data.len() < PAGE_HEADER_SIZE {
        return Err(DecodeError::TooShort);
    }

    let width = u16::from_le_bytes([data[4], data[5]]);
    let height = u16::from_le_bytes([data[6], data[7]]);
    let data_size = u32::from_le_bytes([data[10], data[11], data[12], data[13]]) as usize;
    let (width, height) = (width as usize, height as usize);

    let expected = if is_xtg {
        width.div_ceil(8) * height
    } else {
        height.div_ceil(8) * width * 2
    };
    if data_size != expected || data.len() < PAGE_HEADER_SIZE + expected {
        return Err(DecodeError::BadSize);
    }
    let payload = &data[PAGE_HEADER_SIZE..PAGE_HEADER_SIZE + expected];
    let mut pixels = vec![0u8; width * height];

    if is_xtg {
        let row_bytes = width.div_ceil(8);
        for y in 0..height {
            for x in 0..width {
                let byte = payload[y * row_bytes + x / 8];
                pixels[y * width + x] = if byte & (1 << (7 - x % 8)) != 0 {
                    255
                } else {
                    0
                };
            }
        }
    } else {
        let col_bytes = height.div_ceil(8);
        let plane_size = col_bytes * width;
        let high = &payload[..plane_size];
        let low = &payload[plane_size..];
        for col_index in 0..width {
            let x = width - 1 - col_index;
            for y in 0..height {
                let idx = col_index * col_bytes + y / 8;
                let shift = 7 - y % 8;
                let level = (((high[idx] >> shift) & 1) << 1) | ((low[idx] >> shift) & 1);
                pixels[y * width + x] = match level {
                    0 => 255,
                    1 => 85,
                    2 => 170,
                    _ => 0,
                };
            }
        }
    }

    Ok(GrayImage {
        width: width as u16,
        height: height as u16,
        pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encode::{encode_xtg, encode_xth};

    #[test]
    fn xtg_roundtrip() {
        let gray = [0u8, 255, 127, 128, 200, 1, 90, 250];
        let img = decode_page(&encode_xtg(8, 1, &gray)).unwrap();
        assert_eq!(img.width, 8);
        assert_eq!(img.pixels, vec![0, 255, 0, 255, 255, 0, 0, 255]);
    }

    #[test]
    fn xth_roundtrip_uses_the_lut() {
        let gray = [10u8, 80, 160, 240];
        let img = decode_page(&encode_xth(4, 1, &gray)).unwrap();
        assert_eq!(img.pixels, vec![0, 85, 170, 255]);
    }

    #[test]
    fn decode_ignores_padding_bits() {
        let mut data = encode_xtg(10, 1, &[255u8; 10]);
        data[23] |= 0b0011_1111; // garbage in the unused bits
        let img = decode_page(&data).unwrap();
        assert_eq!(img.width, 10);
        assert!(img.pixels[..10].iter().all(|&p| p == 255));
    }

    #[test]
    fn rejects_bad_input() {
        assert_eq!(decode_page(&[]), Err(DecodeError::TooShort));
        assert_eq!(decode_page(b"NOPE"), Err(DecodeError::BadMagic));
        let mut short = encode_xtg(8, 1, &[0; 8]);
        // Drop the single payload byte, keeping only the 22-byte header.
        // (Brief said truncate(24), but the encoded page is 23 bytes, so
        // that would be a no-op and could never yield BadSize.)
        short.truncate(22);
        assert_eq!(decode_page(&short), Err(DecodeError::BadSize));
    }
}
