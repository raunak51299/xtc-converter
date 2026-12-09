//! Builds the C++ wrapper (`wrapper.cpp`) against the locally built static
//! `libcrengine-ng.a` and emits link flags for it plus its full dependency
//! list.
//!
//! Install dir resolution: `$CRENGINE_INSTALL_DIR`, else
//! `<workspace>/build/crengine-install` (produced by the Task 6 build).
//! The dependency list is parsed from `lib/pkgconfig/crengine-ng.pc`
//! (`Requires.private`, since `Libs.private` is empty), mapped from
//! pkg-config names to `-l` names, ordered dependents-first, and extended
//! with transitive MSYS2 mingw64 libraries that exist on disk.

use std::collections::HashSet;
use std::path::{Path, PathBuf};

/// pkg-config name -> linker `-l` name.
fn pkg_to_lib(pkg: &str) -> String {
    match pkg {
        "zlib" => "z".to_string(),
        "libpng" => "png".to_string(),
        "libjpeg" => "jpeg".to_string(),
        "libwebp" => "webp".to_string(),
        "libwebpdemux" => "webpdemux".to_string(),
        "freetype2" => "freetype".to_string(),
        "harfbuzz" => "harfbuzz".to_string(),
        "fribidi" => "fribidi".to_string(),
        "libunibreak" => "unibreak".to_string(),
        "libzstd" => "zstd".to_string(),
        "libutf8proc" => "utf8proc".to_string(),
        "fontconfig" => "fontconfig".to_string(),
        other => other.strip_prefix("lib").unwrap_or(other).to_string(),
    }
}

/// Preferred emission order (dependents before dependencies; only matters
/// when the linker picks the static `.a` archives over the `.dll.a` ones).
const PREFERRED_ORDER: &[&str] = &[
    "fontconfig",
    "freetype",
    "harfbuzz",
    "png",
    "jpeg",
    "webpdemux",
    "webpmux",
    "webp",
    "fribidi",
    "unibreak",
    "utf8proc",
    "zstd",
    "z",
    "expat",
    "bz2",
    "brotlidec",
    "brotlienc",
    "brotlicommon",
    "graphite2",
    "sharpyuv",
    "deflate",
    "gif",
    "iconv",
    "charset",
    "intl",
];

/// Extra transitive deps (not in crengine-ng.pc's Requires.private) that
/// the MSYS2 static/import archives may pull in. Emitted only if found.
const EXTRA_LIBS: &[&str] = &[
    "expat",
    "bz2",
    "brotlidec",
    "brotlienc",
    "brotlicommon",
    "graphite2",
    "sharpyuv",
    "webpmux",
    "deflate",
    "gif",
    "iconv",
    "charset",
    "intl",
    "lzma",
];

fn lib_exists(lib_dirs: &[PathBuf], lib: &str) -> bool {
    // MSYS2 mingw64: lib<name>.a (static) and/or lib<name>.dll.a (import).
    lib_dirs.iter().any(|d| {
        d.join(format!("lib{lib}.a")).exists() || d.join(format!("lib{lib}.dll.a")).exists()
    })
}

fn parse_pc_requires(pc_path: &Path) -> Vec<String> {
    let Ok(text) = std::fs::read_to_string(pc_path) else {
        return Vec::new();
    };
    for line in text.lines() {
        let Some(rest) = line
            .strip_prefix("Requires.private:")
            .or_else(|| line.strip_prefix("Requires:"))
        else {
            continue;
        };
        let mut pkgs = Vec::new();
        for tok in rest.split(|c: char| c == ',' || c.is_whitespace()) {
            let tok = tok.trim();
            if tok.is_empty()
                || tok == ">="
                || tok == "<="
                || tok == "="
                || tok == ">"
                || tok == "<"
                || tok.chars().next().is_some_and(|c| c.is_ascii_digit())
            {
                continue;
            }
            pkgs.push(tok.to_string());
        }
        if !pkgs.is_empty() {
            return pkgs;
        }
    }
    Vec::new()
}

fn main() {
    let manifest_dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());
    let workspace_root = manifest_dir
        .parent()
        .expect("crengine-sys manifest dir has a parent")
        .to_path_buf();

    let install_dir = match std::env::var("CRENGINE_INSTALL_DIR") {
        Ok(v) if !v.is_empty() => {
            let p = PathBuf::from(v);
            if p.is_absolute() {
                p
            } else {
                workspace_root.join(p)
            }
        }
        _ => workspace_root.join("build/crengine-install"),
    };
    let include_dir = install_dir.join("include/crengine-ng");
    let install_lib = install_dir.join("lib");
    let pc_path = install_lib.join("pkgconfig/crengine-ng.pc");
    let static_lib = install_lib.join("libcrengine-ng.a");

    assert!(
        include_dir.is_dir(),
        "crengine-ng headers not found at {} — build crengine-ng first \
         (Task 6 scripts) or set CRENGINE_INSTALL_DIR",
        include_dir.display()
    );
    assert!(
        static_lib.exists(),
        "static crengine-ng library not found at {} — build crengine-ng \
         first (Task 6 scripts) or set CRENGINE_INSTALL_DIR",
        static_lib.display()
    );

    // Candidate MSYS2 library dirs for the shared dependencies.
    let mut dep_lib_dirs: Vec<PathBuf> = Vec::new();
    for cand in [
        std::env::var("MINGW64_LIB_DIR").ok(),
        Some("C:/msys64/mingw64/lib".to_string()),
        Some("C:/msys64/ucrt64/lib".to_string()),
    ]
    .into_iter()
    .flatten()
    {
        let p = PathBuf::from(cand);
        if p.is_dir() && !dep_lib_dirs.contains(&p) {
            dep_lib_dirs.push(p);
        }
    }

    // Compile wrapper.cpp (same mingw64 g++ the static lib was built with,
    // when available, to avoid ucrt64/msvcrt ABI mixing).
    let mut build = cc::Build::new();
    build.cpp(true);
    build.std("c++17");
    build.include(&include_dir);
    build.include(&manifest_dir);
    // Defines from crengine-ng.pc `Cflags:`.
    build.define("WIN32", "1");
    build.define("_WIN32", "1");
    build.define("NOMINMAX", None);
    build.define("_CRT_SECURE_NO_WARNINGS", None);
    build.define("LVLONG_FILE_SUPPORT", "1");
    for cand in ["C:/msys64/mingw64/bin/g++.exe", "C:/msys64/ucrt64/bin/g++.exe"] {
        if Path::new(cand).exists() {
            build.compiler(cand);
            break;
        }
    }
    build.file(manifest_dir.join("wrapper.cpp"));
    build.compile("crengine_sys_wrapper");

    // Link search paths.
    println!("cargo:rustc-link-search=native={}", install_lib.display());
    for d in &dep_lib_dirs {
        println!("cargo:rustc-link-search=native={}", d.display());
    }

    // crengine-ng itself (static), then dependencies in preferred order.
    println!("cargo:rustc-link-lib=static=crengine-ng");

    let mut wanted: HashSet<String> = HashSet::new();
    let pkgs = parse_pc_requires(&pc_path);
    for pkg in &pkgs {
        wanted.insert(pkg_to_lib(pkg));
    }
    if wanted.is_empty() {
        // Fallback: brief's dependency list.
        for lib in [
            "freetype", "harfbuzz", "png", "jpeg", "webp", "webpdemux", "fribidi", "zstd",
            "utf8proc", "unibreak", "fontconfig", "z",
        ] {
            wanted.insert(lib.to_string());
        }
    }
    for extra in EXTRA_LIBS {
        if lib_exists(&dep_lib_dirs, extra) {
            wanted.insert(extra.to_string());
        }
    }

    let mut emitted: HashSet<String> = HashSet::new();
    for lib in PREFERRED_ORDER {
        if wanted.contains(*lib) && emitted.insert(lib.to_string()) {
            println!("cargo:rustc-link-lib=dylib={lib}");
        }
    }
    let mut rest: Vec<&String> = wanted.iter().filter(|l| !emitted.contains(*l)).collect();
    rest.sort();
    for lib in rest {
        println!("cargo:rustc-link-lib=dylib={lib}");
    }

    // C++ runtime (gcc driver does not add it automatically for C links).
    if lib_exists(&dep_lib_dirs, "stdc++") {
        println!("cargo:rustc-link-lib=dylib=stdc++");
    }

    // Windows system libs referenced by libcrengine-ng.a (GDI draw buffers).
    for lib in ["gdi32"] {
        println!("cargo:rustc-link-lib=dylib={lib}");
    }

    // Re-run when inputs or the install tree change.
    println!("cargo:rerun-if-changed={}", manifest_dir.join("wrapper.cpp").display());
    println!("cargo:rerun-if-changed={}", manifest_dir.join("wrapper.h").display());
    println!("cargo:rerun-if-changed={}", pc_path.display());
    println!("cargo:rerun-if-changed={}", static_lib.display());
    println!("cargo:rerun-if-changed=build.rs");
}
