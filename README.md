# epub-to-xtc

Convert DRM-free EPUB books to XTC/XTCH/XTCZ for Xteink e-readers, natively
with a device-accurate preview and no browser or webview.

![epub-to-xtc screenshot](docs/screenshot.png)

<!-- Screenshot placeholder: drop a window capture at docs/screenshot.png. -->

Open an EPUB, preview the exact pages that will be written (1-bit XTC or
2-bit XTCH, for the Xteink X4 or X3 screen), adjust typography/dithering and
the embedded title/author/chapters, then export `.xtc`, `.xtch`, or
compressed `.xtcz`. User settings (device, quality, typography, dithering,
compression, window size) persist as JSON in the config dir reported by
`directories::ProjectDirs::from("", "", "epub-to-xtc")`
(`%APPDATA%\epub-to-xtc\config\settings.json` on Windows) and can be restored
with the **Reset settings** button in the settings panel.

## Usage

```powershell
cargo run
```

## Build prerequisites

Windows only (v1). You need:

1. **Rust with the GNU toolchain** (the linker is pinned to MSYS2's gcc in
   `.cargo/config.toml`):

   ```powershell
   rustup toolchain install stable-x86_64-pc-windows-gnu
   rustup default stable-x86_64-pc-windows-gnu
   ```

2. **MSYS2** with the MinGW64 build dependencies:

   ```powershell
   winget install --id MSYS2.MSYS2 -e
   C:\msys64\usr\bin\bash.exe -lc "pacman -S --noconfirm --needed mingw-w64-x86_64-gcc mingw-w64-x86_64-cmake mingw-w64-x86_64-ninja mingw-w64-x86_64-python mingw-w64-x86_64-freetype mingw-w64-x86_64-harfbuzz mingw-w64-x86_64-libpng mingw-w64-x86_64-libjpeg-turbo mingw-w64-x86_64-libwebp mingw-w64-x86_64-fribidi mingw-w64-x86_64-zstd mingw-w64-x86_64-libutf8proc mingw-w64-x86_64-libunibreak mingw-w64-x86_64-fontconfig mingw-w64-x86_64-zlib"
   ```

3. **crengine-ng** (pinned submodule, see below), built as a static library:

   ```powershell
   git submodule update --init
   powershell -ExecutionPolicy Bypass -File scripts/build-crengine.ps1
   ```

   This installs headers + `lib/libcrengine-ng.a` + generated
   `crengine-ng-config.h` into `build/crengine-install/`. Configured as
   briefed: static lib, `USE_COLOR_BACKBUFFER=OFF`, `GRAY_BACKBUFFER_BITS=8`
   (accepted by crengine-ng, no fallback needed), `WITH_LIBUNIBREAK=ON`.

   Machine note: on the dev machine the repo lives under `Desktop`, where
   `CMakeCache.txt` does not survive a cmake configure
   (antivirus/controlled-folder interference; configure also takes ~75s vs
   ~1s elsewhere). There, `build/crengine` is a junction to
   `%LOCALAPPDATA%\Temp\opencode\crengine-build` so the scripts work
   unchanged; the install prefix stays in-repo. If that Temp target is wiped,
   recreate the junction from the repo root with:

   ```powershell
   cmd /c mklink /J build\crengine %LOCALAPPDATA%\Temp\opencode\crengine-build
   ```

   Also, `mingw64\bin\bash.exe` does not exist in this MSYS2 install, so the
   `.ps1` launches `usr\bin\bash.exe` with `MSYSTEM=MINGW64` instead.

4. Build and test:

   ```powershell
   $env:PATH = "C:\msys64\mingw64\bin;" + $env:PATH
   cargo test --workspace
   cargo build
   ```

   (Prepending `C:\msys64\mingw64\bin` to `PATH` is needed so the test/app
   binaries can load the MSYS2 runtime DLLs below.)

## Runtime DLL notes

Although crengine itself is linked as a static archive
(`libcrengine-ng.a`), it still dynamically links its MSYS2 shared-library
dependencies, so the resulting executable needs those DLLs at runtime —
keep `C:\msys64\mingw64\bin` on `PATH`, or copy the DLLs next to the exe
when redistributing.

Verified with `objdump -p` on the debug executable: it directly imports
`libstdc++-6.dll`, `libfontconfig-1.dll`, `libfreetype-6.dll`,
`libfribidi-0.dll`, `libharfbuzz-0.dll`, `libintl-8.dll`, `libjpeg-8.dll`,
`libpng16-16.dll`, `libunibreak-7.dll`, `libutf8proc.dll`, `libwebp-7.dll`,
`libwebpdemux-2.dll`, `libzstd.dll`, and `zlib1.dll` (plus Windows system
DLLs). Those in turn pull in `libgcc_s_seh-1.dll` and `libwinpthread-1.dll`
(via `libstdc++-6.dll`) and a few second-level libraries
(`libbrotlidec.dll`, `libbz2-1.dll`, `libglib-2.0-0.dll`,
`libgraphite2.dll`), so bundling just the direct imports is not sufficient —
either keep MSYS2 on `PATH` or bundle the full transitive set.

## Formats

- **XTC** — 1-bit pages (XTG) for Xteink devices.
- **XTCH** — 2-bit (4-level grayscale) pages (XTH).
- **XTCZ** — the XTC/XTCH container LZ4-wrapped (`XTZ4`); produced by
  wrapping the same container bytes, so it unwraps to an identical file.

## Performance

Targets: first preview < 10 s, export < 5 s, memory < 200 MB.

Measured 2026-12-09 on the dev machine with a **locally generated synthetic
EPUB** (30 text-only chapters, no images; paginated to 450 pages at the X4
defaults), driving the conversion worker headlessly in a debug-profile test
harness (no GUI rendering; debug is the slow profile, so these are
conservative):

| Measurement | Result | Target |
| --- | --- | --- |
| Open → first preview page streamed | 0.14 s | < 10 s |
| Full paginate + render + encode (450 pages) | 2.34 s | — |
| Export `.xtc` (21,620,292 bytes) | 0.03 s | < 5 s |
| Export `.xtcz` (7,038,191 bytes, LZ4) | 0.65 s | < 5 s |
| Process working set after conversion | 47,017,984 bytes (~45 MiB) | < 200 MB |

For context, the debug GUI app idling at startup measured ~141 MB working
set in a launch smoke test (window alive/responding, clean exit).

**Not yet measured — pending human verification:**

- Companion check on the maintainer's real ~300-page EPUB (time to first
  preview, full export, peak `WorkingSet` in the GUI via `Get-Process`).
- Copying an exported file to a physical Xteink X4 and confirming it opens,
  pages render, and the chapter list appears.

## License

GPL-2.0-or-later. See `LICENSE`.

crengine-ng commit: 3068d979281d6b72372d3e159cf70ba4acea0a8f (git submodule at `third_party/crengine-ng`)
