//! Persisted user settings (JSON).
//!
//! Stored at `settings.json` in the config dir reported by
//! `directories::ProjectDirs::from("", "", "xtc-converter")` (the
//! pre-rename "epub-to-xtc" file is migrated on first load). Loading is
//! tolerant: any error (missing file, unreadable, malformed JSON) falls
//! back to [`Settings::default`], and unknown fields are ignored so a
//! newer file still loads in this build. Saving is best-effort: a
//! failure only logs a warning, never panics the UI.
//!
//! `device`/`quality` are stored as stable strings ("X4"/"X3",
//! "one_bit"/"two_bit") rather than struct/enum dumps; unknown values
//! map back to the defaults in [`Settings::to_convert_settings`].

use crate::engine::{Device, HyphMode, Typography};
use crate::progress::ProgressSettings;
use crate::worker::{ConvertSettings, Quality};
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// Counter for unique settings temp-file names (see `save_to`).
static SAVE_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A user-uploaded custom font: its parsed family name (display and
/// the face name handed to crengine) and the file name it was copied
/// to inside the assets font cache dir.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomFont {
    pub display: String,
    pub face: String,
    pub file_name: String,
}

/// User settings persisted between runs.
///
/// All fields carry `#[serde(default)]` (struct-level, filling from
/// [`Settings::default`]) so settings files written by older builds —
/// which lack the parity fields — still load with sensible defaults.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Device preset: "X4" or "X3".
    pub device: String,
    /// Page quality: "one_bit" or "two_bit".
    pub quality: String,
    /// "" = Default (EPUB); otherwise a font family name.
    pub font_face: String,
    pub font_size: u16,
    /// 100..=900 step 100.
    pub font_weight: u16,
    pub line_spacing_pct: u16,
    /// 50..=200 (%). 100 = normal.
    pub word_spacing_pct: u16,
    pub margin: u16,
    /// -1=Default (don't force), 0=left, 1=center, 2=right, 3=justify.
    /// Stored as i16 so old files with a plain 0..3 number still load.
    pub alignment: i16,
    /// True: force `margin` (ignore document margins). Default TRUE
    /// preserves the pre-parity behavior where margins were always
    /// forced; rho.sh's own default is unchecked.
    pub ignore_doc_margins: bool,
    /// Orientation index: 0=0°, 1=90°, 2=180°, 3=270°.
    pub orientation: u8,
    /// Legacy hyphenation on/off (pre-parity files). Kept in sync with
    /// `hyph_mode` by the app snapshot; `to_convert_settings` treats
    /// `hyphenation == true` with `hyph_mode == 0` as Dictionary so an
    /// old install with hyphenation on keeps it on after upgrade.
    pub hyphenation: bool,
    /// 0=Off, 1=Dictionary, 2=Algorithmic.
    pub hyph_mode: u8,
    /// Explicit dictionary language; `None` = Auto (from EPUB).
    pub hyph_language_override: Option<String>,
    /// Dark Mode (Negative): invert the grayscale buffer pre-encode.
    pub negative: bool,
    pub dither: bool,
    /// 0.0..=1.0
    pub dither_strength: f32,
    /// Export as compressed XTCZ.
    pub compress: bool,
    pub window_width: f32,
    pub window_height: f32,
    // Progress-bar suite (rho.sh parity), flattened from
    // `progress::ProgressSettings`. All carry the struct-level
    // serde default, so pre-progress settings files load with the
    // rho defaults (bar ON) — an intentional behavior change for
    // upgraded installs, noted in the progress-bar report.
    pub progress_enabled: bool,
    /// False = bottom (rho default), true = top.
    pub progress_top_position: bool,
    pub progress_hide_on_cover: bool,
    pub progress_show_book_line: bool,
    pub progress_show_chapter_marks: bool,
    pub progress_show_chapter_progress: bool,
    pub progress_full_width: bool,
    pub progress_show_page_info: bool,
    pub progress_show_book_percent: bool,
    pub progress_show_chapter_page: bool,
    pub progress_show_chapter_percent: bool,
    /// 10..=20 (rho slider range; clamped when mapping).
    pub progress_font_size: u16,
    /// 0..=30 (top/bottom edge gap; clamped when mapping).
    pub progress_edge_margin: u16,
    /// 0..=30 (left/right extra inset; clamped when mapping).
    pub progress_side_margin: u16,
    /// Custom fonts uploaded by the user (copied into the font cache).
    pub custom_fonts: Vec<CustomFont>,
}

impl Default for Settings {
    fn default() -> Self {
        // Mirrors the app/worker defaults: X4, 1-bit, the default
        // typography, image dithering ON (real image rects now;
        // text stays plain-quantized), uncompressed, initial window
        // size from `main`.
        let typo = Typography::default();
        let progress = ProgressSettings::default();
        Settings {
            device: "X4".to_string(),
            quality: "one_bit".to_string(),
            font_face: typo.font_face,
            font_size: typo.font_size,
            font_weight: typo.font_weight,
            line_spacing_pct: typo.line_spacing_pct,
            word_spacing_pct: typo.word_spacing_pct,
            margin: typo.margin,
            alignment: i16::from(typo.alignment),
            ignore_doc_margins: typo.ignore_doc_margins,
            orientation: 0,
            hyphenation: typo.hyph_mode != HyphMode::Off,
            hyph_mode: typo.hyph_mode as u8,
            hyph_language_override: None,
            negative: false,
            dither: true,
            // 70% matches rho.sh / the web app default. Only the
            // fresh-install default changes; a persisted file's
            // stored value wins on load (serde fills missing fields
            // from here, present fields are never overridden).
            dither_strength: 0.7,
            compress: false,
            window_width: 1100.0,
            window_height: 760.0,
            progress_enabled: progress.enabled,
            progress_top_position: progress.top_position,
            progress_hide_on_cover: progress.hide_on_cover,
            progress_show_book_line: progress.show_book_line,
            progress_show_chapter_marks: progress.show_chapter_marks,
            progress_show_chapter_progress: progress.show_chapter_progress,
            progress_full_width: progress.full_width,
            progress_show_page_info: progress.show_page_info,
            progress_show_book_percent: progress.show_book_percent,
            progress_show_chapter_page: progress.show_chapter_page,
            progress_show_chapter_percent: progress.show_chapter_percent,
            progress_font_size: progress.font_size,
            progress_edge_margin: progress.edge_margin,
            progress_side_margin: progress.side_margin,
            custom_fonts: Vec::new(),
        }
    }
}

/// Parse a font file's family name (typographic family preferred,
/// legacy family as fallback) from its bytes. `None` when the bytes
/// are not a parseable font or carry no family name.
pub fn font_family_name(bytes: &[u8]) -> Option<String> {
    let face = ttf_parser::Face::from_slice(bytes, 0).ok()?;
    let pick = |id: u16| {
        face.names()
            .into_iter()
            .find(|n| n.name_id == id)
            .and_then(|n| n.to_string())
    };
    pick(ttf_parser::name_id::TYPOGRAPHIC_FAMILY)
        .or_else(|| pick(ttf_parser::name_id::FAMILY))
        .filter(|s| !s.trim().is_empty())
}

/// Copy a user-picked font file into `font_dir` under a unique name
/// and return its [`CustomFont`] entry. The family name is parsed
/// from the file; an unparseable file (or one with no family name)
/// is an error and nothing is copied. Re-registering the same bytes
/// yields the same entry/file name (content-hash based), so the
/// caller can dedupe by `face`.
pub fn register_custom_font(src: &Path, font_dir: &Path) -> std::io::Result<CustomFont> {
    let bytes = std::fs::read(src)?;
    let family = font_family_name(&bytes).ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("no font family name found in {}", src.display()),
        )
    })?;
    let ext = src
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .filter(|e| e == "ttf" || e == "otf" || e == "ttc")
        .unwrap_or_else(|| "ttf".to_string());
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    let digest = hasher.finish();
    let stem: String = family
        .chars()
        .map(|c| if c.is_alphanumeric() { c } else { '-' })
        .collect();
    let file_name = format!("custom-{stem}-{digest:016x}.{ext}");
    std::fs::create_dir_all(font_dir)?;
    let dest = font_dir.join(&file_name);
    if !dest.exists() {
        std::fs::write(&dest, &bytes)?;
    }
    Ok(CustomFont {
        display: family.clone(),
        face: family,
        file_name,
    })
}

impl Settings {
    /// Path of the JSON settings file in the config dir.
    pub fn config_path() -> Option<PathBuf> {
        directories::ProjectDirs::from("", "", "xtc-converter")
            .map(|dirs| dirs.config_dir().join("settings.json"))
    }

    /// One-time migration from the pre-rename project name: if the new
    /// settings file doesn't exist yet but the legacy one does, copy it
    /// over (best-effort) so existing preferences survive the rename.
    fn migrate_legacy_settings() {
        let Some(new_path) = Self::config_path() else {
            return;
        };
        if new_path.exists() {
            return;
        }
        let Some(old_path) = directories::ProjectDirs::from("", "", "epub-to-xtc")
            .map(|dirs| dirs.config_dir().join("settings.json"))
        else {
            return;
        };
        if old_path.exists() {
            if let Some(parent) = new_path.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            let _ = std::fs::copy(&old_path, &new_path);
        }
    }

    /// Load the persisted settings, falling back to defaults on any
    /// error (no config dir, missing/unreadable file, invalid JSON).
    pub fn load() -> Settings {
        Self::migrate_legacy_settings();
        match Self::config_path() {
            Some(path) => Self::load_from(&path),
            None => Settings::default(),
        }
    }

    /// Load settings from `path` (defaults on any error); split out
    /// for testing against a temporary file.
    fn load_from(path: &std::path::Path) -> Settings {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_default(),
            Err(_) => Settings::default(),
        }
    }

    /// Persist these settings as JSON to the config dir
    /// (best-effort: failures are logged to stderr by `save_to`,
    /// never panic). Returns `true` iff the settings were persisted,
    /// so callers can keep their dirty/persisted bookkeeping honest
    /// on failure instead of assuming success.
    pub fn save(&self) -> bool {
        let Some(path) = Self::config_path() else {
            return false;
        };
        self.save_to(&path).is_ok()
    }

    /// Atomically write these settings to `path` (creating parent
    /// dirs); split out for testing against a temporary file.
    ///
    /// The serialized JSON goes to a unique temp sibling
    /// (`<file_name>.tmp-<pid>-<counter>`, created with
    /// `create_new`), is flushed with `write_all` + `sync_all`, and
    /// is then renamed over `path` in a single attempt (std's
    /// `rename` replaces an existing file on Windows). On any error
    /// the temp is removed, the error is logged and returned, and
    /// any existing file at `path` is left untouched — a crash
    /// mid-write can leave a stale temp behind, but never a torn
    /// settings file that the next load would silently reset.
    fn save_to(&self, path: &Path) -> std::io::Result<()> {
        let result = (|| -> std::io::Result<()> {
            if let Some(parent) = path.parent() {
                if !parent.as_os_str().is_empty() {
                    std::fs::create_dir_all(parent)?;
                }
            }
            let text =
                serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
            let parent_dir = path
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let file_name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "settings.json".to_string());
            // `create_new` + pid/counter suffix: never clobbers
            // another (concurrent or crashed) save's temp.
            let (temp_path, mut temp_file) = loop {
                let n = SAVE_TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
                let candidate =
                    parent_dir.join(format!("{file_name}.tmp-{}-{n}", std::process::id()));
                match std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .open(&candidate)
                {
                    Ok(file) => break (candidate, file),
                    Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(e),
                }
            };
            if let Err(e) = temp_file
                .write_all(text.as_bytes())
                .and_then(|()| temp_file.sync_all())
            {
                drop(temp_file);
                let _ = std::fs::remove_file(&temp_path);
                return Err(e);
            }
            // Close before rename: an open handle can block the
            // rename/replace on Windows.
            drop(temp_file);
            if let Err(e) = std::fs::rename(&temp_path, path) {
                let _ = std::fs::remove_file(&temp_path);
                return Err(e);
            }
            Ok(())
        })();
        if let Err(e) = &result {
            eprintln!(
                "warning: failed to save settings to {}: {e}",
                path.display()
            );
        }
        result
    }

    /// Map onto the worker's conversion settings (title/author
    /// overrides stay `None` here; the app fills them from its text
    /// fields, and derives the hyphenation language from the book).
    /// Values are clamped to the ranges the settings panel offers, so
    /// a hand-edited or corrupted file cannot produce absurd layout.
    pub fn to_convert_settings(&self) -> ConvertSettings {
        let mut typography = Typography::default();
        // "" is a meaningful value now (Default/EPUB), not "missing":
        // copy it verbatim. Only a whitespace-only hand edit means
        // "unset", matching the pre-parity leniency.
        if !self.font_face.trim().is_empty() || self.font_face.is_empty() {
            typography.font_face = self.font_face.clone();
        }
        typography.font_size = self.font_size.clamp(14, 48);
        typography.font_weight = self.font_weight.clamp(100, 900);
        typography.line_spacing_pct = self.line_spacing_pct.clamp(80, 160);
        typography.word_spacing_pct = self.word_spacing_pct.clamp(50, 200);
        typography.margin = self.margin.min(40);
        typography.alignment = self.alignment.clamp(-1, 3) as i8;
        typography.ignore_doc_margins = self.ignore_doc_margins;
        // Legacy migration: a pre-parity file with hyphenation=true
        // and no hyph_mode (serde default 0) upgrades to Dictionary.
        typography.hyph_mode = if self.hyph_mode == 0 && self.hyphenation {
            HyphMode::Dictionary
        } else {
            HyphMode::from_int(i32::from(self.hyph_mode))
        };
        typography.hyph_language_override = self
            .hyph_language_override
            .as_ref()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty());
        ConvertSettings {
            device: if self.device == "X3" {
                Device::X3
            } else {
                Device::X4
            },
            quality: if self.quality == "two_bit" {
                Quality::TwoBit
            } else {
                Quality::OneBit
            },
            typography,
            orientation: self.orientation.min(3),
            negative: self.negative,
            dither: self.dither,
            dither_strength: if self.dither_strength.is_finite() {
                self.dither_strength.clamp(0.0, 1.0)
            } else {
                1.0
            },
            title_override: None,
            author_override: None,
            progress: ProgressSettings {
                enabled: self.progress_enabled,
                top_position: self.progress_top_position,
                hide_on_cover: self.progress_hide_on_cover,
                show_book_line: self.progress_show_book_line,
                show_chapter_marks: self.progress_show_chapter_marks,
                show_chapter_progress: self.progress_show_chapter_progress,
                full_width: self.progress_full_width,
                show_page_info: self.progress_show_page_info,
                show_book_percent: self.progress_show_book_percent,
                show_chapter_page: self.progress_show_chapter_page,
                show_chapter_percent: self.progress_show_chapter_percent,
                font_size: self.progress_font_size.clamp(10, 20),
                edge_margin: self.progress_edge_margin.min(30),
                side_margin: self.progress_side_margin.min(30),
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_roundtrip_through_json() {
        let s = Settings { dither: true, dither_strength: 0.5, ..Settings::default() };
        let text = serde_json::to_string(&s).unwrap();
        let back: Settings = serde_json::from_str(&text).unwrap();
        assert_eq!(back.dither, true);
        assert_eq!(back.dither_strength, 0.5);
    }

    #[test]
    fn unknown_fields_do_not_break_loading() {
        let s: Settings = serde_json::from_str(r#"{"dither": true, "future_field": 1}"#).unwrap();
        assert!(s.dither);
    }

    #[test]
    fn old_format_file_loads_with_parity_defaults() {
        // A pre-parity settings file (no new fields): alignment is a
        // plain number, hyphenation is the legacy bool, and every
        // parity field must fall back to its default. Margins stay
        // forced (ignore_doc_margins default true) to preserve the
        // behavior existing installs already had.
        let s: Settings = serde_json::from_str(
            r#"{"font_face":"Literata","font_size":20,"alignment":0,"hyphenation":true,"dither":true}"#,
        )
        .unwrap();
        assert_eq!(s.alignment, 0);
        assert_eq!(s.font_weight, 400);
        assert_eq!(s.word_spacing_pct, 100);
        assert!(s.ignore_doc_margins);
        assert_eq!(s.orientation, 0);
        assert!(!s.negative);
        assert_eq!(s.hyph_language_override, None);
        assert!(s.custom_fonts.is_empty());
        let cs = s.to_convert_settings();
        assert_eq!(cs.typography.font_size, 20);
        // Legacy hyphenation=true migrates to Dictionary mode.
        assert_eq!(cs.typography.hyph_mode, HyphMode::Dictionary);
    }

    #[test]
    fn parity_fields_roundtrip_and_map() {
        let mut s = Settings::default();
        s.font_face = String::new();
        s.font_weight = 700;
        s.word_spacing_pct = 150;
        s.alignment = -1;
        s.ignore_doc_margins = false;
        s.orientation = 2;
        s.negative = true;
        s.hyph_mode = 2;
        s.hyph_language_override = Some("DE".to_string());
        s.custom_fonts = vec![CustomFont {
            display: "My Font".to_string(),
            face: "My Font".to_string(),
            file_name: "custom-my-font-00.ttf".to_string(),
        }];
        let text = serde_json::to_string(&s).unwrap();
        let back: Settings = serde_json::from_str(&text).unwrap();
        assert_eq!(back, s);
        let cs = back.to_convert_settings();
        assert_eq!(cs.typography.font_face, "");
        assert_eq!(cs.typography.font_weight, 700);
        assert_eq!(cs.typography.word_spacing_pct, 150);
        assert_eq!(cs.typography.alignment, -1);
        assert!(!cs.typography.ignore_doc_margins);
        assert_eq!(cs.typography.hyph_mode, HyphMode::Algorithmic);
        // Override is normalized to a lowercase code.
        assert_eq!(
            cs.typography.hyph_language_override,
            Some("de".to_string())
        );
        assert_eq!(cs.orientation, 2);
        assert!(cs.negative);
    }

    #[test]
    fn new_install_defaults_are_readable() {
        // Fresh-install defaults: Default alignment (no forced
        // justify), dictionary hyphenation with Auto language, and
        // 70% dither strength (rho.sh / web app parity).
        let s = Settings::default();
        assert_eq!(s.alignment, -1);
        assert!(s.hyphenation);
        assert_eq!(s.hyph_mode, 1);
        assert_eq!(s.hyph_language_override, None);
        let cs = s.to_convert_settings();
        assert_eq!(cs.typography.alignment, -1);
        assert_eq!(cs.typography.hyph_mode, HyphMode::Dictionary);
        assert_eq!(cs.dither_strength, 0.7);
        // Progress-bar suite defaults (rho): ON at the bottom with
        // book line, chapter marks, page info, book %, chapter page.
        assert_eq!(cs.progress, ProgressSettings::default());
        assert!(cs.progress.enabled);
        assert!(!cs.progress.top_position);
        assert!(cs.progress.hide_on_cover);
        assert!(cs.progress.show_book_line && cs.progress.show_chapter_marks);
        assert!(!cs.progress.show_chapter_progress && !cs.progress.full_width);
        assert!(cs.progress.show_page_info && cs.progress.show_book_percent);
        assert!(cs.progress.show_chapter_page && !cs.progress.show_chapter_percent);
        assert_eq!(cs.progress.font_size, 14);
        assert_eq!(cs.progress.edge_margin, 0);
        assert_eq!(cs.progress.side_margin, 0);
        // JSON roundtrip at the new defaults.
        let text = serde_json::to_string(&s).unwrap();
        let back: Settings = serde_json::from_str(&text).unwrap();
        assert_eq!(back, s);
    }

    #[test]
    fn stored_values_win_over_new_defaults() {
        // An existing install's saved file loads unchanged: stored
        // alignment/hyphenation/dither values are never migrated.
        let s: Settings = serde_json::from_str(
            r#"{"alignment":3,"hyphenation":false,"hyph_mode":0,"dither_strength":1.0}"#,
        )
        .unwrap();
        assert_eq!(s.alignment, 3);
        assert_eq!(s.hyph_mode, 0);
        assert!(!s.hyphenation);
        let cs = s.to_convert_settings();
        assert_eq!(cs.typography.alignment, 3);
        assert_eq!(cs.typography.hyph_mode, HyphMode::Off);
        assert_eq!(cs.dither_strength, 1.0);
    }

    #[test]
    fn custom_font_family_parsing_and_registration() {
        // Family name parses from a real bundled TTF.
        let bytes = std::fs::read("assets/fonts/Lora-Regular.ttf").unwrap();
        assert_eq!(font_family_name(&bytes).as_deref(), Some("Lora"));
        assert_eq!(font_family_name(b"not a font"), None);

        // Registration copies the file under a content-derived name
        // and is idempotent for identical bytes.
        let dir = tempfile::tempdir().unwrap();
        let font_dir = dir.path().join("fonts");
        let entry = register_custom_font(
            std::path::Path::new("assets/fonts/Lora-Regular.ttf"),
            &font_dir,
        )
        .unwrap();
        assert_eq!(entry.face, "Lora");
        assert_eq!(entry.display, "Lora");
        assert!(font_dir.join(&entry.file_name).exists());
        let again = register_custom_font(
            std::path::Path::new("assets/fonts/Lora-Regular.ttf"),
            &font_dir,
        )
        .unwrap();
        assert_eq!(again, entry);

        // A non-font file is rejected and copies nothing.
        let bad = dir.path().join("bad.ttf");
        std::fs::write(&bad, b"nope").unwrap();
        assert!(register_custom_font(&bad, &font_dir).is_err());
    }

    #[test]
    fn save_and_load_roundtrip_via_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("settings.json");
        let s = Settings {
            compress: true,
            quality: "two_bit".to_string(),
            window_width: 800.0,
            ..Settings::default()
        };
        s.save_to(&path).unwrap();
        assert!(path.exists());
        assert_eq!(Settings::load_from(&path), s);
        // Missing/corrupt files fall back to defaults.
        assert_eq!(Settings::load_from(&dir.path().join("nope.json")), Settings::default());
    }

    fn temp_leftovers(parent: &Path) -> Vec<PathBuf> {
        std::fs::read_dir(parent)
            .unwrap()
            .filter_map(|e| e.ok())
            .map(|e| e.path())
            .filter(|p| {
                p.file_name()
                    .map(|n| n.to_string_lossy().contains(".tmp-"))
                    .unwrap_or(false)
            })
            .collect()
    }

    #[test]
    fn save_to_replaces_existing_file_and_leaves_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let v1 = Settings {
            quality: "one_bit".to_string(),
            ..Settings::default()
        };
        let ok: bool = v1.save_to(&path).is_ok();
        assert!(ok);
        assert_eq!(Settings::load_from(&path), v1);
        let v2 = Settings {
            quality: "two_bit".to_string(),
            compress: true,
            ..Settings::default()
        };
        v2.save_to(&path).unwrap();
        assert_eq!(Settings::load_from(&path), v2);
        let leftovers = temp_leftovers(dir.path());
        assert!(leftovers.is_empty(), "temp leftovers: {leftovers:?}");
    }

    #[test]
    fn save_to_failure_preserves_existing_directory_and_leaves_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("settings.json");
        std::fs::create_dir(&dest).unwrap();
        let result = Settings::default().save_to(&dest);
        assert!(result.is_err(), "saving onto a directory must fail: {result:?}");
        assert!(dest.is_dir());
        let leftovers = temp_leftovers(dir.path());
        assert!(leftovers.is_empty(), "temp leftovers: {leftovers:?}");
    }

    #[test]
    fn save_returns_bool_signature_and_save_to_success_is_ok() {
        // No seam exists to redirect `config_path()` (it resolves the
        // real user config dir), so do not call `save()` here — that
        // would overwrite the developer's real settings.json. This
        // function-pointer assertion pins `save() -> bool` at compile
        // time without touching disk; the boolean success path is
        // asserted through `save_to` on a path we control.
        let save_fn: fn(&Settings) -> bool = Settings::save;
        let _ = save_fn;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.json");
        let ok: bool = Settings::default().save_to(&path).is_ok();
        assert!(ok);
        assert_eq!(Settings::load_from(&path), Settings::default());
        let leftovers = temp_leftovers(dir.path());
        assert!(leftovers.is_empty(), "temp leftovers: {leftovers:?}");
    }

    #[test]
    fn progress_defaults_from_old_file_and_roundtrip() {
        // Old-format file (no progress fields): rho defaults ON.
        let s: Settings = serde_json::from_str(r#"{"font_size":20}"#).unwrap();
        assert!(s.progress_enabled);
        assert!(!s.progress_top_position);
        assert!(s.progress_hide_on_cover);
        assert!(s.progress_show_book_line);
        assert!(s.progress_show_chapter_marks);
        assert!(!s.progress_show_chapter_progress);
        assert!(!s.progress_full_width);
        assert!(s.progress_show_page_info);
        assert!(s.progress_show_book_percent);
        assert!(s.progress_show_chapter_page);
        assert!(!s.progress_show_chapter_percent);
        assert_eq!(s.progress_font_size, 14);
        assert_eq!(s.progress_edge_margin, 0);
        assert_eq!(s.progress_side_margin, 0);
        let cs = s.to_convert_settings();
        assert!(cs.progress.enabled);
        assert_eq!(cs.progress.font_size, 14);

        // Changed values roundtrip and map (clamped to panel ranges).
        let mut s = Settings::default();
        s.progress_enabled = false;
        s.progress_top_position = true;
        s.progress_hide_on_cover = false;
        s.progress_show_book_line = false;
        s.progress_show_chapter_marks = false;
        s.progress_show_chapter_progress = true;
        s.progress_full_width = true;
        s.progress_show_page_info = false;
        s.progress_show_book_percent = false;
        s.progress_show_chapter_page = false;
        s.progress_show_chapter_percent = true;
        s.progress_font_size = 99;
        s.progress_edge_margin = 99;
        s.progress_side_margin = 99;
        let text = serde_json::to_string(&s).unwrap();
        let back: Settings = serde_json::from_str(&text).unwrap();
        assert_eq!(back, s);
        let cs = back.to_convert_settings();
        assert!(!cs.progress.enabled);
        assert!(cs.progress.top_position);
        assert!(!cs.progress.hide_on_cover);
        assert!(cs.progress.show_chapter_progress);
        assert!(cs.progress.full_width);
        assert!(cs.progress.show_chapter_percent);
        assert_eq!(cs.progress.font_size, 20);
        assert_eq!(cs.progress.edge_margin, 30);
        assert_eq!(cs.progress.side_margin, 30);
    }
}
