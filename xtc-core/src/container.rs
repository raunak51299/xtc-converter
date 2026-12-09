use std::fmt;

/// Page image format of the container.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PageFormat {
    /// 1-bit pages (`XTG\0` pages inside an `XTC\0` container).
    Xtg,
    /// 2-bit pages (`XTH\0` pages inside an `XTCH` container).
    Xth,
}

/// Book metadata stored in the 256-byte metadata block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Metadata {
    pub title: String,
    pub author: String,
    pub publisher: String,
    pub language: String,
    pub create_time: u32,
}

/// A chapter table entry; page numbers are 1-based and inclusive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chapter {
    pub name: String,
    pub start_page: u16,
    pub end_page: u16,
}

/// A complete encoded page image (XTG/XTH header plus payload).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    pub width: u16,
    pub height: u16,
    pub data: Vec<u8>,
}

/// Errors returned by [`build`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BuildError {
    /// The page list is empty.
    Empty,
    /// More than 65535 pages; the page count would not fit in a u16.
    TooManyPages,
    /// More than 65535 chapters; the chapter count would not fit in a u16.
    TooManyChapters,
}

impl fmt::Display for BuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BuildError::Empty => write!(f, "no pages to write"),
            BuildError::TooManyPages => write!(f, "too many pages (max 65535)"),
            BuildError::TooManyChapters => write!(f, "too many chapters (max 65535)"),
        }
    }
}

impl std::error::Error for BuildError {}

const HEADER_SIZE: usize = 56;
const METADATA_SIZE: usize = 256;
const CHAPTER_ENTRY_SIZE: usize = 96;
const INDEX_ENTRY_SIZE: usize = 16;

/// Copy `s` into a zero-filled fixed-size field, truncating to
/// `field_len - 1` bytes on a char boundary so the field stays
/// NUL-terminated.
fn write_str(dst: &mut [u8], s: &str) {
    let max = dst.len() - 1;
    let mut end = s.len().min(max);
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    dst[..end].copy_from_slice(&s.as_bytes()[..end]);
}

/// Build a complete XTC/XTCH container.
///
/// Layout (all little-endian): 56-byte header, 256-byte metadata block,
/// chapter entries (96 bytes each), page index (16 bytes per page), then
/// the page blobs contiguously. Chapter page numbers are clamped so
/// `start_page >= 1` and `end_page >= start_page`.
pub fn build(
    format: PageFormat,
    pages: &[Page],
    chapters: &[Chapter],
    meta: &Metadata,
) -> Result<Vec<u8>, BuildError> {
    if pages.is_empty() {
        return Err(BuildError::Empty);
    }
    if pages.len() > u16::MAX as usize {
        return Err(BuildError::TooManyPages);
    }
    if chapters.len() > u16::MAX as usize {
        return Err(BuildError::TooManyChapters);
    }

    let metadata_offset = HEADER_SIZE as u64;
    let chapters_offset = metadata_offset + METADATA_SIZE as u64;
    let index_offset = chapters_offset + chapters.len() as u64 * CHAPTER_ENTRY_SIZE as u64;
    let data_offset = index_offset + pages.len() as u64 * INDEX_ENTRY_SIZE as u64;
    let total_size = pages.iter().map(|p| p.data.len()).sum::<usize>() + data_offset as usize;

    let mut out = vec![0u8; total_size];

    // Header (56 bytes).
    let magic: &[u8; 4] = match format {
        PageFormat::Xtg => b"XTC\0",
        PageFormat::Xth => b"XTCH",
    };
    out[0..4].copy_from_slice(magic);
    out[4..6].copy_from_slice(&0x0100u16.to_le_bytes()); // version
    out[6..8].copy_from_slice(&(pages.len() as u16).to_le_bytes()); // pageCount
    out[8] = 0; // readDirection
    out[9] = 1; // hasMetadata
    out[10] = 0; // hasThumbnails
    out[11] = u8::from(!chapters.is_empty()); // hasChapters
    out[12..16].copy_from_slice(&1u32.to_le_bytes()); // currentPage
    out[16..24].copy_from_slice(&metadata_offset.to_le_bytes());
    out[24..32].copy_from_slice(&index_offset.to_le_bytes());
    out[32..40].copy_from_slice(&data_offset.to_le_bytes());
    out[40..48].copy_from_slice(&0u64.to_le_bytes()); // thumbnails: none
    out[48..56].copy_from_slice(&chapters_offset.to_le_bytes());

    // Metadata (256 bytes at offset 56): title 128, author 64,
    // publisher 32, language 16, createTime u32, coverPage u16 = 0,
    // chapterCount u16, reserved 8.
    let m = metadata_offset as usize;
    write_str(&mut out[m..m + 128], &meta.title);
    write_str(&mut out[m + 128..m + 192], &meta.author);
    write_str(&mut out[m + 192..m + 224], &meta.publisher);
    write_str(&mut out[m + 224..m + 240], &meta.language);
    out[m + 240..m + 244].copy_from_slice(&meta.create_time.to_le_bytes());
    // coverPage (m + 244..m + 246) stays 0.
    out[m + 246..m + 248].copy_from_slice(&(chapters.len() as u16).to_le_bytes());

    // Chapter entries (96 bytes each): name 80, startPage u16,
    // endPage u16, reserved 12.
    for (i, chapter) in chapters.iter().enumerate() {
        let base = chapters_offset as usize + i * CHAPTER_ENTRY_SIZE;
        write_str(&mut out[base..base + 80], &chapter.name);
        let start_page = chapter.start_page.max(1);
        let end_page = chapter.end_page.max(start_page);
        out[base + 80..base + 82].copy_from_slice(&start_page.to_le_bytes());
        out[base + 82..base + 84].copy_from_slice(&end_page.to_le_bytes());
    }

    // Page index (16 bytes per page): absolute offset u64, size u32
    // (including the page header), width u16, height u16. Page blobs
    // follow contiguously at data_offset.
    let mut offset = data_offset;
    for (i, page) in pages.iter().enumerate() {
        let base = index_offset as usize + i * INDEX_ENTRY_SIZE;
        out[base..base + 8].copy_from_slice(&offset.to_le_bytes());
        out[base + 8..base + 12].copy_from_slice(&(page.data.len() as u32).to_le_bytes());
        out[base + 12..base + 14].copy_from_slice(&page.width.to_le_bytes());
        out[base + 14..base + 16].copy_from_slice(&page.height.to_le_bytes());
        let start = offset as usize;
        out[start..start + page.data.len()].copy_from_slice(&page.data);
        offset += page.data.len() as u64;
    }

    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn meta() -> Metadata {
        Metadata { title: "T".into(), author: "A".into(), publisher: "P".into(),
                   language: "en".into(), create_time: 1234 }
    }
    fn pages() -> Vec<Page> {
        (0..2).map(|_| Page { width: 480, height: 800, data: vec![0xAA; 3] }).collect()
    }
    fn chapters() -> Vec<Chapter> {
        vec![Chapter { name: "One".into(), start_page: 1, end_page: 2 }]
    }
    fn u16_at(d: &[u8], o: usize) -> u16 { u16::from_le_bytes([d[o], d[o + 1]]) }
    fn u64_at(d: &[u8], o: usize) -> u64 {
        u64::from_le_bytes(d[o..o + 8].try_into().unwrap())
    }

    #[test]
    fn header_magic_and_version() {
        let xtc = build(PageFormat::Xtg, &pages(), &chapters(), &meta()).unwrap();
        assert_eq!(&xtc[0..4], b"XTC\0");
        assert_eq!(u16_at(&xtc, 4), 0x0100);
        assert_eq!(u16_at(&xtc, 6), 2);
        assert_eq!(&[xtc[8], xtc[9], xtc[10], xtc[11]], &[0, 1, 0, 1]);
        assert_eq!(&xtc[12..16], &[1, 0, 0, 0]);
        let xtch = build(PageFormat::Xth, &pages(), &chapters(), &meta()).unwrap();
        assert_eq!(&xtch[0..4], b"XTCH");
    }

    #[test]
    fn offsets_follow_layout() {
        let d = build(PageFormat::Xtg, &pages(), &chapters(), &meta()).unwrap();
        assert_eq!(u64_at(&d, 16), 56);
        assert_eq!(u64_at(&d, 48), 312);
        assert_eq!(u64_at(&d, 24), 408);
        assert_eq!(u64_at(&d, 32), 440);
        assert_eq!(u64_at(&d, 40), 0);
        assert_eq!(d.len(), 446);
    }

    #[test]
    fn metadata_fields_at_expected_offsets() {
        let d = build(PageFormat::Xtg, &pages(), &chapters(), &meta()).unwrap();
        assert_eq!(d[56], b'T');
        assert_eq!(d[56 + 128], b'A');
        assert_eq!(d[56 + 192], b'P');
        assert_eq!(&d[56 + 224..56 + 226], b"en");
        assert_eq!(u32::from_le_bytes(d[296..300].try_into().unwrap()), 1234);
        assert_eq!(u16_at(&d, 300), 0);
        assert_eq!(u16_at(&d, 302), 1);
    }

    #[test]
    fn chapter_and_index_entries() {
        let d = build(PageFormat::Xtg, &pages(), &chapters(), &meta()).unwrap();
        assert_eq!(&d[312..315], b"One");
        assert_eq!(u16_at(&d, 312 + 80), 1);
        assert_eq!(u16_at(&d, 312 + 82), 2);
        assert_eq!(u64_at(&d, 408), 440);
        assert_eq!(u32::from_le_bytes(d[416..420].try_into().unwrap()), 3);
        assert_eq!(u16_at(&d, 420), 480);
        assert_eq!(u16_at(&d, 422), 800);
        assert_eq!(u64_at(&d, 424), 443);
        assert_eq!(&d[440..446], &[0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA]);
    }

    #[test]
    fn utf8_fields_truncate_on_char_boundary() {
        let m = Metadata { title: "Ã©".repeat(200), author: "Ã¼".repeat(100), ..meta() };
        let d = build(PageFormat::Xtg, &pages(), &chapters(), &m).unwrap();
        let title_field = &d[56..56 + 128];
        let end = title_field.iter().position(|&b| b == 0).unwrap();
        assert!(end <= 127);
        assert!(std::str::from_utf8(&title_field[..end]).is_ok());
    }

    #[test]
    fn rejects_overflow_and_empty() {
        assert_eq!(build(PageFormat::Xtg, &[], &[], &meta()), Err(BuildError::Empty));
        let many = vec![Page { width: 1, height: 1, data: vec![0] }; 65536];
        assert_eq!(build(PageFormat::Xtg, &many, &[], &meta()), Err(BuildError::TooManyPages));
        let ch = vec![Chapter { name: String::new(), start_page: 1, end_page: 1 }; 65536];
        assert_eq!(build(PageFormat::Xtg, &pages(), &ch, &meta()), Err(BuildError::TooManyChapters));
    }
}
