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
];

const HYPH_FILES: &[(&str, &[u8])] = &[
    ("en.pattern", include_bytes!("../assets/hyph/en.pattern")),
    ("de.pattern", include_bytes!("../assets/hyph/de.pattern")),
    ("fr.pattern", include_bytes!("../assets/hyph/fr.pattern")),
    ("es.pattern", include_bytes!("../assets/hyph/es.pattern")),
];

static TMP_COUNTER: AtomicU32 = AtomicU32::new(0);

impl Assets {
    /// Extract the embedded assets into the per-user cache directory
    /// (`directories::ProjectDirs` cache dir), reusing files that are
    /// already present with the expected length.
    pub fn prepare() -> Result<Assets> {
        let base = match ProjectDirs::from("com", "epub-to-xtc", "epub-to-xtc") {
            Some(dirs) => dirs.cache_dir().to_path_buf(),
            None => std::env::temp_dir().join("epub-to-xtc-cache"),
        };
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
        ];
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

        let expected_patterns = ["en.pattern", "de.pattern", "fr.pattern", "es.pattern"];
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
