# Multi-File + Export All Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Load multiple EPUBs (picker multi-select + drag-drop), switch/remove/clear them in a file list, and batch-export all loaded books to a single ZIP — parity with rho.sh's multi-file + Export All.

**Architecture:** App owns `loaded_files: Vec<PathBuf>` + `current_file: Option<usize>`; switching sends the existing `Command::Open` (worker converts one book at a time on its existing Engine — no multi-book retention in memory). New worker command `ExportAll` runs a quiet per-book conversion loop (no preview `Page` events), builds each container, writes entries into a ZIP via temp-file-then-rename, honors the generation-cancel between files.

**Tech Stack:** Rust, egui, rfd (`pick_files`), `zip` crate (root dependency).

**Spec:** `docs/superpowers/specs/2026-12-08-epub-to-xtc-design.md` (batch was deferred in v1; this plan supersedes per user request for rho parity items 1+2).

## Global Constraints

- Existing single-book flow, event contract for Open/Apply/Export, and export snapshot safety unchanged.
- Batch uses the settings snapshot at command receipt; per-book title/author overrides from the panel do NOT apply to other books (each book's own metadata).
- Failed books are collected and reported, never abort the batch; zero successes → `Error`, no ZIP left behind (temp cleaned).
- ZIP entry names: sanitized book title (existing `sanitize_filename`) + `.xtc`/`.xtch`/`.xtcz` by snapshot quality/compress choice; duplicates disambiguated with ` (2)`, ` (3)` suffixes.
- Release exe shipped to `dist\xtc-converter-win64\` (rename-swap if running), pushed to `origin master` at the end.

## Review Focus

- Switching files mid-conversion must respect in-flight gating (no lost `Done` pairing — the I1a lesson).
- Removing the currently-open file must leave app + worker state consistent (no exportable stale book).
- Batch cancel mid-file must not leave a partial ZIP or temp file at the destination.
- A corrupt EPUB in the middle of the list must not kill the batch or wedge the UI converting state.

---

### Task 1: Worker `ExportAll` (quiet batch conversion + ZIP)

**Files:**
- Modify: `src/worker.rs` (Command/Event variants, batch loop), `Cargo.toml` (`zip` dep)

**Interfaces:**
- Produces:
  - `Command::ExportAll { files: Vec<PathBuf>, zip_path: PathBuf, compress: bool }`
  - `Event::ExportAllProgress { done: usize, total: usize, file_name: String }`
  - `Event::ExportAllFinished { zip_path: PathBuf, succeeded: usize, failures: Vec<String> }` (terminal for batch; no `Done` follows, mirroring Export)
  - Per-book quiet conversion: refactor/reuse `run_conversion` internals with a flag to suppress preview events (`Opened`/`Page`/`Paginated`); batch still checks cancel between pages and between files.
  - ZIP written to temp sibling then renamed; on cancel/failure-to-write, temp removed, destination untouched.

- [ ] **Step 1: Failing tests** — two temp copies of `tests/fixtures/mini.epub` (different names) → ExportAll → finished event succeeded=2, zip exists with 2 entries, each entry parses as XTC (magic + page count >0 via xtc-core container parse in test); one bad file (text bytes named .epub) among two good → succeeded=2, failures=1, zip still valid; cancel before first file completes → no zip at destination.
- [ ] **Step 2: Run** `cargo test worker` — RED (compile errors).
- [ ] **Step 3: Implement** per Interfaces. ZIP entry naming via `export::sanitize_filename(title)` + ext by quality (from each book's completed snapshot quality — same settings for all, but derive per book from its page tag like single export) and compress flag (wrap via `xtc_core::xtcz::wrap` when true).
- [ ] **Step 4: Run** `cargo test worker` — GREEN; full workspace green.
- [ ] **Step 5: Commit** `feat: worker ExportAll batch conversion to ZIP`

### Task 2: App file list (multi-open, switch, remove, clear, multi-drop)

**Files:**
- Modify: `src/app.rs` (state, open dialog `pick_files`, drop handler, Files section UI), `src/main.rs` only if viewport settings need it (already drag-drop enabled)

**Interfaces:**
- Consumes: existing `Command::Open`, `epub_from_drop` (generalize to `epubs_from_drop(paths) -> Vec<PathBuf>` keeping old fn/tests or updating them).
- Produces: `loaded_files`/`current_file` state; `add_files(paths)` dedup-by-path helper (pure, unit-tested); switch/remove/clear actions respecting in-flight gating (switch counts as a run via existing `note_run_started` at the send site); Files section at top of right panel (rows: name, click=switch, × remove; Clear all button; current row highlighted).

- [ ] **Step 1: Failing tests** — pure helpers: dedup add (same path twice → once), remove current (index fixups: remove before current shifts, remove current picks next/prev sensibly, remove last → None), `epubs_from_drop` (multiple .epub kept in order, non-epub filtered, case-insensitive ext).
- [ ] **Step 2: Run** — RED.
- [ ] **Step 3: Implement** — Open dialog uses `pick_files()`; drop handler enqueues all epubs (first becomes current + Open sent if none current or user expects switch? — define: dropped/ picked files APPEND to list; if no current book, first appended becomes current and opens; if a book is already current, appended files do NOT auto-switch (rho appends to list; current stays) — document choice). Remove current: if list non-empty switch to neighbor (send Open after current run finishes — gate with can_open; if converting, defer by queueing? simplest: ignore remove-current click while converting, note in code); if empty, clear display state (pages/metadata/toc/status) — worker stale book inaccessible because Export gates on current file presence.
- [ ] **Step 4: Run** `cargo test --workspace` — GREEN (update single-file flow tests consciously).
- [ ] **Step 5: Commit** `feat: multi-file list (load/switch/remove/clear) + multi-drop`

### Task 3: Export All UI + ship

**Files:**
- Modify: `src/app.rs` (Export All button + save dialog, batch progress/finished handling in bottom bar, Cancel during batch)

**Interfaces:**
- Consumes: Task 1 events, Task 2 file list.

- [ ] **Step 1: UI wiring** — "Export All (.zip)" button (Files section or top bar near Export…; implementer picks, consistent gating: enabled iff loaded_files non-empty and not converting/exporting). Save dialog default `books.zip`. On click: send `Command::ExportAll{files: loaded_files.clone(), compress: self.compress}`; set exporting state; `ExportAllProgress` → bottom label `Exporting all — {file_name} ({done}/{total})`; `ExportAllFinished` → status `Saved <zip> (N books)` (+ failure count/names if any) and clear exporting. Cancel button during batch sends existing Cancel (worker honors between files/pages).
- [ ] **Step 2: Tests** — gating helper tests (enabled rules), finished-status formatting helper if extracted.
- [ ] **Step 3: Verify** — `cargo test --workspace` green; release build; dist copy (rename-swap if locked); clean-PATH launch smoke only if no instance running; push.
- [ ] **Step 4: Commit** `feat: Export All button (batch ZIP)` then `git push origin master`.
