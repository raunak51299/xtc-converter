//! egui application shell (`eframe::App`).
//!
//! Layout: top bar (open / device / quality / export), a right settings
//! panel, the center page preview, and a bottom navigation + progress
//! bar. Settings changes are debounced (300 ms) into a worker rerun.
//!
//! Worker event contract this relies on (see `worker.rs`):
//! - `Opened` is re-emitted on every rerun as an idempotent
//!   metadata/TOC refresh: update metadata/TOC and clamp the current
//!   page, never reset navigation to page 1.
//! - A rerun's pages are staged in `pending_pages` and only replace the
//!   displayed (complete) page set when the run finishes successfully,
//!   mirroring the worker's exportable snapshot: a cancelled or failed
//!   rerun keeps the previous complete book on screen and exportable.
//!   (On the very first open there is no complete set yet, so the
//!   staged pages are previewed progressively as they stream in.)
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
    /// An Open/Apply run is in flight (its terminal event is `Done`).
    converting: bool,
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
            converting: false,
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
            Some(self.book_language())
        } else {
            None
        };
        settings
    }

    fn book_language(&self) -> String {
        let lang = self
            .metadata
            .as_ref()
            .map(|m| m.language.trim().to_ascii_lowercase())
            .unwrap_or_default();
        match lang.as_str() {
            "en" | "de" | "fr" | "es" => lang,
            _ => "en".to_string(),
        }
    }

    fn handle_events(&mut self) {
        for event in self.worker.drain() {
            match event {
                Event::Opened { metadata, toc } => {
                    // Idempotent refresh on every rerun: update and
                    // clamp only — navigation stays where the user is.
                    self.metadata = Some(metadata);
                    self.toc = toc;
                    self.book_open = true;
                    self.converting = true;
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
                Event::Done => {
                    // Terminal event of an Open/Apply run only.
                    let was_pending = self.pending_page_count > 0;
                    self.converting = false;
                    self.progress = None;
                    if !self.run_error && self.pending_complete() {
                        self.pages = std::mem::take(&mut self.pending_pages);
                        self.pending_page_count = 0;
                        // The committed pages' format snapshot: export
                        // labels itself from this, not the panel.
                        self.completed_quality =
                            self.pages.first().and_then(|p| quality_of_first_page(p));
                        self.pages_version += 1;
                    } else {
                        // Cancelled or failed rerun: discard the staged
                        // pages, keep the previous complete set.
                        self.pending_pages.clear();
                        self.pending_page_count = 0;
                        if was_pending && !self.run_error {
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
            }
        }
    }

    fn open_book_dialog(&mut self) {
        let picked = rfd::FileDialog::new()
            .add_filter("EPUB book", &["epub"])
            .pick_file();
        let Some(path) = picked else { return };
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
        self.pages_version += 1;
        self.converting = true;
        self.worker.send(Command::Open(path));
    }

    fn export_dialog(&mut self) {
        if self.pages.is_empty() || self.exporting {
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
        if self.book_open || self.converting {
            self.converting = true;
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
        match page_bytes_to_color_image(bytes) {
            Ok(image) => {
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
                if ui.button("Open EPUB…").clicked() {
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
                // quality can label the file correctly.
                let can_export = !self.pages.is_empty()
                    && self.completed_quality.is_some()
                    && !self.exporting
                    && !self.converting;
                if ui
                    .add_enabled(can_export, egui::Button::new("Export…"))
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

                    // Dithering + strength 0..100 %.
                    if ui
                        .checkbox(&mut self.settings.dither, "Dithering")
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
}
