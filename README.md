# epub-to-xtc

Convert DRM-free EPUB books to XTC/XTCH for Xteink e-readers, natively with a device-accurate preview and no browser or webview.

## Usage

```powershell
cargo run
```

## License

GPL-2.0-or-later. See `LICENSE`.

crengine-ng commit: 3068d979281d6b72372d3e159cf70ba4acea0a8f (git submodule at `third_party/crengine-ng`)
Build it with `powershell -ExecutionPolicy Bypass -File scripts/build-crengine.ps1`
(MSYS2 MinGW64; installs headers + `lib/libcrengine-ng.a` + generated
`crengine-ng-config.h` into `build/crengine-install/`). Configured as briefed:
static lib, `USE_COLOR_BACKBUFFER=OFF`, `GRAY_BACKBUFFER_BITS=8` (accepted by
crengine-ng, no fallback needed), `WITH_LIBUNIBREAK=ON`.

Machine note: on the dev machine the repo lives under `Desktop`, where
`CMakeCache.txt` does not survive a cmake configure (antivirus/controlled-folder
interference; configure also takes ~75s vs ~1s elsewhere). There,
`build/crengine` is a junction to `%LOCALAPPDATA%\Temp\opencode\crengine-build`
so the scripts work unchanged; the install prefix stays in-repo. Also,
`mingw64\bin\bash.exe` does not exist in this MSYS2 install, so the `.ps1`
launches `usr\bin\bash.exe` with `MSYSTEM=MINGW64` instead.
