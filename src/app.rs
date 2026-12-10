//! egui application shell (`eframe::App`).
//!
//! Layout: top bar (open / device / quality / export), a right settings
//! panel, the center page preview, and a bottom navigation + progress
//! bar. Settings changes are debounced (300 ms) into a worker rerun.
//!
//! Worker event contract this relies on (see `worker.rs`):
//! - `Opened` is re-emitted on every rerun, but its metadata/TOC are
//!   only *staged* here (`pending_metadata`/`pending_toc`) and are
//!   committed together with the pages when the run finishes
//!   successfully: a cancelled/failed/superseded rerun leaves the
//!   previously displayed metadata/TOC (which describe the displayed
//!   pages) untouched, instead of mixing new pagination with old
//!   pages. The current page is still clamped, never reset to page 1.
//! - A rerun's pages are staged in `pending_pages` and only replace the
//!   committed (complete) page set when the run finishes successfully,
//!   mirroring the worker's exportable snapshot: a cancelled or failed
//!   rerun keeps the previous complete book exportable. (On the very
//!   first open there is no complete set yet, so the staged pages are
//!   previewed progressively as they stream in.) One display-only
//!   exception: during a rerun, once the pending copy of the *current*
//!   page has rendered, the preview shows it immediately (see
//!   `preview_page_bytes`) so a settings change (e.g. font face) is
//!   visible promptly instead of only after the whole book re-renders;
//!   `pages` itself is untouched by this swap, and a discarded rerun
//!   reverts the preview to the committed page.
//! - Run supersession (final review I1, part a): every `Open`/`Apply`
//!   sent from here that carries a run increments `in_flight_runs`;
//!   every terminal `Done` decrements it (the worker ends even a
//!   coalesced-away `Apply` with a bare `Done`). While any run is in
//!   flight, both starting another `Open` and `Export` are refused,
//!   so the bytes the worker would export from its FIFO queue are
//!   always the snapshot currently previewed and named — never a
//!   newer queued run's pages under the previous run's filename.
//!   `converting` is just the mirror of `in_flight_runs > 0`.
//! - `Export` is terminal via `Exported`/`Error` with no following
//!   `Done`; `Done` only ends Open/Apply runs.

use crate::engine::{BookMetadata, Device, HyphMode};
use crate::preview::page_bytes_to_color_image;
use crate::settings::{CustomFont, Settings};
use crate::worker::{Command, ConvertSettings, Event, Quality, TocChapter, WorkerHandle};
use eframe::egui;
use std::time::{Duration, Instant};

/// How long settings must be stable before a rerun is sent.
const DEBOUNCE: Duration = Duration::from_millis(300);

/// Font choices shown in the settings panel: (display, family name).
/// First entry is "Default (EPUB)" (empty face = don't force a font);
/// the rest are the bundled families (family names as registered by
/// crengine from the TTF name tables — verified by the
/// `bundled_font_faces...` test). User custom fonts are appended at
/// runtime from `App::custom_fonts`.
const FONTS: [(&str, &str); 10] = [
    ("Default (EPUB)", ""),
    ("Literata", "Literata"),
    ("EB Garamond", "EB Garamond"),
    ("Crimson Pro", "Crimson Pro"),
    ("Noto Serif", "Noto Serif"),
    ("Noto Sans", "Noto Sans"),
    ("Source Serif 4", "Source Serif 4"),
    ("Lora", "Lora"),
    ("Open Sans", "Open Sans"),
    ("Merriweather", "Merriweather"),
];

/// Alignment choices: (display, engine value; see `engine::Typography`).
/// -1 = Default (don't force alignment).
const ALIGNMENTS: [(&str, i8); 5] = [
    ("Default", -1),
    ("Left", 0),
    ("Center", 1),
    ("Right", 2),
    ("Justify", 3),
];

/// Orientation choices: (display, `ConvertSettings::orientation` index).
const ORIENTATIONS: [(&str, u8); 4] = [
    ("Portrait (0°)", 0),
    ("Landscape (90°)", 1),
    ("Portrait (180°)", 2),
    ("Landscape (270°)", 3),
];

/// Hyphenation mode choices: (display, engine mode).
const HYPH_MODES: [(&str, HyphMode); 3] = [
    ("Off", HyphMode::Off),
    ("Dictionary", HyphMode::Dictionary),
    ("Algorithmic", HyphMode::Algorithmic),
];

pub struct App {
    worker: WorkerHandle,
    /// Last successfully completed page set (encoded XTG/XTH bytes).
    pages: Vec<Vec<u8>>,
    /// Staging buffer for the in-flight run; committed on success.
    pending_pages: Vec<Vec<u8>>,
    /// Expected page count of the in-flight run (from `Paginated`).
    pending_page_count: usize,
    /// Page count of the displayed page set (see `display_page_count`).
    page_count: usize,
    /// 0-based index of the page shown in the preview.
    current_page: usize,
    toc: Vec<TocChapter>,
    metadata: Option<BookMetadata>,
    /// Metadata/TOC staged by the in-flight run's `Opened`, committed
    /// together with its pages on a successful `Done` (final review
    /// M4); discarded on cancel/error/supersession.
    pending_metadata: Option<BookMetadata>,
    pending_toc: Vec<TocChapter>,
    file_name: Option<String>,
    settings: ConvertSettings,
    /// Title/author text-edit buffers. Empty means "use the book's",
    /// so they are not overwritten when `Opened` refreshes metadata.
    /// Edits are metadata-only: they deliberately do not mark dirty
    /// (no rerun — pagination is unaffected) and are sent with the
    /// `Export` command, so an edit-then-immediate-export embeds them.
    title_buffer: String,
    author_buffer: String,
    /// Quality of the last successfully completed run, recorded from
    /// the committed pages' own format tag at commit time (see
    /// `quality_of_first_page`). The export filename extension is
    /// derived from this — never from the current panel selection,
    /// which can disagree while a rerun is debouncing or after one
    /// is cancelled.
    completed_quality: Option<Quality>,
    /// User-uploaded custom fonts (persisted in settings; files live
    /// in the assets font cache dir).
    custom_fonts: Vec<CustomFont>,
    compress: bool,
    preview_texture: Option<egui::TextureHandle>,
    /// (page index, pages version) the current texture was uploaded for.
    texture_page: Option<usize>,
    texture_version: usize,
    pages_version: usize,
    /// `(done, total)` while a conversion run is streaming pages.
    progress: Option<(usize, usize)>,
    /// Number of Open/Apply runs sent that have not yet ended with
    /// `Done` (final review I1a). Incremented at the send sites in
    /// this file, decremented in `handle_done`; `Open` and `Export`
    /// are refused while this is non-zero so a queued newer run can
    /// never be exported under the previewed snapshot's name.
    in_flight_runs: usize,
    /// Mirror of `in_flight_runs > 0` (an Open/Apply run is in flight;
    /// its terminal event is `Done`), kept in sync by
    /// `note_run_started`/`note_run_done`.
    converting: bool,
    /// `(page, pages_version)` whose preview decode already failed;
    /// retried only when the key changes (final review M7).
    failed_texture: Option<(usize, usize)>,
    /// Bottom-bar numeric page-jump text buffer (cleared on jump).
    page_input: String,
    /// An export is in flight (terminal event: `Exported`/`Error`).
    exporting: bool,
    /// The worker has opened a book (it will answer `Apply` with a run).
    book_open: bool,
    /// The current run emitted `Error` (so `Done` must not commit).
    run_error: bool,
    status: Option<String>,
    error: Option<String>,
    /// Debounce timestamp: when settings last changed (rerun pending).
    dirty_since: Option<Instant>,
    /// Last loaded/saved persisted-settings snapshot; a debounced
    /// save writes only when the current snapshot differs from it.
    persisted: Settings,
    /// Last seen window inner size (tracked for persistence).
    window_size: [f32; 2],
    /// Debounce timestamp for persisting settings (300 ms, like the
    /// rerun debounce; also covers export-only/window changes that
    /// never mark `dirty_since`).
    persist_dirty_since: Option<Instant>,
    /// Current export phase label ("Compressing"/"Writing") from the
    /// worker's `ExportPhase` events.
    export_phase: Option<&'static str>,
    /// All EPUBs loaded this session (picker multi-select + drops,
    /// deduplicated by path, in load order). The worker converts
    /// ONE book at a time; switching files re-opens via
    /// `Command::Open` — no multi-book retention anywhere.
    loaded_files: Vec<std::path::PathBuf>,
    /// Index into `loaded_files` of the book currently open in the
    /// preview/worker, if any.
    current_file: Option<usize>,
    /// A batch `ExportAll` is in flight (terminal event:
    /// `ExportAllFinished`/`Error`; no `Done` follows).
    exporting_all: bool,
    /// `(done, total, file_name)` from the latest
    /// `ExportAllProgress` event, for the bottom bar.
    batch_progress: Option<(usize, usize, String)>,
    /// Identity staged by `start_open_run` (the new book's display
    /// name), applied only when that Open run commits at `Done`;
    /// its presence during a run marks the run as an Open (vs an
    /// Apply rerun) for discard handling in `handle_done`.
    pending_file_name: Option<String>,
    /// Confirm-dialog visibility for destructive panel actions.
    confirm_clear_all: bool,
    confirm_reset: bool,
    /// Loaded-file index whose removal awaits confirmation (only
    /// removal of the currently open file asks).
    confirm_remove: Option<usize>,
}

impl App {
    pub fn new() -> Self {
        // Load persisted settings and apply them to the initial
        // panel state. The worker keeps its own stored settings, so
        // also seed it with an `Apply` (with no book open that only
        // stores them): otherwise a later `Open` would convert with
        // the worker defaults while the panel shows the loaded ones.
        let persisted = Settings::load();
        let settings = persisted.to_convert_settings();
        // Hyphenation Auto resolution happens in the worker (it knows
        // the opened book's language); nothing to seed here.
        let window_size = [persisted.window_width, persisted.window_height];
        let worker = WorkerHandle::spawn();
        let app = App {
            worker,
            pages: Vec::new(),
            pending_pages: Vec::new(),
            pending_page_count: 0,
            page_count: 0,
            current_page: 0,
            toc: Vec::new(),
            metadata: None,
            pending_metadata: None,
            pending_toc: Vec::new(),
            file_name: None,
            settings,
            title_buffer: String::new(),
            author_buffer: String::new(),
            completed_quality: None,
            custom_fonts: persisted.custom_fonts.clone(),
            compress: persisted.compress,
            preview_texture: None,
            texture_page: None,
            texture_version: 0,
            pages_version: 0,
            progress: None,
            in_flight_runs: 0,
            converting: false,
            failed_texture: None,
            page_input: String::new(),
            exporting: false,
            book_open: false,
            run_error: false,
            status: None,
            error: None,
            dirty_since: None,
            persisted,
            window_size,
            persist_dirty_since: None,
            export_phase: None,
            loaded_files: Vec::new(),
            current_file: None,
            exporting_all: false,
            batch_progress: None,
            pending_file_name: None,
            confirm_clear_all: false,
            confirm_reset: false,
            confirm_remove: None,
        };
        // Seed handshake: send the settings seed now that the app
        // exists, then consume its bare Done before returning. The
        // worker answers every Apply with exactly one Done (bare
        // when no engine is open), so waiting for it here keeps
        // startup counts at zero and guarantees no later run can be
        // prematurely released by the seed's Done. Best-effort: on
        // a 5s timeout (worker wedged at startup) proceed anyway —
        // `note_run_done` saturates at zero.
        app.worker.send(Command::Apply(app.settings.clone()));
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if app.worker.drain().iter().any(|e| matches!(e, Event::Done)) {
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(1));
        }
        app
    }

    /// Pages currently fit for display: the last completed set, or —
    /// before the first run completes — the staged set streaming in.
    fn display_pages(&self) -> &[Vec<u8>] {
        if self.pages.is_empty() {
            &self.pending_pages
        } else {
            &self.pages
        }
    }

    fn display_page_count(&self) -> usize {
        if self.pages.is_empty() {
            self.pending_page_count
        } else {
            self.pages.len()
        }
    }

    /// Bytes for the preview texture: the pending (new-settings) copy
    /// of the current page as soon as it has rendered during a rerun,
    /// else the displayed set's current page. Live-swapping the
    /// current page is display-only: `pages` (the committed set that
    /// mirrors the worker's exportable snapshot) is never mutated by
    /// a rerun in flight, export stays refused while a run is in
    /// flight, and discarding the rerun in `handle_done` reverts the
    /// preview to `pages`. Without this, changing only the font on a
    /// long book left the old-font page on screen for the entire
    /// re-render (measured ~9.5s for a 1249-page rerun), so the change
    /// looked like it had no effect.
    fn preview_page_bytes(&self) -> Option<&[u8]> {
        if !self.pages.is_empty() && self.pending_page_count > 0 {
            if let Some(bytes) = self
                .pending_pages
                .get(self.current_page)
                .filter(|b| !b.is_empty())
            {
                return Some(bytes.as_slice());
            }
        }
        self.display_pages()
            .get(self.current_page)
            .filter(|b| !b.is_empty())
            .map(|v| v.as_slice())
    }

    /// Keep `current_page` in range (never resets it to 0 unless there
    /// are no pages at all): used on `Opened`/rerun pagination changes.
    fn clamp_current_page(&mut self) {
        let count = self.display_page_count();
        self.page_count = count;
        if count == 0 {
            self.current_page = 0;
        } else if self.current_page >= count {
            self.current_page = count - 1;
        }
    }

    fn pending_complete(&self) -> bool {
        self.pending_page_count > 0
            && self.pending_pages.len() == self.pending_page_count
            && self.pending_pages.iter().all(|p| !p.is_empty())
    }

    /// Record that an Open/Apply run carrying events was just sent
    /// (final review I1a). Paired with exactly one `note_run_done`
    /// per run: the worker ends every run — including one superseded
    /// or coalesced away — with `Done`.
    fn note_run_started(&mut self) {
        self.in_flight_runs = self.in_flight_runs.saturating_add(1);
        self.converting = true;
    }

    fn note_run_done(&mut self) {
        self.in_flight_runs = self.in_flight_runs.saturating_sub(1);
        self.converting = self.in_flight_runs > 0;
    }

    /// Whether a new `Open` may be sent: only with no run in flight,
    /// so an Open can never queue behind (and be superseded-or-not
    /// underneath) a still-running conversion the user is viewing.
    fn can_open(&self) -> bool {
        self.in_flight_runs == 0 && !self.exporting_all
    }

    /// Whether a batch `ExportAll` may be sent: at least one file
    /// loaded, and neither a conversion run, a single export, nor
    /// another batch in flight (the worker is single-threaded;
    /// queueing behind/between those would mix snapshots).
    fn can_export_all(&self) -> bool {
        !self.loaded_files.is_empty()
            && !self.exporting_all
            && !self.exporting
            && self.in_flight_runs == 0
    }

    /// Whether `Export` may be sent: only with a completed snapshot
    /// whose quality can label the file, no other export running,
    /// and — crucially — no conversion run in flight (final review
    /// I1a). The worker executes commands FIFO, so an `Export` sent
    /// while a newer run is queued/in progress would export THAT
    /// run's pages (once it finishes) under this snapshot's filename
    /// and format tag; refusing here makes that window impossible.
    fn can_export(&self) -> bool {
        !self.pages.is_empty()
            && self.completed_quality.is_some()
            && !self.exporting
            && !self.exporting_all
            && self.in_flight_runs == 0
    }

    /// Whether the currently displayed page may be exported on its
    /// own: the same gating as whole-book `Export` (completed
    /// snapshot, no run/export in flight) plus a committed,
    /// non-empty page on screen to save.
    fn can_export_page(&self) -> bool {
        self.can_export()
            && self
                .pages
                .get(self.current_page)
                .is_some_and(|p| !p.is_empty())
    }

    fn mark_dirty(&mut self) {
        let now = Instant::now();
        self.dirty_since = Some(now);
        self.persist_dirty_since = Some(now);
    }

    fn mark_persist_dirty(&mut self) {
        self.persist_dirty_since = Some(Instant::now());
    }

    /// Snapshot of the current panel/window state as persisted
    /// [`Settings`]. Title/author buffers are deliberately not part
    /// of it: they are per-book export overrides, not preferences.
    fn settings_snapshot(&self) -> Settings {
        Settings {
            device: if self.settings.device == Device::X3 {
                "X3".to_string()
            } else {
                "X4".to_string()
            },
            quality: match self.settings.quality {
                Quality::OneBit => "one_bit".to_string(),
                Quality::TwoBit => "two_bit".to_string(),
            },
            font_face: self.settings.typography.font_face.clone(),
            font_size: self.settings.typography.font_size,
            font_weight: self.settings.typography.font_weight,
            line_spacing_pct: self.settings.typography.line_spacing_pct,
            word_spacing_pct: self.settings.typography.word_spacing_pct,
            margin: self.settings.typography.margin,
            alignment: i16::from(self.settings.typography.alignment),
            ignore_doc_margins: self.settings.typography.ignore_doc_margins,
            orientation: self.settings.orientation,
            // Legacy bool kept in sync with the mode for downgrade
            // safety (see settings.rs migration note).
            hyphenation: self.settings.typography.hyph_mode != HyphMode::Off,
            hyph_mode: self.settings.typography.hyph_mode as u8,
            hyph_language_override: self.settings.typography.hyph_language_override.clone(),
            negative: self.settings.negative,
            dither: self.settings.dither,
            dither_strength: self.settings.dither_strength,
            compress: self.compress,
            window_width: self.window_size[0],
            window_height: self.window_size[1],
            progress_enabled: self.settings.progress.enabled,
            progress_top_position: self.settings.progress.top_position,
            progress_hide_on_cover: self.settings.progress.hide_on_cover,
            progress_show_book_line: self.settings.progress.show_book_line,
            progress_show_chapter_marks: self.settings.progress.show_chapter_marks,
            progress_show_chapter_progress: self.settings.progress.show_chapter_progress,
            progress_full_width: self.settings.progress.full_width,
            progress_show_page_info: self.settings.progress.show_page_info,
            progress_show_book_percent: self.settings.progress.show_book_percent,
            progress_show_chapter_page: self.settings.progress.show_chapter_page,
            progress_show_chapter_percent: self.settings.progress.show_chapter_percent,
            progress_font_size: self.settings.progress.font_size,
            progress_edge_margin: self.settings.progress.edge_margin,
            progress_side_margin: self.settings.progress.side_margin,
            custom_fonts: self.custom_fonts.clone(),
        }
    }

    /// Save settings once they have been stable for [`DEBOUNCE`],
    /// skipping the write when nothing actually changed.
    fn maybe_save_settings(&mut self) {
        let Some(since) = self.persist_dirty_since else {
            return;
        };
        if since.elapsed() < DEBOUNCE {
            return;
        }
        let snapshot = self.settings_snapshot();
        if snapshot == self.persisted {
            self.persist_dirty_since = None;
            return;
        }
        if snapshot.save() {
            self.persisted = snapshot;
            self.persist_dirty_since = None;
        } else {
            // Save failed: keep the dirty state (restarting the
            // debounce so a broken config dir is not hammered every
            // frame) and leave `persisted` unchanged, so `on_exit`'s
            // `snapshot != self.persisted` check retries the save.
            self.persist_dirty_since = Some(Instant::now());
        }
    }

    /// Restore all persisted settings to their defaults: panel
    /// state, a debounced rerun if a book is open, a debounced
    /// save — and maximize the window (the app's always-maximized
    /// policy, matching `.with_maximized(true)` at startup in
    /// `main.rs`; an `InnerSize` command would un-maximize the
    /// window and shrink it to the default size).
    fn reset_settings(&mut self, ctx: &egui::Context) {
        let defaults = Settings::default();
        self.settings = defaults.to_convert_settings();
        // Custom fonts are the user's library, not a preference:
        // resetting settings keeps them registered.
        self.compress = defaults.compress;
        ctx.send_viewport_cmd(egui::ViewportCommand::Maximized(true));
        self.mark_dirty();
    }

    /// Settings as sent to the worker: the panel state plus the
    /// title/author buffers. Hyphenation Auto language resolution is
    /// the worker's job (it reads the book language at run time).
    fn build_settings(&self) -> ConvertSettings {
        let mut settings = self.settings.clone();
        settings.title_override = nonempty(self.title_buffer.clone());
        settings.author_override = nonempty(self.author_buffer.clone());
        settings
    }

    /// "Custom Font…" button: pick a .ttf/.otf, parse its family,
    /// copy it into the assets font cache, remember it in the
    /// persisted custom-font list, and select it. The C++ wrapper
    /// re-scans the font dir on the next set_typography, so the font
    /// is usable in the current session; registration failures
    /// (unparseable file / no family name) are shown, not hidden.
    fn pick_custom_font(&mut self) {
        let Some(path) = rfd::FileDialog::new()
            .add_filter("Font file", &["ttf", "otf", "ttc"])
            .pick_file()
        else {
            return;
        };
        let result = crate::assets::Assets::prepare()
            .and_then(|assets| {
                crate::settings::register_custom_font(&path, &assets.font_dir)
                    .map_err(anyhow::Error::from)
            });
        match result {
            Ok(entry) => {
                if !self.custom_fonts.iter().any(|f| f.face == entry.face) {
                    self.custom_fonts.push(entry.clone());
                }
                self.settings.typography.font_face = entry.face.clone();
                self.error = None;
                self.status = Some(format!("Custom font added: {}", entry.display));
                self.mark_dirty();
            }
            Err(e) => {
                self.error = Some(format!("Custom font failed: {e:#}"));
            }
        }
    }

    fn handle_events(&mut self) {
        for event in self.worker.drain() {
            match event {
                Event::Opened { metadata, toc } => {
                    // Stage, do not commit (final review M4): the
                    // displayed metadata/TOC keep describing the
                    // displayed pages until this run's `Done` commits
                    // them together with its pages. A cancelled,
                    // failed, or superseded rerun discards them in
                    // `handle_done`, so Contents can never show the
                    // new pagination over the old page set.
                    self.pending_metadata = Some(metadata);
                    self.pending_toc = toc;
                    self.book_open = true;
                    self.converting = self.in_flight_runs > 0;
                    self.error = None;
                    self.clamp_current_page();
                }
                Event::Paginated { page_count } => {
                    self.pending_page_count = page_count;
                    self.pending_pages = vec![Vec::new(); page_count];
                    self.run_error = false;
                    self.progress = Some((0, page_count));
                    self.pages_version += 1;
                    self.clamp_current_page();
                }
                Event::Page { index, data } => {
                    if index < self.pending_pages.len() {
                        self.pending_pages[index] = data;
                    } else {
                        // Out-of-order/late page beyond the announced
                        // count: grow so nothing is silently dropped.
                        self.pending_pages.resize(index + 1, Vec::new());
                        self.pending_pages[index] = data;
                    }
                    if index == self.current_page
                        && (self.pages.is_empty() || self.pending_page_count > 0)
                    {
                        // The previewed page just arrived — first open
                        // (staged set is displayed) or a rerun (the
                        // current page live-swaps to its pending copy,
                        // see `preview_page_bytes`): force a texture
                        // re-upload at the new pages_version.
                        self.pages_version += 1;
                    }
                }
                Event::Progress { done, total } => {
                    self.progress = Some((done, total));
                }
                Event::Exported(path) => {
                    self.exporting = false;
                    self.export_phase = None;
                    self.status = Some(format!("Saved {}", path.display()));
                }
                Event::ExportPhase(phase) => {
                    self.export_phase = Some(phase);
                }
                Event::Error(message) => {
                    if self.exporting_all {
                        // Terminal batch failure/cancel (no `Done`
                        // follows): clear batch state, stay usable.
                        self.exporting_all = false;
                        self.batch_progress = None;
                    } else if self.exporting {
                        // Terminal export failure (no `Done` follows):
                        // show it and stay usable.
                        self.exporting = false;
                        self.export_phase = None;
                    } else {
                        self.run_error = true;
                    }
                    self.error = Some(message);
                }
                Event::ExportAllProgress {
                    done,
                    total,
                    file_name,
                } => {
                    self.batch_progress = Some((done, total, file_name));
                }
                Event::ExportAllFinished {
                    zip_path,
                    succeeded,
                    failures,
                } => {
                    self.exporting_all = false;
                    self.batch_progress = None;
                    self.status = Some(export_all_status(&zip_path, succeeded, &failures));
                    if !failures.is_empty() {
                        // Partial failures also go to the wrapping,
                        // dismissible error banner — the status line
                        // alone is easy to miss.
                        self.error = Some(format!(
                            "{} book(s) failed: {}",
                            failures.len(),
                            failures.join("; ")
                        ));
                    }
                }
                Event::Done => self.handle_done(),
            }
        }
    }

    /// Watchdog: if the worker thread died (e.g. a panic), no
    /// terminal event will ever arrive — clear the stuck in-flight
    /// state and say so, instead of repainting "converting"
    /// forever. Idle death needs no action until a send makes
    /// state in-flight, which the next frame then clears.
    fn handle_worker_death(&mut self) {
        if self.worker.is_alive() {
            return;
        }
        if !(self.converting || self.exporting || self.exporting_all) {
            return;
        }
        self.in_flight_runs = 0;
        self.converting = false;
        self.exporting = false;
        self.exporting_all = false;
        self.progress = None;
        self.export_phase = None;
        self.batch_progress = None;
        self.dirty_since = None;
        self.status = None;
        self.error = Some(
            "Background worker stopped unexpectedly. Restart the app to continue."
                .to_string(),
        );
    }

    /// Terminal `Done` of an Open/Apply run (also the bare `Done` of
    /// a coalesced-away Apply): release one in-flight run, then
    /// commit the staged pages + metadata/TOC together on success,
    /// or discard everything staged and keep the previous complete
    /// book (pages, metadata, TOC, and its quality snapshot) on
    /// cancel/error/supersession.
    fn handle_done(&mut self) {
        let was_pending = self.pending_page_count > 0;
        self.note_run_done();
        self.progress = None;
        if !self.run_error && self.pending_complete() {
            self.pages = std::mem::take(&mut self.pending_pages);
            self.pending_page_count = 0;
            // Commit the run's metadata/TOC with its pages (M4): the
            // three always describe the same conversion.
            if let Some(name) = self.pending_file_name.take() {
                // An Open run committing: switch identity now (and
                // only now) — title/author overrides typed for the
                // previous book do not carry over, as before.
                self.file_name = Some(name);
                self.title_buffer.clear();
                self.author_buffer.clear();
            }
            self.metadata = self.pending_metadata.take();
            self.toc = std::mem::take(&mut self.pending_toc);
            // The committed pages' format snapshot: export labels
            // itself from this, not the panel.
            self.completed_quality = self.pages.first().and_then(|p| quality_of_first_page(p));
            self.pages_version += 1;
        } else {
            // Cancelled/failed/superseded rerun (or a coalesced-away
            // Apply's bare Done, which staged nothing): discard the
            // staged pages and metadata/TOC, keep the previous
            // complete set on screen and exportable.
            if self.pending_file_name.take().is_some() {
                // Failed/cancelled OPEN run (never commits): the
                // worker discarded its previous snapshot when it
                // opened the new book, so the displayed set is no
                // longer exportable — clear it to stay in sync.
                // (Apply rerun failures keep the previous book:
                // `pending_file_name` is None for those.)
                self.clear_display_state();
            }
            if was_pending {
                // The preview may have live-swapped to a pending page
                // (see `preview_page_bytes`); bump the version so the
                // texture guard re-uploads the reverted committed page
                // instead of keeping the discarded pending copy.
                self.pages_version += 1;
            }
            self.pending_pages.clear();
            self.pending_page_count = 0;
            self.pending_metadata = None;
            self.pending_toc.clear();
            // No "cancelled" status when a newer run is already in
            // flight (supersession): it will replace this run, so
            // reporting a cancel would be misleading.
            if was_pending && !self.run_error && self.in_flight_runs == 0 {
                self.status = Some(if self.pages.is_empty() {
                    "Conversion cancelled".to_string()
                } else {
                    "Conversion cancelled — previous pages kept".to_string()
                });
            }
        }
        self.run_error = false;
        self.clamp_current_page();
    }

    /// Drag-and-drop: APPEND every dropped `.epub` to the file list
    /// (see `add_files`): the first becomes current and opens only
    /// when no book is current. Non-EPUB drops are ignored.
    fn handle_dropped_files(&mut self, ctx: &egui::Context) {
        let paths: Vec<std::path::PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .filter_map(|f| f.path.clone())
                .collect()
        });
        let epubs = epubs_from_drop(&paths);
        if epubs.is_empty() {
            if !paths.is_empty() {
                // Visible feedback instead of a silent no-op.
                self.status = Some("Dropped files ignored: no .epub files".to_string());
            }
        } else {
            self.add_files(&epubs);
        }
    }

    fn open_book_dialog(&mut self) {
        if !self.can_open() {
            return;
        }
        let picked = rfd::FileDialog::new()
            .add_filter("EPUB book", &["epub"])
            .pick_files();
        let Some(paths) = picked else { return };
        if paths.is_empty() {
            return;
        }
        // Append semantics (rho-style): picked files join the list;
        // they do NOT switch away from a book already open. Only
        // when nothing is current does the first picked file open.
        self.add_files(&paths);
    }

    /// Append `paths` to the loaded-file list (deduplicated by
    /// path). If no book is current, the first newly appended file
    /// becomes current and opens (through `start_open_run`); if a
    /// book is already current, appended files simply join the
    /// list without switching. While a run/batch is in flight
    /// (`can_open` false) nothing is marked current and nothing
    /// opens — marking current without opening would wedge the
    /// row (clicking it is a no-op as "already current"; see the
    /// `add_files_while_busy_...` regression test). The file can
    /// then be opened by clicking its row once idle.
    fn add_files(&mut self, paths: &[std::path::PathBuf]) {
        let added = add_files_dedup(&mut self.loaded_files, paths);
        if self.current_file.is_some() || !self.can_open() {
            return;
        }
        // Open the first newly appended file; if every picked path
        // was already listed, (re-)open the first picked one that
        // is in the list (recovery from a busy drop, or re-picking
        // the file that is listed but not current).
        let target = added.first().cloned().or_else(|| {
            paths
                .iter()
                .find(|p| self.loaded_files.contains(p))
                .cloned()
        });
        let Some(target) = target else { return };
        if let Some(pos) = self.loaded_files.iter().position(|p| *p == target) {
            self.current_file = Some(pos);
            self.start_open_run(target);
        }
    }

    /// Switch the preview/worker to `loaded_files[index]` via a
    /// fresh `Open` run (counted by `note_run_started` in
    /// `start_open_run`). Ignored while a run is in flight — the
    /// same in-flight gating as opening a new book (I1a).
    fn switch_to_file(&mut self, index: usize) {
        if self.current_file == Some(index) || !self.can_open() {
            return;
        }
        let Some(path) = self.loaded_files.get(index).cloned() else {
            return;
        };
        self.current_file = Some(index);
        self.start_open_run(path);
    }

    /// Remove `loaded_files[index]`. Ignored while a run is in
    /// flight (see `switch_to_file`). Removing the current file
    /// opens the neighbor that slides into its place (or the new
    /// last file); removing the final file clears the display and
    /// tells the worker to forget its book (`Command::ClearBook`),
    /// so no stale book stays exportable/answerable.
    fn remove_loaded_file(&mut self, index: usize) {
        if !self.can_open() {
            return;
        }
        match remove_file_at(&mut self.loaded_files, &mut self.current_file, index) {
            Some(path) => self.start_open_run(path),
            None if self.loaded_files.is_empty() => {
                self.clear_display_state();
                self.worker.send(Command::ClearBook);
            }
            None => {}
        }
    }

    /// Forget every loaded file; same display/worker clearing as
    /// removing the last file. Ignored while a run is in flight.
    fn clear_loaded_files(&mut self) {
        if !self.can_open() || self.loaded_files.is_empty() {
            return;
        }
        self.loaded_files.clear();
        self.current_file = None;
        self.clear_display_state();
        self.worker.send(Command::ClearBook);
    }

    /// Reset all per-book display state (pages, metadata, TOC,
    /// preview) as if no book had ever been opened. The worker
    /// side is cleared separately via `Command::ClearBook` by the
    /// callers; together they leave no stale exportable book.
    fn clear_display_state(&mut self) {
        self.pages.clear();
        self.pending_pages.clear();
        self.pending_page_count = 0;
        self.page_count = 0;
        self.current_page = 0;
        self.toc.clear();
        self.metadata = None;
        self.pending_toc.clear();
        self.pending_metadata = None;
        self.pending_file_name = None;
        self.file_name = None;
        self.title_buffer.clear();
        self.author_buffer.clear();
        self.completed_quality = None;
        self.progress = None;
        self.preview_texture = None;
        self.texture_page = None;
        self.failed_texture = None;
        self.book_open = false;
        self.run_error = false;
        self.pages_version += 1;
    }

    /// Begin an `Open` run for `path` (the send site counted by
    /// final review I1a): resets to a fresh book and records one
    /// in-flight run, paired with its terminal `Done`.
    fn start_open_run(&mut self, path: std::path::PathBuf) {
        // Keep the file list's current marker in sync when the
        // opened path is one of the loaded files (switch/remove
        // flows set it beforehand; this covers every send site).
        if let Some(pos) = self.loaded_files.iter().position(|p| *p == path) {
            self.current_file = Some(pos);
        }
        // Stage the new identity; do NOT switch the display yet.
        // The previous book's pages/metadata/TOC/file name stay on
        // screen (export is gated by the in-flight count) until
        // this run's Done commits the new set atomically — a slow
        // or failing open must not destroy the good preview before
        // validation. The worker discards its old snapshot when it
        // opens the new book, so a FAILED open clears the display
        // at Done instead (see `handle_done`), keeping screen and
        // exportable state in sync. `pending_file_name` marks "an
        // Open run is deciding the identity".
        self.pending_file_name = Some(
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string()),
        );
        // A new book starts at page 1 (unlike Apply `Opened` refreshes).
        self.pending_pages.clear();
        self.pending_page_count = 0;
        self.page_count = 0;
        self.pending_toc.clear();
        self.pending_metadata = None;
        self.current_page = 0;
        self.progress = None;
        self.error = None;
        self.status = None;
        self.run_error = false;
        self.preview_texture = None;
        self.texture_page = None;
        self.failed_texture = None;
        self.pages_version += 1;
        self.note_run_started();
        self.worker.send(Command::Open(path));
    }

    fn export_dialog(&mut self) {
        // Refused while any run is in flight (I1a): see `can_export`.
        if !self.can_export() {
            return;
        }
        // Extension from the COMPLETED snapshot's quality (plus the
        // export-time compress choice) — never the current panel
        // quality, which may belong to a debounce-pending or
        // cancelled rerun and would mislabel the file. No completed
        // snapshot means no export at all.
        let title = nonempty(self.title_buffer.clone())
            .or_else(|| self.metadata.as_ref().map(|m| m.title.clone()))
            .unwrap_or_default();
        let Some(default_path) =
            export_default_path(&title, self.completed_quality, self.compress)
        else {
            return;
        };
        let default_name = default_path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "book.xtc".to_string());
        let ext = default_path
            .extension()
            .map(|e| e.to_string_lossy().into_owned())
            .unwrap_or_else(|| "xtc".to_string());
        let picked = rfd::FileDialog::new()
            .set_file_name(default_name)
            .add_filter("XTC book", &[ext])
            .save_file();
        let Some(path) = picked else { return };
        self.exporting = true;
        self.export_phase = None;
        self.error = None;
        self.status = None;
        // Current title/author buffers ride along so an
        // edit-then-immediate-export embeds them (no rerun needed).
        self.worker.send(Command::Export {
            path,
            title_override: nonempty(self.title_buffer.clone()),
            author_override: nonempty(self.author_buffer.clone()),
        });
    }

    /// "Export All (.zip)": pick the ZIP destination (default
    /// `books.zip`) and send the batch. The worker converts every
    /// loaded file quietly with the settings snapshot built from
    /// the panel NOW (carried in the command), so a change still
    /// inside the debounce window is included; panel title/author
    /// overrides deliberately do NOT apply to batch books (each
    /// keeps its own metadata). `compress` rides along so entries
    /// wrap as XTCZ when set.
    fn export_all_dialog(&mut self) {
        if !self.can_export_all() {
            return;
        }
        let picked = rfd::FileDialog::new()
            .set_file_name("books.zip")
            .add_filter("ZIP archive", &["zip"])
            .save_file();
        let Some(path) = picked else { return };
        self.exporting_all = true;
        self.batch_progress = None;
        self.error = None;
        self.status = None;
        self.worker.send(Command::ExportAll {
            files: self.loaded_files.clone(),
            zip_path: path,
            compress: self.compress,
            settings: self.build_settings(),
        });
    }

    /// "Export Page": save the currently displayed page's exact
    /// encoded bytes (XTG/XTH incl. header, already in memory) to a
    /// user-chosen path. Synchronous (one page), so no worker
    /// round-trip; gated exactly like `Export` (`can_export_page`),
    /// and the extension comes from the completed snapshot's
    /// quality, never the panel's current selection.
    fn export_page_dialog(&mut self) {
        if !self.can_export_page() {
            return;
        }
        let Some(quality) = self.completed_quality else {
            return;
        };
        let default_name = crate::export::page_export_filename(self.current_page, quality);
        let picked = rfd::FileDialog::new()
            .set_file_name(&default_name)
            .add_filter("Xteink page", &[crate::export::page_export_extension(quality)])
            .save_file();
        let Some(path) = picked else { return };
        let bytes = self.pages[self.current_page].clone();
        match crate::export::write_page_file(&path, &bytes) {
            Ok(()) => {
                self.error = None;
                self.status = Some(format!(
                    "Saved page {} to {}",
                    self.current_page + 1,
                    path.display()
                ));
            }
            Err(message) => {
                self.error = Some(message);
            }
        }
    }

    /// Send the debounced `Apply` once settings have been stable for
    /// [`DEBOUNCE`]. With no book open the worker only stores the
    /// settings and answers with a bare `Done`, which is exactly
    /// what we want: a later `Open` then runs with the settings
    /// shown in the panel, and the run count stays paired.
    fn maybe_send_apply(&mut self) {
        let Some(since) = self.dirty_since else {
            return;
        };
        if since.elapsed() < DEBOUNCE {
            return;
        }
        if self.exporting_all {
            // Defer reruns until the batch ends: an Apply sent
            // mid-batch would supersede it in the worker (and make
            // Cancel target the Apply instead of the batch). The
            // dirty flag stays set, so the rerun fires right after.
            return;
        }
        self.dirty_since = None;
        let settings = self.build_settings();
        self.error = None;
        // Count EVERY Apply sent, unconditionally. The worker
        // guarantees exactly one terminal Done per Apply (a bare
        // Done when no engine is open, bare Dones for coalesced
        // ones). The old `book_open || converting` guess diverged
        // from the worker's engine state in both directions: it
        // leaked the count permanently (Apply counted during a
        // failing Open, then dropped silently) and it left real
        // conversions uncounted (premature release). See the
        // `apply_is_counted_even_with_no_book_open` regression test.
        self.note_run_started();
        self.worker.send(Command::Apply(settings));
    }

    /// Decode and upload the current page's texture when it changed.
    /// The page bytes are the exact encoded XTG/XTH bytes from the
    /// worker; `TextureOptions::LINEAR` gives smooth preview scaling
    /// like a browser (nearest-neighbour made strokes look thin/broken
    /// at non-1:1 display sizes, unlike the device's native-res panel).
    /// Display filtering only — exported bytes are unchanged.
    fn ensure_preview_texture(&mut self, ctx: &egui::Context) {
        // `preview_page_bytes` already filters empty staged slots (a
        // first-open page not rendered yet) to `None`; during a rerun
        // it returns the live-swapped pending current page when that
        // has arrived, else the committed page.
        let Some(bytes) = self.preview_page_bytes() else {
            self.preview_texture = None;
            self.texture_page = None;
            return;
        };
        if self.preview_texture.is_some()
            && self.texture_page == Some(self.current_page)
            && self.texture_version == self.pages_version
        {
            return;
        }
        // Final review M7: a decode failure for this exact
        // (page, version) is not retried every frame — the guard
        // above requires a texture, which a failure leaves as None,
        // so without this the decode + error-banner rewrite repeats
        // on every repaint until the pages change.
        if self.failed_texture == Some((self.current_page, self.pages_version)) {
            return;
        }
        match page_bytes_to_color_image(bytes) {
            Ok(image) => {
                self.failed_texture = None;
                // Reuse the existing handle when the page size is
                // unchanged (the common case when flipping pages);
                // a device switch changes the size, so allocate then.
                let reusable = self
                    .preview_texture
                    .as_ref()
                    .is_some_and(|t| t.size() == image.size);
                if reusable {
                    if let Some(texture) = &mut self.preview_texture {
                        texture.set(image, egui::TextureOptions::LINEAR);
                    }
                } else {
                    self.preview_texture = Some(ctx.load_texture(
                        "page-preview",
                        image,
                        egui::TextureOptions::LINEAR,
                    ));
                }
            }
            Err(e) => {
                self.error = Some(format!("preview decode failed: {e}"));
                self.preview_texture = None;
                self.failed_texture = Some((self.current_page, self.pages_version));
            }
        }
        self.texture_page = Some(self.current_page);
        self.texture_version = self.pages_version;
    }

    fn goto_page(&mut self, page: usize) {
        let count = self.display_page_count();
        if count == 0 {
            self.current_page = 0;
        } else {
            self.current_page = page.min(count - 1);
        }
    }

    fn handle_keyboard(&mut self, ctx: &egui::Context) {
        if ctx.wants_keyboard_input() {
            return;
        }
        let (left, right) = ctx.input(|i| {
            (
                i.key_pressed(egui::Key::ArrowLeft) || i.key_pressed(egui::Key::ArrowUp),
                i.key_pressed(egui::Key::ArrowRight) || i.key_pressed(egui::Key::ArrowDown),
            )
        });
        if left {
            self.goto_page(self.current_page.saturating_sub(1));
        }
        if right {
            self.goto_page(self.current_page.saturating_add(1));
        }
    }

    fn top_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::top("top_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                // Disabled while a run is in flight (I1a): opening
                // another book mid-run would queue it behind (and
                // supersede) the run whose snapshot is on screen.
                let open_resp =
                    ui.add_enabled(self.can_open(), egui::Button::new("Open EPUB…"));
                if !self.can_open() {
                    open_resp.clone().on_disabled_hover_text(
                        "Wait for the current conversion or export to finish",
                    );
                }
                if open_resp.clicked() {
                    self.open_book_dialog();
                }
                let name_full = self
                    .file_name
                    .clone()
                    .unwrap_or_else(|| "No file opened".to_string());
                // Elided (full name on hover): a long Z-Library
                // filename must not push Device/Quality/Export
                // off-screen at minimum window widths.
                let name = elide_filename(&name_full, 36);
                ui.label(name).on_hover_text(name_full);

                ui.separator();

                let before = self.settings.device;
                let device_text = if before == Device::X4 {
                    "Xteink X4 (480×800)"
                } else {
                    "Xteink X3 (528×792)"
                };
                egui::ComboBox::from_label("Device")
                    .selected_text(device_text)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut self.settings.device, Device::X4, "Xteink X4");
                        ui.selectable_value(&mut self.settings.device, Device::X3, "Xteink X3");
                    });
                if self.settings.device != before {
                    self.mark_dirty();
                }

                let before = self.settings.quality;
                let quality_text = match before {
                    Quality::OneBit => "1-bit XTC",
                    Quality::TwoBit => "2-bit XTCH",
                };
                egui::ComboBox::from_label("Quality")
                    .selected_text(quality_text)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(
                            &mut self.settings.quality,
                            Quality::OneBit,
                            "1-bit XTC",
                        );
                        ui.selectable_value(
                            &mut self.settings.quality,
                            Quality::TwoBit,
                            "2-bit XTCH",
                        );
                    });
                if self.settings.quality != before {
                    self.mark_dirty();
                }

                ui.separator();

                // Exportable only with a completed snapshot whose
                // quality can label the file, and only with no run
                // in flight (see `can_export`).
                let export_resp =
                    ui.add_enabled(self.can_export(), egui::Button::new("Export…"));
                if !self.can_export() {
                    export_resp.clone().on_disabled_hover_text(
                        "Open a book and let it finish rendering first",
                    );
                }
                if export_resp.clicked() {
                    self.export_dialog();
                }
                let export_page_resp =
                    ui.add_enabled(self.can_export_page(), egui::Button::new("Export Page"));
                if !self.can_export_page() {
                    export_page_resp.clone().on_disabled_hover_text(
                        "Open a book and let it finish rendering first",
                    );
                }
                if export_page_resp.clicked() {
                    self.export_page_dialog();
                }
                if self.exporting {
                    ui.label("Exporting…");
                }
            });

            if let Some(error) = self.error.clone() {
                ui.horizontal(|ui| {
                    // Wrapped (not one clipped line): long worker
                    // errors / batch failure lists stay readable.
                    ui.add(
                        egui::Label::new(
                            egui::RichText::new(error).color(egui::Color32::RED),
                        )
                        .wrap_mode(egui::TextWrapMode::Wrap),
                    );
                    if ui.small_button("Dismiss").clicked() {
                        self.error = None;
                    }
                });
            }
        });
    }

    fn settings_panel(&mut self, ctx: &egui::Context) {
        egui::SidePanel::right("settings_panel")
            .default_width(260.0)
            .width_range(200.0..=400.0)
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.heading("Settings");
                    ui.separator();

                    // ---- Files group (multi-file list) ----
                    // Rows: click = switch (fresh Open run), × =
                    // remove, current row highlighted. All actions
                    // are gated by `can_open` (ignored while a
                    // conversion run is in flight, I1a).
                    ui.label(egui::RichText::new("Files").strong());
                    let can_act = self.can_open();
                    let can_batch = self.can_export_all();
                    // Display names are elided (full name on hover): a
                    // single very long filename must not force the
                    // panel wide (its min width follows content).
                    let rows: Vec<(usize, String, String, bool)> = self
                        .loaded_files
                        .iter()
                        .enumerate()
                        .map(|(i, p)| {
                            let full = p
                                .file_name()
                                .map(|n| n.to_string_lossy().into_owned())
                                .unwrap_or_else(|| p.display().to_string());
                            (
                                i,
                                elide_filename(&full, 30),
                                full,
                                self.current_file == Some(i),
                            )
                        })
                        .collect();
                    let mut switch_to: Option<usize> = None;
                    let mut remove_idx: Option<usize> = None;
                    let mut confirm_remove: Option<usize> = None;
                    let mut clear_all = false;
                    let mut export_all = false;
                    if rows.is_empty() {
                        ui.label("No files loaded");
                    } else {
                        for (i, name, full, is_current) in &rows {
                            ui.horizontal(|ui| {
                                ui.add_enabled_ui(can_act, |ui| {
                                    let resp = ui.selectable_label(*is_current, name.as_str());
                                    resp.clone().on_hover_text(full.as_str());
                                    if resp.clicked() && !is_current {
                                        switch_to = Some(*i);
                                    }
                                    let remove_resp = ui
                                        .small_button("×")
                                        .on_hover_text("Remove from list");
                                    if remove_resp.clicked() {
                                        if *is_current {
                                            // Removing the open book
                                            // is destructive: confirm
                                            // first (see modal below).
                                            confirm_remove = Some(*i);
                                        } else {
                                            remove_idx = Some(*i);
                                        }
                                    }
                                });
                            });
                        }
                        if ui
                            .add_enabled(can_act, egui::Button::new("Clear all"))
                            .clicked()
                        {
                            clear_all = true;
                        }
                        // Batch-export every loaded file to one ZIP
                        // (quiet conversions; per-book failures are
                        // reported in the finished status).
                        let export_all_resp = ui.add_enabled(
                            can_batch,
                            egui::Button::new("Export All (.zip)"),
                        );
                        if !can_batch {
                            export_all_resp.clone().on_disabled_hover_text(
                                "Load at least one EPUB and finish the current conversion first",
                            );
                        }
                        if export_all_resp.clicked() {
                            export_all = true;
                        }
                    }
                    if let Some(i) = switch_to {
                        self.switch_to_file(i);
                    }
                    if let Some(i) = remove_idx {
                        self.remove_loaded_file(i);
                    }
                    if let Some(i) = confirm_remove {
                        self.confirm_remove = Some(i);
                    }
                    if clear_all {
                        // Destructive: arm the confirm dialog
                        // instead of clearing immediately.
                        self.confirm_clear_all = true;
                    }
                    if export_all {
                        self.export_all_dialog();
                    }

                    ui.separator();

                    // ---- Font group ----
                    ui.label(egui::RichText::new("Font").strong());

                    // Font family: bundled list (Default first) plus
                    // any user custom fonts.
                    let before = self.settings.typography.font_face.clone();
                    let shown = FONTS
                        .iter()
                        .find(|(_, v)| *v == before)
                        .map(|(d, _)| *d)
                        .or_else(|| {
                            self.custom_fonts
                                .iter()
                                .find(|f| f.face == before)
                                .map(|f| f.display.as_str())
                        })
                        .unwrap_or("Custom")
                        .to_string();
                    let custom_faces: Vec<(String, String)> = self
                        .custom_fonts
                        .iter()
                        .map(|f| (f.display.clone(), f.face.clone()))
                        .collect();
                    egui::ComboBox::from_label("Font face")
                        .selected_text(shown)
                        .show_ui(ui, |ui| {
                            for (display, value) in FONTS {
                                ui.selectable_value(
                                    &mut self.settings.typography.font_face,
                                    value.to_string(),
                                    display,
                                );
                            }
                            for (display, face) in &custom_faces {
                                ui.selectable_value(
                                    &mut self.settings.typography.font_face,
                                    face.clone(),
                                    format!("{display} (custom)"),
                                );
                            }
                        });
                    if self.settings.typography.font_face != before {
                        self.mark_dirty();
                    }

                    if ui.button("Custom Font…").clicked() {
                        self.pick_custom_font();
                    }

                    // Font size 14..48.
                    let mut size = f32::from(self.settings.typography.font_size);
                    if ui
                        .add(egui::Slider::new(&mut size, 14.0..=48.0).text("Font size"))
                        .changed()
                    {
                        self.settings.typography.font_size = size.round() as u16;
                        self.mark_dirty();
                    }

                    // Font weight 100..900 step 100.
                    let mut weight = f32::from(self.settings.typography.font_weight);
                    if ui
                        .add(egui::Slider::new(&mut weight, 100.0..=900.0).text("Weight"))
                        .changed()
                    {
                        let stepped = (weight / 100.0).round() * 100.0;
                        self.settings.typography.font_weight = stepped as u16;
                        self.mark_dirty();
                    }

                    // Line spacing 80..160 %.
                    let mut spacing = f32::from(self.settings.typography.line_spacing_pct);
                    if ui
                        .add(
                            egui::Slider::new(&mut spacing, 80.0..=160.0)
                                .text("Line spacing")
                                .suffix("%"),
                        )
                        .changed()
                    {
                        self.settings.typography.line_spacing_pct = spacing.round() as u16;
                        self.mark_dirty();
                    }

                    // Word spacing 50..200 %.
                    let mut wspacing = f32::from(self.settings.typography.word_spacing_pct);
                    if ui
                        .add(
                            egui::Slider::new(&mut wspacing, 50.0..=200.0)
                                .text("Word spacing")
                                .suffix("%"),
                        )
                        .changed()
                    {
                        self.settings.typography.word_spacing_pct = wspacing.round() as u16;
                        self.mark_dirty();
                    }

                    ui.separator();

                    // ---- Layout group ----
                    ui.label(egui::RichText::new("Layout").strong());

                    // Alignment (Default = don't force).
                    let before = self.settings.typography.alignment;
                    let shown = ALIGNMENTS
                        .iter()
                        .find(|(_, v)| *v == before)
                        .map(|(d, _)| *d)
                        .unwrap_or("Justify");
                    egui::ComboBox::from_label("Alignment")
                        .selected_text(shown)
                        .show_ui(ui, |ui| {
                            for (display, value) in ALIGNMENTS {
                                ui.selectable_value(
                                    &mut self.settings.typography.alignment,
                                    value,
                                    display,
                                );
                            }
                        });
                    if self.settings.typography.alignment != before {
                        self.mark_dirty();
                    }

                    // Ignore document margins: when off, the margin
                    // slider has no effect (view/document margins rule).
                    if ui
                        .checkbox(
                            &mut self.settings.typography.ignore_doc_margins,
                            "Ignore document margins",
                        )
                        .changed()
                    {
                        self.mark_dirty();
                    }

                    // Margin 0..40 (only applied when ignoring doc margins).
                    let mut margin = f32::from(self.settings.typography.margin);
                    let margin_resp = ui.add_enabled(
                        self.settings.typography.ignore_doc_margins,
                        egui::Slider::new(&mut margin, 0.0..=40.0).text("Margin"),
                    );
                    if !self.settings.typography.ignore_doc_margins {
                        margin_resp.clone().on_disabled_hover_text(
                            "Enable “Ignore document margins” above to set the page margin",
                        );
                    }
                    if margin_resp.changed() {
                        self.settings.typography.margin = margin.round() as u16;
                        self.mark_dirty();
                    }

                    // Orientation.
                    let before = self.settings.orientation;
                    let shown = ORIENTATIONS
                        .iter()
                        .find(|(_, v)| *v == before)
                        .map(|(d, _)| *d)
                        .unwrap_or("Portrait (0°)");
                    egui::ComboBox::from_label("Orientation")
                        .selected_text(shown)
                        .show_ui(ui, |ui| {
                            for (display, value) in ORIENTATIONS {
                                ui.selectable_value(
                                    &mut self.settings.orientation,
                                    value,
                                    display,
                                );
                            }
                        });
                    if self.settings.orientation != before {
                        self.mark_dirty();
                    }

                    ui.separator();

                    // ---- Hyphenation group ----
                    ui.label(egui::RichText::new("Hyphenation").strong());

                    let before = self.settings.typography.hyph_mode;
                    let shown = HYPH_MODES
                        .iter()
                        .find(|(_, v)| *v == before)
                        .map(|(d, _)| *d)
                        .unwrap_or("Off");
                    egui::ComboBox::from_label("Mode")
                        .selected_text(shown)
                        .show_ui(ui, |ui| {
                            for (display, value) in HYPH_MODES {
                                ui.selectable_value(
                                    &mut self.settings.typography.hyph_mode,
                                    value,
                                    display,
                                );
                            }
                        });
                    if self.settings.typography.hyph_mode != before {
                        self.mark_dirty();
                    }

                    // Language: Auto (from EPUB) or a bundled pattern.
                    let dict_active =
                        self.settings.typography.hyph_mode == HyphMode::Dictionary;
                    let before_lang = self.settings.typography.hyph_language_override.clone();
                    let shown_lang = before_lang
                        .as_deref()
                        .and_then(|code| {
                            crate::assets::HYPH_LANGUAGES
                                .iter()
                                .find(|(c, _)| *c == code)
                                .map(|(_, d)| d.to_string())
                        })
                        .or_else(|| before_lang.clone())
                        .unwrap_or_else(|| "Auto (from EPUB)".to_string());
                    ui.add_enabled_ui(dict_active, |ui| {
                        egui::ComboBox::from_label("Language")
                            .selected_text(shown_lang)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(
                                    &mut self.settings.typography.hyph_language_override,
                                    None,
                                    "Auto (from EPUB)",
                                );
                                for (code, display) in crate::assets::HYPH_LANGUAGES {
                                    ui.selectable_value(
                                        &mut self.settings.typography.hyph_language_override,
                                        Some(code.to_string()),
                                        *display,
                                    );
                                }
                            });
                    });
                    if !dict_active {
                        ui.label(
                            egui::RichText::new("Language applies only in Dictionary mode")
                                .weak(),
                        );
                    }
                    if self.settings.typography.hyph_language_override != before_lang {
                        self.mark_dirty();
                    }

                    ui.separator();

                    // ---- Output group ----
                    ui.label(egui::RichText::new("Output").strong());

                    // Image dithering. Image rects are real now
                    // (wrapper reports <img>/<image> rects and a
                    // full-page rect for the generated cover), and
                    // the worker dithers ONLY those areas with
                    // unclamped error diffusion at the strength below
                    // — text is plain-quantized at every strength, so
                    // no text combing. Honest trade-off: strengths
                    // below 100% diffuse only part of the quantization
                    // error and lose some mid-gray image tone; the
                    // slider is the user's choice (default 70%,
                    // matching rho.sh / the web app).
                    if ui
                        .checkbox(&mut self.settings.dither, "Dither images")
                        .changed()
                    {
                        self.mark_dirty();
                    }
                    let mut strength_pct = self.settings.dither_strength * 100.0;
                    if ui
                        .add_enabled(
                            self.settings.dither,
                            egui::Slider::new(&mut strength_pct, 0.0..=100.0)
                                .text("Dither strength")
                                .suffix("%"),
                        )
                        .changed()
                    {
                        self.settings.dither_strength =
                            (strength_pct / 100.0).clamp(0.0, 1.0);
                        self.mark_dirty();
                    }

                    // Dark Mode (Negative): post-render pixel invert
                    // in the worker. Marked dirty like typography so
                    // preview + export stay in sync (a rerun re-encodes
                    // every page; no repagination semantics change).
                    if ui
                        .checkbox(&mut self.settings.negative, "Dark Mode (Negative)")
                        .changed()
                    {
                        self.mark_dirty();
                    }

                    // Export-only option (no rerun needed): handled at
                    // export time, so it deliberately does not mark dirty
                    // (but it is persisted like everything else). XTCZ is
                    // stock-firmware only: CrossPoint reads .xtc/.xtch
                    // but has no XTZ4/LZ4 support — hence label + hover.
                    let compress_resp = ui
                        .checkbox(&mut self.compress, "Compress (XTCZ, stock fw only)")
                        .on_hover_text(
                            "CrossPoint cannot read .xtcz files — this is for stock Xteink firmware 5.1.6+ only. Leave off for CrossPoint.",
                        );
                    if compress_resp.changed() {
                        self.mark_persist_dirty();
                    }

                    ui.separator();

                    // ---- Progress Bar group (rho.sh parity) ----
                    // Grouping/labels mirror rho's Progress Bar
                    // section. Every change marks dirty (the bar is
                    // drawn per page and reserving its margin
                    // repaginates). Sub-controls are greyed out
                    // while Enabled is off.
                    ui.label(egui::RichText::new("Progress Bar").strong());
                    let before_progress = self.settings.progress.clone();
                    ui.checkbox(&mut self.settings.progress.enabled, "Enabled");
                    let progress_enabled = self.settings.progress.enabled;
                    let progress = &mut self.settings.progress;
                    ui.add_enabled_ui(progress_enabled, |ui| {
                        let shown = if progress.top_position { "Top" } else { "Bottom" };
                        egui::ComboBox::from_label("Position")
                            .selected_text(shown)
                            .show_ui(ui, |ui| {
                                ui.selectable_value(&mut progress.top_position, false, "Bottom");
                                ui.selectable_value(&mut progress.top_position, true, "Top");
                            });
                        ui.checkbox(
                            &mut progress.hide_on_cover,
                            "Full-bleed cover (no bar/margins)",
                        );
                        ui.label("Progress Line");
                        ui.checkbox(&mut progress.show_book_line, "Book");
                        ui.checkbox(&mut progress.show_chapter_marks, "Chapter Marks");
                        ui.checkbox(&mut progress.show_chapter_progress, "Chapter");
                        ui.checkbox(&mut progress.full_width, "Full Width");
                        ui.label("Text");
                        ui.checkbox(&mut progress.show_page_info, "Page (X/Y)");
                        ui.checkbox(&mut progress.show_book_percent, "Book %");
                        ui.checkbox(&mut progress.show_chapter_page, "Chapter (X/Y)");
                        ui.checkbox(&mut progress.show_chapter_percent, "Chapter %");
                        let mut font_size = f32::from(progress.font_size);
                        if ui
                            .add(
                                egui::Slider::new(&mut font_size, 10.0..=20.0)
                                    .text("Font Size"),
                            )
                            .changed()
                        {
                            progress.font_size = font_size.round() as u16;
                        }
                        let mut edge_margin = f32::from(progress.edge_margin);
                        if ui
                            .add(
                                egui::Slider::new(&mut edge_margin, 0.0..=30.0)
                                    .text("Edge Margin (top/bottom)"),
                            )
                            .changed()
                        {
                            progress.edge_margin = edge_margin.round() as u16;
                        }
                        let mut side_margin = f32::from(progress.side_margin);
                        if ui
                            .add(
                                egui::Slider::new(&mut side_margin, 0.0..=30.0)
                                    .text("Side Margin (left/right)"),
                            )
                            .changed()
                        {
                            progress.side_margin = side_margin.round() as u16;
                        }
                    });
                    if self.settings.progress != before_progress {
                        self.mark_dirty();
                    }

                    if ui.button("Reset settings").clicked() {
                        // Destructive: arm the confirm dialog.
                        self.confirm_reset = true;
                    }

                    if let Some(meta) = &self.metadata {
                        let full = format!("Book: {} — {}", meta.title, meta.author);
                        ui.label(elide_filename(&full, 36)).on_hover_text(full);
                    }
                    let title_hint = self
                        .metadata
                        .as_ref()
                        .map(|m| m.title.as_str())
                        .unwrap_or("Book title");
                    ui.label("Title");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.title_buffer)
                            .hint_text(title_hint)
                            .desired_width(f32::INFINITY),
                    );
                    let author_hint = self
                        .metadata
                        .as_ref()
                        .map(|m| m.author.as_str())
                        .unwrap_or("Author");
                    ui.label("Author");
                    ui.add(
                        egui::TextEdit::singleline(&mut self.author_buffer)
                            .hint_text(author_hint)
                            .desired_width(f32::INFINITY),
                    );

                    if !self.toc.is_empty() {
                        ui.separator();
                        ui.heading("Contents");
                        let count = self.display_page_count();
                        // Need owned data: the closure borrows self mutably.
                        let toc: Vec<(String, usize, u8)> = self
                            .toc
                            .iter()
                            .map(|c| (c.title.clone(), c.start_page as usize, c.depth))
                            .collect();
                        let mut jump_to: Option<usize> = None;
                        egui::ScrollArea::vertical()
                            .max_height(160.0)
                            .id_salt("toc")
                            .show(ui, |ui| {
                                for (title, start_page, depth) in &toc {
                                    // TOC start pages are 1-based.
                                    let label = format!("{} (p. {})", title, start_page);
                                    ui.horizontal(|ui| {
                                        ui.add_space(toc_indent(*depth));
                                        // Elided (full text on hover):
                                        // long chapter titles must not
                                        // force the panel wider.
                                        let resp =
                                            ui.selectable_label(false, elide_filename(&label, 34));
                                        resp.clone().on_hover_text(label.as_str());
                                        if resp.clicked()
                                            && *start_page > 0
                                            && *start_page <= count.max(1)
                                        {
                                            jump_to = Some(start_page - 1);
                                        }
                                    });
                                }
                            });
                        if let Some(page) = jump_to {
                            self.goto_page(page);
                        }
                    }
                });
            });

        // Confirm dialogs for destructive panel actions. The
        // buttons above only arm the flags; nothing destructive
        // happens until confirmed here.
        if show_confirm_modal(
            ctx,
            &mut self.confirm_clear_all,
            "Clear all files?",
            "Remove every loaded file from the list? The EPUB files on disk are not deleted.",
            "Clear all",
        ) {
            self.clear_loaded_files();
        }
        if show_confirm_modal(
            ctx,
            &mut self.confirm_reset,
            "Reset settings?",
            "Restore all settings to defaults (window size included)? Your current settings will be lost.",
            "Reset settings",
        ) {
            self.reset_settings(ctx);
        }
        if let Some(idx) = self.confirm_remove {
            let name = self
                .loaded_files
                .get(idx)
                .map(|p| {
                    p.file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| p.display().to_string())
                })
                .unwrap_or_default();
            let body = format!(
                "Remove “{}” from the list? It is currently open and will be closed.",
                elide_filename(&name, 40)
            );
            let mut open = true;
            if show_confirm_modal(ctx, &mut open, "Remove this file?", &body, "Remove") {
                self.remove_loaded_file(idx);
            }
            if !open {
                self.confirm_remove = None;
            }
        }
    }

    /// Submit the bottom-bar numeric page jump: valid input jumps
    /// (1-based, clamped by `parse_page_jump`); invalid non-empty
    /// input surfaces an error instead of being silently cleared.
    fn submit_page_jump(&mut self, count: usize) {
        match parse_page_jump(&self.page_input, count) {
            Some(page) => self.goto_page(page),
            None => {
                let shown = self.page_input.trim();
                if !shown.is_empty() {
                    self.error = Some(format!(
                        "Invalid page number \"{shown}\" — enter a page between 1 and {count}"
                    ));
                }
            }
        }
        self.page_input.clear();
    }

    fn bottom_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("bottom_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                let count = self.display_page_count();
                let has_pages = count > 0;

                let prev_resp = ui.add_enabled(
                    has_pages && self.current_page > 0,
                    egui::Button::new("◀ Prev"),
                );
                prev_resp.clone().on_hover_text("Previous page (← key)");
                if prev_resp.clicked() {
                    self.goto_page(self.current_page.saturating_sub(1));
                }

                if has_pages {
                    let mut page_f = (self.current_page + 1) as f32;
                    if ui
                        .add(egui::Slider::new(&mut page_f, 1.0..=count as f32).show_value(false))
                        .changed()
                    {
                        self.goto_page(page_f.round() as usize - 1);
                    }
                    ui.label(format!("Page {} / {}", self.current_page + 1, count));
                } else {
                    ui.label("Page — / —");
                }

                // Numeric page jump (final review M5): type a
                // 1-based page number, press Enter or Go. While the
                // field has keyboard focus `handle_keyboard` is
                // suppressed via `ctx.wants_keyboard_input()`, so
                // typing/arrow keys here never fight navigation.
                let jump_response = ui.add_enabled(
                    has_pages,
                    egui::TextEdit::singleline(&mut self.page_input)
                        .hint_text("Page")
                        .desired_width(52.0),
                );
                let enter_pressed = ui.ctx().input(|i| i.key_pressed(egui::Key::Enter));
                let go_clicked = ui.add_enabled(has_pages, egui::Button::new("Go")).clicked();
                if (jump_response.lost_focus() && enter_pressed) || go_clicked {
                    self.submit_page_jump(count);
                }

                let next_resp = ui.add_enabled(
                    has_pages && self.current_page + 1 < count,
                    egui::Button::new("Next ▶"),
                );
                next_resp.clone().on_hover_text("Next page (→ key)");
                if next_resp.clicked() {
                    self.goto_page(self.current_page.saturating_add(1));
                }

                ui.separator();

                if self.converting {
                    let fraction = match self.progress {
                        Some((done, total)) if total > 0 => done as f32 / total as f32,
                        _ => 0.0,
                    };
                    let label = match self.progress {
                        Some((done, total)) => {
                            format!("Rendering page {done} / {total}")
                        }
                        None => "Paginating…".to_string(),
                    };
                    ui.label(label);
                    ui.add(
                        egui::ProgressBar::new(fraction)
                            .show_percentage()
                            .desired_width(180.0),
                    );
                    if ui.button("Cancel").clicked() {
                        // Targets the most recently sent run (worker
                        // generation semantics); its `Done` will clear
                        // the converting state and discard staged pages.
                        self.worker.send(Command::Cancel);
                    }
                } else if self.exporting_all {
                    let (fraction, label) = match &self.batch_progress {
                        Some((done, total, file_name)) => (
                            if *total > 0 {
                                *done as f32 / *total as f32
                            } else {
                                0.0
                            },
                            format!("Exporting all — {file_name} ({done}/{total})"),
                        ),
                        None => (0.0, "Exporting all…".to_string()),
                    };
                    ui.label(label);
                    ui.add(
                        egui::ProgressBar::new(fraction)
                            .show_percentage()
                            .desired_width(180.0),
                    );
                    if ui.button("Cancel").clicked() {
                        // Targets the batch run (the most recently
                        // sent run; settings reruns are deferred
                        // during a batch). The worker honors it
                        // between files/pages, removes the temp
                        // ZIP, and ends with `Error`.
                        self.worker.send(Command::Cancel);
                    }
                } else if self.exporting {
                    let label = match self.export_phase {
                        Some(phase) => format!("Exporting — {phase}…"),
                        None => "Exporting…".to_string(),
                    };
                    ui.label(label);
                    ui.add(
                        egui::ProgressBar::new(0.0)
                            .desired_width(180.0),
                    );
                    if ui.button("Cancel").clicked() {
                        // Targets the single Export run (worker
                        // generation semantics): honored before the
                        // compress/write phases, ends with
                        // Error("Export cancelled") which clears
                        // `exporting` and shows the banner. No file
                        // is left behind.
                        self.worker.send(Command::Cancel);
                    }
                } else if let Some(status) = &self.status {
                    // Elided (full text on hover): saved paths and
                    // failure lists can be very long and must not
                    // squeeze the page controls off-screen.
                    let full = status.clone();
                    ui.label(elide_filename(&full, 70)).on_hover_text(full);
                }
            });
        });
    }

    fn center_preview(&mut self, ctx: &egui::Context) {
        egui::CentralPanel::default().show(ctx, |ui| {
            let count = self.display_page_count();
            if count > 0 {
                ui.label(format!("Page {} / {}", self.current_page + 1, count));
            }
            // A rerun over an already-committed book: the page on
            // screen may still be the previous rendering (until its
            // pending copy live-swaps in). Say so in the preview
            // itself, where the user is looking, instead of leaving
            // the old rendering to be mistaken for the new settings
            // (the reported "font didn't change" symptom).
            if self.converting && !self.pages.is_empty() {
                ui.label("Rendering with new settings — preview updates as pages arrive…");
            }
            match &self.preview_texture {
                Some(texture) => {
                    let avail = ui.available_size();
                    let native = texture.size_vec2();
                    let scale = (avail.x / native.x).min(avail.y / native.y);
                    let display_size = if scale > 0.0 && scale.is_finite() {
                        native * scale
                    } else {
                        native
                    };
                    let image = egui::Image::new((texture.id(), native))
                        .fit_to_exact_size(display_size)
                        .maintain_aspect_ratio(true);
                    ui.vertical_centered(|ui| {
                        ui.add(image);
                    });
                }
                None => {
                    if self.converting {
                        match self.progress {
                            Some((done, total)) => {
                                ui.label(format!("Rendering page {done} / {total}"));
                            }
                            None => {
                                ui.label("Paginating…");
                            }
                        }
                    } else if count == 0 {
                        ui.label("Open an EPUB to preview it here.");
                    } else {
                        ui.label("Rendering page…");
                    }
                }
            }
        });
    }
}

impl Default for App {
    fn default() -> Self {
        Self::new()
    }
}

impl eframe::App for App {
    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        // Final save: covers a change made within the debounce
        // window just before the window was closed.
        let snapshot = self.settings_snapshot();
        if snapshot != self.persisted {
            snapshot.save();
        }
    }

    fn update(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.handle_dropped_files(ctx);
        self.handle_events();
        self.handle_worker_death();
        self.handle_keyboard(ctx);

        self.top_bar(ctx);
        self.bottom_bar(ctx);
        self.settings_panel(ctx);

        // Settings changed in the panel this frame restart the
        // debounce; a matured debounce sends `Apply` (see above).
        self.maybe_send_apply();

        // Track the window size for persistence (1px tolerance so
        // float jitter around a resting size does not churn saves).
        if let Some(rect) = ctx.input(|i| i.viewport().inner_rect) {
            let size = rect.size();
            if (size.x - self.window_size[0]).abs() >= 1.0
                || (size.y - self.window_size[1]).abs() >= 1.0
            {
                self.window_size = [size.x, size.y];
                self.mark_persist_dirty();
            }
        }
        self.maybe_save_settings();

        self.ensure_preview_texture(ctx);
        self.center_preview(ctx);

        // The worker runs on its own thread, so keep polling while a
        // run or export is in flight (and while a debounce is pending).
        if self.converting
            || self.exporting
            || self.exporting_all
            || self.dirty_since.is_some()
            || self.persist_dirty_since.is_some()
        {
            ctx.request_repaint_after(Duration::from_millis(50));
        }
    }
}

/// Format snapshot of an encoded page from its own header tag
/// (`XTG\0` = 1-bit, `XTH\0` = 2-bit). Deriving the completed
/// quality from the committed bytes — rather than tracking which
/// run is in flight — cannot disagree with the pages being exported,
/// even when Applies are sent mid-run, coalesced by the worker, or
/// cancelled.
fn quality_of_first_page(bytes: &[u8]) -> Option<Quality> {
    if bytes.starts_with(b"XTG\0") {
        Some(Quality::OneBit)
    } else if bytes.starts_with(b"XTH\0") {
        Some(Quality::TwoBit)
    } else {
        None
    }
}

/// Default export path from the COMPLETED snapshot's quality plus
/// the export-time compress choice. `None` when no run has completed
/// (nothing exportable, so no filename may be offered).
fn export_default_path(
    title: &str,
    completed_quality: Option<Quality>,
    compressed: bool,
) -> Option<std::path::PathBuf> {
    completed_quality.map(|quality| crate::export::export_path_for(title, quality, compressed))
}

/// Bottom/status line for a finished batch: where the ZIP went,
/// how many books succeeded, and any per-book failures by name.
fn export_all_status(
    zip_path: &std::path::Path,
    succeeded: usize,
    failures: &[String],
) -> String {
    if failures.is_empty() {
        format!("Saved {} ({succeeded} book(s))", zip_path.display())
    } else {
        format!(
            "Saved {} ({succeeded} book(s), {} failed: {})",
            zip_path.display(),
            failures.len(),
            failures.join("; ")
        )
    }
}

/// Parse a 1-based numeric page jump (final review M5): returns the
/// 0-based page index clamped to `page_count`, or `None` for
/// unparsable/zero input or when there are no pages.
fn parse_page_jump(text: &str, page_count: usize) -> Option<usize> {
    let n: usize = text.trim().parse().ok()?;
    if n == 0 || page_count == 0 {
        return None;
    }
    Some((n - 1).min(page_count - 1))
}

/// Contents indentation for a TOC nesting `depth` (0 = top level):
/// a base padding plus a fixed step per level, matching rho.sh's
/// nested-TOC rendering.
fn toc_indent(depth: u8) -> f32 {
    12.0 + f32::from(depth) * 15.0
}

/// Modal confirm dialog: renders only while `open` is true;
/// returns true exactly once when the confirm button is clicked
/// (and clears `open` on either button).
fn show_confirm_modal(
    ctx: &egui::Context,
    open: &mut bool,
    title: &str,
    body: &str,
    confirm_label: &str,
) -> bool {
    if !*open {
        return false;
    }
    let mut confirmed = false;
    let mut cancelled = false;
    egui::Window::new(title)
        .collapsible(false)
        .resizable(false)
        .show(ctx, |ui| {
            ui.label(body);
            ui.horizontal(|ui| {
                if ui.button(confirm_label).clicked() {
                    confirmed = true;
                }
                if ui.button("Cancel").clicked() {
                    cancelled = true;
                }
            });
        });
    if confirmed {
        *open = false;
        return true;
    }
    if cancelled {
        *open = false;
    }
    false
}

/// Elide a filename to at most `max_chars` characters (counted in
/// chars, so multi-byte sequences are never split): strings within
/// the limit pass through unchanged; longer ones keep the first
/// `max_chars - 1` chars plus an ellipsis. Keeps the Files list
/// from forcing the settings panel wider than its range.
fn elide_filename(name: &str, max_chars: usize) -> String {
    if name.chars().count() <= max_chars {
        return name.to_string();
    }
    let keep = max_chars.saturating_sub(1);
    let mut out: String = name.chars().take(keep).collect();
    out.push('…');
    out
}

/// First `.epub` path (case-insensitive extension) in a drag-drop
/// set, if any. Non-EPUB drops are ignored.
fn epub_from_drop(paths: &[std::path::PathBuf]) -> Option<std::path::PathBuf> {
    epubs_from_drop(paths).into_iter().next()
}

/// Every `.epub` path (case-insensitive extension) in a drag-drop
/// set, in drop order. Non-EPUB drops are ignored.
fn epubs_from_drop(paths: &[std::path::PathBuf]) -> Vec<std::path::PathBuf> {
    paths
        .iter()
        .filter(|p| {
            p.extension()
                .is_some_and(|e| e.to_string_lossy().eq_ignore_ascii_case("epub"))
        })
        .cloned()
        .collect()
}

/// Append `incoming` to `list`, skipping paths already present
/// (dedup by path equality, including duplicates within
/// `incoming` itself). Returns the paths actually appended, in
/// order.
fn add_files_dedup(
    list: &mut Vec<std::path::PathBuf>,
    incoming: &[std::path::PathBuf],
) -> Vec<std::path::PathBuf> {
    let mut added = Vec::new();
    for path in incoming {
        if !list.contains(path) {
            list.push(path.clone());
            added.push(path.clone());
        }
    }
    added
}

/// Remove `list[index]` and fix up `current`. Returns
/// `Some(path)` — the neighbor the caller must now open — only
/// when the removed file WAS current and a neighbor remains
/// (the next file, or the previous one when the last was
/// removed). Removing a non-current file shifts `current` when
/// needed and needs no reopen (`None`); removing the last file
/// overall sets `current` to `None` (`None` — the caller clears
/// display/worker). Out-of-range indexes are no-ops.
fn remove_file_at(
    list: &mut Vec<std::path::PathBuf>,
    current: &mut Option<usize>,
    index: usize,
) -> Option<std::path::PathBuf> {
    if index >= list.len() {
        return None;
    }
    list.remove(index);
    match *current {
        None => None,
        Some(c) if index > c => None,
        Some(c) if index < c => {
            *current = Some(c - 1);
            None
        }
        Some(_) => {
            // Removed the current file itself.
            if list.is_empty() {
                *current = None;
                None
            } else {
                let next = index.min(list.len() - 1);
                *current = Some(next);
                Some(list[next].clone())
            }
        }
    }
}

/// Empty/whitespace-only text becomes `None` (fall back to book data).
fn nonempty(text: String) -> Option<String> {
    if text.trim().is_empty() {
        None
    } else {
        Some(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    #[test]
    fn export_extension_comes_from_completed_snapshot_quality() {
        // Even if the panel has since switched quality, the offered
        // filename must label the completed snapshot's format.
        assert_eq!(
            export_default_path("T", Some(Quality::OneBit), false),
            Some(PathBuf::from("T.xtc"))
        );
        assert_eq!(
            export_default_path("T", Some(Quality::TwoBit), false),
            Some(PathBuf::from("T.xtch"))
        );
        assert_eq!(
            export_default_path("T", Some(Quality::TwoBit), true),
            Some(PathBuf::from("T.xtcz"))
        );
        assert_eq!(export_default_path("T", None, false), None);
    }

    #[test]
    fn settings_snapshot_reflects_panel_state() {
        // Every field is set explicitly here, so the test does not
        // depend on whatever `Settings::load` finds on this machine.
        let mut app = App::new();
        app.settings.device = Device::X3;
        app.settings.quality = Quality::TwoBit;
        app.settings.typography.font_face = "Crimson Pro".to_string();
        app.settings.typography.font_size = 24;
        app.settings.typography.font_weight = 700;
        app.settings.typography.line_spacing_pct = 140;
        app.settings.typography.word_spacing_pct = 150;
        app.settings.typography.margin = 20;
        app.settings.typography.alignment = -1;
        app.settings.typography.ignore_doc_margins = false;
        app.settings.orientation = 1;
        app.settings.typography.hyph_mode = HyphMode::Dictionary;
        app.settings.typography.hyph_language_override = Some("de".to_string());
        app.settings.negative = true;
        app.settings.dither = true;
        app.settings.dither_strength = 0.25;
        app.settings.progress.enabled = false;
        app.settings.progress.top_position = true;
        app.settings.progress.hide_on_cover = false;
        app.settings.progress.show_book_line = false;
        app.settings.progress.show_chapter_marks = false;
        app.settings.progress.show_chapter_progress = true;
        app.settings.progress.full_width = true;
        app.settings.progress.show_page_info = false;
        app.settings.progress.show_book_percent = false;
        app.settings.progress.show_chapter_page = false;
        app.settings.progress.show_chapter_percent = true;
        app.settings.progress.font_size = 18;
        app.settings.progress.edge_margin = 7;
        app.settings.progress.side_margin = 9;
        app.compress = true;
        app.window_size = [900.0, 640.0];

        let s = app.settings_snapshot();
        assert_eq!(s.device, "X3");
        assert_eq!(s.quality, "two_bit");
        assert_eq!(s.font_face, "Crimson Pro");
        assert_eq!(s.font_size, 24);
        assert_eq!(s.font_weight, 700);
        assert_eq!(s.line_spacing_pct, 140);
        assert_eq!(s.word_spacing_pct, 150);
        assert_eq!(s.margin, 20);
        assert_eq!(s.alignment, -1);
        assert!(!s.ignore_doc_margins);
        assert_eq!(s.orientation, 1);
        assert!(s.hyphenation); // legacy bool syncs with Dictionary mode
        assert_eq!(s.hyph_mode, 1);
        assert_eq!(s.hyph_language_override.as_deref(), Some("de"));
        assert!(s.negative);
        assert!(s.dither);
        assert_eq!(s.dither_strength, 0.25);
        assert!(!s.progress_enabled);
        assert!(s.progress_top_position);
        assert!(!s.progress_hide_on_cover);
        assert!(!s.progress_show_book_line);
        assert!(!s.progress_show_chapter_marks);
        assert!(s.progress_show_chapter_progress);
        assert!(s.progress_full_width);
        assert!(!s.progress_show_page_info);
        assert!(!s.progress_show_book_percent);
        assert!(!s.progress_show_chapter_page);
        assert!(s.progress_show_chapter_percent);
        assert_eq!(s.progress_font_size, 18);
        assert_eq!(s.progress_edge_margin, 7);
        assert_eq!(s.progress_side_margin, 9);
        assert!(s.compress);
        assert_eq!(s.window_width, 900.0);
        assert_eq!(s.window_height, 640.0);

        // And the snapshot maps back onto the same conversion state.
        let back = s.to_convert_settings();
        assert_eq!(back.device, Device::X3);
        assert_eq!(back.quality, Quality::TwoBit);
        assert_eq!(back.typography.font_size, 24);
        assert_eq!(back.typography.font_weight, 700);
        assert_eq!(back.orientation, 1);
        assert!(back.negative);
        assert_eq!(back.progress, app.settings.progress);
    }

    #[test]
    fn snapshot_quality_comes_from_committed_page_tag() {
        assert_eq!(
            quality_of_first_page(b"XTG\0rest"),
            Some(Quality::OneBit)
        );
        assert_eq!(
            quality_of_first_page(b"XTH\0rest"),
            Some(Quality::TwoBit)
        );
        assert_eq!(quality_of_first_page(b""), None);
        assert_eq!(quality_of_first_page(b"????"), None);
    }

    #[test]
    fn export_page_gating_matches_export() {
        let mut app = App::new();
        assert!(!app.can_export_page(), "no pages -> no page export");
        app.pages = vec![b"XTG\0p1".to_vec(), b"XTG\0p2".to_vec()];
        app.completed_quality = Some(Quality::OneBit);
        app.current_page = 1;
        assert!(app.can_export_page());
        app.note_run_started();
        assert!(!app.can_export_page(), "refused while a run is in flight");
        app.note_run_done();
        assert!(app.can_export_page());
        app.pages[1].clear();
        assert!(!app.can_export_page(), "empty current page -> refused");
    }

    #[test]
    fn export_and_open_refused_while_run_in_flight() {
        // Regression (final review I1a): with book1's completed set on
        // screen, sending a new run (Open/Apply) must refuse Export
        // until that run's Done — otherwise the worker FIFO would
        // execute the newer run first and export ITS pages under
        // book1's previewed name/format.
        let mut app = App::new();
        app.pages = vec![b"XTG\0book1".to_vec()];
        app.completed_quality = Some(Quality::OneBit);
        assert!(app.can_export());
        assert!(app.can_open());

        // A rerun is sent (the Apply send-site bookkeeping).
        app.note_run_started();
        assert!(!app.can_export(), "export must be refused mid-run");
        assert!(!app.can_open(), "open must be refused mid-run");
        app.export_dialog();
        assert!(!app.exporting, "refused export must not start");

        app.note_run_done();
        assert!(app.can_export(), "export re-enabled after Done");
        assert!(app.can_open());

        // End-to-end pairing: the real Open send site counts one run
        // and the worker's Done releases exactly that count.
        app.start_open_run(PathBuf::from("tests/fixtures/mini.epub"));
        assert_eq!(app.in_flight_runs, 1);
        assert!(!app.can_export());
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while app.in_flight_runs > 0 && std::time::Instant::now() < deadline {
            app.handle_events();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(app.in_flight_runs, 0, "Done must release the run");
        assert!(!app.pages.is_empty());
        assert!(app.can_export());
    }

    #[test]
    fn worker_death_clears_stuck_converting_state() {
        // Watchdog: if the worker thread died, in-flight state must
        // be cleared with an explanation instead of repainting
        // "converting" forever until restart.
        let mut app = App::new();
        app.worker = WorkerHandle::spawn_exiting_for_test();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while app.worker.is_alive() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!app.worker.is_alive(), "test worker must have exited");
        app.note_run_started();
        app.exporting = true;
        assert!(app.converting && app.in_flight_runs == 1);
        app.handle_worker_death();
        assert!(!app.converting, "converting must clear on worker death");
        assert_eq!(app.in_flight_runs, 0);
        assert!(!app.exporting);
        let error = app.error.clone().expect("death must surface an error");
        assert!(error.contains("worker stopped"), "error: {error}");
    }

    #[test]
    fn failed_open_does_not_destroy_display_until_outcome_known() {
        // Switching to a corrupt/missing file must not wipe the
        // good book's preview before the worker has even tried:
        // identity (file name, title/author overrides, pages,
        // metadata, TOC) switches only when the run's Done commits
        // it. On failure the display clears at Done (the worker
        // discarded its old snapshot when opening) — never before.
        let mut app = App::new();
        app.pages = vec![b"XTG\0old".to_vec()];
        app.metadata = Some(BookMetadata {
            title: "Old Title".to_string(),
            author: "Old Author".to_string(),
            language: "en".to_string(),
        });
        app.toc = vec![TocChapter {
            title: "Old Chapter".to_string(),
            start_page: 1,
            depth: 0,
        }];
        app.file_name = Some("old.epub".to_string());
        app.title_buffer = "Old Override".to_string();
        app.completed_quality = Some(Quality::OneBit);
        app.book_open = true;

        app.start_open_run(PathBuf::from("tests/fixtures/does-not-exist.epub"));
        // Still in flight: the old book must remain fully displayed.
        assert_eq!(app.pages, vec![b"XTG\0old".to_vec()], "pages survive until outcome");
        assert_eq!(
            app.metadata.as_ref().unwrap().title,
            "Old Title",
            "metadata survives until outcome"
        );
        assert_eq!(app.file_name.as_deref(), Some("old.epub"));
        assert_eq!(app.title_buffer, "Old Override");

        // Let the failed open finish: display clears to match the
        // worker (which discarded its snapshot), export refused.
        let deadline = std::time::Instant::now() + Duration::from_secs(30);
        while app.in_flight_runs > 0 && std::time::Instant::now() < deadline {
            app.handle_events();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(app.in_flight_runs, 0);
        assert!(app.pages.is_empty(), "failed open clears display at Done");
        assert!(app.metadata.is_none());
        assert_eq!(app.file_name, None);
        assert!(!app.book_open);
        assert!(!app.can_export());
    }

    #[test]
    fn page_jump_submit_reports_invalid_input() {
        // Invalid jump text must produce visible feedback instead
        // of being silently cleared.
        let mut app = App::new();
        app.pages = vec![Vec::new(); 10];
        app.current_page = 0;
        app.page_input = "abc".to_string();
        app.submit_page_jump(10);
        assert_eq!(app.current_page, 0, "invalid jump must not move");
        let error = app.error.clone().expect("invalid jump must surface an error");
        assert!(error.contains("abc"), "error names the bad input: {error}");
        assert!(app.page_input.is_empty(), "input clears after submit");

        app.error = None;
        app.page_input = "3".to_string();
        app.submit_page_jump(10);
        assert_eq!(app.current_page, 2, "valid jump is 1-based");
        assert!(app.error.is_none());
    }

    #[test]
    fn reset_settings_maximizes_window_instead_of_resizing_to_default() {
        // Regression: Reset used to send ViewportCommand::InnerSize
        // (default windowed size), which un-maximizes the window.
        // The app policy is always-maximized (startup
        // `.with_maximized(true)`), so Reset must send
        // Maximized(true) and no InnerSize.
        let mut app = App::new();
        app.settings.typography.font_face = "Literata".to_string();
        app.compress = true;
        let ctx = egui::Context::default();
        let output = ctx.run(Default::default(), |ctx| {
            app.reset_settings(ctx);
        });
        let commands: Vec<&egui::ViewportCommand> = output
            .viewport_output
            .values()
            .flat_map(|o| o.commands.iter())
            .collect();
        assert!(
            commands
                .iter()
                .any(|c| matches!(c, egui::ViewportCommand::Maximized(true))),
            "Reset must maximize the window: {commands:?}"
        );
        assert!(
            !commands
                .iter()
                .any(|c| matches!(c, egui::ViewportCommand::InnerSize(_))),
            "Reset must not send an InnerSize (it un-maximizes): {commands:?}"
        );
        // The settings themselves still reset to defaults.
        assert_eq!(app.settings.typography.font_face, "");
        assert_eq!(app.compress, Settings::default().compress);
    }

    #[test]
    fn apply_is_counted_even_with_no_book_open() {
        // Regression (critical pairing leak): the app must count
        // EVERY Apply it sends. Gating the count on
        // `book_open || converting` diverges from the worker's
        // engine state: during a failing Open the Apply was counted
        // but got no Done (leak), and with no book open it was not
        // counted but could still run (premature release).
        let mut app = App::new();
        // Let any startup handshake settle so counts start at zero.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while app.in_flight_runs > 0 && std::time::Instant::now() < deadline {
            app.handle_events();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(app.in_flight_runs, 0, "startup must settle to zero runs");
        assert!(!app.book_open);
        assert!(!app.converting);

        app.dirty_since = Some(std::time::Instant::now() - DEBOUNCE * 2);
        app.maybe_send_apply();
        assert_eq!(app.in_flight_runs, 1, "every Apply send must be counted");
        assert!(app.converting);

        // The worker answers a no-engine Apply with a bare Done,
        // which must release the count (no leak).
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while app.in_flight_runs > 0 && std::time::Instant::now() < deadline {
            app.handle_events();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(app.in_flight_runs, 0, "Apply's Done must release the run");
        assert!(!app.converting);
    }

    #[test]
    fn staged_toc_and_metadata_commit_only_on_successful_done() {
        // Regression (final review M4): Opened's metadata/TOC are
        // staged and committed with the pages on successful Done;
        // a cancelled/failed rerun keeps the previous metadata/TOC.
        let meta = |title: &str| BookMetadata {
            title: title.to_string(),
            author: "A".to_string(),
            language: "en".to_string(),
        };
        let chapter = |title: &str| TocChapter {
            title: title.to_string(),
            start_page: 1,
            depth: 0,
        };
        let mut app = App::new();
        app.metadata = Some(meta("Old"));
        app.toc = vec![chapter("Old contents")];
        app.pages = vec![b"XTG\0old".to_vec()];
        app.completed_quality = Some(Quality::OneBit);

        // Successful rerun: staged set commits together.
        app.pending_metadata = Some(meta("New"));
        app.pending_toc = vec![chapter("New contents")];
        app.pending_pages = vec![b"XTG\0new".to_vec()];
        app.pending_page_count = 1;
        app.note_run_started();
        app.handle_done();
        assert_eq!(app.metadata.as_ref().unwrap().title, "New");
        assert_eq!(app.toc[0].title, "New contents");
        assert_eq!(app.pages, vec![b"XTG\0new".to_vec()]);
        assert!(app.pending_metadata.is_none() && app.pending_toc.is_empty());

        // Cancelled rerun (incomplete staged pages): previous
        // metadata/TOC/pages all remain displayed.
        app.pending_metadata = Some(meta("Newer"));
        app.pending_toc = vec![chapter("Newer contents")];
        app.pending_pages = vec![Vec::new()];
        app.pending_page_count = 1;
        app.note_run_started();
        app.handle_done();
        assert_eq!(app.metadata.as_ref().unwrap().title, "New");
        assert_eq!(app.toc[0].title, "New contents");
        assert_eq!(app.pages, vec![b"XTG\0new".to_vec()]);
        assert!(app.pending_metadata.is_none() && app.pending_toc.is_empty());
    }

    #[test]
    fn bundled_font_faces_resolve_and_differ_from_default() {
        // Every bundled family in FONTS must actually resolve in
        // crengine (its render differs from both the Default render
        // and an unknown-face fallback render). This is what pins
        // the Merriweather face name ("Merriweather" vs the legacy
        // "Merriweather Light" in its name table).
        use crate::assets::Assets;
        use crate::engine::{Engine, Typography};
        let assets = Assets::prepare().unwrap();
        let mut e = Engine::open(std::path::Path::new("tests/fixtures/mini.epub"), &assets)
            .unwrap();
        e.set_device(Device::X4);
        let render = |e: &mut Engine, face: &str| -> Vec<u8> {
            let mut t = Typography::default();
            t.font_face = face.to_string();
            e.set_typography(&t);
            e.paginate().unwrap();
            e.render_page(0).unwrap().unwrap().to_vec()
        };
        let default = render(&mut e, "");
        // An unknown face falls back to exactly the Default render
        // (verified empirically), so equality with `bogus` is the
        // "did not resolve" signal for each bundled family.
        let bogus = render(&mut e, "No Such Font XYZ");
        for (display, value) in FONTS.iter().skip(1) {
            let r = render(&mut e, value);
            assert_ne!(r, default, "{display} ({value}) must differ from Default");
            assert_ne!(
                r, bogus,
                "{display} ({value}) must resolve, not fall back like an unknown face"
            );
        }
        // Returning to Default after the tour reproduces it exactly.
        assert_eq!(render(&mut e, ""), default);
    }

    #[test]
    fn epub_from_drop_picks_first_epub() {
        let p = |s: &str| PathBuf::from(s);
        // First .epub wins, whenever it appears in the drop set.
        assert_eq!(
            epub_from_drop(&[p("a.txt"), p("b.epub"), p("c.epub")]),
            Some(p("b.epub"))
        );
        assert_eq!(epub_from_drop(&[p("only.epub")]), Some(p("only.epub")));
        // Extension matching is case-insensitive.
        assert_eq!(epub_from_drop(&[p("BOOK.EPUB")]), Some(p("BOOK.EPUB")));
        assert_eq!(epub_from_drop(&[p("Book.Epub")]), Some(p("Book.Epub")));
        // Non-EPUB drops and empty sets open nothing.
        assert_eq!(epub_from_drop(&[p("a.txt"), p("b.pdf")]), None);
        assert_eq!(epub_from_drop(&[]), None);
        assert_eq!(epub_from_drop(&[p("noext"), p("x.epub.bak")]), None);
    }

    #[test]
    fn elide_filename_truncates_long_names() {
        // Short names and exact-limit names pass through unchanged.
        assert_eq!(elide_filename("short.epub", 30), "short.epub");
        let exact = "a".repeat(30);
        assert_eq!(elide_filename(&exact, 30), exact);
        // Long Z-Library-style names elide to max_chars incl. ellipsis.
        let long = "The Capitalist Manifesto Why the Global Free Market (x).epub";
        let out = elide_filename(long, 30);
        assert_eq!(out.chars().count(), 30);
        assert!(out.ends_with('…'));
        assert!(long.starts_with(out.trim_end_matches('…')));
        // Multi-byte chars are never split.
        let uni = "é".repeat(40);
        let out = elide_filename(&uni, 30);
        assert_eq!(out.chars().count(), 30);
        assert!(out.ends_with('…'));
    }

    #[test]
    fn epubs_from_drop_keeps_all_epubs_in_order() {
        let p = |s: &str| PathBuf::from(s);
        assert_eq!(
            epubs_from_drop(&[p("a.txt"), p("b.epub"), p("C.EPUB"), p("d.pdf"), p("e.epub")]),
            vec![p("b.epub"), p("C.EPUB"), p("e.epub")]
        );
        assert!(epubs_from_drop(&[]).is_empty());
        assert!(epubs_from_drop(&[p("a.txt"), p("x.epub.bak")]).is_empty());
    }

    #[test]
    fn add_files_dedup_appends_only_new_paths() {
        let p = |s: &str| PathBuf::from(s);
        let mut list = vec![p("a.epub")];
        let added = add_files_dedup(&mut list, &[p("a.epub"), p("b.epub"), p("b.epub"), p("c.epub")]);
        assert_eq!(added, vec![p("b.epub"), p("c.epub")]);
        assert_eq!(list, vec![p("a.epub"), p("b.epub"), p("c.epub")]);
        let added = add_files_dedup(&mut list, &[p("c.epub")]);
        assert!(added.is_empty());
        assert_eq!(list.len(), 3);
    }

    #[test]
    fn remove_file_at_fixes_current_index() {
        let p = |s: &str| PathBuf::from(s);
        // Remove before current: index shifts, no reopen needed.
        let mut list = vec![p("a"), p("b"), p("c")];
        let mut cur = Some(2);
        assert_eq!(remove_file_at(&mut list, &mut cur, 0), None);
        assert_eq!(cur, Some(1));
        // Remove after current: unchanged.
        cur = Some(0);
        assert_eq!(remove_file_at(&mut list, &mut cur, 1), None);
        assert_eq!(cur, Some(0));
        // Remove current (middle): next slides in and must be opened.
        let mut list = vec![p("a"), p("b"), p("c")];
        let mut cur = Some(1);
        assert_eq!(remove_file_at(&mut list, &mut cur, 1), Some(p("c")));
        assert_eq!(cur, Some(1));
        assert_eq!(list, vec![p("a"), p("c")]);
        // Remove current (last): previous becomes current, must open.
        let mut cur = Some(1);
        assert_eq!(remove_file_at(&mut list, &mut cur, 1), Some(p("a")));
        assert_eq!(cur, Some(0));
        // Remove the sole file: current becomes None, nothing to open
        // (caller clears display + worker book).
        assert_eq!(remove_file_at(&mut list, &mut cur, 0), None);
        assert_eq!(cur, None);
        assert!(list.is_empty());
        // No current: removal still works, current stays None.
        let mut list = vec![p("a")];
        let mut cur: Option<usize> = None;
        assert_eq!(remove_file_at(&mut list, &mut cur, 0), None);
        assert_eq!(cur, None);
        assert!(list.is_empty());
        // Out-of-range removal is a safe no-op.
        let mut list = vec![p("a")];
        assert_eq!(remove_file_at(&mut list, &mut cur, 9), None);
        assert_eq!(list, vec![p("a")]);
    }

    #[test]
    fn app_add_files_opens_first_when_none_and_appends_without_switching() {
        let mut app = App::new();
        let mini = PathBuf::from("tests/fixtures/mini.epub");
        app.add_files(&[mini.clone()]);
        assert_eq!(app.loaded_files, vec![mini.clone()]);
        assert_eq!(app.current_file, Some(0));
        assert_eq!(app.in_flight_runs, 1, "first file must open");
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while app.in_flight_runs > 0 && std::time::Instant::now() < deadline {
            app.handle_events();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!app.pages.is_empty());
        // Appending while a book is current does NOT switch or reopen.
        let other = PathBuf::from("tests/fixtures/other.epub");
        app.add_files(&[other.clone(), mini.clone()]);
        assert_eq!(app.loaded_files, vec![mini, other]);
        assert_eq!(app.current_file, Some(0));
        assert_eq!(app.in_flight_runs, 0, "append must not start a run");
    }

    #[test]
    fn add_files_while_busy_does_not_mark_current_without_opening() {
        // Regression (busy-drop dead end): dropping files while a
        // run/batch is in flight must not mark the first file
        // current without opening it — the row then looks selected
        // but clicking it is a no-op (already "current").
        let mut app = App::new();
        let mini = PathBuf::from("tests/fixtures/mini.epub");
        app.note_run_started(); // simulate an in-flight run/batch
        assert!(!app.can_open());
        app.add_files(&[mini.clone()]);
        assert_eq!(app.loaded_files, vec![mini.clone()]);
        assert_eq!(
            app.current_file, None,
            "must not mark current unless actually opening the file"
        );
        assert_eq!(app.in_flight_runs, 1, "busy add must not start a new run");

        // Recovery: once idle, switching to the row opens it.
        app.note_run_done();
        app.switch_to_file(0);
        assert_eq!(app.current_file, Some(0));
        assert_eq!(app.in_flight_runs, 1, "switch after busy must start the open");
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while app.in_flight_runs > 0 && std::time::Instant::now() < deadline {
            app.handle_events();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!app.pages.is_empty());
    }

    #[test]
    fn export_all_gating_rules() {
        let mut app = App::new();
        assert!(!app.can_export_all(), "no files loaded -> refused");
        app.loaded_files.push(PathBuf::from("tests/fixtures/mini.epub"));
        assert!(app.can_export_all());
        app.note_run_started();
        assert!(!app.can_export_all(), "refused while a run is in flight");
        app.note_run_done();
        assert!(app.can_export_all());
        app.exporting = true;
        assert!(!app.can_export_all(), "refused while single export in flight");
        app.exporting = false;
        app.exporting_all = true;
        assert!(!app.can_export_all(), "refused while a batch is in flight");
        assert!(!app.can_open(), "open/switch refused during batch");
        app.pages = vec![b"XTG\0p".to_vec()];
        app.completed_quality = Some(Quality::OneBit);
        assert!(!app.can_export(), "single export refused during batch");
        app.exporting_all = false;
        assert!(app.can_export_all() && app.can_open() && app.can_export());
    }

    #[test]
    fn export_all_status_formatting() {
        assert_eq!(
            export_all_status(std::path::Path::new("books.zip"), 2, &[]),
            "Saved books.zip (2 book(s))"
        );
        assert_eq!(
            export_all_status(std::path::Path::new("books.zip"), 2, &["bad.epub: boom".to_string()]),
            "Saved books.zip (2 book(s), 1 failed: bad.epub: boom)"
        );
    }

    #[test]
    fn export_all_finished_event_clears_batch_state_and_sets_status() {
        let mut app = App::new();
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("books.zip");
        app.exporting_all = true;
        app.worker.send(Command::ExportAll {
            files: vec![
                PathBuf::from("tests/fixtures/mini.epub"),
                PathBuf::from("tests/fixtures/mini.epub"),
            ],
            zip_path: zip_path.clone(),
            compress: false,
            settings: ConvertSettings::default(),
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(120);
        while app.exporting_all && std::time::Instant::now() < deadline {
            app.handle_events();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!app.exporting_all, "finished event must clear batch state");
        assert!(app.batch_progress.is_none());
        assert!(zip_path.exists());
        let status = app.status.clone().expect("status must be set");
        assert!(status.contains("(2 book(s))"), "status: {status}");
        assert!(status.contains("books.zip"), "status: {status}");
    }

    #[test]
    fn toc_indent_grows_with_depth() {
        assert_eq!(toc_indent(0), 12.0);
        assert_eq!(toc_indent(1), 27.0);
        assert_eq!(toc_indent(2), 42.0);
        assert_eq!(toc_indent(3), 57.0);
    }

    #[test]
    fn page_jump_parsing_clamps_and_rejects() {
        // Final review M5: 1-based input → 0-based index, clamped.
        assert_eq!(parse_page_jump("1", 10), Some(0));
        assert_eq!(parse_page_jump("10", 10), Some(9));
        assert_eq!(parse_page_jump("999", 10), Some(9));
        assert_eq!(parse_page_jump(" 3 ", 10), Some(2));
        assert_eq!(parse_page_jump("0", 10), None);
        assert_eq!(parse_page_jump("abc", 10), None);
        assert_eq!(parse_page_jump("", 10), None);
        assert_eq!(parse_page_jump("3", 0), None);
    }

    #[test]
    fn font_only_apply_updates_preview_after_done() {
        // Motive test for the Martian report ("changing the font
        // feels like the font remains the same"): a font-only Apply
        // through the REAL worker must replace the displayed pages
        // (count and/or bytes) once its run's Done commits, and the
        // preview texture guard must then re-upload.
        let mut app = App::new();
        app.start_open_run(PathBuf::from("tests/fixtures/mini.epub"));
        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while app.in_flight_runs > 0 && std::time::Instant::now() < deadline {
            app.handle_events();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(app.in_flight_runs, 0, "initial open must finish");
        assert!(!app.pages.is_empty(), "initial open must commit pages");
        let before_pages = app.pages.clone();
        let before_count = app.display_page_count();
        let before_version = app.pages_version;
        app.current_page = 0;

        // Font-only change, exactly as the combo does it.
        app.settings.typography.font_face = "Literata".to_string();
        app.mark_dirty();
        // Expire the 300ms debounce so maybe_send_apply fires now.
        app.dirty_since =
            Some(std::time::Instant::now() - Duration::from_millis(301));
        app.maybe_send_apply();
        assert_eq!(app.in_flight_runs, 1, "font Apply must start a run");

        let deadline = std::time::Instant::now() + Duration::from_secs(60);
        while app.in_flight_runs > 0 && std::time::Instant::now() < deadline {
            app.handle_events();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(app.in_flight_runs, 0, "font Apply must finish");
        assert!(
            app.pages_version > before_version,
            "committing the font rerun must bump pages_version"
        );
        assert_eq!(
            app.display_page_count(),
            app.pages.len(),
            "display count must follow the committed set"
        );
        assert_ne!(
            app.pages, before_pages,
            "font-only Apply must replace the displayed page bytes"
        );
        // (Count may or may not change on this tiny fixture, so bytes
        // are the decisive signal; on The Martian the count also
        // changes — see the env-gated test below.)
        let _ = before_count;
    }

    #[test]
    fn rerun_preview_live_swaps_current_page_and_reverts_on_cancel() {
        // Regression for "changing the font feels like the font
        // remains the same": during a rerun the preview must show the
        // pending current page as soon as it renders (display-only),
        // fall back to the committed page while it has not, never
        // mutate the committed set, and revert (with a version bump
        // so the texture re-uploads) when the rerun is discarded.
        let mut app = App::new();
        app.pages = vec![b"old0".to_vec(), b"old1".to_vec()];
        app.completed_quality = Some(Quality::OneBit);
        app.current_page = 0;
        app.pending_page_count = 2;
        app.pending_pages = vec![Vec::new(), Vec::new()];
        assert_eq!(
            app.preview_page_bytes(),
            Some(b"old0".as_slice()),
            "empty pending slot must fall back to the committed page"
        );
        app.pending_pages[0] = b"new0".to_vec();
        assert_eq!(
            app.preview_page_bytes(),
            Some(b"new0".as_slice()),
            "rendered pending current page must live-swap into the preview"
        );
        assert_eq!(
            app.pages,
            vec![b"old0".to_vec(), b"old1".to_vec()],
            "live swap must not mutate the committed/exportable set"
        );

        // Discarded rerun (page 1 never rendered): preview reverts.
        app.note_run_started();
        let version_before = app.pages_version;
        app.handle_done();
        assert!(app.pending_pages.is_empty() && app.pending_page_count == 0);
        assert_eq!(app.preview_page_bytes(), Some(b"old0".as_slice()));
        assert_eq!(app.pages, vec![b"old0".to_vec(), b"old1".to_vec()]);
        assert!(
            app.pages_version > version_before,
            "revert must bump pages_version so the texture guard re-uploads"
        );
    }

    #[test]
    fn font_only_apply_on_real_book_updates_preview_after_done() {
        // Env-gated (XTC_TEST_FONT_EPUB=<path>): the reporter's book
        // through the REAL App+Worker. Font-only Apply after a
        // completed open must (a) live-swap the current page to the
        // new font while the rerun is still in flight and (b) replace
        // displayed pages/count on Done; timings are printed (the
        // pre-fix stale-preview window was the whole rerun).
        let Ok(epub) = std::env::var("XTC_TEST_FONT_EPUB") else {
            return;
        };
        let mut app = App::new();
        let t0 = std::time::Instant::now();
        app.start_open_run(PathBuf::from(&epub));
        let deadline = std::time::Instant::now() + Duration::from_secs(300);
        while app.in_flight_runs > 0 && std::time::Instant::now() < deadline {
            app.handle_events();
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(app.in_flight_runs, 0, "Martian open must finish");
        app.current_page = 2;
        let before_pages = app.pages.clone();
        let before_count = app.display_page_count();
        eprintln!(
            "APPFONT open secs={:.2} pages={} count={}",
            t0.elapsed().as_secs_f64(),
            app.pages.len(),
            before_count
        );
        app.settings.typography.font_face = "Literata".to_string();
        app.mark_dirty();
        app.dirty_since = Some(std::time::Instant::now() - Duration::from_millis(301));
        let t1 = std::time::Instant::now();
        app.maybe_send_apply();
        assert_eq!(app.in_flight_runs, 1);
        let mut saw_done = false;
        let mut live_swap_secs: Option<f64> = None;
        while app.in_flight_runs > 0 && t1.elapsed() < Duration::from_secs(300) {
            app.handle_events();
            if app.in_flight_runs == 0 {
                saw_done = true;
            } else if live_swap_secs.is_none() {
                // Still rendering: has the current page (index 2)
                // live-swapped to its new-settings pending copy?
                if let Some(b) = app.preview_page_bytes() {
                    if b != before_pages[2].as_slice() {
                        live_swap_secs = Some(t1.elapsed().as_secs_f64());
                    }
                }
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        eprintln!(
            "APPFONT apply secs={:.2} done={saw_done} live_swap_secs={live_swap_secs:?} pages={} count={} bytes_changed={}",
            t1.elapsed().as_secs_f64(),
            app.pages.len(),
            app.display_page_count(),
            app.pages != before_pages
        );
        assert_eq!(app.in_flight_runs, 0, "font Apply must finish");
        assert!(
            live_swap_secs.is_some(),
            "current page must live-swap to the new font BEFORE the rerun's Done \
             (pre-fix it showed the old-font page for the whole ~9.5s rerun)"
        );
        assert_ne!(app.pages, before_pages, "displayed bytes must change");
        assert_ne!(
            app.display_page_count(),
            before_count,
            "displayed page count must change on the real book"
        );
    }

    #[test]
    fn failed_preview_decode_is_not_retried_until_version_changes() {
        // Regression (final review M7): a decode failure records
        // (page, version) and is not retried every frame; a pages
        // version bump re-enables decoding.
        let mut app = App::new();
        app.pages = vec![b"not an xtg page".to_vec()];
        app.current_page = 0;
        app.pages_version = 7;
        let ctx = egui::Context::default();

        app.ensure_preview_texture(&ctx);
        assert!(
            app.error
                .as_deref()
                .is_some_and(|e| e.contains("preview decode failed")),
            "first failure must show the banner: {:?}",
            app.error
        );
        assert!(app.preview_texture.is_none());
        assert_eq!(app.failed_texture, Some((0, 7)));

        // Even with (hypothetically) valid bytes now in the slot, the
        // same (page, version) must not be retried.
        app.error = None;
        app.pages[0] = xtc_core::encode::encode_xtg(2, 2, &[0, 255, 255, 0]);
        app.ensure_preview_texture(&ctx);
        assert!(
            app.preview_texture.is_none(),
            "failed (page, version) must not retry"
        );
        assert!(app.error.is_none());

        // A new pages version (a run committed) retries and succeeds.
        app.pages_version += 1;
        app.ensure_preview_texture(&ctx);
        assert!(app.preview_texture.is_some());
    }
}
