#ifndef XTC_CRENGINE_WRAPPER_H
#define XTC_CRENGINE_WRAPPER_H

#ifdef __cplusplus
extern "C" {
#endif

typedef struct XtcBook XtcBook;
typedef struct { int x, y, w, h; } XtcRect;

/* Opens a document. font_dir/hyph_dir may be NULL or "" (fall back to
 * system fonts / algorithmic hyphenation). Returns NULL on failure. */
XtcBook* xtc_book_open(const char* epub_path, const char* font_dir, const char* hyph_dir);
void     xtc_book_close(XtcBook* book);
void     xtc_book_set_screen(XtcBook* book, int width, int height, int dpi);
/* alignment: -1 = RESET to the view's initial default alignment
 * macro, 0=left, 1=center, 2=right, 3=justify, other = unchanged.
 * font_face: NULL = unchanged, "" = RESET to the view's initial
 * default face (captured at open), non-empty = force that face.
 * hyph_mode: 0=off, 1=dictionary (hyph_language names it), 2=
 * algorithmic; any other value falls back to legacy hyph_language
 * semantics (NULL = unchanged, "" = disabled, non-empty = dict).
 * font_weight <= 0 or word_spacing_pct <= 0: left unchanged.
 * ignore_doc_margins != 0: force the margin_* values (>= 0 each);
 * == 0: RESET all page margins to the values captured at open. */
void     xtc_book_set_typography(XtcBook* book, const char* font_face, int font_size,
                                 int line_spacing_pct, int margin_top, int margin_bottom,
                                 int margin_left, int margin_right, int alignment,
                                 const char* hyph_language, int hyph_mode,
                                 int font_weight, int word_spacing_pct,
                                 int ignore_doc_margins);
/* Font rasterization mode (crengine font_antialiasing_t /
 * hinting_mode_t values from lvfont.h: AA none=0, big=1, all=2,
 * gray=3, ...; hinting disabled=0, bytecode=1, autohint=2).
 * -1 = leave unchanged. Values persist on the book: every later
 * xtc_book_set_typography re-sends them, so a typography apply can
 * never silently revert the mode. The worker derives them from the
 * output quality (1-bit: AA none + bytecode hinting; 2-bit: AA all +
 * bytecode hinting) — rho.sh's fast-mode settings. */
void     xtc_book_set_rendering(XtcBook* book, int font_antialiasing, int font_hinting);
int      xtc_book_paginate(XtcBook* book);      /* 0 = ok */
int      xtc_book_page_count(XtcBook* book);
/* Renders page_index to an 8-bit grayscale buffer (0=black, 255=white),
 * owned by the book and valid until the next render/close on it.
 * Returns NULL on failure. */
const unsigned char* xtc_book_render_page(XtcBook* book, int page_index,
                                          int* out_width, int* out_height);
/* Image rectangles on a page, in page pixels (may extend past the
 * page edges; callers clamp). Collected by walking the page's
 * document range for <img>/<image> elements (ldomNode::getAbsRect +
 * LVDocView::docToWindowPoint); a generated cover page
 * (RN_PAGE_TYPE_COVER) reports one full-page rect. Returns the
 * number of rects written (<= capacity). */
int      xtc_book_image_rects(XtcBook* book, int page_index, XtcRect* out, int capacity);
/* TOC entries in document order (pre-order tree walk). `depths`, when
 * non-NULL, receives one byte per entry parallel to `start_pages`:
 * 0 = top level, 1 = child of a top-level entry, etc. NULL is
 * tolerated (depths are simply not written). */
int      xtc_book_toc(XtcBook* book, char* titles, int title_stride, int* start_pages,
                      unsigned char* depths, int capacity);
void     xtc_book_metadata(XtcBook* book, char* title, int title_cap,
                           char* author, int author_cap, char* language, int lang_cap);

#ifdef __cplusplus
}
#endif

#endif /* XTC_CRENGINE_WRAPPER_H */
