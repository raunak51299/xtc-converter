//! Persisted user settings (JSON).
//!
//! Stored at `settings.json` in the config dir reported by
//! `directories::ProjectDirs::from("", "", "epub-to-xtc")`. Loading is
//! tolerant: any error (missing file, unreadable, malformed JSON) falls
//! back to [`Settings::default`], and unknown fields are ignored so a
//! newer file still loads in this build. Saving is best-effort: a
//! failure only logs a warning, never panics the UI.
//!
//! `device`/`quality` are stored as stable strings ("X4"/"X3",
//! "one_bit"/"two_bit") rather than struct/enum dumps; unknown values
//! map back to the defaults in [`Settings::to_convert_settings`].

use crate::engine::{Device, Typography};
use crate::worker::{ConvertSettings, Quality};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// User settings persisted between runs.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    /// Device preset: "X4" or "X3".
    pub device: String,
    /// Page quality: "one_bit" or "two_bit".
    pub quality: String,
    pub font_face: String,
    pub font_size: u16,
    pub line_spacing_pct: u16,
    pub margin: u16,
    /// 0=left, 1=center, 2=right, 3=justify.
    pub alignment: u8,
    pub hyphenation: bool,
    pub dither: bool,
    /// 0.0..=1.0
    pub dither_strength: f32,
    /// Export as compressed XTCZ.
    pub compress: bool,
    pub window_width: f32,
    pub window_height: f32,
}

impl Default for Settings {
    fn default() -> Self {
        // Mirrors the app/worker defaults: X4, 1-bit, the default
        // typography, no dithering, uncompressed, initial window size
        // from `main`.
        let typo = Typography::default();
        Settings {
            device: "X4".to_string(),
            quality: "one_bit".to_string(),
            font_face: typo.font_face,
            font_size: typo.font_size,
            line_spacing_pct: typo.line_spacing_pct,
            margin: typo.margin,
            alignment: typo.alignment,
            hyphenation: false,
            dither: false,
            dither_strength: 1.0,
            compress: false,
            window_width: 1100.0,
            window_height: 760.0,
        }
    }
}

impl Settings {
    /// Path of the JSON settings file in the config dir.
    pub fn config_path() -> Option<PathBuf> {
        directories::ProjectDirs::from("", "", "epub-to-xtc")
            .map(|dirs| dirs.config_dir().join("settings.json"))
    }

    /// Load the persisted settings, falling back to defaults on any
    /// error (no config dir, missing/unreadable file, invalid JSON).
    pub fn load() -> Settings {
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

    /// Persist these settings as JSON (best-effort: failures are
    /// logged to stderr, never panic).
    pub fn save(&self) {
        let Some(path) = Self::config_path() else {
            return;
        };
        self.save_to(&path);
    }

    /// Write these settings to `path` (creating parent dirs);
    /// split out for testing against a temporary file.
    fn save_to(&self, path: &std::path::Path) {
        let result = (|| -> std::io::Result<()> {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let text =
                serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
            std::fs::write(path, text)
        })();
        if let Err(e) = result {
            eprintln!(
                "warning: failed to save settings to {}: {e}",
                path.display()
            );
        }
    }

    /// Map onto the worker's conversion settings (title/author
    /// overrides stay `None` here; the app fills them from its text
    /// fields, and derives the hyphenation language from the book).
    /// Values are clamped to the ranges the settings panel offers, so
    /// a hand-edited or corrupted file cannot produce absurd layout.
    pub fn to_convert_settings(&self) -> ConvertSettings {
        let mut typography = Typography::default();
        if !self.font_face.trim().is_empty() {
            typography.font_face = self.font_face.clone();
        }
        typography.font_size = self.font_size.clamp(14, 40);
        typography.line_spacing_pct = self.line_spacing_pct.clamp(80, 160);
        typography.margin = self.margin.min(40);
        typography.alignment = self.alignment.min(3);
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
            dither: self.dither,
            dither_strength: if self.dither_strength.is_finite() {
                self.dither_strength.clamp(0.0, 1.0)
            } else {
                1.0
            },
            title_override: None,
            author_override: None,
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
    fn save_and_load_roundtrip_via_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sub").join("settings.json");
        let s = Settings {
            compress: true,
            quality: "two_bit".to_string(),
            window_width: 800.0,
            ..Settings::default()
        };
        s.save_to(&path);
        assert!(path.exists());
        assert_eq!(Settings::load_from(&path), s);
        // Missing/corrupt files fall back to defaults.
        assert_eq!(Settings::load_from(&dir.path().join("nope.json")), Settings::default());
    }
}
