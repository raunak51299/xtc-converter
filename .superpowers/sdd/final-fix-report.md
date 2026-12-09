# Final-review fix wave — report

Base: `8b54127 feat: settings persistence and polish` → one commit
`fix: final-review wave (run supersession, hyphenation-off, minor hardening)`.
Tests: `cargo test --workspace` (PATH prepended with `C:\msys64\mingw64\bin`):
**62 passed, 0 failed** (baseline 55; +7 new tests in the bin crate: 27 → 34).

## I1 — Superseded-run export window (BOTH (a) and (b) implemented)

Chosen semantics (documented in `src/app.rs` module doc, `can_export`/`can_open`
docs, and `src/worker.rs` module doc):

Export (and Open) are **refused while any conversion run is in flight**.
A superseded run aborts promptly in the worker instead of completing.

- **(a) App in-flight counting** — `src/app.rs`
  - New field `in_flight_runs` (+ `converting` kept as its `> 0` mirror):
    `app.rs:97-112` (field docs), `note_run_started`/`note_run_done`
    `app.rs:236-246`, incremented at the two real send sites:
    `start_open_run` (`app.rs:516`, extracted from `open_book_dialog`) and
    the debounced `maybe_send_apply` (only when `book_open || converting`,
    i.e. a run-carrying Apply; the seed Apply in `App::new` deliberately
    uncounted since the worker emits no `Done` for it).
  - Gates: `can_open` `app.rs:249`, `can_export` `app.rs:260` (requires
    completed snapshot + quality + not exporting + `in_flight_runs == 0`).
    Open button disabled via `add_enabled(can_open(), …)` and guarded in
    `open_book_dialog`; Export button uses `can_export()` and
    `export_dialog` returns early when refused (before any file dialog).
  - Necessary worker-side pairing change: a coalesced-away `Apply` —
    previously dropped with **no** event — now ends with its own bare
    `Done` (`worker.rs:373` area), so every counted run pairs with
    exactly one `Done`. `handle_done` (`app.rs:435`, extracted from the
    inline `Done` arm) decrements via `note_run_done`.
- **(b) Worker supersession abort** — `src/worker.rs`
  - `CancelState::is_superseded` (`worker.rs:204`): a run is superseded
    when `next_run_id` has advanced past its id.
  - Page loop (`worker.rs:550`) aborts on cancelled **or** superseded,
    discarding the partial build and ending with `Done` — a superseded
    run can no longer swap `completed` underneath the newer run.

Regression tests:
- RED (pre-fix): `worker::tests::superseded_open_aborts_before_streaming_complete_set`
  (`worker.rs:1170`) failed with “superseded run streamed 2 of 2 pages”
  (Open(book) → Open(book) back-to-back; first run must now abort with
  fewer pages than paginated, second must stream completely). GREEN after.
- `app::tests::export_and_open_refused_while_run_in_flight` (`app.rs:1305`):
  with book1's completed set present, `note_run_started()` (the Apply
  send-site bookkeeping) makes `can_export()`/`can_open()` false and
  `export_dialog()` refuses without starting an export; after
  `note_run_done()` export is re-enabled. End-to-end half: real
  `start_open_run(mini.epub)` counts 1 in-flight, refuses export, and the
  worker's `Done` returns the count to exactly 0 with pages committed.

Existing test updated for the new coalesced-Done contract:
`pending_applies_are_coalesced_to_newest` now collects 4 terminal Dones
(open + 2 coalesced-away + 1 rerun) and still asserts exactly 2 paginations.

## I2 — Hyphenation-off was a dead toggle

Disable path in `crengine-sys/wrapper.cpp` (`xtc_book_set_typography`,
`wrapper.cpp:283-314`), based on the pinned headers:

- `PROP_TEXTLANG_HYPHENATION_ENABLED` exists (`lvdocviewprops.h:95`) and
  `lvdocview.cpp` propsApply applies it via
  `TextLangMan::setHyphenationEnabled(bool)` — **but** propsApply then
  re-activates `PROP_HYPHENATION_DICT` (default `hyph-en-us.pattern`) on
  every call, and `HyphDictionary::activate()` →
  `TextLangMan::setMainLangFromHyphDict(id)` calls
  `setHyphenationEnabled(id != HYPH_DICT_ID_NONE)`. So setting the
  enabled flag alone would be undone by that re-activation (evidence:
  `lvdocview.cpp:7644-7667`, `textlang.cpp:108`).
- Fix: on explicit `""`, set **both**
  `PROP_TEXTLANG_HYPHENATION_ENABLED=false` **and**
  `PROP_HYPHENATION_DICT="@none"` (`PROP_HYPHENATION_DICT_VALUE_NONE` /
  `HYPH_DICT_ID_NONE`, the `HDT_NONE` “disable hyphenation” dictionary in
  `crhyphman.h:84,127`), plus an immediate
  `HyphMan::activateDictionary("@none")`. The propsApply re-activation
  now *disables* instead of re-enabling, and the persisted prop keeps
  later unrelated `propsApply` calls (e.g. DPI changes) disabled.
- Symmetrically, the ON path now also sets the enabled flag + persists
  `PROP_HYPHENATION_DICT="<lang>.pattern"`, so a later propsApply cannot
  clobber the chosen language with the en-US default.
- `NULL` remains “leave unchanged”; `""` is the disable sentinel
  (`wrapper.h` comment updated; `src/engine.rs:146` doc updated: Rust
  `None` now means disable, including the interior-NUL fallback).

**Additional root-cause found while writing the RED test (ON was dead
too):** `HyphDictionaryList::open()` only scans the hyph directory when
the path ends with `/` or `\` (it concatenates `hyphDirectory + name`),
but Assets passes a bare `…\hyph` path — so **no dictionary was ever
loaded** and hyphenation silently fell back to `@algorithm`. Fixed in
`ensureEngineInit` (`wrapper.cpp:89-96`): append `/` when missing.
Evidence: before this, fresh-ON (en and de) rendered byte-identical to
fresh-OFF at every probed geometry; after, ON vs OFF differ by
~37,840 px on fixture page 0 at X4/18pt (probe output recorded in the
session; the probe test itself was removed).

Regression test (RED first: ON ≡ OFF pre-fix): 
`engine::tests::hyphenation_off_after_on_changes_rendering` (`engine.rs:360`)
— same Engine instance, 240px column, justify: ON render ≠ OFF render,
and ON→OFF→ON reproduces the ON render exactly (toggle causality,
not drift). GREEN after. No approximation was needed: crengine-ng
exposes a real disable (above), so no view recreation hack.

## M3 — Honest dithering label
`src/app.rs:862`: checkbox relabelled **“Dither images (whole page until
rects land)”** with a comment noting the fallback dithers text too.
Behaviour unchanged.

## M4 — Stage TOC/metadata with pages, commit on Done
- `Opened` now stages into `pending_metadata`/`pending_toc`
  (`app.rs:372`); the displayed `metadata`/`toc` (Contents panel, title
  hints, export filename fallback) keep describing the displayed pages.
- `handle_done` (`app.rs:435`) commits staged metadata/TOC **together**
  with pages on success, and discards all three on cancel/error/
  supersession. The “cancelled” status is suppressed while a newer run
  is still in flight.
- Test: `app::tests::staged_toc_and_metadata_commit_only_on_successful_done`
  (`app.rs:1344`) — staged set commits on successful Done; incomplete
  (cancelled) rerun leaves previous metadata/TOC/pages untouched and
  clears the staging buffers.

## M5 — Numeric page jump
Bottom bar (`app.rs:985-1008`): single-line “Page” field + **Go** button,
Enter or Go jumps, clamped via new pure helper `parse_page_jump`
(`app.rs:1209`, 1-based → 0-based, rejects 0/garbage/no-pages). While
the field is focused, arrow-key navigation is already suppressed by the
existing `ctx.wants_keyboard_input()` guard in `handle_keyboard`.
Test: `page_jump_parsing_clamps_and_rejects`.

## M6 — Regional language tags
New pure fn `hyph_language_for` (`app.rs:1192`): primary subtag =
split on `-`/`_` of the trimmed, lowercased tag; `en|de|fr|es` →
`Some(primary)`, anything else (incl. empty/missing) → `None` (no
hyphenation) instead of the old English fallback. `book_language()`
now returns `Option<String>`.
Test: `hyphenation_language_matches_primary_subtag` (en-US, en_US,
de-DE, DE_ch, fr, es-ES, ja→None, ""→None).

## M7 — Preview decode failure retried every frame
`failed_texture: Option<(page, pages_version)>` (`app.rs:110`):
`ensure_preview_texture` records the failed key on decode error
(`app.rs:642`) and skips re-attempts for the same key (`app.rs:614`);
cleared on success and on new-book reset; a `pages_version` bump retries.
Test: `failed_preview_decode_is_not_retried_until_version_changes`
(headless `egui::Context`; fixes bytes under the same version → still
blocked; version bump → decodes).

## M8 — Early >65535-page rejection
`worker.rs:509-519`: immediately after pagination, `page_count >
u16::MAX` emits `Error` + `Done` and returns before any rendering
(no `Opened`/`Paginated`). No test (would need a >65535-page fixture;
logic is a single comparison).

## M9 — TOC capacity
`src/engine.rs:235`: `CAPACITY` 256 → 4096 (titles buffer 4096×256 B;
existing clamp of `n` to CAPACITY keeps parsing bounds-safe).

## Cheap test hardening
Fixture page 0 asserted to contain both dark (<128) and light (≥128)
pixels in `engine::tests::opens_paginates_and_renders` (raw gray buffer)
and in `worker::tests::open_paginate_and_render_streams_pages`
(decoded streamed page via `page_bytes_to_color_image`).

## Tests added (7) / RED→GREEN evidence
| Test | RED (pre-fix) | GREEN |
|---|---|---|
| `worker::superseded_open_aborts_before_streaming_complete_set` | streamed 2 of 2 pages | abort < paginated; newer run complete |
| `engine::hyphenation_off_after_on_changes_rendering` | ON ≡ OFF (assert_ne) | ON ≠ OFF; ON→OFF→ON exact |
| `app::export_and_open_refused_while_run_in_flight` | new API (compile-red); mechanism covered by worker RED above | refuse mid-run, re-enable after Done, real Done pairing |
| `app::staged_toc_and_metadata_commit_only_on_successful_done` | new API/behaviour | commit-on-success, discard-on-cancel |
| `app::hyphenation_language_matches_primary_subtag` | new fn | table-driven asserts |
| `app::page_jump_parsing_clamps_and_rejects` | new fn | clamp/reject table |
| `app::failed_preview_decode_is_not_retried_until_version_changes` | new field/behaviour | blocked same-version, retries on bump |

Full suite: **62 passed** (3 crengine-sys + 34 bin + 25 xtc-core), 0 failed.

## Could not fully fix / notes
- Nothing left knowingly broken. Two judgment calls to flag for re-review:
  1. **Coalesced-away Applies now emit a bare `Done`.** This is a worker
     contract change, but it is load-bearing for I1(a) counting (without
     it the in-flight count leaks). Documented in `worker.rs` module and
     `Event::Done` docs; the one affected existing test was updated.
  2. **M4 side effect:** `book_language()` now reads committed metadata,
     so an Apply sent *during* a new book's first run (before its first
     successful Done) hyphenates with the previous book's/none language
     rather than the new book's. This is the direct consequence of
     staging (displayed state must describe displayed pages); the first
     committed run fixes the language for subsequent reruns.
- M8 has no dedicated test (no >65535-page fixture exists); verified by
  inspection — single comparison right after `paginate()`.
- Out of scope items untouched (DLL bundling, settings atomic save,
  catch_unwind, LUT refactor).
