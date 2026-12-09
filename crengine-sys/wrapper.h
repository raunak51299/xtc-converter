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
/* alignment: 0=left, 1=center, 2=right, 3=justify. font_face may be
 * NULL or "" (unchanged). hyph_language: NULL = unchanged, "" =
 * hyphenation DISABLED, non-empty = enabled for that language.
 * Numeric fields <= 0 are left unchanged. */
void     xtc_book_set_typography(XtcBook* book, const char* font_face, int font_size,
                                 int line_spacing_pct, int margin_top, int margin_bottom,
                                 int margin_left, int margin_right, int alignment,
                                 const char* hyph_language);
int      xtc_book_paginate(XtcBook* book);      /* 0 = ok */
int      xtc_book_page_count(XtcBook* book);
/* Renders page_index to an 8-bit grayscale buffer (0=black, 255=white),
 * owned by the book and valid until the next render/close on it.
 * Returns NULL on failure. */
const unsigned char* xtc_book_render_page(XtcBook* book, int page_index,
                                          int* out_width, int* out_height);
/* NOTE: crengine-ng @3068d97 has no public per-page image-rectangle
 * accessor, so this currently always returns 0. */
int      xtc_book_image_rects(XtcBook* book, int page_index, XtcRect* out, int capacity);
int      xtc_book_toc(XtcBook* book, char* titles, int title_stride, int* start_pages, int capacity);
void     xtc_book_metadata(XtcBook* book, char* title, int title_cap,
                           char* author, int author_cap, char* language, int lang_cap);

#ifdef __cplusplus
}
#endif

#endif /* XTC_CRENGINE_WRAPPER_H */
