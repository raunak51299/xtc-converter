# EPUB to XTC Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A native desktop app (Rust + egui) that converts EPUB books into Xteink XTC/XTCH (optionally XTCZ) with a previewer that shows exactly what the device will display.

**Architecture:** Rust app owns UI, settings, page encoding and container writing. A `crengine-sys` crate wraps the C++ crengine-ng layout engine behind a minimal C ABI built as a static/shared library. `xtc-core` is a pure-Rust library for e-ink quantization, XTG/XTH encoding/decoding, XTC container building and XTCZ compression, fully unit-testable without the engine.

**Tech Stack:** Rust (edition 2021, `x86_64-pc-windows-gnu`), eframe/egui, rfd, serde, lz4_flex, cc/cmake, crengine-ng (C++), MSYS2 MinGW64.

**Spec:** `docs/superpowers/specs/2026-12-08-epub-to-xtc-design.md`

## Global Constraints

- Target: Windows, `x86_64-pc-windows-gnu`, linked with MSYS2 MinGW64 `gcc` (pinned in `.cargo/config.toml`). Only Windows is tested in v1.
- No browser, webview or local web server anywhere in the product.
- License: **GPL-2.0-or-later** (crengine-ng is GPL-2.0; the app links it). Include `LICENSE` and a README license note.
- All XTC multi-byte values are **little-endian**.
- Magic values: container `XTC\0` / `XTCH`; page `XTG\0` / `XTH\0`; compressed `XTZ4`.
- Device presets: **Xteink X4 = 480×800 @ 220 dpi**, **Xteink X3 = 528×792 @ 212 dpi**. Page index width/height always equal the device screen size.
- Container header version = `0x0100`; page numbers in chapter entries are 1-based.
- 2-bit LUT: `00`=white, `01`=dark grey, `10`=light grey, `11`=black; high-bit plane stored first.
- Never leave partial export files behind: write to a temp file, then rename.
- Pin the crengine-ng submodule commit and record it in the README.

## Review Focus

- A malformed or DRM-protected EPUB must produce a readable error, never a panic or crash (Task 8).
- UTF-8 fields (title 128 B, author 64 B, chapter name 80 B) truncated at their limit must not split a code point (Task 4).
- A book with more than 65535 pages or chapters must be rejected with an error, not silently wrapped in the u16 fields (Task 4).
- Page widths/heights not divisible by 8: padding bits must be zero and must not leak into decoding (Task 3).
- A zero-page document must be rejected at export instead of producing an invalid 0-page XTC (Task 11).
- The 2-bit grey LUT is non-linear (`01` = dark grey, `10` = light grey); swapping it is invisible for black/white and wrong for greys (Task 3).

---

### Task 1: Toolchain and workspace scaffold

**Files:**
- Create: `.cargo/config.toml`
- Create: `Cargo.toml`
- Create: `.gitignore`
- Create: `README.md`
- Create: `LICENSE` (GPL-2.0 text)
- Create: `src/main.rs`
- Create: `xtc-core/Cargo.toml`, `xtc-core/src/lib.rs`
- Create: `crengine-sys/Cargo.toml`, `crengine-sys/src/lib.rs`

**Interfaces:**
- Produces: workspace with three crates (`epub-to-xtc` root binary, `xtc-core`, `crengine-sys`) that later tasks add modules to.

- [ ] **Step 1: Install Rust and the GNU toolchain**

Run:
```powershell
winget install --id Rustlang.Rustup -e
```
Then in a new shell:
```powershell
rustup default stable-x86_64-pc-windows-gnu
rustc --version
```
Expected: `rustc` prints a version and the host is `x86_64-pc-windows-gnu`.

- [ ] **Step 2: Install MSYS2 and the crengine build dependencies**

Run:
```powershell
winget install --id MSYS2.MSYS2 -e
C:\msys64\usr\bin\bash.exe -lc "pacman -S --noconfirm --needed mingw-w64-x86_64-gcc mingw-w64-x86_64-cmake mingw-w64-x86_64-ninja mingw-w64-x86_64-python mingw-w64-x86_64-freetype mingw-w64-x86_64-harfbuzz mingw-w64-x86_64-libpng mingw-w64-x86_64-libjpeg-turbo mingw-w64-x86_64-libwebp mingw-w64-x86_64-fribidi mingw-w64-x86_64-zstd mingw-w64-x86_64-libutf8proc mingw-w64-x86_64-libunibreak mingw-w64-x86_64-fontconfig mingw-w64-x86_64-zlib"
C:\msys64\mingw64\bin\g++.exe --version
```
Expected: `g++` prints a version.

- [ ] **Step 3: Initialize the repository and workspace**

Run from the project root:
```powershell
git init
```
Write `Cargo.toml`:
```toml
[package]
name = "epub-to-xtc"
version = "0.1.0"
edition = "2021"
license = "GPL-2.0-or-later"

[workspace]
members = ["xtc-core", "crengine-sys"]
resolver = "2"

[dependencies]
xtc-core = { path = "xtc-core" }
crengine-sys = { path = "crengine-sys" }
```
`xtc-core/Cargo.toml` and `crengine-sys/Cargo.toml` are plain library packages (`name = "xtc-core"` / `"crengine-sys"`, `edition = "2021"`, `license = "GPL-2.0-or-later"`). `src/main.rs` prints `epub-to-xtc`; both lib.rs files are empty for now.

`.cargo/config.toml`:
```toml
[target.x86_64-pc-windows-gnu]
linker = "C:/msys64/mingw64/bin/gcc.exe"
```

`.gitignore`: `/target`, `/build`, `*.xtc`, `*.xtch`, `*.xtcz`.

`README.md`: project name, one-line description, `cargo run`, GPL-2.0-or-later note, and a "crengine-ng commit: (filled in Task 6)" line.

- [ ] **Step 4: Verify the workspace builds**

Run: `cargo check --workspace`
Expected: success.

- [ ] **Step 5: Commit**

```powershell
git add -A
git commit -m "chore: scaffold Rust workspace"
```

---

### Task 2: xtc-core - e-ink quantization and dithering

**Files:**
- Create: `xtc-core/src/lib.rs` (add `pub mod eink;`)
- Create: `xtc-core/src/eink.rs`

**Interfaces:**
- Produces: `pub fn dither_floyd_steinberg(gray: &mut [u8], width: usize, height: usize, levels: u8, strength: f32)`.
  - Preconditions: `gray.len() == width * height`, `levels` is 2 or 4.
  - 2 levels quantize to {0, 255}; 4 levels quantize to {0, 85, 170, 255} with thresholds 42/127/212 (`<=42`→0, `<=127`→85, `<=212`→170, else 255).
  - Diffuses `error * strength` with the Floyd–Steinberg 7/3/5/1 over 16 kernel; values clamp to 0..=255.

- [ ] **Step 1: Write the failing tests**

In `xtc-core/src/eink.rs`:
```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uniform_mid_gray_becomes_a_mix() {
        let mut gray = vec![128u8; 8 * 8];
        dither_floyd_steinberg(&mut gray, 8, 8, 2, 1.0);
        assert!(gray.contains(&0) && gray.contains(&255));
        let mean = gray.iter().map(|&v| v as i32).sum::<i32>() / gray.len() as i32;
        assert!((mean - 128).abs() <= 15, "mean {mean}");
    }

    #[test]
    fn pure_black_and_white_are_unchanged() {
        let mut black = vec![0u8; 16];
        dither_floyd_steinberg(&mut black, 4, 4, 4, 1.0);
        assert!(black.iter().all(|&v| v == 0));
        let mut white = vec![255u8; 16];
        dither_floyd_steinberg(&mut white, 4, 4, 4, 1.0);
        assert!(white.iter().all(|&v| v == 255));
    }

    #[test]
    fn two_bit_output_uses_only_four_levels() {
        let mut gray: Vec<u8> = (0..64).map(|i| (i * 4) as u8).collect();
        dither_floyd_steinberg(&mut gray, 8, 8, 4, 0.8);
        assert!(gray.iter().all(|v| matches!(v, 0 | 85 | 170 | 255)));
    }

    #[test]
    fn one_pixel_wide_does_not_panic() {
        let mut gray = vec![100u8; 8];
        dither_floyd_steinberg(&mut gray, 1, 8, 2, 1.0);
    }
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p xtc-core eink`
Expected: compile error, `dither_floyd_steinberg` not found.

- [ ] **Step 3: Implement `dither_floyd_steinberg`**

Single pass over pixels in a `f32` working buffer, serpentine not required (matches the reference web app's left-to-right order), neighbor error distribution as specified, final values clamped and rounded into the output slice.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p xtc-core eink`
Expected: 4 passed.

- [ ] **Step 5: Commit**

```powershell
git add xtc-core
git commit -m "feat(xtc-core): e-ink dithering and quantization"
```

---

### Task 3: xtc-core - XTG/XTH encode and decode

**Files:**
- Create: `xtc-core/src/encode.rs`, `xtc-core/src/decode.rs`
- Modify: `xtc-core/src/lib.rs` (`pub mod encode; pub mod decode; pub use decode::{GrayImage, DecodeError};`)

**Interfaces:**
- Produces:
  - `pub const PAGE_HEADER_SIZE: usize = 22;`
  - `pub fn encode_xtg(width: u16, height: u16, gray: &[u8]) -> Vec<u8>` (panics if `gray.len() != width*height`)
  - `pub fn encode_xth(width: u16, height: u16, gray: &[u8]) -> Vec<u8>`
  - `pub struct GrayImage { pub width: u16, pub height: u16, pub pixels: Vec<u8> }` (luma 0..=255)
  - `pub enum DecodeError { TooShort, BadMagic, BadSize }` (implements `Display` + `std::error::Error`)
  - `pub fn decode_page(data: &[u8]) -> Result<GrayImage, DecodeError>` - dispatches on `XTG\0`/`XTH\0`.

- [ ] **Step 1: Write the failing tests**

In `encode.rs`:
```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xtg_header_fields() {
        let out = encode_xtg(10, 2, &vec![255u8; 20]);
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
        gray[0 * 2 + 1] = 0;
        let out = encode_xth(2, 8, &gray);
        // planes are 2 bytes each: header, then high plane, then low plane
        assert_eq!(&out[22..26], &[0x80, 0x00, 0x80, 0x00]);
    }

    #[test]
    fn xth_high_plane_comes_first() {
        // all light grey = level 0b10 -> high plane all ones, low plane all zero
        let out = encode_xth(2, 8, &vec![170u8; 16]);
        assert_eq!(&out[22..24], &[0xFF, 0xFF]);
        assert_eq!(&out[24..26], &[0x00, 0x00]);
    }

    #[test]
    fn xtg_padding_bits_are_zero() {
        let out = encode_xtg(10, 1, &vec![255u8; 10]);
        assert_eq!(out[23] & 0b0011_1111, 0);
    }
}
```
In `decode.rs`:
```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::encode::{encode_xth, encode_xtg};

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
        short.truncate(24);
        assert_eq!(decode_page(&short), Err(DecodeError::BadSize));
    }
}
```
Note: `assert_eq!` on `Result<GrayImage, _>` requires `GrayImage: PartialEq` + `Debug` - derive them.

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p xtc-core`
Expected: compile errors for missing functions.

- [ ] **Step 3: Implement encoders and decoder**

Encoder rules (from the verified reference implementation):
- XTG: 22-byte header, then row-major bytes, 8 px/byte, MSB = leftmost, bit = `gray >= 128`.
- XTH: 22-byte header; `col_bytes = ceil(height/8)`; for `col_index` 0..width (source column `x = width-1-col_index`), each byte holds 8 vertical pixels with MSB = lowest y; two planes of `col_bytes * width`; high-bit plane written first, then low-bit plane. LUT as specified in Global Constraints.
- Both headers: magic, width u16 LE, height u16 LE, colorMode 0, compression 0, dataSize u32 LE, 8 zero MD5 bytes.
- Decoder rebuilds luma: XTG bit 1 → 255, 0 → 0; XTH level 0→255, 1→85, 2→170, 3→0.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p xtc-core`
Expected: all passed.

- [ ] **Step 5: Commit**

```powershell
git add xtc-core
git commit -m "feat(xtc-core): XTG/XTH encode and decode"
```

---

### Task 4: xtc-core - XTC/XTCH container

**Files:**
- Create: `xtc-core/src/container.rs`
- Modify: `xtc-core/src/lib.rs` (`pub mod container;`)

**Interfaces:**
- Produces:
  - `pub enum PageFormat { Xtg, Xth }`
  - `pub struct Metadata { pub title: String, pub author: String, pub publisher: String, pub language: String, pub create_time: u32 }`
  - `pub struct Chapter { pub name: String, pub start_page: u16, pub end_page: u16 }` (1-based, inclusive)
  - `pub struct Page { pub width: u16, pub height: u16, pub data: Vec<u8> }` (complete XTG/XTH image incl. header)
  - `pub enum BuildError { Empty, TooManyPages, TooManyChapters }` (`Display` + `Error`)
  - `pub fn build(format: PageFormat, pages: &[Page], chapters: &[Chapter], meta: &Metadata) -> Result<Vec<u8>, BuildError>`

- [ ] **Step 1: Write the failing tests**

```rust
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
        let m = Metadata { title: "é".repeat(200), author: "ü".repeat(100), ..meta() };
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
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p xtc-core container`
Expected: compile errors.

- [ ] **Step 3: Implement `build`**

Layout: header 56 B, metadata 256 B at 56, chapters `n*96` at 312, index `pages*16` after chapters, page data after the index. Write fields exactly as listed in the Interfaces and Global Constraints; strings are truncated to `field_len - 1` bytes on a UTF-8 char boundary and NUL-terminated by zero-fill. Chapters must satisfy `start_page >= 1`, `end_page >= start_page` (clamp end to start otherwise).

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p xtc-core`
Expected: all passed.

- [ ] **Step 5: Commit**

```powershell
git add xtc-core
git commit -m "feat(xtc-core): XTC/XTCH container writer"
```

---

### Task 5: xtc-core - XTCZ compression

**Files:**
- Create: `xtc-core/src/xtcz.rs`
- Create: `xtc-core/examples/xtcz_wrap.rs`, `xtc-core/examples/xtcz_unwrap.rs`
- Create: `scripts/reference-lz4.js` (copy of `../xtc-converter.web.app/lz4.js`)
- Create: `scripts/xtcz-crosscheck.js`
- Modify: `xtc-core/Cargo.toml` (`lz4_flex`), `xtc-core/src/lib.rs` (`pub mod xtcz;`)

**Interfaces:**
- Produces:
  - `pub const XTCZ_MAGIC: [u8; 4] = *b"XTZ4";`
  - `pub const BLOCK_SIZE: usize = 4096;`
  - `pub fn wrap(data: &[u8]) -> Vec<u8>`
  - `pub enum XtczError { BadMagic, Truncated, Lz4 }` (`Display` + `Error`)
  - `pub fn unwrap(data: &[u8]) -> Result<Vec<u8>, XtczError>`

- [ ] **Step 1: Write the failing tests**

```rust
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
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test -p xtc-core xtcz`
Expected: compile errors.

- [ ] **Step 3: Implement `wrap`/`unwrap`**

Use `lz4_flex::block::compress` / `decompress` with the known uncompressed block size. Framing exactly as in the reference (`lz4.js`): magic, u32 LE total size, u32 LE block size 4096; per block a u32 LE descriptor (bit 31 = raw, low 31 bits = payload length) then payload; no terminator. Store raw when the compressed block is not smaller.

- [ ] **Step 4: Run tests to verify they pass**

Run: `cargo test -p xtc-core`
Expected: all passed.

- [ ] **Step 5: Cross-check against the reference JS implementation**

Create `scripts/xtcz-crosscheck.js`:
```js
const fs = require('fs');
require('./reference-lz4.js');
const [mode, input, output] = process.argv.slice(2);
const data = new Uint8Array(fs.readFileSync(input));
const out = mode === 'unwrap' ? global.XtcLZ4.unwrapXtcz(data) : global.XtcLZ4.wrapXtcz(data);
fs.writeFileSync(output, Buffer.from(out));
```
Run:
```powershell
cargo build -p xtc-core --examples
Get-Content -Encoding Byte -TotalCount 20000 $env:WINDIR\System32\ntdll.dll > sample.bin
cargo run -p xtc-core --example xtcz_wrap -- sample.bin sample.xtcz
node scripts/xtcz-crosscheck.js unwrap sample.xtcz sample.by-js.bin
(Get-FileHash sample.bin).Hash -eq (Get-FileHash sample.by-js.bin).Hash
```
Expected: `True`. Then the reverse direction (JS wraps, Rust unwraps) with the same comparison.

- [ ] **Step 6: Commit**

```powershell
git add xtc-core scripts
git commit -m "feat(xtc-core): XTCZ LZ4 wrapper with JS cross-check"
```

---

### Task 6: crengine-ng native build

**Files:**
- Create: `third_party/crengine-ng` (git submodule)
- Create: `scripts/build-crengine.ps1`, `scripts/build-crengine.sh`
- Modify: `README.md` (record commit)

**Interfaces:**
- Produces: crengine-ng built under `build/crengine/` with headers, libraries and generated config header that Task 7 links against.

- [ ] **Step 1: Add the submodule**

Run:
```powershell
git submodule add https://github.com/CrazyCoder/crengine-ng.git third_party/crengine-ng
git -C third_party/crengine-ng rev-parse HEAD
```
Record the commit hash in `README.md`. (cr2xt's umbrella project builds exactly this fork; the web app in this workspace also uses crengine-ng compiled to WASM.)

- [ ] **Step 2: Write the build scripts**

`scripts/build-crengine.sh` (runs inside an MSYS2 MinGW64 shell):
```bash
set -euo pipefail
cd "$(dirname "$0")/.."
cmake -S third_party/crengine-ng -B build/crengine -G Ninja \
  -DCMAKE_BUILD_TYPE=Release \
  -DUSE_COLOR_BACKBUFFER=OFF \
  -DGRAY_BACKBUFFER_BITS=8 \
  -DCRE_BUILD_STATIC=ON -DCRE_BUILD_SHARED=OFF \
  -DWITH_LIBUNIBREAK=ON \
  -DCMAKE_INSTALL_PREFIX="$PWD/build/crengine-install"
cmake --build build/crengine -j
cmake --install build/crengine
```
`scripts/build-crengine.ps1`:
```powershell
$root = (Get-Location).Path
$unix = & C:\msys64\usr\bin\cygpath.exe -u $root
& C:\msys64\mingw64\bin\bash.exe -lc "cd '$unix' && bash scripts/build-crengine.sh"
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
```

- [ ] **Step 3: Build and verify the install tree**

Run: `powershell -ExecutionPolicy Bypass -File scripts/build-crengine.ps1`
Expected: cmake finishes and `build/crengine-install/` contains `include/crengine-ng.h`-style headers, `lib/libcrengine-ng.a` (name may differ) and a generated config header. If `GRAY_BACKBUFFER_BITS=8` is rejected by crengine-ng, use `4` and note it in the README (the app scales the returned grey values to 0..255 either way). If the static build fails to configure, retry with `-DCRE_BUILD_SHARED=ON -DCRE_BUILD_STATIC=OFF` and record that decision in the README.

- [ ] **Step 4: Commit**

```powershell
git add .gitmodules third_party/crengine-ng scripts README.md
git commit -m "build: add pinned crengine-ng submodule and build scripts"
```

---

### Task 7: crengine-sys wrapper and bindings

**Files:**
- Create: `crengine-sys/wrapper.h`, `crengine-sys/wrapper.cpp`
- Create: `crengine-sys/build.rs`
- Modify: `crengine-sys/src/lib.rs`, `crengine-sys/Cargo.toml` (`cc`, dev-deps `zip`, `tempfile`)
- Create: `tests/fixtures/mini.epub` (generated), `crengine-sys/examples/make-fixture.rs`
- Create: `crengine-sys/tests/smoke.rs`

**Interfaces:**
- Produces the C ABI (declared in `wrapper.h`, mirrored as `extern "C"` in `lib.rs`):
```c
typedef struct XtcBook XtcBook;
typedef struct { int x, y, w, h; } XtcRect;

XtcBook* xtc_book_open(const char* epub_path, const char* font_dir, const char* hyph_dir);
void     xtc_book_close(XtcBook* book);
void     xtc_book_set_screen(XtcBook* book, int width, int height, int dpi);
void     xtc_book_set_typography(XtcBook* book, const char* font_face, int font_size,
                                 int line_spacing_pct, int margin_top, int margin_bottom,
                                 int margin_left, int margin_right, int alignment,
                                 const char* hyph_language);
int      xtc_book_paginate(XtcBook* book);      /* 0 = ok */
int      xtc_book_page_count(XtcBook* book);
const unsigned char* xtc_book_render_page(XtcBook* book, int page_index,
                                          int* out_width, int* out_height);
int      xtc_book_image_rects(XtcBook* book, int page_index, XtcRect* out, int capacity);
int      xtc_book_toc(XtcBook* book, char* titles, int title_stride, int* start_pages, int capacity);
void     xtc_book_metadata(XtcBook* book, char* title, int title_cap,
                           char* author, int author_cap, char* language, int lang_cap);
```

- [ ] **Step 1: Generate the EPUB fixture**

`crengine-sys/examples/make-fixture.rs` writes `../tests/fixtures/mini.epub` (via `CARGO_MANIFEST_DIR`) with the `zip` crate: `mimetype` first and stored (`application/epub+zip`), `META-INF/container.xml`, `OEBPS/content.opf` (EPUB2, title "Fixture Book", creator "Fixture Author", language "en", two spine items), `OEBPS/chapter1.xhtml` (3 paragraphs of lorem text and one small embedded PNG image), `OEBPS/chapter2.xhtml` (2 paragraphs), `OEBPS/toc.ncx` with two nav points. Run:
```powershell
cargo run -p crengine-sys --example make-fixture
```
Expected: `tests/fixtures/mini.epub` exists.

- [ ] **Step 2: Write the failing smoke test**

`crengine-sys/tests/smoke.rs`:
```rust
use crengine_sys::*;

fn fixture() -> std::path::PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../tests/fixtures/mini.epub")
}

#[test]
fn opens_fixture_and_renders() {
    unsafe {
        let path = std::ffi::CString::new(fixture().to_str().unwrap()).unwrap();
        let empty = std::ffi::CString::new("").unwrap();
        let book = xtc_book_open(path.as_ptr(), empty.as_ptr(), empty.as_ptr());
        assert!(!book.is_null());
        xtc_book_set_screen(book, 480, 800, 220);
        assert_eq!(xtc_book_paginate(book), 0);
        let pages = xtc_book_page_count(book);
        assert!(pages > 0);
        let mut w = 0; let mut h = 0;
        let buf = xtc_book_render_page(book, 0, &mut w, &mut h);
        assert!(!buf.is_null());
        assert_eq!((w, h), (480, 800));
        xtc_book_close(book);
    }
}

#[test]
fn reads_metadata_and_toc() {
    unsafe {
        let path = std::ffi::CString::new(fixture().to_str().unwrap()).unwrap();
        let empty = std::ffi::CString::new("").unwrap();
        let book = xtc_book_open(path.as_ptr(), empty.as_ptr(), empty.as_ptr());
        assert!(!book.is_null());
        let mut title = [0i8; 256];
        let mut author = [0i8; 256];
        let mut lang = [0i8; 32];
        xtc_book_metadata(book, title.as_mut_ptr(), 256, author.as_mut_ptr(), 256, lang.as_mut_ptr(), 32);
        let title = std::ffi::CStr::from_ptr(title.as_ptr()).to_str().unwrap();
        assert_eq!(title, "Fixture Book");
        let mut pages = [0i32; 32];
        let mut titles = vec![0u8; 32 * 128];
        let n = xtc_book_toc(book, titles.as_mut_ptr() as *mut i8, 128, pages.as_mut_ptr(), 32);
        assert_eq!(n, 2);
        xtc_book_close(book);
    }
}

#[test]
fn bad_path_returns_null() {
    unsafe {
        let path = std::ffi::CString::new("Z:/does/not/exist.epub").unwrap();
        let empty = std::ffi::CString::new("").unwrap();
        assert!(xtc_book_open(path.as_ptr(), empty.as_ptr(), empty.as_ptr()).is_null());
    }
}
```

- [ ] **Step 3: Run the test to verify it fails**

Run: `cargo test -p crengine-sys`
Expected: link error (no wrapper yet).

- [ ] **Step 4: Implement the C++ wrapper**

`wrapper.cpp` keeps an `LVDocView*` (plus a cached `std::vector<lvsize_t>` for the last rendered page buffer). Implementation notes:
- Use the crengine-ng API exactly as crqt-ng's XTC export does (`crqt-ng/src/xtexportdlg.cpp`, `xtexportprofile.cpp`) and the WASM glue in `../xtc-converter.web.app/engine.js` for the renderer contract.
- Create the view, set `PROP_PAGE_WIDTH`/`PROP_PAGE_HEIGHT` (or the equivalent `setFixedPageSize`), set margins, font face/size, line spacing, alignment, hyphenation language, fonts directory (`PROP_FONT_DIRECTORIES`) and hyphenation directory.
- `xtc_book_load` via `LoadDocument`; paginate by calling `Render()`/`getPageCount()` until stable.
- `xtc_book_render_page`: `goToPage(index)`, `Render()`, then fetch the page bitmap (`getPageImage`/`getDib` per cr2xt usage), convert to 8-bit grayscale, cache it in the wrapper, return pointer + dims.
- `xtc_book_image_rects`: use the same accessor the web renderer uses for `getPageImageRects`; if the pinned revision has no public accessor, return 0.
- TOC: iterate the crengine TOC tree, copy titles (NUL-terminated, truncated to `title_stride`) and start pages into the caller arrays.
- Metadata: `getTitle`, `getAuthor`, `getLanguage` equivalents.

`build.rs`:
- Read `CRENGINE_INSTALL_DIR` (default `build/crengine-install`).
- `cc::Build` for `wrapper.cpp`: includes of the install include dir (and generated config dir), defines needed by crengine-ng (`-D...` from its config), C++17.
- Emit `cargo:rustc-link-search=native=<install>/lib`, `cargo:rustc-link-lib=static=crengine-ng` (or the actual lib name) and the dependency libraries. Get the dependency list from `build/crengine-install/lib/pkgconfig/*.pc` (`Libs.private`) or the cr2xt BUILD.md list: freetype, harfbuzz, png, jpeg, webp, fribidi, zstd, utf8proc, unibreak, fontconfig, z. Re-run on `build.rs` and the install dir.

- [ ] **Step 5: Implement `lib.rs` extern declarations**

Mirror `wrapper.h` with `#[link]`-free `extern "C"` blocks (link flags come from build.rs). Add `#![allow(non_camel_case_types)]` and a `pub use` for the types.

- [ ] **Step 6: Run the tests to verify they pass**

Run: `cargo test -p crengine-sys`
Expected: 3 passed (this also proves the fixture is valid and the engine renders 480×800 pages).

- [ ] **Step 7: Commit**

```powershell
git add crengine-sys tests
git commit -m "feat(crengine-sys): C ABI wrapper over crengine-ng"
```

---

### Task 8: app engine wrapper and assets

**Files:**
- Create: `src/engine.rs`, `src/assets.rs`
- Create: `assets/fonts/` (copied TTF files + OFL license texts), `assets/hyph/` (copied `.pattern` files)
- Modify: `src/main.rs` (`mod engine; mod assets;`)

**Interfaces:**
- Produces:
  - `pub struct Device { pub width: u16, pub height: u16, pub dpi: u16 }` with `Device::X4` / `Device::X3` constants.
  - `pub struct Typography { pub font_face: String, pub font_size: u16, pub line_spacing_pct: u16, pub margin: u16, pub alignment: u8, pub hyph_language: Option<String> }`
  - `pub struct TocEntry { pub title: String, pub start_page: u16 }` (0-based from crengine)
  - `pub struct BookMetadata { pub title: String, pub author: String, pub language: String }`
  - `pub struct Engine` with `open(epub: &Path, assets: &Assets) -> anyhow::Result<Engine>`, `set_device(&mut self, device: Device)`, `set_typography(&mut self, t: &Typography)`, `paginate(&mut self) -> anyhow::Result<usize>`, `render_page(&mut self, index: usize) -> anyhow::Result<Option<&[u8]>>`, `image_rects(&mut self, index: usize) -> Vec<Rect>`, `toc(&mut self) -> Vec<TocEntry>`, `metadata(&mut self) -> BookMetadata`.
  - `pub struct Assets { pub font_dir: PathBuf, pub hyph_dir: PathBuf }` with `Assets::prepare() -> anyhow::Result<Assets>` extracting embedded files to a cache dir.

- [ ] **Step 1: Copy assets**

```powershell
New-Item -ItemType Directory -Force assets\fonts, assets\hyph | Out-Null
Copy-Item ..\x4converter.rho.sh\fonts\Literata-Regular.ttf, ..\x4converter.rho.sh\fonts\Literata-Italic.ttf assets\fonts\
Copy-Item ..\x4converter.rho.sh\fonts\EBGaramond-Regular.ttf, ..\x4converter.rho.sh\fonts\EBGaramond-Italic.ttf assets\fonts\
Copy-Item ..\x4converter.rho.sh\fonts\CrimsonPro-Regular.ttf, ..\x4converter.rho.sh\fonts\CrimsonPro-Italic.ttf assets\fonts\
Copy-Item ..\xtc-converter.web.app\hyph\en.pattern, ..\xtc-converter.web.app\hyph\de.pattern, ..\xtc-converter.web.app\hyph\fr.pattern, ..\xtc-converter.web.app\hyph\es.pattern assets\hyph\
```
Download the matching OFL texts into `assets/fonts/` (e.g. `https://raw.githubusercontent.com/google/fonts/main/ofl/literata/OFL.txt`, `ebgaramond`, `crimsonpro`) and write `assets/README.md` listing each file's source and license.

- [ ] **Step 2: Write the failing tests**

`src/assets.rs` test: `prepare_into(tempdir)` creates the expected font and pattern file names, and the font files start with a TrueType magic (`0x00010000` or `OTTO`). `src/engine.rs` tests (using the fixture at `tests/fixtures/mini.epub`):
```rust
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
fn malformed_epub_is_an_error_not_a_panic() {
    let dir = tempfile::tempdir().unwrap();
    let bad = dir.path().join("bad.epub");
    std::fs::write(&bad, b"not an epub").unwrap();
    let assets = Assets::prepare().unwrap();
    assert!(Engine::open(&bad, &assets).is_err());
}
```

- [ ] **Step 3: Run tests to verify they fail**

Run: `cargo test engine assets`
Expected: compile errors.

- [ ] **Step 4: Implement `assets.rs`**

Embed with `include_bytes!` (or `include_dir` if added), extract to `directories::ProjectDirs` cache dir on first run (skip if file exists with same length), return the paths.

- [ ] **Step 5: Implement `engine.rs`**

Safe wrapper: owns the raw pointer, `Drop` closes, `unsafe impl Send`, converts C strings (`CString::new` with interior-NUL error handling), copies TOC titles out of the fixed stride buffer up to the first NUL, maps `render_page` to a slice with a lifetime tied to `&mut self`. `Typography::default()` = Literata, 18, 120 %, margin 12, alignment 3 (justify), hyphenation from `None`.

- [ ] **Step 6: Run tests to verify they pass**

Run: `cargo test`
Expected: all passed.

- [ ] **Step 7: Commit**

```powershell
git add src assets tests
git commit -m "feat: safe engine wrapper and embedded assets"
```

---

### Task 9: worker thread

**Files:**
- Create: `src/worker.rs`
- Modify: `src/main.rs` (`mod worker;`)

**Interfaces:**
- Produces:
```rust
pub struct PageSet { pub pages: Vec<Vec<u8>>, pub width: u16, pub height: u16 }
pub struct TocChapter { pub title: String, pub start_page: u16 } // 1-based
pub enum Quality { OneBit, TwoBit }
pub struct ConvertSettings {
    pub device: Device,
    pub quality: Quality,
    pub typography: Typography,
    pub dither: bool,
    pub dither_strength: f32,
    pub title_override: Option<String>,
    pub author_override: Option<String>,
}
pub enum Command { Open(PathBuf), Apply(ConvertSettings), Export(PathBuf), Cancel }
pub enum Event {
    Opened { metadata: BookMetadata, toc: Vec<TocChapter> },
    Page { index: usize, data: Vec<u8> },
    Paginated { page_count: usize },
    Progress { done: usize, total: usize },
    Exported(PathBuf),
    Error(String),
    Done,
}
pub struct WorkerHandle { /* tx: Sender<Command>, rx: Receiver<Event>, cancel: Arc<AtomicBool> } }
impl WorkerHandle { pub fn spawn() -> Self; pub fn send(&self, cmd: Command); pub fn drain(&self) -> Vec<Event>; }
```

- [ ] **Step 1: Write the failing test**

`src/worker.rs` (integration-style, using the fixture):
```rust
#[test]
fn open_paginate_and_render_streams_pages() {
    let w = WorkerHandle::spawn();
    w.send(Command::Open(PathBuf::from("tests/fixtures/mini.epub")));
    let events = collect_until_done(&w, std::time::Duration::from_secs(60));
    assert!(events.iter().any(|e| matches!(e, Event::Opened { .. })));
    assert!(events.iter().any(|e| matches!(e, Event::Paginated { page_count } if *page_count > 0)));
    let pages: Vec<_> = events.iter().filter(|e| matches!(e, Event::Page { .. })).collect();
    assert!(!pages.is_empty());
}

#[test]
fn cancel_stops_the_run() {
    let w = WorkerHandle::spawn();
    w.send(Command::Open(PathBuf::from("tests/fixtures/mini.epub")));
    w.send(Command::Cancel);
    let events = collect_until_done(&w, std::time::Duration::from_secs(60));
    assert!(events.iter().any(|e| matches!(e, Event::Done)));
}
```
`collect_until_done` loops on `drain()` + `std::thread::sleep(10ms)` until `Done` or timeout.

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test worker`
Expected: compile error.

- [ ] **Step 3: Implement the worker**

Spawns a thread that owns the `Engine`. On `Open`: open, emit `Opened` (converting the engine's 0-based `TocEntry.start_page` to the 1-based `TocChapter.start_page`), paginate, emit `Paginated`, then encode every page (`eink::dither_floyd_steinberg` on image rects only when `dither` is enabled, then `encode_xtg`/`encode_xth`) emitting `Page` + `Progress`; emit `Done`. `Apply` replaces settings and re-runs; pending applies are coalesced (keep only the newest). `Cancel` sets the shared `AtomicBool`; the page loop checks it and stops with `Done`. `Export` builds the container via `xtc_core::container::build`, optionally wraps XTCZ, writes to a temp file and renames, then emits `Exported`.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test worker`
Expected: 2 passed.

- [ ] **Step 5: Commit**

```powershell
git add src
git commit -m "feat: background conversion worker"
```

---

### Task 10: UI shell and preview

**Files:**
- Create: `src/app.rs`, `src/preview.rs`
- Modify: `src/main.rs` (eframe entry point), `Cargo.toml` (`eframe`, `rfd`, `serde`, `serde_json`, `directories`)

**Interfaces:**
- Consumes: `WorkerHandle`, `Command`, `Event`, `Device`, `Quality`.
- Produces: `pub struct App` implementing `eframe::App`, and `pub fn page_to_color_image(img: &GrayImage) -> egui::ColorImage`.

- [ ] **Step 1: Write the failing preview test**

`src/preview.rs`:
```rust
#[test]
fn maps_four_greys_to_rgba() {
    let img = GrayImage { width: 4, height: 1, pixels: vec![255, 170, 85, 0] };
    let ci = page_to_color_image(&img);
    assert_eq!(ci.size, [4, 1]);
    let px: Vec<_> = ci.pixels.iter().map(|p| (p.r(), p.g(), p.b(), p.a())).collect();
    assert_eq!(px, vec![(255,255,255,255), (170,170,170,255), (85,85,85,255), (0,0,0,255)]);
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test preview`
Expected: compile error.

- [ ] **Step 3: Implement the preview mapping and the app shell**

`page_to_color_image`: decode `GrayImage` → `egui::ColorImage` with `egui::Color32::from_gray`.

`App` state: `worker: WorkerHandle`, `pages: Vec<Vec<u8>>`, `toc`, `metadata`, `page_count`, `current_page`, `settings`, `preview_texture: Option<TextureHandle>`, `progress`, `error`, `dirty` (debounce timestamp). `update()` drains worker events, uploads the current page texture on change, and draws:
- Top bar: `Open EPUB…` (rfd dialog), file name, device combo (Xteink X4 / Xteink X3), quality combo (1-bit XTC / 2-bit XTCH), `Export…`.
- Right panel: font combo (Literata / EB Garamond / Crimson Pro), size slider 14..40, line spacing 80..160 %, margin 0..40, alignment combo, hyphenation checkbox, dithering checkbox + strength slider 0..100 %, `Compress (XTCZ)` checkbox, Title/Author text edits.
- Center: the preview texture, nearest-neighbour, scaled to fit, with `Page N / M`.
- Bottom: prev/next buttons, page slider, keyboard arrows, progress bar and `Cancel` while converting.
- Settings changes mark `dirty`; after 300 ms of no change send `Command::Apply`.

- [ ] **Step 4: Manual verification**

Run: `cargo run`
Checklist:
1. Window opens; `Open EPUB…` picks `tests/fixtures/mini.epub`.
2. Page 1 appears as a 480×800 preview; next/prev and slider navigate.
3. Changing font size re-paginates after the debounce and the preview updates.
4. Switching to 2-bit changes the page (`XTCH` look, greys visible on the image).
5. No browser or webview is involved.

- [ ] **Step 5: Commit**

```powershell
git add src Cargo.toml
git commit -m "feat: egui app shell with device preview"
```

---

### Task 11: export flow

**Files:**
- Create: `src/export.rs`
- Modify: `src/app.rs` (export button wiring), `src/worker.rs` (export path), `src/main.rs` (`mod export;`)

**Interfaces:**
- Produces:
  - `pub fn sanitize_filename(title: &str) -> String` - replace `<>:"/\|?*` and control chars with `_`, trim trailing dots/spaces, fallback `"book"`.
  - `pub fn export_path_for(title: &str, quality: Quality, compressed: bool) -> PathBuf` - extension `xtc` / `xtch` / `xtcz`.
  - `pub fn ensure_exportable(page_count: usize) -> Result<(), String>` - `Err("no pages to export")` when `page_count == 0`.
  - `pub fn chapters_from_toc(toc: &[TocChapter], page_count: usize) -> Vec<xtc_core::container::Chapter>` - 1-based start pages, end = next start - 1 (min start), last ends at `page_count`.

- [ ] **Step 1: Write the failing tests**

`src/export.rs`:
```rust
#[test]
fn sanitizes_filenames() {
    assert_eq!(sanitize_filename("A/B: C?*"), "A_B_ C__");
    assert_eq!(sanitize_filename("..."), "book");
    assert_eq!(sanitize_filename(""), "book");
    assert_eq!(sanitize_filename("Normal Title"), "Normal Title");
}

#[test]
fn extensions_follow_format() {
    assert_eq!(export_path_for("B", Quality::OneBit, false), PathBuf::from("B.xtc"));
    assert_eq!(export_path_for("B", Quality::TwoBit, false), PathBuf::from("B.xtch"));
    assert_eq!(export_path_for("B", Quality::OneBit, true), PathBuf::from("B.xtcz"));
}

#[test]
fn empty_export_is_rejected() {
    assert!(ensure_exportable(0).is_err());
    assert!(ensure_exportable(1).is_ok());
}

#[test]
fn chapters_are_converted_to_one_based_inclusive_ranges() {
    let toc = vec![
        TocChapter { title: "One".into(), start_page: 1 },
        TocChapter { title: "Two".into(), start_page: 5 },
        TocChapter { title: "Three".into(), start_page: 5 },
    ];
    let ch = chapters_from_toc(&toc, 10);
    assert_eq!(ch[0], Chapter { name: "One".into(), start_page: 1, end_page: 4 });
    assert_eq!(ch[1], Chapter { name: "Two".into(), start_page: 5, end_page: 10 });
}
```

- [ ] **Step 2: Run tests to verify they fail**

Run: `cargo test export`
Expected: compile errors.

- [ ] **Step 3: Implement `export.rs`**

`sanitize_filename` replaces each forbidden char with `_`, trims trailing `.`/spaces, and falls back to `"book"` when empty. `chapters_from_toc` clamps ranges to `1..=page_count`, ensures `end >= start`, and merges duplicate start pages by keeping the first title.

- [ ] **Step 4: Wire the export button and verify end-to-end**

`Export…` opens an rfd save dialog with `export_path_for(...)` as the default name, sends `Command::Export(path)`, shows the progress overlay, and on `Event::Exported` shows the saved path. On `Event::Error` show a banner and keep the app usable. In the worker, reject export when there are no pages (`Error("no pages to export")`).

Run: `cargo run`, open the fixture, export `mini.xtc`, then verify the file:
```powershell
Format-Hex -Path mini.xtc -Count 64
```
Expected: starts with `58 54 43 00` (`XTC\0`) and the version bytes `00 01` at offset 4. Export `mini.xtcz` and check it starts with `XTZ4`; unwrap it with the Task 5 cross-check script and diff against `mini.xtc`.

- [ ] **Step 5: Run the full test suite**

Run: `cargo test --workspace`
Expected: all passed.

- [ ] **Step 6: Commit**

```powershell
git add src
git commit -m "feat: XTC export flow"
```

---

### Task 12: settings persistence, polish and docs

**Files:**
- Create: `src/settings.rs`
- Modify: `src/app.rs`, `src/main.rs` (`mod settings;`), `README.md`

**Interfaces:**
- Produces: `pub struct Settings` (device preset, quality, typography, dither toggle/strength, compress toggle, window size) with `Default`, `Settings::load() -> Settings` and `Settings::save(&self)`. Persisted as JSON at `directories::ProjectDirs::from("", "", "epub-to-xtc")` config dir.

- [ ] **Step 1: Write the failing test**

`src/settings.rs`:
```rust
#[test]
fn settings_roundtrip_through_json() {
    let s = Settings { dither: true, dither_strength: 0.5, ..Settings::default() };
    let text = serde_json::to_string(&s).unwrap();
    let back: Settings = serde_json::from_str(&text).unwrap();
    assert_eq!(back.dither, true);
    assert_eq!(back.dither_strength, 0.5);
}

#[test]
fn unknown_fields_do_not_break_loading() {
    let s: Settings = serde_json::from_str(r#"{"dither": true, "future_field": 1}"#).unwrap();
    assert!(s.dither);
}
```
(The second test requires `#[serde(default)]` on the struct.)

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test settings`
Expected: compile error.

- [ ] **Step 3: Implement settings and wire them into the app**

Load on startup (fall back to defaults on any error), save on change (debounced or on exit), apply device/quality/typography to the initial state. The app maps `Settings` into the worker's `ConvertSettings` (title/author overrides from the text fields). Add a `Reset settings` button. Also finish the progress overlay: show the phase (`Rendering page N/M`, `Compressing`, `Writing`), a `Cancel` button, and keep the last error visible until dismissed.

- [ ] **Step 4: Run the full test suite**

Run: `cargo test --workspace`
Expected: all passed.

- [ ] **Step 5: Update the README**

Include: project description, screenshot placeholder, build prerequisites (rustup GNU toolchain, MSYS2 packages, crengine build script), run instructions, runtime DLL notes (`libstdc++-6.dll`, `libgcc_s_seh-1.dll`, `libwinpthread-1.dll`, crengine dependency DLLs if shared), the pinned crengine-ng commit, format notes (XTC/XTCH/XTCZ) and the GPL-2.0-or-later license note.

- [ ] **Step 6: Final verification**

1. `cargo test --workspace` passes.
2. `cargo run` → open a real EPUB → preview pages → export `.xtc` and `.xtcz`.
3. Copy the exported file to a Xteink X4 and confirm it opens, pages render, chapter list appears.
4. Performance check on a real ~300-page EPUB: note the time to first preview, full export time and peak memory (`Get-Process` WorkingSet) and record the numbers in the README. Targets: preview < 10 s, export < 5 s, memory < 200 MB.
5. `git status` is clean.

- [ ] **Step 7: Commit**

```powershell
git add -A
git commit -m "feat: settings persistence and polish"
```
