//! Export helpers: filename sanitization, export-path construction,
//! zero-page rejection, and TOC-to-container chapter conversion.

use crate::worker::{Quality, TocChapter};
use std::path::{Path, PathBuf};

/// Replace `<>:"/\|?*` and control chars with `_`, trim trailing
/// dots/spaces, and fall back to `"book"` when nothing remains.
pub fn sanitize_filename(title: &str) -> String {
    let sanitized: String = title
        .chars()
        .map(|c| {
            if matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') || c.is_control() {
                '_'
            } else {
                c
            }
        })
        .collect();
    let trimmed = sanitized.trim_end_matches(['.', ' ']);
    if trimmed.is_empty() {
        "book".to_string()
    } else {
        trimmed.to_string()
    }
}

/// Default export path for `title` at `quality` (the COMPLETED
/// snapshot's quality, not the current panel selection) and the
/// export-time compression choice. Extension: `xtc` (1-bit),
/// `xtch` (2-bit), or `xtcz` (compressed, either format).
pub fn export_path_for(title: &str, quality: Quality, compressed: bool) -> PathBuf {
    let ext = if compressed {
        "xtcz"
    } else {
        match quality {
            Quality::OneBit => "xtc",
            Quality::TwoBit => "xtch",
        }
    };
    PathBuf::from(format!("{}.{}", sanitize_filename(title), ext))
}

/// Single-page export extension for a completed snapshot's quality:
/// `xtg` (1-bit) or `xth` (2-bit) — the encoded page formats
/// themselves, unlike the whole-book `xtc`/`xtch` containers.
pub fn page_export_extension(quality: Quality) -> &'static str {
    match quality {
        Quality::OneBit => "xtg",
        Quality::TwoBit => "xth",
    }
}

/// Default single-page export filename: `page_<n>.<ext>` with `n`
/// 1-based (the preview's "Page N"), extension from `quality`.
pub fn page_export_filename(page_index: usize, quality: Quality) -> String {
    format!(
        "page_{}.{}",
        page_index + 1,
        page_export_extension(quality)
    )
}

/// Write one encoded page's bytes to `dest` via a random O_EXCL
/// temporary sibling + single rename (the same discipline as
/// whole-book export), so readers never observe a partial file and
/// a pre-planted predictable temp name/symlink is never followed.
/// On any error the temp is removed and a previous `dest` is never
/// deleted. Bytes pass through unchanged: what is written is exactly
/// the displayed page's XTG/XTH encoding, header included.
pub fn write_page_file(dest: &Path, bytes: &[u8]) -> Result<(), String> {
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

/// Reject exporting a book with no pages.
pub fn ensure_exportable(page_count: usize) -> Result<(), String> {
    if page_count == 0 {
        Err("no pages to export".to_string())
    } else {
        Ok(())
    }
}

/// Convert the worker's 1-based TOC into container chapters with
/// inclusive ranges clamped to `1..=page_count`. Each chapter ends
/// the page before the next chapter starts (never before its own
/// start); the last ends at `page_count`. Duplicate (clamped) start
/// pages merge, keeping the first title. An empty book yields no
/// chapters.
pub fn chapters_from_toc(toc: &[TocChapter], page_count: usize) -> Vec<xtc_core::container::Chapter> {
    let total = page_count.min(u16::MAX as usize) as u16;
    if total == 0 {
        return Vec::new();
    }
    // Clamp starts and merge duplicates (first title wins).
    let mut starts: Vec<(String, u16)> = Vec::new();
    for ch in toc {
        let start = ch.start_page.clamp(1, total);
        if starts.iter().any(|(_, s)| *s == start) {
            continue;
        }
        starts.push((ch.title.clone(), start));
    }
    starts
        .iter()
        .enumerate()
        .map(|(i, (name, start))| {
            let end = match starts.get(i + 1) {
                Some((_, next)) => next.saturating_sub(1).clamp(*start, total),
                None => total.max(*start),
            };
            xtc_core::container::Chapter {
                name: name.clone(),
                start_page: *start,
                end_page: end,
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::worker::{Quality, TocChapter};
    use std::path::PathBuf;
    use xtc_core::container::Chapter;

    #[test]
    fn sanitizes_filenames() {
        assert_eq!(sanitize_filename("A/B: C?*"), "A_B_ C__");
        assert_eq!(sanitize_filename("..."), "book");
        assert_eq!(sanitize_filename(""), "book");
        assert_eq!(sanitize_filename("Normal Title"), "Normal Title");
    }

    #[test]
    fn sanitizes_control_chars_and_trailing_dots() {
        assert_eq!(sanitize_filename("A\tB\nC"), "A_B_C");
        assert_eq!(sanitize_filename("Title...  "), "Title");
        assert_eq!(sanitize_filename("   "), "book");
    }

    #[test]
    fn extensions_follow_format() {
        assert_eq!(
            export_path_for("B", Quality::OneBit, false),
            PathBuf::from("B.xtc")
        );
        assert_eq!(
            export_path_for("B", Quality::TwoBit, false),
            PathBuf::from("B.xtch")
        );
        assert_eq!(
            export_path_for("B", Quality::OneBit, true),
            PathBuf::from("B.xtcz")
        );
    }

    #[test]
    fn compressed_extension_wins_and_title_is_sanitized() {
        // XTCZ wraps either page format, so compression takes
        // precedence over the xtc/xtch distinction.
        assert_eq!(
            export_path_for("B", Quality::TwoBit, true),
            PathBuf::from("B.xtcz")
        );
        assert_eq!(
            export_path_for("A/B", Quality::OneBit, false),
            PathBuf::from("A_B.xtc")
        );
        assert_eq!(
            export_path_for("", Quality::OneBit, false),
            PathBuf::from("book.xtc")
        );
    }

    #[test]
    fn empty_export_is_rejected() {
        assert!(ensure_exportable(0).is_err());
        assert!(ensure_exportable(1).is_ok());
        assert_eq!(ensure_exportable(0), Err("no pages to export".to_string()));
    }

    #[test]
    fn chapters_are_converted_to_one_based_inclusive_ranges() {
        let toc = vec![
            TocChapter {
                title: "One".into(),
                start_page: 1,
                depth: 0,
            },
            TocChapter {
                title: "Two".into(),
                start_page: 5,
                depth: 1,
            },
            TocChapter {
                title: "Three".into(),
                start_page: 5,
                depth: 1,
            },
        ];
        let ch = chapters_from_toc(&toc, 10);
        assert_eq!(
            ch[0],
            Chapter {
                name: "One".into(),
                start_page: 1,
                end_page: 4
            }
        );
        assert_eq!(
            ch[1],
            Chapter {
                name: "Two".into(),
                start_page: 5,
                end_page: 10
            }
        );
        assert_eq!(ch.len(), 2, "duplicate start pages merge, first title wins");
    }

    #[test]
    fn page_filename_and_extension_follow_quality() {
        assert_eq!(page_export_extension(Quality::OneBit), "xtg");
        assert_eq!(page_export_extension(Quality::TwoBit), "xth");
        // 1-based numbering (matches the preview's "Page N").
        assert_eq!(page_export_filename(0, Quality::OneBit), "page_1.xtg");
        assert_eq!(page_export_filename(4, Quality::TwoBit), "page_5.xth");
        assert_eq!(page_export_filename(41, Quality::OneBit), "page_42.xtg");
    }

    #[test]
    fn page_file_bytes_pass_through_unchanged() {
        // The written bytes must be exactly the displayed page's
        // encoded bytes (XTG/XTH incl. header): temp+rename must not
        // transform anything, and no temp sibling may be left behind.
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("page_1.xtg");
        let bytes: Vec<u8> = b"XTG\0fake-page-bytes".to_vec();
        write_page_file(&dest, &bytes).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), bytes);
        let names: Vec<String> = std::fs::read_dir(dir.path())
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, vec!["page_1.xtg".to_string()]);
    }

    fn page_tmp_leftovers(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .unwrap()
            .flatten()
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .filter(|n| n.contains(".tmp"))
            .collect();
        names.sort();
        names
    }

    #[test]
    fn page_file_replaces_existing_and_leaves_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("page_1.xtg");
        std::fs::write(&dest, b"old-page").unwrap();
        write_page_file(&dest, b"new-page").unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"new-page");
        assert_eq!(page_tmp_leftovers(dir.path()), Vec::<String>::new());
    }

    #[test]
    fn page_file_failure_preserves_dest_and_leaves_no_temp() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("page_1.xtg");
        std::fs::create_dir(&dest).unwrap();
        std::fs::write(dest.join("keep.txt"), b"keep-me").unwrap();
        assert!(write_page_file(&dest, b"new-page").is_err());
        assert!(dest.is_dir());
        assert_eq!(std::fs::read(dest.join("keep.txt")).unwrap(), b"keep-me");
        assert_eq!(page_tmp_leftovers(dir.path()), Vec::<String>::new());
    }

    #[test]
    fn page_file_ignores_preplanted_predictable_tmp_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("page_1.xtg");
        let pid = std::process::id();
        for i in 0..64 {
            std::fs::create_dir(dir.path().join(format!(".page_1.xtg.tmp-{pid}-{i}"))).unwrap();
        }
        write_page_file(&dest, b"new-page").unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"new-page");
    }

    #[test]
    fn page_file_does_not_clobber_preplanted_predictable_tmp_files() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("page_1.xtg");
        let pid = std::process::id();
        let mut planted = Vec::new();
        for i in 0..64 {
            let p = dir.path().join(format!(".page_1.xtg.tmp-{pid}-{i}"));
            std::fs::write(&p, format!("planted-{i}")).unwrap();
            planted.push(p);
        }
        write_page_file(&dest, b"new-page").unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"new-page");
        for (i, p) in planted.iter().enumerate() {
            assert_eq!(
                std::fs::read(p).unwrap_or_default(),
                format!("planted-{i}").into_bytes(),
                "pre-planted file {p:?} was clobbered/consumed"
            );
        }
    }

    #[test]
    fn chapters_clamp_to_page_count() {
        let toc = vec![
            TocChapter {
                title: "Zero".into(),
                start_page: 0,
                depth: 0,
            },
            TocChapter {
                title: "Beyond".into(),
                start_page: 999,
                depth: 0,
            },
        ];
        let ch = chapters_from_toc(&toc, 10);
        assert_eq!(
            ch[0],
            Chapter {
                name: "Zero".into(),
                start_page: 1,
                end_page: 9
            }
        );
        assert_eq!(ch[1].start_page, 10);
        assert_eq!(ch[1].end_page, 10);
        assert!(chapters_from_toc(&toc, 0).is_empty());
    }
}
