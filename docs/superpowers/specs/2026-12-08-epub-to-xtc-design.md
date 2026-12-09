# EPUB to XTC - Design

- **Date:** 2026-12-08
- **Status:** Approved
- **Project root:** `epub-to-xtc/epub-to-xtc/`

## Intent and why

The user converts DRM-free EPUB books into XTC/XTCH for a Xteink e-reader (X4 / X3). The
existing converters in this workspace are browser apps built around crengine compiled to
WASM. The user wants a **local, native, fast converter with a previewer** that shows how the
converted book will actually look on the device - with **no browser or webview anywhere** in
the product.

The preview is not a separate approximation: it decodes the exact XTG/XTH page bytes that
will be written into the exported container, so "what you see" is literally "what the device
gets".

## Goals (v1)

- G1 Open an EPUB from disk and paginate it for a chosen Xteink device.
- G2 Preview the final device pages (decoded from the encoded bytes), with fast navigation.
- G3 Change typography/settings and re-paginate quickly.
- G4 Export valid XTC / XTCH, optionally XTCZ-compressed, with a chapter table from the
  EPUB's TOC and Title/Author metadata.
- G5 Stay responsive: conversion runs on a worker thread with progress and cancel.
- G6 Native desktop window (Windows tested first), no browser, no webview, no local server.

## Non-goals (v1)

PDF/comic input, DRM handling, batch library conversion, chapter editor, cover page or TOC
page generation, header/footer/progress-bar drawing into the page, custom resolutions,
multiple UI languages, uploading to XT-Cloud, mobile/touch. These are v2 candidates.

## Anti-goals

- Embedding a webview or browser, or requiring a local web server.
- A preview that differs from the exported bytes.
- Silent quality regressions: 2-bit plane order and the grey LUT must match the
  hardware-verified behavior.

## Constraints

- Development machine is Windows (win32). The app should stay portable (no Windows-only
  code outside platform shims), but only Windows is tested in v1.
- crengine is the layout engine - there is no realistic alternative for EPUB layout. Only a
  WASM build exists in this workspace, so C++ sources must be fetched and built natively.
- The XTC format is reverse-engineered. The local implementations are the reference for
  field-level behavior: `xtc-converter.web.app/app.js` (container, encoding) and
  `xtc-converter.web.app/lz4.js` (XTCZ), plus the public spec gist.
- Bundle only OFL/open licensed fonts and hyphenation patterns.

## Approaches considered

### A. C++ + Qt Widgets + native crengine

crengine is C++, so it links directly with no wrapper. Qt provides file dialogs, widgets and
a QImage preview. Fastest possible product, but requires C++/CMake/Qt tooling and the most
setup work; iteration is slower.

### B. Rust + egui + crengine behind a small C ABI wrapper (chosen)

Rust owns the app (UI, settings, encoding, container writing) and a `crengine-sys` crate
holds a thin C++ wrapper exposing a minimal C API. Cargo gives a smooth build loop, egui is
ideal for a bitmap preview plus controls, and the result is a single self-contained exe.
Cost: the wrapper layer and native crengine build.

### C. Node/TypeScript reusing the existing crengine.wasm + a native previewer

Tempting because the pipeline already exists, but the existing `engine.js` rendering path is
canvas/DOM-bound (it rasterizes `<foreignObject>` through a canvas and reads it back), so it
does not run headless without substantial shims; and a preview window from Node still needs
another UI stack. Ruled out.

**Why B:** the risky part (crengine) is boxed into a small C++ wrapper either way, while the
majority of the work (UI, preview, settings, encoding, export) is far more pleasant and
forgiving in Rust/egui than in a Qt/CMake C++ setup.

## Design

### Stack

- **Language:** Rust (stable, MSVC toolchain on Windows).
- **GUI:** `eframe`/`egui`.
- **Native file dialogs:** `rfd`.
- **crengine:** C++ built as a static library via the `cmake` crate; wrapper compiled with
  `cc`; bindings handwritten `extern "C"` (no bindgen needed if the surface stays small).
- **Compression:** `lz4_flex` (LZ4 block API) for XTCZ.
- **Settings:** `serde` + `serde_json`, stored under the OS config dir (`directories` crate).
- **Errors:** `anyhow` at the app boundary.

### Project layout

```
epub-to-xtc/
├── Cargo.toml
├── src/
│   ├── main.rs          eframe entry point
│   ├── app.rs           app state, UI layout, event handling
│   ├── ui/              panels: toolbar, settings, preview, progress
│   ├── engine.rs        safe Rust wrapper around crengine-sys
│   ├── eink.rs          quantization + Floyd-Steinberg dithering
│   ├── encode.rs        XTG / XTH page encoders
│   ├── container.rs     XTC / XTCH container writer
│   ├── xtcz.rs          XTCZ (LZ4) wrapper
│   ├── worker.rs        background conversion thread + job protocol
│   └── settings.rs      persisted user settings
├── crengine-sys/
│   ├── Cargo.toml
│   ├── build.rs         builds crengine (cmake) + wrapper.cpp (cc)
│   ├── wrapper.cpp/h    C ABI over LVDocView
│   └── src/lib.rs       raw extern "C" declarations
├── assets/fonts/        bundled OFL fonts
├── assets/hyph/         bundled hyphenation patterns
└── docs/superpowers/specs/  this document
```

### crengine integration

- Fetch and pin a crengine revision (use the same revision family that `cr2xt` builds;
  record the commit in the README). Build it as a static lib with its own CMake.
- `wrapper.cpp` exposes an opaque handle and a minimal C API:
  - open/close a document from a file path
  - set screen size (device resolution) and DPI
  - set typography: font face, font size, line spacing, margins, alignment, hyphenation
    language, embedded-vs-forced font behavior
  - paginate, query page count
  - render one page into an 8-bit grayscale buffer owned by the wrapper, with
    width/height/stride, valid until the next render
  - query TOC (chapter title + start page), document metadata (title, author, language)
  - best-effort image rectangles for the current page (for dithering only images); if
    crengine does not expose them reliably in the pinned revision, fall back to treating
    the page as text and make dithering an explicit user toggle.
- Rust side wraps the handle in a `Book` type that is only used on the worker thread.
- Fonts and hyphenation dictionaries are embedded in the binary and extracted to a cache
  directory at startup (crengine reads them by path).

### Conversion pipeline

1. Open EPUB with crengine (it parses EPUB natively), read metadata and TOC.
2. Apply screen size + typography, paginate.
3. For each page: render to grayscale, convert for e-ink, encode to XTG/XTH, cache.
4. Assemble container; optionally wrap as XTCZ; save.

E-ink conversion mirrors the verified behavior in the existing web app:

- **1-bit:** luma < 128 -> black, else white.
- **2-bit LUT:** luma > 212 -> white (00), > 127 -> light grey (10), > 42 -> dark grey
  (01), else black (11).
- **Dithering:** Floyd-Steinberg with adjustable strength, applied only inside image
  rectangles. Text is quantized without dithering (dithering glyph edges produces a comb
  artifact).

### Page encoding

- **XTG header (22 bytes):** `"XTG\0"`, width u16, height u16, colorMode u8 = 0,
  compression u8 = 0, dataSize u32, 8 bytes optional MD5 (written as zero). Bitmap:
  row-major, 8 px/byte, MSB = leftmost, **bit 1 = white**.
- **XTH header:** same with magic `"XTH\0"`. Data: two bit planes, column-major with columns
  scanned right-to-left, 8 vertical pixels per byte (MSB = top). Plane order is
  **high-bit plane first**, then low-bit plane (hardware-verified; crosspoint-reader agrees).
  `pixelValue = (bit1 << 1) | bit2`.

### Container writer

Mirrors the verified layout (see also the public spec gist):

- **Header (56 bytes):** magic `"XTC\0"` or `"XTCH"`; version u16 = `0x0100` LE;
  pageCount u16; readDirection u8 = 0; hasMetadata u8 = 1; hasThumbnails u8 = 0;
  hasChapters u8 = (TOC non-empty); currentPage u32 = 1; then u64 offsets for metadata,
  page index, page data, thumbnails (0), chapters.
- **Metadata (256 bytes):** title 128, author 64, publisher 32, language 16, createTime u32
  (Unix seconds), coverPage u16 = 0, chapterCount u16, reserved 8.
- **Chapter entries (96 bytes each):** name 80 (UTF-8, NUL-terminated, truncated), startPage
  u16, endPage u16 (inclusive; end = next chapter's start - 1, or last page), 12 reserved
  bytes.
- **Page index (16 bytes/page):** absolute offset u64, size u32 (including the page's
  22-byte header), width u16, height u16.
- **Page data:** contiguous blobs at dataOffset.
- Page numbers in chapter entries are 1-based.

### XTCZ

`"XTZ4" | u32 LE uncompressed size | u32 LE block size (4096)`, then per 4096-byte block of
the original file: u32 LE descriptor (bit 31 set = stored raw, low 31 bits = length) followed
by either the raw bytes or one standard LZ4 block. No terminator; decoders stop when the
declared uncompressed size is reached. Used only when the user enables compression
(requires device firmware 5.1.6+).

### Preview

- Decode the cached encoded page (parse the 22-byte header, unpack XTG bits or XTH planes
  through the LUT) into RGBA, upload as an egui texture.
- Display nearest-neighbor scaled to fit, with page number and dimensions shown.
- Navigation: prev/next buttons, slider, numeric jump, keyboard arrows.
- Because it decodes the exact bytes to be exported, preview fidelity is by construction.

### UI

- Top bar: Open EPUB, file name, device preset, quality (1-bit/2-bit), Export.
- Side panel: typography (font, size, line spacing, alignment, margins, hyphenation),
  images (dithering on/off + strength), output (XTCZ toggle), metadata (title/author).
- Center: preview.
- Bottom: page navigation and conversion status.
- Modal/progress overlay for running jobs with a Cancel button.
- Settings changes trigger a debounced (~300 ms) re-pagination.

### Worker and threading

- One worker thread; commands over a channel (`Open`, `ApplySettings`, `Export`, `Cancel`).
- Events back to the UI: metadata, TOC, page count, per-page encoded bytes, progress,
  error, done.
- A new settings job supersedes queued ones; cancellation is an `AtomicBool` checked
  between pages.
- Export reuses cached pages when settings are unchanged, otherwise re-renders.

### Performance targets

- 300-page novel: pagination + preview of page 1 ready in < 10 s; full export < 5 s;
  memory < 200 MB (1-bit pages are ~48 KB each, 2-bit ~96 KB).
- Native crengine avoids WASM/DOM overhead; encoding is linear in pixels. Parallelizing
  quantization/encoding is a later optimization.

### Error handling

- Errors surface in the UI (non-fatal banner + log), never panic on bad EPUBs.
- Invalid or huge documents are rejected gracefully; partial exports are not left behind
  (write to a temp file, then rename).

### Testing

- **Unit:** XTG/XTH encoders against small hand-computed fixtures; container offsets and
  field values; quantization thresholds; XTCZ round-trip.
- **Cross-check:** generate an XTCZ with the Rust code and unwrap it with the existing
  `lz4.js` (Node script), and vice versa.
- **Integration:** convert a small public-domain EPUB; parse the result with an independent
  decoder; verify chapter table and metadata.
- **Manual:** open the exported file on a real X4.

## Decided vs left to the builder

Decided: stack (Rust + egui + crengine via C wrapper), no browser/webview, preview shows the
encoded bytes, device presets X4/X3, 1-bit/2-bit + XTCZ, chapters from EPUB TOC, v1 scope
above.

Left to the builder: exact crengine revision and API surface, wrapper function list, CMake
flags, crate/module details, test fixtures, UI polish.

## Acceptance criteria

1. `cargo run` opens a native window; an EPUB can be picked with a native dialog.
2. Pages are previewed; changing font size/margins/quality re-paginates and updates.
3. Exported `.xtc`/`.xtch` opens on a X4 with correct grays and chapter list.
4. Exported `.xtcz` unwraps correctly with the existing `lz4.js`.
5. Nothing in the product is a browser, webview, or local web server.
