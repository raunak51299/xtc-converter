//! Export helpers: filename sanitization, export-path construction,
//! zero-page rejection, and TOC-to-container chapter conversion.

use crate::worker::{Quality, TocChapter};
use std::path::PathBuf;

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
