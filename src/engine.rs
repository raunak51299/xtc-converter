//! Safe Rust wrapper over the `crengine-sys` C ABI.
//!
//! `Engine` owns the raw `XtcBook*` and closes it on drop. All methods
//! take `&mut self`: the C++ wrapper serializes crengine's process-global
//! state on a mutex, and a render buffer returned by [`Engine::render_page`]
//! is only valid until the next mutating call on this engine, which the
//! `&mut self` borrow encodes.
//!
//! Strings coming from the FFI are converted lossily, never unwrapped:
//! the C++ wrapper truncates by bytes, which can split a multi-byte UTF-8
//! sequence at the capacity boundary, so malformed titles/authors degrade
//! to replacement characters instead of panicking.

use crate::assets::Assets;
use anyhow::{Context, Result};
use crengine_sys::{
    xtc_book_close, xtc_book_image_rects, xtc_book_metadata, xtc_book_open, xtc_book_page_count,
    xtc_book_paginate, xtc_book_render_page, xtc_book_set_screen, xtc_book_set_typography,
    xtc_book_toc, XtcBook, XtcRect,
};
use std::ffi::CString;
use std::os::raw::c_char;
use std::path::Path;
use std::ptr;

/// E-reader screen preset (pixels + dpi).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Device {
    pub width: u16,
    pub height: u16,
    pub dpi: u16,
}

impl Device {
    /// Xteink X4: 480×800 @ 220 dpi.
    pub const X4: Device = Device {
        width: 480,
        height: 800,
        dpi: 220,
    };
    /// Xteink X3: 528×792 @ 212 dpi.
    pub const X3: Device = Device {
        width: 528,
        height: 792,
        dpi: 212,
    };
}

/// Rendering typography. `alignment`: 0=left, 1=center, 2=right, 3=justify.
#[derive(Debug, Clone)]
pub struct Typography {
    pub font_face: String,
    pub font_size: u16,
    pub line_spacing_pct: u16,
    pub margin: u16,
    pub alignment: u8,
    pub hyph_language: Option<String>,
}

impl Default for Typography {
    fn default() -> Self {
        Typography {
            font_face: "Literata".to_string(),
            font_size: 18,
            line_spacing_pct: 120,
            margin: 12,
            alignment: 3,
            hyph_language: None,
        }
    }
}

/// One table-of-contents entry; `start_page` is 0-based (from crengine).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TocEntry {
    pub title: String,
    pub start_page: u16,
}

/// Book metadata read from the EPUB.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookMetadata {
    pub title: String,
    pub author: String,
    pub language: String,
}

/// Axis-aligned rectangle in page pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl From<XtcRect> for Rect {
    fn from(r: XtcRect) -> Self {
        Rect {
            x: r.x,
            y: r.y,
            w: r.w,
            h: r.h,
        }
    }
}

/// An opened EPUB, backed by `crengine`.
pub struct Engine {
    book: *mut XtcBook,
}

// The C++ wrapper serializes all crengine entry points on one mutex, and
// every method here takes `&mut self`, so an `Engine` can safely move to
// another thread (it is intentionally not `Sync`).
unsafe impl Send for Engine {}

impl Engine {
    /// Open `epub` using the fonts/hyphenation dictionaries in `assets`.
    ///
    /// Fails (rather than panicking) when the file cannot be opened as a
    /// document by crengine.
    pub fn open(epub: &Path, assets: &Assets) -> Result<Engine> {
        let epub_c = c_string_path(epub)?;
        let font_c = c_string_path(&assets.font_dir)?;
        let hyph_c = c_string_path(&assets.hyph_dir)?;
        let book = unsafe { xtc_book_open(epub_c.as_ptr(), font_c.as_ptr(), hyph_c.as_ptr()) };
        if book.is_null() {
            anyhow::bail!("failed to open EPUB: {}", epub.display());
        }
        Ok(Engine { book })
    }

    /// Resize the rendering surface to `device`.
    pub fn set_device(&mut self, device: Device) {
        unsafe {
            xtc_book_set_screen(
                self.book,
                i32::from(device.width),
                i32::from(device.height),
                i32::from(device.dpi),
            );
        }
    }

    /// Apply typography settings. `hyph_language: None` is sent as ""
    /// to the C++ wrapper, which treats "" as an explicit *disable*
    /// (clears hyphenation; see `wrapper.cpp`), so unchecking
    /// hyphenation really turns it off even on an engine where it was
    /// previously on. A `font_face`/`hyph_language` containing an
    /// interior NUL falls back the same way ("" = font face unchanged,
    /// hyphenation off) because this method cannot return an error.
    pub fn set_typography(&mut self, t: &Typography) {
        let face = CString::new(t.font_face.as_str()).unwrap_or_default();
        let hyph = match &t.hyph_language {
            Some(lang) => CString::new(lang.as_str()).unwrap_or_default(),
            None => CString::new("").unwrap(),
        };
        let margin = i32::from(t.margin);
        unsafe {
            xtc_book_set_typography(
                self.book,
                face.as_ptr(),
                i32::from(t.font_size),
                i32::from(t.line_spacing_pct),
                margin,
                margin,
                margin,
                margin,
                i32::from(t.alignment),
                hyph.as_ptr(),
            );
        }
    }

    /// Paginate with the current device/typography; returns the page count.
    pub fn paginate(&mut self) -> Result<usize> {
        let rc = unsafe { xtc_book_paginate(self.book) };
        if rc != 0 {
            anyhow::bail!("pagination failed");
        }
        let n = unsafe { xtc_book_page_count(self.book) };
        if n <= 0 {
            anyhow::bail!("pagination produced no pages");
        }
        Ok(n as usize)
    }

    /// Render page `index` (0-based) as an 8-bit grayscale buffer.
    ///
    /// Returns `None` when the page does not exist. **Copy the bytes
    /// immediately**: the slice borrows the engine-owned buffer, which is
    /// invalidated by the next `render_page`/`set_device`/`set_typography`
    /// call (the `&mut self` receiver enforces this at compile time).
    pub fn render_page(&mut self, index: usize) -> Result<Option<&[u8]>> {
        let page = i32::try_from(index).context("page index out of range")?;
        let mut w: i32 = 0;
        let mut h: i32 = 0;
        let raw = unsafe { xtc_book_render_page(self.book, page, &mut w, &mut h) };
        if raw.is_null() || w <= 0 || h <= 0 {
            return Ok(None);
        }
        let len = (w as usize)
            .checked_mul(h as usize)
            .context("rendered page size overflow")?;
        Ok(Some(unsafe { std::slice::from_raw_parts(raw, len) }))
    }

    /// Image rectangles on page `index` (0-based).
    ///
    /// Note: pinned crengine-ng exposes no per-page image-rectangle
    /// accessor, so the FFI currently always reports none and this
    /// returns an empty vector; the API shape is kept for when the
    /// accessor lands.
    pub fn image_rects(&mut self, index: usize) -> Vec<Rect> {
        let Ok(page) = i32::try_from(index) else {
            return Vec::new();
        };
        let mut buf = vec![XtcRect::default(); 64];
        let n =
            unsafe { xtc_book_image_rects(self.book, page, buf.as_mut_ptr(), buf.len() as i32) };
        if n <= 0 {
            return Vec::new();
        }
        buf.truncate((n as usize).min(buf.len()));
        buf.into_iter().map(Rect::from).collect()
    }

    /// Table of contents, in document order. `start_page` is 0-based.
    pub fn toc(&mut self) -> Vec<TocEntry> {
        const TITLE_STRIDE: usize = 256;
        // Raised from 256 (final review M9): large books can carry
        // thousands of TOC entries; parsing below stays bounds-safe
        // (`n` is clamped to CAPACITY before indexing either buffer).
        const CAPACITY: usize = 4096;
        let mut titles = vec![0u8; CAPACITY * TITLE_STRIDE];
        let mut pages = vec![0i32; CAPACITY];
        let n = unsafe {
            xtc_book_toc(
                self.book,
                titles.as_mut_ptr() as *mut c_char,
                TITLE_STRIDE as i32,
                pages.as_mut_ptr(),
                CAPACITY as i32,
            )
        };
        if n <= 0 {
            return Vec::new();
        }
        let n = (n as usize).min(CAPACITY);
        (0..n)
            .map(|i| {
                let chunk = &titles[i * TITLE_STRIDE..(i + 1) * TITLE_STRIDE];
                TocEntry {
                    title: lossy_until_nul(chunk),
                    start_page: pages[i].clamp(0, i32::from(u16::MAX)) as u16,
                }
            })
            .collect()
    }

    /// Title/author/language from the document. Conversion is lossy:
    /// strings truncated mid-UTF-8-sequence by the C++ wrapper become
    /// replacement characters rather than errors.
    pub fn metadata(&mut self) -> BookMetadata {
        let mut title = [0i8; 256];
        let mut author = [0i8; 256];
        let mut language = [0i8; 64];
        unsafe {
            xtc_book_metadata(
                self.book,
                title.as_mut_ptr(),
                title.len() as i32,
                author.as_mut_ptr(),
                author.len() as i32,
                language.as_mut_ptr(),
                language.len() as i32,
            );
        }
        BookMetadata {
            title: lossy_i8(&title),
            author: lossy_i8(&author),
            language: lossy_i8(&language),
        }
    }
}

impl Drop for Engine {
    fn drop(&mut self) {
        if !self.book.is_null() {
            unsafe { xtc_book_close(self.book) };
            self.book = ptr::null_mut();
        }
    }
}

/// Path to `CString`; non-UTF-8 paths are converted lossily, an interior
/// NUL is an error.
fn c_string_path(path: &Path) -> Result<CString> {
    let s = path
        .to_str()
        .map(str::to_owned)
        .unwrap_or_else(|| path.to_string_lossy().into_owned());
    CString::new(s).with_context(|| format!("path contains a NUL byte: {}", path.display()))
}

/// Bytes up to the first NUL, converted lossily (the C++ side truncates
/// by bytes, so the tail may be an incomplete UTF-8 sequence).
fn lossy_until_nul(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

fn lossy_i8(bytes: &[i8]) -> String {
    let u8s: Vec<u8> = bytes.iter().map(|&b| b as u8).collect();
    lossy_until_nul(&u8s)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::assets::Assets;
    use std::path::Path;

    #[test]
    fn opens_paginates_and_renders() {
        let assets = Assets::prepare().unwrap();
        let mut e = Engine::open(Path::new("tests/fixtures/mini.epub"), &assets).unwrap();
        e.set_device(Device::X4);
        e.set_typography(&Typography::default());
        let pages = e.paginate().unwrap();
        assert!(pages > 0);
        let buf = e.render_page(0).unwrap().unwrap();
        assert_eq!(buf.len(), 480 * 800);
        // The fixture page really renders content: both dark text
        // pixels and light background pixels somewhere on page 0.
        assert!(
            buf.iter().any(|&p| p < 128),
            "page 0 must contain dark pixels"
        );
        assert!(
            buf.iter().any(|&p| p >= 128),
            "page 0 must contain light pixels"
        );
    }

    #[test]
    fn reads_metadata_and_toc() {
        let assets = Assets::prepare().unwrap();
        let mut e = Engine::open(Path::new("tests/fixtures/mini.epub"), &assets).unwrap();
        let meta = e.metadata();
        assert_eq!(meta.title, "Fixture Book");
        assert_eq!(meta.author, "Fixture Author");
        assert_eq!(meta.language, "en");
        let toc = e.toc();
        assert_eq!(toc.len(), 2);
    }

    #[test]
    fn hyphenation_off_after_on_changes_rendering() {
        // Regression (final review I2): hyphenation off after it was on
        // (same Engine instance) must actually disable hyphenation.
        // `None` is sent to the C++ wrapper as "" (disable), not as
        // "leave unchanged", so the OFF render must differ from the ON
        // render, and turning it back on must reproduce the ON render
        // exactly (proving the difference is the toggle, not drift).
        let assets = Assets::prepare().unwrap();
        let mut e = Engine::open(Path::new("tests/fixtures/mini.epub"), &assets).unwrap();
        // Narrow column + large-ish justified text so long words are
        // hyphenated when the English patterns are active.
        e.set_device(Device {
            width: 240,
            height: 800,
            dpi: 220,
        });
        let mut typo = Typography {
            font_size: 20,
            ..Typography::default()
        };
        let render0 = |e: &mut Engine, t: &Typography| -> Vec<u8> {
            e.set_typography(t);
            e.paginate().unwrap();
            e.render_page(0).unwrap().unwrap().to_vec()
        };

        typo.hyph_language = Some("en".to_string());
        let on = render0(&mut e, &typo);
        typo.hyph_language = None;
        let off = render0(&mut e, &typo);
        assert_ne!(
            on, off,
            "hyphenation OFF after ON (same engine) must change the rendering"
        );

        typo.hyph_language = Some("en".to_string());
        let on_again = render0(&mut e, &typo);
        assert_eq!(
            on, on_again,
            "re-enabling hyphenation must reproduce the ON render exactly"
        );
    }

    #[test]
    fn malformed_epub_is_an_error_not_a_panic() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("bad.epub");
        std::fs::write(&bad, b"not an epub").unwrap();
        let assets = Assets::prepare().unwrap();
        assert!(Engine::open(&bad, &assets).is_err());
    }
}
