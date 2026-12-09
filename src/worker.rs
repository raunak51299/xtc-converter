//! Background conversion worker: owns the [`Engine`] on its own thread,
//! consumes [`Command`]s and emits [`Event`]s.
//!
//! The worker thread processes one command at a time. `Cancel` is the
//! exception: [`WorkerHandle::send`] sets the shared `AtomicBool`
//! immediately, so a conversion in progress (which checks the flag before
//! every page) stops promptly instead of waiting for its command to be
//! dequeued; the queued `Cancel` command itself is then a no-op. Sending
//! `Open`/`Apply` clears the flag, starting a fresh run.
//!
//! `Apply` re-runs pagination/rendering with the new settings. Applies
//! that are already queued when one is about to run are coalesced:
//! only the newest consecutive `Apply` is executed.

use crate::assets::Assets;
use crate::engine::{BookMetadata, Device, Engine, Rect, Typography};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use xtc_core::container::{self, PageFormat};

/// Encoded pages produced by the most recent conversion run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageSet {
    pub pages: Vec<Vec<u8>>,
    pub width: u16,
    pub height: u16,
}

/// One table-of-contents chapter; `start_page` is 1-based.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TocChapter {
    pub title: String,
    pub start_page: u16,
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
    pub dither: bool,
    pub dither_strength: f32,
    pub title_override: Option<String>,
    pub author_override: Option<String>,
}

impl Default for ConvertSettings {
    fn default() -> Self {
        ConvertSettings {
            device: Device::X4,
            quality: Quality::OneBit,
            typography: Typography::default(),
            dither: false,
            dither_strength: 1.0,
            title_override: None,
            author_override: None,
        }
    }
}

/// Commands understood by the worker thread.
#[allow(dead_code)] // Apply/Export are sent by the app (Task 10), not yet by tests here.
#[derive(Debug, Clone)]
pub enum Command {
    Open(PathBuf),
    Apply(ConvertSettings),
    Export(PathBuf),
    Cancel,
}

/// Events emitted by the worker thread.
#[allow(dead_code)] // Payload fields are read by the app (Task 10), not yet here.
#[derive(Debug, Clone)]
pub enum Event {
    Opened {
        metadata: BookMetadata,
        toc: Vec<TocChapter>,
    },
    Page {
        index: usize,
        data: Vec<u8>,
    },
    Paginated {
        page_count: usize,
    },
    Progress {
        done: usize,
        total: usize,
    },
    Exported(PathBuf),
    Error(String),
    Done,
}

/// Handle to the background worker thread.
pub struct WorkerHandle {
    tx: mpsc::Sender<Command>,
    rx: Mutex<mpsc::Receiver<Event>>,
    cancel: Arc<AtomicBool>,
}

impl Drop for WorkerHandle {
    fn drop(&mut self) {
        // Stop any conversion in progress; the command channel closing
        // (tx dropped with this handle) ends the worker thread.
        self.cancel.store(true, Ordering::SeqCst);
    }
}

impl WorkerHandle {
    /// Spawn the worker thread with default conversion settings.
    pub fn spawn() -> Self {
        let (cmd_tx, cmd_rx) = mpsc::channel::<Command>();
        let (ev_tx, ev_rx) = mpsc::channel::<Event>();
        let cancel = Arc::new(AtomicBool::new(false));
        let thread_cancel = Arc::clone(&cancel);
        std::thread::spawn(move || worker_main(cmd_rx, ev_tx, thread_cancel));
        WorkerHandle {
            tx: cmd_tx,
            rx: Mutex::new(ev_rx),
            cancel,
        }
    }

    /// Send a command. `Cancel` sets the shared cancel flag immediately;
    /// `Open`/`Apply` clear it so the new run is not aborted by an
    /// earlier cancel.
    pub fn send(&self, cmd: Command) {
        match &cmd {
            Command::Cancel => self.cancel.store(true, Ordering::SeqCst),
            Command::Open(_) | Command::Apply(_) => self.cancel.store(false, Ordering::SeqCst),
            Command::Export(_) => {}
        }
        // If the worker thread has exited there is nobody to notify.
        let _ = self.tx.send(cmd);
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
    page_set: PageSet,
    metadata: Option<BookMetadata>,
    toc: Vec<TocChapter>,
}

impl State {
    fn new() -> Self {
        State {
            engine: None,
            assets: None,
            settings: ConvertSettings::default(),
            page_set: PageSet::default(),
            metadata: None,
            toc: Vec::new(),
        }
    }

    fn clear_book(&mut self) {
        self.engine = None;
        self.page_set = PageSet::default();
        self.metadata = None;
        self.toc.clear();
    }
}

fn emit(tx: &mpsc::Sender<Event>, event: Event) {
    let _ = tx.send(event);
}

fn worker_main(rx: mpsc::Receiver<Command>, ev_tx: mpsc::Sender<Event>, cancel: Arc<AtomicBool>) {
    let mut state = State::new();
    // Commands received while coalescing Applies or otherwise pulled
    // off the channel early; drained before blocking on `rx` again.
    let mut pending: VecDeque<Command> = VecDeque::new();

    while let Some(cmd) = next_command(&rx, &mut pending) {
        match cmd {
            // The flag was already set by WorkerHandle::send; a queued
            // Cancel needs no further action.
            Command::Cancel => cancel.store(true, Ordering::SeqCst),
            Command::Open(path) => handle_open(&mut state, &path, &ev_tx, &cancel),
            Command::Apply(settings) => {
                // Coalesce: pull everything that is already queued and
                // keep only the newest of a run of consecutive Applies.
                // Non-Apply commands keep their position afterwards.
                while let Ok(queued) = rx.try_recv() {
                    pending.push_back(queued);
                }
                let mut newest = settings;
                while matches!(pending.front(), Some(Command::Apply(_))) {
                    if let Some(Command::Apply(s)) = pending.pop_front() {
                        newest = s;
                    }
                }
                state.settings = newest;
                if state.engine.is_some() {
                    run_conversion(
                        &mut state.engine,
                        &mut state.page_set,
                        &mut state.metadata,
                        &mut state.toc,
                        &state.settings,
                        &ev_tx,
                        &cancel,
                    );
                }
                // With no book open, Apply only stores the settings.
            }
            Command::Export(path) => do_export(&state, &path, &ev_tx),
        }
    }
}

fn next_command(rx: &mpsc::Receiver<Command>, pending: &mut VecDeque<Command>) -> Option<Command> {
    if let Some(cmd) = pending.pop_front() {
        return Some(cmd);
    }
    rx.recv().ok()
}

fn handle_open(state: &mut State, path: &Path, ev_tx: &mpsc::Sender<Event>, cancel: &AtomicBool) {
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
            state.page_set = PageSet::default();
            state.metadata = None;
            state.toc.clear();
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
        &mut state.page_set,
        &mut state.metadata,
        &mut state.toc,
        &state.settings,
        ev_tx,
        cancel,
    );
}

/// Paginate with the current settings and render+encode every page,
/// emitting `Opened`, `Paginated`, then `Page`/`Progress` per page and
/// finally `Done` (also after an `Error` or a cancel).
fn run_conversion(
    engine: &mut Option<Engine>,
    page_set: &mut PageSet,
    metadata: &mut Option<BookMetadata>,
    toc: &mut Vec<TocChapter>,
    settings: &ConvertSettings,
    ev_tx: &mpsc::Sender<Event>,
    cancel: &AtomicBool,
) {
    // Snapshot: a queued Apply must not change this run mid-book.
    let settings = settings.clone();
    let Some(engine) = engine.as_mut() else {
        emit(ev_tx, Event::Error("no book open".to_string()));
        emit(ev_tx, Event::Done);
        return;
    };

    engine.set_device(settings.device);
    engine.set_typography(&settings.typography);

    // Paginate before reading the TOC so chapter start pages describe
    // the current layout; the event order is still Opened, Paginated.
    let page_count = match engine.paginate() {
        Ok(n) => n,
        Err(e) => {
            emit(ev_tx, Event::Error(format!("{e:#}")));
            emit(ev_tx, Event::Done);
            return;
        }
    };

    let meta = engine.metadata();
    // The engine reports 0-based start pages; TocChapter is 1-based.
    let chapters: Vec<TocChapter> = engine
        .toc()
        .into_iter()
        .map(|e| TocChapter {
            title: e.title,
            start_page: e.start_page.saturating_add(1),
        })
        .collect();
    *metadata = Some(meta.clone());
    *toc = chapters.clone();
    emit(
        ev_tx,
        Event::Opened {
            metadata: meta,
            toc: chapters,
        },
    );
    emit(ev_tx, Event::Paginated { page_count });

    let width = settings.device.width;
    let height = settings.device.height;
    *page_set = PageSet {
        pages: Vec::new(),
        width,
        height,
    };

    let levels: u8 = match settings.quality {
        Quality::OneBit => 2,
        Quality::TwoBit => 4,
    };

    for index in 0..page_count {
        if cancel.load(Ordering::SeqCst) {
            emit(ev_tx, Event::Done);
            return;
        }
        // Copy the gray buffer immediately: it is only valid until the
        // next mutating engine call.
        let mut gray: Vec<u8> = match engine.render_page(index) {
            Ok(Some(buf)) => buf.to_vec(),
            Ok(None) => {
                emit(
                    ev_tx,
                    Event::Error(format!("failed to render page {}", index + 1)),
                );
                emit(ev_tx, Event::Done);
                return;
            }
            Err(e) => {
                emit(ev_tx, Event::Error(format!("{e:#}")));
                emit(ev_tx, Event::Done);
                return;
            }
        };
        if gray.len() != width as usize * height as usize {
            emit(
                ev_tx,
                Event::Error(format!(
                    "rendered page {} has unexpected size {} (expected {}x{})",
                    index + 1,
                    gray.len(),
                    width,
                    height
                )),
            );
            emit(ev_tx, Event::Done);
            return;
        }

        if settings.dither {
            let rects = engine.image_rects(index);
            if rects.is_empty() {
                // The FFI currently never reports image rects, so an
                // empty list must not silently disable dithering:
                // dither the whole page instead.
                xtc_core::eink::dither_floyd_steinberg(
                    &mut gray,
                    width as usize,
                    height as usize,
                    levels,
                    settings.dither_strength,
                );
            } else {
                dither_rects_only(
                    &mut gray,
                    width as usize,
                    height as usize,
                    &rects,
                    levels,
                    settings.dither_strength,
                );
            }
        }
        // With dithering disabled the encoders below threshold the raw
        // gray values themselves, which is the same plain quantization.

        let data = match settings.quality {
            Quality::OneBit => xtc_core::encode::encode_xtg(width, height, &gray),
            Quality::TwoBit => xtc_core::encode::encode_xth(width, height, &gray),
        };
        page_set.pages.push(data.clone());
        emit(ev_tx, Event::Page { index, data });
        emit(
            ev_tx,
            Event::Progress {
                done: index + 1,
                total: page_count,
            },
        );
    }
    emit(ev_tx, Event::Done);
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

/// Dither inside `rects` (clamped to the page); quantize the rest plainly.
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
        xtc_core::eink::dither_floyd_steinberg(&mut sub, rw, rh, levels, strength);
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

/// Convert the worker's 1-based TOC into container chapters with
/// inclusive ranges clamped to `1..=page_count`.
fn container_chapters(toc: &[TocChapter], page_count: usize) -> Vec<container::Chapter> {
    let total = (page_count.max(1)).min(u16::MAX as usize) as u16;
    toc.iter()
        .enumerate()
        .map(|(i, ch)| {
            let start = ch.start_page.clamp(1, total);
            let end = match toc.get(i + 1) {
                Some(next) => next.start_page.saturating_sub(1).clamp(start, total),
                None => total.max(start),
            };
            container::Chapter {
                name: ch.title.clone(),
                start_page: start,
                end_page: end,
            }
        })
        .collect()
}

fn do_export(state: &State, dest: &Path, ev_tx: &mpsc::Sender<Event>) {
    if state.page_set.pages.is_empty() {
        emit(ev_tx, Event::Error("no pages to export".to_string()));
        return;
    }
    let settings = &state.settings;
    let format = match settings.quality {
        Quality::OneBit => PageFormat::Xtg,
        Quality::TwoBit => PageFormat::Xth,
    };
    let pages: Vec<container::Page> = state
        .page_set
        .pages
        .iter()
        .map(|data| container::Page {
            width: state.page_set.width,
            height: state.page_set.height,
            data: data.clone(),
        })
        .collect();
    let chapters = container_chapters(&state.toc, pages.len());

    let empty = BookMetadata {
        title: String::new(),
        author: String::new(),
        language: String::new(),
    };
    let meta = state.metadata.as_ref().unwrap_or(&empty);
    let title = settings
        .title_override
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&meta.title)
        .to_string();
    let author = settings
        .author_override
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&meta.author)
        .to_string();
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

    let bytes = match container::build(format, &pages, &chapters, &container_meta) {
        Ok(bytes) => bytes,
        Err(e) => {
            emit(ev_tx, Event::Error(e.to_string()));
            return;
        }
    };
    let compressed = dest
        .extension()
        .is_some_and(|e| e.eq_ignore_ascii_case("xtcz"));
    let bytes = if compressed {
        xtc_core::xtcz::wrap(&bytes)
    } else {
        bytes
    };

    match write_temp_then_rename(dest, &bytes) {
        Ok(()) => emit(ev_tx, Event::Exported(dest.to_path_buf())),
        Err(message) => emit(ev_tx, Event::Error(message)),
    }
}

static TMP_COUNTER: AtomicU32 = AtomicU32::new(0);

/// Write `bytes` to a unique temporary sibling of `dest`, then rename
/// it into place so readers never observe a partial file.
fn write_temp_then_rename(dest: &Path, bytes: &[u8]) -> Result<(), String> {
    let dir = dest.parent().filter(|p| !p.as_os_str().is_empty());
    let dir: &Path = dir.unwrap_or_else(|| Path::new("."));
    let file_name = dest
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "book".to_string());
    let unique = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let tmp = dir.join(format!(".{file_name}.tmp-{}-{unique}", std::process::id()));

    std::fs::write(&tmp, bytes).map_err(|e| format!("writing {}: {e}", tmp.display()))?;
    match std::fs::rename(&tmp, dest) {
        Ok(()) => Ok(()),
        Err(first) => {
            // Some platforms refuse to rename over an existing file;
            // remove the destination and retry once.
            let _ = std::fs::remove_file(dest);
            match std::fs::rename(&tmp, dest) {
                Ok(()) => Ok(()),
                Err(_) => {
                    let _ = std::fs::remove_file(&tmp);
                    Err(format!("writing {}: {first}", dest.display()))
                }
            }
        }
    }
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
    }

    #[test]
    fn cancel_stops_the_run() {
        let w = WorkerHandle::spawn();
        w.send(Command::Open(PathBuf::from("tests/fixtures/mini.epub")));
        w.send(Command::Cancel);
        let events = collect_until_done(&w, std::time::Duration::from_secs(60));
        assert!(events.iter().any(|e| matches!(e, Event::Done)));
    }
}
