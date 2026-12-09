//! Embedded fonts and hyphenation patterns.
//!
//! The font and pattern files under `assets/` are embedded in the binary
//! with `include_bytes!` and extracted to a cache directory on first use
//! (see [`Assets::prepare`]). Extraction skips files that already exist
//! with the expected length, and writes via a unique temporary sibling
//! followed by a rename so concurrent `prepare()` calls cannot observe a
//! partially written file.

use anyhow::{Context, Result};
use directories::ProjectDirs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// Directories holding the extracted fonts and hyphenation dictionaries,
/// suitable to hand to `crengine-sys` via `Engine::open`.
pub struct Assets {
    pub font_dir: PathBuf,
    pub hyph_dir: PathBuf,
}

const FONT_FILES: &[(&str, &[u8])] = &[
    (
        "Literata-Regular.ttf",
        include_bytes!("../assets/fonts/Literata-Regular.ttf"),
    ),
    (
        "Literata-Italic.ttf",
        include_bytes!("../assets/fonts/Literata-Italic.ttf"),
    ),
    (
        "EBGaramond-Regular.ttf",
        include_bytes!("../assets/fonts/EBGaramond-Regular.ttf"),
    ),
    (
        "EBGaramond-Italic.ttf",
        include_bytes!("../assets/fonts/EBGaramond-Italic.ttf"),
    ),
    (
        "CrimsonPro-Regular.ttf",
        include_bytes!("../assets/fonts/CrimsonPro-Regular.ttf"),
    ),
    (
        "CrimsonPro-Italic.ttf",
        include_bytes!("../assets/fonts/CrimsonPro-Italic.ttf"),
    ),
    (
        "NotoSerif-Regular.ttf",
        include_bytes!("../assets/fonts/NotoSerif-Regular.ttf"),
    ),
    (
        "NotoSerif-Italic.ttf",
        include_bytes!("../assets/fonts/NotoSerif-Italic.ttf"),
    ),
    (
        "NotoSans-Regular.ttf",
        include_bytes!("../assets/fonts/NotoSans-Regular.ttf"),
    ),
    (
        "NotoSans-Italic.ttf",
        include_bytes!("../assets/fonts/NotoSans-Italic.ttf"),
    ),
    (
        "SourceSerif4-Regular.ttf",
        include_bytes!("../assets/fonts/SourceSerif4-Regular.ttf"),
    ),
    (
        "SourceSerif4-Italic.ttf",
        include_bytes!("../assets/fonts/SourceSerif4-Italic.ttf"),
    ),
    (
        "Lora-Regular.ttf",
        include_bytes!("../assets/fonts/Lora-Regular.ttf"),
    ),
    ("Lora-Italic.ttf", include_bytes!("../assets/fonts/Lora-Italic.ttf")),
    (
        "OpenSans-Regular.ttf",
        include_bytes!("../assets/fonts/OpenSans-Regular.ttf"),
    ),
    (
        "OpenSans-Italic.ttf",
        include_bytes!("../assets/fonts/OpenSans-Italic.ttf"),
    ),
    (
        "Merriweather-Regular.ttf",
        include_bytes!("../assets/fonts/Merriweather-Regular.ttf"),
    ),
    (
        "Merriweather-Italic.ttf",
        include_bytes!("../assets/fonts/Merriweather-Italic.ttf"),
    ),
];

/// Hyphenation pattern language codes bundled in [`HYPH_FILES`]
/// (file name minus `.pattern`), sorted. Used by the settings UI
/// language combo and by the worker's Auto-language resolution.
pub const HYPH_LANGUAGES: &[&str] = &[
    "ar", "bg", "bn", "cs", "da", "de", "el", "en", "en-gb", "es", "fa", "fi", "fr", "gu",
    "hu", "it", "mr", "nl", "pa", "pl", "pt", "ru", "ta", "te", "uk", "zh-latn-pinyin",
];

const HYPH_FILES: &[(&str, &[u8])] = &[
    ("ar.pattern", include_bytes!("../assets/hyph/ar.pattern")),
    ("bg.pattern", include_bytes!("../assets/hyph/bg.pattern")),
    ("bn.pattern", include_bytes!("../assets/hyph/bn.pattern")),
    ("cs.pattern", include_bytes!("../assets/hyph/cs.pattern")),
    ("da.pattern", include_bytes!("../assets/hyph/da.pattern")),
    ("de.pattern", include_bytes!("../assets/hyph/de.pattern")),
    ("el.pattern", include_bytes!("../assets/hyph/el.pattern")),
    ("en.pattern", include_bytes!("../assets/hyph/en.pattern")),
    ("en-gb.pattern", include_bytes!("../assets/hyph/en-gb.pattern")),
    ("es.pattern", include_bytes!("../assets/hyph/es.pattern")),
    ("fa.pattern", include_bytes!("../assets/hyph/fa.pattern")),
    ("fi.pattern", include_bytes!("../assets/hyph/fi.pattern")),
    ("fr.pattern", include_bytes!("../assets/hyph/fr.pattern")),
    ("gu.pattern", include_bytes!("../assets/hyph/gu.pattern")),
    ("hu.pattern", include_bytes!("../assets/hyph/hu.pattern")),
    ("it.pattern", include_bytes!("../assets/hyph/it.pattern")),
    ("mr.pattern", include_bytes!("../assets/hyph/mr.pattern")),
    ("nl.pattern", include_bytes!("../assets/hyph/nl.pattern")),
    ("pa.pattern", include_bytes!("../assets/hyph/pa.pattern")),
    ("pl.pattern", include_bytes!("../assets/hyph/pl.pattern")),
    ("pt.pattern", include_bytes!("../assets/hyph/pt.pattern")),
    ("ru.pattern", include_bytes!("../assets/hyph/ru.pattern")),
    ("ta.pattern", include_bytes!("../assets/hyph/ta.pattern")),
    ("te.pattern", include_bytes!("../assets/hyph/te.pattern")),
    ("uk.pattern", include_bytes!("../assets/hyph/uk.pattern")),
    (
        "zh-latn-pinyin.pattern",
        include_bytes!("../assets/hyph/zh-latn-pinyin.pattern"),
    ),
];

static TMP_COUNTER: AtomicU32 = AtomicU32::new(0);

impl Assets {
    /// Extract the embedded assets into the per-user cache directory
    /// (`directories::ProjectDirs` cache dir), reusing files that are
    /// already present with the expected length.
    pub fn prepare() -> Result<Assets> {
        let base = match ProjectDirs::from("com", "xtc-converter", "xtc-converter") {
            Some(dirs) => dirs.cache_dir().to_path_buf(),
            None => std::env::temp_dir().join("xtc-converter-cache"),
        };
        // One-time migration from the pre-rename cache: copy the legacy
        // fonts/hyph dirs (includes user-uploaded custom fonts) when the
        // new cache is empty. Best-effort; extraction below fills any gaps.
        if !base.join("fonts").join("Literata-Regular.ttf").exists() {
            if let Some(legacy) =
                ProjectDirs::from("com", "epub-to-xtc", "epub-to-xtc").map(|d| d.cache_dir().to_path_buf())
            {
                for sub in ["fonts", "hyph"] {
                    let src = legacy.join(sub);
                    if src.is_dir() {
                        let dst = base.join(sub);
                        if let Ok(entries) = std::fs::read_dir(&src) {
                            let _ = std::fs::create_dir_all(&dst);
                            for entry in entries.flatten() {
                                if entry.path().is_file() {
                                    let _ = std::fs::copy(entry.path(), dst.join(entry.file_name()));
                                }
                            }
                        }
                    }
                }
            }
        }
        Self::prepare_into(&base)
    }

    /// Extract the embedded assets under `base` (`base/fonts`,
    /// `base/hyph`), skipping files that already exist with the
    /// expected length.
    pub fn prepare_into(base: &Path) -> Result<Assets> {
        let font_dir = base.join("fonts");
        let hyph_dir = base.join("hyph");
        extract(&font_dir, FONT_FILES)
            .with_context(|| format!("extracting fonts to {}", font_dir.display()))?;
        extract(&hyph_dir, HYPH_FILES).with_context(|| {
            format!("extracting hyphenation patterns to {}", hyph_dir.display())
        })?;
        Ok(Assets { font_dir, hyph_dir })
    }
}

fn extract(dir: &Path, files: &[(&str, &[u8])]) -> Result<()> {
    std::fs::create_dir_all(dir)
        .with_context(|| format!("creating asset directory {}", dir.display()))?;
    for (name, bytes) in files {
        let dest = dir.join(name);
        if let Ok(meta) = std::fs::metadata(&dest) {
            if meta.len() == bytes.len() as u64 {
                continue;
            }
        }
        // Write to a unique temporary sibling, then rename into place, so
        // concurrent prepare() calls never see a half-written file.
        let unique = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
        let tmp = dir.join(format!(".{name}.tmp-{}-{unique}", std::process::id()));
        std::fs::write(&tmp, bytes).with_context(|| format!("writing asset {}", tmp.display()))?;
        if let Err(e) = std::fs::rename(&tmp, &dest) {
            let _ = std::fs::remove_file(&tmp);
            // Another thread may have won the race; accept its result if
            // the destination now has the expected length.
            let ok = std::fs::metadata(&dest)
                .map(|m| m.len() == bytes.len() as u64)
                .unwrap_or(false);
            if !ok {
                return Err(e).with_context(|| format!("installing asset {}", dest.display()));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_into_creates_expected_files() {
        let dir = tempfile::tempdir().unwrap();
        let assets = Assets::prepare_into(dir.path()).unwrap();

        let expected_fonts = [
            "Literata-Regular.ttf",
            "Literata-Italic.ttf",
            "EBGaramond-Regular.ttf",
            "EBGaramond-Italic.ttf",
            "CrimsonPro-Regular.ttf",
            "CrimsonPro-Italic.ttf",
            "NotoSerif-Regular.ttf",
            "NotoSerif-Italic.ttf",
            "NotoSans-Regular.ttf",
            "NotoSans-Italic.ttf",
            "SourceSerif4-Regular.ttf",
            "SourceSerif4-Italic.ttf",
            "Lora-Regular.ttf",
            "Lora-Italic.ttf",
            "OpenSans-Regular.ttf",
            "OpenSans-Italic.ttf",
            "Merriweather-Regular.ttf",
            "Merriweather-Italic.ttf",
        ];
        assert_eq!(expected_fonts.len(), FONT_FILES.len());
        for name in expected_fonts {
            let path = assets.font_dir.join(name);
            assert!(path.exists(), "missing font file: {}", path.display());
            let bytes = std::fs::read(&path).unwrap();
            assert!(bytes.len() >= 4, "{} is too small", path.display());
            let magic = &bytes[..4];
            assert!(
                magic == [0x00, 0x01, 0x00, 0x00] || magic == b"OTTO",
                "{} does not start with TrueType magic (got {:02x?})",
                path.display(),
                magic
            );
        }

        let expected_patterns: Vec<String> = HYPH_LANGUAGES
            .iter()
            .map(|c| format!("{c}.pattern"))
            .collect();
        assert_eq!(expected_patterns.len(), HYPH_FILES.len());
        for name in expected_patterns {
            let path = assets.hyph_dir.join(name);
            assert!(
                path.exists(),
                "missing hyphenation file: {}",
                path.display()
            );
            assert!(
                std::fs::metadata(&path).unwrap().len() > 0,
                "{} is empty",
                path.display()
            );
        }
    }
}
