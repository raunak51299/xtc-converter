/// Size in bytes of a page header (XTG and XTH share the same layout).
pub const PAGE_HEADER_SIZE: usize = 22;

/// Build the 22-byte page header: magic, width/height (u16 LE), colorMode 0,
/// compression 0, dataSize (u32 LE), then 8 zero MD5 bytes.
fn page_header(magic: &[u8; 4], width: u16, height: u16, data_size: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(PAGE_HEADER_SIZE + data_size);
    out.extend_from_slice(magic);
    out.extend_from_slice(&width.to_le_bytes());
    out.extend_from_slice(&height.to_le_bytes());
    out.push(0); // colorMode
    out.push(0); // compression
    out.extend_from_slice(&(data_size as u32).to_le_bytes());
    out.resize(PAGE_HEADER_SIZE, 0); // MD5 placeholder
    out
}

fn check_len(width: u16, height: u16, gray: &[u8]) {
    assert_eq!(
        gray.len(),
        width as usize * height as usize,
        "gray buffer length must equal width * height"
    );
}

/// Encode a grayscale page as XTG (1-bit): row-major, 8 pixels per byte,
/// MSB = leftmost pixel, bit set when `gray >= 128`, padding bits zero.
/// Panics if `gray.len() != width * height`.
pub fn encode_xtg(width: u16, height: u16, gray: &[u8]) -> Vec<u8> {
    check_len(width, height, gray);
    let width = width as usize;
    let height = height as usize;
    let row_bytes = width.div_ceil(8);
    let mut out = page_header(b"XTG\0", width as u16, height as u16, row_bytes * height);
    for y in 0..height {
        for byte_idx in 0..row_bytes {
            let mut byte = 0u8;
            for bit in 0..8 {
                let x = byte_idx * 8 + bit;
                if x < width && gray[y * width + x] >= 128 {
                    byte |= 1 << (7 - bit);
                }
            }
            out.push(byte);
        }
    }
    out
}

/// Map a luma value to a 2-bit XTH level using the `eink` 4-level
/// thresholds: `<=42` -> black (3), `<=127` -> dark grey (1),
/// `<=212` -> light grey (2), else white (0).
fn gray_to_level(gray: u8) -> u8 {
    if gray <= 42 {
        3
    } else if gray <= 127 {
        1
    } else if gray <= 212 {
        2
    } else {
        0
    }
}

/// Encode a grayscale page as XTH (2-bit): two bit planes of
/// `ceil(height/8) * width` bytes each, high-bit plane first. Columns are
/// stored right-to-left; each byte holds 8 vertical pixels, MSB = lowest y.
/// Levels follow the LUT 00=white, 01=dark grey, 10=light grey, 11=black.
/// Panics if `gray.len() != width * height`.
pub fn encode_xth(width: u16, height: u16, gray: &[u8]) -> Vec<u8> {
    check_len(width, height, gray);
    let width = width as usize;
    let height = height as usize;
    let col_bytes = height.div_ceil(8);
    let plane_size = col_bytes * width;
    let mut out = page_header(b"XTH\0", width as u16, height as u16, plane_size * 2);
    let high_start = out.len();
    out.resize(high_start + plane_size * 2, 0);
    for col_index in 0..width {
        let x = width - 1 - col_index;
        for byte_idx in 0..col_bytes {
            let idx = col_index * col_bytes + byte_idx;
            for bit in 0..8 {
                let y = byte_idx * 8 + bit;
                if y < height {
                    let level = gray_to_level(gray[y * width + x]);
                    if level & 0b10 != 0 {
                        out[high_start + idx] |= 1 << (7 - bit);
                    }
                    if level & 0b01 != 0 {
                        out[high_start + plane_size + idx] |= 1 << (7 - bit);
                    }
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xtg_header_fields() {
        let out = encode_xtg(10, 2, &[255u8; 20]);
        assert_eq!(&out[0..4], b"XTG\0");
        assert_eq!(u16::from_le_bytes([out[4], out[5]]), 10);
        assert_eq!(u16::from_le_bytes([out[6], out[7]]), 2);
        assert_eq!(out[8], 0); // colorMode
        assert_eq!(out[9], 0); // compression
        assert_eq!(u32::from_le_bytes([out[10], out[11], out[12], out[13]]), 4);
        assert_eq!(out.len(), 22 + 4);
    }

    #[test]
    fn xtg_packs_msb_first_with_white_as_one() {
        let gray = [0, 0, 0, 0, 0, 0, 0, 0, 255, 255];
        let out = encode_xtg(10, 1, &gray);
        assert_eq!(&out[22..24], &[0x00, 0xC0]);
    }

    #[test]
    fn xtg_threshold_is_128() {
        let out = encode_xtg(2, 1, &[127, 128]);
        assert_eq!(out[22], 0b0100_0000);
    }

    #[test]
    fn xth_columns_are_right_to_left_and_vertical() {
        // 2x8, all white except pixel (x=1, y=0) which is black.
        let mut gray = vec![255u8; 16];
        gray[1] = 0; // (x=1, y=0) in a 2-wide image
        let out = encode_xth(2, 8, &gray);
        // planes are 2 bytes each: header, then high plane, then low plane
        assert_eq!(&out[22..26], &[0x80, 0x00, 0x80, 0x00]);
    }

    #[test]
    fn xth_high_plane_comes_first() {
        // all light grey = level 0b10 -> high plane all ones, low plane all zero
        let out = encode_xth(2, 8, &[170u8; 16]);
        assert_eq!(&out[22..24], &[0xFF, 0xFF]);
        assert_eq!(&out[24..26], &[0x00, 0x00]);
    }

    #[test]
    fn xtg_padding_bits_are_zero() {
        let out = encode_xtg(10, 1, &[255u8; 10]);
        assert_eq!(out[23] & 0b0011_1111, 0);
    }
}
