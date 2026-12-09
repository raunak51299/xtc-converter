//! Rust bindings for the `crengine-sys` C ABI wrapper (`wrapper.cpp`)
//! over a locally built static `libcrengine-ng.a`.
//!
//! The declarations below mirror `wrapper.h` exactly; link flags are
//! emitted by `build.rs` (no `#[link]` attributes here).

#![allow(non_camel_case_types)]

use std::os::raw::{c_char, c_int, c_uchar};

/// Opaque book handle (owned by the C++ wrapper).
#[repr(C)]
pub struct XtcBook {
    _private: [u8; 0],
}

/// Axis-aligned rectangle, in page pixels.
#[repr(C)]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct XtcRect {
    pub x: c_int,
    pub y: c_int,
    pub w: c_int,
    pub h: c_int,
}

extern "C" {
    pub fn xtc_book_open(
        epub_path: *const c_char,
        font_dir: *const c_char,
        hyph_dir: *const c_char,
    ) -> *mut XtcBook;
    pub fn xtc_book_close(book: *mut XtcBook);
    pub fn xtc_book_set_screen(book: *mut XtcBook, width: c_int, height: c_int, dpi: c_int);
    pub fn xtc_book_set_typography(
        book: *mut XtcBook,
        font_face: *const c_char,
        font_size: c_int,
        line_spacing_pct: c_int,
        margin_top: c_int,
        margin_bottom: c_int,
        margin_left: c_int,
        margin_right: c_int,
        alignment: c_int,
        hyph_language: *const c_char,
        hyph_mode: c_int,
        font_weight: c_int,
        word_spacing_pct: c_int,
        ignore_doc_margins: c_int,
    );
    pub fn xtc_book_set_rendering(book: *mut XtcBook, font_antialiasing: c_int, font_hinting: c_int);
    /// Returns 0 on success.
    pub fn xtc_book_paginate(book: *mut XtcBook) -> c_int;
    pub fn xtc_book_page_count(book: *mut XtcBook) -> c_int;
    /// Returns a pointer to the wrapper-owned 8-bit grayscale buffer
    /// (valid until the next render/close on this book), or null.
    pub fn xtc_book_render_page(
        book: *mut XtcBook,
        page_index: c_int,
        out_width: *mut c_int,
        out_height: *mut c_int,
    ) -> *const c_uchar;
    pub fn xtc_book_image_rects(
        book: *mut XtcBook,
        page_index: c_int,
        out: *mut XtcRect,
        capacity: c_int,
    ) -> c_int;
    pub fn xtc_book_toc(
        book: *mut XtcBook,
        titles: *mut c_char,
        title_stride: c_int,
        start_pages: *mut c_int,
        depths: *mut c_uchar,
        capacity: c_int,
    ) -> c_int;
    pub fn xtc_book_metadata(
        book: *mut XtcBook,
        title: *mut c_char,
        title_cap: c_int,
        author: *mut c_char,
        author_cap: c_int,
        language: *mut c_char,
        lang_cap: c_int,
    );
}
