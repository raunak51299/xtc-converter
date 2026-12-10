# Progress Bar Suite Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Draw rho.sh's progress-bar furniture into exported pages (and preview, which shows the same bytes), with the same settings, layout math, and margin reservation as rho.

**Architecture:** New pure-Rust module `src/progress.rs` (bar-height/margin math + bitmap drawing with `fontdue` over the bundled Noto Sans). `Settings` gains a `ProgressSettings` group mirrored to rho defaults; the worker computes effective page margins (rho `computePageMargins`), applies them per-side via Typography, and draws the bar per page after negative-invert and before 180° rotation/encode — mirroring rho's finalize order.

**Tech Stack:** Rust, egui (UI), fontdue (bitmap text), crengine-ng via existing FFI (no ABI change needed except possibly margin plumbing).

**Spec:** `docs/superpowers/specs/2026-12-08-epub-to-xtc-design.md` (v1 deferred progress bar as non-goal; this plan supersedes that deferral per user request — "same as how rho has done").

## Global Constraints

- Mirror rho exactly where specified: `../x4converter.rho.sh/index.html` `drawProgressIndicator` (~1830), `computePageMargins` (~2024), `getChapterInfoForPage` (~1726), `getChapterPositions` (~1803). Constants: bar heights 14 / 20 (fullwidth) / 28 (extended).
- Rho defaults (all ON unless noted): enabled, position=bottom, hideBarOnCover, showProgressLine(Book), showChapterMarks, showPageInfo, showBookPercent, showChapterPage; OFF: showChapterProgress, fullWidth, showChapterPercent. Defaults: progressFontSize=14, edgeMargin=0, sideMargin=0.
- Existing saved settings files must still load (serde defaults on new fields). Progress defaults ON for upgraded installs too (rho default) — intentional behavior change, noted in report.
- No change to container format or worker event contract. Preview continues to show exact exported bytes (bar drawn pre-encode).
- Existing tests stay green (update default-sensitive asserts consciously).

## Review Focus

- A book with no TOC: chapter texts/marks must degrade gracefully (no chapter line, book line still works).
- Chapter progress when the current page is before the first chapter or TOC is empty: no panic, no bar glitch.
- Cover page 0 with hide-on-cover: bar skipped even if page 1 is not a cover image (mirror rho literally).
- Landscape orientations: bar spans the swapped page width; 180° rotation applied after drawing (rho order).
- Tiny settings (font size 10 minimum from rho slider 10–20): text must still render inside the bar area without clipping into body text.

---

### Task 1: `src/progress.rs` — pure bar math + drawing

**Files:**
- Create: `src/progress.rs`
- Modify: `Cargo.toml` (add `fontdue`), `src/main.rs` (`mod progress;`)

**Interfaces:**
- Produces:
  - `pub struct ProgressSettings { pub enabled: bool, pub top_position: bool, pub hide_on_cover: bool, pub show_book_line: bool, pub show_chapter_marks: bool, pub show_chapter_progress: bool, pub full_width: bool, pub show_page_info: bool, pub show_book_percent: bool, pub show_chapter_page: bool, pub show_chapter_percent: bool, pub font_size: u16, pub edge_margin: u16, pub side_margin: u16 }` (derive Clone/Debug/PartialEq; `Default` = rho defaults above)
  - `pub const BAR_HEIGHT: u16 = 14; BAR_HEIGHT_FULLWIDTH: u16 = 20; BAR_HEIGHT_EXTENDED: u16 = 28;`
  - `pub fn bar_height(cfg: &ProgressSettings) -> u16` — 28 if show_chapter_marks || (full_width && both lines); else 20 if full_width && any line; else 14. (Both lines = show_book_line && show_chapter_progress; any line = either.)
  - `pub fn effective_margins(margin: u16, cfg: &ProgressSettings) -> (u16 /*top*/, u16 /*bottom*/)` — disabled → (margin, margin); bottom position → bottom = max(margin, bar_height + edge_margin); top position → top = max(margin, bar_height + edge_margin). Left/right unchanged (= margin).
  - `pub struct PageBarInfo<'a> { pub index0: usize, pub total: usize, pub chapter: Option<(usize /*start0*/, usize /*end0 inclusive*/)> , pub chapter_starts: &'a [usize] /*0-based, ALL toc entries flattened*/, pub negative: bool }`
  - `pub fn draw_progress(gray: &mut [u8], width: u16, height: u16, cfg: &ProgressSettings, info: &PageBarInfo)` — no-op if !enabled or (hide_on_cover && index0==0). Clears bar band to bg (white, or black if negative), draws texts (left=chapter page/percent, right=page/total + book %), book line (1px base + 4px progress), chapter ticks (1px, height 11, at start/total fractions), chapter-progress line (y+9 & 2px if book line shown, else same line 4px). Full-width+any-line mode: lines at top (y=baseY+4), texts below. Side-by-side mode: texts at padding / width-padding, line at center. Font: bundled Noto Sans (`include_bytes!("../assets/fonts/NotoSans-Regular.ttf")`), size = cfg.font_size (fallback 10 if 0), baseline-middle placement. Colors pure black/white (inverted when negative).

- [ ] **Step 1: Write failing tests** (synthetic 480×800 white buffers): bar_height table (defaults→28; marks off+fullwidth+both→28; fullwidth one line→20; plain→14); effective_margins (disabled, bottom, top, edge margin); draw: ink pixels exist in left-text, right-text, and line regions at expected rows; progress thick line ends near expected x for page 50/100; chapter tick dark column at expected x; cover skip (index0=0 + hide → buffer unchanged); negative mode (band background black, ink white); chapter-progress second line present only when enabled.
- [ ] **Step 2: Run** `cargo test progress` — expect compile failure (module missing).
- [ ] **Step 3: Implement** per Interfaces + rho code (read rho drawProgressIndicator fully and mirror constants/order). Text width measured from fontdue advances.
- [ ] **Step 4: Run** `cargo test progress` — pass.
- [ ] **Step 5: Commit** `feat: progress bar drawing + margin math (rho parity)`

### Task 2: Settings + worker wiring (margins, draw order)

**Files:**
- Modify: `src/settings.rs` (ProgressSettings fields flattened into Settings with serde defaults + `to_convert_settings` mapping into worker cfg), `src/worker.rs` (ConvertSettings.progress; effective margins; draw call), `src/engine.rs` (per-side margin override)

**Interfaces:**
- Consumes: Task 1 `ProgressSettings`, `effective_margins`, `draw_progress`, `PageBarInfo`.
- Produces: conversions where progress-affecting settings change pagination exactly like rho (reserved margin) and pixels like Task 1.

- [ ] **Step 1: Settings fields + defaults test** — old-format JSON (no progress fields) loads with rho defaults; roundtrip preserves changed values.
- [ ] **Step 2: Engine per-side margins** — Typography gains margin overrides (e.g. `margin_top`/`margin_bottom: Option<u16>` or i32 with -1=use margin; update struct literals). `set_typography` maps top/bottom explicitly, left/right = margin. Existing both-directions margin test still passes; add per-side test (bottom override changes pagination/render vs uniform).
- [ ] **Step 3: Worker wiring** — in run_conversion: compute `(top,bottom) = effective_margins(typography.margin, &cfg)` and apply before paginate; chapter span from TOC (top-level/depth-0 entry containing page — mirror rho getChapterInfoForPage top-level logic; if none (page before first chapter), chapter=None); chapter_starts = all TOC start_pages (0-based, flattened incl. nested). Draw order per page: render → dither/quantize (existing) → negative invert (existing) → `draw_progress` → 180° rotate (existing) → encode. Cover skip handled inside draw_progress.
- [ ] **Step 4: Integration test** — fixture book with progress defaults ON: bottom band of page ≥2 contains dark pixels in expected rows (line + text), page 0 has no bar (hide_on_cover default), and total pages differ from progress-off run only via reserved margin (assert pages_off known value vs pages_on ≤ pages_off... actually reserved bottom margin can only increase or keep pages; assert on > off or ≥ with comment). PDF-style pixel checks on decoded page bytes via xtc-core decode.
- [ ] **Step 5: Run** `cargo test --workspace` — green (update default-sensitive snapshots consciously).
- [ ] **Step 6: Commit** `feat: wire progress bar into settings + worker (rho margins/draw order)`

### Task 3: UI panel + ship

**Files:**
- Modify: `src/app.rs` (Progress Bar section in settings panel — mirror rho control grouping: Enabled, Position combo, Hide bar on cover; line toggles: Book line, Chapter marks, Chapter line, Full width; text toggles: Page X/Y, Book %, Chapter page, Chapter %; sliders: Font size 10–20, Edge margin 0–30, Side margin 0–30; all mark_dirty)

**Interfaces:**
- Consumes: Tasks 1–2.

- [ ] **Step 1: UI section** — insert after Output section (or before it — implementer picks sensible placement; keep panel scrollable). Disabled-state: sub-controls greyed when Enabled off (`add_enabled`).
- [ ] **Step 2: Tests** — settings snapshot includes progress fields (extend existing snapshot test); defaults test asserts rho defaults (enabled=true etc. for fresh Settings::default).
- [ ] **Step 3: Manual-equivalent verification** — convert Animal Farm via worker test/harness path with defaults ON; decode p20 bottom band PNG saved to `parity-out/readability/` (recreate dir) and eyeball vs rho p20 footer (`20/246 ━━━ 8%` style). State honestly: pagination positions differ (engine), furniture placement/texts should match rho semantics.
- [ ] **Step 4: Ship** — `cargo build --release`, copy to `dist\xtc-converter-win64\xtc-converter.exe` (rename-swap if locked: move old to `xtc-converter-prev.exe`, never kill user process), clean-PATH launch smoke only if no instance running.
- [ ] **Step 5: Commit** `feat: progress bar settings panel (rho parity)`; then `git push origin master`.
