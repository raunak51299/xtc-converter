//! Background conversion worker: owns the [`Engine`] on its own thread,
//! consumes [`Command`]s and emits [`Event`]s.
//!
//! The worker thread processes one command at a time. Cancellation uses
//! a generation counter: every `Open`/`Apply` sent is assigned the next
//! run id at send time, and a `Cancel` records that id as cancelled —
//! immediately, in [`WorkerHandle::send`], so a conversion in progress
//! (which checks its own run id before every page) stops promptly.
//! A `Cancel` therefore applies to the most recently sent `Open`/
//! `Apply` run only: a stale queued `Cancel` can never abort a later
//! run (different id), and sending a new `Open`/`Apply` after `Cancel`
//! never resurrects an older run (its id is already recorded
//! cancelled). The queued `Cancel` command itself is a no-op when
//! dequeued; its effect was applied at send time.
//!
//! Supersession (final-review I1, part b): sending a newer
//! `Open`/`Apply` also supersedes every older run still queued or in
//! progress — the page loop checks before every page whether
//! `next_run_id` has advanced past its own id and aborts (discarding
//! the partial build, ending with `Done`) instead of finishing a run
//! nobody wants any more. This keeps a superseded run from swapping
//! the exportable book underneath the newer run. (The app side,
//! part a, additionally tracks how many runs it has in flight and
//! refuses to start a new `Open`/offer `Export` while any is
//! outstanding; see `app.rs`.)
//!
//! `Apply` re-runs pagination/rendering with the new settings. Applies
//! that are already queued when one is about to run are coalesced:
//! only the newest consecutive `Apply` is executed. Each coalesced-
//! away `Apply` still ends with its own `Done` (emitted immediately,
//! with no `Opened`/`Paginated`/`Page` events), so the app can count
//! one terminal `Done` per `Open`/`Apply` it sent that carried a run.
//!
//! Event contract (see the `Event`/`Command` variants): an `Open`/
//! `Apply` run ends with `Done` (after `Error` on failure, or alone on
//! cancel); an `Export` ends with `Exported` or `Error` and is *not*
//! followed by `Done`; `Opened` is re-emitted on every run as an
//! idempotent metadata/TOC refresh; `Apply` with no book open
//! emits a bare `Done` (settings only), and an idle `Cancel`
//! emits nothing.

use crate::assets::Assets;
use crate::engine::{BookMetadata, Device, Engine, Rect, TocEntry, Typography};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use xtc_core::container::{self, PageFormat};

/// Encoded pages from one conversion run.
///
/// The worker only ever stores a `PageSet` (in its exportable state)
/// after a run completes successfully; a cancelled or failed run's
/// partial pages are discarded, never swapped in.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageSet {
    pub pages: Vec<Vec<u8>>,
    pub width: u16,
    pub height: u16,
}

/// One table-of-contents chapter; `start_page` is 1-based and
/// `depth` is the TOC nesting level (0 = top level).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TocChapter {
    pub title: String,
    pub start_page: u16,
    pub depth: u8,
}

/// Page encoding quality: 1-bit XTC or 2-bit XTCH.
// The app (Task 10) constructs/matches these variants; the worker tests
// only exercise parts of the interface.
#[allow(dead_code)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quality {
    OneBit,
    TwoBit,
}

/// Settings for a conversion run.
#[derive(Debug, Clone)]
pub struct ConvertSettings {
    pub device: Device,
    pub quality: Quality,
    pub typography: Typography,
    /// Orientation index: 0=0°, 1=90°, 2=180°, 3=270°. 90/270 swap the
    /// device dimensions (landscape pagination); 180 keeps portrait
    /// dims and rotates each rendered buffer 180° in the worker.
    pub orientation: u8,
    /// Dark Mode (Negative): invert the grayscale buffer pre-encode.
    pub negative: bool,
    pub dither: bool,
    pub dither_strength: f32,
    pub title_override: Option<String>,
    pub author_override: Option<String>,
    /// Progress-bar furniture/settings (rho parity). Defaults ON
    /// at the bottom with the book line, chapter marks and page
    /// texts (see `progress::ProgressSettings::default`).
    pub progress: crate::progress::ProgressSettings,
}

impl Default for ConvertSettings {
    fn default() -> Self {
        ConvertSettings {
            device: Device::X4,
            quality: Quality::OneBit,
            typography: Typography::default(),
            orientation: 0,
            negative: false,
            // ON by default now that image rects are real (cover page
            // = full-page rect; in-flow <img>/<image> rects from the
            // wrapper): only image areas dither, text is always
            // plain-quantized, so there is no text combing. With
            // dithering off, mid-gray image tones (e.g. a cyan cover
            // subtitle at gray 152) threshold to white and vanish.
            dither: true,
            dither_strength: 1.0,
            title_override: None,
            author_override: None,
            progress: crate::progress::ProgressSettings::default(),
        }
    }
}

/// Effective page device for an orientation index (0..3): landscape
/// orientations (90°/270°) swap width/height; portrait ones don't.
pub fn effective_device(device: Device, orientation: u8) -> Device {
    if orientation == 1 || orientation == 3 {
        Device {
            width: device.height,
            height: device.width,
            dpi: device.dpi,
        }
    } else {
        device
    }
}

/// Rotate a row-major grayscale buffer 180°. Pixel (x, y) maps to
/// (w-1-x, h-1-y), whose row-major index is exactly the reversal of
/// the whole buffer, so a plain reverse is the rotation.
pub fn rotate_180(gray: &mut [u8]) {
    gray.reverse();
}

/// Invert a grayscale buffer (255 - v) for Dark Mode (Negative).
pub fn invert_gray(gray: &mut [u8]) {
    for p in gray.iter_mut() {
        *p = 255 - *p;
    }
}

/// Auto hyphenation language for a book language tag: full tag first
/// (`en-gb`), then primary subtag (`en-US` -> `en`), but only when a
/// bundled pattern exists for it. `None` = no usable pattern.
pub fn auto_hyph_language(book_language: &str) -> Option<String> {
    let tag = book_language.trim().to_ascii_lowercase().replace('_', "-");
    if tag.is_empty() {
        return None;
    }
    if crate::assets::has_hyph_language(&tag) {
        return Some(tag);
    }
    let primary = tag.split('-').next().unwrap_or("").to_string();
    if crate::assets::has_hyph_language(&primary) {
        Some(primary)
    } else {
        None
    }
}

/// Resolve the effective hyphenation language into `typo` for a book
/// whose language is `book_language`: an explicit override wins when
/// it names a bundled pattern; otherwise Auto resolution applies.
/// Dictionary mode with no resolvable language degrades to Off
/// (never hyphenates with the wrong language's patterns).
fn resolve_hyph_language(typo: &mut Typography, book_language: &str) {
    use crate::engine::HyphMode;
    if typo.hyph_mode == HyphMode::Off {
        return;
    }
    let explicit = typo
        .hyph_language_override
        .as_ref()
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| crate::assets::has_hyph_language(s));
    let effective = explicit.or_else(|| auto_hyph_language(book_language));
    match typo.hyph_mode {
        HyphMode::Dictionary => match effective {
            Some(lang) => typo.hyph_language_override = Some(lang),
            None => {
                typo.hyph_mode = HyphMode::Off;
                typo.hyph_language_override = None;
            }
        },
        HyphMode::Algorithmic => {
            // Carried as the main language for algorithm selection;
            // the wrapper tolerates an empty value here.
            typo.hyph_language_override = effective;
        }
        HyphMode::Off => {}
    }
}

/// All TOC start pages (0-based), flattened in document order —
/// rho `getChapterPositions` chapter-tick positions use every
/// entry, nested included.
fn chapter_starts0(toc: &[TocEntry]) -> Vec<usize> {
    toc.iter().map(|e| e.start_page as usize).collect()
}

/// `(start0, end0 inclusive)` span of the top-level (depth-0)
/// chapter containing `page0`, or `None` when the page precedes the
/// first top-level chapter (or the TOC is empty). Mirrors rho
/// `getChapterInfoForPage`'s top-level selection; the span ends the
/// page before the next top-level chapter (or at the last page).
fn chapter_span_for_page(
    toc: &[TocEntry],
    page0: usize,
    total: usize,
) -> Option<(usize, usize)> {
    if total == 0 {
        return None;
    }
    let mut current: Option<usize> = None;
    for entry in toc.iter().filter(|e| e.depth == 0) {
        let start = entry.start_page as usize;
        if start <= page0 && current.is_none_or(|c| start > c) {
            current = Some(start);
        }
    }
    let start = current?;
    let mut end = total - 1;
    for entry in toc.iter().filter(|e| e.depth == 0) {
        let next = entry.start_page as usize;
        if next > start {
            end = next - 1;
            break;
        }
    }
    Some((start, end.min(total - 1).max(start)))
}

/// Commands understood by the worker thread.
#[allow(dead_code)] // Apply/Export are sent by the app (Task 10), not yet by tests here.
#[derive(Debug, Clone)]
pub enum Command {
    /// Open a book and start a conversion run (new cancel generation:
    /// a `Cancel` sent before this `Open` does not affect it). The run
    /// ends with [`Event::Done`] (after [`Event::Error`] on failure).
    Open(PathBuf),
    /// Replace the conversion settings and re-run if a book is open.
    /// With no book open, only the settings are stored, but the run
    /// still ends with a bare [`Event::Done`] — the pairing invariant
    /// (exactly one terminal `Done` per sent `Open`/`Apply`) is
    /// unconditional. Pending `Apply`s are coalesced (newest wins);
    /// coalesced-away ones likewise end with a bare `Done`.
    Apply(ConvertSettings),
    /// Export the last successfully completed run. Terminal event is
    /// [`Event::Exported`] or [`Event::Error`]; no `Done` follows.
    /// `title_override`/`author_override` are applied at export time
    /// (non-empty values win over the book metadata; `None`/empty
    /// falls back to it) — they are authoritative, so an edit made
    /// after the last completed run is embedded without a rerun.
    Export {
        path: PathBuf,
        title_override: Option<String>,
        author_override: Option<String>,
    },
    /// Batch-convert every file in `files` (in order) with the
    /// settings snapshot carried in the command — built from the
    /// panel at send time, so a change still inside the debounce
    /// window (or made while the save picker was open) IS included,
    /// unlike the worker's stored settings. Panel title/author
    /// overrides are NOT applied (each book keeps its own metadata)
    /// — and write the containers into one ZIP at `zip_path`
    /// (temp-sibling then rename; `compress` wraps XT CZ entries).
    /// Terminal event is [`Event::ExportAllFinished`] (`Error` on
    /// cancel or when zero books succeed); no `Done` follows.
    /// Assigned a run id like `Open`/`Apply`, so `Cancel` targets
    /// the batch and a newer `Open`/`Apply` supersedes it.
    ExportAll {
        files: Vec<PathBuf>,
        zip_path: PathBuf,
        compress: bool,
        settings: ConvertSettings,
    },
    /// Forget the open book and its exportable snapshot (engine
    /// dropped). Emits no event and starts no run — used when the
    /// app removes the last loaded file so no stale book remains
    /// exportable or answerable to a later `Apply`.
    ClearBook,
    /// Cancel the most recently sent `Open`/`Apply` run. Applied at
    /// send time via the generation counter; the queued command itself
    /// is a no-op. Cancelling with no run active or queued emits no
    /// event.
    Cancel,
}

/// Events emitted by the worker thread.
#[allow(dead_code)] // Payload fields are read by the app (Task 10), not yet here.
#[derive(Debug, Clone)]
pub enum Event {
    /// A run has opened/paginated a book. Re-emitted on every `Apply`
    /// rerun (settings can change pagination and TOC pages): handlers
    /// must treat it as an idempotent metadata/TOC refresh — update
    /// stored metadata/TOC and clamp the current page, do not reset
    /// navigation to page 1.
    Opened {
        metadata: BookMetadata,
        toc: Vec<TocChapter>,
    },
    /// One encoded page (XTG/XTH bytes including header), streamed
    /// during a run before its `Progress` event.
    Page { index: usize, data: Vec<u8> },
    /// Pagination finished; `page_count` `Page` events follow unless
    /// the run is cancelled or fails. The run ends with `Done` (after
    /// `Error` on failure).
    Paginated { page_count: usize },
    /// Emitted after each `Page`; `done` pages of `total` are complete.
    Progress { done: usize, total: usize },
    /// Terminal event of a successful `Export`: the file was written.
    /// No `Done` follows an export — dismiss export progress on this
    /// (or on `Error`) instead.
    Exported(PathBuf),
    /// Progress phase of an in-flight `Export` ("Compressing" for
    /// XTCZ wrapping, then "Writing"); purely informational for the
    /// progress display, so handlers may ignore it.
    ExportPhase(&'static str),
    /// Batch progress: `done` of `total` books started (1-based
    /// index of the book now converting, `file_name` being its
    /// display name). Quiet per-book conversions emit no
    /// `Opened`/`Page`/`Paginated`/`Progress` events.
    ExportAllProgress {
        done: usize,
        total: usize,
        file_name: String,
    },
    /// Terminal event of a successful `ExportAll` (at least one
    /// book): the ZIP was written. `failures` lists per-book
    /// `"name: reason"` strings for books that failed/skipped.
    /// No `Done` follows. Cancel / zero successes end with
    /// `Error` instead and leave no ZIP or temp file behind.
    ExportAllFinished {
        zip_path: PathBuf,
        succeeded: usize,
        failures: Vec<String>,
    },
    /// Terminal event of a failed `Export` (no `Done` follows), or a
    /// failure inside an `Open`/`Apply` run (where `Done` follows
    /// immediately after).
    Error(String),
    /// Terminal event of an `Open`/`Apply` run: success, failure
    /// (after `Error`), cancel, supersession by a newer run, or an
    /// `Apply` coalesced away in favour of a newer queued one (for a
    /// coalesced-away `Apply` this `Done` is the only event, as it
    /// is for an `Apply` with no book open — that pairing is
    /// unconditional). Not emitted for `Export` or an idle `Cancel`.
    Done,
}

/// Shared cancellation state (generation counter).
///
/// `next_run_id` is bumped by [`WorkerHandle::send`] for every
/// `Open`/`Apply`; that run's id travels with the queued command. A
/// `Cancel` records the most recently assigned id in
/// `cancelled_run_id`. A run checks only its own id, so cancellation
/// can neither leak into a later run nor be undone by one.
struct CancelState {
    next_run_id: u64,
    cancelled_run_id: u64,
}

impl CancelState {
    fn new() -> Self {
        CancelState {
            next_run_id: 0,
            cancelled_run_id: 0,
        }
    }

    fn is_cancelled(&self, run_id: u64) -> bool {
        run_id != 0 && self.cancelled_run_id == run_id
    }

    /// A newer `Open`/`Apply` was sent after this run (its id is no
    /// longer the most recently assigned one).
    fn is_superseded(&self, run_id: u64) -> bool {
        run_id != 0 && self.next_run_id > run_id
    }
}

fn lock_cancel(state: &Mutex<CancelState>) -> std::sync::MutexGuard<'_, CancelState> {
    state.lock().unwrap_or_else(|e| e.into_inner())
}

fn run_cancelled(cancel: &Mutex<CancelState>, run_id: u64) -> bool {
    lock_cancel(cancel).is_cancelled(run_id)
}

fn run_superseded(cancel: &Mutex<CancelState>, run_id: u64) -> bool {
    lock_cancel(cancel).is_superseded(run_id)
}

/// A queued command plus the run id assigned at send time (0 for
/// `Cancel`/`ClearBook`, which start no run of their own).
struct QueuedCommand {
    run_id: u64,
    command: Command,
}

/// Handle to the background worker thread.
pub struct WorkerHandle {
    tx: mpsc::Sender<QueuedCommand>,
    rx: Mutex<mpsc::Receiver<Event>>,
    cancel: Arc<Mutex<CancelState>>,
    /// False once the worker thread has exited (normally or via
    /// panic) — the app's watchdog polls this to avoid repainting a
    /// dead "converting" state forever.
    thread_alive: Arc<AtomicBool>,
}

/// Sets the liveness flag false when the worker thread exits for
/// any reason (channel close or panic unwind through `worker_main`).
struct AliveGuard(Arc<AtomicBool>);

impl Drop for AliveGuard {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Relaxed);
    }
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        // Cancel the latest run so a conversion in progress stops; the
        // command channel closing (tx dropped with this handle) then
        // ends the worker thread.
        let mut state = lock_cancel(&self.cancel);
        state.cancelled_run_id = state.next_run_id;
    }
}

impl WorkerHandle {
    /// Spawn the worker thread with default conversion settings.
    pub fn spawn() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<QueuedCommand>();
        let (ev_tx, ev_rx) = mpsc::channel::<Event>();
        let cancel = Arc::new(Mutex::new(CancelState::new()));
        let thread_cancel = Arc::clone(&cancel);
        let thread_alive = Arc::new(AtomicBool::new(true));
        let thread_alive_thread = Arc::clone(&thread_alive);
        std::thread::spawn(move || {
            let _guard = AliveGuard(thread_alive_thread);
            worker_main(cmd_rx, ev_tx, thread_cancel);
        });
        WorkerHandle {
            tx: cmd_tx,
            rx: Mutex::new(ev_rx),
            cancel,
            thread_alive,
        }
    }

    /// True while the worker thread is running. False after it
    /// exits for any reason (channel closed by dropping the handle
    /// is the caller's own doing; a panic in `worker_main` lands
    /// here too via the thread's exit guard).
    pub fn is_alive(&self) -> bool {
        self.thread_alive.load(Ordering::Relaxed)
    }

    /// Test handle whose thread exits immediately (see the
    /// worker-death watchdog test in `app.rs`).
    #[cfg(test)]
    pub fn spawn_exiting_for_test() -> Self {
        let (cmd_tx, _cmd_rx) = mpsc::channel::<QueuedCommand>();
        let (_ev_tx, ev_rx) = mpsc::channel::<Event>();
        let thread_alive = Arc::new(AtomicBool::new(true));
        let thread_alive_thread = Arc::clone(&thread_alive);
        std::thread::spawn(move || {
            let _guard = AliveGuard(thread_alive_thread);
        });
        WorkerHandle {
            tx: cmd_tx,
            rx: Mutex::new(ev_rx),
            cancel: Arc::new(Mutex::new(CancelState::new())),
            thread_alive,
        }
    }

    /// Send a command. `Open`/`Apply` are assigned the next run id;
    /// `Cancel` immediately records the most recently assigned run id
    /// as cancelled (see the module docs for the generation semantics).
    pub fn send(&self, cmd: Command) {
        let run_id = {
            let mut state = lock_cancel(&self.cancel);
            match &cmd {
                // Export also gets a run id (bumped here) so a
                // following Cancel targets it — single exports can
                // sit in compress/write for seconds on big books.
                Command::Open(_) | Command::Apply(_) | Command::Export { .. } | Command::ExportAll { .. } => {
                    state.next_run_id = state.next_run_id.saturating_add(1);
                    state.next_run_id
                }
                Command::Cancel => {
                    state.cancelled_run_id = state.next_run_id;
                    0
                }
                Command::ClearBook => 0,
            }
        };
        // If the worker thread has exited there is nobody to notify.
        let _ = self.tx.send(QueuedCommand {
            run_id,
            command: cmd,
        });
    }

    /// Non-blocking: return and remove all events queued so far.
    pub fn drain(&self) -> Vec<Event> {
        let rx = self.rx.lock().unwrap_or_else(|e| e.into_inner());
        let mut out = Vec::new();
        while let Ok(event) = rx.try_recv() {
            out.push(event);
        }
        out
    }
}

/// State owned by the worker thread.
struct State {
    engine: Option<Engine>,
    assets: Option<Assets>,
    settings: ConvertSettings,
    /// The last *successfully completed* run, exportable as-is: its
    /// pages, encoding quality, metadata, and TOC all describe the
    /// same conversion. `None` until a run completes (and after the
    /// book is cleared). A cancelled/failed rerun never touches it, so
    /// export can never see truncated pages or a format tag that
    /// disagrees with the stored pages.
    completed: Option<CompletedBook>,
    /// Path of the book `engine` currently holds (for restoring
    /// the previewed book after a quiet batch conversion).
    current_path: Option<PathBuf>,
}

/// A finished conversion, kept for export.
#[derive(Clone)]
struct CompletedBook {
    pages: PageSet,
    quality: Quality,
    metadata: BookMetadata,
    toc: Vec<TocChapter>,
}

impl State {
    fn new() -> Self {
        State {
            engine: None,
            assets: None,
            settings: ConvertSettings::default(),
            completed: None,
            current_path: None,
        }
    }

    fn clear_book(&mut self) {
        self.engine = None;
        self.completed = None;
        self.current_path = None;
    }
}

fn emit(tx: &mpsc::Sender<Event>, event: Event) {
    let _ = tx.send(event);
}

fn worker_main(
    rx: mpsc::Receiver<QueuedCommand>,
    ev_tx: mpsc::Sender<Event>,
    cancel: Arc<Mutex<CancelState>>,
) {
    let mut state = State::new();
    // Commands received while coalescing Applies or otherwise pulled
    // off the channel early; drained before blocking on `rx` again.
    let mut pending: VecDeque<QueuedCommand> = VecDeque::new();

    while let Some(queued) = next_command(&rx, &mut pending) {
        let QueuedCommand { run_id, command } = queued;
        match command {
            // No-op: the cancellation was already recorded against its
            // target run id at send time. Setting anything here would
            // let a stale queued Cancel abort a newer run.
            Command::Cancel => {}
            Command::ClearBook => state.clear_book(),
            Command::Open(path) => handle_open(&mut state, &path, &ev_tx, &cancel, run_id),
            Command::Apply(settings) => {
                // Coalesce: pull everything that is already queued and
                // keep only the newest of a run of consecutive Applies
                // (with its run id). Non-Apply commands keep their
                // position afterwards.
                while let Ok(queued) = rx.try_recv() {
                    pending.push_back(queued);
                }
                let mut newest = (run_id, settings);
                let mut dropped = 0usize;
                while matches!(pending.front().map(|q| &q.command), Some(Command::Apply(_))) {
                    if let Some(QueuedCommand {
                        run_id: id,
                        command: Command::Apply(s),
                    }) = pending.pop_front()
                    {
                        // The previously-newest Apply is coalesced away.
                        dropped += 1;
                        newest = (id, s);
                    }
                }
                // Every sent run must end with a terminal `Done`, even
                // one that never starts because it was coalesced away:
                // the app counts in-flight runs by pairing each sent
                // Open/Apply with exactly one Done (final review I1a).
                for _ in 0..dropped {
                    emit(&ev_tx, Event::Done);
                }
                let (run_id, settings) = newest;
                state.settings = settings;
                if state.engine.is_some() {
                    run_conversion(
                        &mut state.engine,
                        &mut state.completed,
                        &state.settings,
                        &ev_tx,
                        &cancel,
                        run_id,
                        false,
                    );
                } else {
                    // With no book open, Apply only stores the
                    // settings — but it must still end with its bare
                    // Done. The app counts every Apply it sends;
                    // skipping this Done leaks `in_flight_runs`
                    // permanently when an Apply was counted during
                    // an Open that then failed. Regression tests
                    // (`apply_*_still_ends_with_done`) pin this.
                    emit(&ev_tx, Event::Done);
                }
            }
            Command::Export {
                path,
                title_override,
                author_override,
            } => do_export(
                &state,
                &path,
                title_override.as_deref(),
                author_override.as_deref(),
                &ev_tx,
                &cancel,
                run_id,
            ),
            Command::ExportAll {
                files,
                zip_path,
                compress,
                settings,
            } => do_export_all(
                &mut state,
                &files,
                &zip_path,
                compress,
                settings,
                &ev_tx,
                &cancel,
                run_id,
            ),
        }
    }
}

fn next_command(
    rx: &mpsc::Receiver<QueuedCommand>,
    pending: &mut VecDeque<QueuedCommand>,
) -> Option<QueuedCommand> {
    if let Some(cmd) = pending.pop_front() {
        return Some(cmd);
    }
    rx.recv().ok()
}

fn handle_open(
    state: &mut State,
    path: &Path,
    ev_tx: &mpsc::Sender<Event>,
    cancel: &Mutex<CancelState>,
    run_id: u64,
) {
    if state.assets.is_none() {
        match Assets::prepare() {
            Ok(assets) => state.assets = Some(assets),
            Err(e) => {
                state.clear_book();
                emit(ev_tx, Event::Error(format!("{e:#}")));
                emit(ev_tx, Event::Done);
                return;
            }
        }
    }
    let assets = state.assets.as_ref().expect("assets prepared above");
    match Engine::open(path, assets) {
        Ok(engine) => {
            state.engine = Some(engine);
            state.current_path = Some(path.to_path_buf());
            // A different book: the previous book's completed pages
            // are not exportable under it.
            state.completed = None;
        }
        Err(e) => {
            state.clear_book();
            emit(ev_tx, Event::Error(format!("{e:#}")));
            emit(ev_tx, Event::Done);
            return;
        }
    }
    run_conversion(
        &mut state.engine,
        &mut state.completed,
        &state.settings,
        ev_tx,
        cancel,
        run_id,
        false,
    );
}

/// Outcome of one conversion run. Non-quiet runs also report it via
/// events (`Done`, preceded by `Error` on failure); quiet batch runs
/// (ExportAll) report only through this return value.
#[derive(Debug, Clone, PartialEq, Eq)]
enum ConversionOutcome {
    Completed,
    Failed(String),
    Cancelled,
}

/// Paginate with the current settings and render+encode every page,
/// emitting `Opened`, `Paginated`, then `Page`/`Progress` per page and
/// finally `Done` (also after an `Error` or a cancel).
///
/// The new pages/metadata/TOC are built locally and swapped into
/// `completed` (together with the run's quality) only when the whole
/// run succeeds; a cancel or error discards them and leaves the
/// previous completed book untouched.
///
/// With `quiet` (ExportAll batch), no preview events are emitted at
/// all — not even `Done`/`Error` — and the outcome is only returned;
/// cancel/supersession are still checked before every page.
fn run_conversion(
    engine: &mut Option<Engine>,
    completed: &mut Option<CompletedBook>,
    settings: &ConvertSettings,
    ev_tx: &mpsc::Sender<Event>,
    cancel: &Mutex<CancelState>,
    run_id: u64,
    quiet: bool,
) -> ConversionOutcome {
    // Snapshot: a queued Apply must not change this run mid-book.
    let settings = settings.clone();
    let Some(engine) = engine.as_mut() else {
        if !quiet {
            emit(ev_tx, Event::Error("no book open".to_string()));
            emit(ev_tx, Event::Done);
        }
        return ConversionOutcome::Failed("no book open".to_string());
    };

    let eff_device = effective_device(settings.device, settings.orientation);
    engine.set_device(eff_device);
    // Resolve the hyphenation language (Auto from the book) before
    // applying typography; metadata is readable pre-pagination.
    let mut typo = settings.typography.clone();
    let book_language = engine.metadata().language;
    resolve_hyph_language(&mut typo, &book_language);
    // Progress-bar margin reservation (rho `computePageMargins`):
    // the bar side's margin grows to bar_height + edge margin when
    // that beats the uniform margin, so pagination leaves the bar
    // band blank. Only effective with document margins ignored
    // (the FFI resets all margins otherwise, like the margin slider).
    let (margin_top, margin_bottom) =
        crate::progress::effective_margins(typo.margin, &settings.progress);
    typo.margin_top = Some(margin_top);
    typo.margin_bottom = Some(margin_bottom);
    engine.set_typography(&typo);
    // Rasterization derived from the output quality (rho.sh parity,
    // verified in x4converter.rho.sh/index.html's quality handler):
    // fast/1-bit = AA none + native (bytecode) hinting, so glyphs come
    // out solid black instead of thin gray clipped by the 1-bit
    // threshold; HQ/2-bit = AA all + AUTOHINT — which is also
    // crengine's unconfigured default, so 2-bit renders stay
    // pixel-identical to pre-fix ones (measured: bytecode hinting in
    // 2-bit mode changed 7.5% of Martian p3 pixels, so it is NOT used
    // there). Applied on EVERY run (Open and Apply alike) before
    // pagination, and the wrapper re-sends it on each set_typography,
    // so it cannot drift between runs on the same engine.
    let (font_antialiasing, font_hinting) = match settings.quality {
        Quality::OneBit => (crate::engine::FONT_AA_NONE, crate::engine::FONT_HINTING_BYTECODE),
        Quality::TwoBit => (crate::engine::FONT_AA_ALL, crate::engine::FONT_HINTING_AUTOHINT),
    };
    engine.set_rendering(font_antialiasing, font_hinting);

    // Paginate before reading the TOC so chapter start pages describe
    // the current layout; the event order is still Opened, Paginated.
    let page_count = match engine.paginate() {
        Ok(n) => n,
        Err(e) => {
            let message = format!("{e:#}");
            if !quiet {
                emit(ev_tx, Event::Error(message.clone()));
                emit(ev_tx, Event::Done);
            }
            return ConversionOutcome::Failed(message);
        }
    };

    // The container stores the page count in a u16, so a book with
    // more pages could never be exported. Reject it NOW, before
    // rendering every page, instead of at build/export time after
    // the whole run (final review M8).
    if page_count > u16::MAX as usize {
        let message = format!(
            "book has {page_count} pages, exceeding the maximum of {} this format can store",
            u16::MAX
        );
        if !quiet {
            emit(ev_tx, Event::Error(message.clone()));
            emit(ev_tx, Event::Done);
        }
        return ConversionOutcome::Failed(message);
    }

    let meta = engine.metadata();
    // Keep the raw 0-based TOC for the progress bar (chapter spans
    // and tick starts); TocChapter (1-based) is for events/export.
    let raw_toc = engine.toc();
    let chapter_starts = chapter_starts0(&raw_toc);
    let chapter_spans: Vec<Option<(usize, usize)>> = (0..page_count)
        .map(|page0| chapter_span_for_page(&raw_toc, page0, page_count))
        .collect();
    // The engine reports 0-based start pages; TocChapter is 1-based.
    let chapters: Vec<TocChapter> = raw_toc
        .iter()
        .map(|e| TocChapter {
            title: e.title.clone(),
            start_page: e.start_page.saturating_add(1),
            depth: e.depth,
        })
        .collect();
    if !quiet {
        emit(
            ev_tx,
            Event::Opened {
                metadata: meta.clone(),
                toc: chapters.clone(),
            },
        );
        emit(ev_tx, Event::Paginated { page_count });
    }

    let width = eff_device.width;
    let height = eff_device.height;
    let mut pages: Vec<Vec<u8>> = Vec::with_capacity(page_count);

    let levels: u8 = match settings.quality {
        Quality::OneBit => 2,
        Quality::TwoBit => 4,
    };

    for index in 0..page_count {
        if run_cancelled(cancel, run_id) || run_superseded(cancel, run_id) {
            // Discard the partial local build; `completed` still holds
            // the previous successful run (if any). Supersession (a
            // newer Open/Apply already queued) takes the same exit as
            // cancel: finish promptly instead of completing a run
            // whose pages/settings are already stale (final review I1b).
            if !quiet {
                emit(ev_tx, Event::Done);
            }
            return ConversionOutcome::Cancelled;
        }
        // Copy the gray buffer immediately: it is only valid until the
        // next mutating engine call.
        let mut gray: Vec<u8> = match engine.render_page(index) {
            Ok(Some(buf)) => buf.to_vec(),
            Ok(None) => {
                let message = format!("failed to render page {}", index + 1);
                if !quiet {
                    emit(ev_tx, Event::Error(message.clone()));
                    emit(ev_tx, Event::Done);
                }
                return ConversionOutcome::Failed(message);
            }
            Err(e) => {
                let message = format!("{e:#}");
                if !quiet {
                    emit(ev_tx, Event::Error(message.clone()));
                    emit(ev_tx, Event::Done);
                }
                return ConversionOutcome::Failed(message);
            }
        };
        if gray.len() != width as usize * height as usize {
            let message = format!(
                "rendered page {} has unexpected size {} (expected {}x{})",
                index + 1,
                gray.len(),
                width,
                height
            );
            if !quiet {
                emit(ev_tx, Event::Error(message.clone()));
                emit(ev_tx, Event::Done);
            }
            return ConversionOutcome::Failed(message);
        }

        // Image rects are in unrotated page coordinates; dithering
        // below runs in those coordinates (rho dithers before its
        // finalize rotation too), so no rect mapping is needed.
        let rects: Vec<Rect> = if settings.dither {
            engine.image_rects(index)
        } else {
            Vec::new()
        };

        if settings.dither && !rects.is_empty() {
            // Image areas only (incl. the generated cover page, whose
            // rect is the full page): unclamped-error Floyd–Steinberg
            // at the user's dither strength (0..=1; lower strengths
            // diffuse only part of the quantization error, losing
            // some mid-gray — the slider is the user's choice now).
            // Text outside rects is plain-quantized in
            // dither_rects_only, so no text combing at any strength.
            // An empty rect list means a text-only page (real rects
            // now) — NOT a whole-page dither.
            dither_rects_only(
                &mut gray,
                width as usize,
                height as usize,
                &rects,
                levels,
                settings.dither_strength.clamp(0.0, 1.0),
            );
        }
        // With dithering disabled (or no image rects on the page) the
        // encoders below threshold the raw gray values themselves,
        // which is the same plain quantization.

        // Dark Mode (Negative): invert the final gray buffer (after
        // dither/quantize-equivalent steps, before encode). The
        // preview decodes the encoded bytes, so it follows for free.
        if settings.negative {
            invert_gray(&mut gray);
        }

        // Progress bar (rho finalize order: negative -> progress ->
        // rotation -> encode). Drawn on the already-inverted buffer
        // with swapped colors via `negative`; skipped on the cover
        // when hide-on-cover is set (handled inside draw_progress).
        // `width`/`height` are the effective (possibly landscape)
        // page dims, so the bar spans the actual page.
        let bar_info = crate::progress::PageBarInfo {
            index0: index,
            total: page_count,
            chapter: chapter_spans.get(index).copied().flatten(),
            chapter_starts: &chapter_starts,
            negative: settings.negative,
        };
        crate::progress::draw_progress(&mut gray, width, height, &settings.progress, &bar_info);

        // Orientation 180°: rotate after drawing (rho rotates the
        // finished canvas), portrait dims unchanged.
        if settings.orientation == 2 {
            rotate_180(&mut gray);
        }

        let data = match settings.quality {
            Quality::OneBit => xtc_core::encode::encode_xtg(width, height, &gray),
            Quality::TwoBit => xtc_core::encode::encode_xth(width, height, &gray),
        };
        pages.push(data.clone());
        if !quiet {
            emit(ev_tx, Event::Page { index, data });
            emit(
                ev_tx,
                Event::Progress {
                    done: index + 1,
                    total: page_count,
                },
            );
        }
    }
    // Whole run succeeded: atomically replace the exportable book.
    // Pages, quality, metadata, and TOC all come from this run, so
    // export can never mix formats or truncate.
    *completed = Some(CompletedBook {
        pages: PageSet {
            pages,
            width,
            height,
        },
        quality: settings.quality,
        metadata: meta,
        toc: chapters,
    });
    if !quiet {
        emit(ev_tx, Event::Done);
    }
    ConversionOutcome::Completed
}

/// Plain (non-dithered) quantization to the e-ink level values, using
/// the same thresholds as `xtc_core::eink`.
fn quantize_plain(value: u8, levels: u8) -> u8 {
    if levels == 4 {
        if value <= 42 {
            0
        } else if value <= 127 {
            85
        } else if value <= 212 {
            170
        } else {
            255
        }
    } else if value <= 127 {
        0
    } else {
        255
    }
}

/// Dither inside `rects` (clamped to the page) with the
/// unclamped-error Floyd–Steinberg variant; quantize the rest plainly.
fn dither_rects_only(
    gray: &mut [u8],
    width: usize,
    height: usize,
    rects: &[Rect],
    levels: u8,
    strength: f32,
) {
    let mut in_rect = vec![false; gray.len()];
    for rect in rects {
        let x0 = (rect.x.max(0) as usize).min(width);
        let y0 = (rect.y.max(0) as usize).min(height);
        let x1 = rect.x.saturating_add(rect.w).max(0).min(width as i32) as usize;
        let y1 = rect.y.saturating_add(rect.h).max(0).min(height as i32) as usize;
        if x0 >= x1 || y0 >= y1 {
            continue;
        }
        let rw = x1 - x0;
        let rh = y1 - y0;
        let mut sub = vec![0u8; rw * rh];
        for row in 0..rh {
            let src = (y0 + row) * width + x0;
            sub[row * rw..(row + 1) * rw].copy_from_slice(&gray[src..src + rw]);
        }
        for row in 0..rh {
            let base = (y0 + row) * width + x0;
            in_rect[base..base + rw].fill(true);
        }
        xtc_core::eink::dither_floyd_steinberg_unclamped(&mut sub, rw, rh, levels, strength);
        for row in 0..rh {
            let dst = (y0 + row) * width + x0;
            gray[dst..dst + rw].copy_from_slice(&sub[row * rw..(row + 1) * rw]);
        }
    }
    for (i, pixel) in gray.iter_mut().enumerate() {
        if !in_rect[i] {
            *pixel = quantize_plain(*pixel, levels);
        }
    }
}

fn do_export(
    state: &State,
    dest: &Path,
    title_override: Option<&str>,
    author_override: Option<&str>,
    ev_tx: &mpsc::Sender<Event>,
    cancel: &Mutex<CancelState>,
    run_id: u64,
) {
    // Cancellable: a Cancel sent after this Export (recorded at
    // send time against this run id) aborts before any work/file.
    if run_cancelled(cancel, run_id) {
        emit(ev_tx, Event::Error("Export cancelled".to_string()));
        return;
    }
    // Only a successfully completed run is exportable. Its snapshot
    // quality (not the current settings, which may belong to a later
    // cancelled/failed rerun) determines the container format, so the
    // format tag always matches the stored pages.
    let page_count = state
        .completed
        .as_ref()
        .map(|c| c.pages.pages.len())
        .unwrap_or(0);
    if let Err(message) = crate::export::ensure_exportable(page_count) {
        emit(ev_tx, Event::Error(message));
        return;
    }
    let completed = state
        .completed
        .as_ref()
        .expect("page_count > 0 implies a completed book");
    let bytes = match build_container_bytes(completed, title_override, author_override) {
        Ok(bytes) => bytes,
        Err(message) => {
            emit(ev_tx, Event::Error(message));
            return;
        }
    };
    let compressed = dest
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("xtcz"));
    let bytes = if compressed {
        emit(ev_tx, Event::ExportPhase("Compressing"));
        xtc_core::xtcz::wrap(&bytes)
    } else {
        bytes
    };

    // Re-check after the (potentially slow) compress phase, before
    // anything touches the destination file.
    if run_cancelled(cancel, run_id) {
        emit(ev_tx, Event::Error("Export cancelled".to_string()));
        return;
    }

    emit(ev_tx, Event::ExportPhase("Writing"));
    match write_temp_then_rename(dest, &bytes) {
        Ok(()) => emit(ev_tx, Event::Exported(dest.to_path_buf())),
        Err(message) => emit(ev_tx, Event::Error(message)),
    }
}

/// Build the XTC/XTCH container bytes for a completed conversion.
/// The snapshot quality determines the format; non-empty overrides
/// win over the book metadata (authoritative at export time).
fn build_container_bytes(
    completed: &CompletedBook,
    title_override: Option<&str>,
    author_override: Option<&str>,
) -> Result<Vec<u8>, String> {
    let format = match completed.quality {
        Quality::OneBit => PageFormat::Xtg,
        Quality::TwoBit => PageFormat::Xth,
    };
    let pages: Vec<container::Page> = completed
        .pages
        .pages
        .iter()
        .map(|data| container::Page {
            width: completed.pages.width,
            height: completed.pages.height,
            data: data.clone(),
        })
        .collect();
    let chapters = crate::export::chapters_from_toc(&completed.toc, pages.len());

    // The Export command's overrides are authoritative: non-empty
    // values win, otherwise the completed book's metadata is used.
    // Stored settings overrides are deliberately not consulted here:
    // they may be stale (or set before the user cleared the field),
    // and consulting them would drop an edit-then-immediate-export.
    let meta = &completed.metadata;
    let pick = |override_: Option<&str>, fallback: &String| {
        override_
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(fallback)
            .to_string()
    };
    let title = pick(title_override, &meta.title);
    let author = pick(author_override, &meta.author);
    let create_time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0);
    let container_meta = container::Metadata {
        title,
        author,
        publisher: String::new(),
        language: meta.language.clone(),
        create_time,
    };

    container::build(format, &pages, &chapters, &container_meta)
        .map_err(|e| e.to_string())
}

/// Display name for a book path (file name, else the full path).
fn display_file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

/// Rename `tmp` onto `dest` in a single attempt. The destination
/// is NEVER removed first: if the rename fails, any previous good
/// file at `dest` stays intact and only the temp is removed.
/// Retained as the path-based rename primitive (unit-tested); the
/// batch ZIP path uses `NamedTempFile::persist`, which is the same
/// single-rename/no-delete-first contract and the only rename that
/// works for a Windows delete-on-close temp handle.
#[allow(dead_code)]
fn rename_into_place(tmp: &Path, dest: &Path) -> Result<(), String> {
    match std::fs::rename(tmp, dest) {
        Ok(()) => Ok(()),
        Err(e) => {
            let _ = std::fs::remove_file(tmp);
            Err(format!("writing {}: {e}", dest.display()))
        }
    }
}

/// Batch export: quiet-convert each file with the settings snapshot
/// taken at receipt (stored settings clone; panel title/author
/// overrides cleared so every book keeps its own metadata) and
/// stream the containers into a ZIP at a temp sibling, renamed
/// onto `zip_path` only on success. Per-book failures are
/// collected and never abort the batch; cancel/supersession or
/// zero successes remove the temp ZIP (destination untouched)
/// and end with `Error`. The book that was open before the batch
/// is restored afterwards (engine reopened, completed snapshot
/// put back) so the previewed book stays the exportable one.
fn do_export_all(
    state: &mut State,
    files: &[PathBuf],
    zip_path: &Path,
    compress: bool,
    settings_snapshot: ConvertSettings,
    ev_tx: &mpsc::Sender<Event>,
    cancel: &Mutex<CancelState>,
    run_id: u64,
) {
    use std::collections::HashSet;
    use std::io::Write as _;

    if files.is_empty() {
        emit(ev_tx, Event::Error("no files to export".to_string()));
        return;
    }
    // Settings snapshot carried in the command (built from the
    // panel at send time). NOT `state.settings`: that lags the
    // panel by up to a debounce window (and by the whole save
    // picker), which silently excluded last-second changes from
    // every book in the ZIP. Title/author overrides from the panel
    // deliberately do NOT apply to batch books.
    let mut snapshot = settings_snapshot;
    snapshot.title_override = None;
    snapshot.author_override = None;
    let prev_path = state.current_path.clone();
    let prev_completed = state.completed.clone();
    let total = files.len();

    // Random O_EXCL temp in the ZIP's parent dir (never a predictable
    // `File::create` path a pre-planted symlink could redirect). The
    // NamedTempFile stays alive for the whole batch (its drop deletes
    // the temp on cancel/failure) and ZipWriter writes through
    // `as_file_mut()`: `into_file()` would yield Windows'
    // delete-on-close handle, whose path cannot be renamed afterwards.
    // `tmp_path` is tracked for the cleanup sites below; `zip_path`
    // itself is never touched until the successful persist at the end.
    let zip_dir = zip_path.parent().filter(|p| !p.as_os_str().is_empty());
    let zip_dir: &Path = zip_dir.unwrap_or_else(|| Path::new("."));
    let mut tmp_file = match tempfile::NamedTempFile::new_in(zip_dir) {
        Ok(tmp) => tmp,
        Err(e) => {
            emit(ev_tx, Event::Error(format!("writing {}: {e}", zip_path.display())));
            return;
        }
    };
    let tmp_path = tmp_file.path().to_path_buf();
    let mut writer = zip::ZipWriter::new(tmp_file.as_file_mut());
    let options = zip::write::SimpleFileOptions::default();
    let mut used_names: HashSet<String> = HashSet::new();
    let mut succeeded = 0usize;
    let mut failures: Vec<String> = Vec::new();
    let mut cancelled = false;

    for (idx, file) in files.iter().enumerate() {
        let file_name = display_file_name(file);
        if run_cancelled(cancel, run_id) || run_superseded(cancel, run_id) {
            cancelled = true;
            break;
        }
        emit(
            ev_tx,
            Event::ExportAllProgress {
                done: idx + 1,
                total,
                file_name: file_name.clone(),
            },
        );
        // Prepare shared assets (as in handle_open).
        if state.assets.is_none() {
            match Assets::prepare() {
                Ok(assets) => state.assets = Some(assets),
                Err(e) => {
                    failures.push(format!("{file_name}: {e:#}"));
                    continue;
                }
            }
        }
        let assets = state.assets.as_ref().expect("assets prepared above");
        let engine = match Engine::open(file, assets) {
            Ok(engine) => engine,
            Err(e) => {
                failures.push(format!("{file_name}: {e:#}"));
                continue;
            }
        };
        state.current_path = Some(file.clone());
        state.completed = None;
        let mut engine_slot = Some(engine);
        let outcome = run_conversion(
            &mut engine_slot,
            &mut state.completed,
            &snapshot,
            ev_tx,
            cancel,
            run_id,
            true,
        );
        state.engine = engine_slot;
        match outcome {
            ConversionOutcome::Completed => {
                let completed = match state.completed.clone() {
                    Some(c) => c,
                    None => {
                        failures.push(format!("{file_name}: no completed conversion"));
                        continue;
                    }
                };
                let built = build_container_bytes(&completed, None, None)
                    .map(|bytes| {
                        if compress {
                            xtc_core::xtcz::wrap(&bytes)
                        } else {
                            bytes
                        }
                    });
                let bytes = match built {
                    Ok(bytes) => bytes,
                    Err(message) => {
                        failures.push(format!("{file_name}: {message}"));
                        continue;
                    }
                };
                let ext = if compress {
                    "xtcz"
                } else {
                    match completed.quality {
                        Quality::OneBit => "xtc",
                        Quality::TwoBit => "xtch",
                    }
                };
                let base = crate::export::sanitize_filename(&completed.metadata.title);
                let mut entry_name = format!("{base}.{ext}");
                let mut n = 2usize;
                while !used_names.insert(entry_name.clone()) {
                    entry_name = format!("{base} ({n}).{ext}");
                    n += 1;
                }
                let written = match writer.start_file(&entry_name, options) {
                    Ok(()) => writer.write_all(&bytes).map_err(|e| e.to_string()),
                    Err(e) => Err(e.to_string()),
                };
                match written {
                    Ok(()) => succeeded += 1,
                    Err(message) => failures.push(format!("{file_name}: {message}")),
                }
            }
            ConversionOutcome::Failed(message) => {
                failures.push(format!("{file_name}: {message}"));
            }
            ConversionOutcome::Cancelled => {
                cancelled = true;
                break;
            }
        }
    }

    if cancelled {
        drop(writer);
        let _ = std::fs::remove_file(&tmp_path);
        restore_previous_book(state, &prev_path, &prev_completed);
        emit(ev_tx, Event::Error("Export cancelled".to_string()));
        return;
    }
    if succeeded == 0 {
        drop(writer);
        let _ = std::fs::remove_file(&tmp_path);
        restore_previous_book(state, &prev_path, &prev_completed);
        let detail = if failures.is_empty() {
            "no books were exported".to_string()
        } else {
            failures.join("; ")
        };
        emit(ev_tx, Event::Error(format!("export all failed: {detail}")));
        return;
    }
    match writer.finish() {
        Ok(finished) => {
            // Sync before persisting (single rename onto zip_path;
            // persist never deletes a previous ZIP first, and on
            // failure its drop removes the temp). On sync failure the
            // temp is removed and any previous ZIP is untouched.
            let synced = finished.sync_all();
            match synced {
                Err(e) => {
                    let _ = std::fs::remove_file(&tmp_path);
                    restore_previous_book(state, &prev_path, &prev_completed);
                    emit(ev_tx, Event::Error(format!("writing {}: {e}", zip_path.display())));
                }
                Ok(()) => match tmp_file.persist(zip_path) {
                    Ok(_) => {
                        restore_previous_book(state, &prev_path, &prev_completed);
                        emit(
                            ev_tx,
                            Event::ExportAllFinished {
                                zip_path: zip_path.to_path_buf(),
                                succeeded,
                                failures,
                            },
                        );
                    }
                    Err(e) => {
                        restore_previous_book(state, &prev_path, &prev_completed);
                        emit(
                            ev_tx,
                            Event::Error(format!("writing {}: {}", zip_path.display(), e.error)),
                        );
                    }
                },
            }
        }
        Err(e) => {
            let _ = std::fs::remove_file(&tmp_path);
            restore_previous_book(state, &prev_path, &prev_completed);
            emit(ev_tx, Event::Error(format!("writing {}: {e}", zip_path.display())));
        }
    }
}

/// Put back the book that was open before a batch: reopen its
/// engine (so a later `Apply` reruns the previewed book, not the
/// last batch book) and restore its completed snapshot. Fail-closed:
/// with no previous book, or when the previous book can no longer be
/// opened, the worker state is cleared — the last batch book is
/// NEVER left live, where a later `Apply` would silently convert or
/// export it under the previewed book's identity. No-op only when
/// the previewed book is still current with a completed snapshot.
fn restore_previous_book(
    state: &mut State,
    prev_path: &Option<PathBuf>,
    prev_completed: &Option<CompletedBook>,
) {
    let Some(prev) = prev_path else {
        state.clear_book();
        return;
    };
    if state.current_path.as_deref() == Some(prev.as_path()) && state.completed.is_some() {
        return;
    }
    if let Some(assets) = state.assets.as_ref() {
        if let Ok(engine) = Engine::open(prev, assets) {
            state.engine = Some(engine);
            state.current_path = Some(prev.clone());
            state.completed = prev_completed.clone();
            return;
        }
    }
    state.clear_book();
}

/// Write `bytes` to a random O_EXCL temporary sibling of `dest`,
/// sync it, then persist it onto `dest` with a single rename so
/// readers never observe a partial file and a pre-planted
/// predictable temp name/symlink is never followed. On any error
/// the temp is removed (drop / failed persist) and a previous
/// `dest` is NEVER deleted.
fn write_temp_then_rename(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write as _;
    let dir = dest.parent().filter(|p| !p.as_os_str().is_empty());
    let dir: &Path = dir.unwrap_or_else(|| Path::new("."));
    let mut tmp = tempfile::NamedTempFile::new_in(dir)
        .map_err(|e| format!("writing {}: {e}", dest.display()))?;
    tmp.write_all(bytes)
        .map_err(|e| format!("writing {}: {e}", dest.display()))?;
    tmp.as_file()
        .sync_all()
        .map_err(|e| format!("writing {}: {e}", dest.display()))?;
    tmp.persist(dest)
        .map_err(|e| format!("writing {}: {}", dest.display(), e.error))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::time::{Duration, Instant};

    fn collect_until_done(w: &WorkerHandle, timeout: Duration) -> Vec<Event> {
        let start = Instant::now();
        let mut events = Vec::new();
        loop {
            let drained = w.drain();
            let done = drained.iter().any(|e| matches!(e, Event::Done));
            events.extend(drained);
            if done || start.elapsed() >= timeout {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        events
    }

    fn collect_until<F: Fn(&Event) -> bool>(
        w: &WorkerHandle,
        timeout: Duration,
        pred: F,
    ) -> Vec<Event> {
        let start = Instant::now();
        let mut events = Vec::new();
        loop {
            let drained = w.drain();
            let hit = drained.iter().any(&pred);
            events.extend(drained);
            if hit || start.elapsed() >= timeout {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        events
    }

    fn collect_until_dones(w: &WorkerHandle, wanted: usize, timeout: Duration) -> Vec<Event> {
        let start = Instant::now();
        let mut events = Vec::new();
        loop {
            events.extend(w.drain());
            let dones = events.iter().filter(|e| matches!(e, Event::Done)).count();
            if dones >= wanted || start.elapsed() >= timeout {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        events
    }

    fn paginated_count(events: &[Event]) -> Option<usize> {
        events.iter().find_map(|e| match e {
            Event::Paginated { page_count } => Some(*page_count),
            _ => None,
        })
    }

    fn page_datas(events: &[Event]) -> Vec<&Vec<u8>> {
        events
            .iter()
            .filter_map(|e| match e {
                Event::Page { data, .. } => Some(data),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn worker_handle_reports_thread_death() {
        // The app watchdog relies on is_alive(): a thread that
        // exited (or panicked) must report false, a live one true.
        let live = WorkerHandle::spawn();
        assert!(live.is_alive(), "fresh worker must be alive");
        let dead = WorkerHandle::spawn_exiting_for_test();
        let deadline = Instant::now() + Duration::from_secs(5);
        while dead.is_alive() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(!dead.is_alive(), "exited worker thread must report not-alive");
    }

    #[test]
    fn apply_with_no_book_open_still_ends_with_done() {
        // Regression (critical pairing leak): an Apply that arrives
        // with no engine open must still terminate with exactly one
        // bare Done. The app counts every Apply it sends; if this
        // Done is missing, `in_flight_runs` leaks and the UI wedges.
        let w = WorkerHandle::spawn();
        w.send(Command::Apply(ConvertSettings::default()));
        let events = collect_until_done(&w, Duration::from_secs(10));
        let dones = events.iter().filter(|e| matches!(e, Event::Done)).count();
        assert_eq!(dones, 1, "no-engine Apply must emit one Done: {events:?}");
        assert!(
            !events.iter().any(|e| matches!(e, Event::Error(_))),
            "bare Done carries no Error: {events:?}"
        );
    }

    #[test]
    fn apply_after_failed_open_still_ends_with_done() {
        // Regression (critical pairing leak, exact trigger): a
        // settings change during an Open that then fails must not
        // lose its Done. Open fails (missing file) -> Error+Done;
        // the queued Apply then has no engine and must still pair.
        let w = WorkerHandle::spawn();
        w.send(Command::Open(PathBuf::from("tests/fixtures/does-not-exist.epub")));
        let opened = collect_until_done(&w, Duration::from_secs(30));
        assert!(opened.iter().any(|e| matches!(e, Event::Error(_))), "{opened:?}");
        assert_eq!(
            opened.iter().filter(|e| matches!(e, Event::Done)).count(),
            1,
            "{opened:?}"
        );
        w.send(Command::Apply(ConvertSettings::default()));
        let applied = collect_until_done(&w, Duration::from_secs(10));
        assert_eq!(
            applied.iter().filter(|e| matches!(e, Event::Done)).count(),
            1,
            "Apply after failed Open must still end with Done: {applied:?}"
        );
    }

    #[test]
    fn export_all_without_prior_book_leaves_no_live_batch_book() {
        // Regression (fail-closed restore): ExportAll with no book
        // previously open must not leave the last batch book live in
        // the worker. A later Apply must be a bare Done (settings
        // stored only), never a silent conversion of the batch book.
        let dir = tempfile::tempdir().unwrap();
        let book = dir.path().join("book.epub");
        std::fs::copy("tests/fixtures/mini.epub", &book).unwrap();
        let zip_path = dir.path().join("books.zip");
        let w = WorkerHandle::spawn();
        w.send(Command::ExportAll {
            files: vec![book],
            zip_path,
            compress: false,
            settings: ConvertSettings::default(),
        });
        let batch = collect_until_export_all(&w, Duration::from_secs(120));
        assert!(
            batch.iter().any(|e| matches!(e, Event::ExportAllFinished { .. })),
            "batch must succeed: {batch:?}"
        );
        w.send(Command::Apply(ConvertSettings::default()));
        let applied = collect_until_done(&w, Duration::from_secs(30));
        assert_eq!(
            applied.iter().filter(|e| matches!(e, Event::Done)).count(),
            1,
            "Apply must pair with one Done: {applied:?}"
        );
        let ran_conversion = applied.iter().any(|e| matches!(e, Event::Opened { .. }))
            || applied.iter().any(|e| matches!(e, Event::Page { .. }))
            || applied.iter().any(|e| matches!(e, Event::Paginated { .. }));
        assert!(
            !ran_conversion,
            "batch book must not be live after ExportAll: {applied:?}"
        );
    }

    #[test]
    fn open_paginate_and_render_streams_pages() {
        let w = WorkerHandle::spawn();
        w.send(Command::Open(PathBuf::from("tests/fixtures/mini.epub")));
        let events = collect_until_done(&w, std::time::Duration::from_secs(60));
        assert!(events.iter().any(|e| matches!(e, Event::Opened { .. })));
        assert!(events
            .iter()
            .any(|e| matches!(e, Event::Paginated { page_count } if *page_count > 0)));
        let pages: Vec<_> = events
            .iter()
            .filter(|e| matches!(e, Event::Page { .. }))
            .collect();
        assert!(!pages.is_empty());
        // Fixture page 0 really renders content: decoded pixels must
        // include both dark text and light background.
        let first_page = match pages[0] {
            Event::Page { data, .. } => data,
            _ => unreachable!("filtered to Page events above"),
        };
        let img = crate::preview::page_bytes_to_color_image(first_page).unwrap();
        assert!(
            img.pixels.iter().any(|p| p.r() < 128),
            "fixture page 0 must contain dark pixels"
        );
        assert!(
            img.pixels.iter().any(|p| p.r() >= 128),
            "fixture page 0 must contain light pixels"
        );
    }

    #[test]
    fn cancel_stops_the_run() {
        let w = WorkerHandle::spawn();
        w.send(Command::Open(PathBuf::from("tests/fixtures/mini.epub")));
        w.send(Command::Cancel);
        let events = collect_until_done(&w, std::time::Duration::from_secs(60));
        assert!(events.iter().any(|e| matches!(e, Event::Done)));
    }

    #[test]
    fn apply_rerun_produces_two_bit_pages() {
        let w = WorkerHandle::spawn();
        w.send(Command::Open(PathBuf::from("tests/fixtures/mini.epub")));
        let _ = collect_until_done(&w, Duration::from_secs(60));

        let mut settings = ConvertSettings::default();
        settings.quality = Quality::TwoBit;
        settings.dither = true;
        settings.dither_strength = 0.8;
        settings.typography.font_size = 20;
        w.send(Command::Apply(settings));
        let events = collect_until_done(&w, Duration::from_secs(60));

        let page_count = paginated_count(&events).expect("rerun must paginate");
        assert!(page_count > 0);
        let pages = page_datas(&events);
        assert_eq!(pages.len(), page_count, "rerun must stream every page");
        assert!(
            pages.iter().all(|d| d.starts_with(b"XTH\0")),
            "2-bit rerun must produce XTH pages"
        );
    }

    #[test]
    fn dither_strength_affects_only_image_rects() {
        // Strength is real now (slider): inside the rect, 1.0 must
        // reproduce the true mid-gray coverage (dark fraction ~ mean)
        // more closely than 0.3; outside the rect both strengths must
        // be byte-identical plain quantization (text never dithers).
        let (w, h) = (32usize, 16usize);
        let mut base = vec![255u8; w * h];
        // Mid-gray (170) block = the "image rect" on the left half.
        for row in base.chunks_mut(w).take(8) {
            for p in row.iter_mut().take(16) {
                *p = 170;
            }
        }
        // Black text pixels on the right half (outside the rect).
        for i in 0..base.len() {
            if i % w >= 24 && i % 3 == 0 {
                base[i] = 0;
            }
        }
        let rects = vec![Rect { x: 0, y: 0, w: 16, h: 8 }];
        let run = |strength: f32| {
            let mut g = base.clone();
            dither_rects_only(&mut g, w, h, &rects, 2, strength);
            g
        };
        let lo = run(0.3);
        let hi = run(1.0);
        assert_ne!(lo, hi, "strength 0.3 vs 1.0 must differ inside rects");
        // Outside rects: identical at both strengths.
        for y in 0..h {
            for x in 16..w {
                assert_eq!(lo[y * w + x], hi[y * w + x], "outside rect at ({x},{y})");
            }
        }
        // Direction: true gray 170 ≈ 33% ink; full-strength FS gets
        // closer to that than the partial-strength diffusion.
        let dark_frac = |g: &[u8]| {
            g[..8 * w]
                .iter()
                .filter(|&&p| p < 128)
                .count() as f64
                / (8 * w) as f64
        };
        let (d_lo, d_hi) = (dark_frac(&lo), dark_frac(&hi));
        assert!(
            (d_hi - 1.0 / 3.0).abs() < (d_lo - 1.0 / 3.0).abs(),
            "full strength dark {d_hi:.3} must be closer to 1/3 than partial {d_lo:.3}"
        );
    }

    #[test]
    fn worker_dither_strength_changes_image_pages_not_text_pages() {
        // End-to-end on a book with a photographic cover (the mini
        // fixture's image is strength-invariant: its tones sit far
        // from the quantization thresholds). Gated on an env-var EPUB
        // path since the book is not in the repo; the synthetic
        // dither_rects_only test above covers the mechanism always.
        // XTC_TEST_DITHER_EPUB=<path to a photographic-cover epub>
        let Ok(epub) = std::env::var("XTC_TEST_DITHER_EPUB") else { return };
        let run_pages = |strength: f32| -> Vec<Vec<u8>> {
            let w = WorkerHandle::spawn();
            let mut s = ConvertSettings::default();
            s.dither = true;
            s.dither_strength = strength;
            w.send(Command::Apply(s));
            w.send(Command::Open(PathBuf::from(&epub)));
            let events = collect_until_done(&w, Duration::from_secs(120));
            page_datas(&events).into_iter().cloned().collect()
        };
        let lo = run_pages(0.3);
        let hi = run_pages(1.0);
        assert_eq!(lo.len(), hi.len(), "strength must not change pagination");
        assert!(lo.len() > 2, "need cover + text pages, got {}", lo.len());
        assert_ne!(lo[0], hi[0], "cover page must change with strength");
        // Text page (index 2, the copyright page) has no image rects:
        // byte-identical across strengths.
        assert_eq!(lo[2], hi[2], "text page must not change with strength");
    }

    #[test]
    fn cancel_then_open_still_streams_complete_run() {
        // Regression: a stale queued Cancel must not abort the next run.
        let w = WorkerHandle::spawn();
        w.send(Command::Cancel);
        w.send(Command::Open(PathBuf::from("tests/fixtures/mini.epub")));
        let events = collect_until_done(&w, Duration::from_secs(60));

        let page_count = paginated_count(&events).expect("open must paginate");
        assert!(page_count > 0);
        assert_eq!(
            page_datas(&events).len(),
            page_count,
            "run after Cancel must stream every page, got events: {events:?}"
        );
    }

    #[test]
    fn pending_applies_are_coalesced_to_newest() {
        let w = WorkerHandle::spawn();
        w.send(Command::Open(PathBuf::from("tests/fixtures/mini.epub")));
        // Queued while the Open run is in progress: only the newest
        // Apply (2-bit) may rerun, exactly once.
        for (quality, font_size) in [
            (Quality::OneBit, 18u16),
            (Quality::OneBit, 24u16),
            (Quality::TwoBit, 18u16),
        ] {
            let mut settings = ConvertSettings::default();
            settings.quality = quality;
            settings.typography.font_size = font_size;
            w.send(Command::Apply(settings));
        }
        // Terminal Dones: the open run, one per coalesced-away Apply
        // (two), and the single coalesced rerun.
        let events = collect_until_dones(&w, 4, Duration::from_secs(60));

        let paginated: Vec<usize> = events
            .iter()
            .filter_map(|e| match e {
                Event::Paginated { page_count } => Some(*page_count),
                _ => None,
            })
            .collect();
        assert_eq!(
            paginated.len(),
            2,
            "expected open run + one coalesced rerun, got {} paginations",
            paginated.len()
        );

        let first_done = events
            .iter()
            .position(|e| matches!(e, Event::Done))
            .unwrap();
        let rerun_pages = page_datas(&events[first_done + 1..]);
        assert_eq!(rerun_pages.len(), paginated[1]);
        assert!(rerun_pages.iter().all(|d| d.starts_with(b"XTH\0")));
    }

    #[test]
    fn export_with_no_pages_is_rejected() {
        let w = WorkerHandle::spawn();
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("none.xtc");
        w.send(Command::Export {
                    path: dest.clone(),
                    title_override: None,
                    author_override: None,
                });
        let events = collect_until(&w, Duration::from_secs(60), |e| {
            matches!(e, Event::Exported(_) | Event::Error(_))
        });
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::Error(m) if m == "no pages to export")),
            "{events:?}"
        );
        assert!(!dest.exists());
    }

    #[test]
    fn export_after_cancelled_rerun_keeps_last_complete_book() {
        // Regression: a cancelled/incomplete rerun must never leave a
        // truncated or format-mismatched set exportable. The last
        // COMPLETE run (1-bit here) remains the exportable one.
        let w = WorkerHandle::spawn();
        w.send(Command::Open(PathBuf::from("tests/fixtures/mini.epub")));
        let first = collect_until_done(&w, Duration::from_secs(60));
        let page_count = paginated_count(&first).expect("open must paginate");
        assert_eq!(page_datas(&first).len(), page_count);

        let mut settings = ConvertSettings::default();
        settings.quality = Quality::TwoBit;
        w.send(Command::Apply(settings));
        w.send(Command::Cancel);
        let _ = collect_until_done(&w, Duration::from_secs(60));

        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("mini.xtc");
        w.send(Command::Export {
                    path: dest.clone(),
                    title_override: None,
                    author_override: None,
                });
        let events = collect_until(&w, Duration::from_secs(60), |e| {
            matches!(e, Event::Exported(_) | Event::Error(_))
        });
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::Exported(p) if *p == dest)),
            "{events:?}"
        );
        let bytes = std::fs::read(&dest).unwrap();
        assert!(
            bytes.starts_with(b"XTC\0"),
            "export must use the completed run's 1-bit format, not the cancelled rerun's"
        );
        let exported_pages = u16::from_le_bytes([bytes[6], bytes[7]]) as usize;
        assert_eq!(exported_pages, page_count, "export must not be truncated");
    }

    #[test]
    fn xtcz_export_unwraps_to_xtc_bytes() {
        let w = WorkerHandle::spawn();
        w.send(Command::Open(PathBuf::from("tests/fixtures/mini.epub")));
        let _ = collect_until_done(&w, Duration::from_secs(60));

        let dir = tempfile::tempdir().unwrap();
        let xtc_path = dir.path().join("mini.xtc");
        let xtcz_path = dir.path().join("mini.xtcz");
        for dest in [&xtc_path, &xtcz_path] {
            w.send(Command::Export {
                    path: dest.clone(),
                    title_override: None,
                    author_override: None,
                });
            let events = collect_until(&w, Duration::from_secs(60), |e| {
                matches!(e, Event::Exported(_) | Event::Error(_))
            });
            assert!(
                events
                    .iter()
                    .any(|e| matches!(e, Event::Exported(p) if p == dest)),
                "{events:?}"
            );
        }

        let mut xtc = std::fs::read(&xtc_path).unwrap();
        let xtcz = std::fs::read(&xtcz_path).unwrap();
        assert!(xtc.starts_with(b"XTC\0"));
        assert!(xtcz.starts_with(b"XTZ4"));
        let mut unwrapped = xtc_core::xtcz::unwrap(&xtcz).unwrap();
        // Mask create_time (metadata block at 56, field at +240) so the
        // two exports compare equal even across a 1-second boundary.
        for bytes in [&mut xtc, &mut unwrapped] {
            if bytes.len() >= 56 + 244 {
                bytes[56 + 240..56 + 244].fill(0);
            }
        }
        assert_eq!(unwrapped, xtc);
    }

    #[test]
    fn export_embeds_export_time_title_author_overrides() {
        // Regression: an edit-then-immediate-export (no Apply/rerun in
        // between) must embed the edited metadata, not stale stored
        // settings or the book's original values.
        let w = WorkerHandle::spawn();
        w.send(Command::Open(PathBuf::from("tests/fixtures/mini.epub")));
        let _ = collect_until_done(&w, Duration::from_secs(60));

        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("edited.xtc");
        w.send(Command::Export {
            path: dest.clone(),
            title_override: Some("Edited Title".to_string()),
            author_override: Some("Edited Author".to_string()),
        });
        let events = collect_until(&w, Duration::from_secs(60), |e| {
            matches!(e, Event::Exported(_) | Event::Error(_))
        });
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::Exported(p) if *p == dest)),
            "{events:?}"
        );
        let bytes = std::fs::read(&dest).unwrap();
        // Metadata block at offset 56: title 128 bytes, author 64.
        let field = |start: usize, len: usize| -> String {
            let raw = &bytes[56 + start..56 + start + len];
            let end = raw.iter().position(|b| *b == 0).unwrap_or(raw.len());
            String::from_utf8_lossy(&raw[..end]).into_owned()
        };
        assert_eq!(field(0, 128), "Edited Title");
        assert_eq!(field(128, 64), "Edited Author");
    }

    /// Run the fixture once with `settings` applied before Open;
    /// return page 0 decoded as (width, height, gray pixels).
    fn run_first_page(settings: ConvertSettings) -> (usize, usize, Vec<u8>) {
        let w = WorkerHandle::spawn();
        w.send(Command::Apply(settings));
        w.send(Command::Open(PathBuf::from("tests/fixtures/mini.epub")));
        // Two Dones: the seed Apply's bare Done (no engine yet —
        // pairing is unconditional now) and the Open run's Done.
        let events = collect_until_dones(&w, 2, Duration::from_secs(60));
        let first = page_datas(&events)
            .first()
            .expect("run must stream page 0")
            .clone();
        let img = crate::preview::page_bytes_to_color_image(&first).unwrap();
        (
            img.size[0],
            img.size[1],
            img.pixels.iter().map(|p| p.r()).collect(),
        )
    }

    #[test]
    fn rotate_180_matches_index_mapping() {
        // 3x2 grid: rotation must map (x,y) -> (w-1-x, h-1-y).
        let mut gray = vec![1u8, 2, 3, 4, 5, 6];
        rotate_180(&mut gray);
        assert_eq!(gray, vec![6, 5, 4, 3, 2, 1]);
        let mut inv = vec![0u8, 255, 85];
        invert_gray(&mut inv);
        assert_eq!(inv, vec![255, 0, 170]);
        // Effective devices: 90/270 swap, 0/180 don't.
        assert_eq!((effective_device(Device::X4, 0).width, effective_device(Device::X4, 0).height), (480, 800));
        assert_eq!((effective_device(Device::X4, 1).width, effective_device(Device::X4, 1).height), (800, 480));
        assert_eq!((effective_device(Device::X4, 2).width, effective_device(Device::X4, 2).height), (480, 800));
        assert_eq!((effective_device(Device::X4, 3).width, effective_device(Device::X4, 3).height), (800, 480));
    }

    #[test]
    fn landscape_orientation_swaps_page_dims() {
        let mut s = ConvertSettings::default();
        s.orientation = 1;
        let (w, h, _) = run_first_page(s);
        assert_eq!((w, h), (800, 480), "90° must paginate at swapped X4 dims");
    }

    #[test]
    fn orientation_180_equals_rotated_0_render() {
        let (_, _, normal) = run_first_page(ConvertSettings::default());
        let mut s = ConvertSettings::default();
        s.orientation = 2;
        let (w, h, rotated) = run_first_page(s);
        assert_eq!((w, h), (480, 800));
        let expected: Vec<u8> = normal.iter().rev().copied().collect();
        assert_eq!(rotated, expected, "180° render must equal rotated 0° render");
        assert_ne!(rotated, normal, "fixture page is not 180°-symmetric");
    }

    #[test]
    fn negative_inverts_page_pixels() {
        let (_, _, normal) = run_first_page(ConvertSettings::default());
        let mut s = ConvertSettings::default();
        s.negative = true;
        let (_, _, inverted) = run_first_page(s);
        let expected: Vec<u8> = normal.iter().map(|p| 255 - p).collect();
        assert_eq!(inverted, expected, "negative page must decode inverted");
    }

    #[test]
    fn hyph_auto_resolution_uses_full_tag_then_primary() {
        assert_eq!(auto_hyph_language("en"), Some("en".into()));
        assert_eq!(auto_hyph_language("en-GB"), Some("en-gb".into()));
        assert_eq!(auto_hyph_language("en-US"), Some("en".into()));
        assert_eq!(auto_hyph_language("de_DE"), Some("de".into()));
        // Newly bundled codes (rho.sh pattern set) resolve too,
        // including full hyphenated tags matched exactly.
        assert_eq!(auto_hyph_language("sv-SE"), Some("sv".into()));
        assert_eq!(auto_hyph_language("pt-BR"), Some("pt-br".into()));
        assert_eq!(auto_hyph_language("tr"), Some("tr".into()));
        assert_eq!(auto_hyph_language("ja"), None);
        assert_eq!(auto_hyph_language(""), None);

        use crate::engine::HyphMode;
        // Dictionary + Auto + unsupported book language -> Off.
        let mut t = Typography {
            hyph_mode: HyphMode::Dictionary,
            ..Typography::default()
        };
        resolve_hyph_language(&mut t, "ja");
        assert_eq!(t.hyph_mode, HyphMode::Off);
        // Dictionary + Auto + supported -> resolved code.
        let mut t = Typography {
            hyph_mode: HyphMode::Dictionary,
            ..Typography::default()
        };
        resolve_hyph_language(&mut t, "fr-FR");
        assert_eq!(t.hyph_mode, HyphMode::Dictionary);
        assert_eq!(t.hyph_language_override.as_deref(), Some("fr"));
        // Explicit override wins over the book language.
        let mut t = Typography {
            hyph_mode: HyphMode::Dictionary,
            hyph_language_override: Some("de".to_string()),
            ..Typography::default()
        };
        resolve_hyph_language(&mut t, "fr");
        assert_eq!(t.hyph_language_override.as_deref(), Some("de"));
    }

    #[test]
    fn chapter_span_uses_top_level_chapter() {
        use crate::engine::TocEntry;
        let entry = |start_page: u16, depth: u8| TocEntry {
            title: format!("s{start_page}d{depth}"),
            start_page,
            depth,
        };
        // Part One (0) with sections at 2 and 5, Part Two at 9.
        let toc = vec![entry(0, 0), entry(2, 1), entry(5, 1), entry(9, 0)];
        assert_eq!(chapter_span_for_page(&toc, 0, 12), Some((0, 8)));
        assert_eq!(chapter_span_for_page(&toc, 5, 12), Some((0, 8)), "top-level span, not subchapter");
        assert_eq!(chapter_span_for_page(&toc, 8, 12), Some((0, 8)));
        assert_eq!(chapter_span_for_page(&toc, 9, 12), Some((9, 11)));
        assert_eq!(chapter_span_for_page(&toc, 11, 12), Some((9, 11)));
        assert_eq!(chapter_starts0(&toc), vec![0, 2, 5, 9], "ticks flatten all entries");
        // Before the first top-level chapter / empty TOC: no span.
        let toc2 = vec![entry(3, 0), entry(9, 0)];
        assert_eq!(chapter_span_for_page(&toc2, 1, 12), None);
        assert_eq!(chapter_span_for_page(&toc2, 3, 12), Some((3, 8)));
        assert_eq!(chapter_span_for_page(&[], 0, 12), None);
        assert_eq!(chapter_starts0(&[]), Vec::<usize>::new());
    }

    #[test]
    fn progress_bar_on_draws_bar_reserves_margin_and_hides_on_cover() {
        // End-to-end: defaults ON (hide-on-cover, bottom, 28px bar
        // reserved over the 20px margin) vs OFF. Page 80 height;
        // band rows are 772..800, center line row 786 (defaults).
        fn run_all(settings: ConvertSettings) -> Vec<Vec<u8>> {
            let w = WorkerHandle::spawn();
            w.send(Command::Apply(settings));
            w.send(Command::Open(PathBuf::from("tests/fixtures/mini.epub")));
            // Two Dones: seed Apply's bare Done + Open run's Done.
            let events = collect_until_dones(&w, 2, Duration::from_secs(60));
            page_datas(&events).into_iter().cloned().collect()
        }
        fn decode(data: &[u8]) -> Vec<u8> {
            xtc_core::decode::decode_page(data).unwrap().pixels
        }
        fn longest_dark_run(pixels: &[u8], width: usize, y: usize) -> usize {
            let (mut best, mut cur) = (0usize, 0usize);
            for x in 0..width {
                if pixels[y * width + x] < 128 {
                    cur += 1;
                    best = best.max(cur);
                } else {
                    cur = 0;
                }
            }
            best
        }

        let on_pages = run_all(ConvertSettings::default());
        let mut off_settings = ConvertSettings::default();
        off_settings.progress.enabled = false;
        let off_pages = run_all(off_settings);
        assert!(!on_pages.is_empty() && !off_pages.is_empty());
        // Reserved bottom margin can only keep or increase pages.
        assert!(
            on_pages.len() >= off_pages.len(),
            "progress ON pages {} must be >= OFF {} (reserved margin)",
            on_pages.len(),
            off_pages.len()
        );

        // Later text page (index 2 when present): ON draws the book
        // line as a long continuous dark run on the center row;
        // OFF has no such run in the reserved band rows.
        let idx = if on_pages.len() > 2 { 2 } else { on_pages.len() - 1 };
        let on_img = decode(&on_pages[idx]);
        let on_run = longest_dark_run(&on_img, 480, 786);
        assert!(on_run > 150, "progress line run on page {} must be long, got {on_run}", idx + 1);
        let off_idx = idx.min(off_pages.len() - 1);
        let off_img = decode(&off_pages[off_idx]);
        let off_run = longest_dark_run(&off_img, 480, 786);
        assert!(off_run < 50, "no progress line when OFF, got run {off_run}");

        // Page 0 (cover) with hide-on-cover: no continuous bar line.
        let cover = decode(&on_pages[0]);
        let cover_run = longest_dark_run(&cover, 480, 786);
        assert!(cover_run < 150, "cover page must have no bar line, got run {cover_run}");
        eprintln!(
            "PROGRESS pages_on={} pages_off={} later_run_on={} later_run_off={} cover_run={}",
            on_pages.len(),
            off_pages.len(),
            on_run,
            off_run,
            cover_run
        );
    }

    #[test]
    fn progress_footer_on_real_book_writes_band_png() {
        // Env-gated readability check (XTC_TEST_PROGRESS_EPUB=<path>):
        // convert a real book with progress defaults ON (and OFF for
        // the page-count delta), then write page 20's bottom band
        // (and the full page) as grayscale PNGs under
        // parity-out/readability/ for eyeball comparison with
        // rho.sh's footer format ("20/<total> ... <pct>%").
        let Ok(epub) = std::env::var("XTC_TEST_PROGRESS_EPUB") else {
            return;
        };
        fn run_book(epub: &str, settings: ConvertSettings) -> (Vec<Vec<u8>>, Vec<TocChapter>) {
            let w = WorkerHandle::spawn();
            w.send(Command::Apply(settings));
            w.send(Command::Open(PathBuf::from(epub)));
            let events = collect_until_done(&w, Duration::from_secs(300));
            let toc = events.iter().find_map(|e| match e {
                Event::Opened { toc, .. } => Some(toc.clone()),
                _ => None,
            });
            (
                page_datas(&events).into_iter().cloned().collect(),
                toc.expect("run must emit Opened"),
            )
        }
        // Minimal stored-block PNG writer (grayscale, 8-bit) so the
        // check needs no extra dependency.
        fn write_png_gray(path: &std::path::Path, width: usize, pixels: &[u8]) {
            fn crc32(bytes: &[u8]) -> u32 {
                let mut crc = 0xffff_ffffu32;
                for &b in bytes {
                    crc ^= u32::from(b);
                    for _ in 0..8 {
                        crc = if crc & 1 != 0 {
                            (crc >> 1) ^ 0xedb8_8320
                        } else {
                            crc >> 1
                        };
                    }
                }
                crc ^ 0xffff_ffff
            }
            fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
                out.extend_from_slice(&(data.len() as u32).to_be_bytes());
                out.extend_from_slice(kind);
                out.extend_from_slice(data);
                let mut crc_data = kind.to_vec();
                crc_data.extend_from_slice(data);
                out.extend_from_slice(&crc32(&crc_data).to_be_bytes());
            }
            let height = pixels.len() / width;
            let mut raw: Vec<u8> = Vec::with_capacity((width + 1) * height);
            for row in pixels.chunks_exact(width) {
                raw.push(0);
                raw.extend_from_slice(row);
            }
            // Adler-32 of the raw scanlines (mod 65521).
            let (mut a, mut b) = (1u32, 0u32);
            for &byte in &raw {
                a = (a + u32::from(byte)) % 65_521;
                b = (b + a) % 65_521;
            }
            let adler = (b << 16) | a;
            let mut zlib: Vec<u8> = vec![0x78, 0x01];
            let mut blocks = raw.chunks(65_535).peekable();
            loop {
                let block = blocks.next().unwrap_or(&[]);
                let last = blocks.peek().is_none();
                zlib.push(if last { 1 } else { 0 });
                #[allow(clippy::cast_possible_truncation)]
                let len = block.len() as u16;
                zlib.extend_from_slice(&len.to_le_bytes());
                zlib.extend_from_slice(&(!len).to_le_bytes());
                zlib.extend_from_slice(block);
                if last {
                    break;
                }
            }
            zlib.extend_from_slice(&adler.to_be_bytes());
            let mut png: Vec<u8> = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
            let mut ihdr: Vec<u8> = Vec::new();
            ihdr.extend_from_slice(&(width as u32).to_be_bytes());
            ihdr.extend_from_slice(&(height as u32).to_be_bytes());
            ihdr.extend_from_slice(&[8, 0, 0, 0, 0]);
            chunk(&mut png, b"IHDR", &ihdr);
            chunk(&mut png, b"IDAT", &zlib);
            chunk(&mut png, b"IEND", &[]);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, &png).unwrap();
        }

        let (on_pages, toc) = run_book(&epub, ConvertSettings::default());
        let mut off_settings = ConvertSettings::default();
        off_settings.progress.enabled = false;
        let (off_pages, _) = run_book(&epub, off_settings);
        assert!(on_pages.len() > 20, "book must have >20 pages, got {}", on_pages.len());
        assert!(
            on_pages.len() >= off_pages.len(),
            "reserved progress margin must not shrink pagination: on={} off={}",
            on_pages.len(),
            off_pages.len()
        );
        let total = on_pages.len();
        let img = xtc_core::decode::decode_page(&on_pages[19]).unwrap();
        assert_eq!((img.width, img.height), (480, 800));
        let width = img.width as usize;
        let band_dark: usize = img.pixels[772 * width..]
            .iter()
            .filter(|&&p| p < 128)
            .count();
        let mut longest_run = 0usize;
        let mut run = 0usize;
        for x in 0..width {
            if img.pixels[786 * width + x] < 128 {
                run += 1;
                longest_run = longest_run.max(run);
            } else {
                run = 0;
            }
        }
        assert!(band_dark > 200, "page 20 band must contain the bar, dark={band_dark}");
        assert!(longest_run > 150, "page 20 book line must be a long run, got {longest_run}");
        // Expected footer texts under defaults for page 20 (index 19).
        let raw_toc: Vec<TocEntry> = toc
            .iter()
            .map(|c| TocEntry {
                title: c.title.clone(),
                start_page: c.start_page.saturating_sub(1),
                depth: c.depth,
            })
            .collect();
        let left = chapter_span_for_page(&raw_toc, 19, total).map(|(s, e)| {
            format!("{}/{}", 19 - s + 1, e - s + 1)
        });
        let right = format!("20/{total}  {}%", (20.0 / total as f32 * 100.0).round() as i64);
        eprintln!(
            "PROGRESS_BOOK pages_on={} pages_off={} band_dark={} line_run={} left_expected={left:?} right_expected={right:?} toc_len={}",
            on_pages.len(),
            off_pages.len(),
            band_dark,
            longest_run,
            toc.len()
        );
        let dir = std::path::Path::new("parity-out/readability");
        write_png_gray(&dir.join("animal-farm-p20-bottom.png"), width, &img.pixels[772 * width..]);
        write_png_gray(&dir.join("animal-farm-p20-full.png"), width, &img.pixels);
    }

    #[test]
    fn superseded_open_aborts_before_streaming_complete_set() {
        // Regression (final review I1b): a newer queued Open supersedes
        // the run ahead of it in the FIFO. The superseded run must abort
        // (its Done arrives after FEWER pages than it paginated) instead
        // of completing and swapping the exportable book underneath the
        // newer run, and the newer run must then stream completely.
        let w = WorkerHandle::spawn();
        w.send(Command::Open(PathBuf::from("tests/fixtures/mini.epub")));
        w.send(Command::Open(PathBuf::from("tests/fixtures/mini.epub")));
        let events = collect_until_dones(&w, 2, Duration::from_secs(60));

        let paginated: Vec<usize> = events
            .iter()
            .filter_map(|e| match e {
                Event::Paginated { page_count } => Some(*page_count),
                _ => None,
            })
            .collect();
        assert_eq!(paginated.len(), 2, "both opens must paginate");
        let first_done = events
            .iter()
            .position(|e| matches!(e, Event::Done))
            .expect("first run must end with Done");
        let superseded_pages = page_datas(&events[..first_done]).len();
        assert!(
            superseded_pages < paginated[0],
            "superseded run streamed {superseded_pages} of {} pages; \
             it must abort as soon as the newer run is queued",
            paginated[0]
        );
        assert_eq!(
            page_datas(&events[first_done + 1..]).len(),
            paginated[1],
            "the newer (superseding) run must stream every page"
        );
    }

    #[test]
    fn clear_book_drops_exportable_snapshot() {
        let w = WorkerHandle::spawn();
        w.send(Command::Open(PathBuf::from("tests/fixtures/mini.epub")));
        let _ = collect_until_done(&w, Duration::from_secs(60));
        w.send(Command::ClearBook);
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("gone.xtc");
        w.send(Command::Export {
            path: dest.clone(),
            title_override: None,
            author_override: None,
        });
        let events = collect_until(&w, Duration::from_secs(60), |e| {
            matches!(e, Event::Exported(_) | Event::Error(_))
        });
        assert!(
            events.iter().any(|e| matches!(e, Event::Error(m) if m == "no pages to export")),
            "cleared book must not be exportable: {events:?}"
        );
        assert!(!dest.exists());
    }

    fn collect_until_export_all(w: &WorkerHandle, timeout: Duration) -> Vec<Event> {
        collect_until(w, timeout, |e| {
            matches!(e, Event::ExportAllFinished { .. } | Event::Error(_))
        })
    }

    fn zip_entry_names_and_xtc_ok(zip_path: &std::path::Path) -> Vec<String> {
        let bytes = std::fs::read(zip_path).unwrap();
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        let mut names = Vec::new();
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i).unwrap();
            names.push(entry.name().to_string());
            let mut data = Vec::new();
            std::io::Read::read_to_end(&mut entry, &mut data).unwrap();
            assert!(data.starts_with(b"XTC\0"), "entry {} must be an XTC container", names.last().unwrap());
            let page_count = u16::from_le_bytes([data[6], data[7]]);
            assert!(page_count > 0, "entry {} must have pages", names.last().unwrap());
        }
        names
    }

    #[test]
    fn export_cancelled_before_write_leaves_no_file() {
        // Single Export must be cancellable (it can sit in the
        // compress/write phases for seconds on a large book): the
        // Cancel button sends Command::Cancel, which targets the
        // Export's run id; the worker honors it before writing and
        // ends with Error("Export cancelled") — no file left behind.
        // Deterministic: send() records the cancellation
        // synchronously, so sending Cancel right after Export (same
        // thread) guarantees the worker sees it when it dequeues.
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("book.xtc");
        let w = WorkerHandle::spawn();
        w.send(Command::Open(PathBuf::from("tests/fixtures/mini.epub")));
        let opened = collect_until_done(&w, Duration::from_secs(60));
        assert!(
            opened.iter().any(|e| matches!(e, Event::Page { .. })),
            "setup: book must convert: {opened:?}"
        );
        w.send(Command::Export {
            path: dest.clone(),
            title_override: None,
            author_override: None,
        });
        w.send(Command::Cancel);
        let events = collect_until(&w, Duration::from_secs(30), |e| {
            matches!(e, Event::Exported(_) | Event::Error(_))
        });
        assert!(
            events
                .iter()
                .any(|e| matches!(e, Event::Error(m) if m.to_lowercase().contains("cancel"))),
            "cancelled export must end with a cancel Error: {events:?}"
        );
        assert!(
            !events.iter().any(|e| matches!(e, Event::Exported(_))),
            "cancelled export must not report success: {events:?}"
        );
        assert!(!dest.exists(), "cancelled export must leave no file");
    }

    #[test]
    fn export_all_uses_explicit_settings_snapshot_not_stored() {
        // Regression (stale-settings batch): the batch must convert
        // with the settings snapshot carried in the command (built
        // from the panel at send time), NOT the worker's stored
        // settings — a panel change made inside the debounce window
        // (or while the save picker is open) must not be silently
        // excluded from every book in the ZIP. Stored settings here
        // are 1-bit; the command snapshot demands 2-bit, so entries
        // must come out .xtch.
        let dir = tempfile::tempdir().unwrap();
        let book = dir.path().join("book.epub");
        std::fs::copy("tests/fixtures/mini.epub", &book).unwrap();
        let zip_path = dir.path().join("books.zip");
        let w = WorkerHandle::spawn();
        // Stored settings: defaults (1-bit), via a bare Apply.
        w.send(Command::Apply(ConvertSettings::default()));
        let seeded = collect_until_dones(&w, 1, Duration::from_secs(10));
        assert_eq!(
            seeded.iter().filter(|e| matches!(e, Event::Done)).count(),
            1,
            "{seeded:?}"
        );
        let mut snapshot = ConvertSettings::default();
        snapshot.quality = Quality::TwoBit;
        w.send(Command::ExportAll {
            files: vec![book],
            zip_path: zip_path.clone(),
            compress: false,
            settings: snapshot,
        });
        let events = collect_until_export_all(&w, Duration::from_secs(120));
        assert!(
            events.iter().any(|e| matches!(e, Event::ExportAllFinished { .. })),
            "batch must succeed: {events:?}"
        );
        let bytes = std::fs::read(&zip_path).unwrap();
        let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        let entry = archive.by_index(0).unwrap();
        assert!(
            entry.name().ends_with(".xtch"),
            "batch must use the command snapshot (2-bit .xtch), got {}",
            entry.name()
        );
    }

    #[test]
    fn export_all_two_books_zip_parseable_and_quiet() {
        let dir = tempfile::tempdir().unwrap();
        let a = dir.path().join("a.epub");
        let b = dir.path().join("b.epub");
        std::fs::copy("tests/fixtures/mini.epub", &a).unwrap();
        std::fs::copy("tests/fixtures/mini.epub", &b).unwrap();
        let zip_path = dir.path().join("books.zip");
        let w = WorkerHandle::spawn();
        w.send(Command::ExportAll {
            files: vec![a, b],
            zip_path: zip_path.clone(),
            compress: false,
            settings: ConvertSettings::default(),
        });
        let events = collect_until_export_all(&w, Duration::from_secs(120));
        let finished = events.iter().find_map(|e| match e {
            Event::ExportAllFinished { zip_path, succeeded, failures } => {
                Some((zip_path.clone(), *succeeded, failures.clone()))
            }
            _ => None,
        }).expect("ExportAll must finish");
        assert_eq!(finished.0, zip_path);
        assert_eq!(finished.1, 2);
        assert!(finished.2.is_empty(), "failures: {:?}", finished.2);
        assert!(
            !events.iter().any(|e| matches!(e, Event::Opened { .. } | Event::Page { .. } | Event::Paginated { .. } | Event::Done)),
            "batch conversion must be quiet: {events:?}"
        );
        let names = zip_entry_names_and_xtc_ok(&zip_path);
        assert_eq!(names.len(), 2, "zip must hold both books: {names:?}");
        assert_ne!(names[0], names[1], "duplicate titles must be disambiguated: {names:?}");
        assert!(names[1].contains(" (2)"), "second entry gets (2) suffix: {names:?}");
    }

    #[test]
    fn export_all_tolerates_bad_file() {
        let dir = tempfile::tempdir().unwrap();
        let good1 = dir.path().join("good1.epub");
        let bad = dir.path().join("bad.epub");
        let good2 = dir.path().join("good2.epub");
        std::fs::copy("tests/fixtures/mini.epub", &good1).unwrap();
        // NOTE: plain text named .epub actually OPENS in crengine
        // (text fallback), so the deterministic bad file is a
        // missing path.
        std::fs::copy("tests/fixtures/mini.epub", &good2).unwrap();
        let zip_path = dir.path().join("books.zip");
        let w = WorkerHandle::spawn();
        w.send(Command::ExportAll {
            files: vec![good1, bad, good2],
            zip_path: zip_path.clone(),
            compress: false,
            settings: ConvertSettings::default(),
        });
        let events = collect_until_export_all(&w, Duration::from_secs(120));
        let (succeeded, failures) = events.iter().find_map(|e| match e {
            Event::ExportAllFinished { succeeded, failures, .. } => Some((*succeeded, failures.clone())),
            _ => None,
        }).expect("batch with successes must finish, not error");
        assert_eq!(succeeded, 2);
        assert_eq!(failures.len(), 1, "one failure collected: {failures:?}");
        assert!(failures[0].contains("bad.epub"), "{failures:?}");
        let names = zip_entry_names_and_xtc_ok(&zip_path);
        assert_eq!(names.len(), 2);
    }

    #[test]
    fn export_all_zero_successes_errors_and_leaves_no_zip() {
        let dir = tempfile::tempdir().unwrap();
        let bad = dir.path().join("bad.epub"); // intentionally not created
        let zip_path = dir.path().join("books.zip");
        let w = WorkerHandle::spawn();
        w.send(Command::ExportAll {
            files: vec![bad],
            zip_path: zip_path.clone(),
            compress: false,
            settings: ConvertSettings::default(),
        });
        let events = collect_until_export_all(&w, Duration::from_secs(120));
        assert!(events.iter().any(|e| matches!(e, Event::Error(_))), "{events:?}");
        assert!(!events.iter().any(|e| matches!(e, Event::ExportAllFinished { .. })));
        assert!(!zip_path.exists(), "no zip may be left behind");
        let leftovers: Vec<String> = std::fs::read_dir(dir.path()).unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "temp files left behind: {leftovers:?}");
    }

    #[test]
    fn export_all_cancel_leaves_no_zip_or_temp() {
        let dir = tempfile::tempdir().unwrap();
        let mut files = Vec::new();
        for i in 0..8 {
            let p = dir.path().join(format!("book{i}.epub"));
            std::fs::copy("tests/fixtures/mini.epub", &p).unwrap();
            files.push(p);
        }
        let zip_path = dir.path().join("books.zip");
        let w = WorkerHandle::spawn();
        w.send(Command::ExportAll {
            files,
            zip_path: zip_path.clone(),
            compress: false,
            settings: ConvertSettings::default(),
        });
        w.send(Command::Cancel);
        let events = collect_until_export_all(&w, Duration::from_secs(120));
        assert!(events.iter().any(|e| matches!(e, Event::Error(_))), "cancel must be terminal Error: {events:?}");
        assert!(!zip_path.exists(), "cancelled batch must not leave a zip");
        let leftovers: Vec<String> = std::fs::read_dir(dir.path()).unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp-"))
            .collect();
        assert!(leftovers.is_empty(), "temp files left behind: {leftovers:?}");
    }

    fn tmp_leftovers(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp"))
            .collect();
        names.sort();
        names
    }

    #[cfg(windows)]
    fn try_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
        std::os::windows::fs::symlink_file(target, link)
    }

    #[cfg(unix)]
    fn try_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
        std::os::unix::fs::symlink(target, link)
    }

    #[cfg(not(any(windows, unix)))]
    fn try_symlink(_target: &Path, _link: &Path) -> std::io::Result<()> {
        Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "symlinks unsupported"))
    }

    #[test]
    fn write_temp_then_rename_replaces_existing_dest() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("book.xtc");
        std::fs::write(&dest, b"old-good-export").unwrap();
        write_temp_then_rename(&dest, b"new-export").unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"new-export");
        assert_eq!(tmp_leftovers(dir.path()), Vec::<String>::new());
    }

    #[test]
    fn write_temp_then_rename_failure_preserves_dest_and_leaves_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        // Deterministic failure: dest is an existing non-empty directory,
        // so rename onto it cannot succeed. Previous "dest" contents must
        // survive and no temp file may be left behind.
        let dest = dir.path().join("book.xtc");
        std::fs::create_dir(&dest).unwrap();
        std::fs::write(dest.join("keep.txt"), b"keep-me").unwrap();
        assert!(write_temp_then_rename(&dest, b"new-export").is_err());
        assert!(dest.is_dir());
        assert_eq!(std::fs::read(dest.join("keep.txt")).unwrap(), b"keep-me");
        assert_eq!(tmp_leftovers(dir.path()), Vec::<String>::new());

        // Second deterministic failure: parent path is a regular file.
        let dir2 = tempfile::tempdir().unwrap();
        let blocker = dir2.path().join("blocker");
        std::fs::write(&blocker, b"blocker-content").unwrap();
        let dest2 = blocker.join("book.xtc");
        assert!(write_temp_then_rename(&dest2, b"new-export").is_err());
        assert_eq!(std::fs::read(&blocker).unwrap(), b"blocker-content");
        assert_eq!(tmp_leftovers(dir2.path()), Vec::<String>::new());
    }

    #[test]
    fn write_temp_then_rename_ignores_preplanted_predictable_tmp_dirs() {
        // Pre-planting every plausible legacy temp name as a directory
        // must not break the export: the temp name must not be the
        // predictable `.{name}.tmp-{pid}-{counter}`.
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("book.xtc");
        let pid = std::process::id();
        for i in 0..64 {
            std::fs::create_dir(dir.path().join(format!(".book.xtc.tmp-{pid}-{i}"))).unwrap();
        }
        write_temp_then_rename(&dest, b"new-export").unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"new-export");
    }

    #[test]
    fn write_temp_then_rename_does_not_clobber_preplanted_predictable_tmp_files() {
        // Pre-planted regular files at every plausible legacy temp name
        // must be left untouched (the old code truncates+renames one).
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("book.xtc");
        let pid = std::process::id();
        let mut planted = Vec::new();
        for i in 0..64 {
            let p = dir.path().join(format!(".book.xtc.tmp-{pid}-{i}"));
            std::fs::write(&p, format!("planted-{i}")).unwrap();
            planted.push(p);
        }
        write_temp_then_rename(&dest, b"new-export").unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"new-export");
        for (i, p) in planted.iter().enumerate() {
            assert_eq!(
                std::fs::read(p).unwrap_or_default(),
                format!("planted-{i}").into_bytes(),
                "pre-planted file {p:?} was clobbered/consumed"
            );
        }
    }

    #[test]
    fn write_temp_then_rename_does_not_follow_preplanted_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let victim = dir.path().join("victim.txt");
        std::fs::write(&victim, b"victim-content").unwrap();
        let probe = dir.path().join(".probe-link");
        if let Err(e) = try_symlink(&victim, &probe) {
            eprintln!(
                "symlink creation not permitted on this machine ({e}); \
                 planted-symlink assertions skipped (relied on pre-planted file/dir tests instead)"
            );
            return;
        }
        let _ = std::fs::remove_file(&probe);
        let dest = dir.path().join("book.xtc");
        let pid = std::process::id();
        for i in 0..64 {
            let link = dir.path().join(format!(".book.xtc.tmp-{pid}-{i}"));
            try_symlink(&victim, &link).unwrap();
        }
        write_temp_then_rename(&dest, b"new-export").unwrap();
        assert_eq!(std::fs::read(&victim).unwrap(), b"victim-content");
        assert_eq!(std::fs::read(&dest).unwrap(), b"new-export");
    }

    #[test]
    fn rename_into_place_failure_preserves_dest_and_removes_tmp() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = dir.path().join("tmpfile");
        std::fs::write(&tmp, b"zip-bytes").unwrap();
        let dest = dir.path().join("books.zip");
        std::fs::create_dir(&dest).unwrap();
        std::fs::write(dest.join("keep.txt"), b"keep-me").unwrap();
        assert!(rename_into_place(&tmp, &dest).is_err());
        assert!(dest.is_dir());
        assert_eq!(std::fs::read(dest.join("keep.txt")).unwrap(), b"keep-me");
        assert!(!tmp.exists(), "temp must be removed on failure");
    }

    #[test]
    fn rename_into_place_replaces_existing_file() {
        let dir = tempfile::tempdir().unwrap();
        let tmp = dir.path().join("tmpfile");
        std::fs::write(&tmp, b"zip-bytes").unwrap();
        let dest = dir.path().join("books.zip");
        std::fs::write(&dest, b"old-zip").unwrap();
        rename_into_place(&tmp, &dest).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"zip-bytes");
        assert!(!tmp.exists());
    }
}
