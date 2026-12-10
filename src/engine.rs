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
    xtc_book_paginate, xtc_book_render_page, xtc_book_set_rendering, xtc_book_set_screen,
    xtc_book_set_typography, xtc_book_toc, XtcBook, XtcRect,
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

/// crengine `font_antialiasing_t` values (lvfont.h, installed
/// headers): 0=none, 1=big, 2=all, 3=gray, 4..=LCD. The worker picks
/// per output quality (rho.sh fast mode): 1-bit -> NONE so glyphs
/// rasterize as solid black/white (grayscale AA edges would be
/// clipped by the 1-bit threshold into thin spindly strokes);
/// 2-bit -> ALL (grayscale has somewhere to go).
pub const FONT_AA_NONE: i32 = 0;
pub const FONT_AA_ALL: i32 = 2;

/// crengine `hinting_mode_t` values (lvfont.h): 0=disabled,
/// 1=bytecode interpreter (native TrueType hinting), 2=autohint.
/// rho.sh: 1-bit/fast uses bytecode (1, "native hinting for crisp
/// edges"); 2-bit/HQ uses autohint (2) — also the engine default, so
/// 2-bit output is unchanged from before this setting existed.
pub const FONT_HINTING_BYTECODE: i32 = 1;
pub const FONT_HINTING_AUTOHINT: i32 = 2;

/// Hyphenation mode (rho.sh parity). `Off` must really disable
/// hyphenation even on an engine where a mode was previously on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum HyphMode {
    #[default]
    Off = 0,
    Dictionary = 1,
    Algorithmic = 2,
}

impl HyphMode {
    pub fn from_int(v: i32) -> HyphMode {
        match v {
            1 => HyphMode::Dictionary,
            2 => HyphMode::Algorithmic,
            _ => HyphMode::Off,
        }
    }
}

/// Rendering typography. `alignment`: -1=Default (don't force),
/// 0=left, 1=center, 2=right, 3=justify. `font_face`: "" = Default
/// (EPUB) (don't force a face). Every field is applied absolutely on
/// each `set_typography` call, including the Default/reset values,
/// so toggling back and forth on one engine is exact.
#[derive(Debug, Clone)]
pub struct Typography {
    pub font_face: String,
    pub font_size: u16,
    pub line_spacing_pct: u16,
    pub margin: u16,
    /// Per-side margin overrides (`None` = use `margin`). The
    /// worker sets these from the progress-bar reservation
    /// (`progress::effective_margins`); left/right always use
    /// `margin`. Only effective when `ignore_doc_margins` is true
    /// (the FFI resets all four margins otherwise).
    pub margin_top: Option<u16>,
    pub margin_bottom: Option<u16>,
    pub alignment: i8,
    /// 100..=900 (400 = regular).
    pub font_weight: u16,
    /// Space width scale percent (100 = normal).
    pub word_spacing_pct: u16,
    /// True: force `margin` on all sides. False: don't force page
    /// margins (the view's initial/document margins rule).
    pub ignore_doc_margins: bool,
    pub hyph_mode: HyphMode,
    /// Effective dictionary language when `hyph_mode == Dictionary`
    /// (the worker resolves `None`/Auto from the book language before
    /// calling `set_typography`; `None` here means no language).
    pub hyph_language_override: Option<String>,
}

impl Default for Typography {
    fn default() -> Self {
        // font_size/margin tuned toward rho.sh's effective WASM scale
        // (nominal 22 renders larger there; see parity tune report).
        Typography {
            // "" = "Default (EPUB)": don't force a face; the book's own
            // fonts/defaults govern. (User-requested default.)
            font_face: String::new(),
            font_size: 25,
            line_spacing_pct: 120,
            margin: 20,
            margin_top: None,
            margin_bottom: None,
            // -1 = Default (book's own alignment), NOT forced justify:
            // forced justification makes wide word-gap rivers at this
            // page width. rho.sh defaults to Align=Default too.
            alignment: -1,
            font_weight: 400,
            word_spacing_pct: 100,
            // Preserve the pre-parity behavior (margins always forced)
            // for existing users; see settings.rs.
            ignore_doc_margins: true,
            // Dictionary with Auto language (None = resolved from the
            // book by the worker), matching rho.sh's default.
            hyph_mode: HyphMode::Dictionary,
            hyph_language_override: None,
        }
    }
}

/// One table-of-contents entry; `start_page` is 0-based (from
/// crengine). `depth` is the TOC nesting level: 0 = top level,
/// 1 = child of a top-level entry, and so on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TocEntry {
    pub title: String,
    pub start_page: u16,
    pub depth: u8,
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

/// Test-only serialization token (see `Engine`): crengine keeps
/// process-global state (base font weight, TextLangMan hyphenation,
/// render DPI), so engine-rendering tests running in parallel can
/// clobber each other's renders. Under `cfg(test)` every `Engine`
/// holds this counting lock for its lifetime; re-entrant per thread
/// so one test/worker thread may hold several engines at once
/// (e.g. a superseded `Open` replacing its book), while different
/// threads exclude each other until the last engine drops.
#[cfg(test)]
struct EngineTestGuard;

#[cfg(test)]
static ENGINE_TEST_MUTEX: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
thread_local! {
    static ENGINE_TEST_HOLD: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    static ENGINE_TEST_GUARD: std::cell::RefCell<Option<std::sync::MutexGuard<'static, ()>>> =
        const { std::cell::RefCell::new(None) };
}

#[cfg(test)]
impl EngineTestGuard {
    fn acquire() -> EngineTestGuard {
        ENGINE_TEST_HOLD.with(|h| {
            if h.get() > 0 {
                h.set(h.get() + 1);
            } else {
                let guard = ENGINE_TEST_MUTEX
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                ENGINE_TEST_GUARD.with(|g| *g.borrow_mut() = Some(guard));
                h.set(1);
            }
        });
        EngineTestGuard
    }
}

#[cfg(test)]
impl Drop for EngineTestGuard {
    fn drop(&mut self) {
        let _ = std::panic::catch_unwind(|| {
            ENGINE_TEST_HOLD.with(|h| {
                let n = h.get().saturating_sub(1);
                h.set(n);
                if n == 0 {
                    ENGINE_TEST_GUARD.with(|g| {
                        let _ = g.borrow_mut().take();
                    });
                }
            });
        });
    }
}

/// An opened EPUB, backed by `crengine`.
pub struct Engine {
    book: *mut XtcBook,
    #[cfg(test)]
    _test_guard: EngineTestGuard,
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
        validate_epub_archive(epub)?;
        let epub_c = c_string_path(epub)?;
        let font_c = c_string_path(&assets.font_dir)?;
        let hyph_c = c_string_path(&assets.hyph_dir)?;
        // Acquired before open: the guard must cover the engine's
        // whole lifetime, including view creation.
        #[cfg(test)]
        let _test_guard = EngineTestGuard::acquire();
        let book = unsafe { xtc_book_open(epub_c.as_ptr(), font_c.as_ptr(), hyph_c.as_ptr()) };
        if book.is_null() {
            anyhow::bail!("failed to open EPUB: {}", epub.display());
        }
        Ok(Engine {
            book,
            #[cfg(test)]
            _test_guard,
        })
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

    /// Apply typography settings. Every value is sent absolutely:
    /// `font_face: ""` resets to the view's initial default face and
    /// `alignment: -1` resets the default alignment macro (both are
    /// captured by the C++ wrapper at open; see `wrapper.cpp`), so
    /// forcing then returning to Default on this same engine exactly
    /// reproduces a fresh engine's Default render. Hyphenation mode
    /// is always explicit (0=off, 1=dictionary, 2=algorithmic), with
    /// the force-algorithmic flag set explicitly each call so modes
    /// never stick. A `font_face`/language containing an interior
    /// NUL falls back to "" (Default / no language) because this
    /// method cannot return an error.
    pub fn set_typography(&mut self, t: &Typography) {
        let face = CString::new(t.font_face.as_str()).unwrap_or_default();
        let hyph = match &t.hyph_language_override {
            Some(lang) => CString::new(lang.as_str()).unwrap_or_default(),
            None => CString::new("").unwrap(),
        };
        let margin = i32::from(t.margin);
        let margin_top = i32::from(t.margin_top.unwrap_or(t.margin));
        let margin_bottom = i32::from(t.margin_bottom.unwrap_or(t.margin));
        unsafe {
            xtc_book_set_typography(
                self.book,
                face.as_ptr(),
                i32::from(t.font_size),
                i32::from(t.line_spacing_pct),
                margin_top,
                margin_bottom,
                margin,
                margin,
                i32::from(t.alignment),
                hyph.as_ptr(),
                t.hyph_mode as i32,
                i32::from(t.font_weight),
                i32::from(t.word_spacing_pct),
                if t.ignore_doc_margins { 1 } else { 0 },
            );
        }
    }

    /// Set font rasterization (antialiasing + hinting; crengine
    /// `font_antialiasing_t` / `hinting_mode_t` values, -1 = unchanged).
    /// The mode persists on the book: the C++ wrapper re-sends it on
    /// every `set_typography`, so call this once per quality change
    /// (the worker derives it from `ConvertSettings.quality` on every
    /// run, before pagination). Repaginate after changing it —
    /// hinting can affect glyph metrics.
    pub fn set_rendering(&mut self, font_antialiasing: i32, font_hinting: i32) {
        unsafe {
            xtc_book_set_rendering(self.book, font_antialiasing, font_hinting);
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

    /// Image rectangles on page `index` (0-based), in page pixels
    /// (may extend past the page edges; callers clamp).
    ///
    /// Real per-page rects from the wrapper: <img>/<image> elements
    /// in the page's document range, mapped via docToWindowPoint.
    /// A generated cover page reports one full-page rect. Text-only
    /// pages return an empty vector. Note CSS background images are
    /// not <img> elements and are not reported (they are drawn as
    /// node backgrounds, not image nodes).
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
        let mut depths = vec![0u8; CAPACITY];
        let n = unsafe {
            xtc_book_toc(
                self.book,
                titles.as_mut_ptr() as *mut c_char,
                TITLE_STRIDE as i32,
                pages.as_mut_ptr(),
                depths.as_mut_ptr(),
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
                    depth: depths[i],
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

/// Hostile-EPUB containment limits for the preflight in
/// [`validate_epub_archive`]. Generous-but-bounded: a legit large
/// illustrated EPUB is far below all three.
const MAX_EPUB_ENTRIES: usize = 20_000;
const MAX_EPUB_ENTRY_BYTES: u64 = 512 * 1024 * 1024;
const MAX_EPUB_TOTAL_BYTES: u64 = 1024 * 1024 * 1024;

/// Preflight `epub` against [`MAX_EPUB_ENTRIES`] /
/// [`MAX_EPUB_ENTRY_BYTES`] / [`MAX_EPUB_TOTAL_BYTES`].
fn validate_epub_archive(epub: &Path) -> Result<()> {
    validate_epub_archive_with_limits(
        epub,
        MAX_EPUB_ENTRIES,
        MAX_EPUB_ENTRY_BYTES,
        MAX_EPUB_TOTAL_BYTES,
    )
}

/// Stream-count the EPUB zip, discarding decompressed bytes but
/// counting their actual length (central-directory sizes are never
/// trusted alone). Entry/total counts are enforced as they are
/// observed, so a zip-bomb is rejected without allocating its
/// decompressed size.
///
/// Fail-open policy: if the `zip` crate cannot parse the archive at
/// all, or an entry errors mid-read (unsupported method/encryption),
/// this returns `Ok` and crengine handles/fails the file exactly as
/// before -- unless a cap was already breached before the error, in
/// which case the breach `Err` below has already fired.
fn validate_epub_archive_with_limits(
    epub: &Path,
    max_entries: usize,
    max_entry_bytes: u64,
    max_total_bytes: u64,
) -> Result<()> {
    use std::io::Read as _;

    let file = match std::fs::File::open(epub) {
        Ok(f) => f,
        // Missing/unreadable file: crengine produces its usual error.
        Err(_) => return Ok(()),
    };
    let mut archive = match zip::ZipArchive::new(file) {
        Ok(a) => a,
        // Not a zip the crate can parse: fail open (above).
        Err(_) => return Ok(()),
    };
    if archive.len() > max_entries {
        anyhow::bail!(
            "EPUB rejected: {} entries exceeds limit of {max_entries} ({})",
            archive.len(),
            epub.display()
        );
    }
    let mut total_bytes: u64 = 0;
    let mut buf = [0u8; 64 * 1024];
    for index in 0..archive.len() {
        // Defensive mirror of the `len()` check above.
        if index + 1 > max_entries {
            anyhow::bail!(
                "EPUB rejected: entry count exceeds limit of {max_entries} ({})",
                epub.display()
            );
        }
        let mut entry = match archive.by_index(index) {
            Ok(e) => e,
            // Entry-level error before any breach: fail open.
            Err(_) => return Ok(()),
        };
        let mut entry_bytes: u64 = 0;
        loop {
            match entry.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    entry_bytes = entry_bytes.saturating_add(n as u64);
                    total_bytes = total_bytes.saturating_add(n as u64);
                    if entry_bytes > max_entry_bytes {
                        anyhow::bail!(
                            "EPUB rejected: entry {} decompresses to {entry_bytes} bytes, \
                             exceeding per-entry limit of {max_entry_bytes} ({})",
                            entry.name(),
                            epub.display()
                        );
                    }
                    if total_bytes > max_total_bytes {
                        anyhow::bail!(
                            "EPUB rejected: total decompressed size {total_bytes} bytes \
                             exceeds limit of {max_total_bytes} ({})",
                            epub.display()
                        );
                    }
                }
                // Mid-read error before any breach: fail open.
                Err(_) => return Ok(()),
            }
        }
    }
    Ok(())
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
    fn image_rects_reports_fixture_image() {
        // The mini fixture's chapter 1 embeds image1.png. At least
        // one paginated page must report a sane rect for it (real
        // per-page rects via getPageDocumentRange + getAbsRect +
        // docToWindowPoint in the wrapper), and rects must lie
        // (mostly) inside the 480x800 page.
        let assets = Assets::prepare().unwrap();
        let mut e = Engine::open(Path::new("tests/fixtures/mini.epub"), &assets).unwrap();
        e.set_device(Device::X4);
        e.set_typography(&Typography::default());
        let pages = e.paginate().unwrap();
        let mut found = Vec::new();
        for index in 0..pages {
            for rect in e.image_rects(index) {
                assert!(rect.w > 0 && rect.h > 0, "rect {rect:?} must have area");
                assert!(
                    rect.x >= -480 && rect.x < 480 && rect.y >= -800 && rect.y < 800,
                    "rect {rect:?} must overlap the page"
                );
                found.push(rect);
            }
        }
        assert!(
            !found.is_empty(),
            "fixture image must be reported on some page (pages={pages})"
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
        // mini.epub's NCX is flat: every entry is top-level.
        assert_eq!(
            toc.iter().map(|t| t.depth).collect::<Vec<_>>(),
            vec![0u8, 0u8]
        );
    }

    #[test]
    fn nested_toc_depths_are_reported() {
        // mini-nested.epub (generated by the make-fixture-nested
        // example; mini.epub itself is untouched): "Part One" with
        // two child sections, then "Part Two" -> depths [0,1,1,0].
        let assets = Assets::prepare().unwrap();
        let mut e =
            Engine::open(Path::new("tests/fixtures/mini-nested.epub"), &assets).unwrap();
        e.set_device(Device::X4);
        e.set_typography(&Typography::default());
        e.paginate().unwrap();
        let toc = e.toc();
        assert_eq!(
            toc.iter().map(|t| t.depth).collect::<Vec<_>>(),
            vec![0u8, 1u8, 1u8, 0u8],
            "depths for {toc:?}"
        );
        assert_eq!(
            toc.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(),
            vec!["Part One", "Section A", "Section B", "Part Two"]
        );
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

        typo.hyph_mode = HyphMode::Dictionary;
        typo.hyph_language_override = Some("en".to_string());
        let on = render0(&mut e, &typo);
        typo.hyph_mode = HyphMode::Off;
        let off = render0(&mut e, &typo);
        assert_ne!(
            on, off,
            "hyphenation OFF after ON (same engine) must change the rendering"
        );

        typo.hyph_mode = HyphMode::Dictionary;
        let on_again = render0(&mut e, &typo);
        assert_eq!(
            on, on_again,
            "re-enabling hyphenation must reproduce the ON render exactly"
        );
    }

    #[test]
    fn font_face_default_after_forced_changes_rendering() {
        // Parity RED: font_face="" ("Default (EPUB)") after a forced
        // face on the SAME engine must change the render back, and
        // must reproduce a fresh engine's default render exactly.
        let assets = Assets::prepare().unwrap();
        let render = |e: &mut Engine, face: &str| -> Vec<u8> {
            let mut t = Typography::default();
            t.font_face = face.to_string();
            e.set_typography(&t);
            e.paginate().unwrap();
            e.render_page(0).unwrap().unwrap().to_vec()
        };
        let mut e = Engine::open(Path::new("tests/fixtures/mini.epub"), &assets).unwrap();
        e.set_device(Device::X4);
        let forced = render(&mut e, "Literata");
        let defaulted = render(&mut e, "");
        assert_ne!(
            forced, defaulted,
            "Default (EPUB) after forced Literata (same engine) must differ"
        );
        let mut fresh = Engine::open(Path::new("tests/fixtures/mini.epub"), &assets).unwrap();
        fresh.set_device(Device::X4);
        let fresh_default = render(&mut fresh, "");
        assert_eq!(
            defaulted, fresh_default,
            "reset to Default must reproduce the fresh-engine default render"
        );
    }

    #[test]
    fn font_face_sequence_on_real_book_changes_pages_and_p3() {
        // Env-gated decisive test for "changing the font feels like
        // the font remains the same" on the reporter's book (no
        // embedded fonts / no font-family CSS, so Default is
        // crengine's built-in face). XTC_TEST_FONT_EPUB=<path>.
        // Mirrors the app's exact same-Engine sequence in the
        // worker (set_typography + 1-bit set_rendering + paginate,
        // pages rendered sequentially as the worker does) with the
        // reporter's saved settings (size25/margin20/align3/hyph off).
        let Ok(epub) = std::env::var("XTC_TEST_FONT_EPUB") else {
            return;
        };
        fn diff_pct(a: &[u8], b: &[u8]) -> f64 {
            let n = a.len().max(b.len());
            if n == 0 {
                return 0.0;
            }
            let diff = a
                .iter()
                .zip(b.iter())
                .filter(|(x, y)| x != y)
                .count()
                + a.len().abs_diff(b.len());
            diff as f64 * 100.0 / n as f64
        }
        let assets = Assets::prepare().unwrap();
        let mut e = Engine::open(Path::new(&epub), &assets).unwrap();
        e.set_device(Device::X4);
        let mut typo = Typography {
            font_size: 25,
            margin: 20,
            alignment: 3,
            hyph_mode: HyphMode::Off,
            font_weight: 400,
            word_spacing_pct: 100,
            ignore_doc_margins: true,
            ..Typography::default()
        };
        // One face step: set_typography (worker order), 1-bit
        // rendering, paginate, then render through 0..=2 keeping p3
        // (index 2) — sequential render is what the worker does and
        // avoids crengine's cold-page first-draw variance.
        let step = |e: &mut Engine, typo: &Typography| -> (usize, Vec<u8>) {
            e.set_typography(typo);
            e.set_rendering(FONT_AA_NONE, FONT_HINTING_BYTECODE);
            let pages = e.paginate().unwrap();
            let mut buf = Vec::new();
            for i in 0..=2 {
                buf = e.render_page(i).unwrap().unwrap().to_vec();
            }
            (pages, buf)
        };
        typo.font_face = String::new();
        let (default_pages, default_p3) = step(&mut e, &typo);
        typo.font_face = "Literata".to_string();
        let (literata_pages, literata_p3) = step(&mut e, &typo);
        typo.font_face = String::new();
        let (back_pages, back_p3) = step(&mut e, &typo);
        typo.font_face = "Crimson Pro".to_string();
        let (crimson_pages, crimson_p3) = step(&mut e, &typo);
        eprintln!("FONTSEQ face=\"\"        pages={default_pages} p3_diff_vs_default=0.0000%");
        eprintln!(
            "FONTSEQ face=\"Literata\"  pages={literata_pages} p3_diff_vs_default={:.4}%",
            diff_pct(&literata_p3, &default_p3)
        );
        eprintln!(
            "FONTSEQ face=\"\" (back)  pages={back_pages} p3_diff_vs_default={:.4}% p3_eq_default={}",
            diff_pct(&back_p3, &default_p3),
            back_p3 == default_p3
        );
        eprintln!(
            "FONTSEQ face=\"Crimson Pro\" pages={crimson_pages} p3_diff_vs_default={:.4}%",
            diff_pct(&crimson_p3, &default_p3)
        );
        eprintln!(
            "FONTSEQ p3_diff_crimson_vs_literata={:.4}% back_vs_crimson={:.4}%",
            diff_pct(&crimson_p3, &literata_p3),
            diff_pct(&crimson_p3, &back_p3)
        );
        assert_ne!(
            literata_pages, default_pages,
            "Literata must repaginate vs Default on the same engine"
        );
        assert_ne!(
            crimson_pages, default_pages,
            "Crimson Pro must repaginate vs Default on the same engine"
        );
        assert_ne!(
            literata_p3, default_p3,
            "Literata p3 must differ from Default on the same engine"
        );
        assert_eq!(
            back_pages, default_pages,
            "returning to Default must restore the page count"
        );
        assert_eq!(
            back_p3, default_p3,
            "returning to Default must reproduce the initial Default p3 exactly"
        );
        assert_ne!(
            crimson_p3, back_p3,
            "Crimson Pro p3 must differ from Default-after-Literata"
        );
    }

    /// Render page 0 with `t` (after paginate) on `e`, copying bytes.
    fn render_with(e: &mut Engine, t: &Typography) -> Vec<u8> {
        e.set_typography(t);
        e.paginate().unwrap();
        e.render_page(0).unwrap().unwrap().to_vec()
    }

    fn open_engine(width: u16) -> (Engine, Assets) {
        let assets = Assets::prepare().unwrap();
        let mut e = Engine::open(Path::new("tests/fixtures/mini.epub"), &assets).unwrap();
        e.set_device(Device {
            width,
            height: 800,
            dpi: 220,
        });
        (e, assets)
    }

    #[test]
    fn alignment_default_after_forced_changes_rendering() {
        // Both directions on one engine: forced Left must differ from
        // Default (-1), and returning to Default must reproduce a
        // fresh engine's Default render exactly (macro reset works).
        let (mut e, _a) = open_engine(480);
        let mut t = Typography::default();
        t.font_size = 20;
        t.alignment = -1;
        let defaulted = render_with(&mut e, &t);
        t.alignment = 0;
        let left = render_with(&mut e, &t);
        assert_ne!(left, defaulted, "forced Left must differ from Default");
        t.alignment = -1;
        let back = render_with(&mut e, &t);
        assert_eq!(back, defaulted, "Default after Left must reset exactly");
        let (mut fresh, _a2) = open_engine(480);
        let mut tf = Typography::default();
        tf.font_size = 20;
        tf.alignment = -1;
        assert_eq!(
            render_with(&mut fresh, &tf),
            defaulted,
            "fresh Default render must match the reset render"
        );
    }

    #[test]
    fn ignore_doc_margins_both_directions() {
        // ON (force 40px) vs OFF (don't force): must differ both ways
        // on one engine, and OFF-after-ON must equal a fresh OFF render.
        let (mut e, _a) = open_engine(480);
        let mut t = Typography::default();
        t.ignore_doc_margins = false;
        t.margin = 40;
        let off = render_with(&mut e, &t);
        t.ignore_doc_margins = true;
        let on = render_with(&mut e, &t);
        assert_ne!(on, off, "forced margins must differ from unforced");
        t.ignore_doc_margins = false;
        let back = render_with(&mut e, &t);
        assert_eq!(back, off, "unforced after forced must reset exactly");
    }

    #[test]
    fn word_spacing_100_vs_200_differs_and_resets() {
        let (mut e, _a) = open_engine(480);
        let mut t = Typography::default();
        t.word_spacing_pct = 100;
        let normal = render_with(&mut e, &t);
        t.word_spacing_pct = 200;
        let wide = render_with(&mut e, &t);
        assert_ne!(wide, normal, "200% word spacing must change rendering");
        t.word_spacing_pct = 100;
        assert_eq!(render_with(&mut e, &t), normal, "100% must reset exactly");
    }

    #[test]
    fn font_weight_400_vs_900() {
        // Bundled faces are Regular/Italic only; crengine may pick a
        // bolder face or synthesize emboldening. If this renders
        // identical, the limitation is documented in the parity
        // report instead of shipping a silent no-op assertion.
        let (mut e, _a) = open_engine(480);
        let mut t = Typography::default();
        t.font_weight = 400;
        let regular = render_with(&mut e, &t);
        t.font_weight = 900;
        let black = render_with(&mut e, &t);
        assert_ne!(
            black, regular,
            "weight 900 must change rendering vs 400 (see parity report if this fails)"
        );
        t.font_weight = 400;
        assert_eq!(render_with(&mut e, &t), regular, "400 must reset exactly");
    }

    #[test]
    fn hyphenation_modes_differ_and_reset() {
        // Dictionary vs Algorithmic vs Off on one narrow engine:
        // every transition must take effect (no sticky force-algo).
        let (mut e, _a) = open_engine(240);
        let mut t = Typography {
            font_size: 20,
            ..Typography::default()
        };
        t.hyph_mode = HyphMode::Off;
        let off = render_with(&mut e, &t);
        t.hyph_mode = HyphMode::Dictionary;
        t.hyph_language_override = Some("en".to_string());
        let dict = render_with(&mut e, &t);
        assert_ne!(dict, off, "Dictionary must differ from Off");
        t.hyph_mode = HyphMode::Algorithmic;
        let algo = render_with(&mut e, &t);
        assert_ne!(algo, off, "Algorithmic must differ from Off");
        t.hyph_mode = HyphMode::Dictionary;
        assert_eq!(
            render_with(&mut e, &t),
            dict,
            "Dictionary after Algorithmic must reset exactly (no sticky force-algo)"
        );
        t.hyph_mode = HyphMode::Off;
        assert_eq!(
            render_with(&mut e, &t),
            off,
            "Off after Dictionary must reset exactly"
        );
    }

    #[test]
    fn newly_added_hyph_language_activates() {
        // Codes added with the full rho.sh coverage must activate
        // through the wrapper's "<code>.pattern" dictionary id.
        // eo/ca (Esperanto/Catalan, added in that change) hyphenate
        // the (English) fixture differently from Off on a narrow
        // column; an unregistered, headerless, or missing file
        // would silently fall back to no hyphenation and render
        // exactly like Off. Returning to Off must reset exactly.
        let (mut e, _a) = open_engine(200);
        let mut t = Typography {
            font_size: 20,
            ..Typography::default()
        };
        t.hyph_mode = HyphMode::Off;
        let off = render_with(&mut e, &t);
        t.hyph_mode = HyphMode::Dictionary;
        for code in ["eo", "ca"] {
            t.hyph_language_override = Some(code.to_string());
            let rendered = render_with(&mut e, &t);
            assert_ne!(
                rendered, off,
                "Dictionary({code}) must differ from Off ({code}.pattern must be active)"
            );
        }
        t.hyph_mode = HyphMode::Off;
        assert_eq!(
            render_with(&mut e, &t),
            off,
            "Off after Dictionary(new code) must reset exactly"
        );
    }

    #[test]
    fn custom_font_copied_after_open_becomes_usable() {
        // Live registration: a font file copied into the font dir
        // AFTER the engine opened must become selectable via the
        // wrapper's per-set_typography re-scan (this is what makes
        // the UI's Custom Font picker work in-session).
        //
        // The font used is "Zora": Lora's TTF with its UTF-16BE name
        // strings patched Lora->Zora (same length). A bundled family
        // cannot be used here: fontMan registration is process-global,
        // so other tests would already have registered it and the
        // "before" render would resolve too.
        fn patched_lora(file: &str) -> Vec<u8> {
            let mut bytes = std::fs::read(Path::new("assets/fonts").join(file)).unwrap();
            let from: [u8; 8] = [0, b'L', 0, b'o', 0, b'r', 0, b'a'];
            let to: [u8; 8] = [0, b'Z', 0, b'o', 0, b'r', 0, b'a'];
            for i in 0..bytes.len().saturating_sub(7) {
                if bytes[i..i + 8] == from {
                    bytes[i..i + 8].copy_from_slice(&to);
                }
            }
            bytes
        }
        let assets = Assets::prepare().unwrap();
        // Drop leftovers from a previously interrupted run of this test
        // (the shared cache dir persists across runs).
        for name in ["custom-zora-test.ttf", "custom-zora-test-italic.ttf"] {
            let _ = std::fs::remove_file(assets.font_dir.join(name));
        }
        let mut e = Engine::open(Path::new("tests/fixtures/mini.epub"), &assets).unwrap();
        e.set_device(Device::X4);
        let mut t = Typography::default();
        t.font_face = "Zora".to_string();
        let before = render_with(&mut e, &t);
        // Copy the (patched) custom font in; next set_typography rescans.
        std::fs::write(
            assets.font_dir.join("custom-zora-test.ttf"),
            patched_lora("Lora-Regular.ttf"),
        )
        .unwrap();
        std::fs::write(
            assets.font_dir.join("custom-zora-test-italic.ttf"),
            patched_lora("Lora-Italic.ttf"),
        )
        .unwrap();
        let after = render_with(&mut e, &t);
        assert_ne!(
            after, before,
            "Zora copied in after open must change the render (live registration)"
        );
        // Cleanup so other tests/processes sharing the cache dir are
        // unaffected (registration is by path; remove our files).
        let _ = std::fs::remove_file(assets.font_dir.join("custom-zora-test.ttf"));
        let _ = std::fs::remove_file(assets.font_dir.join("custom-zora-test-italic.ttf"));
    }

    /// (mid-gray edge pixels 8..=247, solid-black pixels <16) of a page.
    fn gray_stats(buf: &[u8]) -> (f64, f64) {
        let n = buf.len() as f64;
        let mid = buf.iter().filter(|&&p| (8..=247).contains(&p)).count() as f64 / n;
        let solid = buf.iter().filter(|&&p| p < 16).count() as f64 / n;
        (mid, solid)
    }

    #[test]
    fn aa_none_bytecode_hinting_renders_solid_text() {
        // Readability regression (rho.sh fast mode): with AA on, glyph
        // edges rasterize as mid-gray that the 1-bit threshold clips
        // into thin spindly strokes. AA none + bytecode hinting must
        // render the same text page with (a) far fewer mid-gray pixels
        // and (b) a higher solid-black fraction, and (c) the mode must
        // survive a subsequent set_typography (the wrapper re-sends
        // the stored mode on every typography apply).
        let assets = Assets::prepare().unwrap();
        let mut e = Engine::open(Path::new("tests/fixtures/mini.epub"), &assets).unwrap();
        e.set_device(Device::X4);
        // Pages are rendered SEQUENTIALLY from 0 (as the worker does):
        // crengine renders a cold page differently (the fixture's
        // text comes out gray when its page is drawn first), so every
        // capture below walks 0..=idx and keeps the last buffer.
        let render_through = |e: &mut Engine, idx: usize| -> Vec<u8> {
            let mut buf = Vec::new();
            for i in 0..=idx {
                buf = e.render_page(i).unwrap().unwrap().to_vec();
            }
            buf
        };
        // First text-only page (no image rects, so no legitimate gray).
        e.set_typography(&Typography::default());
        let pages = e.paginate().unwrap();
        let mut text_page = None;
        for idx in 0..pages {
            if e.image_rects(idx).is_empty() {
                let buf = render_through(&mut e, idx);
                if buf.iter().any(|&p| p < 128) {
                    text_page = Some(idx);
                    break;
                }
            }
        }
        let idx = text_page.expect("fixture must have a text-only page");
        let render = |e: &mut Engine, aa: i32, hint: i32| -> Vec<u8> {
            e.set_typography(&Typography::default());
            e.set_rendering(aa, hint);
            e.paginate().unwrap();
            render_through(e, idx)
        };
        let aa_all = render(&mut e, FONT_AA_ALL, FONT_HINTING_AUTOHINT);
        let aa_none = render(&mut e, FONT_AA_NONE, FONT_HINTING_BYTECODE);
        let (mid_all, solid_all) = gray_stats(&aa_all);
        let (mid_none, solid_none) = gray_stats(&aa_none);
        assert_ne!(aa_all, aa_none, "AA/hinting modes must render differently");
        assert!(
            mid_none < mid_all / 5.0,
            "AA-none mid-gray {mid_none:.4} must be < 1/5 of AA-all {mid_all:.4}"
        );
        assert!(
            solid_none > solid_all,
            "AA-none solid ink {solid_none:.4} must exceed AA-all {solid_all:.4}"
        );
        // Persistence: set_typography alone (no new set_rendering call)
        // must not revert the stored mode.
        e.set_typography(&Typography::default());
        e.paginate().unwrap();
        let after_typo = render_through(&mut e, idx);
        assert_eq!(
            after_typo, aa_none,
            "rendering mode must persist across set_typography"
        );
    }

    #[test]
    fn typography_defaults_are_readable() {
        // New-install defaults: don't force justification (Default
        // alignment) and hyphenate with the book's dictionary.
        let t = Typography::default();
        assert_eq!(t.alignment, -1);
        assert_eq!(t.hyph_mode, HyphMode::Dictionary);
        assert_eq!(t.hyph_language_override, None);
    }

    #[test]
    fn per_side_margin_overrides_change_rendering_and_reset() {
        // Progress-bar reservation needs a bottom (or top) margin
        // larger than the uniform margin: the override must change
        // the render, and clearing it must reproduce uniform exactly.
        let (mut e, _a) = open_engine(480);
        let mut t = Typography::default();
        t.margin = 20;
        let uniform = render_with(&mut e, &t);
        t.margin_bottom = Some(220);
        let reserved_bottom = render_with(&mut e, &t);
        assert_ne!(reserved_bottom, uniform, "bottom override must change rendering");
        t.margin_bottom = None;
        assert_eq!(render_with(&mut e, &t), uniform, "clearing bottom override must reset");
        t.margin_top = Some(220);
        let reserved_top = render_with(&mut e, &t);
        assert_ne!(reserved_top, uniform, "top override must change rendering");
        t.margin_top = None;
        assert_eq!(render_with(&mut e, &t), uniform, "clearing top override must reset");
    }

    #[test]
    fn malformed_epub_is_an_error_not_a_panic() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("bad.epub");
        std::fs::write(&bad, b"not an epub").unwrap();
        let assets = Assets::prepare().unwrap();
        assert!(Engine::open(&bad, &assets).is_err());
    }

    fn write_test_zip(path: &Path, entries: &[(&str, &[u8])]) {
        use std::io::Write as _;
        let file = std::fs::File::create(path).unwrap();
        let mut writer = zip::ZipWriter::new(file);
        let options = zip::write::SimpleFileOptions::default()
            .compression_method(zip::CompressionMethod::Deflated);
        for (name, data) in entries {
            writer.start_file(*name, options).unwrap();
            writer.write_all(data).unwrap();
        }
        writer.finish().unwrap();
    }

    #[test]
    fn preflight_rejects_entry_count_breach() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("many.epub");
        write_test_zip(&path, &[("a.txt", b"a"), ("b.txt", b"b"), ("c.txt", b"c")]);
        assert!(
            validate_epub_archive_with_limits(&path, 2, 1024, 1024).is_err(),
            "3 entries with max_entries=2 must be rejected"
        );
    }

    #[test]
    fn preflight_rejects_per_entry_breach() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big-entry.epub");
        write_test_zip(&path, &[("big.txt", b"0123456789abcdef")]);
        assert!(
            validate_epub_archive_with_limits(&path, 100, 8, 1024).is_err(),
            "16-byte entry with max_entry=8 must be rejected"
        );
    }

    #[test]
    fn preflight_rejects_total_breach() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big-total.epub");
        // Each entry is within the per-entry cap, together over total.
        write_test_zip(&path, &[("a.txt", b"01234567"), ("b.txt", b"01234567")]);
        assert!(
            validate_epub_archive_with_limits(&path, 100, 100, 12).is_err(),
            "16 total bytes with max_total=12 must be rejected"
        );
    }

    #[test]
    fn preflight_allows_normal_small_zip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("small.epub");
        write_test_zip(&path, &[("a.txt", b"hello")]);
        assert!(validate_epub_archive_with_limits(&path, 100, 1024, 1024).is_ok());
    }

    #[test]
    fn preflight_non_zip_fails_open_ok() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("not-a-zip.epub");
        std::fs::write(&path, b"not an epub").unwrap();
        // Fail-open: crengine produces its usual error for non-zips.
        assert!(validate_epub_archive_with_limits(&path, 100, 1024, 1024).is_ok());
    }
}
