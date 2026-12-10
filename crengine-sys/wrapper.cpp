// C ABI wrapper over crengine-ng's LVDocView (see wrapper.h).
//
// Patterns follow crengine-ng's own XTC exporter (crengine/src/xtcexport.cpp):
// Resize() + checkRender() to paginate, getPageList() + drawPageTo() into an
// LVGrayDrawBuf to rasterize a page, getToc()/updatePageNumbers() for the TOC.
//
// crengine keeps process-global state (font manager, hyphenation manager,
// gRenderDPI), so every entry point is serialized on one mutex: books are
// never used concurrently by this wrapper.

#include "wrapper.h"

#include <lvdocview.h>
#include <lvdocviewprops.h>
#include <lvfntman.h>
#include <crhyphman.h>
#include <crprops.h>
#include <lvgraydrawbuf.h>
#include <lvcolordrawbuf.h>
#include <ldomnode.h>
#include <ldomnodecallback.h>
#include <ldomxrange.h>
#include <lvpagesplitter.h>
#include <lvtocitem.h>
#include <lvpagesplitter.h>
#include <lvstring.h>

#include <algorithm>
#include <cctype>
#include <cstring>
#include <filesystem>
#include <mutex>
#include <set>
#include <string>
#include <tuple>
#include <vector>

namespace {

std::mutex g_mutex;
bool g_engine_inited = false;
// Font files already handed to fontMan (by path). Re-scanning a dir
// skips known files, so custom fonts copied into the font dir after
// engine init (or after a book was opened) are picked up by the next
// open / set_typography call without double-registering the rest.
std::set<std::string> g_registered_font_files;
std::string g_hyph_dir_inited; // hyph dir last passed to HyphMan::initDictionaries
bool g_hyph_inited = false;

struct XtcBookImpl {
    LVDocView* view = nullptr;
    int width = 480;
    int height = 800;
    int dpi = 0;
    std::vector<unsigned char> last_page; // cached 8-bit grayscale render
    std::string font_dir; // for live re-scans (custom fonts)
    // Initial (fresh-view) values captured at open, used as the
    // reset targets for "Default" font face / alignment / margins.
    // crengine props are sticky (propsApply stores every value into
    // m_props with no per-prop delete in CRPropAccessor), so the
    // only exact reset is re-applying the captured initial values:
    // getDefaultFontFace() for the face, the styles.def.align macro
    // for alignment, and the four margin props as initialized by
    // propsUpdateDefaults (limitValueList default index 6 = 8).
    std::string initial_font_face;
    std::string initial_align_macro;
    int initial_margins[4] = {8, 8, 8, 8}; // top, bottom, left, right
    // Font rasterization mode last set via xtc_book_set_rendering
    // (-1 = never set; engine defaults apply). Re-sent on every
    // set_typography so the mode persists across typography applies.
    int font_antialiasing = -1;
    int font_hinting = -1;
};

// Register .ttf/.ttc/.otf files found directly inside `dir`
// (non-recursive), skipping files already registered.
void registerFontsInDir(const std::string& dir) {
    if (dir.empty() || !fontMan) {
        return;
    }
    std::error_code ec;
    std::filesystem::path p(dir);
    if (!std::filesystem::is_directory(p, ec)) {
        return;
    }
    for (const auto& entry : std::filesystem::directory_iterator(p, ec)) {
        if (!entry.is_regular_file(ec)) {
            continue;
        }
        std::string ext = entry.path().extension().string();
        std::transform(ext.begin(), ext.end(), ext.begin(),
                       [](unsigned char c) { return (char)std::tolower(c); });
        if (ext == ".ttf" || ext == ".ttc" || ext == ".otf") {
            std::string path = entry.path().string();
            if (g_registered_font_files.insert(path).second) {
                fontMan->RegisterFont(lString8(path.c_str()));
            }
        }
    }
}

// One-time process-global engine init (fonts + hyphenation dictionaries).
// Must be called with g_mutex held.
void ensureEngineInit(const char* font_dir, const char* hyph_dir) {
    if (!g_engine_inited) {
        // System fonts via fontconfig (USE_FONTCONFIG=1 in this build).
        InitFontManager(lString8(""), true);
        g_engine_inited = true;
    }
    if (font_dir && font_dir[0]) {
        // Per-file dedupe inside registerFontsInDir makes this cheap
        // to repeat; it is what lets a custom font copied into the
        // dir later become visible without a process restart.
        registerFontsInDir(font_dir);
    }
    if (fontMan && fontMan->GetFontCount() == 0) {
        // Fallback: Windows system fonts (e.g. fontconfig found none).
        registerFontsInDir("C:/Windows/Fonts");
    }
    std::string hd = hyph_dir ? hyph_dir : "";
    // HyphDictionaryList::open() only scans the directory when the path
    // ends with '/' or '\\' (it concatenates `hyphDirectory + name` for
    // each entry); without the trailing separator no dictionary is
    // ever loaded and hyphenation silently falls back to @algorithm.
    // The Rust side passes a bare directory path, so add it here.
    if (!hd.empty() && hd.back() != '/' && hd.back() != '\\') {
        hd += "/";
    }
    if (!g_hyph_inited || hd != g_hyph_dir_inited) {
        HyphMan::initDictionaries(lString32(Utf8ToUnicode(lString8(hd.c_str()))));
        g_hyph_dir_inited = hd;
        g_hyph_inited = true;
    }
}

XtcBookImpl* impl(XtcBook* book) {
    return reinterpret_cast<XtcBookImpl*>(book);
}

// Render until the page count stabilizes; returns page count (0 on failure).
// checkRender() synchronously re-renders iff size/props changed, so in the
// common case this is one no-op check; the loop only re-requests a render
// when the page count actually moved.
int ensurePaginated(XtcBookImpl* b) {
    if (!b || !b->view || !b->view->isDocumentOpened()) {
        return 0;
    }
    int prev = b->view->getPageCount();
    for (int i = 0; i < 4; i++) {
        b->view->checkRender();
        int n = b->view->getPageCount();
        if (n == prev) {
            return n;
        }
        prev = n;
        b->view->requestRender();
    }
    b->view->checkRender();
    return b->view->getPageCount();
}

// View stylesheet installed at open. This is crengine-ng's built-in
// default stylesheet (lvdocview.cpp `def_stylesheet`, pinned tree)
// verbatim. The built-in text hardcodes
// `body { text-align: justify; ... }` and never references the
// `styles.def.align` prop macro, so the alignment property had no
// effect at all with the default stylesheet (a pre-existing dead
// toggle). makeViewStylesheet() appends literal alignment rules for
// body/p (later rules win for the same selector), generated from the
// current alignment value; alignment -1 regenerates with the macro
// value captured at open ("text-align: justify"), reproducing the
// unforced layout exactly. (The $styles.def.align macro is still
// set as a prop for consistency, but substitution alone was not
// sufficient: updateDocStyleSheet() only re-substitutes when
// setStyleSheet() has flagged the stylesheet dirty.)
const char* kViewStylesheetBase =
    "image { text-align: center; text-indent: 0px } \n"
    "empty-line { height: 1em; } \n"
    "sub { vertical-align: sub; font-size: 70% }\n"
    "sup { vertical-align: super; font-size: 70% }\n"
    "body > image, section > image { text-align: center; margin-before: 1em; margin-after: 1em }\n"
    "p > image { display: inline }\n"
    "a { vertical-align: super; font-size: 80% }\n"
    "p { margin-top:0em; margin-bottom: 0em }\n"
    "text-author { font-weight: bold; font-style: italic; margin-left: 5%}\n"
    "empty-line { height: 1em }\n"
    "epigraph { margin-left: 30%; margin-right: 4%; text-align: left; text-indent: 1px; font-style: italic; margin-top: 15px; margin-bottom: 25px; font-family: serif }\n"
    "strong, b { font-weight: bold }\n"
    "emphasis, i { font-style: italic }\n"
    "title { text-align: center; text-indent: 0px; font-size: 130%; font-weight: bold; margin-top: 10px; margin-bottom: 10px; font-family: serif }\n"
    "subtitle { text-align: center; text-indent: 0px; font-size: 150%; margin-top: 10px; margin-bottom: 10px }\n"
    "title { page-break-before: always; page-break-inside: avoid; page-break-after: avoid; }\n"
    "body { text-align: justify; text-indent: 2em }\n"
    "cite { margin-left: 30%; margin-right: 4%; text-align: justyfy; text-indent: 0px;  margin-top: 20px; margin-bottom: 20px; font-family: serif }\n"
    "td, th { text-indent: 0px; font-size: 80%; margin-left: 2px; margin-right: 2px; margin-top: 2px; margin-bottom: 2px; text-align: left; padding: 2px }\n"
    "th { font-weight: bold }\n"
    "table > caption { padding: 2px; text-indent: 0px; font-size: 80%; font-weight: bold; text-align: left; background-color: #AAAAAA }\n"
    "table { border-spacing:2px;}\n"
    "body[name=\"notes\"] { font-size: 70%; }\n"
    "body[name=\"notes\"]  section[id] { text-align: left; }\n"
    "body[name=\"notes\"]  section[id] title { display: block; text-align: left; font-size: 110%; font-weight: bold; page-break-before: auto; page-break-inside: auto; page-break-after: auto; }\n"
    "body[name=\"notes\"]  section[id] title p { text-align: left; display: inline }\n"
    "body[name=\"notes\"]  section[id] empty-line { display: inline }\n"
    "code, pre { display: block; white-space: pre; font-family: monospace }\n";

// Base stylesheet + literal alignment rules for body and p (text-align
// does not reliably inherit to paragraphs in this renderer).
lString8 makeViewStylesheet(const std::string& align_value) {
    lString8 css(kViewStylesheetBase);
    if (!align_value.empty()) {
        css << "body { " << align_value.c_str() << " }\n";
        css << "p { " << align_value.c_str() << " }\n";
    }
    return css;
}

void applyProps(LVDocView* view, CRPropRef props) {
    if (view && !props.isNull()) {
        view->propsApply(props);
    }
}

void copyUtf8(const lString32& s, char* dst, int cap) {
    if (!dst || cap <= 0) {
        return;
    }
    lString8 u8 = UnicodeToUtf8(s);
    size_t n = std::strlen(u8.c_str());
    if (n > (size_t)cap - 1) {
        n = (size_t)cap - 1;
    }
    std::memcpy(dst, u8.c_str(), n);
    dst[n] = '\0';
}

// Collects the absolute document rects of every <img>/<image> element
// in a page range. Mirrors LVDocView::getPageImageCount's traversal
// (lvdocview.cpp ImageCounter). The rect itself comes from
// ldomXPointer::getRect(extended=true): for an image object word it
// returns the formatted-text word rect (image width, line height) in
// document coordinates. ldomNode::getAbsRect is NOT usable for most
// images — inline <img> nodes have a 0x0 render rect (their size
// lives on the formatted-text object word, cf. the mini fixture's
// <p><img></p>); it remains as a fallback for block-boxed images.
// Rects are later mapped to page pixels with
// LVDocView::docToWindowPoint.
struct ImageRectCollector : public ldomNodeCallback {
    // Hard bound on raw rects collected from one page. ldomXRange::
    // forEach cannot be aborted mid-walk (onElement's bool only stops
    // recursion into the current node's children), so once full we
    // return false to prune descent and skip all further getRect /
    // push work; the caller dedups the bounded set and truncates to
    // its output buffer. Normal pages have tens of images at most.
    static constexpr size_t kMaxRects = 2048;
    std::vector<lvRect> rects;
    void onText(ldomXRange*) override {}
    bool onElement(ldomXPointerEx* ptr) override {
        if (rects.size() >= kMaxRects) {
            return false;
        }
        if (!ptr) {
            return true;
        }
        ldomNode* node = ptr->getNode();
        if (!node) {
            return true;
        }
        lString32 nodeName = node->getNodeName();
        if (nodeName == "img" || nodeName == "image") {
            lvRect rc;
            bool ok = ptr->getRect(rc, true);
            if (!ok || rc.width() <= 0 || rc.height() <= 0) {
                node->getAbsRect(rc);
                ok = rc.width() > 0 && rc.height() > 0;
            }
            if (ok && rects.size() < kMaxRects) {
                rects.push_back(rc);
            }
        }
        return true;
    }
};

// Hard recursion-depth cap for the TOC walk: a hostile EPUB can nest
// LVTocItem children arbitrarily deep, and unbounded recursion here
// would overflow the stack. Normal books nest a handful of levels.
constexpr int kMaxTocDepth = 64;

void collectToc(LVTocItem* item, bool show_cover,
                std::vector<std::tuple<std::string, int, int>>& out,
                size_t capacity, int recursion_depth = 0) {
    if (!item || capacity == 0 || out.size() >= capacity ||
        recursion_depth > kMaxTocDepth) {
        return;
    }
    if (item->getLevel() > 0) {
        std::string name = UnicodeToUtf8(item->getName()).c_str();
        int page = item->getPage() + (show_cover ? 1 : 0);
        // getLevel: 0 == root (skipped above), 1 == top level, so the
        // UI depth is level - 1 (top-level entries indent by 0).
        int depth = item->getLevel() - 1;
        if (depth < 0) {
            depth = 0;
        }
        out.emplace_back(name, page, depth);
    }
    for (int i = 0; i < item->getChildCount(); i++) {
        if (out.size() >= capacity || recursion_depth >= kMaxTocDepth) {
            break;
        }
        collectToc(item->getChild(i), show_cover, out, capacity,
                   recursion_depth + 1);
    }
}

} // namespace

extern "C" {

XtcBook* xtc_book_open(const char* epub_path, const char* font_dir, const char* hyph_dir) {
    try {
    if (!epub_path || !epub_path[0]) {
        return nullptr;
    }
    std::lock_guard<std::mutex> lock(g_mutex);
    ensureEngineInit(font_dir, hyph_dir);

    // 8 bpp gray backbuffer (GRAY_BACKBUFFER_BITS=8 in this build).
    LVDocView* view = new LVDocView(8, false);
    // Clean page bitmaps: no header/footer furniture drawn into renders.
    view->setPageHeaderInfo(PGHDR_NONE);
    if (!view->LoadDocument(epub_path)) {
        delete view;
        return nullptr;
    }
    // In this GRAY_BACKBUFFER build the view's default text/background
    // colors are 2-bit gray levels (0/3), which convert to black in an
    // 8bpp LVGrayDrawBuf. Set 24-bit colors (as GUI hosts do via props)
    // so renders get white background / black text.
    {
        CRPropRef props = LVCreatePropsContainer();
        props->setColor(PROP_BACKGROUND_COLOR, 0xFFFFFF);
        props->setColor(PROP_FONT_COLOR, 0x000000);
        props->setColor(PROP_STATUS_FONT_COLOR, 0x000000);
        applyProps(view, props);
    }
    XtcBookImpl* b = new XtcBookImpl();
    b->view = view;
    b->width = view->GetWidth();
    b->height = view->GetHeight();
    b->font_dir = font_dir ? font_dir : "";
    // Capture the fresh-view reset targets BEFORE any typography is
    // applied (see XtcBookImpl). getDefaultFontFace() is the member
    // actually used for document rendering (propsUpdateDefaults'
    // PROP_FONT_FACE default is a different value and is NOT what a
    // fresh view renders with).
    b->initial_font_face = view->getDefaultFontFace().c_str();
    {
        CRPropRef cur = view->propsGetCurrent();
        if (!cur.isNull()) {
            lString32 am = cur->getStringDef("styles.def.align", "text-align: justify");
            b->initial_align_macro = UnicodeToUtf8(am).c_str();
            b->initial_margins[0] = cur->getIntDef(PROP_PAGE_MARGIN_TOP, 8);
            b->initial_margins[1] = cur->getIntDef(PROP_PAGE_MARGIN_BOTTOM, 8);
            b->initial_margins[2] = cur->getIntDef(PROP_PAGE_MARGIN_LEFT, 8);
            b->initial_margins[3] = cur->getIntDef(PROP_PAGE_MARGIN_RIGHT, 8);
        }
    }
    // Install the view stylesheet with literal alignment rules for
    // the initial alignment (see makeViewStylesheet). At open, before
    // any render.
    view->setStyleSheet(makeViewStylesheet(b->initial_align_macro));
    return reinterpret_cast<XtcBook*>(b);
    } catch (...) {
        return nullptr;
    }
}

void xtc_book_close(XtcBook* book) {
    try {
    if (!book) {
        return;
    }
    std::lock_guard<std::mutex> lock(g_mutex);
    XtcBookImpl* b = impl(book);
    if (b->view) {
        b->view->close();
        delete b->view;
    }
    delete b;
    } catch (...) {
    }
}

void xtc_book_set_screen(XtcBook* book, int width, int height, int dpi) {
    try {
    if (!book) {
        return;
    }
    std::lock_guard<std::mutex> lock(g_mutex);
    XtcBookImpl* b = impl(book);
    if (!b->view) {
        return;
    }
    if (width > 0 && height > 0) {
        b->width = width;
        b->height = height;
        b->view->Resize(width, height);
    }
    if (dpi > 0) {
        b->dpi = dpi;
        CRPropRef props = LVCreatePropsContainer();
        props->setInt(PROP_RENDER_DPI, dpi);
        applyProps(b->view, props);
    }
    b->last_page.clear();
    } catch (...) {
    }
}

void xtc_book_set_typography(XtcBook* book, const char* font_face, int font_size,
                             int line_spacing_pct, int margin_top, int margin_bottom,
                             int margin_left, int margin_right, int alignment,
                             const char* hyph_language, int hyph_mode,
                             int font_weight, int word_spacing_pct,
                             int ignore_doc_margins) {
    try {
    if (!book) {
        return;
    }
    std::lock_guard<std::mutex> lock(g_mutex);
    XtcBookImpl* b = impl(book);
    if (!b->view) {
        return;
    }
    // Pick up custom fonts copied into the font dir since open.
    if (!b->font_dir.empty()) {
        registerFontsInDir(b->font_dir);
    }
    CRPropRef props = LVCreatePropsContainer();
    if (font_face && font_face[0]) {
        props->setString(PROP_FONT_FACE, font_face);
    } else if (font_face) {
        // "" = RESET to the captured initial default face. Props are
        // sticky in m_props, so skipping the prop (the old behavior)
        // left a previously forced face in effect forever.
        if (!b->initial_font_face.empty()) {
            props->setString(PROP_FONT_FACE, b->initial_font_face.c_str());
        }
    }
    // font_face == NULL: leave the face unchanged.
    if (font_size > 0) {
        props->setInt(PROP_FONT_SIZE, font_size);
    }
    if (font_weight > 0) {
        props->setInt(PROP_FONT_BASE_WEIGHT, font_weight);
    }
    if (word_spacing_pct > 0) {
        props->setInt(PROP_FORMAT_SPACE_WIDTH_SCALE_PERCENT, word_spacing_pct);
    }
    if (line_spacing_pct > 0) {
        props->setInt(PROP_INTERLINE_SPACE, line_spacing_pct);
    }
    if (ignore_doc_margins) {
        if (margin_top >= 0) {
            props->setInt(PROP_PAGE_MARGIN_TOP, margin_top);
        }
        if (margin_bottom >= 0) {
            props->setInt(PROP_PAGE_MARGIN_BOTTOM, margin_bottom);
        }
        if (margin_left >= 0) {
            props->setInt(PROP_PAGE_MARGIN_LEFT, margin_left);
        }
        if (margin_right >= 0) {
            props->setInt(PROP_PAGE_MARGIN_RIGHT, margin_right);
        }
    } else {
        // "Respect document margins": re-apply the page-margin props
        // captured at open (propsUpdateDefaults' initialized values)
        // instead of the slider values. updatePageMargins() reads
        // m_props, so this exactly restores the never-forced layout.
        props->setInt(PROP_PAGE_MARGIN_TOP, b->initial_margins[0]);
        props->setInt(PROP_PAGE_MARGIN_BOTTOM, b->initial_margins[1]);
        props->setInt(PROP_PAGE_MARGIN_LEFT, b->initial_margins[2]);
        props->setInt(PROP_PAGE_MARGIN_RIGHT, b->initial_margins[3]);
    }
    // No dedicated alignment property in crengine-ng; the default stylesheet
    // exposes it as the `styles.def.align` style macro.
    const char* align_css = nullptr;
    switch (alignment) {
        case 0: align_css = "text-align: left"; break;
        case 1: align_css = "text-align: center"; break;
        case 2: align_css = "text-align: right"; break;
        case 3: align_css = "text-align: justify"; break;
        default: break;
    }
    if (align_css) {
        props->setString("styles.def.align", align_css);
    } else if (alignment < 0) {
        // -1 = Default: restore the macro captured at open (the
        // fresh-view default stylesheet value), undoing any forcing.
        if (!b->initial_align_macro.empty()) {
            props->setString("styles.def.align", b->initial_align_macro.c_str());
        }
    }
    bool alignment_sent = (align_css != nullptr) || alignment < 0;
    if (hyph_mode == 0 || hyph_mode == 1 || hyph_mode == 2) {
        // Explicit modes. PROP_TEXTLANG_HYPH_FORCE_ALGORITHMIC is set
        // on EVERY call so an algorithmic run can never stick into a
        // later dictionary/off run (propsApply replays m_props).
        if (hyph_mode == 0) {
            // Off: the "@none" dictionary + disabled flag (see the
            // legacy branch below for why both are required).
            props->setBool(PROP_TEXTLANG_HYPHENATION_ENABLED, false);
            props->setBool(PROP_TEXTLANG_HYPH_FORCE_ALGORITHMIC, false);
            props->setString(PROP_HYPHENATION_DICT, PROP_HYPHENATION_DICT_VALUE_NONE);
            HyphMan::activateDictionary(lString32(HYPH_DICT_ID_NONE));
        } else if (hyph_mode == 2) {
            // Algorithmic: built-in algorithm dictionary, forced.
            props->setBool(PROP_TEXTLANG_HYPHENATION_ENABLED, true);
            props->setBool(PROP_TEXTLANG_HYPH_FORCE_ALGORITHMIC, true);
            if (hyph_language && hyph_language[0]) {
                props->setString(PROP_TEXTLANG_MAIN_LANG, hyph_language);
            }
            props->setString(PROP_HYPHENATION_DICT, PROP_HYPHENATION_DICT_VALUE_ALGORITHM);
            HyphMan::activateDictionary(lString32(HYPH_DICT_ID_ALGORITHM));
        } else {
            // Dictionary mode for `hyph_language`.
            props->setBool(PROP_TEXTLANG_HYPHENATION_ENABLED, true);
            props->setBool(PROP_TEXTLANG_HYPH_FORCE_ALGORITHMIC, false);
            if (hyph_language && hyph_language[0]) {
                props->setString(PROP_TEXTLANG_MAIN_LANG, hyph_language);
                std::string lower(hyph_language);
                std::transform(lower.begin(), lower.end(), lower.begin(),
                               [](unsigned char c) { return (char)std::tolower(c); });
                std::string dict_id = lower + ".pattern";
                props->setString(PROP_HYPHENATION_DICT, dict_id.c_str());
                HyphMan::activateDictionary(lString32(Utf8ToUnicode(lString8(dict_id.c_str()))));
            } else {
                // No language resolved: fall back to the algorithm
                // dictionary rather than a wrong-language pattern.
                props->setString(PROP_HYPHENATION_DICT, PROP_HYPHENATION_DICT_VALUE_ALGORITHM);
                HyphMan::activateDictionary(lString32(HYPH_DICT_ID_ALGORITHM));
            }
        }
    } else if (hyph_language && hyph_language[0]) {
        // Enable hyphenation for `hyph_language`.
        props->setString(PROP_TEXTLANG_MAIN_LANG, hyph_language);
        props->setBool(PROP_TEXTLANG_HYPHENATION_ENABLED, true);
        // Best-effort: also activate a matching dictionary by id.
        std::string lang(hyph_language);
        std::string lower = lang;
        std::transform(lower.begin(), lower.end(), lower.begin(),
                       [](unsigned char c) { return (char)std::tolower(c); });
        std::string dict_id = lower + ".pattern";
        // Persist the choice in PROP_HYPHENATION_DICT: propsApply()
        // re-activates that property on EVERY call (lvdocview.cpp), so
        // it must name the dictionary we want, not the en-US default,
        // or a later unrelated propsApply would clobber the language.
        props->setString(PROP_HYPHENATION_DICT, dict_id.c_str());
        HyphMan::activateDictionary(lString32(Utf8ToUnicode(lString8(dict_id.c_str()))));
    } else if (hyph_language) {
        // Explicit "" (the Rust `None` sentinel): DISABLE hyphenation.
        // Setting only PROP_TEXTLANG_HYPHENATION_ENABLED=false is not
        // enough (final-review I2): propsApply() applies that flag and
        // then re-activates PROP_HYPHENATION_DICT (default
        // "hyph-en-us.pattern"), whose activation calls
        // TextLangMan::setHyphenationEnabled(id != HYPH_DICT_ID_NONE)
        // and would undo the disable. Naming the "@none" dictionary
        // (HYPH_DICT_ID_NONE = HDT_NONE, "disable hyphenation" in
        // crhyphman.h) makes that re-activation disable instead, and
        // the persisted prop keeps later propsApply() calls disabled.
        props->setBool(PROP_TEXTLANG_HYPHENATION_ENABLED, false);
        props->setString(PROP_HYPHENATION_DICT, PROP_HYPHENATION_DICT_VALUE_NONE);
        HyphMan::activateDictionary(lString32(HYPH_DICT_ID_NONE));
    }
    // hyph_language == NULL: leave hyphenation settings unchanged.
    // Re-send the stored rasterization mode on EVERY typography
    // apply: AA/hinting live on the process-global font manager, so
    // without this a later propsApply (ours or the view's) could
    // leave a stale mode from another book/run in effect.
    if (b->font_antialiasing >= 0) {
        props->setInt(PROP_FONT_ANTIALIASING, b->font_antialiasing);
    }
    if (b->font_hinting >= 0) {
        props->setInt(PROP_FONT_HINTING, b->font_hinting);
    }
    applyProps(b->view, props);
    if (alignment_sent) {
        // Regenerate the stylesheet with the new literal alignment:
        // propsApply alone never re-runs stylesheet substitution
        // (m_stylesheetNeedsUpdate is set only by setStyleSheet(),
        // and updateDocStyleSheet() early-returns once rendered).
        std::string align_value = align_css ? align_css : b->initial_align_macro;
        b->view->setStyleSheet(makeViewStylesheet(align_value));
    }
    b->last_page.clear();
    } catch (...) {
    }
}

void xtc_book_set_rendering(XtcBook* book, int font_antialiasing, int font_hinting) {
    try {
    if (!book) {
        return;
    }
    std::lock_guard<std::mutex> lock(g_mutex);
    XtcBookImpl* b = impl(book);
    if (!b->view) {
        return;
    }
    if (font_antialiasing >= 0) {
        b->font_antialiasing = font_antialiasing;
    }
    if (font_hinting >= 0) {
        b->font_hinting = font_hinting;
    }
    CRPropRef props = LVCreatePropsContainer();
    if (b->font_antialiasing >= 0) {
        props->setInt(PROP_FONT_ANTIALIASING, b->font_antialiasing);
    }
    if (b->font_hinting >= 0) {
        props->setInt(PROP_FONT_HINTING, b->font_hinting);
    }
    applyProps(b->view, props);
    b->last_page.clear();
    } catch (...) {
    }
}

int xtc_book_paginate(XtcBook* book) {
    try {
    if (!book) {
        return -1;
    }
    std::lock_guard<std::mutex> lock(g_mutex);
    int n = ensurePaginated(impl(book));
    return n > 0 ? 0 : -1;
    } catch (...) {
        return -1;
    }
}

int xtc_book_page_count(XtcBook* book) {
    try {
    if (!book) {
        return 0;
    }
    std::lock_guard<std::mutex> lock(g_mutex);
    return ensurePaginated(impl(book));
    } catch (...) {
        return 0;
    }
}

const unsigned char* xtc_book_render_page(XtcBook* book, int page_index,
                                          int* out_width, int* out_height) {
    try {
    if (out_width) *out_width = 0;
    if (out_height) *out_height = 0;
    if (!book) {
        return nullptr;
    }
    std::lock_guard<std::mutex> lock(g_mutex);
    XtcBookImpl* b = impl(book);
    if (!b->view || page_index < 0) {
        return nullptr;
    }
    int total = ensurePaginated(b);
    if (page_index >= total) {
        return nullptr;
    }
    LVRendPageList* pages = b->view->getPageList();
    if (!pages || page_index >= pages->length()) {
        return nullptr;
    }
    int w = b->width;
    int h = b->height;
    // Render into a 32bpp COLOR buffer, then convert to gray here.
    // Rendering straight into an 8bpp LVGrayDrawBuf is broken for
    // rescaled images in pinned crengine-ng: LVGrayDrawBuf::
    // DrawRescaled's 8bpp branch does `dithered = cl; *dst =
    // (lUInt8)dithered`, i.e. it keeps only the BLUE channel of the
    // ARGB source color (lvgraydrawbuf.cpp, _bpp>=3 else-branch).
    // That path is exactly how the generated cover page is drawn
    // (drawCoverTo -> DrawRescaled from an LVColorDrawBuf), so on the
    // "How Not to Be Wrong" cover the cyan subtitle (blue=221) came
    // out near-white and the yellow NYT badge (blue=18) solid black,
    // while the correct crengine rgbToGray values are 152 and 187.
    // LVColorDrawBuf::DrawRescaled stores the full ARGB value, and
    // in-flow images already composite correctly into a color buf,
    // so converting (r + 2*g + b) >> 2 here (crengine's own rgbToGray,
    // lvdrawbuf_utils.cpp) fixes every image path at once. The alpha
    // byte is ignored: opaque image pixels carry the inverted-alpha
    // convention (0 = opaque) and semi-transparent pixels are already
    // composited over the cleared background by the draw callbacks.
    LVColorDrawBuf drawbuf(w, h, 32);
    drawbuf.Clear(b->view->getBackgroundColor());
    b->view->SetPos((*pages)[page_index]->start, false);
    b->view->drawPageTo(&drawbuf, *(*pages)[page_index], NULL, total, getBasePage(pages));

    int dw = drawbuf.GetWidth();
    int dh = drawbuf.GetHeight();
    b->last_page.assign((size_t)dw * (size_t)dh, 0);
    for (int y = 0; y < dh; y++) {
        for (int x = 0; x < dw; x++) {
            lUInt32 cl = drawbuf.GetPixel(x, y);
            lUInt32 r = (cl >> 16) & 0xFF;
            lUInt32 g = (cl >> 8) & 0xFF;
            lUInt32 bl = cl & 0xFF;
            b->last_page[(size_t)y * (size_t)dw + (size_t)x] =
                (unsigned char)((r + g + g + bl) >> 2);
        }
    }
    if (out_width) *out_width = dw;
    if (out_height) *out_height = dh;
    return b->last_page.data();
    } catch (...) {
        if (out_width) *out_width = 0;
        if (out_height) *out_height = 0;
        return nullptr;
    }
}

int xtc_book_image_rects(XtcBook* book, int page_index, XtcRect* out, int capacity) {
    try {
    if (!book || capacity <= 0) {
        return 0;
    }
    std::lock_guard<std::mutex> lock(g_mutex);
    XtcBookImpl* b = impl(book);
    if (!b->view || !b->view->isDocumentOpened()) {
        return 0;
    }
    int total = ensurePaginated(b);
    if (page_index < 0 || page_index >= total) {
        return 0;
    }
    LVRendPageList* pages = b->view->getPageList();
    if (!pages || page_index >= pages->length()) {
        return 0;
    }
    LVRendPageInfo* page = (*pages)[page_index];
    std::vector<XtcRect> found;
    if (page->flags & RN_PAGE_TYPE_COVER) {
        // Generated cover page (drawCoverTo): the whole page is the
        // cover image, so the caller may dither the full page rect.
        // (getPageDocumentRange returns null for cover pages.)
        found.push_back(XtcRect{0, 0, b->width, b->height});
    } else {
        // Position the view on this page so docToWindowPoint maps
        // document coordinates onto this page's pixels, then walk
        // the page's document range collecting <img>/<image> nodes.
        b->view->SetPos(page->start, false);
        LVRef<ldomXRange> range = b->view->getPageDocumentRange(page_index);
        if (!range.isNull()) {
            ImageRectCollector collector;
            range->forEach(&collector);
            lvRect margins = b->view->getPageMargins();
            for (const lvRect& drc : collector.rects) {
                lvPoint tl(drc.left, drc.top);
                lvPoint br(drc.right, drc.bottom);
                int rx, ry, rw, rh;
                if (b->view->docToWindowPoint(tl, false, false) &&
                    b->view->docToWindowPoint(br, true, false)) {
                    rx = tl.x;
                    ry = tl.y;
                    rw = br.x - tl.x;
                    rh = br.y - tl.y;
                } else {
                    // Fallback (image extends past the page edges):
                    // manual doc->page mapping as in drawPageTo.
                    rx = drc.left + margins.left;
                    ry = drc.top - page->start + margins.top;
                    rw = drc.width();
                    rh = drc.height();
                }
                if (rw <= 0 || rh <= 0) {
                    continue;
                }
                XtcRect rect{rx, ry, rw, rh};
                bool dup = false;
                for (const XtcRect& seen : found) {
                    if (seen.x == rect.x && seen.y == rect.y && seen.w == rect.w &&
                        seen.h == rect.h) {
                        dup = true;
                        break;
                    }
                }
                if (!dup) {
                    found.push_back(rect);
                }
            }
        }
    }
    int n = (int)std::min(found.size(), (size_t)capacity);
    for (int i = 0; i < n; i++) {
        out[i] = found[(size_t)i];
    }
    return n;
    } catch (...) {
        return 0;
    }
}

int xtc_book_toc(XtcBook* book, char* titles, int title_stride, int* start_pages,
                 unsigned char* depths, int capacity) {
    try {
    if (!book || capacity <= 0) {
        return 0;
    }
    std::lock_guard<std::mutex> lock(g_mutex);
    XtcBookImpl* b = impl(book);
    if (!b->view || !b->view->isDocumentOpened()) {
        return 0;
    }
    ensurePaginated(b);
    LVTocItem* toc = b->view->getToc();
    if (!toc || toc->getChildCount() == 0) {
        return 0;
    }
    b->view->updatePageNumbers(toc);
    std::vector<std::tuple<std::string, int, int>> entries;
    collectToc(toc, b->view->getShowCover(), entries, (size_t)capacity);
    int n = (int)std::min(entries.size(), (size_t)capacity);
    for (int i = 0; i < n; i++) {
        const std::string& name = std::get<0>(entries[(size_t)i]);
        if (titles && title_stride > 0) {
            char* dst = titles + (size_t)i * (size_t)title_stride;
            size_t len = name.size();
            if (len > (size_t)title_stride - 1) {
                len = (size_t)title_stride - 1;
            }
            std::memcpy(dst, name.c_str(), len);
            dst[len] = '\0';
        }
        if (start_pages) {
            start_pages[i] = std::get<1>(entries[(size_t)i]);
        }
        if (depths) {
            int depth = std::get<2>(entries[(size_t)i]);
            depths[i] = (unsigned char)(depth < 0 ? 0 : (depth > 255 ? 255 : depth));
        }
    }
    return n;
    } catch (...) {
        return 0;
    }
}

void xtc_book_metadata(XtcBook* book, char* title, int title_cap,
                       char* author, int author_cap, char* language, int lang_cap) {
    try {
    // Always NUL-terminate provided buffers.
    copyUtf8(lString32(), title, title_cap);
    copyUtf8(lString32(), author, author_cap);
    copyUtf8(lString32(), language, lang_cap);
    if (!book) {
        return;
    }
    std::lock_guard<std::mutex> lock(g_mutex);
    XtcBookImpl* b = impl(book);
    if (!b->view || !b->view->isDocumentOpened()) {
        return;
    }
    copyUtf8(b->view->getTitle(), title, title_cap);
    copyUtf8(b->view->getAuthors(), author, author_cap);
    copyUtf8(b->view->getLanguage(), language, lang_cap);
    } catch (...) {
        if (title && title_cap > 0) title[0] = '\0';
        if (author && author_cap > 0) author[0] = '\0';
        if (language && lang_cap > 0) language[0] = '\0';
    }
}

} // extern "C"
