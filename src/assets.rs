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

/// Hyphenation pattern languages bundled in [`HYPH_FILES`]:
/// `(code, display name)` pairs sorted by code, where `code` is the
/// pattern file name minus `.pattern`. Codes are the dictionary ids
/// the C++ wrapper activates (`<code>.pattern`): full tags like
/// `en-gb`/`pt-br` must match their file names exactly. Used by the
/// settings UI language combo and by the worker's Auto-language
/// resolution. Display names follow the rho.sh converter's labels
/// where it has an entry (`../x4converter.rho.sh/index.html`).
pub const HYPH_LANGUAGES: &[(&str, &str)] = &[
    ("ar", "Arabic"),
    ("bg", "Bulgarian"),
    ("bn", "Bengali"),
    ("ca", "Catalan"),
    ("cs", "Czech"),
    ("cy", "Welsh"),
    ("da", "Danish"),
    ("de", "German"),
    ("el", "Greek"),
    ("en", "English"),
    ("en-gb", "English (UK)"),
    ("eo", "Esperanto"),
    ("es", "Spanish"),
    ("et", "Estonian"),
    ("eu", "Basque"),
    ("fa", "Persian"),
    ("fi", "Finnish"),
    ("fr", "French"),
    ("fur", "Friulian"),
    ("ga", "Irish"),
    ("gl", "Galician"),
    ("gu", "Gujarati"),
    ("hr", "Croatian"),
    ("hu", "Hungarian"),
    ("hy", "Armenian"),
    ("is", "Icelandic"),
    ("it", "Italian"),
    ("ka", "Georgian"),
    ("la", "Latin"),
    ("lt", "Lithuanian"),
    ("lv", "Latvian"),
    ("mk", "Macedonian"),
    ("mr", "Marathi"),
    ("nl", "Dutch"),
    ("no", "Norwegian"),
    ("oc", "Occitan"),
    ("pa", "Panjabi"),
    ("pl", "Polish"),
    ("pms", "Piedmontese"),
    ("pt", "Portuguese"),
    ("pt-br", "Portuguese (Brazil)"),
    ("rm", "Romansh"),
    ("ro", "Romanian"),
    ("ru", "Russian"),
    ("sk", "Slovak"),
    ("sl", "Slovenian"),
    ("sr", "Serbian"),
    ("sv", "Swedish"),
    ("ta", "Tamil"),
    ("te", "Telugu"),
    ("tr", "Turkish"),
    ("uk", "Ukrainian"),
    ("zh-latn-pinyin", "Chinese (Pinyin)"),
    ("zu", "Zulu"),
];

/// Whether `code` names a bundled hyphenation pattern (exact,
/// case-sensitive match against [`HYPH_LANGUAGES`] codes).
pub fn has_hyph_language(code: &str) -> bool {
    HYPH_LANGUAGES.iter().any(|(c, _)| *c == code)
}

const HYPH_FILES: &[(&str, &[u8])] = &[
    ("ar.pattern", include_bytes!("../assets/hyph/ar.pattern")),
    ("bg.pattern", include_bytes!("../assets/hyph/bg.pattern")),
    ("bn.pattern", include_bytes!("../assets/hyph/bn.pattern")),
    ("ca.pattern", include_bytes!("../assets/hyph/ca.pattern")),
    ("cs.pattern", include_bytes!("../assets/hyph/cs.pattern")),
    ("cy.pattern", include_bytes!("../assets/hyph/cy.pattern")),
    ("da.pattern", include_bytes!("../assets/hyph/da.pattern")),
    ("de.pattern", include_bytes!("../assets/hyph/de.pattern")),
    ("el.pattern", include_bytes!("../assets/hyph/el.pattern")),
    ("en.pattern", include_bytes!("../assets/hyph/en.pattern")),
    ("en-gb.pattern", include_bytes!("../assets/hyph/en-gb.pattern")),
    ("eo.pattern", include_bytes!("../assets/hyph/eo.pattern")),
    ("es.pattern", include_bytes!("../assets/hyph/es.pattern")),
    ("et.pattern", include_bytes!("../assets/hyph/et.pattern")),
    ("eu.pattern", include_bytes!("../assets/hyph/eu.pattern")),
    ("fa.pattern", include_bytes!("../assets/hyph/fa.pattern")),
    ("fi.pattern", include_bytes!("../assets/hyph/fi.pattern")),
    ("fr.pattern", include_bytes!("../assets/hyph/fr.pattern")),
    ("fur.pattern", include_bytes!("../assets/hyph/fur.pattern")),
    ("ga.pattern", include_bytes!("../assets/hyph/ga.pattern")),
    ("gl.pattern", include_bytes!("../assets/hyph/gl.pattern")),
    ("gu.pattern", include_bytes!("../assets/hyph/gu.pattern")),
    ("hr.pattern", include_bytes!("../assets/hyph/hr.pattern")),
    ("hu.pattern", include_bytes!("../assets/hyph/hu.pattern")),
    ("hy.pattern", include_bytes!("../assets/hyph/hy.pattern")),
    ("is.pattern", include_bytes!("../assets/hyph/is.pattern")),
    ("it.pattern", include_bytes!("../assets/hyph/it.pattern")),
    ("ka.pattern", include_bytes!("../assets/hyph/ka.pattern")),
    ("la.pattern", include_bytes!("../assets/hyph/la.pattern")),
    ("lt.pattern", include_bytes!("../assets/hyph/lt.pattern")),
    ("lv.pattern", include_bytes!("../assets/hyph/lv.pattern")),
    ("mk.pattern", include_bytes!("../assets/hyph/mk.pattern")),
    ("mr.pattern", include_bytes!("../assets/hyph/mr.pattern")),
    ("nl.pattern", include_bytes!("../assets/hyph/nl.pattern")),
    ("no.pattern", include_bytes!("../assets/hyph/no.pattern")),
    ("oc.pattern", include_bytes!("../assets/hyph/oc.pattern")),
    ("pa.pattern", include_bytes!("../assets/hyph/pa.pattern")),
    ("pl.pattern", include_bytes!("../assets/hyph/pl.pattern")),
    ("pms.pattern", include_bytes!("../assets/hyph/pms.pattern")),
    ("pt.pattern", include_bytes!("../assets/hyph/pt.pattern")),
    ("pt-br.pattern", include_bytes!("../assets/hyph/pt-br.pattern")),
    ("rm.pattern", include_bytes!("../assets/hyph/rm.pattern")),
    ("ro.pattern", include_bytes!("../assets/hyph/ro.pattern")),
    ("ru.pattern", include_bytes!("../assets/hyph/ru.pattern")),
    ("sk.pattern", include_bytes!("../assets/hyph/sk.pattern")),
    ("sl.pattern", include_bytes!("../assets/hyph/sl.pattern")),
    ("sr.pattern", include_bytes!("../assets/hyph/sr.pattern")),
    ("sv.pattern", include_bytes!("../assets/hyph/sv.pattern")),
    ("ta.pattern", include_bytes!("../assets/hyph/ta.pattern")),
    ("te.pattern", include_bytes!("../assets/hyph/te.pattern")),
    ("tr.pattern", include_bytes!("../assets/hyph/tr.pattern")),
    ("uk.pattern", include_bytes!("../assets/hyph/uk.pattern")),
    (
        "zh-latn-pinyin.pattern",
        include_bytes!("../assets/hyph/zh-latn-pinyin.pattern"),
    ),
    ("zu.pattern", include_bytes!("../assets/hyph/zu.pattern")),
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
            .map(|(c, _)| format!("{c}.pattern"))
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

    #[test]
    fn hyph_files_on_disk_are_registered() {
        // Every assets/hyph/*.pattern file on disk must be registered
        // in HYPH_LANGUAGES (and vice versa): a copied-but-unregistered
        // pattern would silently never reach the UI/worker.
        let mut disk: Vec<String> = Vec::new();
        for entry in std::fs::read_dir("assets/hyph").unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(stem) = name.strip_suffix(".pattern") {
                disk.push(stem.to_string());
            }
        }
        disk.sort();
        let mut registered: Vec<String> = HYPH_LANGUAGES
            .iter()
            .map(|(c, _)| c.to_string())
            .collect();
        registered.sort();
        assert_eq!(disk, registered);
    }

    #[test]
    fn hyph_languages_match_embedded_files() {
        // Every HYPH_LANGUAGES code has exactly one embedded entry
        // and vice versa (no duplicates, no orphans either way).
        let mut codes: Vec<&str> = HYPH_LANGUAGES.iter().map(|(c, _)| *c).collect();
        codes.sort_unstable();
        codes.dedup();
        assert_eq!(codes.len(), HYPH_LANGUAGES.len(), "duplicate codes");
        let mut embedded: Vec<String> = HYPH_FILES
            .iter()
            .map(|(name, _)| {
                name.strip_suffix(".pattern")
                    .expect("embedded hyph file must end in .pattern")
                    .to_string()
            })
            .collect();
        embedded.sort();
        let code_strings: Vec<String> = codes.iter().map(|c| c.to_string()).collect();
        assert_eq!(code_strings, embedded);
        // Every embedded pattern is non-empty (a zero-byte include
        // would compile but never activate in crengine).
        for (name, bytes) in HYPH_FILES {
            assert!(!bytes.is_empty(), "{name} is empty");
        }
    }

    #[test]
    fn hyph_patterns_carry_crengine_headers() {
        // crengine's HyphDictionaryList::open only registers a
        // `.pattern` file whose <HyphenationDescription> carries
        // title/lang/lefthyphenmin/righthyphenmin attributes
        // (crhyphman.cpp HyphPatternReader::isValid); a headerless
        // file compiles and extracts fine but silently never
        // activates (the rho.sh copies needed headers injected).
        for (name, bytes) in HYPH_FILES {
            let text = String::from_utf8_lossy(bytes);
            for attr in ["title=\"", "lang=\"", "lefthyphenmin=\"", "righthyphenmin=\""] {
                assert!(
                    text.contains(attr),
                    "{name} is missing HyphenationDescription {attr} attribute"
                );
            }
        }
    }
}
