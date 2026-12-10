//! Progress-bar furniture drawn into exported pages, mirroring
//! rho.sh's `drawProgressIndicator` / `computePageMargins`
//! (`../x4converter.rho.sh/index.html`) exactly: bar heights
//! 14/20/28, 1px base line + 4px progress, 11px chapter ticks,
//! chapter-progress line at +9px/2px when the book line is shown,
//! side-by-side texts normally and stacked texts in full-width mode.
//!
//! Text is rasterized with `fontdue` from the bundled Noto Sans
//! bytes (the canvas `'sans-serif'` rho uses is approximated by
//! that bundled face). Colors are pure black/white, swapped when
//! the page is in negative (dark) mode — the bar is drawn after
//! the worker's negative invert, so `negative` here describes the
//! already-inverted buffer it lands on.

use fontdue::{Font, FontSettings};
use std::sync::OnceLock;

/// Plain bar height (rho `PROGRESS_BAR_HEIGHT`).
pub const BAR_HEIGHT: u16 = 14;
/// Full-width bar height (line + text stacked).
pub const BAR_HEIGHT_FULLWIDTH: u16 = 20;
/// Extended bar height (chapter marks, or full-width with both lines).
pub const BAR_HEIGHT_EXTENDED: u16 = 28;

/// Progress-bar settings (rho defaults: bar ON at the bottom).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProgressSettings {
    pub enabled: bool,
    /// False = bottom (rho default), true = top.
    pub top_position: bool,
    pub hide_on_cover: bool,
    pub show_book_line: bool,
    pub show_chapter_marks: bool,
    pub show_chapter_progress: bool,
    pub full_width: bool,
    pub show_page_info: bool,
    pub show_book_percent: bool,
    pub show_chapter_page: bool,
    pub show_chapter_percent: bool,
    pub font_size: u16,
    pub edge_margin: u16,
    pub side_margin: u16,
}

impl Default for ProgressSettings {
    fn default() -> Self {
        // rho.sh control defaults (index.html ~690-772): everything
        // ON except chapter-progress line, full-width, chapter %.
        ProgressSettings {
            enabled: true,
            top_position: false,
            hide_on_cover: true,
            show_book_line: true,
            show_chapter_marks: true,
            show_chapter_progress: false,
            full_width: false,
            show_page_info: true,
            show_book_percent: true,
            show_chapter_page: true,
            show_chapter_percent: false,
            font_size: 14,
            edge_margin: 0,
            side_margin: 0,
        }
    }
}

/// Bar height for `cfg` (rho: extended if chapter marks or
/// full-width with both lines; else full-width height if full-width
/// with any line; else plain).
pub fn bar_height(cfg: &ProgressSettings) -> u16 {
    let has_both_lines = cfg.show_book_line && cfg.show_chapter_progress;
    let has_any_line = cfg.show_book_line || cfg.show_chapter_progress;
    if cfg.show_chapter_marks || (cfg.full_width && has_both_lines) {
        BAR_HEIGHT_EXTENDED
    } else if cfg.full_width && has_any_line {
        BAR_HEIGHT_FULLWIDTH
    } else {
        BAR_HEIGHT
    }
}

/// Effective `(top, bottom)` page margins (rho `computePageMargins`):
/// the bar side reserves `bar_height + edge_margin` when that beats
/// the uniform margin; the other side keeps `margin`.
pub fn effective_margins(margin: u16, cfg: &ProgressSettings) -> (u16, u16) {
    if !cfg.enabled {
        return (margin, margin);
    }
    let reserved = bar_height(cfg).saturating_add(cfg.edge_margin);
    let side = margin.max(reserved);
    if cfg.top_position {
        (side, margin)
    } else {
        (margin, side)
    }
}

/// Per-page data the bar needs. `chapter` is the (start0, end0
/// inclusive) span of the top-level chapter containing the page;
/// `chapter_starts` is EVERY TOC entry's 0-based start page,
/// flattened in document order (rho `getChapterPositions` ticks).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PageBarInfo<'a> {
    pub index0: usize,
    pub total: usize,
    pub chapter: Option<(usize, usize)>,
    pub chapter_starts: &'a [usize],
    pub negative: bool,
}

fn parse_bundled_font(bytes: &[u8]) -> Option<Font> {
    Font::from_bytes(bytes, FontSettings::default()).ok()
}

fn bundled_font() -> Option<&'static Font> {
    static FONT: OnceLock<Option<Font>> = OnceLock::new();
    // Never panic the worker thread over a corrupt bundled font:
    // None means the progress bar is drawn without its text labels.
    FONT.get_or_init(|| {
        parse_bundled_font(include_bytes!("../assets/fonts/NotoSans-Regular.ttf").as_slice())
    })
    .as_ref()
}

fn set_px(gray: &mut [u8], width: u16, height: u16, x: i32, y: i32, value: u8) {
    if x < 0 || y < 0 || x >= i32::from(width) || y >= i32::from(height) {
        return;
    }
    let idx = y as usize * width as usize + x as usize;
    if idx < gray.len() {
        gray[idx] = value;
    }
}

/// Horizontal stroke centered on `y_center` (canvas line semantics:
/// `thickness` rows starting at round(center - thickness/2)).
fn hline(
    gray: &mut [u8],
    width: u16,
    height: u16,
    x0: f32,
    x1: f32,
    y_center: f32,
    thickness: i32,
    ink: u8,
) {
    let xs = x0.round() as i32;
    let xe = x1.round() as i32;
    let top = (y_center - thickness as f32 / 2.0).round() as i32;
    for y in top..top + thickness {
        for x in xs..=xe {
            set_px(gray, width, height, x, y, ink);
        }
    }
}

fn text_width(font: &Font, text: &str, px: f32) -> f32 {
    text.chars().map(|c| font.metrics(c, px).advance_width).sum()
}

/// Draw `text` left-aligned at `x_start`, vertically centered on
/// `center_y` (canvas `textBaseline='middle'`): the baseline sits
/// half-way between the font's ascent and descent from the center.
fn draw_text(
    gray: &mut [u8],
    width: u16,
    height: u16,
    font: &Font,
    text: &str,
    x_start: f32,
    center_y: f32,
    px: f32,
    ink: u8,
) {
    let baseline_y = match font.horizontal_line_metrics(px) {
        Some(lm) => center_y + (lm.ascent + lm.descent) / 2.0,
        None => center_y + px * 0.35,
    };
    let baseline = baseline_y.round() as i32;
    let mut cursor = x_start;
    for ch in text.chars() {
        let (metrics, bitmap) = font.rasterize(ch, px);
        let gx = cursor.round() as i32 + metrics.xmin;
        let gy = baseline - metrics.ymin - metrics.height as i32;
        for row in 0..metrics.height {
            for col in 0..metrics.width {
                if bitmap[row * metrics.width + col] >= 128 {
                    set_px(gray, width, height, gx + col as i32, gy + row as i32, ink);
                }
            }
        }
        cursor += metrics.advance_width;
    }
}

/// Draw the progress bar into a row-major grayscale page buffer.
/// No-op when disabled, or when `hide_on_cover` and this is page 0.
/// Mirrors rho's `drawProgressIndicator` constants and order:
/// clear band -> texts -> book line/marks -> chapter-progress line.
pub fn draw_progress(
    gray: &mut [u8],
    width: u16,
    height: u16,
    cfg: &ProgressSettings,
    info: &PageBarInfo,
) {
    if !cfg.enabled || (cfg.hide_on_cover && info.index0 == 0) {
        return;
    }
    if width == 0 || height == 0 || gray.len() < width as usize * height as usize {
        return;
    }
    let bar_h = i32::from(bar_height(cfg));
    let edge = i32::from(cfg.edge_margin);
    let is_top = cfg.top_position;
    let base_y_raw = if is_top {
        edge
    } else {
        i32::from(height) - bar_h - edge
    };
    let base_y = base_y_raw.clamp(0, i32::from(height));
    let padding = 8 + i32::from(cfg.side_margin);

    let bg: u8 = if info.negative { 0 } else { 255 };
    let ink: u8 = if info.negative { 255 } else { 0 };

    // Clear the bar band to the background color (full width).
    let band_end = (base_y + bar_h).min(i32::from(height));
    for y in base_y..band_end {
        let row = y as usize * width as usize;
        gray[row..row + width as usize].fill(bg);
    }

    let font_size_px = if cfg.font_size == 0 { 10 } else { cfg.font_size };
    let px = f32::from(font_size_px);
    let font = bundled_font();
    let total_eff = info.total.max(1) as f32;

    // Left text (chapter info): page-in-chapter and/or chapter %.
    let mut left_text = String::new();
    if cfg.show_chapter_page || cfg.show_chapter_percent {
        if let Some((start, end)) = info.chapter {
            let chapter_pages = end.saturating_sub(start) + 1;
            if chapter_pages > 0 {
                let page_in_chapter = info.index0.saturating_sub(start) + 1;
                let mut parts: Vec<String> = Vec::new();
                if cfg.show_chapter_page {
                    parts.push(format!("{page_in_chapter}/{chapter_pages}"));
                }
                if cfg.show_chapter_percent {
                    let pct = (page_in_chapter as f32 / chapter_pages as f32 * 100.0).round();
                    parts.push(format!("{}%", pct as i64));
                }
                left_text = parts.join("  ");
            }
        }
    }

    // Right text (book progress): page X/Y and/or book %.
    let mut right_parts: Vec<String> = Vec::new();
    if cfg.show_page_info {
        right_parts.push(format!("{}/{}", info.index0 + 1, info.total));
    }
    if cfg.show_book_percent {
        let pct = if info.total == 0 {
            0.0
        } else {
            ((info.index0 + 1) as f32 / total_eff * 100.0).round()
        };
        right_parts.push(format!("{}%", pct as i64));
    }
    let right_text = right_parts.join("  ");

    let left_w = match font {
        Some(f) if !left_text.is_empty() => text_width(f, &left_text, px),
        _ => 0.0,
    };
    let right_w = match font {
        Some(f) if !right_text.is_empty() => text_width(f, &right_text, px),
        _ => 0.0,
    };

    let has_any_line = cfg.show_book_line || cfg.show_chapter_progress;
    let is_full_width = cfg.full_width && has_any_line;
    let (bar_start, bar_end, line_y) = if is_full_width {
        let line_y = base_y as f32 + 4.0;
        let text_y = base_y as f32 + bar_h as f32 - px / 2.0 - 1.0;
        if !left_text.is_empty() {
            if let Some(font) = font {
                draw_text(gray, width, height, font, &left_text, padding as f32, text_y, px, ink);
            }
        }
        if !right_text.is_empty() {
            if let Some(font) = font {
                let x = width as f32 - padding as f32 - right_w;
                draw_text(gray, width, height, font, &right_text, x, text_y, px, ink);
            }
        }
        (padding as f32, width as f32 - padding as f32, line_y)
    } else {
        let center_y = base_y as f32 + bar_h as f32 / 2.0;
        let bar_start = padding as f32 + if left_text.is_empty() { 0.0 } else { left_w + 12.0 };
        let bar_end = width as f32 - padding as f32
            - if right_text.is_empty() { 0.0 } else { right_w + 12.0 };
        if !left_text.is_empty() {
            if let Some(font) = font {
                draw_text(gray, width, height, font, &left_text, padding as f32, center_y, px, ink);
            }
        }
        if !right_text.is_empty() {
            if let Some(font) = font {
                let x = width as f32 - padding as f32 - right_w;
                draw_text(gray, width, height, font, &right_text, x, center_y, px, ink);
            }
        }
        (bar_start, bar_end, center_y)
    };
    let bar_width = bar_end - bar_start;

    // Book progress line: 1px base + 4px progress, then chapter ticks.
    if cfg.show_book_line && bar_width > 0.0 {
        hline(gray, width, height, bar_start, bar_end, line_y, 1, ink);
        let progress = (info.index0 + 1) as f32 / total_eff;
        let progress_x = bar_start + bar_width * progress;
        hline(gray, width, height, bar_start, progress_x, line_y, 4, ink);
        if cfg.show_chapter_marks {
            for &start in info.chapter_starts {
                let pos = start as f32 / total_eff;
                let mark_x = bar_start + pos * bar_width;
                if (bar_start..=bar_end).contains(&mark_x) {
                    let x = mark_x.round() as i32;
                    let top = (line_y - 11.0 / 2.0).round() as i32;
                    for y in top..top + 11 {
                        set_px(gray, width, height, x, y, ink);
                    }
                }
            }
        }
    }

    // Chapter progress line (current chapter only).
    if cfg.show_chapter_progress && bar_width > 0.0 {
        if let Some((start, end)) = info.chapter {
            let chapter_pages = end.saturating_sub(start) + 1;
            if chapter_pages > 0 {
                let page_in_chapter = info.index0.saturating_sub(start) + 1;
                let chapter_progress = page_in_chapter as f32 / chapter_pages as f32;
                if !cfg.show_book_line {
                    hline(gray, width, height, bar_start, bar_end, line_y, 1, ink);
                }
                let chapter_y = if cfg.show_book_line { line_y + 9.0 } else { line_y };
                let thickness = if cfg.show_book_line { 2 } else { 4 };
                let chapter_x = bar_start + bar_width * chapter_progress;
                hline(gray, width, height, bar_start, chapter_x, chapter_y, thickness, ink);
            }
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;

    fn white(w: u16, h: u16) -> Vec<u8> {
        vec![255u8; w as usize * h as usize]
    }

    fn dark_count(buf: &[u8], w: u16, x0: i32, x1: i32, y0: i32, y1: i32) -> usize {
        let mut n = 0;
        for y in y0..y1 {
            for x in x0..x1 {
                if x < 0 || y < 0 || x >= w as i32 {
                    continue;
                }
                if buf[y as usize * w as usize + x as usize] < 128 {
                    n += 1;
                }
            }
        }
        n
    }

    fn px(buf: &[u8], w: u16, x: i32, y: i32) -> u8 {
        buf[y as usize * w as usize + x as usize]
    }

    fn info() -> PageBarInfo<'static> {
        PageBarInfo {
            index0: 49,
            total: 100,
            chapter: Some((25, 74)),
            chapter_starts: &[0, 25, 50, 75],
            negative: false,
        }
    }

    #[test]
    fn parse_bundled_font_rejects_corrupt_bytes_without_panicking() {
        // The per-page progress-bar font load must never panic the
        // worker thread: corrupt bytes yield None (bar draws
        // without text), valid bundled bytes yield Some.
        assert!(parse_bundled_font(b"this is not a font").is_none());
        assert!(parse_bundled_font(include_bytes!("../assets/fonts/NotoSans-Regular.ttf")).is_some());
    }

    #[test]
    fn rho_defaults() {
        let c = ProgressSettings::default();
        assert!(c.enabled);
        assert!(!c.top_position);
        assert!(c.hide_on_cover);
        assert!(c.show_book_line);
        assert!(c.show_chapter_marks);
        assert!(!c.show_chapter_progress);
        assert!(!c.full_width);
        assert!(c.show_page_info);
        assert!(c.show_book_percent);
        assert!(c.show_chapter_page);
        assert!(!c.show_chapter_percent);
        assert_eq!(c.font_size, 14);
        assert_eq!(c.edge_margin, 0);
        assert_eq!(c.side_margin, 0);
    }

    #[test]
    fn bar_height_table() {
        assert_eq!(BAR_HEIGHT, 14);
        assert_eq!(BAR_HEIGHT_FULLWIDTH, 20);
        assert_eq!(BAR_HEIGHT_EXTENDED, 28);
        // defaults: chapter marks ON -> extended
        assert_eq!(bar_height(&ProgressSettings::default()), 28);
        // marks off + fullwidth + both lines -> extended
        let mut c = ProgressSettings::default();
        c.show_chapter_marks = false;
        c.full_width = true;
        c.show_chapter_progress = true;
        assert_eq!(bar_height(&c), 28);
        // fullwidth + one line -> 20
        let mut c = ProgressSettings::default();
        c.show_chapter_marks = false;
        c.full_width = true;
        c.show_chapter_progress = false;
        assert_eq!(bar_height(&c), 20);
        let mut c = ProgressSettings::default();
        c.show_chapter_marks = false;
        c.full_width = true;
        c.show_book_line = false;
        c.show_chapter_progress = true;
        assert_eq!(bar_height(&c), 20);
        // plain -> 14 (no marks, not fullwidth)
        let mut c = ProgressSettings::default();
        c.show_chapter_marks = false;
        assert_eq!(bar_height(&c), 14);
        // fullwidth but no line -> 14
        let mut c = ProgressSettings::default();
        c.show_chapter_marks = false;
        c.full_width = true;
        c.show_book_line = false;
        c.show_chapter_progress = false;
        assert_eq!(bar_height(&c), 14);
    }

    #[test]
    fn effective_margins_table() {
        // disabled -> uniform
        let mut c = ProgressSettings::default();
        c.enabled = false;
        assert_eq!(effective_margins(20, &c), (20, 20));
        // bottom default: bar 28 + edge 0 beats margin 20
        let c = ProgressSettings::default();
        assert_eq!(effective_margins(20, &c), (20, 28));
        // bottom with larger margin wins
        assert_eq!(effective_margins(40, &c), (40, 40));
        // bottom with edge margin
        let mut c = ProgressSettings::default();
        c.edge_margin = 10;
        assert_eq!(effective_margins(20, &c), (20, 38));
        // top position
        let mut c = ProgressSettings::default();
        c.top_position = true;
        assert_eq!(effective_margins(20, &c), (28, 20));
        let c = ProgressSettings {
            top_position: true,
            edge_margin: 5,
            show_chapter_marks: false,
            ..ProgressSettings::default()
        };
        // plain bar 14 + 5 = 19 < 20 -> margin
        assert_eq!(effective_margins(20, &c), (20, 20));
        assert_eq!(effective_margins(10, &c), (19, 10));
    }

    #[test]
    fn draw_text_and_line_regions() {
        let (w, h) = (480u16, 800u16);
        let mut buf = white(w, h);
        draw_progress(&mut buf, w, h, &ProgressSettings::default(), &info());
        // bottom band: baseY = 800-28 = 772, centerY = 786
        let base = 772i32;
        let center = 786i32;
        // band cleared to white (bg), corners white
        assert_eq!(px(&buf, w, 0, base), 255);
        assert_eq!(px(&buf, w, 479, base + 27), 255);
        // left text ink in left region, excluding line rows (discriminate runes from line)
        assert!(
            dark_count(&buf, w, 8, 100, base, center - 3) > 5,
            "left chapter text must have ink above line"
        );
        // right text ink
        assert!(
            dark_count(&buf, w, 360, 472, base, center - 3) > 5,
            "right page info must have ink above line"
        );
        // base line row dark across to near bar end
        assert!(px(&buf, w, 380, center) < 128, "base line at center row");
        // thick progress (4px): row center-2 dark before progress end (~230), light after (away from ticks)
        assert!(px(&buf, w, 150, center - 2) < 128, "thick progress before end");
        assert_eq!(px(&buf, w, 270, center - 2), 255, "thick progress must end near 50%");
        // chapter tick at 75%: row center-5, x in 280..360 has a dark tick column
        assert!(
            dark_count(&buf, w, 280, 360, center - 5, center - 4) >= 1,
            "chapter tick at 75% must have ink"
        );
        // above the band: untouched white
        assert_eq!(dark_count(&buf, w, 0, 480, 0, base), 0);
    }

    #[test]
    fn draw_cover_skip_and_disabled() {
        let cfg = ProgressSettings::default();
        let mut buf = white(480, 800);
        let mut inf = info();
        inf.index0 = 0;
        draw_progress(&mut buf, 480, 800, &cfg, &inf);
        assert!(buf.iter().all(|&p| p == 255), "hide-on-cover page 0 must be unchanged");
        // hide off -> page 0 draws
        let mut cfg2 = ProgressSettings::default();
        cfg2.hide_on_cover = false;
        draw_progress(&mut buf, 480, 800, &cfg2, &inf);
        assert!(buf.iter().any(|&p| p < 128), "page 0 with hide off must draw");
        // disabled -> unchanged
        let mut buf2 = white(480, 800);
        let mut cfg3 = ProgressSettings::default();
        cfg3.enabled = false;
        draw_progress(&mut buf2, 480, 800, &cfg3, &info());
        assert!(buf2.iter().all(|&p| p == 255));
    }

    #[test]
    fn draw_negative_band() {
        let mut buf = white(480, 800);
        let mut inf = info();
        inf.negative = true;
        draw_progress(&mut buf, 480, 800, &ProgressSettings::default(), &inf);
        // band bg black
        assert_eq!(px(&buf, 480, 0, 772), 0);
        assert_eq!(px(&buf, 480, 479, 799), 0);
        // ink white inside band: line row has white pixels
        let whites = (0..480).filter(|&x| px(&buf, 480, x, 786) == 255).count();
        assert!(whites > 100, "negative line ink must be white, got {whites}");
        // outside band untouched white (255 also) - check a pixel above band stays 255 (same) - ensure no black above
        assert_eq!(dark_count(&buf, 480, 0, 480, 0, 772), 0);
    }

    #[test]
    fn draw_chapter_progress_second_line_only_when_enabled() {
        let mut cfg = ProgressSettings::default();
        // book progress 30/100, chapter progress: page 29 in chapter 20..69 -> 10/50 = 20%
        let inf = PageBarInfo {
            index0: 29,
            total: 100,
            chapter: Some((20, 69)),
            chapter_starts: &[0, 20],
            negative: false,
        };
        let mut off = white(480, 800);
        draw_progress(&mut off, 480, 800, &cfg, &inf);
        cfg.show_chapter_progress = true;
        let mut on = white(480, 800);
        draw_progress(&mut on, 480, 800, &cfg, &inf);
        // chapter line at centerY+9 = 795, 2px thick, from barStart (~55) to ~20% (~125)
        assert!(
            dark_count(&on, 480, 70, 120, 794, 797) > 10,
            "chapter-progress second line must be present"
        );
        assert_eq!(
            dark_count(&off, 480, 70, 120, 794, 797),
            0,
            "no second line when chapter progress off"
        );
    }

    #[test]
    fn draw_no_chapter_still_draws_book_line_and_right_text() {
        let mut buf = white(480, 800);
        let inf = PageBarInfo {
            index0: 5,
            total: 100,
            chapter: None,
            chapter_starts: &[],
            negative: false,
        };
        draw_progress(&mut buf, 480, 800, &ProgressSettings::default(), &inf);
        assert!(px(&buf, 480, 30, 786) < 128, "book line present without chapter");
        // left region above line: no text (no chapter) - allow line rows only excluded above
        assert_eq!(dark_count(&buf, 480, 8, 60, 772, 783), 0, "no left text without chapter");
        assert!(dark_count(&buf, 480, 360, 472, 772, 783) > 5, "right text present");
    }

    #[test]
    fn draw_landscape_uses_actual_dims() {
        let (w, h) = (800u16, 480u16);
        let mut buf = white(w, h);
        draw_progress(&mut buf, w, h, &ProgressSettings::default(), &info());
        // base = 480-28 = 452
        assert!(dark_count(&buf, w, 0, 800, 452, 480) > 100, "landscape bottom band ink");
        assert_eq!(dark_count(&buf, w, 0, 800, 0, 452), 0, "landscape top untouched");
        assert!(px(&buf, w, 650, 466) < 128, "landscape line near right end base row");
    }

    #[test]
    fn draw_tiny_font_ink_stays_in_band() {
        let mut cfg = ProgressSettings::default();
        cfg.font_size = 10;
        let mut buf = white(480, 800);
        draw_progress(&mut buf, 480, 800, &cfg, &info());
        // every dark pixel must lie inside the band rows 772..800
        for y in 0..772 {
            assert_eq!(dark_count(&buf, 480, 0, 480, y, y + 1), 0, "ink above band at y={y}");
        }
        assert!(dark_count(&buf, 480, 0, 480, 772, 800) > 50, "tiny font still draws ink in band");
        // font_size 0 falls back without panic and draws
        cfg.font_size = 0;
        let mut buf2 = white(480, 800);
        draw_progress(&mut buf2, 480, 800, &cfg, &info());
        assert!(dark_count(&buf2, 480, 0, 480, 772, 800) > 50);
    }

    #[test]
    fn draw_top_position_and_fullwidth() {
        // top
        let mut cfg = ProgressSettings::default();
        cfg.top_position = true;
        cfg.edge_margin = 5;
        let mut buf = white(480, 800);
        draw_progress(&mut buf, 480, 800, &cfg, &info());
        assert!(dark_count(&buf, 480, 0, 480, 5, 33) > 100, "top band ink");
        assert_eq!(dark_count(&buf, 480, 0, 480, 33, 800), 0);
        // fullwidth: 20px bar (marks off, book line only), lines at base+4, texts below
        let mut cfg = ProgressSettings::default();
        cfg.full_width = true;
        cfg.show_chapter_marks = false;
        let mut buf = white(480, 800);
        draw_progress(&mut buf, 480, 800, &cfg, &info());
        // base = 780, lineY = 784, textY below
        assert!(px(&buf, 480, 400, 784) < 128, "fullwidth base line at base+4");
        assert!(px(&buf, 480, 100, 783) < 128, "fullwidth thick progress rows");
        assert!(dark_count(&buf, 480, 8, 100, 788, 800) > 5, "fullwidth left text below line");
        assert!(dark_count(&buf, 480, 380, 472, 788, 800) > 5, "fullwidth right text below line");
    }
}
