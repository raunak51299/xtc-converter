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
//!   displayed (complete) page set when the run finishes successfully,
//!   mirroring the worker's exportable snapshot: a cancelled or failed
//!   rerun keeps the previous complete book on screen and exportable.
//!   (On the very first open there is no complete set yet, so the
//!   staged pages are previewed progressively as they stream in.)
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

use crate::engine::{BookMetadata, Device};
use crate::preview::page_bytes_to_color_image;
use crate::settings::Settings;
use crate::worker::{Command, ConvertSettings, Event, Quality, TocChapter, WorkerHandle};
use eframe::egui;
use std::time::{Duration, Instant};

/// How long settings must be stable before a rerun is sent.
const DEBOUNCE: Duration = Duration::from_millis(300);

/// Font choices shown in the settings panel: (display, family name).
const FONTS: [(&str, &str); 3] = [
    ("Literata", "Literata"),
    ("EB Garamond", "EB Garamond"),
    ("Crimson Pro", "Crimson Pro"),
];

/// Alignment choices: (display, engine value; see `engine::Typography`).
const ALIGNMENTS: [(&str, u8); 4] = [("Left", 0), ("Center", 1), ("Right", 2), ("Justify", 3)];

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
    hyphenation: bool,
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
}

impl App {
    pub fn new() -> Self {
        // Load persisted settings and apply them to the initial
        // panel state. The worker keeps its own stored settings, so
        // also seed it with an `Apply` (with no book open that only
        // stores them): otherwise a later `Open` would convert with
        // the worker defaults while the panel shows the loaded ones.
        let persisted = Settings::load();
        let mut settings = persisted.to_convert_settings();
        if persisted.hyphenation {
            // No book metadata yet to pick a language from; the
            // panel-driven `Apply`s use the book's language.
            settings.typography.hyph_language = Some("en".to_string());
        }
        let window_size = [persisted.window_width, persisted.window_height];
        let worker = WorkerHandle::spawn();
        // Seed-only Apply (no book open: the worker stores it and
        // emits no events, hence no `Done`), so it is deliberately
        // NOT counted in `in_flight_runs`.
        worker.send(Command::Apply(settings.clone()));
        App {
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
            hyphenation: persisted.hyphenation,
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
        }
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
        self.in_flight_runs == 0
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
            && self.in_flight_runs == 0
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
            line_spacing_pct: self.settings.typography.line_spacing_pct,
            margin: self.settings.typography.margin,
            alignment: self.settings.typography.alignment,
            hyphenation: self.hyphenation,
            dither: self.settings.dither,
            dither_strength: self.settings.dither_strength,
            compress: self.compress,
            window_width: self.window_size[0],
            window_height: self.window_size[1],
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
        self.persist_dirty_since = None;
        let snapshot = self.settings_snapshot();
        if snapshot != self.persisted {
            snapshot.save();
            self.persisted = snapshot;
        }
    }

    /// Restore all persisted settings to their defaults: panel
    /// state, the tracked window size (via a viewport command), a
    /// debounced rerun if a book is open, and a debounced save.
    fn reset_settings(&mut self, ctx: &egui::Context) {
        let defaults = Settings::default();
        self.settings = defaults.to_convert_settings();
        self.hyphenation = defaults.hyphenation;
        self.compress = defaults.compress;
        self.window_size = [defaults.window_width, defaults.window_height];
        ctx.send_viewport_cmd(egui::ViewportCommand::InnerSize(egui::Vec2::new(
            defaults.window_width,
            defaults.window_height,
        )));
        self.mark_dirty();
    }

    /// Settings as sent to the worker: the panel state plus the
    /// title/author buffers and hyphenation derived from the book.
    fn build_settings(&self) -> ConvertSettings {
        let mut settings = self.settings.clone();
        settings.title_override = nonempty(self.title_buffer.clone());
        settings.author_override = nonempty(self.author_buffer.clone());
        settings.typography.hyph_language = if self.hyphenation {
            self.book_language()
        } else {
            None
        };
        settings
    }

    fn book_language(&self) -> Option<String> {
        let lang = self
            .metadata
            .as_ref()
            .map(|m| m.language.as_str())
            .unwrap_or("");
        hyph_language_for(lang)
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
                    if self.pages.is_empty() && index == self.current_page {
                        // First open: the displayed (staged) page just
                        // arrived; force a texture re-upload.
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
                    if self.exporting {
                        // Terminal export failure (no `Done` follows):
                        // show it and stay usable.
                        self.exporting = false;
                        self.export_phase = None;
                    } else {
                        self.run_error = true;
                    }
                    self.error = Some(message);
                }
                Event::Done => self.handle_done(),
            }
        }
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

    fn open_book_dialog(&mut self) {
        if !self.can_open() {
            return;
        }
        let picked = rfd::FileDialog::new()
            .add_filter("EPUB book", &["epub"])
            .pick_file();
        let Some(path) = picked else { return };
        self.start_open_run(path);
    }

    /// Begin an `Open` run for `path` (the send site counted by
    /// final review I1a): resets to a fresh book and records one
    /// in-flight run, paired with its terminal `Done`.
    fn start_open_run(&mut self, path: std::path::PathBuf) {
        self.file_name = Some(
            path.file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string()),
        );
        // A new book starts at page 1 (unlike Apply `Opened` refreshes).
        self.pages.clear();
        self.pending_pages.clear();
        self.pending_page_count = 0;
        self.page_count = 0;
        self.toc.clear();
        self.metadata = None;
        self.pending_toc.clear();
        self.pending_metadata = None;
        self.title_buffer.clear();
        self.author_buffer.clear();
        self.current_page = 0;
        self.progress = None;
        self.error = None;
        self.status = None;
        self.run_error = false;
        self.book_open = false;
        self.completed_quality = None;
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

    /// Send the debounced `Apply` once settings have been stable for
    /// [`DEBOUNCE`]. With no book open the worker only stores the
    /// settings (no events), which is exactly what we want: a later
    /// `Open` then runs with the settings shown in the panel.
    fn maybe_send_apply(&mut self) {
        let Some(since) = self.dirty_since else {
            return;
        };
        if since.elapsed() < DEBOUNCE {
            return;
        }
        self.dirty_since = None;
        let settings = self.build_settings();
        self.error = None;
        // Count the run only when the worker will actually run one
        // (a book is open or a run is already in flight); a seed-only
        // Apply with no book open emits no `Done` to pair with.
        if self.book_open || self.converting {
            self.note_run_started();
        }
        self.worker.send(Command::Apply(settings));
    }

    /// Decode and upload the current page's texture when it changed.
    /// The page bytes are the exact encoded XTG/XTH bytes from the
    /// worker; `load_texture` with `TextureOptions::NEAREST` gives
    /// nearest-neighbour preview scaling.
    fn ensure_preview_texture(&mut self, ctx: &egui::Context) {
        let Some(bytes) = self.display_pages().get(self.current_page) else {
            self.preview_texture = None;
            self.texture_page = None;
            return;
        };
        if bytes.is_empty() {
            // Staged slot not rendered yet (first open still streaming).
            self.preview_texture = None;
            self.texture_page = None;
            return;
        }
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
                        texture.set(image, egui::TextureOptions::NEAREST);
                    }
                } else {
                    self.preview_texture = Some(ctx.load_texture(
                        "page-preview",
                        image,
                        egui::TextureOptions::NEAREST,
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
                if ui
                    .add_enabled(self.can_open(), egui::Button::new("Open EPUB…"))
                    .clicked()
                {
                    self.open_book_dialog();
                }
                let name = self
                    .file_name
                    .clone()
                    .unwrap_or_else(|| "No file opened".to_string());
                ui.label(name);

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
                if ui
                    .add_enabled(self.can_export(), egui::Button::new("Export…"))
                    .clicked()
                {
                    self.export_dialog();
                }
                if self.exporting {
                    ui.label("Exporting…");
                }
            });

            if let Some(error) = self.error.clone() {
                ui.horizontal(|ui| {
                    ui.colored_label(egui::Color32::RED, error);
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
            .show(ctx, |ui| {
                egui::ScrollArea::vertical().show(ui, |ui| {
                    ui.heading("Settings");
                    ui.separator();

                    // Font family.
                    let before = self.settings.typography.font_face.clone();
                    let shown = FONTS
                        .iter()
                        .find(|(_, v)| *v == before)
                        .map(|(d, _)| *d)
                        .unwrap_or("Custom");
                    egui::ComboBox::from_label("Font")
                        .selected_text(shown)
                        .show_ui(ui, |ui| {
                            for (display, value) in FONTS {
                                ui.selectable_value(
                                    &mut self.settings.typography.font_face,
                                    value.to_string(),
                                    display,
                                );
                            }
                        });
                    if self.settings.typography.font_face != before {
                        self.mark_dirty();
                    }

                    // Font size 14..40.
                    let mut size = f32::from(self.settings.typography.font_size);
                    if ui
                        .add(egui::Slider::new(&mut size, 14.0..=40.0).text("Font size"))
                        .changed()
                    {
                        self.settings.typography.font_size = size.round() as u16;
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

                    // Margin 0..40.
                    let mut margin = f32::from(self.settings.typography.margin);
                    if ui
                        .add(egui::Slider::new(&mut margin, 0.0..=40.0).text("Margin"))
                        .changed()
                    {
                        self.settings.typography.margin = margin.round() as u16;
                        self.mark_dirty();
                    }

                    // Alignment.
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

                    // Hyphenation.
                    if ui.checkbox(&mut self.hyphenation, "Hyphenation").changed() {
                        self.mark_dirty();
                    }

                    ui.separator();

                    // Dithering + strength 0..100 %. Honest label
                    // (final review M3): image rects are not reported
                    // by the FFI yet, so the worker's fallback dithers
                    // the WHOLE page, text included — not just images.
                    if ui
                        .checkbox(
                            &mut self.settings.dither,
                            "Dither images (whole page until rects land)",
                        )
                        .changed()
                    {
                        self.mark_dirty();
                    }
                    let mut strength = self.settings.dither_strength * 100.0;
                    if ui
                        .add_enabled(
                            self.settings.dither,
                            egui::Slider::new(&mut strength, 0.0..=100.0)
                                .text("Dither strength")
                                .suffix("%"),
                        )
                        .changed()
                    {
                        self.settings.dither_strength = (strength / 100.0).clamp(0.0, 1.0);
                        self.mark_dirty();
                    }

                    ui.separator();

                    // Export-only options (no rerun needed): handled at
                    // export time, so they deliberately do not mark dirty
                    // (but they are persisted like everything else).
                    if ui.checkbox(&mut self.compress, "Compress (XTCZ)").changed() {
                        self.mark_persist_dirty();
                    }

                    if ui.button("Reset settings").clicked() {
                        self.reset_settings(ui.ctx());
                    }

                    if let Some(meta) = &self.metadata {
                        ui.label(format!("Book: {} — {}", meta.title, meta.author))
                            .on_hover_text("Metadata read from the EPUB");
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
                        let toc: Vec<(String, usize)> = self
                            .toc
                            .iter()
                            .map(|c| (c.title.clone(), c.start_page as usize))
                            .collect();
                        let mut jump_to: Option<usize> = None;
                        egui::ScrollArea::vertical()
                            .max_height(160.0)
                            .id_salt("toc")
                            .show(ui, |ui| {
                                for (title, start_page) in &toc {
                                    // TOC start pages are 1-based.
                                    let label = format!("{} (p. {})", title, start_page);
                                    if ui.selectable_label(false, label).clicked()
                                        && *start_page > 0
                                        && *start_page <= count.max(1)
                                    {
                                        jump_to = Some(start_page - 1);
                                    }
                                }
                            });
                        if let Some(page) = jump_to {
                            self.goto_page(page);
                        }
                    }
                });
            });
    }

    fn bottom_bar(&mut self, ctx: &egui::Context) {
        egui::TopBottomPanel::bottom("bottom_bar").show(ctx, |ui| {
            ui.horizontal(|ui| {
                let count = self.display_page_count();
                let has_pages = count > 0;

                if ui
                    .add_enabled(
                        has_pages && self.current_page > 0,
                        egui::Button::new("◀ Prev"),
                    )
                    .clicked()
                {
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
                    if let Some(page) = parse_page_jump(&self.page_input, count) {
                        self.goto_page(page);
                    }
                    self.page_input.clear();
                }

                if ui
                    .add_enabled(
                        has_pages && self.current_page + 1 < count,
                        egui::Button::new("Next ▶"),
                    )
                    .clicked()
                {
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
                            .animate(true)
                            .desired_width(180.0),
                    );
                    if ui.button("Cancel").clicked() {
                        // Targets the most recently sent run (worker
                        // generation semantics); its `Done` will clear
                        // the converting state and discard staged pages.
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
                            .animate(true)
                            .desired_width(180.0),
                    );
                } else if let Some(status) = &self.status {
                    ui.label(status.clone());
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
        self.handle_events();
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

/// Hyphenation language for a book metadata language tag (final
/// review M6): match on the *primary subtag* (before `-`/`_`,
/// case-insensitive), so regional tags like `de-DE`/`en_US` resolve
/// like their base languages. An unsupported primary subtag yields
/// `None` — hyphenation off — rather than silently hyphenating with
/// the wrong language's patterns.
fn hyph_language_for(book_language: &str) -> Option<String> {
    let primary = book_language
        .trim()
        .to_ascii_lowercase()
        .split(['-', '_'])
        .next()
        .unwrap_or("")
        .to_string();
    match primary.as_str() {
        "en" | "de" | "fr" | "es" => Some(primary),
        _ => None,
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
        app.settings.typography.line_spacing_pct = 140;
        app.settings.typography.margin = 20;
        app.settings.typography.alignment = 0;
        app.hyphenation = true;
        app.settings.dither = true;
        app.settings.dither_strength = 0.25;
        app.compress = true;
        app.window_size = [900.0, 640.0];

        let s = app.settings_snapshot();
        assert_eq!(s.device, "X3");
        assert_eq!(s.quality, "two_bit");
        assert_eq!(s.font_face, "Crimson Pro");
        assert_eq!(s.font_size, 24);
        assert_eq!(s.line_spacing_pct, 140);
        assert_eq!(s.margin, 20);
        assert_eq!(s.alignment, 0);
        assert!(s.hyphenation);
        assert!(s.dither);
        assert_eq!(s.dither_strength, 0.25);
        assert!(s.compress);
        assert_eq!(s.window_width, 900.0);
        assert_eq!(s.window_height, 640.0);

        // And the snapshot maps back onto the same conversion state.
        let back = s.to_convert_settings();
        assert_eq!(back.device, Device::X3);
        assert_eq!(back.quality, Quality::TwoBit);
        assert_eq!(back.typography.font_size, 24);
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
    fn hyphenation_language_matches_primary_subtag() {
        // Final review M6: regional tags resolve by primary subtag;
        // unsupported primaries mean no hyphenation (None), not en.
        let some = |s: &str| Some(s.to_string());
        assert_eq!(hyph_language_for("en"), some("en"));
        assert_eq!(hyph_language_for("en-US"), some("en"));
        assert_eq!(hyph_language_for("en_US"), some("en"));
        assert_eq!(hyph_language_for("de-DE"), some("de"));
        assert_eq!(hyph_language_for("DE_ch"), some("de"));
        assert_eq!(hyph_language_for(" fr "), some("fr"));
        assert_eq!(hyph_language_for("es-ES"), some("es"));
        assert_eq!(hyph_language_for("ja"), None);
        assert_eq!(hyph_language_for("ja-JP"), None);
        assert_eq!(hyph_language_for(""), None);
        assert_eq!(hyph_language_for("  "), None);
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
