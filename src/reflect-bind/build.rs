use std::path::PathBuf;

fn main() {
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_PATH");
    println!("cargo:rerun-if-env-changed=PKG_CONFIG_ALLOW_CROSS");
    println!("cargo:rerun-if-env-changed=REFLECT_LIB_DIR");

    let os = std::env::var("CARGO_CFG_TARGET_OS").unwrap_or_default();
    if os == "macos" {
        link_macos();
        return;
    }

    let reflect = pkg_config::Config::new()
        .cargo_metadata(false)
        .probe("reflect")
        .unwrap_or_else(|e| {
            panic!(
                "pkg-config could not find reflect ({e}). Install the libreflect package \
so reflect.pc is on the default search path."
            );
        });

    let header = reflect
        .include_paths
        .iter()
        .map(|dir| dir.join("reflect.h"))
        .find(|path| path.exists())
        .unwrap_or_else(|| {
            panic!(
                "reflect.h was not in the include path from reflect.pc ({:?})",
                reflect.include_paths
            );
        });

    bindgen_header(&header, &reflect.include_paths);
    // reflect.pc says -L/usr/lib. Passing that through makes -lc bind glibc's libc.a
    // on Arch, where the rustc sysroot is /usr. Link the archive from OUT_DIR only.
    let src = reflect
        .link_paths
        .iter()
        .map(|dir| dir.join("libreflect.a"))
        .find(|path| path.exists())
        .unwrap_or_else(|| panic!("libreflect.a was not in {:?}", reflect.link_paths));
    link_static_archive(&src);
    // CLI builds stay musl via .cargo/config.toml. The Linux desktop UI is gnu
    // and still links this musl archive.
}

fn link_static_archive(src: &std::path::Path) {
    println!("cargo:rerun-if-changed={}", src.display());
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    let dest = out.join("libreflect.a");
    // Homebrew's archive is read-only, and copy keeps that mode. A rebuild
    // cannot overwrite the previous copy unless it is removed first.
    let _ = std::fs::remove_file(&dest);
    std::fs::copy(src, dest).expect("copy libreflect.a");
    println!("cargo:rustc-link-search=native={}", out.display());
    println!("cargo:rustc-link-lib=static=reflect");
}

fn link_macos() {
    let (lib, header) = macos_paths();
    let include = header.parent().unwrap().to_path_buf();
    bindgen_header(&header, &[include]);
    link_static_archive(&lib);
}

fn macos_paths() -> (PathBuf, PathBuf) {
    let mut roots = Vec::new();
    if let Some(dir) = std::env::var_os("REFLECT_LIB_DIR") {
        roots.push(PathBuf::from(dir));
    }
    roots.push(PathBuf::from("/opt/homebrew/lib"));
    roots.push(PathBuf::from("/usr/local/lib"));
    for lib_dir in roots {
        let lib = lib_dir.join("libreflect.a");
        let header = lib_dir.join("../include/reflect.h");
        if lib.exists() && header.exists() {
            return (lib, header);
        }
    }
    panic!(
        "macOS build needs libreflect.a and reflect.h. Install the libreflect package, or set REFLECT_LIB_DIR to the directory that contains libreflect.a"
    );
}

fn bindgen_header(header: &std::path::Path, includes: &[PathBuf]) {
    let header_text = std::fs::read_to_string(header).expect("read reflect.h");
    assert!(
        header_text
            .lines()
            .any(|line| line.trim() == "#define REFLECT_API_VERSION 4"),
        "reflect.h ABI is not 4; sinkd was written against REFLECT_API_VERSION 4",
    );
    // fd delete and job-local filters arrived with deleted_files, without an ABI bump.
    assert!(
        header_text.contains("deleted_files"),
        "reflect.h predates libreflect 0.2.5; sinkd needs fd delete and job-local filters",
    );
    assert!(
        header_text.contains("reflect_aegis_open"),
        "reflect.h has no reflect_aegis_open; sinkd needs the AEGIS transfer seal",
    );
    assert!(
        header_text.contains("REFLECT_HAS_RESUME"),
        "reflect.h has no REFLECT_HAS_RESUME; sinkd needs safe writes and resume",
    );
    let mut builder = bindgen::Builder::default()
        .header(header.to_string_lossy())
        .allowlist_function("reflect_.*")
        .allowlist_type("reflect_.*")
        .allowlist_var("REFLECT_.*")
        .parse_callbacks(Box::new(bindgen::CargoCallbacks::new()));
    for dir in includes {
        builder = builder.clang_arg(format!("-I{}", dir.display()));
    }
    let bindings = builder.generate().expect("bindgen reflect.h");
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    bindings
        .write_to_file(out.join("bindings.rs"))
        .expect("write bindings");
}
