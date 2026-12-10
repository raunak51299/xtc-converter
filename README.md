# xtc-converter

Local desktop converter: **EPUB → XTC / XTCH** for Xteink e-readers (X4, X3) made specially for **CrossPoint firmware**, with a preview that shows the exact exported pages. Native Rust + egui, no browser involved. (Optional `.xtcz` output is for stock firmware only — CrossPoint cannot read it.)

<img src="docs/screenshot.png" alt="xtc-converter UI showing a book cover preview" width="960">

## Run

- Ready-to-run portable build: `dist\xtc-converter-win64\xtc-converter.exe` (DLLs bundled alongside — just double-click).
- Or from source: `cargo run --release` (needs MSYS2 `C:\msys64\mingw64\bin` on `PATH`, see Build).

## Features

- Devices: Xteink X4 (480×800), X3 (528×792); portrait/landscape orientations
- Output: 1-bit `.xtc`, 2-bit (4-gray) `.xtch` — both read natively by CrossPoint; optional LZ4 `.xtcz` for **stock firmware 5.1.6+ only (CrossPoint does not support it — leave Compress off)**
- Typography: font (Default/EPUB or bundled/custom TTF), size, weight, line/word spacing, alignment, margins, hyphenation (dictionary/algorithmic/off + language)
- Images: dithering (rect-aware, strength slider), dark-mode invert
- Chapters from the EPUB TOC; editable title/author; settings persist between runs
- Preview decodes the exact exported page bytes — what you see is what the device gets

## Build

Prerequisites (Windows): [rustup](https://rustup.rs) with the GNU toolchain (`stable-x86_64-pc-windows-gnu`) and [MSYS2](https://www.msys2.org) MinGW64 packages for crengine (`freetype harfbuzz libpng libjpeg-turbo libwebp fribidi zstd libutf8proc libunibreak fontconfig zlib gcc cmake ninja`).

```powershell
git clone --recursive <this-repo>   # crengine-ng submodule: third_party/crengine-ng
powershell -ExecutionPolicy Bypass -File scripts\build-crengine.ps1   # builds build\crengine-install
cargo build --release              # → target\release\xtc-converter.exe
```

The static crengine archive still links MSYS2 shared DLLs at runtime — copy them next to the exe to redistribute (see `dist\` for the set). If CMake's cache misbehaves under `Desktop\`, junction `build\crengine` to a short path such as `%LOCALAPPDATA%\Temp\opencode\crengine-build` and rebuild.

## Layout

| Path | What |
|---|---|
| `src/` | egui app (UI, worker thread, engine wrapper, settings) |
| `xtc-core/` | Pure-Rust format core: dithering, XTG/XTH codec, XTC container, XTCZ |
| `crengine-sys/` | C++ wrapper + FFI over crengine-ng; `build.rs` links `build\crengine-install` |
| `assets/` | Bundled OFL fonts + hyphenation patterns (extracted to cache at first run) |
| `scripts/` | crengine build scripts |
| `docs/superpowers/` | Design spec + implementation plan |

## Formats in one line each

- **XTG** `.xtg` — 1-bit page image · **XTH** `.xth` — 2-bit page image (high plane first, non-linear gray LUT)
- **XTC** `.xtc` / **XTCH** `.xtch` — container of XTG/XTH pages, little-endian, version `0x0100`
- **XTCZ** `.xtcz` — XTC/XTCH wrapped in LZ4 blocks (`XTZ4`, 4096-byte blocks); **stock firmware 5.1.6+ only — CrossPoint reads `.xtc`/`.xtch` but has no XTCZ support**

## License

GPL-2.0-or-later (see `LICENSE`). Links crengine-ng (GPL-2.0, pinned submodule `3068d97…`); bundled fonts are OFL (texts in `assets/fonts/`).
